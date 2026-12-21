use std::net::{IpAddr, SocketAddr, UdpSocket};
use std::sync::Arc;
use std::time::Duration;

use tokio::net::TcpStream;
use tokio::time;
use yukon_proto::{
    complete_initiator_handshake, configure_socket, read_raw_frame, write_raw_frame, AuthChallenge,
    EncryptedStream, FrameHeader, PacketType, ProtoError, RegisterHost, RelayToken, SigningKey,
};

use crate::config::RendezvousConfig;
use crate::net::{handle_viewer_session, HostState};

/// Initial reconnect delay after an outbound rendezvous failure.
pub const BACKOFF_INITIAL: Duration = Duration::from_secs(1);

/// Maximum reconnect delay for outbound rendezvous exponential backoff.
pub const BACKOFF_MAX: Duration = Duration::from_secs(30);

/// Exponential backoff schedule (`1s -> 2s -> 4s -> 8s -> 16s -> 30s`).
#[derive(Debug, Clone, Copy)]
pub struct ExponentialBackoff {
    initial: Duration,
    max: Duration,
    current: Duration,
}

impl Default for ExponentialBackoff {
    fn default() -> Self {
        Self::new(BACKOFF_INITIAL, BACKOFF_MAX)
    }
}

impl ExponentialBackoff {
    /// Creates a new exponential backoff state starting at `initial` and capping at `max`.
    #[must_use]
    pub fn new(initial: Duration, max: Duration) -> Self {
        let clamped_initial = initial.min(max);
        Self {
            initial: clamped_initial,
            max,
            current: clamped_initial,
        }
    }

    /// Returns the delay to wait for the current attempt and advances the schedule.
    pub fn next_delay(&mut self) -> Duration {
        let delay = self.current;
        self.current = self.current.saturating_mul(2).min(self.max);
        delay
    }

    /// Resets the backoff back to the initial delay (called after a successful registration).
    pub fn reset(&mut self) {
        self.current = self.initial;
    }
}

/// Discovers local LAN / VPN endpoint addresses paired with `listen_addr.port()`.
#[must_use]
pub fn discover_local_endpoints(listen_addr: SocketAddr) -> Vec<String> {
    let port = listen_addr.port();
    let mut endpoints = Vec::new();

    let mut push_unique = |ip: IpAddr| {
        if ip.is_unspecified() {
            return;
        }
        let ep = SocketAddr::new(ip, port).to_string();
        if !endpoints.contains(&ep) {
            endpoints.push(ep);
        }
    };

    if !listen_addr.ip().is_unspecified() {
        push_unique(listen_addr.ip());
    }

    // Query default outbound route IP without emitting any network packets.
    if let Ok(sock) = UdpSocket::bind("0.0.0.0:0") {
        if sock.connect("8.8.8.8:80").is_ok() {
            if let Ok(local) = sock.local_addr() {
                push_unique(local.ip());
            }
        }
    }

    for ip in platform_interface_ips() {
        if !ip.is_loopback() && !ip.is_unspecified() {
            push_unique(ip);
        }
    }

    endpoints
}

#[cfg(target_os = "linux")]
fn platform_interface_ips() -> Vec<IpAddr> {
    use std::net::{Ipv4Addr, Ipv6Addr};
    use std::ptr;

    let mut out = Vec::new();
    let mut ifaddrs: *mut libc::ifaddrs = ptr::null_mut();
    // SAFETY: `getifaddrs` writes a valid linked list head into `ifaddrs` when returning 0.
    if unsafe { libc::getifaddrs(&mut ifaddrs) } != 0 {
        return out;
    }

    let mut cursor = ifaddrs;
    while !cursor.is_null() {
        // SAFETY: `cursor` walks the non-null linked list allocated by `getifaddrs`.
        let entry = unsafe { &*cursor };
        let sa = entry.ifa_addr;
        if !sa.is_null() {
            // SAFETY: `sa` points to a valid `sockaddr` whose `sa_family` indicates its concrete type.
            let family = i32::from(unsafe { (*sa).sa_family });
            if family == libc::AF_INET {
                // SAFETY: `AF_INET` guarantees `sockaddr_in` layout.
                let sin = unsafe { &*(sa.cast::<libc::sockaddr_in>()) };
                let octets = sin.sin_addr.s_addr.to_ne_bytes();
                out.push(IpAddr::V4(Ipv4Addr::from(octets)));
            } else if family == libc::AF_INET6 {
                // SAFETY: `AF_INET6` guarantees `sockaddr_in6` layout.
                let sin6 = unsafe { &*(sa.cast::<libc::sockaddr_in6>()) };
                let ip6 = Ipv6Addr::from(sin6.sin6_addr.s6_addr);
                // Skip link-local fe80::/10 addresses that require interface scope IDs.
                if (ip6.segments()[0] & 0xffc0) != 0xfe80 {
                    out.push(IpAddr::V6(ip6));
                }
            }
        }
        cursor = entry.ifa_next;
    }

    // SAFETY: frees the list returned by `getifaddrs`.
    unsafe { libc::freeifaddrs(ifaddrs) };
    out
}

