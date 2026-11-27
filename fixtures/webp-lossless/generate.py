"""Generate lossless WebPs that libwebp encodes with its transforms, colour
caches and entropy images, and a lossy one with lossless alpha. Requires
Pillow with WebP support."""

from pathlib import Path

from PIL import Image


def texture(width, height, seed, alpha=False):
    """Gradients under deterministic noise, which libwebp predicts and
    decorrelates; with `alpha`, a diagonal alpha ramp."""
    state = seed
    pixels = []
    for y in range(height):
        for x in range(width):
            state = (state * 1103515245 + 12345) & 0x7FFFFFFF
            noise = state >> 27
            pixel = (
                (x * 255 // width + noise) & 255,
                (y * 255 // height) & 255,
                ((x + y) * 4 + noise) & 255,
            )
            if alpha:
                pixel += ((x + y) * 255 // (width + height),)
            pixels.append(pixel)
    image = Image.new("RGBA" if alpha else "RGB", (width, height))
    image.putdata(pixels)
    return image


def palette(width, height, colours, seed):
    """Deterministic noise over `colours` distinct colours, which libwebp
    indexes."""
    state = seed
    pixels = []
    for _ in range(width * height):
        state = (state * 1103515245 + 12345) & 0x7FFFFFFF
        index = (state >> 16) % colours
        pixels.append(((index * 53) & 255, (index * 97) & 255, (index * 31 + 7) & 255))
    image = Image.new("RGB", (width, height))
    image.putdata(pixels)
    return image


def mosaic(size):
    """Quadrants of texture, three-colour noise, flat colour and turned
    texture, whose unlike statistics libwebp codes with separate groups."""
    image = Image.new("RGB", (size, size), (40, 90, 160))
    half = size // 2
    image.paste(texture(half, half, 7), (0, 0))
    image.paste(palette(half, half, 3, 5), (half, 0))
    image.paste(texture(half, half, 11).rotate(90), (half, half))
    return image


def generate(directory):
    files = {
        "texture.webp": (texture(96, 64, 1), dict(quality=100, method=6)),
        "texture-fast.webp": (texture(96, 64, 1), dict(quality=0, method=0)),
        "alpha.webp": (texture(64, 48, 3, alpha=True), dict(quality=75, method=4, exact=True)),
        "four-colours.webp": (palette(50, 30, 4, 2), dict(quality=100, method=6)),
        "many-colours.webp": (palette(40, 40, 200, 4), dict(quality=100, method=6)),
        "mosaic.webp": (mosaic(256), dict(quality=100, method=6)),
    }
    for name, (image, options) in files.items():
        image.save(directory / name, format="WEBP", lossless=True, **options)
    # Lossy colour beside alpha, which libwebp compresses losslessly.
    texture(512, 384, 5, alpha=True).save(
        directory / "lossy-alpha.webp",
        format="WEBP",
        lossless=False,
        quality=10,
        method=4,
        alpha_quality=100,
    )


if __name__ == "__main__":
    generate(Path(__file__).parent)
