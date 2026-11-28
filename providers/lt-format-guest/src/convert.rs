//! Conversions between the guest bindings and `lt-format-api`.
//!
//! Every conversion destructures or matches exhaustively, so a WIT change
//! that the Rust mirror lacks stops the guest build.

use lt_format_api as api;

use crate::bindings::lt::format::{log, types as wit};

fn media_into(value: api::MediaClass) -> wit::MediaClass {
    match value {
        api::MediaClass::Still => wit::MediaClass::Still,
        api::MediaClass::AnimatedRaster => wit::MediaClass::AnimatedRaster,
        api::MediaClass::Archive => wit::MediaClass::Archive,
        api::MediaClass::Document => wit::MediaClass::Document,
        api::MediaClass::Video => wit::MediaClass::Video,
        api::MediaClass::Audio => wit::MediaClass::Audio,
        api::MediaClass::Model3d => wit::MediaClass::Model3d,
    }
}

fn access_into(value: api::AccessClass) -> wit::AccessClass {
    match value {
        api::AccessClass::Random => wit::AccessClass::Random,
        api::AccessClass::Forward => wit::AccessClass::Forward,
        api::AccessClass::SolidGroup => wit::AccessClass::SolidGroup,
    }
}

pub fn probe_into(value: api::ProbeResult) -> wit::ProbeResult {
    let api::ProbeResult {
        score,
        media,
        access,
    } = value;
    wit::ProbeResult {
        score,
        media: media_into(media),
        access: access_into(access),
    }
}

pub fn info_into(value: api::ProviderInfo) -> wit::ProviderInfo {
    let api::ProviderInfo {
        id,
        version,
        media,
        extensions,
    } = value;
    wit::ProviderInfo {
        id,
        version,
        media: media.into_iter().map(media_into).collect(),
        extensions,
    }
}

fn format_into(value: api::PixelFormat) -> wit::PixelFormat {
    match value {
        api::PixelFormat::Rgba8 => wit::PixelFormat::Rgba8,
        api::PixelFormat::Bgra8 => wit::PixelFormat::Bgra8,
        api::PixelFormat::Gray8 => wit::PixelFormat::Gray8,
        api::PixelFormat::Rgba16 => wit::PixelFormat::Rgba16,
        api::PixelFormat::Cmyk8 => wit::PixelFormat::Cmyk8,
    }
}

fn color_model_into(value: api::ColorModel) -> wit::ColorModel {
    match value {
        api::ColorModel::Rgb => wit::ColorModel::Rgb,
        api::ColorModel::Gray => wit::ColorModel::Gray,
        api::ColorModel::Cmyk => wit::ColorModel::Cmyk,
    }
}

fn cicp_into(value: api::Cicp) -> wit::Cicp {
    let api::Cicp {
        primaries,
        transfer,
        matrix,
        full_range,
    } = value;
    wit::Cicp {
        primaries,
        transfer,
        matrix,
        full_range,
    }
}

fn color_info_into(value: api::ColorInfo) -> wit::ColorInfo {
    let api::ColorInfo {
        model,
        bit_depth,
        cicp,
        icc_oversized,
        icc_cap_bytes,
    } = value;
    wit::ColorInfo {
        model: color_model_into(model),
        bit_depth,
        cicp: cicp.map(cicp_into),
        icc_oversized,
        icc_cap_bytes,
    }
}

fn alpha_into(value: api::AlphaMode) -> wit::AlphaMode {
    match value {
        api::AlphaMode::Opaque => wit::AlphaMode::Opaque,
        api::AlphaMode::Straight => wit::AlphaMode::Straight,
        api::AlphaMode::Premultiplied => wit::AlphaMode::Premultiplied,
    }
}

pub fn shape_into(value: api::FrameShape) -> wit::FrameShape {
    let api::FrameShape {
        width,
        height,
        format,
        alpha,
    } = value;
    wit::FrameShape {
        width,
        height,
        format: format_into(format),
        alpha: alpha_into(alpha),
    }
}

