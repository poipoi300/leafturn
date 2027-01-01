//! Baseline reader acceptance through the installed providers and a generated CBZ.

use std::path::Path;
use std::sync::{Arc, Mutex};

use lt_format_api::{
    ByteSource, DecodeRequest, DecodeTarget, FormatProvider, FrameShape, FrameSink, Limit,
    MediaClass, ProviderError, ReadError,
};
use lt_format_host::book::{Book, BookError, DecodedPage};
use lt_format_host::registry::{Executor, OpenFailure, Registration, Registry};
use lt_format_host::source::MemorySource;
use lt_format_host::still::StillPolicy;

fn register(registry: &mut Registry, provider: impl FormatProvider + 'static) {
    registry
        .register(Registration {
            provider: Box::new(provider),
            executor: Executor::Builtin,
            priority: 0,
        })
        .unwrap();
}

fn stills(policy: StillPolicy) -> Registry {
    let mut registry = Registry::default();
    registry.still_policy = policy;
    register(&mut registry, lt_image::ImageProvider::default());
    register(&mut registry, lt_png::PngProvider::default());
    registry
}

fn book(policy: StillPolicy) -> Book {
    let mut archives = Registry::default();
    register(
        &mut archives,
        lt_provider_zip::ZipProvider::new(lt_provider_zip::NamePolicy::Utf8),
    );
    Book::open(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/baseline-stills/pages.cbz"),
        &mut archives,
        stills(policy),
    )
    .unwrap()
}

fn panels(page: &DecodedPage, width: u32, height: u32) {
    assert_eq!(
        (page.frame.shape.width, page.frame.shape.height),
        (width, height)
    );
    assert_eq!(page.frame.pixels.len(), (width * height * 4) as usize);
    for (i, pixel) in page.frame.pixels.as_chunks::<4>().0.iter().enumerate() {
        let expected: [u8; 4] = if i % (width as usize) < (width / 2) as usize {
            [255, 0, 0, 255]
        } else {
            [0, 0, 255, 255]
        };
        // JPEG and BC1 can quantise channels.
        assert!(
            pixel.iter().zip(expected).all(|(&a, b)| a.abs_diff(b) <= 2),
            "{i}: {pixel:?}"
        );
    }
}

#[test]
fn baseline_stills_open_with_bounded_correct_orientation_and_aspect() {
    let mut native = book(StillPolicy::default());
    let names = [
        "turn.jpg",
        "wide.png",
        "first.gif",
        "page.bmp",
        "turn.tiff",
        "page.webp",
        "page.ico",
        "page.dds",
        "page.qoi",
        "animated.webp",
    ];
    assert_eq!(native.count(), names.len() + 2);
    for (index, name) in names.into_iter().enumerate() {
        assert_eq!(native.name(index).as_deref(), Some(name));
        let page = native
            .decode(index)
            .unwrap_or_else(|e| panic!("{name}: {e}"));
        panels(&page, 16, 8);
        assert_eq!(
            page.orientation,
            if name.starts_with("turn.") { 6 } else { 0 }
        );
        assert_eq!(page.pixel_aspect, 1.0);
    }
    let mut policy = StillPolicy::default();
    policy.add_extension(".ScAn");
    policy.add_extension("bmp");
    policy.exclude_extension(".BMP");
    policy.use_pixel_aspect = true;
    policy.maximum_source_size = Some((8.try_into().unwrap(), 7.try_into().unwrap()));
    let mut configured = book(policy);
    let names: Vec<_> = (0..configured.count())
        .map(|i| configured.name(i).unwrap().into_owned())
        .collect();
    assert!(!names.iter().any(|n| n == "page.bmp"));
    for name in ["custom.scan", "first.gif", "wide.png", "turn.tiff"] {
        let page = configured
            .decode(names.iter().position(|n| n == name).unwrap())
            .unwrap();
        panels(&page, 8, 4);
        let expected = if name == "turn.tiff" { 1.0 } else { 2.0 };
        assert!((page.pixel_aspect - expected).abs() < 0.001);
    }
}

