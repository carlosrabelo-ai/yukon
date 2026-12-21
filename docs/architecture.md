# Yukon System Architecture

Yukon is organized as a Cargo workspace under `yukon/` composed of one shared library crate (`yukon-proto`) and three minimal native binaries (`yukon-server`, `yukon-host`, `yukon-viewer`), plus turnkey service packaging under `packaging/`.

## Workspace Components

```text
yukon/crates/
├── yukon-proto/   # Wire framing, payload codecs, Ed25519/X25519 handshake, ChaCha20-Poly1305
├── yukon-server/  # Stateless DashMap host registry and zero-copy TCP relay
├── yukon-host/    # Direct listener, rendezvous client, DRM/Wayland/X11/DXGI pipeline, Control Panel, Win32 SCM
└── yukon-viewer/  # Direct & Smart Connect client, OpenH264 decoder, winit + softbuffer UI
```

All binaries share the workspace release profile (`opt-level = "z"`, `lto = true`, `codegen-units = 1`, `panic = "abort"`, `strip = true`), yielding stripped binaries with zero OpenSSL, external FFmpeg, Electron, or WebView dependencies.

## Connection Topologies

### 1. Direct IP-to-IP Mode

```text
yukon-viewer --ip <host:21118>  ====[ TCP + E2E Handshake + ChaCha20-Poly1305 ]====>  yukon-host --listen 0.0.0.0:21118
```

- `yukon-host` listens directly on `--listen <ip:port>`, sets `TCP_NODELAY = true`, and runs `yukon_proto::accept_handshake_with_policy` using its active `HostAuthPolicy` snapshot (host password, ephemeral session password, and/or hot-reloaded `~/.ssh/authorized_keys`).
- Viewer sessions subscribe to `state.video_tx` **before** acquiring `ActiveViewerGuard` so the initial IDR keyframe emitted on wakeup is never missed.
- `yukon-viewer` connects directly, inspects `AuthChallenge.auth_methods`, authenticates via `~/.ssh/id_ed25519` (`-i`) or no-echo password prompt (`--password` / `YUKON_PASSWORD`), sends `RequestKeyframe`, decodes incoming H.264 packets, and streams normalized input events.

### 2. Dual-Mode Host Operation

When `yukon-host` is started with both `--listen <ip:port>` and `--server <rdv:21116> --id <host_id>`:

- The direct TCP listener (`net::run_direct_listener`) and the outbound rendezvous control task (`rendezvous::run_rendezvous_loop`) run as decoupled Tokio tasks.
- The outbound task sends `RegisterHost` with discovered local/VPN interface endpoints, completes optional `--auth-hosts` Ed25519 authentication when challenged, answers `Ping` heartbeats with `Pong`, and reconnects with exponential backoff (`1s → 2s → 4s → 8s → 16s → 30s`, resetting to `1s` on successful registration).
- Outbound rendezvous disconnects or backoff sleeps never interrupt active direct viewer sessions.
- When `RelayRequest(session_token)` arrives on the control channel, `yukon-host` spawns an independent outbound TCP socket to `--server`, sends `RelayBind(session_token)`, and hands the socket to the exact same `net::handle_viewer_session` used by direct connections.

### 3. Rendezvous Discovery and Zero-Copy Relay

`yukon-server` maintains all state in memory with `DashMap` and zero external databases:

- `hosts: DashMap<String, HostRecord>` tracks advertised endpoints, control channel senders, and heartbeat timestamps. Hosts are evicted automatically on TCP disconnect or missed `Pong` deadlines (15 s cadence).
- `pending_relays: DashMap<[u8; 16], PendingRelay>` pairs viewer and host sockets sharing a 16-byte `session_token` (30 s TTL cleanup).
- Once both peers bind the same token, `yukon-server` removes the entry and executes `tokio::io::copy_bidirectional(&mut s1, &mut s2)`, acting as a blind zero-copy TCP bridge while viewer and host run full E2E encryption end to end.

### 4. Viewer Smart Connect (`--server --id`)

