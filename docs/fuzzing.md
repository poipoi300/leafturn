# Fuzzing

Leafturn opens files, archives and worker messages it cannot trust. Each of
those surfaces has a libFuzzer target. The targets call harness functions in a
tested library, so the same checks also run on stable Rust in every CI lane,
replaying the corpus without nightly or sanitizers.

## Layout

| Path | Contents |
| --- | --- |
| `fuzz/harness/` | `lt-fuzz`, one function per target. A workspace member built and tested on stable. |
| `fuzz/fuzz_targets/` | One libFuzzer entry point per harness function. |
| `fuzz/Cargo.toml` | The cargo-fuzz package. The root workspace excludes `fuzz/`, so it builds as its own workspace on nightly. |
| `fuzz/corpus/<target>/` | Checked-in seeds. |
| `fuzz/dict/<target>.dict` | libFuzzer dictionaries for formats built from keywords. |
| `fuzz/oss-fuzz/` | The OSS-Fuzz project files. |

## Targets

Each harness checks more than "no panic". Every target also inherits the
sanitizers, the debug assertions and the overflow checks of the fuzz build.

| Target | Surface | What the harness requires |
| --- | --- | --- |
| `probe_image` | lt-image: probe, open, describe, then full, scaled, region and sampled decodes | Probing is pure. Descriptions pass `checked()`. A decode that succeeds has committed a frame holding exactly its shape's bytes. |
| `probe_png` | lt-png, the same pipeline | The same. |
| `probe_heif` | lt-heif and libheif (Linux, `heif` feature) | The same. |
| `probe_svg` | lt-image's SVG renderer without system fonts, the same pipeline | The same. |
| `probe_animated` | lt-image's GIF, APNG and WebP animations: the same pipeline, then up to 16 frames whole and in order, as the player decodes them | The same, for every frame. An input is accepted only when every frame the host would start decodes. |
| `zip_archive` | lt-provider-zip: the central directory, members and `ZipProvider` | The index stays within its budget. A member never yields more than it declares, and one read to its end matches the declared size. Local and sequential (remote) reads index the same entries. Listings pass `checked()`. |
| `wire_format` | `lt:format` worker frames in both directions | Decoded messages survive a round trip. Replies meet the host's checks. On Linux, the socket transport delivers exactly what the pure decoder found. |
| `wire_stream` | `lt:stream@1` frames | The same, and frames are checked against the arena layout their `Bind` set up. |
| `frame_sink` | `FrameBuf` reserve, write-rows and commit calls from a hostile plugin | The sink agrees with an independent model of the output contract, call for call. |
| `pcm_ring` | The shared PCM ring, the real writer and a hostile worker (Linux) | The writer writes only from a record boundary and never fills the ring past its limit. A read delivers a record from inside the ring and the published bytes, or reports the ring corrupt. Neither side panics. |
| `tile_math` | lt-core pyramids, tile coverage and budgets; lt-raster region sprites; stream frame layouts at sizes up to `u32::MAX` | Pyramid invariants hold. Covering tiles leave no gap and take in nothing extra. Level choices stay in range. Sampled tiles sample inside the source. |
| `raster_thumbnail` | Cached thumbnail JPEGs, read back and re-rendered | Sizes stay within the cap. A render reads back at its fitted size. |
| `settings_toml` | lt-settings `settings.toml` | Parsing is deterministic. Settings that were read are written back unchanged. |
| `keymap_toml` | lt-input `keymap.toml` | The same, for every keymap the writer can spell. |
| `theme_json5` | lt-theme JSON and JSON5 theme sets | Loading is deterministic. The source, reprinted as plain JSON, resolves to the same variants. |
| `neeview_backup` | NeeView backup ZIP import | Staging twice gives the same plan. Applying it a second time changes nothing. |
| `neeview_profile` | NeeView profile save files, in the `@@ name` layout of `fuzz/harness/src/neeview.rs` | The same. |

## Running locally

Install the pinned nightly and cargo-fuzz, then give the fuzz workspace the
main lockfile. `fuzz/.gitignore` ignores the copy.

```sh
rustup toolchain install nightly-2026-11-26 --profile minimal
cargo +nightly-2026-11-26 install cargo-fuzz --version 0.13.2 --locked
cp Cargo.lock fuzz/Cargo.lock
```

`probe_heif` builds only with `--features heif` and needs libheif with its
HEVC plugin, as the workspace build does. To fuzz a target:

```sh
cargo +nightly-2026-11-26 fuzz run -O --debug-assertions probe_png -- \
  -max_total_time=300 -dict=fuzz/dict/probe_png.dict
```

