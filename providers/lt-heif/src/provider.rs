use std::io;
use std::sync::Arc;

use libheif_rs::{
    ColorPrimaries, ColorProfileNCLX, ColorSpace, FileTypeResult, HeifContext, HeifError,
    HeifErrorCode, LibHeif, MatrixCoefficients, Reader, ReaderGrowStatus, RgbChroma,
    TransferCharacteristics, check_file_type,
};
use lt_format_api::{
    AccessClass, AlphaMode, ByteSource, Cicp, ColorInfo, ColorModel, DecodeModes, DecodeRequest,
    DecodeTarget, Description, FormatProvider, FrameShape, FrameSink, Limit, MAX_ICC_PROFILE_BYTES,
    MAX_READ_BYTES, MediaClass, PixelFormat, ProbeResult, ProviderError, ProviderInfo, Region,
    Session,
};

/// Bytes of output rows handed to the sink per call.
const WRITE_BATCH: usize = 256 << 10;

/// The libheif provider. Constructing it initialises libheif and loads its
/// plugins, which must happen before the worker confines itself.
pub struct HeifProvider {
    info: ProviderInfo,
    heif: Arc<LibHeif>,
}

impl std::fmt::Debug for HeifProvider {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("HeifProvider")
            .field("info", &self.info)
            .finish_non_exhaustive()
    }
}

impl Default for HeifProvider {
    fn default() -> Self {
        let heif = LibHeif::new();
        let [major, minor, patch] = heif.version();
        Self {
            info: ProviderInfo {
                id: "org.leafturn.heif".into(),
                version: format!(
                    "{} (libheif {major}.{minor}.{patch})",
                    env!("CARGO_PKG_VERSION")
                ),
                media: vec![MediaClass::Still],
                extensions: ["heic", "heif", "hif", "avif"].map(String::from).to_vec(),
            },
            heif: Arc::new(heif),
        }
    }
}

/// libheif's reader callbacks over bounded `read_at` calls.
struct SourceReader {
    source: Box<dyn ByteSource>,
    position: u64,
    len: u64,
}

impl Reader for SourceReader {
    fn position(&mut self) -> u64 {
        self.position
    }

    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let mut filled = 0;
        while filled < buf.len() {
            let end = buf.len().min(filled + MAX_READ_BYTES as usize);
            let read = self
                .source
                .read_at(self.position, &mut buf[filled..end])
                .map_err(io::Error::other)?;
            if read == 0 {
                break;
            }
            filled += read;
            self.position += read as u64;
        }
        Ok(filled)
    }

    fn seek(&mut self, position: u64) -> io::Result<u64> {
        self.position = position;
        Ok(position)
    }

    fn wait_for_file_size(&mut self, target_size: u64) -> ReaderGrowStatus {
        if target_size <= self.len {
            ReaderGrowStatus::SizeReached
        } else {
            ReaderGrowStatus::SizeBeyondEof
        }
    }
}

fn nclx_to_cicp(nclx: &ColorProfileNCLX) -> Cicp {
    let primaries = match nclx.color_primaries() {
        ColorPrimaries::Unknown => 2,
        other => u8::try_from(other as u32).unwrap_or(2),
    };
    let transfer = match nclx.transfer_characteristics() {
        TransferCharacteristics::Unknown => 2,
        other => u8::try_from(other as u32).unwrap_or(2),
    };
    let matrix = match nclx.matrix_coefficients() {
        MatrixCoefficients::Unknown => 2,
        other => u8::try_from(other as u32).unwrap_or(2),
    };
    Cicp {
        primaries,
        transfer,
        matrix,
        full_range: nclx.full_range_flag() != 0,
    }
}

fn map_error(error: &HeifError) -> ProviderError {
    match error.code {
        HeifErrorCode::InputDoesNotExist => ProviderError::Truncated,
        HeifErrorCode::UnsupportedFileType => ProviderError::Unsupported,
        HeifErrorCode::UnsupportedFeature => {
            ProviderError::DependencyMissing(error.message.clone())
        }
        HeifErrorCode::MemoryAllocationError => ProviderError::LimitExceeded(Limit::Memory),
        _ => ProviderError::Corrupt(error.to_string()),
    }
}

