//! Stills deeper than 8 bits keep `Rgba16` through the book decode path.

use std::sync::{Arc, atomic::AtomicBool};

use lt_format_api::{
    AccessClass, AlphaMode, ByteSource, ColorInfo, DecodeModes, DecodeRequest, DecodeTarget,
    Description, FormatProvider, FrameShape, FrameSink, Limit, MediaClass, PixelFormat,
    ProbeResult, ProviderError, ProviderInfo, SampledRegionLimits, Session,
};
use lt_format_host::book::{
    Book, BookError, DecodeBudget, DecodeQuality, DecodedPage, PREVIEW_FRAME_BYTES, frame_limit,
};
use lt_format_host::registry::{Executor, Registration, Registry};

/// The 16-bit sample a stub writes for channel `c` of pixel (x, y), so that
/// every value carries bits below the top byte.
fn level(x: u32, y: u32, c: u32) -> u16 {
    u16::try_from((x * 7 + y * 13 + c * 1031) % 65_536).unwrap() | 1
}

fn row(xs: impl Iterator<Item = u32>, y: u32) -> Vec<u8> {
    xs.flat_map(|x| (0..4).flat_map(move |c| level(x, y, c).to_le_bytes()))
        .collect()
}

/// A provider whose single still describes and writes `Rgba16`.
#[derive(Clone, Copy)]
struct Deep {
    width: u32,
    height: u32,
    modes: DecodeModes,
    sampled: bool,
}

impl Deep {
    const fn photo(width: u32, height: u32) -> Self {
        Self {
            width,
            height,
            modes: DecodeModes {
                full: true,
                scaled: false,
                region: true,
            },
            sampled: false,
        }
    }
}

struct DeepProvider {
    info: ProviderInfo,
    still: Deep,
}

impl FormatProvider for DeepProvider {
    fn info(&self) -> &ProviderInfo {
        &self.info
    }

    fn probe(&mut self, _: &[u8], _: Option<&str>) -> Result<ProbeResult, ProviderError> {
        Ok(ProbeResult {
            score: 100,
            media: MediaClass::Still,
            access: AccessClass::Random,
        })
    }

    fn open(&mut self, _: Box<dyn ByteSource>) -> Result<Box<dyn Session>, ProviderError> {
        Ok(Box::new(self.still))
    }
}

impl Session for Deep {
    fn describe(&mut self) -> Result<Description, ProviderError> {
        Ok(Description {
            width: self.width,
            height: self.height,
            format: PixelFormat::Rgba16,
            alpha: AlphaMode::Straight,
            frames: Vec::new(),
            plays: lt_format_api::PlayCount::ONCE,
            page_count: 0,
            orientation: 0,
            icc_profile: None,
            color: ColorInfo {
                bit_depth: 16,
                ..ColorInfo::default()
            },
            modes: self.modes,
            vector: false,
            peak_working_set: 1 << 20,
        })
    }

    fn sampled_region_limits(&self) -> Option<SampledRegionLimits> {
        self.sampled.then_some(SampledRegionLimits {
            workspace: 1 << 20,
            chunks: None,
        })
    }

    fn decode_samples(
        &mut self,
        xs: &[u32],
        ys: &[u32],
        sink: &mut dyn FrameSink,
    ) -> Result<(), ProviderError> {
        sink.reserve(FrameShape {
            width: u32::try_from(xs.len()).unwrap(),
            height: u32::try_from(ys.len()).unwrap(),
            format: PixelFormat::Rgba16,
            alpha: AlphaMode::Straight,
        })?;
        for (index, &y) in ys.iter().enumerate() {
            sink.write_rows(u32::try_from(index).unwrap(), &row(xs.iter().copied(), y))?;
        }
        sink.commit()
    }

