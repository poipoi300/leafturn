//! A provider that misbehaves on request, for conformance and cutoff tests.
//!
//! A source is `FAULT:<mode>` followed by optional bytes. The same code runs
//! compiled in, as a Wasm component and as a native worker, so every
//! executor faces identical faults.

use lt_format_api::{
    AccessClass, AlphaMode, ByteSource, DecodeModes, DecodeRequest, DecodeTarget, Description,
    Entry, EntryKind, FormatProvider, FrameShape, FrameSink, ListPage, MediaClass, PixelFormat,
    ProbeResult, ProviderError, ProviderInfo, Session,
};

/// The prefix that marks a fault source.
pub const MAGIC: &[u8] = b"FAULT:";

/// Edge of the frame every still fault describes.
pub const EDGE: u32 = 512;

/// Entries in a `list` fault's archive.
pub const ENTRIES: u64 = 10_000;

/// What a fault source asks the provider to do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// Decode correctly: a `EDGE`² frame of [`pixel`] values.
    Tile,
    /// Spin forever in `decode`.
    Loop,
    /// Spin forever in `probe`.
    ProbeLoop,
    /// Allocate and touch 1 GiB in `decode`.
    Alloc,
    /// Write a row one byte short.
    BadStride,
    /// Reserve one row more than requested.
    Oversize,
    /// Write rows past the reserved height.
    PastEnd,
    /// Return without committing.
    NoCommit,
    /// Abort the process or trap the instance.
    Crash,
    /// An archive of [`ENTRIES`] members.
    List,
    /// A listing that ignores its limit and never advances.
    BadList,
    /// A description with EXIF orientation 9.
    BadDescribe,
}

impl Mode {
    /// Every mode and its source spelling.
    pub const ALL: [(Self, &'static str); 12] = [
        (Self::Tile, "tile"),
        (Self::Loop, "loop"),
        (Self::ProbeLoop, "probe-loop"),
        (Self::Alloc, "alloc"),
        (Self::BadStride, "bad-stride"),
        (Self::Oversize, "oversize"),
        (Self::PastEnd, "past-end"),
        (Self::NoCommit, "no-commit"),
        (Self::Crash, "crash"),
        (Self::List, "list"),
        (Self::BadList, "bad-list"),
        (Self::BadDescribe, "bad-describe"),
    ];

    /// The source bytes that select this mode.
    #[must_use]
    pub fn source(self) -> Vec<u8> {
        let (_, name) = Self::ALL
            .iter()
            .find(|(mode, _)| *mode == self)
            .expect("every mode is listed");
        [MAGIC, name.as_bytes(), b"\n"].concat()
    }

    fn parse(head: &[u8]) -> Option<Self> {
        let rest = head.strip_prefix(MAGIC)?;
        let name = rest.split(|&byte| byte == b'\n').next()?;
        Self::ALL
            .iter()
            .find(|(_, spelling)| spelling.as_bytes() == name)
            .map(|(mode, _)| *mode)
    }
}

/// The RGBA8 value of pixel `(x, y)` in a `tile` frame.
#[must_use]
pub fn pixel(x: u32, y: u32) -> [u8; 4] {
    let [x0, x1, ..] = x.to_le_bytes();
    let [y0, y1, ..] = y.to_le_bytes();
    [x0, y0, x1 ^ y1, 0xff]
}

/// The fault-injection provider.
#[derive(Debug)]
pub struct FaultProvider {
    info: ProviderInfo,
}

impl Default for FaultProvider {
    fn default() -> Self {
        Self {
            info: ProviderInfo {
                id: "org.leafturn.test.fault".into(),
                version: env!("CARGO_PKG_VERSION").into(),
                media: vec![MediaClass::Still, MediaClass::Archive],
                extensions: Vec::new(),
            },
        }
    }
}

impl FormatProvider for FaultProvider {
    fn info(&self) -> &ProviderInfo {
        &self.info
    }

    fn probe(
        &mut self,
        head: &[u8],
        _name_hint: Option<&str>,
    ) -> Result<ProbeResult, ProviderError> {
        let Some(mode) = Mode::parse(head) else {
            return Ok(ProbeResult::NOT_MINE);
        };
        if mode == Mode::ProbeLoop {
            spin();
        }
        let media = if matches!(mode, Mode::List | Mode::BadList) {
            MediaClass::Archive
        } else {
            MediaClass::Still
        };
        Ok(ProbeResult {
            score: 100,
            media,
            access: AccessClass::Random,
        })
    }

