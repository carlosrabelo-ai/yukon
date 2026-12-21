# 005 — Remote host direct mode

- Status: `implementing`
- Depends on: `004`

## Goal

Deliver the `remote-host` direct TCP listener (`--listen`), Ed25519 key persistence, `authorized_keys` enforcement, E2E viewer session handling, and `active_viewers` lifecycle tracking.

## Invariants

From [000-constitution.md](000-constitution.md):
- Every accepted TCP socket sets `TCP_NODELAY = true`.
- Every viewer session runs the full `proto` X25519+Ed25519 handshake against the host's `authorized_keys`.
- `active_viewers: Arc<AtomicUsize>` is incremented only after successful authentication and decremented via RAII guard on disconnect.

## Behavior

### CLI (`crates/remote-host/src/main.rs`)
```text
remote-host --listen <ip:port> [--fps <u32>] [--bitrate <u32>]
```
- `--listen <ip:port>`: required local bind address for direct viewer connections.
- `--fps <u32>`: target frame rate (default `30`).
- `--bitrate <u32>`: target video bitrate in bps (default `2_000_000`).
- Loads or generates `host.key` / `host.pub` on startup and loads `authorized_keys`.

### Direct Listener & Session Bus (`crates/remote-host/src/net.rs`)
- Binds `TcpListener` on `--listen`, sets `TCP_NODELAY = true`, and spawns `handle_viewer_session` per accepted socket.
- `handle_viewer_session`:
  1. Runs `proto::handshake::accept_handshake` with `authorized_keys`.
  2. Acquires an `ActiveViewerGuard` incrementing `active_viewers` and notifying the capture pipeline (`Notify`).
  3. Subscribes to the host's video broadcast channel (`VideoKeyframe` / `VideoDelta`) and forwards incoming decrypted input/control packets (`RequestKeyframe`, `MouseMove`, `MouseButton`, `MouseScroll`, `KeyEvent`) to the host's input channel.
  4. Drops `ActiveViewerGuard` on disconnect or error.

## Acceptance

- Human checkpoint: `remote-host --listen 127.0.0.1:21118` starts cleanly, generates `host.key`/`host.pub`, and accepts authenticated direct viewer connections.
- Integration tests in `crates/remote-host/tests/host_direct.rs`:
  - `test_direct_listener_authenticates_authorized_viewer`
  - `test_direct_listener_rejects_unauthorized_viewer`
  - `test_active_viewers_counter_tracks_auth_lifecycle`
- `make quality` exits `0`.

## Out of scope

- Platform screen capture, H.264 encoding, and input injection (`006`).
- `remote-viewer` direct client (`007`).
- Outbound rendezvous registration, exponential backoff, and relay tunnels (`009`).

## Tasks

Check a box only in the change that implements that task. One change implements one task and stops. Set this spec to `done` in [INDEX.md](INDEX.md) only when every box is checked. Prefer one git commit per task.

- [x] 005.1 Implement `remote-host` direct CLI and key loading — parse `--listen`, `--fps`, `--bitrate`, load/generate `host.key`/`host.pub` and `authorized_keys`.
- [ ] 005.2 Implement direct TCP listener and authenticated session handler — accept direct viewers, run E2E handshake, maintain `active_viewers` RAII guard, and add integration tests in `tests/host_direct.rs`.