    fn decode(
        &mut self,
        request: &DecodeRequest,
        sink: &mut dyn FrameSink,
    ) -> Result<(), ProviderError> {
        let (width, height) = match request.target {
            DecodeTarget::Full => (self.width, self.height),
            DecodeTarget::Scaled(edge) => {
                let long = self.width.max(self.height);
                (self.width * edge / long, self.height * edge / long)
            }
            DecodeTarget::Region(_) => return Err(ProviderError::Unsupported),
        };
        sink.reserve(FrameShape {
            width,
            height,
            format: PixelFormat::Rgba16,
            alpha: AlphaMode::Straight,
        })?;
        // Every row repeats row 0, so a 12 Mpx frame costs one row to make.
        let line = row(0..width, 0);
        for y in 0..height {
            sink.write_rows(y, &line)?;
        }
        sink.commit()
    }
}

fn registry(still: Deep) -> Registry {
    let mut stills = Registry::default();
    stills
        .register(Registration {
            provider: Box::new(DeepProvider {
                info: ProviderInfo {
                    id: "leafturn.deep".into(),
                    version: "1".into(),
                    media: vec![MediaClass::Still],
                    extensions: vec!["deep".into()],
                },
                still,
            }),
            executor: Executor::Builtin,
            priority: 0,
        })
        .unwrap();
    stills
}

/// A one-page book of `still`, the registry that decodes it, and the file
/// the book reads.
struct Fixture {
    book: Book,
    stills: Registry,
    _file: tempfile::NamedTempFile,
}

impl Fixture {
    fn new(still: Deep) -> Self {
        let file = tempfile::Builder::new().suffix(".deep").tempfile().unwrap();
        std::fs::write(file.path(), b"deep").unwrap();
        let book = Book::open(file.path(), &mut Registry::default(), registry(still)).unwrap();
        Self {
            book,
            stills: registry(still),
            _file: file,
        }
    }

    fn page(&self) -> lt_format_host::book::PageDecode {
        self.book
            .page_decode(self.book.order().request(0).unwrap())
            .unwrap()
    }

    fn decode(
        &mut self,
        quality: DecodeQuality,
        budget: DecodeBudget,
    ) -> Result<DecodedPage, BookError> {
        self.page().decode(
            &mut self.stills,
            quality,
            budget,
            Arc::new(AtomicBool::new(false)),
        )
    }
}

fn assert_samples(frame: &lt_format_api::Frame, xs: &[u32], ys: &[u32]) {
    assert_eq!(frame.shape.format, PixelFormat::Rgba16);
    let expected: Vec<u8> = ys
        .iter()
        .flat_map(|&y| row(xs.iter().copied(), y))
        .collect();
    assert!(frame.pixels == expected, "samples differ from the source");
}

#[test]
fn the_frame_limit_counts_pixels_and_keeps_64_mib_for_shallow_formats() {
    assert_eq!(frame_limit(PixelFormat::Rgba8), 64 << 20);
    assert_eq!(frame_limit(PixelFormat::Bgra8), 64 << 20);
    assert_eq!(frame_limit(PixelFormat::Cmyk8), 64 << 20);
    assert_eq!(frame_limit(PixelFormat::Gray8), 64 << 20);
    assert_eq!(frame_limit(PixelFormat::Rgba16), 128 << 20);
    assert_eq!(DecodeBudget::default().frame, 128 << 20);
}

#[test]
fn a_12_megapixel_rgba16_photo_decodes_at_full_depth() {
    let mut fixture = Fixture::new(Deep::photo(4032, 3024));
    let detail = fixture
        .decode(DecodeQuality::Detail, DecodeBudget::default())
        .unwrap();
    assert_eq!(detail.native_size, (4032, 3024));
    assert_eq!(detail.native_frame_bytes, 4032 * 3024 * 8);
    assert_eq!(detail.frame.pixels.len(), 4032 * 3024 * 8);
    let line = row(0..4032, 0);
    let stride = line.len();
    assert!(detail.frame.pixels[..stride] == line[..], "first row");
    assert!(detail.frame.pixels[stride * 3023..] == line[..], "last row");

    // A frame budget below the native frame still refuses it.
    assert!(matches!(
        fixture.decode(
            DecodeQuality::Detail,
            DecodeBudget {
                frame: 4032 * 3024 * 8 - 1,
                ..DecodeBudget::default()
            },
        ),
        Err(BookError::Provider(ProviderError::LimitExceeded(
            Limit::OutputBytes
        )))
    ));
}

