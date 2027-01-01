"""Generate a progressive JPEG whose scaled preview needs more decoder memory
than its full decode. Requires Pillow and libjpeg-turbo's `cjpeg`."""

import subprocess
import tempfile
from pathlib import Path

from PIL import Image

HERE = Path(__file__).parent
SIZE = (3859, 2594)
LEFT = (40, 120, 200)
RIGHT = (200, 80, 40)


def main():
    image = Image.new("RGB", SIZE, LEFT)
    image.paste(RIGHT, (SIZE[0] // 2, 0, *SIZE))
    with tempfile.TemporaryDirectory() as scratch:
        source = Path(scratch) / "source.ppm"
        image.save(source)
        encoded = subprocess.run(
            ["cjpeg", "-sample", "1x1,1x1,1x1", "-progressive", str(source)],
            check=True,
            capture_output=True,
        ).stdout
    (HERE / "10mp-444.jpg").write_bytes(encoded)


if __name__ == "__main__":
    main()
