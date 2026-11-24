//! Private thumbnails for the filmstrip and the page slider's preview.
//!
//! A job first looks in the profile's disposable cache (`lt-catalog`), and
//! otherwise decodes the page's preview, scales it (`lt-raster`) and stores
//! the JPEG. The cache never lives in an OS thumbnail store, so nothing the
//! reader opens is indexed by the system. The scheduler (`lt-sched`) runs the
//! job in the background group, below every page the reader shows.

use std::{
    path::Path,
    sync::{Arc, atomic::AtomicBool},
};

use lt_catalog::thumbnails::{OsThumbnailLocations, ThumbnailCache, ThumbnailId};
use lt_core::page_order::PageHandle;
use lt_format_api::PixelFormat;
use lt_format_host::{
    book::{
        BookError, CodecInputBudget, DecodeBudget, DecodeQuality, LOCAL_STILL_BYTES, MEMBER_BYTES,
        PageReader,
    },
    still::StillPolicy,
};
use lt_raster::thumbnail::{Thumbnail, ThumbnailPolicy, render_rgba};
use lt_sched::{
    still::{Device, Limits},
    thumbnail::{DecodeCost, ScaleCost, Source, ThumbnailBudget, work},
};
use lt_ui::reader::{
    DecodeCredit, DecodeFailure, DecodeKey, Quality, ThumbnailJob, ThumbnailKey, ThumbnailSource,
    ThumbnailWork,
};

use crate::{MIB, STAGING_BYTES, codec_input_credit, input_credit, stills};

/// Decoded preview bytes a thumbnail's decode may hold, as a visible preview's.
const PREVIEW_OUTPUT: u64 = 8 * MIB;
/// The preview frame the provider may produce.
const PREVIEW_FRAME: u64 = 4 * MIB;
/// Provider workspace for a first attempt, as a visible preview's.
const PREVIEW_SCRATCH: u64 = 24 * MIB;

/// Opens the profile's thumbnail cache, with the disk cap of the memory
/// profile the decoder runs under. The reader works without it: a failure is
/// reported and every thumbnail is then made afresh.
pub(super) fn open_cache(directory: &Path, decode: Limits) -> Option<Arc<ThumbnailCache>> {
    let budget = if decode == Limits::low_memory() {
        ThumbnailBudget::low_memory()
    } else {
        ThumbnailBudget::default()
    };
    match ThumbnailCache::open(directory, budget.disk, &OsThumbnailLocations::from_env()) {
        Ok(cache) => Some(Arc::new(cache)),
        Err(error) => {
            eprintln!("Thumbnails will not be kept between sessions — {error}");
            None
        }
    }
}

/// Thumbnails for the pages of one listing generation.
pub(super) struct BookThumbnails {
    pub reader: PageReader,
    pub policy: StillPolicy,
    pub provider: Arc<str>,
    pub cache: Option<Arc<ThumbnailCache>>,
}

