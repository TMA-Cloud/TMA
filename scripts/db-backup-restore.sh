#!/usr/bin/env bash
# ============================================================
#  TMA Cloud – PostgreSQL Full Backup & Restore
# ============================================================
#  Usage, in a Docker install directory (setup.sh puts it there) or from a
#  repository checkout as scripts/db-backup-restore.sh:
#    ./db-backup-restore.sh backup                  Full DB backup
#    ./db-backup-restore.sh restore <file>          Restore from backup
#    ./db-backup-restore.sh verify  <file>          Verify backup integrity
#    ./db-backup-restore.sh list                    List available backups
#
#  Without a local copy, in the install directory:
#    curl -fsSL https://raw.githubusercontent.com/TMA-Cloud/TMA/main/scripts/db-backup-restore.sh | bash -s -- backup
#
#  Environment:
#    Reads DATABASE_URL and REDIS_URL from .env in the install directory or project root.
#    Variables already set in the environment win, as with dotenv.
#    TMA_DIR sets that directory explicitly.
#
#  Backup retention:
#    Set BACKUP_RETAIN_COUNT (default 10) to auto-prune old backups.
# ============================================================

set -euo pipefail
# Dumps hold every user's data; keep them private to the owner.
umask 077

# Everything lives in main(), called on the last line: if the download is cut
# off, bash never reaches the call and nothing half-runs.
main() {
  # ── Colours & helpers ────────────────────────────────────────
  RED='\033[0;31m'; GREEN='\033[0;32m'; YELLOW='\033[1;33m'
  CYAN='\033[0;36m'; BOLD='\033[1m'; NC='\033[0m'

  info()    { echo -e "${CYAN}[INFO]${NC}  $*"; }
  success() { echo -e "${GREEN}[OK]${NC}    $*"; }
  warn()    { echo -e "${YELLOW}[WARN]${NC}  $*"; }
  die()     { echo -e "${RED}[ERROR]${NC} $*" >&2; exit 1; }
  header()  { echo -e "\n${BOLD}── $* ──${NC}"; }

  # ── Paths ────────────────────────────────────────────────────
  # Piped into bash there is no script file, so the current directory stands in.
  SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]:-.}")" && pwd)"
  # An install directory holds the script next to compose.yml; a checkout keeps it in scripts/.
  if [[ -n "${TMA_DIR:-}" ]]; then
    PROJECT_ROOT="$(cd "${TMA_DIR}" && pwd)"
  elif [[ -f "${SCRIPT_DIR}/compose.yml" || -f "${SCRIPT_DIR}/.env" ]]; then
    PROJECT_ROOT="${SCRIPT_DIR}"
  else
    PROJECT_ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"
  fi
  BACKUP_DIR="${PROJECT_ROOT}/backups"
  LOCK_FILE="${BACKUP_DIR}/.db-operation.lock"
  TIMESTAMP="$(date -u +%Y%m%dT%H%M%SZ)"

  # ── Read settings from .env ──────────────────────────────────
  # .env is dotenv, not shell: reading single keys means a value with $, quotes
  # or spaces is never run as code.
  env_file_value() {
    local key="$1" line value
    line="$(grep -E "^${key}=" "${PROJECT_ROOT}/.env" 2>/dev/null | tail -n1 || true)"
    value="${line#*=}"
    value="${value%$'\r'}"
    if [[ "${value}" =~ ^\"(.*)\"$ || "${value}" =~ ^\'(.*)\'$ ]]; then
      value="${BASH_REMATCH[1]}"
    fi
    printf '%s' "${value}"
  }

  if [[ -f "${PROJECT_ROOT}/.env" ]]; then
    for key in DATABASE_URL REDIS_URL DB_CONTAINER BACKUP_RETAIN_COUNT; do
      if [[ -z "${!key:-}" ]] && grep -qE "^${key}=" "${PROJECT_ROOT}/.env"; then
        printf -v "${key}" '%s' "$(env_file_value "${key}")"
      fi
    done
    info "Read database settings from ${PROJECT_ROOT}/.env"
  fi

  # ── Database config ──────────────────────────────────────────
  # %XX becomes its byte; a literal backslash stays one (printf %b would read \n as a newline).
  url_decode() {
    local s="${1//\\/\\\\}"
    printf '%b' "${s//%/\\x}"
  }

  # Split scheme://user:password@host:port/path?query into URL_* variables.
  parse_url() {
    local rest="${1#*://}" auth="" hostport
    URL_QUERY=""; URL_PATH=""; URL_USER=""; URL_PASSWORD=""; URL_HOST=""; URL_PORT=""
    if [[ "${rest}" == *\?* ]]; then URL_QUERY="${rest#*\?}"; rest="${rest%%\?*}"; fi
    if [[ "${rest}" == */* ]]; then URL_PATH="$(url_decode "${rest#*/}")"; rest="${rest%%/*}"; fi
    if [[ "${rest}" == *@* ]]; then auth="${rest%@*}"; rest="${rest##*@}"; fi
    URL_USER="$(url_decode "${auth%%:*}")"
    [[ "${auth}" == *:* ]] && URL_PASSWORD="$(url_decode "${auth#*:}")"
    hostport="${rest}"
    if [[ "${hostport}" =~ ^\[(.*)\](:([0-9]+))?$ || "${hostport}" =~ ^([^:]*)(:([0-9]+))?$ ]]; then
      URL_HOST="${BASH_REMATCH[1]}"; URL_PORT="${BASH_REMATCH[3]}"
    fi
  }

  [[ -n "${DATABASE_URL:-}" ]] || die "DATABASE_URL is not set in the environment or ${PROJECT_ROOT}/.env"
  [[ "${DATABASE_URL}" =~ ^postgres(ql)?:// ]] || die "DATABASE_URL must start with postgresql://"
  parse_url "${DATABASE_URL}"
  DB_HOST="${URL_HOST:-localhost}"
  DB_PORT="${URL_PORT:-5432}"
  DB_USER="${URL_USER:-postgres}"
  DB_PASSWORD="${URL_PASSWORD}"
  DB_NAME="${URL_PATH}"
  [[ -n "${DB_NAME}" ]] || die "DATABASE_URL must name a database"
  # The name goes into SQL and into backup file names, so only plain names are accepted.
  [[ "${DB_NAME}" =~ ^[A-Za-z0-9_][A-Za-z0-9_-]{0,62}$ ]] ||
    die "The database name '${DB_NAME}' must be letters, digits, _ or - (at most 63)"

  # Host mode: the URL's libpq parameters (sslmode, sslrootcert, ...) reach every
  # client tool as their PG* environment variables.
  pg_param_env() {
    case "$1" in
      sslmode) echo PGSSLMODE ;;
      sslrootcert) echo PGSSLROOTCERT ;;
      sslcert) echo PGSSLCERT ;;
      sslkey) echo PGSSLKEY ;;
      sslcrl) echo PGSSLCRL ;;
      sslnegotiation) echo PGSSLNEGOTIATION ;;
      connect_timeout) echo PGCONNECT_TIMEOUT ;;
      application_name) echo PGAPPNAME ;;
      options) echo PGOPTIONS ;;
      target_session_attrs) echo PGTARGETSESSIONATTRS ;;
    esac
  }
  PG_PARAMS=()
  if [[ -n "${URL_QUERY}" ]]; then
    IFS='&' read -ra pairs <<<"${URL_QUERY}"
    for pair in "${pairs[@]}"; do
      env_name="$(pg_param_env "${pair%%=*}")"
      [[ -n "${env_name}" ]] && PG_PARAMS+=("${env_name}=$(url_decode "${pair#*=}")")
    done
  fi

  BACKUP_RETAIN_COUNT="${BACKUP_RETAIN_COUNT:-10}"
  # Pruning runs after the new dump is written, so 0 would delete that one too.
  [[ "${BACKUP_RETAIN_COUNT}" =~ ^[1-9][0-9]*$ ]] || die "BACKUP_RETAIN_COUNT must be a whole number of at least 1"

  # ── Detect Docker vs host mode ───────────────────────────────
  # Container lookup, never by guessing: a restore drops the database, so it must
  # not land on another install's or project's PostgreSQL.
  #   1. DB_CONTAINER (explicit override)
  #   2. The postgres service of the compose project in PROJECT_ROOT
  # Otherwise host mode: DB_HOST:DB_PORT with the PostgreSQL client tools here.
  USE_DOCKER=false
  CONTAINER_NAME="${DB_CONTAINER:-}"
  COMPOSE_PROJECT=false

  running_container() {
    grep -qx "$1" < <(docker ps --format '{{.Names}}' 2>/dev/null)
  }

  # Docker Compose for the project in PROJECT_ROOT, without changing this shell's directory.
  compose() {
    (cd "${PROJECT_ROOT}" && docker compose "$@")
  }

  if [[ -n "${CONTAINER_NAME}" ]]; then
    running_container "${CONTAINER_NAME}" ||
      die "DB_CONTAINER='${CONTAINER_NAME}' is set but no running container with that name was found."
    USE_DOCKER=true
  elif command -v docker >/dev/null 2>&1; then
    compose_id="$(compose ps -q postgres 2>/dev/null || true)"
    if [[ -n "${compose_id}" ]]; then
      CONTAINER_NAME="$(docker inspect -f '{{.Name}}' "${compose_id}" | sed 's#^/##')"
      USE_DOCKER=true
      COMPOSE_PROJECT=true
    fi
  fi

  # The password goes through the environment, never a command line, so it does
  # not show up in ps. Local connections inside the container need none.
  export PGPASSWORD="${DB_PASSWORD}"
  # Host mode: every client tool, psql included, connects to DB_HOST:DB_PORT.
  if ! ${USE_DOCKER}; then
    export PGHOST="${DB_HOST}" PGPORT="${DB_PORT}"
    ((${#PG_PARAMS[@]})) && export "${PG_PARAMS[@]}"
  fi

  # Run a PostgreSQL client tool in the container, or on this machine.
  pg_exec() {
    if ${USE_DOCKER}; then
      docker exec -e PGPASSWORD "${CONTAINER_NAME}" "$@"
    else
      "$@"
    fi
  }

  # Read the dump $1 with pg_restore, in the container or on this machine.
  read_dump() {
    local file="$1"
    shift
    if ${USE_DOCKER}; then
      # Read to its end: "docker exec" can fail when the command leaves some of its input.
      docker exec -i "${CONTAINER_NAME}" sh -c 'pg_restore "$@" && cat >/dev/null' sh "$@" <"${file}" 2>/dev/null
    else
      pg_restore "$@" "${file}" 2>/dev/null
    fi
  }

  # Entries in a dump's table of contents; 0 when pg_restore cannot read it,
  # so a corrupt file reaches the caller's message instead of exiting via set -e.
  toc_entries() {
    local listing
    # The table of contents is at the start: only reading on finds a dump that was cut off.
    if listing="$(read_dump "$1" --list)" && read_dump "$1" --file=/dev/null; then
      printf '%s\n' "${listing}" | grep -c . || true
    else
      echo 0
    fi
  }

  # ── Pre-flight checks ───────────────────────────────────────
  preflight() {
    if ! ${USE_DOCKER}; then
      command -v pg_dump    >/dev/null 2>&1 || die "pg_dump not found. Install the PostgreSQL client tools, or set DB_CONTAINER to the PostgreSQL container name."
      command -v pg_restore >/dev/null 2>&1 || die "pg_restore not found. Install the PostgreSQL client tools, or set DB_CONTAINER to the PostgreSQL container name."
      command -v psql       >/dev/null 2>&1 || die "psql not found. Install the PostgreSQL client tools, or set DB_CONTAINER to the PostgreSQL container name."
    fi

    # Verify DB connectivity
    pg_exec psql -U "${DB_USER}" -d "${DB_NAME}" -c "SELECT 1;" >/dev/null 2>&1 \
      || die "Cannot connect to database '${DB_NAME}'. Is PostgreSQL running?"

    if ${USE_DOCKER}; then
      info "Connected to '${DB_NAME}' via Docker container '${CONTAINER_NAME}'"
    else
      info "Connected to '${DB_NAME}' on ${DB_HOST}:${DB_PORT} (host mode)"
    fi
  }

  # ── Locking (prevent concurrent backup / restore) ───────────
  acquire_lock() {
    mkdir -p "${BACKUP_DIR}"
    chmod 700 "${BACKUP_DIR}"
    if [[ -f "${LOCK_FILE}" ]]; then
      local pid
      pid=$(<"${LOCK_FILE}")
      if kill -0 "${pid}" 2>/dev/null; then
        die "Another backup/restore operation is running (PID ${pid}). If stale, remove ${LOCK_FILE}"
      else
        warn "Removing stale lock file (PID ${pid} is gone)"
        rm -f "${LOCK_FILE}"
      fi
    fi
    # noclobber makes taking the lock atomic: two runs cannot both create it.
    ( set -o noclobber; echo $$ > "${LOCK_FILE}" ) 2>/dev/null ||
      die "Another backup/restore operation just started. If stale, remove ${LOCK_FILE}"
    LOCK_HELD=true
  }

  # Only the run that took the lock removes it.
  LOCK_HELD=false
  release_lock() {
    if ${LOCK_HELD}; then rm -f "${LOCK_FILE}"; fi
  }

  # Set while a dump is being written, by a restore that stopped services, and
  # while a restore's scratch database exists.
  PARTIAL_FILE=""
  STOPPED_SERVICES=""
  SCRATCH_DB=""
  # Which data DB_NAME holds while a restore runs: "unchanged", "swapping" or
  # "restored". OLD_DB is the name the previous data has after the swap, until it is dropped.
  RESTORE_STATE=""
  OLD_DB=""
  CACHE_CLEARED=false

  # Ctrl+C also ends what the output is piped into (| tee), and writing to it then would end
  # the script halfway. What is said from here on goes to the terminal, or without one to $1.
  outlive_pipe() {
    trap '' PIPE
    [[ -p /dev/fd/1 || -p /dev/fd/2 ]] || return 0
    # It may end a moment later than the command that ran.
    sleep 1
    local to=/dev/tty
    { : >/dev/tty; } 2>/dev/null || to="$1"
    { echo; } 2>/dev/null || exec >>"$to"
    echo >&2 || exec 2>>"$to"
  }

  exec 3>&1 4>&2
  # Cleanup on exit / error
  cleanup() {
    # It runs to its end: past a failing command (writing to a terminal that is gone is
    # one) and a second Ctrl+C.
    set +e
    trap '' INT TERM HUP
    # Stopped inside a command whose output is thrown away, this would be thrown away too.
    exec 1>&3 2>&4
    if [[ -n "${SCRATCH_DB}${RESTORE_STATE}${STOPPED_SERVICES}" ]]; then
      outlive_pipe "${BACKUP_DIR}/restore-${TIMESTAMP}.log"
    fi
    [[ -n "${PARTIAL_FILE}" ]] && rm -f "${PARTIAL_FILE}"
    if [[ -n "${SCRATCH_DB}" ]]; then
      insist drop_scratch ||
        warn "Drop the database '${SCRATCH_DB}' by hand if it is still there; it is unused."
    fi
    [[ -z "${RESTORE_STATE}" ]] || report_unfinished_restore
    # The swap is one transaction, so a whole database is in place, the old or the restored one.
    if [[ -n "${STOPPED_SERVICES}" ]]; then
      # An interrupted stop goes on in Docker: started before it is over, they would stop after all.
      # shellcheck disable=SC2086
      insist compose stop ${STOPPED_SERVICES} || true
      # shellcheck disable=SC2086
      if insist compose start ${STOPPED_SERVICES}; then
        info "Started ${STOPPED_SERVICES}again"
      else
        warn "${STOPPED_SERVICES}did not start again. Start them with: docker compose start ${STOPPED_SERVICES}"
      fi
    fi
    release_lock
  }
  trap cleanup EXIT
  # Interrupted by Ctrl+C, "docker exec" ends with 0, as if its command had finished.
  trap 'exit 130' INT

  # Another Ctrl+C stops the docker command that runs, though not the cleanup: try again.
  insist() {
    local _
    for _ in 1 2 3 4 5; do
      if "$@" >/dev/null 2>&1; then return 0; fi
    done
    return 1
  }

  # How many databases are named $1; nothing when PostgreSQL does not answer.
  databases_named() {
    pg_exec psql -U "${DB_USER}" -d postgres -tAc "SELECT count(*) FROM pg_database WHERE datname = '$1';" 2>/dev/null || true
  }

  # The count tells, not the exit code (see the trap on INT).
  drop_scratch() {
    pg_exec psql -U "${DB_USER}" -d postgres -c "DROP DATABASE IF EXISTS \"${SCRATCH_DB}\" WITH (FORCE);" &&
      [[ "$(databases_named "${SCRATCH_DB}")" == 0 ]]
  }

  # Whether the swap was made, once PostgreSQL says so.
  swap_known() {
    case "$(databases_named "${OLD_DB}")" in
      0) RESTORE_STATE=unchanged ;;
      1) RESTORE_STATE=restored ;;
      *) return 1 ;;
    esac
  }

  # For a restore that failed or was stopped: says which data DB_NAME holds.
  report_unfinished_restore() {
    if [[ "${RESTORE_STATE}" == swapping ]]; then
      # The swap may have worked although its answer never came. Dropping the scratch
      # database above waited for one still running.
      insist swap_known || true
    fi
    case "${RESTORE_STATE}" in
      unchanged)
        warn "The restore did not finish. '${DB_NAME}' was not changed." ;;
      restored)
        warn "The restore did not finish its last steps, but '${DB_NAME}' holds the restored data."
        if [[ -n "${OLD_DB}" ]]; then
          warn "The previous data is in database '${OLD_DB}' if that is still there; drop it once the restored data looks right."
        fi
        ${CACHE_CLEARED} || clear_cache ;;
      *)
        warn "PostgreSQL does not answer, so it is not known whether the restored data is in place."
        warn "Look for a database '${OLD_DB}': if there is one, it holds the previous data and '${DB_NAME}' the restored data. If not, '${DB_NAME}' was not changed."
        clear_cache ;;
    esac
  }

  # ── SHA-256 checksum helper ──────────────────────────────────
  compute_sha256() {
    local file="$1"
    # Hashing stdin keeps the file name out of the output: GNU sha256sum prefixes
    # the hash with a backslash when the name holds a backslash or newline.
    if command -v sha256sum >/dev/null 2>&1; then
      sha256sum < "${file}" | awk '{print $1}'
    elif command -v shasum >/dev/null 2>&1; then
      shasum -a 256 < "${file}" | awk '{print $1}'
    else
      warn "No sha256sum/shasum found. Skipping checksum."
      echo "n/a"
    fi
  }

  # ============================================================
  #  BACKUP
  # ============================================================
  do_backup() {
    header "Full Database Backup"
    warn "This backs up the PostgreSQL database only."
    warn "Uploaded files/folders are NOT included. Back them up separately."
    echo ""

    preflight
    acquire_lock
    mkdir -p "${BACKUP_DIR}"

    local dump_file="${BACKUP_DIR}/${DB_NAME}_${TIMESTAMP}.dump"
    local meta_file="${dump_file}.meta"
    # Written under another name and renamed once checked, so a failed dump never
    # looks like a backup or counts toward the retained ones.
    local part_file="${dump_file}.part"
    PARTIAL_FILE="${part_file}"

    info "Database   : ${DB_NAME}"
    info "User       : ${DB_USER}"
    info "Container  : $(${USE_DOCKER} && echo "${CONTAINER_NAME}" || echo 'n/a (host)')"
    info "Output     : ${dump_file}"
    echo ""

    # ── Capture pre-backup stats (row counts per table) ──
    info "Collecting table statistics …"
    local table_stats
    table_stats=$(pg_exec psql -U "${DB_USER}" -d "${DB_NAME}" -t -A -c "
      SELECT schemaname || '.' || relname || '=' || n_live_tup
      FROM   pg_stat_user_tables
      ORDER  BY schemaname, relname;
    " 2>/dev/null || echo "")

    # ── pg_dump: custom format ──
    #   --format=custom    : compressed binary, supports parallel restore & selective restore
    #   --compress=6       : gzip, which every pg_restore can read
    #   --lock-wait-timeout: don't hang if a table is locked
    #   --no-owner/privs   : portable across environments
    #   --serializable-deferrable : consistent snapshot WITHOUT blocking concurrent writes
    info "Running pg_dump (custom format, serializable snapshot) …"

    local dump_start
    dump_start=$(date +%s)
    local compress_flag="--compress=6"

    if ${USE_DOCKER}; then
      docker exec -e PGPASSWORD "${CONTAINER_NAME}" \
        pg_dump \
          -U "${DB_USER}" \
          -d "${DB_NAME}" \
          --format=custom \
          ${compress_flag} \
          --lock-wait-timeout=15000 \
          --no-owner \
          --no-privileges \
          --serializable-deferrable \
        > "${part_file}"
    else
      pg_dump \
        -h "${DB_HOST}" \
        -p "${DB_PORT}" \
        -U "${DB_USER}" \
        -d "${DB_NAME}" \
        --format=custom \
        ${compress_flag} \
        --lock-wait-timeout=15000 \
        --no-owner \
        --no-privileges \
        --serializable-deferrable \
        -f "${part_file}"
    fi

    local dump_end elapsed
    dump_end=$(date +%s)
    elapsed=$((dump_end - dump_start))

    [[ -s "${part_file}" ]] || die "Backup file is empty – pg_dump may have failed."

    # ── Verify dump is readable ──
    info "Verifying backup integrity (pg_restore) …"
    local toc_count
    toc_count="$(toc_entries "${part_file}")"

    if [[ "${toc_count}" -lt 1 ]]; then
      die "Backup verification failed – pg_restore cannot read the dump."
    fi
    success "Backup contains ${toc_count} TOC entries."
    mv -f "${part_file}" "${dump_file}"
    PARTIAL_FILE=""

    # ── SHA-256 checksum ──
    info "Computing SHA-256 checksum …"
    local checksum
    checksum=$(compute_sha256 "${dump_file}")

    # ── Write metadata file ──
    local file_size
    file_size=$(du -sh "${dump_file}" | cut -f1)

    cat > "${meta_file}" <<METAEOF
# TMA Cloud Backup Metadata
timestamp=${TIMESTAMP}
database=${DB_NAME}
user=${DB_USER}
mode=$(${USE_DOCKER} && echo 'docker' || echo 'host')
format=custom
compression=${compress_flag}
toc_entries=${toc_count}
file_size=${file_size}
duration_seconds=${elapsed}
sha256=${checksum}

# Table row counts at backup time
${table_stats}
METAEOF

    # ── Prune old backups ──
    prune_old_backups

    # ── Summary ──
    header "Backup Complete"
    success "File       : ${dump_file}"
    success "Size       : ${file_size}"
    success "Duration   : ${elapsed}s"
    success "TOC entries: ${toc_count}"
    success "SHA-256    : ${checksum}"
    success "Metadata   : ${meta_file}"
    echo ""
  }

  # ============================================================
  #  RESTORE
  # ============================================================
  do_restore() {
    local backup_file="${1:-}"

    [[ -z "${backup_file}" ]] && die "Usage: db-backup-restore.sh restore <backup-file>"

    # Resolve relative paths from project root
    if [[ ! -f "${backup_file}" ]] && [[ -f "${PROJECT_ROOT}/${backup_file}" ]]; then
      backup_file="${PROJECT_ROOT}/${backup_file}"
    fi
    [[ -f "${backup_file}" ]] || die "File not found: ${backup_file}"

    header "Database Restore"

    preflight
    acquire_lock

    info "Database   : ${DB_NAME}"
    info "User       : ${DB_USER}"
    info "Source     : ${backup_file}"
    info "Container  : $(${USE_DOCKER} && echo "${CONTAINER_NAME}" || echo 'n/a (host)')"
    echo ""

    # ── Verify backup file before touching the database ──
    info "Verifying backup file integrity …"

    # Check SHA-256 if .meta file exists
    local meta_file="${backup_file}.meta"
    if [[ -f "${meta_file}" ]]; then
      local stored_hash current_hash
      stored_hash=$(grep "^sha256=" "${meta_file}" | cut -d= -f2)
      current_hash=$(compute_sha256 "${backup_file}")
      if [[ -n "${stored_hash}" && "${stored_hash}" != "n/a" ]]; then
        if [[ "${current_hash}" == "${stored_hash}" ]]; then
          success "SHA-256 checksum matches."
        else
          die "SHA-256 MISMATCH! Backup file may be corrupted.\n  Expected: ${stored_hash}\n  Got:      ${current_hash}"
        fi
      fi
    fi

    # Verify dump is readable
    local toc_count
    toc_count="$(toc_entries "${backup_file}")"

    if [[ "${toc_count}" -lt 1 ]]; then
      die "Cannot read backup file – it may be corrupt or not in custom format."
    fi
    success "Backup is valid (${toc_count} TOC entries)."
    echo ""

    # ── Confirmation ──
    warn "This will REPLACE the database '${DB_NAME}' with the backup."
    warn "Its current data is lost once the backup has loaded in full; until then it stays unchanged."
    echo ""
    local confirm=""
    if ! read -rp "Type the database name to confirm: " confirm && [[ -r /dev/tty ]]; then
      # Piped into bash, stdin is the script itself and already at its end.
      read -rp "Type the database name to confirm: " confirm </dev/tty || true
    fi
    [[ "${confirm}" == "${DB_NAME}" ]] || { info "Restore cancelled."; exit 0; }
    echo ""

    local restore_start
    restore_start=$(date +%s)
    RESTORE_STATE=unchanged

    # ── Step 1: Stop the app ──
    # A running API or worker reconnects at once and could write into the
    # half-restored database, so the compose services are stopped first.
    local stopped_services=""
    if ${COMPOSE_PROJECT}; then
      stopped_services="$(compose ps --status running --services 2>/dev/null | grep -xE 'app|worker' | tr '\n' ' ' || true)"
      if [[ -n "${stopped_services}" ]]; then
        info "Stopping ${stopped_services}…"
        STOPPED_SERVICES="${stopped_services}"
        # shellcheck disable=SC2086
        compose stop ${stopped_services} >/dev/null 2>&1 || die "Could not stop ${stopped_services}."
      fi
    else
      warn "Stop the API and the worker before restoring, or they may write to the database mid-restore."
    fi

    # ── Step 2: Restore into a scratch database ──
    # The live database is only replaced once the backup has fully loaded, so a
    # failed restore (bad file, full disk) leaves it exactly as it was.
    local scratch="tma_restore_${TIMESTAMP}" old="tma_pre_restore_${TIMESTAMP}"
    info "Creating scratch database '${scratch}' …"
    SCRATCH_DB="${scratch}"
    pg_exec psql -U "${DB_USER}" -d postgres -c \
      "CREATE DATABASE \"${scratch}\" OWNER \"${DB_USER}\" ENCODING 'UTF8' LC_COLLATE 'C' LC_CTYPE 'C' TEMPLATE template0;" >/dev/null ||
      die "Could not create the scratch database."

    #   --single-transaction : all-or-nothing
    #   --no-owner/privs     : portable
    #   --exit-on-error      : stop immediately on first error
    info "Restoring from backup into '${scratch}' …"
    local restore_exit=0
    if ${USE_DOCKER}; then
      docker exec -i -e PGPASSWORD "${CONTAINER_NAME}" \
        pg_restore -U "${DB_USER}" -d "${scratch}" \
          --single-transaction --no-owner --no-privileges --exit-on-error \
        < "${backup_file}" || restore_exit=$?
    else
      pg_restore -h "${DB_HOST}" -p "${DB_PORT}" -U "${DB_USER}" -d "${scratch}" \
        --single-transaction --no-owner --no-privileges --exit-on-error \
        "${backup_file}" || restore_exit=$?
    fi
    if [[ ${restore_exit} -ne 0 ]]; then
      die "pg_restore exited with code ${restore_exit}."
    fi
    # Loaded in one transaction, so there are tables only once all of it is in.
    local loaded
    loaded="$(pg_exec psql -U "${DB_USER}" -d "${scratch}" -tAc \
      "SELECT count(*) FROM pg_tables WHERE schemaname NOT IN ('pg_catalog', 'information_schema');")" || loaded=0
    [[ "${loaded}" =~ ^[1-9][0-9]*$ ]] || die "The backup loaded no tables."

    # ── Step 3: Swap the restored database in ──
    # Renames need the databases free of connections; the services are stopped,
    # and anything else still connected is ended first. psql runs the statements of
    # one -c in one transaction, so DB_NAME always names a whole database.
    info "Replacing '${DB_NAME}' with the restored database …"
    OLD_DB="${old}"
    RESTORE_STATE=swapping
    pg_exec psql -U "${DB_USER}" -d postgres -v ON_ERROR_STOP=1 -c \
      "SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE datname = '${DB_NAME}' AND pid <> pg_backend_pid();
       ALTER DATABASE \"${DB_NAME}\" RENAME TO \"${old}\";
       ALTER DATABASE \"${scratch}\" RENAME TO \"${DB_NAME}\";" >/dev/null ||
      die "Could not put the restored database in place (is something still connected to '${DB_NAME}'?)."
    RESTORE_STATE=restored
    SCRATCH_DB=""
    # At once: whatever happens next, the services start on the restored data.
    clear_cache
    CACHE_CLEARED=true

    # WITH (FORCE) ends any connection that slipped in (PostgreSQL 13+).
    pg_exec psql -U "${DB_USER}" -d postgres -c "DROP DATABASE IF EXISTS \"${old}\" WITH (FORCE);" >/dev/null ||
      warn "The previous data is still in database '${old}'; drop it once the restored data looks right."
    OLD_DB=""

    local restore_end elapsed
    restore_end=$(date +%s)
    elapsed=$((restore_end - restore_start))

    # ── Step 4: Post-restore verification ──
    info "Running post-restore verification …"

    # Check table count
    local restored_tables
    restored_tables=$(pg_exec psql -U "${DB_USER}" -d "${DB_NAME}" -t -A -c "
      SELECT count(*) FROM information_schema.tables
      WHERE  table_schema NOT IN ('pg_catalog', 'information_schema');
    " | tr -d '[:space:]') || die "Could not count the restored tables."

    # Check row counts
    local restored_rows
    restored_rows=$(pg_exec psql -U "${DB_USER}" -d "${DB_NAME}" -t -A -c "
      SELECT coalesce(sum(n_live_tup), 0)
      FROM   pg_stat_user_tables;
    " | tr -d '[:space:]') || die "Could not count the restored rows."

    # Run ANALYZE to update planner statistics after bulk load
    info "Running ANALYZE to update query planner statistics …"
    pg_exec psql -U "${DB_USER}" -d "${DB_NAME}" -c "ANALYZE;" >/dev/null ||
      die "ANALYZE failed; run it on '${DB_NAME}' by hand."
    RESTORE_STATE=""

    # ── Summary ──
    header "Restore Complete"
    success "Database   : ${DB_NAME}"
    success "Tables     : ${restored_tables}"
    success "Rows (est) : ${restored_rows}"
    success "Duration   : ${elapsed}s"
    echo ""
    if [[ -n "${stopped_services}" ]]; then
      info "Starting ${stopped_services}…"
      # shellcheck disable=SC2086
      compose start ${stopped_services} >/dev/null 2>&1 || die "Could not start ${stopped_services}."
      STOPPED_SERVICES=""
      success "Started ${stopped_services}"
    else
      info "Restart the API and the worker to refresh connection pools."
    fi
    info "The restored data opens only with the encryption key file from the time of the backup or later."
  }

  # Redis holds only a cache of database rows and pub/sub, so it is emptied:
  # entries from before the restore describe rows that may no longer exist.
  clear_cache() {
    local redis_id="" reply=""
    if ${COMPOSE_PROJECT}; then
      redis_id="$(compose ps -q redis 2>/dev/null || true)"
    fi
    if [[ -z "${redis_id}" ]]; then
      warn "Clear the Redis cache with FLUSHDB, or entries from before the restore stay for up to 10 minutes."
      return
    fi
    local redis_password="" redis_db=0
    if [[ -n "${REDIS_URL:-}" ]]; then
      parse_url "${REDIS_URL}"
      redis_password="${URL_PASSWORD}"
      redis_db="${URL_PATH:-0}"
    fi
    reply="$(REDISCLI_AUTH="${redis_password}" docker exec ${redis_password:+-e REDISCLI_AUTH} "${redis_id}" \
      redis-cli -n "${redis_db}" FLUSHDB 2>/dev/null || true)"
    if [[ "${reply}" == "OK" ]]; then
      success "Cleared the Redis cache"
    else
      warn "Could not clear the Redis cache; entries from before the restore expire within 10 minutes."
    fi
  }

  # ============================================================
  #  VERIFY
  # ============================================================
  do_verify() {
    local backup_file="${1:-}"

    [[ -z "${backup_file}" ]] && die "Usage: db-backup-restore.sh verify <backup-file>"

    if [[ ! -f "${backup_file}" ]] && [[ -f "${PROJECT_ROOT}/${backup_file}" ]]; then
      backup_file="${PROJECT_ROOT}/${backup_file}"
    fi
    [[ -f "${backup_file}" ]] || die "File not found: ${backup_file}"

    header "Backup Verification"
    info "File: ${backup_file}"
    echo ""

    # ── SHA-256 check ──
    local meta_file="${backup_file}.meta"
    if [[ -f "${meta_file}" ]]; then
      local stored_hash current_hash
      stored_hash=$(grep "^sha256=" "${meta_file}" | cut -d= -f2)
      current_hash=$(compute_sha256 "${backup_file}")

      if [[ -n "${stored_hash}" && "${stored_hash}" != "n/a" ]]; then
        if [[ "${current_hash}" == "${stored_hash}" ]]; then
          success "SHA-256 checksum PASSED"
        else
          die "SHA-256 checksum FAILED\n  Expected: ${stored_hash}\n  Got:      ${current_hash}"
        fi
      else
        warn "No checksum stored in metadata."
      fi

      echo ""
      info "Metadata:"
      grep -v "^#" "${meta_file}" | grep -v "^$" | while IFS= read -r line; do
        echo "  ${line}"
      done
      echo ""
    else
      warn "No .meta file found – SHA-256 check skipped."
    fi

    # ── pg_restore ──
    info "Inspecting dump TOC …"
    if ! ${USE_DOCKER} && ! command -v pg_restore >/dev/null 2>&1; then
      warn "pg_restore not available on host – cannot inspect TOC."
      return
    fi
    local toc_count
    toc_count="$(toc_entries "${backup_file}")"

    if [[ "${toc_count}" -gt 0 ]]; then
      success "Dump is readable: ${toc_count} TOC entries"
    else
      die "Dump appears corrupt or empty."
    fi

    local file_size
    file_size=$(du -sh "${backup_file}" | cut -f1)
    success "File size: ${file_size}"
    echo ""
  }

  # ============================================================
  #  LIST
  # ============================================================
  do_list() {
    header "Available Backups"

    if [[ ! -d "${BACKUP_DIR}" ]] || [[ -z "$(ls -A "${BACKUP_DIR}" 2>/dev/null)" ]]; then
      warn "No backups found in ${BACKUP_DIR}"
      return
    fi

    printf "  %-55s  %8s  %s\n" "FILENAME" "SIZE" "DATE"
    printf "  %-55s  %8s  %s\n" "$(printf '%.0s─' {1..55})" "────────" "───────────────────"

    for f in "${BACKUP_DIR}"/*.dump; do
      [[ -f "${f}" ]] || continue
      local name size date_mod
      name="$(basename "${f}")"
      size="$(du -sh "${f}" | cut -f1)"
      # GNU date reads a file's time with -r; BSD and macOS need stat -f.
      date_mod="$(date -r "${f}" '+%Y-%m-%d %H:%M:%S' 2>/dev/null || stat -f '%Sm' -t '%Y-%m-%d %H:%M:%S' "${f}" 2>/dev/null || true)"
      printf "  %-55s  %8s  %s\n" "${name}" "${size}" "${date_mod}"
    done
    echo ""
  }

  # ============================================================
  #  PRUNE OLD BACKUPS
  # ============================================================
  prune_old_backups() {
    # Only this script's own dumps: update.sh keeps pre-update-*.dump on its own schedule.
    local pattern="${DB_NAME}_*.dump" count
    count=$(find "${BACKUP_DIR}" -maxdepth 1 -name "${pattern}" -type f 2>/dev/null | wc -l)

    if [[ "${count}" -le "${BACKUP_RETAIN_COUNT}" ]]; then
      return
    fi

    local to_remove=$((count - BACKUP_RETAIN_COUNT))
    info "Pruning ${to_remove} old backup(s) (retaining last ${BACKUP_RETAIN_COUNT}) …"

    # Sort by name (which embeds the timestamp) and remove the oldest. A plain
    # array, not GNU-only head -z: the names are safe (DB_NAME is checked above).
    local -a dumps=()
    local f
    while IFS= read -r f; do dumps+=("${f}"); done < <(find "${BACKUP_DIR}" -maxdepth 1 -name "${pattern}" -type f | sort)
    for f in "${dumps[@]:0:${to_remove}}"; do
      rm -f "${f}" "${f}.meta"
      info "  Removed: $(basename "${f}")"
    done
  }

  # ============================================================
  #  USAGE
  # ============================================================
  usage() {
    cat <<'USAGE'

TMA Cloud – Database Backup & Restore

Usage:
  ./db-backup-restore.sh backup                  Create a full database backup
  ./db-backup-restore.sh restore <backup-file>   Restore database from a backup
  ./db-backup-restore.sh verify  <backup-file>   Verify a backup file's integrity
  ./db-backup-restore.sh list                    List available backups

Backup strategy:
  - Uses pg_dump custom format (compressed, supports selective & parallel restore)
  - Serializable-deferrable snapshot (consistent without blocking writes)
  - SHA-256 checksum + metadata file alongside each backup
  - Verified with pg_restore, read to its end, immediately after creation
  - Automatic rotation: keeps the last BACKUP_RETAIN_COUNT (default 10)

Restore strategy:
  - Validates backup integrity (checksum + TOC) BEFORE touching the database
  - Restores into a scratch database and swaps it in only once it fully loaded,
    so a failed restore leaves the current database unchanged
  - Runs ANALYZE after restore to update query planner statistics
  - Reports table/row counts for verification

Environment variables (auto-loaded from .env):
  DATABASE_URL          (required) postgresql://user:password@host:port/database
  REDIS_URL             Redis to clear after a restore: redis://:password@host:port/db
  DB_CONTAINER          PostgreSQL container name; without it, the postgres service of
                        the compose project in this directory, else the host tools
  BACKUP_RETAIN_COUNT   default: 10

USAGE
  }

  # ============================================================
  #  MAIN
  # ============================================================
  case "${1:-}" in
    backup)  do_backup ;;
    restore) do_restore "${2:-}" ;;
    verify)  do_verify  "${2:-}" ;;
    list)    do_list ;;
    -h|--help|help) usage ;;
    *)       usage ;;
  esac
}

main "$@"