#[cfg(not(target_os = "linux"))]
fn platform_interface_ips() -> Vec<IpAddr> {
    Vec::new()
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

/// Runs the persistent outbound rendezvous control loop with 1s–30s exponential backoff.
///
/// Failures or disconnects on the rendezvous control channel never affect direct viewer sessions.
pub async fn run_rendezvous_loop(
    config: RendezvousConfig,
    listen_addr: SocketAddr,
    signing_key: SigningKey,
    state: Arc<HostState>,
) {
    run_rendezvous_loop_with_backoff(
        config,
        listen_addr,
        signing_key,
        state,
        ExponentialBackoff::default(),
    )
    .await;
}

/// Runs the outbound rendezvous loop with a caller-supplied [`ExponentialBackoff`] schedule.
pub async fn run_rendezvous_loop_with_backoff(
    config: RendezvousConfig,
    listen_addr: SocketAddr,
    signing_key: SigningKey,
    state: Arc<HostState>,
    mut backoff: ExponentialBackoff,
) {
    loop {
        let _ = run_single_session(&config, listen_addr, &signing_key, &state, &mut backoff).await;
        let delay = backoff.next_delay();
        time::sleep(delay).await;
    }
}

async fn run_single_session(
    config: &RendezvousConfig,
    listen_addr: SocketAddr,
    signing_key: &SigningKey,
    state: &Arc<HostState>,
    backoff: &mut ExponentialBackoff,
) -> Result<(), ProtoError> {
    let mut stream = TcpStream::connect(config.server).await?;
    configure_socket(&stream)?;

    let endpoints = discover_local_endpoints(listen_addr);
    let reg = RegisterHost {
        host_id: config.host_id.clone(),
        local_port: listen_addr.port(),
        endpoints,
    };
    let payload = reg.encode()?;
    write_raw_frame(&mut stream, PacketType::RegisterHost, 0, &payload).await?;

    let (hdr, body) = read_raw_frame(&mut stream).await?;
    let mut channel = match hdr.msg_type {
        PacketType::Pong => ControlChannel::Raw(stream),
        PacketType::AuthChallenge => {
            let challenge = AuthChallenge::decode(&body)?;
            let mut enc = complete_initiator_handshake(stream, challenge, signing_key).await?;
            let (ack_hdr, _) = enc.recv_packet().await?;
            if ack_hdr.msg_type != PacketType::Pong {
                return Err(ProtoError::UnexpectedPacket {
                    expected: PacketType::Pong,
                    actual: ack_hdr.msg_type,
                });
            }
            ControlChannel::Encrypted(enc)
        }
        other => {
            return Err(ProtoError::UnexpectedPacket {
                expected: PacketType::Pong,
                actual: other,
            });
        }
    };

    // Registration succeeded: reset reconnect backoff back to initial (1s).
    backoff.reset();

    loop {
        let (header, body) = channel.recv_packet().await?;
        match header.msg_type {
            PacketType::Ping => {
                channel
                    .send_packet(PacketType::Pong, header.timestamp_us, &body)
                    .await?;
            }
            PacketType::RelayRequest => {
                let token = RelayToken::decode(&body)?;
                spawn_relay_tunnel(config.server, token, Arc::clone(state));
            }
            _ => {}
        }
    }
}

/// Spawns an outbound TCP connection to `server`, sends `RelayBind`, and runs `handle_viewer_session`.
pub fn spawn_relay_tunnel(server: SocketAddr, token: RelayToken, state: Arc<HostState>) {
    tokio::spawn(async move {
        let mut stream = match TcpStream::connect(server).await {
            Ok(s) => s,
            Err(_) => return,
        };
        if configure_socket(&stream).is_err() {
            return;
        }
        if write_raw_frame(&mut stream, PacketType::RelayBind, 0, &token.encode())
            .await
            .is_err()
        {
            return;
        }
        let _ = handle_viewer_session(stream, state).await;
    });
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::time::Duration;

    use tokio::net::TcpListener;
    use tokio::time;
    use yukon_proto::{
        accept_handshake, configure_socket, read_raw_frame, write_raw_frame, PacketType,
        RegisterHost, SigningKey,
    };

    use super::{
        run_rendezvous_loop_with_backoff, ExponentialBackoff, BACKOFF_INITIAL, BACKOFF_MAX,
    };
    use crate::config::RendezvousConfig;
    use crate::net::HostState;

    #[test]
    fn test_exponential_backoff_sequence_and_reset() {
        let mut backoff = ExponentialBackoff::default();
        assert_eq!(backoff.next_delay(), BACKOFF_INITIAL);
        assert_eq!(backoff.next_delay(), Duration::from_secs(2));
        assert_eq!(backoff.next_delay(), Duration::from_secs(4));
        assert_eq!(backoff.next_delay(), Duration::from_secs(8));
        assert_eq!(backoff.next_delay(), Duration::from_secs(16));
        assert_eq!(backoff.next_delay(), BACKOFF_MAX);
        assert_eq!(backoff.next_delay(), BACKOFF_MAX);

        backoff.reset();
        assert_eq!(backoff.next_delay(), BACKOFF_INITIAL);
    }

    #[tokio::test]
    async fn test_rendezvous_client_registers_answers_pings_and_reconnects() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let server_addr = listener.local_addr().unwrap();

        let host_key = SigningKey::from_bytes(&[0x44; 32]);
        let host_pub = host_key.verifying_key().to_bytes();
        let mut allowed_hosts = HashSet::new();
        allowed_hosts.insert(host_pub);

        let (state, _cmd_rx) = HostState::new(HashSet::new());
        let rdv_cfg = RendezvousConfig {
            server: server_addr,
            host_id: "work-pc".into(),
        };
        let listen_addr = "127.0.0.1:21118".parse().unwrap();

        let fast_backoff =
            ExponentialBackoff::new(Duration::from_millis(20), Duration::from_millis(80));
        let client_task = tokio::spawn(run_rendezvous_loop_with_backoff(
            rdv_cfg,
            listen_addr,
            host_key,
            state,
            fast_backoff,
        ));

        // Attempt 1: raw registration (no auth challenge), Ping -> Pong, then drop to trigger reconnect.
        let (mut sock1, _) = listener.accept().await.unwrap();
        configure_socket(&sock1).unwrap();
        let (hdr, body) = read_raw_frame(&mut sock1).await.unwrap();
        assert_eq!(hdr.msg_type, PacketType::RegisterHost);
        let reg1 = RegisterHost::decode(&body).unwrap();
        assert_eq!(reg1.host_id, "work-pc");
        assert_eq!(reg1.local_port, 21118);

        write_raw_frame(&mut sock1, PacketType::Pong, 0, &[])
            .await
            .unwrap();
        write_raw_frame(&mut sock1, PacketType::Ping, 77, b"hb")
            .await
            .unwrap();
        let (pong_hdr, pong_body) = read_raw_frame(&mut sock1).await.unwrap();
        assert_eq!(pong_hdr.msg_type, PacketType::Pong);
        assert_eq!(pong_hdr.timestamp_us, 77);
        assert_eq!(pong_body, b"hb");
        drop(sock1);

        // Attempt 2: server requires Ed25519 authentication; client reconnects automatically and completes handshake.
        let (mut sock2, _) = time::timeout(Duration::from_secs(2), listener.accept())
            .await
            .expect("client should reconnect after disconnect")
            .unwrap();
        let (hdr, body) = read_raw_frame(&mut sock2).await.unwrap();
        assert_eq!(hdr.msg_type, PacketType::RegisterHost);
        assert_eq!(RegisterHost::decode(&body).unwrap().host_id, "work-pc");

        let (mut enc, peer_pub) = accept_handshake(sock2, Some(&allowed_hosts)).await.unwrap();
        assert_eq!(peer_pub, host_pub);
        enc.send_packet(PacketType::Pong, 0, &[]).await.unwrap();
        enc.send_packet(PacketType::Ping, 88, b"auth-hb")
            .await
            .unwrap();
        let (pong_hdr, pong_body) = enc.recv_packet().await.unwrap();
        assert_eq!(pong_hdr.msg_type, PacketType::Pong);
        assert_eq!(pong_hdr.timestamp_us, 88);
        assert_eq!(pong_body, b"auth-hb");

        client_task.abort();
    }
}
