#!/usr/bin/env bash
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "$0")/.." && pwd)"
TARGET_DIR="${TARGET_DIR:-${CARGO_TARGET_DIR:-$REPO_ROOT/target}}"
WIN_TARGET="${WIN_TARGET:-x86_64-pc-windows-gnu}"
WIN_ARCH="${WIN_ARCH:-amd64}"
WIN_RELEASE_DIR="$TARGET_DIR/$WIN_TARGET/release"
DIST_DIR="${DIST_DIR:-$REPO_ROOT/dist/windows}"
BINARIES=(yukon-server yukon-host yukon-viewer)

VERSION="${VERSION:-$(git -C "$REPO_ROOT" describe --tags --always --dirty 2>/dev/null || echo 0.1.0)}"
VERSION="${VERSION#v}"
case "$VERSION" in
    [0-9]*) ;;
    *) VERSION="0.1.0+$VERSION" ;;
esac

for bin in "${BINARIES[@]}"; do
    if [ ! -f "$WIN_RELEASE_DIR/${bin}.exe" ]; then
        echo "error: missing Windows binary: $WIN_RELEASE_DIR/${bin}.exe" >&2
        echo "hint:  run make build-windows first" >&2
        exit 1
    fi
done

if ! command -v zip >/dev/null 2>&1; then
    echo "error: zip not found (install zip)" >&2
    exit 1
fi

mkdir -p "$DIST_DIR"

for bin in "${BINARIES[@]}"; do
    STAGE="$DIST_DIR/win-root-$bin"
    OUT="${DIST_DIR}/${bin}_${VERSION}_windows_${WIN_ARCH}.zip"

    rm -rf "$STAGE" "$OUT"
    mkdir -p "$STAGE"
    cp "$WIN_RELEASE_DIR/${bin}.exe" "$STAGE/${bin}.exe"
    if [ -f "$REPO_ROOT/LICENSE" ]; then
        cp "$REPO_ROOT/LICENSE" "$STAGE/LICENSE"
    fi

    if [ "$bin" = "yukon-host" ]; then
        if [ -f "$REPO_ROOT/packaging/windows/install-service.ps1" ]; then
            cp "$REPO_ROOT/packaging/windows/install-service.ps1" "$STAGE/install-service.ps1"
        fi
        if [ -f "$REPO_ROOT/packaging/windows/host.conf.example" ]; then
            cp "$REPO_ROOT/packaging/windows/host.conf.example" "$STAGE/host.conf.example"
        fi
    fi

    (cd "$STAGE" && zip -q -r "$OUT" .)
    rm -rf "$STAGE"
    echo "Package ready: $OUT"
done
