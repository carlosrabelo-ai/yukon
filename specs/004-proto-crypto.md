# 004 — Protocol E2E cryptography

- Status: `done`
- Depends on: `003`

## Goal

Implement pure-Rust Ed25519 key persistence, `authorized_keys` verification, X25519+Ed25519 authenticated handshake, session key derivation, and ChaCha20-Poly1305 encrypted framing in `yukon-proto`.

## Invariants

From [000-constitution.md](000-constitution.md):
- Cryptography uses exclusively pure-Rust crates: `ed25519-dalek`, `x25519-dalek`, `chacha20poly1305`, `rand`, and `hkdf` + `blake2` (or `sha2`).
- Private keys (`host.key`, `viewer.key`) are generated on first run and written with `0600` permissions on Unix.
- Every post-handshake packet is encrypted with ChaCha20-Poly1305 using a strictly incremental 64-bit counter in the 12-byte nonce.
- Header bytes are bound as AAD; any authentication or AEAD failure aborts the session.

## Behavior

### Key Persistence & `authorized_keys` (`crates/yukon-proto/src/keys.rs`)
- `load_or_generate_keypair(dir: &Path, name: &str) -> Result<SigningKey, ProtoError>`:
  - Reads `<dir>/<name>.key` (32-byte raw seed or hex) if present; otherwise generates a fresh `SigningKey` with `OsRng`, writes `<name>.key` (`0600` on Unix) and `<name>.pub` (lowercase hex-encoded 32-byte public key + newline).
- `load_authorized_keys(path: &Path) -> Result<HashSet<[u8; 32]>, ProtoError>`:
  - Parses one hex-encoded 32-byte Ed25519 public key per non-empty, non-`#` line.
  - Returns `ProtoError::InvalidKeyFile` on malformed hex or wrong length.

### Authenticated Handshake (`crates/yukon-proto/src/handshake.rs`)
- **Responder** (`accept_handshake(stream, authorized_keys: Option<&HashSet<[u8; 32]>>)`):
  1. Generates 32-byte random `nonce` and ephemeral `x25519_dalek::EphemeralSecret`.
  2. Sends `AuthChallenge { nonce, ephemeral_x25519: pub_r }`.
  3. Receives `AuthResponse { ed25519_pub, ephemeral_x25519: pub_i, signature }`.
  4. If `authorized_keys` is `Some(set)` and `!set.contains(&ed25519_pub)`, returns `ProtoError::UnauthorizedPeer`.
  5. Verifies Ed25519 `signature` over transcript `b"yukon-v1" || nonce || pub_r || pub_i`.
  6. Computes X25519 shared secret and derives `(tx_key, rx_key)` via HKDF-BLAKE2b (or HKDF-SHA256) with salt `nonce` and distinct info labels (`b"r2i"`, `b"i2r"`).
  7. Returns `EncryptedStream` + peer `ed25519_pub`.
- **Initiator** (`initiate_handshake(stream, signing_key: &SigningKey)`):
  1. Receives `AuthChallenge { nonce, ephemeral_x25519: pub_r }`.
  2. Generates ephemeral X25519 secret (`pub_i`), signs transcript `b"yukon-v1" || nonce || pub_r || pub_i` with `signing_key`.
  3. Sends `AuthResponse { ed25519_pub, ephemeral_x25519: pub_i, signature }`.
  4. Derives complementary `(tx_key, rx_key)` (`b"i2r"` for tx, `b"r2i"` for rx) and returns `EncryptedStream`.

### Encrypted Channel (`crates/yukon-proto/src/cipher.rs`)
- `EncryptedStream<S>` wraps an async stream with `tx_cipher`, `rx_cipher`, `tx_nonce: u64`, `rx_nonce: u64`.
- `send_packet(msg_type, timestamp_us, plaintext)`:
  - Builds 12-byte nonce `[0, 0, 0, 0, tx_nonce_le_bytes..]`, increments `tx_nonce` (checked; error on overflow).
  - Encrypts `plaintext` with ChaCha20-Poly1305 using 10-byte header (with `payload_len = ciphertext.len()`) as AAD.
  - Writes header + ciphertext.
- `recv_packet() -> Result<(FrameHeader, Vec<u8>), ProtoError>`:
  - Reads header + ciphertext, builds 12-byte nonce from `rx_nonce`, increments `rx_nonce`, decrypts with header AAD.
  - Returns `ProtoError::DecryptionFailed` on tag mismatch.

## Acceptance

This spec is a library prerequisite with a test-only checkpoint (no standalone CLI yet):
- `crates/yukon-proto/src/keys.rs` unit tests: `test_keypair_generate_and_reload`, `test_authorized_keys_parsing`.
- `crates/yukon-proto/src/handshake.rs` async tests: `test_handshake_success_and_encrypted_roundtrip`, `test_handshake_rejects_unauthorized_peer`, `test_handshake_rejects_forged_signature`.
- `crates/yukon-proto/src/cipher.rs` unit tests: `test_incremental_nonce_and_tamper_detection`.
- `make quality` exits `0`.

## Out of scope

- Direct host and viewer binaries (`005`..`007`).
- Rendezvous server and relay integration (`008`, `009`).

## Tasks

Check a box only in the change that implements that task. One change implements one task and stops. Set this spec to `done` in [INDEX.md](INDEX.md) only when every box is checked. Prefer one git commit per task.

- [x] 004.1 Implement Ed25519 key persistence and `authorized_keys` — add `crates/yukon-proto/src/keys.rs` with file generation/reload and unit tests.
- [x] 004.2 Implement `EncryptedStream` ChaCha20-Poly1305 framing — add `crates/yukon-proto/src/cipher.rs` with incremental nonces, header AAD, and tamper tests.
- [x] 004.3 Implement X25519+Ed25519 handshake — add `crates/yukon-proto/src/handshake.rs` deriving directional session keys and loopback integration tests.
