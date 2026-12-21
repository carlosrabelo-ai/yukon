# 013 — Managed Host Mode, Wayland/DRM Capture, and Local Control Panel

- Status: `done`
- Depends on: `005`, `006`, `007`, `012`

## Goal

Make `yukon-host` production-ready for both interactive Wayland desktops and unattended managed/classroom environments across Linux (Wayland and X11) and Windows:
1. Deliver reliable native Wayland capture/input (xdg-desktop-portal + PipeWire for interactive user sessions, and zero-prompt DRM/KMS + `/dev/uinput` for privileged system services) alongside multi-monitor selection across Linux and Windows.
2. Add an administrator-protected managed mode (`--managed`, `--admin-password`, `--view-only`, `--config <path>`) with unified `host.conf` persistence (flags without `--listen` save and exit; `--listen [ip:port]` saves and starts serving; running with no arguments prints `--help`) so students or unprivileged users cannot stop or tamper with `yukon-host`.
3. Provide an embedded pure-Rust local Web Control Panel (`--control-listen [addr|off]`, default `0.0.0.0:4096`) authenticated with the administrator password to inspect host status, switch monitors, toggle remote keyboard/mouse input (`view-only` vs `remote-control`), rotate the viewer password (persisted as `psk:<64-hex>`), and shut down the host cleanly.
4. Provide turnkey service integration for Linux (`systemd`) and Windows (Windows Service) so the host survives user logouts, terminal closures, and unprivileged termination attempts.

## Invariants

From [000-constitution.md](000-constitution.md):
- Zero forbidden dependencies (`openssl`, `native-tls`, `ffmpeg`, `tauri`, `egui`, `iced`, `gtk`, `qt`, `electron`, `webview`).
- No compile-time C `-dev` headers required for Wayland/PipeWire/DRM/EGL capture: runtime Linux libraries (`libpipewire-0.3.so.0`, and optional `libgbm.so.1`/`libEGL.so.1`/`libGLESv2.so.2` for tiled DRM framebuffers) are loaded via `dlopen` only on Linux; `zbus` (pure Rust) handles D-Bus portal communication on Linux.
- The embedded Control Panel HTTP server defaults to `0.0.0.0:4096` (configurable via `--control-listen [addr|off]`), is implemented directly on `tokio::net::TcpListener` with zero heavy web frameworks, and never exposes viewer session keys or plaintext passwords.
- Administrator password checks run in constant time with a `500ms` failure delay on wrong attempts; mutating actions (`POST /api/config`, `POST /api/shutdown`) require valid administrator authentication.
- Closing the browser tab or local Control Panel UI never terminates `yukon-host`; shutting down via the panel requires the administrator password.
- When running as a managed system service (`root` on Linux `systemd`, `SYSTEM` on Windows), an unprivileged desktop user cannot terminate the daemon or revoke screen capture.

## Behavior

### 1. Wayland Desktop Capture, Pipeline Responsiveness & Viewer Wayland Polish
- **Linux Wayland user sessions (`crates/yukon-host/src/platform/wayland.rs`)**:
  - Automatically detected via `WAYLAND_DISPLAY` or `XDG_SESSION_TYPE=wayland`.
  - **Strictly on-demand portal lifecycle**: `create_wayland_backends` only validates `libpipewire-0.3.so.0` at startup and does **not** open an `xdg-desktop-portal` session until a viewer connects — so the compositor's desktop sharing indicator never appears while idle. When the last viewer disconnects (`ScreenCapturer::on_idle`), the PipeWire stream is torn down, the D-Bus signal watcher is aborted, and `org.freedesktop.portal.Session.Close` is called synchronously so the indicator disappears immediately.
  - Negotiates a unified `org.freedesktop.portal.RemoteDesktop` + `org.freedesktop.portal.ScreenCast` session (falling back to `ScreenCast`-only when `RemoteDesktop` is unavailable) with `restore_token` persistence at `$XDG_CONFIG_HOME/yukon/wayland-portal.token` (`0600`).
  - Dynamically loads `libpipewire-0.3.so.0`, negotiates CPU-readable SHM buffers (`SPA_CHOICE_FLAGS` for `MemFd | MemPtr` with `SPA_PARAM_BUFFERS_buffers` range) and variable-framerate video (`0/1..max_fps/1` + `maxFramerate`), respects row `stride`, converts `BGRx`/`BGRA`/`RGBx`/`RGBA`/`xRGB`/`ARGB`/`xBGR`/`ABGR` to RGBA8888, and caches the latest frame for static screens.
  - Listens for `org.freedesktop.portal.Session::Closed` (clicking the desktop sharing indicator to stop sharing) and portal prompt cancellations: marks `awaiting_idle = true` and invokes `HostState::disconnect_all_viewers()` to cleanly disconnect all currently active viewers without reopening the portal, while keeping `yukon-host` online and ready for future connections.
