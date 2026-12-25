#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "$0")/../yukon" && pwd)"
REPO_ROOT="$(cd "$(dirname "$0")/.." && pwd)"
TARGET_DIR="${TARGET_DIR:-${CARGO_TARGET_DIR:-$REPO_ROOT/target}}"
CARGO="${CARGO:-cargo}"
TARGET="${WIN_TARGET:-x86_64-pc-windows-gnu}"
BINARIES=(yukon-server yukon-host yukon-viewer)

if ! rustup target list --installed | grep -Fxq "$TARGET"; then
    echo "error: Rust target '$TARGET' is not installed." >&2
    echo "hint:  rustup target add $TARGET" >&2
    exit 1
fi

for tool in x86_64-w64-mingw32-gcc x86_64-w64-mingw32-g++; do
    if ! command -v "$tool" >/dev/null 2>&1; then
        echo "error: '$tool' not found in PATH." >&2
        echo "hint:  install MinGW-w64 (e.g. sudo apt install mingw-w64)" >&2
        exit 1
    fi
done

export CC_x86_64_pc_windows_gnu="${CC_x86_64_pc_windows_gnu:-x86_64-w64-mingw32-gcc}"
export CXX_x86_64_pc_windows_gnu="${CXX_x86_64_pc_windows_gnu:-x86_64-w64-mingw32-g++}"
export AR_x86_64_pc_windows_gnu="${AR_x86_64_pc_windows_gnu:-x86_64-w64-mingw32-ar}"
export CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER="${CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER:-x86_64-w64-mingw32-gcc}"

echo "Building yukon workspace for Windows ($TARGET, release)..."
CARGO_TARGET_DIR="$TARGET_DIR" "$CARGO" build --release --manifest-path "$ROOT_DIR/Cargo.toml" --target "$TARGET" --workspace "$@"

mkdir -p "$TARGET_DIR/release"
for bin in "${BINARIES[@]}"; do
    cp "$TARGET_DIR/$TARGET/release/${bin}.exe" "$TARGET_DIR/release/${bin}.exe"
    echo "Done: $TARGET_DIR/release/${bin}.exe"
done
