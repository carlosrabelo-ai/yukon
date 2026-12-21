#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "$0")/../yukon" && pwd)"
REPO_ROOT="$(cd "$(dirname "$0")/.." && pwd)"
TARGET_DIR="${TARGET_DIR:-${CARGO_TARGET_DIR:-$REPO_ROOT/target}}"
CARGO="${CARGO:-cargo}"
BINARIES=(yukon-server yukon-host yukon-viewer)

echo "Building yukon workspace for Linux (release)..."
CARGO_TARGET_DIR="$TARGET_DIR" "$CARGO" build --release --manifest-path "$ROOT_DIR/Cargo.toml" --workspace

for bin in "${BINARIES[@]}"; do
    echo "Done: $TARGET_DIR/release/$bin"
done