struct Changing(Arc<Mutex<MemorySource>>);

impl ByteSource for Changing {
    fn len(&self) -> Option<u64> {
        self.0.lock().unwrap().len()
    }
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<usize, ReadError> {
        self.0.lock().unwrap().read_at(offset, buf)
    }
}

struct NoOutput;

impl FrameSink for NoOutput {
    fn reserve(&mut self, _: FrameShape) -> Result<(), ProviderError> {
        panic!("reserved output")
    }
    fn write_rows(&mut self, _: u32, _: &[u8]) -> Result<(), ProviderError> {
        panic!("wrote output")
    }
    fn commit(&mut self) -> Result<(), ProviderError> {
        panic!("committed output")
    }
}

fn qoi_header(w: u32, h: u32) -> MemorySource {
    let mut data = b"qoif".to_vec();
    data.extend(w.to_be_bytes());
    data.extend(h.to_be_bytes());
    data.extend([3, 0]);
    MemorySource(data.into())
}

#[test]
fn still_decode_rejects_damage_and_oversize_before_allocation() {
    let mut registry = stills(StillPolicy::default());
    for (w, h) in [(16_385, 1), (8192, 4096)] {
        let fail = registry
            .open(Some("page.qoi"), || Box::new(qoi_header(w, h)))
            .err();
        assert!(matches!(
            fail,
            Some(OpenFailure::Provider {
                error: ProviderError::LimitExceeded(_),
                ..
            })
        ));
    }
    let original = Arc::new(Mutex::new(qoi_header(2, 3)));
    let (_, mut session) = registry
        .open(Some("mislabeled.gif"), || {
            Box::new(Changing(original.clone()))
        })
        .unwrap();
    let request = DecodeRequest {
        index: 0,
        target: DecodeTarget::Full,
    };
    let contract = lt_format_api::OutputContract::for_request(
        &session.describe().unwrap(),
        0,
        DecodeTarget::Full,
        24,
    )
    .unwrap();
    let mut output = lt_format_api::FrameBuf::new(contract);
    assert!(matches!(
        session.decode(&request, &mut output),
        Err(ProviderError::Corrupt(_) | ProviderError::Truncated)
    ));
    assert!(output.finish().is_err());
    *original.lock().unwrap() = qoi_header(3, 2);
    assert!(matches!(
        session.decode(&request, &mut NoOutput),
        Err(ProviderError::Corrupt(_))
    ));
    *original.lock().unwrap() = qoi_header(8192, 4096);
    assert!(matches!(
        session.decode(&request, &mut NoOutput),
        Err(ProviderError::LimitExceeded(Limit::OutputBytes))
    ));
    registry.still_policy.add_extension("comic");
    assert!(registry.supports_extension(MediaClass::Still, "comic"));
    assert!(matches!(
        registry.open(Some("page.comic"), || Box::new(MemorySource(
            b"%PDF-1.7".as_slice().into()
        ))),
        Err(OpenFailure::NoCandidate)
    ));
    registry.still_policy.exclude_extension("comic");
    assert!(matches!(
        registry.open(Some("page.COMIC"), || Box::new(qoi_header(1, 1))),
        Err(OpenFailure::NoCandidate)
    ));
    let mut native = book(StillPolicy::default());
    let broken = native.count() - 2;
    assert_eq!(native.name(broken).as_deref(), Some("broken.png"));
    assert!(matches!(
        native.decode(broken),
        Err(BookError::Open(OpenFailure::Provider {
            error: ProviderError::Truncated | ProviderError::Corrupt(_),
            ..
        }))
    ));
    panels(&native.decode(broken + 1).unwrap(), 16, 8);
}

