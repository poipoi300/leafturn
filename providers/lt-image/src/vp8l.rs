//! A pre-scan of the lossless WebP bitstream, VP8L, that prices what
//! image-webp 0.2.4's lossless decoder allocates (RFC 163).
//!
//! image-webp's memory limit misses its lossless decoder. A stream names up
//! to 65,536 groups of five prefix codes, each built into a table and a
//! tree, and a code-length code of one symbol gives every code length
//! without a bit, so ten bytes of stream can make a group of 68 KiB. The
//! pre-scan reads a bitstream as image-webp's `lossless.rs` and
//! `huffman.rs` do, with the same checks and the same refills of the bit
//! buffer, and follows the decoder's allocations and frees in order. It
//! reads the transform images and the entropy image, whose pixels name the
//! groups, token by token without keeping a pixel, and stops before the
//! main image's pixels, which allocate nothing. A read takes a bit, or
//! settles a run of code lengths or pixels at once, so the scan takes time
//! linear in the stream and holds only one image's codes.
//!
//! One departure: a prefix code that over-subscribes its code space is
//! refused. image-webp checks a code in 16-bit arithmetic that wraps, so
//! it panics on some such codes in a debug build and builds a corrupt
//! table from others.

use std::io::{BufRead, ErrorKind, Read, Seek, SeekFrom, Take};
use std::ops::Range;

use lt_format_api::ProviderError;

use crate::io_error;

/// Bytes in a machine word, which sizes image-webp's tree types.
const WORD: u64 = (usize::BITS / 8) as u64;
/// A `HuffmanTreeNode`: a word of payload beside its tag.
const NODE_BYTES: u64 = 2 * WORD;
/// A `HuffmanTree`: two vectors and a mask, its variants told apart by a
/// niche in them.
const TREE_BYTES: u64 = 7 * WORD;
/// A `HuffmanCodeGroup` of five trees.
const GROUP_BYTES: u64 = 5 * TREE_BYTES;
/// A first-level table entry.
const ENTRY_BYTES: u64 = 4;
/// The 19 `u16` code-length code lengths.
const CODE_LENGTH_BYTES: u64 = 2 * 19;
/// The transform order's first push: the least a `Vec<u8>` allocates.
const ORDER_BYTES: u64 = 8;
/// The longest code a first-level table resolves; longer ones continue in
/// the tree.
const TABLE_BITS: usize = 10;
/// The order code-length code lengths are stored in.
const CODE_LENGTH_ORDER: [u16; 19] = [
    17, 18, 0, 1, 2, 3, 4, 5, 16, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15,
];
/// Symbols of a group's codes, the green one without its colour cache:
/// green with backward-reference lengths, red, blue, alpha and distance.
const ALPHABETS: [u16; 5] = [256 + 24, 256, 256, 256, 40];
const GREEN: usize = 0;
const RED: usize = 1;
const BLUE: usize = 2;
const ALPHA: usize = 3;
const DISTANCE: usize = 4;
/// The neighbourhood that the first 120 distance codes name, as offsets
/// across and down.
#[rustfmt::skip]
const DISTANCE_MAP: [(i8, i8); 120] = [
    (0, 1),  (1, 0),  (1, 1),  (-1, 1), (0, 2),  (2, 0),  (1, 2),  (-1, 2),
    (2, 1),  (-2, 1), (2, 2),  (-2, 2), (0, 3),  (3, 0),  (1, 3),  (-1, 3),
    (3, 1),  (-3, 1), (2, 3),  (-2, 3), (3, 2),  (-3, 2), (0, 4),  (4, 0),
    (1, 4),  (-1, 4), (4, 1),  (-4, 1), (3, 3),  (-3, 3), (2, 4),  (-2, 4),
    (4, 2),  (-4, 2), (0, 5),  (3, 4),  (-3, 4), (4, 3),  (-4, 3), (5, 0),
    (1, 5),  (-1, 5), (5, 1),  (-5, 1), (2, 5),  (-2, 5), (5, 2),  (-5, 2),
    (4, 4),  (-4, 4), (3, 5),  (-3, 5), (5, 3),  (-5, 3), (0, 6),  (6, 0),
    (1, 6),  (-1, 6), (6, 1),  (-6, 1), (2, 6),  (-2, 6), (6, 2),  (-6, 2),
    (4, 5),  (-4, 5), (5, 4),  (-5, 4), (3, 6),  (-3, 6), (6, 3),  (-6, 3),
    (0, 7),  (7, 0),  (1, 7),  (-1, 7), (5, 5),  (-5, 5), (7, 1),  (-7, 1),
    (4, 6),  (-4, 6), (6, 4),  (-6, 4), (2, 7),  (-2, 7), (7, 2),  (-7, 2),
    (3, 7),  (-3, 7), (7, 3),  (-7, 3), (5, 6),  (-5, 6), (6, 5),  (-6, 5),
    (8, 0),  (4, 7),  (-4, 7), (7, 4),  (-7, 4), (8, 1),  (8, 2),  (6, 6),
    (-6, 6), (8, 3),  (5, 7),  (-5, 7), (7, 5),  (-7, 5), (8, 4),  (6, 7),
    (-6, 7), (7, 6),  (-7, 6), (8, 5),  (7, 7),  (-7, 7), (8, 6),  (8, 7),
];