impl FormatProvider for HeifProvider {
    fn info(&self) -> &ProviderInfo {
        &self.info
    }

    fn probe(
        &mut self,
        head: &[u8],
        _name_hint: Option<&str>,
    ) -> Result<ProbeResult, ProviderError> {
        Ok(match check_file_type(head) {
            FileTypeResult::Supported => ProbeResult {
                score: 90,
                media: MediaClass::Still,
                access: AccessClass::Random,
            },
            FileTypeResult::No | FileTypeResult::Unsupported | FileTypeResult::MayBe => {
                ProbeResult::NOT_MINE
            }
        })
    }

    fn open(&mut self, source: Box<dyn ByteSource>) -> Result<Box<dyn Session>, ProviderError> {
        let len = source.len().ok_or(ProviderError::Unsupported)?;
        let reader = SourceReader {
            source,
            position: 0,
            len,
        };
        let context =
            HeifContext::read_from_reader(Box::new(reader)).map_err(|error| map_error(&error))?;
        let handle = context
            .primary_image_handle()
            .map_err(|error| map_error(&error))?;
        let alpha = match (handle.has_alpha_channel(), handle.is_premultiplied_alpha()) {
            (false, _) => AlphaMode::Opaque,
            (true, false) => AlphaMode::Straight,
            (true, true) => AlphaMode::Premultiplied,
        };
        let (width, height) = (handle.width(), handle.height());
        let (icc_profile, icc_oversized) = match handle.color_profile_raw() {
            Some(profile) if profile.data.len() > MAX_ICC_PROFILE_BYTES => (None, true),
            Some(profile) => (Some(profile.data), false),
            None => (None, false),
        };
        let cicp = handle.color_profile_nclx().map(|nclx| nclx_to_cicp(&nclx));
        let bit_depth = handle.luma_bits_per_pixel();
        let description = Description {
            width,
            height,
            format: PixelFormat::Rgba8,
            alpha,
            frames: Vec::new(),
            page_count: 0,
            orientation: 0,
            icc_profile,
            color: ColorInfo {
                model: ColorModel::Rgb,
                bit_depth,
                cicp,
                icc_oversized,
            },
            modes: DecodeModes {
                full: true,
                scaled: false,
                region: true,
            },
            // The decoded RGBA image plus libheif's YCbCr planes.
            peak_working_set: u64::from(width) * u64::from(height) * 6,
        };
        Ok(Box::new(HeifSession {
            heif: Arc::clone(&self.heif),
            context,
            description,
        }))
    }
}

struct HeifSession {
    heif: Arc<LibHeif>,
    context: HeifContext<'static>,
    description: Description,
}

impl Session for HeifSession {
    fn describe(&mut self) -> Result<Description, ProviderError> {
        Ok(self.description.clone())
    }

    fn decode(
        &mut self,
        request: &DecodeRequest,
        sink: &mut dyn FrameSink,
    ) -> Result<(), ProviderError> {
        let (width, height) = (self.description.width, self.description.height);
        let region = match request.target {
            DecodeTarget::Full => Region {
                x: 0,
                y: 0,
                width,
                height,
            },
            DecodeTarget::Region(region) => region,
            DecodeTarget::Scaled(_) => return Err(ProviderError::Unsupported),
        };
        if request.index != 0 {
            return Err(ProviderError::Unsupported);
        }
        let handle = self
            .context
            .primary_image_handle()
            .map_err(|error| map_error(&error))?;
        let image = self
            .heif
            .decode(&handle, ColorSpace::Rgb(RgbChroma::Rgba), None)
            .map_err(|error| map_error(&error))?;
        let planes = image.planes();
        let plane = planes.interleaved.ok_or_else(|| {
            ProviderError::Corrupt("libheif returned no interleaved plane".into())
        })?;
        if (plane.width, plane.height) != (width, height) || plane.storage_bits_per_pixel != 32 {
            return Err(ProviderError::Corrupt(format!(
                "decoded {}x{} at {} bits, described {width}x{height}",
                plane.width, plane.height, plane.storage_bits_per_pixel
            )));
        }
        sink.reserve(FrameShape {
            width: region.width,
            height: region.height,
            format: PixelFormat::Rgba8,
            alpha: self.description.alpha,
        })?;
        let row_bytes = region.width as usize * 4;
        let batch_rows = (WRITE_BATCH / row_bytes).max(1);
        let columns = region.x as usize * 4..region.x as usize * 4 + row_bytes;
        let mut rows = Vec::with_capacity(batch_rows * row_bytes);
        for first in (0..region.height).step_by(batch_rows) {
            rows.clear();
            let last = region
                .height
                .min(first + u32::try_from(batch_rows).unwrap_or(u32::MAX));
            for y in first..last {
                let start = (region.y + y) as usize * plane.stride;
                rows.extend_from_slice(&plane.data[start + columns.start..start + columns.end]);
            }
            sink.write_rows(first, &rows)?;
        }
        sink.commit()
    }
}

