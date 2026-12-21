# 001 — Foundation

- Status: `implementing`
- Depends on: `000`

## Goal

Bootstrap the repository with `LICENSE`, bilingual `README` stubs, `.gitignore`, and a compiling `yukon/` Cargo workspace whose three binaries (`rendezvous-server`, `remote-host`, `remote-viewer`) build and respond to `--help`.

## Invariants

From [000-constitution.md](000-constitution.md):
- Workspace root is `yukon/Cargo.toml` with `resolver = "2"` and members `crates/proto`, `crates/rendezvous-server`, `crates/remote-host`, `crates/remote-viewer`.
- `[profile.release]` sets `opt-level = "z"`, `lto = true`, `codegen-units = 1`, `panic = "abort"`, `strip = true`.
- No forbidden dependencies (OpenSSL, external FFmpeg, Electron, WebView, Tauri, `egui`, `iced`, `gtk`, `qt`).
- Zero `todo!()` or `unimplemented!()`.
- Bootstrap `LICENSE`, `README.md`, and `README-PT.md` stubs land in this foundation spec.

## Behavior

### Repository bootstrap files
- `LICENSE`: MIT license text.
- `.gitignore`: ignores `yukon/target/`, `*.key`, `*.pub`, OS/editor noise.
- `README.md`: short English stub with project name, one-line purpose, and `cargo build --release` pointer.
- `README-PT.md`: short Brazilian Portuguese stub mirroring `README.md`.

### Cargo workspace (`yukon/Cargo.toml`)
- Declares `[workspace]` with `resolver = "2"` and all 4 crates.
- Declares `[workspace.package]` (`edition = "2021"`, `version = "0.1.0"`) and `[profile.release]` exactly as specified in `000`.

### Initial crate skeletons
- `crates/proto`: library crate exporting `pub const PROTOCOL_MAGIC: u8 = 0x52;`.
- `crates/rendezvous-server`: binary crate parsing `--help` / `--version` (via `clap` or lightweight argument parser) and printing usage cleanly.
- `crates/remote-host`: binary crate parsing `--help` / `--version` and printing usage cleanly.
- `crates/remote-viewer`: binary crate parsing `--help` / `--version` and printing usage cleanly.

## Acceptance

- `LICENSE`, `.gitignore`, `README.md`, and `README-PT.md` exist at repository root.
- `cargo check --manifest-path yukon/Cargo.toml --workspace` exits `0`.
- `cargo run --manifest-path yukon/Cargo.toml --bin rendezvous-server -- --help` prints usage and exits `0`.
- `cargo run --manifest-path yukon/Cargo.toml --bin remote-host -- --help` prints usage and exits `0`.
- `cargo run --manifest-path yukon/Cargo.toml --bin remote-viewer -- --help` prints usage and exits `0`.

## Out of scope

- `Makefile` and `.make/` quality harness (`002`).
- Wire framing and packet serialization (`003`).
- E2E cryptography (`004`).
- Full bilingual `README` depth and `docs/` (`011`).

## Tasks

Check a box only in the change that implements that task. One change implements one task and stops. Set this spec to `done` in [INDEX.md](INDEX.md) only when every box is checked. Prefer one git commit per task.

- [x] 001.1 Bootstrap root files — create `LICENSE`, `.gitignore`, `README.md` stub, and `README-PT.md` stub at repository root.
- [x] 001.2 Create Cargo workspace — create `yukon/Cargo.toml` with `resolver = "2"`, 4 workspace members, and `[profile.release]`.
- [ ] 001.3 Scaffold `proto` crate — create `yukon/crates/proto/Cargo.toml` and `src/lib.rs` exporting `PROTOCOL_MAGIC = 0x52`, verified by `cargo check -p proto`.
- [ ] 001.4 Scaffold binary skeletons — create `Cargo.toml` and `src/main.rs` for `rendezvous-server`, `remote-host`, and `remote-viewer` with `--help` support, verified by `cargo check --workspace` and running `--help` on each binary.
