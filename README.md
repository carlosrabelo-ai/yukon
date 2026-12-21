# Yukon

Ultra-lightweight native Rust remote desktop suite with direct IP-to-IP streaming and optional rendezvous and zero-copy relay connectivity.

*[Leia em Português](README-PT.md)*

## Highlights

- Pure-Rust end-to-end encryption using Ed25519 identity keys, ephemeral X25519 key exchange, HKDF-SHA256, and ChaCha20-Poly1305 AEAD
- Direct IP-to-IP operation for LAN and VPN networks with zero external infrastructure
- Optional stateless rendezvous registry and blind zero-copy TCP relay using in-memory `DashMap`
- Smart Connect probes direct endpoints with a strict 400 ms timeout before falling back automatically to relay
- On-demand screen capture and H.264 encoding that stay idle with zero CPU usage when no viewer is connected
- Native `winit` and `softbuffer` viewer with aspect-ratio letterboxing, normalized cursor input, and local shortcut interception
- Stripped, size-optimized native binaries built with static OpenH264 and zero OpenSSL, FFmpeg, Electron, or WebView dependencies

## Prerequisites

- **Rust toolchain (1.85+)** — required to build from source (`rustup`, `cargo`, `rustfmt`, `clippy`)
- **musl-tools** *(optional)* — required for `x86_64-unknown-linux-musl` cross-compilation (`sudo apt install musl-tools`)
- **mingw-w64** *(optional)* — required for `x86_64-pc-windows-gnu` cross-compilation (`sudo apt install mingw-w64`)

## Installation

### Build from Source

```bash
cargo build --manifest-path yukon/Cargo.toml --release --workspace
```

Or using the root `Makefile`:

```bash
make release
```

This produces three stripped release binaries under `yukon/target/release/`:

- `rendezvous-server`
- `remote-host`
- `remote-viewer`

### Cross-Compilation

Static Linux (`musl`):

```bash
rustup target add x86_64-unknown-linux-musl
cargo build --manifest-path yukon/Cargo.toml --release --target x86_64-unknown-linux-musl --workspace
# Or via helper target (pass e.g. "-p rendezvous-server" to .make/cross.sh musl if static X11 libs are absent):
make build-musl
```

Windows (`MinGW-w64`):

```bash
rustup target add x86_64-pc-windows-gnu
cargo build --manifest-path yukon/Cargo.toml --release --target x86_64-pc-windows-gnu --workspace
# Or via helper target:
make build-windows
```

## Usage

### Direct IP-to-IP Mode

1. Generate the viewer keypair on first run (or start `remote-viewer` once to print its public key) and append `viewer.pub` to the host's `authorized_keys` file.
2. Start the host agent on the target machine:

```bash
remote-host --listen 0.0.0.0:21118 --fps 30 --bitrate 2000000
```

3. Connect directly from the viewer:

```bash
remote-viewer --ip 192.168.1.50:21118
```

### Rendezvous and Zero-Copy Relay

1. Start the rendezvous server on a reachable machine (optionally restricting which hosts may register via `--auth-hosts`):

```bash
rendezvous-server --bind 0.0.0.0:21116
# With host Ed25519 allowlist:
rendezvous-server --bind 0.0.0.0:21116 --auth-hosts /etc/yukon/auth_hosts
```

2. Run `remote-host` in dual mode so it serves direct LAN/VPN viewers while staying registered on the rendezvous server (with automatic 1 s–30 s exponential backoff):

```bash
remote-host --listen 0.0.0.0:21118 --server 203.0.113.10:21116 --id office-pc
```

3. List online hosts registered on the rendezvous server:

```bash
remote-viewer --server 203.0.113.10:21116 --list
```

4. Connect with Smart Connect (attempts direct TCP for 400 ms and falls back automatically to zero-copy relay):

```bash
remote-viewer --server 203.0.113.10:21116 --id office-pc
```

### Local Viewer Shortcuts

These shortcuts are intercepted locally by `remote-viewer` and are never forwarded to the remote host:

- `Ctrl + Alt + Shift + Q` — close the session and exit cleanly
- `Ctrl + Alt + Shift + F` — toggle borderless fullscreen mode

## Configuration

Yukon uses zero-config Ed25519 key files stored in the directory passed to `--key-dir` (default: current working directory `.`):

- `host.key` / `host.pub` — generated automatically on first run by `remote-host` (private key permissions set to `0600` on Unix)
- `viewer.key` / `viewer.pub` — generated automatically on first run by `remote-viewer` (private key permissions set to `0600` on Unix)
- `authorized_keys` — one 64-character hex Ed25519 public key per line (blank lines and `#` comments ignored); read by `remote-host` (`--authorized-keys <file>`) and optionally by `rendezvous-server` (`--auth-hosts <file>`)

Host authentication is fail-closed: if `authorized_keys` is missing or empty, `remote-host` rejects every viewer connection.

## Project Layout

```text
yukon/
├── crates/proto/              # Shared binary framing, payloads, and pure-Rust E2E crypto
├── crates/rendezvous-server/  # Stateless DashMap registry and zero-copy TCP relay binary
├── crates/remote-host/        # Screen capture, H.264 encoder, input injector, and host agent
└── crates/remote-viewer/      # Native winit + softbuffer UI, OpenH264 decoder, and Smart Connect
.make/                         # Build, test, quality, cross-compilation, and smoke scripts
docs/                          # Technical guides (docs/protocol.md, docs/architecture.md)
Makefile                       # Top-level task orchestrator
```

See [Protocol & Cryptography](docs/protocol.md) and [System Architecture](docs/architecture.md) for wire-level and internal design details.

## Development

```bash
make build           # Build workspace (debug)
make release         # Build stripped, size-optimized release binaries
make test            # Run workspace unit and integration tests
make quality         # Run rustfmt, clippy (-D warnings), tests, and dependency audits
make smoke           # Run end-to-end smoke check against release binaries
make build-musl      # Cross-compile release binaries for x86_64-unknown-linux-musl
make build-windows   # Cross-compile release binaries for x86_64-pc-windows-gnu
make clean           # Remove build artifacts
```

## License

This project is licensed under the MIT License — see [LICENSE](LICENSE) for details.
