#!/usr/bin/env bash
#
# End-to-end test for the mini-LSM TCP server.
#
# It drives a real server over TCP and checks:
#   1. writes work, then the connection is closed
#   2. a new connection reads the previously written values
#   3. COMPACT succeeds, keeps every live value, and shrinks the WAL
#   4. writes still work after compaction
#   5. a second compaction is stable
#   6. values survive a full server restart
#
# Run from WSL/Linux:
#   bash scripts/e2e.sh
#
# Optional environment variables:
#   PORT=17878    first port to try
#   KEEP_DATA=1   keep the temporary data directory on exit

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
BIN="$ROOT/target/debug/server"

DATA_DIR=""
SERVER_LOG=""
SERVER_PID=""
PORT=""
CHECKS=0

cleanup() {
    stop_server

    if [[ -n "$DATA_DIR" ]]; then
        if [[ "${KEEP_DATA:-0}" == "1" ]]; then
            printf 'kept data directory: %s\n' "$DATA_DIR"
        else
            rm -rf "$DATA_DIR"
        fi
    fi
}

trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

fail() {
    printf '\n[FAIL] %s\n' "$*" >&2

    if [[ -n "$SERVER_LOG" && -f "$SERVER_LOG" ]]; then
        printf '%s\n' '--- server log ---' >&2
        tail -n 40 "$SERVER_LOG" >&2
    fi

    exit 1
}

ok() {
    CHECKS=$((CHECKS + 1))
    printf '  [ok] %s\n' "$*"
}

wal_size() {
    local path="$DATA_DIR/000001.log"

    [[ -f "$path" ]] || return 1

    wc -c <"$path" | tr -d '[:space:]'
}

stop_server() {
    if [[ -n "$SERVER_PID" ]] && kill -0 "$SERVER_PID" 2>/dev/null; then
        kill "$SERVER_PID" 2>/dev/null || true
        wait "$SERVER_PID" 2>/dev/null || true
    fi

    SERVER_PID=""
}

start_server() {
    local port="$1"

    : >"$SERVER_LOG"
    "$BIN" "127.0.0.1:$port" "$DATA_DIR" >"$SERVER_LOG" 2>&1 &
    SERVER_PID=$!
    PORT="$port"

    for ((attempt = 0; attempt < 100; attempt++)); do
        if ! kill -0 "$SERVER_PID" 2>/dev/null; then
            return 1
        fi

        # A successful connect means the listener is accepting.
        if (exec 3<>"/dev/tcp/127.0.0.1/$port") 2>/dev/null; then
            return 0
        fi

        sleep 0.05
    done

    return 1
}

start_any_server() {
    # Reuse the current port first, then fall back if it is still in use
    # (for example, while the old socket is in TIME_WAIT).
    for candidate in "${PORT:-17878}" 17879 17880 27878 27879; do
        if start_server "$candidate"; then
            return 0
        fi

        stop_server
    done

    return 1
}

connect() {
    if ! exec 3<>"/dev/tcp/127.0.0.1/$PORT"; then
        fail "could not connect to 127.0.0.1:$PORT"
    fi
}

disconnect() {
    exec 3>&-
}

send() {
    printf '%s\n' "$1" >&3 || fail "could not send: $1"
}

recv() {
    local line

    IFS= read -r -t 5 line <&3 || return 1

    printf '%s' "$line"
}

expect() {
    local command="$1"
    local expected="$2"
    local actual

    send "$command"
    actual="$(recv)" || fail "timed out waiting for a response to: $command"

    if [[ "$actual" != "$expected" ]]; then
        fail "expected '$expected' for '$command', got '$actual'"
    fi

    ok "$command -> $actual"
}

printf '=== mini-LSM end-to-end test ===\n'

command -v cargo >/dev/null 2>&1 || fail "cargo was not found on PATH"

printf 'building server...\n'
if ! (cd "$ROOT" && CARGO_INCREMENTAL=0 cargo build --quiet --bin server); then
    fail "cargo build --bin server failed"
fi

[[ -x "$BIN" ]] || fail "server binary not found: $BIN"

DATA_DIR="$(mktemp -d "${TMPDIR:-/tmp}/mini-lsm-e2e.XXXXXX")"
SERVER_LOG="$DATA_DIR/server.log"

printf 'data directory: %s\n' "$DATA_DIR"

if ! start_any_server; then
    fail "server did not start on any candidate port"
fi

printf 'server listening on 127.0.0.1:%s\n' "$PORT"

# ---------------------------------------------------------------------------
printf '\n[1] write over a connection, then close it\n'
# ---------------------------------------------------------------------------

connect
expect "PING" "PONG"
expect "SET user:1 Ahmad" "OK"
expect "SET user:2 Sara" "OK"
expect "SET user:1 Ali" "OK"
expect "GET user:1" "VALUE Ali"
expect "QUIT" "BYE"
disconnect

# ---------------------------------------------------------------------------
printf '\n[2] reconnect and read the same values\n'
# ---------------------------------------------------------------------------

connect
expect "GET user:1" "VALUE Ali"
expect "GET user:2" "VALUE Sara"
expect "GET missing" "NOT_FOUND"

# Create obsolete versions so compaction has real work to do.
expect "SET user:1 Ali-v2" "OK"
expect "SET user:1 Ali-v3" "OK"
expect "SET user:3 Omar" "OK"
expect "QUIT" "BYE"
disconnect

before="$(wal_size)" || fail "missing WAL before compaction"

# ---------------------------------------------------------------------------
printf '\n[3] compact, verify live data, and write again\n'
# ---------------------------------------------------------------------------

connect
expect "COMPACT" "OK"
expect "GET user:1" "VALUE Ali-v3"
expect "GET user:2" "VALUE Sara"
expect "GET user:3" "VALUE Omar"
expect "SET user:4 Layla" "OK"
expect "GET user:4" "VALUE Layla"
expect "QUIT" "BYE"
disconnect

after="$(wal_size)" || fail "missing WAL after compaction"

if ((after >= before)); then
    fail "compaction did not shrink the WAL ($before -> $after bytes)"
fi
ok "WAL shrank from $before to $after bytes"

if ((after == 0)); then
    fail "compacted WAL is empty"
fi
ok "compacted WAL is non-empty"

if [[ -e "$DATA_DIR/000001.log.old" || -e "$DATA_DIR/000001.log.compact" ]]; then
    fail "compaction left temporary files behind"
fi
ok "no compaction artifacts left behind"

# ---------------------------------------------------------------------------
printf '\n[4] a second compaction is stable\n'
# ---------------------------------------------------------------------------

before_second="$after"

connect
expect "COMPACT" "OK"
expect "GET user:4" "VALUE Layla"
expect "QUIT" "BYE"
disconnect

after_second="$(wal_size)" || fail "missing WAL after second compaction"

if ((after_second != before_second)); then
    fail "second compaction changed the WAL size ($before_second -> $after_second bytes)"
fi
ok "second compaction is stable at $after_second bytes"

# ---------------------------------------------------------------------------
printf '\n[5] restart the server and verify durability\n'
# ---------------------------------------------------------------------------

stop_server

if ! start_any_server; then
    fail "server did not restart"
fi

printf 'restarted on 127.0.0.1:%s\n' "$PORT"

connect
expect "GET user:1" "VALUE Ali-v3"
expect "GET user:2" "VALUE Sara"
expect "GET user:3" "VALUE Omar"
expect "GET user:4" "VALUE Layla"
expect "GET missing" "NOT_FOUND"
expect "QUIT" "BYE"
disconnect

printf '\n=== PASS: %d checks ===\n' "$CHECKS"
