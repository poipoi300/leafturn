# HEIF working set (#380)

The HEIF provider tells the host how much memory a decode holds besides its
output frame (`Description::peak_working_set`), and the host refuses a decode
whose working set passes its 128 MiB workspace. This page records how the
provider's table in `providers/lt-heif/src/provider.rs` was measured. Every
number is bytes a pixel of a 4032x3024 image (12.19 Mpx) and was measured as
described below.

## What the table counts

The working set of a decode is `pixels x table + 5 x item data`, where item
data is the bytes the file's `iloc` box places for its items. The table is
keyed by libheif version, output depth, coded planes and alpha:

| Planes | 8-bit output, 1.23+ | 16-bit output, 1.23+ | 8-bit output, before 1.23 | 16-bit output, before 1.23 |
| --- | --- | --- | --- | --- |
| monochrome | 6 / 8 | 12 / 18 | 11 / 12 | 24 / 30 |
| 4:2:0 | 7 / 9 | 10 / 17 | 10 / 11 | 22 / 28 |
| 4:2:2 | 10 / 13 | 17 / 26 | 11 / 13 | 23 / 29 |
| 4:4:4 | 11 / 13 | 21 / 25 | 11 / 13 | 25 / 29 |

Each cell is opaque / alpha. An 8-bit image decodes to 8-bit RGBA. A deeper
one decodes to 16-bit RGB when opaque, the provider filling alpha, and to
16-bit RGBA otherwise. Planes libheif can't name (an overlay) or reports as
RGB count as the column's largest entry.

Each entry is the largest peak measured on an image whose coded data is at most
0.12 bytes a pixel ("flat" below), plus a quarter byte, rounded up. The
"1.23+" columns come from libheif 1.23.7. The "before 1.23" columns take the
larger of 1.17.6 and 1.23.7, since 1.18 to 1.22 were not measured. 1.23.0 to
1.23.6 are assumed to match 1.23.1 and 1.23.7, which agree. 1.17 is the oldest
libheif the crate builds against, and Ubuntu 24.04, where CI runs, ships
1.17.6. AVIF items count like HEVC ones; no AVIF decode was measured.

Busier images peak higher, because libheif and libde265 hold copies of the
coded data. From a flat image to a busy one, the peak grew by up to 4.5 times
the extra coded bytes a pixel (1.17.6 harness, 10-bit 4:2:0 at quality 95).
The item data stands in for the coded bytes, and five copies of it keep every
reading below under the declared working set. Counting the items rather than
the whole file leaves out bytes no decode reads, such as a motion photo's
video. The whole file's length is counted instead when the `iloc` box is
missing, malformed or over 64 KiB, when there is more than one `meta` or
`iloc` box, or when a box can't be read: libheif might then decode items
the scan did not count.

## Method

The figure for a decode is the growth of the peak resident set it causes:
`VmHWM` after the decode minus `VmRSS` before, once `5` is written to
`/proc/self/clear_refs` to reset the peak. The decoded image is still held
when `VmHWM` is read. Two programs measured it, and the table takes the larger.

- **Harness**: [`peak.c`](peak.c), a fresh process that reads the file and
  calls `heif_decode_image` once on its main thread:
  `cc -O2 -o peak peak.c $(pkg-config --cflags --libs libheif)`, then
  `./peak image.heic rgb16`. Each reading is the largest of 3 to 5 runs. Runs
  spread by under 0.3 bytes a pixel.
- **Provider**: the child mode of
  `providers/lt-heif/tests/integration/working_set.rs`. It decodes the two small
  fixtures first, then decodes the named file through `HeifSession::decode`
  on the test thread, into a sink that keeps nothing, and prints the declared
  and measured bytes:
  `LT_HEIF_MEASURE=/abs/image.heic <integration test binary> --exact working_set::twelve_megapixel_decodes_hold_no_more_than_declared --nocapture --test-threads=1`.
  Each reading is the largest of 3 runs.

The two disagree by over 6 bytes a pixel on the same file, in either
direction. A decode on a thread after others reuses or misses freed memory
differently from a first decode in a fresh process. The worker decodes page
after page, so neither alone stands for it.

The sources are [`sources.py`](sources.py)'s gradients, `flat` or `busy`
(1% noise), at 4032x3024:
`uv run --no-project --with numpy python sources.py OUT flat`. heif-enc 1.23.7
with x265 4.4 encodes them at quality 80 unless noted:

