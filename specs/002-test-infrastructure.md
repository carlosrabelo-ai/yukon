# 002 — Test infrastructure

- Status: `implementing`
- Depends on: `001`

## Goal

Provide a root `Makefile` and `.make/` scripts that run workspace build, tests, formatting, clippy, and constitutional audits (`make quality`) with a single command.

## Invariants

From [000-constitution.md](000-constitution.md):
- `make build`, `make test`, `make quality`, and `make clean` delegate to executable bash scripts under `.make/`.
- `make quality` fails if any forbidden dependency appears in `yukon/Cargo.lock` or if any `todo!()` / `unimplemented!()` macro appears in `yukon/crates/`.

## Behavior

### Root `Makefile`
- Targets: `help` (default), `build`, `release`, `test`, `quality`, `clean`.
- Self-documenting `help` target printing target descriptions.

### `.make/` helper scripts
- `.make/build.sh`: runs `cargo build --manifest-path yukon/Cargo.toml --workspace` (or `--release` when `RELEASE=1`).
- `.make/test.sh`: runs `cargo test --manifest-path yukon/Cargo.toml --workspace`.
- `.make/quality.sh`: runs in order:
  1. `cargo fmt --manifest-path yukon/Cargo.toml --all -- --check`
  2. `cargo clippy --manifest-path yukon/Cargo.toml --workspace --all-targets -- -D warnings`
  3. `cargo test --manifest-path yukon/Cargo.toml --workspace`
  4. Forbidden-dependency check against `yukon/Cargo.lock` (`openssl`, `native-tls`, `ffmpeg`, `tauri`, `egui`, `iced`, `gtk`, `qt`).
  5. Macro ban check ensuring zero occurrences of `todo!(` or `unimplemented!(` under `yukon/crates/`.
- `.make/clean.sh`: runs `cargo clean --manifest-path yukon/Cargo.toml`.

## Acceptance

- `make help` prints available targets and exits `0`.
- `make build` compiles the workspace and exits `0`.
- `make test` runs workspace tests and exits `0`.
- `make quality` executes fmt, clippy, tests, dependency audit, and macro audit and exits `0`.

## Out of scope

- Cross-compilation targets (`x86_64-unknown-linux-musl`, `x86_64-pc-windows-gnu`) (`010`).
- Protocol or binary feature tests (`003`..`009`).

## Tasks

Check a box only in the change that implements that task. One change implements one task and stops. Set this spec to `done` in [INDEX.md](INDEX.md) only when every box is checked. Prefer one git commit per task.

- [x] 002.1 Add `.make/` build, test, and clean scripts — create executable `.make/build.sh`, `.make/test.sh`, and `.make/clean.sh`, verified by running each script.
- [ ] 002.2 Add `.make/quality.sh` — implement fmt, clippy, test, forbidden-dependency audit, and `todo!()`/`unimplemented!()` audit, verified by running `.make/quality.sh`.
- [ ] 002.3 Add root `Makefile` — wire `help`, `build`, `release`, `test`, `quality`, and `clean` to `.make/`, verified by `make quality`.
