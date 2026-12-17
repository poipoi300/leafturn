//! Animated GIF, APNG and WebP fixtures play on a manual clock through the
//! installed providers (RFC 163).

use std::sync::Arc;
use std::time::Duration;

use lt_format_api::{
    Description, Disposal, FormatProvider as _, Frame as Decoded, MediaClass, PlayCount,
    ProviderError, Session,
};
use lt_format_host::animation::{
    AnimationSettings, Clock as _, Container, ManualClock, Playback, Player, Residency,
    decode_frame,
};
use lt_format_host::registry::{Executor, Registration, Registry};
use lt_format_host::source::MemorySource;
use lt_image::fixtures::{self, BLUE, CLEAR, Frame, GREEN, RED};
use lt_image::{AnimatedProvider, ImageProvider};

fn registry() -> Registry {
    let mut registry = Registry::default();
    for provider in [
        Box::new(AnimatedProvider::default()) as Box<dyn lt_format_api::FormatProvider>,
        Box::new(ImageProvider::reader()),
        Box::new(lt_png::PngProvider::reader()),
    ] {
        registry
            .register(Registration {
                provider,
                executor: Executor::Builtin,
                priority: 0,
            })
            .unwrap();
    }
    registry
}

fn open(
    registry: &mut Registry,
    name: &str,
    bytes: &[u8],
) -> (String, MediaClass, Box<dyn Session>) {
    let bytes: Arc<[u8]> = bytes.into();
    let (candidate, session) = registry
        .open(Some(name), || Box::new(MemorySource(Arc::clone(&bytes))))
        .unwrap();
    (candidate.id, candidate.probe.media, session)
}

/// Plays until the animation rests and records each change: the instant,
/// the frame and its pixels. Asserts that only due frames were decoded.
fn play(
    session: &mut dyn Session,
    description: &Description,
    playback: Playback,
) -> Vec<(u64, usize, Vec<u8>)> {
    let clock = ManualClock::default();
    let mut player = Player::new(description, playback, &clock);
    let mut seen = Vec::new();
    for _ in 0..64 {
        let (index, frame) = player
            .frame(|index| decode_frame(session, description, index, 64 << 20))
            .unwrap();
        let now = u64::try_from(clock.now().as_millis()).unwrap();
        seen.push((now, index, frame.pixels.clone()));
        let Some(next) = player.next_change() else {
            break;
        };
        clock.advance(next - clock.now());
    }
    assert_eq!(player.store().residency(), Residency::Indexed);
    let released: Vec<Decoded> = player.release();
    assert!(!released.is_empty() && player.store().resident_bytes() == 0);
    seen
}

fn canvases(width: u32, height: u32, frames: &[Frame]) -> Vec<Vec<u8>> {
    fixtures::expected(width, height, frames)
        .into_iter()
        .map(|canvas| canvas.concat())
        .collect()
}

fn frames() -> Vec<Frame> {
    vec![
        Frame::solid(0, 0, 4, 2, RED, 0),
        Frame::solid(2, 0, 2, 2, BLUE, 20).disposing(Disposal::Background),
        Frame::solid(0, 0, 2, 2, GREEN, 40).disposing(Disposal::Previous),
    ]
}

#[test]
fn each_container_plays_its_frames_on_time_and_stops_after_its_plays() {
    let gif = fixtures::gif(4, 2, &frames(), Some(1));
    let apng = fixtures::apng(4, 2, &frames(), 2, None);
    let webp = fixtures::webp(4, 2, &frames(), 2);
    let expected = canvases(4, 2, &frames());
    for (name, bytes) in [("a.gif", gif), ("a.png", apng), ("a.webp", webp)] {
        let mut registry = registry();
        let (id, media, mut session) = open(&mut registry, name, &bytes);
        assert_eq!(
            (id.as_str(), media),
            (AnimatedProvider::ID, MediaClass::AnimatedRaster),
            "{name}"
        );
        let description = session.describe().unwrap().checked().unwrap();
        assert_eq!(description.plays, PlayCount::Times(2), "{name}");
        let container = Container::sniff(&bytes);
        let playback = Playback::initial(AnimationSettings::default(), container, false);
        let seen = play(&mut *session, &description, playback);
        // The declared 0 ms frame shows for 100 ms; two plays, then rest.
        let times: Vec<_> = seen.iter().map(|(at, index, _)| (*at, *index)).collect();
        assert_eq!(
            times,
            [(0, 0), (100, 1), (120, 2), (160, 0), (260, 1), (280, 2)],
            "{name}"
        );
        for (at, index, pixels) in &seen {
            assert_eq!(pixels, &expected[*index], "{name} at {at} ms");
        }
    }
}