- **Host pipeline & network reliability (`crates/yukon-host/src/{net.rs,pipeline.rs}`)**:
  - Subscribes to `state.video_tx` before incrementing `active_viewers` so the initial keyframe is never missed.
  - Offloads synchronous capture + H.264 encode to `tokio::task::spawn_blocking` so network and input tasks stay responsive.
  - Logs clean viewer disconnect messages (`viewer <addr> disconnected`) on normal `UnexpectedEof` instead of raw `I/O error: early eof`.
- **Viewer Wayland surface commit (`crates/yukon-viewer/src/ui.rs`)**:
  - Keeps `softbuffer::Context` alive alongside `Surface` (dropping `Surface` before `Context` and `Window`) and triggers `window.request_redraw()` in `resumed()` so Wayland compositors commit the initial window buffer immediately.

### 2. Zero-Prompt Linux DRM/KMS Capture & Cross-Platform Multi-Monitor Selection
- **Capture backend selection (`--capture auto|drm|wayland|x11`, `--monitor <index>`)**:
  - **Linux DRM/KMS (`crates/yukon-host/src/platform/drm_capture.rs`)**:
    - Enumerates connected DRM connectors / active CRTCs on `/dev/dri/card*` (e.g. `DP-1`, `DP-2`, `HDMI-A-1`).
    - Reads the active CRTC framebuffer for the selected monitor (zero user popup, zero GNOME sharing indicator, works identically under Wayland and X11 when running as `root` or with `CAP_SYS_ADMIN`).
    - Supports both linear dumb/PRIME buffers (direct `mmap`) and GPU-tiled DMA-BUF modifiers via `dlopen` (`libgbm.so.1` + `libEGL.so.1` + `libGLESv2.so.2` readback) so Intel/AMD/NVIDIA compositors render cleanly.
    - In `--capture auto`: selects DRM/KMS when running privileged (`euid == 0`) with an active DRM CRTC, otherwise `WaylandPipeWireCapturer` on Wayland sessions and `X11ShmCapturer` on X11 sessions.
  - **Linux X11 multi-monitor (`crates/yukon-host/src/platform/linux.rs`)**:
    - Uses X11 RandR (`x11rb` `randr` feature) to enumerate active monitor rectangles (`name`, `x`, `y`, `width`, `height`) and crop `X11ShmCapturer` capture + `XTestInputInjector` coordinate mapping to the selected `--monitor <index>` (or full virtual desktop when `--monitor all`).
  - **Windows multi-monitor (`crates/yukon-host/src/platform/windows.rs`)**:
    - Enumerates DXGI outputs via `EnumOutputs` and opens `IDXGIOutputDuplication` for the selected `--monitor <index>` (default `0`), mapping `Win32InputInjector` normalized coordinates onto that monitor's desktop rectangle.
- **Runtime monitor switching & input gating (`crates/yukon-host/src/pipeline.rs`, `net.rs`)**:
  - Shared atomic `allow_input: Arc<AtomicBool>` controlled by `--view-only` (default: `true`, or `false` when `--view-only` is passed) and toggled live from the Control Panel. When `false`, mouse/keyboard events from viewers are ignored while `RequestKeyframe` and video streaming continue unaffected.
  - Runtime monitor switching notifies the capture loop to re-open or re-target the selected monitor and immediately emits a fresh keyframe (`keyframe_flag = true`).

