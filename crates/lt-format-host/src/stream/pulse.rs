//! Audio output through a PulseAudio server (which PipeWire also speaks).
//!
//! [`PulseSink::open`] plays to a named sink and refuses an empty name and a
//! name the server does not know. The second check matters: asked to play
//! to a sink that does not exist, PipeWire's server quietly plays to its
//! default sink instead (measured in spike E), so naming a device does not by
//! itself keep a stream off the user's speakers. Tests and measurements name
//! a null sink. The reader's video player has no output setting yet, so it
//! plays to the server's default output through [`PulseSink::open_default`],
//! as any desktop player does; a chosen output needs a setting (and its RFC).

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

fn connect(server: Option<&str>, name: &str) -> io::Result<(Mainloop, Context)> {
    if server == Some("") {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "audio server address cannot be empty",
        ));
    }
    let mut mainloop = Mainloop::new().ok_or_else(|| io::Error::other("no audio mainloop"))?;
    let mut context =
        Context::new(&mainloop, name).ok_or_else(|| io::Error::other("no audio context"))?;
    context
        .connect(server, FlagSet::NOAUTOSPAWN, None)
        .map_err(io_error)?;
    loop {
        iterate(&mut mainloop)?;
        match context.get_state() {
            State::Ready => return Ok((mainloop, context)),
            State::Failed | State::Terminated => {
                return Err(io::Error::other("the audio server refused the connection"));
            }
            _ => {}
        }
    }
}

/// Asks the server whether a sink called `name` exists.
///
/// # Errors
///
/// The failure to reach the server.
pub fn sink_exists(name: &str) -> io::Result<bool> {
    sink_exists_on(None, name)
}