/// `row(xs, y)` as the host narrows it: every sample rounded to 8 bits.
fn narrowed_row(xs: impl Iterator<Item = u32>, y: u32) -> Vec<u8> {
    row(xs, y)
        .as_chunks::<2>()
        .0
        .iter()
        .map(|sample| lt_format_api::rgba8_sample(u16::from_le_bytes(*sample)))
        .collect()
}

#[test]
fn an_rgba16_photo_narrows_to_rgba8_within_its_8_bit_frame() {
    let mut fixture = Fixture::new(Deep::photo(4032, 3024));
    let narrowed = |frame| DecodeBudget {
        frame,
        narrow: true,
        ..DecodeBudget::default()
    };
    let detail = fixture
        .decode(DecodeQuality::Detail, narrowed(4032 * 3024 * 4))
        .unwrap();
    assert_eq!(detail.frame.shape.format, PixelFormat::Rgba8);
    assert_eq!(
        (detail.frame.shape.width, detail.frame.shape.height),
        (4032, 3024)
    );
    assert_eq!(detail.frame.pixels.len(), 4032 * 3024 * 4);
    // The source keeps its depth; only the stored frame narrowed.
    assert_eq!(detail.native_frame_bytes, 4032 * 3024 * 8);
    let line = narrowed_row(0..4032, 0);
    let stride = line.len();
    assert!(detail.frame.pixels[..stride] == line[..], "first row");
    assert!(detail.frame.pixels[stride * 3023..] == line[..], "last row");

    assert!(matches!(
        fixture.decode(DecodeQuality::Detail, narrowed(4032 * 3024 * 4 - 1)),
        Err(BookError::Provider(ProviderError::LimitExceeded(
            Limit::OutputBytes
        )))
    ));
    // Narrowing does not lift the host's 16 Mi pixel ceiling.
    let mut fixture = Fixture::new(Deep::photo(4097, 4096));
    assert!(matches!(
        fixture.decode(DecodeQuality::Detail, narrowed(64 << 20)),
        Err(BookError::Provider(ProviderError::LimitExceeded(
            Limit::OutputBytes
        )))
    ));
}

#[test]
fn a_narrowed_photo_fits_the_source_size_policy_at_8_bits() {
    let mut fixture = Fixture::new(Deep::photo(4032, 3024));
    fixture.stills.still_policy.maximum_source_size =
        Some((2016.try_into().unwrap(), 2016.try_into().unwrap()));
    let detail = fixture
        .decode(
            DecodeQuality::Detail,
            DecodeBudget {
                frame: 4032 * 3024 * 4,
                narrow: true,
                ..DecodeBudget::default()
            },
        )
        .unwrap();
    assert_eq!(detail.frame.shape.format, PixelFormat::Rgba8);
    assert_eq!(
        (detail.frame.shape.width, detail.frame.shape.height),
        (2016, 1512)
    );
    assert_eq!(detail.frame.pixels.len(), 2016 * 1512 * 4);
}

#[test]
fn a_narrowed_preview_keeps_its_depth() {
    let mut fixture = Fixture::new(Deep::photo(4032, 3024));
    let preview = fixture
        .decode(
            DecodeQuality::Preview,
            DecodeBudget {
                frame: PREVIEW_FRAME_BYTES,
                narrow: true,
                ..DecodeBudget::default()
            },
        )
        .unwrap();
    assert_eq!(preview.frame.shape.format, PixelFormat::Rgba16);
}

