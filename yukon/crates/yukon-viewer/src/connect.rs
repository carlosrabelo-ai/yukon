use std::io::{self, ErrorKind};
use std::net::SocketAddr;
use std::time::Duration;

use tokio::net::TcpStream;
use tokio::sync::mpsc;
use tokio::time;
use yukon_proto::{
    complete_initiator_handshake, complete_initiator_password_handshake, configure_socket,
    read_auth_challenge, read_raw_frame, write_raw_frame, AuthChallenge, EncryptedStream,
    LookupHost, LookupResult, PacketType, ProtoError, RelayToken, SigningKey,
};

use crate::config::ViewerAuth;

/// Strict direct TCP connection timeout before Smart Connect falls back to relay.
pub const DIRECT_CONNECT_TIMEOUT: Duration = Duration::from_millis(400);

/// Indicates which transport path Smart Connect established.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnectTransport {
    Direct(SocketAddr),
    Relay(SocketAddr),
}

async fn authenticate_with_challenge<F>(
    stream: TcpStream,
    challenge: AuthChallenge,
    auth: &ViewerAuth,
    prompt_fn: &mut F,
) -> Result<EncryptedStream<TcpStream>, ProtoError>
where
    F: FnMut(&str) -> io::Result<String>,
{
    match auth {
        ViewerAuth::Ed25519(key) => {
            if !challenge.supports_ed25519() {
                return Err(ProtoError::Io(io::Error::new(
                    ErrorKind::PermissionDenied,
                    "host does not accept SSH/Ed25519 key authentication (use --password or --password-prompt)",
                )));
            }
            complete_initiator_handshake(stream, challenge, key).await
        }
        ViewerAuth::Password(maybe_pw) => {
            if !challenge.supports_password() {
                return Err(ProtoError::Io(io::Error::new(
                    ErrorKind::PermissionDenied,
                    "host does not accept password authentication; pass -i <path> or configure ~/.ssh/id_ed25519",
                )));
            }
            let password = match maybe_pw {
                Some(pw) => pw.clone(),
                None => prompt_fn("Host password: ")?,
            };
            complete_initiator_password_handshake(stream, challenge, &password).await
        }
        ViewerAuth::Auto { ssh_key } => {
            if challenge.supports_ed25519() {
                if let Some(key) = ssh_key {
                    return complete_initiator_handshake(stream, challenge, key).await;
                }
            }
            if challenge.supports_password() {
                let password = prompt_fn("Host password: ")?;
                return complete_initiator_password_handshake(stream, challenge, &password).await;
            }
            Err(ProtoError::Io(io::Error::new(
                ErrorKind::PermissionDenied,
                "host requires SSH key authentication; pass -i <path> or create ~/.ssh/id_ed25519",
            )))
        }
    }
}

/// Opens a direct TCP connection (`TCP_NODELAY = true`) and completes the E2E handshake using `auth`.
pub async fn connect_direct_with_auth<F>(
    addr: SocketAddr,
    auth: &ViewerAuth,
    prompt_fn: &mut F,
) -> Result<EncryptedStream<TcpStream>, ProtoError>
where
    F: FnMut(&str) -> io::Result<String>,
{
    let mut stream = TcpStream::connect(addr).await?;
    configure_socket(&stream)?;
    let challenge = read_auth_challenge(&mut stream).await?;
    authenticate_with_challenge(stream, challenge, auth, prompt_fn).await
}