/// Asks `server` (or the default server when `None`) whether a sink called
/// `name` exists.
///
/// # Errors
///
/// `InvalidInput` when `server` is `Some("")`, and the failure to reach the
/// server.
pub fn sink_exists_on(server: Option<&str>, name: &str) -> io::Result<bool> {
    let (mut mainloop, mut context) = connect(server, "leafturn sink check")?;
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
        Self::open_on(None, sink, stream_name, format, target)
    }

    /// Opens a playback stream named `stream_name` on `sink` against `server`
    /// (or the default server when `None`).
    ///
    /// # Errors
    ///
    /// `InvalidInput` for an empty server address, empty sink name, or invalid
    /// format, `NotFound` when the server has no such sink, and the server's
    /// error when it is unreachable.
    pub fn open_on(
        server: Option<&str>,
        sink: &str,
        stream_name: &str,
        format: AudioFormat,
        target: Duration,
    ) -> io::Result<Self> {
        if server == Some("") || sink.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "a pulse stream needs an explicit sink and server",
            ));
        }
        Self::open_playback(server, Some(sink), stream_name, format, target)
    }

    /// Opens playback on the default server's default output: the user's
    /// own speakers. Only the reader's player calls it; nothing a test runs
    /// may.
    ///
    /// # Errors
    ///
    /// `InvalidInput` for an invalid format, and the server's error when it
    /// is unreachable.
    pub fn open_default(
        stream_name: &str,
        format: AudioFormat,
        target: Duration,
    ) -> io::Result<Self> {
        Self::open_default_on(None, stream_name, format, target)
    }

    /// Opens playback on the default output of `server` (or the default
    /// server when `None`).
    ///
    /// # Errors
    ///
    /// As [`Self::open_default`], and `InvalidInput` for an empty address.
    pub fn open_default_on(
        server: Option<&str>,
        stream_name: &str,
        format: AudioFormat,
        target: Duration,
    ) -> io::Result<Self> {
        if server == Some("") {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "a pulse server address cannot be empty",
            ));
        }
        Self::open_playback(server, None, stream_name, format, target)
    }

    fn open_playback(
        server: Option<&str>,
        sink: Option<&str>,
        stream_name: &str,
        format: AudioFormat,
        target: Duration,
    ) -> io::Result<Self> {
        if format.channels == 0 || format.sample_rate == 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "a pulse stream needs a format with channels and a rate",
            ));
        }
        let channels = u8::try_from(format.channels)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "too many channels"))?;
        if let Some(sink) = sink
            && !sink_exists_on(server, sink)?
        {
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
            server,
            "leafturn",
            Direction::Playback,
            sink,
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

#[cfg(any(test, feature = "testing"))]
mod private {
    use std::cell::RefCell;
    use std::fs::{self, DirBuilder, File};
    use std::io;
    use std::os::unix::fs::DirBuilderExt;
    use std::path::{Path, PathBuf};
    use std::process::{Child, Command, Stdio};
    use std::rc::Rc;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{Duration, Instant};

    use libpulse_binding::callbacks::ListResult;
    use libpulse_binding::operation::State as OperationState;
    use rustix::process::{Pid, Signal, kill_process};

    use super::{connect, iterate};

    static NEXT_ID: AtomicU64 = AtomicU64::new(0);

    /// A private PipeWire + PulseAudio server bound to an isolated runtime
    /// directory with only one virtual null sink and zero hardware devices.
    ///
    /// Both `pipewire` (with `libpipewire-module-protocol-pulse` and zero
    /// hardware SPA libraries) and a policy-only, stateless, hardware-disabled
    /// `wireplumber` (needed so PipeWire links dynamic playback and monitor
    /// streams to the null sink) run with a cleared environment inside a
    /// private `0700` directory and are terminated and reaped on [`Drop`].
    #[derive(Debug)]
    pub struct PrivateAudioServer {
        runtime_dir: PathBuf,
        pulse_server: String,
        sink_name: String,
        pipewire: Option<Child>,
        wireplumber: Option<Child>,
    }

    pub(super) fn validate_socket_path(path: &Path) -> io::Result<()> {
        if path.as_os_str().len() >= 104 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "private audio socket path exceeds AF_UNIX limit ({} >= 104): {}",
                    path.as_os_str().len(),
                    path.display()
                ),
            ));
        }
        Ok(())
    }

    fn validate_sink_name(name: &str) -> io::Result<()> {
        let valid = !name.is_empty()
            && name.len() <= 128
            && name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'));
        if valid {
            Ok(())
        } else {
            Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("invalid private audio sink name: {name:?}"),
            ))
        }
    }

    fn make_private_dir() -> io::Result<PathBuf> {
        let base = std::env::temp_dir();
        let pid = std::process::id();
        loop {
            let seq = NEXT_ID.fetch_add(1, Ordering::Relaxed);
            let dir = base.join(format!("lta-{pid}-{seq}"));
            match DirBuilder::new().mode(0o700).create(&dir) {
                Ok(()) => return Ok(dir),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(error),
            }
        }
    }

    fn pipewire_config(sink_name: &str) -> String {
        format!(
            r#"context.properties = {{
    core.daemon = true
    core.name = pipewire-0
    support.dbus = false
    default.clock.rate = 48000
    default.clock.allowed-rates = [ 48000 ]
    default.clock.quantum = 1024
    settings.check-quantum = true
    settings.check-rate = true
}}
context.spa-libs = {{
    audio.convert.* = audioconvert/libspa-audioconvert
    audio.adapt = audioconvert/libspa-audioconvert
    support.* = support/libspa-support
}}
context.modules = [
    {{ name = libpipewire-module-protocol-native }}
    {{ name = libpipewire-module-metadata }}
    {{ name = libpipewire-module-spa-node-factory }}
    {{ name = libpipewire-module-client-node }}
    {{ name = libpipewire-module-access }}
    {{ name = libpipewire-module-adapter }}
    {{ name = libpipewire-module-link-factory }}
    {{ name = libpipewire-module-protocol-pulse }}
]
pulse.properties = {{
    server.address = [ "unix:native" ]
    pulse.allow-module-loading = false
}}
stream.properties = {{
    adapter.auto-port-config = {{ mode = dsp }}
}}
context.objects = [
    {{ factory = spa-node-factory
        args = {{
            factory.name = support.node.driver
            node.name = Dummy-Driver
            node.group = pipewire.dummy
            priority.driver = 20000
        }}
    }}
    {{ factory = adapter
        args = {{
            factory.name = support.null-audio-sink
            node.name = "{sink_name}"
            node.description = "Leafturn private null sink"
            media.class = "Audio/Sink"
            audio.rate = 48000
            audio.channels = 2
            audio.position = [ FL FR ]
            monitor.channel-volumes = true
            monitor.passthrough = true
            adapter.auto-port-config = {{
                mode = dsp
                monitor = true
                control = false
                position = preserve
            }}
        }}
    }}
]
"#
        )
    }

    const WIREPLUMBER_PROFILE: &str = r#"wireplumber.profiles = {
  leafturn-test = {
    inherits = [ policy, mixin.systemwide-session, mixin.stateless ]
    support.dbus = disabled
    support.system-dbus = disabled
    support.mpris = disabled
    support.logind = disabled
    hardware.audio = disabled
    hardware.bluetooth = disabled
    hardware.video-capture = disabled
  }
}
"#;

    fn isolated_command(program: &str, runtime_dir: &Path, log_path: &Path) -> io::Result<Command> {
        let log = File::create(log_path)?;
        let log_err = log.try_clone()?;
        let path = std::env::var_os("PATH").unwrap_or_else(|| "/usr/bin:/bin".into());
        let mut command = Command::new(program);
        command
            .env_clear()
            .env("PATH", path)
            .env("HOME", runtime_dir.join("home"))
            .env("XDG_RUNTIME_DIR", runtime_dir)
            .env("XDG_CONFIG_HOME", runtime_dir.join("config"))
            .env("XDG_STATE_HOME", runtime_dir.join("state"))
            .env("XDG_CACHE_HOME", runtime_dir.join("cache"))
            .env("PIPEWIRE_RUNTIME_DIR", runtime_dir)
            .stdin(Stdio::null())
            .stdout(Stdio::from(log))
            .stderr(Stdio::from(log_err));
        Ok(command)
    }

    fn stop_child(child: &mut Child) {
        if let Ok(raw) = i32::try_from(child.id())
            && let Some(pid) = Pid::from_raw(raw)
        {
            let _ = kill_process(pid, Signal::TERM);
        }
        let deadline = Instant::now() + Duration::from_millis(500);
        while Instant::now() < deadline {
            if child.try_wait().ok().flatten().is_some() {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let _ = child.kill();
        let _ = child.wait();
    }

    pub(super) fn check_only_null_sink(
        default_sink: Option<&str>,
        sinks: &[(String, bool)],
        expected: &str,
    ) -> io::Result<bool> {
        if let Some((name, _)) = sinks.iter().find(|(_, is_null)| !*is_null) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("private audio server exposed non-null sink {name}"),
            ));
        }
        Ok(default_sink == Some(expected) && sinks.len() == 1 && sinks[0].0 == expected)
    }

    fn server_ready_with_only_null_sink(pulse_server: &str, sink_name: &str) -> io::Result<bool> {
        let (mut mainloop, mut context) = connect(Some(pulse_server), "leafturn ready check")?;
        let default_sink = Rc::new(RefCell::new(None::<String>));
        let default_slot = Rc::clone(&default_sink);
        let info_op = context.introspect().get_server_info(move |info| {
            *default_slot.borrow_mut() = info.default_sink_name.as_deref().map(ToOwned::to_owned);
        });
        while info_op.get_state() == OperationState::Running {
            iterate(&mut mainloop)?;
        }

        let sinks = Rc::new(RefCell::new(Vec::<(String, bool)>::new()));
        let sinks_slot = Rc::clone(&sinks);
        let list_op = context.introspect().get_sink_info_list(move |result| {
            if let ListResult::Item(sink) = result {
                let name = sink.name.as_deref().unwrap_or_default().to_owned();
                let is_null = sink.proplist.get_str("factory.name").as_deref()
                    == Some("support.null-audio-sink");
                sinks_slot.borrow_mut().push((name, is_null));
            }
        });
        while list_op.get_state() == OperationState::Running {
            iterate(&mut mainloop)?;
        }
        context.disconnect();

        check_only_null_sink(default_sink.borrow().as_deref(), &sinks.borrow(), sink_name)
    }

    pub(super) fn ensure_running(child: &mut Child, name: &str) -> io::Result<()> {
        match child.try_wait()? {
            Some(status) => Err(io::Error::other(format!(
                "private {name} exited early ({status})"
            ))),
            None => Ok(()),
        }
    }

    impl PrivateAudioServer {
        /// Starts a private PipeWire + PulseAudio server exposing only the
        /// virtual null sink `sink_name`.
        ///
        /// # Errors
        ///
        /// `InvalidInput` when `sink_name` is invalid, or an I/O error if
        /// `pipewire` / `wireplumber` cannot start or become ready.
        pub fn start(sink_name: &str) -> io::Result<Self> {
            validate_sink_name(sink_name)?;
            let runtime_dir = make_private_dir()?;
            let pulse_socket = runtime_dir.join("pulse/native");
            let pulse_server = format!("unix:{}", pulse_socket.display());
            // Construct the Drop guard immediately so any early setup or spawn
            // failure removes `runtime_dir` and reaps any started child.
            let mut server = Self {
                runtime_dir,
                pulse_server,
                sink_name: sink_name.to_owned(),
                pipewire: None,
                wireplumber: None,
            };
            validate_socket_path(&pulse_socket)?;

            for sub in [
                "home",
                "config/pipewire",
                "config/wireplumber/wireplumber.conf.d",
                "state",
                "cache",
            ] {
                fs::create_dir_all(server.runtime_dir.join(sub))?;
            }
            let pw_conf = server.runtime_dir.join("config/pipewire/private.conf");
            fs::write(&pw_conf, pipewire_config(sink_name))?;
            fs::write(
                server
                    .runtime_dir
                    .join("config/wireplumber/wireplumber.conf.d/99-private-policy.conf"),
                WIREPLUMBER_PROFILE,
            )?;
            fs::write(
                server.runtime_dir.join("pulse-client.conf"),
                "autospawn = no\n",
            )?;

            let mut pw_cmd = isolated_command(
                "pipewire",
                &server.runtime_dir,
                &server.runtime_dir.join("pipewire.log"),
            )?;
            pw_cmd
                .env(
                    "PIPEWIRE_CONFIG_DIR",
                    server.runtime_dir.join("config/pipewire"),
                )
                .args(["-c"])
                .arg(&pw_conf);
            server.pipewire = Some(pw_cmd.spawn()?);

            let pw_socket = server.runtime_dir.join("pipewire-0");
            let deadline = Instant::now() + Duration::from_secs(5);
            while !(pw_socket.exists() && pulse_socket.exists()) {
                if let Some(pw) = server.pipewire.as_mut() {
                    ensure_running(pw, "pipewire")?;
                }
                if Instant::now() >= deadline {
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "private pipewire sockets did not appear",
                    ));
                }
                std::thread::sleep(Duration::from_millis(20));
            }

            let mut wp_cmd = isolated_command(
                "wireplumber",
                &server.runtime_dir,
                &server.runtime_dir.join("wireplumber.log"),
            )?;
            wp_cmd.args(["-p", "leafturn-test"]);
            server.wireplumber = Some(wp_cmd.spawn()?);

            let ready_deadline = Instant::now() + Duration::from_secs(5);
            while Instant::now() < ready_deadline {
                if let Some(pw) = server.pipewire.as_mut() {
                    ensure_running(pw, "pipewire")?;
                }
                if let Some(wp) = server.wireplumber.as_mut() {
                    ensure_running(wp, "wireplumber")?;
                }
                match server_ready_with_only_null_sink(&server.pulse_server, &server.sink_name) {
                    Ok(true) => return Ok(server),
                    Err(error) if error.kind() == io::ErrorKind::InvalidData => return Err(error),
                    Ok(false) | Err(_) => std::thread::sleep(Duration::from_millis(25)),
                }
            }
            Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "private audio server did not become ready with its null sink",
            ))
        }

        /// The `PULSE_SERVER` address (`unix:<runtime_dir>/pulse/native`).
        #[must_use]
        pub fn pulse_server(&self) -> &str {
            &self.pulse_server
        }

        /// The isolated `XDG_RUNTIME_DIR` hosting this server's sockets.
        #[must_use]
        pub fn runtime_dir(&self) -> &Path {
            &self.runtime_dir
        }

        /// The virtual null sink name created on this server.
        #[must_use]
        pub fn sink_name(&self) -> &str {
            &self.sink_name
        }

        /// The monitor source name (`<sink_name>.monitor`) for capturing
        /// audio played to the null sink.
        #[must_use]
        pub fn monitor_source(&self) -> String {
            format!("{}.monitor", self.sink_name)
        }

        /// The `(pipewire_pid, wireplumber_pid)` pair for teardown checks.
        #[must_use]
        pub fn pids(&self) -> (u32, u32) {
            (
                self.pipewire.as_ref().map_or(0, Child::id),
                self.wireplumber.as_ref().map_or(0, Child::id),
            )
        }

        /// Configures `command` to talk exclusively to this private audio
        /// server, clearing user audio/D-Bus variables.
        pub fn apply_env<'a>(&self, command: &'a mut Command) -> &'a mut Command {
            command
                .env("HOME", self.runtime_dir.join("home"))
                .env("XDG_RUNTIME_DIR", &self.runtime_dir)
                .env("PIPEWIRE_RUNTIME_DIR", &self.runtime_dir)
                .env("PULSE_SERVER", &self.pulse_server)
                .env("PULSE_SINK", &self.sink_name)
                .env(
                    "PULSE_CLIENTCONFIG",
                    self.runtime_dir.join("pulse-client.conf"),
                )
                .env_remove("DBUS_SESSION_BUS_ADDRESS")
                .env_remove("DBUS_SYSTEM_BUS_ADDRESS")
        }
    }

    impl Drop for PrivateAudioServer {
        fn drop(&mut self) {
            if let Some(mut wp) = self.wireplumber.take() {
                stop_child(&mut wp);
            }
            if let Some(mut pw) = self.pipewire.take() {
                stop_child(&mut pw);
            }
            let _ = fs::remove_dir_all(&self.runtime_dir);
        }
    }
}

