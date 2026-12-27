//! A starter Leafturn format plugin: binary PGM and PPM images (Netpbm `P5`
//! and `P6`), built as an `lt:format` Wasm component.
//!
//! Keep the shape and replace the decoder: `info` names the provider,
//! `probe` judges the first bytes alone, `open` keeps the source Leafturn
//! hands over, `describe` reports the image, and `decode` reserves the
//! output, writes whole rows and commits. The component imports nothing but
//! `lt:format`, so it can read only the file it is given.

wit_bindgen::generate!({
    path: "../wit/lt-format@1",
    world: "format-provider",
});

use exports::lt::format::provider::{
    Guest, GuestMemberByteSource, GuestSession, MemberByteSource, Session,
};
use lt::format::output::FrameSink;
use lt::format::source::ByteSource;
use lt::format::types::{
    AccessClass, AlphaMode, ColorInfo, ColorModel, DecodeModes, DecodeRequest, DecodeTarget,
    Description, FrameShape, Limit, ListPage, MediaClass, PixelFormat, PlayCount, ProbeResult,
    ProviderError, ProviderInfo, ReadError,
};

/// The provider ID. It must equal `plugin.id` in `leafturn-plugin.toml`.
const ID: &str = "org.example.netpbm";
/// The longest header read, comments included.
const HEADER_BYTES: u32 = 4096;
/// The widest and tallest image accepted.
const MAX_EDGE: u32 = 1 << 16;
/// Bytes read per `read-at`; the host allows at most 1 MiB.
const CHUNK_BYTES: u32 = 1 << 20;

/// Why a header does not open.
enum Bad {
    /// Not a binary PGM or PPM, or a form this plugin leaves to others.
    Unsupported,
    /// The file ends inside the header.
    Truncated,
    /// The header is broken.
    Corrupt(&'static str),
}

impl From<Bad> for ProviderError {
    fn from(bad: Bad) -> Self {
        match bad {
            Bad::Unsupported => Self::Unsupported,
            Bad::Truncated => Self::Truncated,
            Bad::Corrupt(why) => Self::Corrupt(why.into()),
        }
    }
}

/// A parsed `P5` or `P6` header.
#[derive(Clone, Copy)]
struct Header {
    /// 1 for gray, 3 for RGB.
    channels: u32,
    width: u32,
    height: u32,
    /// The largest sample value, 1 to 255.
    maxval: u32,
    /// Where the samples start.
    data: u64,
}

struct Tokens<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl Tokens<'_> {
    /// The next decimal number, after whitespace and `#` comments.
    fn number(&mut self) -> Result<u32, Bad> {
        loop {
            match self.bytes.get(self.at) {
                None => return Err(Bad::Truncated),
                Some(b'#') => {
                    while self.bytes.get(self.at).is_some_and(|byte| *byte != b'\n') {
                        self.at += 1;
                    }
                }
                Some(byte) if byte.is_ascii_whitespace() => self.at += 1,
                Some(_) => break,
            }
        }
        let start = self.at;
        let mut value = 0_u32;
        while let Some(digit) = self.bytes.get(self.at).filter(|byte| byte.is_ascii_digit()) {
            value = value
                .checked_mul(10)
                .and_then(|value| value.checked_add(u32::from(digit - b'0')))
                .ok_or(Bad::Corrupt("a header number is too large"))?;
            self.at += 1;
        }
        if self.at == start {
            return Err(Bad::Corrupt("expected a number in the header"));
        }
        if self.at == self.bytes.len() {
            return Err(Bad::Truncated);
        }
        Ok(value)
    }
}

impl Header {
    fn parse(bytes: &[u8]) -> Result<Self, Bad> {
        let channels = match bytes.get(..2) {
            Some(b"P5") => 1,
            Some(b"P6") => 3,
            Some(_) => return Err(Bad::Unsupported),
            None if b"P5".starts_with(bytes) || b"P6".starts_with(bytes) => {
                return Err(Bad::Truncated);
            }
            None => return Err(Bad::Unsupported),
        };
        // The magic number ends at whitespace, or at a comment: "P51 1 1" is
        // not a P5 image of 1 by 1.
        match bytes.get(2) {
            None => return Err(Bad::Truncated),
            Some(byte) if byte.is_ascii_whitespace() || *byte == b'#' => {}
            Some(_) => return Err(Bad::Unsupported),
        }
        let mut tokens = Tokens { bytes, at: 2 };
        let (width, height, maxval) = (tokens.number()?, tokens.number()?, tokens.number()?);
        if !(1..=MAX_EDGE).contains(&width) || !(1..=MAX_EDGE).contains(&height) {
            return Err(Bad::Corrupt("the image size is outside 1 to 65536"));
        }
        // Samples above 255 take two bytes; this starter leaves them to
        // other providers.
        if maxval > 255 {
            return Err(Bad::Unsupported);
        }
        if maxval == 0 {
            return Err(Bad::Corrupt("maxval is 0"));
        }
        // One whitespace byte ends the header.
        if !bytes[tokens.at].is_ascii_whitespace() {
            return Err(Bad::Corrupt("the header does not end in whitespace"));
        }
        Ok(Self {
            channels,
            width,
            height,
            maxval,
            data: tokens.at as u64 + 1,
        })
    }

    const fn format(self) -> PixelFormat {
        if self.channels == 1 {
            PixelFormat::Gray8
        } else {
            PixelFormat::Rgba8
        }
    }

    /// Source bytes per row.
    const fn row_bytes(self) -> u32 {
        self.width * self.channels
    }
}

