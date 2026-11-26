//! The container matrix: what each backend does with each of NeeView's six
//! container families (PLAN §7, §13 spike E).

use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use lt_format_api::stream::{SeekMode, TrackKind, pattern};
use lt_format_host::stream::{MediaSession, StreamError};
use media_fixtures::{Clip, Container};

/// The PCM a session's sink received.
pub type Captured = Arc<Mutex<Vec<u8>>>;

/// What one backend did with one container.
#[derive(Clone, Debug, PartialEq)]
pub struct Cell {
    /// The container family.
    pub container: Container,
    /// Whether the worker opened it.
    pub opened: bool,
    /// Why not, or what failed after opening.
    pub error: Option<String>,
    /// Start-up to a bound stream, in milliseconds.
    pub open_ms: f64,
    /// From play to the first picture, in milliseconds.
    pub first_frame_ms: Option<f64>,
    /// Pictures shown during the probe.
    pub frames: usize,
    /// Whether their counters rose without a repeat.
    pub in_order: bool,
    /// Milliseconds of PCM the sink received, when the host plays audio.
    pub audio_ms: f64,
    /// Video, audio and subtitle tracks listed.
    pub tracks: (usize, usize, usize),
    /// Codecs of the first video and audio track.
    pub codecs: (String, String),
    /// The counter of the first picture after an exact seek to the middle of
    /// frame 60 (2.0167 s at 30 fps); 60 is exact.
    pub seek_landed: Option<u32>,
}

fn failed(container: Container, error: impl ToString, open_ms: f64) -> Cell {
    Cell {
        container,
        opened: false,
        error: Some(error.to_string()),
        open_ms,
        first_frame_ms: None,
        frames: 0,
        in_order: false,
        audio_ms: 0.0,
        tracks: (0, 0, 0),
        codecs: (String::new(), String::new()),
        seek_landed: None,
    }
}

/// Generates the clip for `container` in `dir`, starts it with `start`, plays
/// a second, checks order, audio and an exact seek.
pub fn probe_container(
    container: Container,
    dir: &Path,
    start: impl FnOnce(&Path) -> Result<(MediaSession, Captured), StreamError>,
) -> Cell {
    let mut clip = Clip::new(container);
    clip.seconds = 4;
    clip.audio_tracks = 2;
    clip.subtitles = true;
    let path = match clip.generate(dir) {
        Ok(path) => path,
        Err(error) => return failed(container, error, 0.0),
    };
    let opening = Instant::now();
    let (session, captured) = match start(&path) {
        Ok(started) => started,
        Err(error) => {
            return failed(container, error, opening.elapsed().as_secs_f64() * 1000.0);
        }
    };
    let open_ms = opening.elapsed().as_secs_f64() * 1000.0;
    let info = session.info().clone();
    let count = |kind| info.tracks.iter().filter(|t| t.kind == kind).count();
    let codec = |kind| {
        info.tracks
            .iter()
            .find(|t| t.kind == kind)
            .map(|t| t.codec.clone())
            .unwrap_or_default()
    };
    let mut cell = Cell {
        container,
        opened: true,
        error: None,
        open_ms,
        first_frame_ms: None,
        frames: 0,
        in_order: true,
        audio_ms: 0.0,
        tracks: (
            count(TrackKind::Video),
            count(TrackKind::Audio),
            count(TrackKind::Subtitle),
        ),
        codecs: (codec(TrackKind::Video), codec(TrackKind::Audio)),
        seek_landed: None,
    };
    if let Err(error) = session.play() {
        cell.error = Some(error.to_string());
        return cell;
    }
    let (began, mut last) = (Instant::now(), None);
    while began.elapsed() < Duration::from_millis(1200) && session.error().is_none() {
        if let Some(lease) = session.next_frame() {
            cell.first_frame_ms
                .get_or_insert(began.elapsed().as_secs_f64() * 1000.0);
            let counter = pattern::frame_index(
                lease.pixels(),
                lease.stride(),
                lease.width(),
                lease.height(),
            );
            cell.in_order &= counter.is_some() && last.is_none_or(|l| counter.unwrap_or(0) > l);
            last = counter.or(last);
            cell.frames += 1;
        }
        session.wait_activity(Duration::from_millis(3));
    }
    let bytes = captured.lock().map_or(0, |pcm| pcm.len());
    cell.audio_ms = bytes as f64 / (48_000.0 * 4.0) * 1000.0;
    if let Some(error) = session.error() {
        cell.error = Some(error.to_string());
        return cell;
    }
    if session
        .seek(crate::seek::mid_frame_us(60, 30), SeekMode::Exact)
        .is_ok()
    {
        let until = Instant::now() + Duration::from_secs(5);
        while Instant::now() < until {
            if let Some(lease) = session.next_frame() {
                cell.seek_landed = pattern::frame_index(
                    lease.pixels(),
                    lease.stride(),
                    lease.width(),
                    lease.height(),
                );
                break;
            }
            session.wait_activity(Duration::from_millis(2));
        }
    }
    cell
}