#[test]
fn large_jpeg_preview_is_readable_before_full_refinement() {
    use std::{sync::atomic::AtomicBool, time::Instant};

    use image::{ExtendedColorType, codecs::jpeg::JpegEncoder};
    use lt_format_host::book::{DecodeBudget, DecodeQuality};

    let bench = std::env::var_os("LEAFTURN_JPEG_BENCH_DIR");
    let corpus = bench
        .as_ref()
        .map_or_else(tempfile::tempdir, tempfile::tempdir_in)
        .unwrap();
    let path = corpus.path().join("generated-16mp.jpg");
    let (width, height) = (4896_u32, 3264_u32);
    let mut rgb = Vec::with_capacity((width * height * 3) as usize);
    for y in 0..height {
        for x in 0..width {
            let grain = u8::try_from((x ^ y.wrapping_mul(17)) & 31).unwrap();
            rgb.extend(if x < width / 2 {
                [175 + grain, 25 + grain, 35 + grain]
            } else {
                [35 + grain, 45 + grain, 175 + grain]
            });
        }
    }
    let encoded = std::fs::File::create(&path).unwrap();
    JpegEncoder::new_with_quality(&encoded, 90)
        .encode(&rgb, width, height, ExtendedColorType::Rgb8)
        .unwrap();
    drop(rgb);
    encoded.sync_all().unwrap();
    drop(encoded);

    let decode = |path: &Path, quality, budget| {
        let mut registry = stills(StillPolicy::default());
        let book = Book::open(
            path,
            &mut Registry::default(),
            stills(StillPolicy::default()),
        )
        .unwrap();
        let page = book.page_decode(book.order().request(0).unwrap()).unwrap();
        page.decode(
            &mut registry,
            quality,
            budget,
            Arc::new(AtomicBool::new(false)),
        )
    };
    let (preview_budget, detail_budget) = (
        // The low-memory scratch share: enough for the scaled preview, not
        // for the 16 MP page's native samples.
        DecodeBudget {
            frame: 4 << 20,
            scratch: 48 << 20,
            ..DecodeBudget::default()
        },
        DecodeBudget::default(),
    );
    let assert_pixels = |page: &DecodedPage| {
        let (w, h) = (
            page.frame.shape.width as usize,
            page.frame.shape.height as usize,
        );
        let sample = |x: usize| &page.frame.pixels[(w * (h / 2) + x) * 4..][..4];
        let left = sample(w / 4);
        let right = sample(3 * w / 4);
        assert!(left[0] > 170 && left[2] < 75 && left[3] == 255);
        assert!(right[0] < 75 && right[2] > 170 && right[3] == 255);
    };
    let start = Instant::now();
    let preview = decode(&path, DecodeQuality::Preview, preview_budget).unwrap();
    eprintln!("app-cold JPEG preview: {:.2?}", start.elapsed());
    assert_eq!(
        (preview.frame.shape.width, preview.frame.shape.height),
        (1024, 683)
    );
    assert_eq!(preview.display_size, (f64::from(width), f64::from(height)));
    assert_pixels(&preview);
    assert!(matches!(
        decode(&path, DecodeQuality::Detail, preview_budget),
        Err(BookError::ScratchRequired(_))
    ));
    let start = Instant::now();
    let detail = decode(&path, DecodeQuality::Detail, detail_budget).unwrap();
    eprintln!("JPEG full refinement: {:.2?}", start.elapsed());
    assert_eq!(
        (detail.frame.shape.width, detail.frame.shape.height),
        (width, height)
    );
    assert!(detail.frame.pixels.len() > preview.frame.pixels.len());
    assert_pixels(&detail);
    if bench.is_some() {
        jpeg_cold_runs(&path, || {
            let preview = decode(&path, DecodeQuality::Preview, preview_budget).unwrap();
            assert_eq!(preview.frame.shape.width, 1024);
        });
        let path = corpus.path().join("generated-16mp-grayscale.jpg");
        let encoded = std::fs::File::create(&path).unwrap();
        let luma: Vec<_> = (0..height)
            .flat_map(|y| {
                (0..width).map(move |x| u8::try_from(((x / 19) ^ (y / 17)) & 255).unwrap())
            })
            .collect();
        JpegEncoder::new_with_quality(&encoded, 90)
            .encode(&luma, width, height, ExtendedColorType::L8)
            .unwrap();
        encoded.sync_all().unwrap();
        drop(encoded);
        jpeg_cold_runs(&path, || {
            let preview = decode(&path, DecodeQuality::Preview, preview_budget).unwrap();
            assert_eq!(preview.frame.shape.width, 1024);
        });
    }
}

