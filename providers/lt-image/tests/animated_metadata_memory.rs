//! What an animated session declares covers what it holds, as a counting
//! allocator measures it, when its file carries metadata the codecs buffer:
//! the png crate's `eXIf` buffer and the copy it keeps, and the XMP and ICC
//! extensions the gif crate gathers. Every other chunk the png crate reads
//! is measured too, and an animated WebP with large `ICCP`, `EXIF` and
//! `XMP ` chunks.
//!
//! The session is measured while it decodes, and again with it open.
//!
//! Generated inputs under MIT OR Apache-2.0; `fixtures/webp-lossless`
//! describes the libwebp file.

#[path = "../../../fixtures/large-stills/allocation.rs"]
mod allocation;
#[path = "support/vp8l.rs"]
mod vp8l;

use std::fmt::Write as _;
use std::sync::atomic::Ordering;
use std::sync::{Mutex, MutexGuard, PoisonError};

use allocation::{LIVE, PEAK};
use gif::{AnyExtension, Encoder, Frame, Repeat};
use lt_format_api::{
    ByteSource, DecodeRequest, DecodeTarget, FormatProvider as _, FrameShape, FrameSink,
    MAX_FRAMES, ProviderError, ReadError,
};
use lt_image::AnimatedProvider;
use vp8l::{Image, anmf, chunk, riff, vp8x};

const MIB: usize = 1 << 20;

/// One counter serves the whole binary, so tests take turns.
static SERIAL: Mutex<()> = Mutex::new(());

fn serial() -> MutexGuard<'static, ()> {
    SERIAL.lock().unwrap_or_else(PoisonError::into_inner)
}

struct Memory(Vec<u8>);

impl ByteSource for Memory {
    fn len(&self) -> Option<u64> {
        Some(self.0.len() as u64)
    }

    fn read_at(&self, offset: u64, bytes: &mut [u8]) -> Result<usize, ReadError> {
        let start = usize::try_from(offset)
            .unwrap_or(usize::MAX)
            .min(self.0.len());
        let len = bytes.len().min(self.0.len() - start);
        bytes[..len].copy_from_slice(&self.0[start..start + len]);
        Ok(len)
    }
}

/// A sink that keeps nothing, so that only the session's memory counts.
struct Discard;

impl FrameSink for Discard {
    fn reserve(&mut self, _: FrameShape) -> Result<(), ProviderError> {
        Ok(())
    }

    fn write_rows(&mut self, _: u32, _: &[u8]) -> Result<(), ProviderError> {
        Ok(())
    }

    fn commit(&mut self) -> Result<(), ProviderError> {
        Ok(())
    }
}

/// What a session declared and held.
#[derive(Debug)]
struct Held {
    declared: u64,
    /// The most it held from opening through both frames.
    during: u64,
    /// What it held with both frames decoded and the session open.
    at_rest: u64,
    /// Whether both frames decoded.
    decoded: bool,
}

/// Opens `file` as an animation and decodes its two frames. `None` when it
/// opens as a still instead.
fn measure(file: Vec<u8>) -> Option<Held> {
    let source: Box<dyn ByteSource> = Box::new(Memory(file));
    let baseline = LIVE.load(Ordering::Relaxed);
    PEAK.store(baseline, Ordering::Relaxed);
    let mut session = match AnimatedProvider::default().open(source) {
        Ok(session) => session,
        Err(ProviderError::Unsupported) => return None,
        Err(error) => panic!("open failed: {error:?}"),
    };
    let declared = session.describe().unwrap().peak_working_set;
    let mut decoded = true;
    for index in 0..2 {
        let request = DecodeRequest {
            index,
            target: DecodeTarget::Full,
        };
        decoded &= session.decode(&request, &mut Discard).is_ok();
    }
    let held = Held {
        declared,
        during: (PEAK.load(Ordering::Relaxed) - baseline) as u64,
        at_rest: (LIVE.load(Ordering::Relaxed) - baseline) as u64,
        decoded,
    };
    drop(session);
    Some(held)
}

/// What a case's session should do.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Expect {
    /// Open as an animation and decode both frames.
    Plays,
    /// Open as a still, because the session would hold too much.
    Still,
}

