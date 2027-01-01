#!/usr/bin/env python3
"""Reproduce the checked-in Claw brand bitmap projections.

The canonical design source is ``public/brand/claw-app-icon.svg``.  This
repository intentionally does not vendor an SVG rasterizer, so this generator
uses the matching historical 512x512 PNG as an explicit, verified raster
source.  It validates the canonical SVG digest before doing any work and
reports the missing SVG->PNG rasterization step instead of silently claiming
that it is reproducible.

Run without ``--write`` to generate projection bytes in memory and compare
them with the checked-in files. Use ``--write`` only when deliberately
refreshing those projections.
"""

from __future__ import annotations

import argparse
import hashlib
import io
import json
import struct
import sys
from pathlib import Path

try:
    import PIL
    from PIL import Image
except ImportError as exc:  # pragma: no cover - environment diagnostic
    raise SystemExit("Pillow is required to generate brand projections") from exc

ROOT = Path(__file__).resolve().parents[4]
BRAND = ROOT / "crates" / "claw-gui" / "public" / "brand"
SVG = BRAND / "claw-app-icon.svg"
SOURCE_PNG = BRAND / "claw-app-icon.png"
TOUCH_ICON = BRAND / "claw-touch-icon.png"
NATIVE = ROOT / "crates" / "claw-gui" / "src" / "native" / "icons"
LINUX = ROOT / "crates" / "claw-gui" / "packaging" / "linux" / "icons" / "hicolor" / "128x128" / "apps"
MACOS = ROOT / "crates" / "claw-gui" / "packaging" / "macos"

EXPECTED_SVG_SHA256 = "92dd4fdd36a82dcee6370d26f7daeccb8c4d9385890eaf6813dfa4475e35f41a"
EXPECTED_RASTER_SHA256 = "ad92e1e7d005db92e71a3489208773f58bdf42ab4b80039c1ab9fc9f1962680e"


def sha256(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


def png_bytes(image: Image.Image) -> bytes:
    output = io.BytesIO()
    image.save(output, format="PNG", optimize=True)
    return output.getvalue()


def ico_bytes(image: Image.Image) -> bytes:
    output = io.BytesIO()
    image.save(
        output,
        format="ICO",
        sizes=[(16, 16), (24, 24), (32, 32), (48, 48), (64, 64), (128, 128), (256, 256)],
    )
    return output.getvalue()


def icns_bytes(png: bytes) -> bytes:
    chunk = b"icp7" + struct.pack(">I", 8 + len(png)) + png
    return b"icns" + struct.pack(">I", 8 + len(chunk)) + chunk


def write_or_check(path: Path, payload: bytes, write: bool, report: dict[str, object]) -> None:
    if write:
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(payload)
    current = path.read_bytes() if path.is_file() else None
    report[str(path.relative_to(ROOT))] = {
        "expected_sha256": hashlib.sha256(payload).hexdigest(),
        "current_sha256": hashlib.sha256(current).hexdigest() if current else None,
        "byte_equal": current == payload,
        "bytes": len(payload),
    }


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--write", action="store_true", help="replace checked-in projections")
    parser.add_argument("--report", type=Path, help="write a JSON report")
    args = parser.parse_args()

    if sha256(SVG) != EXPECTED_SVG_SHA256:
        raise SystemExit("canonical SVG digest mismatch")
    raster_sha256 = sha256(SOURCE_PNG)
    if raster_sha256 != EXPECTED_RASTER_SHA256:
        raise SystemExit("canonical raster digest mismatch")
    source = Image.open(SOURCE_PNG).convert("RGBA")
    if source.size != (512, 512):
        raise SystemExit(f"canonical raster must be 512x512, got {source.size}")

    projections: dict[Path, bytes] = {}
    native_128 = source.resize((128, 128), Image.Resampling.LANCZOS)
    projections[NATIVE / "128x128.png"] = png_bytes(native_128)
    projections[LINUX / "claw-gpui.png"] = projections[NATIVE / "128x128.png"]
    touch_icon = source.resize((180, 180), Image.Resampling.LANCZOS)
    projections[TOUCH_ICON] = png_bytes(touch_icon)
    projections[NATIVE / "icon.ico"] = ico_bytes(source)
    projections[MACOS / "claw-gpui.icns"] = icns_bytes(projections[NATIVE / "128x128.png"])

    report: dict[str, object] = {
        "canonical_svg": str(SVG.relative_to(ROOT)),
        "canonical_svg_sha256": sha256(SVG),
        "raster_source": str(SOURCE_PNG.relative_to(ROOT)),
        "raster_source_sha256": raster_sha256,
        "pillow_version": PIL.__version__,
        "svg_rasterization": "not_available; verified raster source is used",
        "projections": {},
    }
    for path, payload in projections.items():
        write_or_check(path, payload, args.write, report["projections"])  # type: ignore[arg-type]
    if not args.write and any(
        not item["byte_equal"] for item in report["projections"].values()  # type: ignore[union-attr]
    ):
        raise SystemExit("brand projections differ; rerun with --write only for an intentional refresh")

    if args.report:
        args.report.parent.mkdir(parents=True, exist_ok=True)
        args.report.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    print(json.dumps(report, indent=2))
    return 0


if __name__ == "__main__":
    sys.exit(main())
