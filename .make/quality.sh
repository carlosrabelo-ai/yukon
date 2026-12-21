#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "$0")/../yukon" && pwd)"
CARGO="${CARGO:-cargo}"
MANIFEST="$ROOT_DIR/Cargo.toml"
LOCKFILE="$ROOT_DIR/Cargo.lock"
CRATES_DIR="$ROOT_DIR/crates"

echo "==> Checking formatting..."
"$CARGO" fmt --manifest-path "$MANIFEST" --all -- --check

echo "==> Running clippy..."
"$CARGO" clippy --manifest-path "$MANIFEST" --workspace --all-targets -- -D warnings

echo "==> Running workspace tests..."
"$CARGO" test --manifest-path "$MANIFEST" --workspace

echo "==> Auditing Cargo.lock for forbidden dependencies..."
if [[ -f "$LOCKFILE" ]]; then
    if grep -En '^name = "(openssl(-sys)?|native-tls|ffmpeg[^"]*|tauri[^"]*|egui[^"]*|iced[^"]*|gtk[^"]*|qt[0-9a-z_-]*|electron[^"]*|webview[^"]*)"$' "$LOCKFILE"; then
        echo "ERROR: Forbidden dependency found in $LOCKFILE" >&2
        exit 1
    fi
fi

echo "==> Auditing crates for todo!() / unimplemented!()..."
if grep -RIn --include='*.rs' -E '\b(todo|unimplemented)!\(' "$CRATES_DIR"; then
    echo "ERROR: todo!() or unimplemented!() found under $CRATES_DIR" >&2
    exit 1
fi

echo "==> Quality checks passed."
