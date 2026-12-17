//! The native-worker protocol: the WIT calls as length-delimited, versioned
//! messages.
//!
//! A frame is a little-endian `u32` payload length, a little-endian `u16`
//! protocol version, then a postcard payload. The transport associates each
//! source or arena with its frame using `SCM_RIGHTS` on Unix or a duplicated
//! handle on Windows.
//!
//! Pixels and archive member bytes stay in a fixed-size shared-memory arena.
//! The host passes the arena to the worker at hello; [`WorkerMessage::WriteRows`] names bytes the
//! worker already placed there at their tightly packed offsets, and the host
//! copies them through its [`crate::FrameSink`] checks.

use serde::{Deserialize, Serialize, de::DeserializeOwned};

use crate::document::{OutlinePage, PageGeometry, PageView};
use crate::provider::MemberProgress;
use crate::scene::SceneBounds;
use crate::types::{
    DecodeRequest, Description, FrameShape, ListPage, ProbeResult, ProviderError, ProviderInfo,
};

/// The descriptor number a supervisor places the connection on.
pub const WORKER_FD: i32 = 3;

/// The environment variable that announces [`WORKER_FD`] to the worker.
pub const WORKER_FD_ENV: &str = "LT_WORKER_FD";

/// Native framing and format-message revision. Revision 4 adds scene grants
/// and bounds; revision 5 adds frame timing, play counts and vector stills.
/// Peers must match this version even when using legacy messages.
pub const PROTOCOL_VERSION: u16 = 5;

/// Bytes before the payload.
pub const HEADER_BYTES: usize = 6;

/// The largest payload either side accepts.
pub const MAX_PAYLOAD_BYTES: u32 = 4 << 20;

/// Host-to-worker messages.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum HostMessage {
    /// First message; carries the output arena descriptor.
    Hello {
        /// The host's protocol version.
        protocol: u16,
        /// Bytes in the output arena.
        arena_bytes: u64,
        /// Whether the worker must confine itself before serving.
        confine: bool,
    },
    /// `provider.probe`.
    Probe {
        /// At most 64 KiB of head bytes.
        head: Vec<u8>,
        /// The source's display name, if any.
        name_hint: Option<String>,
    },
    /// `provider.open`; carries the source descriptor.
    Open {
        /// Host-chosen session number.
        session: u32,
        /// Source length when known.
        len: Option<u64>,
    },
    /// `session.describe`.
    Describe {
        /// Target session.
        session: u32,
    },
    /// `session.decode`; the worker answers with sink calls, then
    /// [`WorkerMessage::Decoded`].
    Decode {
        /// Target session.
        session: u32,
        /// The request.
        request: DecodeRequest,
    },
    /// `session.page_geometry` (RFC 0160).
    PageGeometry {
        /// Target session.
        session: u32,
        /// Page index.
        index: u32,
    },
    /// `session.decode_view`; the worker answers with sink calls, then
    /// [`WorkerMessage::Decoded`].
    DecodeView {
        /// Target session.
        session: u32,
        /// The page window to render.
        view: PageView,
    },
    /// `session.outline`.
    Outline {
        /// Target session.
        session: u32,
        /// Outline cursor.
        cursor: u64,
        /// Maximum entries.
        limit: u32,
    },
    /// `session.list`.
    List {
        /// Target session.
        session: u32,
        /// Listing cursor.
        cursor: u64,
        /// Maximum entries.
        limit: u32,
    },
    /// `session.read_member`; the worker writes the bytes at offset zero of the arena.
    ReadMember {
        /// Target session.
        session: u32,
        /// Token from the listing.
        token: u64,
        /// Maximum bytes the worker may write.
        max_bytes: u32,
    },
    /// Drop of `session`.
    Close {
        /// Target session.
        session: u32,
    },
    /// The result of the worker's last sink call.
    SinkReply(Result<(), ProviderError>),
    /// Answer to [`WorkerMessage::GrantRequest`]. When `ok` is true, one
    /// read-only descriptor is attached. The worker never learns a path.
    Grant {
        /// Whether the host had already granted `uri`.
        ok: bool,
    },
    /// Member read which may produce checkpoints before its terminal reply.
    ReadMemberWith {
        /// Target session.
        session: u32,
        /// Token from the listing.
        token: u64,
        /// Maximum bytes the worker may write.
        max_bytes: u32,
    },
}

