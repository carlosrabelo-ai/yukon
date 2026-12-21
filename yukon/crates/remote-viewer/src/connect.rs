use std::net::SocketAddr;

use proto::{configure_socket, initiate_handshake, EncryptedStream, ProtoError, SigningKey};
use tokio::net::TcpStream;

/// Opens a direct TCP connection (`TCP_NODELAY = true`) and completes the E2E handshake.
pub async fn connect_direct(
    addr: SocketAddr,
    signing_key: &SigningKey,
) -> Result<EncryptedStream<TcpStream>, ProtoError> {
    let stream = TcpStream::connect(addr).await?;
    configure_socket(&stream)?;
    initiate_handshake(stream, signing_key).await
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use proto::{accept_handshake, configure_socket, PacketType, ProtoError, SigningKey};
    use tokio::net::TcpListener;

    use super::connect_direct;

    fn test_signing_key(seed: u8) -> SigningKey {
        SigningKey::from_bytes(&[seed; 32])
    }

    #[tokio::test]
    async fn test_connect_direct_sets_nodelay_and_completes_handshake() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let viewer_key = test_signing_key(0x42);
        let viewer_pub = viewer_key.verifying_key().to_bytes();
        let mut allowed = HashSet::new();
        allowed.insert(viewer_pub);

        let host_task = tokio::spawn(async move {
            let (sock, _) = listener.accept().await.unwrap();
            configure_socket(&sock).unwrap();
            let (mut enc, peer_pub) = accept_handshake(sock, Some(&allowed)).await.unwrap();
            assert_eq!(peer_pub, viewer_pub);

            let (hdr, body) = enc.recv_packet().await.unwrap();
            assert_eq!(hdr.msg_type, PacketType::RequestKeyframe);
            assert!(body.is_empty());

            enc.send_packet(PacketType::Pong, 99, b"ok").await.unwrap();
        });

        let mut enc = connect_direct(addr, &viewer_key).await.unwrap();
        assert!(enc.get_ref().nodelay().unwrap());

        enc.send_packet(PacketType::RequestKeyframe, 1, &[])
            .await
            .unwrap();
        let (hdr, body) = enc.recv_packet().await.unwrap();
        assert_eq!(hdr.msg_type, PacketType::Pong);
        assert_eq!(hdr.timestamp_us, 99);
        assert_eq!(body, b"ok");

        host_task.await.unwrap();
    }

    #[tokio::test]
    async fn test_connect_direct_surfaces_unauthorized_disconnect() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let allowed_key = test_signing_key(0x11);
        let intruder_key = test_signing_key(0x22);
        let mut allowed = HashSet::new();
        allowed.insert(allowed_key.verifying_key().to_bytes());

        let host_task = tokio::spawn(async move {
            let (sock, _) = listener.accept().await.unwrap();
            accept_handshake(sock, Some(&allowed)).await
        });

        let mut enc = connect_direct(addr, &intruder_key).await.unwrap();
        let host_res = host_task.await.unwrap();
        assert!(matches!(host_res, Err(ProtoError::UnauthorizedPeer)));

        let recv_res = enc.recv_packet().await;
        assert!(recv_res.is_err());
    }
}
