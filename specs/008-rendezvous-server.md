# 008 — Rendezvous server

- Status: `implementing`
- Depends on: `003`, `004`

## Goal

Deliver the runnable `rendezvous-server` binary (`tokio` + `DashMap`, no external database) supporting authenticated host registration, host lookup/listing, heartbeat eviction, and zero-copy TCP relay via `tokio::io::copy_bidirectional`.

## Invariants

From [000-constitution.md](000-constitution.md):
- Zero external database; all state resides in `DashMap` in memory.
- Every accepted TCP socket sets `TCP_NODELAY = true`.
- Relay streams are bridged with `tokio::io::copy_bidirectional` without decrypting E2E session payloads.
- If `--auth-hosts <file>` is provided, only hosts passing Ed25519 authentication against that file may register.

## Behavior

### CLI (`crates/rendezvous-server/src/main.rs`)
```text
rendezvous-server --bind <ip:port> [--auth-hosts <file>]
```
- `--bind <ip:port>`: required socket address to listen on.
- `--auth-hosts <file>`: optional path to `authorized_keys`-formatted file of allowed host Ed25519 public keys.

### In-Memory State (`crates/rendezvous-server/src/state.rs`)
- `hosts: DashMap<String, HostRecord>` storing `endpoints: Vec<String>`, `control_tx: mpsc::Sender<RelayRequest>`, and `last_seen: Instant`.
- `pending_relays: DashMap<[u8; 16], PendingRelay>` storing waiting `TcpStream` halves with TTL cleanup (30s).

### Control, Discovery & Zero-Copy Relay
1. **Host Registration**:
   - If `--auth-hosts` is configured, runs `proto::handshake::accept_handshake` validating the host's Ed25519 key before accepting `RegisterHost`.
   - On `RegisterHost { host_id, local_port, endpoints }`, stores endpoints in `hosts`, forwards `RelayRequest(session_token)` messages from `control_tx`, sends periodic `Ping` (15s), and evicts `host_id` on `Pong` timeout or disconnect.
2. **Host Lookup & Listing**:
   - `LookupHost { host_id: "" }` returns `LookupResult` with sorted online `host_list`.
   - `LookupHost { host_id }` returns `LookupResult` with advertised `endpoints` and a 16-byte `relay_token` if found.
3. **Zero-Copy Relay**:
   - On viewer `RelayBind(session_token)`, server emits `RelayRequest(session_token)` to the target host's `control_tx` (if not already sent) and parks the viewer socket in `pending_relays`.
   - When the matching host `RelayBind(session_token)` arrives, server removes the parked socket and runs `tokio::io::copy_bidirectional(&mut s1, &mut s2)`.

## Acceptance

- Human checkpoint: `rendezvous-server --bind 127.0.0.1:21116` starts cleanly and logs listening address.
- Integration tests in `crates/rendezvous-server/tests/server_integration.rs`:
  - `test_register_lookup_and_list_hosts`
  - `test_auth_hosts_rejects_unauthorized_host`
  - `test_relay_copy_bidirectional_bridges_bytes`
  - `test_disconnected_host_evicted_from_registry`
- `make quality` exits `0`.

## Out of scope

- Wiring `remote-host` dual mode and `remote-viewer` Smart Connect (`009`).

## Tasks

Check a box only in the change that implements that task. One change implements one task and stops. Set this spec to `done` in [INDEX.md](INDEX.md) only when every box is checked. Prefer one git commit per task.

- [x] 008.1 Implement `DashMap` registry and CLI — parse `--bind` and `--auth-hosts`, create `ServerState` in `crates/rendezvous-server/src/state.rs`.
- [x] 008.2 Implement host registration and heartbeat eviction — handle `RegisterHost`, optional Ed25519 auth via `--auth-hosts`, `Ping`/`Pong`, and disconnect cleanup.
- [ ] 008.3 Implement `LookupHost` and `--list` — handle lookup by `host_id` and empty-id enumeration returning `LookupResult`.
- [ ] 008.4 Implement zero-copy relay — handle `RelayRequest` / `RelayBind` pairing and `tokio::io::copy_bidirectional`, plus integration tests in `tests/server_integration.rs`.