    fn open(&mut self, source: Box<dyn ByteSource>) -> Result<Box<dyn Session>, ProviderError> {
        let mut head = [0; 32];
        let read = source.read_at(0, &mut head)?;
        let mode = Mode::parse(&head[..read]).ok_or(ProviderError::Unsupported)?;
        Ok(Box::new(FaultSession { mode }))
    }
}

fn spin() -> ! {
    let mut counter = 0_u64;
    loop {
        counter = std::hint::black_box(counter.wrapping_add(1));
    }
}

struct FaultSession {
    mode: Mode,
}

impl FaultSession {
    fn description(&self) -> Description {
        Description {
            width: EDGE,
            height: EDGE,
            format: PixelFormat::Rgba8,
            alpha: AlphaMode::Opaque,
            frames: Vec::new(),
            plays: lt_format_api::PlayCount::ONCE,
            page_count: 0,
            orientation: if self.mode == Mode::BadDescribe { 9 } else { 0 },
            icc_profile: None,
            color: lt_format_api::ColorInfo::default(),
            modes: DecodeModes {
                full: true,
                scaled: false,
                region: false,
            },
            vector: false,
            peak_working_set: 0,
        }
    }
}

fn shape(height: u32) -> FrameShape {
    FrameShape {
        width: EDGE,
        height,
        format: PixelFormat::Rgba8,
        alpha: AlphaMode::Opaque,
    }
}

/// Writes the `tile` frame in 64-row batches.
fn write_tile(sink: &mut dyn FrameSink) -> Result<(), ProviderError> {
    const BATCH: u32 = 64;
    let mut rows = Vec::with_capacity((EDGE * BATCH * 4) as usize);
    for first in (0..EDGE).step_by(BATCH as usize) {
        rows.clear();
        for y in first..first + BATCH {
            rows.extend((0..EDGE).flat_map(|x| pixel(x, y)));
        }
        sink.write_rows(first, &rows)?;
    }
    Ok(())
}

impl Session for FaultSession {
    fn describe(&mut self) -> Result<Description, ProviderError> {
        Ok(self.description())
    }

    fn decode(
        &mut self,
        request: &DecodeRequest,
        sink: &mut dyn FrameSink,
    ) -> Result<(), ProviderError> {
        if request.target != DecodeTarget::Full || request.index != 0 {
            return Err(ProviderError::Unsupported);
        }
        let row = (EDGE * 4) as usize;
        match self.mode {
            Mode::Tile => {
                sink.reserve(shape(EDGE))?;
                write_tile(sink)?;
                sink.commit()
            }
            Mode::Loop | Mode::ProbeLoop => spin(),
            Mode::Alloc => {
                let mut hog = vec![0_u8; 1 << 30];
                for page in hog.chunks_mut(4096) {
                    page[0] = 1;
                }
                Err(ProviderError::Corrupt(format!(
                    "allocated {} bytes unchecked",
                    std::hint::black_box(hog).len()
                )))
            }
            Mode::BadStride => {
                sink.reserve(shape(EDGE))?;
                sink.write_rows(0, &vec![0; row - 1])?;
                sink.commit()
            }
            Mode::Oversize => {
                sink.reserve(shape(EDGE + 1))?;
                sink.commit()
            }
            Mode::PastEnd => {
                sink.reserve(shape(EDGE))?;
                sink.write_rows(EDGE - 1, &vec![0; row * 2])?;
                sink.commit()
            }
            Mode::NoCommit => {
                sink.reserve(shape(EDGE))?;
                write_tile(sink)
            }
            Mode::Crash => std::process::abort(),
            Mode::List | Mode::BadList | Mode::BadDescribe => Err(ProviderError::Unsupported),
        }
    }

    fn list(&mut self, cursor: u64, limit: u32) -> Result<ListPage, ProviderError> {
        let end = match self.mode {
            Mode::List => cursor.saturating_add(u64::from(limit)).min(ENTRIES),
            Mode::BadList => cursor + u64::from(limit) + 1,
            _ => return Err(ProviderError::Unsupported),
        };
        let entries = (cursor..end)
            .map(|token| Entry {
                token,
                raw_name: format!("page-{token:05}.png").into_bytes(),
                encoding_hint: Some("utf-8".into()),
                kind: EntryKind::File,
                size: Some(token),
                packed_size: None,
                access: AccessClass::Random,
            })
            .collect();
        let next = match self.mode {
            Mode::BadList => Some(cursor),
            _ => (end < ENTRIES).then_some(end),
        };
        Ok(ListPage { entries, next })
    }
}

#[cfg(test)]
mod tests {
    use lt_format_api::{FrameBuf, Limit, OutputContract, ReadError};

    use super::*;

    struct Bytes(Vec<u8>);

    impl ByteSource for Bytes {
        fn len(&self) -> Option<u64> {
            Some(self.0.len() as u64)
        }

        fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<usize, ReadError> {
            let start = usize::try_from(offset).unwrap().min(self.0.len());
            let count = buf.len().min(self.0.len() - start);
            buf[..count].copy_from_slice(&self.0[start..start + count]);
            Ok(count)
        }
    }

