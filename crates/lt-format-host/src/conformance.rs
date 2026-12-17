//! The provider conformance harness (PLAN §6.7).
//!
//! Each check drives a provider only through [`FormatProvider`], so the same
//! check runs against built-in, Wasm and worker executors. First-party
//! providers run these in CI from `providers/conformance`.

use std::time::{Duration, Instant};

use lt_format_api::{
    ByteSource, DecodeRequest, FormatProvider, Frame, FrameBuf, Limit, OutputContract, ProbeResult,
    ProviderError,
};
use sha2::{Digest, Sha256};

/// A provider broke the contract.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum Violation {
    /// Two probes of the same bytes disagreed.
    #[error("probe is not pure: {first:?} then {second:?}")]
    ImpureProbe {
        /// First verdict.
        first: ProbeResult,
        /// Second verdict.
        second: ProbeResult,
    },
    /// A call failed where it must succeed.
    #[error("{call} failed: {error}")]
    Failed {
        /// The call.
        call: &'static str,
        /// Its error.
        error: ProviderError,
    },
    /// A runaway call returned something other than the expected cutoff.
    #[error("expected {expected:?}, got {got:?}")]
    WrongCutoff {
        /// The limit the host should have enforced.
        expected: Limit,
        /// What the call returned.
        got: Result<(), ProviderError>,
    },
    /// A runaway call outlived its deadline by more than the allowed slack.
    #[error("cut off after {elapsed:?}, allowed {allowed:?}")]
    LateCutoff {
        /// Time to cutoff.
        elapsed: Duration,
        /// Deadline plus slack.
        allowed: Duration,
    },
    /// A listing page broke its bounds.
    #[error("listing page {page} returned {entries} entries for a limit of {limit}")]
    OversizedPage {
        /// Page number.
        page: usize,
        /// Entries returned.
        entries: usize,
        /// The requested limit.
        limit: u32,
    },
    /// A listing cursor did not advance.
    #[error("listing cursor {0} repeated")]
    StuckCursor(u64),
}

fn failed(call: &'static str) -> impl FnOnce(ProviderError) -> Violation {
    move |error| Violation::Failed { call, error }
}

/// Probes `head` twice and requires identical verdicts.
///
/// # Errors
///
/// [`Violation::ImpureProbe`] or a failed call.
pub fn probe_is_pure(
    provider: &mut dyn FormatProvider,
    head: &[u8],
    name_hint: Option<&str>,
) -> Result<ProbeResult, Violation> {
    let first = provider.probe(head, name_hint).map_err(failed("probe"))?;
    let second = provider.probe(head, name_hint).map_err(failed("probe"))?;
    if first == second {
        Ok(first)
    } else {
        Err(Violation::ImpureProbe { first, second })
    }
}

/// SHA-256 over the frame's shape and pixels, as stored pixel hashes use.
#[must_use]
pub fn frame_hash(frame: &Frame) -> [u8; 32] {
    let mut hasher = Sha256::new();
    let shape = frame.shape;
    hasher.update(shape.width.to_le_bytes());
    hasher.update(shape.height.to_le_bytes());
    hasher.update(format!("{:?}/{:?}", shape.format, shape.alpha).as_bytes());
    hasher.update(&frame.pixels);
    hasher.finalize().into()
}

/// Opens `source`, describes it and decodes `request` into a host frame.
///
/// # Errors
///
/// The first failing call.
pub fn decode(
    provider: &mut dyn FormatProvider,
    source: Box<dyn ByteSource>,
    request: DecodeRequest,
    max_bytes: u64,
) -> Result<Frame, ProviderError> {
    let mut session = provider.open(source)?;
    let description = session.describe()?;
    let contract =
        OutputContract::for_request(&description, request.index, request.target, max_bytes)?;
    let mut buf = FrameBuf::new(contract);
    session.decode(&request, &mut buf)?;
    buf.finish()
}

/// How a runaway call was stopped.
#[derive(Clone, Copy, Debug)]
pub struct Cutoff {
    /// From the call to its error.
    pub elapsed: Duration,
}

/// Decodes a runaway `source`, requires the `expected` cutoff within
/// `allowed`, then requires the provider to probe `healthy` afterwards.
///
/// # Errors
///
/// The [`Violation`] that broke the check.
pub fn survives_runaway(
    provider: &mut dyn FormatProvider,
    source: Box<dyn ByteSource>,
    expected: Limit,
    allowed: Duration,
    healthy: &[u8],
) -> Result<Cutoff, Violation> {
    let started = Instant::now();
    let got = decode(
        provider,
        source,
        DecodeRequest {
            index: 0,
            target: lt_format_api::DecodeTarget::Full,
        },
        u64::MAX,
    )
    .map(drop);
    let elapsed = started.elapsed();
    if got != Err(ProviderError::LimitExceeded(expected)) {
        return Err(Violation::WrongCutoff { expected, got });
    }
    if elapsed > allowed {
        return Err(Violation::LateCutoff { elapsed, allowed });
    }
    let after = provider
        .probe(healthy, None)
        .map_err(failed("probe after cutoff"))?;
    if after.score == 0 {
        return Err(Violation::Failed {
            call: "probe after cutoff",
            error: ProviderError::Unsupported,
        });
    }
    Ok(Cutoff { elapsed })
}

