use std::{
    io::Read as _,
    num::NonZeroU32,
    sync::atomic::{AtomicBool, Ordering},
};

use lt_format_api::{
    ByteSource, DecodeRequest, DecodeTarget, FrameBuf, FrameShape, FrameSink, Limit,
    OutputContract, ReadError,
};
use lt_provider_zip::ZipIndex;

use super::*;
use crate::source::MemorySource;

const FRAME_BYTES: u64 = 64 << 20;
const WORKING_BYTES: u64 = 128 << 20;
const PREVIEW_EDGE: u32 = 1024;
const ARCHIVE_CHUNK: usize = 64 << 10;

/// Output requested by the reader.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DecodeQuality {
    /// At most 1024 pixels on the longest edge.
    Preview,
    /// Native pixels, subject to the reader's source size policy.
    Detail,
}

/// Input credit for the admitted job, evaluated after a bounded signature
/// probe has selected a candidate and before opening its decoder.
#[derive(Clone, Copy)]
pub struct CodecInputBudget {
    /// Input bytes held by the current lease.
    pub reserved: u64,
    /// Uses the candidate ID and bounded signature to estimate input bytes.
    pub required: fn(&str, &[u8], u64, bool) -> u64,
}

/// Limits passed from the admitted job to the host and provider.
#[derive(Clone, Copy)]
pub struct DecodeBudget {
    /// Maximum encoded source size.
    pub input: u64,
    /// Provider-open estimate, if this input is governed by the scheduler.
    pub codec_input: Option<CodecInputBudget>,
    /// Provider working set and any temporary full-size preview pixels.
    pub scratch: u64,
    /// Maximum decoded frame allocation for the requested output.
    pub frame: u64,
}

impl Default for DecodeBudget {
    fn default() -> Self {
        Self {
            input: u64::from(MEMBER_BYTES),
            codec_input: None,
            scratch: WORKING_BYTES,
            frame: FRAME_BYTES,
        }
    }
}

enum Input {
    Zip {
        source: Arc<FileSource>,
        index: Arc<ZipIndex>,
        slot: usize,
    },
    Archive {
        source: Arc<FileSource>,
        session: Arc<Mutex<Box<dyn Session>>>,
        token: u64,
    },
    Folder {
        snapshot: Arc<FolderSnapshot>,
        slot: usize,
    },
    Loose(Arc<FileSource>),
}

/// Immutable, revision-scoped read capability for one still page.
pub struct PageDecode {
    root: RootLocator,
    input: Input,
    member: Option<DecodeMember>,
    size: u64,
    name: String,
}

impl PageDecode {
    pub(super) fn from_page(root: &RootLocator, contents: &Contents, page: &Page) -> Self {
        let (input, root, member, size) = match contents {
            Contents::Folder(snapshot) => {
                let slot = usize::try_from(page.member).expect("folder member is a snapshot slot");
                let file = &snapshot.files()[slot];
                let stamp = file.stamp();
                (
                    Input::Folder {
                        snapshot: Arc::clone(snapshot),
                        slot,
                    },
                    RootLocator {
                        path: root.path.join(file.relative()),
                        stamp,
                    },
                    None,
                    stamp.size,
                )
            }
            Contents::Loose(source) => (
                Input::Loose(Arc::clone(source)),
                root.clone(),
                None,
                root.stamp.size,
            ),
            Contents::Archive {
                session,
                source,
                provider,
            } => {
                let PageEvidence::Member { size, .. } = page.locator.evidence else {
                    unreachable!("archive entry has member evidence");
                };
                (
                    Input::Archive {
                        source: Arc::clone(source),
                        session: Arc::clone(session),
                        token: page.member,
                    },
                    root.clone(),
                    Some(DecodeMember::Provider {
                        provider: Arc::clone(provider),
                        occurrence: page.locator.selector.clone(),
                    }),
                    size.unwrap_or(u64::from(MEMBER_BYTES)),
                )
            }
            Contents::Zip(_) => unreachable!("ZIP supplies its own page capability"),
        };
        Self {
            root,
            input,
            member,
            size,
            name: page.name.clone(),
        }
    }

    pub(super) fn zip(
        root: RootLocator,
        name: String,
        source: Arc<FileSource>,
        index: Arc<ZipIndex>,
        slot: usize,
        size: u64,
    ) -> Self {
        Self {
            root,
            input: Input::Zip {
                source,
                index,
                slot,
            },
            member: Some(DecodeMember::ZipSlot(slot as u64)),
            size,
            name,
        }
    }

