# Yukon

Ultra-lightweight native Rust remote desktop suite with direct IP-to-IP streaming and optional rendezvous and zero-copy relay connectivity.

*[Leia em Português](README-PT.md)*

## Highlights

- Pure-Rust end-to-end encryption using ephemeral X25519 key exchange, HKDF-SHA256, and ChaCha20-Poly1305 AEAD — authenticated via simple host password or existing OpenSSH Ed25519 keys (`~/.ssh`)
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

- `yukon-server`
- `yukon-host`
- `yukon-viewer`

### Cross-Compilation

Static Linux (`musl`):

```bash
rustup target add x86_64-unknown-linux-musl
cargo build --manifest-path yukon/Cargo.toml --release --target x86_64-unknown-linux-musl --workspace
# Or via helper target (pass e.g. "-p yukon-server" to .make/cross.sh musl if static X11 libs are absent):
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

#### Quick Start with Host Password (Zero Key Files)

1. Start the host agent on the target machine — with no auth flags it generates an ephemeral session password (`xxxx-xxxx`), or you can set a fixed password via `--password`, `--password-file`, or `YUKON_PASSWORD`:

```bash
yukon-host --listen 0.0.0.0:21118 --fps 30 --bitrate 2000000
# Or with a fixed password:
yukon-host --listen 0.0.0.0:21118 --password "my-lan-secret"
```

2. Connect directly from the viewer (prompts securely with echo disabled, or accepts `--password` / `YUKON_PASSWORD`):

```bash
yukon-viewer --ip 192.168.1.50:21118
```

#### Passwordless Access with OpenSSH Keys (`~/.ssh`)

1. Start `yukon-host` with `--ssh-auth` to authorize Ed25519 keys from `~/.ssh/authorized_keys` (hot-reloaded on every connection; combine with `--password` to allow both):

```bash
yukon-host --listen 0.0.0.0:21118 --ssh-auth
```

2. Connect from any machine whose `~/.ssh/id_ed25519` (or `-i <path>`) is listed in the host's `authorized_keys`:

```bash
yukon-viewer --ip 192.168.1.50:21118
# Or with a specific OpenSSH key:
yukon-viewer --ip 192.168.1.50:21118 -i ~/.ssh/id_ed25519
```

### Rendezvous and Zero-Copy Relay

1. Start the rendezvous server on a reachable machine (optionally restricting which hosts may register via `--auth-hosts`):

```bash
yukon-server --bind 0.0.0.0:21116
# With host Ed25519 allowlist:
yukon-server --bind 0.0.0.0:21116 --auth-hosts /etc/yukon/auth_hosts
```

2. Run `yukon-host` in dual mode so it serves direct LAN/VPN viewers while staying registered on the rendezvous server (with automatic 1 s–30 s exponential backoff):

```bash
yukon-host --listen 0.0.0.0:21118 --server 203.0.113.10:21116 --id office-pc
```

3. List online hosts registered on the rendezvous server:

```bash
yukon-viewer --server 203.0.113.10:21116 --list
```

4. Connect with Smart Connect (attempts direct TCP for 400 ms and falls back automatically to zero-copy relay):

```bash
yukon-viewer --server 203.0.113.10:21116 --id office-pc
```

### Local Viewer Shortcuts

These shortcuts are intercepted locally by `yukon-viewer` and are never forwarded to the remote host:

- `Ctrl + Alt + Shift + Q` — close the session and exit cleanly
- `Ctrl + Alt + Shift + F` — toggle borderless fullscreen mode

## Configuration

Yukon supports two end-to-end authentication methods (individually or simultaneously):

- **Host Password** — configured via `--password <secret>`, `--password-file <path>`, or the `YUKON_PASSWORD` environment variable. When no auth flag is provided on `yukon-host`, an ephemeral `xxxx-xxxx` session password is generated automatically on startup (disable with `--no-random-password`). Passwords never cross the wire in plaintext and failed attempts incur a 500 ms responder delay.
- **OpenSSH Ed25519 Keys (`~/.ssh`)** — pass `--ssh-auth` (uses `~/.ssh/authorized_keys`) or `--authorized-keys <file>` on `yukon-host`. Both standard `ssh-ed25519` lines (non-Ed25519 entries like `ssh-rsa` are skipped cleanly) and legacy 64-char hex keys are supported, and the file is hot-reloaded on every connection without restarting the host. On `yukon-viewer`, `~/.ssh/id_ed25519` is auto-detected (or pass `-i <path>`), including passphrase-protected keys.
- **Rendezvous Host Allowlist** — `yukon-server --auth-hosts <file>` accepts both `ssh-ed25519` and 64-char hex Ed25519 public keys; `yukon-host` generates `host.key`/`host.pub` (mode `0600` on Unix) only when `--server` or `--key-dir` is used.

## Project Layout

```text
yukon/
├── crates/yukon-proto/   # Shared binary framing, payloads, and pure-Rust E2E crypto
├── crates/yukon-server/  # Stateless DashMap registry and zero-copy TCP relay binary
├── crates/yukon-host/    # Screen capture, H.264 encoder, input injector, and host agent
└── crates/yukon-viewer/  # Native winit + softbuffer UI, OpenH264 decoder, and Smart Connect
.make/                    # Build, test, quality, cross-compilation, and smoke scripts
docs/                     # Technical guides (docs/protocol.md, docs/architecture.md)
Makefile                  # Top-level task orchestrator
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
