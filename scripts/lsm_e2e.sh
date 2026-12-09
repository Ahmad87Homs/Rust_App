#!/usr/bin/env bash
#
# End-to-end test for the LSM engine.
#
# The LSM engine is driven through its line-oriented REPL. Each session is a
# fresh process, so this exercises real flush/reopen behavior as well as
# compaction:
#   1. writes, two flushes, then a full compaction
#   2. a second process reads the compacted data
#   3. a write after reopen gets a new sequence number, flushes, and compacts;
#      the newest value must survive (this catches sequence-number reuse)
#   4. a third process reads the final state, including a deleted key
#   5. a process writes and deletes without flushing, then exits
#   6. a new process replays that WAL and sees the value and tombstone
#   7. flushing the replayed memtable truncates the WAL
#   8. another process confirms the flushed data and tombstone
#
# Run from WSL/Linux:
#   bash scripts/lsm_e2e.sh
#
# Optional environment variables:
#   KEEP_DATA=1   keep the temporary data directory on exit

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
BIN="$ROOT/target/debug/lsm"

DATA_DIR=""
COMMANDS=""
CHECKS=0

cleanup() {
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
    exit 1
}

ok() {
    CHECKS=$((CHECKS + 1))
    printf '  [ok] %s\n' "$*"
}

expect_lines() {
    local output="$1"
    shift
    local line

    for line in "$@"; do
        if ! grep -Fxq "$line" <<<"$output"; then
            printf '\n--- session output ---\n%s\n' "$output" >&2
            fail "missing output line: $line"
        fi

        ok "output contains: $line"
    done
}

