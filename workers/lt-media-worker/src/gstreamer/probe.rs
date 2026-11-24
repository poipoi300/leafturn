//! Opening a source: the `appsrc` that feeds a [`ByteSource`] to GStreamer,
//! the track table, and a throwaway pipeline that learns what the container
//! holds.

use std::io;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_app as gst_app;
use lt_format_api::ProviderError;
use lt_format_api::stream::{MediaInfo, TrackInfo, TrackKind};
use lt_source::ByteSource;

use super::text::{Failure, provider_error};

/// How long a probe may take before the source is called unreadable.
const PROBE_TIMEOUT: Duration = Duration::from_secs(30);

/// The most one pull may ask for; a bigger request is a demuxer asking for a
/// whole file, which this source does not serve in one buffer.
const MAX_PULL: usize = 64 << 20;

/// Which track of each kind plays.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Selection {
    /// Track id of the video, if any.
    pub video: Option<u32>,
    /// Track id of the audio, if any.
    pub audio: Option<u32>,
    /// Track id of the subtitles, if any.
    pub subtitle: Option<u32>,
}

impl Selection {
    /// The container's defaults: its default video, and its default audio
    /// when the host plays audio. Subtitles start off.
    #[must_use]
    pub fn defaults(tracks: &[TrackInfo], with_audio: bool) -> Self {
        let default_of = |kind: TrackKind| {
            let of_kind = || tracks.iter().filter(move |track| track.kind == kind);
            of_kind()
                .find(|track| track.default)
                .or_else(|| of_kind().next())
                .map(|track| track.id)
        };
        Self {
            video: default_of(TrackKind::Video),
            audio: with_audio.then(|| default_of(TrackKind::Audio)).flatten(),
            subtitle: None,
        }
    }

    /// Whether track `id` is selected.
    #[must_use]
    pub fn includes(&self, id: u32) -> bool {
        [self.video, self.audio, self.subtitle].contains(&Some(id))
    }

    /// How many streams are selected.
    #[must_use]
    pub fn count(&self) -> usize {
        [self.video, self.audio, self.subtitle]
            .iter()
            .flatten()
            .count()
    }

    /// The selection with `kind` set to `id`, after checking that the track
    /// exists and is of that kind.
    ///
    /// # Errors
    ///
    /// [`ProviderError::Unsupported`] for an unknown track or one of another
    /// kind.
    pub fn with(
        mut self,
        tracks: &[TrackInfo],
        kind: TrackKind,
        id: Option<u32>,
    ) -> Result<Self, ProviderError> {
        if let Some(id) = id
            && !tracks
                .iter()
                .any(|track| track.id == id && track.kind == kind)
        {
            return Err(ProviderError::Unsupported);
        }
        match kind {
            TrackKind::Video => self.video = id,
            TrackKind::Audio => self.audio = id,
            TrackKind::Subtitle => self.subtitle = id,
        }
        Ok(self)
    }
}

/// The kind of track a stream type is, if the host can use it.
fn kind_of(stream_type: gst::StreamType) -> Option<TrackKind> {
    if stream_type.contains(gst::StreamType::VIDEO) {
        Some(TrackKind::Video)
    } else if stream_type.contains(gst::StreamType::AUDIO) {
        Some(TrackKind::Audio)
    } else if stream_type.contains(gst::StreamType::TEXT) {
        Some(TrackKind::Subtitle)
    } else {
        None
    }
}

