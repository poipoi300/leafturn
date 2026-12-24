# 7z fixtures

These archives contain a `chapter` directory, an empty `notes.txt`, and two
CC0 images from [the PNG fixtures](../../../../providers/lt-png/tests/fixtures/README.md).
Copy `rgba-64-adam7.png` to `chapter/頁2.png` and `rgba-41-adam7.png` to
`page 10.png`, then create an empty `notes.txt`. The tests use the archive
order reported by `7z l -slt`.

The archives were generated with 7-Zip 26.06. To reproduce the other archives,
replace the output name and method options in this command with the values
from the table.

```sh
7z a -t7z -mmt=1 -mtm=off -mtc=off -mta=off -m0=LZMA2 -ms=off pages.7z chapter notes.txt 'page 10.png'
```

| Archive | Options |
| --- | --- |
| `pages.7z` | `-m0=LZMA2 -ms=off` |
| `solid.cb7` | `-m0=LZMA -ms=on` |
| `stored.7z` | `-m0=Copy -ms=off` |
| `ppmd.7z` | `-m0=PPMd -ms=off` |
| `ppmd-large-model.7z` | `-m0=PPMd -ms=off -mhc=off` and the model size edit below |
| `bzip2-solid.7z` | `-m0=BZip2 -ms=on` |
| `deflate.7z` | `-m0=Deflate -ms=off` |
| `bcj-lzma2.7z` | `-m0=BCJ -m1=LZMA2 -ms=off` |
| `delta-lzma2-solid.7z` | `-m0=Delta:4 -m1=LZMA2 -ms=on` |
| `encrypted-data.7z` | `-m0=LZMA2 -pfixture -mhe=off` |
| `encrypted-header.7z` | `-m0=LZMA2 -pfixture -mhe=on` |

### Solid cursor fixtures

`lzma2-solid-blocks.7z` contains two LZMA2 blocks with three synthetic
members each. In an empty directory, run the following with 7-Zip 26.06.

```sh
python3 - <<'PY'
from pathlib import Path

for i in range(6):
    path = Path(f"page-{i}.txt")
    path.write_bytes(f"Leafturn solid member {i}.\n".encode() * 100)
    path.chmod(0o644)
PY
7z a -t7z -mmt=1 -mtm=off -mtc=off -mta=off -mhc=off -m0=LZMA2 -ms=3f \
  lzma2-solid-blocks.7z 'page-*.txt'
```

`copy-solid.7z` uses one Copy block with three seven-byte members and
checksums on the block and each member. Generate it with Python.

```python
from pathlib import Path
from zlib import crc32

def crc(content):
    return crc32(content).to_bytes(4, "little")

members = [f"page-{i}\n".encode() for i in range(3)]
data = b"".join(members)
names = b"\0" + "".join(f"page-{i}.txt\0" for i in range(3)).encode("utf-16-le")
# PackInfo and UnpackInfo for one stored stream with a block CRC.
header = bytes([1, 4, 6, 0, 1, 9, len(data), 0, 7, 11, 1, 0, 1, 1, 0, 12, len(data), 10, 1])
# SubStreamsInfo for three members followed by FilesInfo.
header += crc(data) + bytes([0, 8, 13, 3, 9, len(members[0]), len(members[1]), 10, 1])
header += b"".join(map(crc, members)) + bytes([0, 0, 5, 3, 17, len(names)]) + names + bytes([0, 0])
start = len(data).to_bytes(8, "little") + len(header).to_bytes(8, "little") + crc(header)
Path("copy-solid.7z").write_bytes(b"7z\xbc\xaf\x27\x1c\x00\x04" + crc(start) + start + data + header)
```

`cursor-cancel.7z` packs 128 KiB of zeroes (`a.bin`) and two bytes (`b.bin`)
into one LZMA2 block. The first packed read supplies the entire block, so the
cursor must check cancellation between expanded chunks.

```sh
head -c 131072 /dev/zero > a.bin
printf BC > b.bin
7z a -t7z -mmt=1 -mtm=off -mtc=off -mta=off -mhc=off -m0=LZMA2 -ms=on \
  cursor-cancel.7z a.bin b.bin
```

### Full Spike C fixtures