/// Checks each case's declaration against what it held and reports every
/// case that fell short, or did not play or refuse as expected.
fn check(cases: Vec<(String, Vec<u8>, Expect)>) {
    let mut report = String::new();
    for (name, file, expect) in cases {
        let Some(held) = measure(file) else {
            if expect != Expect::Still {
                writeln!(report, "{name}: opened as a still").unwrap();
            }
            continue;
        };
        println!(
            "{name}: declared {}, during {}, at rest {}",
            held.declared, held.during, held.at_rest
        );
        if expect != Expect::Plays || !held.decoded {
            writeln!(report, "{name}: {expect:?}, decoded {}", held.decoded).unwrap();
        }
        if held.during > held.declared || held.at_rest > held.declared {
            writeln!(
                report,
                "{name}: declared {}, held {} while decoding and {} open",
                held.declared, held.during, held.at_rest
            )
            .unwrap();
        }
    }
    assert!(report.is_empty(), "{report}");
}

const CRC_TABLE: [u32; 256] = {
    let mut table = [0; 256];
    let mut index = 0u32;
    while index < 256 {
        let mut crc = index;
        let mut bit = 0;
        while bit < 8 {
            crc = (crc >> 1) ^ (0xedb8_8320 & (crc & 1).wrapping_neg());
            bit += 1;
        }
        table[index as usize] = crc;
        index += 1;
    }
    table
};

/// The CRC-32 of a PNG chunk.
fn crc32(bytes: &[u8]) -> u32 {
    !bytes.iter().fold(u32::MAX, |crc, &byte| {
        CRC_TABLE[usize::from(crc.to_le_bytes()[0] ^ byte)] ^ (crc >> 8)
    })
}

fn png_chunk(kind: &[u8; 4], payload: &[u8]) -> Vec<u8> {
    let mut out = u32::try_from(payload.len()).unwrap().to_be_bytes().to_vec();
    out.extend_from_slice(kind);
    out.extend_from_slice(payload);
    let mut covered = kind.to_vec();
    covered.extend_from_slice(payload);
    out.extend_from_slice(&crc32(&covered).to_be_bytes());
    out
}

/// A zlib stream of stored blocks holding a 16 by 16 opaque RGBA frame.
fn frame_data() -> Vec<u8> {
    let raw: Vec<u8> = (0..16)
        .flat_map(|_| std::iter::once(0).chain([0x40, 0x80, 0xc0, 0xff].repeat(16)))
        .collect();
    let (mut a, mut b) = (1u32, 0u32);
    for &byte in &raw {
        a = (a + u32::from(byte)) % 65_521;
        b = (b + a) % 65_521;
    }
    let len = u16::try_from(raw.len()).unwrap();
    let mut out = vec![0x78, 0x01, 0x01];
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(&(!len).to_le_bytes());
    out.extend_from_slice(&raw);
    out.extend_from_slice(&(b << 16 | a).to_be_bytes());
    out
}

/// Where an extra chunk sits in a two-frame APNG.
#[derive(Clone, Copy)]
enum Place {
    /// After `acTL`, before the first `fcTL`.
    Head,
    /// After the first frame.
    Between,
    /// After the second, before `IEND`.
    Tail,
}