/// The tracks of a collection, in the collection's order. A track's id is
/// its position in the collection, which is container order, so ids agree
/// between the probe and the playing pipeline. Streams the host cannot use
/// (containers, unknown) keep their position but have no track.
#[must_use]
pub fn tracks_from(collection: &gst::StreamCollection) -> Vec<TrackInfo> {
    let mut tracks: Vec<TrackInfo> = Vec::new();
    for (position, stream) in collection.iter().enumerate() {
        let Some(kind) = kind_of(stream.stream_type()) else {
            continue;
        };
        let tags = stream.tags();
        let text = |read: fn(&gst::TagListRef) -> Option<String>| {
            tags.as_ref().and_then(|tags| read(tags))
        };
        let codec = match kind {
            TrackKind::Video => text(|tags| {
                tags.get::<gst::tags::VideoCodec>()
                    .map(|v| v.get().to_owned())
            }),
            TrackKind::Audio => text(|tags| {
                tags.get::<gst::tags::AudioCodec>()
                    .map(|v| v.get().to_owned())
            }),
            TrackKind::Subtitle => text(|tags| {
                tags.get::<gst::tags::SubtitleCodec>()
                    .map(|v| v.get().to_owned())
            }),
        }
        .or_else(|| {
            let caps = stream.caps()?;
            Some(caps.structure(0)?.name().to_string())
        })
        .unwrap_or_else(|| "unknown".into());
        let language = text(|tags| {
            tags.get::<gst::tags::LanguageCode>()
                .map(|v| v.get().to_owned())
                .or_else(|| {
                    tags.get::<gst::tags::LanguageName>()
                        .map(|v| v.get().to_owned())
                })
        });
        let title = text(|tags| tags.get::<gst::tags::Title>().map(|v| v.get().to_owned()));
        tracks.push(TrackInfo {
            kind,
            id: u32::try_from(position).unwrap_or(u32::MAX),
            codec,
            language,
            title,
            default: stream.stream_flags().contains(gst::StreamFlags::SELECT),
        });
    }
    tracks
}

/// What the throwaway pipeline learned.
#[derive(Debug)]
pub struct Probed {
    /// The track table and clip facts.
    pub info: MediaInfo,
    /// Coded picture size of the default video track.
    pub picture: (u32, u32),
    /// Pixel aspect ratio of that picture.
    pub pixel_aspect: (u32, u32),
}

/// An error of the pipeline as the typed error the host acts on.
#[must_use]
pub fn error_of(error: &gst::glib::Error) -> ProviderError {
    let failure = if error.matches(gst::StreamError::TypeNotFound) {
        Failure::TypeNotFound
    } else if error.matches(gst::StreamError::CodecNotFound)
        || error.matches(gst::CoreError::MissingPlugin)
    {
        Failure::CodecNotFound
    } else if error.is::<gst::StreamError>() {
        Failure::Damaged
    } else if error.is::<gst::ResourceError>() {
        Failure::Truncated
    } else {
        Failure::Other
    };
    provider_error(failure, error.message())
}

/// What a `missing-plugin` element message says is missing, for the host to
/// show: GStreamer's own error text only says "a plug-in", not which. The
/// message carries a description (`name`) and the caps that need it
/// (`detail`).
#[must_use]
pub fn missing_plugin(structure: &gst::StructureRef) -> Option<String> {
    if structure.name() != "missing-plugin" {
        return None;
    }
    let kind = structure.get::<&str>("type").ok()?;
    let detail = structure
        .get::<&str>("name")
        .ok()
        .map(str::to_owned)
        .or_else(|| {
            let caps = structure.get::<gst::Caps>("detail").ok()?;
            Some(caps.structure(0)?.name().to_string())
        })?;
    Some(format!("GStreamer is missing a {kind} for {detail}"))
}

/// `error` with the missing plugin named when GStreamer reported one.
#[must_use]
pub fn naming_the_plugin(error: ProviderError, missing: Option<&str>) -> ProviderError {
    match (error, missing) {
        (ProviderError::DependencyMissing(_), Some(text)) => {
            ProviderError::DependencyMissing(text.to_owned())
        }
        (error, _) => error,
    }
}

/// Reads from `source` at `offset` until `buf` is full or the source ends.
fn read_full(source: &dyn ByteSource, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
    let mut filled = 0;
    while filled < buf.len() {
        match source.read_at(offset + filled as u64, &mut buf[filled..])? {
            0 => break,
            read => filled += read,
        }
    }
    Ok(filled)
}

