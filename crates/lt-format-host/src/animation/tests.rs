use std::cell::Cell;
use std::sync::Arc;

use lt_format_api::{AlphaMode, Blend, DecodeModes, Disposal, FrameShape, FrameSink, PixelFormat};

use super::*;

fn timing(delay_ms: u32) -> FrameTiming {
    FrameTiming {
        delay_ms,
        disposal: Disposal::None,
        blend: Blend::Over,
    }
}

fn ms(value: u64) -> Duration {
    Duration::from_millis(value)
}

fn description(delays: &[u32], plays: PlayCount) -> Description {
    Description {
        width: 2,
        height: 2,
        format: PixelFormat::Rgba8,
        alpha: AlphaMode::Straight,
        frames: delays.iter().copied().map(timing).collect(),
        plays,
        page_count: 0,
        orientation: 0,
        icc_profile: None,
        color: lt_format_api::ColorInfo::default(),
        modes: DecodeModes {
            full: true,
            ..DecodeModes::default()
        },
        vector: false,
        peak_working_set: 0,
    }
}

fn solid(index: usize) -> Frame {
    Frame {
        shape: FrameShape {
            width: 2,
            height: 2,
            format: PixelFormat::Rgba8,
            alpha: AlphaMode::Straight,
        },
        pixels: vec![u8::try_from(index % 256).unwrap(); 16],
    }
}

/// Follows every change from `start` and lists (instant, frame) pairs.
fn changes(timeline: &Timeline, start: u64) -> Vec<(u64, usize)> {
    let mut now = ms(start);
    let mut seen = vec![(start, timeline.frame(now))];
    while let Some(next) = timeline.next_change(now) {
        now = next;
        seen.push((millis(now), timeline.frame(now)));
    }
    seen
}

#[test]
fn delays_at_or_below_ten_milliseconds_play_for_a_tenth_of_a_second() {
    assert_eq!(display_delay(0), ms(100));
    assert_eq!(display_delay(10), ms(100));
    assert_eq!(display_delay(11), ms(11));
    assert_eq!(display_delay(20), ms(20));
    assert_eq!(display_delay(65_535), ms(65_535));
}

#[test]
fn a_finite_animation_plays_its_count_then_rests_on_its_last_frame() {
    let frames = [timing(100), timing(50), timing(200)];
    let timeline = Timeline::new(&frames, PlayCount::Times(2), Playback::Playing, ms(1000));
    assert_eq!(
        changes(&timeline, 1000),
        [
            (1000, 0),
            (1100, 1),
            (1150, 2),
            (1350, 0),
            (1450, 1),
            (1500, 2)
        ]
    );
    assert_eq!(timeline.frame(ms(1099)), 0);
    assert_eq!(timeline.frame(ms(1349)), 2);
    // At rest once the last play reaches its last frame, not when that
    // frame's delay ends: nothing changes in between.
    assert!(!timeline.is_finished(ms(1499)));
    assert_eq!(timeline.next_change(ms(1499)), Some(ms(1500)));
    assert!(timeline.is_finished(ms(1500)));
    assert_eq!(timeline.next_change(ms(1500)), None);
    assert_eq!(
        (timeline.frame(ms(99_999)), timeline.next_change(ms(99_999))),
        (2, None)
    );
    assert_eq!(
        timeline.frame(ms(0)),
        0,
        "before the start is the first frame"
    );
    assert_eq!(timeline.frame_count(), 3);
    assert_eq!(timeline.playback(), Playback::Playing);
}

#[test]
fn a_clock_near_its_end_saturates_instead_of_overflowing() {
    let frames = [timing(20), timing(30)];
    let end = ms(u64::MAX - 10);
    let forever = Timeline::new(&frames, PlayCount::Forever, Playback::Playing, ms(0));
    assert_eq!(forever.next_change(end), Some(ms(u64::MAX)));
    assert_eq!(forever.upcoming(0, end, 3), [0, 1]);
    let twice = Timeline::new(&frames, PlayCount::Times(2), Playback::Playing, ms(0));
    assert_eq!(twice.next_change(end), None);
    assert_eq!(twice.upcoming(1, end, 3), [1]);
}