#[test]
fn a_disabled_container_or_reduced_motion_shows_frame_zero_without_a_timer() {
    let gif = fixtures::gif(4, 2, &frames(), Some(0));
    let mut registry = registry();
    let (_, _, mut session) = open(&mut registry, "a.gif", &gif);
    let description = session.describe().unwrap();
    let settings = AnimationSettings {
        gif: false,
        ..AnimationSettings::default()
    };
    for playback in [
        Playback::initial(settings, Container::sniff(&gif), false),
        Playback::initial(AnimationSettings::default(), Container::sniff(&gif), true),
    ] {
        let seen = play(&mut *session, &description, playback);
        assert_eq!(seen.len(), 1, "{playback:?} never changes frame");
        assert_eq!(seen[0].2, canvases(4, 2, &frames())[0]);
    }
}

#[test]
fn stills_and_excluded_extensions_fall_back_to_the_still_providers() {
    let mut registry = registry();
    let still_gif = fixtures::gif(2, 2, &[Frame::solid(0, 0, 2, 2, RED, 0)], None);
    let (id, _, mut session) = open(&mut registry, "one.gif", &still_gif);
    assert_eq!(id, ImageProvider::ID);
    assert!(!session.describe().unwrap().is_animated());
    let mut still_png = Vec::new();
    image::RgbaImage::from_pixel(2, 2, image::Rgba(CLEAR))
        .write_to(
            &mut std::io::Cursor::new(&mut still_png),
            image::ImageFormat::Png,
        )
        .unwrap();
    let png_id = lt_png::PngProvider::reader().info().id.clone();
    assert_eq!(open(&mut registry, "still.png", &still_png).0, png_id);
    registry.still_policy.exclude_extension("gif");
    let animated = fixtures::gif(4, 2, &frames(), None);
    let candidates = registry.candidates(&animated, Some("a.gif"));
    assert!(
        candidates.is_empty(),
        "an excluded extension excludes its animations"
    );
    let (id, _, _) = open(&mut registry, "a.webp", &fixtures::webp(4, 2, &frames(), 0));
    assert_eq!(id, AnimatedProvider::ID);
}

#[test]
fn a_long_animation_rings_and_releases_its_frames_on_navigation() {
    // 70 frames are past the indexed limit, so the player keeps a ring.
    let long: Vec<Frame> = (0..70)
        .map(|index| Frame::solid(0, 0, 2, 2, if index % 2 == 0 { RED } else { BLUE }, 20))
        .collect();
    let gif = fixtures::gif(2, 2, &long, Some(0));
    let mut registry = registry();
    let (_, _, mut session) = open(&mut registry, "long.gif", &gif);
    let description = session.describe().unwrap();
    let clock = ManualClock::default();
    let mut player = Player::new(&description, Playback::Playing, &clock);
    assert_eq!(player.store().residency(), Residency::Ring);
    let mut released = 0;
    for step in 0..140 {
        let (index, frame) = player
            .frame(|index| decode_frame(&mut *session, &description, index, 64 << 20))
            .unwrap();
        assert_eq!(index, step % 70);
        assert_eq!(
            &frame.pixels[..4],
            if index % 2 == 0 { &RED } else { &BLUE }
        );
        assert!(player.store().len() <= 3);
        released += player.take_released().len();
        clock.advance(Duration::from_millis(20));
    }
    assert!(released > 130);
    // Navigating away drops every resident frame.
    assert_eq!(player.release().len(), 3);
    assert_eq!(player.store().resident_bytes(), 0);
}

/// The reader's still registry, which shows frame 0 of an animation.
fn stills() -> Registry {
    let mut registry = Registry::default();
    for provider in [
        Box::new(ImageProvider::reader()) as Box<dyn lt_format_api::FormatProvider>,
        Box::new(lt_png::PngProvider::reader()),
    ] {
        registry
            .register(Registration {
                provider,
                executor: Executor::Builtin,
                priority: 0,
            })
            .unwrap();
    }
    registry
}

