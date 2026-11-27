//! Pitch-preserving time stretch of interleaved `s16` PCM through FFmpeg's
//! `atempo` filter, for playback rates other than 1×.
//!
//! One `atempo` keeps quality best between 0.5× and 2×, so rates outside
//! that range chain several. The stage sits after resampling, so it always
//! sees the host's rate and channel count.

use ffmpeg_next::format::Sample;
use ffmpeg_next::format::sample::Type;
use ffmpeg_next::{ChannelLayout, Error as FfError, filter, frame};
use lt_format_api::ProviderError;
use lt_format_api::stream::{MAX_RATE_MILLI, MIN_RATE_MILLI};

/// The `atempo` steps for `milli`, each within 0.5× to 2×, joined into a
/// filter chain; `None` at normal speed.
#[must_use]
pub fn chain(milli: u32) -> Option<String> {
    let milli = milli.clamp(MIN_RATE_MILLI, MAX_RATE_MILLI);
    if milli == 1000 {
        return None;
    }
    let mut left = f64::from(milli) / 1000.0;
    let mut steps = Vec::new();
    while left > 2.0 {
        steps.push("atempo=2".to_owned());
        left /= 2.0;
    }
    while left < 0.5 {
        steps.push("atempo=0.5".to_owned());
        left /= 0.5;
    }
    if (left - 1.0).abs() > 1e-9 {
        steps.push(format!("atempo={left}"));
    }
    Some(steps.join(","))
}

fn failed(what: &str, error: FfError) -> ProviderError {
    ProviderError::Corrupt(format!("atempo {what}: {error}"))
}

/// FFmpeg's name for the default layout of `channels` channels, which the
/// source must announce exactly as the frames carry it.
fn layout_name(channels: u16) -> String {
    let layout = ChannelLayout::default(i32::from(channels));
    let mut name = [0_u8; 64];
    // SAFETY: the buffer is writable for its length; FFmpeg writes a
    // terminated string, truncated to fit.
    let written = unsafe {
        ffmpeg_next::ffi::av_channel_layout_describe(
            &raw const layout.0,
            name.as_mut_ptr().cast(),
            name.len(),
        )
    };
    let end = name.iter().position(|byte| *byte == 0).unwrap_or(0);
    if written <= 0 || end == 0 {
        return format!("{channels}c");
    }
    String::from_utf8_lossy(&name[..end]).into_owned()
}

/// A running time stretch.
pub struct Tempo {
    graph: filter::Graph,
    channels: u16,
    sample_rate: u32,
    /// Sample frames pushed so far: the input's timestamps.
    pushed: i64,
    output: frame::Audio,
}

impl std::fmt::Debug for Tempo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Tempo")
            .field("channels", &self.channels)
            .field("sample_rate", &self.sample_rate)
            .field("pushed", &self.pushed)
            .finish_non_exhaustive()
    }
}

impl Tempo {
    /// A stretch of `sample_rate` Hz, `channels`-channel `s16` to `milli`
    /// thousandths of normal speed, or `None` at normal speed.
    ///
    /// # Errors
    ///
    /// [`ProviderError::DependencyMissing`] when this FFmpeg lacks the
    /// filters, and [`ProviderError::Corrupt`] when the graph will not build.
    pub fn new(sample_rate: u32, channels: u16, milli: u32) -> Result<Option<Self>, ProviderError> {
        let Some(steps) = chain(milli) else {
            return Ok(None);
        };
        let find = |name: &str| {
            filter::find(name).ok_or_else(|| {
                ProviderError::DependencyMissing(format!("FFmpeg was built without {name}"))
            })
        };
        let mut graph = filter::Graph::new();
        let args = format!(
            "time_base=1/{sample_rate}:sample_rate={sample_rate}:sample_fmt=s16:channel_layout={}",
            layout_name(channels)
        );
        graph
            .add(&find("abuffer")?, "in", &args)
            .map_err(|error| failed("source", error))?;
        graph
            .add(&find("abuffersink")?, "out", "")
            .map_err(|error| failed("sink", error))?;
        // Every stretch ends in the format it started in, whatever the
        // filters prefer internally.
        let spec = format!("{steps},aformat=sample_fmts=s16:sample_rates={sample_rate}");
        graph
            .output("in", 0)
            .and_then(|parser| parser.input("out", 0))
            .and_then(|parser| parser.parse(&spec))
            .map_err(|error| failed("chain", error))?;
        graph.validate().map_err(|error| failed("graph", error))?;
        Ok(Some(Self {
            graph,
            channels,
            sample_rate,
            pushed: 0,
            output: frame::Audio::empty(),
        }))
    }

    fn bytes_per_frame(&self) -> usize {
        usize::from(self.channels) * 2
    }

    /// Stretches `pcm`, whole interleaved sample frames, and appends what the
    /// filter has ready to `out`.
    ///
    /// # Errors
    ///
    /// [`ProviderError::Corrupt`] when the filter fails.
    pub fn push(&mut self, pcm: &[u8], out: &mut Vec<u8>) -> Result<(), ProviderError> {
        let frames = pcm.len() / self.bytes_per_frame();
        if frames == 0 {
            return Ok(());
        }
        let layout = ChannelLayout::default(i32::from(self.channels));
        let mut input = frame::Audio::new(Sample::I16(Type::Packed), frames, layout);
        input.set_rate(self.sample_rate);
        input.set_pts(Some(self.pushed));
        let bytes = frames * self.bytes_per_frame();
        input.data_mut(0)[..bytes].copy_from_slice(&pcm[..bytes]);
        self.pushed += i64::try_from(frames).unwrap_or(i64::MAX);
        self.graph
            .get("in")
            .expect("the graph has its source")
            .source()
            .add(&input)
            .map_err(|error| failed("push", error))?;
        self.drain(out)
    }

