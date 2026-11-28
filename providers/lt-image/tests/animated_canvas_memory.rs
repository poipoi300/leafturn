//! What an animated session declares covers what it holds while it plays
//! frames as large as its canvas, as a counting allocator measures it: the
//! frame buffer every container decodes into and the area a
//! restore-to-previous frame saves, which grew by doubling past their
//! price, and the rows the png crate allocates before the session checks
//! its canvas.

#[path = "../../../fixtures/large-stills/allocation.rs"]
mod allocation;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use allocation::{LIVE, PEAK};
use gif::{DisposalMethod, Encoder, Frame, Repeat};
use lt_format_api::{
    ByteSource, DecodeRequest, DecodeTarget, FormatProvider as _, FrameShape, FrameSink,
    ProviderError, ReadError,
};
use lt_image::AnimatedProvider;

/// The host's working-set limit.
const WORKING_SET: u64 = 128 << 20;

/// One counter serves the whole binary, so tests take turns.
static SERIAL: Mutex<()> = Mutex::new(());

fn serial() -> MutexGuard<'static, ()> {
    SERIAL.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A source whose bytes can be swapped after open.
struct Memory(Arc<Mutex<Vec<u8>>>);

impl ByteSource for Memory {
    fn len(&self) -> Option<u64> {
        Some(self.0.lock().unwrap().len() as u64)
    }

    fn read_at(&self, offset: u64, bytes: &mut [u8]) -> Result<usize, ReadError> {
        let file = self.0.lock().unwrap();
        let start = usize::try_from(offset)
            .unwrap_or(usize::MAX)
            .min(file.len());
        let len = bytes.len().min(file.len() - start);
        bytes[..len].copy_from_slice(&file[start..start + len]);
        Ok(len)
    }
}

/// [`Memory`] that does not know its length.
struct Unsized(Arc<Mutex<Vec<u8>>>);

impl ByteSource for Unsized {
    fn len(&self) -> Option<u64> {
        None
    }

    fn read_at(&self, offset: u64, bytes: &mut [u8]) -> Result<usize, ReadError> {
        Memory(Arc::clone(&self.0)).read_at(offset, bytes)
    }
}

/// Which file a read serves, by its count from 1, or none for the end.
type Plan = fn(usize) -> Option<usize>;

/// A source of no known length whose reads each serve the file `plan`
/// names.
struct Scripted {
    reads: AtomicUsize,
    files: Vec<Vec<u8>>,
    plan: Plan,
}

impl ByteSource for Scripted {
    fn len(&self) -> Option<u64> {
        None
    }

