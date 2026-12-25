#!/usr/bin/env bash
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "$0")/.." && pwd)"
TARGET_DIR="${TARGET_DIR:-${CARGO_TARGET_DIR:-$REPO_ROOT/target}}"
BINARIES=(yukon-server yukon-host yukon-viewer)

# Prefer the invoking user's home when running under sudo.
user_home() {
    if [ "$(id -u)" -eq 0 ] && [ -n "${SUDO_USER:-}" ] && [ "$SUDO_USER" != "root" ]; then
        getent passwd "$SUDO_USER" | cut -d: -f6
        return
    fi
    echo "${HOME}"
}

# PREFIX=… -> custom prefix; else ~/.local/bin (system-wide: make install-system -> /usr/local/bin; .deb: make package -> /usr/bin)
if [ -n "${PREFIX:-}" ]; then
    INSTALL_DIR="${PREFIX%/}/bin"
else
    INSTALL_DIR="$(user_home)/.local/bin"
fi

for bin in "${BINARIES[@]}"; do
    if [ ! -x "$TARGET_DIR/release/$bin" ]; then
        echo "error: missing binary: $TARGET_DIR/release/$bin" >&2
        echo "hint:  run make build-linux first" >&2
        exit 1
    fi
done

UH="$(user_home)"
for bin in "${BINARIES[@]}"; do
    SRC="$TARGET_DIR/release/$bin"
    DEST="$INSTALL_DIR/$bin"
    # Under sudo: install into the user's home as that user so paths/ownership stay correct.
    if [ "$(id -u)" -eq 0 ] && [ -n "${SUDO_USER:-}" ] && [ "$SUDO_USER" != "root" ]; then
        case "$INSTALL_DIR" in
            "$UH" | "$UH"/*)
                sudo -u "$SUDO_USER" install -D -m 755 "$SRC" "$DEST"
                ;;
            *)
                install -D -m 755 "$SRC" "$DEST"
                ;;
        esac
    elif [ -w "$(dirname "$INSTALL_DIR")" ] 2>/dev/null || [ -w "$INSTALL_DIR" ] 2>/dev/null; then
        install -D -m 755 "$SRC" "$DEST"
    else
        echo "Destination not writable; using sudo for install only..."
        sudo install -D -m 755 "$SRC" "$DEST"
    fi
    echo "Installed: $DEST"
done
