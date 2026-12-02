#!/usr/bin/env bash
# Builds "Pearl Solutions Remote Client.app" and a zip of it for the current Mac architecture.
#
# Not an installer: the bundle is ad-hoc signed only and not notarized (see
# PLAN.md section 12). Requires the toolchain described in docs/BUILDING.md.
# Works with the bash 3.2 shipped with macOS.

set -euo pipefail

usage() {
    cat <<'USAGE'
Usage: scripts/package-macos.sh [options]

Options:
  --out-dir DIR       Output directory (default: dist in the repository).
  --runtime-shaders   Build with gpui/runtime_shaders (no full Xcode needed).
                      Enabled automatically when `xcrun -f metal` fails.
  --bundle-dylibs     Copy the Homebrew FreeRDP dylibs into the bundle
                      (requires dylibbundler). Review their licences first.
  -h, --help          Show this help.
USAGE
}

die() {
    echo "error: $*" >&2
    exit 1
}

if [ "$(uname -s)" != "Darwin" ]; then
    die "this script only runs on macOS."
fi

script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
repo="$(cd "$script_dir/.." && pwd)"

out_dir="$repo/dist"
runtime_shaders=0
bundle_dylibs=0

while [ $# -gt 0 ]; do
    case "$1" in
        --out-dir)
            [ $# -ge 2 ] || die "--out-dir needs a value."
            out_dir="$2"
            shift 2
            ;;
        --out-dir=*)
            out_dir="${1#--out-dir=}"
            shift
            ;;
        --runtime-shaders)
            runtime_shaders=1
            shift
            ;;
        --bundle-dylibs)
            bundle_dylibs=1
            shift
            ;;
        -h|--help)
            usage
            exit 0
            ;;
        *)
            usage >&2
            die "unknown option: $1"
            ;;
    esac
done

[ -n "$out_dir" ] || die "--out-dir must not be empty."
mkdir -p "$out_dir"
out_dir="$(cd "$out_dir" && pwd)"

# Prerequisites.
command -v cargo >/dev/null 2>&1 \
    || die "cargo not found. See docs/BUILDING.md (macOS section)."
command -v pkg-config >/dev/null 2>&1 \
    || die "pkg-config not found (brew install pkgconf). See docs/BUILDING.md."
pkg-config --exists freerdp3 freerdp-client3 winpr3 \
    || die "FreeRDP 3 not found by pkg-config (brew install freerdp). See docs/BUILDING.md."

icon="$repo/assets/brand/icon.icns"
plist_template="$repo/assets/macos/Info.plist"
[ -f "$icon" ] || die "icon not found: $icon"
[ -f "$plist_template" ] || die "Info.plist template not found: $plist_template"
[ -f "$repo/LICENSE" ] || die "LICENSE not found in $repo"

if [ "$bundle_dylibs" -eq 1 ]; then
    command -v dylibbundler >/dev/null 2>&1 \
        || die "dylibbundler not found; install it with: brew install dylibbundler"
fi

# Version from [workspace.package] in the root Cargo.toml.
version="$(awk '
    /^\[/ { in_pkg = ($0 == "[workspace.package]"); next }
    in_pkg && /^[[:space:]]*version[[:space:]]*=/ {
        sub(/^[^=]*=[[:space:]]*"/, ""); sub(/".*$/, ""); print; exit
    }
' "$repo/Cargo.toml")"
[ -n "$version" ] || die "could not read the version from [workspace.package] in Cargo.toml."

arch="$(uname -m)"
case "$arch" in
    arm64|x86_64) ;;
    *) die "unsupported architecture: $arch" ;;
esac

# Build. Without a full Xcode, `xcrun metal` is missing and GPUI must compile
# its shaders at run time instead.
if [ "$runtime_shaders" -eq 0 ] && ! xcrun -f metal >/dev/null 2>&1; then
    runtime_shaders=1
fi
cd "$repo"
if [ "$runtime_shaders" -eq 1 ]; then
    echo "Building with gpui/runtime_shaders (Metal shaders compiled at app start)."
    cargo build --release -p pearl-ui -p pearl-solutions-remote-client --features gpui/runtime_shaders
else
    cargo build --release -p pearl-solutions-remote-client
fi

binary="$repo/target/release/pearl-solutions-remote-client"
[ -f "$binary" ] || die "built binary not found: $binary"

# Stage the bundle.
name="pearl-solutions-remote-client-$version-macos-$arch"
stage="$out_dir/$name"
app="$stage/Pearl Solutions Remote Client.app"
zip="$out_dir/$name.zip"

rm -rf "$stage"
rm -f "$zip"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources/licenses"

cp "$binary" "$app/Contents/MacOS/pearl-solutions-remote-client"
chmod 755 "$app/Contents/MacOS/pearl-solutions-remote-client"
sed "s/@VERSION@/$version/g" "$plist_template" > "$app/Contents/Info.plist"
cp "$icon" "$app/Contents/Resources/AppIcon.icns"
cp "$repo/LICENSE" "$app/Contents/Resources/licenses/pearl-solutions-remote-client.txt"

# Native libraries.
if [ "$bundle_dylibs" -eq 1 ]; then
    echo "Bundling FreeRDP and its dependencies into Contents/Frameworks."
    dylibbundler --overwrite-dir --bundle-deps \
        --fix-file "$app/Contents/MacOS/pearl-solutions-remote-client" \
        --dest-dir "$app/Contents/Frameworks" \
        --install-path "@executable_path/../Frameworks/"
    echo "WARNING: Homebrew's FreeRDP dependency closure can include libraries under"
    echo "         other licences (for example LGPL/GPL via ffmpeg). Review every"
    echo "         library in Contents/Frameworks before redistributing this bundle."
else
    echo "NOTE: FreeRDP is not bundled. The Mac that runs this app needs:"
    echo "      brew install freerdp"
fi

# Ad-hoc signature: Apple Silicon refuses unsigned or modified binaries.
codesign --force --deep --sign - "$app"

ditto -c -k --keepParent "$app" "$zip"

echo "App bundle: $app"
echo "Zip:        $zip"
echo "Not notarized: Gatekeeper warns when this app is opened on another Mac."
