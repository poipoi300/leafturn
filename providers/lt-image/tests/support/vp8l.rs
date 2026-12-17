//! A lossless WebP (VP8L) bitstream writer for tests, and a generator of
//! random bitstreams. Prefix codes, transforms, the colour cache, the
//! entropy image and backward references are chosen bit by bit, so a test
//! can write a valid image, a damaged one, or one built to make a decoder
//! allocate.
//!
//! Generated inputs under MIT OR Apache-2.0.

#![allow(dead_code, reason = "each test binary uses part of the writer")]

/// The `VP8 ` chunk of a flat 3 by 2 gray lossy WebP, generated with
/// libwebp.
pub const LOSSY_VP8: &[u8] = b"VP8 \x18\0\0\0\x30\x01\0\x9d\x01\x2a\x03\0\x02\0\0\xc0\x12\x25\xa4\0\x03\x70\0\xfe\xf1\xd3\x80\0";

/// The order code-length code lengths are stored in.
const CODE_LENGTH_ORDER: [usize; 19] = [
    17, 18, 0, 1, 2, 3, 4, 5, 16, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15,
];

/// Bits written from the low bit up, as VP8L reads them.
#[derive(Default)]
pub struct Bits {
    bytes: Vec<u8>,
    pending: u64,
    count: u32,
}

impl Bits {
    /// Writes the low `count` bits of `value`, at most 24.
    pub fn put(&mut self, value: u32, count: u32) -> &mut Self {
        assert!(count <= 24, "a field of at most 24 bits");
        assert!(
            u64::from(value) < 1 << count,
            "{value} needs more than {count} bits"
        );
        self.pending |= u64::from(value) << self.count;
        self.count += count;
        while self.count >= 8 {
            self.bytes.push(self.pending.to_le_bytes()[0]);
            self.pending >>= 8;
            self.count -= 8;
        }
        self
    }

    /// Bits written so far.
    #[must_use]
    pub fn position(&self) -> usize {
        self.bytes.len() * 8 + self.count as usize
    }

    /// The bytes, the last one padded with zeros.
    #[must_use]
    pub fn finish(mut self) -> Vec<u8> {
        if self.count > 0 {
            self.bytes.push(self.pending.to_le_bytes()[0]);
        }
        self.bytes
    }
}

/// A prefix code, with how its description is written.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Code {
    /// A simple code of one symbol, read without a bit.
    One(u16),
    /// A simple code of two symbols, a bit each.
    Two(u16, u16),
    /// A normal code: a length for each symbol of its alphabet, 0 for none.
    Lengths(Vec<u8>, Style),
    /// A description written `(value, bits)` at a time, which encodes no
    /// symbol.
    Raw(Vec<(u32, u32)>),
}

/// How a normal code's lengths are written.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Style {
    /// Each length by a four-bit code-length code over 0 to 15.
    Flat,
    /// Runs as code-length symbols 16, 17 and 18, under a code-length code
    /// fitted to the symbols used.
    Runs,
    /// Up to the last length, the count of code lengths then capped.
    Trimmed,
    /// One code-length symbol for every length, read without a bit: the
    /// lengths are one value then zeros, and the count is capped there.
    Uniform,
}

impl Code {
    /// `count` symbols of `length` then zeros, over `alphabet` symbols,
    /// written without a bit a length.
    #[must_use]
    pub fn uniform(alphabet: u16, count: u16, length: u8) -> Self {
        let mut lengths = vec![0; usize::from(alphabet)];
        lengths[..usize::from(count)].fill(length);
        Self::Lengths(lengths, Style::Uniform)
    }

    /// Writes the code's description.
    pub fn write(&self, bits: &mut Bits) {
        match self {
            Self::One(symbol) => {
                bits.put(1, 1).put(0, 1);
                first_symbol(bits, *symbol);
            }
            Self::Two(zero, one) => {
                bits.put(1, 1).put(1, 1);
                first_symbol(bits, *zero);
                bits.put(u32::from(*one), 8);
            }
            Self::Lengths(lengths, style) => write_lengths(bits, lengths, *style),
            Self::Raw(fields) => {
                for &(value, count) in fields {
                    bits.put(value, count);
                }
            }
        }
    }

    /// Writes `symbol` with the code.
    pub fn encode(&self, bits: &mut Bits, symbol: u16) {
        match self {
            Self::One(only) => assert_eq!(*only, symbol, "a one-symbol code"),
            Self::Two(zero, one) => {
                assert!(
                    symbol == *zero || symbol == *one,
                    "{symbol} is not in {self:?}"
                );
                bits.put(u32::from(symbol != *zero), 1);
            }
            Self::Lengths(lengths, _) => Canonical::new(lengths).encode(bits, symbol),
            Self::Raw(_) => panic!("a raw description encodes no symbol"),
        }
    }

    /// Whether the code reads without a bit.
    #[must_use]
    pub fn single(&self) -> Option<u16> {
        match self {
            Self::One(symbol) => Some(*symbol),
            Self::Two(..) | Self::Raw(_) => None,
            Self::Lengths(lengths, _) => {
                let mut used = (0..).zip(lengths).filter(|&(_, &length)| length != 0);
                let (symbol, _) = used.next()?;
                used.next().is_none().then_some(symbol)
            }
        }
    }