/// A 16 by 16 two-frame APNG with `extras` placed as given.
fn apng(extras: &[(Place, Vec<u8>)]) -> Vec<u8> {
    let data = frame_data();
    let fctl = |sequence: u32| {
        let mut payload = sequence.to_be_bytes().to_vec();
        for field in [16u32, 16, 0, 0] {
            payload.extend_from_slice(&field.to_be_bytes());
        }
        payload.extend_from_slice(&[0, 10, 0, 100, 0, 0]);
        png_chunk(b"fcTL", &payload)
    };
    let mut fdat = 2u32.to_be_bytes().to_vec();
    fdat.extend_from_slice(&data);
    let at = |place: Place| {
        extras
            .iter()
            .filter(move |(chosen, _)| {
                std::mem::discriminant(chosen) == std::mem::discriminant(&place)
            })
            .flat_map(|(_, chunk)| chunk.iter().copied())
            .collect::<Vec<u8>>()
    };
    let mut ihdr = 16u32.to_be_bytes().to_vec();
    ihdr.extend_from_slice(&16u32.to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
    let mut actl = 2u32.to_be_bytes().to_vec();
    actl.extend_from_slice(&0u32.to_be_bytes());
    let parts = [
        b"\x89PNG\r\n\x1a\n".to_vec(),
        png_chunk(b"IHDR", &ihdr),
        png_chunk(b"acTL", &actl),
        at(Place::Head),
        fctl(0),
        png_chunk(b"IDAT", &data),
        at(Place::Between),
        fctl(1),
        png_chunk(b"fdAT", &fdat),
        at(Place::Tail),
        png_chunk(b"IEND", b""),
    ];
    parts.concat()
}

fn exif(len: usize) -> Vec<u8> {
    let mut payload = b"MM\0\x2a\0\0\0\x08".to_vec();
    payload.resize(len, 0);
    png_chunk(b"eXIf", &payload)
}

#[test]
fn png_sessions_cover_what_the_decoder_buffers() {
    let _turn = serial();
    let mut cases = Vec::new();
    let mut add = |name: &str, extras: &[(Place, Vec<u8>)], expect: Expect| {
        cases.push((name.to_string(), apng(extras), expect));
    };
    add("plain", &[], Expect::Plays);
    for size in [1, 8, 20, 33, 47] {
        add(
            &format!("eXIf of {size} MiB"),
            &[(Place::Head, exif(size * MIB))],
            Expect::Plays,
        );
    }
    add(
        "eXIf of 60 MiB",
        &[(Place::Head, exif(60 * MIB))],
        Expect::Plays,
    );
    // Its buffer alone would pass the host's working set.
    add(
        "eXIf of 65 MiB",
        &[(Place::Head, exif(65 * MIB))],
        Expect::Still,
    );
    add(
        "eXIf between frames",
        &[(Place::Between, exif(20 * MIB))],
        Expect::Plays,
    );
    add(
        "eXIf after the frames",
        &[(Place::Tail, exif(20 * MIB))],
        Expect::Plays,
    );
    // A second eXIf is refused as a duplicate after it has been buffered.
    add(
        "a small eXIf, then a large one",
        &[(Place::Head, exif(MIB)), (Place::Between, exif(20 * MIB))],
        Expect::Plays,
    );
    add(
        "a large eXIf, then a larger one",
        &[(Place::Head, exif(8 * MIB)), (Place::Tail, exif(30 * MIB))],
        Expect::Plays,
    );
    add(
        "two large eXIf",
        &[(Place::Head, exif(20 * MIB)), (Place::Head, exif(20 * MIB))],
        Expect::Plays,
    );
    // The decoder is told to ignore these, and never buffers the rest.
    for kind in [
        b"tEXt", b"zTXt", b"iTXt", b"iCCP", b"sPLT", b"prVt", b"hIST",
    ] {
        add(
            &String::from_utf8_lossy(kind),
            &[(Place::Head, png_chunk(kind, &vec![b'x'; 20 * MIB]))],
            Expect::Plays,
        );
    }
    // Chunks whose length the decoder rejects are not buffered either.
    for kind in [b"gAMA", b"cHRM", b"pHYs", b"sRGB", b"tIME"] {
        add(
            &format!("{} too long", String::from_utf8_lossy(kind)),
            &[(Place::Head, png_chunk(kind, &vec![0; 20 * MIB]))],
            Expect::Plays,
        );
    }
    let fixed = [
        png_chunk(b"cICP", &[1, 13, 0, 1]),
        png_chunk(b"mDCV", &[0; 24]),
        png_chunk(b"cLLI", &[0; 8]),
        png_chunk(b"sBIT", &[8, 8, 8, 8]),
        png_chunk(b"gAMA", &45_455u32.to_be_bytes()),
        png_chunk(b"cHRM", &[0, 0, 0, 1].repeat(8)),
        png_chunk(b"sRGB", &[0]),
        png_chunk(b"pHYs", &[0, 0, 0, 1, 0, 0, 0, 1, 0]),
        png_chunk(b"bKGD", &[0; 6]),
        png_chunk(b"PLTE", &[7; 768]),
        png_chunk(b"tRNS", &[255; 256]),
    ]
    .concat();
    add(
        "every bounded chunk",
        &[(Place::Head, fixed.clone())],
        Expect::Plays,
    );
    let mut everything = vec![(Place::Head, fixed)];
    for kind in [b"tEXt", b"zTXt", b"iTXt", b"iCCP", b"sPLT", b"prVt"] {
        everything.push((Place::Head, png_chunk(kind, &vec![b'x'; 4 * MIB])));
    }
    everything.push((Place::Head, exif(12 * MIB)));
    everything.push((Place::Between, exif(16 * MIB)));
    add("every chunk", &everything, Expect::Plays);
    check(cases);
}

/// A 16 by 16 two-frame GIF with each extension written at its place: its
/// label and its sub-blocks.
fn gif(extensions: &[(Place, u8, Vec<Vec<u8>>)]) -> Vec<u8> {
    let mut out = Vec::new();
    {
        let mut encoder = Encoder::new(&mut out, 16, 16, &[0, 0, 0, 255, 255, 255]).unwrap();
        encoder.set_repeat(Repeat::Infinite).unwrap();
        let write = |encoder: &mut Encoder<&mut Vec<u8>>, place: Place| {
            for (chosen, label, blocks) in extensions {
                if std::mem::discriminant(chosen) != std::mem::discriminant(&place) {
                    continue;
                }
                let blocks: Vec<&[u8]> = blocks.iter().map(Vec::as_slice).collect();
                encoder
                    .write_raw_extension(AnyExtension(*label), &blocks)
                    .unwrap();
            }
        };
        write(&mut encoder, Place::Head);
        let mut frame = Frame::from_indexed_pixels(16, 16, vec![0; 256], None);
        frame.delay = 10;
        encoder.write_frame(&frame).unwrap();
        write(&mut encoder, Place::Between);
        frame.buffer = vec![1; 256].into();
        encoder.write_frame(&frame).unwrap();
        write(&mut encoder, Place::Tail);
    }
    out
}

/// The sub-blocks of an application extension named `name` that carries
/// `len` bytes of data in blocks of 255.
fn application(name: &[u8; 11], len: usize) -> Vec<Vec<u8>> {
    let mut blocks = vec![name.to_vec()];
    blocks.extend(std::iter::repeat_n(vec![0x41; 255], len / 255));
    blocks
}

#[test]
fn gif_sessions_cover_what_the_decoder_gathers() {
    let _turn = serial();
    let mut cases = Vec::new();
    cases.push(("plain".to_string(), gif(&[]), Expect::Plays));
    for place in [Place::Head, Place::Between, Place::Tail] {
        let label = match place {
            Place::Head => "before the frames",
            Place::Between => "between the frames",
            Place::Tail => "after the frames",
        };
        for (kind, name) in [
            ("XMP", b"XMP DataXMP"),
            ("ICC", b"ICCRGBG1012"),
            ("unknown", b"LEAFTURN1.0"),
        ] {
            for size in [1, 20] {
                cases.push((
                    format!("{kind} of {size} MiB {label}"),
                    gif(&[(place, 0xff, application(name, size * MIB))]),
                    Expect::Plays,
                ));
            }
        }
        cases.push((
            format!("comment of 20 MiB {label}"),
            gif(&[(place, 0xfe, vec![vec![b'c'; 20 * MIB]])]),
            Expect::Plays,
        ));
    }
    let xmp = |size| (Place::Head, 0xff, application(b"XMP DataXMP", size));
    let icc = |size| (Place::Head, 0xff, application(b"ICCRGBG1012", size));
    for (name, extensions, expect) in [
        // The second XMP replaces the first, which was held until then.
        (
            "a large XMP replaced by a small one",
            vec![xmp(20 * MIB), xmp(MIB / 1024)],
            Expect::Plays,
        ),
        (
            "an XMP and an ICC profile",
            vec![xmp(12 * MIB), icc(12 * MIB)],
            Expect::Plays,
        ),
        (
            "an XMP, an ICC profile, and another XMP",
            vec![xmp(10 * MIB), icc(10 * MIB), xmp(3 * MIB)],
            Expect::Plays,
        ),
        ("an XMP of 40 MiB", vec![xmp(40 * MIB)], Expect::Plays),
        // Together they would pass the host's working set.
        (
            "an XMP and an ICC profile of 40 MiB",
            vec![xmp(40 * MIB), icc(40 * MIB)],
            Expect::Still,
        ),
        // Past the 48 MiB the decoder may gather.
        ("an XMP of 50 MiB", vec![xmp(50 * MIB)], Expect::Still),
    ] {
        cases.push((name.to_string(), gif(&extensions), expect));
    }
    check(cases);
}

#[test]
fn webp_sessions_cover_what_the_container_carries() {
    let _turn = serial();
    let file = include_bytes!("../../../fixtures/webp-lossless/lossy-alpha.webp");
    let find = |kind: &[u8; 4]| {
        let mut at = 12;
        loop {
            let len = u32::from_le_bytes(file[at + 4..at + 8].try_into().unwrap()) as usize;
            let end = at + 8 + len + len % 2;
            if &file[at..at + 4] == kind {
                return file[at..end].to_vec();
            }
            at = end;
        }
    };
    let (alpha, vp8) = (find(b"ALPH"), find(b"VP8 "));
    let frame = [alpha, vp8];
    let animation = |before: &[Vec<u8>], after: &[Vec<u8>], flags: u8| {
        let mut chunks = vec![vp8x(flags | 0x12, 512, 384)];
        chunks.extend_from_slice(before);
        chunks.push(chunk(b"ANIM", &[0; 6]));
        chunks.push(anmf(512, 384, &frame));
        chunks.push(anmf(512, 384, &frame));
        chunks.extend_from_slice(after);
        riff(&chunks)
    };
    let big = |kind: &[u8; 4], len: usize| chunk(kind, &vec![b'm'; len]);
    let mut cases = vec![("plain".to_string(), animation(&[], &[], 0), Expect::Plays)];
    for size in [1, 20] {
        cases.push((
            format!("ICCP of {size} MiB"),
            animation(&[big(b"ICCP", size * MIB)], &[], 0x20),
            Expect::Plays,
        ));
        cases.push((
            format!("EXIF of {size} MiB"),
            animation(&[], &[big(b"EXIF", size * MIB)], 0x08),
            Expect::Plays,
        ));
        cases.push((
            format!("XMP of {size} MiB"),
            animation(&[], &[big(b"XMP ", size * MIB)], 0x04),
            Expect::Plays,
        ));
    }
    check(cases);
}

/// A GIF whose XMP and ICC buffers alone pass the host's working set opens
/// as a still before the decoder gathers them.
#[test]
fn gifs_whose_extensions_pass_the_budget_are_refused_before_they_are_gathered() {
    let _turn = serial();
    let file = gif(&[
        (Place::Head, 0xff, application(b"XMP DataXMP", 40 * MIB)),
        (Place::Head, 0xff, application(b"ICCRGBG1012", 40 * MIB)),
    ]);
    let source: Box<dyn ByteSource> = Box::new(Memory(file));
    let baseline = LIVE.load(Ordering::Relaxed);
    PEAK.store(baseline, Ordering::Relaxed);
    let opened = AnimatedProvider::default().open(source).map(|_| ());
    let held = PEAK.load(Ordering::Relaxed) - baseline;
    assert_eq!(opened, Err(ProviderError::Unsupported));
    assert!(held < MIB, "{held} bytes held to refuse it");
}

/// Animations at the frame cap price the tables of their frames.
#[test]
fn sessions_at_the_frame_cap_cover_their_frame_tables() {
    let _turn = serial();
    let count = MAX_FRAMES;
    let mut png = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut png, 1, 1);
        encoder.set_color(png::ColorType::Rgba);
        encoder
            .set_animated(u32::try_from(count).unwrap(), 0)
            .unwrap();
        let mut writer = encoder.write_header().unwrap();
        for _ in 0..count {
            writer.write_image_data(&[1, 2, 3, 255]).unwrap();
        }
        writer.finish().unwrap();
    }
    let mut gif = Vec::new();
    {
        let mut encoder = Encoder::new(&mut gif, 1, 1, &[0, 0, 0, 255, 255, 255]).unwrap();
        encoder.set_repeat(Repeat::Infinite).unwrap();
        let mut frame = Frame::from_indexed_pixels(1, 1, vec![0], None);
        frame.delay = 10;
        for _ in 0..count {
            encoder.write_frame(&frame).unwrap();
        }
    }
    // The same frames, of which the animation control declares two: the
    // scan keeps no more controls than that.
    let mut two = png.clone();
    let actl = two.windows(4).position(|window| window == b"acTL").unwrap() - 4;
    let declaring = png_chunk(b"acTL", &[0, 0, 0, 2, 0, 0, 0, 0]);
    two.splice(actl..actl + declaring.len(), declaring);
    let lossless = chunk(b"VP8L", &Image::constant(1, 1, [1, 2, 3, 255]).write());
    let mut chunks = vec![vp8x(0x12, 1, 1), chunk(b"ANIM", &[0; 6])];
    chunks.extend(std::iter::repeat_n(anmf(1, 1, &[lossless]), count));
    check(vec![
        ("APNG".into(), png, Expect::Plays),
        ("APNG declaring two frames".into(), two, Expect::Plays),
        ("GIF".into(), gif, Expect::Plays),
        ("WebP".into(), riff(&chunks), Expect::Plays),
    ]);
}

