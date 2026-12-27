#!/bin/sh
# Does each change to the app have its line in the release notes? CI runs this:
#   check-changelog.sh commits BASE..HEAD   every commit pushed to main
#   check-changelog.sh merge                a pull request as a whole, on GitHub's merge commit
# Needs the history and the tags.
set -eu
cd "$(git rev-parse --show-toplevel)"
. .githooks/lib.sh
. .githooks/changelog.sh

status=0
# check NAME PARENT TREE MESSAGE
check() {
  problem=$(changelog_problem "$(git show "$3:Cargo.toml" | cargo_version)" "$2" "$4" "$(git diff --name-only "$2" "$3")")
  [ -z "$problem" ] || { fail "$1: $problem"; status=1; }
}
# Dependabot can't write a line; whoever merges its update does.
by_people() { git log --format='%an' "$1" | grep -qvxF 'dependabot[bot]'; }

case ${1:-} in
  commits)
    for commit in $(git rev-list --reverse --no-merges "$2"); do
      by_people "$commit^!" || continue
      check "$(git log -1 --format='%h %s' "$commit")" "$commit^" "$commit" "$(git log -1 --format=%B "$commit")"
    done
    ;;
  merge)
    if by_people 'HEAD^1..HEAD^2'; then
      check 'this pull request' 'HEAD^1' HEAD "$(git log --format=%B 'HEAD^1..HEAD^2')"
    fi
    ;;
  *)
    echo 'usage: check-changelog.sh commits BASE..HEAD | merge' >&2
    exit 2
    ;;
esac
[ "$status" -ne 0 ] || step 'every change has its release note'
exit "$status"