/// Pushes the next chunk of `source` from `cursor` into `src`, or ends the
/// stream. Read failures are posted as pipeline errors.
///
/// The cursor stays locked from the read to the push: a seek that lands in
/// between (the demuxer jumping to the index at the end of a file, say) must
/// not have its position overwritten by the chunk that was already in flight.
fn feed(src: &gst_app::AppSrc, source: &dyn ByteSource, cursor: &Mutex<u64>, hint: u32) {
    let len = source.len().unwrap_or(0);
    let mut cursor = cursor.lock().unwrap_or_else(PoisonError::into_inner);
    let offset = *cursor;
    if offset >= len {
        let _ = src.end_of_stream();
        return;
    }
    // In random-access mode a demuxer pulls a byte range, and appsrc counts
    // on getting exactly that range: more would be taken for data at later
    // offsets, so the chunk is as long as the request, shortened at the end.
    let want = usize::try_from((len - offset).min(u64::from(hint)))
        .unwrap_or(MAX_PULL)
        .min(MAX_PULL);
    let mut buffer = gst::Buffer::with_size(want).expect("a chunk-sized buffer allocates");
    let read = {
        let buffer = buffer.get_mut().expect("a new buffer is writable");
        let mut map = buffer.map_writable().expect("a new buffer maps");
        read_full(source, offset, &mut map)
    };
    match read {
        Ok(read) if read > 0 => {
            let buffer_ref = buffer.get_mut().expect("a new buffer is writable");
            buffer_ref.set_size(read);
            *cursor = offset + read as u64;
            // A flushing or stopped source refuses buffers; the seek or the
            // teardown that caused it is already under way.
            let _ = src.push_buffer(buffer);
        }
        Ok(_) => {
            let _ = src.end_of_stream();
        }
        Err(error) => {
            let message = gst::message::Error::builder(
                gst::ResourceError::Read,
                &format!("reading the source failed: {error}"),
            )
            .src(src)
            .build();
            // Without a bus the pipeline is already gone.
            let _ = src.post_message(message);
        }
    }
}

/// An `appsrc` that serves `source` in `stream_type` mode.
///
/// Probing uses [`gst_app::AppStreamType::Seekable`] (push mode) rather than
/// [`gst_app::AppStreamType::RandomAccess`] (pull mode): in pull mode,
/// GStreamer's `parsebin` unlocks the demuxer's sink pad stream lock before
/// calling `remove_error_filter`, so a demuxer that fails on a truncated
/// container right after activation can have its error silently dropped and
/// leave the probe pipeline stalled until its deadline. In push mode the
/// demuxer runs on `appsrc`'s streaming thread after `parsebin` finishes
/// removing the filter. Playback uses `RandomAccess` so demuxers such as
/// `matroskademux` can seek by pulling clusters directly.
///
/// # Errors
///
/// [`ProviderError::DependencyMissing`] when the element is not installed.
pub fn source_element(
    source: Arc<dyn ByteSource>,
    stream_type: gst_app::AppStreamType,
) -> Result<gst_app::AppSrc, ProviderError> {
    let len = source.len().unwrap_or(0);
    let cursor = Arc::new(Mutex::new(0_u64));
    let reader = Arc::clone(&source);
    let reader_cursor = Arc::clone(&cursor);
    let callbacks = gst_app::AppSrcCallbacks::builder()
        .need_data(move |src, hint| feed(src, &*reader, &reader_cursor, hint))
        .seek_data(move |_, offset| {
            *cursor.lock().unwrap_or_else(PoisonError::into_inner) = offset;
            offset <= len
        })
        .build();
    Ok(gst_app::AppSrc::builder()
        .stream_type(stream_type)
        .format(gst::Format::Bytes)
        .size(i64::try_from(len).unwrap_or(i64::MAX))
        .callbacks(callbacks)
        .build())
}

/// Installs the `select-stream` handler that plays exactly the streams
/// `wanted` picks, by position in the collection.
pub fn select_streams(
    decodebin: &gst::Element,
    wanted: impl Fn(u32) -> bool + Send + Sync + 'static,
) {
    decodebin.connect("select-stream", false, move |args| {
        let collection = args[1].get::<gst::StreamCollection>().ok()?;
        let stream = args[2].get::<gst::Stream>().ok()?;
        let position = collection
            .iter()
            .position(|candidate| candidate.stream_id() == stream.stream_id())?;
        let selected = wanted(u32::try_from(position).unwrap_or(u32::MAX));
        Some(i32::from(selected).to_value())
    });
}

