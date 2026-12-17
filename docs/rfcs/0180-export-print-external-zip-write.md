# RFC 0180 · Image export, printing, external apps and opt-in ZIP write access

Issue #180 · Applies to Phase 3 export, printing, external-application launch
rules, and `archive.ZipArchive.WriteAccess` (PLAN §§4.5, 5.2 and 13).

## 1. Page and view image export (`lt-raster::export`)

Exported images pass through the same CPU reference compositor
(`lt_raster::compose::compose`) that the reader uses on screen, so orientation,
rotation, horizontal/vertical flips, resampling filter, background matte and
active pixel effects produce identical pixels for both display and export.

### Formats and quality

| Format | Extension | Encoding | Transparency |
| --- | --- | --- | --- |
| `ExportFormat::Png` | `png` | Lossless PNG (`RGBA8` / `RGB8`) | Preserved unless a matte background is enabled |
| `ExportFormat::Jpeg { quality }` | `jpg` | Baseline JPEG (`RGB8`, quality clamped to `1..=100`, default `80`) | Flattened onto background matte in premultiplied linear light |
| `ExportFormat::WebP { lossless, quality }` | `webp` | Pure-Rust VP8L lossless WebP (`RGBA8`) via `image-webp`; `lossless: false` returns `ExportError::Unsupported` until a lossy encoder is added | Preserved unless a matte background is enabled |

Composited export and print buffers are bounded to 256 MiB (`64 Mpx` in BGRA8)
before allocation so extreme zoom scales or custom paper dimensions fail cleanly
with typed errors instead of exhausting memory.

Encoded images carry no source file paths or metadata that would leak archive
locations.

### Safe filename templates

Templates expand four tokens:

- `{book}` — book stem or display title
- `{page}` — page stem or member leaf name
- `{index}` — 1-based page index
- `{ext}` — lowercase format extension (`png`, `jpg`, `webp`)

Every substituted value and the final assembled filename are sanitised into a
single safe leaf filename (no `/` or `\` separators, no `..`, no NUL or control
characters, no Windows-forbidden characters `< > : " | ? *`, no trailing dots
or spaces, Windows reserved device names prefixed with `_`, and length bounded
to 255 UTF-8 bytes while preserving the extension).

### Atomic writes and overwrite policy

Exports never write directly to the destination path:

1. Refuse symlink or directory destinations.
2. Create a unique sibling temporary file in the target directory with
   `create_new(true)`.
3. Write the encoded bytes and call `sync_all()`.
4. Place the file according to `OverwritePolicy`:
   - `FailIfExists` (default): race-free hard-link into the destination and
     unlink the temporary file, returning `ExportError::AlreadyExists` if the
     destination already exists.
   - `AutoNumber`: append ` (1)`, ` (2)`, … before the extension until a
     race-free placement succeeds.
   - `Overwrite`: atomically `rename` the temporary file over the destination.
5. Fsync the parent directory on Unix and remove any temporary file on error.

## 2. OS printing (`lt-raster::print` and `lt-platform::print`)

### Raster print layout

`lt_raster::print` computes a pixel canvas from `PaperSize` (`A4`, `Letter`,
`Legal`, `A3`, `A5`, or `CustomMm`), `PrintOrientation` (`Portrait`,
`Landscape`, `Auto`), non-negative `PrintMarginsMm`, `dpi` (`72..=1200`,
default `300`), and `PrintFit` (`FitToPrintableArea`, `FillPrintableArea`,
`ActualSize`). The page is rendered onto an opaque white sheet through the
shared `lt_raster::compose::compose` pipeline and optional `PixelEffect` hook,
then encoded as either PNG or a self-contained single-page PDF 1.4 document
with exact physical MediaBox dimensions in points (`72 pt/in`).

### Cross-platform OS print dispatch

`lt_platform::print` submits print jobs without ever invoking a shell:

- **Linux (CUPS):** invokes `lp` directly via `Command::new("lp")` with
  validated options (`-t`, `-n`, optional `-d`, `-o orientation-requested=3|4`,
  optional `-o media=<name>`) followed by `--` and the staged temporary payload
  path. An `lpr` plan builder is also provided.
- **macOS:** targets CUPS `lp` with `--` argument termination alongside native
  PrintKit descriptor metadata.
- **Windows:** provides a typed Win32 Print Spooler descriptor (`PrintPlatformDescriptor`)
  for non-shell job submission.
- **Testing:** `MockPrintBackend` and injectable `CommandRunner` capture every
  job and exact `argv` without touching a physical printer.

Staged print payloads live in a private `0o700` directory with `0o600` file
permissions and are removed on completion or failure.

## 3. External-application launch rules (`lt-platform::external_app`)

External-application rules specify a target executable (`program`) and an
argument template vector (`args`) supporting `{file}`, `{dir}`, `{uri}`,
`{book}`, and `{page}` tokens. Legacy single-string parameter templates are
split in pure Rust (`split_command_template`) handling single/double quotes and
backslash escapes while rejecting unbalanced quotes and NUL bytes.

### Zero shell injection

- Processes are launched directly with `Command::new(&program).args(&argv)`.
  Shells (`sh -c`, `cmd /C`, PowerShell) are never used.