/// A scaled decode of this image keeps more coefficients than the host's
/// working memory allows, but its full decode fits, so the preview must come
/// from that instead of refusing the page.
#[test]
fn a_progressive_jpeg_too_large_to_scale_previews_from_its_full_decode() {
    use lt_format_host::book::{DecodeBudget, DecodeQuality};

    let path =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/progressive-jpeg/10mp-444.jpg");
    let book = Book::open(
        &path,
        &mut Registry::default(),
        stills(StillPolicy::default()),
    )
    .unwrap();
    let decode = |quality| {
        book.page_decode(book.order().request(0).unwrap())
            .unwrap()
            .decode(
                &mut stills(StillPolicy::default()),
                quality,
                DecodeBudget::default(),
                Arc::default(),
            )
            .unwrap()
    };
    for (quality, size) in [
        (DecodeQuality::Preview, (1024, 688)),
        (DecodeQuality::Detail, (3859, 2594)),
    ] {
        let page = decode(quality);
        let shape = page.frame.shape;
        assert_eq!((shape.width, shape.height), size);
        assert_eq!(page.display_size, (3859.0, 2594.0));
        let pixel = |x: u32| {
            let at = ((shape.height / 2 * shape.width + x) * 4) as usize;
            &page.frame.pixels[at..at + 4]
        };
        for (x, expected) in [
            (shape.width / 4, [40, 120, 200, 255]),
            (shape.width * 3 / 4, [200, 80, 40, 255]),
        ] {
            assert!(
                pixel(x)
                    .iter()
                    .zip(expected)
                    .all(|(a, b)| a.abs_diff(b) <= 3),
                "{quality:?} at {x}: {:?}",
                pixel(x)
            );
        }
    }
}

fn jpeg_cold_runs(path: &Path, read_preview: impl Fn()) {
    use std::{process::Command, time::Instant};

    let name = path.file_name().unwrap().to_string_lossy();
    let bytes = path.metadata().unwrap().len();
    for cache in ["OS-cold", "app-cold"] {
        let times: Vec<_> = (0..15)
            .map(|_| {
                if cache == "OS-cold" {
                    assert!(
                        Command::new("fadvise")
                            .args(["--advice", "dontneed"])
                            .arg(path)
                            .status()
                            .unwrap()
                            .success()
                    );
                    let resident = Command::new("fincore")
                        .args(["--bytes", "--noheadings", "--output", "RES"])
                        .arg(path)
                        .output()
                        .unwrap();
                    assert!(resident.status.success());
                    assert_eq!(String::from_utf8(resident.stdout).unwrap().trim(), "0");
                }
                let start = Instant::now();
                read_preview();
                start.elapsed().as_secs_f64() * 1000.0
            })
            .collect();
        eprintln!("{name} ({bytes} B), {cache}, samples in ms {times:?}");
    }
}

use super::tiled_fixture;