#[test]
fn a_forever_animation_wraps_with_the_display_norm_applied() {
    let timeline = Timeline::new(
        &[timing(0), timing(10)],
        PlayCount::Forever,
        Playback::Playing,
        ms(0),
    );
    assert_eq!(timeline.frame(ms(99)), 0);
    assert_eq!(timeline.frame(ms(100)), 1);
    assert_eq!(timeline.frame(ms(200)), 0);
    assert_eq!(timeline.next_change(ms(150)), Some(ms(200)));
    assert_eq!(timeline.next_change(ms(1_000_050)), Some(ms(1_000_100)));
    assert!(!timeline.is_finished(ms(u64::MAX / 2)));
}

#[test]
fn pausing_holds_the_frame_and_playing_resumes_where_it_paused() {
    let frames = [timing(100), timing(50), timing(200)];
    let mut timeline = Timeline::new(&frames, PlayCount::ONCE, Playback::Playing, ms(0));
    timeline.pause(ms(120));
    assert_eq!(timeline.playback(), Playback::Paused);
    assert_eq!(
        (timeline.frame(ms(10_000)), timeline.next_change(ms(10_000))),
        (1, None)
    );
    timeline.play(ms(10_000));
    assert_eq!(timeline.next_change(ms(10_000)), Some(ms(10_030)));
    assert_eq!(timeline.frame(ms(10_030)), 2);
    timeline.toggle(ms(10_010));
    assert_eq!(timeline.playback(), Playback::Paused);
    timeline.pause(ms(10_200));
    assert_eq!(
        timeline.frame(ms(20_000)),
        1,
        "pausing twice holds the first pause"
    );
    timeline.toggle(ms(20_000));
    assert_eq!(timeline.playback(), Playback::Playing);
    assert!(timeline.is_finished(ms(30_000)));
    timeline.pause(ms(30_000));
    assert_eq!(
        timeline.frame(ms(30_000)),
        2,
        "a finished pause rests on the last frame"
    );
    timeline.play(ms(40_000));
    assert_eq!(
        timeline.frame(ms(40_000)),
        0,
        "playing a finished animation starts over"
    );
}

#[test]
fn settings_and_reduced_motion_decide_how_a_page_starts() {
    let on = AnimationSettings::default();
    let gif_off = AnimationSettings { gif: false, ..on };
    assert_eq!(
        Playback::initial(on, Container::Gif, false),
        Playback::Playing
    );
    assert_eq!(
        Playback::initial(gif_off, Container::Gif, false),
        Playback::Still
    );
    assert_eq!(
        Playback::initial(on, Container::Gif, true),
        Playback::Paused
    );
    assert_eq!(
        Playback::initial(gif_off, Container::Gif, true),
        Playback::Still
    );
    assert_eq!(
        Playback::initial(gif_off, Container::Png, false),
        Playback::Playing
    );
    let png_off = AnimationSettings { png: false, ..on };
    let webp_off = AnimationSettings { webp: false, ..on };
    assert!(!png_off.allows(Container::Png) && !webp_off.allows(Container::Webp));
    let all_off = AnimationSettings {
        gif: false,
        png: false,
        webp: false,
    };
    assert!(
        all_off.allows(Container::Other),
        "no setting names other containers"
    );
    assert_eq!(Container::sniff(b"GIF87a..."), Container::Gif);
    assert_eq!(Container::sniff(b"GIF89a..."), Container::Gif);
    assert_eq!(Container::sniff(b"\x89PNG\r\n\x1a\n...."), Container::Png);
    assert_eq!(Container::sniff(b"RIFF\0\0\0\0WEBPVP8X"), Container::Webp);
    assert_eq!(Container::sniff(b"RIFF\0\0\0\0AVI "), Container::Other);
    assert_eq!(Container::sniff(b"RIFF"), Container::Other);

    let frames = [timing(100), timing(100)];
    let mut still = Timeline::new(&frames, PlayCount::Forever, Playback::Still, ms(0));
    still.play(ms(5));
    still.toggle(ms(5));
    assert_eq!(
        (
            still.playback(),
            still.frame(ms(500)),
            still.next_change(ms(500))
        ),
        (Playback::Still, 0, None)
    );
    let mut paused = Timeline::new(&frames, PlayCount::Forever, Playback::Paused, ms(0));
    assert_eq!(
        (paused.frame(ms(500)), paused.next_change(ms(500))),
        (0, None)
    );
    paused.play(ms(500));
    assert_eq!(
        paused.next_change(ms(500)),
        Some(ms(600)),
        "playing overrides reduced motion"
    );
    let single = Timeline::new(&frames[..1], PlayCount::Forever, Playback::Playing, ms(0));
    assert_eq!(
        single.playback(),
        Playback::Still,
        "one frame never animates"
    );
    assert_eq!(single.frame_count(), 1);
    let empty = Timeline::new(&[], PlayCount::ONCE, Playback::Playing, ms(0));
    assert_eq!((empty.frame_count(), empty.frame(ms(9))), (1, 0));
}