### 3. Managed Mode, Config File & Administrator Password
- **CLI & unified `host.conf` persistence (`crates/yukon-host/src/config.rs`)**:
  - Running `yukon-host` with no arguments prints `--help` and exits.
  - Automatically loads the default `host.conf` when present (`~/.config/yukon/host.conf` for regular users, `/etc/yukon/host.conf` for `root`, `%ProgramData%\Yukon\host.conf` on Windows), or an explicit `--config <path>` (simple `key = value` INI-like format in pure Rust, no extra parser crate required).
  - **Save-and-exit vs save-and-run rule**: all configuration flags (`--password`, `--admin-password`, `--view-only [bool]`, `--fps`, `--bitrate`, `--monitor`, `--capture`, `--control-listen [addr|off]`, `--ssh-auth [bool]`, `--authorized-keys`, `--managed [bool]`, `--server`, `--id`, `--key-dir`, and explicit `--listen <ip:port>`) are persisted to `host.conf` (mode `0600` on Unix):
    - Without `--listen` (or `--service`): writes the provided options to `host.conf` and exits (`0`) without starting the host.
    - With `--listen [ip:port]` (optional address; defaults to `host.conf` value or `0.0.0.0:4095`): writes any provided options to `host.conf` and starts serving.
  - `--managed [bool]`: enables/disables managed/classroom mode (ignores `SIGHUP`, requires explicit auth, requires admin password for Control Panel mutations/shutdown).
  - `--password <secret>` / env `YUKON_PASSWORD`: persists viewer password encrypted as `password = psk:<64-hex>` in `host.conf` (never plaintext).
  - `--admin-password <secret>` / env `YUKON_ADMIN_PASSWORD`: sets the administrator password protecting the local Control Panel and shutdown endpoint, persisted as salted SHA-256 hash (`sha256:<hex_salt>:<hex_digest>`) in `host.conf`.
  - `--view-only [bool]`: enables/disables remote mouse/keyboard input blocking (viewers can observe the screen only until enabled by an administrator).
  - `--control-listen [addr|off]`: configures the embedded Web Control Panel address (default `0.0.0.0:4096`; pass `off` or `none` to disable).
  - `--monitor <index|all>` and `--capture <auto|drm|wayland|x11>`.

### 4. Embedded Local Web Control Panel (`crates/yukon-host/src/control.rs`)
- Served directly by `yukon-host` over HTTP/1.1 on `--control-listen` (defaults to `0.0.0.0:4096`; disable with `--control-listen off`).
- **Endpoints**:
  - `GET /`: serves a self-contained, lightweight HTML/CSS/JS control page (embedded via `include_str!`, zero external CDN/assets, works offline in any browser).
  - `GET /api/status`: returns JSON with non-sensitive runtime status: `listening`, `rendezvous_id`, `managed`, `capture_backend`, `monitors` (list of `{index, name, width, height}`), `selected_monitor`, `allow_input`, `active_viewers`, `admin_protected`.
  - `POST /api/auth`: verifies administrator password (constant-time + `500ms` delay on failure) and issues an ephemeral random 256-bit `HttpOnly; SameSite=Strict` session cookie (or accepts `X-Yukon-Admin-Password` header for CLI/script automation).
  - `POST /api/config` (admin auth required): updates `selected_monitor`, `allow_input` (`true` = remote control enabled, `false` = view-only), and optionally rotates viewer password (persisted encrypted as `password = psk:<64-hex>` in `host.conf`).
  - `POST /api/shutdown` (admin auth required): triggers graceful shutdown of `yukon-host` via `shutdown_notify`.
