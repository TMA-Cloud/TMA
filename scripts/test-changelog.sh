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
write() { for f in "$@"; do mkdir -p "$(dirname "$f")"; echo "- $RANDOM$RANDOM" >>"$f"; done; git add -A . ':!log'; }
# Each commit gets a second of its own, as commits of one second look like an amend to the hook.
clock=1700000000
commit() { local subject=$1; shift; clock=$((clock + 1)); export GIT_AUTHOR_DATE="@$clock +0000"; git commit -q -m "$subject" -m "Signed-off-by: Ann <ann@example.test>" "$@" >log 2>&1; }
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
clock=$((clock - 1))
write crates/a/tests/api.rs README.md .githooks/pre-push; let_through 'Test and document, in the same second'
write crates/a/src/lib.rs; sed -i '/^- /d' changelog/4.0.8.md; git add -A . ':!log'; refused 'Fix that only takes a line away'

# CI, on what was pushed past the hook
scripts/check-changelog.sh pushed "$base..HEAD" >log 2>&1 || fail 'good commits pass'
write crates/a/src/lib.rs; let_through 'Skip the hook' --no-verify
! scripts/check-changelog.sh pushed "$base..HEAD" >log 2>&1 || fail 'CI finds the commit without a line'
git reset -q --hard HEAD^
write crates/a/src/lib.rs; let_through 'Bump a crate' --no-verify --author='dependabot[bot] <d@example.test>'
scripts/check-changelog.sh pushed "$base..HEAD" >log 2>&1 || fail 'Dependabot is let through'
! scripts/check-changelog.sh pushed "$(printf '0%.0s' {1..40})..HEAD" >log 2>&1 || fail 'unknown commits are no pass'

# Two branches that both add a line merge without a conflict.
git switch -q -c other; write crates/a/src/other.rs; echo '- Theirs' >>changelog/4.0.8.md; git add -A . ':!log'
let_through 'Fix on a branch'
git switch -q main; echo '- Ours' >>changelog/4.0.8.md; git add -A . ':!log'; let_through 'Fix on main'
git merge -q --no-edit other >log 2>&1 || fail 'both lines are kept'
[[ "$(grep -cE '^- (Ours|Theirs)$' changelog/4.0.8.md)" == 2 ]] || fail 'both lines are kept'
scripts/check-changelog.sh pull-request >log 2>&1 || fail 'a pull request with its line passes'
scripts/check-changelog.sh pushed HEAD^..HEAD >log 2>&1 || fail 'its merge passes on main'

# One commit that needs no line does not speak for the others, nor for the merge itself.
git switch -q -c mixed; write crates/a/src/lib.rs; let_through 'Tidy up' -m 'Changelog: none'
write crates/a/src/lib.rs; let_through 'Change without a line' --no-verify
git switch -q main; git merge -q --no-ff --no-edit mixed >log 2>&1 || fail 'the mixed branch merges'
! scripts/check-changelog.sh pull-request >log 2>&1 || fail 'the second commit needs a line'
git reset -q --hard HEAD^; git switch -q -c docs; write README.md; let_through 'Document'
git switch -q main; git merge -q --no-ff --no-commit docs >log 2>&1; write crates/a/src/lib.rs; let_through "Merge branch 'docs'"
! scripts/check-changelog.sh pushed HEAD^..HEAD >log 2>&1 || fail 'a change made in the merge needs a line'
git reset -q --hard HEAD^
git switch -q -c tidy; write crates/a/src/lib.rs; let_through 'Tidy up' -m 'Changelog: none'
git switch -q main; write crates/a/src/more.rs changelog/4.0.8.md; let_through 'Fix on main meanwhile'
git merge -q --no-edit tidy >log 2>&1 || fail 'the tidy branch merges'
scripts/check-changelog.sh pushed HEAD^..HEAD >log 2>&1 || fail 'a merge of commits that need no line passes'
git reset -q --hard HEAD^; git merge -q --no-commit tidy >log 2>&1; write crates/a/src/new.rs; let_through "Merge branch 'tidy'"
! scripts/check-changelog.sh pushed HEAD^..HEAD >log 2>&1 || fail 'their merge does not hide a change of its own'
git reset -q --hard HEAD^

# Once 4.0.8 is out, nothing more goes into its notes.
git tag v4.0.8
git switch -q -c late HEAD; git switch -q main
why='4.0.8 is released'
write crates/a/src/lib.rs changelog/4.0.8.md; refused 'Fix before the bump'
release 4.0.9; let_through 'Bump workspace version'
write crates/a/src/lib.rs changelog/4.0.9.md; let_through 'Fix for the next version'
git switch -q late; write crates/a/src/late.rs changelog/4.0.8.md; let_through 'Late fix' --no-verify
git switch -q main; git merge -q --no-edit late >log 2>&1 || fail 'the late branch merges'
! scripts/check-changelog.sh pull-request >log 2>&1 || fail 'a branch from before the release needs its line moved'
grep -q 'changelog/4.0.9.md' log || fail 'the message names the new file'
echo 'changelog checks: ok'
