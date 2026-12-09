#!/usr/bin/env bash
#
# End-to-end test for the dedicated LSM TCP server.
#
# Exercises SET/GET/DEL/FLUSH/COMPACT/STATS, checks that the WAL is truncated
# and no temporary files remain, then restarts the server and verifies both
# flushed and WAL-replayed data.
#
# Run from WSL/Linux:
#   bash scripts/lsm_server_e2e.sh
#
# Optional environment variables:
#   PORT=17879    TCP port to use
#   KEEP_DATA=1   keep the temporary data directory on exit

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
BIN="$ROOT/target/debug/lsm_server"
PORT="${PORT:-17879}"

DATA_DIR=""
LOG=""
SERVER_PID=""
CHECKS=0

cleanup() {
    if [[ -n "$SERVER_PID" ]]; then
        kill "$SERVER_PID" 2>/dev/null || true
        wait "$SERVER_PID" 2>/dev/null || true
    fi

    if [[ -n "$DATA_DIR" ]]; then
        if [[ "${KEEP_DATA:-0}" == "1" ]]; then
            printf 'kept data directory: %s\n' "$DATA_DIR"
            [[ -n "$LOG" ]] && printf 'kept server log: %s\n' "$LOG"
        else
            rm -rf "$DATA_DIR"
            [[ -n "$LOG" ]] && rm -f "$LOG"
        fi
    fi
}

trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

fail() {
    printf '\n[FAIL] %s\n' "$*" >&2
    if [[ -n "$LOG" && -f "$LOG" ]]; then
        printf '\n--- server log ---\n' >&2
        cat "$LOG" >&2
    fi
    exit 1
}

ok() {
    CHECKS=$((CHECKS + 1))
    printf '  [ok] %s\n' "$*"
}

expect() {
    local label="$1"
    local expected="$2"
    local actual="$3"

    if [[ "$actual" != "$expected" ]]; then
        fail "$label: expected '$expected', got '$actual'"
    fi

    ok "$label"
}

request() {
    local line

    printf '%s\n' "$1" >&3

    if ! IFS= read -r line <&3; then
        fail "connection closed while waiting for response to: $1"
    fi

    printf '%s' "$line"
}

connect() {
    exec 3<>"/dev/tcp/127.0.0.1/$PORT"
}

disconnect() {
    exec 3>&-
}

start_server() {
    : >"$LOG"
    "$BIN" "127.0.0.1:$PORT" "$DATA_DIR" >"$LOG" 2>&1 &
    SERVER_PID=$!

    local ready=0

    for _ in $(seq 1 100); do
        if (exec 3<>"/dev/tcp/127.0.0.1/$PORT") 2>/dev/null; then
            ready=1
            break
        fi

        if ! kill -0 "$SERVER_PID" 2>/dev/null; then
            fail "server exited before accepting connections"
        fi

        sleep 0.05
    done

    [[ "$ready" == "1" ]] || fail "server did not start on port $PORT"
}

stop_server() {
    if [[ -n "$SERVER_PID" ]]; then
        kill "$SERVER_PID" 2>/dev/null || true
        wait "$SERVER_PID" 2>/dev/null || true
        SERVER_PID=""
    fi
}

count_files() {
    local extension="$1"

    find "$DATA_DIR" -maxdepth 1 -type f -name "*.$extension" | wc -l | tr -d '[:space:]'
}

wal_size() {
    local path="$DATA_DIR/000001.wal"

    if [[ -f "$path" ]]; then
        wc -c <"$path" | tr -d '[:space:]'
    else
        printf '0'
    fi
}

printf '=== mini-LSM TCP server end-to-end test ===\n'

command -v cargo >/dev/null 2>&1 || fail "cargo was not found on PATH"

printf 'building lsm_server...\n'

if ! (cd "$ROOT" && CARGO_INCREMENTAL=0 cargo build --quiet --bin lsm_server); then
    fail "cargo build --bin lsm_server failed"
fi

[[ -x "$BIN" ]] || fail "lsm_server binary not found: $BIN"

DATA_DIR="$(mktemp -d "${TMPDIR:-/tmp}/mini-lsm-server.XXXXXX")"
LOG="$(mktemp "${TMPDIR:-/tmp}/mini-lsm-server-log.XXXXXX")"

printf 'data directory: %s\n' "$DATA_DIR"
printf 'port: %s\n' "$PORT"

start_server
connect

expect "PING" "PONG" "$(request PING)"

expect "SET persistent" "OK" "$(request 'SET name Ahmad')"
expect "GET persistent" "VALUE Ahmad" "$(request 'GET name')"
expect "GET missing" "NOT_FOUND" "$(request 'GET missing')"

expect "SET value with spaces" "OK" "$(request 'SET greeting hello world')"
expect "GET value with spaces" "VALUE hello world" "$(request 'GET greeting')"

expect "SET a" "OK" "$(request 'SET a 1')"
expect "SET b" "OK" "$(request 'SET b 2')"
expect "FLUSH first table" "OK" "$(request FLUSH)"

expect "SET c" "OK" "$(request 'SET c 3')"
expect "FLUSH second table" "OK" "$(request FLUSH)"
expect "COMPACT" "OK" "$(request COMPACT)"

expect "STATS after compaction" "STATS memtable=0 sstables=1 l0=0" "$(request STATS)"

expect "GET a" "VALUE 1" "$(request 'GET a')"
expect "GET b" "VALUE 2" "$(request 'GET b')"
expect "GET c" "VALUE 3" "$(request 'GET c')"

expect "DEL name" "OK" "$(request 'DEL name')"
expect "GET deleted" "NOT_FOUND" "$(request 'GET name')"

expect "FLUSH delete" "OK" "$(request FLUSH)"
expect "COMPACT delete" "OK" "$(request COMPACT)"

sstables="$(count_files sst)"
temp_files="$(count_files tmp)"
wal_bytes="$(wal_size)"

[[ "$sstables" == "1" ]] || fail "expected one SSTable, found $sstables"
ok "one SSTable remains"
[[ "$temp_files" == "0" ]] || fail "expected no temporary files, found $temp_files"
ok "no temporary files remain"
[[ "$wal_bytes" == "0" ]] || fail "expected an empty WAL after flush, found $wal_bytes bytes"
ok "WAL was truncated after flush"

# Leave a value only in the WAL for the restart test.
expect "SET volatile" "OK" "$(request 'SET volatile value')"

expect "QUIT" "BYE" "$(request QUIT)"
disconnect
stop_server

start_server
connect

expect "GET flushed after restart" "VALUE hello world" "$(request 'GET greeting')"
expect "GET flushed after restart" "VALUE 1" "$(request 'GET a')"
expect "GET compacted after restart" "VALUE 3" "$(request 'GET c')"
expect "GET WAL-replayed after restart" "VALUE value" "$(request 'GET volatile')"
expect "GET deleted after restart" "NOT_FOUND" "$(request 'GET name')"
expect "STATS after restart" "STATS memtable=1 sstables=1 l0=0" "$(request STATS)"

expect "QUIT after restart" "BYE" "$(request QUIT)"
disconnect
stop_server

printf '\n=== PASS: %d checks ===\n' "$CHECKS"