impl ThumbnailSource for BookThumbnails {
    fn job(
        &self,
        page: PageHandle,
        policy: ThumbnailPolicy,
        credit: Option<DecodeCredit>,
    ) -> Result<ThumbnailJob, String> {
        let decode = Arc::new(
            self.reader
                .page_decode(page)
                .map_err(|error| error.to_string())?,
        );
        let encoded = decode.encoded_bytes();
        let member = decode.member().is_some();
        let limit = if member {
            u64::from(MEMBER_BYTES)
        } else {
            LOCAL_STILL_BYTES
        };
        if encoded > limit {
            return Err("Image exceeds the encoded size limit".into());
        }
        let initial = input_credit(encoded, member);
        let input = credit.map_or(initial, |credit| credit.input.max(initial));
        let scratch = credit
            .and_then(|credit| credit.scratch)
            .unwrap_or(PREVIEW_SCRATCH)
            .max(STAGING_BYTES);
        let root = decode.root();
        let volume = root.stamp.id.map_or(0, |id| id.volume);
        let device = if decode.serial() {
            Device::Serial(volume)
        } else {
            Device::Local(volume)
        };
        let key = ThumbnailKey {
            page: DecodeKey {
                source: root.clone(),
                member: decode.member().cloned(),
                provider: Arc::clone(&self.provider),
                name: Arc::from(decode.name()),
                quality: Quality::Preview,
            },
            generation: policy.generation(),
        };
        let budget = DecodeBudget {
            input: encoded,
            codec_input: Some(CodecInputBudget {
                reserved: input,
                required: codec_input_credit,
            }),
            scratch: scratch - STAGING_BYTES,
            frame: PREVIEW_FRAME,
        };
        // A stored thumbnail is found only by reading the cache, which is the
        // job's first step, so the job reserves what a decode needs.
        let source = Source::<()>::Decode(DecodeCost {
            input,
            scratch,
            output: PREVIEW_OUTPUT,
        });
        let scale = ScaleCost {
            scratch: policy.max_scratch_bytes(),
            output: policy.max_output_bytes(),
        };
        let stored = self.cache.clone().map(|cache| (cache, self.reader.clone()));
        let still = self.policy.clone();
        let data: ThumbnailWork = Arc::new(move |cancelled: Arc<AtomicBool>| {
            let stored = stored.as_ref().and_then(|(cache, reader)| {
                let locator = reader.locator(page)?;
                Some((cache, ThumbnailId::of(&locator, policy.generation())))
            });
            if let Some((cache, id)) = &stored
                && let Some(image) = recall(cache, id)
            {
                return Ok(image);
            }
            let thumbnail = make(&decode, &still, budget, input, policy, cancelled)?;
            if let Some((cache, id)) = &stored
                && let Err(error) = cache.put(id, &thumbnail.jpeg)
            {
                eprintln!("Could not keep a thumbnail — {error}");
            }
            Ok(thumbnail.image)
        });
        Ok(ThumbnailJob {
            key,
            work: work(data, &source, (device, device), scale),
        })
    }
}

/// A stored thumbnail's pixels. A thumbnail the cache cannot give back is
/// made again, and the reason is reported.
fn recall(cache: &ThumbnailCache, id: &ThumbnailId) -> Option<lt_raster::image::Bgra8Image> {
    let jpeg = match cache.get(id) {
        Ok(jpeg) => jpeg?,
        Err(error) => {
            eprintln!("Could not read a kept thumbnail — {error}");
            return None;
        }
    };
    match Thumbnail::from_jpeg(jpeg) {
        Ok(thumbnail) => Some(thumbnail.image),
        Err(error) => {
            eprintln!("A kept thumbnail is unusable — {error}");
            None
        }
    }
}

/// Decodes the page's preview and scales it into a thumbnail.
fn make(
    decode: &lt_format_host::book::PageDecode,
    still: &StillPolicy,
    budget: DecodeBudget,
    input: u64,
    policy: ThumbnailPolicy,
    cancelled: Arc<AtomicBool>,
) -> Result<Thumbnail, DecodeFailure> {
    let page = decode
        .decode(
            &mut stills(still.clone()),
            DecodeQuality::Preview,
            budget,
            cancelled,
        )
        .map_err(|error| match error {
            BookError::InputRequired(required) => DecodeFailure::Credit {
                bytes: DecodeCredit {
                    input: required,
                    scratch: None,
                },
                error: error.to_string(),
            },
            BookError::ScratchRequired(required) => DecodeFailure::Credit {
                bytes: DecodeCredit {
                    input,
                    scratch: Some(required.saturating_add(STAGING_BYTES)),
                },
                error: error.to_string(),
            },
            _ => DecodeFailure::Page(error.to_string()),
        })?;
    let frame = page.frame;
    if frame.shape.format != PixelFormat::Rgba8 {
        return Err(DecodeFailure::Page("Unsupported pixel format".into()));
    }
    render_rgba(
        frame.shape.width,
        frame.shape.height,
        frame.pixels,
        page.orientation,
        policy,
    )
    .map_err(|error| DecodeFailure::Page(error.to_string()))
}

#[cfg(test)]
mod tests;
