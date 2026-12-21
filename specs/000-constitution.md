# 000 — Constitution

- Status: `done`
- Depends on: none

## Goal

Lock the architectural rules, Rust workspace layout, dependency restrictions, binary wire protocol, pure-Rust cryptography invariants, and verification standards for Yukon so implementations do not drift across specifications.

## Language

Code, comments, commit messages, specifications, and technical files are English. Files named `*-PT.md` are Brazilian Portuguese.

## Workspace

The repository places the Cargo workspace under `yukon/` and root orchestration files at the repository root.

| Directory / File | Role |
| --- | --- |
| `Makefile` | Build, test, quality, and cross-compile orchestrator |
| `.make/` | Bash helper scripts (`build.sh`, `test.sh`, `quality.sh`, `clean.sh`) |
| `yukon/Cargo.toml` | Cargo workspace root (`resolver = "2"`) and `[profile.release]` |
| `yukon/crates/proto/` | Shared library crate: TCP framing, `PacketType`, E2E crypto, key storage |
| `yukon/crates/rendezvous-server/` | Binary crate: in-memory host registry (`DashMap`) and zero-copy relay |
| `yukon/crates/remote-host/` | Binary crate: dual direct/relay host, screen capture, H.264 encode, input inject |
| `yukon/crates/remote-viewer/` | Binary crate: Smart Connect client, `winit` window, `openh264` decode, input capture |
| `specs/` | Architectural specifications governing the project |
| `LICENSE` | Project license (required from the first commit / `001`) |
| `README.md` | English overview (stub in `001`; full depth in `010`) |
| `README-PT.md` | Brazilian Portuguese overview (stub in `001`; full depth in `010`) |
| `docs/` | Public technical guides (created and populated in `010`, not in `001`) |

## Target environment & Rust standards

- **Toolchain**: Rust 2021 edition, Cargo workspace with `resolver = "2"`.
- **Mandatory `[profile.release]`** in `yukon/Cargo.toml`:
  ```toml
  [profile.release]
  opt-level = "z"
  lto = true
  codegen-units = 1
  panic = "abort"
  strip = true
  ```
- **Forbidden dependencies** (must never appear in any `Cargo.toml` or `Cargo.lock`):
  - OpenSSL (`openssl`, `openssl-sys`, `native-tls`)
  - External FFmpeg (`ffmpeg-next`, `ffmpeg-sys*`, or shelling out to `ffmpeg`)
  - Heavy UI/Web frameworks: Electron, WebView, Tauri, `egui`, `iced`, `gtk`, `qt`
- **Pure-Rust cryptography**: `ed25519-dalek`, `x25519-dalek`, `chacha20poly1305`, `rand`, and `blake2` or `hkdf`.
- **Completeness**: Zero `todo!()`, `unimplemented!()`, or omitted critical code paths.
- **Formatting & Quality**: `cargo fmt --check`, `cargo clippy --workspace --all-targets -- -D warnings`, and `cargo test --workspace` must pass via `make quality`.

## Wire protocol & cryptographic model

### Transport
- TCP with `TCP_NODELAY = true` set immediately on every connected or accepted socket.

### Fixed 10-Byte Header (Little-Endian)

| Offset | Size | Type | Field | Invariant |
| --- | --- | --- | --- | --- |
| `0` | 1 B | `u8` | `magic` | Must equal `0x52` |
| `1` | 1 B | `u8` | `msg_type` | Valid `PacketType` discriminant |
| `2` | 4 B | `u32` LE | `timestamp_us` | Monotonic microsecond timestamp |
| `6` | 4 B | `u32` LE | `payload_len` | Bounded payload length (`<= 16 MiB`) |

### `PacketType` Vocabulary

| Code | Variant | Implemented in |
| --- | --- | --- |
| `0x01` | `AuthChallenge` | `003`, `004` |
| `0x02` | `AuthResponse` | `003`, `004` |
| `0x10` | `RegisterHost` | `003`, `008`, `009` |
| `0x11` | `LookupHost` | `003`, `008`, `009` |
| `0x12` | `LookupResult` | `003`, `008`, `009` |
| `0x13` | `RelayRequest` | `003`, `008`, `009` |
| `0x14` | `RelayBind` | `003`, `008`, `009` |
| `0x20` | `VideoKeyframe` | `003`, `006`, `007` |
| `0x21` | `VideoDelta` | `003`, `006`, `007` |
| `0x22` | `RequestKeyframe` | `003`, `006`, `007` |
| `0x30` | `MouseMove` | `003`, `006`, `007` |
| `0x31` | `MouseButton` | `003`, `006`, `007` |
| `0x32` | `MouseScroll` | `003`, `006`, `007` |
| `0x33` | `KeyEvent` | `003`, `006`, `007` |
| `0xFE` | `Ping` | `003`, `008`, `009` |
| `0xFF` | `Pong` | `003`, `008`, `009` |

### E2E Security Invariants
- Ed25519 identity keypairs are generated and persisted on first run (`host.key`/`host.pub`, `viewer.key`/`viewer.pub`).
- X25519 ephemeral key exchange is authenticated by Ed25519 signatures and checked against `authorized_keys` (host) or `--auth-hosts` (rendezvous server).
- All post-handshake packets are encrypted with ChaCha20-Poly1305 using strictly incremental nonces.
- `rendezvous-server` relays encrypted bytes via `tokio::io::copy_bidirectional` and never holds session keys.

## Specs are the definition

Behavior is whatever the spec text says. A spec does not point to an external repository or unstated behavior. All interfaces, crate boundaries, wire layouts, CLI flags, error messages, and behaviors live within these files.

## Tests & validation

- Unit tests in `crates/proto`, `crates/rendezvous-server`, `crates/remote-host`, and `crates/remote-viewer`.
- Loopback integration tests verifying handshake, relay bridging, and Smart Connect fallback.
- `make quality` runs formatting, clippy, tests, forbidden-dependency audit, and `todo!()`/`unimplemented!()` checks.

## Work order

Specs follow numerical order: `000` through `011`. When extending or implementing:
- Specs begin as `draft` or `specified`.
- Exactly one spec is `implementing` at a time.
- Tasks are checked off one by one, with passing tests before marking the spec `done`.
- Implement code and tests for feature specs before public documentation specs. Root `README.md` / `README-PT.md` stubs and `LICENSE` are required in `001`; full bilingual README depth and `docs/` run last in `011`.

## Out of scope

This spec does not implement executable code or workspace files.

## Tasks

None. This constitution is inherited by all subsequent specifications.
