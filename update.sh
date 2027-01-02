#!/usr/bin/env bash
# ============================================================
#  TMA Cloud – update a Docker install
# ============================================================
#  Usage, in the install directory (next to compose.yml and .env):
#    ./update.sh
#
#  Without a local copy:
#    curl -fsSL https://raw.githubusercontent.com/TMA-Cloud/TMA/main/update.sh | bash
#
#  Steps:
#    1. Downloads compose.yml, .env.example, setup.sh, rotate.sh,
#       db-backup-restore.sh and update.sh and checks them before anything
#       changes. A newer update.sh replaces this one and runs in its place.
#    2. Backs up the database with pg_dump to backups/.
#    3. Replaces the files, keeping the old ones in .update/backup-<time>/.
#       A file you edited is left alone and the new one saved next to it as
#       <name>.new. Put local compose changes in compose.override.yml instead.
#    4. Adds settings that are new in this version to .env and refreshes the
#       comments that came with it. Existing values and your own comments are
#       never changed, and a setting you removed stays removed.
#    5. Pulls the new image. When compose.yml moves to a new PostgreSQL major
#       version, dumps the database, restores it into the new version and
#       compares row counts; on any failure it goes back to the old version.
#       The old data stays in the volume under /var/lib/postgresql/<major>.
#    6. Recreates the containers that changed.
#
#  Environment (all optional):
#    TMA_DIR              Install directory (default: the current directory)
#    TMA_REF              Git branch or tag to download files from (default: main)
#    TMA_NO_START=1       Update the files only; no backup, pull or restart
#    TMA_SKIP_DB_BACKUP=1 Skip the database backup
#    TMA_NO_PULL=1        Use the image already on this machine
#    TMA_FORCE=1          Replace files you edited too (the old ones are backed up)
#    TMA_LOCAL_SOURCE     Copy files from this repository checkout instead of
#                         downloading them (for testing the script itself)
# ============================================================

set -euo pipefail

