//! Worker wire envelopes: `lt:format` and `lt:stream@1` frames as a worker
//! or a host on the far side of the socket might send them.
//!
//! A frame is a little-endian `u32` payload length, a `u16` protocol version
//! and a postcard payload. The input is a byte stream of frames. Each
//! payload is decoded as both directions' messages, and every message that
//! decodes must encode back to itself. Decoded replies then meet the checks
//! the host applies to them: descriptions and listings their `checked`
//! rules, frame shapes their byte arithmetic, `lt:stream` frames the arena
//! layout their `Bind` set up. On Linux the same bytes also go through the
//! socket transport, which must deliver exactly the messages the pure decoder
//! found and stop for the same reason.

use std::fmt::Debug;

use lt_format_api::stream::{FrameLayout, MAX_ARENA_BYTES, SLOTS, StreamHost, StreamWorker};
use lt_format_api::wire::{self, HEADER_BYTES, HostMessage, WireError, WorkerMessage, payload_len};
use lt_format_api::{DecodeTarget, OutputContract, Region};
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::Verdict;
use crate::stills::OUTPUT_BYTES;

/// Frames examined per input.
const FRAMES: usize = 256;
/// The transport check writes the whole input before reading, which a
/// socket buffer holds without a reader well beyond this size.
#[cfg(target_os = "linux")]
const TRANSPORT_BYTES: usize = 32 << 10;

/// A wire message type.
trait Message: Serialize + DeserializeOwned + PartialEq + Debug {}

impl<T: Serialize + DeserializeOwned + PartialEq + Debug> Message for T {}

/// Why the frame stream ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stop {
    /// After a whole frame, or inside a header or payload the input cut short.
    Closed,
    /// A header named another protocol version.
    Version(u16),
    /// A header announced more than the payload limit.
    TooLarge,
    /// [`FRAMES`] frames were read.
    Enough,
}

/// Splits the input into payloads the way `Channel::recv` reads frames.
fn frames(data: &[u8]) -> (Vec<&[u8]>, Stop) {
    let mut payloads = Vec::new();
    let mut rest = data;
    let stop = loop {
        if payloads.len() == FRAMES {
            break Stop::Enough;
        }
        let Some(header) = rest.get(..HEADER_BYTES) else {
            break Stop::Closed;
        };
        let length = match payload_len(header.try_into().expect("a whole header")) {
            Ok(length) => length,
            Err(WireError::Version(version)) => break Stop::Version(version),
            Err(_) => break Stop::TooLarge,
        };
        let Some(payload) = rest.get(HEADER_BYTES..HEADER_BYTES + length) else {
            break Stop::Closed;
        };
        payloads.push(payload);
        rest = &rest[HEADER_BYTES + length..];
    };
    (payloads, stop)
}

/// Decodes `payload` as `T` and requires the message to survive a round trip.
fn round_trip<T: Message>(payload: &[u8]) -> Option<T> {
    let message = wire::decode::<T>(payload).ok()?;
    let frame = wire::encode(&message).expect("a decoded message encodes within the limit");
    let header = frame[..HEADER_BYTES].try_into().expect("a whole header");
    assert_eq!(
        payload_len(header).expect("our own header"),
        frame.len() - HEADER_BYTES
    );
    let again = wire::decode::<T>(&frame[HEADER_BYTES..]).expect("our own payload decodes");
    assert_eq!(again, message, "a message changed in a round trip");
    Some(message)
}

pub(crate) fn format(data: &[u8]) -> Verdict {
    let (payloads, stop) = frames(data);
    let mut decoded = false;
    let mut hosts = Vec::new();
    let mut workers = Vec::new();
    for payload in &payloads {
        let host = round_trip::<HostMessage>(payload);
        let worker = round_trip::<WorkerMessage>(payload);
        if let Some(message) = &worker {
            check_reply(message);
        }
        decoded |= host.is_some() || worker.is_some();
        hosts.push(host);
        workers.push(worker);
    }
    #[cfg(target_os = "linux")]
    if data.len() <= TRANSPORT_BYTES {
        transport(data, &hosts, stop);
        transport(data, &workers, stop);
    }
    #[cfg(not(target_os = "linux"))]
    let _ = (hosts, workers, stop);
    Verdict::of(decoded)
}

/// The checks the host runs on a worker's reply before using it.
fn check_reply(message: &WorkerMessage) {
    match message {
        WorkerMessage::Described(Ok(description)) => {
            let Ok(description) = description.clone().checked() else {
                return;
            };
            let region = Region {
                x: description.width / 2,
                y: description.height / 2,
                width: description.width.div_ceil(2),
                height: description.height.div_ceil(2),
            };
            for target in [
                DecodeTarget::Full,
                DecodeTarget::Scaled(256),
                DecodeTarget::Region(region),
            ] {
                let pages = description.page_count.max(1);
                for index in [0, pages - 1, pages] {
                    let _ = OutputContract::for_request(&description, index, target, OUTPUT_BYTES);
                }
            }
        }
        WorkerMessage::Listed(Ok(page)) => {
            let entries = u32::try_from(page.entries.len()).unwrap_or(u32::MAX);
            for (cursor, limit) in [(0, entries), (0, u32::MAX), (u64::MAX, entries)] {
                if let Ok(checked) = page.clone().checked(cursor, limit) {
                    assert!(checked.entries.len() <= limit as usize);
                    assert!(checked.next.is_none_or(|next| next > cursor));
                }
            }
        }
        WorkerMessage::Reserve(shape) => {
            if let (Some(row), Some(frame)) = (shape.row_bytes(), shape.frame_bytes()) {
                assert_eq!(Some(frame), row.checked_mul(u64::from(shape.height)));
            }
        }
        _ => {}
    }
}