```text
1. LookupHost(host_id)  --->  LookupResult { endpoints, relay_token }
2. Probe direct TCP + AuthChallenge to endpoints with strict 400 ms timeout
   ├── Success within 400 ms  --->  Negotiate AuthChallenge (SSH key or password) over direct TCP
   └── Timeout / Refused      --->  Connect to rendezvous, send RelayBind(token),
                                    receive AuthChallenge and complete E2E handshake over blind relay
```

Probing `AuthChallenge` before any interactive password prompt ensures the 400 ms direct timeout never races against user input. `yukon-viewer --server <rdv> --list` sends `LookupHost("")`, prints the sorted online host IDs one per line, and exits cleanly.

## Remote Host Capture, Encoding, and Input Pipeline

The host isolates OS-specific code behind three `Send` traits (`ScreenCapturer`, `VideoEncoder`, `InputInjector`) in `crates/yukon-host/src/platform/mod.rs`. `ScreenCapturer` also exposes `backend_name()`, `list_monitors()`, and `select_monitor(MonitorSelection)` for cross-platform multi-monitor control.

| Trait | Linux Backends (`drm_capture.rs`, `wayland.rs`, `linux.rs`) | Windows Backend (`platform/windows.rs`) |
| --- | --- | --- |
| `ScreenCapturer` | `DrmKmsCapturer` (zero-prompt `/dev/dri/card*` CRTC readback: linear `mmap` + `dlopen` GBM/EGL/GLESv2 for tiled DMA-BUF), `WaylandPipeWireCapturer` (`zbus` xdg-desktop-portal + `dlopen` `libpipewire-0.3.so.0`), `X11ShmCapturer` (`x11rb` MIT-SHM + RandR multi-monitor crop) | `DxgiCapturer` (`IDXGIAdapter::EnumOutputs` + `IDXGIOutputDuplication` with runtime output switching) |
| `VideoEncoder` | VA-API device detection + static `OpenH264Encoder` (`openh264`, Baseline/zerolatency) | Media Foundation H.264 detection + static `OpenH264Encoder` fallback |
| `InputInjector` | `WaylandPortalInputInjector` (interactive Wayland RemoteDesktop portal), `UinputInputInjector` (`/dev/uinput`), or `XTestInputInjector` (mapped to active X11 RandR rectangle) | `Win32InputInjector` (`SendInput` with `MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK` mapped to active DXGI output) |

### Backend Selection (`--capture auto|drm|wayland|x11`)

- In `auto` mode on Linux:
  1. When running privileged (`euid == 0`, e.g. under `systemd`), tries `DrmKmsCapturer` + `/dev/uinput` first for zero-prompt capture on both Wayland and X11.
  2. Otherwise, when `WAYLAND_DISPLAY` or `XDG_SESSION_TYPE=wayland` is present, negotiates `org.freedesktop.portal.RemoteDesktop` + `ScreenCast` (falling back to `ScreenCast`-only) with persisted `restore_token`. Clicking the desktop sharing indicator (`Session::Closed`) never terminates `yukon-host`: the host stays online accepting connections, releases idle sessions when a `restore_token` is present (`ScreenCapturer::on_idle`), and re-establishes PipeWire capture automatically on active viewers.
  3. Otherwise uses `X11ShmCapturer` with X11 RandR monitor cropping.
- All runtime Linux libraries (`libpipewire-0.3.so.0`, `libgbm.so.1`, `libEGL.so.1`, `libGLESv2.so.2`) are loaded dynamically via `dlopen`, requiring zero C `-dev` headers at compile time.

### On-Demand CPU Gating, Live Monitor Switching, and View-Only Mode (`pipeline.rs`)

- `HostState` tracks authenticated sessions with an `AtomicUsize` counter (`active_viewers`) managed by an RAII `ActiveViewerGuard`, plus `viewer_notify: Arc<Notify>`.
- When `active_viewers == 0`, `run_capture_loop` awaits `viewer_notify` without capturing or encoding any frames (0% capture/encode CPU at idle).
- Each capture + H.264 encode step runs inside `tokio::task::spawn_blocking` so network sessions, heartbeats, the Control Panel, and input injection stay responsive.
- Pending live monitor switches (`HostState::request_monitor_switch`) are applied before the next capture tick via `ScreenCapturer::select_monitor`, refresh `HostState.monitors`, and force an immediate H.264 IDR keyframe (`keyframe_flag = true`).
- `HostState.allow_input: Arc<AtomicBool>` (`--view-only` or toggled live from the Control Panel) gates `MouseMove`, `MouseButton`, `MouseScroll`, and `KeyEvent` in `dispatch_viewer_command_gated` while always allowing `RequestKeyframe` and video streaming.

