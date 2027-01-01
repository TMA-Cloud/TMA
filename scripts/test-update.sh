#!/usr/bin/env bash
# Which files update.sh replaces, which it keeps, and what it does to .env, on made-up
# installs. Starts no containers; needs Docker Compose, which update.sh checks its files with.
set -euo pipefail
repo="$(cd "$(dirname "$0")/.." && pwd)"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

fail() { echo "FAILED: $1"; [[ -f "$work/log" ]] && cat "$work/log"; exit 1; }
hash() { sha256sum "$1" | cut -d' ' -f1; }

# An install holding $1 as compose.yml, with the checksum $2 on record for it.
install_with() {
  rm -rf "$work/install" && mkdir -p "$work/install/secrets"
  cd "$work/install"
  cp "$1" compose.yml
  cp "$repo"/{setup,rotate,update}.sh "$repo/scripts/db-backup-restore.sh" .
  printf 'DATABASE_URL=postgresql://a:b@postgres:5432/c\nREDIS_URL=redis://redis:6379\n' >.env
  echo key >secrets/file_encryption_key
  [[ -z "$2" ]] || echo "$2 compose.yml" >.tma-manifest
}
update() { env TMA_NO_START=1 TMA_LOCAL_SOURCE="$work/new" "$@" ./update.sh >"$work/log" 2>&1 || fail "update.sh ran"; }
is_new() { cmp -s compose.yml "$work/new/docker-compose.yml"; }

# The next release, whose compose file differs from today's.
mkdir -p "$work/new/scripts"
cp "$repo"/{setup,rotate,update}.sh "$repo/.env.example" "$work/new/"
cp "$repo/scripts/db-backup-restore.sh" "$work/new/scripts/"
{ cat "$repo/docker-compose.yml"; echo '# next release'; } >"$work/new/docker-compose.yml"
outdated="$(printf 'an older release' | sha256sum | cut -d' ' -f1)"

install_with "$repo/docker-compose.yml" "$(hash "$repo/docker-compose.yml")"
update A=1
is_new || fail "a file as installed is replaced"
echo "ok: a file as installed is replaced"

sed 's/shared_buffers=512MB/shared_buffers=1GB/' "$repo/docker-compose.yml" >"$work/edited.yml"
install_with "$work/edited.yml" "$outdated"
update A=1
cmp -s compose.yml "$work/edited.yml" || fail "an edited file is kept"
cmp -s compose.yml.new "$work/new/docker-compose.yml" || fail "the new one is saved beside it"
grep -q 'has local edits' "$work/log" || fail "the update says so"
echo "ok: an edited file is kept, with the new one beside it"

update TMA_FORCE=1
is_new || fail "TMA_FORCE=1 replaces it"
cmp -s .update/backup-*/compose.yml "$work/edited.yml" || fail "the edited file is backed up"
echo "ok: TMA_FORCE=1 replaces it and backs it up"
[[ ! -e compose.yml.new ]] || fail "the file saved beside it is gone"
echo "ok: the file saved beside it is gone"

# An edited file, the new one copied over it by hand, then the release after that.
install_with "$work/edited.yml" "$outdated"
update A=1
cp compose.yml.new compose.yml
echo '# the release after' >>"$work/new/docker-compose.yml"
update A=1
is_new || fail "a new file copied into place by hand is not taken for an edited one"
echo "ok: a new file copied into place by hand is not taken for an edited one"