#[test]
fn the_preview_of_an_unscaled_rgba16_photo_samples_at_full_depth() {
    let mut fixture = Fixture::new(Deep::photo(4032, 3024));
    let budget = DecodeBudget {
        frame: PREVIEW_FRAME_BYTES,
        ..DecodeBudget::default()
    };
    let preview = fixture.decode(DecodeQuality::Preview, budget).unwrap();
    assert_eq!(
        (preview.frame.shape.width, preview.frame.shape.height),
        (1024, 768)
    );
    assert_eq!(preview.frame.shape.format, PixelFormat::Rgba16);
    assert_eq!(preview.frame.pixels.len(), 1024 * 768 * 8);
    assert!(preview.regions.is_none());
}

#[test]
fn rgba16_stills_past_16_mebipixels_are_refused() {
    let mut fixture = Fixture::new(Deep::photo(4097, 4096));
    assert!(matches!(
        fixture.decode(DecodeQuality::Detail, DecodeBudget::default()),
        Err(BookError::Provider(ProviderError::LimitExceeded(
            Limit::OutputBytes
        )))
    ));
}

#[test]
fn sampled_regions_of_an_rgba16_still_keep_their_depth() {
    let mut fixture = Fixture::new(Deep {
        width: 8192,
        height: 8192,
        modes: DecodeModes {
            full: false,
            scaled: true,
            region: true,
        },
        sampled: true,
    });
    let preview = fixture
        .decode(DecodeQuality::Preview, DecodeBudget::default())
        .unwrap();
    assert_eq!(preview.frame.shape.format, PixelFormat::Rgba16);
    let regions = preview
        .regions
        .expect("an Rgba16 still offers sampled regions");
    assert_eq!(regions.format(), PixelFormat::Rgba16);
    let page = fixture.page();
    let cancelled = Arc::new(AtomicBool::new(false));
    let (xs, ys) = ([0, 5, 8191], [2, 8190]);
    let mut samples = |frame| {
        page.decode_samples(
            &mut fixture.stills,
            &regions,
            &xs,
            &ys,
            DecodeBudget {
                frame,
                ..DecodeBudget::default()
            },
            &cancelled,
        )
    };
    let frame = samples(3 * 2 * 8).unwrap();
    assert_samples(&frame, &xs, &ys);
    assert!(matches!(
        samples(3 * 2 * 8 - 1),
        Err(BookError::Provider(ProviderError::LimitExceeded(
            Limit::OutputBytes
        )))
    ));
}

/// The 10-bit level, as a 16-bit sample, of every channel of pixel (x, y)
/// in [`deep_png`]: 512 of 1023, with four levels in a row that 8 bits all
/// round to 128.
fn png_level(x: u32, y: u32) -> u16 {
    let level = if (64..128).contains(&y) && (64..320).contains(&x) {
        512 + (x - 64) / 64
    } else {
        512
    };
    u16::try_from(level << 6).unwrap()
}

/// A 4032x3024 16-bit RGB PNG of [`png_level`].
fn deep_png() -> tempfile::NamedTempFile {
    let file = tempfile::Builder::new().suffix(".png").tempfile().unwrap();
    {
        let mut encoder = png::Encoder::new(std::io::BufWriter::new(file.as_file()), 4032, 3024);
        encoder.set_color(png::ColorType::Rgb);
        encoder.set_depth(png::BitDepth::Sixteen);
        encoder.set_compression(png::Compression::Fast);
        let mut writer = encoder.write_header().unwrap();
        let mut stream = writer.stream_writer().unwrap();
        for y in 0..3024 {
            let row: Vec<u8> = (0..4032)
                .flat_map(|x| png_level(x, y).to_be_bytes().repeat(3))
                .collect();
            std::io::Write::write_all(&mut stream, &row).unwrap();
        }
        stream.finish().unwrap();
    }
    file
}