#[test]
fn short_animations_are_indexed_and_long_or_large_ones_ring() {
    assert_eq!(Residency::plan(INDEXED_FRAMES, 1 << 20), Residency::Indexed);
    assert_eq!(Residency::plan(INDEXED_FRAMES + 1, 1), Residency::Ring);
    assert_eq!(Residency::plan(2, 33 << 20), Residency::Ring);
    assert_eq!(Residency::plan(usize::MAX, u64::MAX), Residency::Ring);
}

#[test]
fn an_indexed_player_decodes_each_frame_once_and_keeps_every_frame() {
    let clock = ManualClock::default();
    let description = description(&[100, 100, 100], PlayCount::ONCE);
    let mut player = Player::new(&description, Playback::Playing, &clock);
    assert_eq!(player.store().residency(), Residency::Indexed);
    let decoded = Cell::new(Vec::new());
    let mut decode = |index| {
        let mut seen = decoded.take();
        seen.push(index);
        decoded.set(seen);
        Ok::<_, ProviderError>(solid(index))
    };
    let mut shown = Vec::new();
    for _ in 0..5 {
        let (index, frame) = player.frame(&mut decode).unwrap();
        assert_eq!(frame.pixels[0], u8::try_from(index).unwrap());
        shown.push(index);
        clock.advance(ms(100));
    }
    assert_eq!(
        shown,
        [0, 1, 2, 2, 2],
        "one play, then the last frame rests"
    );
    assert_eq!(
        decoded.take(),
        [0, 1, 2],
        "the next frame decodes ahead, once"
    );
    assert_eq!(
        (player.store().len(), player.store().resident_bytes()),
        (3, 48)
    );
    assert!(player.take_released().is_empty());
    assert_eq!(player.next_change(), None);
    player.play();
    assert_eq!(
        player.frame(&mut decode).unwrap().0,
        0,
        "replays from resident frames"
    );
    assert!(decoded.take().is_empty());
    let released = player.release();
    assert_eq!(released.len(), 3);
    assert!(player.store().is_empty());
    assert_eq!(player.store().resident_bytes(), 0);
}

#[test]
fn a_ring_player_keeps_its_slots_and_hands_back_evicted_frames() {
    let clock = ManualClock::default();
    let delays = [20; INDEXED_FRAMES + 6];
    let description = description(&delays, PlayCount::Forever);
    let mut player = Player::new(&description, Playback::Playing, &clock);
    assert_eq!(player.store().residency(), Residency::Ring);
    let decodes = Cell::new(0);
    let mut returned = 0;
    for step in 0..delays.len() + 2 {
        let (index, _) = player
            .frame(|index| {
                decodes.set(decodes.get() + 1);
                Ok::<_, ProviderError>(solid(index))
            })
            .unwrap();
        assert_eq!(index, step % delays.len());
        assert!(player.store().len() <= RING_SLOTS);
        assert!(player.store().resident_bytes() <= RING_SLOTS as u64 * 16);
        returned += player.take_released().len();
        clock.advance(ms(20));
    }
    // Every frame once, the two after the start again when the loop wraps,
    // and two decoded ahead of the last step.
    assert_eq!(decodes.get(), delays.len() + 4);
    assert_eq!(returned + player.store().len(), decodes.get());
    assert_eq!(player.release().len(), RING_SLOTS);
    assert_eq!(player.store().resident_bytes(), 0);
}

