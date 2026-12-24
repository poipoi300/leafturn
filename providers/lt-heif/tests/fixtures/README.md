# HEIF fixtures

`gradient-512.heic` is `conformance::fixtures::pixels(512, 512)` (a gradient
with per-pixel noise and a noisy alpha channel) encoded by `heif-enc` from
libheif 1.23.7 with the x265 plugin:

```sh
heif-enc -q 90 -o gradient-512.heic gradient-512.png
```

The encode is lossy (YCbCr 4:2:0), so tests compare decodes to the source
pixels by PSNR and to each other exactly.

`precision-rotated-10bit.heic` checks colour metadata. Its source is a
64x32 16-bit RGBA PNG whose red and alpha channels step one 10-bit level per
pixel (`(16 * x + y % 16) * 64`) over constant green `682 * 64` and blue
`137 * 64`, carrying `precision-srgb.icc` in `iCCP` and an EXIF orientation
of 6 in `eXIf`:

```python
import struct, zlib
from pathlib import Path
from PIL import ImageCms

def chunk(tag, data):
    return struct.pack(">I", len(data)) + tag + data + struct.pack(">I", zlib.crc32(tag + data))

icc = bytearray(ImageCms.ImageCmsProfile(ImageCms.createProfile("sRGB")).tobytes())
icc[24:36] = struct.pack(">6H", 2020, 1, 1, 0, 0, 0)
exif = bytes.fromhex("49492a0008000000010012010300010000000600000000000000")
rows = b"".join(
    b"\0" + b"".join(struct.pack(">4H", (16 * x + y % 16) * 64, 682 * 64, 137 * 64,
                                  (16 * x + y % 16) * 64) for x in range(64))
    for y in range(32))
Path("precision-srgb.icc").write_bytes(icc)
Path("precision.png").write_bytes(
    b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">2I5B", 64, 32, 16, 6, 0, 0, 0))
    + chunk(b"iCCP", b"sRGB\0\0" + zlib.compress(icc)) + chunk(b"eXIf", exif)
    + chunk(b"IDAT", zlib.compress(rows)) + chunk(b"IEND", b""))
```

`precision-srgb.icc` is the built-in sRGB profile of Little
CMS (Pillow 13.0 `ImageCms.createProfile("sRGB")`, "No copyright, use
freely") with its creation date set to 2020-01-01 so that it is
reproducible. libheif 1.23.7 with x265 4.4 encodes it losslessly at 10 bits,
4:4:4, rotated into an `irot` box:

```sh
heif-enc -L -b 10 --rotate-cw 90 -p chroma=444 -p x265:pools=none \
    -p x265:frame-threads=1 -o precision-rotated-10bit.heic precision.png
```

`heif-enc` resets the EXIF orientation to 1 when it writes `irot`, so the
orientation byte of the Exif item, the value of the only TIFF entry
`12 01 03 00 01 00 00 00 01 00`, is then set back to 6. The file thus
carries two orientations, and a reader must apply `irot` alone.

`levels-4032x3024-10bit.heic` is a 12-megapixel opaque photo for the book's
frame and workspace budgets. Its source is a 16-bit RGB PNG of gray level
512 of 1023, with a 256x64 strip at (64, 64) of four 64-pixel steps of
levels 512 to 515, which 8 bits all round to 128:

```python
import struct, zlib
from pathlib import Path

def chunk(tag, data):
    return struct.pack(">I", len(data)) + tag + data + struct.pack(">I", zlib.crc32(tag + data))

def level(x, y):
    return 512 + (x - 64) // 64 if 64 <= y < 128 and 64 <= x < 320 else 512

rows = b"".join(
    b"\0" + b"".join(struct.pack(">3H", *[level(x, y) * 64] * 3) for x in range(4032))
    for y in range(3024))
Path("levels.png").write_bytes(
    b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">2I5B", 4032, 3024, 16, 2, 0, 0, 0))
    + chunk(b"IDAT", zlib.compress(rows, 9)) + chunk(b"IEND", b""))
```

libheif 1.23.7 with x265 4.4 encodes it lossily at 10 bits, 4:2:0:

```sh
heif-enc -q 95 -b 10 -p chroma=420 -p x265:pools=none \
    -p x265:frame-threads=1 -o levels-4032x3024-10bit.heic levels.png
```

`levels-2560x1920-10bit.heic` is the same at 5 megapixels, small enough to
decode whole on libheif 1.17: the same script with 2560 and 1920 for 4032
and 3024, encoded the same way.

The `flat-4032x3024-*` images are 12-megapixel images of one colour for the
working-set test (`tests/integration/working_set.rs`): 8-bit gray 128 opaque, the same
with alpha 192, and 10-bit gray 512 with alpha 768. Their sources are PNGs
of that one pixel:

```python
import struct, zlib
from pathlib import Path

def chunk(tag, data):
    return struct.pack(">I", len(data)) + tag + data + struct.pack(">I", zlib.crc32(tag + data))

def png(name, depth, samples):
    colour = {3: 2, 4: 6}[len(samples)]
    pixel = struct.pack(f">{len(samples)}{'H' if depth == 16 else 'B'}", *samples)
    Path(name).write_bytes(
        b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">2I5B", 4032, 3024, depth, colour, 0, 0, 0))
        + chunk(b"IDAT", zlib.compress((b"\0" + pixel * 4032) * 3024, 9)) + chunk(b"IEND", b""))

png("flat-8bit.png", 8, (128, 128, 128))
png("flat-8bit-alpha.png", 8, (128, 128, 128, 192))
png("flat-16bit-alpha.png", 16, (512 * 64, 512 * 64, 512 * 64, 768 * 64))
```

libheif 1.23.7 with x265 4.4 encodes them at 4:2:0:

```sh
x265='-p x265:pools=none -p x265:frame-threads=1'
heif-enc -q 95 -p chroma=420 $x265 -o flat-4032x3024-8bit.heic flat-8bit.png
heif-enc -q 95 -p chroma=420 $x265 -o flat-4032x3024-8bit-alpha.heic flat-8bit-alpha.png
heif-enc -q 95 -p chroma=420 $x265 -b 10 -o flat-4032x3024-10bit-alpha.heic flat-16bit-alpha.png
```

Licence: the HEIF files are CC0-1.0 (generated test data).
`precision-srgb.icc` keeps Little CMS's terms: "No copyright, use freely".
