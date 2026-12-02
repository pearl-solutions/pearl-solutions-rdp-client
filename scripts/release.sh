#!/usr/bin/env bash
# Starts a release from an up-to-date main branch: sets the version in
# Cargo.toml (commit "chore: release X.Y.Z") when it differs, tags vX.Y.Z and
# pushes main and the tag together. The tag starts the Package workflow,
# which builds Windows, Linux and macOS and creates a draft GitHub release
# (docs/RELEASING.md). Same steps as release.ps1.
#
# Shows the plan and asks for confirmation before changing anything.
# Works with the bash 3.2 shipped with macOS.
set -euo pipefail

repo="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
branch="main"
remote="origin"

usage() {
    cat <<USAGE
Usage: $(basename "${BASH_SOURCE[0]}") VERSION [options]

  VERSION        Semantic version without "v": 1.2.0, 1.2.0-rc.1.

Options:
  --retag        The tag already exists (for example a failed release run):
                 delete it locally and on $remote, then tag the current
                 $branch again. Never use it for a published release.
  --dry-run      Check everything and show the plan; change nothing.
  -y, --yes      Do not ask for confirmation.
  -h, --help     Show this help.
USAGE
}

die() {
    echo "error: $*" >&2
    exit 1
}

version=""
retag=0
dry_run=0
assume_yes=0
while [ $# -gt 0 ]; do
    case "$1" in
        --retag) retag=1 ;;
        --dry-run) dry_run=1 ;;
        -y|--yes) assume_yes=1 ;;
        -h|--help) usage; exit 0 ;;
        -*) usage >&2; die "unknown option: $1" ;;
        *)
            [ -z "$version" ] || die "only one VERSION is expected."
            version="${1#v}"
            ;;
    esac
    shift
done
[ -n "$version" ] || { usage >&2; exit 2; }

# Semantic version, optionally with a pre-release suffix (no build metadata),
# as checked by check-release-version.sh in the workflow.
semver='^([0-9]+)\.([0-9]+)\.([0-9]+)(-[0-9A-Za-z.-]+)?$'
[[ "$version" =~ $semver ]] || die "\"$version\" is not a semantic version (expected for example 1.2.0 or 1.2.0-rc.1)."
new_core=("${BASH_REMATCH[1]}" "${BASH_REMATCH[2]}" "${BASH_REMATCH[3]}")
tag="v$version"

cd "$repo"
command -v git >/dev/null 2>&1 || die "git not found on PATH."
command -v cargo >/dev/null 2>&1 || die "cargo not found on PATH."

current_branch="$(git symbolic-ref --quiet --short HEAD || true)"
[ "$current_branch" = "$branch" ] || die "check out $branch first (current: ${current_branch:-detached HEAD})."
[ -z "$(git status --porcelain)" ] || die "the working tree has uncommitted changes; commit or stash them first."

echo "Fetching $remote..."
git fetch --quiet "$remote" "$branch"
upstream="$remote/$branch"
behind="$(git rev-list --count "HEAD..$upstream")"
[ "$behind" -eq 0 ] || die "$branch is $behind commit(s) behind $upstream; run git pull first."
ahead="$(git rev-list --count "$upstream..HEAD")"

local_tag=0
remote_tag=0
git rev-parse --quiet --verify "refs/tags/$tag" >/dev/null && local_tag=1
[ -n "$(git ls-remote --tags "$remote" "refs/tags/$tag")" ] && remote_tag=1
if [ $((local_tag + remote_tag)) -gt 0 ] && [ "$retag" -eq 0 ]; then
    die "tag $tag already exists. Choose a new version, or pass --retag to move it (only if its release is not published)."
fi