fn timing_into(value: api::FrameTiming) -> wit::FrameTiming {
    let api::FrameTiming {
        delay_ms,
        disposal,
        blend,
    } = value;
    wit::FrameTiming {
        delay_ms,
        disposal: match disposal {
            api::Disposal::None => wit::Disposal::None,
            api::Disposal::Background => wit::Disposal::Background,
            api::Disposal::Previous => wit::Disposal::Previous,
        },
        blend: match blend {
            api::Blend::Source => wit::Blend::Source,
            api::Blend::Over => wit::Blend::Over,
        },
    }
}

fn plays_into(value: api::PlayCount) -> wit::PlayCount {
    match value {
        api::PlayCount::Forever => wit::PlayCount::Forever,
        api::PlayCount::Times(times) => wit::PlayCount::Times(times),
    }
}

pub fn description_into(value: api::Description) -> wit::Description {
    let api::Description {
        width,
        height,
        format,
        alpha,
        frames,
        plays,
        page_count,
        orientation,
        icc_profile,
        color,
        modes,
        vector,
        peak_working_set,
    } = value;
    let api::DecodeModes {
        full,
        scaled,
        region,
    } = modes;
    let mut flags = wit::DecodeModes::empty();
    flags.set(wit::DecodeModes::FULL, full);
    flags.set(wit::DecodeModes::SCALED, scaled);
    flags.set(wit::DecodeModes::REGION, region);
    wit::Description {
        width,
        height,
        format: format_into(format),
        alpha: alpha_into(alpha),
        frames: frames.into_iter().map(timing_into).collect(),
        plays: plays_into(plays),
        page_count,
        orientation,
        icc_profile,
        color: color_info_into(color),
        modes: flags,
        vector,
        peak_working_set,
    }
}

pub fn request_from(value: wit::DecodeRequest) -> api::DecodeRequest {
    let wit::DecodeRequest { index, target } = value;
    api::DecodeRequest {
        index,
        target: match target {
            wit::DecodeTarget::Full => api::DecodeTarget::Full,
            wit::DecodeTarget::Scaled(edge) => api::DecodeTarget::Scaled(edge),
            wit::DecodeTarget::Region(wit::Region {
                x,
                y,
                width,
                height,
            }) => api::DecodeTarget::Region(api::Region {
                x,
                y,
                width,
                height,
            }),
        },
    }
}

fn entry_into(value: api::Entry) -> wit::Entry {
    let api::Entry {
        token,
        raw_name,
        encoding_hint,
        kind,
        size,
        packed_size,
        access,
    } = value;
    wit::Entry {
        token,
        raw_name,
        encoding_hint,
        kind: match kind {
            api::EntryKind::File => wit::EntryKind::File,
            api::EntryKind::Directory => wit::EntryKind::Directory,
        },
        size,
        packed_size,
        access: access_into(access),
    }
}