    fn session(mode: Mode) -> Box<dyn Session> {
        FaultProvider::default()
            .open(Box::new(Bytes(mode.source())))
            .unwrap()
    }

    fn decode(mode: Mode) -> Result<lt_format_api::Frame, ProviderError> {
        let mut session = session(mode);
        let contract =
            OutputContract::for_request(&session.describe()?, 0, DecodeTarget::Full, u64::MAX)?;
        let mut buf = FrameBuf::new(contract);
        session.decode(
            &DecodeRequest {
                index: 0,
                target: DecodeTarget::Full,
            },
            &mut buf,
        )?;
        buf.finish()
    }

    fn rejected(mode: Mode) -> String {
        match decode(mode) {
            Err(ProviderError::OutputRejected(message)) => message,
            other => panic!("{mode:?} gave {other:?}"),
        }
    }

    #[test]
    fn every_mode_round_trips_through_its_source() {
        let mut provider = FaultProvider::default();
        for (mode, _) in Mode::ALL {
            assert_eq!(Mode::parse(&mode.source()), Some(mode));
            if mode != Mode::ProbeLoop {
                assert_eq!(provider.probe(&mode.source(), None).unwrap().score, 100);
            }
        }
        assert_eq!(
            provider.probe(b"FAULT:nope\n", None).unwrap(),
            ProbeResult::NOT_MINE
        );
        assert_eq!(provider.probe(b"PNG", None).unwrap(), ProbeResult::NOT_MINE);
        assert_eq!(
            provider.probe(&Mode::List.source(), None).unwrap().media,
            MediaClass::Archive
        );
        assert_eq!(
            provider.open(Box::new(Bytes(b"x".to_vec()))).err(),
            Some(ProviderError::Unsupported)
        );
        assert_eq!(provider.info().id, "org.leafturn.test.fault");
    }

    #[test]
    fn tile_writes_the_documented_pattern() {
        let frame = decode(Mode::Tile).unwrap();
        assert_eq!(frame.pixels.len(), (EDGE * EDGE * 4) as usize);
        assert_eq!(frame.pixels[..4], pixel(0, 0));
        let last = frame.pixels.len() - 4;
        assert_eq!(frame.pixels[last..], pixel(EDGE - 1, EDGE - 1));
    }

    #[test]
    fn output_faults_are_caught_by_the_frame_contract() {
        assert!(rejected(Mode::BadStride).contains("whole number"));
        assert!(rejected(Mode::Oversize).contains("does not satisfy"));
        assert!(rejected(Mode::PastEnd).contains("outside height"));
        assert!(rejected(Mode::NoCommit).contains("without commit"));
    }

    #[test]
    fn listing_pages_through_every_entry() {
        let mut session = session(Mode::List);
        let mut cursor = 0;
        let mut seen = 0;
        loop {
            let page = session.list(cursor, 256).unwrap();
            seen += page.entries.len() as u64;
            match page.next {
                Some(next) => cursor = next,
                None => break,
            }
        }
        assert_eq!(seen, ENTRIES);
        assert_eq!(session.list(ENTRIES, 10).unwrap(), ListPage::default());
        assert_eq!(
            session.list(0, 1).unwrap().entries[0].raw_name,
            b"page-00000.png"
        );
        assert_eq!(
            self::session(Mode::Tile).list(0, 1),
            Err(ProviderError::Unsupported)
        );
    }

    #[test]
    fn contract_breaking_modes_break_it_as_documented() {
        let page = session(Mode::BadList).list(4, 2).unwrap();
        assert_eq!((page.entries.len(), page.next), (3, Some(4)));
        assert_eq!(
            session(Mode::BadDescribe).describe().unwrap().orientation,
            9
        );
        assert_eq!(
            FaultProvider::default()
                .probe(&Mode::BadList.source(), None)
                .unwrap()
                .media,
            MediaClass::Archive
        );
    }

    #[test]
    fn non_decoding_modes_refuse_other_targets() {
        let mut session = session(Mode::List);
        let contract =
            OutputContract::for_request(&session.describe().unwrap(), 0, DecodeTarget::Full, 0)
                .unwrap();
        let full = DecodeRequest {
            index: 0,
            target: DecodeTarget::Full,
        };
        assert_eq!(
            session.decode(&full, &mut FrameBuf::new(contract)),
            Err(ProviderError::Unsupported)
        );
        let scaled = DecodeRequest {
            index: 0,
            target: DecodeTarget::Scaled(8),
        };
        assert_eq!(
            self::session(Mode::Tile).decode(&scaled, &mut FrameBuf::new(contract)),
            Err(ProviderError::Unsupported)
        );
        let mut tile = self::session(Mode::Tile);
        assert_eq!(
            tile.decode(&full, &mut FrameBuf::new(contract)),
            Err(ProviderError::LimitExceeded(Limit::OutputBytes))
        );
    }
}