#[test]
fn still_and_reduced_motion_players_request_frame_zero_without_a_timer() {
    let clock = ManualClock::default();
    let description = description(&[50, 50, 50], PlayCount::Forever);
    let mut still = Player::new(&description, Playback::Still, &clock);
    let mut paused = Player::new(&description, Playback::Paused, &clock);
    for _ in 0..3 {
        for player in [&mut still, &mut paused] {
            let (index, _) = player
                .frame(|index| {
                    assert_eq!(index, 0, "only frame 0 is requested");
                    Ok::<_, ProviderError>(solid(index))
                })
                .unwrap();
            assert_eq!(index, 0);
            assert_eq!(player.next_change(), None, "no timer to schedule");
        }
        clock.advance(ms(500));
    }
    still.play();
    assert_eq!(still.next_change(), None, "the settings outrank a play");
    paused.play();
    assert_eq!(paused.next_change(), Some(clock.now() + ms(50)));
    paused.toggle();
    assert_eq!(paused.timeline().playback(), Playback::Paused);
    paused.pause();
    assert_eq!(paused.timeline().playback(), Playback::Paused);
}

#[test]
fn a_failed_lookahead_still_shows_the_frame_due_and_fails_only_when_due() {
    let clock = ManualClock::default();
    let description = description(&[50, 50, 50], PlayCount::Forever);
    let mut player = Player::new(&description, Playback::Paused, &clock);
    player
        .frame(|index| Ok::<_, ProviderError>(solid(index)))
        .unwrap();
    player.play();
    let truncated = |index| {
        if index == 2 {
            Err(ProviderError::Truncated)
        } else {
            Ok(solid(index))
        }
    };
    clock.advance(ms(50));
    let (index, frame) = player.frame(truncated).unwrap();
    assert_eq!((index, frame), (1, &solid(1)));
    assert!(player.store().get(0).is_some() && player.store().get(2).is_none());
    assert!(player.take_released().is_empty());
    assert_eq!(player.next_change(), Some(ms(100)));
    // Due, frame 2 fails; frame 1 stays on screen and nothing is owed
    // until frame 0 comes round.
    clock.advance(ms(50));
    assert_eq!(
        player.frame(truncated).map(|(index, _)| index),
        Err(ProviderError::Truncated)
    );
    assert!(player.store().get(0).is_some() && player.store().get(1).is_some());
    assert!(player.take_released().is_empty());
    assert_eq!(player.next_change(), Some(ms(150)));
    clock.advance(ms(50));
    assert_eq!(player.frame(truncated).unwrap().0, 0);
}

#[test]
fn a_failed_lookahead_never_grows_a_ring_past_its_slots() {
    let clock = ManualClock::default();
    let delays = [20; INDEXED_FRAMES + 6];
    let description = description(&delays, PlayCount::Forever);
    let mut player = Player::new(&description, Playback::Playing, &clock);
    assert_eq!(player.store().residency(), Residency::Ring);
    player
        .frame(|index| Ok::<_, ProviderError>(solid(index)))
        .unwrap();
    assert_eq!(player.store().len(), RING_SLOTS);
    // Three frames on, none resident is wanted and the last lookahead fails.
    clock.advance(ms(60));
    let mut decoded = Vec::new();
    for _ in 0..3 {
        let (index, _) = player
            .frame(|index| {
                decoded.push(index);
                if index == 5 {
                    Err(ProviderError::Truncated)
                } else {
                    Ok(solid(index))
                }
            })
            .unwrap();
        assert_eq!(index, 3);
        assert!(
            player.store().len() <= RING_SLOTS,
            "{} frames resident",
            player.store().len()
        );
        assert!(player.store().resident_bytes() <= RING_SLOTS as u64 * 16);
    }
    // Frames 3 and 4 decode once; only the failed one is tried again.
    assert_eq!(decoded, [3, 4, 5, 5, 5]);
    let dropped: Vec<_> = player.take_released();
    assert_eq!(dropped, [solid(0), solid(1), solid(2)]);
}