// A NUL cannot appear in a source filename. A legacy archive provider sees
// an empty head and answers NOT_MINE using the existing Probe encoding.
const MEMBER_CHECKPOINT_PROBE: &str = "\0lt:format member checkpoints";

/// Negotiates the optional member-read extension after the ordinary hello.
#[must_use]
pub fn member_checkpoint_probe() -> HostMessage {
    HostMessage::Probe {
        head: Vec::new(),
        name_hint: Some(MEMBER_CHECKPOINT_PROBE.to_owned()),
    }
}

/// Whether this is the reserved native handshake probe.
#[must_use]
pub fn is_member_checkpoint_probe(head: &[u8], name_hint: Option<&str>) -> bool {
    head.is_empty() && name_hint == Some(MEMBER_CHECKPOINT_PROBE)
}

/// What the worker achieved when asked to confine itself.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Confinement {
    /// `PR_SET_NO_NEW_PRIVS` is set.
    pub no_new_privs: bool,
    /// The Landlock ABI enforced, 0 when Landlock is unavailable.
    pub landlock_abi: u8,
    /// A seccomp filter is installed.
    pub seccomp: bool,
}

/// Worker-to-host messages.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum WorkerMessage {
    /// Reply to [`HostMessage::Hello`].
    HelloAck {
        /// The worker's protocol version.
        protocol: u16,
        /// The served provider.
        info: ProviderInfo,
        /// What confinement is in force.
        confinement: Confinement,
    },
    /// Reply to [`HostMessage::Probe`].
    Probed(Result<ProbeResult, ProviderError>),
    /// Reply to [`HostMessage::Open`].
    Opened(Result<(), ProviderError>),
    /// Reply to [`HostMessage::Describe`].
    Described(Result<Description, ProviderError>),
    /// `frame-sink.reserve`.
    Reserve(FrameShape),
    /// `frame-sink.write-rows` for bytes the worker placed in the arena at
    /// `first_row` times the reserved row length. The host recomputes the
    /// offset from the shape it accepted and checks the length itself.
    WriteRows {
        /// First row written.
        first_row: u32,
        /// Bytes written.
        bytes: u64,
    },
    /// `frame-sink.commit`.
    Commit,
    /// End of a decode.
    Decoded(Result<(), ProviderError>),
    /// Reply to [`HostMessage::List`].
    Listed(Result<ListPage, ProviderError>),
    /// Reply to [`HostMessage::PageGeometry`].
    Geometry(Result<PageGeometry, ProviderError>),
    /// Reply to [`HostMessage::Outline`].
    Outlined(Result<OutlinePage, ProviderError>),
    /// Reply to [`HostMessage::ReadMember`], naming the byte count in the arena.
    MemberRead(Result<u32, ProviderError>),
    /// Asks for bytes of an external buffer the host already decided to allow.
    /// The worker sends this only while the host is waiting for `Opened`.
    GrantRequest {
        /// Normalised relative URI.
        uri: String,
    },
    /// Bounds of the scene opened on this worker.
    SceneMeta(SceneBounds),
    /// Positive answer to the reserved native extension probe.
    MemberCheckpoints,
    /// Progress during `ReadMemberWith`. The host answers with `SinkReply`.
    MemberCheckpoint(MemberProgress),
}

