# 012 — Password and OpenSSH Key Authentication

- Status: `done`
- Depends on: `004`, `005`, `007`, `009`

## Goal

Support dual end-to-end authentication — simple host password (with zero-config ephemeral session password fallback) and standard OpenSSH Ed25519 keys (`~/.ssh/id_ed25519` and `~/.ssh/authorized_keys`) — across `yukon-proto`, `yukon-host`, and `yukon-viewer`, eliminating mandatory custom key generation for day-to-day connections while preserving pure-Rust X25519 + ChaCha20-Poly1305 encryption.

## Invariants

From [000-constitution.md](000-constitution.md):
- Cryptography and key parsing remain 100% pure Rust with zero OpenSSL or forbidden dependencies (`ssh-key` from RustCrypto with `ed25519` and `encryption` features is permitted for OpenSSH key parsing).
- Passwords never cross the network in plaintext, neither in direct IP-to-IP mode nor through `yukon-server` zero-copy relay.
- Both authentication modes perform ephemeral X25519 key exchange and upgrade the TCP stream to ChaCha20-Poly1305 AEAD (`EncryptedStream`) with strictly incremental nonces and header AAD.
- Password proof verification runs in constant time; rejected password attempts incur a responder-side delay (`500ms` default) to throttle brute-force guessing.
- `yukon-server` remains blind to viewer authentication and session keys; `--auth-hosts` continues to verify host Ed25519 keys and now also accepts standard OpenSSH `ssh-ed25519` lines.

## Behavior

### OpenSSH Key Parsing & Session Password (`crates/yukon-proto/src/keys.rs`)
- `load_authorized_keys(path: &Path) -> Result<HashSet<[u8; 32]>, ProtoError>`:
  - Parses each non-empty, non-`#` line in one of two formats:
    1. Standard OpenSSH public key line (`ssh-ed25519 <base64> [comment]`, optionally preceded by OpenSSH key options). Non-Ed25519 OpenSSH key types (`ssh-rsa`, `ecdsa-sha2-*`, `sk-*`, `ssh-dss`) are skipped cleanly so real `~/.ssh/authorized_keys` files with mixed key types load without error.
    2. Legacy 64-character lowercase hexadecimal Ed25519 public key (with optional trailing comment).
  - Returns `ProtoError::InvalidKeyFile` on malformed hex or corrupted `ssh-ed25519` entries.
- `load_ssh_private_key(path: &Path, passphrase: Option<&str>) -> Result<SigningKey, ProtoError>`:
  - Parses OpenSSH Ed25519 private keys (`-----BEGIN OPENSSH PRIVATE KEY-----`, e.g. `~/.ssh/id_ed25519`).
  - If the key is encrypted and `passphrase` is `None`, returns `ProtoError::PassphraseRequired`.
  - If the key is encrypted and `passphrase` is `Some(p)`, decrypts it in pure Rust and returns `ProtoError::AuthenticationFailed` on a wrong passphrase.
  - Also accepts legacy 32-byte raw or 64-char hex Yukon `.key` files for backward compatibility.
- `default_ssh_dir() -> Option<PathBuf>`:
  - Resolves `$HOME/.ssh` on Unix and `%USERPROFILE%\.ssh` on Windows.
- `generate_session_password() -> String`:
  - Uses `OsRng` and an unambiguous 32-character lowercase alphanumeric alphabet (`abcdefghijkmnpqrstuvwxyz23456789`) to emit an 8-character password formatted as `xxxx-xxxx`.

### Dual-Method Wire Payloads & Handshake (`crates/yukon-proto/src/payload.rs`, `handshake.rs`)
- Auth method bitflags (`u8`):
  - `pub const AUTH_METHOD_ED25519: u8 = 0x01;`
  - `pub const AUTH_METHOD_PASSWORD: u8 = 0x02;`
- `AuthChallenge` (`0x01`):
  - Fields: `nonce: [u8; 32]`, `ephemeral_x25519: [u8; 32]`, `auth_methods: u8`.
  - `encode()` writes 65 bytes (`nonce || ephemeral_x25519 || auth_methods`).
  - `decode()` accepts 65 bytes, or legacy 64 bytes (defaulting `auth_methods` to `AUTH_METHOD_ED25519`); rejects `auth_methods == 0` or unknown bits.
- `AuthResponse` (`0x02`):
  - Supports both authentication payloads:
    - `Ed25519 { ed25519_pub: [u8; 32], ephemeral_x25519: [u8; 32], signature: [u8; 64] }`: encoded as `[0x01] || ed25519_pub || ephemeral_x25519 || signature` (129 bytes; decoder also accepts legacy 128-byte untagged payload).
    - `Password { ephemeral_x25519: [u8; 32], proof: [u8; 32] }`: encoded as `[0x02] || ephemeral_x25519 || proof` (65 bytes).