    /// Symbols the code can write.
    #[must_use]
    pub fn symbols(&self) -> Vec<u16> {
        match self {
            Self::One(symbol) => vec![*symbol],
            Self::Two(zero, one) => vec![*zero, *one],
            Self::Lengths(lengths, _) => (0..)
                .zip(lengths)
                .filter(|&(_, &length)| length != 0)
                .map(|(symbol, _)| symbol)
                .collect(),
            Self::Raw(_) => Vec::new(),
        }
    }
}

/// A simple code's first symbol, in one bit or eight.
fn first_symbol(bits: &mut Bits, symbol: u16) {
    if symbol < 2 {
        bits.put(0, 1).put(u32::from(symbol), 1);
    } else {
        bits.put(1, 1).put(u32::from(symbol), 8);
    }
}

/// Canonical codes from code lengths, the first bit read the code's high
/// bit.
struct Canonical {
    codes: Vec<(u32, u8)>,
    single: bool,
}

impl Canonical {
    fn new(lengths: &[u8]) -> Self {
        let mut counts = [0u32; 16];
        for &length in lengths {
            counts[usize::from(length)] += 1;
        }
        counts[0] = 0;
        let mut next = [0u32; 16];
        let mut code = 0;
        for length in 1..16 {
            code = (code + counts[length - 1]) << 1;
            next[length] = code;
        }
        let codes = lengths
            .iter()
            .map(|&length| {
                let code = next[usize::from(length)];
                next[usize::from(length)] += 1;
                (code, length)
            })
            .collect();
        Self {
            codes,
            single: counts.iter().sum::<u32>() == 1,
        }
    }

    fn encode(&self, bits: &mut Bits, symbol: u16) {
        let (code, length) = self.codes[usize::from(symbol)];
        assert!(length != 0, "symbol {symbol} has no code");
        if self.single {
            return;
        }
        for bit in (0..length).rev() {
            bits.put((code >> bit) & 1, 1);
        }
    }
}

/// A complete code over `symbols` used symbols: the shorter lengths first.
fn balanced(symbols: usize) -> Vec<u8> {
    if symbols == 1 {
        return vec![1];
    }
    let longest = symbols.next_power_of_two().trailing_zeros();
    let short = (1 << longest) - symbols;
    (0..symbols)
        .map(|at| u8::try_from(if at < short { longest - 1 } else { longest }).unwrap())
        .collect()
}

/// A normal code's description: the code-length code, the count of code
/// lengths, and the code lengths.
fn write_lengths(bits: &mut Bits, lengths: &[u8], style: Style) {
    bits.put(0, 1);
    // Code-length symbols with their extra bits.
    let mut tokens: Vec<(u8, u32, u32)> = match style {
        Style::Flat => lengths.iter().map(|&length| (length, 0, 0)).collect(),
        Style::Runs => runs(lengths),
        Style::Trimmed => {
            let end = lengths
                .iter()
                .rposition(|&length| length != 0)
                .map_or(0, |at| at + 1);
            lengths[..end]
                .iter()
                .map(|&length| (length, 0, 0))
                .collect()
        }
        Style::Uniform => {
            let value = lengths[0];
            let count = lengths
                .iter()
                .take_while(|&&length| length == value)
                .count();
            assert!(
                lengths[count..].iter().all(|&length| length == 0),
                "one length, then zeros"
            );
            vec![(value, 0, 0); count]
        }
    };
    if matches!(style, Style::Trimmed) {
        while tokens.len() < 2 {
            tokens.push((0, 0, 0));
        }
    }
    let mut used: Vec<u8> = tokens.iter().map(|&(symbol, ..)| symbol).collect();
    used.sort_unstable();
    used.dedup();
    let mut code_lengths = [0u8; 19];
    match style {
        Style::Flat => code_lengths[..16].fill(4),
        _ => {
            for (&symbol, length) in used.iter().zip(balanced(used.len())) {
                code_lengths[usize::from(symbol)] = length;
            }
        }
    }
    let stored = (0..19)
        .rev()
        .find(|&at| code_lengths[CODE_LENGTH_ORDER[at]] != 0)
        .map_or(4, |at| (at + 1).max(4));
    bits.put(u32::try_from(stored - 4).unwrap(), 4);
    for &symbol in &CODE_LENGTH_ORDER[..stored] {
        bits.put(u32::from(code_lengths[symbol]), 3);
    }
    if matches!(style, Style::Trimmed | Style::Uniform) {
        write_token_count(bits, tokens.len());
    } else {
        bits.put(0, 1);
    }
    let code_length_code = Canonical::new(&code_lengths);
    for (symbol, extra, extra_bits) in tokens {
        code_length_code.encode(bits, u16::from(symbol));
        bits.put(extra, extra_bits);
    }
}

/// Caps the code lengths read at `count`, in the fewest bits.
pub fn write_token_count(bits: &mut Bits, count: usize) {
    let value = u32::try_from(count - 2).unwrap();
    let needed = 32 - value.leading_zeros();
    let step = needed.saturating_sub(2).div_ceil(2);
    bits.put(1, 1).put(step, 3).put(value, 2 + 2 * step);
}