#[test]
fn a_book_page_shows_it_animates_and_opens_one_session_to_play() {
    use std::sync::atomic::AtomicBool;

    use lt_format_host::book::{Book, BookError, DecodeBudget, DecodeQuality, PageAnimation};

    let folder = tempfile::tempdir().unwrap();
    let pages = [
        (
            "1.gif",
            fixtures::gif(4, 2, &frames(), Some(1)),
            Some(Container::Gif),
        ),
        (
            "2.png",
            fixtures::apng(4, 2, &frames(), 2, None),
            Some(Container::Png),
        ),
        (
            "3.webp",
            fixtures::webp(4, 2, &frames(), 2),
            Some(Container::Webp),
        ),
        // One frame and no loop: a still, whichever provider reads it.
        ("4.gif", fixtures::gif(4, 2, &frames()[..1], None), None),
    ];
    for (name, bytes, _) in &pages {
        std::fs::write(folder.path().join(name), bytes).unwrap();
    }
    let book = Book::open(folder.path(), &mut Registry::default(), stills()).unwrap();
    let expected = canvases(4, 2, &frames());
    let cancelled = Arc::new(AtomicBool::new(false));
    for (index, (name, _, container)) in pages.iter().enumerate() {
        let page = book
            .page_decode(book.order().request(index).unwrap())
            .unwrap();
        assert_eq!(page.name(), *name);
        let still = page
            .decode(
                &mut stills(),
                DecodeQuality::Preview,
                DecodeBudget::default(),
                Arc::clone(&cancelled),
            )
            .unwrap();
        assert_eq!(
            still.animation,
            container.map(|container| PageAnimation { container }),
            "{name}"
        );
        assert!(!still.vector, "{name}");
        let played = page
            .open_animation(&mut registry(), DecodeBudget::default(), &cancelled)
            .and_then(|mut opened| {
                let description = &opened.description;
                let frames = (0..description.frames.len())
                    .map(|index| decode_frame(&mut *opened.session, description, index, 64 << 20))
                    .collect::<Result<Vec<_>, _>>()?;
                Ok((opened.container, frames))
            });
        match container {
            Some(container) => {
                let (sniffed, frames) = played.unwrap();
                assert_eq!(sniffed, *container, "{name}");
                let pixels: Vec<_> = frames.into_iter().map(|frame| frame.pixels).collect();
                assert_eq!(pixels, expected, "{name}");
            }
            None => assert!(
                matches!(played, Err(BookError::Provider(ProviderError::Unsupported))),
                "{name}"
            ),
        }
    }
    // A session larger than the scratch it is lent is refused before it plays.
    let page = book.page_decode(book.order().request(0).unwrap()).unwrap();
    let starved = DecodeBudget {
        scratch: 0,
        ..DecodeBudget::default()
    };
    let refused = page.open_animation(&mut registry(), starved, &cancelled);
    assert!(
        matches!(refused, Err(BookError::ScratchRequired(bytes)) if bytes > 0),
        "{refused:?}"
    );
    // A cancelled page plays nothing.
    let stopped = Arc::new(AtomicBool::new(true));
    let cancel = page.open_animation(&mut registry(), DecodeBudget::default(), &stopped);
    assert!(cancel.is_err());
}