# An .env from an older version: text we no longer ship, and the user's own lines.
install_with "$repo/docker-compose.yml" ""
{
  echo '# Jobs each queue runs at once in the worker.'
  grep -v -e '^# The most jobs' -e '^# LISTEN_ADDRESS=' "$repo/.env.example" |
    sed -e 's/^PORT=.*/# behind a proxy\nPORT=8080/' -e 's/^JWT_SECRET=.*/JWT_SECRET=a=b#c d/' -e 's/^# DB_POOL_MAX=.*/DB_POOL_MAX=50/'
  printf '%s\n' '# mine' 'HTTP_PROXY=http://proxy:1'
} >.env
settings() { grep -E '^[A-Za-z_][A-Za-z0-9_]*=' "$1" | sort; }
settings .env >"$work/settings"
cp .env "$work/env"
update A=1
settings .env | cmp -s - "$work/settings" || fail "every setting in .env is as it was"
cmp -s .update/backup-*/.env "$work/env" || fail "the previous .env is backed up"
echo "ok: every setting in .env is as it was, and the previous file is backed up"
! grep -q '^# Jobs each queue' .env || fail "old comments are gone"
# DB_POOL_MAX is set, so its example line is not needed.
missing="$(grep '^#' "$repo/.env.example" | grep -v '^# DB_POOL_MAX=' | grep -vxFf .env || true)"
[[ -z "$missing" ]] || fail "every current comment is there, but not: $missing"
echo "ok: the comments in .env are this version's"
[[ "$(grep -A1 '^# behind a proxy' .env | tail -n1)" == PORT=8080 ]] || fail "a comment of the user's stays above its setting"
[[ "$(grep -A1 '^# mine' .env | tail -n1)" == HTTP_PROXY=* ]] || fail "so does one above a setting we do not know"
echo "ok: the user's comments stay above their settings"
cp .env "$work/env"
update A=1
cmp -s .env "$work/env" || fail "a second update leaves .env alone"
echo "ok: a second update leaves .env alone"
# shellcheck disable=SC2016 # written as it is
echo 'URL=http://${HOST}/' >>.env
sed -i.bak 's/^# The most jobs/# Jobs/' .env
cp .env "$work/env"
update A=1
cmp -s .env "$work/env" || fail "an .env it cannot move safely is left alone"
echo "ok: an .env it cannot move safely is left alone"

# Settings: BACKEND_URL was removed on purpose, JWT_SECRET is in a file, NEW_ONE is new
# and OLD_ONE and OLD_USED are gone. The compose override still uses the last. NEW_SECRET is
# new too, but set as a file; no .env.example ever named the last two in .env.
install_with "$repo/docker-compose.yml" ""
{ grep -v '^# RUST_LOG=' "$repo/.env.example"; printf 'OLD_ONE=1\nOLD_USED=1\n'; } >.env.example
printf '\n# What it does.\nNEW_ONE=1\nNEW_SECRET=sample\n' >>"$work/new/.env.example"
# shellcheck disable=SC2016 # written as it is
printf 'services:\n  app:\n    labels: ["a=${OLD_USED}"]\n' >compose.override.yml
{
  grep -v -e '^BACKEND_URL=' -e '^JWT_SECRET=' "$repo/.env.example"
  printf '%s\n' JWT_SECRET_FILE=/run/secrets/jwt RUST_LOG=info BACKUP_RETAIN_COUNT=3 MY_OWN=1 OLD_ONE=2 OLD_USED=2 \
    NEW_SECRET_FILE=/run/secrets/new ONLYOFFICE_REJECT_UNAUTHORIZED=false DB_HELD_CURSOR_LIMIT=2
} >.env
settings .env >"$work/settings"
update A=1
{ cat "$work/settings"; echo NEW_ONE=1; } | sort >"$work/expected"
settings .env | cmp -s - "$work/expected" || fail "only a setting that is new is added"
grep -q 'Added to .env: NEW_ONE\.' "$work/log" || fail "the update names it"
[[ "$(grep -B1 '^NEW_ONE=' .env | head -n1)" == '# What it does.' ]] || fail "it comes with its comment"
echo "ok: a new setting is added; one that was removed, or is in a file, is not"
grep -q 'remove them from .env: DB_HELD_CURSOR_LIMIT OLD_ONE ONLYOFFICE_REJECT_UNAUTHORIZED$' "$work/log" || fail "only settings this update drops are listed, unless the compose files use them"
echo "ok: only settings this update drops are listed as such"
grep -q '^# BACKEND_URL=' .env || fail "a setting .env does not have is there as a comment"
cp .env "$work/env"
update A=1
cmp -s .env "$work/env" || fail "a second update leaves this .env alone too"
echo "ok: a second update leaves this .env alone too"