/// Code lengths as code-length symbols: zeros in runs of 3 to 138, and a
/// length repeated 3 to 6 times after the last nonzero one, which starts
/// at 8.
fn runs(lengths: &[u8]) -> Vec<(u8, u32, u32)> {
    let mut tokens = Vec::new();
    let mut previous = 8;
    let mut at = 0;
    while at < lengths.len() {
        let value = lengths[at];
        let run = lengths[at..]
            .iter()
            .take_while(|&&length| length == value)
            .count();
        let run = u32::try_from(run).unwrap();
        if value == 0 && run >= 11 {
            let count = run.min(138);
            tokens.push((18, count - 11, 7));
            at += count as usize;
        } else if value == 0 && run >= 3 {
            let count = run.min(10);
            tokens.push((17, count - 3, 3));
            at += count as usize;
        } else if value != 0 && value == previous && run >= 3 {
            let count = run.min(6);
            tokens.push((16, count - 3, 2));
            at += count as usize;
        } else {
            tokens.push((value, 0, 0));
            if value != 0 {
                previous = value;
            }
            at += 1;
        }
    }
    tokens
}

/// A group's five codes: green with lengths and cache, red, blue, alpha
/// and distance.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Group(pub [Code; 5]);

impl Group {
    /// Codes of one symbol each: the colour reads without a bit.
    #[must_use]
    pub fn constant([red, green, blue, alpha]: [u8; 4]) -> Self {
        Self([
            Code::One(u16::from(green)),
            Code::One(u16::from(red)),
            Code::One(u16::from(blue)),
            Code::One(u16::from(alpha)),
            Code::One(0),
        ])
    }

    pub fn write(&self, bits: &mut Bits) {
        for code in &self.0 {
            code.write(bits);
        }
    }

    /// Whether the decoder paints a block with this group without reading
    /// a bit.
    #[must_use]
    pub fn paints(&self) -> bool {
        self.0[..4].iter().all(|code| matches!(code, Code::One(_)))
            && matches!(self.0[0], Code::One(green) if green < 256)
    }

    /// Writes one token.
    pub fn token(&self, bits: &mut Bits, token: &Token) {
        let [green, red, blue, alpha, distance] = &self.0;
        match *token {
            Token::Literal([r, g, b, a]) => {
                green.encode(bits, u16::from(g));
                red.encode(bits, u16::from(r));
                blue.encode(bits, u16::from(b));
                alpha.encode(bits, u16::from(a));
            }
            Token::Copy {
                length,
                distance: code,
            } => {
                let (symbol, extra, count) = prefix(length);
                green.encode(bits, 256 + symbol);
                bits.put(extra, count);
                let (symbol, extra, count) = prefix(code);
                distance.encode(bits, symbol);
                bits.put(extra, count);
            }
            Token::Cache(key) => green.encode(bits, 280 + key),
        }
    }
}

/// A run of pixels as the bitstream codes it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Token {
    /// One pixel: red, green, blue and alpha.
    Literal([u8; 4]),
    /// `length` pixels copied from a distance code back: up to 120 a
    /// neighbourhood, past 120 that many pixels less 120.
    Copy { length: u32, distance: u32 },
    /// One pixel from the colour cache.
    Cache(u16),
}

impl Token {
    fn pixels(&self) -> u32 {
        match *self {
            Self::Copy { length, .. } => length,
            _ => 1,
        }
    }
}

/// A length or distance code's prefix symbol and its extra bits.
#[must_use]
pub fn prefix(value: u32) -> (u16, u32, u32) {
    assert!(value >= 1, "lengths and distances start at 1");
    if value <= 4 {
        return (u16::try_from(value - 1).unwrap(), 0, 0);
    }
    let rest = value - 1;
    let high = 31 - rest.leading_zeros();
    let second = (rest >> (high - 1)) & 1;
    (
        u16::try_from(2 * high + second).unwrap(),
        rest & ((1 << (high - 1)) - 1),
        high - 1,
    )
}

/// `subsample_size`.
#[must_use]
pub fn subsample(size: u32, bits: u32) -> u32 {
    (size + (1 << bits) - 1) >> bits
}

/// The bits by which colour indexing with `colours` packs a row.
#[must_use]
pub fn packing(colours: u32) -> u32 {
    match colours {
        0..=2 => 3,
        3..=4 => 2,
        5..=16 => 1,
        _ => 0,
    }
}

