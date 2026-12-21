# 003 — Protocol framing

- Status: `done`
- Depends on: `001`, `002`

## Goal

Implement the shared `yukon-proto` TCP transport configuration (`TCP_NODELAY`), fixed 10-byte Little-Endian frame header, `PacketType` registry, and payload codecs with unit tests.

## Invariants

From [000-constitution.md](000-constitution.md):
- Every TCP socket sets `TCP_NODELAY = true` via `yukon_proto::transport::configure_socket`.
- Header is strictly 10 bytes Little-Endian: `magic: u8 (0x52)`, `msg_type: u8`, `timestamp_us: u32 LE`, `payload_len: u32 LE`.
- Maximum payload length is bounded (`MAX_PAYLOAD_LEN = 16 * 1024 * 1024` bytes) to prevent OOM DoS.
- Pure Rust, no `todo!()` or `unimplemented!()`.

## Behavior

### Frame Header (`crates/yukon-proto/src/frame.rs`)
```rust
pub const PROTOCOL_MAGIC: u8 = 0x52;
pub const HEADER_LEN: usize = 10;
pub const MAX_PAYLOAD_LEN: u32 = 16 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameHeader {
    pub magic: u8,
    pub msg_type: PacketType,
    pub timestamp_us: u32,
    pub payload_len: u32,
}
```
- `FrameHeader::to_bytes(&self) -> [u8; 10]` encodes Little-Endian.
- `FrameHeader::from_bytes(buf: &[u8; 10]) -> Result<Self, ProtoError>` validates `magic == 0x52`, valid `PacketType`, and `payload_len <= MAX_PAYLOAD_LEN`.
- Exact error variants: `ProtoError::InvalidMagic(u8)`, `ProtoError::UnknownPacketType(u8)`, `ProtoError::PayloadTooLarge(u32)`, `ProtoError::InvalidPayload(&'static str)`, `ProtoError::Io(std::io::Error)`.

### `PacketType` (`crates/yukon-proto/src/packet.rs`)
- `#[repr(u8)]` enum with `TryFrom<u8>`:
  - `0x01 AuthChallenge`, `0x02 AuthResponse`
  - `0x10 RegisterHost`, `0x11 LookupHost`, `0x12 LookupResult`, `0x13 RelayRequest`, `0x14 RelayBind`
  - `0x20 VideoKeyframe`, `0x21 VideoDelta`, `0x22 RequestKeyframe`
  - `0x30 MouseMove`, `0x31 MouseButton`, `0x32 MouseScroll`, `0x33 KeyEvent`
  - `0xFE Ping`, `0xFF Pong`

### Typed Payloads (`crates/yukon-proto/src/payload.rs`)
- Little-Endian binary encoders/decoders for every structured payload:
  - `AuthChallenge { nonce: [u8; 32], ephemeral_x25519: [u8; 32] }` (64 B)
  - `AuthResponse { ed25519_pub: [u8; 32], ephemeral_x25519: [u8; 32], signature: [u8; 64] }` (128 B)
  - `RegisterHost { host_id: String, local_port: u16, endpoints: Vec<String> }`
  - `LookupHost { host_id: String }` (empty string requests host list for `--list`)
  - `LookupResult { found: bool, endpoints: Vec<String>, relay_token: Option<[u8; 16]>, host_list: Vec<String> }`
  - `RelayToken { session_token: [u8; 16] }` (shared by `RelayRequest` and `RelayBind`)
  - `MouseMove { x: u16, y: u16 }` (4 B LE, normalized `0..=65535`)
  - `MouseButton { button: u8, state: u8 }` (2 B)
  - `MouseScroll { dx: i16, dy: i16 }` (4 B LE)
  - `KeyEvent { scancode: u16, state: u8 }` (3 B LE)

### Async Frame I/O (`crates/yukon-proto/src/transport.rs`)
- `configure_socket(stream: &TcpStream) -> io::Result<()>` sets `set_nodelay(true)`.
- `write_raw_frame<W: AsyncWrite + Unpin>(w: &mut W, msg_type: PacketType, timestamp_us: u32, payload: &[u8]) -> Result<(), ProtoError>`
- `read_raw_frame<R: AsyncRead + Unpin>(r: &mut R) -> Result<(FrameHeader, Vec<u8>), ProtoError>`

## Acceptance

This spec is a library prerequisite with a test-only checkpoint (no standalone CLI yet):
- `crates/yukon-proto/src/frame.rs` unit tests: `test_header_roundtrip_le`, `test_header_rejects_bad_magic`, `test_header_rejects_oversized_payload`.
- `crates/yukon-proto/src/packet.rs` unit tests: `test_all_packet_types_roundtrip`, `test_unknown_packet_type_rejected`.
- `crates/yukon-proto/src/payload.rs` unit tests: roundtrip tests for `AuthChallenge`, `AuthResponse`, `RegisterHost`, `LookupHost`, `LookupResult`, `RelayToken`, `MouseMove`, `MouseButton`, `MouseScroll`, `KeyEvent`.
- `crates/yukon-proto/src/transport.rs` async test: `test_raw_frame_roundtrip_tcp_nodelay` over loopback TCP verifying `stream.nodelay() == Ok(true)`.
- `make quality` exits `0`.

## Out of scope

- Ed25519 key persistence, X25519 handshake, and ChaCha20-Poly1305 encryption (`004`).

## Tasks

Check a box only in the change that implements that task. One change implements one task and stops. Set this spec to `done` in [INDEX.md](INDEX.md) only when every box is checked. Prefer one git commit per task.

- [x] 003.1 Define `ProtoError` and `PacketType` — implement `crates/yukon-proto/src/error.rs` and `packet.rs` with `TryFrom<u8>` and unit tests.
- [x] 003.2 Implement `FrameHeader` — add 10-byte LE `to_bytes`/`from_bytes` with `0x52` magic and length bounds in `crates/yukon-proto/src/frame.rs` plus unit tests.
- [x] 003.3 Implement typed payload codecs — add LE encoders/decoders for all control, auth, and input payloads in `crates/yukon-proto/src/payload.rs` plus roundtrip tests.
- [x] 003.4 Implement async TCP framing — add `configure_socket` (`TCP_NODELAY = true`), `read_raw_frame`, and `write_raw_frame` in `crates/yukon-proto/src/transport.rs` plus loopback test.
