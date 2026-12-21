use std::io;

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;

use crate::error::ProtoError;
use crate::frame::{FrameHeader, HEADER_LEN};
use crate::packet::PacketType;

/// Configures a TCP socket for low-latency remote desktop traffic (`TCP_NODELAY = true`).
pub fn configure_socket(stream: &TcpStream) -> io::Result<()> {
    stream.set_nodelay(true)
}

/// Writes a 10-byte Little-Endian frame header followed by `payload` and flushes the writer.
pub async fn write_raw_frame<W: AsyncWrite + Unpin>(
    w: &mut W,
    msg_type: PacketType,
    timestamp_us: u32,
    payload: &[u8],
) -> Result<(), ProtoError> {
    let payload_len =
        u32::try_from(payload.len()).map_err(|_| ProtoError::PayloadTooLarge(u32::MAX))?;
    let header = FrameHeader::new(msg_type, timestamp_us, payload_len)?;
    w.write_all(&header.to_bytes()).await?;
    if !payload.is_empty() {
        w.write_all(payload).await?;
    }
    w.flush().await?;
    Ok(())
}

/// Reads and validates a 10-byte Little-Endian frame header and its exact payload bytes.
pub async fn read_raw_frame<R: AsyncRead + Unpin>(
    r: &mut R,
) -> Result<(FrameHeader, Vec<u8>), ProtoError> {
    let mut header_buf = [0u8; HEADER_LEN];
    r.read_exact(&mut header_buf).await?;
    let header = FrameHeader::from_bytes(&header_buf)?;

    let mut payload = vec![0u8; header.payload_len as usize];
    if !payload.is_empty() {
        r.read_exact(&mut payload).await?;
    }
    Ok((header, payload))
}

#[cfg(test)]
mod tests {
    use tokio::net::{TcpListener, TcpStream};

    use super::{configure_socket, read_raw_frame, write_raw_frame};
    use crate::packet::PacketType;
    use crate::payload::MouseMove;

    #[tokio::test]
    async fn test_raw_frame_roundtrip_tcp_nodelay() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let server = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            configure_socket(&sock).unwrap();
            assert!(sock.nodelay().unwrap());

            let (hdr, body) = read_raw_frame(&mut sock).await.unwrap();
            assert_eq!(hdr.msg_type, PacketType::MouseMove);
            assert_eq!(hdr.timestamp_us, 123_456);
            assert_eq!(
                MouseMove::decode(&body).unwrap(),
                MouseMove { x: 32768, y: 65535 }
            );

            write_raw_frame(&mut sock, PacketType::Pong, 999, b"ok")
                .await
                .unwrap();
        });

        let mut client = TcpStream::connect(addr).await.unwrap();
        configure_socket(&client).unwrap();
        assert!(client.nodelay().unwrap());

        let move_payload = MouseMove { x: 32768, y: 65535 }.encode();
        write_raw_frame(&mut client, PacketType::MouseMove, 123_456, &move_payload)
            .await
            .unwrap();

        let (reply_hdr, reply_body) = read_raw_frame(&mut client).await.unwrap();
        assert_eq!(reply_hdr.msg_type, PacketType::Pong);
        assert_eq!(reply_hdr.timestamp_us, 999);
        assert_eq!(reply_body, b"ok");

        server.await.unwrap();
    }
}
