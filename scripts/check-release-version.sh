#!/usr/bin/env bash
# Checks that a release tag matches the version in Cargo.toml.
#
# Usage: scripts/check-release-version.sh TAG
#   TAG must be "v" followed by the [workspace.package] version of
#   Cargo.toml, e.g. v0.2.0 for version = "0.2.0" (pre-releases such as
#   v0.2.0-rc.1 need version = "0.2.0-rc.1").
#
# Prints the version on success; exits with an error otherwise. Used by the
# Package workflow before building release archives.
set -euo pipefail

REPO="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"

die() {
    echo "error: $*" >&2
    exit 1
}

[ "$#" -eq 1 ] || die "usage: $0 TAG"
tag="$1"

# Same reading as scripts/package-linux.sh: the [workspace.package] version.
version="$(awk '
    /^\[workspace\.package\][[:space:]]*$/ { in_section = 1; next }
    /^\[/ { in_section = 0 }
    in_section && /^version[[:space:]]*=/ {
        sub(/^version[[:space:]]*=[[:space:]]*"/, "")
        sub(/".*$/, "")
        print
        exit
    }
' "$REPO/Cargo.toml")"
[ -n "$version" ] || die "could not read the version from [workspace.package] in Cargo.toml."

# Semantic version, optionally with a pre-release suffix (no build metadata).
semver='^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?$'
[[ "$version" =~ $semver ]] || die "Cargo.toml version \"$version\" is not a semantic version."
[[ "$tag" == v* ]] || die "release tags start with \"v\" (got \"$tag\")."
[ "${tag#v}" = "$version" ] || die "tag \"$tag\" does not match the Cargo.toml version \"$version\" (expected \"v$version\")."

echo "$version"