/// The most image-webp's `LosslessDecoder::decode_frame` holds at once,
/// beyond the output it decodes into, for a `VP8L` payload whose container
/// sizes it as `size`.
///
/// # Errors
///
/// `Corrupt` for a bitstream image-webp refuses before its main image's
/// pixels, or with an over-subscribed prefix code; the input's own errors.
pub(crate) fn lossless_peak(input: impl BufRead, size: (u32, u32)) -> Result<u64, ProviderError> {
    let mut scan = Scan::new(input);
    if scan.bits.read(8)? != 0x2f {
        return Err(corrupt("no lossless signature"));
    }
    let width = scan.bits.read(14)? + 1;
    let height = scan.bits.read(14)? + 1;
    if (width, height) != size {
        return Err(corrupt("the bitstream and its container differ in size"));
    }
    // The alpha hint.
    scan.bits.read(1)?;
    if scan.bits.read(3)? != 0 {
        return Err(corrupt("an unknown lossless version"));
    }
    scan.frame(narrow(width), narrow(height))
}

/// The same for an `ALPH` payload of a `size` image: its header byte, then
/// a bitstream without a header when it is compressed losslessly.
///
/// # Errors
///
/// As [`lossless_peak`], and `Corrupt` for an unknown preprocessing or
/// compression method.
pub(crate) fn alpha_peak(mut input: impl BufRead, size: (u16, u16)) -> Result<u64, ProviderError> {
    let mut header = [0];
    input.read_exact(&mut header).map_err(io_error)?;
    if (header[0] >> 4) & 0b11 > 1 {
        return Err(corrupt("an unknown alpha preprocessing method"));
    }
    match header[0] & 0b11 {
        0 => Ok(0),
        1 => Scan::new(input).frame(size.0, size.1),
        _ => Err(corrupt("an unknown alpha compression method")),
    }
}

/// What `WebPDecoder::read_image` holds in the lossless decoder for the
/// WebP in `input`, which image-webp opened and sized as `size`: a
/// lossless image, an animation's first frame, or a lossy image's alpha.
/// Chunks are found as `read_data` files them, quirks included, so the
/// bitstream priced is the one image-webp decodes.
///
/// # Errors
///
/// As [`lossless_peak`] and [`alpha_peak`] for the bitstream decoded.
pub(crate) fn image_peak(
    mut input: impl BufRead + Seek,
    size: (u32, u32),
) -> Result<u64, ProviderError> {
    let mut head = [0; 20];
    input.read_exact(&mut head).map_err(io_error)?;
    let riff = u64::from(le32(&head[4..]));
    let first = le32(&head[16..]);
    match &head[12..16] {
        b"VP8L" => lossless_peak(input.take(u64::from(first)), size),
        b"VP8X" => extended_peak(input, riff, first, size),
        _ => Ok(0),
    }
}

