use std::collections::HashSet;
use std::io;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{broadcast, mpsc, Notify};
use yukon_proto::{
    accept_handshake_with_policy, configure_socket, HostAuthPolicy, KeyEvent, MouseButton,
    MouseMove, MouseScroll, PacketType, ProtoError, DEFAULT_AUTH_FAILURE_DELAY,
};

use crate::config::MonitorSelection;
use crate::platform::MonitorInfo;

/// Encoded video packet fanned out from the capture/encode pipeline to all authenticated viewers.
#[derive(Debug, Clone)]
pub struct VideoFramePacket {
    pub is_keyframe: bool,
    pub timestamp_us: u32,
    pub data: Vec<u8>,
}

/// Decrypted control or input command sent by an authenticated viewer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ViewerCommand {
    RequestKeyframe,
    MouseMove(MouseMove),
    MouseButton(MouseButton),
    MouseScroll(MouseScroll),
    KeyEvent(KeyEvent),
}

/// Shared runtime state connecting network sessions with the capture/input pipeline.
pub struct HostState {
    pub auth_policy: Arc<RwLock<HostAuthPolicy>>,
    pub auth_failure_delay: Duration,
    pub active_viewers: Arc<AtomicUsize>,
    pub allow_input: Arc<AtomicBool>,
    pub capture_backend: Arc<Mutex<String>>,
    pub monitors: Arc<Mutex<Vec<MonitorInfo>>>,
    pub selected_monitor: Arc<Mutex<MonitorSelection>>,
    pub pending_monitor_switch: Arc<Mutex<Option<MonitorSelection>>>,
    pub viewer_notify: Arc<Notify>,
    pub disconnect_viewers: Arc<Notify>,
    pub video_tx: broadcast::Sender<VideoFramePacket>,
    pub cmd_tx: mpsc::Sender<ViewerCommand>,
}

impl HostState {
    /// Creates a new shared host state authorizing the given in-memory Ed25519 keys.
    #[must_use]
    pub fn new(authorized_keys: HashSet<[u8; 32]>) -> (Arc<Self>, mpsc::Receiver<ViewerCommand>) {
        Self::with_policy(HostAuthPolicy::keys_only(authorized_keys))
    }

    /// Creates a new shared host state using a dual-method [`HostAuthPolicy`] and default failure delay.
    #[must_use]
    pub fn with_policy(auth_policy: HostAuthPolicy) -> (Arc<Self>, mpsc::Receiver<ViewerCommand>) {
        Self::with_policy_and_delay(auth_policy, DEFAULT_AUTH_FAILURE_DELAY)
    }

    /// Creates a new shared host state using a custom failure delay (useful in tests).
    #[must_use]
    pub fn with_policy_and_delay(
        auth_policy: HostAuthPolicy,
        auth_failure_delay: Duration,
    ) -> (Arc<Self>, mpsc::Receiver<ViewerCommand>) {
        let (video_tx, _) = broadcast::channel(64);
        let (cmd_tx, cmd_rx) = mpsc::channel(256);
        let state = Arc::new(Self {
            auth_policy: Arc::new(RwLock::new(auth_policy)),
            auth_failure_delay,
            active_viewers: Arc::new(AtomicUsize::new(0)),
            allow_input: Arc::new(AtomicBool::new(true)),
            capture_backend: Arc::new(Mutex::new("none".to_owned())),
            monitors: Arc::new(Mutex::new(Vec::new())),
            selected_monitor: Arc::new(Mutex::new(MonitorSelection::Index(0))),
            pending_monitor_switch: Arc::new(Mutex::new(None)),
            viewer_notify: Arc::new(Notify::new()),
            disconnect_viewers: Arc::new(Notify::new()),
            video_tx,
            cmd_tx,
        });
        (state, cmd_rx)
    }

    /// Returns a cloned snapshot of the current viewer authentication policy.
    #[must_use]
    pub fn auth_policy_snapshot(&self) -> HostAuthPolicy {
        self.auth_policy
            .read()
            .map(|g| g.clone())
            .unwrap_or_default()
    }

    /// Rotates or updates the viewer session password for subsequent connections.
    pub fn set_viewer_password(&self, password: Option<String>) {
        if let Ok(mut guard) = self.auth_policy.write() {
            guard.password = password;
        }
    }

    /// Returns the number of currently authenticated viewer sessions.
    #[must_use]
    pub fn active_viewer_count(&self) -> usize {
        self.active_viewers.load(Ordering::SeqCst)
    }

    /// Enables or disables forwarding remote mouse and keyboard events to the host OS.
    pub fn set_allow_input(&self, allow: bool) {
        self.allow_input.store(allow, Ordering::SeqCst);
    }

    /// Returns whether remote mouse and keyboard input injection is currently enabled.
    #[must_use]
    pub fn is_input_allowed(&self) -> bool {
        self.allow_input.load(Ordering::SeqCst)
    }

    /// Queues a live monitor switch for the capture pipeline and wakes it immediately.
    pub fn request_monitor_switch(&self, selection: MonitorSelection) {
        if let Ok(mut sel) = self.selected_monitor.lock() {
            *sel = selection;
        }
        if let Ok(mut pending) = self.pending_monitor_switch.lock() {
            *pending = Some(selection);
        }
        self.viewer_notify.notify_waiters();
    }