# Without the .env.example of the version before, nobody can tell what is new.
install_with "$repo/docker-compose.yml" ""
printf '%s\n' NEW_SECRET_FILE=/run/secrets/new DB_HELD_CURSOR_LIMIT=2 MY_OWN=1 >>.env
settings .env >"$work/settings"
update A=1
settings .env | cmp -s - "$work/settings" || fail "no setting is added when what is new is unknown"
grep -q 'Not set in .env.* JWT_SECRET ' "$work/log" || fail "the update names those it leaves out"
! grep -q 'Not set in .env.* NEW_SECRET[ .]' "$work/log" || fail "but not one that is set as a file"
grep -q 'remove them from .env: DB_HELD_CURSOR_LIMIT$' "$work/log" || fail "a dropped setting no .env.example named is listed"
echo "ok: without an earlier .env.example no setting is added"

# 3.1.6 and older: one setting for each part of the URLs.
install_with "$repo/docker-compose.yml" ""
printf '%s\n' BPORT=8080 DB_HOST=postgres DB_USER=tma DB_PASSWORD=dbsecret DB_NAME=files DB_SSLMODE=disable REDIS_HOST=redis REDIS_PASSWORD=redissecret >.env
grep -v '^PORT=' "$repo/.env.example" >.env.example
cp -R . "$work/before"
if env TMA_NO_START=1 TMA_LOCAL_SOURCE="$work/new" ./update.sh >"$work/log" 2>&1; then fail "an .env of 3.1.6 stops the update"; fi
diff -r . "$work/before" >/dev/null || fail "nothing is changed then"
for line in 'DATABASE_URL=postgresql://tma:<DB_PASSWORD>@postgres:5432/files' 'REDIS_URL=redis://:<REDIS_PASSWORD>@redis:6379/0'; do
  grep -qxF "  $line" "$work/log" || fail "the message says to add $line"
done
! grep -q secret "$work/log" || fail "and shows no password"
echo "ok: an .env of 3.1.6 stops the update before it changes anything"
sed -i.bak 's/^DB_SSLMODE=.*/DB_SSLMODE="require"/' .env
if env TMA_NO_START=1 TMA_LOCAL_SOURCE="$work/new" ./update.sh >"$work/log" 2>&1; then fail "an .env of 3.1.6 stops the update"; fi
grep -qxF '  DATABASE_URL=postgresql://tma:<DB_PASSWORD>@postgres:5432/files?sslmode=require' "$work/log" ||
  fail "DB_SSLMODE=require goes into the URL"
echo "ok: DB_SSLMODE=require goes into the URL"
printf '%s\n' DATABASE_URL=postgresql://tma:dbsecret@postgres:5432/files REDIS_URL=redis://:redissecret@redis:6379/0 >>.env
update A=1
grep -qx 'PORT=8080' .env || fail "BPORT keeps its value as PORT"
echo "ok: with the URLs it goes on, and BPORT keeps its value as PORT"

# Before 3.1.6 the encryption key was in .env too, under numbers of its own.
install_with "$repo/docker-compose.yml" ""
rm -r secrets
printf '%s\n' DB_HOST=postgres DB_PASSWORD=dbsecret DB_NAME=files REDIS_HOST=redis FILE_ENCRYPTION_KEY=keysecret FILE_KEK_VERSION=2 FILE_ENCRYPTION_KEY_V1=oldsecret '# FILE_ENCRYPTION_KEY_V3=x' >.env
cp "$repo/.env.example" .env.example
key_steps_shown() {
  [[ "$(grep -xE '    [0-9]+:<.*>' "$work/log")" == $'    2:<FILE_ENCRYPTION_KEY>\n    1:<FILE_ENCRYPTION_KEY_V1>' ]] ||
    fail "the message says what to write for each key"
  ! grep -qE 'keysecret|oldsecret' "$work/log" || fail "and shows no key"
}
if env TMA_NO_START=1 TMA_LOCAL_SOURCE="$work/new" ./update.sh >"$work/log" 2>&1; then fail "an .env of 3.1.5 stops the update"; fi
grep -q 'DATABASE_URL=' "$work/log" || fail "the message says to add the URLs"
key_steps_shown
echo "ok: an .env of 3.1.5 stops the update, which says how to move the key"
printf '%s\n' DATABASE_URL=postgresql://tma:dbsecret@postgres:5432/files REDIS_URL=redis://redis:6379/0 >>.env
echo '# as installed long ago' >>compose.yml
cp compose.yml "$work/compose-before"
if env TMA_NO_START=1 TMA_LOCAL_SOURCE="$work/new" ./update.sh >"$work/log" 2>&1; then fail "the key still in .env stops the update"; fi
key_steps_shown
cmp -s compose.yml "$work/compose-before" || fail "nothing is replaced then"
echo "ok: with the URLs added but not the key it stops again, before it replaces anything"
mkdir secrets
printf '2:keysecret\n1:oldsecret\n' >secrets/file_encryption_key
update A=1
is_new || fail "with the key in its file it goes on"
echo "ok: with the key in its file it goes on"
install_with "$work/edited.yml" "$outdated"
rm -r secrets
echo FILE_ENCRYPTION_KEY=keysecret >>.env
update A=1
cmp -s compose.yml "$work/edited.yml" || fail "an edited compose.yml that stays may read the key from .env"
echo "ok: an edited compose.yml that stays may read the key from .env"

