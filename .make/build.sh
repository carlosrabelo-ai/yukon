#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "$0")/.." && pwd)"
MANIFEST="$ROOT_DIR/yukon/Cargo.toml"

if [[ "${RELEASE:-0}" == "1" ]]; then
    cargo build --manifest-path "$MANIFEST" --release --workspace
else
    cargo build --manifest-path "$MANIFEST" --workspace
fi