#[cfg(test)]
mod tests {
    use lt_format_api::ReadError;

    use super::*;

    struct Bytes(Vec<u8>);

    impl ByteSource for Bytes {
        fn len(&self) -> Option<u64> {
            Some(self.0.len() as u64)
        }

        fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<usize, ReadError> {
            if buf.len() > MAX_READ_BYTES as usize {
                return Err(ReadError::TooLarge);
            }
            let start = usize::try_from(offset).unwrap().min(self.0.len());
            let count = buf.len().min(self.0.len() - start);
            buf[..count].copy_from_slice(&self.0[start..start + count]);
            Ok(count)
        }
    }

    #[test]
    fn readers_stay_within_the_read_bound_and_report_growth() {
        let mut reader = SourceReader {
            source: Box::new(Bytes(vec![5; 3 << 20])),
            position: 0,
            len: 3 << 20,
        };
        let mut buf = vec![0; (3 << 20) + 10];
        #[expect(
            deprecated,
            reason = "libheif-rs still calls `read` through `read_exact`"
        )]
        let read = reader.read(&mut buf).unwrap();
        assert_eq!(read, 3 << 20);
        assert_eq!(reader.position(), 3 << 20);
        assert_eq!(reader.seek(7).unwrap(), 7);
        assert!(matches!(
            reader.wait_for_file_size(3 << 20),
            ReaderGrowStatus::SizeReached
        ));
        assert!(matches!(
            reader.wait_for_file_size((3 << 20) + 1),
            ReaderGrowStatus::SizeBeyondEof
        ));
    }

    #[test]
    fn libheif_errors_map_to_typed_errors() {
        let error = |code| HeifError {
            code,
            sub_code: libheif_rs::HeifErrorSubCode::Unspecified,
            message: "m".into(),
        };
        assert_eq!(
            map_error(&error(HeifErrorCode::InputDoesNotExist)),
            ProviderError::Truncated
        );
        assert_eq!(
            map_error(&error(HeifErrorCode::UnsupportedFileType)),
            ProviderError::Unsupported
        );
        assert_eq!(
            map_error(&error(HeifErrorCode::UnsupportedFeature)),
            ProviderError::DependencyMissing("m".into())
        );
        assert_eq!(
            map_error(&error(HeifErrorCode::MemoryAllocationError)),
            ProviderError::LimitExceeded(Limit::Memory)
        );
        assert!(matches!(
            map_error(&error(HeifErrorCode::InvalidInput)),
            ProviderError::Corrupt(_)
        ));
    }

    #[test]
    fn sources_without_a_length_or_heif_bytes_are_refused() {
        struct Unsized;
        impl ByteSource for Unsized {
            fn len(&self) -> Option<u64> {
                None
            }
            fn read_at(&self, _: u64, _: &mut [u8]) -> Result<usize, ReadError> {
                Ok(0)
            }
        }
        let mut provider = HeifProvider::default();
        assert_eq!(
            provider.open(Box::new(Unsized)).err(),
            Some(ProviderError::Unsupported)
        );
        assert!(
            provider
                .open(Box::new(Bytes(b"\0\0\0\x18ftypheic garbage".to_vec())))
                .is_err()
        );
        assert_eq!(
            provider.probe(b"\x89PNG\r\n\x1a\n", None).unwrap(),
            ProbeResult::NOT_MINE
        );
        assert!(format!("{provider:?}").contains("org.leafturn.heif"));
        assert!(provider.info().version.contains("libheif 1."));
    }
}
