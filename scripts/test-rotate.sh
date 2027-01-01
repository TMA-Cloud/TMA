#!/usr/bin/env bash
# What rotate.sh leaves in .env when a new database password is interrupted or refused, with a
# made-up docker. Starts no containers.
set -euo pipefail
# Started in the background it would ignore Ctrl+C, and bash cannot undo that.
[[ "$(trap -p INT)" != *"''"* ]] || exec perl -e '$SIG{INT} = "DEFAULT"; exec @ARGV' bash "$0" "$@"
repo="$(cd "$(dirname "$0")/.." && pwd)"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
cd "$work"
mkdir bin
# PASSWORD holds the one the database has. MODE is how setting a new one goes: "works", "refused",
# "lost" (set, but the answer never comes) or "gone" (nor does PostgreSQL answer after it).
export PASSWORD="$work/password" STARTED="$work/started" GROUP_ID="$work/group" PATH="$work/bin:$PATH"
cat >bin/docker <<'STUB'
#!/usr/bin/env bash
case "$*" in
  "compose ps "*) echo app ;;
  "compose up "*)
    [[ "$CTRL_C" != restart ]] || kill -INT -- "-$(cat "$GROUP_ID")"
    echo Started
    sleep 0.3
    touch "$STARTED" ;;
  *"db-password --stdin")
    new="$(cat)"
    [[ "$CTRL_C" != password && "$CTRL_C" != twice ]] || kill -INT -- "-$(cat "$GROUP_ID")"
    # Pressed again and again, as someone does who sees no answer.
    if [[ "$CTRL_C" == twice ]]; then
      # Read once: this may go on into the next run.
      group="$(cat "$GROUP_ID")"
      { for _ in {1..12}; do sleep 0.2; kill -INT -- "-$group"; done; } >/dev/null 2>&1 &
    fi
    # The container goes on without the command that asked.
    ( [[ "$MODE" == refused ]] || { sleep 0.3; printf '%s' "$new" >"$PASSWORD"; } )
    [[ "$MODE" == works ]] ;;
  "compose exec -T postgres "*)
    [[ "$MODE" != gone ]] || exit 1
    read -r url
    [[ "$url" == *":$(cat "$PASSWORD")@"* ]] ;;
esac
STUB
# Ctrl+C just before the new .env takes the place of the old one.
cat >bin/mv <<STUB
#!/usr/bin/env bash
if [[ "\$CTRL_C" == place && "\${*: -1}" == .env ]]; then
  kill -INT -- "-\$(cat "\$GROUP_ID")"
  sleep 0.2
fi
exec "$(command -v mv)" "\$@"
STUB
chmod +x bin/docker bin/mv
cp "$repo/rotate.sh" .
touch compose.yml

fail() { echo "FAILED: $1"; cat log; exit 1; }
# Runs in a process group of its own, as in a terminal.
rotate() {
  export MODE="$1" CTRL_C="${2:-}"
  rm -rf .rotate-backup rotate.log "$STARTED"
  printf old >"$PASSWORD"
  echo 'DATABASE_URL=postgresql://postgres:old@postgres:5432/tma' >.env
  local ended_with=0 run='exec ./rotate.sh db'
  # Away from any terminal, so what is said after the pipe is gone goes to a file.
  # shellcheck disable=SC2016 # expanded by the shell it starts
  [[ -z "${3:-}" ]] || run='trap : INT; ./rotate.sh db 2>&1 | '"$3"'; exit "${PIPESTATUS[0]}"'
  set -m
  perl -e 'use POSIX; if (fork) { wait; exit($? >> 8) } POSIX::setsid(); exec @ARGV' \
    bash -c 'echo $$ >"$GROUP_ID"; '"$run" >log 2>&1 || ended_with=$?
  set +m
  [[ ! -e .rotate.lock ]] || fail "the lock is gone"
  return "$ended_with"
}
opens() { grep -q ":$(cat "$PASSWORD")@" "$1"; }

rotate works || fail "a rotation works"
opens .env || fail ".env has the new password"
! grep -q ':old@' .env || fail "and not the old one"
[[ ! -e .rotate-backup ]] || fail "the backup of the old one is gone"
echo "ok: .env has the new password"
rotate works password || fail "Ctrl+C does not stop a rotation halfway"
opens .env || fail ".env has the new password after Ctrl+C"
! grep -q ':old@' .env || fail "and not the old one"
echo "ok: Ctrl+C while the password changes does not lose it"
rotate works place || fail "nor does Ctrl+C stop it as .env is replaced"
opens .env || fail ".env has the new password when Ctrl+C comes as it is replaced"
[[ -e "$STARTED" && ! -e .rotate-backup ]] || fail "the containers start with it"
echo "ok: nor as .env is replaced"
for ctrl_c in password twice; do
  rotate works "$ctrl_c" cat || fail "nor when it also ends what the output is piped into"
  opens .env || fail ".env has the new password after Ctrl+C with the output piped"
  [[ -e "$STARTED" && ! -e .rotate-backup ]] || fail "the containers start with it"
  grep -q 'Containers are running' rotate.log || fail "it says so in a file"
done
echo "ok: nor with the output piped, however often it is pressed"
# As a dropped SSH session without a terminal: the reader goes and no signal comes.
rotate works '' 'sh -c "read -r _; read -r _"' || fail "a rotation outlives the reader of its output"
opens .env || fail ".env has the new password when nobody reads the output"
[[ -e "$STARTED" && ! -e .rotate-backup ]] || fail "the containers start with it when nobody reads"
grep -q 'Containers are running' rotate.log || fail "it says so in a file when nobody reads"
echo "ok: a rotation whose output nobody reads any more finishes"
for piped in '' cat; do
  rotate works restart "$piped" || fail "Ctrl+C does not stop the restart"
  [[ -e "$STARTED" && ! -e .rotate-backup ]] || fail "the containers start with the new password after all"
done
echo "ok: Ctrl+C while the containers restart does not leave them on the old password"
rotate lost || fail "a change whose answer was lost goes on"
opens .env || fail ".env has the new password when the answer was lost"
echo "ok: a password that was changed after all is kept"
if rotate refused; then fail "a refused password fails the rotation"; fi
opens .env || fail "the old password stays"
[[ ! -e .rotate-backup ]] || fail "no backup is left"
grep -q 'was not changed' log || fail "it says that nothing changed"
echo "ok: a refused password changes nothing"
if rotate gone; then fail "a rotation that cannot tell fails"; fi
opens .rotate-backup/env.new || fail "it keeps the new password"
grep -q 'env.new' log || fail "and says where"
! grep -q 'was not changed' log || fail "and does not claim nothing changed"
echo "ok: when the database does not answer, the new password is kept"
echo "rotate.sh: all passed"
