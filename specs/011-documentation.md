# 011 — Documentation

- Status: `implementing`
- Depends on: `001`, `002`, `003`, `004`, `005`, `006`, `007`, `008`, `009`, `010`

## Goal

Publish complete bilingual user documentation (`README.md` and `README-PT.md`) and technical guides under `docs/` covering architecture, wire protocol, cryptography, build/cross-compilation commands, and execution examples for all three binaries.

## Invariants

From [000-constitution.md](000-constitution.md):
- `README.md` and `docs/*.md` are English; `README-PT.md` is Brazilian Portuguese and stays structurally synchronized with `README.md`.
- Every command, CLI flag, and wire format documented matches the implemented binaries and `specs/000`..`010`.

## Behavior

### Bilingual `README.md` & `README-PT.md`
- Expand the `001` stubs into full documentation including:
  - Project overview and Highlights (ultra-lightweight native binaries, pure-Rust E2E crypto, direct IP-to-IP and rendezvous/relay operation).
  - Exact build commands (`cargo build --release`, `x86_64-unknown-linux-musl`, `x86_64-pc-windows-gnu`).
  - Execution examples for `rendezvous-server`, `remote-host`, and `remote-viewer` (`--ip`, `--server --id`, `--server --list`).
  - Local viewer shortcuts (`Ctrl+Alt+Shift+Q`, `Ctrl+Alt+Shift+F`) and key management (`host.key`/`host.pub`, `viewer.key`/`viewer.pub`, `authorized_keys`).
  - Development section (`make build`, `make test`, `make quality`).

### Technical Guides (`docs/`)
- `docs/protocol.md`: 10-byte Little-Endian header, `PacketType` table, payload layouts, and E2E ChaCha20-Poly1305 handshake flow.
- `docs/architecture.md`: Workspace layout, direct IP-to-IP flow, dual host operation, Smart Connect 400ms fallback, and platform capture/input traits.

## Acceptance

- `README.md` and `README-PT.md` have matching section structure, valid relative links, and tested build/run commands.
- `docs/protocol.md` and `docs/architecture.md` exist, are non-empty, and accurately reflect `specs/003`..`009`.
- `make quality` exits `0`.

## Out of scope

- None; this is the final specification in the suite.

## Tasks

Check a box only in the change that implements that task. One change implements one task and stops. Set this spec to `done` in [INDEX.md](INDEX.md) only when every box is checked. Prefer one git commit per task.

- [x] 011.1 Expand `README.md` and `README-PT.md` — add full highlights, build/cross-compile commands, 3-binary usage examples, shortcuts, and development commands in both languages.
- [ ] 011.2 Add `docs/protocol.md` and `docs/architecture.md` — document wire framing, E2E crypto handshake, Smart Connect, and platform trait architecture.