Generate `solid-1g.7z` and `solid-1g-blocks.7z` into a private directory on
disk. Put the generator's scratch files there too. Each archive expands to
1,074,790,400 bytes. Use an optimized test build so the confined worker runs
under its ordinary call deadline.

```sh
mkdir -p target/spike-c-solid/scratch
export LEAFTURN_SOLID_FIXTURES="$PWD/target/spike-c-solid"
TMPDIR="$LEAFTURN_SOLID_FIXTURES/scratch" cargo run --locked \
  -p lt-spike-c-archives --bin fixtures -- \
  "$LEAFTURN_SOLID_FIXTURES" full solid-1g solid-1g-blocks
CARGO_PROFILE_DEV_OPT_LEVEL=2 cargo test --locked -p lt-archive-worker \
  --bin lt-archive-worker --test integration sevenz::full_solid -- --ignored --nocapture
```

The worker integration test checks ordered names and member CRCs across
restart groups. The cursor test compares expanded bytes, including skipped
members, with a pass that requests only the last member of each group. It also
times the first packed read and the cursor's acknowledgement of cancellation
from a direct source. The ordinary worker tests also cancel after a positive
packed-read sample, check the confined worker's acknowledgement, and retry a
member on the same worker for direct and nested books.

The ordinary alternate-decoder test checks cancellation and retry on native
PPMd, BZip2 and BCJ2/LZMA and the libarchive Delta/LZMA2 fallback. The last
member of the Delta fixture exercises the fallback's packed snapshot, probe
and replay path.

The ignored `cancels_between_confined_checkpoints_in_direct_and_nested_pages`
test takes `LEAFTURN_LONG_SOLID_CB7`. Create a one-block LZMA2 archive with
`01.png`, a 430 MiB zero-filled `02.pad`, and `03.png` in that order, using
any two synthetic PNGs. For example, use `truncate -s 430M 02.pad` and
`7z a -m0=LZMA2:d=256k -ms=on seek.cb7 01.png 02.pad 03.png` in a disposable
directory. Run this test alone with `--ignored --nocapture`. It waits for a
second positive checkpoint, then cancels from a separate thread while the
worker is still draining the preceding data.

### libarchive fallback fixtures

The worker hands Deflate and a filter (BCJ, Delta and similar) beside LZMA2
to libarchive. Deflate and BZip2 take no filter there. `deflate.7z`, `bcj-lzma2.7z` and `delta-lzma2-solid.7z` use the
command above with the options in the table. Each chain's members are
`chapter/頁2.png` and `page 10.png`; the Delta archive is a single solid block.

`bcj2-lzma2.7z` holds only `page 10.png`, with an LZMA2 main stream behind
BCJ2, which neither decoder reads: libarchive buffers every BCJ2 side stream in
full, and the native BCJ2 path accepts only LZMA streams. Run this in an empty
directory that holds only that image.

```sh
7z a -t7z -mmt=1 -mtm=off -mtc=off -mta=off -m0=BCJ2 -m1=LZMA2 -m2=LZMA -m3=LZMA \
  -mb0:1 -mb0s1:2 -mb0s2:3 -ms=off bcj2-lzma2.7z 'page 10.png'
```

`arm64-lzma2.7z` and `arm64-offset-lzma2.7z` each hold `page.bin`, the eight
bytes `leafturn`, behind an ARM64 branch filter and LZMA2. The second sets a
start offset, which libarchive ignores, so the worker does not decode it. Run
this in an empty directory that holds only `page.bin`, once without the offset
and once as shown.

```sh
7z a -t7z -mmt=1 -mtm=off -mtc=off -mta=off -mhc=off -ms=off -m0=ARM64:4096 -m1=LZMA2 arm64-offset-lzma2.7z page.bin
7z a -t7z -mmt=1 -mtm=off -mtc=off -mta=off -mhc=off -ms=off -m0=ARM64 -m1=LZMA2 arm64-lzma2.7z page.bin
```

`bcj-lzma2-large-dictionary.7z` advertises a 128 MiB LZMA2 dictionary in both
blocks. Build `bcj-lzma2-plain.7z` with the `bcj-lzma2.7z` command and
`-mhc=off`, then patch the coder properties and checksums. The compressed data
is identical.