#[test]
fn animations_with_control_data_beyond_the_probe_head_still_play() {
    use std::sync::atomic::AtomicBool;

    use lt_format_api::MAX_PROBE_HEAD;
    use lt_format_host::book::{Book, DecodeBudget, DecodeQuality, PageAnimation};

    let mut first = Frame::solid(0, 0, 512, 512, RED, 40);
    let mut noise = 1_u32;
    for pixel in &mut first.pixels {
        noise = noise.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        pixel[0] = noise.to_be_bytes()[0] % 255;
    }
    let single = fixtures::gif(512, 512, std::slice::from_ref(&first), None);
    assert!(single.len() > MAX_PROBE_HEAD);
    let gif = fixtures::gif(
        512,
        512,
        &[first, Frame::solid(0, 0, 1, 1, GREEN, 60)],
        None,
    );
    assert_eq!(&gif[..MAX_PROBE_HEAD], &single[..MAX_PROBE_HEAD]);

    let mut apng = fixtures::apng(4, 2, &frames(), 1, None);
    // Valid tEXt before acTL. The CRC covers "tEXt", the keyword and its text.
    let mut text = b"\0\x01\0\x08tEXtpadding\0".to_vec();
    text.extend(std::iter::repeat_n(b'a', 65_536));
    text.extend(0x21c0_8551_u32.to_be_bytes());
    apng.splice(33..33, text);

    let folder = tempfile::tempdir().unwrap();
    let pages = [
        ("1.gif", gif, Container::Gif),
        ("2.png", apng, Container::Png),
    ];
    for (name, bytes, _) in &pages {
        std::fs::write(folder.path().join(name), bytes).unwrap();
    }
    let book = Book::open(folder.path(), &mut Registry::default(), stills()).unwrap();
    let cancelled = Arc::new(AtomicBool::new(false));
    for (index, (name, _, container)) in pages.iter().enumerate() {
        let page = book
            .page_decode(book.order().request(index).unwrap())
            .unwrap();
        let still = page
            .decode(
                &mut stills(),
                DecodeQuality::Preview,
                DecodeBudget::default(),
                Arc::clone(&cancelled),
            )
            .unwrap();
        assert_eq!(
            still.animation,
            Some(PageAnimation {
                container: *container
            }),
            "{name}"
        );
        let mut opened = page
            .open_animation(&mut registry(), DecodeBudget::default(), &cancelled)
            .unwrap();
        assert_eq!(opened.description.plays, PlayCount::Times(1));
        let frame = decode_frame(&mut *opened.session, &opened.description, 1, 64 << 20).unwrap();
        let second_pixel = if *container == Container::Gif { 0 } else { 8 };
        assert_eq!(
            &frame.pixels[second_pixel..second_pixel + 4],
            if *container == Container::Gif {
                &GREEN
            } else {
                &BLUE
            }
        );
    }
}

#[test]
fn a_vector_page_rerenders_sharply_at_larger_scale_and_keeps_intrinsic_size() {
    use std::sync::atomic::AtomicBool;

    use lt_format_host::book::{Book, DecodeBudget, DecodeQuality};

    let folder = tempfile::tempdir().unwrap();
    // A vertical color boundary stays sharp at the requested edge.
    let svg =
        br##"<svg xmlns="http://www.w3.org/2000/svg" width="64" height="32" viewBox="0 0 64 32">
        <rect width="32" height="32" fill="#ff0000"/>
        <rect x="32" width="32" height="32" fill="#0000ff"/>
    </svg>"##;
    std::fs::write(folder.path().join("1.svg"), svg).unwrap();
    let svg_registry = || {
        let mut reg = Registry::default();
        reg.register(Registration {
            provider: Box::new(lt_image::SvgProvider::default()),
            executor: Executor::Builtin,
            priority: 0,
        })
        .unwrap();
        reg
    };
    let book = Book::open(folder.path(), &mut Registry::default(), svg_registry()).unwrap();
    let page = book.page_decode(book.order().request(0).unwrap()).unwrap();
    let cancelled = Arc::new(AtomicBool::new(false));
    let mut still_reg = svg_registry();
    let native = page
        .decode(
            &mut still_reg,
            DecodeQuality::Detail,
            DecodeBudget::default(),
            Arc::clone(&cancelled),
        )
        .unwrap();
    assert!(native.vector);
    assert_eq!(
        (native.frame.shape.width, native.frame.shape.height),
        (64, 32)
    );
    assert_eq!(native.detail_size, (64, 32));
    assert_eq!(native.display_size, (64.0, 32.0));

    let zoomed = page
        .decode(
            &mut still_reg,
            DecodeQuality::Scaled(512),
            DecodeBudget::default(),
            Arc::clone(&cancelled),
        )
        .unwrap();
    assert!(zoomed.vector);
    assert_eq!(
        (zoomed.frame.shape.width, zoomed.frame.shape.height),
        (512, 256)
    );
    // Intrinsic layout stays 64x32 so zooming does not shift the page.
    assert_eq!(zoomed.detail_size, (64, 32));
    assert_eq!(zoomed.display_size, (64.0, 32.0));
    assert_eq!(&zoomed.frame.pixels[255 * 4..256 * 4], &RED);
    assert_eq!(&zoomed.frame.pixels[256 * 4..257 * 4], &BLUE);

    // A request beyond the frame budget clamps cleanly rather than failing.
    let capped = page
        .decode(
            &mut still_reg,
            DecodeQuality::Scaled(32_000),
            DecodeBudget {
                frame: 1 << 20,
                ..DecodeBudget::default()
            },
            cancelled,
        )
        .unwrap();
    let cap_bytes = u64::from(capped.frame.shape.width) * u64::from(capped.frame.shape.height) * 4;
    assert!(cap_bytes <= (1 << 20));
    assert!(capped.frame.shape.width > 64);
}