/// Writes an image's pixels: each block's group chosen as the decoder
/// does, a block its group paints left without tokens.
///
/// # Panics
///
/// When the tokens do not cover the pixels.
pub fn write_pixels(
    bits: &mut Bits,
    (width, height): (u32, u32),
    groups: &[Group],
    entropy: Option<(u32, &[u16])>,
    tokens: &[Token],
) {
    let count = width * height;
    let (mut index, mut block_end) = (0, 0);
    let mut tokens = tokens.iter();
    let mut group = &groups[0];
    while index < count {
        if index >= block_end {
            let (x, y) = (index % width, index / width);
            block_end = match entropy {
                None => (y + 1) * width,
                Some((bits, _)) => (x | ((1 << bits) - 1)).min(width - 1) + y * width + 1,
            };
            group = match entropy {
                None => &groups[0],
                Some((bits, map)) => {
                    let at = (y >> bits) * subsample(width, bits) + (x >> bits);
                    &groups[usize::from(map[at as usize])]
                }
            };
            if group.paints() {
                index += if entropy.is_none() {
                    count
                } else {
                    block_end - index
                };
                continue;
            }
        }
        let token = tokens.next().expect("a token for every pixel");
        group.token(bits, token);
        index += token.pixels();
    }
}

/// A sub-image: a transform's or the entropy image.
#[derive(Clone, Debug)]
pub struct SubImage {
    pub cache: Option<u32>,
    pub group: Group,
    pub tokens: Vec<Token>,
}

impl SubImage {
    /// A sub-image of one colour, read without a bit.
    #[must_use]
    pub fn constant(colour: [u8; 4]) -> Self {
        Self {
            cache: None,
            group: Group::constant(colour),
            tokens: Vec::new(),
        }
    }

    fn write(&self, bits: &mut Bits, size: (u32, u32)) {
        write_cache(bits, self.cache);
        self.group.write(bits);
        write_pixels(
            bits,
            size,
            std::slice::from_ref(&self.group),
            None,
            &self.tokens,
        );
    }
}

fn write_cache(bits: &mut Bits, cache: Option<u32>) {
    match cache {
        Some(cache) => bits.put(1, 1).put(cache, 4),
        None => bits.put(0, 1),
    };
}

/// A transform and its image.
#[derive(Clone, Debug)]
pub enum Transform {
    Predictor(u32, SubImage),
    Colour(u32, SubImage),
    SubtractGreen,
    Indexing(u32, SubImage),
}

/// The entropy image: blocks of `2^bits` pixels a side, and the group
/// each block's pixels decode to.
#[derive(Clone, Debug)]
pub struct Entropy {
    pub bits: u32,
    pub image: SubImage,
    pub map: Vec<u16>,
}

/// A lossless bitstream to write.
#[derive(Clone, Debug)]
pub struct Image {
    pub width: u32,
    pub height: u32,
    pub alpha: bool,
    pub transforms: Vec<Transform>,
    pub cache: Option<u32>,
    pub entropy: Option<Entropy>,
    pub groups: Vec<Group>,
    pub pixels: Vec<Token>,
    /// A code written in place of one of a group's, `(group, code,
    /// written)`; the pixels are still written with the group's own.
    pub replaced: Option<(usize, usize, Code)>,
}

impl Image {
    /// One colour, every code of one symbol.
    #[must_use]
    pub fn constant(width: u32, height: u32, colour: [u8; 4]) -> Self {
        Self {
            width,
            height,
            alpha: true,
            transforms: Vec::new(),
            cache: None,
            entropy: None,
            groups: vec![Group::constant(colour)],
            pixels: Vec::new(),
            replaced: None,
        }
    }

    /// The width of the image the main codes cover, after colour indexing
    /// packs it.
    #[must_use]
    pub fn packed_width(&self) -> u32 {
        self.transforms
            .iter()
            .fold(self.width, |width, transform| match transform {
                Transform::Indexing(colours, _) => subsample(width, packing(*colours)),
                _ => width,
            })
    }

    /// The `VP8L` payload, with its header.
    #[must_use]
    pub fn write(&self) -> Vec<u8> {
        self.write_marked().0
    }

    /// The `VP8L` payload, and the bit at which the main image's pixels
    /// start.
    #[must_use]
    pub fn write_marked(&self) -> (Vec<u8>, usize) {
        let mut bits = Bits::default();
        bits.put(0x2f, 8)
            .put(self.width - 1, 14)
            .put(self.height - 1, 14)
            .put(u32::from(self.alpha), 1)
            .put(0, 3);
        let start = self.write_body(&mut bits);
        (bits.finish(), start)
    }

    /// The bitstream without a header, as an `ALPH` chunk holds it.
    #[must_use]
    pub fn write_headless(&self) -> Vec<u8> {
        let mut bits = Bits::default();
        self.write_body(&mut bits);
        bits.finish()
    }

    fn write_body(&self, bits: &mut Bits) -> usize {
        let mut width = self.width;
        for transform in &self.transforms {
            bits.put(1, 1);
            match transform {
                Transform::Predictor(block, image) | Transform::Colour(block, image) => {
                    let kind = u32::from(matches!(transform, Transform::Colour(..)));
                    bits.put(kind, 2).put(block - 2, 3);
                    let size = (subsample(width, *block), subsample(self.height, *block));
                    image.write(bits, size);
                }
                Transform::SubtractGreen => {
                    bits.put(2, 2);
                }
                Transform::Indexing(colours, image) => {
                    bits.put(3, 2).put(colours - 1, 8);
                    image.write(bits, (*colours, 1));
                    width = subsample(width, packing(*colours));
                }
            }
        }
        bits.put(0, 1);
        write_cache(bits, self.cache);
        match &self.entropy {
            Some(entropy) => {
                bits.put(1, 1).put(entropy.bits - 2, 3);
                let size = (
                    subsample(width, entropy.bits),
                    subsample(self.height, entropy.bits),
                );
                entropy.image.write(bits, size);
            }
            None => {
                bits.put(0, 1);
            }
        }
        for (at, group) in self.groups.iter().enumerate() {
            for (index, code) in group.0.iter().enumerate() {
                match &self.replaced {
                    Some((replaced, slot, written)) if (*replaced, *slot) == (at, index) => {
                        written.write(bits);
                    }
                    _ => code.write(bits),
                }
            }
        }
        let start = bits.position();
        let entropy = self
            .entropy
            .as_ref()
            .map(|entropy| (entropy.bits, &entropy.map[..]));
        write_pixels(
            bits,
            (width, self.height),
            &self.groups,
            entropy,
            &self.pixels,
        );
        start
    }
}

