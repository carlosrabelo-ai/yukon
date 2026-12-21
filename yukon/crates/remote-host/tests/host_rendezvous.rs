use std::collections::HashSet;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use proto::{
    configure_socket, initiate_handshake, read_raw_frame, write_raw_frame, LookupHost,
    LookupResult, MouseMove, PacketType, RelayToken, SigningKey,
};
use remote_host::config::RendezvousConfig;
use remote_host::net::{run_direct_listener, HostState, VideoFramePacket, ViewerCommand};
use remote_host::rendezvous::{run_rendezvous_loop_with_backoff, ExponentialBackoff};
use rendezvous_server::server::{run_server_with_config, HeartbeatConfig};
use rendezvous_server::state::ServerState;
use tokio::net::{TcpListener, TcpStream};
use tokio::time;

fn test_key(seed: u8) -> SigningKey {
    SigningKey::from_bytes(&[seed; 32])
}

async fn lookup_host(server_addr: SocketAddr, host_id: &str) -> LookupResult {
    let mut stream = TcpStream::connect(server_addr).await.unwrap();
    configure_socket(&stream).unwrap();
    write_raw_frame(
        &mut stream,
        PacketType::LookupHost,
        0,
        &LookupHost {
            host_id: host_id.to_owned(),
        }
        .encode()
        .unwrap(),
    )
    .await
    .unwrap();
    let (hdr, body) = read_raw_frame(&mut stream).await.unwrap();
    assert_eq!(hdr.msg_type, PacketType::LookupResult);
    LookupResult::decode(&body).unwrap()
}

async fn wait_for_host_registered(server_addr: SocketAddr, host_id: &str) -> LookupResult {
    for _ in 0..50 {
        let res = lookup_host(server_addr, host_id).await;
        if res.found {
            return res;
        }
        time::sleep(Duration::from_millis(20)).await;
    }
    panic!("host '{host_id}' did not register on rendezvous server in time");
}