#[cfg(any(test, feature = "testing"))]
pub use private::PrivateAudioServer;

#[cfg(test)]
mod tests {
    use super::*;

    const FORMAT: AudioFormat = AudioFormat {
        sample_rate: 48_000,
        channels: 2,
    };

    #[test]
    fn a_stream_without_a_named_sink_is_refused_before_touching_the_server() {
        for (server, sink, format) in [
            (None, "", FORMAT),
            (Some(""), "agent-test", FORMAT),
            (
                None,
                "agent-test",
                AudioFormat {
                    channels: 0,
                    ..FORMAT
                },
            ),
            (
                None,
                "agent-test",
                AudioFormat {
                    sample_rate: 0,
                    ..FORMAT
                },
            ),
            (
                None,
                "agent-test",
                AudioFormat {
                    channels: 300,
                    ..FORMAT
                },
            ),
        ] {
            let error =
                PulseSink::open_on(server, sink, "test", format, Duration::from_millis(100))
                    .unwrap_err();
            assert_eq!(
                error.kind(),
                io::ErrorKind::InvalidInput,
                "{server:?} {sink:?} {format:?}"
            );
        }
        assert_eq!(
            sink_exists_on(Some(""), "agent-test").unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
        for (server, format) in [
            (Some(""), FORMAT),
            (
                Some("unix:/nonexistent"),
                AudioFormat {
                    channels: 0,
                    ..FORMAT
                },
            ),
        ] {
            let error =
                PulseSink::open_default_on(server, "test", format, Duration::from_millis(100))
                    .unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::InvalidInput, "{server:?}");
        }
        for bad_sink in ["", "bad name", "bad\"quote", "bad/slash"] {
            assert_eq!(
                PrivateAudioServer::start(bad_sink).unwrap_err().kind(),
                io::ErrorKind::InvalidInput,
                "{bad_sink:?}"
            );
        }
    }

