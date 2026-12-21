use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::{Duration, Instant};

use dashmap::mapref::entry::Entry;
use tokio::io::copy_bidirectional;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;
use tokio::time::{self, MissedTickBehavior};
use yukon_proto::{
    accept_handshake, configure_socket, read_raw_frame, write_raw_frame, EncryptedStream,
    FrameHeader, LookupHost, LookupResult, PacketType, ProtoError, RegisterHost, RelayToken,
};

use crate::state::{ServerState, PENDING_RELAY_TTL};

/// Default interval between server-initiated `Ping` heartbeats to registered hosts.
pub const DEFAULT_PING_INTERVAL: Duration = Duration::from_secs(15);

/// Default deadline for a host to answer a `Ping` with `Pong` before eviction.
pub const DEFAULT_PONG_TIMEOUT: Duration = Duration::from_secs(15);

/// Configurable heartbeat cadence for registered host control connections.
#[derive(Debug, Clone, Copy)]
pub struct HeartbeatConfig {
    pub ping_interval: Duration,
    pub pong_timeout: Duration,
}

impl Default for HeartbeatConfig {
    fn default() -> Self {
        Self {
            ping_interval: DEFAULT_PING_INTERVAL,
            pong_timeout: DEFAULT_PONG_TIMEOUT,
        }
    }
}

enum ControlChannel {
    Raw(TcpStream),
    Encrypted(EncryptedStream<TcpStream>),
}

impl ControlChannel {
    async fn send_packet(
        &mut self,
        msg_type: PacketType,
        timestamp_us: u32,
        payload: &[u8],
    ) -> Result<(), ProtoError> {
        match self {
            Self::Raw(stream) => write_raw_frame(stream, msg_type, timestamp_us, payload).await,
            Self::Encrypted(enc) => enc.send_packet(msg_type, timestamp_us, payload).await,
        }
    }

    async fn recv_packet(&mut self) -> Result<(FrameHeader, Vec<u8>), ProtoError> {
        match self {
            Self::Raw(stream) => read_raw_frame(stream).await,
            Self::Encrypted(enc) => enc.recv_packet().await,
        }
    }
}

/// RAII guard that removes a host registration from `ServerState` on disconnect or error.
struct HostRegistrationGuard {
    state: Arc<ServerState>,
    host_id: String,
    connection_id: u64,
}

impl Drop for HostRegistrationGuard {
    fn drop(&mut self) {
        self.state
            .remove_host_if_match(&self.host_id, self.connection_id);
    }
}

/// Normalizes advertised endpoints with `local_port` and includes the observed peer IP when absent.
#[must_use]
pub fn normalize_endpoints(advertised: &[String], local_port: u16, peer_ip: IpAddr) -> Vec<String> {
    let mut out = Vec::new();
    for raw in advertised {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let formatted = if trimmed.parse::<SocketAddr>().is_ok() {
            trimmed.to_owned()
        } else if let Ok(ip) = trimmed.parse::<IpAddr>() {
            SocketAddr::new(ip, local_port).to_string()
        } else {
            format!("{trimmed}:{local_port}")
        };
        if !out.contains(&formatted) {
            out.push(formatted);
        }
    }

    if local_port > 0 {
        let observed = SocketAddr::new(peer_ip, local_port).to_string();
        if !out.contains(&observed) {
            out.push(observed);
        }
    }

    out
}

/// Runs the rendezvous TCP accept loop with default 15s heartbeat settings.
pub async fn run_server(listener: TcpListener, state: Arc<ServerState>) -> std::io::Result<()> {
    run_server_with_config(listener, state, HeartbeatConfig::default()).await
}

/// Runs the rendezvous TCP accept loop with custom heartbeat timings.
pub async fn run_server_with_config(
    listener: TcpListener,
    state: Arc<ServerState>,
    heartbeat: HeartbeatConfig,
) -> std::io::Result<()> {
    let cleanup_state = Arc::clone(&state);
    let cleanup_task = tokio::spawn(async move {
        let mut tick = time::interval(PENDING_RELAY_TTL / 2);
        tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            tick.tick().await;
            cleanup_state.evict_expired_relays(Instant::now());
        }
    });

    let result = loop {
        match listener.accept().await {
            Ok((stream, peer_addr)) => {
                let state = Arc::clone(&state);
                tokio::spawn(async move {
                    let _ = handle_connection(stream, peer_addr, state, heartbeat).await;
                });
            }
            Err(err) => break Err(err),
        }
    };

    cleanup_task.abort();
    result
}

