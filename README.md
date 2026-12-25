# Yukon

Ultra-lightweight native Rust remote desktop suite with direct IP-to-IP streaming, optional rendezvous and zero-copy relay connectivity, managed classroom service mode, and an embedded local Control Panel.

*[Leia em Português](README-PT.md)*

## Highlights

- Pure-Rust end-to-end encryption using ephemeral X25519 key exchange, HKDF-SHA256, and ChaCha20-Poly1305 AEAD — authenticated via simple host password or existing OpenSSH Ed25519 keys (`~/.ssh`)
- Direct IP-to-IP operation for LAN and VPN networks with zero external infrastructure
- Optional stateless rendezvous registry and blind zero-copy TCP relay using in-memory `DashMap`
- Smart Connect probes direct endpoints with a strict 400 ms timeout before falling back automatically to relay
- Native desktop capture across Linux Wayland (xdg-desktop-portal + PipeWire), zero-prompt Linux DRM/KMS (linear + GPU-tiled DMA-BUF via `dlopen`), Linux X11 (MIT-SHM + RandR), and Windows DXGI with cross-platform multi-monitor selection
- On-demand screen capture and H.264 encoding that stay idle with zero CPU usage when no viewer is connected
- Administrator-protected managed service mode (`systemd` on Linux and Windows Service via Win32 SCM) with `--view-only` input gating and salted SHA-256 admin password hashing (`--hash-password`)
- Embedded pure-Rust Web Control Panel (`0.0.0.0:4096` by default) for live monitor switching, view-only vs remote-control toggling, viewer password rotation, and admin-authenticated shutdown
- Native `winit` and `softbuffer` viewer with aspect-ratio letterboxing, normalized cursor input, and local shortcut interception
- Stripped, size-optimized native binaries built with static OpenH264 and zero OpenSSL, FFmpeg, Electron, or WebView dependencies

## Prerequisites

- **Rust toolchain (1.85+)** — required to build from source (`rustup`, `cargo`, `rustfmt`, `clippy`)
- **mingw-w64** *(optional)* — required for `x86_64-pc-windows-gnu` Windows cross-compilation (`sudo apt install mingw-w64`)

## Installation

### Build from Source

```bash
make build-linux
```

This builds three stripped Linux release binaries into `target/release/`:

- `target/release/yukon-server`
- `target/release/yukon-host`
- `target/release/yukon-viewer`

Install to `~/.local/bin` (default), set `PREFIX` for a custom prefix, or install to `/usr/local/bin` with `make install-system` (`sudo` only if needed). System-wide installation via Debian packages (`/usr/bin`) uses individual `.deb` files (`yukon-server`, `yukon-host`, `yukon-viewer`) installed manually with `dpkg`:

```bash
make install
make uninstall
make install-system     # Install binaries to /usr/local/bin (sudo only if needed)
make uninstall-system   # Remove binaries from /usr/local/bin
make package            # Build .deb packages into dist/
sudo dpkg -i dist/yukon-host_*_*.deb      # or yukon-viewer / yukon-server
```

### Windows Cross-Compilation

```bash
rustup target add x86_64-pc-windows-gnu
make build-windows
make package-windows
```

This builds `target/release/{yukon-server,yukon-host,yukon-viewer}.exe` and packages three Windows `.zip` archives into `dist/windows/` (`yukon-host` includes `install-service.ps1` and `host.conf.example`).

## Usage

### Direct IP-to-IP Mode

#### Quick Start with Host Password (Zero Key Files)

1. Save options in `host.conf` (`~/.config/yukon/host.conf`, or `/etc/yukon/host.conf` when running as `root`), then start the host agent with `--listen` (default listen `0.0.0.0:4095`, Web Control Panel `0.0.0.0:4096`). Running `yukon-host` with no arguments prints `--help`; configuration flags without `--listen` save to `host.conf` and exit; with `--listen`, they save and run:

```bash
yukon-host --password "my-lan-secret"   # saves psk:<64-hex> to host.conf and exits
yukon-host --listen                     # starts the host using host.conf (default 0.0.0.0:4095)
```

