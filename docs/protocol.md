# Yukon Wire Protocol and Cryptography

This document specifies the binary wire format, packet discriminators, payload encodings, and end-to-end (E2E) cryptographic handshake implemented in `yukon/crates/yukon-proto`.

## Transport Assumptions

- All connections use TCP with `TCP_NODELAY = true` (`yukon_proto::configure_socket`) to eliminate Nagle latency on interactive mouse, keyboard, and video frames.
- Multi-byte integers are encoded in **Little-Endian (LE)** byte order.
- Maximum payload length is capped at **16 MiB** (`16 * 1024 * 1024` bytes) to bound memory allocation on untrusted input.

## Frame Header (10 Bytes)

Every packet on the wire (both pre-encryption and AEAD-encrypted) begins with a fixed 10-byte Little-Endian header:

| Offset | Size | Field | Description |
| --- | --- | --- | --- |
| `0` | 1 byte | `magic` | Fixed protocol magic byte `0x52` (`'R'`) |
| `1` | 1 byte | `msg_type` | `PacketType` discriminator |
| `2..6` | 4 bytes | `timestamp_us` | `u32` LE monotonic timestamp or sequence tag in microseconds |
| `6..10` | 4 bytes | `payload_len` | `u32` LE byte length of the body immediately following the header |

Headers with `magic != 0x52`, an unknown `msg_type`, or `payload_len > 16 MiB` are rejected immediately.

## Packet Types

| Code | Name | Direction | Description |
| --- | --- | --- | --- |
| `0x01` | `AuthChallenge` | Responder → Initiator | 32-byte random nonce + 32-byte ephemeral X25519 pubkey + 1-byte `auth_methods` bitmask |
| `0x02` | `AuthResponse` | Initiator → Responder | Method tag (`0x01` Ed25519 signature or `0x02` X25519+PSK password proof) |
| `0x10` | `RegisterHost` | Host → Rendezvous | Registers `host_id`, `local_port`, and advertised LAN/VPN endpoints |
| `0x11` | `LookupHost` | Viewer → Rendezvous | Queries endpoints + relay token for `host_id`, or lists online hosts when empty |
| `0x12` | `LookupResult` | Rendezvous → Viewer | Discovery flags, optional 16-byte relay token, endpoints, and sorted host list |
| `0x13` | `RelayRequest` | Rendezvous → Host | Instructs a registered host to open an outbound `RelayBind` data tunnel |
| `0x14` | `RelayBind` | Host / Viewer → Rendezvous | Binds a TCP socket to a 16-byte relay `session_token` for zero-copy bridging |
| `0x20` | `VideoKeyframe` | Host → Viewer | Annex-B H.264 IDR/I keyframe payload |
| `0x21` | `VideoDelta` | Host → Viewer | Annex-B H.264 P-frame delta payload |
| `0x22` | `RequestKeyframe` | Viewer → Host | Empty payload requesting an immediate IDR keyframe |
| `0x30` | `MouseMove` | Viewer → Host | Normalized pointer coordinates `(x: u16, y: u16)` in `0..=65535` |
| `0x31` | `MouseButton` | Viewer → Host | Mouse button code (`1=Left, 2=Middle, 3=Right`) and press state (`1/0`) |
| `0x32` | `MouseScroll` | Viewer → Host | Signed scroll deltas `(dx: i16, dy: i16)` in 120-unit detents |
| `0x33` | `KeyEvent` | Viewer → Host | Linux evdev `scancode: u16` LE and press state (`1=Down, 0=Up`) |
| `0xFE` | `Ping` | Bidirectional | Heartbeat probe (opaque payload echoed back) |
| `0xFF` | `Pong` | Bidirectional | Heartbeat reply and host registration confirmation |

## Payload Layouts

Strings are length-prefixed with a `u16` LE byte count followed by UTF-8 bytes. String vectors are prefixed with a `u16` LE item count followed by each length-prefixed string.

- **`AuthChallenge` (`0x01`, 65 bytes; legacy 64 bytes accepted)**: `nonce: [u8; 32] || ephemeral_x25519: [u8; 32] || auth_methods: u8` (`0x01 = ED25519`, `0x02 = PASSWORD`, `0x03 = BOTH`; legacy 64-byte challenges default to `0x01`)
- **`AuthResponse` (`0x02`)**:
  - Ed25519 (129 bytes; legacy untagged 128 bytes accepted): `[0x01] || ed25519_pub: [u8; 32] || ephemeral_x25519: [u8; 32] || signature: [u8; 64]`
  - Password (65 bytes): `[0x02] || ephemeral_x25519: [u8; 32] || proof: [u8; 32]`