expect_count() {
    local output="$1"
    local line="$2"
    local expected="$3"
    local actual

    actual="$(grep -Fxc "$line" <<<"$output" || true)"

    if [[ "$actual" != "$expected" ]]; then
        printf '\n--- session output ---\n%s\n' "$output" >&2
        fail "expected $expected occurrences of '$line', got $actual"
    fi

    ok "saw $expected occurrences of '$line'"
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

run_session() {
    local label="$1"
    local output

    if ! output="$("$BIN" "$DATA_DIR" <"$COMMANDS")"; then
        printf '\n--- session output ---\n%s\n' "$output" >&2
        fail "$label failed"
    fi

    printf '%s' "$output"
}

printf '=== mini-LSM engine end-to-end test ===\n'

command -v cargo >/dev/null 2>&1 || fail "cargo was not found on PATH"

printf 'building lsm...\n'

if ! (cd "$ROOT" && CARGO_INCREMENTAL=0 cargo build --quiet --bin lsm); then
    fail "cargo build --bin lsm failed"
fi

[[ -x "$BIN" ]] || fail "lsm binary not found: $BIN"

DATA_DIR="$(mktemp -d "${TMPDIR:-/tmp}/mini-lsm-engine.XXXXXX")"
COMMANDS="$DATA_DIR/commands.txt"

printf 'data directory: %s\n' "$DATA_DIR"

# ---------------------------------------------------------------------------
printf '\n[1] write, flush twice, compact, and delete\n'
# ---------------------------------------------------------------------------

cat >"$COMMANDS" <<'EOF'
PING
PUT user:1 Ahmad
PUT user:2 Sara
PUT user:1 Ali
PUT greeting hello world
FLUSH
PUT user:1 Ali-v2
PUT user:3 Omar
FLUSH
STATS
GET user:1
GET greeting
COMPACT
STATS
GET user:1
GET user:2
GET user:3
DEL user:2
FLUSH
COMPACT
GET user:2
GET greeting
QUIT
EOF

output="$(run_session 'first session')"

expect_lines "$output" \
    "PONG" \
    "STATS memtable=0 sstables=2 l0=2" \
    "STATS memtable=0 sstables=1 l0=0" \
    "VALUE Ali-v2" \
    "VALUE hello world" \
    "VALUE Sara" \
    "VALUE Omar" \
    "NOT_FOUND" \
    "BYE"

expect_count "$output" "OK" 12

sstables="$(count_files sst)"
temp_files="$(count_files tmp)"

[[ "$sstables" == "1" ]] || fail "expected one SSTable after compaction, found $sstables"
ok "one SSTable remains after compaction"
[[ "$temp_files" == "0" ]] || fail "expected no temporary files, found $temp_files"
ok "no temporary files remain"

wal_bytes="$(wal_size)"
[[ "$wal_bytes" == "0" ]] || fail "expected an empty WAL after flush, found $wal_bytes bytes"
ok "WAL was truncated after flush"

# ---------------------------------------------------------------------------
printf '\n[2] a new process reads the compacted state\n'
# ---------------------------------------------------------------------------

cat >"$COMMANDS" <<'EOF'
PING
GET user:1
GET user:2
GET user:3
GET greeting
SCAN
SCAN user:1 user:3
STATS
QUIT
EOF

output="$(run_session 'second session')"

expect_lines "$output" \
    "PONG" \
    "VALUE Ali-v2" \
    "NOT_FOUND" \
    "VALUE Omar" \
    "VALUE hello world" \
    "ENTRY greeting hello world" \
    "ENTRY user:1 Ali-v2" \
    "ENTRY user:3 Omar" \
    "ENTRY user:1 Ali-v2" \
    "END" \
    "STATS memtable=0 sstables=1 l0=0" \
    "BYE"

# ---------------------------------------------------------------------------
printf '\n[3] write after reopen, flush, and compact again\n'
# ---------------------------------------------------------------------------

cat >"$COMMANDS" <<'EOF'
PUT user:1 Ali-v3
FLUSH
COMPACT
GET user:1
STATS
QUIT
EOF

output="$(run_session 'third session')"

expect_lines "$output" \
    "VALUE Ali-v3" \
    "STATS memtable=0 sstables=1 l0=0" \
    "BYE"

expect_count "$output" "OK" 3

sstables="$(count_files sst)"
temp_files="$(count_files tmp)"

[[ "$sstables" == "1" ]] || fail "expected one SSTable after second compaction, found $sstables"
ok "one SSTable remains after the second compaction"
[[ "$temp_files" == "0" ]] || fail "expected no temporary files, found $temp_files"
ok "no temporary files remain after the second compaction"

# ---------------------------------------------------------------------------
printf '\n[4] a final process confirms the compacted state survived\n'
# ---------------------------------------------------------------------------

cat >"$COMMANDS" <<'EOF'
GET user:1
GET user:2
GET greeting
QUIT
EOF

output="$(run_session 'fourth session')"

expect_lines "$output" \
    "VALUE Ali-v3" \
    "NOT_FOUND" \
    "VALUE hello world" \
    "BYE"

# ---------------------------------------------------------------------------
printf '\n[5] unflushed writes and a delete are synced to the WAL\n'
# ---------------------------------------------------------------------------

cat >"$COMMANDS" <<'EOF'
PUT volatile value
DEL user:3
QUIT
EOF

output="$(run_session 'WAL write session')"

expect_lines "$output" "BYE"
expect_count "$output" "OK" 2

wal_bytes="$(wal_size)"
[[ "$wal_bytes" != "0" ]] || fail "expected unflushed WAL records before restart"
ok "WAL contains unflushed records before restart"

# ---------------------------------------------------------------------------
printf '\n[6] a new process replays the WAL without an explicit flush\n'
# ---------------------------------------------------------------------------

cat >"$COMMANDS" <<'EOF'
GET volatile
GET user:3
STATS
QUIT
EOF

output="$(run_session 'WAL replay session')"

expect_lines "$output" \
    "VALUE value" \
    "NOT_FOUND" \
    "STATS memtable=2 sstables=1 l0=0" \
    "BYE"

# ---------------------------------------------------------------------------
printf '\n[7] flushing the replayed memtable truncates the WAL\n'
# ---------------------------------------------------------------------------

cat >"$COMMANDS" <<'EOF'
FLUSH
QUIT
EOF

output="$(run_session 'WAL flush session')"

expect_lines "$output" "BYE"
expect_count "$output" "OK" 1

wal_bytes="$(wal_size)"
[[ "$wal_bytes" == "0" ]] || fail "expected the WAL to be empty after flush, found $wal_bytes bytes"
ok "WAL was truncated after replaying and flushing"

# ---------------------------------------------------------------------------
printf '\n[8] a final process confirms the flushed WAL data survived\n'
# ---------------------------------------------------------------------------

cat >"$COMMANDS" <<'EOF'
GET volatile
GET user:3
STATS
QUIT
EOF

output="$(run_session 'WAL final session')"

expect_lines "$output" \
    "VALUE value" \
    "NOT_FOUND" \
    "STATS memtable=0 sstables=2 l0=1" \
    "BYE"

printf '\n=== PASS: %d checks ===\n' "$CHECKS"
