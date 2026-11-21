#!/usr/bin/env python3
"""Writes the tiled TIFF of the atlas budget measurements: 8-bit RGB, little
endian, uncompressed, with the coordinate-derived pixels of
fixtures/large-stills/tiled_tiff.rs.

usage: make-tiff.py WIDTH HEIGHT TILE OUT.tif (needs numpy)
"""
import struct, sys
import numpy as np
w, h, tile, out = int(sys.argv[1]), int(sys.argv[2]), int(sys.argv[3]), sys.argv[4]
cols = -(-w // tile); rows = -(-h // tile); tiles = cols * rows
ENTRIES = 12
bits = 8 + 2 + ENTRIES * 12 + 4
offsets = bits + 6
counts = offsets + tiles * 4
data = counts + tiles * 4
tb = tile * tile * 3
head = bytearray(b"II\x2a\0\x08\0\0\0")
head += struct.pack("<H", ENTRIES)
for tag, kind, count, value in [(256,4,1,w),(257,4,1,h),(258,3,3,bits),(259,3,1,1),(262,3,1,2),(274,3,1,1),(277,3,1,3),(284,3,1,1),(322,4,1,tile),(323,4,1,tile),(324,4,tiles,offsets),(325,4,tiles,counts)]:
    head += struct.pack("<HHII", tag, kind, count, value)
head += b"\0\0\0\0" + bytes([8,0,8,0,8,0])
for i in range(tiles): head += struct.pack("<I", data + i * tb)
for i in range(tiles): head += struct.pack("<I", tb)
assert len(head) == data, (len(head), data)
xs = np.arange(tile, dtype=np.uint32)
with open(out, "wb") as f:
    f.write(head)
    for r in range(rows):
        y = (r * tile + np.arange(tile, dtype=np.uint32))[:, None]
        for c in range(cols):
            x = (c * tile + xs)[None, :]
            px = np.empty((tile, tile, 3), np.uint8)
            px[..., 0] = (x % 251); px[..., 1] = (y % 239); px[..., 2] = ((x ^ y) % 227)
            f.write(px.tobytes())
print(out, (data + tiles * tb) / 2**30, "GiB")