```python
from pathlib import Path
from zlib import crc32

data = bytearray(Path("bcj-lzma2-plain.7z").read_bytes())
header = 32 + int.from_bytes(data[12:20], "little")
coder = bytes.fromhex("21 21 01 00")
assert data[header:].count(coder) == 2
data[header:] = data[header:].replace(coder, bytes.fromhex("21 21 01 1e"))
data[28:32] = crc32(data[header:]).to_bytes(4, "little")
data[8:12] = crc32(data[12:32]).to_bytes(4, "little")
Path("bcj-lzma2-large-dictionary.7z").write_bytes(data)
```

### Optional member codecs

For `ppmd-large-model.7z`, raise both advertised model sizes from 64 KiB to
128 MiB and update the checksums. The packed members are identical.

```python
from pathlib import Path
from zlib import crc32

path = Path("ppmd-large-model.7z")
data = bytearray(path.read_bytes())
header = 32 + int.from_bytes(data[12:20], "little")
coder = bytes.fromhex("23 03 04 01 05 06 00 00 01 00")
assert data[header:].count(coder) == 2
data[header:] = data[header:].replace(coder, coder[:-4] + (128 << 20).to_bytes(4, "little"))
data[28:32] = crc32(data[header:]).to_bytes(4, "little")
data[8:12] = crc32(data[12:32]).to_bytes(4, "little")
path.write_bytes(data)
```

`ppmd-header.7z` and `bzip2-header.7z` each contain one empty `notes.txt`.
They exercise the worker's rejection of these methods in encoded headers.
In an empty directory, generate a plain header and pack it as follows.

```sh
touch notes.txt
chmod 644 notes.txt
7z a -t7z -mmt=1 -mtm=off -mtc=off -mta=off -mhc=off -m0=Copy plain.7z notes.txt
python3 -c 'from pathlib import Path; Path("header.bin").write_bytes(Path("plain.7z").read_bytes()[32:])'
7z a -t7z -mmt=1 -mtm=off -mtc=off -mta=off -mhc=off -m0=PPMd packed.7z header.bin
```

```python
from bz2 import compress
from pathlib import Path
from zlib import crc32

plain = Path("plain.7z").read_bytes()
header = plain[32:]
packed = Path("packed.7z").read_bytes()
end = 32 + int.from_bytes(packed[12:20], "little")
ppmd_coder = bytes.fromhex("23 03 04 01 05 06 00 00 01 00")
assert ppmd_coder in packed[end:]
for name, coder, payload in (
    ("ppmd-header.7z", ppmd_coder, packed[32:end]),
    ("bzip2-header.7z", bytes.fromhex("03 04 02 02"), compress(header)),
):
    assert len(payload) < 128 and len(header) < 128
    streams = bytes([0x17, 6, 0, 1, 9, len(payload), 0, 7, 0x0b, 1, 0, 1])
    streams += coder + bytes([0x0c, len(header), 0, 0])
    start = len(payload).to_bytes(8, "little") + len(streams).to_bytes(8, "little")
    start += crc32(streams).to_bytes(4, "little")
    Path(name).write_bytes(plain[:8] + crc32(start).to_bytes(4, "little") + start + payload + streams)
```

### BCJ2 fixtures

`bcj2-lzma.7z` uses raw LZMA for the BCJ2 main, call, and jump streams and
stores the range-coder stream. Its only member is synthetic test data. In an
empty directory, use 7-Zip 26.06 to generate the archive.

```sh
python3 -c 'from pathlib import Path; Path("page.bin").write_bytes(bytes.fromhex("90 e8 00 00 00 00 90 e9 00 00 00 00") * 32)'
chmod 644 page.bin
7z a -t7z -mmt=1 -mtm=off -mtc=off -mta=off -mhc=off -ms=off \
  -m0=BCJ2 -m1=LZMA -m2=LZMA -m3=LZMA -mb0:1 -mb0s1:2 -mb0s2:3 bcj2-lzma.7z page.bin
```

`bcj2-large-dictionaries.7z` changes each advertised dictionary to 32 MiB
and updates the header checksums. The compressed data is identical.

