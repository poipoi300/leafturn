"""Generate two tiny comics from original geometric page art (CC0-1.0)."""

import struct
import warnings
import zipfile
import zlib
from pathlib import Path

WIDTH, HEIGHT = 400, 560


def chunk(kind: bytes, data: bytes) -> bytes:
    payload = kind + data
    return struct.pack(">I", len(data)) + payload + struct.pack(">I", zlib.crc32(payload))


def page(paper: bytes, ink: bytes, accent: bytes, bars: int) -> bytes:
    colors = (paper, ink, accent)
    rows = bytearray()
    for y in range(HEIGHT):
        rows.append(0)
        for x in range(WIDTH):
            color = 0
            if 24 <= x < 376 and (24 <= y < 28 or 532 <= y < 536):
                color = 1
            if 24 <= x < 376 and 84 <= y < 420:
                color = 1 + ((x // 44 + (y - 84) // 42) % 2)
            if 48 <= y < 64 and 24 <= x < 24 + 32 * bars and (x - 24) % 32 < 24:
                color = 1
            if 455 <= y < 488 and 24 <= x < 24 + 32 * bars and (x - 24) % 32 < 24:
                color = 2
            rows.extend(colors[color])
    return (
        b"\x89PNG\r\n\x1a\n"
        + chunk(b"IHDR", struct.pack(">IIBBBBB", WIDTH, HEIGHT, 8, 2, 0, 0, 0))
        + chunk(b"IDAT", zlib.compress(rows))
        + chunk(b"IEND", b"")
    )


def vint(number: int) -> bytes:
    output = bytearray()
    while number >= 128:
        output.append((number & 127) | 128)
        number >>= 7
    output.append(number)
    return bytes(output)


def rar_block(header: bytes, data: bytes = b"") -> bytes:
    checked_header = vint(len(header)) + header
    return struct.pack("<I", zlib.crc32(checked_header)) + checked_header + data


def rar_file(name: str, data: bytes) -> bytes:
    encoded_name = name.encode()
    header = (
        b"\x02\x02"  # file header with a data area
        + vint(len(data))
        + b"\x04"  # file CRC32 is present
        + vint(len(data))
        + vint(0o100644)
        + struct.pack("<I", zlib.crc32(data))
        + b"\x00\x01"  # stored, Unix
        + vint(len(encoded_name))
        + encoded_name
    )
    return rar_block(header, data)


def main() -> None:
    directory = Path(__file__).parent
    pages = [
        page(bytes.fromhex("ffedca"), bytes.fromhex("1b4447"), bytes.fromhex("d4714d"), 1),
        page(bytes.fromhex("d9e9ef"), bytes.fromhex("263c68"), bytes.fromhex("9ba68b"), 2),
        page(bytes.fromhex("eddccf"), bytes.fromhex("43224d"), bytes.fromhex("d086ac"), 3),
    ]
    # Deliberately different from filename sort, with an exact duplicate.
    entries = [
        ("page 10.png", pages[0]),
        ("notes.txt", b"Leafturn generated fixture\n"),
        ("chapter/page 2.PNG", pages[1]),
        ("page 10.png", pages[2]),
    ]
    with zipfile.ZipFile(directory / "sample.cbz", "w") as archive:
        with warnings.catch_warnings():
            warnings.filterwarnings("ignore", message="Duplicate name:")
            for name, data in entries:
                member = zipfile.ZipInfo(name)
                archive.writestr(member, data, compress_type=zipfile.ZIP_DEFLATED)
    # Stored RAR5 blocks per https://www.rarlab.com/technote.htm.
    rar = (
        b"Rar!\x1a\x07\x01\x00"
        + rar_block(b"\x01\x00\x00")
        + b"".join(rar_file(name, data) for name, data in entries)
        + rar_block(b"\x05\x00\x00")
    )
    (directory / "sample.cbr").write_bytes(rar)


if __name__ == "__main__":
    main()