    #[test]
    fn an_unreachable_private_server_fails_without_touching_the_user_server() {
        let dir = tempfile::tempdir().unwrap();
        let missing = format!("unix:{}", dir.path().join("no-server").display());
        let error = PulseSink::open_on(
            Some(&missing),
            "agent-test",
            "test",
            FORMAT,
            Duration::from_millis(100),
        )
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::Other);
        assert!(sink_exists_on(Some(&missing), "agent-test").is_err());
    }

    #[test]
    fn private_audio_server_serves_only_its_null_sink_and_accepts_pcm_streams() {
        let server = PrivateAudioServer::start("agent-test").unwrap();
        let addr = server.pulse_server().to_owned();
        let runtime_dir = server.runtime_dir().to_path_buf();
        let (pw_pid, wp_pid) = server.pids();
        assert!(addr.starts_with("unix:"));
        assert!(!addr.contains("/run/user/"), "leaked user runtime: {addr}");
        assert_eq!(server.sink_name(), "agent-test");
        assert_eq!(server.monitor_source(), "agent-test.monitor");
        assert!(pw_pid > 0 && wp_pid > 0);

        assert!(sink_exists_on(Some(&addr), "agent-test").unwrap());
        assert!(!sink_exists_on(Some(&addr), "no-such-sink-for-this-test").unwrap());
        let missing = PulseSink::open_on(
            Some(&addr),
            "no-such-sink-for-this-test",
            "test",
            FORMAT,
            Duration::from_millis(100),
        )
        .unwrap_err();
        assert_eq!(missing.kind(), io::ErrorKind::NotFound);

        let mut sink = PulseSink::open_on(
            Some(&addr),
            "agent-test",
            "unit-test",
            FORMAT,
            Duration::from_millis(100),
        )
        .unwrap();
        assert!(format!("{sink:?}").contains("PulseSink"));
        // 20 ms of stereo s16le silence.
        let pcm = vec![0_u8; 48_000 / 50 * 4];
        sink.write(&pcm).unwrap();
        let _ = sink.latency().unwrap();
        sink.flush().unwrap();

        // The player's default output on this server is its only sink.
        let mut player =
            PulseSink::open_default_on(Some(&addr), "player", FORMAT, Duration::from_millis(100))
                .unwrap();
        player.write(&pcm).unwrap();

        drop(player);
        drop(sink);
        drop(server);

        assert!(!std::path::Path::new(&format!("/proc/{pw_pid}")).exists());
        assert!(!std::path::Path::new(&format!("/proc/{wp_pid}")).exists());
        assert!(!runtime_dir.exists());
    }

    #[test]
    fn readiness_rejects_non_null_sinks_and_early_child_exit() {
        let mixed = vec![
            ("alsa_output.pci".to_owned(), false),
            ("agent-test".to_owned(), true),
        ];
        let err =
            private::check_only_null_sink(Some("agent-test"), &mixed, "agent-test").unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        assert!(err.to_string().contains("alsa_output.pci"));

        let only_null = vec![("agent-test".to_owned(), true)];
        assert!(!private::check_only_null_sink(None, &only_null, "agent-test").unwrap());
        assert!(
            private::check_only_null_sink(Some("agent-test"), &only_null, "agent-test").unwrap()
        );

        let mut exited = std::process::Command::new("false").spawn().unwrap();
        let _ = exited.wait().unwrap();
        let err = private::ensure_running(&mut exited, "pipewire").unwrap_err();
        assert!(err.to_string().contains("exited early"));

        let long_path = std::path::PathBuf::from(format!("/{}/pulse/native", "a".repeat(100)));
        assert_eq!(
            private::validate_socket_path(&long_path)
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidInput
        );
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