# A relative TMA_DIR, with an update.sh that replaces itself and starts again.
install_with "$repo/docker-compose.yml" ""
echo '# an older one' >>update.sh
rm -f .tma-manifest
cd "$work"
env TMA_DIR=install TMA_NO_START=1 TMA_LOCAL_SOURCE="$work/new" bash install/update.sh >"$work/log" 2>&1 || fail "a relative TMA_DIR works"
grep -q 'running the new version' "$work/log" || fail "update.sh started the new one"
cmp -s install/compose.yml "$work/new/docker-compose.yml" || fail "the update went on after that"
echo "ok: a relative TMA_DIR works when update.sh replaces itself"

# The backup, with a made-up docker. In CONTAINER is what the postgres container has in its
# environment: up to 3.1.6 the image's own settings, and no DATABASE_URL.
mkdir "$work/bin" "$work/pg"
cat >"$work/bin/docker" <<'STUB'
#!/usr/bin/env bash
case "$*" in
  "compose exec -T postgres "*)
    shift 4
    # shellcheck disable=SC2086 # several settings
    env -u DATABASE_URL -u PGUSER -u PGDATABASE $CONTAINER PATH="$PG:$PATH" "$@" ;;
  "compose ps "* | inspect*) echo app ;;
esac
STUB
printf '#!/bin/sh\n' >"$work/pg/pg_isready"
printf '#!/bin/sh\ncat >/dev/null\n' >"$work/pg/pg_restore"
cat >"$work/pg/pg_dump" <<'STUB'
#!/bin/sh
[ -n "$PGUSER" ] || { echo 'role "root" does not exist' >&2; exit 1; }
echo "$PGUSER@$PGDATABASE"
STUB
chmod +x "$work/bin/docker" "$work/pg"/*
echo tma >"$work/pg/user"
echo files >"$work/pg/name"
backed_up() {
  install_with "$repo/docker-compose.yml" ""
  env PATH="$work/bin:$PATH" PG="$work/pg" CONTAINER="$1" TMA_LOCAL_SOURCE="$work/new" ./update.sh >"$work/log" 2>&1 ||
    fail "update.sh ran with a container that has $1"
  cat backups/pre-update-*.dump 2>/dev/null || true
}
[[ "$(backed_up 'POSTGRES_USER=tma POSTGRES_DB=files')" == tma@files ]] || fail "the database of a 3.1.6 container is backed up"
[[ "$(backed_up "POSTGRES_USER_FILE=$work/pg/user POSTGRES_DB_FILE=$work/pg/name")" == tma@files ]] || fail "also with its settings in files"
[[ "$(backed_up POSTGRES_USER=tma)" == tma@tma ]] || fail "also with the image's default name"
echo "ok: the database of a container from 3.1.6 or older is backed up"
[[ -z "$(backed_up POSTGRES_PASSWORD=x)" ]] || fail "a container that names no database is not backed up as if it did"
grep -q 'so the database was not backed up' "$work/log" || fail "the update says so"
echo "ok: a container that names no database is not taken for backed up"

# A move to a new PostgreSQL that is interrupted, on an install that names its port BPORT.
# Ctrl+C ends everything in the terminal, also what the output is piped into. AT says when it is
# pressed: "restore" or "stop". SIGNAL is INT, or HUP for a terminal that closes. $APP is there
# while the app runs.
cat >"$work/bin/docker" <<'STUB'
#!/usr/bin/env bash
echo "${*//$'\n'/ }" >>"$CALLS"
# Docker ends on its own after Ctrl+C; a hangup kills it.
ctrl_c() { [[ "$SIGNAL" == HUP ]] || trap '' INT; kill "-$SIGNAL" -- "-$(cat "$GROUP_ID")"; }
if [[ "$*" == *--single-transaction* && "$AT" == restore ]]; then
  ctrl_c
  exit 1
