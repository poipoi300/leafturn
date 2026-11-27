"""Generate progressive JPEGs whose blocks pad a one-pixel edge to their
tallest or widest sampling, for the SVG raster memory test. Requires Pillow
and libjpeg-turbo's `cjpeg`, which samples luma 2 × 4 and 4 × 2 where
Pillow offers no such option."""

import subprocess
import tempfile
from pathlib import Path

from PIL import Image

HERE = Path(__file__).parent
COLOUR = (40, 120, 200)


def cjpeg(size, sampling, out):
    """A flat image of `size`, sampled and encoded progressively by cjpeg."""
    with tempfile.TemporaryDirectory() as scratch:
        source = Path(scratch) / "source.ppm"
        Image.new("RGB", size, COLOUR).save(source)
        encoded = subprocess.run(
            ["cjpeg", "-sample", sampling, "-progressive", str(source)],
            check=True,
            capture_output=True,
        ).stdout
    (HERE / out).write_bytes(encoded)


def main():
    cjpeg((16384, 1), "2x4,1x1,1x1", "wide-progressive.jpg")
    cjpeg((1, 16384), "4x2,1x1,1x1", "tall-progressive.jpg")
    Image.new("CMYK", (1, 16384), (10, 80, 160, 20)).save(
        HERE / "tall-cmyk.jpg", "JPEG", progressive=True
    )


if __name__ == "__main__":
    main()
