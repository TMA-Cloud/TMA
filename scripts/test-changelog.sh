#!/usr/bin/env bash
# Which changes the commit hook and CI let through without a release note, on a made-up repository.
set -euo pipefail
repo="$(cd "$(dirname "$0")/.." && pwd)"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
cd "$work"
export GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_NOSYSTEM=1
export GIT_AUTHOR_NAME=Ann GIT_AUTHOR_EMAIL=ann@example.test GIT_COMMITTER_NAME=Ann GIT_COMMITTER_EMAIL=ann@example.test
git init -q -b main .
mkdir -p .githooks scripts changelog
cp "$repo"/.githooks/{commit-msg,lib.sh,changelog.sh} .githooks/
cp "$repo/scripts/check-changelog.sh" scripts/
cp "$repo/.gitattributes" .

fail() { echo "FAILED: $1"; cat log; exit 1; }
# write FILE...: change each file, which sits beside others that stay as they are.
write() { for f in "$@"; do mkdir -p "$(dirname "$f")"; echo "$RANDOM$RANDOM" >>"$f"; done; git add -A . ':!log'; }
commit() { local subject=$1; shift; git commit -q -m "$subject" -m "Signed-off-by: Ann <ann@example.test>" "$@" >log 2>&1; }
let_through() { commit "$@" || fail "should be let through: $1"; }
refused() {
  ! commit "$@" || fail "should be refused: $1"
  grep -q "$why" log || fail "refused for another reason: $1"
  git reset -q --hard
}
release() { printf 'version = "%s"\n' "$1" >Cargo.toml; printf '# %s\n\n## Fixed\n\n' "$1" >"changelog/$1.md"; git add -A . ':!log'; }

release 4.0.8
let_through 'Start'
base=$(git rev-parse HEAD)
git config core.hooksPath .githooks

# The hook
why='without a line in changelog/4.0.8.md'
write crates/a/src/lib.rs; refused 'Fix without a line'
write update.sh; refused 'Script without a line'
write crates/a/src/lib.rs changelog/4.0.8.md; let_through 'Fix with its line'
write crates/a/src/lib.rs; let_through 'Add to the fix before' --amend
write crates/a/src/lib.rs; let_through 'Tidy up' -m 'Changelog: none'
write crates/a/tests/api.rs README.md .githooks/pre-push; let_through 'Test and document'

# CI, on what was pushed past the hook
scripts/check-changelog.sh commits "$base..HEAD" >log 2>&1 || fail 'good commits pass'
write crates/a/src/lib.rs; let_through 'Skip the hook' --no-verify
! scripts/check-changelog.sh commits "$base..HEAD" >log 2>&1 || fail 'CI finds the commit without a line'
git reset -q --hard HEAD^
write crates/a/src/lib.rs; let_through 'Bump a crate' --no-verify --author='dependabot[bot] <d@example.test>'
scripts/check-changelog.sh commits "$base..HEAD" >log 2>&1 || fail 'Dependabot is let through'

# Two branches that both add a line merge without a conflict.
git switch -q -c other; write crates/a/src/other.rs; echo '- Theirs' >>changelog/4.0.8.md; git add -A . ':!log'
let_through 'Fix on a branch'
git switch -q main; echo '- Ours' >>changelog/4.0.8.md; git add -A . ':!log'; let_through 'Fix on main'
git merge -q --no-edit other >log 2>&1 || fail 'both lines are kept'
[[ "$(grep -cE '^- (Ours|Theirs)$' changelog/4.0.8.md)" == 2 ]] || fail 'both lines are kept'
scripts/check-changelog.sh merge >log 2>&1 || fail 'a pull request with its line passes'

# Once 4.0.8 is out, nothing more goes into its notes.
git tag v4.0.8
git switch -q -c late HEAD; git switch -q main
why='4.0.8 is released'
write crates/a/src/lib.rs changelog/4.0.8.md; refused 'Fix before the bump'
release 4.0.9; let_through 'Bump workspace version'
write crates/a/src/lib.rs changelog/4.0.9.md; let_through 'Fix for the next version'
git switch -q late; write crates/a/src/late.rs changelog/4.0.8.md; let_through 'Late fix' --no-verify
git switch -q main; git merge -q --no-edit late >log 2>&1 || fail 'the late branch merges'
! scripts/check-changelog.sh merge >log 2>&1 || fail 'a branch from before the release needs its line moved'
grep -q 'changelog/4.0.9.md' log || fail 'the message names the new file'
echo 'changelog checks: ok'