#[test]
fn a_last_play_looks_ahead_to_its_end_and_not_round_to_frame_zero() {
    let delays = [20; INDEXED_FRAMES + 6];
    let frames: Vec<_> = delays.iter().map(|&delay| timing(delay)).collect();
    let last = frames.len() - 1;
    let once = Timeline::new(&frames, PlayCount::Times(1), Playback::Playing, ms(0));
    let at = ms(20 * (last as u64 - 1));
    assert_eq!(once.frame(at), last - 1);
    assert_eq!(once.upcoming(last - 1, at, 3), [last - 1, last]);
    let forever = Timeline::new(&frames, PlayCount::Forever, Playback::Playing, ms(0));
    assert_eq!(forever.upcoming(last - 1, at, 3), [last - 1, last, 0]);
}

#[test]
fn a_frame_that_comes_due_during_a_slow_decode_is_due_at_once() {
    let clock = ManualClock::default();
    let description = description(&[50, 50, 50], PlayCount::Times(1));
    let mut player = Player::new(&description, Playback::Playing, &clock);
    player
        .frame(|index| Ok::<_, ProviderError>(solid(index)))
        .unwrap();
    clock.advance(ms(50));
    // Frame 1 is due; decoding its lookahead takes until the last frame is.
    let (index, _) = player
        .frame(|index| {
            clock.advance(ms(60));
            Ok::<_, ProviderError>(solid(index))
        })
        .unwrap();
    assert_eq!(index, 1);
    assert_eq!(player.timeline().frame(clock.now()), 2);
    assert_eq!(player.next_change(), Some(clock.now()), "update at once");
    let (index, _) = player
        .frame(|index| Ok::<_, ProviderError>(solid(index)))
        .unwrap();
    assert_eq!(index, 2);
    assert_eq!(player.next_change(), None, "the animation rests");
}

#[test]
fn stores_account_for_replaced_frames_and_shared_ones() {
    let mut store = FrameStore::new(Residency::Ring);
    assert!(store.insert(0, Arc::new(solid(0))).is_none());
    assert!(store.insert(0, Arc::new(solid(1))).is_some());
    assert_eq!(store.resident_bytes(), 16);
    assert_eq!(store.retain(&[1]).len(), 1);
    assert_eq!(store.resident_bytes(), 0);
    let clock = SystemClock::default();
    let first = clock.now();
    assert!(clock.now() >= first);
}

struct Painted(u8);

impl Session for Painted {
    fn describe(&mut self) -> Result<Description, ProviderError> {
        Ok(description(&[10, 10], PlayCount::Forever))
    }

    fn decode(
        &mut self,
        request: &DecodeRequest,
        sink: &mut dyn FrameSink,
    ) -> Result<(), ProviderError> {
        sink.reserve(FrameShape {
            width: 2,
            height: 2,
            format: PixelFormat::Rgba8,
            alpha: AlphaMode::Straight,
        })?;
        sink.write_rows(0, &[self.0 + u8::try_from(request.index).unwrap(); 16])?;
        sink.commit()
    }
}

#[test]
fn frames_decode_against_their_description() {
    let mut session = Painted(7);
    let description = session.describe().unwrap();
    let frame = decode_frame(&mut session, &description, 1, 16).unwrap();
    assert_eq!(frame.pixels, [8; 16]);
    assert!(matches!(
        decode_frame(&mut session, &description, 2, 16),
        Err(ProviderError::OutputRejected(_))
    ));
    assert!(matches!(
        decode_frame(&mut session, &description, usize::MAX, 16),
        Err(ProviderError::OutputRejected(_))
    ));
    assert_eq!(
        decode_frame(&mut session, &description, 0, 15),
        Err(ProviderError::LimitExceeded(
            lt_format_api::Limit::OutputBytes
        ))
    );
}

#[test]
fn a_failed_catch_up_or_a_pause_owes_no_update() {
    let clock = ManualClock::default();
    let description = description(&[50, 50, 50], PlayCount::Times(1));
    let decode = |index| Ok::<_, ProviderError>(solid(index));
    // The last frame comes due and fails to decode: nothing is due again.
    let mut player = Player::new(&description, Playback::Playing, &clock);
    player.frame(decode).unwrap();
    clock.advance(ms(150));
    let failed = player.frame(|index| {
        if index == 2 {
            Err(ProviderError::Truncated)
        } else {
            Ok(solid(index))
        }
    });
    assert!(failed.is_err());
    assert_eq!(player.next_change(), None, "no timer spins on the failure");
    // A pause at a frame boundary, or a toggle into one, holds the frame.
    for toggle in [false, true] {
        let mut player = Player::new(&description, Playback::Playing, &clock);
        player.frame(decode).unwrap();
        clock.advance(ms(50));
        if toggle {
            player.toggle();
        } else {
            player.pause();
        }
        assert_eq!(player.next_change(), None, "toggle {toggle}");
        player.toggle();
        assert_eq!(player.timeline().playback(), Playback::Playing);
    }
}