## Managed Mode, Embedded Control Panel, and System Services

- **Configuration & Credential Persistence (`config.rs`)**: Automatically loads `~/.config/yukon/host.conf` (or `/etc/yukon/host.conf` as `root`, or `%ProgramData%\Yukon\host.conf` on Windows) unless overridden via `--config <path>`. Defaults are `--listen 0.0.0.0:4095` and `--control-listen 0.0.0.0:4096`. Passing `--password` persists the pre-derived `psk:<64-hex>` token in `host.conf` (`0600`), and `--admin-password` / `--hash-password` stores salted `sha256:<hex_salt>:<hex_digest>` hashes (10,000 SHA-256 rounds, verified in constant time).
- **Web Control Panel (`control.rs` + `control_panel.html`)**: Enabled by default on `0.0.0.0:4096` (configurable via `--control-listen <addr|off>`) directly on `tokio::net::TcpListener` with zero external web frameworks or CDN assets.
  - `GET /` serves the embedded HTML/CSS/JS interface; `GET /api/status` reports non-sensitive runtime status (monitors, active viewers, backend, input mode, auth state).
  - `POST /api/auth` validates the admin password (constant time + 500 ms delay on failure) and sets an ephemeral 256-bit `HttpOnly; SameSite=Strict` cookie; `X-Yukon-Admin-Password` is also accepted for automation.
  - `POST /api/config` (admin auth required) toggles `allow_input`, triggers live monitor switching, and optionally rotates the viewer password in `HostState`.
  - `POST /api/shutdown` (admin auth required) triggers graceful exit via `shutdown_notify`. Closing the browser tab never stops the host.
- **System Service Packaging (`service.rs`, `packaging/`)**:
  - **Linux (`systemd`)**: `packaging/linux/yukon-host.service` runs as `root` with `--managed` (ignoring `SIGHUP` and portal session close for exit) and `Restart=always`.
  - **Windows (`--service`)**: `service.rs` registers with the Win32 Service Control Manager (`StartServiceCtrlDispatcherW` / `RegisterServiceCtrlHandlerExW`), translating `SERVICE_CONTROL_STOP` and `SERVICE_CONTROL_SHUTDOWN` into `shutdown_notify` for clean shutdown; `packaging/windows/install-service.ps1` automates installation under `LocalSystem`.

## Native Viewer UI and Input Normalization

`yukon-viewer` runs the `winit` event loop on the main thread and bridges it to a background Tokio networking/decoding thread via `EventLoopProxy<ViewerEvent>` and an unbounded `mpsc` input channel:

- **Video decoding (`video.rs`)**: `VideoDecoder` wraps static `openh264::decoder::Decoder` and converts decoded YUV420p planes to RGBA8 (`yuv420p_to_rgba`).
- **Presentation (`ui.rs`)**: `softbuffer` keeps `Context` alive alongside `Surface` (dropping `Surface` before `Context` and `Window`), triggers `window.request_redraw()` in `resumed()` for immediate Wayland surface commit, and blits each decoded frame to XRGB (`0x00RRGGBB`) inside a computed `VideoRect` preserving aspect ratio with black letterbox/pillarbox bars.
- **Coordinate normalization (`input.rs`)**: Cursor positions `(px, py)` are mapped relative to `VideoRect`, clamped to `[0.0, 1.0]`, and scaled to `0..=65535` so pointer coordinates match the host screen regardless of window resizing or letterboxing.
- **Local shortcut interception (`input.rs`)**: `Ctrl + Alt + Shift + Q` (quit) and `Ctrl + Alt + Shift + F` (borderless fullscreen toggle) are handled before forwarding any `KeyEvent` over the network.
