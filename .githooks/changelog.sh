# A change to the app comes with its line in the release notes. Sourced by commit-msg and by
# scripts/check-changelog.sh, which CI runs, so both judge a change the same way.

# Of the paths on stdin, those that reach people who use or run TMA Cloud.
app_files() {
  grep -E '^((crates|apps|packaging)/|(Dockerfile|docker-compose\.yml|setup\.sh|update\.sh|rotate\.sh|\.env\.example|scripts/db-backup-restore\.sh)$)' |
    grep -vE '^(crates|apps)/[^/]+/(tests|examples)/|^packaging/.*/test\.|\.md$' || true
}

# Whether the message $1 says that no line is needed. A revert takes the line out again, if any.
is_exempt() {
  case $1 in 'Revert "'*) return 0 ;; esac
  printf '%s\n' "$1" | grep -qiE '^Changelog: none'
}

# changelog_problem PARENT TREE: why the change from PARENT to TREE (a commit, or --cached) lacks
# its release note; nothing when it does not.
changelog_problem() {
  _app=$(git diff --name-only --no-renames "$1" "$2" | app_files | head -n 1)
  [ -n "$_app" ] || return 0
  case $2 in --cached) _manifest=:Cargo.toml ;; *) _manifest=$2:Cargo.toml ;; esac
  _version=$(git show "$_manifest" | sed -n 's/^version = "\(.*\)"/\1/p' | head -n 1)
  if git merge-base --is-ancestor "refs/tags/v$_version" "$1" 2>/dev/null; then
    echo "$_version is released; commit \"Bump workspace version\" first (changelog/README.md)"
  elif ! git diff --no-color --no-ext-diff "$1" "$2" -- "changelog/$_version.md" | grep -q '^+- '; then
    echo "$_app changed without a line in changelog/$_version.md; add one, or write \"Changelog: none\" in the message when users never notice"
  fi
}
