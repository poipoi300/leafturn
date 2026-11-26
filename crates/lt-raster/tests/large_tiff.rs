//! Large source acceptance against the real provider and the still scheduler.

#[path = "../../../fixtures/large-stills/tiled_tiff.rs"]
mod fixture;

use std::{
    sync::{
        Arc, Barrier,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    },
    time::Duration,
};

use lt_core::pyramid::{TileGrid, TileKey};
use lt_format_api::{
    ByteSource, DecodeRequest, DecodeTarget, ExpectedSize, FormatProvider, FrameBuf,
    OutputContract, ProviderError, ReadError,
};
use lt_raster::source::{RegionSprites, SpriteSource, TileRead, oriented_bgra};
use lt_sched::still::{
    Bytes, Demand, Device, Group, Limits, Scheduler, Subscriber, Subscription, Work,
};

use fixture::{GeneratedTiff, pixel_at};

#[path = "../../../fixtures/large-stills/allocation.rs"]
mod allocation;
use allocation::{LIVE, PEAK};

#[derive(Default)]
struct Meter {
    read: AtomicU64,
    calls: AtomicU64,
    largest: AtomicUsize,
}

struct Source {
    fixture: Arc<GeneratedTiff>,
    meter: Arc<Meter>,
    cancelled: Option<Arc<AtomicBool>>,
    barriers: Option<Arc<(Barrier, Barrier)>>,
}

impl ByteSource for Source {
    fn len(&self) -> Option<u64> {
        Some(self.fixture.len())
    }

    fn read_at(&self, offset: u64, bytes: &mut [u8]) -> Result<usize, ReadError> {
        // Pause after the directory, when the selected tile starts reading.
        if offset > 1 << 20
            && let Some(barriers) = &self.barriers
        {
            barriers.0.wait();
            barriers.1.wait();
        }
        if self
            .cancelled
            .as_ref()
            .is_some_and(|flag| flag.load(Ordering::Acquire))
        {
            return Err(ReadError::Cancelled);
        }
        let count = self.fixture.read(offset, bytes);
        self.meter.read.fetch_add(count as u64, Ordering::Relaxed);
        self.meter.calls.fetch_add(1, Ordering::Relaxed);
        self.meter.largest.fetch_max(bytes.len(), Ordering::Relaxed);
        Ok(count)
    }
}