/// A RIFF chunk, padded to an even length.
#[must_use]
pub fn chunk(kind: &[u8; 4], payload: &[u8]) -> Vec<u8> {
    let mut out = kind.to_vec();
    out.extend_from_slice(&u32::try_from(payload.len()).unwrap().to_le_bytes());
    out.extend_from_slice(payload);
    if payload.len() % 2 == 1 {
        out.push(0);
    }
    out
}

/// A WebP file of the given chunks.
#[must_use]
pub fn riff(chunks: &[Vec<u8>]) -> Vec<u8> {
    let mut body = b"WEBP".to_vec();
    for chunk in chunks {
        body.extend_from_slice(chunk);
    }
    chunk(b"RIFF", &body)
}

/// A simple-format lossless WebP file.
#[must_use]
pub fn still(vp8l: &[u8]) -> Vec<u8> {
    riff(&[chunk(b"VP8L", vp8l)])
}

/// A `VP8X` chunk with `flags` and a canvas.
#[must_use]
pub fn vp8x(flags: u8, width: u32, height: u32) -> Vec<u8> {
    let mut payload = vec![flags, 0, 0, 0];
    payload.extend_from_slice(&(width - 1).to_le_bytes()[..3]);
    payload.extend_from_slice(&(height - 1).to_le_bytes()[..3]);
    chunk(b"VP8X", &payload)
}

/// An `ANMF` chunk at the origin holding `chunks`.
#[must_use]
pub fn anmf(width: u32, height: u32, chunks: &[Vec<u8>]) -> Vec<u8> {
    let mut payload = vec![0; 6];
    payload.extend_from_slice(&(width - 1).to_le_bytes()[..3]);
    payload.extend_from_slice(&(height - 1).to_le_bytes()[..3]);
    payload.extend_from_slice(&[100, 0, 0, 0]);
    for chunk in chunks {
        payload.extend_from_slice(chunk);
    }
    chunk(b"ANMF", &payload)
}

/// A `width × height` image whose entropy image names group `groups - 1`
/// of `groups`, each with a green code of 2,048 symbols of length 11 that
/// costs no bits to describe: about ten bytes of stream a group, and
/// 68 KiB a group in image-webp. Every pixel is opaque `colour`.
#[must_use]
pub fn adversarial(width: u32, height: u32, groups: u16, colour: [u8; 4]) -> Image {
    let bits = 9;
    let last = groups - 1;
    let [red, green, blue, alpha] = colour;
    let mut group = Group::constant(colour);
    group.0[0] = Code::uniform(280 + 2048, 2048, 11);
    Image {
        width,
        height,
        alpha: true,
        transforms: Vec::new(),
        cache: Some(11),
        entropy: Some(Entropy {
            bits,
            image: SubImage::constant([last.to_be_bytes()[0], last.to_be_bytes()[1], 0, 0]),
            map: vec![last; (subsample(width, bits) * subsample(height, bits)) as usize],
        }),
        groups: vec![group; usize::from(groups)],
        pixels: vec![Token::Literal([red, green, blue, alpha]); (width * height) as usize],
        replaced: None,
    }
}

/// A small, seedable random source.
pub struct Rng(u64);

impl Rng {
    #[must_use]
    pub fn new(seed: u64) -> Self {
        Self(seed)
    }

    /// splitmix64.
    pub fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    /// A number below `bound`.
    pub fn below(&mut self, bound: u32) -> u32 {
        u32::try_from(self.next() % u64::from(bound)).unwrap()
    }

    /// True `percent` times in a hundred.
    pub fn chance(&mut self, percent: u32) -> bool {
        self.below(100) < percent
    }

    /// One of `items`.
    pub fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[self.below(u32::try_from(items.len()).unwrap()) as usize]
    }
}