/// What a paged listing produced.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Listing {
    /// Entries across all pages.
    pub entries: u64,
    /// Pages fetched.
    pub pages: usize,
    /// The most entries the host held at once.
    pub largest_page: usize,
}

/// Lists every member `limit` entries at a time, holding one page at once.
///
/// # Errors
///
/// [`Violation::OversizedPage`], [`Violation::StuckCursor`] or a failed
/// call.
pub fn list_all(
    provider: &mut dyn FormatProvider,
    source: Box<dyn ByteSource>,
    limit: u32,
) -> Result<Listing, Violation> {
    let mut session = provider.open(source).map_err(failed("open"))?;
    let mut listing = Listing::default();
    let mut cursor = 0;
    loop {
        let page = session.list(cursor, limit).map_err(failed("list"))?;
        if page.entries.len() > limit as usize {
            return Err(Violation::OversizedPage {
                page: listing.pages,
                entries: page.entries.len(),
                limit,
            });
        }
        listing.pages += 1;
        listing.entries += page.entries.len() as u64;
        listing.largest_page = listing.largest_page.max(page.entries.len());
        match page.next {
            Some(next) if next <= cursor => return Err(Violation::StuckCursor(next)),
            Some(next) => cursor = next,
            None => return Ok(listing),
        }
    }
}

#[cfg(test)]
mod tests {
    use lt_format_api::{
        AccessClass, AlphaMode, DecodeModes, DecodeTarget, Description, Entry, EntryKind,
        FrameShape, FrameSink, ListPage, MediaClass, PixelFormat, ProviderInfo, Session,
    };

    use super::*;
    use crate::source::MemorySource;

    #[derive(Default)]
    struct Scripted {
        probes: u8,
        impure: bool,
        decode: Option<ProviderError>,
        pages: Vec<ListPage>,
        sleep: Duration,
    }

    struct ScriptedSession {
        decode: Option<ProviderError>,
        pages: Vec<ListPage>,
        sleep: Duration,
    }

    impl FormatProvider for Scripted {
        fn info(&self) -> &ProviderInfo {
            unreachable!("not used by the harness")
        }
        fn probe(&mut self, _: &[u8], _: Option<&str>) -> Result<ProbeResult, ProviderError> {
            self.probes += 1;
            let score = if self.impure { self.probes } else { 7 };
            Ok(ProbeResult {
                score,
                media: MediaClass::Still,
                access: AccessClass::Random,
            })
        }
        fn open(&mut self, _: Box<dyn ByteSource>) -> Result<Box<dyn Session>, ProviderError> {
            Ok(Box::new(ScriptedSession {
                decode: self.decode.clone(),
                pages: std::mem::take(&mut self.pages),
                sleep: self.sleep,
            }))
        }
    }

    impl Session for ScriptedSession {
        fn describe(&mut self) -> Result<Description, ProviderError> {
            Ok(Description {
                width: 1,
                height: 1,
                format: PixelFormat::Gray8,
                alpha: AlphaMode::Opaque,
                frames: Vec::new(),
                plays: lt_format_api::PlayCount::ONCE,
                page_count: 0,
                orientation: 0,
                icc_profile: None,
                color: lt_format_api::ColorInfo::default(),
                modes: DecodeModes {
                    full: true,
                    scaled: false,
                    region: false,
                },
                vector: false,
                peak_working_set: 0,
            })
        }
        fn decode(
            &mut self,
            _: &DecodeRequest,
            sink: &mut dyn FrameSink,
        ) -> Result<(), ProviderError> {
            std::thread::sleep(self.sleep);
            if let Some(error) = self.decode.clone() {
                return Err(error);
            }
            sink.reserve(FrameShape {
                width: 1,
                height: 1,
                format: PixelFormat::Gray8,
                alpha: AlphaMode::Opaque,
            })?;
            sink.write_rows(0, &[42])?;
            sink.commit()
        }
        fn list(&mut self, _: u64, _: u32) -> Result<ListPage, ProviderError> {
            if self.pages.is_empty() {
                return Err(ProviderError::Unsupported);
            }
            Ok(self.pages.remove(0))
        }
    }

