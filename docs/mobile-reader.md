# Mobile reader checks

[Leafturn 3.0](https://github.com/poipoi300/leafturn/issues/277) targets iOS and
Android after [desktop 2.0](https://github.com/poipoi300/leafturn/issues/182).
The shared reader path starts at `lt_format_host::book::Book::open` with a
local path the process can access. It uses `lt-source` for file access,
`Registry::register_zip` for ZIP and CBZ books, and built-in `lt-png` and
`lt-image` providers for stills. `lt-core` owns page order, direction and
locators.

## Check the reader libraries on mobile targets

From the repository root, use a Rust toolchain with the four target standard
libraries installed. Check the compiler and targets with `rustc --version`
and `rustup target list --installed`. If a separate installed toolchain has
the targets, set `RUSTUP_TOOLCHAIN` in the shell running these checks.

```sh
bash scripts/check-mobile-reader.sh
```

The script checks `aarch64-apple-ios`, `aarch64-apple-ios-sim`,
`aarch64-linux-android` and `x86_64-linux-android`. It disables the format
host's default Wasmtime executor and selects both still providers explicitly
because the format host library takes them from its caller. These checks
verify target compilation. Linking and execution on devices and simulators
require separately built mobile apps.

Check `lt-catalog` and `lt-settings` separately. Both need bundled SQLite,
whose build requires a target C compiler and SDK. Substitute the target you
configured with the matching Apple SDK or Android NDK toolchain.

```sh
cargo check --locked --lib --target aarch64-linux-android -p lt-catalog -p lt-settings
```

## Exercise the local reader on the host

The generated fixtures cover folder page turns and locator restoration, loose
PNG decode, ZIP listing and locator resolution after reopening, and decode of
PNG, JPEG and other still formats inside a CBZ. Run them with the format host's
default features disabled.

```sh
cargo nextest run --locked -p lt-format-host --no-default-features \
  --test integration \
  -E 'test(=book::folder_book_excludes_junk_and_keeps_occurrence_identity) |
      test(=zip_books::cbz_follows_central_directory_order_and_decodes_each_duplicate) |
      test(=zip_books::zip_reader_streams_first_entries_and_preserves_raw_duplicate_identity) |
      test(=stills::baseline_stills_open_with_bounded_correct_orientation_and_aspect)'
cargo nextest run --locked -p lt-catalog --test integration -E 'test(/^reader_resume::/)'
cargo nextest run --locked -p lt-settings --test integration -E 'test(/^reader_compat::/)'
```

The host fixtures operate on local paths. File access through the iOS document
picker and Android's Storage Access Framework requires platform integration.