/// Dispatches an accepted client connection based on its initial framed packet.
pub async fn handle_connection(
    mut stream: TcpStream,
    peer_addr: SocketAddr,
    state: Arc<ServerState>,
    heartbeat: HeartbeatConfig,
) -> Result<(), ProtoError> {
    configure_socket(&stream)?;

    let (header, body) = read_raw_frame(&mut stream).await?;
    match header.msg_type {
        PacketType::RegisterHost => {
            let reg = RegisterHost::decode(&body)?;
            handle_host_registration(stream, peer_addr, reg, state, heartbeat).await
        }
        PacketType::LookupHost => {
            let lookup = LookupHost::decode(&body)?;
            handle_lookup_host(&mut stream, header.timestamp_us, lookup, &state).await
        }
        PacketType::RelayBind => {
            let relay = RelayToken::decode(&body)?;
            handle_relay_bind(stream, relay.session_token, &state).await
        }
        _ => Ok(()),
    }
}

async fn handle_relay_bind(
    stream: TcpStream,
    token: [u8; 16],
    state: &ServerState,
) -> Result<(), ProtoError> {
    enum RelayAction {
        Bridge(TcpStream, TcpStream),
        NotifyHost(String),
        Parked,
        NotFound,
    }

    let action = match state.pending_relays.entry(token) {
        Entry::Occupied(mut occ) => {
            if occ.get().parked_stream.is_some() {
                let mut pending = occ.remove();
                match pending.parked_stream.take() {
                    Some(first) => RelayAction::Bridge(first, stream),
                    None => RelayAction::NotFound,
                }
            } else {
                occ.get_mut().parked_stream = Some(stream);
                if !occ.get().relay_requested {
                    occ.get_mut().relay_requested = true;
                    RelayAction::NotifyHost(occ.get().host_id.clone())
                } else {
                    RelayAction::Parked
                }
            }
        }
        Entry::Vacant(_) => RelayAction::NotFound,
    };

    match action {
        RelayAction::Bridge(mut s1, mut s2) => {
            let _ = copy_bidirectional(&mut s1, &mut s2).await;
            Ok(())
        }
        RelayAction::NotifyHost(host_id) => {
            let control_tx = state.hosts.get(&host_id).map(|h| h.control_tx.clone());
            match control_tx {
                Some(tx) => {
                    if tx
                        .send(RelayToken {
                            session_token: token,
                        })
                        .await
                        .is_err()
                    {
                        state.pending_relays.remove(&token);
                    }
                }
                None => {
                    state.pending_relays.remove(&token);
                }
            }
            Ok(())
        }
        RelayAction::Parked | RelayAction::NotFound => Ok(()),
    }
}

async fn handle_lookup_host(
    stream: &mut TcpStream,
    timestamp_us: u32,
    lookup: LookupHost,
    state: &ServerState,
) -> Result<(), ProtoError> {
    let result = if lookup.host_id.is_empty() {
        LookupResult {
            found: true,
            endpoints: Vec::new(),
            relay_token: None,
            host_list: state.list_host_ids(),
        }
    } else if let Some(endpoints) = state
        .hosts
        .get(&lookup.host_id)
        .map(|entry| entry.endpoints.clone())
    {
        let token = state.allocate_relay_token(&lookup.host_id);
        LookupResult {
            found: true,
            endpoints,
            relay_token: Some(token),
            host_list: Vec::new(),
        }
    } else {
        LookupResult {
            found: false,
            endpoints: Vec::new(),
            relay_token: None,
            host_list: Vec::new(),
        }
    };

    let payload = result.encode()?;
    write_raw_frame(stream, PacketType::LookupResult, timestamp_us, &payload).await
}