```sh
x265='-p x265:pools=none -p x265:frame-threads=1'
heif-enc -q 80 $x265 -p chroma=420 -o 8-420.heic src-8-rgb.png
heif-enc -q 80 $x265 -p chroma=420 -o 8-420a.heic src-8-rgba.png
heif-enc -q 80 $x265 -o 8-mono.heic src-8-gray.png
heif-enc -q 80 $x265 -o 8-monoa.heic src-8-graya.png
heif-enc -q 80 $x265 -b 10 -p chroma=444 -o 10-444a.heic src-16-rgba.png
heif-enc -q 80 $x265 -b 10 -p chroma=420 --cut-tiles 512 -o g10-420a.heic src-16-rgba.png
```

and likewise for each depth (`-b 10` for the 16-bit sources), planes
(`chroma=420`, `422`, `444`) and alpha.

Machine: Arch Linux, kernel 7.3.8, glibc 2.44, transparent huge pages set to
`always`. Turning them off for the process (`PEAK_NO_THP=1`) changed no
reading by more than 0.1. libheif 1.23.7 is the Arch package. libheif 1.17.6
was built from the upstream tarball (SHA-256
`8390baf4913eda0a183e132cec62b875fb2ef507ced5ddddc98dfd2f17780aee`),
decoder-only with libde265 built in:

```sh
cmake ../libheif-1.17.6 -DCMAKE_BUILD_TYPE=Release -DWITH_LIBDE265=ON \
  -DWITH_LIBDE265_PLUGIN=OFF -DWITH_X265=OFF -DWITH_AOM_DECODER=OFF \
  -DWITH_AOM_ENCODER=OFF -DWITH_DAV1D=OFF -DWITH_RAV1E=OFF -DWITH_SvtEnc=OFF \
  -DWITH_JPEG_DECODER=OFF -DWITH_JPEG_ENCODER=OFF -DWITH_OpenJPEG_DECODER=OFF \
  -DWITH_OpenJPEG_ENCODER=OFF -DWITH_KVAZAAR=OFF -DWITH_FFMPEG_DECODER=OFF \
  -DWITH_EXAMPLES=OFF -DWITH_GDK_PIXBUF=OFF -DBUILD_TESTING=OFF \
  -DENABLE_PLUGIN_LOADING=OFF -DWITH_LIBSHARPYUV=OFF -DWITH_UNCOMPRESSED_CODEC=OFF
```

Both used libde265 1.1.3, built in. Ubuntu 24.04 pairs libheif 1.17.6 with
libde265 1.0.15, loaded as a plugin (`libheif-plugin-libde265`). To cover that
pairing, libde265 1.0.15 (upstream tarball, SHA-256
`00251986c29d34d3af7117ed05874950c875dd9292d016be29d3b3762666511d`) was built
and libheif 1.17.6 rebuilt against it, with libde265 still built in. libheif
1.23.1, the copy `libheif-sys` vendors, was built the same way as a second
1.23 reading. The provider was built against each through `PKG_CONFIG_PATH`
and run with `LD_LIBRARY_PATH`.

## Readings

Flat / busy (quality 80), in the output the provider asks for. Coded is the
file's bytes a pixel; its item data is smaller by the metadata, under 0.001
bytes a pixel.

