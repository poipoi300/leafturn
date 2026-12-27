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
        wit::PixelFormat::Cmyk8 => api::PixelFormat::Cmyk8,
    }
}

fn color_model(value: wit::ColorModel) -> api::ColorModel {
    match value {
        wit::ColorModel::Rgb => api::ColorModel::Rgb,
        wit::ColorModel::Gray => api::ColorModel::Gray,
        wit::ColorModel::Cmyk => api::ColorModel::Cmyk,
    }
}

fn cicp(value: wit::Cicp) -> api::Cicp {
    let wit::Cicp {
        primaries,
        transfer,
        matrix,
        full_range,
    } = value;
    api::Cicp {
        primaries,
        transfer,
        matrix,
        full_range,
    }
}

fn color_info(value: wit::ColorInfo) -> api::ColorInfo {
    let wit::ColorInfo {
        model,
        bit_depth,
        cicp: tag,
        icc_oversized,
        icc_cap_bytes,
    } = value;
    api::ColorInfo {
        model: color_model(model),
        bit_depth,
        cicp: tag.map(cicp),
        icc_oversized,
        icc_cap_bytes,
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
    let wit::FrameTiming {
        delay_ms,
        disposal,
        blend,
    } = value;
    api::FrameTiming {
        delay_ms,
        disposal: match disposal {
            wit::Disposal::None => api::Disposal::None,
            wit::Disposal::Background => api::Disposal::Background,
            wit::Disposal::Previous => api::Disposal::Previous,
        },
        blend: match blend {
            wit::Blend::Source => api::Blend::Source,
            wit::Blend::Over => api::Blend::Over,
        },
    }
}

fn plays(value: wit::PlayCount) -> api::PlayCount {
    match value {
        wit::PlayCount::Forever => api::PlayCount::Forever,
        wit::PlayCount::Times(times) => api::PlayCount::Times(times),
    }
}

pub fn description(value: wit::Description) -> api::Description {
    let wit::Description {
        width,
        height,
        format: layout,
        alpha: mode,
        frames,
        plays: count,
        page_count,
        orientation,
        icc_profile,
        color,
        modes,
        vector,
        peak_working_set,
    } = value;
    api::Description {
        width,
        height,
        format: format(layout),
        alpha: alpha(mode),
        frames: frames.into_iter().map(timing).collect(),
        plays: plays(count),
        page_count,
        orientation,
        icc_profile,
        color: color_info(color),
        modes: api::DecodeModes {
            full: modes.contains(wit::DecodeModes::FULL),
            scaled: modes.contains(wit::DecodeModes::SCALED),
            region: modes.contains(wit::DecodeModes::REGION),
        },
        vector,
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

pub fn read_error_from(value: wit::ReadError) -> api::ReadError {
    match value {
        wit::ReadError::TooLarge => api::ReadError::TooLarge,
        wit::ReadError::BudgetExhausted => api::ReadError::BudgetExhausted,
        wit::ReadError::Io(message) => api::ReadError::Io(message),
        wit::ReadError::Cancelled => api::ReadError::Cancelled,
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_error_crosses_both_ways() {
        let limits = [
            api::Limit::Deadline,
            api::Limit::Memory,
            api::Limit::OutputBytes,
            api::Limit::ReadBytes,
            api::Limit::Entries,
        ];
        let mut errors = vec![
            api::ProviderError::Unsupported,
            api::ProviderError::Truncated,
            api::ProviderError::PasswordRequired,
            api::ProviderError::Corrupt("c".into()),
            api::ProviderError::DependencyMissing("d".into()),
            api::ProviderError::SessionExpired,
            api::ProviderError::Cancelled,
            api::ProviderError::WorkerGone,
            api::ProviderError::OutputRejected("o".into()),
        ];
        errors.extend(limits.map(api::ProviderError::LimitExceeded));
        for error in errors {
            assert_eq!(error_from(error_into(error.clone())), error);
        }
        assert!(matches!(
            read_error(api::ReadError::TooLarge),
            wit::ReadError::TooLarge
        ));
        assert!(matches!(
            read_error(api::ReadError::BudgetExhausted),
            wit::ReadError::BudgetExhausted
        ));
        assert!(
            matches!(read_error(api::ReadError::Io("x".into())), wit::ReadError::Io(message) if message == "x")
        );
        assert!(matches!(
            read_error(api::ReadError::Cancelled),
            wit::ReadError::Cancelled
        ));
        for error in [
            api::ReadError::TooLarge,
            api::ReadError::BudgetExhausted,
            api::ReadError::Io("x".into()),
            api::ReadError::Cancelled,
        ] {
            assert_eq!(read_error_from(read_error(error.clone())), error);
        }
    }

    #[test]
    fn every_enum_case_maps_by_position() {
        use wit::{AccessClass as A, AlphaMode as Al, MediaClass as M, PixelFormat as P};
        let media = [
            M::Still,
            M::AnimatedRaster,
            M::Archive,
            M::Document,
            M::Video,
            M::Audio,
            M::Model3d,
        ];
        assert_eq!(
            media.map(|value| media_index(self::media(value))),
            [0, 1, 2, 3, 4, 5, 6]
        );
        assert_eq!(
            [A::Random, A::Forward, A::SolidGroup].map(|value| access(value) as u8),
            [0, 1, 2]
        );
        assert_eq!(
            [P::Rgba8, P::Bgra8, P::Gray8, P::Rgba16, P::Cmyk8].map(|value| format(value) as u8),
            [0, 1, 2, 3, 4]
        );
        assert_eq!(
            [
                wit::ColorModel::Rgb,
                wit::ColorModel::Gray,
                wit::ColorModel::Cmyk
            ]
            .map(|value| color_model(value) as u8),
            [0, 1, 2]
        );
        assert_eq!(
            [Al::Opaque, Al::Straight, Al::Premultiplied].map(|value| alpha(value) as u8),
            [0, 1, 2]
        );
        let levels = [
            log::Level::Error,
            log::Level::Warn,
            log::Level::Info,
            log::Level::Debug,
        ];
        assert_eq!(levels.map(|value| level(value) as u8), [0, 1, 2, 3]);
    }

    fn media_index(value: api::MediaClass) -> u8 {
        value as u8
    }

    #[test]
    fn records_keep_every_field() {
        let description = description(wit::Description {
            width: 1,
            height: 2,
            format: wit::PixelFormat::Rgba16,
            alpha: wit::AlphaMode::Premultiplied,
            frames: vec![
                wit::FrameTiming {
                    delay_ms: 5,
                    disposal: wit::Disposal::None,
                    blend: wit::Blend::Over,
                },
                wit::FrameTiming {
                    delay_ms: 6,
                    disposal: wit::Disposal::Background,
                    blend: wit::Blend::Source,
                },
                wit::FrameTiming {
                    delay_ms: 7,
                    disposal: wit::Disposal::Previous,
                    blend: wit::Blend::Over,
                },
            ],
            plays: wit::PlayCount::Times(2),
            page_count: 3,
            orientation: 4,
            icc_profile: Some(vec![9]),
            color: wit::ColorInfo {
                model: wit::ColorModel::Rgb,
                bit_depth: 10,
                cicp: Some(wit::Cicp {
                    primaries: 12,
                    transfer: 13,
                    matrix: 0,
                    full_range: true,
                }),
                icc_oversized: true,
                icc_cap_bytes: Some(1 << 20),
            },
            modes: wit::DecodeModes::SCALED,
            vector: true,
            peak_working_set: 8,
        });
        assert_eq!(
            description.frames[2],
            api::FrameTiming {
                delay_ms: 7,
                disposal: api::Disposal::Previous,
                blend: api::Blend::Over,
            }
        );
        assert_eq!(description.frames[1].disposal, api::Disposal::Background);
        assert_eq!(description.frames[1].blend, api::Blend::Source);
        assert_eq!(description.plays, api::PlayCount::Times(2));
        assert_eq!(plays(wit::PlayCount::Forever), api::PlayCount::Forever);
        assert_eq!(
            description.modes,
            api::DecodeModes {
                full: false,
                scaled: true,
                region: false,
            }
        );
        assert!(description.vector);
        assert_eq!(
            (
                description.page_count,
                description.orientation,
                description.peak_working_set
            ),
            (3, 4, 8)
        );
        assert_eq!(description.icc_profile, Some(vec![9]));
        assert_eq!(
            description.color,
            api::ColorInfo {
                model: api::ColorModel::Rgb,
                bit_depth: 10,
                cicp: Some(api::Cicp::DISPLAY_P3),
                icc_oversized: true,
                icc_cap_bytes: Some(1 << 20),
            }
        );
        let info = info(wit::ProviderInfo {
            id: "i".into(),
            version: "v".into(),
            media: vec![wit::MediaClass::Video],
            extensions: vec!["e".into()],
        });
        assert_eq!(info.media, [api::MediaClass::Video]);
        let probe = probe(wit::ProbeResult {
            score: 3,
            media: wit::MediaClass::Audio,
            access: wit::AccessClass::Forward,
        });
        assert_eq!(
            probe,
            api::ProbeResult {
                score: 3,
                media: api::MediaClass::Audio,
                access: api::AccessClass::Forward
            }
        );
        let shape = shape(wit::FrameShape {
            width: 1,
            height: 1,
            format: wit::PixelFormat::Gray8,
            alpha: wit::AlphaMode::Opaque,
        });
        assert_eq!(shape.format, api::PixelFormat::Gray8);
        let region = api::Region {
            x: 1,
            y: 2,
            width: 3,
            height: 4,
        };
        let target = |target| request(&api::DecodeRequest { index: 1, target }).target;
        assert!(matches!(
            target(api::DecodeTarget::Full),
            wit::DecodeTarget::Full
        ));
        assert!(matches!(
            target(api::DecodeTarget::Scaled(4)),
            wit::DecodeTarget::Scaled(4)
        ));
        assert!(matches!(
            target(api::DecodeTarget::Region(region)),
            wit::DecodeTarget::Region(wit::Region {
                x: 1,
                y: 2,
                width: 3,
                height: 4
            })
        ));
        let entry = |kind| wit::Entry {
            token: 1,
            raw_name: b"n".to_vec(),
            encoding_hint: None,
            kind,
            size: Some(2),
            packed_size: Some(1),
            access: wit::AccessClass::SolidGroup,
        };
        let page = page(wit::ListPage {
            entries: vec![
                entry(wit::EntryKind::File),
                entry(wit::EntryKind::Directory),
            ],
            next: None,
        });
        assert_eq!(page.entries[1].kind, api::EntryKind::Directory);
        assert_eq!(
            (page.entries[0].kind, page.entries[0].packed_size),
            (api::EntryKind::File, Some(1))
        );
    }
}
