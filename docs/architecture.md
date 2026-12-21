# Yukon System Architecture

Yukon is organized as a Cargo workspace under `yukon/` composed of one shared library crate (`yukon-proto`) and three minimal native binaries (`yukon-server`, `yukon-host`, `yukon-viewer`).

## Workspace Components

```text
yukon/crates/
├── yukon-proto/   # Wire framing, payload codecs, Ed25519/X25519 handshake, ChaCha20-Poly1305
├── yukon-server/  # Stateless DashMap host registry and zero-copy TCP relay
├── yukon-host/    # Direct listener, outbound rendezvous client, capture/encode/input pipeline
└── yukon-viewer/  # Direct & Smart Connect client, OpenH264 decoder, winit + softbuffer UI
```

All binaries share the workspace release profile (`opt-level = "z"`, `lto = true`, `codegen-units = 1`, `panic = "abort"`, `strip = true`), yielding stripped binaries with zero OpenSSL, external FFmpeg, Electron, or WebView dependencies.

## Connection Topologies

### 1. Direct IP-to-IP Mode

```text
yukon-viewer --ip <host:21118>  ====[ TCP + E2E Handshake + ChaCha20-Poly1305 ]====>  yukon-host --listen 0.0.0.0:21118
```

- `yukon-host` listens directly on `--listen <ip:port>`, sets `TCP_NODELAY = true`, and runs `yukon_proto::accept_handshake_with_policy` using its active `HostAuthPolicy` (host password, ephemeral session password, and/or hot-reloaded `~/.ssh/authorized_keys`).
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

The host isolates OS-specific code behind three `Send` traits in `crates/yukon-host/src/platform/mod.rs`:

| Trait | Linux Backend (`platform/linux.rs`) | Windows Backend (`platform/windows.rs`) |
| --- | --- | --- |
| `ScreenCapturer` | `X11ShmCapturer` (`x11rb` + MIT-SHM with `GetImage` fallback, BGRA → RGBA) | `DxgiCapturer` (`IDXGIOutputDuplication` Desktop Duplication) |
| `VideoEncoder` | VA-API device detection + static `OpenH264Encoder` (`openh264`, Baseline/zerolatency) | Media Foundation H.264 detection + static `OpenH264Encoder` fallback |
| `InputInjector` | `UinputInputInjector` (`/dev/uinput`) with automatic `XTestInputInjector` fallback | `Win32InputInjector` (`SendInput` with `MOUSEEVENTF_ABSOLUTE`) |

### On-Demand CPU Gating (`pipeline.rs`)

- `HostState` tracks authenticated sessions with an `AtomicUsize` counter (`active_viewers`) managed by an RAII `ActiveViewerGuard`, plus a `tokio::sync::Notify` (`viewer_notify`).
- When `active_viewers == 0`, `run_capture_loop` awaits `viewer_notify` without capturing or encoding any frames (0% capture/encode CPU at idle).
- When a viewer authenticates or sends `RequestKeyframe`, the pipeline forces an immediate H.264 IDR keyframe and fans out encoded packets over a Tokio `broadcast` channel.
- Decrypted `MouseMove`, `MouseButton`, `MouseScroll`, and `KeyEvent` packets flow through an `mpsc` channel into `run_input_loop`, which drives the active `InputInjector`.

## Native Viewer UI and Input Normalization

`yukon-viewer` runs the `winit` event loop on the main thread and bridges it to a background Tokio networking/decoding thread via `EventLoopProxy<ViewerEvent>` and an unbounded `mpsc` input channel:

- **Video decoding (`video.rs`)**: `VideoDecoder` wraps static `openh264::decoder::Decoder` and converts decoded YUV420p planes to RGBA8 (`yuv420p_to_rgba`).
- **Presentation (`ui.rs`)**: `softbuffer` blits each decoded frame to XRGB (`0x00RRGGBB`) inside a computed `VideoRect` preserving aspect ratio with black letterbox/pillarbox bars.
- **Coordinate normalization (`input.rs`)**: Cursor positions `(px, py)` are mapped relative to `VideoRect`, clamped to `[0.0, 1.0]`, and scaled to `0..=65535` so pointer coordinates match the host screen regardless of window resizing or letterboxing.
- **Local shortcut interception (`input.rs`)**: `Ctrl + Alt + Shift + Q` (quit) and `Ctrl + Alt + Shift + F` (borderless fullscreen toggle) are handled before forwarding any `KeyEvent` over the network.
