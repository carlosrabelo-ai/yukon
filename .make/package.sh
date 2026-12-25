#!/usr/bin/env bash
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "$0")/.." && pwd)"
TARGET_DIR="${TARGET_DIR:-${CARGO_TARGET_DIR:-$REPO_ROOT/target}}"
DIST_DIR="${DIST_DIR:-$REPO_ROOT/dist}"
BINARIES=(yukon-server yukon-host yukon-viewer)

VERSION="${VERSION:-$(git -C "$REPO_ROOT" describe --tags --always --dirty 2>/dev/null || echo 0.1.0)}"
# Debian versions cannot have a leading "v" and must start with a digit.
VERSION="${VERSION#v}"
case "$VERSION" in
    [0-9]*) ;;
    *) VERSION="0.1.0+$VERSION" ;;
esac

ARCH="$(dpkg --print-architecture 2>/dev/null || echo amd64)"
MAINTAINER="${MAINTAINER:-$(git -C "$REPO_ROOT" config user.email 2>/dev/null || echo unknown@localhost)}"
MAINTAINER_NAME="${MAINTAINER_NAME:-$(git -C "$REPO_ROOT" config user.name 2>/dev/null || echo Unknown)}"

describe_package() {
    case "$1" in
        yukon-server) echo "Yukon stateless rendezvous registry and zero-copy TCP relay server" ;;
        yukon-host)   echo "Yukon native remote desktop host agent with capture, input, and Control Panel" ;;
        yukon-viewer) echo "Yukon native remote desktop viewer client" ;;
        *)            echo "$1 command-line tool" ;;
    esac
}

for bin in "${BINARIES[@]}"; do
    if [ ! -x "$TARGET_DIR/release/$bin" ]; then
        echo "error: missing binary: $TARGET_DIR/release/$bin" >&2
        echo "hint:  run make build-linux first" >&2
        exit 1
    fi
done

if ! command -v dpkg-deb >/dev/null 2>&1; then
    echo "error: dpkg-deb not found (install dpkg)" >&2
    exit 1
fi

mkdir -p "$DIST_DIR"

for bin in "${BINARIES[@]}"; do
    STAGE="$DIST_DIR/deb-root-$bin"
    DESC="$(describe_package "$bin")"
    OUT="${DIST_DIR}/${bin}_${VERSION}_${ARCH}.deb"

    rm -rf "$STAGE"
    install -D -m 755 "$TARGET_DIR/release/$bin" "$STAGE/usr/bin/$bin"
    mkdir -p "$STAGE/DEBIAN"
    chmod 0755 "$STAGE/DEBIAN"

    cat >"$STAGE/DEBIAN/control" <<EOF
Package: ${bin}
Version: ${VERSION}
Section: utils
Priority: optional
Architecture: ${ARCH}
Maintainer: ${MAINTAINER_NAME} <${MAINTAINER}>
Description: ${DESC}
EOF

    dpkg-deb --root-owner-group --build "$STAGE" "$OUT"
    rm -rf "$STAGE"
    echo "Package ready: $OUT"
done

echo "Install manually with: sudo dpkg -i ${DIST_DIR}/<package>_${VERSION}_${ARCH}.deb"