- **`RegisterHost` (`0x10`)**: `host_id: String || local_port: u16 LE || endpoints: Vec<String>`
- **`LookupHost` (`0x11`)**: `host_id: String` (empty string `""` enumerates all online hosts)
- **`LookupResult` (`0x12`)**:
  - `flags: u8` (`0x01 = FOUND`, `0x02 = HAS_RELAY_TOKEN`)
  - optional `relay_token: [u8; 16]` (present iff `flags & 0x02 != 0`)
  - `endpoints: Vec<String>`
  - `host_list: Vec<String>`
- **`RelayRequest` (`0x13`) / `RelayBind` (`0x14`, 16 bytes)**: `session_token: [u8; 16]`
- **`MouseMove` (`0x30`, 4 bytes)**: `x: u16 LE || y: u16 LE` (`0..=65535`)
- **`MouseButton` (`0x31`, 2 bytes)**: `button: u8 || state: u8`
- **`MouseScroll` (`0x32`, 4 bytes)**: `dx: i16 LE || dy: i16 LE`
- **`KeyEvent` (`0x33`, 3 bytes)**: `scancode: u16 LE || state: u8`

## End-to-End Cryptography

All cryptographic primitives and OpenSSH key parsers are implemented in pure Rust (`ed25519-dalek`, `x25519-dalek`, `hkdf`, `sha2`, `chacha20poly1305`, `ssh-key`) with zero OpenSSL dependencies.

### Identity Keys, OpenSSH, and Authorization

- `authorized_keys` files (e.g., `~/.ssh/authorized_keys` via `--ssh-auth`, or `--authorized-keys <file>` / `--auth-hosts <file>`) accept both standard OpenSSH `ssh-ed25519 <base64> [comment]` lines (including key options; non-Ed25519 algorithms such as `ssh-rsa` or `ecdsa-sha2-*` are skipped cleanly) and legacy 64-character lowercase hex Ed25519 public keys.
- `yukon-viewer` reads OpenSSH Ed25519 private keys (`~/.ssh/id_ed25519` or `-i <path>`), including passphrase-encrypted keys decrypted in pure Rust.
- Legacy `host.key`/`host.pub` files (`0600` on Unix) are generated only when `yukon-host` is configured with `--server` (rendezvous) or `--key-dir`.

### Dual-Method Authenticated Handshake

1. Responder generates `nonce <- OsRng (32B)` and ephemeral `(sk_r, pk_r)` and sends `AuthChallenge(nonce, pk_r, auth_methods)`.
2. Initiator chooses an advertised method (`0x01` Ed25519 or `0x02` Password), generates ephemeral `(sk_i, pk_i)`, and replies with `AuthResponse`:

#### Method `0x01` — OpenSSH / Ed25519 Key

```text
transcript = b"yukon-v1" (8B) || nonce (32B) || pk_r (32B) || pk_i (32B)   [104 bytes]
sig        = Ed25519.Sign(id_sk, transcript)
shared     = X25519(sk, pk_peer)
(k_r2i, k_i2r) = HKDF-SHA256(salt=nonce, ikm=shared, info=b"r2i" / b"i2r")
```

Responder checks `id_pk` against the live `authorized_keys` set (reloaded per connection) and verifies `sig` with `verify_strict`.

#### Method `0x02` — Host Password (X25519 + PSK)

```text
psk        = SHA256(b"yukon-psk-v1" || password_utf8)
shared     = X25519(sk, pk_peer)
ikm        = shared (32B) || psk (32B)                                     [64 bytes]
transcript = b"yukon-v2" (8B) || [0x02] || nonce (32B) || pk_r (32B) || pk_i (32B)  [105 bytes]
proof      = HKDF-SHA256(salt=nonce, ikm=ikm, info=b"proof" || transcript) [32 bytes]
(k_r2i, k_i2r) = HKDF-SHA256(salt=nonce, ikm=ikm, info=b"r2i" / b"i2r")
```

- Passwords never travel in plaintext over the wire; ephemeral X25519 ensures forward secrecy for every session.
- Responder verifies `proof` in constant time and sleeps `500ms` before rejecting invalid attempts to throttle brute-force guessing.

### AEAD Stream Framing

Once the handshake succeeds, the TCP stream upgrades to `EncryptedStream` using **ChaCha20-Poly1305**:

- Each direction maintains an independent strictly monotonic `u64` counter starting at `0`, encoded into a 12-byte nonce as `[0, 0, 0, 0] || counter.to_le_bytes()`. Overflowing `u64::MAX` terminates the session (`NonceOverflow`).
- The 10-byte plaintext `FrameHeader` (with `payload_len = plaintext.len() + 16`) is bound as **Associated Authenticated Data (AAD)**, preventing header tampering, truncation, or packet-type substitution.
- The encrypted body is `ciphertext || poly1305_tag (16B)`. Any tampered header byte, ciphertext byte, or reordered packet fails authentication and closes the connection.
- Over a relayed connection, `yukon-server` bridges raw bytes via `tokio::io::copy_bidirectional` and never sees plaintext video or input payloads.
