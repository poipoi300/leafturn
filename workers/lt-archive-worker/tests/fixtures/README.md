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
| `encrypted-data.7z` | `-m0=LZMA2 -pfixture -mhe=off` |
| `encrypted-header.7z` | `-m0=LZMA2 -pfixture -mhe=on` |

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
