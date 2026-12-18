"""Writes the 4032x3024 PNG sources of the HEIF working-set measurements.

Usage: uv run --no-project --with numpy python sources.py OUT_DIR flat|busy

Each source is a diagonal gradient (red across, green down, blue and gray
along the diagonal) with an alpha of slow sine waves. "busy" adds Gaussian
noise of 1% of full scale, seeded, so that the coded images are about 0.5
bytes a pixel opaque and 1 with alpha, against under 0.1 for "flat". It
writes RGB, RGBA, gray and gray with alpha, at 8 and 16 bits.
"""

import struct
import sys
import zlib
from pathlib import Path

import numpy as np

WIDTH, HEIGHT = 4032, 3024


def chunk(tag: bytes, data: bytes) -> bytes:
    body = tag + data
    return struct.pack(">I", len(data)) + body + struct.pack(">I", zlib.crc32(body))


def write_png(path: Path, channels: list[np.ndarray], depth: int) -> None:
    colour_type = {1: 0, 2: 4, 3: 2, 4: 6}[len(channels)]
    top = 2**depth - 1
    samples = np.stack([np.clip(c, 0, 1) * top for c in channels], -1).round()
    samples = samples.astype(">u2" if depth == 16 else "u1")
    rows = samples.reshape(HEIGHT, -1).view(np.uint8)
    filtered = np.concatenate([np.zeros((HEIGHT, 1), np.uint8), rows], 1)
    header = struct.pack(">2I5B", WIDTH, HEIGHT, depth, colour_type, 0, 0, 0)
    path.write_bytes(
        b"\x89PNG\r\n\x1a\n"
        + chunk(b"IHDR", header)
        + chunk(b"IDAT", zlib.compress(filtered.tobytes(), 6))
        + chunk(b"IEND", b"")
    )


def main() -> None:
    out, kind = Path(sys.argv[1]), sys.argv[2]
    y, x = np.mgrid[0:HEIGHT, 0:WIDTH].astype(np.float64)
    noise = (
        np.random.default_rng(7).normal(0, 0.01, (HEIGHT, WIDTH))
        if kind == "busy"
        else np.zeros((HEIGHT, WIDTH))
    )
    red, green = x / WIDTH + noise, y / HEIGHT + noise
    gray = (x + y) / (WIDTH + HEIGHT) + noise
    alpha = 0.5 + 0.5 * np.sin(x / 300) * np.cos(y / 300) + noise
    for depth in (8, 16):
        for name, channels in (
            ("rgb", [red, green, gray]),
            ("rgba", [red, green, gray, alpha]),
            ("gray", [gray]),
            ("graya", [gray, alpha]),
        ):
            write_png(out / f"src-{depth}-{name}.png", channels, depth)


if __name__ == "__main__":
    main()
