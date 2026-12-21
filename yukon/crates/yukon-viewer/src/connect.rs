use std::io::{self, ErrorKind};
use std::net::SocketAddr;
use std::time::Duration;

use tokio::net::TcpStream;
use tokio::sync::mpsc;
use tokio::time;
use yukon_proto::{
    configure_socket, initiate_handshake, read_raw_frame, write_raw_frame, EncryptedStream,
    LookupHost, LookupResult, PacketType, ProtoError, RelayToken, SigningKey,
};

/// Strict direct TCP connection timeout before Smart Connect falls back to relay.
pub const DIRECT_CONNECT_TIMEOUT: Duration = Duration::from_millis(400);

/// Indicates which transport path Smart Connect established.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnectTransport {
    Direct(SocketAddr),
    Relay(SocketAddr),
}

/// Opens a direct TCP connection (`TCP_NODELAY = true`) and completes the E2E handshake.
pub async fn connect_direct(
    addr: SocketAddr,
    signing_key: &SigningKey,
) -> Result<EncryptedStream<TcpStream>, ProtoError> {
    let stream = TcpStream::connect(addr).await?;
    configure_socket(&stream)?;
    initiate_handshake(stream, signing_key).await
}

/// Queries the rendezvous server with `LookupHost(host_id)` and returns its `LookupResult`.
pub async fn lookup_hosts(server: SocketAddr, host_id: &str) -> Result<LookupResult, ProtoError> {
    let mut stream = TcpStream::connect(server).await?;
    configure_socket(&stream)?;
    let req = LookupHost {
        host_id: host_id.to_owned(),
    };
    write_raw_frame(&mut stream, PacketType::LookupHost, 0, &req.encode()?).await?;

    let (hdr, body) = read_raw_frame(&mut stream).await?;
    if hdr.msg_type != PacketType::LookupResult {
        return Err(ProtoError::UnexpectedPacket {
            expected: PacketType::LookupResult,
            actual: hdr.msg_type,
        });
    }
    LookupResult::decode(&body)
}

/// Returns the sorted list of online host IDs registered on `server` (`--list`).
pub async fn list_online_hosts(server: SocketAddr) -> Result<Vec<String>, ProtoError> {
    let result = lookup_hosts(server, "").await?;
    Ok(result.host_list)
}

/// Smart Connect: queries `server` for `host_id`, attempts direct TCP + E2E handshake within
/// [`DIRECT_CONNECT_TIMEOUT`] (400ms), and automatically falls back to `RelayBind` on timeout/failure.
pub async fn connect_smart(
    server: SocketAddr,
    host_id: &str,
    signing_key: &SigningKey,
) -> Result<(EncryptedStream<TcpStream>, ConnectTransport), ProtoError> {
    let lookup = lookup_hosts(server, host_id).await?;
    if !lookup.found {
        return Err(ProtoError::Io(io::Error::new(
            ErrorKind::NotFound,
            format!("host '{host_id}' not found on rendezvous server {server}"),
        )));
    }

    if let Some((enc, addr)) = try_direct_endpoints(&lookup.endpoints, signing_key).await {
        return Ok((enc, ConnectTransport::Direct(addr)));
    }

    let token = lookup.relay_token.ok_or_else(|| {
        ProtoError::Io(io::Error::new(
            ErrorKind::ConnectionRefused,
            "direct connection failed and server did not provide a relay token",
        ))
    })?;

    let mut relay_stream = TcpStream::connect(server).await?;
    configure_socket(&relay_stream)?;
    write_raw_frame(
        &mut relay_stream,
        PacketType::RelayBind,
        0,
        &RelayToken {
            session_token: token,
        }
        .encode(),
    )
    .await?;

    let enc = initiate_handshake(relay_stream, signing_key).await?;
    Ok((enc, ConnectTransport::Relay(server)))
}

async fn try_direct_endpoints(
    endpoints: &[String],
    signing_key: &SigningKey,
) -> Option<(EncryptedStream<TcpStream>, SocketAddr)> {
    let addrs: Vec<SocketAddr> = endpoints
        .iter()
        .filter_map(|ep| ep.parse::<SocketAddr>().ok())
        .collect();
    if addrs.is_empty() {
        return None;
    }

    let (tx, mut rx) = mpsc::channel(addrs.len());
    let mut handles = Vec::with_capacity(addrs.len());

    for addr in addrs {
        let key = signing_key.clone();
        let tx = tx.clone();
        handles.push(tokio::spawn(async move {
            let attempt = async {
                let stream = TcpStream::connect(addr).await?;
                configure_socket(&stream)?;
                initiate_handshake(stream, &key).await
            };
            if let Ok(Ok(enc)) = time::timeout(DIRECT_CONNECT_TIMEOUT, attempt).await {
                let _ = tx.send((enc, addr)).await;
            }
        }));
    }
    drop(tx);

    let winner = time::timeout(DIRECT_CONNECT_TIMEOUT, rx.recv())
        .await
        .ok()
        .flatten();

    for handle in handles {
        handle.abort();
    }

    winner
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use tokio::net::TcpListener;
    use yukon_proto::{accept_handshake, configure_socket, PacketType, ProtoError, SigningKey};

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
