#!/usr/bin/env bash
# What db-backup-restore.sh does when a backup or restore fails or is stopped, with a made-up docker.
# Starts no containers.
set -euo pipefail
# Started in the background it would ignore Ctrl+C, and bash cannot undo that.
[[ "$(trap -p INT)" != *"''"* ]] || exec perl -e '$SIG{INT} = "DEFAULT"; exec @ARGV' bash "$0" "$@"
repo="$(cd "$(dirname "$0")/.." && pwd)"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
cd "$work"
mkdir bin
export CALLS="$work/calls" SWAPPED="$work/swapped" PATH="$work/bin:$PATH"
# FAILS matches the steps that fail, STOPS the one that works while the restore is stopped.
# CTRL_C matches the one it interrupts, which docker ends with 0; CTRL_C_AGAIN is there while
# the first of the commands that start the services is still to be interrupted too.
export CTRL_C=none CTRL_C_AGAIN="$work/again" TABLES=7
cat >bin/docker <<'STUB'
#!/usr/bin/env bash
echo "${*//$'\n'/ }" >>"$CALLS"
[[ ! "$*" =~ $FAILS ]] || exit 1
if [[ "$*" =~ $CTRL_C ]]; then
  trap '' INT
  kill -INT 0
  exit 0
fi
case "$*" in
  "compose ps -q "*) echo "${*##* }" ;;
  "compose ps --status running --services") printf 'app\npostgres\nworker\n' ;;
  "inspect "*) echo /pg ;;
  "compose start"*) if rm "$CTRL_C_AGAIN" 2>/dev/null; then exit 130; fi ;;
  *"pg_dump "*) echo dump ;;
  *"FROM pg_tables"*) echo "$TABLES" ;;
  *" --list"*) echo entry ;;
  *"RENAME TO"*) touch "$SWAPPED" ;;
  *"FROM pg_database"*) if [[ -e "$SWAPPED" ]]; then echo 1; else echo 0; fi ;;
  *FLUSHDB*) echo OK ;;
esac
[[ -z "$STOPS" || "$*" != *"$STOPS"* ]] || kill -TERM "$PPID"
STUB
chmod +x bin/docker
cp "$repo/scripts/db-backup-restore.sh" .
touch compose.yml
echo 'DATABASE_URL=postgresql://postgres:x@postgres:5432/tma' >.env
echo dump >a.dump

fail() { echo "FAILED: $1"; cat log "$CALLS"; exit 1; }
restore() {
  rm -f "$CALLS" "$SWAPPED"
  # Its own process group, as in a terminal: Ctrl+C must not reach this test.
  local ended_with=0
  set -m
  echo tma | FAILS="$1" STOPS="$2" ./db-backup-restore.sh restore a.dump >log 2>&1 || ended_with=$?
  set +m
  return "$ended_with"
}
# The restore ended early in $1, and says which data the database holds.
ended() {
  [[ "$(grep -c '^compose stop app worker' "$CALLS")" == 2 ]] || fail "they are stopped for good before they start after $1"
  [[ "$(tail -n1 "$CALLS")" == "compose start app worker" ]] ||
    fail "the services start again after $1"
  grep -q 'Started app worker again' log || fail "they did start after $1"
  if [[ -e "$SWAPPED" ]]; then
    grep -q "'tma' holds the restored data" log || fail "the restored data is said to be in place after $1"
    grep -q FLUSHDB "$CALLS" || fail "the Redis cache is cleared after $1"
  else
    grep -q "'tma' was not changed" log || fail "the database is said to be unchanged after $1"
    ! grep -q FLUSHDB "$CALLS" || fail "the Redis cache stays after $1"
  fi
  ! grep -q 'Restore Complete' log || fail "the restore is not called complete after $1"
  echo "ok: after $1 the services start again, and the restore says which data is there"
}

# Each step that can fail once the services are stopped.
for step in 'CREATE DATABASE' 'pg_restore -U' 'RENAME TO' 'information_schema.tables' 'ANALYZE'; do
  if restore "$step" ''; then fail "a failing $step fails the restore"; fi
  ended "a failed $step"