/// The facts a probe pipeline reports once it has prerolled.
struct Facts {
    collection: Option<gst::StreamCollection>,
    missing: Option<String>,
    container: Option<String>,
}

fn container_name(tags: &gst::TagListRef) -> Option<String> {
    tags.get::<gst::tags::ContainerFormat>()
        .map(|value| value.get().to_owned())
}

/// Whether every stream the probe plays (the first video and the first audio
/// of the collection) has a sink with negotiated caps.
fn sinks_negotiated(collection: &gst::StreamCollection, sinks: &Mutex<Vec<gst::Element>>) -> bool {
    let tracks = tracks_from(collection);
    let has = |kind| tracks.iter().any(|track| track.kind == kind);
    let wanted = usize::from(has(TrackKind::Video)) + usize::from(has(TrackKind::Audio));
    let sinks = sinks.lock().unwrap_or_else(PoisonError::into_inner);
    sinks.len() >= wanted
        && sinks.iter().all(|sink| {
            sink.static_pad("sink")
                .is_some_and(|pad| pad.current_caps().is_some())
        })
}

/// Opens `source` in a throwaway pipeline: reads the track table, the
/// duration, seekability and the picture size of the default video.
///
/// # Errors
///
/// [`ProviderError::Unsupported`] when nothing recognises the source, the
/// typed error of whatever GStreamer reports otherwise, and
/// [`ProviderError::Corrupt`] when the probe does not finish in time.
pub fn probe(
    source: Arc<dyn ByteSource>,
    name_hint: Option<&str>,
) -> Result<Probed, ProviderError> {
    if source.len().unwrap_or(0) == 0 {
        return Err(ProviderError::Unsupported);
    }
    let pipeline = gst::Pipeline::new();
    let decodebin = gst::ElementFactory::make("decodebin3")
        .build()
        .map_err(|_| ProviderError::DependencyMissing("decodebin3".into()))?;
    let appsrc = source_element(source, gst_app::AppStreamType::Seekable)?;
    pipeline
        .add_many([appsrc.upcast_ref(), &decodebin])
        .map_err(|error| ProviderError::Corrupt(error.to_string()))?;
    appsrc
        .link(&decodebin)
        .map_err(|error| ProviderError::Corrupt(error.to_string()))?;
    // Prerolling needs only the first video and audio; the collection lists
    // the rest.
    let first = Arc::new(Mutex::new((None::<u32>, None::<u32>)));
    let pads: Arc<Mutex<Vec<gst::Element>>> = Arc::default();
    let chosen = Arc::clone(&first);
    decodebin.connect("select-stream", false, move |args| {
        let collection = args[1].get::<gst::StreamCollection>().ok()?;
        let stream = args[2].get::<gst::Stream>().ok()?;
        let position = u32::try_from(
            collection
                .iter()
                .position(|candidate| candidate.stream_id() == stream.stream_id())?,
        )
        .ok()?;
        let mut chosen = chosen.lock().unwrap_or_else(PoisonError::into_inner);
        let slot = match kind_of(stream.stream_type())? {
            TrackKind::Video => &mut chosen.0,
            TrackKind::Audio => &mut chosen.1,
            TrackKind::Subtitle => return Some(0_i32.to_value()),
        };
        let take = slot.is_none_or(|taken| taken == position);
        if take {
            *slot = Some(position);
        }
        Some(i32::from(take).to_value())
    });
    let sinks = Arc::clone(&pads);
    let weak_pipeline = pipeline.downgrade();
    decodebin.connect_pad_added(move |_, pad| {
        let Some(pipeline) = weak_pipeline.upgrade() else {
            return;
        };
        let Ok(sink) = gst::ElementFactory::make("fakesink")
            .property("sync", false)
            .build()
        else {
            return;
        };
        if pipeline.add(&sink).is_err() {
            return;
        }
        let _ = sink.sync_state_with_parent();
        if let Some(sink_pad) = sink.static_pad("sink")
            && pad.link(&sink_pad).is_ok()
        {
            sinks
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(sink);
        }
    });
    let bus = pipeline.bus().expect("a pipeline has a bus");
    pipeline
        .set_state(gst::State::Paused)
        .map_err(|_| ProviderError::Unsupported)?;
    let mut facts = Facts {
        collection: None,
        missing: None,
        container: None,
    };
    let deadline = Instant::now() + PROBE_TIMEOUT;
    let mut prerolled_once = false;
    let outcome = loop {
        let Some(left) = deadline.checked_duration_since(Instant::now()) else {
            break Err(ProviderError::Corrupt(
                "probing the source timed out".into(),
            ));
        };
        let wait = gst::ClockTime::from_nseconds(
            u64::try_from(left.min(Duration::from_millis(100)).as_nanos()).unwrap_or(u64::MAX),
        );
        let message = bus.timed_pop_filtered(
            wait,
            &[
                gst::MessageType::Error,
                gst::MessageType::Element,
                gst::MessageType::AsyncDone,
                gst::MessageType::StreamCollection,
                gst::MessageType::Tag,
                gst::MessageType::Eos,
            ],
        );
        match message.as_deref().map(gst::MessageRef::view) {
            Some(gst::MessageView::Error(error)) => {
                break Err(naming_the_plugin(
                    error_of(&error.error()),
                    facts.missing.as_deref(),
                ));
            }
            Some(gst::MessageView::Element(element)) => {
                if facts.missing.is_none() {
                    facts.missing = element.structure().and_then(missing_plugin);
                }
            }
            Some(gst::MessageView::StreamCollection(found)) => {
                facts
                    .collection
                    .get_or_insert_with(|| found.stream_collection());
            }
            Some(gst::MessageView::Tag(found)) => {
                if facts.container.is_none() {
                    facts.container = container_name(&found.tags());
                }
            }
            Some(gst::MessageView::AsyncDone(_)) => prerolled_once = true,
            Some(gst::MessageView::Eos(_)) => break Err(ProviderError::Unsupported),
            _ => {}
        }
        // A pipeline with no sink yet finishes its state change at once, and
        // decodebin3 adds its pads after the collection; so ASYNC_DONE alone
        // proves nothing. Done means: the collection is known and every
        // stream the probe selected has a sink that has negotiated.
        if prerolled_once
            && facts
                .collection
                .as_ref()
                .is_some_and(|collection| sinks_negotiated(collection, &pads))
        {
            break Ok(());
        }
    };
    let result = outcome.and_then(|()| {
        let collection = facts
            .collection
            .as_ref()
            .ok_or(ProviderError::Unsupported)?;
        let tracks = tracks_from(collection);
        if !tracks.iter().any(|track| track.kind == TrackKind::Video) {
            return Err(ProviderError::Unsupported);
        }
        let video_caps = pads
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .filter_map(|sink| sink.static_pad("sink")?.current_caps())
            .find(|caps| {
                caps.structure(0)
                    .is_some_and(|s| s.name().starts_with("video/"))
            });
        let structure = video_caps.as_ref().and_then(|caps| caps.structure(0));
        let number = |name: &str| {
            structure
                .and_then(|s| s.get::<i32>(name).ok())
                .and_then(|n| u32::try_from(n).ok())
                .unwrap_or(0)
        };
        let fraction = |name: &str| {
            structure
                .and_then(|s| s.get::<gst::Fraction>(name).ok())
                .map(|f| (f.numer(), f.denom()))
        };
        let rate = fraction("framerate")
            .filter(|(_, denom)| *denom > 0)
            .map_or(0, |(numer, denom)| {
                u32::try_from(i64::from(numer) * 1000 / i64::from(denom)).unwrap_or(0)
            });
        let aspect = fraction("pixel-aspect-ratio")
            .and_then(|(n, d)| Some((u32::try_from(n).ok()?, u32::try_from(d).ok()?)))
            .unwrap_or((1, 1));
        let duration = pipeline
            .query_duration::<gst::ClockTime>()
            .and_then(|time| i64::try_from(time.useconds()).ok());
        let mut seeking = gst::query::Seeking::new(gst::Format::Time);
        let seekable = pipeline.query(&mut seeking) && seeking.result().0;
        Ok(Probed {
            info: MediaInfo {
                container: facts
                    .container
                    .clone()
                    .or_else(|| extension_of(name_hint))
                    .unwrap_or_else(|| "unknown".into()),
                duration_us: duration,
                width: number("width"),
                height: number("height"),
                frame_rate_milli: rate,
                seekable,
                tracks,
            },
            picture: (number("width"), number("height")),
            pixel_aspect: aspect,
        })
    });
    // The elements stop on their own threads; a pipeline that is already in
    // an error state may refuse, and nothing else owns it.
    let _ = pipeline.set_state(gst::State::Null);
    result
}

