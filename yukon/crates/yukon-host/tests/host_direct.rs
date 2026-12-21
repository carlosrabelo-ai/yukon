use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use tokio::net::{TcpListener, TcpStream};
use tokio::time::timeout;
use yukon_host::net::{run_direct_listener, HostState, VideoFramePacket, ViewerCommand};
use yukon_proto::{
    configure_socket, encode_hex, initiate_handshake, initiate_handshake_password,
    load_or_generate_keypair, HostAuthPolicy, KeyEvent, MouseMove, PacketType, SigningKey,
};

fn random_signing_key(label: &str) -> SigningKey {
    let dir = std::env::temp_dir().join(format!(
        "yukon_host_direct_test_{label}_{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    let key = load_or_generate_keypair(&dir, label).unwrap();
    let _ = std::fs::remove_dir_all(&dir);
    key
}

async fn wait_for_viewer_count(state: &HostState, expected: usize) {
    timeout(Duration::from_secs(2), async {
        while state.active_viewer_count() != expected {
            state.viewer_notify.notified().await;
        }
    })
    .await
    .expect("timed out waiting for expected active_viewers count");
}

#[tokio::test]
async fn test_direct_listener_authenticates_authorized_viewer() {
    let viewer_key = random_signing_key("auth_viewer");
    let mut allowed = HashSet::new();
    allowed.insert(viewer_key.verifying_key().to_bytes());

    let (state, mut cmd_rx) = HostState::new(allowed);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    let server_task = tokio::spawn(run_direct_listener(listener, Arc::clone(&state)));

    let sock = TcpStream::connect(addr).await.unwrap();
    configure_socket(&sock).unwrap();
    let mut client = initiate_handshake(sock, &viewer_key).await.unwrap();

    wait_for_viewer_count(&state, 1).await;

    // Initial join should request a keyframe automatically.
    let first_cmd = timeout(Duration::from_secs(1), cmd_rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(first_cmd, ViewerCommand::RequestKeyframe);

    // Host broadcasts a video keyframe; viewer receives it encrypted.
    state
        .video_tx
        .send(VideoFramePacket {
            is_keyframe: true,
            timestamp_us: 42_000,
            data: vec![0x00, 0x00, 0x00, 0x01, 0x67],
        })
        .unwrap();

    let (hdr, frame_bytes) = timeout(Duration::from_secs(1), client.recv_packet())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(hdr.msg_type, PacketType::VideoKeyframe);
    assert_eq!(hdr.timestamp_us, 42_000);
    assert_eq!(frame_bytes, vec![0x00, 0x00, 0x00, 0x01, 0x67]);

    // Viewer sends MouseMove and KeyEvent; host command channel receives them.
    let mv = MouseMove { x: 12345, y: 54321 };
    client
        .send_packet(PacketType::MouseMove, 10, &mv.encode())
        .await
        .unwrap();
    let key = KeyEvent {
        scancode: 0x001E,
        state: 1,
    };
    client
        .send_packet(PacketType::KeyEvent, 11, &key.encode())
        .await
        .unwrap();

    assert_eq!(
        timeout(Duration::from_secs(1), cmd_rx.recv())
            .await
            .unwrap()
            .unwrap(),
        ViewerCommand::MouseMove(mv)
    );
    assert_eq!(
        timeout(Duration::from_secs(1), cmd_rx.recv())
            .await
            .unwrap()
            .unwrap(),
        ViewerCommand::KeyEvent(key)
    );

    // Viewer sends Ping; host echoes Pong.
    client
        .send_packet(PacketType::Ping, 99, b"hb")
        .await
        .unwrap();
    let (pong_hdr, pong_body) = timeout(Duration::from_secs(1), client.recv_packet())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(pong_hdr.msg_type, PacketType::Pong);
    assert_eq!(pong_body, b"hb");

    drop(client);
    wait_for_viewer_count(&state, 0).await;
    server_task.abort();
}

#[tokio::test]
async fn test_direct_listener_rejects_unauthorized_viewer() {
    let allowed_key = random_signing_key("allowed_only");
    let intruder_key = random_signing_key("intruder");

    let mut allowed = HashSet::new();
    allowed.insert(allowed_key.verifying_key().to_bytes());

    let (state, _cmd_rx) = HostState::new(allowed);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    let server_task = tokio::spawn(run_direct_listener(listener, Arc::clone(&state)));

    let sock = TcpStream::connect(addr).await.unwrap();
    configure_socket(&sock).unwrap();
    let mut client = initiate_handshake(sock, &intruder_key).await.unwrap();

    // Host must close the connection immediately upon rejecting the unauthorized key.
    let recv_res = timeout(Duration::from_secs(1), client.recv_packet())
        .await
        .unwrap();
    assert!(recv_res.is_err());
    assert_eq!(state.active_viewer_count(), 0);

    server_task.abort();
}

#[tokio::test]
async fn test_active_viewers_counter_tracks_auth_lifecycle() {
    let v1_key = random_signing_key("v1");
    let v2_key = random_signing_key("v2");

    let mut allowed = HashSet::new();
    allowed.insert(v1_key.verifying_key().to_bytes());
    allowed.insert(v2_key.verifying_key().to_bytes());

    let (state, _cmd_rx) = HostState::new(allowed);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    let server_task = tokio::spawn(run_direct_listener(listener, Arc::clone(&state)));
    assert_eq!(state.active_viewer_count(), 0);

    let s1 = TcpStream::connect(addr).await.unwrap();
    let c1 = initiate_handshake(s1, &v1_key).await.unwrap();
    wait_for_viewer_count(&state, 1).await;

    let s2 = TcpStream::connect(addr).await.unwrap();
    let c2 = initiate_handshake(s2, &v2_key).await.unwrap();
    wait_for_viewer_count(&state, 2).await;

    drop(c1);
    wait_for_viewer_count(&state, 1).await;

    drop(c2);
    wait_for_viewer_count(&state, 0).await;

    server_task.abort();
}

#[tokio::test]
async fn test_direct_listener_authenticates_password_viewer_and_rejects_wrong_password() {
    let policy = HostAuthPolicy::password_only("lan-secret-123");
    let (state, mut cmd_rx) = HostState::with_policy_and_delay(policy, Duration::from_millis(20));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    let server_task = tokio::spawn(run_direct_listener(listener, Arc::clone(&state)));

    // Wrong password must be rejected and must not increment active_viewers.
    let bad_sock = TcpStream::connect(addr).await.unwrap();
    configure_socket(&bad_sock).unwrap();
    let mut bad_client = initiate_handshake_password(bad_sock, "wrong-password")
        .await
        .unwrap();
    let bad_recv = timeout(Duration::from_secs(1), bad_client.recv_packet())
        .await
        .unwrap();
    assert!(bad_recv.is_err());
    assert_eq!(state.active_viewer_count(), 0);

    // Correct password authenticates and streams encrypted video + input.
    let ok_sock = TcpStream::connect(addr).await.unwrap();
    configure_socket(&ok_sock).unwrap();
    let mut ok_client = initiate_handshake_password(ok_sock, "lan-secret-123")
        .await
        .unwrap();
    wait_for_viewer_count(&state, 1).await;

    let first_cmd = timeout(Duration::from_secs(1), cmd_rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(first_cmd, ViewerCommand::RequestKeyframe);

    state
        .video_tx
        .send(VideoFramePacket {
            is_keyframe: true,
            timestamp_us: 777,
            data: vec![0, 0, 0, 1, 0x67],
        })
        .unwrap();
    let (hdr, data) = timeout(Duration::from_secs(1), ok_client.recv_packet())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(hdr.msg_type, PacketType::VideoKeyframe);
    assert_eq!(data, vec![0, 0, 0, 1, 0x67]);

    drop(ok_client);
    wait_for_viewer_count(&state, 0).await;
    server_task.abort();
}

#[tokio::test]
async fn test_authorized_keys_hot_reloads_without_restart() {
    let dir = std::env::temp_dir().join(format!("yukon_host_hotreload_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let auth_path = dir.join("authorized_keys");
    std::fs::write(&auth_path, "# initially empty\n").unwrap();

    let viewer_key = random_signing_key("hot_reload_viewer");

    let (state, _cmd_rx) =
        HostState::with_policy_and_delay(HostAuthPolicy::key_file_only(&auth_path), Duration::ZERO);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server_task = tokio::spawn(run_direct_listener(listener, Arc::clone(&state)));

    // 1. Before adding the key, the viewer is rejected.
    let s1 = TcpStream::connect(addr).await.unwrap();
    let mut c1 = initiate_handshake(s1, &viewer_key).await.unwrap();
    let res1 = timeout(Duration::from_secs(1), c1.recv_packet())
        .await
        .unwrap();
    assert!(res1.is_err());
    assert_eq!(state.active_viewer_count(), 0);

    // 2. Append the viewer's public key to authorized_keys WITHOUT restarting the host.
    std::fs::write(
        &auth_path,
        format!(
            "{} hot-added-viewer\n",
            encode_hex(viewer_key.verifying_key().as_bytes())
        ),
    )
    .unwrap();

    // 3. Reconnecting now succeeds immediately.
    let s2 = TcpStream::connect(addr).await.unwrap();
    let mut c2 = initiate_handshake(s2, &viewer_key).await.unwrap();
    wait_for_viewer_count(&state, 1).await;

    c2.send_packet(PacketType::Ping, 1, b"ok").await.unwrap();
    let (hdr, body) = timeout(Duration::from_secs(1), c2.recv_packet())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(hdr.msg_type, PacketType::Pong);
    assert_eq!(body, b"ok");

    drop(c2);
    wait_for_viewer_count(&state, 0).await;
    server_task.abort();
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn test_disconnect_all_viewers_closes_active_session_and_keeps_host_accepting() {
    let policy = HostAuthPolicy::password_only("tray-stop-secret");
    let (state, _cmd_rx) = HostState::with_policy_and_delay(policy, Duration::ZERO);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    let server_task = tokio::spawn(run_direct_listener(listener, Arc::clone(&state)));

    // 1. Connect first viewer.
    let s1 = TcpStream::connect(addr).await.unwrap();
    configure_socket(&s1).unwrap();
    let mut c1 = initiate_handshake_password(s1, "tray-stop-secret")
        .await
        .unwrap();
    wait_for_viewer_count(&state, 1).await;

    // 2. Simulate desktop sharing indicator stop: disconnect active viewers without stopping host.
    state.disconnect_all_viewers();
    let eof_res = timeout(Duration::from_secs(1), c1.recv_packet())
        .await
        .unwrap();
    assert!(eof_res.is_err());
    wait_for_viewer_count(&state, 0).await;

    // 3. Host listener remains online and accepts a subsequent viewer connection.
    let s2 = TcpStream::connect(addr).await.unwrap();
    configure_socket(&s2).unwrap();
    let mut c2 = initiate_handshake_password(s2, "tray-stop-secret")
        .await
        .unwrap();
    wait_for_viewer_count(&state, 1).await;

    c2.send_packet(PacketType::Ping, 9, b"again").await.unwrap();
    let (hdr, body) = timeout(Duration::from_secs(1), c2.recv_packet())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(hdr.msg_type, PacketType::Pong);
    assert_eq!(body, b"again");

    drop(c2);
    wait_for_viewer_count(&state, 0).await;
    server_task.abort();
}