```python
from pathlib import Path
from zlib import crc32

data = bytearray(Path("bcj2-lzma.7z").read_bytes())
for offset in (0xc5, 0xcf, 0xd9):
    assert data[offset:offset + 4] == (4 << 10).to_bytes(4, "little")
    data[offset:offset + 4] = (32 << 20).to_bytes(4, "little")
header = 32 + int.from_bytes(data[12:20], "little")
data[28:32] = crc32(data[header:]).to_bytes(4, "little")
data[8:12] = crc32(data[12:32]).to_bytes(4, "little")
Path("bcj2-large-dictionaries.7z").write_bytes(data)
```

## TAR and LHA fixtures

The TAR and LHA fixtures use the CC0 PNGs `page 10.png` and
`chapter/page 2.png`. `pages.cbt` stores them in ustar format with epoch
timestamps. The hard and symbolic links between the two regular entries
exercise ordinal stability when the reader skips links.

`pages.lzh` contains the two PNGs as level-0 stored entries (`-lh0-`).
Each entry has the DOS date 2022-01-01, a CRC-16/IBM data checksum, and the
level-0 byte-sum header checksum. A zero byte terminates the archive.

`lh5-pages.lzh` stores `chapter/page 2.png` before `page 10.png` using
`-lh5-` compression. Set both file
mtimes to 2020-01-01 00:00 UTC, then run `TZ=UTC lha ao5q2 lh5-pages.lzh
'page 10.png' 'chapter/page 2.png'` with [LHa for UNIX release-20211125](https://github.com/jca02266/lha/tree/72b97b87a131e88cc95b9068d521f3ecb56af9db).

`lh1-page.lzh` stores 64 copies of the line `Leafturn archive test page.`
in `page.txt`. Set its mtime to 2020-01-01 00:00 UTC and run
`TZ=UTC lha ao1q0 lh1-page.lzh page.txt` with the same tool.

`encoded-names.cbt` is a POSIX PAX archive written by Python's `tarfile`
module in `PAX_FORMAT`. Add `頁10.txt` as UTF-8, `日本語2.txt` as CP932
bytes decoded with UTF-8 `surrogateescape`, and ASCII `end.txt` in that
order. Python writes `hdrcharset=BINARY` for the CP932 name.

`encoded-names.lzh` stores `頁10.txt` as unlabelled UTF-8 in a level-0
header. Its level-2 entries store `日本語2.txt` in filename extension
`0x01` with code page 932 in extension `0x46`, and `表3.txt` in
UTF-16LE filename extension `0x44`. Both level-2 headers use creator
`M`, an epoch timestamp, and a CRC-16/IBM in header extension `0x00`.
Each archive member contains one line of `Leafturn archive test page.`.

## RAR fixtures

These are unmodified archives decoded from libarchive v3.8.1's uuencoded tests.
See [libarchive's license](LICENSE-libarchive).

| Fixture | Upstream input | Contents |
| --- | --- | --- |
| `rar4-encrypted-headers.rar` | [test_read_format_rar_encryption_header.rar.uu](https://github.com/libarchive/libarchive/blob/v3.8.1/libarchive/test/test_read_format_rar_encryption_header.rar.uu) | Two files with encrypted headers |
| `rar4-encrypted-members.rar` | [test_read_format_rar4_encrypted.rar.uu](https://github.com/libarchive/libarchive/blob/v3.8.1/libarchive/test/test_read_format_rar4_encrypted.rar.uu) | Alternating clear and encrypted files |
| `test_read_format_rar_compress_normal.rar` | [test_read_format_rar_compress_normal.rar.uu](https://github.com/libarchive/libarchive/blob/v3.8.1/libarchive/test/test_read_format_rar_compress_normal.rar.uu) | Clear RAR4, method m3, including a link and directories |
| `test_read_format_rar5_multiple_files_solid.rar` | [test_read_format_rar5_multiple_files_solid.rar.uu](https://github.com/libarchive/libarchive/blob/v3.8.1/libarchive/test/test_read_format_rar5_multiple_files_solid.rar.uu) | Four RAR5 members in one solid sequence |

The confined RAR5 cancellation test repeats those four fixture records in a
temporary archive and seeks to the final member. It verifies a worker reply
after earlier members have been skipped, then checks the final member's CRC
on retry. Cancellation can be observed between libarchive skip calls; a
single skip can still decode an entire predecessor inside libarchive.