    /// Ends the input and appends the filter's tail to `out`.
    ///
    /// # Errors
    ///
    /// [`ProviderError::Corrupt`] when the filter fails.
    pub fn finish(&mut self, out: &mut Vec<u8>) -> Result<(), ProviderError> {
        self.graph
            .get("in")
            .expect("the graph has its source")
            .source()
            .flush()
            .map_err(|error| failed("flush", error))?;
        self.drain(out)
    }

    fn drain(&mut self, out: &mut Vec<u8>) -> Result<(), ProviderError> {
        let mut sink = self.graph.get("out").expect("the graph has its sink");
        loop {
            match sink.sink().frame(&mut self.output) {
                Ok(()) => {
                    let bytes = self.output.samples() * self.bytes_per_frame();
                    out.extend_from_slice(&self.output.data(0)[..bytes]);
                }
                Err(FfError::Other { errno }) if errno == ffmpeg_next::error::EAGAIN => {
                    return Ok(());
                }
                Err(FfError::Eof) => return Ok(()),
                Err(error) => return Err(failed("pull", error)),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rates_split_into_steps_within_half_and_double_speed() {
        assert_eq!(chain(1000), None);
        assert_eq!(chain(1500).as_deref(), Some("atempo=1.5"));
        assert_eq!(chain(500).as_deref(), Some("atempo=0.5"));
        assert_eq!(chain(250).as_deref(), Some("atempo=0.5,atempo=0.5"));
        assert_eq!(chain(4000).as_deref(), Some("atempo=2,atempo=2"));
        assert_eq!(chain(3000).as_deref(), Some("atempo=2,atempo=1.5"));
        assert_eq!(chain(300).as_deref(), Some("atempo=0.5,atempo=0.6"));
        assert_eq!(chain(100).as_deref(), Some("atempo=0.5,atempo=0.5"));
        assert_eq!(chain(9000).as_deref(), Some("atempo=2,atempo=2"));
    }

    /// One second of a 440 Hz tone, 48 kHz stereo.
    fn tone() -> Vec<u8> {
        (0..48_000)
            .flat_map(|n| {
                let value = (f64::from(n) * std::f64::consts::TAU * 440.0 / 48_000.0).sin();
                #[expect(clippy::cast_possible_truncation)]
                let sample = (value * 8000.0) as i16;
                let bytes = sample.to_le_bytes();
                [bytes[0], bytes[1], bytes[0], bytes[1]]
            })
            .collect()
    }

    /// Zero crossings per second of the left channel: twice the pitch.
    fn crossings(pcm: &[u8], seconds: f64) -> f64 {
        let left: Vec<i16> = pcm
            .as_chunks::<4>()
            .0
            .iter()
            .map(|frame| i16::from_le_bytes([frame[0], frame[1]]))
            .collect();
        let count = left
            .windows(2)
            .filter(|pair| (pair[0] < 0) != (pair[1] < 0))
            .count();
        count as f64 / seconds
    }

    fn stretch(milli: u32) -> Vec<u8> {
        init();
        let mut tempo = Tempo::new(48_000, 2, milli).unwrap().unwrap();
        assert!(format!("{tempo:?}").contains("48000"));
        let input = tone();
        let mut out = Vec::new();
        for chunk in input.chunks(960 * 4) {
            tempo.push(chunk, &mut out).unwrap();
        }
        tempo.push(&[], &mut out).unwrap();
        tempo.finish(&mut out).unwrap();
        out
    }

    fn init() {
        let _ = ffmpeg_next::init();
    }

    #[test]
    fn a_stretch_changes_the_length_and_keeps_the_pitch() {
        for milli in [250, 500, 1500, 2000, 4000] {
            let out = stretch(milli);
            let seconds = out.len() as f64 / (48_000.0 * 4.0);
            let expected = 1000.0 / f64::from(milli);
            assert!(
                (seconds - expected).abs() < expected * 0.05 + 0.03,
                "{milli}: {seconds} s instead of {expected} s"
            );
            let pitch = crossings(&out, seconds) / 2.0;
            assert!((pitch - 440.0).abs() < 25.0, "{milli}: {pitch} Hz");
        }
    }

    #[test]
    fn layouts_are_named_as_ffmpeg_names_them() {
        assert_eq!(layout_name(1), "mono");
        assert_eq!(layout_name(2), "stereo");
        assert_eq!(layout_name(6), "5.1");
    }

    #[test]
    fn normal_speed_needs_no_stage() {
        init();
        assert!(Tempo::new(48_000, 2, 1000).unwrap().is_none());
        let mut mono = Tempo::new(44_100, 1, 2000).unwrap().unwrap();
        let mut out = Vec::new();
        mono.push(&[0; 4410 * 2], &mut out).unwrap();
        mono.finish(&mut out).unwrap();
        assert!(out.len() <= 4410 * 2);
        assert!(out.len() % 2 == 0);
    }
}
