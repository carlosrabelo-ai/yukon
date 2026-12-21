# Spec index

Yukon (ultra-lightweight native Rust remote desktop suite with direct IP and rendezvous/relay support) is defined by the specs in this directory. There is no checklist beside them.

Specs start as `draft`. Refine the text until it is stable. No source or test is added while a spec is `draft`.

When implementation opens, follow numeric order. One spec is `implementing` at a time. Inside it, implement the first unchecked task and stop. The next task starts only when work on it is opened. Prefer one git commit per task.

Task boxes live in the spec file, not here.

| Status | Meaning |
| --- | --- |
| `draft` | Text is in the tree and still being refined. Do not implement. |
| `specified` | Text is accepted. Still do not implement until it moves to `implementing`. |
| `implementing` | The one open spec. Its first unchecked task is the only work in progress. |
| `done` | Every task in that file is checked and its tests pass. |

## Order

`000` → `001` → `002` → `003` → `004` → `005` → `006` → `007` → `008` → `009` → `010` → `011` → `012` → `013`.

Gates:

- `001` establishes the Cargo workspace (`yukon/`), release profile, root `README.md` / `README-PT.md` stubs, `LICENSE`, and runnable CLI skeletons for all 3 binaries before any feature spec.
- `002` provides the `Makefile` and `.make/` build, test, lint, and dependency-audit harness before feature specs (`003`..`010`).
- `003` and `004` lock the shared `yukon-proto` binary framing and pure-Rust E2E cryptography before network binaries (`005`..`009`).
- `005` → `006` → `007` deliver the first end-to-end usable remote desktop slice (**direct IP-to-IP**: `yukon-host --listen`, capture/encode/input, and `yukon-viewer --ip`) before adding rendezvous/relay.
- `008` and `009` add `yukon-server` (registration, lookup, zero-copy relay) and wire dual-mode host networking + viewer Smart Connect (400ms direct timeout → relay fallback, `--list`).
- `010` validates release builds, cross-compilation (`musl`, Windows MinGW), and an end-to-end smoke test.
- `011` is the final documentation spec; full bilingual `README.md` / `README-PT.md` depth and `docs/` guides wait until all code and tests (`001`..`010`) are `done`.
- `012` adds dual end-to-end authentication: simple host passwords (including zero-config ephemeral session passwords) alongside standard OpenSSH Ed25519 keys (`~/.ssh/id_ed25519` and `~/.ssh/authorized_keys`).
- `013` adds interactive Wayland PipeWire capture, zero-prompt Linux DRM/KMS capture for privileged services, cross-platform multi-monitor selection, managed/classroom mode with administrator password protection, an embedded local Web Control Panel, and Linux `systemd` / Windows Service packaging.

## Specs

| Id | Status | Depends on | Spec |
| --- | --- | --- | --- |
| 000 | `done` | none | [Constitution](000-constitution.md) |
| 001 | `done` | 000 | [Foundation](001-foundation.md) |
| 002 | `done` | 001 | [Test infrastructure](002-test-infrastructure.md) |
| 003 | `done` | 001, 002 | [Protocol framing](003-proto-framing.md) |
| 004 | `done` | 003 | [Protocol E2E cryptography](004-proto-crypto.md) |
| 005 | `done` | 004 | [Remote host direct mode](005-host-direct.md) |
| 006 | `done` | 005 | [Remote host capture and input](006-host-capture-input.md) |
| 007 | `done` | 004, 006 | [Remote viewer direct mode](007-viewer-direct.md) |
| 008 | `done` | 003, 004 | [Rendezvous server](008-rendezvous-server.md) |
| 009 | `done` | 005, 007, 008 | [Rendezvous host and viewer integration](009-rendezvous-integration.md) |
| 010 | `done` | 006, 008, 009 | [Release and cross-compilation](010-cross-compilation.md) |
| 011 | `done` | 001..010 | [Documentation](011-documentation.md) |
| 012 | `done` | 004, 005, 007, 009 | [Password and OpenSSH key authentication](012-password-and-ssh-auth.md) |
| 013 | `implementing` | 005, 006, 007, 012 | [Managed host mode, Wayland/DRM capture, and local control panel](013-managed-host-and-control-panel.md) |