/// [`image_peak`] for the extended format, read from just past the
/// `VP8X` chunk header.
fn extended_peak<R: BufRead + Seek>(
    mut input: R,
    riff: u64,
    header: u32,
    canvas: (u32, u32),
) -> Result<u64, ProviderError> {
    let mut flags = [0];
    input.read_exact(&mut flags).map_err(io_error)?;
    // `read_data` keeps each chunk's first occurrence, walking from past
    // `VP8X` for the RIFF size less 12 bytes.
    let mut at = 20 + padded(header);
    let end = at + riff.saturating_sub(12);
    let mut chunks = Chunks::default();
    while at < end {
        let Some((kind, size)) = chunk_header(&mut input, at)? else {
            break;
        };
        chunks.file(kind, at + 8..at + 8 + u64::from(size));
        at += 8 + padded(size);
    }
    if flags[0] & 0x02 != 0 {
        return match chunks.frame {
            Some(frame) => first_frame_peak(input, &frame, canvas),
            None => Ok(0),
        };
    }
    if let Some(frame) = chunks.frame.clone() {
        // It then files the first frame's first two chunks, reading the
        // second header from just past the first one, wherever the first
        // chunk ends.
        let mut at = frame.start + 16;
        let mut reading = at;
        for _ in 0..2 {
            let (kind, size) =
                chunk_header(&mut input, reading)?.ok_or(ProviderError::Truncated)?;
            reading += 8;
            chunks.file(kind, at + 8..at + 8 + u64::from(size));
            at += 8 + padded(size);
            if at + 8 > frame.end {
                break;
            }
        }
    }
    if let Some(range) = chunks.lossless {
        return lossless_peak(taken(input, &range)?, canvas);
    }
    let Some(range) = chunks.alpha.filter(|_| flags[0] & 0x10 != 0) else {
        return Ok(0);
    };
    // The alpha decodes after a keyframe of the canvas size, at most 16,383
    // pixels a side.
    match (u16::try_from(canvas.0), u16::try_from(canvas.1)) {
        (Ok(width), Ok(height)) if width < 16_384 && height < 16_384 => {
            alpha_peak(taken(input, &range)?, (width, height))
        }
        _ => Ok(0),
    }
}

/// An animation's first frame as `read_frame` decodes it. A frame that
/// image-webp refuses before decoding is priced at nothing.
fn first_frame_peak(
    mut input: impl BufRead + Seek,
    frame: &Range<u64>,
    canvas: (u32, u32),
) -> Result<u64, ProviderError> {
    input
        .seek(SeekFrom::Start(frame.start - 8))
        .map_err(io_error)?;
    // The frame's chunk header and fields, and its first chunk's header.
    let mut header = [0; 32];
    if input.read_exact(&mut header).is_err() {
        return Ok(0);
    }
    let field = |at: usize| u32::from_le_bytes([header[at], header[at + 1], header[at + 2], 0]);
    let size = u64::from(le32(&header[4..]));
    let (x, y) = (field(8) * 2, field(11) * 2);
    let (width, height) = (field(14) + 1, field(17) + 1);
    let chunk = le32(&header[28..]);
    let refused = &header[..4] != b"ANMF"
        || size < 32
        || width > 16_384
        || height > 16_384
        || x + width > canvas.0
        || y + height > canvas.1
        || padded(chunk) + 24 > size;
    if refused {
        return Ok(0);
    }
    let payload = input.take(u64::from(chunk));
    match &header[24..28] {
        b"VP8L" => lossless_peak(payload, (width, height)),
        b"ALPH" if padded(chunk) + 32 <= size => {
            alpha_peak(payload, (narrow(width), narrow(height)))
        }
        _ => Ok(0),
    }
}

/// The chunks `read_image` may decode losslessly, each as first filed.
#[derive(Default)]
struct Chunks {
    lossless: Option<Range<u64>>,
    alpha: Option<Range<u64>>,
    frame: Option<Range<u64>>,
}

impl Chunks {
    /// Files a chunk unless one of its kind came first.
    fn file(&mut self, kind: [u8; 4], payload: Range<u64>) {
        let slot = match &kind {
            b"VP8L" => &mut self.lossless,
            b"ALPH" => &mut self.alpha,
            b"ANMF" => &mut self.frame,
            _ => return,
        };
        slot.get_or_insert(payload);
    }
}