/// A 16 by 16 APNG declaring two frames, of `chunks` after the signature,
/// `IHDR` and `acTL`, built by kind: `C` a frame control, `I` and `F` a
/// frame's data as `IDAT` or `fdAT`, `E` a 65 MiB `eXIf`.
fn apng_of(chunks: &str) -> Vec<u8> {
    let data = frame_data();
    let mut ihdr = 16u32.to_be_bytes().to_vec();
    ihdr.extend_from_slice(&16u32.to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
    let mut actl = 2u32.to_be_bytes().to_vec();
    actl.extend_from_slice(&0u32.to_be_bytes());
    let mut out = [
        b"\x89PNG\r\n\x1a\n".to_vec(),
        png_chunk(b"IHDR", &ihdr),
        png_chunk(b"acTL", &actl),
    ]
    .concat();
    let mut sequence = 0u32;
    let mut next = || {
        sequence += 1;
        (sequence - 1).to_be_bytes().to_vec()
    };
    for kind in chunks.chars() {
        out.extend(match kind {
            'C' => {
                let mut payload = next();
                for field in [16u32, 16, 0, 0] {
                    payload.extend_from_slice(&field.to_be_bytes());
                }
                payload.extend_from_slice(&[0, 10, 0, 100, 0, 0]);
                png_chunk(b"fcTL", &payload)
            }
            'I' => png_chunk(b"IDAT", &data),
            'F' => png_chunk(b"fdAT", &[next(), data.clone()].concat()),
            'E' => exif(65 * MIB),
            other => panic!("no chunk {other}"),
        });
    }
    out.extend(png_chunk(b"IEND", b""));
    out
}

/// Where the png crate would read an `eXIf` that its buffers could not
/// hold within the working set, the APNG opens as a still.
#[test]
fn every_exif_the_decoder_may_read_counts() {
    let _turn = serial();
    check(vec![
        // The decoder keeps only the last of two frame controls in a row,
        // so the scan's frames no longer matched its own: it had counted
        // the second frame done at the first data, then skipped an `eXIf`
        // the decoder buffered on its way to the second frame's data.
        (
            "two controls in a row".into(),
            apng_of("CCICF"),
            Expect::Still,
        ),
        (
            "an eXIf after two controls in a row".into(),
            apng_of("CCIECF"),
            Expect::Still,
        ),
        // A control without data is no frame: decoding it read on to
        // `IEND`, through any `eXIf` on the way, and held 193.1 MiB.
        (
            "a control without data".into(),
            apng_of("CIC"),
            Expect::Still,
        ),
        (
            "an eXIf after a control without data".into(),
            apng_of("CICE"),
            Expect::Still,
        ),
        (
            "an eXIf before a control without data".into(),
            apng_of("CIEC"),
            Expect::Still,
        ),
        // After the last frame's data, it is never read.
        ("after the frames".into(), apng_of("CICFE"), Expect::Plays),
    ]);
}

/// The png crate skips an `eXIf` whose CRC fails once it has buffered it,
/// then keeps a later one, so the copy it keeps may be the larger.
#[test]
fn a_larger_exif_after_one_whose_crc_fails_counts_as_the_copy() {
    let _turn = serial();
    let mut damaged = exif(MIB);
    let last = damaged.len() - 1;
    damaged[last] ^= 0xff;
    check(vec![(
        "a damaged eXIf, then a larger one".into(),
        apng(&[(Place::Head, damaged), (Place::Head, exif(30 * MIB))]),
        Expect::Plays,
    )]);
}
