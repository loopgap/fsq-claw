#!/usr/bin/env python3
"""Generate the macOS `claw-gpui.icns` icon from the existing 128x128 PNG.

The source bitmap is ``../../src/native/icons/128x128.png`` relative to this
directory. This script uses only the Python standard library: the PNG bytes are
embedded verbatim in an `icp7` chunk (128x128 PNG), which the ICNS container
format allows directly. No rescaling happens; larger sizes (256/512/1024) are
still produced with `iconutil` on a macOS host when assembling the real bundle.

Run from anywhere:

    python -B crates/claw-gui/packaging/macos/generate_icns.py
"""

from __future__ import annotations

import struct
from pathlib import Path

HERE = Path(__file__).resolve().parent
SOURCE_PNG = HERE / ".." / ".." / "src" / "native" / "icons" / "128x128.png"
OUTPUT_ICNS = HERE / "claw-gpui.icns"

# PNG chunk type for a 128x128 PNG icon (see Apple's icon composer format).
CHUNK_TYPE = b"icp7"
PNG_SIGNATURE = b"\x89PNG\r\n\x1a\n"


def build_icns(png: bytes) -> bytes:
    if png[:8] != PNG_SIGNATURE:
        raise ValueError("source is not a PNG image")
    width, height = struct.unpack(">II", png[16:24])
    if (width, height) != (128, 128):
        raise ValueError(f"expected 128x128 PNG, got {width}x{height}")

    chunk = CHUNK_TYPE + struct.pack(">I", 8 + len(png)) + png
    return b"icns" + struct.pack(">I", 8 + len(chunk)) + chunk


def verify_icns(data: bytes, source_png: bytes) -> None:
    if data[:4] != b"icns":
        raise ValueError("icns magic mismatch")
    (total_length,) = struct.unpack(">I", data[4:8])
    if total_length != len(data):
        raise ValueError(
            f"declared length {total_length} != file length {len(data)}"
        )
    offset = 8
    found_png: bytes | None = None
    while offset < len(data):
        chunk_type = data[offset : offset + 4]
        (chunk_length,) = struct.unpack(">I", data[offset + 4 : offset + 8])
        payload = data[offset + 8 : offset + chunk_length]
        if chunk_type == CHUNK_TYPE:
            found_png = payload
        offset += chunk_length
    if found_png != source_png:
        raise ValueError("embedded PNG payload does not match the source bitmap")


def main() -> None:
    source_png = SOURCE_PNG.resolve().read_bytes()
    icns = build_icns(source_png)
    verify_icns(icns, source_png)
    OUTPUT_ICNS.write_bytes(icns)
    print(f"wrote {OUTPUT_ICNS} ({len(icns)} bytes)")


if __name__ == "__main__":
    main()