/// The chunk header at `at`, or nothing where the input ends.
fn chunk_header(
    input: &mut (impl Read + Seek),
    at: u64,
) -> Result<Option<([u8; 4], u32)>, ProviderError> {
    input.seek(SeekFrom::Start(at)).map_err(io_error)?;
    let mut header = [0; 8];
    match input.read_exact(&mut header) {
        Ok(()) => Ok(Some((
            header[..4].try_into().expect("four bytes"),
            le32(&header[4..]),
        ))),
        Err(error) if error.kind() == ErrorKind::UnexpectedEof => Ok(None),
        Err(error) => Err(io_error(error)),
    }
}

/// A chunk's payload, as `range_reader` gives it to a decoder.
fn taken<R: Read + Seek>(mut input: R, range: &Range<u64>) -> Result<Take<R>, ProviderError> {
    input.seek(SeekFrom::Start(range.start)).map_err(io_error)?;
    Ok(input.take(range.end - range.start))
}

/// A chunk size rounded up to even, saturating in 32 bits as image-webp's.
fn padded(size: u32) -> u64 {
    u64::from(size.saturating_add(size & 1))
}

fn le32(bytes: &[u8]) -> u32 {
    u32::from_le_bytes(bytes[..4].try_into().expect("four bytes"))
}

/// A size the bitstream or a frame header bounds to 16,384.
fn narrow(size: u32) -> u16 {
    u16::try_from(size).expect("sizes stay within 16,384")
}

fn corrupt(what: &str) -> ProviderError {
    ProviderError::Corrupt(format!("lossless WebP: {what}"))
}

/// The bytes image-webp holds, and the most it held at once.
#[derive(Default)]
struct Ledger {
    live: u64,
    peak: u64,
}

impl Ledger {
    fn alloc(&mut self, bytes: u64) {
        self.live += bytes;
        self.peak = self.peak.max(self.live);
    }

    fn free(&mut self, bytes: u64) {
        self.live -= bytes;
    }
}

/// image-webp's `BitReader`: a 64-bit buffer refilled from `reader` as
/// there, so that a read runs short exactly where the decoder's does.
struct Bits<R> {
    reader: R,
    buffer: u64,
    count: u8,
}

impl<R: BufRead> Bits<R> {
    /// Tops the buffer up to at least 56 bits, or to the input's end.
    fn fill(&mut self) -> Result<(), ProviderError> {
        let mut available = self.reader.fill_buf().map_err(io_error)?;
        if available.len() >= 8 {
            let ahead = u64::from_le_bytes(available[..8].try_into().expect("eight bytes"));
            self.reader.consume(usize::from((63 - self.count) / 8));
            self.buffer |= ahead << self.count;
            self.count |= 56;
            return Ok(());
        }
        while let Some(&byte) = available.first()
            && self.count < 56
        {
            self.buffer |= u64::from(byte) << self.count;
            self.count += 8;
            self.reader.consume(1);
            available = self.reader.fill_buf().map_err(io_error)?;
        }
        Ok(())
    }

    fn peek(&self, count: u8) -> u64 {
        self.buffer & ((1 << count) - 1)
    }

    fn consume(&mut self, count: u8) -> Result<(), ProviderError> {
        if self.count < count {
            return Err(corrupt("the bitstream ends early"));
        }
        self.buffer >>= count;
        self.count -= count;
        Ok(())
    }

    /// Reads `count` bits, at most 16, refilling first when the buffer
    /// holds fewer.
    fn read(&mut self, count: u8) -> Result<u32, ProviderError> {
        if self.count < count {
            self.fill()?;
        }
        let value = u32::try_from(self.peek(count)).expect("at most 16 bits");
        self.consume(count)?;
        Ok(value)
    }
}

/// A prefix code as image-webp's `HuffmanTree` reads with it.
enum Code {
    /// One symbol, read without a bit.
    Single(u16),
    /// A simple code's two symbols, a bit each.
    Two([u16; 2]),
    /// A canonical code built from code lengths.
    Canonical(Canonical),
}

struct Canonical {
    /// Codes of each length.
    counts: [u32; 16],
    /// Symbols by length, then by value: the canonical order.
    symbols: Vec<u16>,
    /// The bits the first-level table resolves.
    table_bits: u8,
}

