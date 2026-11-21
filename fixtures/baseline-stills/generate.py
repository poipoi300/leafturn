"""Generate the reader's CC0 baseline pages. Requires Pillow with WebP support."""

from io import BytesIO
from pathlib import Path
from zipfile import ZipFile, ZipInfo

from PIL import Image


def encode(image, format, **options):
    stream = BytesIO()
    image.save(stream, format=format, **options)
    return stream.getvalue()


def generate(path):
    # Two saturated panels expose axis swaps, channel swaps and frame choice.
    page = Image.new("RGB", (16, 8), "red")
    page.paste("blue", (8, 0, 16, 8))
    next_frame = Image.new("RGB", page.size, "green")
    exif = Image.Exif()
    exif[274] = 6  # 90 degrees clockwise
    animation = dict(save_all=True, append_images=[next_frame], duration=100, loop=0)
    gif = bytearray(encode(page, "GIF", **animation))
    gif[12] = 113  # GIF89a pixel width / height = (113 + 15) / 64
    png = encode(page, "PNG", dpi=(72, 144))
    pages = {
        "turn.jpg": encode(page, "JPEG", quality=100, subsampling=0, exif=exif),
        "wide.png": png,
        "first.gif": gif,
        "page.bmp": encode(page, "BMP"),
        "turn.tiff": encode(page, "TIFF", tiffinfo={274: 6}),
        "page.webp": encode(page, "WEBP", lossless=True),
        "page.ico": encode(page.convert("RGBA"), "ICO", sizes=[page.size]),
        "page.dds": encode(page, "DDS", pixel_format="DXT1"),
        "page.qoi": encode(page, "QOI"),
        "animated.webp": encode(page, "WEBP", lossless=True, **animation),
        "custom.scan": png,
        "broken.png": png[:12],
        "recovery.png": png,
    }
    with ZipFile(path, "w") as archive:
        for name, data in pages.items():
            archive.writestr(ZipInfo(name), data)


if __name__ == "__main__":
    generate(Path(__file__).with_name("pages.cbz"))
