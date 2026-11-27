//! Redistributable test clips for the media backends and spike E.
//!
//! Every clip is made from `ffmpeg` lavfi sources, so nothing is checked in
//! and nothing has a licence. The picture carries the conformance counter and
//! flash of [`lt_format_api::stream::pattern`]; the audio is a tone with a
//! 5 ms click at every second boundary, so a measurement can find both in
//! what the host sees and hears. Second audio tracks play a different tone,
//! and subtitles say which second they belong to.

use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

use lt_format_api::stream::pattern;

#[cfg(target_os = "linux")]
pub mod archive;

/// The container families of NeeView's media list.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Container {
    /// MPEG-4 part 14: H.264 and AAC.
    Mp4,
    /// Matroska: H.264 and Opus.
    Mkv,
    /// QuickTime: H.264 and AAC.
    Mov,
    /// AVI: MPEG-4 part 2 and MP3.
    Avi,
    /// ASF with Windows Media Video 7 and Audio.
    Asf,
    /// ASF with Windows Media Video 8 and Audio, as `.wmv`.
    Wmv,
}

impl Container {
    /// Every family.
    pub const ALL: [Self; 6] = [
        Self::Mp4,
        Self::Mkv,
        Self::Mov,
        Self::Avi,
        Self::Asf,
        Self::Wmv,
    ];

    /// The file extension, without the dot.
    #[must_use]
    pub const fn extension(self) -> &'static str {
        match self {
            Self::Mp4 => "mp4",
            Self::Mkv => "mkv",
            Self::Mov => "mov",
            Self::Avi => "avi",
            Self::Asf => "asf",
            Self::Wmv => "wmv",
        }
    }

    fn muxer(self) -> &'static str {
        match self {
            Self::Mp4 => "mp4",
            Self::Mkv => "matroska",
            Self::Mov => "mov",
            Self::Avi => "avi",
            Self::Asf | Self::Wmv => "asf",
        }
    }

    fn video_codec(self) -> &'static [&'static str] {
        match self {
            Self::Mp4 | Self::Mkv | Self::Mov => &[
                "-c:v", "libx264", "-preset", "veryfast", "-pix_fmt", "yuv420p",
            ],
            Self::Avi => &["-c:v", "mpeg4", "-vtag", "XVID", "-pix_fmt", "yuv420p"],
            Self::Asf => &["-c:v", "wmv1", "-pix_fmt", "yuv420p"],
            Self::Wmv => &["-c:v", "wmv2", "-pix_fmt", "yuv420p"],
        }
    }

    fn audio_codec(self) -> &'static [&'static str] {
        match self {
            Self::Mp4 | Self::Mov => &["-c:a", "aac", "-b:a", "128k"],
            Self::Mkv => &["-c:a", "libopus", "-b:a", "128k"],
            Self::Avi => &["-c:a", "libmp3lame", "-b:a", "128k"],
            Self::Asf | Self::Wmv => &["-c:a", "wmav2", "-b:a", "128k"],
        }
    }

    /// The subtitle codec the container can carry, if any.
    fn subtitle_codec(self) -> Option<&'static str> {
        match self {
            Self::Mp4 | Self::Mov => Some("mov_text"),
            Self::Mkv => Some("srt"),
            Self::Avi | Self::Asf | Self::Wmv => None,
        }
    }
}

/// What to generate.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Clip {
    /// Container family.
    pub container: Container,
    /// Picture width.
    pub width: u32,
    /// Picture height.
    pub height: u32,
    /// Frames per second.
    pub fps: u32,
    /// Length in seconds.
    pub seconds: u32,
    /// Audio tracks, 0 to 2. Track `n` plays 440 Hz times `n + 1`.
    pub audio_tracks: u32,
    /// Add an English subtitle track, where the container can carry one.
    pub subtitles: bool,
    /// Frames between keyframes.
    pub gop: u32,
    /// Constant rate factor for H.264; ignored by the other encoders.
    pub crf: u32,
    /// Strength of temporal noise added under the counter. Zero is the clean
    /// test card, which decodes unrealistically fast; 15 or more gives
    /// bitrates and decode costs closer to real footage.
    pub noise: u32,
}

impl Clip {
    /// A 640×360, 30 fps, 4 s clip with one audio track in `container`.
    #[must_use]
    pub const fn new(container: Container) -> Self {
        Self {
            container,
            width: 640,
            height: 360,
            fps: 30,
            seconds: 4,
            audio_tracks: 1,
            subtitles: false,
            gop: 30,
            crf: 26,
            noise: 0,
        }
    }