impl Canonical {
    /// The symbol whose code starts `bits`, read from the low bit as the
    /// code's high bit, and the code's length. A complete code holds every
    /// run of 15 bits.
    fn decode(&self, bits: u64) -> (u16, u8) {
        let (mut code, mut first, mut index) = (0, 0, 0);
        let mut length = 1;
        loop {
            code |= usize::from(bits >> (length - 1) & 1 == 1);
            let count = self.counts[usize::from(length)] as usize;
            if code < first + count {
                return (self.symbols[index + code - first], length);
            }
            index += count;
            first = (first + count) << 1;
            code <<= 1;
            length += 1;
        }
    }
}

/// Code lengths as `read_huffman_code_lengths` writes them, kept as a
/// histogram, and symbol by symbol when the code is to be read with.
struct Lengths {
    counts: [u32; 16],
    /// The first symbol with a length: a one-symbol code's symbol.
    first: Option<u16>,
    every: Option<Vec<u8>>,
}

impl Lengths {
    fn new(symbols: u16, keep: bool) -> Self {
        Self {
            counts: [0; 16],
            first: None,
            every: keep.then(|| vec![0; usize::from(symbols)]),
        }
    }

    /// Gives `count` symbols from `symbol` a length below 16.
    fn run(&mut self, symbol: u16, count: u16, length: u8) {
        if length == 0 {
            return;
        }
        self.counts[usize::from(length)] += u32::from(count);
        self.first.get_or_insert(symbol);
        if let Some(every) = &mut self.every {
            every[usize::from(symbol)..usize::from(symbol + count)].fill(length);
        }
    }

    /// What `build_implicit` makes of the lengths: the code, when kept or
    /// of one symbol, and the bytes of its table and tree. Refuses what
    /// image-webp refuses, and over-subscribed codes.
    fn build(self) -> Result<(Option<Code>, u64), ProviderError> {
        let symbols: u32 = self.counts.iter().sum();
        if symbols == 0 {
            return Err(corrupt("a prefix code without symbols"));
        }
        if symbols == 1 {
            return Ok((self.first.map(Code::Single), 0));
        }
        let space: u64 = (1..16)
            .map(|length| u64::from(self.counts[length]) << (15 - length))
            .sum();
        if space != 1 << 15 {
            return Err(corrupt("an incomplete or over-subscribed prefix code"));
        }
        let longest = self.counts.iter().rposition(|&count| count != 0);
        let table_bits = longest.unwrap_or(0).min(TABLE_BITS);
        let long: u32 = self.counts[table_bits + 1..].iter().sum();
        let bytes = (ENTRY_BYTES << table_bits) + 2 * u64::from(long) * NODE_BYTES;
        let code = self.every.map(|every| {
            let mut next = [0; 16];
            let mut at = 0;
            for (length, &count) in self.counts.iter().enumerate().skip(1) {
                next[length] = at;
                at += count as usize;
            }
            let mut symbols = vec![0; at];
            for (symbol, &length) in (0..).zip(&every) {
                if length != 0 {
                    symbols[next[usize::from(length)]] = symbol;
                    next[usize::from(length)] += 1;
                }
            }
            Code::Canonical(Canonical {
                counts: self.counts,
                symbols,
                table_bits: u8::try_from(table_bits).expect("at most 10"),
            })
        });
        Ok((code, bytes))
    }
}

/// The images of a bitstream.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Role {
    /// A transform's image or the entropy image: one group of codes, then
    /// its pixels.
    Sub,
    /// The main image: an entropy image and its groups, read up to its
    /// pixels.
    Main,
}

/// A reading of one bitstream and of what decoding it allocates.
struct Scan<R> {
    bits: Bits<R>,
    ledger: Ledger,
}

impl<R: BufRead> Scan<R> {
    fn new(reader: R) -> Self {
        Self {
            bits: Bits {
                reader,
                buffer: 0,
                count: 0,
            },
            ledger: Ledger::default(),
        }
    }

