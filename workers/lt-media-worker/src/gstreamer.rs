//! The GStreamer backend: a pipeline that ends in `appsink`s, with the host
//! deciding when to show what they produce.

use std::sync::Arc;

use lt_format_api::ProviderError;
use lt_format_api::stream::{MediaInfo, SeekMode, StreamCaps, TrackKind};
use lt_source::ByteSource;

use crate::backend::Backend;
use crate::output::Output;

/// The GStreamer backend.
#[derive(Default)]
pub struct Gstreamer {
    _private: (),
}

impl Backend for Gstreamer {
    fn library(&self) -> String {
        "gstreamer (not implemented yet)".into()
    }

    fn open(
        &mut self,
        _source: Arc<dyn ByteSource>,
        _name_hint: Option<&str>,
    ) -> Result<MediaInfo, ProviderError> {
        Err(ProviderError::Unsupported)
    }

    fn bind(&mut self, _caps: &StreamCaps, _output: Output) -> Result<(), ProviderError> {
        Err(ProviderError::Unsupported)
    }

    fn play(&mut self) {}

    fn pause(&mut self) {}

    fn seek(
        &mut self,
        _generation: u32,
        _pts_us: i64,
        _mode: SeekMode,
    ) -> Result<(), ProviderError> {
        Err(ProviderError::Unsupported)
    }

    fn set_rate(&mut self, _milli: u32) -> Result<(), ProviderError> {
        Err(ProviderError::Unsupported)
    }

    fn select_track(
        &mut self,
        _generation: u32,
        _kind: TrackKind,
        _id: Option<u32>,
        _pts_us: i64,
    ) -> Result<(), ProviderError> {
        Err(ProviderError::Unsupported)
    }
}
