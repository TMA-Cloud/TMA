#!/bin/sh
# Does each change to the app have its line in the release notes? CI runs this:
#   check-changelog.sh pushed BASE..HEAD   what was pushed to main
#   check-changelog.sh pull-request        a pull request, on GitHub's merge commit
# Needs the history and the tags.
set -eu
cd "$(git rev-parse --show-toplevel)"
. .githooks/lib.sh
. .githooks/changelog.sh

status=0
# check NAME PARENT COMMIT
check() {
  problem=$(changelog_problem "$2" "$3")
  [ -z "$problem" ] || { fail "$1: $problem"; status=1; }
}
# Dependabot can't write a line; whoever merges its update does.
needs_none() {
  [ "$(git log -1 --format=%an "$1")" = 'dependabot[bot]' ] || is_exempt "$(git log -1 --format=%B "$1")"
}
# Every commit in the range $1 by itself, apart from merges.
check_commits() {
  commits=$(git rev-list --reverse --no-merges "$1")
  for commit in $commits; do
    needs_none "$commit" || check "$(git log -1 --format='%h %s' "$commit")" "$commit^" "$commit"
  done
}
# The merge $1 as the one change it makes to its first parent: a branch from before a release has
# its line in the wrong file. It needs none only when none of its app commits does, and it changes
# nothing in the app itself, beyond what git makes of joining both sides.
check_merge() {
  commits=$(git rev-list --no-merges "$1^1..$1^2")
  excused=''
  for commit in $commits; do
    [ -n "$(git diff --name-only --no-renames "$commit^" "$commit" | app_files)" ] || continue
    needs_none "$commit" || { excused=''; break; }
    excused=yes
  done
  own=$(git show --remerge-diff --no-renames --name-only --format= "$1" | app_files)
  [ -z "$own" ] || needs_none "$1" || excused=''
  [ -n "$excused" ] || check "$(git log -1 --format='%h %s' "$1")" "$1^1" "$1"
}

case ${1:-} in
  pushed)
    check_commits "$2"
    merges=$(git rev-list --reverse --first-parent --merges "$2")
    for merge in $merges; do check_merge "$merge"; done
    ;;
  pull-request)
    check_commits 'HEAD^1..HEAD^2'
    check_merge HEAD
    ;;
  *)
    echo 'usage: check-changelog.sh pushed BASE..HEAD | pull-request' >&2
    exit 2
    ;;
esac
[ "$status" -ne 0 ] || step 'every change has its release note'
exit "$status"