    /// `decode_frame` past the header of a `width × height` image: the
    /// transforms, the main image's codes, and the colour-indexing
    /// transform's tables. Returns the peak.
    fn frame(mut self, width: u16, height: u16) -> Result<u64, ProviderError> {
        let mut xsize = width;
        let mut seen = [false; 4];
        let mut palette = None;
        while self.bits.read(1)? == 1 {
            let kind = self.bits.read(2)? as usize;
            if seen[kind] {
                return Err(corrupt("a transform used twice"));
            }
            if !seen.contains(&true) {
                self.ledger.alloc(ORDER_BYTES);
            }
            seen[kind] = true;
            match kind {
                // Predictor and colour transforms: an image of blocks,
                // kept until the transforms apply.
                0 | 1 => {
                    let bits = self.bits.read(3)? + 2;
                    let (columns, rows) = (subsample(xsize, bits), subsample(height, bits));
                    self.ledger.alloc(4 * u64::from(columns) * u64::from(rows));
                    self.stream(columns, rows, Role::Sub)?;
                }
                // Colour indexing: a palette image, which also packs pixels.
                3 => {
                    let colours = narrow(self.bits.read(8)? + 1);
                    self.ledger.alloc(4 * u64::from(colours));
                    self.stream(colours, 1, Role::Sub)?;
                    xsize = subsample(xsize, packing(colours));
                    palette = Some(colours);
                }
                // Subtract green has no data.
                _ => {}
            }
        }
        self.stream(xsize, height, Role::Main)?;
        if let Some(colours) = palette {
            // Applying colour indexing builds lookup tables beside the
            // transform images, after the codes are gone.
            self.ledger.alloc(palette_bytes(colours, width));
        }
        Ok(self.ledger.peak)
    }

    /// `decode_image_stream` for an `xsize × ysize` image: the colour
    /// cache, an entropy image for the main image, the groups of codes and
    /// a sub-image's pixels, all freed at its end. Returns the largest
    /// group a sub-image's pixels name.
    fn stream(&mut self, xsize: u16, ysize: u16, role: Role) -> Result<u16, ProviderError> {
        let held = self.ledger.live;
        let cache = if self.bits.read(1)? == 1 {
            let bits = self.bits.read(4)?;
            if !(1..=11).contains(&bits) {
                return Err(corrupt("colour cache bits outside 1 to 11"));
            }
            self.ledger.alloc(4 << bits);
            Some(bits)
        } else {
            None
        };
        let mut groups = 1;
        if role == Role::Main && self.bits.read(1)? == 1 {
            let bits = self.bits.read(3)? + 2;
            let (columns, rows) = (subsample(xsize, bits), subsample(ysize, bits));
            let pixels = u64::from(columns) * u64::from(rows);
            // The entropy image decodes as RGBA, then becomes one `u16`
            // group number a pixel.
            self.ledger.alloc(4 * pixels);
            groups = u32::from(self.stream(columns, rows, Role::Sub)?) + 1;
            self.ledger.alloc(2 * pixels);
            self.ledger.free(4 * pixels);
        }
        let mut alphabets = ALPHABETS;
        alphabets[GREEN] += cache.map_or(0, |bits| 1 << bits);
        let mut codes = Vec::new();
        let mut capacity = 0;
        for index in 0..groups {
            codes.clear();
            for alphabet in alphabets {
                codes.push(self.read_code(alphabet, role != Role::Main)?);
            }
            if index == capacity {
                // Pushing a group doubles the vector, the old block alive
                // until the new one holds its copy.
                let grown = (capacity * 2).max(4);
                self.ledger.alloc(u64::from(grown) * GROUP_BYTES);
                self.ledger.free(u64::from(capacity) * GROUP_BYTES);
                capacity = grown;
            }
        }
        let largest = if role == Role::Main {
            0
        } else {
            let group: Vec<Code> = codes.into_iter().flatten().collect();
            self.pixels(xsize, ysize, &group)?
        };
        self.ledger.free(self.ledger.live - held);
        Ok(largest)
    }

