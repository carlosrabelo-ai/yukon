#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "$0")/.." && pwd)"
MANIFEST="$ROOT_DIR/yukon/Cargo.toml"

usage() {
    cat <<'EOF'
Usage: .make/cross.sh <musl|windows|x86_64-unknown-linux-musl|x86_64-pc-windows-gnu> [cargo-args...]

Targets:
  musl     Build release binaries for x86_64-unknown-linux-musl
  windows  Build release binaries for x86_64-pc-windows-gnu

Prerequisites:
  - musl:    rustup target add x86_64-unknown-linux-musl
             musl-tools (musl-gcc); static X11 libs if building remote-host/remote-viewer
             (pass e.g. "-p rendezvous-server" to build only the static relay server)
  - windows: rustup target add x86_64-pc-windows-gnu
             mingw-w64 (x86_64-w64-mingw32-gcc, x86_64-w64-mingw32-g++)
EOF
}

if [[ $# -lt 1 ]]; then
    usage >&2
    exit 2
fi

MODE="$1"
shift

case "$MODE" in
    -h|--help)
        usage
        exit 0
        ;;
    musl|x86_64-unknown-linux-musl)
        TARGET="x86_64-unknown-linux-musl"
        ;;
    windows|x86_64-pc-windows-gnu)
        TARGET="x86_64-pc-windows-gnu"
        ;;
    *)
        echo "ERROR: Unsupported cross-compilation target: $MODE" >&2
        usage >&2
        exit 2
        ;;
esac

if ! rustup target list --installed | grep -Fxq "$TARGET"; then
    echo "ERROR: Rust target '$TARGET' is not installed." >&2
    echo "Install it with: rustup target add $TARGET" >&2
    exit 1
fi

if [[ "$TARGET" == "x86_64-unknown-linux-musl" ]]; then
    if ! command -v musl-gcc >/dev/null 2>&1; then
        echo "ERROR: 'musl-gcc' not found in PATH." >&2
        echo "Install musl-tools (e.g. 'sudo apt install musl-tools') and ensure static X11 libs are available if building GUI/X11 binaries." >&2
        exit 1
    fi
    export CC_x86_64_unknown_linux_musl="${CC_x86_64_unknown_linux_musl:-musl-gcc}"
    export CARGO_TARGET_X86_64_UNKNOWN_LINUX_MUSL_LINKER="${CARGO_TARGET_X86_64_UNKNOWN_LINUX_MUSL_LINKER:-musl-gcc}"
elif [[ "$TARGET" == "x86_64-pc-windows-gnu" ]]; then
    for tool in x86_64-w64-mingw32-gcc x86_64-w64-mingw32-g++; do
        if ! command -v "$tool" >/dev/null 2>&1; then
            echo "ERROR: '$tool' not found in PATH." >&2
            echo "Install MinGW-w64 (e.g. 'sudo apt install mingw-w64')." >&2
            exit 1
        fi
    done
    export CC_x86_64_pc_windows_gnu="${CC_x86_64_pc_windows_gnu:-x86_64-w64-mingw32-gcc}"
    export CXX_x86_64_pc_windows_gnu="${CXX_x86_64_pc_windows_gnu:-x86_64-w64-mingw32-g++}"
    export AR_x86_64_pc_windows_gnu="${AR_x86_64_pc_windows_gnu:-x86_64-w64-mingw32-ar}"
    export CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER="${CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER:-x86_64-w64-mingw32-gcc}"
fi

if [[ $# -gt 0 ]]; then
    exec cargo build --manifest-path "$MANIFEST" --release --target "$TARGET" "$@"
else
    exec cargo build --manifest-path "$MANIFEST" --release --target "$TARGET" --workspace
fi