    /// The file name [`Clip::generate`] writes.
    #[must_use]
    pub fn file_name(&self) -> String {
        let noise = if self.noise > 0 {
            format!("-n{}", self.noise)
        } else {
            String::new()
        };
        format!(
            "{}x{}-{}fps-{}s-a{}{}-g{}{noise}.{}",
            self.width,
            self.height,
            self.fps,
            self.seconds,
            self.audio_tracks,
            if self.subtitles { "-sub" } else { "" },
            self.gop,
            self.container.extension()
        )
    }

    /// The text of the subtitle cue shown in second `n` of the clip.
    #[must_use]
    pub fn cue_text(second: u32) -> String {
        format!("second {second}")
    }

    /// SubRip text with one cue per second, from 0.1 s into it for 0.8 s.
    #[must_use]
    pub fn srt(&self) -> String {
        let stamp = |ms: u32| {
            format!(
                "{:02}:{:02}:{:02},{:03}",
                ms / 3_600_000,
                ms / 60_000 % 60,
                ms / 1000 % 60,
                ms % 1000
            )
        };
        (0..self.seconds)
            .map(|second| {
                format!(
                    "{}\n{} --> {}\n{}\n\n",
                    second + 1,
                    stamp(second * 1000 + 100),
                    stamp(second * 1000 + 900),
                    Self::cue_text(second)
                )
            })
            .collect()
    }

    fn audio_source(&self, track: u32) -> String {
        let hz = 440 * (track + 1);
        format!(
            "aevalsrc=if(lt(mod(t\\,1)\\,0.005)\\,sin(2*PI*2000*t)*0.9\\,sin(2*PI*{hz}*t)*0.2):s=48000:c=stereo:d={}",
            self.seconds
        )
    }

    /// The `ffmpeg` arguments that write this clip to `out`, with the
    /// subtitle file at `srt` when [`Clip::subtitles`] applies.
    #[must_use]
    pub fn ffmpeg_args(&self, srt: Option<&Path>, out: &Path) -> Vec<OsString> {
        let mut args: Vec<OsString> = ["-hide_banner", "-loglevel", "error", "-y"]
            .map(OsString::from)
            .into();
        let mut push = |values: &[&str]| args.extend(values.iter().map(OsString::from));
        push(&[
            "-f",
            "lavfi",
            "-i",
            &format!(
                "testsrc2=size={}x{}:rate={}:duration={}",
                self.width, self.height, self.fps, self.seconds
            ),
        ]);
        for track in 0..self.audio_tracks.min(2) {
            push(&["-f", "lavfi", "-i", &self.audio_source(track)]);
        }
        let with_subs = self.subtitles && self.container.subtitle_codec().is_some();
        let subtitle_input = self.audio_tracks.min(2) + 1;
        if let (true, Some(srt)) = (with_subs, srt) {
            push(&["-i"]);
            args.push(srt.into());
        }
        let mut push = |values: &[&str]| args.extend(values.iter().map(OsString::from));
        push(&["-map", "0:v"]);
        for track in 0..self.audio_tracks.min(2) {
            push(&["-map", &format!("{}:a", track + 1)]);
        }
        if with_subs {
            push(&["-map", &format!("{subtitle_input}:s")]);
        }
        let noise = if self.noise > 0 {
            format!("noise=alls={}:allf=t,", self.noise)
        } else {
            String::new()
        };
        push(&[
            "-vf",
            &format!(
                "{noise}{}",
                pattern::lavfi_filters(self.width, self.height, self.fps)
            ),
        ]);
        push(self.container.video_codec());
        push(&["-g", &self.gop.to_string(), "-bf", "0"]);
        if matches!(
            self.container,
            Container::Mp4 | Container::Mkv | Container::Mov
        ) {
            push(&["-crf", &self.crf.to_string()]);
        } else {
            push(&["-q:v", "5"]);
        }
        push(self.container.audio_codec());
        for (index, language) in ["eng", "jpn"]
            .iter()
            .enumerate()
            .take(self.audio_tracks.min(2) as usize)
        {
            push(&[
                &format!("-metadata:s:a:{index}"),
                &format!("language={language}"),
            ]);
        }
        if let (true, Some(codec)) = (with_subs, self.container.subtitle_codec()) {
            push(&["-c:s", codec, "-metadata:s:s:0", "language=eng"]);
        }
        push(&["-f", self.container.muxer()]);
        args.push(out.into());
        args
    }

