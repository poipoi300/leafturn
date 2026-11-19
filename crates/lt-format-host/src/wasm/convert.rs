//! Conversions between the `bindgen!` types and `lt-format-api`.
//!
//! Every conversion destructures or matches exhaustively, so a field or
//! case added on either side stops the build here.

use lt_format_api as api;

use super::bindings::lt::format::{log, types as wit};

pub fn media(value: wit::MediaClass) -> api::MediaClass {
    match value {
        wit::MediaClass::Still => api::MediaClass::Still,
        wit::MediaClass::AnimatedRaster => api::MediaClass::AnimatedRaster,
        wit::MediaClass::Archive => api::MediaClass::Archive,
        wit::MediaClass::Document => api::MediaClass::Document,
        wit::MediaClass::Video => api::MediaClass::Video,
        wit::MediaClass::Audio => api::MediaClass::Audio,
        wit::MediaClass::Model3d => api::MediaClass::Model3d,
    }
}

pub fn access(value: wit::AccessClass) -> api::AccessClass {
    match value {
        wit::AccessClass::Random => api::AccessClass::Random,
        wit::AccessClass::Forward => api::AccessClass::Forward,
        wit::AccessClass::SolidGroup => api::AccessClass::SolidGroup,
    }
}

pub fn probe(value: wit::ProbeResult) -> api::ProbeResult {
    let wit::ProbeResult {
        score,
        media: class,
        access: pattern,
    } = value;
    api::ProbeResult {
        score,
        media: media(class),
        access: access(pattern),
    }
}

pub fn info(value: wit::ProviderInfo) -> api::ProviderInfo {
    let wit::ProviderInfo {
        id,
        version,
        media: classes,
        extensions,
    } = value;
    api::ProviderInfo {
        id,
        version,
        media: classes.into_iter().map(media).collect(),
        extensions,
    }
}

pub fn format(value: wit::PixelFormat) -> api::PixelFormat {
    match value {
        wit::PixelFormat::Rgba8 => api::PixelFormat::Rgba8,
        wit::PixelFormat::Bgra8 => api::PixelFormat::Bgra8,
        wit::PixelFormat::Gray8 => api::PixelFormat::Gray8,
        wit::PixelFormat::Rgba16 => api::PixelFormat::Rgba16,
    }
}

pub fn alpha(value: wit::AlphaMode) -> api::AlphaMode {
    match value {
        wit::AlphaMode::Opaque => api::AlphaMode::Opaque,
        wit::AlphaMode::Straight => api::AlphaMode::Straight,
        wit::AlphaMode::Premultiplied => api::AlphaMode::Premultiplied,
    }
}

pub fn shape(value: wit::FrameShape) -> api::FrameShape {
    let wit::FrameShape {
        width,
        height,
        format: layout,
        alpha: mode,
    } = value;
    api::FrameShape {
        width,
        height,
        format: format(layout),
        alpha: alpha(mode),
    }
}

fn timing(value: wit::FrameTiming) -> api::FrameTiming {
    let wit::FrameTiming { delay_ms, disposal } = value;
    api::FrameTiming {
        delay_ms,
        disposal: match disposal {
            wit::Disposal::None => api::Disposal::None,
            wit::Disposal::Background => api::Disposal::Background,
            wit::Disposal::Previous => api::Disposal::Previous,
        },
    }
}

pub fn description(value: wit::Description) -> api::Description {
    let wit::Description {
        width,
        height,
        format: layout,
        alpha: mode,
        frames,
        page_count,
        orientation,
        icc_profile,
        modes,
        peak_working_set,
    } = value;
    api::Description {
        width,
        height,
        format: format(layout),
        alpha: alpha(mode),
        frames: frames.into_iter().map(timing).collect(),
        page_count,
        orientation,
        icc_profile,
        modes: api::DecodeModes {
            full: modes.contains(wit::DecodeModes::FULL),
            scaled: modes.contains(wit::DecodeModes::SCALED),
            region: modes.contains(wit::DecodeModes::REGION),
        },
        peak_working_set,
    }
}

pub fn request(value: &api::DecodeRequest) -> wit::DecodeRequest {
    let api::DecodeRequest { index, target } = *value;
    wit::DecodeRequest {
        index,
        target: match target {
            api::DecodeTarget::Full => wit::DecodeTarget::Full,
            api::DecodeTarget::Scaled(edge) => wit::DecodeTarget::Scaled(edge),
            api::DecodeTarget::Region(api::Region {
                x,
                y,
                width,
                height,
            }) => wit::DecodeTarget::Region(wit::Region {
                x,
                y,
                width,
                height,
            }),
        },
    }
}

