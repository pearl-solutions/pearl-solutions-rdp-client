#!/usr/bin/env python3
"""Regenerates assets/brand/ from the Pearl Solutions brand kit.

Usage:
    python scripts/brand-assets.py PATH/TO/brand-kit/pearl

Reads `app-icon-1024.png` (rounded app icon) and `logo-mark.png` (the shell
on a transparent background) and writes:

    assets/brand/icon.ico        Windows executable and window icon
    assets/brand/icon.icns       macOS bundle icon
    assets/brand/icon-<N>.png    Linux hicolor icons
    assets/brand/logo-mark.png   Logo shown inside the application

Requires Pillow (`pip install pillow`). The generated files are committed, so
building the application does not need Python or the brand kit.
"""

import sys
from pathlib import Path

from PIL import Image

ICO_SIZES = [16, 24, 32, 48, 64, 128, 256]
PNG_SIZES = [32, 48, 64, 128, 256, 512]
# Width of the in-app logo: enough for a 96 px logo on a 2x display.
LOGO_WIDTH = 256
# macOS icons leave a transparent margin around the artwork: an 824 px body
# on a 1024 px canvas (Apple's icon grid).
ICNS_CANVAS = 1024
ICNS_BODY = 824


def main() -> int:
    if len(sys.argv) != 2:
        print(__doc__, file=sys.stderr)
        return 2
    kit = Path(sys.argv[1])
    out = Path(__file__).resolve().parent.parent / "assets" / "brand"
    out.mkdir(parents=True, exist_ok=True)

    icon = Image.open(kit / "app-icon-1024.png").convert("RGBA")
    if icon.size != (1024, 1024):
        print(f"unexpected app icon size: {icon.size}", file=sys.stderr)
        return 1

    icon.save(out / "icon.ico", format="ICO", sizes=[(s, s) for s in ICO_SIZES])

    for size in PNG_SIZES:
        icon.resize((size, size), Image.LANCZOS).save(out / f"icon-{size}.png", optimize=True)

    canvas = Image.new("RGBA", (ICNS_CANVAS, ICNS_CANVAS), (0, 0, 0, 0))
    body = icon.resize((ICNS_BODY, ICNS_BODY), Image.LANCZOS)
    offset = (ICNS_CANVAS - ICNS_BODY) // 2
    canvas.paste(body, (offset, offset), body)
    canvas.save(out / "icon.icns", format="ICNS")

    logo = Image.open(kit / "logo-mark.png").convert("RGBA")
    height = round(logo.height * LOGO_WIDTH / logo.width)
    logo.resize((LOGO_WIDTH, height), Image.LANCZOS).save(out / "logo-mark.png", optimize=True)

    for path in sorted(out.iterdir()):
        print(f"{path.name:16} {path.stat().st_size:>9} bytes")
    return 0


if __name__ == "__main__":
    sys.exit(main())