#[test]
fn a_12_megapixel_16_bit_png_opens_as_rgba16_and_keeps_10_bit_levels() {
    let file = deep_png();
    let png = || {
        let mut stills = Registry::default();
        stills
            .register(Registration {
                provider: Box::new(lt_png::PngProvider::reader()),
                executor: Executor::Builtin,
                priority: 0,
            })
            .unwrap();
        stills
    };
    let book = Book::open(file.path(), &mut Registry::default(), png()).unwrap();
    let page = book.page_decode(book.order().request(0).unwrap()).unwrap();
    let mut stills = png();
    let mut decode = |quality, budget| {
        page.decode(
            &mut stills,
            quality,
            budget,
            Arc::new(AtomicBool::new(false)),
        )
        .unwrap()
    };
    let preview = decode(
        DecodeQuality::Preview,
        DecodeBudget {
            frame: PREVIEW_FRAME_BYTES,
            ..DecodeBudget::default()
        },
    );
    assert_eq!(preview.frame.shape.format, PixelFormat::Rgba16);
    assert_eq!(
        (preview.frame.shape.width, preview.frame.shape.height),
        (1024, 768)
    );
    let detail = decode(DecodeQuality::Detail, DecodeBudget::default());
    assert_eq!(detail.frame.shape.format, PixelFormat::Rgba16);
    assert_eq!(detail.native_frame_bytes, 4032 * 3024 * 8);
    let pixel = |x: u32, y: u32| {
        let at = (y as usize * 4032 + x as usize) * 8;
        let samples: [u16; 4] = std::array::from_fn(|channel| {
            let byte = at + channel * 2;
            u16::from_le_bytes([detail.frame.pixels[byte], detail.frame.pixels[byte + 1]])
        });
        samples
    };
    let patch: Vec<u16> = [64, 128, 192, 256].map(|x| pixel(x, 96)[0]).into();
    assert_eq!(patch, [512 << 6, 513 << 6, 514 << 6, 515 << 6]);
    assert!(
        patch
            .iter()
            .all(|&sample| lt_format_api::rgba8_sample(sample) == 128)
    );
    assert_eq!(pixel(4031, 3023), [512 << 6, 512 << 6, 512 << 6, 0xffff]);
}

fn image_stills() -> Registry {
    let mut stills = Registry::default();
    stills
        .register(Registration {
            provider: Box::new(lt_image::ImageProvider::reader()),
            executor: Executor::Builtin,
            priority: 0,
        })
        .unwrap();
    stills
}

/// A 1200x900 16-bit RGB strip TIFF of [`png_level`].
fn deep_strip_tiff() -> tempfile::NamedTempFile {
    let file = tempfile::Builder::new().suffix(".tiff").tempfile().unwrap();
    let raster = image::ImageBuffer::<image::Rgb<u16>, _>::from_fn(1200, 900, |x, y| {
        image::Rgb([png_level(x, y); 3])
    });
    raster
        .write_to(
            &mut std::io::BufWriter::new(file.as_file()),
            image::ImageFormat::Tiff,
        )
        .unwrap();
    file
}

/// The `Rgba16` samples of pixel (x, y) of `frame`.
fn rgba16_at(frame: &lt_format_api::Frame, x: u32, y: u32) -> [u16; 4] {
    let at = (y as usize * frame.shape.width as usize + x as usize) * 8;
    std::array::from_fn(|channel| {
        let byte = at + channel * 2;
        u16::from_le_bytes([frame.pixels[byte], frame.pixels[byte + 1]])
    })
}