- **UI capabilities**:
  - Live status indicator (running, active viewer count, capture backend, current resolution).
  - Monitor selector dropdown (populated from host's detected monitors).
  - Clear toggle for **View-only** vs **Allow keyboard & mouse control**.
  - Protected **Unlock with Admin Password** form and **Stop Host Service** button (disabled until authenticated with admin password).

### 5. System Service Packaging (Linux `systemd` & Windows Service)
- **Linux (`systemd`)**:
  - Ship `packaging/linux/yukon-host.service` (`Type=simple`, `User=root`, `Restart=always`, `RestartSec=3`, `ExecStart=/usr/local/bin/yukon-host --config /etc/yukon/host.conf --listen`) and `packaging/linux/host.conf.example`.
  - Add `--hash-password` helper flag on `yukon-host` (reads password with no-echo or stdin and prints `sha256:<salt>:<digest>`) so administrators can generate hashed `admin_password` entries cleanly.
- **Windows (Windows Service)**:
  - Add `--service` flag on `yukon-host` (on `#[cfg(target_os = "windows")]`) integrating with the Win32 Service Control Manager (`StartServiceCtrlDispatcherW` / `RegisterServiceCtrlHandlerExW` via the existing `windows` crate with `Win32_System_Services`), plus `packaging/windows/install-service.ps1` (`--config <path> --listen --service`) and `packaging/windows/host.conf.example`.
  - Handles service stop requests (`SERVICE_CONTROL_STOP`) cleanly and logs startup/capture errors without requiring a console window.

## Acceptance

- Human checkpoints:
  - **Interactive Wayland desktop**: run `yukon-host --password senha` (saves `password = psk:...` to `~/.config/yukon/host.conf` and exits), then `yukon-host --listen` (starts on `0.0.0.0:4095` + Control Panel on `0.0.0.0:4096` with **no** GNOME sharing icon while idle); connect with `yukon-viewer`, verify crisp desktop video and input; click the GNOME sharing indicator to stop sharing and verify the viewer disconnects, the icon stays closed, and `yukon-host` remains online accepting a new connection.
  - **Classroom / managed mode (Linux)**: install `yukon-host.service` (`User=root`, `managed = true`, `control_listen = 0.0.0.0:4096`, hashed `admin_password`); verify capture works on GNOME Wayland with **zero popup** and **zero GNOME sharing icon**; verify an unprivileged student user cannot kill `yukon-host` and cannot stop it in `http://127.0.0.1:4096` without the admin password; verify admin can switch monitors (`DP-1` ↔ `DP-2`), toggle `view-only` ↔ `remote-control`, and shut down with the admin password.
  - **Windows service mode**: verify `yukon-host --service` builds for `x86_64-pc-windows-gnu` and supports `--monitor` + local Control Panel.
- Automated tests:
  - `crates/yukon-host/src/platform/wayland.rs`: SPA POD alignment/format/buffers tests and strided pixel-format conversion tests.
  - `crates/yukon-host/src/platform/drm_capture.rs`: DRM connector/CRTC selection and linear buffer RGBA conversion unit tests.
  - `crates/yukon-host/src/config.rs`: config file parsing, save-and-exit without `--listen` (`test_cli_options_without_listen_save_config_and_exit`), `--listen` defaults (`0.0.0.0:4095` / `0.0.0.0:4096`), `--managed`, `--view-only`, `--monitor`, `--control-listen`, `--admin-password`, and salted SHA-256 hash verification tests.
  - `crates/yukon-host/tests/host_direct.rs`: `test_disconnect_all_viewers_closes_active_session_and_keeps_host_accepting`.
  - `crates/yukon-host/src/control.rs`: HTTP API integration tests verifying `GET /`, `GET /api/status`, rejection of unauthenticated `POST /api/config` and `POST /api/shutdown` (401 + delay), authenticated toggle of `allow_input` and monitor selection, and authenticated shutdown signal.
  - `crates/yukon-host/src/pipeline.rs`: test verifying `allow_input = false` drops mouse/keyboard commands while still honoring `RequestKeyframe`.
- `make quality` passes (`cargo fmt --check`, `cargo clippy -- -D warnings`, `cargo test --workspace`, forbidden-dependency audit, `todo!()`/`unimplemented!()` audit).

## Out of scope

- Central fleet-management web dashboard across many student machines (each `yukon-host` exposes only its own local Control Panel; multi-host fleet orchestration belongs to a future spec).
- Audio capture/streaming and clipboard synchronization.

## Tasks

Check a box only in the change that implements that task. One change implements one task and stops. Set this spec to `done` in [INDEX.md](INDEX.md) only when every box is checked. Prefer one git commit per task.

- [x] 013.1 Finalize Wayland PipeWire capture, portal input, pipeline non-blocking capture, and viewer Wayland redraw — polish disconnect logging (`viewer disconnected` on `UnexpectedEof`), log `RemoteDesktop` fallback reasons, open portal strictly on demand (closing synchronously in `on_idle()`), disconnect active viewers on `Session::Closed` while keeping host online, and verify `make quality`.
- [x] 013.2 Add managed config file, `--view-only` live input gating, `--monitor` / `--capture` flags, and salted admin password hashing (`--hash-password`) — extend `crates/yukon-host/src/config.rs` and `pipeline.rs` with unit tests.
- [x] 013.3 Implement zero-prompt Linux DRM/KMS capture backend and cross-platform multi-monitor selection — add `crates/yukon-host/src/platform/drm_capture.rs` (linear mmap + `dlopen` GBM/EGL readback for tiled buffers), X11 RandR monitor cropping in `linux.rs`, Windows DXGI output selection in `windows.rs`, and live monitor switching in `pipeline.rs`.
- [x] 013.4 Implement embedded pure-Rust local Web Control Panel (`--control-listen`) — add `crates/yukon-host/src/control.rs` and embedded HTML/CSS/JS UI supporting status inspection, admin password authentication (cookie + header, constant-time + 500ms failure delay), live monitor switch, view-only/input toggle, and admin-authenticated shutdown, with loopback integration tests.
- [x] 013.5 Add Linux `systemd` and Windows Service integration — add `--service` Win32 SCM support in `yukon-host`, `packaging/linux/yukon-host.service`, `packaging/windows/install-service.ps1`, and example config files; verify Linux native build and Windows cross-check.
- [x] 013.6 Update bilingual README and technical docs for Wayland, DRM/KMS classroom deployment, and Control Panel — refresh `README.md`, `README-PT.md`, and `docs/architecture.md` with managed service installation, admin password hashing, and Control Panel usage.