#[test]
fn large_tiff_preview_and_tiles_use_bounded_source_reads() {
    let size = (24_000, 16_000);
    let fixture = Arc::new(GeneratedTiff::new(size.0, size.1, 512, 6));
    let meter = Arc::new(Meter::default());
    let source = |cancelled, barriers| Source {
        fixture: Arc::clone(&fixture),
        meter: Arc::clone(&meter),
        cancelled,
        barriers,
    };
    let baseline = LIVE.load(Ordering::Relaxed);
    PEAK.store(baseline, Ordering::Relaxed);
    let mut provider = lt_image::ImageProvider::reader();
    let mut preview_session = provider.open(Box::new(source(None, None))).unwrap();
    let description = preview_session.describe().unwrap();
    assert_eq!((description.width, description.height), size);
    assert_eq!(description.orientation, 6);
    assert!(!description.modes.full);
    let target = DecodeTarget::Scaled(1024);
    let mut sink =
        FrameBuf::new(OutputContract::for_request(&description, 0, target, 4 << 20).unwrap());
    preview_session
        .decode(&DecodeRequest { index: 0, target }, &mut sink)
        .unwrap();
    let frame = sink.finish().unwrap();
    // A cold raw preview is bounded by its read count (#105): 1024 × 683
    // would read 683 rows from each of 47 tile columns.
    assert_eq!((frame.shape.width, frame.shape.height), (256, 171));
    assert_eq!(
        &frame.pixels[..4],
        &[pixel_at(46, 46).as_slice(), &[255]].concat()
    );
    let preview = oriented_bgra(
        frame.shape.width,
        frame.shape.height,
        frame.pixels,
        description.orientation,
    );
    assert_eq!((preview.width(), preview.height()), (171, 256));
    let [r, g, b] = pixel_at(46, 46);
    assert_eq!(preview.pixel(170, 0), [b, g, r, 255]);
    assert!(meter.read.load(Ordering::Relaxed) < 12 << 20);
    assert!(meter.calls.load(Ordering::Relaxed) <= 8200);
    assert!(PEAK.load(Ordering::Relaxed) - baseline < 24 << 20);
    let workspace = preview_session.sampled_region_limits().unwrap().workspace;
    drop(preview_session);

    let make_sprites = |preview, barriers: Option<Arc<(Barrier, Barrier)>>| {
        let captured = source(None, barriers);
        RegionSprites::new(
            size,
            size,
            preview,
            6,
            TileRead {
                input: 8 << 20,
                scratch: workspace + (2 << 20),
                volume: 0,
                serial: false,
            },
            None,
            Box::new(move |xs, ys, cancelled| {
                let mut session = lt_image::ImageProvider::reader()
                    .open(Box::new(Source {
                        fixture: Arc::clone(&captured.fixture),
                        meter: Arc::clone(&captured.meter),
                        cancelled: Some(Arc::clone(cancelled)),
                        barriers: captured.barriers.clone(),
                    }))
                    .map_err(|error| error.to_string())?;
                let mut sink = FrameBuf::new(OutputContract {
                    size: ExpectedSize::Exact {
                        width: 512,
                        height: 512,
                    },
                    format: description.format,
                    alpha: description.alpha,
                    max_bytes: 1 << 20,
                });
                session
                    .decode_samples(xs, ys, &mut sink)
                    .map_err(|error| error.to_string())?;
                Ok(sink.finish().unwrap().pixels)
            }),
        )
    };
    let sprites = make_sprites(preview.clone(), None);
    assert_eq!(
        (sprites.pyramid().width(), sprites.pyramid().height()),
        (16_000, 24_000)
    );
    let left = TileKey {
        level: 0,
        col: 30,
        row: 46,
    };
    let edge = TileKey {
        col: 31,
        row: 47,
        ..left
    };
    let cancelled = Arc::new(AtomicBool::new(false));
    meter.read.store(0, Ordering::Relaxed);
    let last = sprites.decode_sprite(edge, &cancelled).unwrap();
    let near = sprites.decode_sprite(left, &cancelled).unwrap();
    assert!(meter.read.load(Ordering::Relaxed) < 2 << 20);
    assert!(meter.largest.load(Ordering::Relaxed) <= 16 << 10);
    let expected = |x: u32, y: u32| {
        let [r, g, b] = pixel_at(y, 15_999 - x);
        [b, g, r, 255]
    };
    assert_eq!(near.pixel(511, 511), expected(15_810, 23_970));
    assert_eq!(last.pixel(1, 1), near.pixel(511, 511));
    assert_eq!(last.pixel(0, 0), expected(15_809, 23_969));
    assert_eq!(last.pixel(190, 31), expected(15_999, 23_999));
    assert_eq!(last.pixel(511, 511), last.pixel(190, 31));

    let barriers = Arc::new((Barrier::new(2), Barrier::new(2)));
    let sprites = make_sprites(preview, Some(Arc::clone(&barriers)));
    let read = sprites.tile_read(edge).unwrap();
    let bytes = Bytes {
        input: read.input,
        scratch: read.scratch,
        output: TileGrid::DEFAULT.sprite_bytes(),
    };
    let mut scheduler: Scheduler<TileKey, Arc<RegionSprites>, ()> =
        Scheduler::new(Limits::low_memory());
    let subscriber = Subscriber { owner: 1, epoch: 0 };
    let demand = Demand {
        group: Group::VisibleRefinement,
        deadline: Duration::ZERO,
        earliest: Duration::ZERO,
        after: vec![],
        distance: 0,
    };
    scheduler.advance(subscriber);
    assert!(matches!(
        scheduler.subscribe(
            subscriber,
            edge,
            demand,
            Work {
                data: Arc::new(sprites),
                device: Device::Local(0),
                service: 0,
                cpu: 1,
                bytes,
            }
        ),
        Subscription::Waiting
    ));
    let attempt = scheduler.dispatch(Duration::ZERO).unwrap();
    std::thread::scope(|scope| {
        let result = scope.spawn(move || attempt.data.decode_sprite(edge, &attempt.cancelled));
        barriers.0.wait();
        scheduler.cancel(subscriber, &edge);
        assert_eq!(scheduler.charged_bytes(), bytes.total().unwrap());
        barriers.1.wait();
        assert_eq!(
            result.join().unwrap().err().unwrap(),
            ProviderError::Cancelled.to_string()
        );
    });
    scheduler.complete(attempt.attempt, Duration::ZERO, None);
    assert_eq!(scheduler.charged_bytes(), 0);
    assert!(PEAK.load(Ordering::Relaxed) - baseline < 24 << 20);

    let fixture = Arc::new(GeneratedTiff::with_compression(
        size.0, size.1, 512, 1, true,
    ));
    let meter = Arc::new(Meter::default());
    let read_meter = Arc::clone(&meter);
    let open = move |cancelled| {
        lt_image::ImageProvider::reader()
            .open(Box::new(Source {
                fixture: Arc::clone(&fixture),
                meter: Arc::clone(&read_meter),
                cancelled,
                barriers: None,
            }))
            .unwrap()
    };
    let mut session = open(None);
    let compressed = session.describe().unwrap();
    let limits = session.sampled_region_limits().unwrap();
    let mut sink =
        FrameBuf::new(OutputContract::for_request(&compressed, 0, target, 4 << 20).unwrap());
    session
        .decode(&DecodeRequest { index: 0, target }, &mut sink)
        .unwrap();
    let frame = sink.finish().unwrap();
    assert!(frame.shape.width < 32);
    let sprites = RegionSprites::new(
        size,
        size,
        oriented_bgra(frame.shape.width, frame.shape.height, frame.pixels, 1),
        1,
        TileRead {
            input: 8 << 20,
            scratch: limits.workspace + (2 << 20),
            volume: 0,
            serial: false,
        },
        limits.chunks,
        Box::new(move |xs, ys, cancelled| {
            let mut session = open(Some(Arc::clone(cancelled)));
            assert!(limits.chunks.unwrap().fits(xs, ys));
            assert!(
                xs.len() < 512 || ys.len() < 512,
                "intermediate zoom must thin its samples"
            );
            let mut sink = FrameBuf::new(OutputContract {
                size: ExpectedSize::Exact {
                    width: u32::try_from(xs.len()).unwrap(),
                    height: u32::try_from(ys.len()).unwrap(),
                },
                format: compressed.format,
                alpha: compressed.alpha,
                max_bytes: 1 << 20,
            });
            session
                .decode_samples(xs, ys, &mut sink)
                .map_err(|error| error.to_string())?;
            Ok(sink.finish().unwrap().pixels)
        }),
    );
    let key = TileKey {
        level: 4,
        col: 0,
        row: 0,
    };
    meter.read.store(0, Ordering::Relaxed);
    let tile = sprites.decode_sprite(key, &cancelled).unwrap();
    assert!(meter.read.load(Ordering::Relaxed) < 192 << 20);
    let [r, g, b] = pixel_at(8, 8);
    assert_eq!(tile.pixel(1, 1), [b, g, r, 255]);
    let [r, g, b] = pixel_at(8168, 8168);
    assert_eq!(tile.pixel(511, 511), [b, g, r, 255]);
    let [r, g, b] = pixel_at(8168, 40);
    assert_eq!(tile.pixel(511, 3), [b, g, r, 255]);
    let [r, g, b] = pixel_at(40, 8168);
    assert_eq!(tile.pixel(3, 511), [b, g, r, 255]);
}