    /// `read_huffman_code` over `alphabet` symbols, charging what building
    /// the code allocates. Returns the code when `keep` asks to read with
    /// it, or when it is simple.
    fn read_code(&mut self, alphabet: u16, keep: bool) -> Result<Option<Code>, ProviderError> {
        if self.bits.read(1)? == 1 {
            let two = self.bits.read(1)? == 1;
            let width = if self.bits.read(1)? == 1 { 8 } else { 1 };
            let zero = in_alphabet(self.bits.read(width)?, alphabet)?;
            if !two {
                return Ok(Some(Code::Single(zero)));
            }
            let one = in_alphabet(self.bits.read(8)?, alphabet)?;
            // A three-node tree and a two-entry table.
            self.ledger.alloc(3 * NODE_BYTES + 2 * ENTRY_BYTES);
            return Ok(Some(Code::Two([zero, one])));
        }
        self.ledger.alloc(CODE_LENGTH_BYTES);
        let stored = 4 + self.bits.read(4)?;
        let mut lengths = Lengths::new(19, true);
        for &symbol in CODE_LENGTH_ORDER.iter().take(stored as usize) {
            let length = u8::try_from(self.bits.read(3)?).expect("three bits");
            lengths.run(symbol, 1, length);
        }
        let (length_code, table) = lengths.build()?;
        self.ledger.alloc(table);
        self.ledger.free(CODE_LENGTH_BYTES);
        let length_code = length_code.expect("a code-length code is kept");
        let mut tokens = if self.bits.read(1)? == 1 {
            let width = 2 + 2 * u8::try_from(self.bits.read(3)?).expect("three bits");
            let tokens = self.bits.read(width)?;
            if tokens > u32::from(alphabet) - 2 {
                return Err(corrupt("more code lengths than symbols"));
            }
            2 + tokens
        } else {
            u32::from(alphabet)
        };
        self.ledger.alloc(2 * u64::from(alphabet));
        let mut lengths = Lengths::new(alphabet, keep);
        let mut previous = 8;
        let mut symbol = 0;
        while symbol < alphabet && tokens > 0 {
            self.bits.fill()?;
            // A one-symbol code-length code below 16 gives each remaining
            // symbol that length without reading a bit.
            if let Code::Single(length @ 0..16) = length_code {
                let run = narrow(tokens.min(u32::from(alphabet - symbol)));
                lengths.run(symbol, run, u8::try_from(length).expect("below 16"));
                symbol += run;
                tokens -= u32::from(run);
                continue;
            }
            tokens -= 1;
            let length = self.read_symbol(&length_code)?;
            if length < 16 {
                let length = u8::try_from(length).expect("below 16");
                lengths.run(symbol, 1, length);
                symbol += 1;
                if length != 0 {
                    previous = length;
                }
                continue;
            }
            // The code-length alphabet ends at 18.
            let (extra, least, repeated) = match length {
                16 => (2, 3, previous),
                17 => (3, 3, 0),
                _ => (7, 11, 0),
            };
            let repeat = narrow(self.bits.read(extra)? + least);
            if symbol + repeat > alphabet {
                return Err(corrupt("code lengths repeated past the alphabet"));
            }
            lengths.run(symbol, repeat, repeated);
            symbol += repeat;
        }
        self.ledger.free(table);
        let (code, bytes) = lengths.build()?;
        self.ledger.alloc(bytes);
        self.ledger.free(2 * u64::from(alphabet));
        Ok(code)
    }

    /// `decode_image_data` for a sub-image: one group of codes, a block of
    /// codes a row. Returns the largest group its pixels name. A pixel is a
    /// literal, or a copy of an earlier one by distance or through the
    /// colour cache, which starts clear, so the largest is a literal's.
    fn pixels(&mut self, width: u16, height: u16, group: &[Code]) -> Result<u16, ProviderError> {
        let row = usize::from(width);
        let count = row * usize::from(height);
        let mut largest = 0;
        let (mut index, mut block_end) = (0, 0);
        while index < count {
            self.bits.fill()?;
            if index >= block_end {
                block_end = (index / row + 1) * row;
                if let [
                    Code::Single(green @ 0..256),
                    Code::Single(red),
                    Code::Single(_),
                    Code::Single(_),
                    _,
                ] = group
                {
                    // Colour codes that need no bits paint the whole image.
                    return Ok(name(*red, *green));
                }
                if let Code::Single(280..) = group[GREEN] {
                    // Every pixel reads the clear cache without a bit.
                    return Ok(0);
                }
            }
            let green = self.read_symbol(&group[GREEN])?;
            if green < 256 {
                let red = self.read_symbol(&group[RED])?;
                self.read_symbol(&group[BLUE])?;
                if self.bits.count < 15 {
                    self.bits.fill()?;
                }
                self.read_symbol(&group[ALPHA])?;
                largest = largest.max(name(red, green));
                index += 1;
            } else if green < 280 {
                let length = self.copy_distance(green - 256)?;
                let code = self.read_symbol(&group[DISTANCE])?;
                let distance = plane_distance(width, self.copy_distance(code)?);
                if index < distance || count - index < length {
                    return Err(corrupt("a backward reference outside the image"));
                }
                index += length;
            } else {
                // A colour cache read; only a cache widens the green
                // alphabet past 280. A second read in the block comes from
                // the first-level table without a refill.
                index += 1;
                if index < block_end
                    && let Some((length, 280..)) = self.peek_symbol(&group[GREEN])
                {
                    self.bits.consume(length)?;
                    index += 1;
                }
            }
        }
        Ok(largest)
    }