#[test]
fn a_play_shows_the_frame_it_resumes_or_starts_again_on_at_once() {
    let clock = ManualClock::default();
    let description = description(&[50, 50, 50], PlayCount::Times(1));
    let decode = |index| Ok::<_, ProviderError>(solid(index));
    // Paused as frame 1 came due, the frame on screen is still 0: playing
    // shows frame 1 at once instead of waiting for frame 2.
    for toggle in [false, true] {
        let mut player = Player::new(&description, Playback::Playing, &clock);
        player.frame(decode).unwrap();
        clock.advance(ms(50));
        if toggle {
            player.toggle();
        } else {
            player.pause();
        }
        assert_eq!(player.next_change(), None, "paused, toggle {toggle}");
        if toggle {
            player.toggle();
        } else {
            player.play();
        }
        assert_eq!(player.next_change(), Some(clock.now()), "toggle {toggle}");
        assert_eq!(player.frame(decode).unwrap().0, 1);
    }
    // Played out on frame 2, a pause and a play start again on frame 0,
    // which shows at once.
    let mut player = Player::new(&description, Playback::Playing, &clock);
    player.frame(decode).unwrap();
    clock.advance(ms(150));
    assert_eq!(player.frame(decode).unwrap().0, 2);
    assert_eq!(player.next_change(), None);
    player.pause();
    player.play();
    assert_eq!(player.next_change(), Some(clock.now()));
    assert_eq!(player.frame(decode).unwrap().0, 0);
}

#[test]
fn a_play_tries_a_frame_whose_decode_failed_again_at_once() {
    let clock = ManualClock::default();
    let description = description(&[50, 50, 50], PlayCount::Times(1));
    let mut player = Player::new(&description, Playback::Playing, &clock);
    // Frame 0 fails and nothing is on screen; the plays run out unseen.
    let failed = player.frame(|_| Err::<Frame, _>(ProviderError::Truncated));
    assert!(failed.is_err());
    assert_eq!(player.next_change(), Some(ms(50)), "no timer spins");
    clock.advance(ms(200));
    // Starting again on frame 0 tries it at once.
    player.play();
    assert_eq!(player.next_change(), Some(clock.now()));
    let mut asked = Vec::new();
    let shown = player.frame(|index| {
        asked.push(index);
        Ok::<_, ProviderError>(solid(index))
    });
    assert_eq!(shown.unwrap().0, 0);
    assert_eq!(asked.first(), Some(&0));
}

#[test]
fn toggling_an_animation_resting_on_its_last_frame_plays_it_again() {
    // The last frame shows for five seconds, with nothing due after it.
    let frames = [timing(50), timing(5000)];
    let mut timeline = Timeline::new(&frames, PlayCount::Times(1), Playback::Playing, ms(0));
    assert_eq!(timeline.next_change(ms(100)), None);
    timeline.toggle(ms(100));
    assert_eq!(timeline.playback(), Playback::Playing);
    assert_eq!(timeline.frame(ms(100)), 0);
    assert_eq!(timeline.next_change(ms(100)), Some(ms(150)));
}

#[test]
fn toggling_a_played_out_animation_plays_it_again() {
    let frames = [timing(50), timing(50)];
    let mut timeline = Timeline::new(&frames, PlayCount::Times(1), Playback::Playing, ms(0));
    assert!(timeline.is_finished(ms(500)));
    assert_eq!(timeline.frame(ms(500)), 1);
    timeline.toggle(ms(500));
    assert_eq!(timeline.playback(), Playback::Playing);
    assert_eq!(timeline.frame(ms(500)), 0);
    assert_eq!(timeline.next_change(ms(500)), Some(ms(550)));
    // Mid-play, a toggle pauses as before.
    timeline.toggle(ms(520));
    assert_eq!(timeline.playback(), Playback::Paused);
    assert_eq!(timeline.next_change(ms(600)), None);
}