- Token substitution runs on already-split `argv` elements directly into raw
  `OsString`s so non-UTF-8 Unix paths survive verbatim and shell metacharacters
  (`;`, `|`, `&`, `$(...)`, backticks, quotes, newlines) stay literal
  characters inside one argument.
- Leading-dash `{file}`, `{dir}`, `{page}`, and `{book}` values at the start of
  an argument are prefixed with `./` (or `.\` on Windows) so downstream
  applications do not misparse untrusted names as command-line flags.
- Detached child processes are reaped on a single background reaper thread so
  exited external applications never leak zombie entries.

### Archive-backed temp extraction lifecycle

When launching an external app on a page inside an archive:

1. Create a private temporary directory with mode `0o700` on Unix and a random
   suffix from OS CSPRNG (`getrandom`).
2. Derive a safe leaf name from the entry ordinal and sanitised member name.
3. Write the bytes with `create_new(true)`, `sync_all()`, and lock the file to
   read-only (`0o400` on Unix, read-only attribute on Windows).
4. Clean up the extracted file (restoring write permission first where required)
   and private directory explicitly or on `Drop`.

## 4. Opt-in atomic ZIP write access (`lt-provider-zip::write`)

Implements `archive.ZipArchive.WriteAccess` for top-level local ZIP archives.

### Dual opt-in policy (disabled by default)

All ZIP mutations require a `ZipWritePolicy` with **both** flags enabled:

- `system_file_write_access` (`Config.System.IsFileWriteAccessEnabled`, default `false`)
- `zip_file_write_access` (`Config.Archive.Zip.IsFileWriteAccessEnabled`, default `false`)

`ZipWritePolicy::default()` sets both to `false`. Any write call with either
flag disabled immediately fails with `ZipWriteError::WriteAccessDisabled`
without touching the archive.

### Safety and integrity guarantees

- Symlink targets and non-regular files are refused via `symlink_metadata`.
- Rename targets are validated against empty names, NUL bytes, backslashes,
  leading slashes, Windows drive prefixes, `.` / `..` segments, control
  characters, and collisions with any surviving or renamed member.
- Unaffected and renamed members are copied as raw compressed streams so
  compressed payloads, compression methods, DOS timestamps, and CRC-32 values
  are preserved byte-for-byte without recompression drift.

### Atomic replacement and crash recovery

1. Open the source archive with `O_NOFOLLOW` (refusing symlinks and
   non-regular files) and capture its identity and revision directly from the
   open file descriptor (`len`, `mtime`, Unix `dev`/`ino`, and full CRC-32).
2. Write the updated archive to a sibling staging file
   (`.<name>.lt-stage-<pid>-<rand>.tmp`) opened with `create_new(true)`,
   keeping that file descriptor open through writing, `set_permissions`,
   `sync_all()`, and full verification without reopening by path.
3. Verify the staged file descriptor with `ZipIndex::open` and read every
   member under bounded output and expansion-ratio limits (256 MiB per member,
   1 GiB total, 100× max inflation ratio over 1 MiB) to confirm exact lengths
   and CRC-32 while rejecting deflate bombs.
4. Open the target archive with `O_NOFOLLOW`, acquire an exclusive file lock
   (`File::lock()`), verify both path-to-fd inode identity and source revision,
   and abort with `ZipWriteError::RevisionConflict` if anything changed.
5. Refuse if an unrecovered sibling backup (`.<name>.lt-recovery`) already
   exists; otherwise stream a durable recovery backup directly from the locked
   source descriptor (`create_new`, `sync_all()`, parent directory fsync) and
   re-verify path-to-fd identity before swapping.
6. Atomically rename the staged archive over the target, fsync the parent
   directory, and best-effort remove the obsolete recovery backup.
7. `recover_zip_write(archive_path)` refuses symlinked recovery backups via
   `O_NOFOLLOW`, cleans stale staging files, and restores or removes any valid
   recovery backup after a crash.

## 5. Reader commands and settings mapping

`file.export-image-as` (Ctrl+S, or Command+S on macOS) opens the native save
dialog for the current page crop, with its source pixels, orientation, filter
and effects. The palette's `file.export-view-as` command opens the same dialog
for the laid-out view, using the reader's CPU scene and effect scale, including
both pages of a spread. The filename template supplies the PNG suggestion. The
selected filename can specify PNG, JPEG or lossless WebP. Cancelling leaves
the filesystem untouched. The reader refuses to replace existing files. Both
commands operate while the reader displays still pixels, and a save waits for
the paint after any other command. Bitmap and SVG page export requires
resident detail. Document export uses its layout size when its pyramid extends
above that size, and requires a resident base that covers it. Nonresident
region-backed bitmap export, strip mode, copying untouched source bytes and
user-configured filename templates need their own paths. The other commands
and settings below are planned.

| NeeView 46.3 name | Leafturn ID / Contract |
| --- | --- |
| `ExportImage` | `file.export-image` |
| `ExportImageAs` | `file.export-image-as` |
| — | `file.export-view-as` |
| `Print` | `file.print` |
| `OpenExternalApp` | `file.open-external-app` |
| `OpenExternalAppAs` | `file.open-external-app-as` |
| `System.IsFileWriteAccessEnabled` | `ZipWritePolicy.system_file_write_access` (default `false`) |
| `Archive.Zip.IsFileWriteAccessEnabled` | `ZipWritePolicy.zip_file_write_access` (default `false`) |