async fn handle_host_registration(
    stream: TcpStream,
    peer_addr: SocketAddr,
    reg: RegisterHost,
    state: Arc<ServerState>,
    heartbeat: HeartbeatConfig,
) -> Result<(), ProtoError> {
    if reg.host_id.trim().is_empty() {
        return Err(ProtoError::InvalidPayload("host_id must not be empty"));
    }

    let mut channel = match &state.authorized_hosts {
        Some(allowed) => {
            let (enc, _peer_pub) = accept_handshake(stream, Some(allowed)).await?;
            ControlChannel::Encrypted(enc)
        }
        None => ControlChannel::Raw(stream),
    };

    let endpoints = normalize_endpoints(&reg.endpoints, reg.local_port, peer_addr.ip());
    let (control_tx, mut control_rx) = mpsc::channel::<RelayToken>(32);
    let connection_id = state.next_connection_id();
    let host_id = reg.host_id;

    state.register_host(host_id.clone(), endpoints, control_tx, connection_id);
    let _guard = HostRegistrationGuard {
        state: Arc::clone(&state),
        host_id: host_id.clone(),
        connection_id,
    };

    // Confirm successful registration (and completed auth when --auth-hosts is active).
    channel.send_packet(PacketType::Pong, 0, &[]).await?;

    let mut ping_interval = time::interval(heartbeat.ping_interval);
    ping_interval.set_missed_tick_behavior(MissedTickBehavior::Delay);
    // Skip the immediate first tick so the first Ping goes out after one full interval.
    ping_interval.tick().await;

    let mut awaiting_pong_since: Option<Instant> = None;
    let mut ping_seq: u32 = 1;

    loop {
        let pong_deadline = async {
            match awaiting_pong_since {
                Some(sent_at) => {
                    let deadline = sent_at + heartbeat.pong_timeout;
                    let remaining = deadline.saturating_duration_since(Instant::now());
                    time::sleep(remaining).await;
                }
                None => std::future::pending::<()>().await,
            }
        };

        tokio::select! {
            maybe_relay = control_rx.recv() => {
                let Some(token) = maybe_relay else {
                    break;
                };
                channel
                    .send_packet(PacketType::RelayRequest, 0, &token.encode())
                    .await?;
            }
            _ = ping_interval.tick() => {
                if awaiting_pong_since.is_none() {
                    channel.send_packet(PacketType::Ping, ping_seq, &[]).await?;
                    ping_seq = ping_seq.wrapping_add(1);
                    awaiting_pong_since = Some(Instant::now());
                }
            }
            _ = pong_deadline => {
                // Host missed its heartbeat Pong deadline; drop guard will evict host_id.
                break;
            }
            packet = channel.recv_packet() => {
                match packet {
                    Ok((hdr, body)) => {
                        state.touch_host(&host_id, connection_id);
                        match hdr.msg_type {
                            PacketType::Pong => {
                                awaiting_pong_since = None;
                            }
                            PacketType::Ping => {
                                channel.send_packet(PacketType::Pong, hdr.timestamp_us, &body).await?;
                            }
                            _ => {}
                        }
                    }
                    Err(_) => break,
                }
            }
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::sync::Arc;
    use std::time::Duration;

    use tokio::net::{TcpListener, TcpStream};
    use tokio::time;
    use yukon_proto::{
        complete_initiator_handshake, read_raw_frame, write_raw_frame, AuthChallenge, PacketType,
        RegisterHost, SigningKey,
    };

    use super::{run_server_with_config, HeartbeatConfig};
    use crate::state::ServerState;

    fn test_key(seed: u8) -> SigningKey {
        SigningKey::from_bytes(&[seed; 32])
    }

    #[tokio::test]
    async fn test_host_registration_and_disconnect_eviction() {
        let state = ServerState::new(None);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let server_state = Arc::clone(&state);
        let server_task = tokio::spawn(async move {
            let _ =
                run_server_with_config(listener, server_state, HeartbeatConfig::default()).await;
        });

        let mut host = TcpStream::connect(addr).await.unwrap();
        let reg = RegisterHost {
            host_id: "office-pc".into(),
            local_port: 21118,
            endpoints: vec!["192.168.1.50".into()],
        };
        write_raw_frame(
            &mut host,
            PacketType::RegisterHost,
            0,
            &reg.encode().unwrap(),
        )
        .await
        .unwrap();

        let (hdr, _) = read_raw_frame(&mut host).await.unwrap();
        assert_eq!(hdr.msg_type, PacketType::Pong);
        assert_eq!(state.list_host_ids(), vec!["office-pc"]);
        let endpoints = state.hosts.get("office-pc").unwrap().endpoints.clone();
        assert!(endpoints.contains(&"192.168.1.50:21118".to_owned()));
        assert!(endpoints.contains(&"127.0.0.1:21118".to_owned()));

        // Dropping the TCP socket evicts the host cleanly.
        drop(host);
        for _ in 0..40 {
            if state.list_host_ids().is_empty() {
                break;
            }
            time::sleep(Duration::from_millis(10)).await;
        }
        assert!(state.list_host_ids().is_empty());

        server_task.abort();
    }

    #[tokio::test]
    async fn test_auth_hosts_accepts_authorized_and_rejects_unauthorized_host() {
        let allowed_key = test_key(0x31);
        let intruder_key = test_key(0x99);
        let mut allowed = HashSet::new();
        allowed.insert(allowed_key.verifying_key().to_bytes());

        let state = ServerState::new(Some(allowed));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let server_state = Arc::clone(&state);
        let server_task = tokio::spawn(async move {
            let _ =
                run_server_with_config(listener, server_state, HeartbeatConfig::default()).await;
        });

        // 1. Unauthorized host fails authentication and is never added to registry.
        let mut intruder = TcpStream::connect(addr).await.unwrap();
        let intruder_reg = RegisterHost {
            host_id: "rogue-pc".into(),
            local_port: 21118,
            endpoints: vec!["10.0.0.9".into()],
        };
        write_raw_frame(
            &mut intruder,
            PacketType::RegisterHost,
            0,
            &intruder_reg.encode().unwrap(),
        )
        .await
        .unwrap();
        let (hdr, body) = read_raw_frame(&mut intruder).await.unwrap();
        assert_eq!(hdr.msg_type, PacketType::AuthChallenge);
        let challenge = AuthChallenge::decode(&body).unwrap();
        let mut intruder_enc = complete_initiator_handshake(intruder, challenge, &intruder_key)
            .await
            .unwrap();
        assert!(intruder_enc.recv_packet().await.is_err());
        assert!(state.list_host_ids().is_empty());

        // 2. Authorized host completes handshake and is registered.
        let mut legit = TcpStream::connect(addr).await.unwrap();
        let legit_reg = RegisterHost {
            host_id: "trusted-pc".into(),
            local_port: 21118,
            endpoints: vec!["10.0.0.5".into()],
        };
        write_raw_frame(
            &mut legit,
            PacketType::RegisterHost,
            0,
            &legit_reg.encode().unwrap(),
        )
        .await
        .unwrap();
        let (hdr, body) = read_raw_frame(&mut legit).await.unwrap();
        assert_eq!(hdr.msg_type, PacketType::AuthChallenge);
        let challenge = AuthChallenge::decode(&body).unwrap();
        let mut legit_enc = complete_initiator_handshake(legit, challenge, &allowed_key)
            .await
            .unwrap();
        let (ack_hdr, _) = legit_enc.recv_packet().await.unwrap();
        assert_eq!(ack_hdr.msg_type, PacketType::Pong);
        assert_eq!(state.list_host_ids(), vec!["trusted-pc"]);

        server_task.abort();
    }

    #[tokio::test]
    async fn test_heartbeat_evicts_unresponsive_host_on_pong_timeout() {
        let state = ServerState::new(None);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let fast_hb = HeartbeatConfig {
            ping_interval: Duration::from_millis(30),
            pong_timeout: Duration::from_millis(40),
        };
        let server_state = Arc::clone(&state);
        let server_task = tokio::spawn(async move {
            let _ = run_server_with_config(listener, server_state, fast_hb).await;
        });

        let mut silent_host = TcpStream::connect(addr).await.unwrap();
        let reg = RegisterHost {
            host_id: "silent-pc".into(),
            local_port: 21118,
            endpoints: vec![],
        };
        write_raw_frame(
            &mut silent_host,
            PacketType::RegisterHost,
            0,
            &reg.encode().unwrap(),
        )
        .await
        .unwrap();
        let (hdr, _) = read_raw_frame(&mut silent_host).await.unwrap();
        assert_eq!(hdr.msg_type, PacketType::Pong);
        assert_eq!(state.list_host_ids(), vec!["silent-pc"]);

        // Read the server Ping but intentionally do not send Pong.
        let (ping_hdr, _) = read_raw_frame(&mut silent_host).await.unwrap();
        assert_eq!(ping_hdr.msg_type, PacketType::Ping);

        for _ in 0..40 {
            if state.list_host_ids().is_empty() {
                break;
            }
            time::sleep(Duration::from_millis(10)).await;
        }
        assert!(state.list_host_ids().is_empty());

        server_task.abort();
    }

    #[tokio::test]
    async fn test_heartbeat_keeps_responsive_host_alive() {
        let state = ServerState::new(None);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let fast_hb = HeartbeatConfig {
            ping_interval: Duration::from_millis(25),
            pong_timeout: Duration::from_millis(60),
        };
        let server_state = Arc::clone(&state);
        let server_task = tokio::spawn(async move {
            let _ = run_server_with_config(listener, server_state, fast_hb).await;
        });

        let mut host = TcpStream::connect(addr).await.unwrap();
        let reg = RegisterHost {
            host_id: "healthy-pc".into(),
            local_port: 21118,
            endpoints: vec![],
        };
        write_raw_frame(
            &mut host,
            PacketType::RegisterHost,
            0,
            &reg.encode().unwrap(),
        )
        .await
        .unwrap();
        let (ack, _) = read_raw_frame(&mut host).await.unwrap();
        assert_eq!(ack.msg_type, PacketType::Pong);

        // Answer three consecutive Pings and verify host remains registered.
        for _ in 0..3 {
            let (ping_hdr, _) = read_raw_frame(&mut host).await.unwrap();
            assert_eq!(ping_hdr.msg_type, PacketType::Ping);
            write_raw_frame(&mut host, PacketType::Pong, ping_hdr.timestamp_us, &[])
                .await
                .unwrap();
        }
        assert_eq!(state.list_host_ids(), vec!["healthy-pc"]);

        server_task.abort();
    }

    #[tokio::test]
    async fn test_lookup_host_by_id_and_list_enumeration() {
        use yukon_proto::{LookupHost, LookupResult};

        let state = ServerState::new(None);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let server_state = Arc::clone(&state);
        let server_task = tokio::spawn(async move {
            let _ =
                run_server_with_config(listener, server_state, HeartbeatConfig::default()).await;
        });

        // Register two hosts in non-alphabetical order.
        let mut h_zeta = TcpStream::connect(addr).await.unwrap();
        write_raw_frame(
            &mut h_zeta,
            PacketType::RegisterHost,
            0,
            &RegisterHost {
                host_id: "zeta-box".into(),
                local_port: 21118,
                endpoints: vec!["10.8.0.2".into()],
            }
            .encode()
            .unwrap(),
        )
        .await
        .unwrap();
        assert_eq!(
            read_raw_frame(&mut h_zeta).await.unwrap().0.msg_type,
            PacketType::Pong
        );

        let mut h_alpha = TcpStream::connect(addr).await.unwrap();
        write_raw_frame(
            &mut h_alpha,
            PacketType::RegisterHost,
            0,
            &RegisterHost {
                host_id: "alpha-box".into(),
                local_port: 21119,
                endpoints: vec!["192.168.1.40".into()],
            }
            .encode()
            .unwrap(),
        )
        .await
        .unwrap();
        assert_eq!(
            read_raw_frame(&mut h_alpha).await.unwrap().0.msg_type,
            PacketType::Pong
        );

        // 1. Empty host_id returns sorted host_list (--list).
        let mut v_list = TcpStream::connect(addr).await.unwrap();
        write_raw_frame(
            &mut v_list,
            PacketType::LookupHost,
            11,
            &LookupHost {
                host_id: String::new(),
            }
            .encode()
            .unwrap(),
        )
        .await
        .unwrap();
        let (hdr, body) = read_raw_frame(&mut v_list).await.unwrap();
        assert_eq!(hdr.msg_type, PacketType::LookupResult);
        assert_eq!(hdr.timestamp_us, 11);
        let list_res = LookupResult::decode(&body).unwrap();
        assert!(list_res.found);
        assert_eq!(list_res.host_list, vec!["alpha-box", "zeta-box"]);
        assert!(list_res.relay_token.is_none());

        // 2. Lookup by existing host_id returns endpoints and allocates a 16-byte relay token.
        let mut v_lookup = TcpStream::connect(addr).await.unwrap();
        write_raw_frame(
            &mut v_lookup,
            PacketType::LookupHost,
            22,
            &LookupHost {
                host_id: "alpha-box".into(),
            }
            .encode()
            .unwrap(),
        )
        .await
        .unwrap();
        let (hdr, body) = read_raw_frame(&mut v_lookup).await.unwrap();
        assert_eq!(hdr.msg_type, PacketType::LookupResult);
        let found_res = LookupResult::decode(&body).unwrap();
        assert!(found_res.found);
        assert!(found_res
            .endpoints
            .contains(&"192.168.1.40:21119".to_owned()));
        let token = found_res
            .relay_token
            .expect("must issue 16-byte relay token");
        assert!(state.pending_relays.contains_key(&token));

        // 3. Lookup by unknown host_id returns found = false.
        let mut v_miss = TcpStream::connect(addr).await.unwrap();
        write_raw_frame(
            &mut v_miss,
            PacketType::LookupHost,
            33,
            &LookupHost {
                host_id: "missing-box".into(),
            }
            .encode()
            .unwrap(),
        )
        .await
        .unwrap();
        let (_, body) = read_raw_frame(&mut v_miss).await.unwrap();
        let miss_res = LookupResult::decode(&body).unwrap();
        assert!(!miss_res.found);
        assert!(miss_res.endpoints.is_empty());
        assert!(miss_res.relay_token.is_none());

        server_task.abort();
    }
}