    /// File identity and revision of the image or its containing archive.
    pub const fn root(&self) -> &RootLocator {
        &self.root
    }

    /// Archive member identity, independent of the reading order.
    pub const fn member(&self) -> Option<&DecodeMember> {
        self.member.as_ref()
    }

    /// Source name also used as the provider's probe hint.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Upper bound on encoded bytes admitted for the page.
    pub const fn encoded_bytes(&self) -> u64 {
        self.size
    }

    /// The current archive worker exposes a single seek cursor.
    pub const fn serial(&self) -> bool {
        matches!(self.input, Input::Archive { .. })
    }

    /// Validates this capability against the filesystem before a cache hit
    /// or a decode can be used.
    ///
    /// # Errors
    ///
    /// Returns the source error or a revision mismatch.
    pub fn validate(&self) -> Result<(), BookError> {
        match &self.input {
            Input::Folder { snapshot, slot } => {
                snapshot.open(*slot)?;
                Ok(())
            }
            Input::Zip { source, .. } | Input::Archive { source, .. } | Input::Loose(source) => {
                zip::check_revision(source, &self.root)
            }
        }
    }

    /// Decodes under the reservation, checking revision and cancellation
    /// around IO and at provider reads and row writes.
    ///
    /// # Errors
    ///
    /// Returns the source, cancellation, provider or budget error.
    pub fn decode(
        &self,
        stills: &mut Registry,
        quality: DecodeQuality,
        budget: DecodeBudget,
        cancelled: Arc<AtomicBool>,
    ) -> Result<DecodedPage, BookError> {
        check_cancel(&cancelled)?;
        if self.size > u64::from(MEMBER_BYTES) && matches!(self.input, Input::Zip { .. }) {
            // The ZIP producer's declared expansion exceeds its output cap.
            return Err(ProviderError::LimitExceeded(Limit::OutputBytes).into());
        }
        if self.size > budget.input.min(u64::from(MEMBER_BYTES)) {
            return Err(ProviderError::LimitExceeded(Limit::ReadBytes).into());
        }
        let result = (|| match &self.input {
            Input::Folder { snapshot, slot } => {
                let file = Arc::new(FileSource::from_local(snapshot.open(*slot)?));
                self.decode_source(stills, quality, budget, &cancelled, self.size, || {
                    Box::new(ArcFile(Arc::clone(&file)))
                })
            }
            Input::Loose(file) => {
                self.validate()?;
                self.decode_source(stills, quality, budget, &cancelled, self.size, || {
                    Box::new(ArcFile(Arc::clone(file)))
                })
            }
            Input::Zip {
                source,
                index,
                slot,
            } => {
                self.validate()?;
                let mut reader = index.open_member(source.local(), *slot)?;
                let len = usize::try_from(self.size).expect("member size is bounded");
                let mut bytes = vec![0; len];
                for chunk in bytes.chunks_mut(ARCHIVE_CHUNK) {
                    check_cancel(&cancelled)?;
                    reader.read_exact(chunk).map_err(ZipError::from_member_io)?;
                }
                // Check empty members and confirm that the stream ended.
                reader.read(&mut [0]).map_err(ZipError::from_member_io)?;
                self.decode_memory(stills, quality, budget, &cancelled, bytes)
            }
            Input::Archive { session, token, .. } => {
                self.validate()?;
                let mut session = session.lock().unwrap();
                check_cancel(&cancelled)?;
                let cap = u32::try_from(self.size).expect("member size is bounded");
                let bytes = session.read_member(*token, cap)?;
                drop(session);
                self.decode_memory(stills, quality, budget, &cancelled, bytes)
            }
        })();
        check_cancel(&cancelled)?;
        self.validate()?;
        result
    }

    fn decode_memory(
        &self,
        stills: &mut Registry,
        quality: DecodeQuality,
        budget: DecodeBudget,
        cancelled: &Arc<AtomicBool>,
        bytes: Vec<u8>,
    ) -> Result<DecodedPage, BookError> {
        check_cancel(cancelled)?;
        let encoded = bytes.len() as u64;
        let bytes: Arc<[u8]> = bytes.into();
        self.decode_source(stills, quality, budget, cancelled, encoded, || {
            Box::new(MemorySource(Arc::clone(&bytes)))
        })
    }

