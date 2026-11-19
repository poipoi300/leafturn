//! libmpv's `mpv_node` tree as an owned Rust value, and the container
//! facts the backend reads out of it.

use std::ffi::{CStr, c_char};

use libmpv2_sys as sys;
use lt_format_api::stream::{TrackInfo, TrackKind};

/// A property or command result.
#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    /// No value, or an unavailable property.
    None,
    /// A flag.
    Flag(bool),
    /// An integer.
    Int(i64),
    /// A floating point number.
    Double(f64),
    /// A string, UTF-8 as libmpv reports it.
    Str(String),
    /// An array.
    List(Vec<Value>),
    /// A map, in libmpv's (unspecified) order.
    Map(Vec<(String, Value)>),
}

impl Value {
    /// The entry named `key` of a map.
    #[must_use]
    pub fn get(&self, key: &str) -> Option<&Self> {
        match self {
            Self::Map(entries) => entries
                .iter()
                .find_map(|(name, value)| (name == key).then_some(value)),
            _ => None,
        }
    }

    /// The text of a string value.
    #[must_use]
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::Str(text) => Some(text),
            _ => None,
        }
    }

    /// Any number as a float.
    #[must_use]
    #[allow(clippy::cast_precision_loss)] // Property values are far below 2^53.
    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Self::Double(number) => Some(*number),
            Self::Int(number) => Some(*number as f64),
            _ => None,
        }
    }

    /// An integer value.
    #[must_use]
    pub const fn as_i64(&self) -> Option<i64> {
        match self {
            Self::Int(number) => Some(*number),
            _ => None,
        }
    }

    /// A flag value.
    #[must_use]
    pub const fn as_bool(&self) -> Option<bool> {
        match self {
            Self::Flag(flag) => Some(*flag),
            _ => None,
        }
    }

    /// Copies a node libmpv filled in.
    ///
    /// # Safety
    ///
    /// `node` must be a valid, initialised `mpv_node` whose pointers are
    /// valid for the format it declares, as libmpv returns them.
    pub unsafe fn from_node(node: &sys::mpv_node) -> Self {
        // SAFETY: the caller promises the node is as libmpv left it, and each
        // arm reads the union member its format names.
        unsafe {
            match node.format {
                sys::mpv_format_MPV_FORMAT_STRING | sys::mpv_format_MPV_FORMAT_OSD_STRING => {
                    Self::Str(owned(node.u.string))
                }
                sys::mpv_format_MPV_FORMAT_FLAG => Self::Flag(node.u.flag != 0),
                sys::mpv_format_MPV_FORMAT_INT64 => Self::Int(node.u.int64),
                sys::mpv_format_MPV_FORMAT_DOUBLE => Self::Double(node.u.double_),
                sys::mpv_format_MPV_FORMAT_NODE_ARRAY | sys::mpv_format_MPV_FORMAT_NODE_MAP => {
                    let Some(list) = node.u.list.as_ref() else {
                        return Self::None;
                    };
                    let count = usize::try_from(list.num).unwrap_or(0);
                    if node.format == sys::mpv_format_MPV_FORMAT_NODE_ARRAY {
                        Self::List(
                            (0..count)
                                .map(|at| Self::from_node(&*list.values.add(at)))
                                .collect(),
                        )
                    } else {
                        Self::Map(
                            (0..count)
                                .map(|at| {
                                    (
                                        owned(*list.keys.add(at)),
                                        Self::from_node(&*list.values.add(at)),
                                    )
                                })
                                .collect(),
                        )
                    }
                }
                _ => Self::None,
            }
        }
    }
}

/// Copies a C string, empty for null.
///
/// # Safety
///
/// `text` is null or a valid NUL-terminated string.
pub unsafe fn owned(text: *const c_char) -> String {
    if text.is_null() {
        return String::new();
    }
    // SAFETY: non-null and NUL-terminated by the caller's promise.
    unsafe { CStr::from_ptr(text) }
        .to_string_lossy()
        .into_owned()
}

