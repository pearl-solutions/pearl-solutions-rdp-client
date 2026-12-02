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
  DIR/pearl-solutions-remote-client-VERSION-linux-ARCH/        portable folder
  DIR/pearl-solutions-remote-client-VERSION-linux-ARCH.tar.gz  archive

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
NAME="pearl-solutions-remote-client-$VERSION-linux-$ARCH"
STAGE="$OUT/$NAME"

# Build.
(cd "$REPO" && cargo build --release -p pearl-solutions-remote-client)

# Stage the portable folder.
rm -rf "$STAGE"
mkdir -p "$STAGE"

install -m 755 "$REPO/target/release/pearl-solutions-remote-client" "$STAGE/pearl-solutions-remote-client"
cp "$REPO/assets/linux/pearl-solutions-remote-client.desktop" "$STAGE/pearl-solutions-remote-client.desktop"

for size in 32 48 64 128 256 512; do
    src="$REPO/assets/brand/icon-$size.png"
    if [[ ! -f "$src" ]]; then
        die "missing icon: $src"
    fi
    dest_dir="$STAGE/icons/hicolor/${size}x${size}/apps"
    mkdir -p "$dest_dir"
    cp "$src" "$dest_dir/pearl-solutions-remote-client.png"
done

mkdir -p "$STAGE/licenses"
cp "$REPO/LICENSE" "$STAGE/licenses/pearl-solutions-remote-client.txt"

cat > "$STAGE/README.txt" <<EOF
Pearl Solutions Remote Client ${VERSION} (Linux)

Run:
  ./pearl-solutions-remote-client

Shared libraries are not bundled. The system must provide FreeRDP 3
(libfreerdp3, libfreerdp-client3, libwinpr3), a Vulkan driver, fontconfig,
xkbcommon and X11 or Wayland. To list missing libraries:
  ldd ./pearl-solutions-remote-client | grep "not found"

Saved passwords use the Secret Service (GNOME Keyring, KeePassXC...).
Without it, passwords are asked at each connection.

Upgrading from Remote Manager (the former name): the first start moves
your profiles, settings and saved passwords to the new names. Then remove
the former launcher so it is not started by mistake:
  rm -f ~/.local/bin/remote-manager ~/.local/share/applications/remote-manager.desktop
  find ~/.local/share/icons -name remote-manager.png -delete

Optional desktop entry and icon (per user):
  install -Dm755 pearl-solutions-remote-client ~/.local/bin/pearl-solutions-remote-client
  install -Dm644 pearl-solutions-remote-client.desktop ~/.local/share/applications/pearl-solutions-remote-client.desktop
  cp -r icons ~/.local/share/
EOF

# Create the archive.
tar -czf "$OUT/$NAME.tar.gz" -C "$OUT" "$NAME"

echo "Portable folder: $STAGE"
echo "Archive: $OUT/$NAME.tar.gz"
