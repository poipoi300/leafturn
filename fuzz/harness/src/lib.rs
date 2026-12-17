//! Fuzz harnesses for the surfaces that read untrusted bytes: format probes
//! and decoders, ZIP directories and members, worker wire envelopes and
//! shared memory, tile and stride arithmetic, the settings, keymap and theme
//! parsers, and the NeeView importer.
//! May use any headless workspace crate, never GPUI, and nothing that reads
//! or writes the user's files or devices.
//!
//! Each harness drives one surface the way the reader does, under the
//! reader's budgets, and checks what the surface promises: round trips,
//! output contracts, size and checksum verification, idempotence. It panics
//! only when one of those promises breaks; any input the surface refuses with
//! a typed error is a pass. The `fuzz/` package wraps every [`TARGETS`] entry
//! in a `libfuzzer-sys` target of the same name, and `tests/replay.rs`
//! replays each checked-in seed through it on stable Rust.

mod archive;
mod config;
mod input;
mod neeview;
mod pcm;
mod sink;
mod stills;
mod tiles;
mod wire;

/// What a harness made of its input.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// The surface accepted the input end to end.
    Accepted,
    /// The surface refused the input with a typed error, or the surface is
    /// not built on this platform.
    Rejected,
}

impl Verdict {
    fn of(accepted: bool) -> Self {
        if accepted {
            Self::Accepted
        } else {
            Self::Rejected
        }
    }
}

/// One fuzz target. Its `fuzz/fuzz_targets` binary and its
/// `fuzz/corpus` directory carry the same name.
#[derive(Clone, Copy, Debug)]
pub struct Target {
    /// The binary and corpus directory name.
    pub name: &'static str,
    /// The harness.
    pub run: fn(&[u8]) -> Verdict,
}

/// Every fuzz target.
pub const TARGETS: [Target; 17] = [
    Target {
        name: "probe_image",
        run: probe_image,
    },
    Target {
        name: "probe_png",
        run: probe_png,
    },
    Target {
        name: "probe_heif",
        run: probe_heif,
    },
    Target {
        name: "probe_svg",
        run: probe_svg,
    },
    Target {
        name: "probe_animated",
        run: probe_animated,
    },
    Target {
        name: "zip_archive",
        run: zip_archive,
    },
    Target {
        name: "wire_format",
        run: wire_format,
    },
    Target {
        name: "wire_stream",
        run: wire_stream,
    },
    Target {
        name: "frame_sink",
        run: frame_sink,
    },
    Target {
        name: "pcm_ring",
        run: pcm_ring,
    },
    Target {
        name: "tile_math",
        run: tile_math,
    },
    Target {
        name: "raster_thumbnail",
        run: raster_thumbnail,
    },
    Target {
        name: "settings_toml",
        run: settings_toml,
    },
    Target {
        name: "keymap_toml",
        run: keymap_toml,
    },
    Target {
        name: "theme_json5",
        run: theme_json5,
    },
    Target {
        name: "neeview_backup",
        run: neeview_backup,
    },
    Target {
        name: "neeview_profile",
        run: neeview_profile,
    },
];

/// The built-in raster provider (JPEG, GIF, BMP, TIFF, WebP, ICO, DDS, QOI)
/// from probe through every decode mode it describes.
#[must_use]
pub fn probe_image(data: &[u8]) -> Verdict {
    stills::run(&mut lt_image::ImageProvider::default(), data)
}

/// The streaming PNG provider from probe through decode.
#[must_use]
pub fn probe_png(data: &[u8]) -> Verdict {
    stills::run(&mut lt_png::PngProvider::default(), data)
}

/// The libheif provider in process, from probe through decode. Linux only,
/// and only with the `heif` feature.
#[must_use]
pub fn probe_heif(data: &[u8]) -> Verdict {
    #[cfg(all(target_os = "linux", feature = "heif"))]
    return stills::run(&mut lt_heif::HeifProvider::default(), data);
    #[cfg(not(all(target_os = "linux", feature = "heif")))]
    {
        let _ = data;
        Verdict::Rejected
    }
}

/// The SVG renderer, without system fonts, from probe through its full and
/// scaled renders.
#[must_use]
pub fn probe_svg(data: &[u8]) -> Verdict {
    stills::run(&mut lt_image::SvgProvider::default(), data)
}

/// The animated GIF, APNG and WebP provider: probe, open and describe, the
/// first frame, then the frames after it in play order.
#[must_use]
pub fn probe_animated(data: &[u8]) -> Verdict {
    stills::run_frames(
        &mut lt_image::AnimatedProvider::default(),
        data,
        stills::FRAMES,
    )
}

/// A ZIP or CBZ: end records, the central directory, the index, names and
/// every member's bytes against its recorded size and CRC, directly and
/// through the format provider.
#[must_use]
pub fn zip_archive(data: &[u8]) -> Verdict {
    archive::run(data)
}

/// A byte stream of `lt:format` frames, decoded as either side sees it and
/// checked against the socket transport.
#[must_use]
pub fn wire_format(data: &[u8]) -> Verdict {
    wire::format(data)
}

/// A byte stream of `lt:stream@1` frames and the frame arena layout their
/// `Bind` and `FrameReady` messages imply.
#[must_use]
pub fn wire_stream(data: &[u8]) -> Verdict {
    wire::stream(data)
}

/// A plugin's `reserve`, `write-rows` and `commit` calls against the host's
/// output contract, compared with a model of what the contract admits.
#[must_use]
pub fn frame_sink(data: &[u8]) -> Verdict {
    sink::run(data)
}

/// A media worker that writes anything into the shared PCM ring the host
/// reads. Linux only.
#[must_use]
pub fn pcm_ring(data: &[u8]) -> Verdict {
    pcm::run(data)
}

/// Pyramid levels, tile rectangles and coverage, level selection, sampled
/// tile decodes and the stream frame layout at adversarial sizes.
#[must_use]
pub fn tile_math(data: &[u8]) -> Verdict {
    tiles::run(data)
}

/// A cached thumbnail JPEG read back, and thumbnails rendered from it.
#[must_use]
pub fn raster_thumbnail(data: &[u8]) -> Verdict {
    tiles::thumbnail(data)
}

/// `settings.toml`, read and written back.
#[must_use]
pub fn settings_toml(data: &[u8]) -> Verdict {
    config::settings(data)
}

/// `keymap.toml`, read and written back.
#[must_use]
pub fn keymap_toml(data: &[u8]) -> Verdict {
    config::keymap(data)
}

/// A JSON or JSON5 theme set.
#[must_use]
pub fn theme_json5(data: &[u8]) -> Verdict {
    config::theme(data)
}

/// A NeeView backup ZIP, staged and applied twice.
#[must_use]
pub fn neeview_backup(data: &[u8]) -> Verdict {
    neeview::backup(data)
}

/// A NeeView profile's save files, staged and applied twice. The input
/// holds several files; see the module for the layout.
#[must_use]
pub fn neeview_profile(data: &[u8]) -> Verdict {
    neeview::profile(data)
}
