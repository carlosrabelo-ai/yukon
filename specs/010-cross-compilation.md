# 010 — Release and cross-compilation

- Status: `implementing`
- Depends on: `006`, `008`, `009`

## Goal

Verify ultra-lightweight release builds (`cargo build --release`), static Linux musl (`x86_64-unknown-linux-musl`), and Windows MinGW (`x86_64-pc-windows-gnu`) cross-compilation targets, plus an end-to-end smoke check of all three binaries.

## Invariants

From [000-constitution.md](000-constitution.md):
- `[profile.release]` (`opt-level = "z"`, `lto = true`, `codegen-units = 1`, `panic = "abort"`, `strip = true`) produces stripped, minimal native binaries.
- Zero OpenSSL, external FFmpeg, or forbidden UI dependencies across all targets.

## Behavior

### Build Targets (`Makefile` & `.make/cross.sh`)
- `make release`: runs `cargo build --manifest-path yukon/Cargo.toml --release --workspace`.
- `make build-musl`: runs `cargo build --manifest-path yukon/Cargo.toml --release --target x86_64-unknown-linux-musl --workspace` (documenting any platform linker prerequisites if X11 static libs are absent).
- `make build-windows`: runs `cargo build --manifest-path yukon/Cargo.toml --release --target x86_64-pc-windows-gnu --workspace`.

### End-to-End Smoke Test (`.make/smoke.sh`)
- Starts `rendezvous-server` on an ephemeral loopback port.
- Starts `remote-host` with `--listen` and `--server --id smoke-host`.
- Runs `remote-viewer --server <addr> --list` and asserts `smoke-host` appears in stdout.
- Terminates background processes cleanly and exits `0`.

## Acceptance

- `make release` succeeds and produces `yukon/target/release/{rendezvous-server,remote-host,remote-viewer}`.
- `.make/smoke.sh` passes end-to-end against the release binaries.
- Cross-compilation targets for `x86_64-unknown-linux-musl` and `x86_64-pc-windows-gnu` are wired in `Makefile` / `.make/cross.sh`.
- `make quality` exits `0`.

## Out of scope

- Full bilingual `README.md` / `README-PT.md` and `docs/` technical guides (`011`).

## Tasks

Check a box only in the change that implements that task. One change implements one task and stops. Set this spec to `done` in [INDEX.md](INDEX.md) only when every box is checked. Prefer one git commit per task.

- [x] 010.1 Add cross-compilation helper and Makefile targets — create `.make/cross.sh` and wire `build-musl` and `build-windows` in `Makefile`.
- [ ] 010.2 Add end-to-end release smoke script — create `.make/smoke.sh` exercising `rendezvous-server`, `remote-host`, and `remote-viewer --list` in release mode, verified by running `make release && .make/smoke.sh`.