/// A random complete code over `alphabet` that writes every symbol of
/// `needed`, which must be under `alphabet`, plus a few others.
pub fn random_code(rng: &mut Rng, alphabet: u16, needed: &[u16]) -> Code {
    let mut symbols: Vec<u16> = needed.to_vec();
    let extra = if needed.is_empty() {
        1 + rng.below(4)
    } else {
        rng.below(4)
    };
    for _ in 0..extra {
        symbols.push(u16::try_from(rng.below(u32::from(alphabet))).unwrap());
    }
    symbols.sort_unstable();
    symbols.dedup();
    if symbols.len() == 1 && rng.chance(60) && symbols[0] < 256 {
        return Code::One(symbols[0]);
    }
    if symbols.len() == 2 && rng.chance(50) && symbols.iter().all(|&symbol| symbol < 256) {
        let (zero, one) = (symbols[0], symbols[1]);
        return if rng.chance(50) {
            Code::Two(zero, one)
        } else {
            Code::Two(one, zero)
        };
    }
    if symbols.len() == 1 && rng.chance(50) {
        // A one-symbol normal code, also read without a bit.
        let mut lengths = vec![0; usize::from(alphabet)];
        lengths[usize::from(symbols[0])] = 1 + u8::try_from(rng.below(15)).unwrap();
        return Code::Lengths(
            lengths,
            *rng.pick(&[Style::Flat, Style::Runs, Style::Trimmed]),
        );
    }
    // A complete code: split random leaves of a two-leaf tree, up to 15
    // bits deep.
    if symbols.len() == 1 {
        let other = (symbols[0] + 1) % alphabet;
        symbols.push(other);
    }
    let mut leaves = vec![1u8; 2];
    while leaves.len() < symbols.len() {
        let splittable: Vec<usize> = (0..leaves.len()).filter(|&at| leaves[at] < 15).collect();
        let at = *rng.pick(&splittable);
        leaves[at] += 1;
        leaves.push(leaves[at]);
    }
    let mut order: Vec<usize> = (0..symbols.len()).collect();
    for at in (1..order.len()).rev() {
        order.swap(at, rng.below(u32::try_from(at + 1).unwrap()) as usize);
    }
    let mut lengths = vec![0; usize::from(alphabet)];
    for (leaf, &at) in leaves.iter().zip(&order) {
        lengths[usize::from(symbols[at])] = *leaf;
    }
    Code::Lengths(
        lengths,
        *rng.pick(&[Style::Flat, Style::Runs, Style::Trimmed]),
    )
}

/// Pixel values as image-webp decodes a sub-image's tokens, with its colour
/// cache: literals and copies from further back than the previous pixel
/// enter the cache, and a cached read leaves it alone.
fn decoded(width: u32, cache: Option<u32>, tokens: &[Token], count: usize) -> Vec<[u8; 4]> {
    let mut pixels = Vec::with_capacity(count);
    let mut table = vec![[0u8; 4]; cache.map_or(0, |bits| 1 << bits)];
    let insert = |table: &mut Vec<[u8; 4]>, [red, green, blue, alpha]: [u8; 4]| {
        if let Some(bits) = cache {
            let argb = u32::from_be_bytes([alpha, red, green, blue]);
            table[(0x1e35_a7bd_u32.wrapping_mul(argb) >> (32 - bits)) as usize] =
                [red, green, blue, alpha];
        }
    };
    for token in tokens {
        match *token {
            Token::Literal(colour) => {
                pixels.push(colour);
                insert(&mut table, colour);
            }
            Token::Copy { length, distance } => {
                let back = plane_distance(width, distance);
                let start = pixels.len();
                for _ in 0..length {
                    let colour = pixels[pixels.len() - back];
                    pixels.push(colour);
                }
                if back != 1 {
                    for &colour in &pixels[start..] {
                        insert(&mut table, colour);
                    }
                }
            }
            Token::Cache(key) => pixels.push(table[usize::from(key)]),
        }
    }
    pixels
}

/// `plane_code_to_distance`.
#[must_use]
pub fn plane_distance(width: u32, code: u32) -> usize {
    #[rustfmt::skip]
    const NEAR: [(i8, i8); 24] = [
        (0, 1), (1, 0), (1, 1), (-1, 1), (0, 2), (2, 0), (1, 2), (-1, 2),
        (2, 1), (-2, 1), (2, 2), (-2, 2), (0, 3), (3, 0), (1, 3), (-1, 3),
        (3, 1), (-3, 1), (2, 3), (-2, 3), (3, 2), (-3, 2), (0, 4), (4, 0),
    ];
    if code > 120 {
        return (code - 120) as usize;
    }
    let (across, down) = NEAR[code as usize - 1];
    let distance = i64::from(across) + i64::from(down) * i64::from(width);
    usize::try_from(distance.max(1)).unwrap()
}

/// Random tokens for `count` pixels of a sub-image `width` wide, using
/// literals, copies and cache reads, valid at their position unless
/// `damage` asks for a copy from before the image.
fn random_tokens(
    rng: &mut Rng,
    width: u32,
    count: usize,
    cache: Option<u32>,
    colours: &dyn Fn(&mut Rng) -> [u8; 4],
    damage: bool,
) -> Vec<Token> {
    let mut tokens = Vec::new();
    let mut at = 0;
    let mut damaged = false;
    while at < count {
        let roll = rng.below(100);
        if roll < 25 && at > 0 {
            let codes = [1, 2, 3, 4, 5, 13, 23, 121, 122, 125, 140];
            let distance = *rng.pick(&codes);
            let back = plane_distance(width, distance);
            let length = 1 + rng.below(u32::try_from(count - at).unwrap().min(40));
            if back <= at || (damage && !damaged) {
                damaged |= back > at;
                tokens.push(Token::Copy { length, distance });
                at += length as usize;
                continue;
            }
        }
        if roll < 40
            && let Some(bits) = cache
        {
            tokens.push(Token::Cache(u16::try_from(rng.below(1 << bits)).unwrap()));
            at += 1;
            continue;
        }
        tokens.push(Token::Literal(colours(rng)));
        at += 1;
    }
    tokens
}

