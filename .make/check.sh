#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "$0")/../yukon" && pwd)"
CARGO="${CARGO:-cargo}"

"$CARGO" check --manifest-path "$ROOT_DIR/Cargo.toml" --workspace --all-targets