    /// `HuffmanTree::read_symbol`, without a refill.
    fn read_symbol(&mut self, code: &Code) -> Result<u16, ProviderError> {
        let (symbol, length) = match code {
            Code::Single(symbol) => return Ok(*symbol),
            Code::Two(symbols) => (symbols[usize::from(self.bits.buffer & 1 == 1)], 1),
            Code::Canonical(canonical) => canonical.decode(self.bits.buffer),
        };
        self.bits.consume(length)?;
        Ok(symbol)
    }

    /// `HuffmanTree::peek_symbol`: the next symbol and its length, when
    /// the first-level table holds it.
    fn peek_symbol(&self, code: &Code) -> Option<(u8, u16)> {
        match code {
            Code::Single(symbol) => Some((0, *symbol)),
            Code::Two(symbols) => Some((1, symbols[usize::from(self.bits.buffer & 1 == 1)])),
            Code::Canonical(canonical) => {
                let (symbol, length) = canonical.decode(self.bits.buffer);
                (length <= canonical.table_bits).then_some((length, symbol))
            }
        }
    }

    /// `get_copy_distance`: a length or distance from its prefix and extra
    /// bits, read without a refill.
    fn copy_distance(&mut self, prefix: u16) -> Result<usize, ProviderError> {
        if prefix < 4 {
            return Ok(usize::from(prefix) + 1);
        }
        let extra = u8::try_from((prefix - 2) >> 1).expect("prefixes stay below 40");
        let offset = (2 + usize::from(prefix & 1)) << extra;
        let bits = usize::try_from(self.bits.peek(extra)).expect("at most 18 bits");
        self.bits.consume(extra)?;
        Ok(offset + bits + 1)
    }
}

/// A simple code's symbol, refused past its alphabet.
fn in_alphabet(symbol: u32, alphabet: u16) -> Result<u16, ProviderError> {
    u16::try_from(symbol)
        .ok()
        .filter(|&symbol| symbol < alphabet)
        .ok_or_else(|| corrupt("a simple code's symbol past its alphabet"))
}

/// `subsample_size`: blocks of `2^bits` across `size`, rounded up.
fn subsample(size: u16, bits: u32) -> u16 {
    narrow((u32::from(size) + (1 << bits) - 1) >> bits)
}

/// The bits by which colour indexing with `colours` packs a row.
const fn packing(colours: u16) -> u32 {
    match colours {
        0..=2 => 3,
        3..=4 => 2,
        5..=16 => 1,
        _ => 0,
    }
}

/// `apply_color_indexing_transform`'s tables for an image `width` wide: a
/// palette grown to 256 colours beside its old block, or for at most 16
/// colours 256 expansions of a packed byte and a row of packed indices.
fn palette_bytes(colours: u16, width: u16) -> u64 {
    let table = 4 * u64::from(colours);
    if colours > 16 {
        return if colours < 256 {
            table + 4 * u64::from((colours * 2).max(256))
        } else {
            table
        };
    }
    let bits = packing(colours);
    ((256 * 4) << bits) + u64::from(width.div_ceil(1 << bits))
}

/// `plane_code_to_distance`: pixels back from a distance code, the first
/// 120 naming a neighbourhood.
fn plane_distance(width: u16, code: usize) -> usize {
    if code > 120 {
        return code - 120;
    }
    let (across, down) = DISTANCE_MAP[code - 1];
    let distance = i32::from(across) + i32::from(down) * i32::from(width);
    usize::try_from(distance)
        .ok()
        .filter(|&distance| distance >= 1)
        .unwrap_or(1)
}

/// The group a pixel of these red and green symbols names.
fn name(red: u16, green: u16) -> u16 {
    (red << 8) | green
}

#[cfg(test)]
pub(crate) mod tests;