# Everything lives in main(), called on the last line: if the download is cut
# off, bash never reaches the call and nothing half-runs. It also means bash
# has read the whole script before update.sh replaces itself.
main() {
  RED='\033[0;31m'; GREEN='\033[0;32m'; YELLOW='\033[1;33m'
  CYAN='\033[0;36m'; BOLD='\033[1m'; NC='\033[0m'

  info()    { echo -e "${CYAN}[INFO]${NC}  $*"; }
  success() { echo -e "${GREEN}[OK]${NC}    $*"; }
  warn()    { echo -e "${YELLOW}[WARN]${NC}  $*"; }
  die()     { echo -e "${RED}[ERROR]${NC} $*" >&2; exit 1; }

  local repo_url="https://raw.githubusercontent.com/TMA-Cloud/TMA/${TMA_REF:-main}"
  local dir="${TMA_DIR:-$PWD}"
  local manifest=.tma-manifest
  local stamp
  stamp="$(date -u +%Y%m%dT%H%M%SZ)"
  local backup=".update/backup-${stamp}"
  local keep_backups=5
  local keep_dumps=3

  # New files are private to the current user from the moment they exist.
  umask 077
  # Started by itself (see TMA_UPDATE_REEXEC below) it is there already, and a
  # relative TMA_DIR does not lead there again.
  [[ -n "${TMA_UPDATE_REEXEC:-}" ]] || cd "$dir"
  dir="$PWD"
  [[ -f compose.yml && -f .env ]] ||
    die "No compose.yml and .env in ${dir}. Run this in the install directory, set TMA_DIR, or install with setup.sh."

  # 3.1.6 and older had a setting for each part of the two URLs, which nothing reads
  # now. Not converted here: what .env allows in a password, a URL may not.
  local -a url_lines=()
  # The last KEY= in .env without quotes, or $2.
  old_setting() {
    local value
    value="$(grep "^$1=" .env | tail -n1 | cut -d= -f2- | tr -d '\042\047\r' || true)"
    printf '%s' "${value:-$2}"
  }
  if ! grep -q '^DATABASE_URL=.' .env && grep -qE '^DB_(HOST|USER|PASSWORD|NAME)=' .env; then
    # The only value of DB_SSLMODE those versions acted on.
    local db_params=""
    [[ "$(old_setting DB_SSLMODE disable)" == require ]] && db_params="?sslmode=require"
    url_lines+=("DATABASE_URL=postgresql://$(old_setting DB_USER postgres):<DB_PASSWORD>@$(old_setting DB_HOST postgres):$(old_setting DB_PORT 5432)/$(old_setting DB_NAME tma_cloud_storage)${db_params}")
  fi
  if ! grep -q '^REDIS_URL=.' .env && grep -qE '^REDIS_(HOST|PASSWORD)=' .env; then
    local redis_auth=""
    grep -q '^REDIS_PASSWORD=.' .env && redis_auth=":<REDIS_PASSWORD>@"
    url_lines+=("REDIS_URL=redis://${redis_auth}$(old_setting REDIS_HOST redis):$(old_setting REDIS_PORT 6379)/$(old_setting REDIS_DB 0)")
  fi
  # Before 3.1.6 the master key was in .env; compose.yml mounts the file and cannot start without it.
  key_steps() {
    local old_keys
    echo "Put the encryption key in a file of its own; without it no stored file opens. In ${dir}:"
    echo "  mkdir -p secrets && chmod 700 secrets"
    echo "  Write to secrets/file_encryption_key, with the value of each setting named in < >:"
    echo "    $(old_setting FILE_KEK_VERSION 1):<FILE_ENCRYPTION_KEY>"
    old_keys="$(sed -n 's/^FILE_ENCRYPTION_KEY_V\([0-9][0-9]*\)=..*/    \1:<FILE_ENCRYPTION_KEY_V\1>/p' .env)"
    [[ -z "$old_keys" ]] || echo "$old_keys"
    echo "  chmod 444 secrets/file_encryption_key"
    echo "  Then leave FILE_ENCRYPTION_KEY= empty in .env"
  }
  local key_in_env=0
  [[ ! -e secrets/file_encryption_key ]] && grep -q '^FILE_ENCRYPTION_KEY=.' .env && key_in_env=1

  if ((${#url_lines[@]})); then
    {
      echo -e "${RED}[ERROR]${NC} This .env is from version 3.1.6 or older; newer versions read URLs instead of its DB_ and REDIS_ settings."
      echo "Nothing in the stack was changed. Add to ${dir}/.env, with the value of each setting named in < >:"
      printf '  %s\n' "${url_lines[@]}"
      echo "A password may hold only letters, digits, - . _ and ~. If one holds anything else, change it first: https://tma-cloud.github.io/Wiki/docs/guides/operations/updating#updating-from-316-or-older"
      ((key_in_env)) && key_steps
      echo "Then run update.sh again."
    } >&2
    exit 1
  fi

  command -v docker >/dev/null 2>&1 || die "Docker is required"
  docker compose version >/dev/null 2>&1 || die "Docker Compose v2 is required (the 'docker compose' command)"
  command -v curl >/dev/null 2>&1 || [[ -n "${TMA_LOCAL_SOURCE:-}" ]] || die "curl is required"

  file_hash() {
    if command -v sha256sum >/dev/null 2>&1; then
      sha256sum "$1" | cut -d' ' -f1
    else
      shasum -a 256 "$1" | cut -d' ' -f1
    fi
  }
  command -v sha256sum >/dev/null 2>&1 || command -v shasum >/dev/null 2>&1 ||
    die "sha256sum or shasum is required"

  fetch() {
    local name="$1" dest="$2"
    if [[ -n "${TMA_LOCAL_SOURCE:-}" ]]; then
      cp "${TMA_LOCAL_SOURCE}/${name}" "$dest"
    else
      # HTTPS only, including redirects, and fail on any HTTP error.
      curl --proto '=https' --tlsv1.2 -fsSL "${repo_url}/${name}" -o "$dest" ||
        die "Could not download ${repo_url}/${name}"
    fi
    [[ -s "$dest" ]] || die "${name} downloaded empty"
  }

  # The hash of a file as update.sh or setup.sh last installed it.
  recorded_hash() {
    [[ -f "$manifest" ]] || return 0
    awk -v f="$1" '$2 == f { print $1 }' "$manifest"
  }

  # A file put in place by hand leaves an outdated record. So each file offered here
  # is noted too, and one that matches any of them holds no edits.
  note_offered() {
    grep -qxF "$2 offered:$1" "$manifest" 2>/dev/null || echo "$2 offered:$1" >>"$manifest"
  }

  # SHA-256 of the compose files shipped before update.sh noted them itself.
  # Complete as it is: later versions are not added.
  local shipped_compose="
    112ed65a2e50b8aed987d5bdcc44ec5ed832e19befa9efe56284b40453a3ac91
    3f98bdfb1e7b520591be777d00bbf7f63f4c79f1927064431fb84c785e32d0af
    f67eba23a359ec2ac07568ef2931d071ea869f8aa515683a6e1ecf3309c79eae
    6375240db90cda0d4f9b21860e7a0a1126b54f3b877935506e3226c8f8a2c3db
    0ccc5dfae70cb7f8486868f8332daf114c69071db4caf5cf6d9edc4e8ff3578a
    27cd5483d36a88859185d40a354d706957c31d036f1d70e5633a625b0c0a80d1
    332fd6a64f2c653332e8fd89e7cd1b205ed4aee61aa3730eebbba9d8043558b0
    212be8ea34951574e824acfc2f993ec566eb03914c921bd3c646c4f39987ef28
    d73a7983be469fcb57e40f53fbf151e0d0ededbf1579496eb41e647c968ae971
    8b9efd2c0313effaf11d8f1030a8fc65cbcef23a020cbefbd682825ee00a32e1
  "

  record_hash() {
    local name="$1" hash="$2" tmp
    tmp="$(mktemp "${manifest}.XXXXXX")"
    [[ -f "$manifest" ]] && awk -v f="$name" '$2 != f' "$manifest" >"$tmp"
    printf '%s %s\n' "$hash" "$name" >>"$tmp"
    mv -f "$tmp" "$manifest"
  }

  # One process at a time, and never during a rotation: both rewrite .env.
  [[ -e .rotate.lock ]] && die "A rotation is running (.rotate.lock). Try again when it finishes."
  # The lock holds its run's PID, so a run killed outright does not block the next.
  if ! mkdir .update.lock 2>/dev/null; then
    local holder
    holder="$(cat .update.lock/pid 2>/dev/null || true)"
    if [[ ! "$holder" =~ ^[0-9]+$ ]] || kill -0 "$holder" 2>/dev/null; then
      die "Another update is running. If none is, remove ${dir}/.update.lock"
    fi
    # Moved aside first: of two runs started together, only one can move it.
    mv .update.lock ".update.lock.stale.$$" 2>/dev/null ||
      die "Another update is running. If none is, remove ${dir}/.update.lock"
    # A run that took it over in between has put its own lock there: give it back.
    if [[ "$(cat ".update.lock.stale.$$/pid" 2>/dev/null || true)" != "$holder" ]]; then
      mv ".update.lock.stale.$$" .update.lock 2>/dev/null || true
      die "Another update is running. If none is, remove ${dir}/.update.lock"
    fi
    rm -rf ".update.lock.stale.$$"
    mkdir .update.lock 2>/dev/null || die "Another update is running. If none is, remove ${dir}/.update.lock"
    warn "An earlier update was stopped (process ${holder} is gone); took over its lock"
  fi
  echo $$ >.update.lock/pid
  # Dumps a stopped run left half written.
  rm -f backups/pre-update-*.dump.part backups/postgres-*-to-*.dump.part
  local staging
  staging="$(mktemp -d .update-staging.XXXXXX)"
  # Compose resolves env_file and secrets paths from the file's own folder,
  # so the new compose file is checked from the install directory.
  local new_compose=.compose.update.yml
  # Expanded now: the trap runs after main() returns, when its locals are gone.
  # shellcheck disable=SC2064
  trap "rm -rf .update.lock '${staging}' '${new_compose}'" EXIT

  echo -e "\n${BOLD}TMA Cloud update${NC}\n"
  info "Downloading from ${TMA_LOCAL_SOURCE:-$repo_url}"

  fetch docker-compose.yml "$new_compose"
  fetch .env.example "${staging}/.env.example"
  local script name
  for script in setup.sh rotate.sh update.sh scripts/db-backup-restore.sh; do
    name="${script##*/}"
    fetch "$script" "${staging}/${name}"
    grep -q '^#!/usr/bin/env bash' < <(head -n1 "${staging}/${name}") || die "${name} is not a bash script"
    bash -n "${staging}/${name}" || die "${name} has a syntax error; nothing was changed"
  done
  local -a compose_files=(-f "$new_compose")
  [[ -f compose.override.yml ]] && compose_files+=(-f compose.override.yml)
  docker compose "${compose_files[@]}" config -q ||
    die "The new compose.yml does not load with this .env; nothing was changed"
  success "Downloaded and checked the new files"

  # Whether $1, whose current checksum is $2, holds edits to keep.
  has_edits() {
    local name="$1" hash="$2" recorded
    recorded="$(recorded_hash "$name")"
    if grep -qxF "$hash offered:$name" "$manifest" 2>/dev/null ||
      [[ "$name" == compose.yml && "$shipped_compose" == *" ${hash}"$'\n'* ]]; then
      recorded="$hash"
    fi
    # No record means an install from before update.sh: nothing to compare, so update it.
    [[ -n "$recorded" && "$hash" != "$recorded" && "${TMA_FORCE:-0}" != "1" ]]
  }

  # An edited compose.yml stays, and may well read the key from .env.
  if ((key_in_env)) && ! has_edits compose.yml "$(file_hash compose.yml)"; then
    {
      echo -e "${RED}[ERROR]${NC} The new compose.yml reads the encryption key from secrets/file_encryption_key, and there is none."
      echo "Nothing in the stack was changed."
      key_steps
      echo "Then run update.sh again."
    } >&2
    exit 1
  fi

  # Copy a new file into place unless the current one has local edits.
  # Prints nothing when the file is already current.
  local -a replaced=() kept=()
  install_file() {
    local src="$1" name="$2" mode="$3" new_hash current_hash
    new_hash="$(file_hash "$src")"
    note_offered "$name" "$new_hash"
    if [[ -f "$name" ]]; then
      current_hash="$(file_hash "$name")"
      if [[ "$current_hash" == "$new_hash" ]]; then
        record_hash "$name" "$new_hash"
        rm -f "${name}.new"
        return 0
      fi
      if has_edits "$name" "$current_hash"; then
        cp "$src" "${name}.new"
        chmod "$mode" "${name}.new"
        kept+=("$name")
        return 0
      fi
      mkdir -p "$backup"
      cp -p "$name" "${backup}/${name}"
    fi
    # Same-directory rename: atomic, and a running copy keeps reading the old file.
    cp "$src" "${name}.tmp-update"
    chmod "$mode" "${name}.tmp-update"
    mv -f "${name}.tmp-update" "$name"
    record_hash "$name" "$new_hash"
    # What an earlier run saved beside an edited copy.
    rm -f "${name}.new"
    replaced+=("$name")
  }

  # A newer update.sh runs the rest of the update, so its own steps apply.
  if [[ -z "${TMA_UPDATE_REEXEC:-}" ]]; then
    install_file "${staging}/update.sh" update.sh 700
    # The "-" and "+" forms keep empty arrays working under set -u in bash 3.2 (macOS).
    if [[ " ${replaced[*]-} " == *" update.sh "* ]]; then
      info "update.sh changed; running the new version"
      rm -rf .update.lock "$staging" "$new_compose"
      trap - EXIT
      TMA_UPDATE_REEXEC=1 TMA_DIR="$dir" exec bash ./update.sh "$@"
    fi
  fi

  local start=1
  [[ "${TMA_NO_START:-0}" == "1" ]] && start=0
  # For commands in the postgres container: DATABASE_URL without its password, which goes
  # into the environment. Every account on the host can read a command's arguments.
  local pg_env
  # Read, not $(cat): macOS's bash 3.2 takes the ) of a case for the end of the $( ).
  IFS= read -r -d '' pg_env <<'EOF' || true
u="${DATABASE_URL#*://}"; PGURL="$DATABASE_URL"; h="${u%%[/?]*}"
case "$h" in *:*@*)
  a="${h%@*}"; PGURL="postgresql://${a%%:*}@${h##*@}${u#"$h"}"
  # The dot keeps a newline at the end, which $( ) drops.
  PGPASSWORD="$(printf '%b.' "$(printf %s "${a#*:}" | sed 's/\\/\\\\/g; s/%\(..\)/\\x\1/g')")"
  export PGPASSWORD="${PGPASSWORD%.}" ;;
esac
# A container of 3.1.6 or older has the image's own settings instead. With none of them,
# its database is unknown, and an empty URL would reach the server all the same.
if [ -z "$DATABASE_URL" ]; then
  [ -z "$POSTGRES_USER_FILE" ] || POSTGRES_USER="$(cat "$POSTGRES_USER_FILE")"
  [ -z "$POSTGRES_DB_FILE" ] || POSTGRES_DB="$(cat "$POSTGRES_DB_FILE")"
  [ -n "$POSTGRES_USER$POSTGRES_DB" ] || exit 1
  export PGUSER="${POSTGRES_USER:-postgres}"
  export PGDATABASE="${POSTGRES_DB:-$PGUSER}"
  PGURL=postgresql://
fi
EOF

  # A server that answers, not a container that is up: a refused one restarts in a loop.
  local running=0
  # shellcheck disable=SC2016 # expanded by the container's shell
  docker compose exec -T postgres sh -c "$pg_env"'pg_isready -q -d "$PGURL"' </dev/null >/dev/null 2>&1 && running=1

  # The postgres service, or the move's one-off server while pg_ctr names it.
  local pg_ctr=""
  pg_exec() {
    if [[ -n "$pg_ctr" ]]; then
      # The one-off has no "postgres" alias, so the app can never reach it;
      # inside it, the URL points at the server itself, and so does PGHOST without one.
      # shellcheck disable=SC2016 # expanded by the container's shell
      docker exec -i "$pg_ctr" sh -c 'u="${DATABASE_URL#*://}"; r="${u##*@}"
[ -z "$DATABASE_URL" ] || export DATABASE_URL="postgresql://${u%@*}@127.0.0.1/${r#*/}"
export PGHOST=127.0.0.1; exec "$@"' sh "$@"
    else
      docker compose exec -T postgres "$@"
    fi
  }

  # Dump the running database to $1, written as $1.part and renamed once
  # pg_restore can read all of it. Same options as scripts/db-backup-restore.sh: a
  # consistent snapshot that does not block writers, restorable into a fresh database.
  dump_db() {
    mkdir -p backups
    chmod 700 backups
    # shellcheck disable=SC2016 # expanded by the container's shell, from its DATABASE_URL
    if pg_exec sh -c "$pg_env"'exec pg_dump -d "$PGURL" "$@"' sh \
      --format=custom --compress=6 --lock-wait-timeout=15000 --no-owner --no-privileges --serializable-deferrable \
      </dev/null >"${1}.part" && [[ -s "${1}.part" ]] &&
      pg_exec pg_restore --file=/dev/null <"${1}.part"; then
      mv -f "${1}.part" "$1"
    else
      rm -f "${1}.part"
      return 1
    fi
  }

  # ── PostgreSQL major versions ──
  # The postgres image keeps its data in /var/lib/postgresql/<major>/docker and
  # will not start a new major beside an older one's data. update.sh moves the
  # data by dump and restore and leaves the old directory in the volume, so
  # going back is a matter of the old image.
  local -a compose_base=(-f compose.yml)
  [[ -f compose.override.yml ]] && compose_base+=(-f compose.override.yml)
  pg_image() { grep -m1 -oE 'image: *postgres:[^[:space:]]+' "$1" | sed 's/image: *//'; }

  # Run a script as root in a one-off postgres container of compose.yml's
  # image, with the data volume mounted. Arguments after the script become $1...
  pg_volume() {
    local script="$1"
    shift
    docker compose "${compose_base[@]}" run --rm --no-deps -T --entrypoint sh postgres -c "$script" sh "$@" </dev/null
  }
  pg_sql() {
    # shellcheck disable=SC2016 # expanded by the container's shell
    pg_exec sh -c "$pg_env"'exec psql -d "$PGURL" -XAtq -v ON_ERROR_STOP=1 -c "$1"' sh "$1" </dev/null
  }
  # Exact rows in every table, to compare the restored database with the old one.
  local count_sql="SELECT format('%I.%I', n.nspname, c.relname) || ' ' ||
      (xpath('/row/c/text()', query_to_xml(format('SELECT count(*) AS c FROM %I.%I', n.nspname, c.relname), false, true, '')))[1]::text
    FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
    WHERE c.relkind IN ('r', 'p') AND n.nspname NOT IN ('pg_catalog', 'information_schema') AND n.nspname NOT LIKE 'pg_toast%'
    ORDER BY 1"

  # Scripts for the container's sh, run in /var/lib/postgresql. Older data set
  # aside goes back first, wherever a run stopped; a name that exists again is
  # never overwritten. .tma-upgrade-to-<major> marks a move that has not
  # finished, <major>/.tma-upgraded one that has; compose.yml refuses to start
  # PostgreSQL on the first, or on the second once the old server has run again.
  # shellcheck disable=SC2016 # expanded by the container's shell
  local pg_back_sh='cd /var/lib/postgresql || exit 1
for d in .tma-upgrade/*; do
  [ -e "$d" ] || continue
  [ -e "${d##*/}" ] && { echo "Both /var/lib/postgresql/${d##*/} and $d exist" >&2; exit 1; }
  mv "$d" . || exit 1
done
rmdir .tma-upgrade 2>/dev/null; true'
  # Prints the KiB that the data of major $1 takes and the KiB free in the volume.
  # shellcheck disable=SC2016 # expanded by the container's shell
  local pg_space_sh='d=$(du -sk "$1" 2>/dev/null | cut -f1)
echo "${d:-0} $(df -Pk . | awk "NR == 2 { print \$4 }")"'
  # Prints the image major, the newest older major or -, the state of a move
  # from it, and pg_space_sh's two numbers. States: none, done (the old data
  # unchanged since), changed, interrupted, unknown (upgraded by hand).
  # shellcheck disable=SC2016 # expanded by the container's shell
  local pg_probe_sh="${pg_back_sh} || exit 1"'
[ -s "$PG_MAJOR/.tma-upgraded" ] && rm -f ".tma-upgrade-to-$PG_MAJOR"
have=0; [ -s "$PGDATA/PG_VERSION" ] && have=1
old=-
for f in */docker/PG_VERSION; do
  [ -s "$f" ] || continue
  v=$(cat "$f")
  case "$v" in ""|*[!0-9]*) continue ;; esac
  [ "$v" -lt "$PG_MAJOR" ] || continue
  if [ "$old" = - ] || [ "$v" -gt "$old" ]; then old=$v; fi
done
m="$PG_MAJOR/.tma-upgraded"
state=none
if [ "$old" != - ] && [ -s "$m" ]; then
  state=changed
  [ "$(cat "$m")" = "$old $(sha256sum <"$old/docker/global/pg_control" | cut -d" " -f1)" ] && state=done
elif [ -e ".tma-upgrade-to-$PG_MAJOR" ]; then
  state=interrupted
elif [ "$old" != - ] && [ "$have" = 1 ]; then
  state=unknown
fi
set -- "$old"
printf "%s %s %s " "$PG_MAJOR" "$old" "$state"
'"${pg_space_sh}"
  # Marks the move as started, then sets older data aside: the image refuses to
  # initialise beside it. A directory of this major without PG_VERSION is what a
  # failed start left.
  # shellcheck disable=SC2016 # expanded by the container's shell
  local pg_aside_sh='cd /var/lib/postgresql || exit 1
echo "$1" >".tma-upgrade-to-$PG_MAJOR" || exit 1
[ -s "$PG_MAJOR/docker/PG_VERSION" ] || rm -rf "$PG_MAJOR"
mkdir -p .tma-upgrade || exit 1
for f in */docker/PG_VERSION; do
  [ -s "$f" ] || continue
  [ "${f%%/*}" = "$PG_MAJOR" ] || mv "${f%%/*}" .tma-upgrade/ || exit 1
done'
  # Marks the move as finished, with the old data's control file: if that
  # server runs again, the copy is out of date.
  # shellcheck disable=SC2016 # expanded by the container's shell
  local pg_mark_sh='cd /var/lib/postgresql &&
printf "%s %s\n" "$1" "$(sha256sum <"$1/docker/global/pg_control" | cut -d" " -f1)" >"$PG_MAJOR/.tma-upgraded.tmp" &&
mv -f "$PG_MAJOR/.tma-upgraded.tmp" "$PG_MAJOR/.tma-upgraded" && rm -f ".tma-upgrade-to-$PG_MAJOR"'
  # Deletes the new major's data only once the old data is back in place; the
  # unfinished mark goes last, so an interrupted rollback is finished next time.
  # shellcheck disable=SC2016 # expanded by the container's shell
  local pg_rollback_sh="${pg_back_sh} || exit 1"'
[ -s "$1/docker/PG_VERSION" ] || { echo "No PostgreSQL $1 data in the volume" >&2; exit 1; }
rm -rf "$PG_MAJOR" && rm -f ".tma-upgrade-to-$PG_MAJOR"'

  rename_setting() {
    sed "s/^$1=/$2=/" .env >.env.tmp-update
    chmod 600 .env.tmp-update
    mv -f .env.tmp-update .env
  }

  # Put back the compose.yml from before this update, so `docker compose up`
  # keeps the old PostgreSQL, and the names it has for the settings renamed below.
  # Returns 1 when this update did not replace it.
  restore_compose() {
    [[ -f "${backup}/compose.yml" ]] || return 1
    cp -p "${backup}/compose.yml" compose.yml.tmp-update
    mv -f compose.yml.tmp-update compose.yml
    record_hash compose.yml "$(file_hash compose.yml)"
    local names
    for names in ${renamed[@]+"${renamed[@]}"}; do
      rename_setting "${names##* }" "${names%% *}"
    done
    warn "compose.yml is back to the version from before this update"
  }

  # The new data directory needs about as much as the old one, and a margin.
  pg_space_ok() {
    local need=$(($1 + $1 / 10))
    (($2 >= need)) && return 0
    echo -e "${RED}[ERROR]${NC} The PostgreSQL volume has $(($2 / 1024)) MiB free; the copy needs about $((need / 1024)) MiB." >&2
    return 1
  }

  # The new server runs in a one-off container while the data moves: only it
  # may start beside an unfinished move, and it never restarts by itself.
  pg_start_move() {
    pg_stop_move || return 1
    docker compose "${compose_base[@]}" run -d --no-deps --name "$pg_move_name" \
      -e TMA_PG_MOVE=1 postgres </dev/null >/dev/null || return 1
    pg_ctr="$pg_move_name"
    local _
    for _ in $(seq 1 150); do
      # shellcheck disable=SC2016 # expanded by the container's shell
      pg_exec sh -c "$pg_env"'pg_isready -q -d "$PGURL"' </dev/null >/dev/null 2>&1 && return 0
      [[ "$(docker inspect -f '{{.State.Running}}' "$pg_ctr" 2>/dev/null)" == true ]] || break
      sleep 2
    done
    echo -e "${RED}[ERROR]${NC} PostgreSQL did not start. Its log:" >&2
    docker logs --tail 20 "$pg_ctr" >&2 2>&1
    return 1
  }
  # Fails while the one-off still runs: a second server must never start on
  # the same data directory, and PID namespaces hide it from postmaster.pid.
  pg_stop_move() {
    pg_ctr=""
    docker inspect "$pg_move_name" >/dev/null 2>&1 || return 0
    docker stop -t 60 "$pg_move_name" >/dev/null 2>&1 || true
    if [[ "$(docker inspect -f '{{.State.Running}}' "$pg_move_name" 2>/dev/null)" == true ]]; then
      echo -e "${RED}[ERROR]${NC} Could not stop the container ${pg_move_name}." >&2
      return 1
    fi
    docker rm "$pg_move_name" >/dev/null 2>&1 || true
  }
  pg_stuck() {
    echo "The container ${pg_move_name} of the PostgreSQL move still runs, so nothing else was started on its data. Stop it with: docker stop ${pg_move_name}; then run ./update.sh."
  }

  # The data moves with TMA Cloud stopped: dump from the old server, restore
  # into a new one, and compare every table's rows. Returns 1 on any failure.
  pg_move_data() {
    local old="$1" new="$2" dump="$3" pin="$4" before after space
    info "Stopping TMA Cloud"
    docker compose "${compose_base[@]}" stop app worker </dev/null || return 1
    info "Starting PostgreSQL ${old} to dump the database"
    docker compose "${compose_base[@]}" -f "$pin" up -d --no-deps --wait --wait-timeout 300 postgres </dev/null || return 1
    before="$(pg_sql "$count_sql")" || return 1
    info "Backing up the database to ${dump}"
    dump_db "$dump" || return 1
    printf '%s\n' "$before" >"${dump}.rows" || return 1
    # Measured again now that the dump is written, in case it shares the disk.
    space="$(pg_exec sh -c "cd /var/lib/postgresql && ${pg_space_sh}" sh "$old" </dev/null)" || return 1
    # shellcheck disable=SC2086 # two numbers
    pg_space_ok $space || return 1
    docker compose "${compose_base[@]}" -f "$pin" stop postgres </dev/null || return 1
    pg_volume "$pg_aside_sh" "$old" || return 1
    info "Starting PostgreSQL ${new} on a new data directory"
    pg_start_move || return 1
    pg_exec sh -c "$pg_back_sh" </dev/null || return 1
    info "Restoring the database into PostgreSQL ${new}"
    # shellcheck disable=SC2016 # expanded by the container's shell
    pg_exec sh -c "$pg_env"'exec pg_restore -d "$PGURL" "$@"' sh \
      --single-transaction --no-owner --no-privileges --exit-on-error <"$dump" || return 1
    after="$(pg_sql "$count_sql")" || return 1
    if [[ "$before" != "$after" ]]; then
      echo -e "${RED}[ERROR]${NC} The restored row counts differ (< before, > after):" >&2
      diff <(printf '%s\n' "$before") <(printf '%s\n' "$after") | grep '^[<>]' | head -n 20 >&2
      return 1
    fi
    success "Restored $(printf '%s\n' "$after" | grep -c .) tables with the same row counts"
    pg_sql "ANALYZE" >/dev/null || return 1
    # Stopped before the move is marked done: the mark lets the service start.
    pg_stop_move || return 1
    pg_volume "$pg_mark_sh" "$old" || return 1
  }

  # Runs a function in a process group of its own, which Ctrl+C in the terminal does not reach.
  # What the output is piped into (| tee) may be gone: lines then go to the terminal, or without
  # one to the file $1.
  shielded() {
    local log="$1" pid line
    shift
    set -m
    # Writing from there would stop it in a terminal that is set to tostop.
    (trap '' TTOU; "$@" 2>&1 | while IFS= read -r line; do
      { echo "$line"; } 2>/dev/null || { echo "$line" >/dev/tty; } 2>/dev/null || echo "$line" >>"$log"
    done) &
    pid=$!
    set +m
    # A signal that came before ends a wait early.
    while :; do
      wait "$pid"
      kill -0 "$pid" 2>/dev/null || break
    done
  }

  # Back to the old server and its untouched data, and to the app images this
  # run's pull replaced, then stop the update.
  pg_rollback() {
    trap '' INT TERM HUP PIPE
    mkdir -p .update
    # Ctrl+C ends a tee as well, if a moment later.
    [[ ! -p /dev/fd/1 ]] || sleep 1
    shielded ".update/interrupted-${stamp}.log" pg_go_back "$@" || true
    exit 1
  }
  pg_go_back() {
    local old="$1" new="$2" dump="$3" pin="$4" entry ref before
    warn "Going back to PostgreSQL ${old}"
    pg_stop_move || die "$(pg_stuck)"
    # The app too: Docker goes on with a stop that was interrupted, and a container that still
    # runs at the start below would not be started and end after it.
    docker compose "${compose_base[@]}" stop app worker postgres </dev/null || true
    pg_volume "$pg_rollback_sh" "$old" ||
      die "Could not put the PostgreSQL ${old} data back in place; nothing was deleted. Look in the postgres-data volume under /var/lib/postgresql/.tma-upgrade, then run ./update.sh again."
    local -a files=("${compose_base[@]}")
    if ! restore_compose; then
      files+=(-f "$pin")
      warn "compose.yml runs PostgreSQL ${new}. To stay on ${old}, set it in compose.override.yml:"
      printf '  services:\n    postgres:\n      image: postgres:%s-alpine\n' "$old" >&2
    fi
    for entry in ${pulled_refs[@]+"${pulled_refs[@]}"}; do
      ref="${entry% *}" before="${entry##* }"
      if [[ -n "$before" && "$(docker image inspect -f '{{.Id}}' "$ref" 2>/dev/null)" != "$before" ]] &&
        docker tag "$before" "$ref" 2>/dev/null; then
        info "${ref} points to the image it had before this update again"
      fi
    done
    [[ -n "${rollback_tag:-}" ]] && docker rmi "$rollback_tag" >/dev/null 2>&1
    docker compose "${files[@]}" up -d --wait --wait-timeout 300 </dev/null ||
      die "PostgreSQL ${old} and its data are back, but the containers did not come up healthy. Check: docker compose logs"
    [[ -f "$dump" ]] && info "Database backup: ${dir}/${dump}"
    die "Moving the database to PostgreSQL ${new} failed. TMA Cloud runs on PostgreSQL ${old} with its data as it was."
  }

  upgrade_postgres() {
    grep -qx postgres < <(docker compose "${compose_base[@]}" config --services 2>/dev/null) || return 0
    local probe new old state used free recovered=0
    local pg_move_name
    pg_move_name="$(docker compose "${compose_base[@]}" config 2>/dev/null | sed -n 's/^name: //p' | head -n1)"
    pg_move_name="${pg_move_name:-tma-cloud}-postgres-move"
    # Only a run holding the lock uses it, so one still there was left by a
    # killed run; it must not share the data directory with the next server.
    pg_stop_move || { restore_compose || true; die "$(pg_stuck)"; }
    if ! probe="$(pg_volume "$pg_probe_sh")"; then
      restore_compose || true
      die "Could not read the PostgreSQL data volume. The running containers were not changed."
    fi
    read -r new old state used free <<<"$probe"
    # A one-off container: it works whether PostgreSQL runs or is refused.
    local rm_cmd="docker compose run --rm --no-deps --entrypoint rm postgres -rf /var/lib/postgresql"
    local drop="${rm_cmd}/${old}"
    case "$state" in
      done)
        info "PostgreSQL ${old} data from before the upgrade to ${new} is still in the volume. Once you no longer need it: ${drop}"
        return 0 ;;
      changed)
        restore_compose || true
        die "PostgreSQL ${old} ran again after its data was copied to ${new}, so that copy is out of date and PostgreSQL ${new} does not start on it. To move again, remove it: ${rm_cmd}/${new}; then run ./update.sh." ;;
      unknown)
        restore_compose || true
        die "The volume holds PostgreSQL ${old} and ${new} data that update.sh did not move (upgraded by hand?). Remove the directory without your data, usually the old one: ${drop} (or ${new} instead of ${old}). Then run ./update.sh." ;;
      interrupted)
        [[ "$old" != - ]] || die "A move to PostgreSQL ${new} did not finish and no older data is in the volume. Restore a backup from backups/."
        # The old data was never written to, so the unfinished copy goes and the move starts over.
        warn "A move to PostgreSQL ${new} did not finish; starting it again from the PostgreSQL ${old} data"
        pg_stop_move || die "$(pg_stuck)"
        docker compose "${compose_base[@]}" stop app worker postgres </dev/null || die "Could not stop the containers"
        pg_volume "$pg_rollback_sh" "$old" ||
          die "Could not put the PostgreSQL ${old} data back in place; nothing was deleted. Look in the postgres-data volume under /var/lib/postgresql/.tma-upgrade."
        probe="$(pg_volume "cd /var/lib/postgresql && ${pg_space_sh}" "$old")" || die "Could not read the PostgreSQL data volume"
        read -r used free <<<"$probe"
        recovered=1 ;;
    esac
    [[ "$old" == - ]] && return 0

    local dump="backups/postgres-${old}-to-${new}-${stamp}.dump" pin="${staging}/postgres-${old}.yml"
    printf 'services:\n  postgres:\n    image: postgres:%s-alpine\n' "$old" >"$pin"
    if ! pg_space_ok "$used" "$free"; then
      # After a recovery the stack is already stopped, so it goes back as a failure does.
      ((recovered)) && pg_rollback "$old" "$new" "$dump" "$pin"
      restore_compose || true
      die "Free space for the move, then run ./update.sh again. The running containers were not changed."
    fi
    warn "The database is on PostgreSQL ${old} and compose.yml now runs ${new}. Moving it; TMA Cloud is offline until this finishes."
    # Ctrl+C, a stop or a dropped SSH session goes back as a failure does; kill -9
    # or a power cut is finished by the next run. Without a terminal, writing
    # would fail, so after a hangup the output goes to a file.
    # shellcheck disable=SC2064 # the values are fixed now
    trap "trap '' PIPE; { echo >&2; } 2>/dev/null || true; pg_rollback '${old}' '${new}' '${dump}' '${pin}'" INT TERM PIPE
    # shellcheck disable=SC2064 # the values are fixed now
    trap "mkdir -p .update; exec </dev/null >>'.update/hangup-${stamp}.log' 2>&1; pg_rollback '${old}' '${new}' '${dump}' '${pin}'" HUP
    pg_move_data "$old" "$new" "$dump" "$pin" || pg_rollback "$old" "$new" "$dump" "$pin"
    trap - INT TERM HUP PIPE
    success "The database is on PostgreSQL ${new}. Backup from ${old}: ${dir}/${dump}"
    info "The PostgreSQL ${old} data stays in the volume so you can go back. Once TMA Cloud works, remove it: ${drop}"
  }

  # A move that did not finish leaves no database worth a backup running, and
  # its dumps would push the real ones out of the rotation; the move takes its own.
  # Read from the volume: a refused server cannot answer.
  # shellcheck disable=SC2016 # expanded by the container's shell
  local pg_unfinished_sh='cd /var/lib/postgresql || exit 1
