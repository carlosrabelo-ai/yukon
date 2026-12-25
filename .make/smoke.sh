#!/usr/bin/env bash
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "$0")/.." && pwd)"
TARGET_DIR="${TARGET_DIR:-${CARGO_TARGET_DIR:-$REPO_ROOT/target}}"
BIN_DIR="$TARGET_DIR/release"

RDV_BIN="$BIN_DIR/yukon-server"
HOST_BIN="$BIN_DIR/yukon-host"
VIEWER_BIN="$BIN_DIR/yukon-viewer"

for bin in "$RDV_BIN" "$HOST_BIN" "$VIEWER_BIN"; do
    if [[ ! -x "$bin" ]]; then
        echo "ERROR: Release binary not found or not executable: $bin" >&2
        echo "Run 'make build-linux' first." >&2
        exit 1
    fi
done

echo "==> Release binary sizes:"
ls -lh "$RDV_BIN" "$HOST_BIN" "$VIEWER_BIN"

TMP_DIR="$(mktemp -d)"
RDV_PID=""
HOST_PID=""

cleanup() {
    if [[ -n "$HOST_PID" ]] && kill -0 "$HOST_PID" 2>/dev/null; then
        kill "$HOST_PID" 2>/dev/null || true
        wait "$HOST_PID" 2>/dev/null || true
    fi
    if [[ -n "$RDV_PID" ]] && kill -0 "$RDV_PID" 2>/dev/null; then
        kill "$RDV_PID" 2>/dev/null || true
        wait "$RDV_PID" 2>/dev/null || true
    fi
    rm -rf "$TMP_DIR"
}
trap cleanup EXIT INT TERM

echo "==> Starting yukon-server on ephemeral loopback port..."
"$RDV_BIN" --bind 127.0.0.1:0 >"$TMP_DIR/rdv.log" 2>&1 &
RDV_PID=$!

RDV_ADDR=""
for _ in $(seq 1 50); do
    if ! kill -0 "$RDV_PID" 2>/dev/null; then
        echo "ERROR: yukon-server exited unexpectedly:" >&2
        cat "$TMP_DIR/rdv.log" >&2
        exit 1
    fi
    RDV_ADDR="$(sed -n 's/^yukon-server listening on \([^ ]*\).*/\1/p' "$TMP_DIR/rdv.log" | head -n 1)"
    if [[ -n "$RDV_ADDR" ]]; then
        break
    fi
    sleep 0.1
done

if [[ -z "$RDV_ADDR" ]]; then
    echo "ERROR: Timed out waiting for yukon-server to bind:" >&2
    cat "$TMP_DIR/rdv.log" >&2
    exit 1
fi
echo "==> yukon-server listening on $RDV_ADDR"

echo "==> Starting yukon-host (id=smoke-host)..."
"$HOST_BIN" \
    --config "$TMP_DIR/host.conf" \
    --listen 127.0.0.1:0 \
    --control-listen off \
    --server "$RDV_ADDR" \
    --id smoke-host \
    --key-dir "$TMP_DIR" >"$TMP_DIR/host.log" 2>&1 &
HOST_PID=$!

echo "==> Querying online hosts via yukon-viewer --server $RDV_ADDR --list..."
FOUND=0
LIST_OUT=""
for _ in $(seq 1 50); do
    if ! kill -0 "$HOST_PID" 2>/dev/null; then
        echo "ERROR: yukon-host exited unexpectedly:" >&2
        cat "$TMP_DIR/host.log" >&2
        exit 1
    fi
    if LIST_OUT="$("$VIEWER_BIN" --server "$RDV_ADDR" --list 2>"$TMP_DIR/viewer.err")"; then
        if grep -Fxq "smoke-host" <<<"$LIST_OUT"; then
            FOUND=1
            break
        fi
    fi
    sleep 0.1
done

if [[ "$FOUND" != "1" ]]; then
    echo "ERROR: 'smoke-host' did not appear in yukon-viewer --list output." >&2
    echo "--- viewer stdout ---" >&2
    printf '%s\n' "$LIST_OUT" >&2
    echo "--- viewer stderr ---" >&2
    cat "$TMP_DIR/viewer.err" >&2 || true
    echo "--- host log ---" >&2
    cat "$TMP_DIR/host.log" >&2 || true
    echo "--- rendezvous log ---" >&2
    cat "$TMP_DIR/rdv.log" >&2 || true
    exit 1
fi

echo "==> Smoke test passed: yukon-viewer --list discovered 'smoke-host'."
