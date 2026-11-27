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
