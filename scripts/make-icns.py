#!/usr/bin/env python3
"""Create a valid Apple ICNS file from a square PNG image using pure Python.

Embeds PNG data directly inside ICNS chunks (macOS 10.7+ supports PNG-encoded
ic07/ic08/ic09/ic10/ic11/ic12/ic13/ic14 chunks natively).
If Pillow is installed, resizes cleanly to each standard icon size; otherwise
embeds the source PNG directly for the closest supported chunk size.
"""
from __future__ import annotations

import argparse
import io
import struct
import sys
from pathlib import Path

# Standard macOS Retina / non-Retina PNG-encoded ICNS chunk types.
CHUNK_SPECS = (
    (b"ic11", 32),    # 16x16@2x
    (b"ic12", 64),    # 32x32@2x
    (b"ic07", 128),   # 128x128
    (b"ic13", 256),   # 128x128@2x
    (b"ic08", 256),   # 256x256
    (b"ic14", 512),   # 256x256@2x
    (b"ic09", 512),   # 512x512
    (b"ic10", 1024),  # 512x512@2x
)


def read_png_dimensions(data: bytes) -> tuple[int, int]:
    if len(data) < 24 or data[:8] != b"\x89PNG\r\n\x1a\n" or data[12:16] != b"IHDR":
        raise ValueError("Input file is not a valid PNG image.")
    width, height = struct.unpack(">II", data[16:24])
    return width, height


def build_icns(png_bytes: bytes) -> bytes:
    width, height = read_png_dimensions(png_bytes)
    chunks: list[bytes] = []

    try:
        from PIL import Image  # type: ignore[import-not-found]
    except ImportError:
        Image = None  # type: ignore[assignment]

    if Image is not None:
        img = Image.open(io.BytesIO(png_bytes)).convert("RGBA")
        resample = getattr(getattr(Image, "Resampling", Image), "LANCZOS")
        for chunk_type, size in CHUNK_SPECS:
            resized = img.resize((size, size), resample)
            buf = io.BytesIO()
            resized.save(buf, format="PNG")
            payload = buf.getvalue()
            chunks.append(chunk_type + struct.pack(">I", 8 + len(payload)) + payload)
    else:
        # Pure-stdlib fallback: embed original PNG in matching size chunks (and ic08/ic09/ic10 fallback).
        target_dim = max(width, height)
        matched = [spec[0] for spec in CHUNK_SPECS if spec[1] == target_dim]
        if not matched:
            matched = [b"ic08", b"ic09", b"ic10"] if target_dim >= 256 else [b"ic07"]
        for chunk_type in matched:
            chunks.append(chunk_type + struct.pack(">I", 8 + len(png_bytes)) + png_bytes)

    body = b"".join(chunks)
    return b"icns" + struct.pack(">I", 8 + len(body)) + body


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Convert a PNG image to an Apple .icns file.")
    parser.add_argument("input", type=Path, help="Input PNG file path.")
    parser.add_argument("output", type=Path, help="Output .icns file path.")
    args = parser.parse_args(argv)

    png_bytes = args.input.read_bytes()
    icns_bytes = build_icns(png_bytes)
    args.output.parent.mkdir(parents=True, exist_ok=True)
    args.output.write_bytes(icns_bytes)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