/// A random sub-image of `width × height` whose pixels are drawn from
/// `colours`, with codes fitted to its tokens.
fn random_sub_image(
    rng: &mut Rng,
    (width, height): (u32, u32),
    colours: &dyn Fn(&mut Rng) -> [u8; 4],
    damage: bool,
) -> SubImage {
    let count = (width * height) as usize;
    if rng.chance(15) {
        return SubImage::constant(colours(rng));
    }
    let cache = rng.chance(40).then(|| 1 + rng.below(11));
    let tokens = random_tokens(rng, width, count, cache, colours, damage);
    let group = fitted_group(rng, cache, &tokens);
    SubImage {
        cache,
        group,
        tokens,
    }
}

/// Random codes that write every symbol of `tokens`.
fn fitted_group(rng: &mut Rng, cache: Option<u32>, tokens: &[Token]) -> Group {
    let mut needed: [Vec<u16>; 5] = Default::default();
    for token in tokens {
        match *token {
            Token::Literal([red, green, blue, alpha]) => {
                needed[0].push(u16::from(green));
                needed[1].push(u16::from(red));
                needed[2].push(u16::from(blue));
                needed[3].push(u16::from(alpha));
            }
            Token::Copy { length, distance } => {
                needed[0].push(256 + prefix(length).0);
                needed[4].push(prefix(distance).0);
            }
            Token::Cache(key) => needed[0].push(280 + key),
        }
    }
    let green = 280 + cache.map_or(0, |bits| 1 << bits);
    let alphabets = [green, 256, 256, 256, 40];
    let codes = std::array::from_fn(|at| {
        let mut symbols = std::mem::take(&mut needed[at]);
        symbols.sort_unstable();
        symbols.dedup();
        random_code(rng, alphabets[at], &symbols)
    });
    Group(codes)
}

/// A random lossless image whose main pixels are valid, and the fault it
/// carries before them, when `damage` asks for one.
#[must_use]
pub fn random_image(rng: &mut Rng, damage: bool) -> (Image, Fault) {
    let width = 1 + rng.below(24);
    let height = 1 + rng.below(24);
    let fault = if damage {
        *rng.pick(&FAULTS)
    } else {
        Fault::None
    };
    let any = |rng: &mut Rng| {
        let mut colour = [0; 4];
        for channel in &mut colour {
            *channel = u8::try_from(rng.below(4) * 60).unwrap();
        }
        colour
    };
    let mut transforms = Vec::new();
    let mut kinds = vec![0, 1, 2, 3];
    for at in (1..kinds.len()).rev() {
        kinds.swap(at, rng.below(u32::try_from(at + 1).unwrap()) as usize);
    }
    let mut packed = width;
    for kind in kinds.into_iter().take(rng.below(5) as usize) {
        let block = 2 + rng.below(3);
        let size = (subsample(packed, block), subsample(height, block));
        transforms.push(match kind {
            0 => Transform::Predictor(
                block,
                random_sub_image(rng, size, &any, fault == Fault::Copy),
            ),
            1 => Transform::Colour(
                block,
                random_sub_image(rng, size, &any, fault == Fault::Copy),
            ),
            2 => Transform::SubtractGreen,
            _ => {
                let colours = *rng.pick(&[1, 2, 3, 4, 5, 16, 17, 100, 256]);
                let image = random_sub_image(rng, (colours, 1), &any, fault == Fault::Copy);
                packed = subsample(packed, packing(colours));
                Transform::Indexing(colours, image)
            }
        });
    }
    if fault == Fault::Twice
        && let Some(first) = transforms.first().cloned()
    {
        transforms.push(first);
    }
    let cache = rng.chance(40).then(|| 1 + rng.below(11));
    let mut groups_count = 1;
    let entropy = rng.chance(50).then(|| {
        let bits = 2 + rng.below(3);
        let size = (subsample(packed, bits), subsample(height, bits));
        let many = rng.chance(10);
        let names = move |rng: &mut Rng| {
            let group = if many { rng.below(300) } else { rng.below(6) };
            let [high, low] = u16::try_from(group).unwrap().to_be_bytes();
            [high, low, u8::try_from(rng.below(3)).unwrap(), 0]
        };
        let image = random_sub_image(rng, size, &names, false);
        let count = (size.0 * size.1) as usize;
        let values = if image.group.paints() {
            let [green, red, blue, alpha, _] = &image.group.0;
            let [green, red, blue, alpha] =
                [green, red, blue, alpha].map(|code| byte(code.single().unwrap()));
            vec![[red, green, blue, alpha]; count]
        } else {
            decoded(size.0, image.cache, &image.tokens, count)
        };
        let map: Vec<u16> = values
            .iter()
            .map(|&[red, green, ..]| u16::from_be_bytes([red, green]))
            .collect();
        groups_count = usize::from(*map.iter().max().unwrap()) + 1;
        Entropy { bits, image, map }
    });
    // Main pixels: literals of symbols each block's group has.
    let groups: Vec<Group> = (0..groups_count)
        .map(|_| {
            let colour = any(rng);
            let mut group = fitted_group(rng, cache, &[Token::Literal(colour)]);
            if group.0[0].symbols().iter().all(|&symbol| symbol >= 256) {
                group.0[0] = Code::One(u16::try_from(rng.below(256)).unwrap());
            }
            group
        })
        .collect();
    let at = rng.below(u32::try_from(groups.len()).unwrap()) as usize;
    let replaced = match fault {
        Fault::Incomplete => {
            let code = rng.below(5) as usize;
            let alphabet = [280 + cache.map_or(0, |bits| 1 << bits), 256, 256, 256, 40][code];
            Some((at, code, incomplete(&groups[at].0[code], alphabet)))
        }
        Fault::Symbol => Some((
            at,
            4,
            Code::One(40 + u16::try_from(rng.below(200)).unwrap()),
        )),
        _ => None,
    };
    let image = Image {
        width,
        height,
        alpha: true,
        transforms,
        cache: if fault == Fault::Cache {
            Some(*rng.pick(&[0, 12, 13, 15]))
        } else {
            cache
        },
        entropy,
        groups,
        pixels: Vec::new(),
        replaced,
    };
    let pixels = main_tokens(rng, &image);
    (Image { pixels, ..image }, fault)
}

