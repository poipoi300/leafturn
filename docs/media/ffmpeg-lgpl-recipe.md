# The LGPL FFmpeg build

The media pack links FFmpeg's shared libraries. The libraries a Linux distribution ships are usually a
GPL build (Arch's `ffmpeg` is `--enable-gpl --enable-version3` with libx264 and libx265), which cannot be
redistributed inside an MIT or Apache-2.0 application. [`packaging/ffmpeg/build-lgpl.sh`](../../packaging/ffmpeg/build-lgpl.sh)
builds the one the pack ships: FFmpeg's own code under LGPL 2.1 or later, shared libraries, assembly on,
and only what `lt-media-worker` opens and decodes.

None of this page is legal advice. The licence checks are mechanical. The patent checklist lists
questions for counsel; it does not answer them.

## Building

```sh
packaging/ffmpeg/build-lgpl.sh /opt/leafturn/ffmpeg
```

The script fetches the pinned release, checks its SHA-256, configures, builds and installs into the
prefix, and writes a CycloneDX SBOM to `<prefix>/share/leafturn/ffmpeg.cdx.json`. It needs `curl`,
`sha256sum` or `shasum`, `tar`, `make`, a C compiler and, on x86, `nasm`, and uses nothing GNU-only, so it
runs as written on macOS and the BSDs. `FFMPEG_JOBS` sets the parallelism and
`FFMPEG_CACHE` where the verified tarball is kept. `FFMPEG_NO_ASM=1` builds without `nasm`, to check the
recipe on a machine that lacks it; such a build decodes several times slower and must not ship.

| Input | Value |
| --- | --- |
| Release | FFmpeg 9.0.2, the version `ffmpeg-next` 9.1.0 and the test suite run against |
| Source | `https://ffmpeg.org/releases/ffmpeg-9.0.2.tar.xz` |
| SHA-256 | `8c3850283eb25fa026482078a04051e0be17347b09ef81a0849bec15a96e002e` |

To move to another release, change `VERSION` and `SHA256` together, rebuild, and run the media suite
against the result (below). Check the component names against `./configure --list-decoders` and the other
lists: configure drops an unknown name with only a warning, which is how a first attempt once lost MP4 text
subtitles to the spelling `mov_text` (the component is `movtext`).

## What the configure line guarantees

| Flags | Why |
| --- | --- |
| `--disable-gpl --disable-nonfree --disable-version3` | FFmpeg's licence stays LGPL 2.1 or later. GPL parts (libx264, libx265, postproc, vidstab, zimg), LGPLv3 parts (opencore-amr, some hardware wrappers) and non-free ones (libfdk-aac) cannot be enabled |
| `--disable-autodetect` | No external library is picked up because it happens to be installed on the build machine, so two machines build the same thing |
| `--disable-everything` and the four `--enable-*` lists | Only the demuxers, decoders, parsers and filters the worker uses are built |
| `--disable-network --disable-programs --disable-doc --disable-avdevice --disable-debug` | No protocols (the worker reads through its own IO callbacks), no command-line tools, no devices |
| `--enable-shared --disable-static --enable-pic` | Shared libraries that users can replace, as the LGPL requires of a non-LGPL application |
| `--disable-x86asm` only with `FFMPEG_NO_ASM=1` | Assembly is on by default and the script refuses to build without `nasm` |

After configure the script stops unless `config.h` reads `FFMPEG_LICENSE "LGPL version 2.1 or later"` with
`CONFIG_GPL`, `CONFIG_NONFREE` and `CONFIG_VERSION3` all 0. Every library also reports its licence at run
time (`avcodec_license()` and the others), which a release check can call.

The components, and why each is there:

| Kind | Enabled |
| --- | --- |
| Demuxers | `mov matroska avi asf mpegts mpegps flv ogg mp3 aac flac wav ac3 eac3`: the worker's `format_whitelist`, which `tests/test_ffmpeg_recipe.py` keeps in step |
| Video decoders | `h264 hevc vp8 vp9 mpeg4 msmpeg4v1 msmpeg4v2 msmpeg4v3 wmv1 wmv2 wmv3 vc1 mpeg1video mpeg2video theora mjpeg`, and `ffv1 qtrle prores` for lossless and intermediate files that carry alpha |
| Audio decoders | `aac aac_latm mp3float mp3 mp2 opus vorbis flac ac3 eac3 wmav1 wmav2 alac pcm_s16le pcm_s24le pcm_f32le` |
| Subtitle decoders | `subrip srt ass ssa webvtt movtext` (text) and `dvdsub dvbsub pgssub` (bitmap) |
| Parsers | `h264 hevc vp8 vp9 mpeg4video mpegvideo vc1 aac mpegaudio opus vorbis flac ac3 dvdsub dvbsub` |
| Filters | `atempo aformat aresample anull null format scale`; the buffer sources and sinks are always built. `atempo` is the pitch-preserving time stretch behind 0.25× to 4× playback |

AV1 is missing: FFmpeg's own AV1 decoder needs a hardware decoder behind it, and software AV1 needs
dav1d (BSD-2-Clause, so LGPL-compatible). Adding it means building dav1d first and passing
`--enable-libdav1d`; that is a follow-up, not part of this recipe.

## Measured on the build machine

FFmpeg 9.0.2 built with this recipe on the machine of the [spike E report](../spikes/e-media.md#setup)
(Ryzen 9 9950X3D, Arch Linux, 12 jobs), **without `nasm`** (`FFMPEG_NO_ASM=1`), so decode speed was not
measured and an assembly build is larger:

| What | Result |
| --- | --- |
| Configure, build and install | 23 s |
| Libraries | 10.4 MB in total: libavcodec 6.6 MB, libswscale 1.8 MB, libavutil 0.9 MB, libavformat 0.8 MB, libavfilter 0.2 MB, libswresample 0.15 MB. The system's GPL libavcodec 9.0.2 alone is 20.9 MB |
| Licence at run time | all six libraries report `LGPL version 2.1 or later` |
| Media suite | `lt-media-worker` built against it (`PKG_CONFIG_PATH`, `--no-default-features --features ffmpeg`) passes all 134 unit and integration tests run: posters, display matrices, HDR tone mapping, rates with pitch kept, text subtitles, archive members, confinement and the backend conformance suite. The DVD bitmap-subtitle test was left out: its fixture encodes DVD subtitles in process, and this build has no encoders |

To repeat the suite run (fixtures are still made by the system `ffmpeg` command, which the helpers keep
off `LD_LIBRARY_PATH`):

```sh
export CARGO_TARGET_DIR=/dev/shm/lt-target-lgpl
export PKG_CONFIG_PATH=/opt/leafturn/ffmpeg/lib/pkgconfig LD_LIBRARY_PATH=/opt/leafturn/ffmpeg/lib
cargo nextest run --locked -p lt-media-worker --no-default-features --features ffmpeg \
  -E 'not test(/bitmap_cues_arrive/)'
```

The worker depends on `ffmpeg-next` without its default `device` feature, so it does not link
libavdevice, which this build leaves out.

## Shipping it, per platform

LGPL 2.1 obligations that hold everywhere (assumed from the licence text; confirm with counsel):

- Link dynamically and ship the libraries as separate files that a user can replace with a compatible
  build. Never link FFmpeg statically into the worker.
- Ship, or offer for three years, FFmpeg's corresponding source: the tarball above, this script, the SBOM
  and any patches. The SBOM records the source URL, hash and configure line.
- Credit FFmpeg and state its licence in `NOTICE` and the about box, and include the LGPL text.
- Do not forbid reverse engineering of the worker for debugging modifications to the libraries.

| Platform | Notes |
| --- | --- |
| Linux | Install the `.so` files beside the worker and give the worker an `$ORIGIN` run path (`-Wl,-rpath,'$ORIGIN'`). Build in the oldest distribution the pack supports so glibc symbol versions do not limit where it runs. Distribution packages may instead depend on the distribution's FFmpeg; that inherits the distribution's licence choice, which is the packager's call |
| macOS | Build once per architecture or `lipo` the results; give every dylib an `@rpath` install name and the worker an `@executable_path` run path; sign and notarise every dylib. `nasm` comes from Homebrew. VideoToolbox, behind `HwPolicy`, is the platform decoder |
| Windows | Build under MSYS2 with the MinGW-w64 toolchain, or with `--toolchain=msvc` from a Visual Studio prompt; ship the DLLs beside the worker. Media Foundation is the platform decoder. Code signing covers the DLLs too |

Windows and macOS builds of the recipe have not been run. The script needs bash and POSIX tools only;
MSYS2 provides them on Windows.

## Patent review checklist, per channel

Licence-clean source is not patent-clean distribution. PLAN §11 asks for a review per release channel.
For each channel below, answer every question before shipping a build that decodes the format. Status
notes are **assumed** from public information and must be checked.

| Format | Decoder | Questions for counsel | Status to verify |
| --- | --- | --- | --- |
| H.264 / AVC | `h264` | Does the channel's distributor or the OS vendor hold a decoder licence that covers us? Do we fall under a pool's free tier? | Active pool (Via LA); patents expiring through the late 2020s |
| HEVC / H.265 | `hevc` | Several pools and independent licensors; is software decoding in a free app covered anywhere? Ship only through the OS decoder? | Multiple pools (Access Advance, Via LA, Avanci Video) |
| AAC | `aac`, `aac_latm` | Is an AAC decoder licence required for a free decoder in this channel? | Active pool (Via LA) |
| AC-3, E-AC-3 | `ac3`, `eac3` | Are E-AC-3 patents still in force in the channel's markets? | AC-3 basic patents assumed expired; E-AC-3 to check |
| VC-1, WMV3 | `vc1`, `wmv3` | Is the VC-1 pool still collecting for decoders? | Pool (Via LA); to check |
| WMV1, WMV2, WMA | `wmv1`, `wmv2`, `wmav1`, `wmav2` | Any Microsoft licence terms for third-party decoders? | To check |
| MPEG-4 Part 2 | `mpeg4`, `msmpeg4v*` | Any remaining patents in the channel's markets? | Pool (Via LA); largely expired, to check |
| MPEG-1/2 video, MP2, MP3 | `mpeg1video`, `mpeg2video`, `mp2`, `mp3` | None expected | Assumed expired |
| VP8, VP9 | `vp8`, `vp9` | Google's patent grant covers implementations; does any third-party pool claim (Sisvel) matter here? | Royalty-free grant; third-party pool exists |
| Opus, Vorbis, FLAC, Theora, FFV1, PCM, ALAC | as named | None expected | Royalty-free or expired |
| ProRes, QuickTime Animation | `prores`, `qtrle` | Does Apple assert anything against third-party ProRes decoders? | To check |
| Subtitles | as named | None expected | Formats, not patented codecs |

| Channel | Questions |
| --- | --- |
| Direct download (website, GitHub releases) | Which pool licences, if any, do we need ourselves? Should H.264, HEVC and AAC decode through the OS decoder only (Media Foundation, VideoToolbox, VAAPI) on this channel? |
| Flathub | Use the Freedesktop runtime's codec extension instead of our own build? Does Flathub's policy allow patent-encumbered decoders in the app? |
| Linux distributions | Defer to the distribution's FFmpeg and its legal review; do we ship a build at all? |
| Microsoft Store | Do the Store's policies or the OS's Media Foundation licences cover HEVC (which Windows itself sells as an extension)? |
| Mac App Store | Must decoding go through VideoToolbox, and does sandboxing allow the worker process model? |
| Every channel | Is the SBOM published with the release? Are source and recipe offered as the LGPL requires? |