/// One entry of libmpv's `track-list`, as the backend uses it.
#[derive(Clone, Debug, PartialEq)]
pub struct Track {
    /// What the protocol reports to the host.
    pub info: TrackInfo,
    /// libmpv's own id, per type, as `aid` and `sid` take it.
    pub mpv_id: i64,
    /// Coded picture width, for video tracks.
    pub width: u32,
    /// Coded picture height, for video tracks.
    pub height: u32,
    /// Nominal frame rate, 0 when unknown.
    pub fps: f64,
}

/// The tracks of a `track-list` value. Track ids are the container's stream
/// indices (`ff-index`), which are unique across kinds, and fall back to the
/// position in the list when a demuxer has none. Entries of an unknown type
/// and cover-art "video" tracks are left out.
#[must_use]
pub fn parse_tracks(list: &Value) -> Vec<Track> {
    let Value::List(entries) = list else {
        return Vec::new();
    };
    let mut tracks: Vec<Track> = entries
        .iter()
        .enumerate()
        .filter_map(|(position, entry)| {
            let kind = match entry.get("type")?.as_str()? {
                "video" => TrackKind::Video,
                "audio" => TrackKind::Audio,
                "sub" => TrackKind::Subtitle,
                _ => return None,
            };
            if entry.get("albumart").and_then(Value::as_bool) == Some(true) {
                return None;
            }
            let text = |key| {
                entry
                    .get(key)
                    .and_then(Value::as_str)
                    .filter(|text| !text.is_empty())
                    .map(str::to_owned)
            };
            let number = |key| {
                entry
                    .get(key)
                    .and_then(Value::as_i64)
                    .and_then(|value| u32::try_from(value).ok())
            };
            let id = number("ff-index").unwrap_or_else(|| u32::try_from(position).unwrap_or(0));
            Some(Track {
                info: TrackInfo {
                    kind,
                    id,
                    codec: text("codec").unwrap_or_default(),
                    language: text("lang"),
                    title: text("title"),
                    default: entry.get("default").and_then(Value::as_bool) == Some(true),
                },
                mpv_id: entry.get("id").and_then(Value::as_i64)?,
                width: number("demux-w").unwrap_or(0),
                height: number("demux-h").unwrap_or(0),
                fps: entry
                    .get("demux-fps")
                    .and_then(Value::as_f64)
                    .unwrap_or(0.0),
            })
        })
        .collect();
    tracks.sort_by_key(|track| track.info.id);
    tracks
}

#[cfg(test)]
mod tests {
    use super::*;

    fn map(entries: Vec<(&str, Value)>) -> Value {
        Value::Map(
            entries
                .into_iter()
                .map(|(key, value)| (key.to_owned(), value))
                .collect(),
        )
    }

    fn text(value: &str) -> Value {
        Value::Str(value.to_owned())
    }

    fn sample() -> Value {
        Value::List(vec![
            map(vec![
                ("id", Value::Int(2)),
                ("type", text("audio")),
                ("ff-index", Value::Int(2)),
                ("codec", text("opus")),
                ("lang", text("jpn")),
                ("default", Value::Flag(false)),
            ]),
            map(vec![
                ("id", Value::Int(1)),
                ("type", text("video")),
                ("ff-index", Value::Int(0)),
                ("codec", text("h264")),
                ("demux-w", Value::Int(640)),
                ("demux-h", Value::Int(360)),
                ("demux-fps", Value::Double(30.0)),
                ("default", Value::Flag(true)),
            ]),
            map(vec![
                ("id", Value::Int(1)),
                ("type", text("sub")),
                ("ff-index", Value::Int(3)),
                ("codec", text("subrip")),
                ("lang", text("eng")),
                ("title", text("English")),
            ]),
            map(vec![("id", Value::Int(9)), ("type", text("data"))]),
            map(vec![
                ("id", Value::Int(2)),
                ("type", text("video")),
                ("albumart", Value::Flag(true)),
            ]),
            map(vec![("type", text("audio"))]),
        ])
    }

