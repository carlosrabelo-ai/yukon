#!/usr/bin/env bash
set -euo pipefail

BINARIES=(yukon-server yukon-host yukon-viewer)

SUDO=""
[ "$(id -u)" -eq 0 ] || [ -w "/usr/local/bin" ] || SUDO="sudo"

removed=0
checked=()
for bin in "${BINARIES[@]}"; do
    target="/usr/local/bin/$bin"
    checked+=("$target")
    if [ ! -e "$target" ]; then
        continue
    fi
    $SUDO rm -f "$target"
    echo "Removed: $target"
    removed=$((removed + 1))
done

if [ "$removed" -eq 0 ]; then
    echo "Not installed (checked: ${checked[*]})"
fi