fi
case "$*" in
  *" stop app worker")
    if [[ "$AT" == stop ]]; then
      # Docker goes on with the stop, which takes the app a while.
      (trap '' HUP; sleep 2; rm -f "$APP") >/dev/null 2>&1 &
      ctrl_c
      exit 1
    fi
    rm -f "$APP" ;;
  *" stop app worker postgres")
    while [[ -e "$APP" ]]; do sleep 0.1; done ;;
  *" up -d --wait --wait-timeout 300")
    # Pressed again, which ends the command unless it is out of the terminal's reach.
    ctrl_c
    [[ "$(perl -e 'print getpgrp(getppid)')" != "$(cat "$GROUP_ID")" ]] || exit 130
    # The update waits for this to end, so no other one can start beside it.
    sleep 0.5
    [[ -e .update.lock ]] || exit 1
    touch "$APP" ;;
  *" config --services") echo postgres ;;
  *"mv \"\$d\" ."*'[ -s "$1/docker'*) ;;
  *"state=none"*) echo "19 18 none 10 1000000" ;;
  *"df -Pk"*) echo "10 1000000" ;;
  *"run --rm"*"tma-upgrade-to-*"*) exit 1 ;;
  *pg_dump*) echo dump ;;
  "inspect "*) exit 1 ;;
esac
STUB
interrupted_move() {
  export AT="$1" SIGNAL="${4:-INT}" APP="$work/app-runs" GROUP_ID="$work/group"
  install_with "$repo/docker-compose.yml" ""
  sed -i.bak 's/image: postgres:.*/image: postgres:18-alpine/' compose.yml
  cp compose.yml "$work/compose-before"
  cp "$repo/.env.example" .env.example
  echo BPORT=8080 >>.env
  rm -f "$work/calls" "$work/log"
  touch "$APP"
  # In a session of its own: away from the terminal, and Ctrl+C does not reach this test.
  # shellcheck disable=SC2016 # expanded by the shell it starts
  env CALLS="$work/calls" PATH="$work/bin:$PATH" TMA_LOCAL_SOURCE="$work/new" \
    perl -e 'use POSIX; fork and do { wait; exit }; POSIX::setsid(); exec @ARGV' \
    bash -c 'echo $$ >"$GROUP_ID"; trap : INT HUP; '"$2" || true
  # Long enough for a stop still under way to end.
  sleep 2
  cat .update/{interrupted,hangup}-*.log >>"$work/log" 2>/dev/null || true
  grep -q 'TMA Cloud runs on PostgreSQL 18 with its data as it was' "$work/log" || fail "the update says it went back when $3"
  grep -q 'up -d --wait' < <(tail -n1 "$work/calls") || fail "everything starts again when $3"
  [[ -e "$APP" ]] || fail "the app runs again when $3"
  cmp -s compose.yml "$work/compose-before" || fail "compose.yml is the old one again when $3"
  [[ "$(grep -E '^B?PORT=' .env)" == BPORT=8080 ]] || fail "it finds its port when $3"
  echo "ok: an interrupted move goes back when $3"
}
for at in restore stop; do
  interrupted_move "$at" "./update.sh >'$work/log' 2>&1" "Ctrl+C comes at the $at and it writes to a file"
  interrupted_move "$at" "./update.sh 2>&1 | cat >'$work/log'" "Ctrl+C comes at the $at and its output is piped"
  interrupted_move "$at" "./update.sh 2>&1 | cat >'$work/log'" "its terminal closes at the $at and its output is piped" HUP
done
echo "update.sh: all passed"