#[test]
fn a_16_bit_strip_tiff_opens_as_rgba16_and_keeps_10_bit_levels() {
    let file = deep_strip_tiff();
    let book = Book::open(file.path(), &mut Registry::default(), image_stills()).unwrap();
    let page = book.page_decode(book.order().request(0).unwrap()).unwrap();
    let mut stills = image_stills();
    let mut decode = |quality, budget| {
        page.decode(
            &mut stills,
            quality,
            budget,
            Arc::new(AtomicBool::new(false)),
        )
        .unwrap()
    };
    let preview = decode(
        DecodeQuality::Preview,
        DecodeBudget {
            frame: PREVIEW_FRAME_BYTES,
            ..DecodeBudget::default()
        },
    );
    assert_eq!(preview.frame.shape.format, PixelFormat::Rgba16);
    assert_eq!(
        (preview.frame.shape.width, preview.frame.shape.height),
        (1024, 768)
    );
    let detail = decode(DecodeQuality::Detail, DecodeBudget::default());
    assert_eq!(detail.frame.shape.format, PixelFormat::Rgba16);
    assert_eq!(detail.native_frame_bytes, 1200 * 900 * 8);
    let patch: Vec<u16> = [64, 128, 192, 256]
        .map(|x| rgba16_at(&detail.frame, x, 96)[0])
        .into();
    assert_eq!(patch, [512 << 6, 513 << 6, 514 << 6, 515 << 6]);
    assert!(
        patch
            .iter()
            .all(|&sample| lt_format_api::rgba8_sample(sample) == 128)
    );
    assert_eq!(
        rgba16_at(&detail.frame, 1199, 899),
        [512 << 6, 512 << 6, 512 << 6, 0xffff]
    );

    // Its detail narrows to Rgba8 within the 8-bit frame, as #378 has it.
    let narrowed = decode(
        DecodeQuality::Detail,
        DecodeBudget {
            frame: 1200 * 900 * 4,
            narrow: true,
            ..DecodeBudget::default()
        },
    );
    assert_eq!(narrowed.frame.shape.format, PixelFormat::Rgba8);
    let at = (96 * 1200 + 64) * 4;
    assert_eq!(narrowed.frame.pixels[at..at + 4], [128, 128, 128, 255]);
}

#[path = "../../../fixtures/large-stills/tiled_tiff.rs"]
mod tiled_fixture;

/// A file holding the first `resident` bytes of `fixture`, sparse after.
fn tiff_file(fixture: &tiled_fixture::GeneratedTiff, resident: u64) -> tempfile::NamedTempFile {
    use std::io::Write as _;

    let file = tempfile::Builder::new().suffix(".tiff").tempfile().unwrap();
    let mut writer = std::io::BufWriter::new(file.as_file());
    let mut chunk = vec![0; 1 << 20];
    let mut offset = 0;
    while offset < resident.min(fixture.len()) {
        let read = fixture.read(offset, &mut chunk);
        writer.write_all(&chunk[..read]).unwrap();
        offset += read as u64;
    }
    drop(writer);
    file.as_file().set_len(fixture.len()).unwrap();
    file
}

#[test]
fn a_16_bit_tiled_tiff_opens_as_rgba16_and_keeps_its_low_bits() {
    for packbits in [false, true] {
        let fixture = tiled_fixture::GeneratedTiff::with_depth(799, 671, 256, 1, packbits, true);
        let file = tiff_file(&fixture, u64::MAX);
        let book = Book::open(file.path(), &mut Registry::default(), image_stills()).unwrap();
        let page = book.page_decode(book.order().request(0).unwrap()).unwrap();
        let mut stills = image_stills();
        let mut decode = |budget| {
            page.decode(
                &mut stills,
                DecodeQuality::Detail,
                budget,
                Arc::new(AtomicBool::new(false)),
            )
            .unwrap()
        };
        let detail = decode(DecodeBudget::default());
        assert_eq!(detail.frame.shape.format, PixelFormat::Rgba16);
        assert_eq!(detail.native_frame_bytes, 799 * 671 * 8);
        assert!(detail.regions.is_none());
        for (x, y) in [(0, 0), (1, 0), (255, 256), (798, 670)] {
            let [r, g, b] = tiled_fixture::level_at(x, y);
            assert_eq!(rgba16_at(&detail.frame, x, y), [r, g, b, 0xffff]);
        }
        // Green 1 and 4 of 65535 both round to 0 in 8 bits.
        let green = |x| rgba16_at(&detail.frame, x, 0)[1];
        assert_eq!([green(0), green(1)], [1, 4]);
        assert_eq!(lt_format_api::rgba8_sample(4), 0);

        let narrowed = decode(DecodeBudget {
            frame: 799 * 671 * 4,
            narrow: true,
            ..DecodeBudget::default()
        });
        assert_eq!(narrowed.frame.shape.format, PixelFormat::Rgba8);
        let [r, g, b] = tiled_fixture::level_at(798, 670);
        let last = narrowed.frame.pixels.len() - 4;
        assert_eq!(
            narrowed.frame.pixels[last..],
            [r, g, b, 0xffff].map(lt_format_api::rgba8_sample)
        );
    }
}

