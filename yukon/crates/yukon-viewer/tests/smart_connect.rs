use std::collections::HashSet;
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::net::TcpListener;
use tokio::time;
use yukon_host::config::RendezvousConfig;
use yukon_host::net::{run_direct_listener, HostState, VideoFramePacket, ViewerCommand};
use yukon_host::rendezvous::{run_rendezvous_loop_with_backoff, ExponentialBackoff};
use yukon_proto::{HostAuthPolicy, MouseMove, PacketType, SigningKey};
use yukon_server::server::{run_server_with_config, HeartbeatConfig};
use yukon_server::state::ServerState;
use yukon_viewer::config::ViewerAuth;
use yukon_viewer::connect::{
    connect_smart, connect_smart_with_auth, list_online_hosts, ConnectTransport,
};

fn test_key(seed: u8) -> SigningKey {
    SigningKey::from_bytes(&[seed; 32])
}

async fn wait_for_host_online(server: std::net::SocketAddr, host_id: &str) {
    for _ in 0..50 {
        if let Ok(list) = list_online_hosts(server).await {
            if list.iter().any(|id| id == host_id) {
                return;
            }
        }
        time::sleep(Duration::from_millis(20)).await;
    }
    panic!("host '{host_id}' did not appear online on {server}");
}

#[tokio::test]
async fn test_smart_connect_falls_back_to_relay_after_400ms() {
    // 1. Start rendezvous server.
    let rdv_state = ServerState::new(None);
    let rdv_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let rdv_addr = rdv_listener.local_addr().unwrap();
    let rdv_task = tokio::spawn(async move {
        let _ = run_server_with_config(rdv_listener, rdv_state, HeartbeatConfig::default()).await;
    });

    // 2. Bind a blackhole TCP listener on the advertised direct port (accepts TCP but never
    //    responds with AuthChallenge), forcing a deterministic 400ms direct timeout.
    let blackhole_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let blackhole_addr = blackhole_listener.local_addr().unwrap();
    let blackhole_task = tokio::spawn(async move {
        let mut held = Vec::new();
        while let Ok((sock, _)) = blackhole_listener.accept().await {
            held.push(sock);
        }
    });

    // 3. Start yukon-host outbound rendezvous client advertising `blackhole_addr`.
    let viewer_key = test_key(0x71);
    let host_key = test_key(0x72);
    let mut allowed_viewers = HashSet::new();
    allowed_viewers.insert(viewer_key.verifying_key().to_bytes());

    let (host_state, mut cmd_rx) = HostState::new(allowed_viewers);
    let rdv_client_task = tokio::spawn(run_rendezvous_loop_with_backoff(
        RendezvousConfig {
            server: rdv_addr,
            host_id: "nat-pc".into(),
        },
        blackhole_addr,
        host_key.clone(),
        Arc::clone(&host_state),
        ExponentialBackoff::new(Duration::from_millis(20), Duration::from_millis(100)),
    ));

    wait_for_host_online(rdv_addr, "nat-pc").await;

    // 4. Smart Connect must time out on the direct attempt after ~400ms and fall back to relay.
    let started = Instant::now();
    let (mut viewer_enc, transport) = connect_smart(rdv_addr, "nat-pc", &viewer_key)
        .await
        .expect("Smart Connect should succeed via relay fallback");
    let elapsed = started.elapsed();

    assert_eq!(transport, ConnectTransport::Relay(rdv_addr));
    assert!(
        elapsed >= Duration::from_millis(380),
        "expected >=380ms direct timeout before relay fallback, got {elapsed:?}"
    );
    assert!(
        elapsed < Duration::from_secs(3),
        "relay fallback took too long: {elapsed:?}"
    );

    // 5. Verify full E2E encrypted video + input across the relayed session.
    let _ = time::timeout(Duration::from_secs(1), cmd_rx.recv())
        .await
        .unwrap();
    host_state
        .video_tx
        .send(VideoFramePacket {
            is_keyframe: true,
            timestamp_us: 1337,
            data: vec![0, 0, 0, 1, 0x65],
        })
        .unwrap();
    let (hdr, body) = time::timeout(Duration::from_secs(1), viewer_enc.recv_packet())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(hdr.msg_type, PacketType::VideoKeyframe);
    assert_eq!(hdr.timestamp_us, 1337);
    assert_eq!(body, vec![0, 0, 0, 1, 0x65]);

    let mm = MouseMove { x: 2048, y: 4096 };
    viewer_enc
        .send_packet(PacketType::MouseMove, 0, &mm.encode())
        .await
        .unwrap();
    let cmd = time::timeout(Duration::from_secs(1), cmd_rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(cmd, ViewerCommand::MouseMove(mm));

    // 6. Also verify Smart Connect prefers direct TCP when the host is directly reachable.
    let direct_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let direct_addr = direct_listener.local_addr().unwrap();
    let direct_task = tokio::spawn(run_direct_listener(
        direct_listener,
        Arc::clone(&host_state),
    ));
    let rdv_direct_client = tokio::spawn(run_rendezvous_loop_with_backoff(
        RendezvousConfig {
            server: rdv_addr,
            host_id: "lan-pc".into(),
        },
        direct_addr,
        host_key,
        Arc::clone(&host_state),
        ExponentialBackoff::new(Duration::from_millis(20), Duration::from_millis(100)),
    ));
    wait_for_host_online(rdv_addr, "lan-pc").await;

    let (_enc_direct, direct_transport) = connect_smart(rdv_addr, "lan-pc", &viewer_key)
        .await
        .expect("Smart Connect should succeed directly on LAN");
    assert_eq!(direct_transport, ConnectTransport::Direct(direct_addr));

    rdv_direct_client.abort();
    direct_task.abort();
    rdv_client_task.abort();
    blackhole_task.abort();
    rdv_task.abort();
}

#[tokio::test]
async fn test_viewer_list_prints_online_hosts() {
    let rdv_state = ServerState::new(None);
    let rdv_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let rdv_addr = rdv_listener.local_addr().unwrap();
    let rdv_task = tokio::spawn(async move {
        let _ = run_server_with_config(rdv_listener, rdv_state, HeartbeatConfig::default()).await;
    });

    let (host_state, _cmd_rx) = HostState::new(HashSet::new());
    let listen_addr: std::net::SocketAddr = "127.0.0.1:21118".parse().unwrap();

    let h1 = tokio::spawn(run_rendezvous_loop_with_backoff(
        RendezvousConfig {
            server: rdv_addr,
            host_id: "zeta-pc".into(),
        },
        listen_addr,
        test_key(0x81),
        Arc::clone(&host_state),
        ExponentialBackoff::new(Duration::from_millis(20), Duration::from_millis(100)),
    ));
    let h2 = tokio::spawn(run_rendezvous_loop_with_backoff(
        RendezvousConfig {
            server: rdv_addr,
            host_id: "alpha-pc".into(),
        },
        listen_addr,
        test_key(0x82),
        Arc::clone(&host_state),
        ExponentialBackoff::new(Duration::from_millis(20), Duration::from_millis(100)),
    ));

    wait_for_host_online(rdv_addr, "alpha-pc").await;
    wait_for_host_online(rdv_addr, "zeta-pc").await;

    let bin = env!("CARGO_BIN_EXE_yukon-viewer");
    let srv_arg = rdv_addr.to_string();
    let output = tokio::task::spawn_blocking(move || {
        Command::new(bin)
            .args(["--server", &srv_arg, "--list"])
            .output()
            .expect("failed to execute yukon-viewer --list")
    })
    .await
    .unwrap();

    assert!(
        output.status.success(),
        "yukon-viewer --list failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "alpha-pc\nzeta-pc\n"
    );

    h1.abort();
    h2.abort();
    rdv_task.abort();
}

#[tokio::test]
async fn test_smart_connect_authenticates_with_password_over_relay() {
    let rdv_state = ServerState::new(None);
    let rdv_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let rdv_addr = rdv_listener.local_addr().unwrap();
    let rdv_task = tokio::spawn(async move {
        let _ = run_server_with_config(rdv_listener, rdv_state, HeartbeatConfig::default()).await;
    });

    // Blackhole direct port so Smart Connect falls back to zero-copy relay after 400ms.
    let blackhole_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let blackhole_addr = blackhole_listener.local_addr().unwrap();
    let blackhole_task = tokio::spawn(async move {
        let mut held = Vec::new();
        while let Ok((sock, _)) = blackhole_listener.accept().await {
            held.push(sock);
        }
    });

    let (host_state, mut cmd_rx) = HostState::with_policy_and_delay(
        HostAuthPolicy::password_only("relay-pw-99"),
        Duration::ZERO,
    );
    let rdv_client_task = tokio::spawn(run_rendezvous_loop_with_backoff(
        RendezvousConfig {
            server: rdv_addr,
            host_id: "pw-relay-pc".into(),
        },
        blackhole_addr,
        test_key(0x55),
        Arc::clone(&host_state),
        ExponentialBackoff::new(Duration::from_millis(20), Duration::from_millis(100)),
    ));

    wait_for_host_online(rdv_addr, "pw-relay-pc").await;

    let auth = ViewerAuth::Password(Some("relay-pw-99".to_owned()));
    let mut no_prompt =
        |_: &str| -> std::io::Result<String> { Err(std::io::Error::other("unexpected prompt")) };

    let (mut viewer_enc, transport) =
        connect_smart_with_auth(rdv_addr, "pw-relay-pc", &auth, &mut no_prompt)
            .await
            .expect("password Smart Connect over relay should succeed");
    assert_eq!(transport, ConnectTransport::Relay(rdv_addr));

    let _ = time::timeout(Duration::from_secs(1), cmd_rx.recv())
        .await
        .unwrap();
    host_state
        .video_tx
        .send(VideoFramePacket {
            is_keyframe: true,
            timestamp_us: 2026,
            data: vec![0, 0, 0, 1, 0x67, 0xAA],
        })
        .unwrap();
    let (hdr, body) = time::timeout(Duration::from_secs(1), viewer_enc.recv_packet())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(hdr.msg_type, PacketType::VideoKeyframe);
    assert_eq!(hdr.timestamp_us, 2026);
    assert_eq!(body, vec![0, 0, 0, 1, 0x67, 0xAA]);

    let mm = MouseMove { x: 4000, y: 8000 };
    viewer_enc
        .send_packet(PacketType::MouseMove, 0, &mm.encode())
        .await
        .unwrap();
    let cmd = time::timeout(Duration::from_secs(1), cmd_rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(cmd, ViewerCommand::MouseMove(mm));

    rdv_client_task.abort();
    blackhole_task.abort();
    rdv_task.abort();
}