#[tokio::test]
async fn test_direct_session_survives_rendezvous_disconnect() {
    // 1. Start rendezvous server.
    let rdv_state = ServerState::new(None);
    let rdv_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let rdv_addr = rdv_listener.local_addr().unwrap();
    let rdv_task = tokio::spawn(async move {
        let _ = run_server_with_config(rdv_listener, rdv_state, HeartbeatConfig::default()).await;
    });

    // 2. Start dual-mode remote-host (direct listener + outbound rendezvous client).
    let viewer_key = test_key(0x11);
    let host_key = test_key(0x22);
    let mut allowed_viewers = HashSet::new();
    allowed_viewers.insert(viewer_key.verifying_key().to_bytes());

    let (host_state, mut cmd_rx) = HostState::new(allowed_viewers);
    let direct_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let direct_addr = direct_listener.local_addr().unwrap();

    let direct_task = tokio::spawn(run_direct_listener(
        direct_listener,
        Arc::clone(&host_state),
    ));
    let rdv_client_task = tokio::spawn(run_rendezvous_loop_with_backoff(
        RendezvousConfig {
            server: rdv_addr,
            host_id: "dual-pc".into(),
        },
        direct_addr,
        host_key,
        Arc::clone(&host_state),
        ExponentialBackoff::new(Duration::from_millis(25), Duration::from_millis(100)),
    ));

    let _ = wait_for_host_registered(rdv_addr, "dual-pc").await;

    // 3. Connect an authenticated direct viewer.
    let sock = TcpStream::connect(direct_addr).await.unwrap();
    configure_socket(&sock).unwrap();
    let mut direct_viewer = initiate_handshake(sock, &viewer_key).await.unwrap();

    for _ in 0..30 {
        if host_state.active_viewer_count() == 1 {
            break;
        }
        time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(host_state.active_viewer_count(), 1);
    // Drain initial keyframe request generated upon viewer authentication.
    let _ = time::timeout(Duration::from_secs(1), cmd_rx.recv())
        .await
        .unwrap();

    // 4. Kill the rendezvous server to force outbound disconnect and backoff retries.
    rdv_task.abort();
    time::sleep(Duration::from_millis(80)).await;

    // 5. Direct viewer session must remain completely intact (video out + input in).
    assert_eq!(host_state.active_viewer_count(), 1);

    host_state
        .video_tx
        .send(VideoFramePacket {
            is_keyframe: false,
            timestamp_us: 9001,
            data: vec![0, 0, 0, 1, 0x41, 0x9A],
        })
        .unwrap();
    let (hdr, body) = time::timeout(Duration::from_secs(1), direct_viewer.recv_packet())
        .await
        .expect("direct viewer should continue receiving video after rendezvous outage")
        .unwrap();
    assert_eq!(hdr.msg_type, PacketType::VideoDelta);
    assert_eq!(hdr.timestamp_us, 9001);
    assert_eq!(body, vec![0, 0, 0, 1, 0x41, 0x9A]);

    let move_evt = MouseMove { x: 12345, y: 54321 };
    direct_viewer
        .send_packet(PacketType::MouseMove, 0, &move_evt.encode())
        .await
        .unwrap();
    let cmd = time::timeout(Duration::from_secs(1), cmd_rx.recv())
        .await
        .expect("host should continue receiving direct viewer input")
        .unwrap();
    assert_eq!(cmd, ViewerCommand::MouseMove(move_evt));

    rdv_client_task.abort();
    direct_task.abort();
}

#[tokio::test]
async fn test_relay_request_spawns_authenticated_session() {
    // 1. Start rendezvous server with --auth-hosts enabled.
    let host_key = test_key(0x33);
    let mut allowed_hosts = HashSet::new();
    allowed_hosts.insert(host_key.verifying_key().to_bytes());

    let rdv_state = ServerState::new(Some(allowed_hosts));
    let rdv_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let rdv_addr = rdv_listener.local_addr().unwrap();
    let rdv_task = tokio::spawn(async move {
        let _ = run_server_with_config(rdv_listener, rdv_state, HeartbeatConfig::default()).await;
    });

    // 2. Start remote-host outbound rendezvous client.
    let viewer_key = test_key(0x44);
    let intruder_key = test_key(0x99);
    let mut allowed_viewers = HashSet::new();
    allowed_viewers.insert(viewer_key.verifying_key().to_bytes());

    let (host_state, mut cmd_rx) = HostState::new(allowed_viewers);
    let listen_addr: SocketAddr = "127.0.0.1:21118".parse().unwrap();

    let rdv_client_task = tokio::spawn(run_rendezvous_loop_with_backoff(
        RendezvousConfig {
            server: rdv_addr,
            host_id: "relay-host".into(),
        },
        listen_addr,
        host_key,
        Arc::clone(&host_state),
        ExponentialBackoff::new(Duration::from_millis(20), Duration::from_millis(100)),
    ));

    // 3. Authorized viewer obtains relay token and binds via zero-copy relay.
    let lookup = wait_for_host_registered(rdv_addr, "relay-host").await;
    let token = lookup.relay_token.expect("expected 16-byte relay token");

    let mut relay_sock = TcpStream::connect(rdv_addr).await.unwrap();
    configure_socket(&relay_sock).unwrap();
    write_raw_frame(
        &mut relay_sock,
        PacketType::RelayBind,
        0,
        &RelayToken {
            session_token: token,
        }
        .encode(),
    )
    .await
    .unwrap();

    let mut viewer_enc = time::timeout(
        Duration::from_secs(2),
        initiate_handshake(relay_sock, &viewer_key),
    )
    .await
    .expect("E2E handshake over relay should succeed")
    .unwrap();

    for _ in 0..30 {
        if host_state.active_viewer_count() == 1 {
            break;
        }
        time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(host_state.active_viewer_count(), 1);
    let _ = time::timeout(Duration::from_secs(1), cmd_rx.recv())
        .await
        .unwrap();

    // Verify encrypted video frame and mouse input flow cleanly across the blind relay.
    host_state
        .video_tx
        .send(VideoFramePacket {
            is_keyframe: true,
            timestamp_us: 4242,
            data: vec![0, 0, 0, 1, 0x67, 0x42],
        })
        .unwrap();
    let (hdr, body) = time::timeout(Duration::from_secs(1), viewer_enc.recv_packet())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(hdr.msg_type, PacketType::VideoKeyframe);
    assert_eq!(hdr.timestamp_us, 4242);
    assert_eq!(body, vec![0, 0, 0, 1, 0x67, 0x42]);

    let move_evt = MouseMove { x: 1000, y: 2000 };
    viewer_enc
        .send_packet(PacketType::MouseMove, 0, &move_evt.encode())
        .await
        .unwrap();
    let cmd = time::timeout(Duration::from_secs(1), cmd_rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(cmd, ViewerCommand::MouseMove(move_evt));

    drop(viewer_enc);
    for _ in 0..30 {
        if host_state.active_viewer_count() == 0 {
            break;
        }
        time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(host_state.active_viewer_count(), 0);

    // 4. Unauthorized viewer over relay is rejected by the host's E2E authorized_keys check.
    let lookup2 = lookup_host(rdv_addr, "relay-host").await;
    let token2 = lookup2.relay_token.unwrap();
    let mut rogue_sock = TcpStream::connect(rdv_addr).await.unwrap();
    configure_socket(&rogue_sock).unwrap();
    write_raw_frame(
        &mut rogue_sock,
        PacketType::RelayBind,
        0,
        &RelayToken {
            session_token: token2,
        }
        .encode(),
    )
    .await
    .unwrap();
    let mut rogue_enc = time::timeout(
        Duration::from_secs(2),
        initiate_handshake(rogue_sock, &intruder_key),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(rogue_enc.recv_packet().await.is_err());
    assert_eq!(host_state.active_viewer_count(), 0);

    rdv_client_task.abort();
    rdv_task.abort();
}