fn entry(value: wit::Entry) -> api::Entry {
    let wit::Entry {
        token,
        raw_name,
        encoding_hint,
        kind,
        size,
        packed_size,
        access: pattern,
    } = value;
    api::Entry {
        token,
        raw_name,
        encoding_hint,
        kind: match kind {
            wit::EntryKind::File => api::EntryKind::File,
            wit::EntryKind::Directory => api::EntryKind::Directory,
        },
        size,
        packed_size,
        access: access(pattern),
    }
}

pub fn page(value: wit::ListPage) -> api::ListPage {
    let wit::ListPage { entries, next } = value;
    api::ListPage {
        entries: entries.into_iter().map(entry).collect(),
        next,
    }
}

fn limit_from(value: wit::Limit) -> api::Limit {
    match value {
        wit::Limit::Deadline => api::Limit::Deadline,
        wit::Limit::Memory => api::Limit::Memory,
        wit::Limit::OutputBytes => api::Limit::OutputBytes,
        wit::Limit::ReadBytes => api::Limit::ReadBytes,
        wit::Limit::Entries => api::Limit::Entries,
    }
}

fn limit_into(value: api::Limit) -> wit::Limit {
    match value {
        api::Limit::Deadline => wit::Limit::Deadline,
        api::Limit::Memory => wit::Limit::Memory,
        api::Limit::OutputBytes => wit::Limit::OutputBytes,
        api::Limit::ReadBytes => wit::Limit::ReadBytes,
        api::Limit::Entries => wit::Limit::Entries,
    }
}

pub fn error_from(value: wit::ProviderError) -> api::ProviderError {
    match value {
        wit::ProviderError::Unsupported => api::ProviderError::Unsupported,
        wit::ProviderError::Truncated => api::ProviderError::Truncated,
        wit::ProviderError::PasswordRequired => api::ProviderError::PasswordRequired,
        wit::ProviderError::Corrupt(message) => api::ProviderError::Corrupt(message),
        wit::ProviderError::LimitExceeded(limit) => {
            api::ProviderError::LimitExceeded(limit_from(limit))
        }
        wit::ProviderError::DependencyMissing(message) => {
            api::ProviderError::DependencyMissing(message)
        }
        wit::ProviderError::SessionExpired => api::ProviderError::SessionExpired,
        wit::ProviderError::Cancelled => api::ProviderError::Cancelled,
        wit::ProviderError::WorkerGone => api::ProviderError::WorkerGone,
        wit::ProviderError::OutputRejected(message) => api::ProviderError::OutputRejected(message),
    }
}

pub fn error_into(value: api::ProviderError) -> wit::ProviderError {
    match value {
        api::ProviderError::Unsupported => wit::ProviderError::Unsupported,
        api::ProviderError::Truncated => wit::ProviderError::Truncated,
        api::ProviderError::PasswordRequired => wit::ProviderError::PasswordRequired,
        api::ProviderError::Corrupt(message) => wit::ProviderError::Corrupt(message),
        api::ProviderError::LimitExceeded(limit) => {
            wit::ProviderError::LimitExceeded(limit_into(limit))
        }
        api::ProviderError::DependencyMissing(message) => {
            wit::ProviderError::DependencyMissing(message)
        }
        api::ProviderError::SessionExpired => wit::ProviderError::SessionExpired,
        api::ProviderError::Cancelled => wit::ProviderError::Cancelled,
        api::ProviderError::WorkerGone => wit::ProviderError::WorkerGone,
        api::ProviderError::OutputRejected(message) => wit::ProviderError::OutputRejected(message),
    }
}

pub fn read_error(value: api::ReadError) -> wit::ReadError {
    match value {
        api::ReadError::TooLarge => wit::ReadError::TooLarge,
        api::ReadError::BudgetExhausted => wit::ReadError::BudgetExhausted,
        api::ReadError::Io(message) => wit::ReadError::Io(message),
        api::ReadError::Cancelled => wit::ReadError::Cancelled,
    }
}

pub fn level(value: log::Level) -> api::Level {
    match value {
        log::Level::Error => api::Level::Error,
        log::Level::Warn => api::Level::Warn,
        log::Level::Info => api::Level::Info,
        log::Level::Debug => api::Level::Debug,
    }
}