    fn read_at(&self, offset: u64, bytes: &mut [u8]) -> Result<usize, ReadError> {
        let read = self.reads.fetch_add(1, Ordering::Relaxed) + 1;
        let Some(file) = (self.plan)(read) else {
            return Ok(0);
        };
        Memory(Arc::new(Mutex::new(self.files[file].clone()))).read_at(offset, bytes)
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

fn request(index: u32) -> DecodeRequest {
    DecodeRequest {
        index,
        target: DecodeTarget::Full,
    }
}

/// Opens `file` as an animation and plays every frame; the working set it
/// declared and the most it held.
fn measure(file: Vec<u8>) -> (u64, u64) {
    let source: Box<dyn ByteSource> = Box::new(Memory(Arc::new(Mutex::new(file))));
    let baseline = LIVE.load(Ordering::Relaxed);
    PEAK.store(baseline, Ordering::Relaxed);
    let mut session = AnimatedProvider::default().open(source).unwrap();
    let description = session.describe().unwrap();
    for index in 0..u32::try_from(description.frames.len()).unwrap() {
        session.decode(&request(index), &mut Discard).unwrap();
    }
    let held = (PEAK.load(Ordering::Relaxed) - baseline) as u64;
    drop(session);
    (description.peak_working_set, held)
}

const WIDTH: u32 = 2048;
const HEIGHT: u32 = 2049;

/// A `WIDTH` by `HEIGHT` APNG of whole-canvas frames, the second restoring
/// what was under it, with an `eXIf` chunk of `exif` bytes when non-zero.
fn apng(exif: usize) -> Vec<u8> {
    let mut out = Vec::new();
    let mut encoder = png::Encoder::new(&mut out, WIDTH, HEIGHT);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_compression(png::Compression::Fast);
    encoder.set_animated(3, 0).unwrap();
    let mut writer = encoder.write_header().unwrap();
    if exif > 0 {
        let mut payload = b"MM\0\x2a\0\0\0\x08".to_vec();
        payload.resize(exif, 0);
        writer
            .write_chunk(png::chunk::ChunkType(*b"eXIf"), &payload)
            .unwrap();
    }
    let pixels = (WIDTH * HEIGHT) as usize;
    for (color, dispose) in [
        ([255, 0, 0, 255], png::DisposeOp::None),
        ([0, 255, 0, 128], png::DisposeOp::Previous),
        ([0, 0, 255, 255], png::DisposeOp::None),
    ] {
        writer.set_dispose_op(dispose).unwrap();
        writer.write_image_data(&color.repeat(pixels)).unwrap();
    }
    writer.finish().unwrap();
    out
}

/// A `WIDTH` by `HEIGHT` GIF of whole-screen frames, the second restoring
/// what was under it.
fn gif() -> Vec<u8> {
    let mut out = Vec::new();
    {
        let palette = [255, 0, 0, 0, 255, 0, 0, 0, 255];
        let mut encoder = Encoder::new(&mut out, 2048, 2049, &palette).unwrap();
        encoder.set_repeat(Repeat::Infinite).unwrap();
        let pixels = (WIDTH * HEIGHT) as usize;
        for (index, dispose) in [
            (0, DisposalMethod::Keep),
            (1, DisposalMethod::Previous),
            (2, DisposalMethod::Keep),
        ] {
            let mut frame = Frame::from_indexed_pixels(2048, 2049, vec![index; pixels], None);
            frame.dispose = dispose;
            frame.delay = 10;
            encoder.write_frame(&frame).unwrap();
        }
    }
    out
}

#[test]
fn canvas_sized_frames_and_saved_areas_stay_within_the_declaration() {
    let _turn = serial();
    let mut report = String::new();
    for (name, file) in [
        ("APNG", apng(0)),
        ("APNG with a 15 MiB eXIf", apng(15 << 20)),
        ("GIF", gif()),
    ] {
        let (declared, held) = measure(file);
        println!("{name}: declared {declared}, held {held}");
        if held > declared || declared > WORKING_SET {
            report.push_str(&format!("{name}: declared {declared}, held {held}\n"));
        }
    }
    assert!(report.is_empty(), "{report}");
}

/// The most a decode holds when the source has changed to a `width` by 2
/// APNG since a 4 by 2 one opened, which the canvas check refuses.
fn refused_canvas(width: u32) -> u64 {
    let still = |width: u32| {
        let mut out = Vec::new();
        let mut encoder = png::Encoder::new(&mut out, width, 2);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_animated(2, 0).unwrap();
        let mut writer = encoder.write_header().unwrap();
        for _ in 0..2 {
            writer
                .write_image_data(&vec![7; (width * 8) as usize])
                .unwrap();
        }
        writer.finish().unwrap();
        out
    };
    let bytes = Arc::new(Mutex::new(still(4)));
    let mut session = AnimatedProvider::default()
        .open(Box::new(Memory(Arc::clone(&bytes))))
        .unwrap();
    *bytes.lock().unwrap() = still(width);
    let baseline = LIVE.load(Ordering::Relaxed);
    PEAK.store(baseline, Ordering::Relaxed);
    let refused = session.decode(&request(0), &mut Discard);
    assert!(
        matches!(refused, Err(ProviderError::Corrupt(_))),
        "{refused:?}"
    );
    (PEAK.load(Ordering::Relaxed) - baseline) as u64
}

/// The canvas is compared before the png crate allocates its rows, which
/// for a canvas 16,384 pixels wide are 128 KiB.
#[test]
fn a_changed_apng_canvas_is_refused_before_its_rows_are_allocated() {
    let _turn = serial();
    let (narrow, wide) = (refused_canvas(2), refused_canvas(16_384));
    println!("refused 2 wide: {narrow}, 16,384 wide: {wide}");
    assert!(wide < narrow + (16 << 10), "{narrow} then {wide}");
}

/// A GIF on a `screen` of frames of the given sizes, each restoring what
/// was under it.
fn growing_gif(screen: (u16, u16), frames: &[(u16, u16)]) -> Vec<u8> {
    let mut out = Vec::new();
    {
        let palette = [255, 0, 0, 0, 255, 0];
        let mut encoder = Encoder::new(&mut out, screen.0, screen.1, &palette).unwrap();
        encoder.set_repeat(Repeat::Infinite).unwrap();
        for (index, &(width, height)) in frames.iter().enumerate() {
            let pixels = usize::from(width) * usize::from(height);
            let mut frame = Frame::from_indexed_pixels(
                width,
                height,
                vec![u8::from(index % 2 == 1); pixels],
                None,
            );
            frame.dispose = DisposalMethod::Previous;
            frame.delay = 10;
            encoder.write_frame(&frame).unwrap();
        }
    }
    out
}

/// The gif crate grows its plane of palette indices by doubling, so frames
/// that each need a little more than the last hold the old plane beside
/// one twice its size.
#[test]
fn growing_gif_frames_past_the_limit_open_as_stills() {
    let _turn = serial();
    // Frames hanging off their screen: 132.1 MiB held against 109.0 MiB
    // declared, past the host's limit, so it opens as a still now.
    let hanging = growing_gif((2048, 3072), &[(4096, 3071), (4096, 3072)]);
    let source: Box<dyn ByteSource> = Box::new(Memory(Arc::new(Mutex::new(hanging))));
    let refused = AnimatedProvider::default().open(source).map(|_| ());
    assert_eq!(refused, Err(ProviderError::Unsupported));
}

#[test]
fn growing_gif_frames_within_their_screen_stay_within_the_declaration() {
    let _turn = serial();
    // 84.0 MB held against 82.8 MB declared.
    let (declared, held) = measure(growing_gif(
        (2048, 3072),
        &[(2048, 2048), (2048, 2049), (2048, 3072)],
    ));
    println!("in the screen: declared {declared}, held {held}");
    assert!(
        held <= declared && declared <= WORKING_SET,
        "declared {declared}, held {held}"
    );
}

/// A frame that is no longer interlaced when it decodes needs a plane of
/// palette indices the size of the frame, not of a row, so the decode
/// refuses it before the gif crate grows its plane.
#[test]
fn a_gif_frame_no_longer_interlaced_is_refused_before_its_plane_grows() {
    let _turn = serial();
    let mut file = Vec::new();
    {
        let mut encoder = Encoder::new(&mut file, 2048, 2048, &[255, 0, 0, 0, 255, 0]).unwrap();
        for index in 0..2u8 {
            let mut frame = Frame::from_indexed_pixels(2048, 2048, vec![index; 2048 * 2048], None);
            frame.interlaced = true;
            frame.delay = 10;
            encoder.write_frame(&frame).unwrap();
        }
    }
    let bytes = Arc::new(Mutex::new(file.clone()));
    let mut session = AnimatedProvider::default()
        .open(Box::new(Memory(Arc::clone(&bytes))))
        .unwrap();
    // Clear each image descriptor's interlace flag.
    let mut at = 0;
    while let Some(found) = file[at..]
        .windows(10)
        .position(|bytes| bytes[0] == 0x2c && bytes[5..9] == [0, 8, 0, 8])
    {
        at += found;
        file[at + 9] &= !0x40;
        at += 10;
    }
    *bytes.lock().unwrap() = file;
    let baseline = LIVE.load(Ordering::Relaxed);
    PEAK.store(baseline, Ordering::Relaxed);
    let refused = session.decode(&request(0), &mut Discard);
    let held = (PEAK.load(Ordering::Relaxed) - baseline) as u64;
    println!("no longer interlaced: {refused:?}, held {held}");
    assert!(
        matches!(refused, Err(ProviderError::Corrupt(_))),
        "{refused:?}, held {held}"
    );
}

/// Opens `before` from a source that holds `after` once open, and decodes
/// frame 0: what it answered and the most it held while it decoded.
fn changed_after_open(before: Vec<u8>, after: Vec<u8>) -> (Result<(), ProviderError>, u64, u64) {
    changed_after_open_from(before, after, |bytes| Box::new(Memory(bytes)))
}

/// [`changed_after_open`] from the source `source` makes of the bytes.
fn changed_after_open_from(
    before: Vec<u8>,
    after: Vec<u8>,
    source: impl FnOnce(Arc<Mutex<Vec<u8>>>) -> Box<dyn ByteSource>,
) -> (Result<(), ProviderError>, u64, u64) {
    let bytes = Arc::new(Mutex::new(before));
    let mut session = AnimatedProvider::default()
        .open(source(Arc::clone(&bytes)))
        .unwrap();
    let declared = session.describe().unwrap().peak_working_set;
    *bytes.lock().unwrap() = after;
    let baseline = LIVE.load(Ordering::Relaxed);
    PEAK.store(baseline, Ordering::Relaxed);
    let decoded = session.decode(&request(0), &mut Discard);
    let held = (PEAK.load(Ordering::Relaxed) - baseline) as u64;
    (decoded, declared, held)
}

/// An application extension named `name` of `len` bytes in sub-blocks.
fn application(name: &[u8; 11], len: usize) -> Vec<u8> {
    let mut out = vec![0x21, 0xff, 11];
    out.extend_from_slice(name);
    for block in vec![b'x'; len].chunks(255) {
        out.push(u8::try_from(block.len()).unwrap());
        out.extend_from_slice(block);
    }
    out.push(0);
    out
}

/// Metadata a codec gathers that appears after open is refused before the
/// codec reads it: 40 MiB each of XMP and ICC in a GIF had held 159.7 MiB,
/// and a 65 MiB `eXIf` in an APNG 193.1 MiB, against 1 MiB declared.
#[test]
fn metadata_added_after_open_is_refused_before_it_is_gathered() {
    let _turn = serial();
    let mut report = String::new();
    let small = growing_gif((4, 4), &[(4, 4), (4, 4)]);
    // After the screen and its two-color table.
    let mut gathered = small[..13 + 6].to_vec();
    gathered.extend(application(b"XMP DataXMP", 40 << 20));
    gathered.extend(application(b"ICCRGBG1012", 40 << 20));
    gathered.extend_from_slice(&small[13 + 6..]);
    let mut apng = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut apng, 4, 4);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_animated(2, 0).unwrap();
        let mut writer = encoder.write_header().unwrap();
        for _ in 0..2 {
            writer.write_image_data(&[7; 64]).unwrap();
        }
        writer.finish().unwrap();
    }
    let mut exif = b"MM\0\x2a\0\0\0\x08".to_vec();
    exif.resize(65 << 20, 0);
    let mut tagged = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut tagged, 4, 4);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_animated(2, 0).unwrap();
        let mut writer = encoder.write_header().unwrap();
        writer
            .write_chunk(png::chunk::ChunkType(*b"eXIf"), &exif)
            .unwrap();
        for _ in 0..2 {
            writer.write_image_data(&[7; 64]).unwrap();
        }
        writer.finish().unwrap();
    }
    let cases = [
        ("GIF", small.clone(), gathered.clone(), true),
        ("GIF of no known length", small, gathered, false),
        ("APNG", apng, tagged, true),
    ];
    for (name, before, after, known) in cases {
        let (decoded, declared, held) = if known {
            changed_after_open(before, after)
        } else {
            changed_after_open_from(before, after, |bytes| Box::new(Unsized(bytes)))
        };
        println!("{name}: {decoded:?}, declared {declared}, held {held}");
        if !matches!(decoded, Err(ProviderError::Corrupt(_))) || held > declared {
            report.push_str(&format!(
                "{name}: {decoded:?}, declared {declared}, held {held}\n"
            ));
        }
    }
    assert!(report.is_empty(), "{report}");
}

