#!/usr/bin/env bash
# Prints the Markdown release notes of a tag, from its Conventional Commits.
#
# Usage: scripts/release-notes.sh TAG
#   Lists the commits between the previous v* tag reachable from TAG^ and
#   TAG (every commit up to TAG when there is none), merges excluded,
#   grouped as: Breaking changes, Features (feat), Fixes (fix), Performance
#   (perf), Other changes (refactor, docs, build, and subjects that are not
#   Conventional Commits). chore, test, ci, style and revert (including
#   `Revert "..."` subjects) are left out. For a final tag, release
#   candidates (v*-*) do not count as the previous tag.
#
# Used by the Package workflow for the draft release (docs/RELEASING.md).
# Works with bash 3.2 (macOS) and newer.
set -euo pipefail

die() {
    echo "error: $*" >&2
    exit 1
}

[ "$#" -eq 1 ] || die "usage: $0 TAG"
tag="$1"
git rev-parse -q --verify "$tag^{commit}" >/dev/null || die "unknown tag or commit \"$tag\"."

# A final release starts after the previous final release, so that it also
# lists what its release candidates shipped.
case "$tag" in
    *-*) skip="" ;;
    *) skip='v*-*' ;;
esac
range="$tag"
if git rev-parse -q --verify "$tag^" >/dev/null &&
    previous="$(git describe --tags --abbrev=0 --match 'v*' ${skip:+--exclude "$skip"} "$tag^" 2>/dev/null)"; then
    range="$previous..$tag"
fi

breaking=""
features=""
fixes=""
performance=""
other=""

# type, optional (scope), optional !, then ": summary".
conventional='^([a-z]+)(\(([^)]*)\))?(!)?: (.+)$'

for commit in $(git rev-list --no-merges --reverse "$range"); do
    subject="$(git log -1 --format=%s "$commit")"
    if [[ "$subject" =~ $conventional ]]; then
        type="${BASH_REMATCH[1]}"
        scope="${BASH_REMATCH[3]}"
        bang="${BASH_REMATCH[4]}"
        summary="${BASH_REMATCH[5]}"
    else
        type=""
        # `git revert` subjects: Revert "feat(ui): ...".
        case "$subject" in 'Revert "'*) type="revert" ;; esac
        scope=""
        bang=""
        summary="$subject"
    fi
    line="- $summary"
    [ -z "$scope" ] || line="- **$scope:** $summary"

    # No grep -q: an early exit could fail the pipe (pipefail).
    if [ -n "$bang" ] || git log -1 --format=%b "$commit" | grep -E '^BREAKING[ -]CHANGE:' >/dev/null; then
        breaking="$breaking$line"$'\n'
        continue
    fi
    case "$type" in
        feat) features="$features$line"$'\n' ;;
        fix) fixes="$fixes$line"$'\n' ;;
        perf) performance="$performance$line"$'\n' ;;
        chore | test | ci | style | revert) ;;
        *) other="$other$line"$'\n' ;;
    esac
done

printed=""
section() {
    [ -n "$2" ] || return 0
    [ -z "$printed" ] || echo
    printf '## %s\n\n%s' "$1" "$2"
    printed=1
}
section "Breaking changes" "$breaking"
section "Features" "$features"
section "Fixes" "$fixes"
section "Performance" "$performance"
section "Other changes" "$other"
[ -n "$printed" ] || echo "Maintenance release: no user-facing changes."
