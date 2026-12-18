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
use lt_format_host::{
    book::{
        BookError, CodecInputBudget, DecodeBudget, DecodeQuality, LOCAL_STILL_BYTES, MEMBER_BYTES,
        PageReader,
    },
    still::StillPolicy,
};
use lt_raster::{
    color::{CONVERSION_CHUNK_BYTES, ColorMetadata, ColorPipeline},
    thumbnail::{Thumbnail, ThumbnailPolicy, render_color_managed},
};
use lt_sched::{
    still::{Device, Limits},
    thumbnail::{DecodeCost, ScaleCost, Source, ThumbnailBudget, work},
};
use lt_ui::reader::{
    DecodeCredit, DecodeFailure, DecodeKey, Quality, ThumbnailJob, ThumbnailKey, ThumbnailSource,
    ThumbnailWork,
};

use crate::{
    MIB, PREVIEW_OUTPUT, STAGING_BYTES, StillProviders, codec_input_credit, input_credit,
    stills_with,
};

/// Provider workspace for a first attempt, as a visible preview's.
const PREVIEW_SCRATCH: u64 = 24 * MIB;
/// Separate cache entries when the SVG provider is unavailable to the reader.
const SVG_DISABLED: u32 = 1 << 31;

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
    pub providers: StillProviders,
    pub provider: Arc<str>,
    pub cache: Option<Arc<ThumbnailCache>>,
}

impl ThumbnailSource for BookThumbnails {
    fn job(
        &self,
        page: PageHandle,
        policy: ThumbnailPolicy,
        credit: Option<DecodeCredit>,
        limits: Limits,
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
        let scale = ScaleCost {
            scratch: policy.max_scratch_bytes(),
            output: policy.max_output_bytes(),
        };
        // The scheduler charges the decoded preview, the scaler and the colour
        // conversion's chunk to scratch beside the decoder's workspace, and a
        // credit names that total.
        let beyond = PREVIEW_OUTPUT + scale.scratch + CONVERSION_CHUNK_BYTES;
        let learned = DecodeCredit {
            input,
            scratch: credit.and_then(|credit| credit.scratch),
        };
        let scratch = match learned.scratch {
            Some(total) => total.saturating_sub(beyond),
            // A first attempt fits background work's share, as a prefetch
            // does, and asks for more only when the page needs it.
            None => limits
                .prefetch
                .saturating_sub(input + beyond + scale.output)
                .min(PREVIEW_SCRATCH)
                .min(limits.scratch.saturating_sub(beyond)),
        }
        .max(STAGING_BYTES);
        let reserved = Reserved {
            learned,
            total: scratch + beyond,
            workspace: scratch - STAGING_BYTES,
        };
        let root = decode.root();
        let volume = root.stamp.id.map_or(0, |id| id.volume);
        let device = if decode.serial() {
            Device::Serial(volume)
        } else {
            Device::Local(volume)
        };
        let generation = policy.generation() | if self.providers.svg { 0 } else { SVG_DISABLED };
        let key = ThumbnailKey {
            page: DecodeKey {
                source: root.clone(),
                member: decode.member().cloned(),
                provider: Arc::clone(&self.provider),
                name: Arc::from(decode.name()),
                quality: Quality::Preview,
            },
            generation,
        };
        let budget = DecodeBudget {
            input: encoded,
            codec_input: Some(CodecInputBudget {
                reserved: input,
                required: codec_input_credit,
            }),
            scratch: reserved.workspace,
            frame: lt_format_host::book::PREVIEW_FRAME_BYTES,
            narrow: false,
        };
        // A stored thumbnail is found only by reading the cache, which is the
        // job's first step, so the job reserves what a decode needs.
        let source = Source::<()>::Decode(DecodeCost {
            input,
            scratch: scratch + CONVERSION_CHUNK_BYTES,
            output: PREVIEW_OUTPUT,
        });
        let stored = self
            .cache
            .clone()
            .map(|cache| (cache, self.reader.clone(), Arc::clone(&self.provider)));
        let still = self.policy.clone();
        let providers = self.providers.clone();
        let guard = decode.read_guard();
        let data: ThumbnailWork = Arc::new(move |cancelled: Arc<AtomicBool>| {
            let stored = stored.as_ref().and_then(|(cache, reader, provider)| {
                let locator = reader.locator(page)?;
                Some((cache, ThumbnailId::of(&locator, generation, provider)))
            });
            if let Some((cache, id)) = &stored
                && let Some(image) = recall(cache, id)
            {
                return Ok(image);
            }
            let thumbnail = make(
                &decode, &still, &providers, budget, reserved, policy, cancelled,
            )?;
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
            guard,
        })
    }
}

/// A stored thumbnail's pixels. A thumbnail the cache cannot give back is
/// made again, and the reason is reported.
pub(crate) fn recall(
    cache: &ThumbnailCache,
    id: &ThumbnailId,
) -> Option<lt_raster::image::Bgra8Image> {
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

/// What one attempt holds, in the scheduler's terms.
#[derive(Clone, Copy, Debug)]
struct Reserved {
    /// The input, and the scratch total a page has asked for before. A first
    /// attempt's scratch is a guess, so it is not learned.
    learned: DecodeCredit,
    /// The scratch total held: the decoder's workspace with the rest.
    total: u64,
    /// The decoder's share of `total`.
    workspace: u64,
}

impl Reserved {
    /// The credit a shortfall asks for. Only what the page has asked for is
    /// carried, so a larger input leaves an unlearned scratch to be fitted
    /// again.
    fn shortfall(self, error: BookError) -> DecodeFailure {
        let bytes = match error {
            BookError::InputRequired(required) => DecodeCredit {
                input: required,
                ..self.learned
            },
            BookError::ScratchRequired(required) => DecodeCredit {
                scratch: Some(self.total - self.workspace + required),
                ..self.learned
            },
            _ if error.is_mount_blocked() => return DecodeFailure::Blocked,
            _ => return DecodeFailure::Page(error.to_string()),
        };
        DecodeFailure::Credit {
            bytes,
            error: error.to_string(),
        }
    }
}

/// Decodes the page's preview and scales it into a thumbnail. A shortfall
/// asks for credit (`Reserved::shortfall`).
fn make(
    decode: &lt_format_host::book::PageDecode,
    still: &StillPolicy,
    providers: &StillProviders,
    budget: DecodeBudget,
    reserved: Reserved,
    policy: ThumbnailPolicy,
    cancelled: Arc<AtomicBool>,
) -> Result<Thumbnail, DecodeFailure> {
    let page = decode
        .decode(
            &mut stills_with(still.clone(), providers),
            DecodeQuality::Preview,
            budget,
            cancelled,
        )
        .map_err(|error| reserved.shortfall(error))?;
    let frame = page.frame;
    let pipeline = ColorPipeline::sdr_srgb(ColorMetadata {
        info: page.color,
        alpha: frame.shape.alpha,
        icc_profile: page.icc_profile.as_deref(),
    });
    render_color_managed(
        frame.shape.width,
        frame.shape.height,
        frame.shape.format,
        frame.pixels,
        page.orientation,
        &pipeline,
        policy,
    )
    .map_err(|error| DecodeFailure::Page(error.to_string()))
}

#[cfg(test)]
mod tests;
