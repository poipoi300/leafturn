# Kill test fixtures

The archive payloads and geometric page artwork are original and dedicated to
the public domain under [CC0 1.0](https://creativecommons.org/publicdomain/zero/1.0/).
The generator is available under the repository's MIT OR Apache-2.0 terms.
Run `python3 fixtures/kill-test/generate.py` to regenerate both archives
with only Python's standard library. The CBR uses stored
[RAR5 blocks](https://www.rarlab.com/technote.htm).

Both archives have the same stored order. The text file is ignored, and the
duplicate image name refers to two distinct pages.

| Entry | Displayed page | Paper color |
| --- | --- | --- |
| `page 10.png` | 1 | Cream |
| `notes.txt` | — | — |
| `chapter/page 2.PNG` | 2 | Blue |
| `page 10.png` | 3 | Pink |
