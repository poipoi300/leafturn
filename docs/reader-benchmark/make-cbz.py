# /// script
# requires-python = ">=3.12"
# dependencies = ["pillow==11.3.0"]
# ///
"""Writes the reader benchmark's book: a CBZ of synthetic JPEG comic pages.

usage: uv run --script make-cbz.py OUT.cbz [--pages 200] [--size 1988x3056]
                                   [--quality 90] [--seed 54]

Each page is a light paper tone with panels, ink strokes and a grain, so it
compresses like a scanned page rather than like a flat fill. Members are
stored, as comic archives usually store JPEGs, under fixed timestamps, so the
same arguments and Pillow version give the same bytes. The SHA-256 printed at
the end pins the fixture in the report.
"""

import argparse
import hashlib
import io
import random
import zipfile
from pathlib import Path

from PIL import Image, ImageDraw, ImageFilter

# 2026-01-01, inside ZIP's DOS date range.
STAMP = (2026, 1, 1, 0, 0, 0)


def page(index: int, size: tuple[int, int], seed: int) -> Image.Image:
    """Draws page `index`: panels of tone and strokes over a grain."""
    rng = random.Random(seed * 1_000_003 + index)
    width, height = size
    paper = 236 + rng.randrange(12)
    image = Image.new("L", size, paper)
    draw = ImageDraw.Draw(image)
    margin = width // 20
    rows = rng.randrange(3, 6)
    top = margin
    for row in range(rows):
        bottom = margin + (height - 2 * margin) * (row + 1) // rows
        columns = rng.randrange(1, 4)
        left = margin
        for column in range(columns):
            right = margin + (width - 2 * margin) * (column + 1) // columns
            box = (left + 12, top + 12, right - 12, bottom - 12)
            draw.rectangle(box, fill=rng.randrange(150, 250), outline=0, width=6)
            for _ in range(rng.randrange(20, 60)):
                x0, x1 = sorted(rng.randrange(box[0], box[2]) for _ in range(2))
                y0, y1 = sorted(rng.randrange(box[1], box[3]) for _ in range(2))
                shade = rng.randrange(0, 120)
                if rng.random() < 0.5:
                    draw.line((x0, y0, x1, y1), fill=shade, width=rng.randrange(2, 9))
                else:
                    draw.ellipse((x0, y0, x1, y1), outline=shade, width=rng.randrange(2, 6))
            left = right
        top = bottom
    # A grain at a quarter of the resolution, smoothed up: texture a JPEG
    # must spend bytes on, without the cost of per-pixel noise.
    quarter = (width // 4, height // 4)
    grain = Image.frombytes("L", quarter, rng.randbytes(quarter[0] * quarter[1]))
    grain = grain.filter(ImageFilter.GaussianBlur(0.6)).resize(size, Image.Resampling.BILINEAR)
    image = Image.blend(image, grain, 0.12)
    tint = (rng.randrange(-8, 9), rng.randrange(-8, 9), rng.randrange(-8, 9))
    return Image.merge("RGB", [image.point(lambda v, t=t: max(0, min(255, v + t))) for t in tint])


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("out", type=Path)
    parser.add_argument("--pages", type=int, default=200)
    parser.add_argument("--size", default="1988x3056")
    parser.add_argument("--quality", type=int, default=90)
    parser.add_argument("--seed", type=int, default=54)
    args = parser.parse_args()
    width, height = (int(part) for part in args.size.split("x"))
    args.out.parent.mkdir(parents=True, exist_ok=True)
    total = 0
    with zipfile.ZipFile(args.out, "w", compression=zipfile.ZIP_STORED) as archive:
        for index in range(args.pages):
            buffer = io.BytesIO()
            page(index, (width, height), args.seed).save(
                buffer, "JPEG", quality=args.quality, optimize=False, progressive=False
            )
            info = zipfile.ZipInfo(f"{index + 1:03}.jpg", date_time=STAMP)
            archive.writestr(info, buffer.getvalue())
            total += buffer.tell()
    digest = hashlib.sha256(args.out.read_bytes()).hexdigest()
    print(
        f"{args.out}: {args.pages} pages {width}x{height} q{args.quality} seed {args.seed}, "
        f"{total / args.pages / 2**20:.2f} MiB per page, {args.out.stat().st_size / 2**20:.1f} MiB, "
        f"sha256 {digest}"
    )


if __name__ == "__main__":
    main()