done
for step in 'pg_restore -U' 'RENAME TO' 'DROP DATABASE IF EXISTS "tma_pre' 'ANALYZE'; do
  if restore none "$step"; then fail "a restore stopped at $step fails"; fi
  ended "a stop at $step"
done

for step in 'CREATE DATABASE' 'pg_restore -U' 'FROM pg_tables' 'RENAME TO' 'DROP DATABASE IF EXISTS "tma_pre' 'ANALYZE'; do
  touch "$CTRL_C_AGAIN"
  if CTRL_C="$step" restore none ''; then fail "a restore interrupted at $step fails"; fi
  grep -q 'DROP DATABASE IF EXISTS "tma_restore' "$CALLS" || [[ -e "$SWAPPED" ]] || fail "no scratch database stays after Ctrl+C at $step"
  ended "Ctrl+C at $step and again"
done
if TABLES=0 restore none ''; then fail "a restore that loaded nothing fails"; fi
ended "a load without tables"

# Interrupted while they stop, which Docker goes on with.
touch "$CTRL_C_AGAIN"
if CTRL_C='compose stop' restore none ''; then fail "a restore interrupted while it stops the services fails"; fi
ended "Ctrl+C while the services stop"

# Piped, Ctrl+C ends the other command too. Away from any terminal, so what is said goes to a file.
rm -rf backups
for step in 'compose stop' 'pg_restore -U' 'RENAME TO'; do
  rm -f "$CALLS" "$SWAPPED"
  touch "$CTRL_C_AGAIN"
  # shellcheck disable=SC2016 # expanded by the shell it starts
  CTRL_C="$step" FAILS=none STOPS='' perl -e 'use POSIX; fork and do { wait; exit }; POSIX::setsid(); exec @ARGV' \
    bash -c 'trap : INT; echo tma | ./db-backup-restore.sh restore a.dump 2>&1 | cat >piped' || true
  cat piped backups/restore-*.log >log 2>/dev/null || fail "it says what happened in a file after Ctrl+C at $step"
  ended "Ctrl+C at $step with the output piped"
  rm -rf backups
done

# PostgreSQL gone at the swap: nobody can tell which data is there.
if restore 'RENAME TO|DROP DATABASE|FROM pg_database' ''; then fail "a restore without PostgreSQL fails"; fi
grep -q "Look for a database 'tma_pre_restore_" log || fail "it says how to tell when PostgreSQL does not answer"
! grep -q 'The restore did not finish' log || fail "and claims neither"
echo "ok: a restore that cannot tell which data is there says so"

restore none '' || fail "a restore works"
[[ "$(grep -c 'RENAME TO' "$CALLS")" == 1 ]] || fail "both renames are one transaction"
grep -q 'Restore Complete' log || fail "it says so"
[[ "$(grep -n -m1 FLUSHDB "$CALLS" | cut -d: -f1)" -lt "$(grep -n -m1 'compose start' "$CALLS" | cut -d: -f1)" ]] ||
  fail "the Redis cache is cleared before the services start"
[[ "$(grep -c -e FLUSHDB -e 'compose start' "$CALLS")" == 2 ]] || fail "each once"
echo "ok: a restore that works swaps in one transaction and clears the Redis cache before the services start"

backup() {
  rm -rf backups
  local ended_with=0
  set -m
  FAILS="$1" STOPS='' ./db-backup-restore.sh backup >log 2>&1 || ended_with=$?
  set +m
  return "$ended_with"
}
backup none || fail "a backup works"
ls backups/*.dump >/dev/null || fail "it leaves a file"
if CTRL_C='pg_dump ' backup none; then fail "a backup interrupted by Ctrl+C fails"; fi
[[ -z "$(ls backups)" ]] || fail "it leaves no file"
# Its table of contents reads well, what comes after does not.
if backup ' --file='; then fail "a dump that was cut off is no backup"; fi
[[ -z "$(ls backups)" ]] || fail "it leaves no file"
echo "ok: a backup that was interrupted or cut off leaves no file"
if FAILS=' --file=' STOPS='' ./db-backup-restore.sh verify a.dump >log 2>&1; then fail "verify finds a cut-off dump"; fi
echo "ok: verify finds a dump that was cut off"
echo "db-backup-restore.sh: all passed"
