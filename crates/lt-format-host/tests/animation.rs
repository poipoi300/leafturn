//! Animated GIF, APNG and WebP fixtures play on a manual clock through the
//! installed providers (RFC 163).

use std::sync::Arc;
use std::time::Duration;

use lt_format_api::{
    Description, Disposal, FormatProvider as _, Frame as Decoded, MediaClass, PlayCount, Session,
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