current="$(awk '
    /^\[/ { in_pkg = ($0 ~ /^\[workspace\.package\][[:space:]]*\r?$/); next }
    in_pkg && /^version[[:space:]]*=/ {
        sub(/^version[[:space:]]*=[[:space:]]*"/, ""); sub(/".*$/, ""); print; exit
    }
' Cargo.toml)"
[ -n "$current" ] || die "could not read the version from [workspace.package] in Cargo.toml."

bump=0
if [ "$current" != "$version" ]; then
    bump=1
    [ "$retag" -eq 0 ] || die "--retag keeps the version; Cargo.toml has $current, not $version."
    # Refuse to go back: compare MAJOR.MINOR.PATCH (pre-release suffixes of
    # the same core version are allowed in either direction).
    [[ "$current" =~ $semver ]] || die "Cargo.toml version \"$current\" is not a semantic version."
    old_core=("${BASH_REMATCH[1]}" "${BASH_REMATCH[2]}" "${BASH_REMATCH[3]}")
    for i in 0 1 2; do
        if [ "${new_core[$i]}" -gt "${old_core[$i]}" ]; then break; fi
        if [ "${new_core[$i]}" -lt "${old_core[$i]}" ]; then
            die "$version is lower than the current version $current."
        fi
    done
fi

remote_url="$(git remote get-url "$remote")"
repo_path="$(printf '%s' "$remote_url" | sed -E 's#^(https://|git@|ssh://git@)github\.com[:/]##; s#\.git$##')"
actions_url=""
case "$remote_url" in
    *github.com[:/]*) actions_url="https://github.com/$repo_path/actions/workflows/package.yml" ;;
esac

echo
echo "Release $tag"
if [ "$bump" -eq 1 ]; then
    echo "  - set the version in Cargo.toml and Cargo.lock: $current -> $version"
    echo "  - commit \"chore: release $version\" on $branch"
else
    echo "  - Cargo.toml already has version $version: no commit"
fi
[ "$ahead" -eq 0 ] || echo "  - push $ahead local commit(s) of $branch not yet on $remote"
if [ "$retag" -eq 1 ] && [ $((local_tag + remote_tag)) -gt 0 ]; then
    echo "  - delete the existing tag $tag (local and $remote); if its release is"
    echo "    already published, the workflow refuses to replace its files"
fi
echo "  - tag $tag on $branch and push $branch and $tag to $remote"
echo "  - GitHub then builds Windows, Linux and macOS and creates a draft release"
echo

if [ "$dry_run" -eq 1 ]; then
    echo "Dry run: nothing changed."
    exit 0
fi
if [ "$assume_yes" -eq 0 ]; then
    printf 'Continue? [y/N] '
    read -r answer
    case "$answer" in
        y|Y|yes|YES) ;;
        *) echo "Cancelled; nothing changed."; exit 1 ;;
    esac
fi

if [ "$bump" -eq 1 ]; then
    # Only the version line of [workspace.package]; line endings are kept.
    tmp="$(mktemp)"
    awk -v v="$version" '
        /^\[/ { in_pkg = ($0 ~ /^\[workspace\.package\][[:space:]]*\r?$/) }
        in_pkg && !done && /^version[[:space:]]*=/ {
            sub(/"[^"]*"/, "\"" v "\""); done = 1
        }
        { print }
    ' Cargo.toml >"$tmp"
    cat "$tmp" >Cargo.toml
    rm -f "$tmp"
    # Writes the new workspace versions into Cargo.lock; other packages keep
    # their locked versions.
    cargo update --workspace --quiet
    bash scripts/check-release-version.sh "$tag" >/dev/null
    git add Cargo.toml Cargo.lock
    git commit --quiet -m "chore: release $version"
    echo "Committed: chore: release $version"
fi

if [ "$retag" -eq 1 ]; then
    if [ "$remote_tag" -eq 1 ]; then
        git push --quiet "$remote" ":refs/tags/$tag"
        echo "Deleted the tag $tag on $remote."
    fi
    if [ "$local_tag" -eq 1 ]; then
        git tag -d "$tag" >/dev/null
    fi
fi

git tag "$tag"
# One atomic push: either main and the tag both arrive, or neither does.
git push --atomic "$remote" "refs/heads/$branch" "refs/tags/$tag"

echo
if [ -n "$actions_url" ]; then
    echo "Pushed $tag. Follow the build: $actions_url"
else
    echo "Pushed $tag."
fi
echo "When the run is green, review the draft on the Releases page and publish it."
