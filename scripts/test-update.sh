#!/usr/bin/env bash
# Which files update.sh replaces and which it keeps, on made-up installs. Starts no
# containers; needs Docker Compose, which update.sh checks its files with.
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

grep -q "^    $(hash "$repo/docker-compose.yml")\$" "$repo/update.sh" ||
  fail "update.sh lists the current docker-compose.yml: add $(hash "$repo/docker-compose.yml") to shipped_compose"
echo "ok: update.sh knows the current docker-compose.yml"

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

install_with "$repo/docker-compose.yml" "$outdated"
update A=1
is_new || fail "a shipped file is replaced when its record is outdated"
echo "ok: a shipped file is replaced when its record is outdated"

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
echo "update.sh: all passed"
