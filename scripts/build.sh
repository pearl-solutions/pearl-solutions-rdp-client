#!/usr/bin/env bash
# Builds the application in release mode into the build folder of the
# repository, ready to start (Linux and macOS; on Windows use
# build-windows.ps1):
#   Linux: build/pearl-solutions-remote-client (+ .desktop file, icons,
#          licences). FreeRDP 3 comes from the distribution.
#   macOS: "build/Pearl Solutions Remote Client.app", ad-hoc signed.
#          FreeRDP 3 comes from Homebrew.
#
# For release archives, use package-linux.sh or package-macos.sh. The folder
# is updated in place: existing files are replaced, other files are kept.
# It is listed in .gitignore; the script adds it if the entry is missing.
# Requirements are documented in docs/BUILDING.md. Works with the bash 3.2
# shipped with macOS.
set -euo pipefail

repo="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
out_dir="$repo/build"
default_out=1
runtime_shaders=0

usage() {
    cat <<USAGE
Usage: $(basename "${BASH_SOURCE[0]}") [options]

Options:
  --out-dir DIR       Output folder (default: build in the repository).
  --runtime-shaders   macOS: build with gpui/runtime_shaders (no full Xcode
                      needed). Enabled automatically when \`xcrun -f metal\`
                      fails.
  -h, --help          Show this help.
USAGE
}

die() {
    echo "error: $*" >&2
    exit 1
}

while [ $# -gt 0 ]; do
    case "$1" in
        --out-dir)
            [ $# -ge 2 ] && [ -n "$2" ] || die "--out-dir needs a value."
            out_dir="$2"
            default_out=0
            shift 2
            ;;
        --out-dir=*)
            out_dir="${1#--out-dir=}"
            [ -n "$out_dir" ] || die "--out-dir needs a value."
            default_out=0
            shift
            ;;
        --runtime-shaders)
            runtime_shaders=1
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

os="$(uname -s)"
case "$os" in
    Linux|Darwin) ;;
    *) die "this script builds for Linux and macOS; on Windows use scripts/build-windows.ps1." ;;
esac

command -v cargo >/dev/null 2>&1 || die "cargo not found on PATH (see docs/BUILDING.md)."
command -v pkg-config >/dev/null 2>&1 || die "pkg-config not found (see docs/BUILDING.md)."
pkg-config --exists freerdp3 freerdp-client3 winpr3 \
    || die "FreeRDP 3 development files not found by pkg-config (see docs/BUILDING.md)."

# Keep the default folder out of git: add "/build" to .gitignore, creating
# the file or appending to it, unless an equivalent entry is already there.
if [ "$default_out" -eq 1 ]; then
    gitignore="$repo/.gitignore"
    if ! { [ -f "$gitignore" ] && tr -d '\r' <"$gitignore" | sed 's/^[[:space:]]*//; s/[[:space:]]*$//' \
            | grep -qxE '/?build/?'; }; then
        if [ -s "$gitignore" ] && [ "$(tail -c 1 "$gitignore" | od -An -c | tr -d ' ')" != '\n' ]; then
            printf '\n' >>"$gitignore"
        fi
        printf '/build\n' >>"$gitignore"
        echo "Added /build to .gitignore."
    fi
fi

# Copies a file through a temporary name, then renames it over the target:
# a running copy of the application keeps its old file instead of failing
# ("Text file busy") or being corrupted.
replace_file() {
    local src="$1" dest="$2" mode="$3"
    local tmp="$dest.new.$$"
    cp "$src" "$tmp"
    chmod "$mode" "$tmp"
    mv -f "$tmp" "$dest"
}

cd "$repo"
binary_name="pearl-solutions-remote-client"
binary="$repo/target/release/$binary_name"

if [ "$os" = "Darwin" ]; then
    # Without a full Xcode, `xcrun metal` is missing and GPUI must compile
    # its shaders at run time instead.
    if [ "$runtime_shaders" -eq 0 ] && ! xcrun -f metal >/dev/null 2>&1; then
        runtime_shaders=1
    fi
    if [ "$runtime_shaders" -eq 1 ]; then
        echo "Building with gpui/runtime_shaders (Metal shaders compiled at app start)."
        cargo build --release -p pearl-ui -p pearl-solutions-remote-client --features gpui/runtime_shaders
    else
        cargo build --release -p pearl-solutions-remote-client
    fi
    [ -f "$binary" ] || die "built binary not found: $binary"

    version="$(awk '
        /^\[/ { in_pkg = ($0 == "[workspace.package]"); next }
        in_pkg && /^[[:space:]]*version[[:space:]]*=/ {
            sub(/^[^=]*=[[:space:]]*"/, ""); sub(/".*$/, ""); print; exit
        }
    ' "$repo/Cargo.toml")"
    [ -n "$version" ] || die "could not read the version from [workspace.package] in Cargo.toml."

    app="$out_dir/Pearl Solutions Remote Client.app"
    mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources/licenses"
    replace_file "$binary" "$app/Contents/MacOS/$binary_name" 755
    sed "s/@VERSION@/$version/g" "$repo/assets/macos/Info.plist" >"$app/Contents/Info.plist"
    cp "$repo/assets/brand/icon.icns" "$app/Contents/Resources/AppIcon.icns"
    cp "$repo/LICENSE" "$app/Contents/Resources/licenses/$binary_name.txt"
    # Ad-hoc signature: Apple Silicon refuses unsigned or modified binaries.
    codesign --force --deep --sign - "$app"

    echo "Application: $app"
    echo "Start it with: open \"$app\"  (FreeRDP comes from: brew install freerdp)"
else
    cargo build --release -p pearl-solutions-remote-client
    [ -f "$binary" ] || die "built binary not found: $binary"

    mkdir -p "$out_dir/licenses"
    replace_file "$binary" "$out_dir/$binary_name" 755
    cp "$repo/assets/linux/$binary_name.desktop" "$out_dir/$binary_name.desktop"
    for size in 32 48 64 128 256 512; do
        dest_dir="$out_dir/icons/hicolor/${size}x${size}/apps"
        mkdir -p "$dest_dir"
        cp "$repo/assets/brand/icon-$size.png" "$dest_dir/$binary_name.png"
    done
    cp "$repo/LICENSE" "$out_dir/licenses/$binary_name.txt"

    echo "Application: $out_dir/$binary_name"
    if command -v ldd >/dev/null 2>&1 && ldd "$out_dir/$binary_name" 2>/dev/null | grep -q "not found"; then
        echo "WARNING: missing shared libraries:" >&2
        ldd "$out_dir/$binary_name" 2>/dev/null | grep "not found" >&2
    fi
fi