    fn decode_source(
        &self,
        stills: &mut Registry,
        quality: DecodeQuality,
        budget: DecodeBudget,
        cancelled: &Arc<AtomicBool>,
        encoded: u64,
        source: impl Fn() -> Box<dyn ByteSource>,
    ) -> Result<DecodedPage, BookError> {
        let (_, mut still) = stills.open_using(
            Some(&self.name),
            || {
                Box::new(CancelSource {
                    source: source(),
                    cancelled: Arc::clone(cancelled),
                })
            },
            |candidate, head, provider, source| {
                if let Some(credit) = budget.codec_input {
                    let required =
                        (credit.required)(&candidate.id, head, encoded, self.member.is_some());
                    if required > credit.reserved {
                        return Err(OpenAttempt::Terminal(BookError::InputRequired(required)));
                    }
                }
                provider.open(source).map_err(OpenAttempt::Provider)
            },
        )?;
        let description = still.describe()?.checked()?;
        let native = (description.width, description.height);
        if native.0 > 16_384 || native.1 > 16_384 {
            return Err(ProviderError::LimitExceeded(Limit::OutputBytes).into());
        }
        let native_bytes = u64::from(native.0)
            * u64::from(native.1)
            * u64::from(description.format.bytes_per_pixel());
        let maximum = stills.still_policy.maximum_source_size;
        let detail_size = maximum.map_or(native, |size| crate::still::fitted_size(native, size));
        let preview = quality == DecodeQuality::Preview;
        let scaled = preview && native.0.max(native.1) > PREVIEW_EDGE && description.modes.scaled;
        let target = if scaled {
            DecodeTarget::Scaled(PREVIEW_EDGE)
        } else {
            DecodeTarget::Full
        };
        let scratch_bytes = description.peak_working_set;
        if scratch_bytes > WORKING_BYTES {
            return Err(ProviderError::LimitExceeded(Limit::Memory).into());
        }
        if scratch_bytes > budget.scratch {
            return Err(BookError::ScratchRequired(scratch_bytes));
        }
        if native_bytes > FRAME_BYTES {
            return Err(ProviderError::LimitExceeded(Limit::OutputBytes).into());
        }
        check_cancel(cancelled)?;
        let request = DecodeRequest { index: 0, target };
        let edge = NonZeroU32::new(PREVIEW_EDGE).unwrap();
        let frame = if preview && !scaled {
            let (width, height) = crate::still::fitted_size(detail_size, (edge, edge));
            let contract = OutputContract::for_request(&description, 0, target, FRAME_BYTES)?;
            FrameBuf::preview(contract, width, height, budget.frame)
        } else {
            let contract = OutputContract::for_request(
                &description,
                0,
                target,
                budget.frame.min(FRAME_BYTES),
            )?;
            FrameBuf::new(contract)
        };
        let mut sink = CancelSink { frame, cancelled };
        still.decode(&request, &mut sink)?;
        check_cancel(cancelled)?;
        let mut frame = sink.frame.finish()?;
        if (!preview || scaled)
            && let Some(maximum) = maximum
        {
            crate::still::fit_frame(&mut frame, maximum);
        }
        if frame.pixels.len() as u64 > budget.frame {
            return Err(ProviderError::LimitExceeded(Limit::OutputBytes).into());
        }
        let rotated = (5..=8).contains(&description.orientation);
        let mut pixel_aspect = 1.0;
        let (display_width, display_height) = if stills.still_policy.use_pixel_aspect {
            let sensor_aspect = still.pixel_aspect().map_or(1.0, |(width, height)| {
                f64::from(width.get()) / f64::from(height.get())
            });
            let ratio = sensor_aspect * f64::from(native.0) / f64::from(native.1);
            pixel_aspect = ratio * f64::from(frame.shape.height) / f64::from(frame.shape.width);
            (ratio * f64::from(detail_size.1), f64::from(detail_size.1))
        } else {
            (f64::from(detail_size.0), f64::from(detail_size.1))
        };
        let display_size = if rotated {
            pixel_aspect = 1.0 / pixel_aspect;
            (display_height, display_width)
        } else {
            (display_width, display_height)
        };
        Ok(DecodedPage {
            frame,
            pixel_aspect,
            orientation: description.orientation,
            detail_size,
            native_frame_bytes: native_bytes,
            display_size,
            scratch_bytes,
        })
    }
}

