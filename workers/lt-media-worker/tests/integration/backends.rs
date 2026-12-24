//! The media conformance suite against each compiled-in backend.
use super::common;

use crate::backend_suite;
use common::Under;
use lt_format_api::stream::{BackendKind, ClockMaster};

#[cfg(feature = "ffmpeg")]
mod ffmpeg {
    use super::*;

    const UNDER: Under = Under {
        kind: BackendKind::Ffmpeg,
        master: ClockMaster::Host,
    };
    backend_suite!(UNDER);
}

#[cfg(feature = "gstreamer")]
mod gstreamer {
    use super::*;

    const UNDER: Under = Under {
        kind: BackendKind::Gstreamer,
        master: ClockMaster::Host,
    };
    backend_suite!(UNDER);
}

#[cfg(feature = "mpv")]
mod mpv {
    use super::*;

    // libmpv plays its own audio, so the host follows its clock.
    const UNDER: Under = Under {
        kind: BackendKind::Mpv,
        master: ClockMaster::Worker,
    };
    backend_suite!(UNDER);
}