    /// Writes the clip into `dir` and returns its path.
    ///
    /// # Errors
    ///
    /// `NotFound` when `ffmpeg` is not installed, and `Other` with ffmpeg's
    /// message when it rejects the clip.
    pub fn generate(&self, dir: &Path) -> io::Result<PathBuf> {
        let out = dir.join(self.file_name());
        let srt = dir.join(format!("{}.srt", self.file_name()));
        if self.subtitles {
            std::fs::write(&srt, self.srt())?;
        }
        // The command line's own libraries, even when the worker under test
        // runs against another FFmpeg build through LD_LIBRARY_PATH.
        let output = Command::new("ffmpeg")
            .env_remove("LD_LIBRARY_PATH")
            .args(self.ffmpeg_args(self.subtitles.then_some(srt.as_path()), &out))
            .output()?;
        if !output.status.success() {
            return Err(io::Error::other(format!(
                "ffmpeg failed for {}: {}",
                out.display(),
                String::from_utf8_lossy(&output.stderr)
            )));
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(clip: &Clip) -> Vec<String> {
        clip.ffmpeg_args(Some(Path::new("subs.srt")), Path::new("out.mkv"))
            .iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn names_say_what_the_clip_is() {
        let mut clip = Clip::new(Container::Mkv);
        clip.subtitles = true;
        assert_eq!(clip.file_name(), "640x360-30fps-4s-a1-sub-g30.mkv");
    }

    #[test]
    fn noise_is_added_under_the_counter_and_named_in_the_file() {
        let mut clip = Clip::new(Container::Mp4);
        assert!(!args(&clip).iter().any(|arg| arg.starts_with("noise=")));
        clip.noise = 15;
        let args = args(&clip);
        let chain = args.iter().find(|arg| arg.starts_with("noise=")).unwrap();
        assert!(chain.starts_with("noise=alls=15:allf=t,drawbox"));
        assert!(clip.file_name().contains("-n15."));
    }

    #[test]
    fn audio_and_subtitle_inputs_follow_the_requested_tracks() {
        let mut clip = Clip::new(Container::Mkv);
        clip.audio_tracks = 2;
        clip.subtitles = true;
        let args = args(&clip);
        assert_eq!(
            args.iter()
                .filter(|arg| arg.starts_with("aevalsrc"))
                .count(),
            2
        );
        assert!(args.windows(2).any(|pair| pair == ["-map", "3:s"]));
        assert!(args.contains(&"language=jpn".to_string()));
        assert!(args.contains(&"libopus".to_string()));
        assert!(args.windows(2).any(|pair| pair == ["-c:s", "srt"]));
    }

    #[test]
    fn containers_that_cannot_carry_subtitles_get_none() {
        let mut clip = Clip::new(Container::Avi);
        clip.subtitles = true;
        let args = args(&clip);
        assert!(!args.iter().any(|arg| arg == "-c:s"));
        assert!(!args.iter().any(|arg| arg == "subs.srt"));
    }

    #[test]
    fn a_silent_clip_maps_only_the_picture() {
        let mut clip = Clip::new(Container::Mp4);
        clip.audio_tracks = 0;
        let args = args(&clip);
        assert_eq!(args.iter().filter(|arg| *arg == "-map").count(), 1);
        assert!(!args.iter().any(|arg| arg.starts_with("aevalsrc")));
    }

    #[test]
    fn subtitles_cover_each_second_with_its_number() {
        let clip = Clip::new(Container::Mp4);
        let srt = clip.srt();
        assert!(srt.contains("00:00:00,100 --> 00:00:00,900\nsecond 0"));
        assert!(srt.contains("00:00:03,100 --> 00:00:03,900\nsecond 3"));
        assert_eq!(Clip::cue_text(7), "second 7");
    }

    #[test]
    fn every_container_family_generates_a_playable_file() {
        let dir = tempfile::tempdir().unwrap();
        for container in Container::ALL {
            let mut clip = Clip::new(container);
            clip.width = 320;
            clip.height = 180;
            clip.seconds = 2;
            clip.subtitles = true;
            let path = clip.generate(dir.path()).unwrap();
            assert!(path.metadata().unwrap().len() > 1000, "{container:?}");
        }
    }

    #[test]
    fn a_missing_encoder_is_an_error_not_an_empty_file() {
        let dir = tempfile::tempdir().unwrap();
        let mut clip = Clip::new(Container::Mp4);
        clip.width = 0;
        assert!(clip.generate(dir.path()).is_err());
    }
}