- **Password Handshake Cryptography**:
  - `psk = SHA256(b"yukon-psk-v1" || password.as_bytes())` (32 bytes).
  - Pre-derived PSK storage format: `psk:<64-hex>` (`PASSWORD_PSK_PREFIX`, `encode_password_psk`, `resolve_password_psk`) allows `host.conf` to persist viewer passwords without storing plaintext on disk while remaining 100% wire-compatible with `yukon-viewer`.
  - `shared = X25519(ephemeral_secret, peer_ephemeral_x25519)` (32 bytes).
  - `ikm = shared || psk` (64 bytes).
  - `transcript = b"yukon-v2" || [0x02] || nonce || pub_r || pub_i` (105 bytes).
  - `proof = HKDF-SHA256(salt = nonce, ikm = ikm, info = b"proof" || transcript)` (32 bytes).
  - Directional session keys `(r2i, i2r) = HKDF-SHA256(salt = nonce, ikm = ikm, info = b"r2i" / b"i2r")`.
  - Responder compares `response.proof` against expected `proof` in constant time. On mismatch, waits `failure_delay` (default `500ms`) and returns `ProtoError::AuthenticationFailed`.
- **Policy & Client APIs**:
  - `HostAuthPolicy`: configures optional `password: Option<String>` and optional `authorized_keys` (`InMemory(HashSet<[u8; 32]>)` or `File(PathBuf)` reloaded per connection), computing `auth_methods()`.
  - `PeerIdentity`: `Ed25519([u8; 32])` or `Password`.
  - `accept_handshake_with_policy(stream, policy, failure_delay) -> Result<(EncryptedStream<S>, PeerIdentity), ProtoError>`.
  - `initiate_handshake_password(stream, password: &str) -> Result<EncryptedStream<S>, ProtoError>` and `complete_initiator_password_handshake(stream, challenge, password)`.
  - Existing `accept_handshake` and `initiate_handshake` remain available for `yukon-server --auth-hosts` and rendezvous host registration.

### `yukon-host` Authentication Modes (`crates/yukon-host/src/config.rs`, `net.rs`, `main.rs`)
- CLI options (all persisted to `host.conf` with `0600` permissions; without `--listen`, options are saved and the process exits; with `--listen [ip:port]`, options are saved and the host runs):
  - `--password <secret>` (or env `YUKON_PASSWORD`): enables password authentication and persists the derived `password = psk:<64-hex>` in `host.conf` (never plaintext).
  - `--ssh-auth [bool]`: enables/disables OpenSSH key authentication using `~/.ssh/authorized_keys`.
  - `--authorized-keys <file>`: enables key authentication using the specified file (OpenSSH `ssh-ed25519` and hex formats).
- Modes can be combined: host may run with **password only**, **SSH keys only**, or **both simultaneously**.
- Zero-config default: when neither password nor key authentication is configured (and no explicit `--authorized-keys` / existing `<key-dir>/authorized_keys` is present), `yukon-host` generates an ephemeral session password (`xxxx-xxxx`) and prints `yukon-host session password: <xxxx-xxxx>` on startup.
- Hot-reload: when file-backed `--ssh-auth` or `--authorized-keys` is configured, `yukon-host` reloads the file on each incoming viewer handshake so newly added keys work without restarting the daemon.
- `host.key` / `host.pub` are only loaded/generated when `--server` (rendezvous) or `--key-dir` is explicitly configured; direct password-only host runs do not create stray key files in `.`.

### `yukon-viewer` Authentication & Auto-Negotiation (`crates/yukon-viewer/src/config.rs`, `connect.rs`, `main.rs`)
- CLI options:
  - `-i, --identity <path>`: path to OpenSSH Ed25519 private key (or legacy Yukon `.key`).
  - `--password <secret>` (or env `YUKON_PASSWORD`): authenticate using the provided password without interactive prompt.
  - `--password-prompt`: force interactive password authentication even if `~/.ssh/id_ed25519` exists.
  - `--key-dir <dir>`: optional legacy compatibility for `viewer.key` inside `<dir>`.