| Image | Output | Coded, flat / busy | 1.23.7 harness | 1.23.7 provider | 1.17.6 harness | 1.17.6 provider |
| --- | --- | --- | --- | --- | --- | --- |
| 8-bit monochrome | RGBA8 | 0.02 / 0.49 | 5.41 / 6.10 | 5.37 / 5.84 | 9.81 / 10.54 | 9.71 / 10.41 |
| 8-bit monochrome + alpha | RGBA8 | 0.07 / 0.97 | 6.52 / 7.71 | 7.57 / 8.32 | 10.87 / 11.06 | 10.70 / 10.95 |
| 8-bit 4:2:0 | RGBA8 | 0.06 / 0.52 | 5.97 / 7.18 | 5.98 / 6.89 | 8.98 / 10.61 | 9.03 / 10.46 |
| 8-bit 4:2:0 + alpha | RGBA8 | 0.11 / 1.00 | 7.03 / 8.09 | 8.09 / 8.94 | 10.08 / 11.08 | 9.03 / 10.98 |
| 8-bit 4:2:2 | RGBA8 | 0.07 / 0.55 | 9.67 / 10.08 | 9.48 / 9.92 | 9.76 / 10.20 | 9.49 / 10.05 |
| 8-bit 4:2:2 + alpha | RGBA8 | 0.12 / 1.03 | 11.60 / 13.13 | 12.42 / 13.41 | 10.62 / 10.73 | 10.54 / 10.57 |
| 8-bit 4:4:4 | RGBA8 | 0.07 / 0.52 | 10.65 / 11.10 | 10.50 / 10.92 | 10.69 / 11.63 | 10.49 / 11.44 |
| 8-bit 4:4:4 + alpha | RGBA8 | 0.12 / 0.99 | 12.69 / 13.59 | 12.57 / 14.37 | 10.64 / 11.09 | 10.48 / 11.03 |
| 10-bit monochrome | RGB16 | 0.01 / 0.48 | 11.31 / 12.05 | 11.32 / 11.82 | 23.29 / 24.51 | 23.39 / 24.30 |
| 10-bit monochrome + alpha | RGBA16 | 0.02 / 0.95 | 17.32 / 18.61 | 17.57 / 19.05 | 29.23 / 28.07 | 27.36 / 27.94 |
| 10-bit 4:2:0 | RGB16 | 0.02 / 0.48 | 9.41 / 10.14 | 9.46 / 9.86 | 21.32 / 22.56 | 21.50 / 22.35 |
| 10-bit 4:2:0 + alpha | RGBA16 | 0.03 / 0.95 | 15.84 / 17.64 | 13.46 / 17.29 | 27.43 / 28.09 | 25.47 / 27.95 |
| 10-bit 4:2:2 | RGB16 | 0.02 / 0.49 | 16.39 / 17.07 | 16.44 / 16.89 | 22.32 / 23.54 | 22.41 / 23.37 |
| 10-bit 4:2:2 + alpha | RGBA16 | 0.04 / 0.96 | 22.39 / 23.66 | 25.30 / 25.34 | 28.29 / 29.10 | 28.43 / 28.93 |
| 10-bit 4:4:4 | RGB16 | 0.02 / 0.49 | 18.35 / 19.04 | 20.48 / 20.89 | 18.30 / 19.56 | 24.48 / 25.40 |
| 10-bit 4:4:4 + alpha | RGBA16 | 0.03 / 0.96 | 24.37 / 25.65 | 24.50 / 26.36 | 28.29 / 29.07 | 28.44 / 28.96 |

More coded data, busy sources at other qualities (`-L` is lossless):

| Image | Output | Coded | 1.23.7 harness | 1.23.7 provider | 1.17.6 harness | 1.17.6 provider |
| --- | --- | --- | --- | --- | --- | --- |
| 8-bit 4:2:0, q50 | RGBA8 | 0.13 | 6.29 | 5.98 | not measured | 9.17 |
| 8-bit 4:2:0, q95 | RGBA8 | 0.60 | 7.26 | 6.98 | 10.77 | 10.56 |
| 10-bit 4:2:0, q50 | RGB16 | 0.14 | 9.80 | 9.53 | 21.85 | 21.68 |
| 10-bit 4:2:0, q95 | RGB16 | 0.55 | 11.21 | 10.95 | 23.69 | 23.52 |
| 10-bit 4:2:0 + alpha, q50 | RGBA16 | 0.26 | 16.16 | 15.86 | not measured | 27.61 |
| 10-bit 4:2:0 + alpha, q95 | RGBA16 | 1.12 | 18.27 | 17.52 | 29.65 | 27.53 |
| 10-bit 4:4:4 + alpha, q50 | RGBA16 | 0.26 | 24.73 | 24.86 | not measured | 28.68 |
| 10-bit 4:4:4 + alpha, q95 | RGBA16 | 1.13 | 25.79 | 29.44 | 29.15 | 29.01 |
| 10-bit 4:4:4 + alpha, `-L` | RGBA16 | 2.90 | 35.52 | 31.31 | fails to decode | fails to decode |

The second pairings, flat / busy (quality 80) where both were measured and
flat alone otherwise, then busy sources at quality 95 and lossless. The files
are those of the tables above, with the coded sizes given there. Every reading stays under the table
for its version plus five copies of its item data. The lossless image fails
to decode on 1.23.1, as on 1.17.6 with libde265 1.1.3:

| Image | Output | 1.23.1 harness | 1.23.1 provider | 1.17.6 + 1.0.15 harness | 1.17.6 + 1.0.15 provider |
| --- | --- | --- | --- | --- | --- |
| 8-bit monochrome | RGBA8 | 5.39 | 5.43 | 9.54 | 9.47 |
| 8-bit monochrome + alpha | RGBA8 | 6.49 | 7.67 | 10.64 | 10.45 |
| 8-bit 4:2:0 | RGBA8 | 5.99 / 7.20 | 6.08 / 6.94 | 8.70 / 10.62 | 8.71 / 10.47 |
| 8-bit 4:2:0 + alpha | RGBA8 | 7.05 / 8.13 | 8.22 / 8.84 | 9.71 / 11.16 | 8.75 / 10.97 |
| 8-bit 4:2:2 | RGBA8 | 9.71 | 9.56 | 9.47 | 9.26 |
| 8-bit 4:2:2 + alpha | RGBA8 | 11.64 | 12.44 | 10.50 | 10.31 |
| 8-bit 4:4:4 | RGBA8 | 10.70 | 10.58 | 10.47 | 10.24 |
| 8-bit 4:4:4 + alpha | RGBA8 | 12.66 / 13.68 | 12.69 / 14.38 | 11.45 / 11.12 | 11.25 / 10.94 |
| 10-bit monochrome | RGB16 | 11.33 | 11.49 | 23.06 | 23.11 |
| 10-bit monochrome + alpha | RGBA16 | 17.33 | 17.45 | 29.04 | 29.15 |
| 10-bit 4:2:0 | RGB16 | 9.38 / 10.16 | 9.57 / 9.88 | 21.03 / 22.53 | 21.12 / 22.36 |
| 10-bit 4:2:0 + alpha | RGBA16 | 15.64 / 17.46 | 13.47 / 17.31 | 27.06 / 28.09 | 25.16 / 27.90 |
| 10-bit 4:2:2 | RGB16 | 16.36 | 16.53 | 22.12 | 22.20 |
| 10-bit 4:2:2 + alpha | RGBA16 | 22.30 | 25.32 | 28.08 | 28.19 |
| 10-bit 4:4:4 | RGB16 | 18.34 / 19.09 | 20.55 / 20.89 | 18.04 / 19.55 | 24.24 / 25.36 |
| 10-bit 4:4:4 + alpha | RGBA16 | 24.33 / 25.62 | 24.58 / 26.29 | 28.08 / 29.05 | 28.21 / 28.86 |
| 8-bit 4:2:0, q95 | RGBA8 | 7.28 | 6.99 | 10.76 | 10.68 |
| 10-bit 4:2:0, q95 | RGB16 | 11.23 | 10.95 | 23.68 | 23.50 |
| 10-bit 4:2:0 + alpha, q95 | RGBA16 | 18.27 | 17.53 | 29.66 | 27.51 |
| 10-bit 4:4:4 + alpha, q95 | RGBA16 | 25.83 | 29.37 | 29.18 | 28.94 |
| 10-bit 4:4:4 + alpha, `-L` | RGBA16 | fails to decode | fails to decode | 32.25 | 30.77 |

Grids of 512x512 tiles (`--cut-tiles 512`) peaked no higher than the same
image coded whole, within the spread of runs:

| Image | Output | Coded, flat / busy | 1.23.7 harness | 1.23.7 provider | 1.17.6 harness | 1.17.6 provider |
| --- | --- | --- | --- | --- | --- | --- |
| 8-bit 4:2:0 + alpha, grid | RGBA8 | 0.11 / 1.01 | 6.83 / 7.95 | 7.59 / 8.46 | 8.01 / 8.05 | 9.14 / 8.11 |
| 10-bit 4:2:0 + alpha, grid | RGBA16 | 0.04 / 0.96 | 13.23 / 14.51 | 13.22 / 14.94 | 24.06 / 24.17 | 24.65 / 24.55 |

## Other outputs

These are for choosing how to show deep images too large to decode whole,
which the provider does not do yet. Harness, busy unless marked flat:

| Image | 8-bit RGBA, 1.23.7 | 8-bit RGBA, 1.17.6 | Native planes, 1.23.7 |
| --- | --- | --- | --- |
| 10-bit monochrome | 8.08 (flat 7.37) | 16.51 (flat 15.23) | not measured |
| 10-bit 4:2:0 | 9.33 (flat 8.83) | 14.51 (flat 13.28) | 7.54 |
| 10-bit 4:2:0 + alpha | 14.20 (flat 12.50) | 17.07 (flat 16.24) | 9.56 |
| 10-bit 4:2:2 | 14.11 (flat 13.38) | 15.53 (flat 14.38) | 9.57 |
| 10-bit 4:2:2 + alpha | 19.59 (flat 18.38) | 17.08 (flat 16.30) | not measured |
| 10-bit 4:4:4 | 16.07 (flat 15.38) | 17.53 (flat 16.30) | 13.60 |
| 10-bit 4:4:4 + alpha | 21.60 (flat 20.32) | 18.06 (flat 17.31) | 13.52 |
| 10-bit 4:2:0, grid | 9.09 | not measured | 4.05 |
| 10-bit 4:2:0 + alpha, grid | 13.15 (flat 11.62) | 16.20 (flat 16.12) | 6.98 |

"Native planes" asks libheif for the image's own YCbCr planes, with no RGB
conversion. libheif decodes an image's alpha with its colour whatever output
is asked, so 8-bit RGB without alpha (10.93 for busy 10-bit 4:2:0 with alpha)
does not skip it. Neither `convert_hdr_to_8bit` nor planar RGB output lowered
any peak.