fn read(source: &ByteSource, offset: u64, len: u32) -> Result<Vec<u8>, ProviderError> {
    source.read_at(offset, len).map_err(|error| match error {
        ReadError::TooLarge | ReadError::BudgetExhausted => {
            ProviderError::LimitExceeded(Limit::ReadBytes)
        }
        ReadError::Io(_) => ProviderError::Truncated,
        ReadError::Cancelled => ProviderError::Cancelled,
    })
}

struct Netpbm;

impl Guest for Netpbm {
    type Session = Image;
    type MemberByteSource = NoMember;

    fn info() -> ProviderInfo {
        ProviderInfo {
            id: ID.into(),
            version: env!("CARGO_PKG_VERSION").into(),
            media: vec![MediaClass::Still],
            extensions: vec!["pgm".into(), "ppm".into(), "pnm".into()],
        }
    }

    fn probe(head: Vec<u8>, _name_hint: Option<String>) -> ProbeResult {
        ProbeResult {
            score: if Header::parse(&head).is_ok() { 100 } else { 0 },
            media: MediaClass::Still,
            access: AccessClass::Random,
        }
    }

    fn open(source: ByteSource) -> Result<Session, ProviderError> {
        let head = read(&source, 0, HEADER_BYTES)?;
        let header = Header::parse(&head)?;
        Ok(Session::new(Image { source, header }))
    }
}

enum NoMember {}

impl GuestMemberByteSource for NoMember {
    fn len(&self) -> u64 {
        match *self {}
    }

    fn read_at(&self, _offset: u64, _len: u32) -> Result<Vec<u8>, ReadError> {
        match *self {}
    }
}

/// One open image.
struct Image {
    source: ByteSource,
    header: Header,
}

impl Image {
    /// Converts source rows to output rows: samples scaled to 0-255, and
    /// RGB widened to opaque RGBA.
    fn expand(&self, rows: &[u8]) -> Vec<u8> {
        let maxval = self.header.maxval;
        let scale = |sample: u8| {
            if maxval == 255 {
                sample
            } else {
                u8::try_from(u32::from(sample).min(maxval) * 255 / maxval).unwrap_or(u8::MAX)
            }
        };
        if self.header.channels == 1 {
            return rows.iter().map(|sample| scale(*sample)).collect();
        }
        rows.as_chunks::<3>()
            .0
            .iter()
            .flat_map(|[red, green, blue]| [scale(*red), scale(*green), scale(*blue), u8::MAX])
            .collect()
    }
}

impl GuestSession for Image {
    fn describe(&self) -> Result<Description, ProviderError> {
        let header = self.header;
        Ok(Description {
            width: header.width,
            height: header.height,
            format: header.format(),
            alpha: AlphaMode::Opaque,
            frames: Vec::new(),
            plays: PlayCount::Times(1),
            page_count: 0,
            orientation: 0,
            icc_profile: None,
            color: ColorInfo {
                model: if header.channels == 1 {
                    ColorModel::Gray
                } else {
                    ColorModel::Rgb
                },
                bit_depth: 8,
                cicp: None,
                icc_oversized: false,
                icc_cap_bytes: None,
            },
            modes: DecodeModes::FULL,
            vector: false,
            peak_working_set: u64::from(CHUNK_BYTES) * 5,
        })
    }

    fn decode(&self, request: DecodeRequest, sink: &FrameSink) -> Result<(), ProviderError> {
        if request.index != 0 || !matches!(request.target, DecodeTarget::Full) {
            return Err(ProviderError::Unsupported);
        }
        let header = self.header;
        sink.reserve(FrameShape {
            width: header.width,
            height: header.height,
            format: header.format(),
            alpha: AlphaMode::Opaque,
        })?;
        let rows_per_read = (CHUNK_BYTES / header.row_bytes()).max(1);
        let mut row = 0;
        while row < header.height {
            let rows = rows_per_read.min(header.height - row);
            let offset = header.data + u64::from(row) * u64::from(header.row_bytes());
            let bytes = read(&self.source, offset, rows * header.row_bytes())?;
            if bytes.len() < (rows * header.row_bytes()) as usize {
                return Err(ProviderError::Truncated);
            }
            sink.write_rows(row, &self.expand(&bytes))?;
            row += rows;
        }
        sink.commit()
    }

    fn list(&self, _cursor: u64, _limit: u32) -> Result<ListPage, ProviderError> {
        Err(ProviderError::Unsupported)
    }

    fn open_member(&self, _token: u64, _max_bytes: u32) -> Result<MemberByteSource, ProviderError> {
        Err(ProviderError::Unsupported)
    }
}

export!(Netpbm);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_magic_number_must_end_before_the_size() {
        for good in [
            &b"P5 1 1 255\n\0"[..],
            b"P6\n2 1\n255\n",
            b"P5#note\n1 1\n255\n",
        ] {
            assert!(Header::parse(good).is_ok(), "{good:?}");
        }
        for run_on in [&b"P51 1 1\n\0"[..], b"P61 1 1\n\0", b"P5x 1 1 255\n"] {
            assert!(
                matches!(Header::parse(run_on), Err(Bad::Unsupported)),
                "{run_on:?}"
            );
        }
        for short in [&b"P5"[..], b"P6"] {
            assert!(matches!(Header::parse(short), Err(Bad::Truncated)));
        }
        assert!(matches!(Header::parse(b"P4 1 1\n"), Err(Bad::Unsupported)));
    }
}