`--debug-assertions` turns on overflow checks, which caught the bugs listed
under [Findings](#findings). Pass the same build flags to `build`, `run`,
`tmin` and `cmin`, or cargo-fuzz rebuilds. New inputs land in
`fuzz/corpus/<target>/` under SHA-1 names, which git ignores. Crashes land in
`fuzz/artifacts/<target>/`. To reproduce one:

```sh
cargo +nightly-2026-11-26 fuzz run -O --debug-assertions probe_png fuzz/artifacts/probe_png/crash-<sha1>
```

Each harness is plain Rust, so a reproducer also runs on stable under a
debugger, for example as `lt_fuzz::probe_png(&std::fs::read(path)?)`.

On stable, `cargo nextest run -p lt-fuzz` checks the seeds and the corpus
layout, then replays every seed and 64 mutants of each through its harness.
The replay fails on a panic, on an input that takes over 10 s, and on one that
holds over 512 MiB of heap or asks for a larger block. An input still running
at 10 s is saved and the run aborted, so a hang cannot stall CI. The heap
bound covers what Rust code allocates. libheif's own heap and the shared rings
count only towards the 2 GiB peak resident set that the run is held to on
Linux. The mutants follow a fixed walk from each seed. A failing input is
saved under the cargo target directory, in `tmp/fuzz-failures/<target>/`,
ready for `cargo fuzz run`.

## The corpus

The corpus holds three kinds of input.

- **Generated seeds.** `fuzz/harness/tests/integration/seeds/` builds each one and records
  the verdict its harness must reach: accepted, rejected, or either when only
  the path through the code matters. The test fails when a checked-in file
  differs from what the generator builds. To regenerate them, run
  `LT_FUZZ_BLESS=1 cargo test -p lt-fuzz --test integration -- seeds::`.
- **Seeds made with outside tools.** They are checked in as files and listed
  with their verdicts in `CHECKED_IN` in `fuzz/harness/tests/integration/seeds/mod.rs`.
  `media::heifs` derives the hostile HEIC seeds from `heic-16x12`: a truncated
  file, `ftyp` alone, lying `ispe` sizes, a garbled `hvcC` and an oversized
  `mdat`. The others were made with libheif 1.23.7 (x265 4.3, aom 3.15.3),
  libjpeg-turbo 3.2.1 and ImageMagick 7.1.2:

  ```sh
  magick -size 16x12 gradient:'#d04020'-'#2040d0' rgb.png
  magick rgb.png \( -size 16x12 gradient:white-black \) -alpha off \
    -compose CopyOpacity -composite rgba.png
  magick rgb.png rgb.ppm
  heif-enc -q 40 rgb.png -o heic-16x12
  heif-enc -q 40 rgba.png -o heic-16x12-alpha
  heif-enc -A -q 40 rgb.png -o avif-16x12
  cjpeg -progressive -quality 80 rgb.ppm > jpeg-progressive-16x12
  cjpeg -arithmetic -quality 80 rgb.ppm > jpeg-arithmetic-16x12
  magick rgb.png -colorspace CMYK -quality 80 jpg:jpeg-cmyk-16x12
  mkdir tiles
  for tile in 00-00 00-01 01-00 01-01; do
    magick -size 16x16 gradient:'#d04020'-'#2040d0' "tiles/tile-$tile.png"
  done
  heif-enc -q 40 -T --tiled-image-width 32768 --tiled-image-height 32768 \
    tiles/tile-00-00.png -o heic-grid-32768-square
  ```

  `heic-grid-32768-square` is a 908-byte grid image with a 32768 × 32768
  canvas. libheif decodes the whole canvas for any region of it, so only
  the working-set check stops it.

  `avif-16x12` decodes only where libheif has an AV1 decoder plugin, so its
  verdict is not fixed.
- **libFuzzer finds.** They keep their SHA-1 names and stay out of git. To
  keep one, shrink it with `cargo fuzz tmin` and give it a descriptive name.
  Register it as a seed made with outside tools, or write a builder for it in
  `tests/integration/seeds`. Commit it with the fix it proves. Before mining a grown
  corpus for seeds, run `cargo fuzz cmin` on it.

The seed tests and `fuzz/harness/tests/integration/corpus.rs` enforce the corpus rules:

- Names are lower-case kebab case with no extension, so the hooks that parse
  `.json`, `.toml` and `.yaml` files leave seeds alone. Windows device names
  such as `con` are refused, and so are `todo`, `todos` and `fixme`, which the
  no-todo hook rejects by name.
- Generated seeds are at most 64 KiB.
- Every seed and dictionary survives the commit hooks byte for byte. A file
  that pre-commit's `identify` reads as text must end in exactly one newline,
  and no line may end in whitespace.

`fuzz/.gitattributes` keeps line endings as they are on every checkout.

The dictionaries hold each format's keywords, taken from the schema sources,
the command registry and the NeeView fixtures. Extend them by hand when a
format grows. `tests/integration/corpus.rs` checks that every line parses the way libFuzzer
reads it.

## CI

`.github/workflows/fuzz.yml` runs libFuzzer:

- **Pull requests.** One job builds every target, `probe_heif` included,
  with AddressSanitizer and debug assertions, then fuzzes each from its seeds
  for 30 seconds, with `-timeout=10` and `-rss_limit_mb=2048`. Reproducers are
  uploaded as the `fuzz-artifacts-smoke` artifact.
- **Nightly, at 04:23 UTC.** Each target gets its own job and 15 minutes.
  Reproducers are uploaded as `fuzz-artifacts-<target>`. The target list is
  read from `fuzz/Cargo.toml`. Scheduled runs wait until the repository is
  public, where runner minutes are free. A manual dispatch runs every time and
  takes `seconds`, up to 5400.

The workflow pins `NIGHTLY` and `CARGO_FUZZ`, and this document uses the same
versions; `tests/test_fuzz.py` checks that they match. To move a pin, build and
run the targets locally with the new version, then update both files.

The stable replay runs with the other workspace tests in CI's gates on Linux,
macOS and Windows.

## OSS-Fuzz at beta

Apply to OSS-Fuzz once Leafturn has a public beta with users. OSS-Fuzz takes
open-source projects that are widely used or critical. Onboarding needs:

- the repository to be public;
- a maintainer with a Google account, whose address goes in `primary_contact`.

To onboard:

1. Fork google/oss-fuzz and create `projects/leafturn/`. Copy
   `fuzz/oss-fuzz/project.yaml` and `fuzz/oss-fuzz/Dockerfile` into it, and
   add `primary_contact` (and any `auto_ccs`) to `project.yaml`.
2. Check the build from the oss-fuzz checkout:

   ```sh
   python3 infra/helper.py build_image leafturn
   python3 infra/helper.py build_fuzzers --sanitizer address leafturn
   python3 infra/helper.py check_build leafturn
   python3 infra/helper.py run_fuzzer leafturn probe_png -- -max_total_time=60
   ```

3. Open the pull request against google/oss-fuzz.

The Dockerfile clones this repository and runs `fuzz/oss-fuzz/build.sh` from
the clone, so a build change needs no OSS-Fuzz pull request. The script stages
each target with a zip of its seeds and its dictionary. The base image has no
libheif, so OSS-Fuzz runs every target except `probe_heif`. Adding that target
means installing a libheif that libheif-sys accepts in the Dockerfile, making
`heif` a default feature of `fuzz/Cargo.toml` and dropping the exception in
`build.sh`. The feature must be a default because OSS-Fuzz's coverage build
replaces `cargo fuzz build` with a plain `cargo build --bins`, which drops
feature flags. The image also pins its own nightly through `RUSTUP_TOOLCHAIN`.
If that nightly is too old for the workspace, `check_build` fails until
OSS-Fuzz moves its pin.

## Findings

Overflow checks in the fuzz build found the first three bugs. The others came
up in review of the harnesses, which now check for them. Each fix has a
regression test.

- **lt-raster.** `RegionSprites` sampled native coordinates in `u64`. Once a
  tile's extent and the native size both passed about 2^31.5, the product
  overflowed. Tiled TIFF caps edges at 65,536, so no current provider reached
  it, but the API accepts any size. The arithmetic now runs in `u128`. Test:
  `source_tiles_of_the_widest_images_sample_inside_the_source`.
- **lt-format-api, PCM reader.** A hostile worker can park the read cursor
  just below `u64::MAX` before `Bound`. `PcmReader` then overflowed while
  advancing: a panic in debug builds, a silent wrap in release. It now wraps
  on purpose, matching its cursor comparisons. Test:
  `a_read_cursor_poisoned_just_below_the_top_wraps_with_the_write_cursor`.
- **lt-format-api, PCM writer.** `PcmWriter::try_write` subtracted the read
  cursor from its own and added past `u64::MAX` with plain arithmetic. A read
  cursor ahead of the writer, or cursors near the top, overflowed. The writer
  now uses the reader's wrapping arithmetic. Tests:
  `a_read_cursor_ahead_of_the_writer_is_corruption` and
  `cursors_that_start_near_the_top_carry_past_it_on_both_sides`.
- **lt-format-api, PCM writer bounds.** A worker that moved the write cursor
  off a record boundary, to 4 bytes before the ring's end, made the next write
  put a 16-byte pad header there, 12 bytes past the ring.
  The writer now returns `RingFull::Corrupt` for a write cursor off a record
  boundary or more than the ring's length ahead of the read cursor, and the
  media worker ends the stream. Test:
  `a_write_cursor_off_a_record_boundary_is_corruption`.
- **lt-settings, NeeView import report.** Every value a dry run leaves out
  became a record holding its path and JSON text. A history list of bare
  numbers costs two bytes a value, so a 10 KiB backup expanding to 10 MiB
  made five million records, over 900 MiB. The report now lists the first
  10,000 values, each cut to 256 bytes of text, and counts the rest. Test:
  `a_flood_of_unmapped_values_is_listed_in_part_and_counted_whole`.
- **lt-heif.** The working-set estimate multiplied the canvas size by 6
  without a check, which overflows for edges near `u32::MAX`. It now
  saturates, and the host refuses such a decode. Test:
  `the_working_set_of_any_canvas_is_counted_without_overflow`.
