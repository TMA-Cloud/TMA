# A change to the app comes with its line in the release notes. Sourced by commit-msg and by
# scripts/check-changelog.sh, which CI runs, so both judge a change the same way.

# Of the paths on stdin, those that reach people who use or run TMA Cloud.
app_files() {
  grep -E '^((crates|apps|packaging)/|(Dockerfile|docker-compose\.yml|setup\.sh|update\.sh|rotate\.sh|\.env\.example|scripts/db-backup-restore\.sh)$)' |
    grep -vE '^(crates|apps)/[^/]+/(tests|examples)/|^packaging/.*/test\.|\.md$' || true
}

# Workspace version on stdin's Cargo.toml.
cargo_version() { sed -n 's/^version = "\(.*\)"/\1/p' | head -n 1; }

# changelog_problem VERSION PARENT MESSAGE FILES: why the change to FILES on top of PARENT, in a
# tree whose Cargo.toml says VERSION, lacks its release note; nothing when it does not.
changelog_problem() {
  _app=$(printf '%s\n' "$4" | app_files | head -n 1)
  [ -n "$_app" ] || return 0
  printf '%s\n' "$3" | grep -qiE '^Changelog: none' && return 0
  # A revert takes the line out again, if there was one.
  case $3 in 'Revert "'*) return 0 ;; esac
  if git merge-base --is-ancestor "refs/tags/v$1" "$2" 2>/dev/null; then
    echo "$1 is released; commit \"Bump workspace version\" first (changelog/README.md)"
  elif ! printf '%s\n' "$4" | grep -qxF "changelog/$1.md"; then
    echo "$_app changed without a line in changelog/$1.md; add one, or write \"Changelog: none\" in the message when users never notice"
  fi
}
