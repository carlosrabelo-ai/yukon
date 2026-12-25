#!/usr/bin/env bash
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "$0")/.." && pwd)"
TARGET_DIR="${TARGET_DIR:-${CARGO_TARGET_DIR:-$REPO_ROOT/target}}"
BINARIES=(yukon-server yukon-host yukon-viewer)

for bin in "${BINARIES[@]}"; do
    if [ ! -x "$TARGET_DIR/release/$bin" ]; then
        echo "error: missing binary: $TARGET_DIR/release/$bin" >&2
        echo "hint:  run make build-linux first" >&2
        exit 1
    fi
done

SUDO=""
[ "$(id -u)" -eq 0 ] || [ -w "/usr/local/bin" ] || SUDO="sudo"

for bin in "${BINARIES[@]}"; do
    SRC="$TARGET_DIR/release/$bin"
    DEST="/usr/local/bin/$bin"
    $SUDO install -D -m 755 "$SRC" "$DEST"
    echo "Installed: $DEST"
done
