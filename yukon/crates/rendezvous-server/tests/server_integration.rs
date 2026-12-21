use std::collections::HashSet;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use proto::{
    accept_handshake, complete_initiator_handshake, configure_socket, initiate_handshake,
    read_raw_frame, write_raw_frame, AuthChallenge, LookupHost, LookupResult, PacketType,
    RegisterHost, RelayToken, SigningKey,
};
use rendezvous_server::server::{run_server_with_config, HeartbeatConfig};
use rendezvous_server::state::ServerState;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;
use tokio::time;

fn test_key(seed: u8) -> SigningKey {
    SigningKey::from_bytes(&[seed; 32])
}

async fn spawn_server(
    authorized_hosts: Option<HashSet<[u8; 32]>>,
    heartbeat: HeartbeatConfig,
) -> (SocketAddr, Arc<ServerState>, JoinHandle<()>) {
    let state = ServerState::new(authorized_hosts);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server_state = Arc::clone(&state);
    let task = tokio::spawn(async move {
        let _ = run_server_with_config(listener, server_state, heartbeat).await;
    });
    (addr, state, task)
}

async fn register_raw_host(
    addr: SocketAddr,
    host_id: &str,
    local_port: u16,
    endpoints: Vec<String>,
) -> TcpStream {
    let mut stream = TcpStream::connect(addr).await.unwrap();
    configure_socket(&stream).unwrap();
    let reg = RegisterHost {
        host_id: host_id.to_owned(),
        local_port,
        endpoints,
    };
    write_raw_frame(
        &mut stream,
        PacketType::RegisterHost,
        0,
        &reg.encode().unwrap(),
    )
    .await
    .unwrap();
    let (hdr, _) = read_raw_frame(&mut stream).await.unwrap();
    assert_eq!(hdr.msg_type, PacketType::Pong);
    stream
}

async fn lookup(addr: SocketAddr, host_id: &str) -> LookupResult {
    let mut stream = TcpStream::connect(addr).await.unwrap();
    configure_socket(&stream).unwrap();
    let req = LookupHost {
        host_id: host_id.to_owned(),
    };
    write_raw_frame(
        &mut stream,
        PacketType::LookupHost,
        0,
        &req.encode().unwrap(),
    )
    .await
    .unwrap();
    let (hdr, body) = read_raw_frame(&mut stream).await.unwrap();
    assert_eq!(hdr.msg_type, PacketType::LookupResult);
    LookupResult::decode(&body).unwrap()
}

#[tokio::test]
async fn test_register_lookup_and_list_hosts() {
    let (addr, _state, server_task) = spawn_server(None, HeartbeatConfig::default()).await;

    let _host_b = register_raw_host(addr, "work-b", 21118, vec!["10.8.0.2".into()]).await;
    let _host_a = register_raw_host(addr, "work-a", 21119, vec!["192.168.1.50".into()]).await;

    let listed = lookup(addr, "").await;
    assert!(listed.found);
    assert_eq!(listed.host_list, vec!["work-a", "work-b"]);
    assert!(listed.relay_token.is_none());

    let found = lookup(addr, "work-a").await;
    assert!(found.found);
    assert!(found.endpoints.contains(&"192.168.1.50:21119".to_owned()));
    assert!(found.relay_token.is_some());

    let missing = lookup(addr, "nonexistent").await;
    assert!(!missing.found);
    assert!(missing.endpoints.is_empty());
    assert!(missing.relay_token.is_none());

    server_task.abort();
}

#[tokio::test]
async fn test_auth_hosts_rejects_unauthorized_host() {
    let allowed_key = test_key(0x10);
    let rogue_key = test_key(0x20);

    let mut allowed = HashSet::new();
    allowed.insert(allowed_key.verifying_key().to_bytes());

    let (addr, state, server_task) = spawn_server(Some(allowed), HeartbeatConfig::default()).await;

    // Rogue host attempts registration and fails Ed25519 allowlist check.
    let mut rogue = TcpStream::connect(addr).await.unwrap();
    write_raw_frame(
        &mut rogue,
        PacketType::RegisterHost,
        0,
        &RegisterHost {
            host_id: "rogue-host".into(),
            local_port: 21118,
            endpoints: vec!["10.0.0.66".into()],
        }
        .encode()
        .unwrap(),
    )
    .await
    .unwrap();
    let (hdr, body) = read_raw_frame(&mut rogue).await.unwrap();
    assert_eq!(hdr.msg_type, PacketType::AuthChallenge);
    let challenge = AuthChallenge::decode(&body).unwrap();
    let mut rogue_enc = complete_initiator_handshake(rogue, challenge, &rogue_key)
        .await
        .unwrap();
    assert!(rogue_enc.recv_packet().await.is_err());
    assert!(state.list_host_ids().is_empty());

    // Allowed host passes Ed25519 handshake and becomes discoverable.
    let mut trusted = TcpStream::connect(addr).await.unwrap();
    write_raw_frame(
        &mut trusted,
        PacketType::RegisterHost,
        0,
        &RegisterHost {
            host_id: "trusted-host".into(),
            local_port: 21118,
            endpoints: vec!["10.0.0.10".into()],
        }
        .encode()
        .unwrap(),
    )
    .await
    .unwrap();
    let (hdr, body) = read_raw_frame(&mut trusted).await.unwrap();
    assert_eq!(hdr.msg_type, PacketType::AuthChallenge);
    let challenge = AuthChallenge::decode(&body).unwrap();
    let mut trusted_enc = complete_initiator_handshake(trusted, challenge, &allowed_key)
        .await
        .unwrap();
    let (ack_hdr, _) = trusted_enc.recv_packet().await.unwrap();
    assert_eq!(ack_hdr.msg_type, PacketType::Pong);

    let listed = lookup(addr, "").await;
    assert_eq!(listed.host_list, vec!["trusted-host"]);

    server_task.abort();
}