    fn source() -> Box<dyn ByteSource> {
        Box::new(MemorySource(vec![0; 4].into()))
    }

    fn page(count: usize, next: Option<u64>) -> ListPage {
        let entry = Entry {
            token: 0,
            raw_name: Vec::new(),
            encoding_hint: None,
            kind: EntryKind::File,
            size: None,
            packed_size: None,
            access: AccessClass::Random,
        };
        ListPage {
            entries: vec![entry; count],
            next,
        }
    }

    #[test]
    fn impure_probes_are_caught() {
        assert_eq!(
            probe_is_pure(&mut Scripted::default(), b"x", None)
                .unwrap()
                .score,
            7
        );
        let mut impure = Scripted {
            impure: true,
            ..Scripted::default()
        };
        assert!(matches!(
            probe_is_pure(&mut impure, b"x", None),
            Err(Violation::ImpureProbe { .. })
        ));
    }

    #[test]
    fn frames_hash_their_shape_and_pixels() {
        let full = DecodeRequest {
            index: 0,
            target: DecodeTarget::Full,
        };
        let frame = decode(&mut Scripted::default(), source(), full, 1).unwrap();
        assert_eq!(frame.pixels, [42]);
        let mut wider = frame.clone();
        wider.shape.width = 2;
        assert_ne!(frame_hash(&frame), frame_hash(&wider));
        assert_eq!(frame_hash(&frame), frame_hash(&frame.clone()));
    }

    #[test]
    fn cutoffs_must_be_the_expected_limit_in_time_and_leave_a_working_provider() {
        let limit = |limit| Scripted {
            decode: Some(ProviderError::LimitExceeded(limit)),
            ..Scripted::default()
        };
        let second = Duration::from_secs(1);
        assert!(
            survives_runaway(
                &mut limit(Limit::Deadline),
                source(),
                Limit::Deadline,
                second,
                b"x"
            )
            .is_ok()
        );
        assert!(matches!(
            survives_runaway(
                &mut limit(Limit::Memory),
                source(),
                Limit::Deadline,
                second,
                b"x"
            ),
            Err(Violation::WrongCutoff { .. })
        ));
        assert!(matches!(
            survives_runaway(
                &mut Scripted::default(),
                source(),
                Limit::Deadline,
                second,
                b"x"
            ),
            Err(Violation::WrongCutoff { got: Ok(()), .. })
        ));
        let mut slow = limit(Limit::Deadline);
        slow.sleep = Duration::from_millis(20);
        assert!(matches!(
            survives_runaway(
                &mut slow,
                source(),
                Limit::Deadline,
                Duration::from_millis(1),
                b"x"
            ),
            Err(Violation::LateCutoff { .. })
        ));
    }

    #[test]
    fn a_provider_that_stops_recognising_after_a_cutoff_fails() {
        struct Forgetful(Scripted);
        impl FormatProvider for Forgetful {
            fn info(&self) -> &ProviderInfo {
                unreachable!()
            }
            fn probe(&mut self, _: &[u8], _: Option<&str>) -> Result<ProbeResult, ProviderError> {
                Ok(ProbeResult::NOT_MINE)
            }
            fn open(
                &mut self,
                source: Box<dyn ByteSource>,
            ) -> Result<Box<dyn Session>, ProviderError> {
                self.0.open(source)
            }
        }
        let mut forgetful = Forgetful(Scripted {
            decode: Some(ProviderError::LimitExceeded(Limit::Deadline)),
            ..Scripted::default()
        });
        assert!(matches!(
            survives_runaway(
                &mut forgetful,
                source(),
                Limit::Deadline,
                Duration::from_secs(1),
                b"x"
            ),
            Err(Violation::Failed {
                call: "probe after cutoff",
                ..
            })
        ));
    }

    #[test]
    fn listings_must_page_within_their_limit_and_advance() {
        let mut ok = Scripted {
            pages: vec![page(2, Some(2)), page(1, None)],
            ..Scripted::default()
        };
        assert_eq!(
            list_all(&mut ok, source(), 2).unwrap(),
            Listing {
                entries: 3,
                pages: 2,
                largest_page: 2
            }
        );
        let mut oversized = Scripted {
            pages: vec![page(3, None)],
            ..Scripted::default()
        };
        assert!(matches!(
            list_all(&mut oversized, source(), 2),
            Err(Violation::OversizedPage { .. })
        ));
        let mut stuck = Scripted {
            pages: vec![page(1, Some(1)), page(1, Some(1))],
            ..Scripted::default()
        };
        assert_eq!(
            list_all(&mut stuck, source(), 2),
            Err(Violation::StuckCursor(1))
        );
        assert!(matches!(
            list_all(&mut Scripted::default(), source(), 2),
            Err(Violation::Failed { call: "list", .. })
        ));
    }
}