fn png_chunk(kind: &[u8; 4], payload: &[u8]) -> Vec<u8> {
    let length = u32::try_from(payload.len()).unwrap().to_be_bytes();
    // The hint reads lengths and kinds only, so the CRC can be zero.
    [&length[..], kind, payload, &[0; 4]].concat()
}

#[test]
fn the_first_bytes_show_which_sources_animate() {
    let png = b"\x89PNG\r\n\x1a\n";
    let ihdr = png_chunk(b"IHDR", &[0; 13]);
    let text = png_chunk(b"tEXt", b"comment\0hello");
    let actl = png_chunk(b"acTL", &[0; 8]);
    let idat = png_chunk(b"IDAT", &[0; 4]);
    let apng = [&png[..], &ihdr, &text, &actl, &idat].concat();
    assert_eq!(Container::animated(&apng), Some(Container::Png));
    // acTL after IDAT is not an APNG, and a head cut inside a chunk says nothing.
    let late = [&png[..], &ihdr, &idat, &actl].concat();
    assert_eq!(Container::animated(&late), None);
    assert_eq!(Container::animated(&apng[..30]), None);
    // A chunk length that would overflow the offset ends the walk.
    let huge = [&png[..], &[0xff; 4], b"tEXt"].concat();
    assert_eq!(Container::animated(&huge), None);

    let vp8x = |flags: u8| {
        let mut head = b"RIFF\0\0\0\0WEBPVP8X\x0a\0\0\0".to_vec();
        head.extend([flags, 0, 0, 0, 1, 0, 0, 1, 0, 0]);
        head
    };
    assert_eq!(Container::animated(&vp8x(0x02)), Some(Container::Webp));
    assert_eq!(Container::animated(&vp8x(0x10)), None);
    assert_eq!(Container::animated(b"RIFF\0\0\0\0WEBPVP8L"), None);

    // GIF: a header, a 2-entry global table, then blocks.
    let gif = |blocks: &[u8]| {
        let mut head = b"GIF89a\x04\0\x02\0\x80\0\0".to_vec();
        head.extend([0; 6]);
        head.extend(blocks);
        head
    };
    let netscape = [&[0x21, 0xff, 11][..], b"NETSCAPE2.0", &[3, 1, 0, 0, 0]].concat();
    assert_eq!(Container::animated(&gif(&netscape)), Some(Container::Gif));
    let image = [0x2c, 0, 0, 0, 0, 4, 0, 2, 0, 0, 2, 1, 0, 0];
    let comment = [0x21, 0xfe, 2, b'h', b'i', 0];
    let two = [&comment[..], &image, &image].concat();
    assert_eq!(Container::animated(&gif(&two)), Some(Container::Gif));
    let one = [&image[..], &[0x3b]].concat();
    assert_eq!(Container::animated(&gif(&one)), None);
    // A head that stops inside the first image cannot tell.
    assert_eq!(Container::animated(&gif(&image[..12])), None);
    assert_eq!(Container::animated(b"GIF89a\x04\0"), None);
    assert_eq!(Container::animated(b"\xff\xd8\xff\xe0"), None);
}

#[test]
fn residency_within_an_allowance_falls_back_to_a_ring_then_to_none() {
    let mib = 1 << 20;
    assert_eq!(Residency::plan(64, mib), Residency::Indexed);
    assert_eq!(Residency::plan(65, mib), Residency::Ring);
    assert_eq!(
        Residency::plan_within(10, mib, 10 * mib),
        Some(Residency::Indexed)
    );
    assert_eq!(
        Residency::plan_within(10, mib, 10 * mib - 1),
        Some(Residency::Ring)
    );
    assert_eq!(
        Residency::plan_within(10, mib, 3 * mib),
        Some(Residency::Ring)
    );
    assert_eq!(Residency::plan_within(10, mib, 3 * mib - 1), None);
    // The indexed cap holds whatever the allowance.
    assert_eq!(
        Residency::plan_within(64, 2 * mib, u64::MAX),
        Some(Residency::Ring)
    );
}