fn mark(ok: bool) -> &'static str {
    if ok { "yes" } else { "**no**" }
}

/// One Markdown table row per cell, for the report.
#[must_use]
pub fn markdown(backend: &str, cells: &[Cell]) -> String {
    let mut table = String::from(
        "| Backend | Container | Opens | Codecs (video / audio) | Open ms | First frame ms | In order | Audio ms (1.2 s) | V/A/S tracks | Exact seek to frame 60 |\n|---|---|---|---|---|---|---|---|---|---|\n",
    );
    for cell in cells {
        let detail = cell
            .error
            .as_deref()
            .map_or(String::new(), |e| format!(" ({e})"));
        table.push_str(&format!(
            "| {backend} | {:?} | {}{detail} | {} / {} | {:.0} | {} | {} | {:.0} | {}/{}/{} | {} |\n",
            cell.container,
            mark(cell.opened),
            cell.codecs.0,
            cell.codecs.1,
            cell.open_ms,
            cell.first_frame_ms.map_or("-".into(), |ms| format!("{ms:.0}")),
            mark(cell.in_order && cell.frames > 0),
            cell.audio_ms,
            cell.tracks.0,
            cell.tracks.1,
            cell.tracks.2,
            match cell.seek_landed {
                Some(60) => "yes".to_owned(),
                Some(other) => format!("**no** (landed on {other})"),
                None => "-".to_owned(),
            },
        ));
    }
    table
}

#[cfg(test)]
mod tests {
    use std::os::unix::net::UnixStream;
    use std::path::PathBuf;

    use lt_format_api::stream::{BackendKind, ClockMaster, StreamCaps};
    use lt_format_host::stream::testing::{Script, scripted_worker};
    use lt_format_host::stream::{StreamSource, StreamSpec};

    use super::*;

    fn scripted(_: &Path) -> Result<(MediaSession, Captured), StreamError> {
        let (ours, theirs) = UnixStream::pair().unwrap();
        // The worker ignores the clip, so the thread outlives only its socket.
        let _ = scripted_worker(theirs, Script::new(600));
        let caps = StreamCaps {
            max_width: 640,
            max_height: 360,
            max_fps: 0,
            audio: None,
            audio_lead_ms: 0,
            clock: ClockMaster::Host,
        };
        let source =
            StreamSource::from_span(std::fs::File::open("/dev/null").unwrap(), 0, 0, None).unwrap();
        let spec = StreamSpec::new(PathBuf::from("unused"), BackendKind::Synthetic);
        let session = MediaSession::attach(&spec, ours, &source, caps, None)?;
        Ok((session, Captured::default()))
    }

    #[test]
    fn a_container_that_plays_fills_in_every_column() {
        let dir = tempfile::tempdir().unwrap();
        let cell = probe_container(Container::Mp4, dir.path(), scripted);
        assert!(cell.opened, "{cell:?}");
        assert!(cell.in_order && cell.frames >= 10, "{cell:?}");
        assert!(cell.first_frame_ms.is_some());
        assert_eq!(cell.seek_landed, Some(60));
        assert_eq!(cell.audio_ms, 0.0);
        let table = markdown("scripted", &[cell]);
        assert!(table.contains("| scripted | Mp4 | yes |"), "{table}");
        assert!(table.contains("| yes |"), "{table}");
    }

    #[test]
    fn a_container_that_fails_to_open_is_a_row_with_its_reason() {
        let dir = tempfile::tempdir().unwrap();
        let cell = probe_container(Container::Avi, dir.path(), |_| {
            Err(StreamError::Worker(
                lt_format_api::ProviderError::Unsupported,
            ))
        });
        assert!(!cell.opened);
        let table = markdown("x", &[cell]);
        assert!(
            table.contains("**no** (worker failed: unsupported)"),
            "{table}"
        );
    }

    #[test]
    fn a_clip_ffmpeg_cannot_make_is_reported_before_any_worker_starts() {
        let cell = probe_container(Container::Mkv, Path::new("/nonexistent/dir"), |_| {
            panic!("no worker should start")
        });
        assert!(cell.error.unwrap().contains("No such file"));
    }
}