- Negotiation on `AuthChallenge`:
  1. If `--password`, `YUKON_PASSWORD`, or `--password-prompt` was specified → use `Password` (prompting with terminal echo disabled if secret not yet supplied); fail clearly if host does not advertise `AUTH_METHOD_PASSWORD`.
  2. Else if `-i <path>` or `--key-dir <dir>` was specified → load that key (prompting with no-echo if passphrase-protected) and use `Ed25519`; fail clearly if host does not advertise `AUTH_METHOD_ED25519`.
  3. Else (auto mode):
     - If host advertises `AUTH_METHOD_ED25519` and `~/.ssh/id_ed25519` exists → load `~/.ssh/id_ed25519` and authenticate via `Ed25519`.
     - Else if host advertises `AUTH_METHOD_PASSWORD` → prompt interactively (no-echo) for password and authenticate via `Password`.
     - Else → exit cleanly with an actionable message explaining that the host requires an authorized SSH key (`-i <path>` or `~/.ssh/id_ed25519`).
- `yukon-viewer` no longer auto-generates `viewer.key`/`viewer.pub` in `.` on startup.

## Acceptance

- Human checkpoints:
  - Start `yukon-host --listen 127.0.0.1:21118` (zero flags): prints an ephemeral `xxxx-xxxx` session password and creates no `.key`/`.pub` files in `.`; connect with `yukon-viewer --ip 127.0.0.1:21118` and enter the printed password at the no-echo prompt to establish an encrypted session.
  - Start `yukon-host --listen 127.0.0.1:21118 --ssh-auth` (with `~/.ssh/id_ed25519.pub` in `~/.ssh/authorized_keys`) and connect with `yukon-viewer --ip 127.0.0.1:21118` without entering a password.
- Unit and integration tests:
  - `crates/yukon-proto/src/keys.rs`: `test_authorized_keys_parses_openssh_and_skips_rsa`, `test_load_ssh_private_key_plain_and_encrypted`, `test_generate_session_password_format`.
  - `crates/yukon-proto/src/handshake.rs`: `test_password_handshake_success_and_encrypted_roundtrip`, `test_password_handshake_accepts_encoded_psk_policy`, `test_password_handshake_rejects_wrong_password`, `test_dual_policy_accepts_both_ed25519_and_password`.
  - `crates/yukon-host/tests/host_direct.rs`: `test_direct_listener_authenticates_password_viewer_and_rejects_wrong_password`, `test_authorized_keys_hot_reloads_without_restart`.
  - `crates/yukon-viewer/tests/smart_connect.rs`: `test_smart_connect_authenticates_with_password_over_relay`.
- `make quality` exits `0` (including forbidden-dependency audit on `yukon/Cargo.lock`).

## Out of scope

- OpenSSH CA user certificates (`ssh-ed25519-cert-v01@openssh.com` / `TrustedUserCAKeys`) and SSH agent (`SSH_AUTH_SOCK`) forwarding (future spec if needed).
- Host key pinning (`known_hosts` / TOFU) on the viewer side (future spec if needed).

## Tasks

Check a box only in the change that implements that task. One change implements one task and stops. Set this spec to `done` in [INDEX.md](INDEX.md) only when every box is checked. Prefer one git commit per task.

- [x] 012.1 Add OpenSSH key parsing and session password generator in `yukon-proto` — support `ssh-ed25519` lines (skipping non-Ed25519 types) in `load_authorized_keys`, add `load_ssh_private_key` (plain and passphrase-protected OpenSSH private keys), `default_ssh_dir`, and `generate_session_password` in `crates/yukon-proto/src/keys.rs` with unit tests.
- [x] 012.2 Implement dual-method (`Ed25519` + `Password`) handshake in `yukon-proto` — extend `AuthChallenge`/`AuthResponse` with `AUTH_METHOD_*` negotiation, implement X25519+PSK password proof, constant-time verification, failure delay, and `HostAuthPolicy` in `crates/yukon-proto/src/{payload.rs,handshake.rs}` with async tests.
- [x] 012.3 Wire password auth, ephemeral session password, and `--ssh-auth` hot-reload in `yukon-host` — add `--password` (persisted as `psk:<64-hex>` in `host.conf`), `YUKON_PASSWORD`, `--ssh-auth`, per-connection `authorized_keys` hot-reload, and integration tests in `crates/yukon-host/tests/host_direct.rs`.
- [x] 012.4 Wire `-i`/`~/.ssh/id_ed25519`, `--password`/`YUKON_PASSWORD`, and no-echo prompt in `yukon-viewer` — implement auto-negotiation on `AuthChallenge`, remove stray `viewer.key` generation in `.`, and add password relay integration test in `crates/yukon-viewer/tests/smart_connect.rs`.
- [x] 012.5 Update bilingual README and technical docs for password and OpenSSH authentication — refresh `README.md`, `README-PT.md`, `docs/protocol.md`, and `docs/architecture.md` with password and `~/.ssh` workflows and wire format updates.
