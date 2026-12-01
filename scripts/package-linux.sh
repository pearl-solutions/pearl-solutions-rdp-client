#!/usr/bin/env bash
# Builds the release binary and writes a portable folder plus a .tar.gz.
# This is not an installer. FreeRDP 3 and the other shared libraries are
# NOT bundled; they must come from the distribution.
# Requirements are documented in docs/BUILDING.md.
set -euo pipefail

REPO="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
OUT_DIR="$REPO/dist"

usage() {
    cat <<EOF
Usage: $(basename "${BASH_SOURCE[0]}") [--out-dir DIR]

Builds the Linux release binary and writes:
  DIR/remote-manager-VERSION-linux-ARCH/        portable folder
  DIR/remote-manager-VERSION-linux-ARCH.tar.gz  archive

Options:
  --out-dir DIR   output directory (default: $REPO/dist)
  -h, --help      show this help and exit

Shared libraries (FreeRDP 3, etc.) are not bundled. See docs/BUILDING.md.
EOF
}

die() {
    echo "error: $*" >&2
    exit 1
}

# Parse options.
while [[ $# -gt 0 ]]; do
    case "$1" in
        --out-dir)
            if [[ $# -lt 2 || -z "$2" ]]; then
                usage >&2
                exit 2
            fi
            OUT_DIR="$2"
            shift 2
            ;;
        -h|--help)
            usage
            exit 0
            ;;
        *)
            usage >&2
            exit 2
            ;;
    esac
done

OUT="$OUT_DIR"

# Platform and tooling checks.
if [[ "$(uname -s)" != "Linux" ]]; then
    echo "error: this script packages the Linux build; run it on Linux." >&2
    exit 1
fi

if ! command -v cargo >/dev/null 2>&1; then
    die "cargo not found on PATH."
fi

if ! pkg-config --exists freerdp3 freerdp-client3 winpr3; then
    echo "error: FreeRDP 3 development files not found (see docs/BUILDING.md)." >&2
    exit 1
fi

# Read the version from the [workspace.package] section of Cargo.toml.
VERSION="$(awk '
    /^\[workspace\.package\]/ { in_section = 1; next }
    /^\[/ { in_section = 0 }
    in_section && /^version[[:space:]]*=/ {
        sub(/^version[[:space:]]*=[[:space:]]*"/, "")
        sub(/".*$/, "")
        print
        exit
    }
' "$REPO/Cargo.toml")"

if [[ -z "$VERSION" ]]; then
    die "could not read version from $REPO/Cargo.toml."
fi

ARCH="$(uname -m)"
NAME="remote-manager-$VERSION-linux-$ARCH"
STAGE="$OUT/$NAME"

# Build.
(cd "$REPO" && cargo build --release -p remote-manager)

# Stage the portable folder.
rm -rf "$STAGE"
mkdir -p "$STAGE"

install -m 755 "$REPO/target/release/remote-manager" "$STAGE/remote-manager"
cp "$REPO/assets/linux/remote-manager.desktop" "$STAGE/remote-manager.desktop"

for size in 32 48 64 128 256 512; do
    src="$REPO/assets/brand/icon-$size.png"
    if [[ ! -f "$src" ]]; then
        die "missing icon: $src"
    fi
    dest_dir="$STAGE/icons/hicolor/${size}x${size}/apps"
    mkdir -p "$dest_dir"
    cp "$src" "$dest_dir/remote-manager.png"
done

mkdir -p "$STAGE/licenses"
cp "$REPO/LICENSE" "$STAGE/licenses/remote-manager.txt"

cat > "$STAGE/README.txt" <<EOF
Remote Manager ${VERSION} (Linux)

Run:
  ./remote-manager

Shared libraries are not bundled. The system must provide FreeRDP 3
(libfreerdp3, libfreerdp-client3, libwinpr3), a Vulkan driver, fontconfig,
xkbcommon and X11 or Wayland. To list missing libraries:
  ldd ./remote-manager | grep "not found"

Saved passwords use the Secret Service (GNOME Keyring, KeePassXC...).
Without it, passwords are asked at each connection.

Optional desktop entry and icon (per user):
  install -Dm755 remote-manager ~/.local/bin/remote-manager
  install -Dm644 remote-manager.desktop ~/.local/share/applications/remote-manager.desktop
  cp -r icons ~/.local/share/
EOF

# Create the archive.
tar -czf "$OUT/$NAME.tar.gz" -C "$OUT" "$NAME"

echo "Portable folder: $STAGE"
echo "Archive: $OUT/$NAME.tar.gz"
