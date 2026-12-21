#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "$0")/.." && pwd)"
MANIFEST="$ROOT_DIR/yukon/Cargo.toml"

cargo clean --manifest-path "$MANIFEST"