On interactive Wayland desktops (e.g. GNOME/KDE), `yukon-host` opens `xdg-desktop-portal` + PipeWire strictly on demand when a viewer connects and closes the portal session as soon as the viewer disconnects — so no sharing tray indicator appears while idle, and clicking the indicator to stop sharing disconnects the active viewer while keeping `yukon-host` online for future connections.

2. Connect directly from the viewer (prompts securely with echo disabled, or accepts `--password` / `YUKON_PASSWORD`):

```bash
yukon-viewer --ip 192.168.1.50:4095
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

### Managed / Classroom Deployment and Local Control Panel

For unattended machines, labs, and classrooms where unprivileged desktop users must not terminate `yukon-host` or dismiss Wayland screen-sharing popups, run `yukon-host` as a system service with `--managed` and the embedded Web Control Panel (`0.0.0.0:4096` by default, or `--control-listen 127.0.0.1:4096` / `off`).

#### 1. Generate a Salted Admin Password Hash

```bash
yukon-host --hash-password
# Admin password: ********
# sha256:<32-hex-salt>:<64-hex-digest>
```

#### 2. Install as a Linux `systemd` Service (Zero-Prompt Wayland/X11 DRM/KMS)

When running as `root`, `--capture auto` automatically selects the zero-prompt Linux DRM/KMS capturer (`/dev/dri/card*`) and `/dev/uinput` input injection — working under both Wayland and X11 with no sharing popup or indicator:

```bash
make build-linux && make package
sudo dpkg -i dist/yukon-host_*_*.deb
sudo install -d -m 0700 /etc/yukon
sudo install -m 0600 packaging/linux/host.conf.example /etc/yukon/host.conf
# Edit /etc/yukon/host.conf with your viewer password and hashed admin_password
sudo install -m 0644 packaging/linux/yukon-host.service /etc/systemd/system/yukon-host.service
sudo systemctl daemon-reload
sudo systemctl enable --now yukon-host.service
```

#### 3. Install as a Windows Service (`--service`)

Run from an elevated Administrator PowerShell prompt:

```powershell
Copy-Item .\yukon-host.exe "C:\Program Files\Yukon\yukon-host.exe"
.\packaging\windows\install-service.ps1 -BinaryPath "C:\Program Files\Yukon\yukon-host.exe"
# Edit C:\ProgramData\Yukon\host.conf with your passwords, then restart the service:
Restart-Service YukonHost
```

#### 4. Use the Embedded Local Web Control Panel

Open `http://<host-ip>:4096` (or `http://127.0.0.1:4096`) in any browser (works offline with zero external assets):

- View live status (listening address, active viewers, capture backend, active resolution, and mode).
- Unlock administrator controls with the admin password (issues an `HttpOnly; SameSite=Strict` session cookie; wrong attempts incur a 500 ms delay).
- Switch active monitors live (`0`, `1`, ... or `all` on X11) without disconnecting viewers.
- Toggle **View-Only** vs **Allow Keyboard & Mouse Control** live, rotate the viewer password, or stop the host service cleanly. Closing the browser tab never stops `yukon-host`.

CLI / script automation is also supported via the `X-Yukon-Admin-Password` header:

```bash
curl -s http://127.0.0.1:4096/api/status
curl -s -X POST http://127.0.0.1:4096/api/config \
  -H "X-Yukon-Admin-Password: your-admin-password" \
  -H "Content-Type: application/json" \
  -d '{"selected_monitor":"1","allow_input":false}'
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

### Config File (`--config <path>`)

`yukon-host` automatically loads `~/.config/yukon/host.conf` (or `/etc/yukon/host.conf` when running as `root`, or `%ProgramData%\Yukon\host.conf` on Windows) if present, or an explicit `--config <path>`. Configuration flags (`--password`, `--view-only`, `--fps`, `--bitrate`, etc.) persist to `host.conf`: without `--listen` they save and exit; with `--listen [ip:port]` they save and start serving. See `packaging/linux/host.conf.example` and `packaging/windows/host.conf.example`:

```ini
listen = 0.0.0.0:4095
password = psk:<64-hex>
admin_password = sha256:<salt>:<digest>
control_listen = 0.0.0.0:4096
managed = true
view_only = true
capture = auto
monitor = 0
fps = 30
bitrate = 2000000
```

### Authentication & Capture Options

- **Host Password** — configured via `--password <secret>` (automatically persisted encrypted as `psk:<64-hex>` in `host.conf`), `password = psk:<64-hex>` in `host.conf`, or `YUKON_PASSWORD`. When no auth flag or config password is provided in interactive mode, an ephemeral `xxxx-xxxx` session password is generated automatically on startup (`--managed` requires explicit auth). Passwords never cross the wire in plaintext and failed attempts incur a 500 ms responder delay.
- **OpenSSH Ed25519 Keys (`~/.ssh`)** — pass `--ssh-auth` (uses `~/.ssh/authorized_keys`) or `--authorized-keys <file>` on `yukon-host`. Standard `ssh-ed25519` lines (non-Ed25519 entries like `ssh-rsa` are skipped cleanly) and legacy 64-char hex keys are supported and hot-reloaded on every connection. On `yukon-viewer`, `~/.ssh/id_ed25519` is auto-detected (or pass `-i <path>`), including passphrase-protected keys.
- **Administrator Password** — configured via `--admin-password` (automatically persisted hashed as `sha256:<salt>:<digest>` in `host.conf`), `admin_password` in `host.conf`, or `YUKON_ADMIN_PASSWORD`. Protects mutating Control Panel endpoints (`POST /api/config`, `POST /api/shutdown`) with constant-time verification and a 500 ms failure delay.
- **Capture & Monitor Selection** — `--capture auto|drm|wayland|x11` and `--monitor <index|all>` choose the desktop capture backend and target output; `--view-only` starts with remote mouse/keyboard input blocked while keeping video streaming active.
- **Rendezvous Host Allowlist** — `yukon-server --auth-hosts <file>` accepts both `ssh-ed25519` and 64-char hex Ed25519 public keys; `yukon-host` generates `host.key`/`host.pub` (mode `0600` on Unix) only when `--server` or `--key-dir` is used.

## Project Layout

```text
yukon/
├── Cargo.toml            # Workspace manifest
├── Makefile              # Component Makefile delegating to ../.make/*.sh
├── crates/yukon-proto/   # Shared binary framing, payloads, and pure-Rust E2E crypto
├── crates/yukon-server/  # Stateless DashMap registry and zero-copy TCP relay binary
├── crates/yukon-host/    # DRM/Wayland/X11/DXGI capture, encoder, input, Control Panel, and SCM service
└── crates/yukon-viewer/  # Native winit + softbuffer UI, OpenH264 decoder, and Smart Connect
.cargo/config.toml        # Directs Cargo build output to root target/
target/                   # Build output (target/debug/, target/release/, git-ignored)
packaging/                # Linux systemd unit, Windows Service PowerShell installer, and host.conf examples
.make/                    # Build, test, quality, install, deb packaging, cross-compilation, and smoke scripts
docs/                     # Technical guides (docs/protocol.md, docs/architecture.md)
Makefile                  # Top-level task orchestrator
```

See [Protocol & Cryptography](docs/protocol.md) and [System Architecture](docs/architecture.md) for wire-level and internal design details.

## Development

```bash
make setup            # Fetch crate dependencies
make build            # Debug build Linux binaries into target/debug/
make build-linux      # Release build Linux binaries into target/release/
make build-windows    # Cross-compile Windows release binaries into target/release/
make check            # Type-check workspace with cargo check
make test             # Run workspace unit and integration tests
make fmt              # Format workspace sources with rustfmt
make lint             # Run clippy with -D warnings
make quality          # Run rustfmt, clippy (-D warnings), tests, and dependency audits
make install          # Install Linux binaries to ~/.local/bin (requires prior make build-linux)
make uninstall        # Remove Linux binaries from ~/.local/bin
make install-system   # Install Linux binaries to /usr/local/bin (requires prior make build-linux)
make uninstall-system # Remove Linux binaries from /usr/local/bin
make package          # Build Linux .deb packages into dist/ (requires prior make build-linux)
make package-windows  # Build Windows .zip packages into dist/windows/ (requires prior make build-windows)
make smoke            # Run end-to-end smoke check against Linux release binaries
make clean            # Remove target/ and dist/
```

## License

This project is licensed under the MIT License — see [LICENSE](LICENSE) for details.