fn byte(symbol: u16) -> u8 {
    symbol.to_le_bytes()[0]
}

/// A code that leaves part of its code space unused: its last symbol a bit
/// longer, or dropped at 15 bits; one symbol gets a sibling one bit longer.
fn incomplete(code: &Code, alphabet: u16) -> Code {
    let mut lengths = match code {
        Code::Lengths(lengths, _) => lengths.clone(),
        Code::One(symbol) => {
            let mut lengths = vec![0; usize::from(alphabet)];
            lengths[usize::from(*symbol)] = 1;
            lengths
        }
        Code::Two(zero, one) => {
            let mut lengths = vec![0; usize::from(alphabet)];
            lengths[usize::from(*zero)] = 1;
            lengths[usize::from(*one)] = 1;
            lengths
        }
        Code::Raw(_) => unreachable!("random codes are never raw"),
    };
    let used: Vec<usize> = (0..lengths.len()).filter(|&at| lengths[at] != 0).collect();
    let last = *used.last().unwrap();
    if used.len() == 1 {
        lengths[last] = 1;
        let sibling = (last + 1) % lengths.len();
        lengths[sibling] = 2;
    } else if lengths[last] < 15 {
        lengths[last] += 1;
    } else {
        lengths[last] = 0;
    }
    Code::Lengths(lengths, Style::Flat)
}

/// Literal tokens for every pixel the main image's groups do not paint.
fn main_tokens(rng: &mut Rng, image: &Image) -> Vec<Token> {
    let width = image.packed_width();
    let count = width * image.height;
    let entropy = image.entropy.as_ref();
    let mut tokens = Vec::new();
    let (mut index, mut block_end) = (0, 0);
    let mut group = &image.groups[0];
    while index < count {
        if index >= block_end {
            let (x, y) = (index % width, index / width);
            block_end = match entropy {
                None => (y + 1) * width,
                Some(entropy) => (x | ((1 << entropy.bits) - 1)).min(width - 1) + y * width + 1,
            };
            group = match entropy {
                None => &image.groups[0],
                Some(entropy) => {
                    let at =
                        (y >> entropy.bits) * subsample(width, entropy.bits) + (x >> entropy.bits);
                    &image.groups[usize::from(entropy.map[at as usize])]
                }
            };
            if group.paints() {
                index += if entropy.is_none() {
                    count
                } else {
                    block_end - index
                };
                continue;
            }
        }
        let pick = |rng: &mut Rng, code: &Code, below: u16| {
            let symbols: Vec<u16> = code
                .symbols()
                .into_iter()
                .filter(|&symbol| symbol < below)
                .collect();
            byte(*rng.pick(&symbols))
        };
        let [green, red, blue, alpha, _] = &group.0;
        tokens.push(Token::Literal([
            pick(rng, red, 256),
            pick(rng, green, 256),
            pick(rng, blue, 256),
            pick(rng, alpha, 256),
        ]));
        index += 1;
    }
    tokens
}

/// One fault a random image may carry before its main pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fault {
    None,
    /// A transform used twice.
    Twice,
    /// Colour cache bits outside 1 to 11.
    Cache,
    /// A main code with a symbol's length dropped.
    Incomplete,
    /// A distance symbol past its alphabet.
    Symbol,
    /// A copy from before a transform image's start.
    Copy,
}

const FAULTS: [Fault; 5] = [
    Fault::Twice,
    Fault::Cache,
    Fault::Incomplete,
    Fault::Symbol,
    Fault::Copy,
];