/// A GIF's extensions are pinned as far as the walk that priced them read,
/// through the byte that ends them, or the GIF opens as no animation. A
/// source that served the pin short of that walk and then 40 MiB each of
/// XMP and ICC held 159.7 MiB against 1 MiB declared; one cut short in its
/// extensions for both walks, then grown, held as much.
#[test]
fn a_gif_head_read_short_is_never_read_past_unchecked() {
    let _turn = serial();
    let small = growing_gif((4, 4), &[(4, 4), (4, 4)]);
    let mut gathered = small[..13 + 6].to_vec();
    gathered.extend(application(b"XMP DataXMP", 40 << 20));
    gathered.extend(application(b"ICCRGBG1012", 40 << 20));
    gathered.extend_from_slice(&small[13 + 6..]);
    let cut = gathered[..13 + 6 + 100].to_vec();
    // Reads: the sniff, the first walk, the pin, the second walk, then the
    // decoder. The pin meets an end after the screen; the cut GIF serves
    // both walks and the pin, and grows for the decoder.
    let cases: [(&str, Vec<Vec<u8>>, Plan); 2] = [
        (
            "pinned short",
            vec![small, gathered[..13].to_vec(), gathered.clone()],
            |read| match read {
                3 => Some(1),
                4 => None,
                7.. => Some(2),
                _ => Some(0),
            },
        ),
        ("cut in its extensions", vec![cut, gathered], |read| {
            Some(usize::from(read >= 7))
        }),
    ];
    let mut report = String::new();
    for (name, files, plan) in cases {
        let source = Scripted {
            reads: AtomicUsize::new(0),
            files,
            plan,
        };
        let baseline = LIVE.load(Ordering::Relaxed);
        PEAK.store(baseline, Ordering::Relaxed);
        let opened = AnimatedProvider::default()
            .open(Box::new(source))
            .map(|mut session| {
                session
                    .describe()
                    .map(|described| described.peak_working_set)
            });
        let held = (PEAK.load(Ordering::Relaxed) - baseline) as u64;
        println!("{name}: {opened:?}, held {held}");
        let refused = match name {
            "pinned short" => matches!(opened, Err(ProviderError::Corrupt(_))),
            _ => matches!(opened, Err(ProviderError::Unsupported)),
        };
        if !refused || held > 1 << 20 {
            report.push_str(&format!("{name}: {opened:?}, held {held}\n"));
        }
    }
    assert!(report.is_empty(), "{report}");
}

/// The decoder reads the header of a chunk after the last frame's data,
/// but nothing of it, so an `eXIf` there that the scan never priced still
/// lets the last frame decode.
#[test]
fn an_exif_after_the_last_frame_never_stops_it_decoding() {
    let _turn = serial();
    let mut file = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut file, 4, 4);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_animated(2, 0).unwrap();
        let mut writer = encoder.write_header().unwrap();
        for _ in 0..2 {
            writer.write_image_data(&[7; 64]).unwrap();
        }
        let mut exif = b"MM\0\x2a\0\0\0\x08".to_vec();
        exif.resize(65 << 20, 0);
        writer
            .write_chunk(png::chunk::ChunkType(*b"eXIf"), &exif)
            .unwrap();
        writer.finish().unwrap();
    }
    let (declared, held) = measure(file);
    println!("an eXIf after the frames: declared {declared}, held {held}");
    assert!(held <= declared, "declared {declared}, held {held}");
}