/// A fallback container name from the file name's extension.
fn extension_of(name_hint: Option<&str>) -> Option<String> {
    let name = name_hint?;
    let (_, extension) = name.rsplit_once('.')?;
    (!extension.is_empty()).then(|| extension.to_ascii_lowercase())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn track(kind: TrackKind, id: u32, default: bool) -> TrackInfo {
        TrackInfo {
            kind,
            id,
            codec: "x".into(),
            language: None,
            title: None,
            default,
        }
    }

    fn table() -> Vec<TrackInfo> {
        vec![
            track(TrackKind::Video, 0, true),
            track(TrackKind::Audio, 1, false),
            track(TrackKind::Audio, 2, true),
            track(TrackKind::Subtitle, 3, false),
        ]
    }

    #[test]
    fn defaults_pick_the_flagged_track_or_the_first_and_leave_subtitles_off() {
        let tracks = table();
        let selection = Selection::defaults(&tracks, true);
        assert_eq!(selection.video, Some(0));
        assert_eq!(selection.audio, Some(2));
        assert_eq!(selection.subtitle, None);
        assert_eq!(selection.count(), 2);
        assert!(selection.includes(2) && !selection.includes(1));
        // Without a flag the first of the kind plays; muted hosts get no audio.
        let unflagged = vec![
            track(TrackKind::Video, 0, false),
            track(TrackKind::Audio, 5, false),
        ];
        assert_eq!(Selection::defaults(&unflagged, true).audio, Some(5));
        assert_eq!(Selection::defaults(&unflagged, false).audio, None);
        assert_eq!(Selection::defaults(&[], true), Selection::default());
    }

    #[test]
    fn selecting_a_track_checks_that_it_exists_and_is_of_that_kind() {
        let tracks = table();
        let base = Selection::defaults(&tracks, true);
        assert_eq!(
            base.with(&tracks, TrackKind::Audio, Some(1)).unwrap().audio,
            Some(1)
        );
        assert_eq!(
            base.with(&tracks, TrackKind::Audio, None).unwrap().audio,
            None
        );
        assert_eq!(
            base.with(&tracks, TrackKind::Subtitle, Some(3))
                .unwrap()
                .subtitle,
            Some(3)
        );
        assert_eq!(
            base.with(&tracks, TrackKind::Audio, Some(3)),
            Err(ProviderError::Unsupported)
        );
        assert_eq!(
            base.with(&tracks, TrackKind::Video, Some(99)),
            Err(ProviderError::Unsupported)
        );
        assert_eq!(
            base.with(&tracks, TrackKind::Video, None).unwrap().video,
            None
        );
    }

    #[test]
    fn a_collection_becomes_tracks_in_container_order_with_tags() {
        gst::init().unwrap();
        let stream = |id: &str, kind: gst::StreamType, flags: gst::StreamFlags| {
            gst::Stream::new(Some(id), None, kind, flags)
        };
        let video = stream("v", gst::StreamType::VIDEO, gst::StreamFlags::SELECT);
        let english = stream("a0", gst::StreamType::AUDIO, gst::StreamFlags::SELECT);
        let mut tags = gst::TagList::new();
        {
            let tags = tags.get_mut().unwrap();
            tags.add::<gst::tags::LanguageCode>(&"eng", gst::TagMergeMode::Replace);
            tags.add::<gst::tags::Title>(&"Main", gst::TagMergeMode::Replace);
            tags.add::<gst::tags::AudioCodec>(&"AAC", gst::TagMergeMode::Replace);
        }
        english.set_tags(Some(&tags));
        let japanese = stream("a1", gst::StreamType::AUDIO, gst::StreamFlags::empty());
        let mut name_only = gst::TagList::new();
        name_only
            .get_mut()
            .unwrap()
            .add::<gst::tags::LanguageName>(&"Japanese", gst::TagMergeMode::Replace);
        japanese.set_tags(Some(&name_only));
        let text = stream("t", gst::StreamType::TEXT, gst::StreamFlags::empty());
        let other = stream("c", gst::StreamType::CONTAINER, gst::StreamFlags::empty());
        let collection = gst::StreamCollection::builder(None)
            .stream(video)
            .stream(other)
            .stream(english)
            .stream(japanese)
            .stream(text)
            .build();
        let tracks = tracks_from(&collection);
        // The container stream keeps its position, so ids are positions.
        let ids: Vec<_> = tracks.iter().map(|track| (track.kind, track.id)).collect();
        assert_eq!(
            ids,
            vec![
                (TrackKind::Video, 0),
                (TrackKind::Audio, 2),
                (TrackKind::Audio, 3),
                (TrackKind::Subtitle, 4)
            ]
        );
        assert_eq!(tracks[1].language.as_deref(), Some("eng"));
        assert_eq!(tracks[1].title.as_deref(), Some("Main"));
        assert_eq!(tracks[1].codec, "AAC");
        assert!(tracks[1].default && !tracks[2].default);
        assert_eq!(tracks[2].language.as_deref(), Some("Japanese"));
        assert_eq!(tracks[0].codec, "unknown");
    }

    #[test]
    fn pipeline_errors_map_to_the_typed_errors() {
        gst::init().unwrap();
        let of = |error: gst::glib::Error| error_of(&error);
        assert_eq!(
            of(gst::glib::Error::new(
                gst::StreamError::TypeNotFound,
                "no type"
            )),
            ProviderError::Unsupported
        );
        assert_eq!(
            of(gst::glib::Error::new(
                gst::StreamError::CodecNotFound,
                "no decoder"
            )),
            ProviderError::DependencyMissing("no decoder".into())
        );
        assert_eq!(
            of(gst::glib::Error::new(
                gst::CoreError::MissingPlugin,
                "missing"
            )),
            ProviderError::DependencyMissing("missing".into())
        );
        assert_eq!(
            of(gst::glib::Error::new(gst::StreamError::Demux, "bad")),
            ProviderError::Corrupt("bad".into())
        );
        assert_eq!(
            of(gst::glib::Error::new(gst::ResourceError::Read, "eof")),
            ProviderError::Truncated
        );
        assert_eq!(
            of(gst::glib::Error::new(gst::CoreError::Failed, "odd")),
            ProviderError::Corrupt("odd".into())
        );
    }

    #[test]
    fn a_missing_plugin_message_names_what_is_missing() {
        gst::init().unwrap();
        let described = gst::Structure::builder("missing-plugin")
            .field("type", "decoder")
            .field("name", "ASF demuxer")
            .build();
        let text = missing_plugin(&described).unwrap();
        assert_eq!(text, "GStreamer is missing a decoder for ASF demuxer");
        // Without a description the caps that need the plugin are named.
        let by_caps = gst::Structure::builder("missing-plugin")
            .field("type", "decoder")
            .field("detail", gst::Caps::builder("video/x-wmv").build())
            .build();
        assert_eq!(
            missing_plugin(&by_caps).as_deref(),
            Some("GStreamer is missing a decoder for video/x-wmv")
        );
        assert_eq!(missing_plugin(&gst::Structure::new_empty("other")), None);
        let incomplete = gst::Structure::builder("missing-plugin")
            .field("type", "decoder")
            .build();
        assert_eq!(missing_plugin(&incomplete), None);
        let generic =
            ProviderError::DependencyMissing("Your installation is missing a plug-in".into());
        assert_eq!(
            naming_the_plugin(generic.clone(), Some(&text)),
            ProviderError::DependencyMissing(text)
        );
        assert_eq!(naming_the_plugin(generic.clone(), None), generic);
        assert_eq!(
            naming_the_plugin(ProviderError::Unsupported, Some("x")),
            ProviderError::Unsupported
        );
    }

    #[test]
    fn file_names_give_a_container_fallback() {
        assert_eq!(extension_of(Some("Clip.MKV")).as_deref(), Some("mkv"));
        assert_eq!(extension_of(Some("noext")), None);
        assert_eq!(extension_of(Some("trailing.")), None);
        assert_eq!(extension_of(None), None);
    }

    struct Memory(Vec<u8>);

    impl ByteSource for Memory {
        fn len(&self) -> Option<u64> {
            Some(self.0.len() as u64)
        }

        fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
            let start = usize::try_from(offset)
                .unwrap_or(usize::MAX)
                .min(self.0.len());
            // Short reads on purpose: sources may return less than asked.
            let count = buf.len().min(self.0.len() - start).min(5);
            buf[..count].copy_from_slice(&self.0[start..start + count]);
            Ok(count)
        }
    }

    #[test]
    fn reads_are_repeated_until_the_buffer_is_full_or_the_source_ends() {
        let source = Memory((0..20).collect());
        let mut buf = [0; 12];
        assert_eq!(read_full(&source, 3, &mut buf).unwrap(), 12);
        assert_eq!(buf[0], 3);
        assert_eq!(buf[11], 14);
        let mut buf = [0; 12];
        assert_eq!(read_full(&source, 15, &mut buf).unwrap(), 5);
        assert_eq!(read_full(&source, 40, &mut buf).unwrap(), 0);
    }

    #[test]
    fn empty_garbage_and_truncated_containers_fail_without_stalling() {
        use media_fixtures::{Clip, Container};

        super::super::live::init().unwrap();
        let assert_unreadable = |label: &str, bytes: Vec<u8>, hint: Option<&str>| {
            let err = probe(Arc::new(Memory(bytes)), hint).unwrap_err();
            assert!(
                !matches!(&err, ProviderError::Corrupt(text) if text.contains("timed out")),
                "{label}: probe hit its own timeout: {err:?}"
            );
            assert!(
                matches!(
                    err,
                    ProviderError::Unsupported
                        | ProviderError::Corrupt(_)
                        | ProviderError::Truncated
                ),
                "{label}: unexpected {err:?}"
            );
        };

        assert_unreadable("empty", Vec::new(), Some("empty.mkv"));
        assert_unreadable("one-byte", vec![0x42], Some("tiny.mp4"));
        assert_unreadable(
            "garbage",
            (0..4096_u32).map(|n| (n * 7 % 251) as u8).collect(),
            Some("noise.mp4"),
        );

        let dir = tempfile::tempdir().unwrap();
        for (container, prefixes) in [
            (Container::Mp4, &[32_usize, 2000][..]),
            (Container::Mov, &[32_usize, 2000][..]),
            (Container::Mkv, &[32_usize][..]),
            (Container::Avi, &[32_usize, 2000][..]),
        ] {
            let mut clip = Clip::new(container);
            clip.seconds = 2;
            let path = clip.generate(dir.path()).unwrap();
            let full = std::fs::read(&path).unwrap();
            for &prefix in prefixes {
                let slice = full[..prefix.min(full.len())].to_vec();
                let hint = format!("cut.{}", container.extension());
                assert_unreadable(&format!("{container:?} ({prefix}B)"), slice, Some(&hint));
            }
        }
    }
}