    /// Terminates all currently connected viewer sessions while keeping the host listener online.
    pub fn disconnect_all_viewers(&self) {
        self.disconnect_viewers.notify_waiters();
    }
}

/// RAII guard that increments `active_viewers` on authentication and decrements on drop.
struct ActiveViewerGuard {
    counter: Arc<AtomicUsize>,
    notify: Arc<Notify>,
}

impl ActiveViewerGuard {
    fn acquire(state: &HostState) -> Self {
        state.active_viewers.fetch_add(1, Ordering::SeqCst);
        state.viewer_notify.notify_waiters();
        let _ = state.cmd_tx.try_send(ViewerCommand::RequestKeyframe);
        Self {
            counter: Arc::clone(&state.active_viewers),
            notify: Arc::clone(&state.viewer_notify),
        }
    }
}

impl Drop for ActiveViewerGuard {
    fn drop(&mut self) {
        self.counter.fetch_sub(1, Ordering::SeqCst);
        self.notify.notify_waiters();
    }
}

/// Authenticates a viewer TCP stream (direct or relayed) and bridges encrypted video and input.
pub async fn handle_viewer_session(
    stream: TcpStream,
    state: Arc<HostState>,
) -> Result<(), ProtoError> {
    configure_socket(&stream)?;
    let policy = state.auth_policy_snapshot();
    let (encrypted, _peer_identity) =
        accept_handshake_with_policy(stream, &policy, state.auth_failure_delay).await?;
    // Subscribe BEFORE waking the capture loop so the initial keyframe is never missed.
    let mut video_rx = state.video_tx.subscribe();
    let disconnect = state.disconnect_viewers.notified();
    tokio::pin!(disconnect);
    let _guard = ActiveViewerGuard::acquire(&state);

    let (mut reader, mut writer) = encrypted.split_with(TcpStream::into_split);

    loop {
        tokio::select! {
            _ = &mut disconnect => {
                println!("yukon-host: disconnecting active viewer session");
                break;
            }
            video = video_rx.recv() => {
                match video {
                    Ok(frame) => {
                        let msg_type = if frame.is_keyframe {
                            PacketType::VideoKeyframe
                        } else {
                            PacketType::VideoDelta
                        };
                        writer
                            .send_packet(msg_type, frame.timestamp_us, &frame.data)
                            .await?;
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => {
                        let _ = state.cmd_tx.try_send(ViewerCommand::RequestKeyframe);
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
            incoming = reader.recv_packet() => {
                let (header, body) = incoming?;
                match header.msg_type {
                    PacketType::Ping => {
                        writer
                            .send_packet(PacketType::Pong, header.timestamp_us, &body)
                            .await?;
                    }
                    PacketType::RequestKeyframe => {
                        let _ = state.cmd_tx.try_send(ViewerCommand::RequestKeyframe);
                    }
                    PacketType::MouseMove => {
                        let mv = MouseMove::decode(&body)?;
                        let _ = state.cmd_tx.try_send(ViewerCommand::MouseMove(mv));
                    }
                    PacketType::MouseButton => {
                        let btn = MouseButton::decode(&body)?;
                        let _ = state.cmd_tx.try_send(ViewerCommand::MouseButton(btn));
                    }
                    PacketType::MouseScroll => {
                        let scroll = MouseScroll::decode(&body)?;
                        let _ = state.cmd_tx.try_send(ViewerCommand::MouseScroll(scroll));
                    }
                    PacketType::KeyEvent => {
                        let key = KeyEvent::decode(&body)?;
                        let _ = state.cmd_tx.try_send(ViewerCommand::KeyEvent(key));
                    }
                    _ => {}
                }
            }
        }
    }

    Ok(())
}

/// Returns `true` if a session error represents a normal viewer TCP disconnect.
#[must_use]
pub fn is_clean_disconnect(err: &ProtoError) -> bool {
    matches!(
        err,
        ProtoError::Io(io_err)
            if matches!(
                io_err.kind(),
                io::ErrorKind::UnexpectedEof
                    | io::ErrorKind::ConnectionReset
                    | io::ErrorKind::BrokenPipe
            )
    )
}

/// Accepts direct incoming TCP connections and spawns an authenticated session task for each.
pub async fn run_direct_listener(listener: TcpListener, state: Arc<HostState>) -> io::Result<()> {
    loop {
        let (stream, peer_addr) = listener.accept().await?;
        let session_state = Arc::clone(&state);
        tokio::spawn(async move {
            if let Err(err) = handle_viewer_session(stream, session_state).await {
                if is_clean_disconnect(&err) {
                    println!("yukon-host: viewer {peer_addr} disconnected");
                } else {
                    eprintln!("yukon-host: session {peer_addr} ended: {err}");
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use std::io;

    use yukon_proto::ProtoError;

    use super::is_clean_disconnect;

    #[test]
    fn test_clean_disconnect_classification() {
        assert!(is_clean_disconnect(&ProtoError::Io(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "early eof"
        ))));
        assert!(is_clean_disconnect(&ProtoError::Io(io::Error::new(
            io::ErrorKind::ConnectionReset,
            "reset"
        ))));
        assert!(is_clean_disconnect(&ProtoError::Io(io::Error::new(
            io::ErrorKind::BrokenPipe,
            "broken pipe"
        ))));
        assert!(!is_clean_disconnect(&ProtoError::AuthenticationFailed));
        assert!(!is_clean_disconnect(&ProtoError::DecryptionFailed));
    }
}