    #[test]
    fn tracks_are_listed_in_container_order_with_their_details() {
        let tracks = parse_tracks(&sample());
        let ids: Vec<(TrackKind, u32, i64)> = tracks
            .iter()
            .map(|track| (track.info.kind, track.info.id, track.mpv_id))
            .collect();
        assert_eq!(
            ids,
            vec![
                (TrackKind::Video, 0, 1),
                (TrackKind::Audio, 2, 2),
                (TrackKind::Subtitle, 3, 1),
            ]
        );
        let video = &tracks[0];
        assert_eq!((video.width, video.height), (640, 360));
        assert!((video.fps - 30.0).abs() < 1e-9);
        assert!(video.info.default);
        assert_eq!(tracks[1].info.language.as_deref(), Some("jpn"));
        assert_eq!(tracks[2].info.title.as_deref(), Some("English"));
        assert_eq!(tracks[2].info.codec, "subrip");
    }

    #[test]
    fn a_track_without_a_stream_index_is_numbered_by_position() {
        let list = Value::List(vec![map(vec![
            ("id", Value::Int(1)),
            ("type", text("audio")),
        ])]);
        assert_eq!(parse_tracks(&list)[0].info.id, 0);
    }

    #[test]
    fn anything_but_a_list_has_no_tracks() {
        assert!(parse_tracks(&Value::None).is_empty());
        assert!(parse_tracks(&text("x")).is_empty());
    }

    #[test]
    fn accessors_read_only_their_own_kind_of_value() {
        let value = map(vec![("n", Value::Int(3)), ("f", Value::Double(1.5))]);
        assert_eq!(value.get("n").and_then(Value::as_i64), Some(3));
        assert_eq!(value.get("n").and_then(Value::as_f64), Some(3.0));
        assert_eq!(value.get("f").and_then(Value::as_f64), Some(1.5));
        assert_eq!(value.get("f").and_then(Value::as_i64), None);
        assert_eq!(value.get("missing"), None);
        assert_eq!(Value::Int(1).get("n"), None);
        assert_eq!(Value::Flag(true).as_bool(), Some(true));
        assert_eq!(Value::Int(1).as_bool(), None);
        assert_eq!(Value::Int(1).as_str(), None);
    }

    #[test]
    fn nodes_libmpv_returns_are_copied_whole() {
        use std::ffi::CString;
        let key = CString::new("lang").unwrap();
        let word = CString::new("eng").unwrap();
        let mut leaf = sys::mpv_node {
            u: sys::mpv_node__bindgen_ty_1 {
                string: word.as_ptr().cast_mut(),
            },
            format: sys::mpv_format_MPV_FORMAT_STRING,
        };
        let mut keys = [key.as_ptr().cast_mut()];
        let mut list = sys::mpv_node_list {
            num: 1,
            values: &raw mut leaf,
            keys: keys.as_mut_ptr(),
        };
        let root = sys::mpv_node {
            u: sys::mpv_node__bindgen_ty_1 {
                list: &raw mut list,
            },
            format: sys::mpv_format_MPV_FORMAT_NODE_MAP,
        };
        // SAFETY: the node, its list and the strings outlive the call.
        let value = unsafe { Value::from_node(&root) };
        assert_eq!(value, map(vec![("lang", text("eng"))]));
        let array = sys::mpv_node {
            u: sys::mpv_node__bindgen_ty_1 {
                list: &raw mut list,
            },
            format: sys::mpv_format_MPV_FORMAT_NODE_ARRAY,
        };
        // SAFETY: as above.
        assert_eq!(
            unsafe { Value::from_node(&array) },
            Value::List(vec![text("eng")])
        );
        for (format, expected) in [
            (sys::mpv_format_MPV_FORMAT_FLAG, Value::Flag(true)),
            (sys::mpv_format_MPV_FORMAT_NONE, Value::None),
        ] {
            let simple = sys::mpv_node {
                u: sys::mpv_node__bindgen_ty_1 { flag: 1 },
                format,
            };
            // SAFETY: a flag or no payload reads no pointer.
            assert_eq!(unsafe { Value::from_node(&simple) }, expected);
        }
        let empty = sys::mpv_node {
            u: sys::mpv_node__bindgen_ty_1 {
                list: std::ptr::null_mut(),
            },
            format: sys::mpv_format_MPV_FORMAT_NODE_ARRAY,
        };
        // SAFETY: a null list is handled before any read.
        assert_eq!(unsafe { Value::from_node(&empty) }, Value::None);
        // SAFETY: a null string is the empty string.
        assert_eq!(unsafe { owned(std::ptr::null()) }, "");
    }
}
