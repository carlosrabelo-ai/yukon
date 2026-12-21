#!/usr/bin/env bash
set -euo pipefail

BINARIES=(yukon-server yukon-host yukon-viewer)

# Prefer the invoking user's home when running under sudo.
user_home() {
    if [ "$(id -u)" -eq 0 ] && [ -n "${SUDO_USER:-}" ] && [ "$SUDO_USER" != "root" ]; then
        getent passwd "$SUDO_USER" | cut -d: -f6
        return
    fi
    echo "${HOME}"
}

if [ -n "${PREFIX:-}" ]; then
    INSTALL_DIR="${PREFIX%/}/bin"
else
    INSTALL_DIR="$(user_home)/.local/bin"
fi

removed=0
checked=()
for bin in "${BINARIES[@]}"; do
    target="${INSTALL_DIR}/${bin}"
    checked+=("$target")
    if [ ! -e "$target" ]; then
        continue
    fi
    dir="$(dirname "$target")"
    if [ -w "$dir" ] 2>/dev/null && rm -f "$target" 2>/dev/null; then
        :
    else
        sudo rm -f "$target"
    fi
    echo "Removed: $target"
    removed=$((removed + 1))
done

if [ "$removed" -eq 0 ]; then
    echo "Not installed (checked: ${checked[*]})"
fi