/// Protocol failures. Any of these ends the connection.
#[derive(Debug, thiserror::Error)]
pub enum WireError {
    /// The peer closed the connection.
    #[error("peer closed the connection")]
    Closed,
    /// No complete message arrived before the deadline.
    #[error("deadline passed")]
    Timeout,
    /// The peer speaks another protocol version.
    #[error("protocol version {0}, expected {PROTOCOL_VERSION}")]
    Version(u16),
    /// The peer reported another stream message revision at hello.
    #[error("stream protocol version {0}, expected {expected}", expected = crate::stream::STREAM_PROTOCOL)]
    StreamVersion(u16),
    /// The announced payload exceeds [`MAX_PAYLOAD_BYTES`].
    #[error("payload of {0} bytes exceeds the limit")]
    TooLarge(u64),
    /// The payload does not decode as the expected message.
    #[error("malformed payload: {0}")]
    Codec(#[from] postcard::Error),
    /// Descriptors were truncated or arrived where none were expected.
    #[error("descriptor transfer failed: {0}")]
    Descriptors(&'static str),
    /// A well-formed message arrived where the protocol does not allow it.
    #[error("protocol violation: {0}")]
    Protocol(&'static str),
    /// The socket failed.
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
}

/// Serialises `message` into one frame.
///
/// # Errors
///
/// [`WireError::TooLarge`] when the payload exceeds the limit.
pub fn encode<T: Serialize>(message: &T) -> Result<Vec<u8>, WireError> {
    let mut frame = vec![0; HEADER_BYTES];
    frame = postcard::to_extend(message, frame)?;
    let payload = frame.len() - HEADER_BYTES;
    let length = u32::try_from(payload)
        .ok()
        .filter(|&length| length <= MAX_PAYLOAD_BYTES)
        .ok_or(WireError::TooLarge(payload as u64))?;
    frame[..4].copy_from_slice(&length.to_le_bytes());
    frame[4..HEADER_BYTES].copy_from_slice(&PROTOCOL_VERSION.to_le_bytes());
    Ok(frame)
}

/// Validates a header and returns the payload length.
///
/// # Errors
///
/// [`WireError::Version`] or [`WireError::TooLarge`].
pub fn payload_len(header: [u8; HEADER_BYTES]) -> Result<usize, WireError> {
    let [a, b, c, d, e, f] = header;
    let version = u16::from_le_bytes([e, f]);
    if version != PROTOCOL_VERSION {
        return Err(WireError::Version(version));
    }
    let length = u32::from_le_bytes([a, b, c, d]);
    if length > MAX_PAYLOAD_BYTES {
        return Err(WireError::TooLarge(u64::from(length)));
    }
    Ok(length as usize)
}

/// Decodes a payload, rejecting trailing bytes.
///
/// # Errors
///
/// [`WireError::Codec`] for a malformed payload.
pub fn decode<T: DeserializeOwned>(payload: &[u8]) -> Result<T, WireError> {
    let (message, rest) = postcard::take_from_bytes(payload)?;
    if rest.is_empty() {
        Ok(message)
    } else {
        Err(WireError::Codec(postcard::Error::DeserializeBadEncoding))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{AlphaMode, PixelFormat};

    fn round_trip<T: Serialize + DeserializeOwned + PartialEq + std::fmt::Debug>(message: &T) {
        let frame = encode(message).unwrap();
        let length = payload_len(frame[..HEADER_BYTES].try_into().unwrap()).unwrap();
        assert_eq!(length, frame.len() - HEADER_BYTES);
        assert_eq!(&decode::<T>(&frame[HEADER_BYTES..]).unwrap(), message);
    }

    #[test]
    fn every_message_kind_round_trips() {
        round_trip(&HostMessage::Hello {
            protocol: PROTOCOL_VERSION,
            arena_bytes: 1 << 30,
            confine: true,
        });
        round_trip(&HostMessage::Probe {
            head: vec![1, 2, 3],
            name_hint: Some("a.heic".into()),
        });
        round_trip(&HostMessage::SinkReply(Err(ProviderError::OutputRejected(
            "bad".into(),
        ))));
        round_trip(&HostMessage::PageGeometry {
            session: 2,
            index: 9,
        });
        round_trip(&HostMessage::DecodeView {
            session: 2,
            view: PageView {
                index: 1,
                edge: 8192,
                window: crate::types::Region {
                    x: 1,
                    y: 2,
                    width: 3,
                    height: 4,
                },
            },
        });
        round_trip(&HostMessage::Outline {
            session: 2,
            cursor: 5,
            limit: 6,
        });
        round_trip(&WorkerMessage::Geometry(Ok(PageGeometry {
            width: 1,
            height: 2,
            max_edge: 3,
        })));
        round_trip(&WorkerMessage::Outlined(Ok(OutlinePage {
            entries: vec![crate::OutlineEntry {
                title: "Chapter".into(),
                depth: 1,
                page: Some(4),
            }],
            next: Some(8),
        })));
        round_trip(&WorkerMessage::Reserve(FrameShape {
            width: 512,
            height: 512,
            format: PixelFormat::Rgba8,
            alpha: AlphaMode::Opaque,
        }));
    }

    #[test]
    fn scene_messages_follow_existing_format_discriminants() {
        let sink_reply = encode(&HostMessage::SinkReply(Ok(()))).unwrap();
        assert_eq!(sink_reply[HEADER_BYTES], 11);
        let grant = encode(&HostMessage::Grant { ok: true }).unwrap();
        assert_eq!(&grant[HEADER_BYTES..], &[12, 1]);
        assert_eq!(
            decode::<HostMessage>(&grant[HEADER_BYTES..]).unwrap(),
            HostMessage::Grant { ok: true }
        );

        let member_read = encode(&WorkerMessage::MemberRead(Ok(7))).unwrap();
        assert_eq!(member_read[HEADER_BYTES], 11);
        let request = WorkerMessage::GrantRequest {
            uri: "a.bin".into(),
        };
        assert_eq!(encode(&request).unwrap()[HEADER_BYTES], 12);
        round_trip(&request);
        let meta = WorkerMessage::SceneMeta(SceneBounds::default());
        assert_eq!(encode(&meta).unwrap()[HEADER_BYTES], 13);
        round_trip(&meta);
    }

    #[test]
    fn archive_checkpoint_messages_extend_the_legacy_member_exchange() {
        let legacy = HostMessage::ReadMember {
            session: 1,
            token: 2,
            max_bytes: 3,
        };
        assert_eq!(&encode(&legacy).unwrap()[HEADER_BYTES..], &[9, 1, 2, 3]);
        let probe = member_checkpoint_probe();
        assert_eq!(encode(&probe).unwrap()[HEADER_BYTES], 1);
        round_trip(&probe);
        round_trip(&HostMessage::ReadMemberWith {
            session: 1,
            token: 2,
            max_bytes: 3,
        });
        round_trip(&WorkerMessage::MemberCheckpoints);
        round_trip(&WorkerMessage::MemberCheckpoint(MemberProgress {
            packed: 4096,
            total: 8192,
        }));
    }

    #[test]
    fn revision_four_cannot_enter_the_revision_five_exchange() {
        let mut frame = encode(&HostMessage::Close { session: 1 }).unwrap();
        assert_eq!(&frame[4..HEADER_BYTES], &[5, 0]);
        frame[4..HEADER_BYTES].copy_from_slice(&4_u16.to_le_bytes());
        let header = frame[..HEADER_BYTES].try_into().unwrap();
        assert!(matches!(payload_len(header), Err(WireError::Version(4))));
    }

    #[test]
    fn foreign_versions_and_oversized_payloads_are_refused() {
        let mut frame = encode(&HostMessage::Close { session: 1 }).unwrap();
        frame[4] = 9;
        let header = frame[..HEADER_BYTES].try_into().unwrap();
        assert!(matches!(payload_len(header), Err(WireError::Version(9))));
        let mut header = [0xff; HEADER_BYTES];
        header[4..].copy_from_slice(&PROTOCOL_VERSION.to_le_bytes());
        assert!(matches!(payload_len(header), Err(WireError::TooLarge(_))));
        let huge = HostMessage::Probe {
            head: vec![0; MAX_PAYLOAD_BYTES as usize],
            name_hint: None,
        };
        assert!(matches!(encode(&huge), Err(WireError::TooLarge(_))));
    }

    #[test]
    fn trailing_or_malformed_payloads_are_refused() {
        let mut frame = encode(&HostMessage::Close { session: 1 }).unwrap();
        frame.push(0);
        assert!(matches!(
            decode::<HostMessage>(&frame[HEADER_BYTES..]),
            Err(WireError::Codec(_))
        ));
        assert!(matches!(
            decode::<HostMessage>(&[200]),
            Err(WireError::Codec(_))
        ));
    }
}