/// Opens a direct TCP connection (`TCP_NODELAY = true`) and completes the Ed25519 E2E handshake.
pub async fn connect_direct(
    addr: SocketAddr,
    signing_key: &SigningKey,
) -> Result<EncryptedStream<TcpStream>, ProtoError> {
    let auth = ViewerAuth::Ed25519(signing_key.clone());
    let mut unused_prompt = |_: &str| -> io::Result<String> {
        Err(io::Error::new(ErrorKind::Unsupported, "unexpected prompt"))
    };
    connect_direct_with_auth(addr, &auth, &mut unused_prompt).await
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

/// Smart Connect with dual authentication: probes direct TCP + `AuthChallenge` within
/// [`DIRECT_CONNECT_TIMEOUT`] (400ms), falls back to `RelayBind`, then negotiates `auth`.
pub async fn connect_smart_with_auth<F>(
    server: SocketAddr,
    host_id: &str,
    auth: &ViewerAuth,
    prompt_fn: &mut F,
) -> Result<(EncryptedStream<TcpStream>, ConnectTransport), ProtoError>
where
    F: FnMut(&str) -> io::Result<String>,
{
    let lookup = lookup_hosts(server, host_id).await?;
    if !lookup.found {
        return Err(ProtoError::Io(io::Error::new(
            ErrorKind::NotFound,
            format!("host '{host_id}' not found on rendezvous server {server}"),
        )));
    }

    if let Some((stream, challenge, addr)) = probe_direct_endpoints(&lookup.endpoints).await {
        let enc = authenticate_with_challenge(stream, challenge, auth, prompt_fn).await?;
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

    let challenge = read_auth_challenge(&mut relay_stream).await?;
    let enc = authenticate_with_challenge(relay_stream, challenge, auth, prompt_fn).await?;
    Ok((enc, ConnectTransport::Relay(server)))
}

/// Smart Connect: queries `server` for `host_id`, attempts direct TCP + E2E handshake within
/// [`DIRECT_CONNECT_TIMEOUT`] (400ms), and automatically falls back to `RelayBind` on timeout/failure.
pub async fn connect_smart(
    server: SocketAddr,
    host_id: &str,
    signing_key: &SigningKey,
) -> Result<(EncryptedStream<TcpStream>, ConnectTransport), ProtoError> {
    let auth = ViewerAuth::Ed25519(signing_key.clone());
    let mut unused_prompt = |_: &str| -> io::Result<String> {
        Err(io::Error::new(ErrorKind::Unsupported, "unexpected prompt"))
    };
    connect_smart_with_auth(server, host_id, &auth, &mut unused_prompt).await
}

async fn probe_direct_endpoints(
    endpoints: &[String],
) -> Option<(TcpStream, AuthChallenge, SocketAddr)> {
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
        let tx = tx.clone();
        handles.push(tokio::spawn(async move {
            let attempt = async {
                let mut stream = TcpStream::connect(addr).await?;
                configure_socket(&stream)?;
                let challenge = read_auth_challenge(&mut stream).await?;
                Ok::<_, ProtoError>((stream, challenge))
            };
            if let Ok(Ok((stream, challenge))) =
                time::timeout(DIRECT_CONNECT_TIMEOUT, attempt).await
            {
                let _ = tx.send((stream, challenge, addr)).await;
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
    use std::io;
    use std::time::Duration;

    use tokio::net::TcpListener;
    use yukon_proto::{
        accept_handshake, accept_handshake_with_policy, configure_socket, HostAuthPolicy,
        PacketType, PeerIdentity, ProtoError, SigningKey,
    };

    use super::{connect_direct, connect_direct_with_auth};
    use crate::config::ViewerAuth;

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

    #[tokio::test]
    async fn test_connect_direct_auto_prompts_password_when_host_password_only() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let policy = HostAuthPolicy::password_only("prompt-pass");

        let host_task = tokio::spawn(async move {
            let (sock, _) = listener.accept().await.unwrap();
            let (mut enc, id) = accept_handshake_with_policy(sock, &policy, Duration::ZERO)
                .await
                .unwrap();
            assert_eq!(id, PeerIdentity::Password);
            let (hdr, body) = enc.recv_packet().await.unwrap();
            assert_eq!(hdr.msg_type, PacketType::Ping);
            assert_eq!(body, b"hi");
        });

        let auth = ViewerAuth::Auto { ssh_key: None };
        let mut prompt_calls = 0usize;
        let mut fake_prompt = |_: &str| -> io::Result<String> {
            prompt_calls += 1;
            Ok("prompt-pass".to_owned())
        };

        let mut enc = connect_direct_with_auth(addr, &auth, &mut fake_prompt)
            .await
            .unwrap();
        assert_eq!(prompt_calls, 1);
        enc.send_packet(PacketType::Ping, 1, b"hi").await.unwrap();
        host_task.await.unwrap();
    }
}