#[tokio::test]
async fn test_relay_copy_bidirectional_bridges_bytes() {
    let (addr, _state, server_task) = spawn_server(None, HeartbeatConfig::default()).await;

    let mut host_ctrl = register_raw_host(addr, "relay-target", 21118, vec![]).await;

    // 1. Viewer looks up host and receives a 16-byte relay token.
    let res = lookup(addr, "relay-target").await;
    assert!(res.found);
    let token = res.relay_token.expect("expected 16-byte relay token");

    // 2. Viewer opens a relay data connection and sends RelayBind(token).
    let mut viewer_relay = TcpStream::connect(addr).await.unwrap();
    configure_socket(&viewer_relay).unwrap();
    write_raw_frame(
        &mut viewer_relay,
        PacketType::RelayBind,
        0,
        &RelayToken {
            session_token: token,
        }
        .encode(),
    )
    .await
    .unwrap();

    // 3. Server forwards RelayRequest(token) to the target host's control channel.
    let (req_hdr, req_body) = read_raw_frame(&mut host_ctrl).await.unwrap();
    assert_eq!(req_hdr.msg_type, PacketType::RelayRequest);
    let requested = RelayToken::decode(&req_body).unwrap();
    assert_eq!(requested.session_token, token);

    // 4. Host opens a fresh TCP connection and binds the same token.
    let mut host_relay = TcpStream::connect(addr).await.unwrap();
    configure_socket(&host_relay).unwrap();
    write_raw_frame(
        &mut host_relay,
        PacketType::RelayBind,
        0,
        &RelayToken {
            session_token: token,
        }
        .encode(),
    )
    .await
    .unwrap();

    // 5. Verify raw bidirectional bridging AND full E2E encrypted handshake over the blind relay.
    let viewer_key = test_key(0x55);
    let viewer_pub = viewer_key.verifying_key().to_bytes();
    let mut allowed_viewers = HashSet::new();
    allowed_viewers.insert(viewer_pub);

    let host_side = tokio::spawn(async move {
        let (mut enc, peer_pub) = accept_handshake(host_relay, Some(&allowed_viewers))
            .await
            .unwrap();
        assert_eq!(peer_pub, viewer_pub);

        let (hdr, msg) = enc.recv_packet().await.unwrap();
        assert_eq!(hdr.msg_type, PacketType::Ping);
        assert_eq!(msg, b"viewer-to-host-e2e");

        enc.send_packet(PacketType::Pong, 42, b"host-to-viewer-e2e")
            .await
            .unwrap();

        // Also bridge raw trailing bytes after inner unwrap to verify pure byte copy.
        let mut raw = enc.into_inner();
        raw.write_all(b"RAW_PONG").await.unwrap();
        raw.flush().await.unwrap();
        let mut buf = [0u8; 8];
        raw.read_exact(&mut buf).await.unwrap();
        assert_eq!(&buf, b"RAW_PING");
    });

    let mut viewer_enc = initiate_handshake(viewer_relay, &viewer_key).await.unwrap();
    viewer_enc
        .send_packet(PacketType::Ping, 7, b"viewer-to-host-e2e")
        .await
        .unwrap();
    let (hdr, reply) = viewer_enc.recv_packet().await.unwrap();
    assert_eq!(hdr.msg_type, PacketType::Pong);
    assert_eq!(hdr.timestamp_us, 42);
    assert_eq!(reply, b"host-to-viewer-e2e");

    let mut raw = viewer_enc.into_inner();
    let mut buf = [0u8; 8];
    raw.read_exact(&mut buf).await.unwrap();
    assert_eq!(&buf, b"RAW_PONG");
    raw.write_all(b"RAW_PING").await.unwrap();
    raw.flush().await.unwrap();

    host_side.await.unwrap();
    server_task.abort();
}

#[tokio::test]
async fn test_disconnected_host_evicted_from_registry() {
    let (addr, _state, server_task) = spawn_server(None, HeartbeatConfig::default()).await;

    let host_ctrl = register_raw_host(addr, "ephemeral-pc", 21118, vec!["10.0.0.5".into()]).await;
    assert_eq!(lookup(addr, "").await.host_list, vec!["ephemeral-pc"]);

    // Close the host's TCP control connection and confirm registry eviction.
    drop(host_ctrl);

    let mut evicted = false;
    for _ in 0..40 {
        if lookup(addr, "").await.host_list.is_empty() {
            evicted = true;
            break;
        }
        time::sleep(Duration::from_millis(10)).await;
    }
    assert!(evicted, "disconnected host should be evicted from registry");

    let miss = lookup(addr, "ephemeral-pc").await;
    assert!(!miss.found);

    server_task.abort();
}
