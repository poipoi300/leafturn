//! Audio output through a PulseAudio server (which PipeWire also speaks),
//! always to a named sink.
//!
//! There is no default device: [`PulseSink::open`] refuses an empty name and
//! a name the server does not know. The second check matters: asked to play
//! to a sink that does not exist, PipeWire's server quietly plays to its
//! default sink instead (measured in spike E), so naming a device does not by
//! itself keep a stream off the user's speakers. Tests and measurements name
//! a null sink; a player names the user's chosen output.

use std::io;
use std::time::Duration;

use std::cell::Cell;
use std::rc::Rc;

use libpulse_binding::callbacks::ListResult;
use libpulse_binding::context::{Context, FlagSet, State};
use libpulse_binding::def::BufferAttr;
use libpulse_binding::mainloop::standard::{IterateResult, Mainloop};
use libpulse_binding::operation::State as OperationState;
use libpulse_binding::sample::{Format, Spec};
use libpulse_binding::stream::Direction;
use libpulse_simple_binding::Simple;
use lt_format_api::stream::AudioFormat;

use super::PcmSink;

/// A playback stream on one named sink.
pub struct PulseSink {
    simple: Simple,
}

impl std::fmt::Debug for PulseSink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PulseSink").finish_non_exhaustive()
    }
}

fn io_error(error: impl std::fmt::Display) -> io::Error {
    io::Error::other(error.to_string())
}

/// The server-side buffer target: `target` of audio, with the other limits
/// left to the server.
fn buffer_attr(format: AudioFormat, target: Duration) -> BufferAttr {
    let per_second = u64::from(format.sample_rate) * u64::from(format.bytes_per_frame());
    let bytes =
        u32::try_from(per_second * u64::try_from(target.as_millis()).unwrap_or(u64::MAX) / 1000)
            .unwrap_or(u32::MAX);
    BufferAttr {
        maxlength: u32::MAX,
        tlength: bytes,
        prebuf: u32::MAX,
        minreq: u32::MAX,
        fragsize: u32::MAX,
    }
}

fn iterate(mainloop: &mut Mainloop) -> io::Result<()> {
    match mainloop.iterate(true) {
        IterateResult::Success(_) => Ok(()),
        IterateResult::Quit(_) => Err(io::Error::other("the audio server quit")),
        IterateResult::Err(error) => Err(io_error(error)),
    }
}

/// Asks the server whether a sink called `name` exists.
///
/// # Errors
///
/// The failure to reach the server.
pub fn sink_exists(name: &str) -> io::Result<bool> {
    let mut mainloop = Mainloop::new().ok_or_else(|| io::Error::other("no audio mainloop"))?;
    let mut context = Context::new(&mainloop, "leafturn sink check")
        .ok_or_else(|| io::Error::other("no audio context"))?;
    context
        .connect(None, FlagSet::NOFLAGS, None)
        .map_err(io_error)?;
    loop {
        iterate(&mut mainloop)?;
        match context.get_state() {
            State::Ready => break,
            State::Failed | State::Terminated => {
                return Err(io::Error::other("the audio server refused the connection"));
            }
            _ => {}
        }
    }
    let found = Rc::new(Cell::new(None));
    let answer = Rc::clone(&found);
    let operation = context
        .introspect()
        .get_sink_info_by_name(name, move |result| match result {
            ListResult::Item(_) => answer.set(Some(true)),
            ListResult::End | ListResult::Error => {
                answer.set(Some(answer.get().unwrap_or(false)));
            }
        });
    while operation.get_state() == OperationState::Running {
        iterate(&mut mainloop)?;
    }
    context.disconnect();
    Ok(found.get().unwrap_or(false))
}

impl PulseSink {
    /// Opens a playback stream named `stream_name` on the sink `sink`, with
    /// about `target` of audio buffered on the server.
    ///
    /// # Errors
    ///
    /// `InvalidInput` for an empty sink name or a format with no channels,
    /// `NotFound` when the server has no such sink, and the server's error
    /// when it is unreachable.
    pub fn open(
        sink: &str,
        stream_name: &str,
        format: AudioFormat,
        target: Duration,
    ) -> io::Result<Self> {
        if sink.is_empty() || format.channels == 0 || format.sample_rate == 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "a pulse stream needs an explicit sink and a format",
            ));
        }
        let channels = u8::try_from(format.channels)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "too many channels"))?;
        if !sink_exists(sink)? {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("the audio server has no sink named {sink}"),
            ));
        }
        let spec = Spec {
            format: Format::S16le,
            channels,
            rate: format.sample_rate,
        };
        let attr = buffer_attr(format, target);
        let simple = Simple::new(
            None,
            "leafturn",
            Direction::Playback,
            Some(sink),
            stream_name,
            &spec,
            None,
            Some(&attr),
        )
        .map_err(io_error)?;
        Ok(Self { simple })
    }
}

impl PcmSink for PulseSink {
    fn write(&mut self, pcm: &[u8]) -> io::Result<()> {
        self.simple.write(pcm).map_err(io_error)
    }

    fn latency(&mut self) -> io::Result<Duration> {
        let latency = self.simple.get_latency().map_err(io_error)?;
        Ok(Duration::from_micros(latency.0))
    }

    fn flush(&mut self) -> io::Result<()> {
        self.simple.flush().map_err(io_error)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FORMAT: AudioFormat = AudioFormat {
        sample_rate: 48_000,
        channels: 2,
    };

    #[test]
    fn a_stream_without_a_named_sink_is_refused_before_touching_the_server() {
        for (sink, format) in [
            ("", FORMAT),
            (
                "agent-test",
                AudioFormat {
                    channels: 0,
                    ..FORMAT
                },
            ),
            (
                "agent-test",
                AudioFormat {
                    sample_rate: 0,
                    ..FORMAT
                },
            ),
            (
                "agent-test",
                AudioFormat {
                    channels: 300,
                    ..FORMAT
                },
            ),
        ] {
            let error =
                PulseSink::open(sink, "test", format, Duration::from_millis(100)).unwrap_err();
            assert_eq!(
                error.kind(),
                io::ErrorKind::InvalidInput,
                "{sink:?} {format:?}"
            );
        }
    }

    #[test]
    fn a_sink_the_server_does_not_have_is_refused_rather_than_replaced_by_its_default() {
        // With a server this is `NotFound`; without one the connection
        // fails. Either way no stream is created.
        let error = PulseSink::open(
            "no-such-sink-for-this-test",
            "test",
            FORMAT,
            Duration::from_millis(100),
        )
        .unwrap_err();
        assert!(matches!(
            error.kind(),
            io::ErrorKind::NotFound | io::ErrorKind::Other
        ));
        assert!(!sink_exists("no-such-sink-for-this-test").unwrap_or(false));
    }

    #[test]
    fn the_buffer_target_is_in_bytes_of_the_format() {
        let attr = buffer_attr(FORMAT, Duration::from_millis(100));
        assert_eq!(attr.tlength, 48_000 * 4 / 10);
        assert_eq!(attr.maxlength, u32::MAX);
        let huge = buffer_attr(FORMAT, Duration::from_secs(1_000_000));
        assert_eq!(huge.tlength, u32::MAX);
    }
}