fn check_cancel(cancelled: &AtomicBool) -> Result<(), ProviderError> {
    if cancelled.load(Ordering::Acquire) {
        Err(ProviderError::Cancelled)
    } else {
        Ok(())
    }
}

struct CancelSource {
    source: Box<dyn ByteSource>,
    cancelled: Arc<AtomicBool>,
}

impl ByteSource for CancelSource {
    fn len(&self) -> Option<u64> {
        self.source.len()
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<usize, ReadError> {
        if self.cancelled.load(Ordering::Acquire) {
            return Err(ReadError::Cancelled);
        }
        self.source.read_at(offset, buf)
    }

    #[cfg(unix)]
    fn descriptor(&self) -> Option<std::os::fd::BorrowedFd<'_>> {
        self.source.descriptor()
    }
}

struct CancelSink<'a> {
    frame: FrameBuf,
    cancelled: &'a AtomicBool,
}

impl FrameSink for CancelSink<'_> {
    fn reserve(&mut self, shape: FrameShape) -> Result<(), ProviderError> {
        check_cancel(self.cancelled)?;
        self.frame.reserve(shape)
    }

    fn write_rows(&mut self, first_row: u32, pixels: &[u8]) -> Result<(), ProviderError> {
        check_cancel(self.cancelled)?;
        self.frame.write_rows(first_row, pixels)
    }

    fn commit(&mut self) -> Result<(), ProviderError> {
        check_cancel(self.cancelled)?;
        self.frame.commit()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::registry::Registration;

    struct UnmeasuredMember(Vec<u8>);

    impl Session for UnmeasuredMember {
        fn describe(&mut self) -> Result<lt_format_api::Description, ProviderError> {
            Err(ProviderError::Unsupported)
        }

        fn decode(
            &mut self,
            _: &DecodeRequest,
            _: &mut dyn FrameSink,
        ) -> Result<(), ProviderError> {
            Err(ProviderError::Unsupported)
        }

        fn read_member(&mut self, token: u64, max_bytes: u32) -> Result<Vec<u8>, ProviderError> {
            assert_eq!(token, 17);
            assert_eq!(max_bytes, MEMBER_BYTES);
            Ok(self.0.clone())
        }
    }

    #[test]
    fn codec_input_uses_actual_bytes_for_an_unmeasured_archive_member() {
        let mut jpeg = Vec::new();
        image::codecs::jpeg::JpegEncoder::new(&mut jpeg)
            .encode(&[88], 1, 1, image::ExtendedColorType::L8)
            .unwrap();
        let backing = tempfile::NamedTempFile::new().unwrap();
        let root = RootLocator {
            path: backing.path().to_owned(),
            stamp: lt_source::FileSource::path_stamp(backing.path()).unwrap(),
        };
        let source = Arc::new(FileSource::open(backing.path()).unwrap());
        let page = PageDecode {
            root,
            input: Input::Archive {
                source,
                session: Arc::new(Mutex::new(Box::new(UnmeasuredMember(jpeg)))),
                token: 17,
            },
            member: Some(DecodeMember::Provider {
                provider: "test@1".into(),
                occurrence: PageSelector::Member {
                    raw_name: Arc::from(b"page.jpg".as_slice()),
                    duplicate: 0,
                },
            }),
            size: u64::from(MEMBER_BYTES),
            name: "page.jpg".into(),
        };
        let mut registry = Registry::default();
        registry
            .register(Registration {
                provider: Box::new(lt_image::ImageProvider::reader()),
                executor: Executor::Builtin,
                priority: 0,
            })
            .unwrap();
        let budget = DecodeBudget {
            codec_input: Some(CodecInputBudget {
                reserved: 65536,
                required: |id, head, encoded, member| {
                    assert!(member);
                    assert_eq!(id, lt_image::ImageProvider::ID);
                    assert_eq!(head.len() as u64, encoded);
                    assert!(head.starts_with(&[0xff, 0xd8, 0xff]));
                    8 * encoded
                },
            }),
            ..DecodeBudget::default()
        };
        let page = page.decode(
            &mut registry,
            DecodeQuality::Preview,
            budget,
            Arc::new(AtomicBool::new(false)),
        );
        assert_eq!(page.unwrap().display_size, (1.0, 1.0));
    }
}