pub(crate) fn stream(data: &[u8]) -> Verdict {
    let (payloads, stop) = frames(data);
    let mut decoded = false;
    let mut layout = None;
    let mut hosts = Vec::new();
    let mut workers = Vec::new();
    for payload in &payloads {
        let host = round_trip::<StreamHost>(payload);
        let worker = round_trip::<StreamWorker>(payload);
        if let Some(StreamHost::Bind(caps)) = &host {
            layout = FrameLayout::new(caps.max_width, caps.max_height, SLOTS).ok();
            if let Some(layout) = &layout {
                check_layout(layout);
            }
            if let Some(audio) = caps.audio {
                assert_eq!(audio.bytes_per_frame(), 2 * u32::from(audio.channels));
            }
        }
        if let (Some(StreamWorker::FrameReady(meta)), Some(layout)) = (&worker, &layout)
            && let Ok(range) = layout.check_frame(meta.slot, meta.width, meta.height)
        {
            assert!(range.end as u64 <= layout.total_bytes());
            assert_eq!(
                range.len() as u64,
                u64::from(layout.row_stride()) * u64::from(meta.height)
            );
        }
        decoded |= host.is_some() || worker.is_some();
        hosts.push(host);
        workers.push(worker);
    }
    #[cfg(target_os = "linux")]
    if data.len() <= TRANSPORT_BYTES {
        transport(data, &hosts, stop);
        transport(data, &workers, stop);
    }
    #[cfg(not(target_os = "linux"))]
    let _ = (hosts, workers, stop);
    Verdict::of(decoded)
}

/// What a valid layout promises: aligned rows that hold the box, slots that
/// tile the arena, and an arena under the cap.
fn check_layout(layout: &FrameLayout) {
    assert!(layout.total_bytes() <= MAX_ARENA_BYTES);
    assert!(u64::from(layout.row_stride()) >= u64::from(layout.max_width()) * 4);
    assert_eq!(layout.row_stride() % 64, 0);
    let mut end = 0;
    for slot in 0..layout.slots() {
        let range = layout.slot_range(slot).expect("every slot has a range");
        assert_eq!(range.start, end, "slots tile the arena");
        end = range.end;
    }
    assert_eq!(end as u64, layout.total_bytes());
    assert!(layout.slot_range(layout.slots()).is_none());
    let whole = layout.check_frame(0, layout.max_width(), layout.max_height());
    assert!(whole.is_ok(), "the bound box fits a slot");
}

/// Sends `data` through a socket pair and requires the transport to deliver
/// what [`frames`] and [`round_trip`] found, then stop as [`frames`] did.
#[cfg(target_os = "linux")]
fn transport<T: Message>(data: &[u8], expected: &[Option<T>], stop: Stop) {
    use std::io::Write;
    use std::os::unix::net::UnixStream;

    use lt_format_api::transport::Channel;

    let (near, mut far) = UnixStream::pair().expect("a socket pair");
    far.write_all(data)
        .expect("the socket buffer holds the input");
    drop(far);
    let channel = Channel::new(near);
    for message in expected {
        match (channel.recv::<T>(None), message) {
            (Ok((received, fds)), Some(message)) => {
                assert!(fds.is_empty());
                assert_eq!(&received, message, "the transport decoded another message");
            }
            (Err(WireError::Codec(_)), None) => return,
            (received, message) => {
                panic!("the transport gave {received:?} where the decoder found {message:?}")
            }
        }
    }
    let end = channel.recv::<T>(None);
    match (stop, &end) {
        (Stop::Closed, Err(WireError::Closed))
        | (Stop::TooLarge, Err(WireError::TooLarge(_)))
        | (Stop::Enough, _) => {}
        (Stop::Version(expected), Err(WireError::Version(found))) if expected == *found => {}
        _ => panic!("the transport ended with {end:?} where the decoder stopped at {stop:?}"),
    }
}

#[cfg(test)]
mod tests {
    use lt_format_api::stream::BackendKind;

    use super::*;

    #[test]
    fn streams_stop_at_bad_headers_and_short_input() {
        let close = wire::encode(&HostMessage::Close { session: 7 }).unwrap();
        let (payloads, stop) = frames(&close);
        assert_eq!((payloads.len(), stop), (1, Stop::Closed));
        let mut foreign = close.clone();
        foreign[4] = 9;
        assert_eq!(frames(&foreign).1, Stop::Version(9));
        let mut huge = close.clone();
        huge[..4].copy_from_slice(&u32::MAX.to_le_bytes());
        assert_eq!(frames(&huge).1, Stop::TooLarge);
        assert_eq!(frames(&close[..close.len() - 1]).1, Stop::Closed);
        assert_eq!(frames(&close.repeat(FRAMES + 1)).1, Stop::Enough);
        assert_eq!(format(&close.repeat(FRAMES + 1)), Verdict::Accepted);
        assert_eq!(format(b"\x01\0\0\0\x02\0\xff"), Verdict::Rejected);
    }

    #[test]
    fn stream_frames_meet_the_layout_their_bind_set() {
        let hello = StreamHost::Hello {
            protocol: 3,
            backend: BackendKind::Synthetic,
        };
        let mut data = wire::encode(&hello).unwrap();
        assert_eq!(stream(&data), Verdict::Accepted);
        data.extend(wire::encode(&StreamHost::StatsRequest).unwrap());
        assert_eq!(stream(&data[..data.len() - 1]), Verdict::Accepted);
    }
}