for f in .tma-upgrade-to-*; do
  [ -e "$f" ] && [ ! -e "${f#.tma-upgrade-to-}/.tma-upgraded" ] && exit 0
done
exit 1'
  local unfinished=0
  if ((start)) && grep -qx postgres < <(docker compose "${compose_base[@]}" config --services 2>/dev/null) &&
    pg_volume "$pg_unfinished_sh" 2>/dev/null; then
    unfinished=1
  fi

  # A backup before new migrations run: the only way back after one.
  if ((start)) && ((unfinished)); then
    info "A move to a new PostgreSQL version did not finish, so this run backs up the database when it moves it"
  elif ((start)) && ((running)) && [[ "${TMA_SKIP_DB_BACKUP:-0}" != "1" ]]; then
    local dump="backups/pre-update-${stamp}.dump"
    info "Backing up the database to ${dump}"
    dump_db "$dump" || die "The database backup failed; nothing was changed. Skip it with TMA_SKIP_DB_BACKUP=1."
    success "Database backed up ($(du -h "$dump" | cut -f1))"
    local -a dumps=(backups/pre-update-*.dump)
    if ((${#dumps[@]} > keep_dumps)); then
      rm -f "${dumps[@]:0:${#dumps[@]}-keep_dumps}"
    fi
  elif ((start)) && ! ((running)); then
    warn "PostgreSQL is not running, or its container does not name a database, so the database was not backed up"
  fi

  install_file "$new_compose" compose.yml 600
  install_file "${staging}/setup.sh" setup.sh 700
  install_file "${staging}/rotate.sh" rotate.sh 700
  install_file "${staging}/db-backup-restore.sh" db-backup-restore.sh 700
  # The settings and comments of the version being replaced, to tell what is new in
  # this one, and what is the user's own.
  [[ -f .env.example ]] && cp .env.example "${staging}/env-shipped"

  # Renamed settings keep their values under the new name, unless .env already sets it.
  local -a renamed=()
  local pair old new
  for pair in BPORT=PORT NODE_ENV=APP_ENV AUDIT_WORKER_CONCURRENCY=WORKER_CONCURRENCY; do
    old="${pair%%=*}" new="${pair#*=}"
    if grep -q "^${old}=" .env && ! grep -q "^${new}=" .env; then
      [[ -f "${backup}/.env" ]] || { mkdir -p "$backup" && cp -p .env "${backup}/.env"; }
      rename_setting "$old" "$new"
      renamed+=("${old} to ${new}")
    fi
  done

  # Append settings that are new since the .env.example this install had, each with
  # the comment lines right above it. One it had already was taken out of .env on
  # purpose, and its sample value may not be harmless: http:// in BACKEND_URL turns
  # off secure cookies. Existing lines are never touched.
  local additions="${staging}/env-additions"
  local -a added=() unsure=()
  local line key
  local -a comments=()
  : >"$additions"
  while IFS= read -r line || [[ -n "$line" ]]; do
    line="${line%$'\r'}"
    if [[ -z "$line" || "$line" =~ ^#\ *-+$ ]]; then
      comments=()
    elif [[ "$line" == \#* ]]; then
      comments+=("$line")
    elif [[ "$line" =~ ^([A-Za-z_][A-Za-z0-9_]*)= ]]; then
      key="${BASH_REMATCH[1]}"
      # The server refuses a setting given both as KEY and as KEY_FILE.
      if grep -qE "^${key}(_FILE)?=" .env; then
        :
      elif [[ ! -f "${staging}/env-shipped" ]]; then
        unsure+=("$key")
      elif ! grep -qE "^(# ?)?${key}=" "${staging}/env-shipped"; then
        ((${#comments[@]})) && printf '%s\n' "${comments[@]}" >>"$additions"
        printf '%s\n' "$line" >>"$additions"
        added+=("$key")
      fi
      comments=()
    fi
  done <"${staging}/.env.example"

  if ((${#added[@]})); then
    mkdir -p "$backup"
    [[ -f "${backup}/.env" ]] || cp -p .env "${backup}/.env"
    cp -p .env .env.tmp-update
    [[ -n "$(tail -c1 .env.tmp-update)" ]] && echo >>.env.tmp-update
    {
      echo
      echo "# Added by update.sh on ${stamp}"
      cat "$additions"
    } >>.env.tmp-update
    chmod 600 .env.tmp-update
    mv -f .env.tmp-update .env
  fi

  # Settings in .env that the new version does not read: the .env.example it replaces
  # names them and the new one does not, or they are listed here because none ever did.
  # Any other may be read by a script, a library, Docker Compose or the user's own
  # compose file.
  local dropped=" DB_HELD_CURSOR_LIMIT ONLYOFFICE_REJECT_UNAUTHORIZED "
  local -a unused=()
  while IFS= read -r key; do
    [[ "$dropped" == *" ${key} "* ]] || grep -qsE "^(# ?)?${key}=" "${staging}/env-shipped" || continue
    grep -qE "^(# ?)?${key}=" "${staging}/.env.example" && continue
    grep -qwF "$key" compose.yml compose.override.yml 2>/dev/null || unused+=("$key")
  done < <(grep -oE '^[A-Za-z_][A-Za-z0-9_]*=' .env | tr -d '=' | sort -u)

  # Lays .env out like the new .env.example, so its comments match this version.
  # Setting lines are copied as they are. Comments nobody shipped are the user's:
  # they stay above the setting they belong to. A setting .env does not have is
  # there as a comment. Settings the example does not name go last. Leaves .env
  # alone when unsure, and unless every setting is still there.
  local refreshed=0
  refresh_env() {
    local shipped="${staging}/env-shipped" out="${staging}/env-refreshed"
    # Lines this cannot move safely: values over several lines or that use other
    # settings, Windows line endings, and anything else than KEY=value.
    if [[ -L .env ]] || LC_ALL=C grep -qE $'\r|^[^#]*=.*\\$[A-Za-z_{]|^[^#=]*=[[:space:]]*("[^"]*|\'[^\']*)$' .env ||
      LC_ALL=C grep -qvE '^[[:space:]]*(#.*)?$|^[A-Za-z_][A-Za-z0-9_]*=' .env; then
      info "The comments in .env were left as they are; .env.example has the current ones"
      return 0
    fi
    # The saved .env.example names the comments to replace. These are the ones from
    # before update.sh did this; complete as it is, later ones are not added.
    cat >>"$shipped" <<'SHIPPED'
# Days of inactivity before a session ends. The token is re-issued while the
# user is active, so an active user is never logged out mid-use.
# Google OAuth 2.0 Configuration
# The storage bucket (Cloudflare R2, AWS S3, RustFS, MinIO...) is not set here.
# The first user connects it in Settings > Storage. Its secret key is stored
# encrypted under FILE_ENCRYPTION_KEY, so keep that key safe and backed up.
#
# FILE_ENCRYPTION_KEY is the master key for every file and must never live in
# the database. Production requires a random 32-byte key; generate one with
# "npm run key:generate" in backend/. To keep it out of the environment, set
# FILE_ENCRYPTION_KEY_FILE to a file holding it instead; the same _FILE form
# works for FILE_ENCRYPTION_KEY_V<n>. docker-compose.yml already does this with
# secrets/file_encryption_key, so leave FILE_ENCRYPTION_KEY empty under Docker.
# The server refuses to start if the key does not match the stored data.
# Master key version. To rotate: set a new FILE_ENCRYPTION_KEY, bump this, and
# keep the previous key as FILE_ENCRYPTION_KEY_V<oldVersion> until rotate-kek.js
# reports Remaining=0. See the wiki for the full rotation steps.
# FILE_ENCRYPTION_KEY_V1=previous_master_key
# ONLYOFFICE Background Save
# Optional override. Use 1-60 whole minutes that divide evenly into an hour;
# omitted or invalid values use the five-minute application schedule.
# ONLYOFFICE_AUTOSAVE_INTERVAL_MS=300000
# Logging & Audit System
# Optional override; omitted defaults to 60.
# QUEUE_METRICS_INTERVAL_SECONDS=60
# Last-access ("Last opened") tracking
# Set to 0/false to stop recording access times, the way Windows ships with
# NtfsDisableLastAccessUpdate set.
# How stale a stored timestamp must be before a read is written down again.
# 60 matches the one-hour accuracy NTFS promises; lower it for finer
# timestamps at the cost of more writes, 0 to record every single read.
# How long access times may sit buffered in memory before being written.
# random 32-byte key ("npm run key:generate"). Leave empty under Docker, which
# "npm run rotate -- key".
# Takes any libpq parameter, read as psql reads it: sslmode (disable, require,
# verify-ca, verify-full), sslrootcert, application_name, connect_timeout, ...
# production turns on secure cookies and refuses development-only keys.
# Jobs each queue runs at once in the worker.
# Not in .env.example
SHIPPED
    LC_ALL=C awk '
      function key(l) { sub(/^# ?/, "", l); sub(/=.*/, "", l); return l }
      function attach(k) { note[k] = note[k] mine; mine = "" }
      function shipped_line(l) { return (l in shipped) || l ~ /^# Added by update.sh on / }
      function own(l) { return l ~ /^[ \t]*#/ && l !~ /^# -+$/ && !shipped_line(l) }
      FNR == 1 { file++ }
      # A setting .env does not have was put there as a comment.
      file == 1 { shipped[$0] = 1; shipped["# " $0] = 1; next }
      file == 2 {
        example[++examples] = $0
        if (/^#/) shipped[$0] = 1
        else shipped["# " $0] = 1
        if (/^(# ?)?[A-Za-z_][A-Za-z0-9_]*=/) named[key($0)] = 1
        next
      }
      { line[++lines] = $0 }
      END {
        for (i = 1; i <= lines; i++) {
          l = line[i]
          if (l ~ /^[ \t]*$/) {
            # A note under a setting, with nothing below it, belongs to that setting.
            if (mine != "" && last != "") attach(last)
            last = ""
          } else if (l ~ /^[ \t]*#/) {
            # A rule is the user'"'"'s when it frames their own text.
            if (own(l) || (l ~ /^# -+$/ && (own(line[i - 1]) || own(line[i + 1])))) mine = mine l "\n"
            if (l ~ /^# ?[A-Za-z_][A-Za-z0-9_]*=/ && key(l) in named) { last = key(l); attach(last) }
          } else {
            last = key(l)
            attach(last)
            if (!(last in setting)) order[++settings] = last
            setting[last] = setting[last] l "\n"
          }
        }
        if (mine != "" && last != "") attach(last)
        for (i = 1; i <= examples; i++) {
          l = example[i]
          if (l !~ /^(# ?)?[A-Za-z_][A-Za-z0-9_]*=/) { print l; continue }
          k = key(l)
          if (!(k in done)) printf "%s", note[k]
          if (!(k in setting)) print (l ~ /^#/ ? l : "# " l)
          else if (!(k in done)) printf "%s", setting[k]
          done[k] = 1
        }
        for (i = 1; i <= settings; i++) {
          k = order[i]
          if (k in done) continue
          if (!rest++) print "\n# Not in .env.example"
          printf "%s%s", note[k], setting[k]
        }
        if (mine != "") printf "\n%s", mine
      }' "$shipped" "${staging}/.env.example" .env >"$out" || return 0
    cmp -s "$out" .env && return 0
    # The same lines for every setting, in the same order where one is set twice.
    # The = is an argument of its own: the sort of Ubuntu 25.10 and 26.04 takes -t= for none.
    settings_of() { LC_ALL=C grep -E '^[A-Za-z_][A-Za-z0-9_]*=' "$1" | LC_ALL=C sort -s -t '=' -k1,1; }
    if [[ "$(settings_of .env)" != "$(settings_of "$out")" ]]; then
      warn "The comments in .env were left as they are; .env.example has the current ones"
      return 0
    fi
    mkdir -p "$backup"
    [[ -f "${backup}/.env" ]] || cp -p .env "${backup}/.env"
    cp -p .env .env.tmp-update
    cat "$out" >.env.tmp-update
    chmod 600 .env.tmp-update
    mv -f .env.tmp-update .env
    refreshed=1
  }
  refresh_env

  # Kept for reference: the comments explain each setting. Replaced last, so a run
  # stopped before this still finds what is new.
  cp "${staging}/.env.example" .env.example.tmp-update
  chmod 600 .env.example.tmp-update
  mv -f .env.example.tmp-update .env.example

  local -a backups=(.update/backup-*)
  if [[ -d "${backups[0]}" ]] && ((${#backups[@]} > keep_backups)); then
    rm -rf "${backups[@]:0:${#backups[@]}-keep_backups}"
  fi

  ((${#replaced[@]})) && success "Updated: ${replaced[*]}"
  ((${#replaced[@]} + ${#kept[@]})) || info "compose.yml and the scripts were already current"
  ((${#renamed[@]})) && success "Renamed in .env: ${renamed[*]}"
  ((${#added[@]})) && success "Added to .env: ${added[*]}. Review them: ${dir}/.env"
  ((refreshed)) && success "Refreshed the comments in .env; every setting is as it was (previous file: ${backup}/.env)"
  ((${#unsure[@]})) && info "Not set in .env, and not added because there was no .env.example to tell what is new: ${unsure[*]}. .env.example describes them."
  ((${#unused[@]})) && info "Not used by the new version; once you run it, you can remove them from .env: ${unused[*]}"
  local name
  for name in ${kept[@]+"${kept[@]}"}; do
    if [[ "$name" == compose.yml ]]; then
      warn "compose.yml has local edits, so it was kept and what is new in it does not apply yet. Move your changes to compose.override.yml, then run: TMA_FORCE=1 ./update.sh (your file is backed up; the new one is compose.yml.new)"
      [[ "$(pg_image compose.yml)" == "$(pg_image compose.yml.new)" ]] ||
        warn "Until then the database stays on $(pg_image compose.yml); the new file runs $(pg_image compose.yml.new)."
    else
      warn "${name} has local edits, so it was kept. The new version is ${name}.new; replace yours with TMA_FORCE=1 ./update.sh (it is backed up)."
    fi
  done

  if ! ((start)); then
    # A new PostgreSQL major needs update.sh to move the data; `up` alone leaves it stopped.
    if [[ -f "${backup}/compose.yml" && "$(pg_image compose.yml)" != "$(pg_image "${backup}/compose.yml")" ]]; then
      warn "compose.yml now runs $(pg_image compose.yml). If the database is on an older major version, PostgreSQL does not start on it until update.sh moves the data."
      success "Files updated. Apply them with: cd ${dir} && ./update.sh"
    else
      success "Files updated. Apply them with: cd ${dir} && docker compose pull && docker compose up -d"
    fi
    return
  fi

  # Keep the running image under a name of its own before the pull moves the
  # tag away from it, so a rollback does not need the registry.
  local old_image="" rollback_tag=""
  local app_id
  app_id="$(docker compose ps -aq app 2>/dev/null || true)"
  [[ -n "$app_id" ]] && old_image="$(docker inspect -f '{{.Image}}' "$app_id" 2>/dev/null || true)"
  if [[ -n "$old_image" ]] && docker tag "$old_image" "tma-cloud/tma:pre-update-${stamp}" 2>/dev/null; then
    rollback_tag="tma-cloud/tma:pre-update-${stamp}"
  fi

  # What the app and worker tags point to before the pull, so a failed
  # PostgreSQL move can put back only what this pull replaced.
  local -a pulled_refs=()
  if [[ "${TMA_NO_PULL:-0}" != "1" ]]; then
    local id ref
    for id in $(docker compose ps -aq app worker 2>/dev/null); do
      ref="$(docker inspect -f '{{.Config.Image}}' "$id" 2>/dev/null)" || continue
      pulled_refs+=("${ref} $(docker image inspect -f '{{.Id}}' "$ref" 2>/dev/null || true)")
    done
    info "Pulling images"
    if ! docker compose pull --quiet </dev/null; then
      [[ -n "$rollback_tag" ]] && docker rmi "$rollback_tag" >/dev/null 2>&1
      die "Could not pull the images. The running containers were not changed."
    fi
  fi

  upgrade_postgres

  info "Restarting changed containers"
  if ! docker compose up -d --wait --wait-timeout 300 --remove-orphans </dev/null; then
    echo -e "${RED}[ERROR]${NC} The containers did not come back healthy. Check: docker compose logs app" >&2
    [[ -d "$backup" ]] && echo "Previous files: ${dir}/${backup}" >&2
    [[ -n "${dump:-}" ]] && echo "Database backup: ${dir}/${dump}" >&2
    [[ -n "$rollback_tag" ]] && echo "Previous image: ${rollback_tag}" >&2
    exit 1
  fi

  local new_image version
  app_id="$(docker compose ps -q app)"
  new_image="$(docker inspect -f '{{.Image}}' "$app_id")"
  version="$(docker inspect -f '{{index .Config.Labels "org.opencontainers.image.version"}}' "$app_id" 2>/dev/null || true)"
  if [[ -n "$old_image" && "$old_image" == "$new_image" ]]; then
    success "TMA Cloud is running; the image was already current${version:+ (${version})}"
    [[ -n "$rollback_tag" ]] && docker rmi "$rollback_tag" >/dev/null 2>&1
  else
    success "TMA Cloud is running the new image${version:+ (${version})}"
    if [[ -n "$rollback_tag" ]]; then
      # One rollback image is enough: drop those from earlier updates.
      docker images --format '{{.Repository}}:{{.Tag}}' 'tma-cloud/tma' |
        grep ':pre-update-' | grep -vxF "$rollback_tag" | xargs -r docker rmi >/dev/null 2>&1 || true
      info "Previous image kept as ${rollback_tag}"
    fi
  fi
  return 0
}

main "$@"
