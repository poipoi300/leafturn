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

# RAR fixtures

These are unmodified archives decoded from libarchive v3.8.1's uuencoded tests.
See [libarchive's license](LICENSE-libarchive).

| Fixture | Upstream input | Contents |
| --- | --- | --- |
| `rar4-encrypted-headers.rar` | [test_read_format_rar_encryption_header.rar.uu](https://github.com/libarchive/libarchive/blob/v3.8.1/libarchive/test/test_read_format_rar_encryption_header.rar.uu) | Two files with encrypted headers |
| `rar4-encrypted-members.rar` | [test_read_format_rar4_encrypted.rar.uu](https://github.com/libarchive/libarchive/blob/v3.8.1/libarchive/test/test_read_format_rar4_encrypted.rar.uu) | Alternating clear and encrypted files |