#[test]
fn local_tiff_samples_are_bound_to_the_preview_revision() {
    use lt_format_host::book::{DecodeBudget, DecodeQuality};
    use std::{
        io::Write as _,
        sync::atomic::{AtomicBool, Ordering},
    };

    let fixture = tiled_fixture::GeneratedTiff::new(24_000, 16_000, 512, 6);
    let file = tempfile::Builder::new().suffix(".tiff").tempfile().unwrap();
    let mut head = vec![0; 64 << 10];
    fixture.read(0, &mut head);
    file.as_file().write_all(&head).unwrap();
    file.as_file().set_len(fixture.len()).unwrap();
    let mut policy = StillPolicy::default();
    policy.maximum_source_size = Some((2048.try_into().unwrap(), 2048.try_into().unwrap()));
    let mut registry = stills(policy.clone());
    let book = Book::open(file.path(), &mut Registry::default(), stills(policy)).unwrap();
    let page = book.page_decode(book.order().request(0).unwrap()).unwrap();
    let cancelled = Arc::new(AtomicBool::new(false));
    let budget = DecodeBudget::default();
    let preview = page
        .decode(
            &mut registry,
            DecodeQuality::Preview,
            budget,
            Arc::clone(&cancelled),
        )
        .unwrap();
    assert_eq!(preview.detail_size, (2048, 1365));
    assert_eq!(preview.display_size, (1365.0, 2048.0));
    assert_eq!(preview.orientation, 6);
    let regions = preview.regions.unwrap();
    assert_eq!(regions.size, (24_000, 16_000));
    assert!(regions.limits.workspace < 24 << 20);
    let decode = |registry: &mut _, budget| {
        page.decode_samples(registry, &regions, &[0, 2], &[1, 2], budget, &cancelled)
    };
    assert!(matches!(
        decode(
            &mut registry,
            DecodeBudget {
                scratch: 4 << 20,
                ..budget
            }
        ),
        Err(BookError::ScratchRequired(_))
    ));
    let frame = decode(&mut registry, budget).unwrap();
    let [r, g, b] = tiled_fixture::pixel_at(2, 2);
    assert_eq!(&frame.pixels[12..], &[r, g, b, 255]);
    cancelled.store(true, Ordering::Release);
    assert!(matches!(
        decode(&mut registry, budget),
        Err(BookError::Provider(ProviderError::Cancelled))
    ));
    cancelled.store(false, Ordering::Release);
    file.as_file().set_len(fixture.len() + 1).unwrap();
    assert!(matches!(
        decode(&mut registry, budget),
        Err(BookError::Changed)
    ));
}

/// The decoder revision of lt-png, `+rN` of its version, and the SHA-256 of
/// what it makes of the baseline PNG pages.
const PNG_DECODED: (&str, &str) = (
    "r1",
    "89901ab7b01cb82038b89d0363601a27f40310c209cd033701707e571e43037e",
);
/// The same for lt-image and the baseline's other pages.
const IMAGE_DECODED: (&str, &str) = (
    "r2",
    "5cc3cb14d88ec97da8e3b5c00676c7d5d4fb7855542d72b81202c73d8b61b3cc",
);

/// The revision part of a built-in provider's version.
fn revision(version: &str) -> &str {
    version.split_once('+').map_or("", |(_, revision)| revision)
}

#[test]
fn baseline_pixels_change_only_with_a_decoder_revision() {
    use sha2::{Digest as _, Sha256};

    let mut native = book(StillPolicy::default());
    let (mut png, mut image) = (Sha256::new(), Sha256::new());
    for index in 0..native.count() {
        let name = native.name(index).unwrap().into_owned();
        let digest = if name.ends_with(".png") {
            &mut png
        } else {
            &mut image
        };
        digest.update(name.as_bytes());
        let Ok(page) = native.decode(index) else {
            digest.update(b"failed");
            continue;
        };
        digest.update(format!("{:?}", page.frame.shape).as_bytes());
        // A JPEG's pixels follow the platform's SIMD, so they would differ
        // between CI lanes. Its size, orientation and colour do not.
        if !name.ends_with(".jpg") {
            digest.update(&page.frame.pixels);
        }
        digest.update([page.orientation]);
        digest.update(format!("{:?}", page.color).as_bytes());
        digest.update(page.icc_profile.as_deref().unwrap_or_default());
        digest.update(page.pixel_aspect.to_le_bytes());
    }
    for (version, reported, pinned, digest) in [
        (
            "lt_png::PngProvider::VERSION",
            lt_png::PngProvider::VERSION,
            PNG_DECODED,
            png,
        ),
        (
            "lt_image::ImageProvider::VERSION",
            lt_image::ImageProvider::VERSION,
            IMAGE_DECODED,
            image,
        ),
    ] {
        let digest: String = digest
            .finalize()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        assert_eq!(
            (revision(reported), digest.as_str()),
            pinned,
            "the baseline pages decode differently. Kept thumbnails and cached \
             decodes are keyed by {version}, so bump its `+rN` and record the \
             new revision and digest here"
        );
    }
}
