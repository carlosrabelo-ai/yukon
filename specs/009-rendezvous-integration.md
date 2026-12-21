# 009 — Rendezvous host and viewer integration

- Status: `implementing`
- Depends on: `005`, `007`, `008`

## Goal

Extend `remote-host` with simultaneous outbound rendezvous registration (exponential backoff 1s–30s + on-demand `RelayBind` data tunnels without dropping direct sessions) and extend `remote-viewer` with Smart Connect (`--server --id` with 400ms direct timeout → automatic relay fallback) and `--server --list`.

## Invariants

From [000-constitution.md](000-constitution.md):
- `remote-host` direct listener (`--listen`) and outbound rendezvous task (`--server --id`) are decoupled: rendezvous disconnects or backoff retries never drop active direct viewer sessions.
- Outbound rendezvous reconnect backoff starts at `1s` and caps at `30s`, resetting to `1s` after a successful registration.
- `remote-viewer` Smart Connect enforces a strict `400ms` direct TCP timeout before falling back to `RelayBind`.
- Relayed sessions run the exact same E2E X25519+Ed25519 handshake and ChaCha20-Poly1305 framing as direct sessions.

## Behavior

### `remote-host` Dual Operation (`crates/remote-host/src/rendezvous.rs`)
- Extends CLI with optional `--server <ip:port> --id <host_id>` (rejects if only one of the pair is provided).
- Connects outbound to `--server`, authenticates if challenged, sends `RegisterHost { host_id, local_port, endpoints }` with local/VPN interface IPs.
- Responds to `Ping` with `Pong`.
- On `RelayRequest(session_token)`, spawns a task that connects a fresh TCP socket to `--server`, sends `RelayBind(session_token)`, and passes the stream to the existing `handle_viewer_session` from `005`.
- On disconnect/error, sleeps with exponential backoff `1s -> 2s -> 4s -> 8s -> 16s -> 30s` without touching active direct sessions.

### `remote-viewer` Smart Connect & `--list` (`crates/remote-viewer/src/connect.rs`)
- Extends CLI with:
  - `remote-viewer --server <ip:port> --id <host_id>`
  - `remote-viewer --server <ip:port> --list`
- `--list`: sends `LookupHost("")`, prints online host IDs one per line, and exits `0`.
- `--server <srv> --id <id>`:
  1. Queries `LookupHost(id)` on `<srv>`.
  2. Attempts direct TCP connect to returned endpoints with `tokio::time::timeout(Duration::from_millis(400), TcpStream::connect(ep))`.
  3. On direct success, runs `initiate_handshake` directly.
  4. On timeout/failure, connects to `<srv>`, sends `RelayBind(session_token)`, and runs `initiate_handshake` over the relayed stream.

## Acceptance

- Human checkpoint:
  - `remote-host --listen 127.0.0.1:21118 --server 127.0.0.1:21116 --id work-pc` registers on `rendezvous-server`.
  - `remote-viewer --server 127.0.0.1:21116 --list` prints `work-pc`.
  - `remote-viewer --server 127.0.0.1:21116 --id work-pc` connects via direct TCP or automatically falls back to relay after 400ms.
- Integration tests:
  - `crates/remote-host/tests/host_rendezvous.rs`: `test_direct_session_survives_rendezvous_disconnect`, `test_relay_request_spawns_authenticated_session`.
  - `crates/remote-viewer/tests/smart_connect.rs`: `test_smart_connect_falls_back_to_relay_after_400ms`, `test_viewer_list_prints_online_hosts`.
- `make quality` exits `0`.

## Out of scope

- Release cross-compilation verification (`010`).
- Full bilingual documentation (`011`).

## Tasks

Check a box only in the change that implements that task. One change implements one task and stops. Set this spec to `done` in [INDEX.md](INDEX.md) only when every box is checked. Prefer one git commit per task.

- [x] 009.1 Add `remote-host` rendezvous client with exponential backoff — parse `--server` and `--id`, maintain outbound `RegisterHost`/`Ping`/`Pong` with 1s–30s backoff without affecting direct sessions.
- [x] 009.2 Add `remote-host` on-demand `RelayBind` data tunnels — spawn authenticated viewer sessions on `RelayRequest` and add integration tests in `tests/host_rendezvous.rs`.
- [ ] 009.3 Add `remote-viewer` `--list` and Smart Connect (400ms timeout → relay fallback) — implement lookup, 400ms direct attempt, `RelayBind` fallback, and integration tests in `tests/smart_connect.rs`.