pub fn page_into(value: api::ListPage) -> wit::ListPage {
    let api::ListPage { entries, next } = value;
    wit::ListPage {
        entries: entries.into_iter().map(entry_into).collect(),
        next,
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

fn limit_from(value: wit::Limit) -> api::Limit {
    match value {
        wit::Limit::Deadline => api::Limit::Deadline,
        wit::Limit::Memory => api::Limit::Memory,
        wit::Limit::OutputBytes => api::Limit::OutputBytes,
        wit::Limit::ReadBytes => api::Limit::ReadBytes,
        wit::Limit::Entries => api::Limit::Entries,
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

pub fn read_error_from(value: wit::ReadError) -> api::ReadError {
    match value {
        wit::ReadError::TooLarge => api::ReadError::TooLarge,
        wit::ReadError::BudgetExhausted => api::ReadError::BudgetExhausted,
        wit::ReadError::Io(message) => api::ReadError::Io(message),
        wit::ReadError::Cancelled => api::ReadError::Cancelled,
    }
}

pub fn level_into(value: api::Level) -> log::Level {
    match value {
        api::Level::Error => log::Level::Error,
        api::Level::Warn => log::Level::Warn,
        api::Level::Info => log::Level::Info,
        api::Level::Debug => log::Level::Debug,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn errors_survive_the_crossing_in_both_directions() {
        let errors = [
            api::ProviderError::Unsupported,
            api::ProviderError::Truncated,
            api::ProviderError::PasswordRequired,
            api::ProviderError::Corrupt("c".into()),
            api::ProviderError::LimitExceeded(api::Limit::Deadline),
            api::ProviderError::LimitExceeded(api::Limit::Memory),
            api::ProviderError::LimitExceeded(api::Limit::OutputBytes),
            api::ProviderError::LimitExceeded(api::Limit::ReadBytes),
            api::ProviderError::LimitExceeded(api::Limit::Entries),
            api::ProviderError::DependencyMissing("d".into()),
            api::ProviderError::SessionExpired,
            api::ProviderError::Cancelled,
            api::ProviderError::WorkerGone,
            api::ProviderError::OutputRejected("o".into()),
        ];
        for error in errors {
            assert_eq!(error_from(error_into(error.clone())), error);
        }
    }

    #[test]
    fn read_errors_and_levels_map_case_for_case() {
        for (wit, api) in [
            (wit::ReadError::TooLarge, api::ReadError::TooLarge),
            (
                wit::ReadError::BudgetExhausted,
                api::ReadError::BudgetExhausted,
            ),
            (
                wit::ReadError::Io("x".into()),
                api::ReadError::Io("x".into()),
            ),
            (wit::ReadError::Cancelled, api::ReadError::Cancelled),
        ] {
            assert_eq!(read_error_from(wit), api);
        }
        let levels = [
            api::Level::Error,
            api::Level::Warn,
            api::Level::Info,
            api::Level::Debug,
        ];
        let mapped = levels.map(|level| level_into(level) as u8);
        assert_eq!(mapped, [0, 1, 2, 3]);
    }

    #[test]
    fn descriptions_keep_every_field() {
        let description = api::Description {
            width: 3,
            height: 4,
            format: api::PixelFormat::Rgba16,
            alpha: api::AlphaMode::Premultiplied,
            frames: vec![
                api::FrameTiming {
                    delay_ms: 10,
                    disposal: api::Disposal::None,
                    blend: api::Blend::Over,
                },
                api::FrameTiming {
                    delay_ms: 20,
                    disposal: api::Disposal::Background,
                    blend: api::Blend::Source,
                },
                api::FrameTiming {
                    delay_ms: 30,
                    disposal: api::Disposal::Previous,
                    blend: api::Blend::Over,
                },
            ],
            plays: api::PlayCount::Times(4),
            page_count: 5,
            orientation: 6,
            icc_profile: Some(vec![1, 2]),
            color: api::ColorInfo {
                model: api::ColorModel::Cmyk,
                bit_depth: 16,
                cicp: Some(api::Cicp::SRGB),
                icc_oversized: false,
                icc_cap_bytes: Some(1 << 20),
            },
            modes: api::DecodeModes {
                full: true,
                scaled: false,
                region: true,
            },
            vector: false,
            peak_working_set: 7,
        };
        let wit = description_into(description.clone());
        assert_eq!(
            (
                wit.width,
                wit.height,
                wit.page_count,
                wit.orientation,
                wit.peak_working_set
            ),
            (3, 4, 5, 6, 7)
        );
        assert_eq!(wit.modes, wit::DecodeModes::FULL | wit::DecodeModes::REGION);
        assert!(matches!(wit.format, wit::PixelFormat::Rgba16));
        assert!(matches!(wit.alpha, wit::AlphaMode::Premultiplied));
        let delays: Vec<_> = wit.frames.iter().map(|frame| frame.delay_ms).collect();
        assert_eq!(delays, [10, 20, 30]);
        assert!(matches!(wit.color.model, wit::ColorModel::Cmyk));
        assert_eq!(wit.color.bit_depth, 16);
        assert!(matches!(
            wit.color.cicp,
            Some(wit::Cicp {
                primaries: 1,
                transfer: 13,
                matrix: 0,
                full_range: true
            })
        ));
        assert!(matches!(
            color_model_into(api::ColorModel::Rgb),
            wit::ColorModel::Rgb
        ));
        assert!(matches!(
            color_model_into(api::ColorModel::Gray),
            wit::ColorModel::Gray
        ));
        let blends: Vec<_> = wit.frames.iter().map(|frame| frame.blend as u8).collect();
        assert_eq!(blends, [1, 0, 1]);
        assert!(matches!(wit.plays, wit::PlayCount::Times(4)));
        assert!(matches!(
            plays_into(api::PlayCount::Forever),
            wit::PlayCount::Forever
        ));
        assert!(!wit.vector);
        let vector = description_into(api::Description {
            vector: true,
            ..description
        });
        assert!(vector.vector);
        for (format, alpha) in [
            (api::PixelFormat::Rgba8, api::AlphaMode::Opaque),
            (api::PixelFormat::Bgra8, api::AlphaMode::Straight),
            (api::PixelFormat::Gray8, api::AlphaMode::Opaque),
            (api::PixelFormat::Cmyk8, api::AlphaMode::Opaque),
        ] {
            let shape = shape_into(api::FrameShape {
                width: 1,
                height: 2,
                format,
                alpha,
            });
            assert_eq!((shape.width, shape.height), (1, 2));
            assert_eq!(shape.format as u8, format as u8);
            assert_eq!(shape.alpha as u8, alpha as u8);
        }
    }

    #[test]
    fn requests_info_probes_and_pages_keep_every_field() {
        let region = wit::Region {
            x: 1,
            y: 2,
            width: 3,
            height: 4,
        };
        for (target, expected) in [
            (wit::DecodeTarget::Full, api::DecodeTarget::Full),
            (wit::DecodeTarget::Scaled(9), api::DecodeTarget::Scaled(9)),
            (
                wit::DecodeTarget::Region(region),
                api::DecodeTarget::Region(api::Region {
                    x: 1,
                    y: 2,
                    width: 3,
                    height: 4,
                }),
            ),
        ] {
            assert_eq!(
                request_from(wit::DecodeRequest { index: 2, target }),
                api::DecodeRequest {
                    index: 2,
                    target: expected
                }
            );
        }
        let media = [
            api::MediaClass::Still,
            api::MediaClass::AnimatedRaster,
            api::MediaClass::Archive,
            api::MediaClass::Document,
            api::MediaClass::Video,
            api::MediaClass::Audio,
            api::MediaClass::Model3d,
        ];
        let info = info_into(api::ProviderInfo {
            id: "i".into(),
            version: "v".into(),
            media: media.to_vec(),
            extensions: vec!["e".into()],
        });
        assert_eq!(
            (
                info.id.as_str(),
                info.version.as_str(),
                info.extensions.len()
            ),
            ("i", "v", 1)
        );
        assert_eq!(
            info.media
                .iter()
                .map(|class| *class as u8)
                .collect::<Vec<_>>(),
            [0, 1, 2, 3, 4, 5, 6]
        );
        for (index, access) in [
            api::AccessClass::Random,
            api::AccessClass::Forward,
            api::AccessClass::SolidGroup,
        ]
        .into_iter()
        .enumerate()
        {
            let probe = probe_into(api::ProbeResult {
                score: 7,
                media: api::MediaClass::Archive,
                access,
            });
            assert_eq!((probe.score, probe.access as usize), (7, index));
        }
        let entry = |kind| api::Entry {
            token: 1,
            raw_name: b"n".to_vec(),
            encoding_hint: Some("cp932".into()),
            kind,
            size: Some(2),
            packed_size: None,
            access: api::AccessClass::SolidGroup,
        };
        let page = page_into(api::ListPage {
            entries: vec![
                entry(api::EntryKind::File),
                entry(api::EntryKind::Directory),
            ],
            next: Some(9),
        });
        assert_eq!(page.next, Some(9));
        let first = &page.entries[0];
        assert_eq!(
            (
                first.token,
                first.raw_name.as_slice(),
                first.size,
                first.packed_size
            ),
            (1, &b"n"[..], Some(2), None)
        );
        assert_eq!(first.encoding_hint.as_deref(), Some("cp932"));
        assert!(matches!(first.kind, wit::EntryKind::File));
        assert!(matches!(page.entries[1].kind, wit::EntryKind::Directory));
        assert!(matches!(first.access, wit::AccessClass::SolidGroup));
    }
}