#[test]
fn the_8_bit_twin_of_a_tiled_tiff_keeps_rgba8() {
    let fixture = tiled_fixture::GeneratedTiff::new(799, 671, 256, 1);
    let file = tiff_file(&fixture, u64::MAX);
    let book = Book::open(file.path(), &mut Registry::default(), image_stills()).unwrap();
    let page = book.page_decode(book.order().request(0).unwrap()).unwrap();
    let detail = page
        .decode(
            &mut image_stills(),
            DecodeQuality::Detail,
            DecodeBudget::default(),
            Arc::new(AtomicBool::new(false)),
        )
        .unwrap();
    assert_eq!(detail.frame.shape.format, PixelFormat::Rgba8);
    assert_eq!(detail.native_frame_bytes, 799 * 671 * 4);
    let [r, g, b] = tiled_fixture::pixel_at(1, 0);
    assert_eq!(detail.frame.pixels[4..8], [r, g, b, 255]);
}

#[test]
fn sampled_regions_of_a_16_bit_tiled_tiff_keep_their_depth() {
    // 64 Mi pixels, past the full frame: the page decodes by sampled regions.
    let fixture = tiled_fixture::GeneratedTiff::with_depth(8192, 8192, 512, 1, false, true);
    let file = tiff_file(&fixture, 64 << 10);
    let book = Book::open(file.path(), &mut Registry::default(), image_stills()).unwrap();
    let page = book.page_decode(book.order().request(0).unwrap()).unwrap();
    let mut stills = image_stills();
    let cancelled = Arc::new(AtomicBool::new(false));
    let preview = page
        .decode(
            &mut stills,
            DecodeQuality::Preview,
            DecodeBudget::default(),
            Arc::clone(&cancelled),
        )
        .unwrap();
    assert_eq!(preview.frame.shape.format, PixelFormat::Rgba16);
    let regions = preview.regions.expect("a page past the frame is sampled");
    assert_eq!(regions.format(), PixelFormat::Rgba16);
    assert_eq!(regions.limits.workspace, (16 << 20) + 512 * 512 * 8);
    let (xs, ys) = ([0, 2, 5], [1, 3]);
    let mut samples = |frame| {
        page.decode_samples(
            &mut stills,
            &regions,
            &xs,
            &ys,
            DecodeBudget {
                frame,
                ..DecodeBudget::default()
            },
            &cancelled,
        )
    };
    let frame = samples(3 * 2 * 8).unwrap();
    assert_eq!(frame.shape.format, PixelFormat::Rgba16);
    for (row, &y) in ys.iter().enumerate() {
        for (column, &x) in xs.iter().enumerate() {
            let [r, g, b] = tiled_fixture::level_at(x, y);
            let at = u32::try_from(column).unwrap();
            let line = u32::try_from(row).unwrap();
            assert_eq!(rgba16_at(&frame, at, line), [r, g, b, 0xffff], "({x}, {y})");
        }
    }
    // The sprite counts 8 bytes a pixel.
    assert!(matches!(
        samples(3 * 2 * 8 - 1),
        Err(BookError::Provider(ProviderError::LimitExceeded(
            Limit::OutputBytes
        )))
    ));
}
