#!/usr/bin/env bash
# ============================================================
#  TMA Cloud – rotate keys and passwords on a Docker install
# ============================================================
#  Usage, in the install directory (next to compose.yml and .env):
#    ./rotate.sh key      Add a new master key and rewrap stored file keys
#    ./rotate.sh db       Set a new random database password
#    ./rotate.sh redis    Set a new random Redis password
#    ./rotate.sh all      All three, with one restart
#    ./rotate.sh status   Key versions and how many file keys each wraps
#
#  Without a local copy:
#    curl -fsSL https://raw.githubusercontent.com/TMA-Cloud/TMA/main/rotate.sh | bash -s -- key
#
#  The containers restart once, so expect a few seconds of downtime. Older
#  master keys stay in secrets/file_encryption_key: data in older database
#  backups still needs them.
#
#  Environment (optional):
#    TMA_DIR   Install directory (default: the current directory)
# ============================================================

set -euo pipefail

# Everything lives in main(), called on the last line: if the download is cut
# off, bash never reaches the call and nothing half-runs.
main() {
  RED='\033[0;31m'; GREEN='\033[0;32m'
  CYAN='\033[0;36m'; BOLD='\033[1m'; NC='\033[0m'

  # What the output is piped into (| tee, an SSH session without a terminal) can end before a
  # rotation that must finish. Messages then go to the terminal, or without one to rotate.log.
  local interrupted=0
  say() {
    # Ctrl+C ends a tee as well, if a moment later: do not count on it.
    ((interrupted)) && [[ -p /dev/fd/1 ]] && { echo -e "$1" >/dev/tty; } 2>/dev/null && return 0
    { echo -e "$1"; } 2>/dev/null || { echo -e "$1" >/dev/tty; } 2>/dev/null || echo -e "$1" >>rotate.log
  }
  # Says every line it reads.
  relay() {
    local line
    while IFS= read -r line; do say "${line//\\/\\\\}"; done
  }
  info()    { say "${CYAN}[INFO]${NC}  $*"; }
  success() { say "${GREEN}[OK]${NC}    $*"; }
  die()     { say "${RED}[ERROR]${NC} $*" >&2; exit 1; }

  local command="${1:-}"
  local dir="${TMA_DIR:-$PWD}"
  local key_file=secrets/file_encryption_key
  local backup=.rotate-backup
  local backup_guide="https://tma-cloud.github.io/Wiki/docs/guides/operations/backups"
  # The app container runs as this user (see the Dockerfile).
  local app_uid=1001

  case "$command" in
    key | db | redis | all | status) ;;
    *) die "Usage: rotate.sh <key|db|redis|all|status>" ;;
  esac

  umask 077
  cd "$dir"
  [[ -f compose.yml || -f docker-compose.yml ]] || die "No compose.yml in ${dir}. Run this in the install directory or set TMA_DIR."
  [[ -f .env ]] || die "No .env in ${dir}"
  command -v docker >/dev/null 2>&1 || die "Docker is required"

  # stdin stays closed unless a command needs it, so a piped script is never read as input.
  app_cli() { docker compose exec -T app tma-server rotate "$@"; }

  # A key rotation works with the app stopped, as it is when it refuses a passphrase key.
  if [[ "$command" != "key" ]]; then
    # Not a pipe: grep stops at its match, and the listing it cuts short would count as a failure.
    grep -qx app < <(docker compose ps --status running --services 2>/dev/null) ||
      die "The app container is not running. Start it with: docker compose up -d"
  fi

  if [[ "$command" == "status" ]]; then
    app_cli status </dev/null
    return
  fi

  random_hex() {
    if command -v openssl >/dev/null 2>&1; then
      openssl rand -hex "$1"
    else
      head -c "$1" /dev/urandom | od -An -tx1 | tr -d ' \n'
    fi
  }

  random_key() {
    if command -v openssl >/dev/null 2>&1; then
      openssl rand -base64 32
    else
      head -c 32 /dev/urandom | base64 | tr -d '\n'
    fi
  }

  set_env() {
    local key="$1" value="$2" file="$3"
    if grep -q "^${key}=" "$file"; then
      # awk takes the value from the environment, so & | \ in a URL stay literal.
      K="$key" V="$value" awk 'index($0, ENVIRON["K"] "=") == 1 { $0 = ENVIRON["K"] "=" ENVIRON["V"] } { print }' \
        "$file" >"${file}.tmp" && mv -f "${file}.tmp" "$file"
    else
      printf '%s=%s\n' "$key" "$value" >>"$file"
    fi
  }

  # Swap the password in KEY=scheme://user:password@host/... and keep the rest.
  set_url_password() {
    local key="$1" password="$2" file="$3" url rest authority user=""
    url="$(grep "^${key}=" "$file" | tail -n1 | cut -d= -f2-)"
    url="${url%$'\r'}"
    [[ "$url" == *://* ]] || die "${key} in .env is not a URL"
    rest="${url#*://}"
    authority="${rest%%[/?]*}"
    if [[ "$authority" == *@* ]]; then
      user="${authority%@*}"
      user="${user%%:*}"
      # The last @ ends the password, which may hold others.
      rest="${authority##*@}${rest#"$authority"}"
    fi
    set_env "$key" "${url%%://*}://${user}:${password}@${rest}" "$file"
  }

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
EOF

  # Runs a command to its end in a process group of its own, which Ctrl+C in the terminal does
  # not reach. That would end the docker command alone, halfway or while the container goes on.
  shielded() {
    local pid code
    set -m
    # Writing from there would stop it in a terminal that is set to tostop.
    (trap '' TTOU; "$@" 2>&1 | relay) &
    pid=$!
    set +m
    # A signal ends a wait early.
    while :; do
      code=0
      wait "$pid" || code=$?
      kill -0 "$pid" 2>/dev/null || break
    done
    ((code > 128)) && { code=0; wait "$pid" 2>/dev/null || code=$?; }
    return "$code"
  }
  put_in_place() {
    [[ ! -f "${key_file}.new" ]] || mv -f "${key_file}.new" "$key_file" || return 1
    mv -f "$new_env" .env && chmod 600 .env
  }
  change_password() { printf '%s' "$1" | app_cli db-password --stdin; }

  # Whether the DATABASE_URL in file $1 opens the database.
  db_opens() {
    # shellcheck disable=SC2016 # expanded by the container's shell
    grep '^DATABASE_URL=' "$1" | tail -n1 | cut -d= -f2- | tr -d '\r' |
      docker compose exec -T postgres sh -c 'IFS= read -r DATABASE_URL; '"$pg_env"'exec psql "$PGURL" "$@"' sh \
        -tAc 'SELECT 1' >/dev/null 2>&1
  }

  # Compose bind-mounts the key file with its host owner and mode, as setup.sh sets them.
  secure_key_file() {
    if [[ "$(id -u)" -eq 0 ]]; then
      chown "${app_uid}:${app_uid}" "$1"
      chmod 400 "$1"
    else
      chmod 444 "$1"
    fi
  }

  # One rotation at a time, and never during an update: both rewrite .env.
  [[ -e .update.lock ]] && die "An update is running (.update.lock). Try again when it finishes."
  mkdir .rotate.lock 2>/dev/null ||
    die "Another rotation is running. If none is, remove ${dir}/.rotate.lock"
  trap 'rm -rf .rotate.lock' EXIT

  # A failed run leaves its backup for recovery; never overwrite it.
  [[ -e "$backup" ]] &&
    die "A previous rotation did not finish. Its files are in ${dir}/${backup}; remove that folder once things work."
  mkdir "$backup"
  # The backup is kept only when a run fails after it changed something.
  # Literal paths: the trap runs after main() returns, when its locals are gone.
  ROTATE_CHANGED=0
  trap 'trap "" INT TERM HUP; rm -rf .rotate.lock .env.rotate secrets/file_encryption_key.new; ((ROTATE_CHANGED)) || rm -rf .rotate-backup' EXIT
  cp -p .env "${backup}/env"
  [[ -f "$key_file" ]] && cp -p "$key_file" "${backup}/file_encryption_key"

  echo -e "\n${BOLD}TMA Cloud rotation: ${command}${NC}\n"

  local do_key=0 do_db=0 do_redis=0
  [[ "$command" == "key" || "$command" == "all" ]] && do_key=1
  [[ "$command" == "db" || "$command" == "all" ]] && do_db=1
  [[ "$command" == "redis" || "$command" == "all" ]] && do_redis=1

  local new_env=.env.rotate
  cp -p .env "$new_env"

  local new_version=""
  if ((do_key)); then
    [[ -s "$key_file" ]] || die "${key_file} is missing or empty"
    # Entries as "version:key", one per line; a plain key from setup.sh is version 1.
    local entries
    entries="$(grep -v '^[[:space:]]*#' "$key_file" | tr ',' '\n' | tr -d ' \t\r' | grep -v '^$' || true)"
    if [[ "$(printf '%s\n' "$entries" | wc -l)" -eq 1 && ! "$entries" =~ ^[0-9]+: ]]; then
      entries="1:${entries}"
    fi
    grep -qv '^[0-9][0-9]*:.' <<< "$entries" && die "${key_file} has a line that is not \"version:key\""
    local newest recorded
    newest="$(printf '%s\n' "$entries" | cut -d: -f1 | sort -n | tail -1)"
    # A version the app already recorded a check value for, from an earlier
    # attempt, would never match a new key, so the next number must pass it.
    docker compose up -d --wait --wait-timeout 180 postgres redis </dev/null || die "PostgreSQL or Redis did not start"
    # shellcheck disable=SC2016 # expanded by the container's shell, from its DATABASE_URL
    recorded="$(docker compose exec -T postgres sh -c "$pg_env"'exec psql "$PGURL" "$@"' sh \
      -tAc 'SELECT COALESCE(MAX(version), 0) FROM kek_checks' </dev/null 2>/dev/null || true)"
    [[ "$recorded" =~ ^[0-9]+$ ]] || recorded=0
    ((recorded > newest)) && newest=$recorded
    new_version=$((newest + 1))
    {
      echo '# TMA Cloud file encryption keys, one "version:key" per line.'
      echo '# The highest version encrypts new data. Older lines decrypt data not yet'
      echo '# rewrapped and data in older backups, so keep them with those backups.'
      printf '%s\n' "$entries" | sort -t: -k1,1n
      printf '%s:%s\n' "$new_version" "$(random_key)"
    } >"${key_file}.new"
    secure_key_file "${key_file}.new"
    info "Prepared master key version ${new_version}"
  fi

  if ((do_redis)); then
    set_url_password REDIS_URL "$(random_hex 32)" "$new_env"
    info "Prepared a new Redis password"
  fi

  # From the first change until the containers run with it, nothing may stop this: not Ctrl+C,
  # the end of what the output is piped into, or of an SSH session.
  trap 'interrupted=1; say "Finishing the rotation first; it cannot stop halfway." >&2' INT TERM
  trap 'interrupted=1; exec </dev/null >>rotate.log 2>&1' HUP
  trap '' PIPE
  restart() { shielded docker compose up -d --wait --wait-timeout 180 "$@" </dev/null; }

  # Should .env not be replaced.
  cp -p "$new_env" "${backup}/env.new"
  if ((do_db)); then
    local db_password
    db_password="$(random_hex 32)"
    set_url_password DATABASE_URL "$db_password" "$new_env"
    cp -p "$new_env" "${backup}/env.new"
    # The running app changes its own role's password; .env follows right after.
    ROTATE_CHANGED=1
    local changed=1
    shielded change_password "$db_password" || changed=0
    if ((!changed)) && ! db_opens "$new_env"; then
      if db_opens .env; then
        ROTATE_CHANGED=0
        die "The database password was not changed. Nothing else was changed."
      fi
      die "The database did not say whether it has the new password. If the app cannot sign in to it, use ${dir}/${backup}/env.new as .env and run: docker compose up -d. Then remove ${dir}/${backup}."
    fi
  fi

  ROTATE_CHANGED=1
  shielded put_in_place ||
    die "Could not replace .env. Use ${dir}/${backup}/env.new as .env and run: docker compose up -d. The files from before are in ${dir}/${backup}"
  ((do_db)) && success "Database password changed"

  info "Restarting containers"
  if ((do_db || do_redis)); then
    # New .env values recreate every service that uses them.
    local keep=""
    ((do_key)) && keep=" Keep ${key_file} as it is: it holds every key version, including ${new_version}."
    restart ||
      die "Containers did not come back healthy. Check: docker compose logs app. The previous .env is in ${dir}/${backup}.${keep}"
  fi
  if ((do_key && !do_db && !do_redis)); then
    # A single-file mount keeps the old file until the container is recreated.
    # On failure the new key file stays: it still holds every older key, and the
    # worker may already have wrapped file keys under the new version.
    restart --no-deps --force-recreate app worker ||
      die "The app did not become healthy. ${key_file} keeps key version ${new_version}; do not remove it. Check: docker compose logs app. The previous key file is in ${dir}/${backup}"
  fi
  trap - INT TERM HUP
  success "Containers are running"
  # The new values are in use, so the backup of the old ones goes (read by the EXIT trap).
  # shellcheck disable=SC2034
  ROTATE_CHANGED=0

  if ((do_key)); then
    info "Rewrapping stored file keys under version ${new_version}"
    app_cli rewrap </dev/null 2>&1 | relay ||
      die "Some file keys were not rewrapped. They still open with their old key, and the worker retries on its next start. Check: ./rotate.sh status"
    success "Master key rotated to version ${new_version}"
  fi
  ((do_redis)) && success "Redis password rotated"

  say ""
  if ((do_key)); then
    say "Back up the key file again now; it holds the new key:"
    say "  ${dir}/${key_file}"
    say "  ${backup_guide}"
  fi
}

main "$@"
