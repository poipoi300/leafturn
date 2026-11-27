//! Image copy against a private headless sway, read back with `wl-paste`.
//!
//! Each test starts its own sway in a fresh runtime directory with every
//! display variable cleared, checks through `/proc` that the compositor's
//! environment holds only that directory, and talks to it by socket path.
//! Nothing reaches the user's session or clipboard. Needs `sway` and
//! `wl-clipboard` on `PATH`.

#![cfg(target_os = "linux")]

use std::{
    collections::HashMap,
    ffi::OsString,
    fs::{self, File},
    os::unix::{ffi::OsStrExt, fs::PermissionsExt, net::UnixStream, process::CommandExt},
    path::PathBuf,
    process::{Child, Command, Output, Stdio},
    thread,
    time::{Duration, Instant},
};

use lt_platform::clipboard::{
    ImagePng,
    wayland::{ClipboardError, ClipboardOptions, DataControl, WaylandClipboard},
};
use rustix::process::{Pid, Signal, kill_process_group};
use tempfile::TempDir;

/// Variables that would point a client at the user's own session.
const SESSION_VARIABLES: [&str; 4] = ["WAYLAND_DISPLAY", "DISPLAY", "NIRI_SOCKET", "SWAYSOCK"];

/// A headless sway in its own runtime directory, stopped on drop.
struct Session {
    runtime: TempDir,
    display: OsString,
    /// The shell sway runs under. sway carries file capabilities, which make
    /// its own `/proc/<pid>/environ` unreadable; its parent shell's is the
    /// environment sway inherited.
    shell: Child,
}

impl Session {
    fn start() -> Self {
        for tool in ["sway", "wl-paste", "wl-copy"] {
            assert!(
                on_path(tool),
                "{tool} is not on PATH; install sway and wl-clipboard"
            );
        }
        // A Unix socket path must fit in 108 bytes, so stay out of long TMPDIRs.
        let runtime = tempfile::Builder::new()
            .prefix("lt-wl.")
            .tempdir_in("/tmp")
            .unwrap();
        fs::set_permissions(runtime.path(), fs::Permissions::from_mode(0o700)).unwrap();
        let config = runtime.path().join("sway.conf");
        fs::write(&config, "xwayland disable\n").unwrap();
        let log = File::create(runtime.path().join("sway.log")).unwrap();
        let shell = Command::new("sh")
            .args(["-c", "\"$@\"; exit $?", "sh", "sway", "-c"])
            .arg(&config)
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", runtime.path())
            .env("XDG_RUNTIME_DIR", runtime.path())
            .env("WLR_BACKENDS", "headless")
            .env("WLR_LIBINPUT_NO_DEVICES", "1")
            .env("WLR_RENDERER", "pixman")
            .stdin(Stdio::null())
            .stdout(log.try_clone().unwrap())
            .stderr(log)
            .process_group(0)
            .spawn()
            .unwrap();
        let mut session = Self {
            runtime,
            display: OsString::new(),
            shell,
        };
        session.display = session.wait_for_socket();
        // The shell can temporarily split environment entries at '=' during
        // startup. Once sway listens, the shell has finished that parsing.
        session.assert_isolated();
        session
    }

    fn assert_isolated(&self) {
        let raw = fs::read(format!("/proc/{}/environ", self.shell.id())).unwrap();
        let environment: HashMap<&[u8], &[u8]> = raw
            .split(|byte| *byte == 0)
            .filter_map(|entry| {
                let split = entry.iter().position(|byte| *byte == b'=')?;
                Some((&entry[..split], &entry[split + 1..]))
            })
            .collect();
        assert_eq!(
            environment.get(&b"XDG_RUNTIME_DIR"[..]).copied(),
            Some(self.runtime.path().as_os_str().as_bytes()),
        );
        for variable in SESSION_VARIABLES {
            assert!(
                !environment.contains_key(variable.as_bytes()),
                "{variable} leaked into the compositor"
            );
        }
    }

    fn wait_for_socket(&mut self) -> OsString {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let socket = fs::read_dir(self.runtime.path())
                .unwrap()
                .find_map(|entry| {
                    let name = entry.unwrap().file_name();
                    let text = name.to_string_lossy();
                    let numbered = text
                        .strip_prefix("wayland-")
                        .is_some_and(|n| n.bytes().all(|b| b.is_ascii_digit()));
                    numbered.then_some(name)
                });
            // The socket file exists from bind(); wait until sway listens.
            if let Some(socket) = socket
                && UnixStream::connect(self.runtime.path().join(&socket)).is_ok()
            {
                return socket;
            }
            let exited = self.shell.try_wait().unwrap();
            assert!(
                exited.is_none() && Instant::now() < deadline,
                "sway did not start: {}",
                self.log()
            );
            thread::sleep(Duration::from_millis(20));
        }
    }

    fn socket(&self) -> PathBuf {
        self.runtime.path().join(&self.display)
    }

    fn log(&self) -> String {
        fs::read_to_string(self.runtime.path().join("sway.log")).unwrap_or_default()
    }

    /// A clipboard client confined to this session.
    fn client(&self, program: &str) -> Command {
        let mut command = Command::new("timeout");
        command
            .args(["10", program])
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", self.runtime.path())
            .env("XDG_RUNTIME_DIR", self.runtime.path())
            .env("WAYLAND_DISPLAY", &self.display)
            .stdin(Stdio::null());
        command
    }

    fn paste(&self, args: &[&str]) -> Output {
        self.client("wl-paste").args(args).output().unwrap()
    }

    fn pasted_png(&self) -> Vec<u8> {
        let output = self.paste(&["--no-newline", "--type", "image/png"]);
        assert!(
            output.status.success(),
            "wl-paste failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        output.stdout
    }

    fn offered_types(&self) -> Vec<String> {
        let output = self.paste(&["--list-types"]);
        String::from_utf8_lossy(&output.stdout)
            .lines()
            .map(str::to_owned)
            .collect()
    }

    fn connect(&self, protocols: Vec<DataControl>) -> Result<WaylandClipboard, ClipboardError> {
        let options = ClipboardOptions {
            protocols,
            ..ClipboardOptions::default()
        };
        WaylandClipboard::connect_to(&self.socket(), &options)
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        if !matches!(self.shell.try_wait(), Ok(None)) {
            return;
        }
        let group = Pid::from_child(&self.shell);
        let _ = kill_process_group(group, Signal::TERM);
        let deadline = Instant::now() + Duration::from_secs(5);
        while matches!(self.shell.try_wait(), Ok(None)) && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(20));
        }
        if matches!(self.shell.try_wait(), Ok(None)) {
            let _ = kill_process_group(group, Signal::KILL);
            let _ = self.shell.wait();
        }
    }
}

fn on_path(tool: &str) -> bool {
    std::env::var_os("PATH")
        .is_some_and(|path| std::env::split_paths(&path).any(|dir| dir.join(tool).is_file()))
}

/// A valid RGBA PNG of `side`² pixels whose noise defeats compression, so a
/// paste overflows a pipe buffer many times over.
fn noisy_png(side: u32, seed: u32) -> Vec<u8> {
    let mut encoded = Vec::new();
    let mut encoder = png::Encoder::new(&mut encoded, side, side);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header().unwrap();
    let mut state = seed | 1;
    let pixels: Vec<u8> = (0..side * side * 4)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            state.to_le_bytes()[0]
        })
        .collect();
    writer.write_image_data(&pixels).unwrap();
    writer.finish().unwrap();
    encoded
}

fn copy(clipboard: &WaylandClipboard, bytes: &[u8]) -> Result<(), ClipboardError> {
    pollster::block_on(clipboard.copy_image(ImagePng::new(bytes.to_vec()).unwrap()))
}

fn assert_round_trip(protocols: Vec<DataControl>, expected: DataControl) {
    let session = Session::start();
    let clipboard = session.connect(protocols).unwrap();
    assert_eq!(clipboard.protocol(), expected);
    let image = noisy_png(320, 7);
    assert!(
        image.len() > 256 * 1024,
        "the image must exceed several pipe buffers"
    );
    copy(&clipboard, &image).unwrap();
    let types = session.offered_types();
    assert_eq!(
        types.first().map(String::as_str),
        Some("image/png"),
        "{types:?}"
    );
    // Every paste gets the whole image, not only the first.
    for _ in 0..2 {
        let pasted = session.pasted_png();
        assert_eq!(pasted.len(), image.len());
        assert!(pasted == image, "wl-paste returned different bytes");
    }
    eprintln!(
        "{expected:?}: wl-paste --type image/png returned {} bytes, byte-identical",
        image.len()
    );
}

/// Whether this sway offers `ext-data-control-v1`, which arrived with
/// wlroots 0.19 in sway 1.11.
fn sway_offers_ext_data_control() -> bool {
    let output = Command::new("sway").arg("--version").output().unwrap();
    let text = String::from_utf8_lossy(&output.stdout);
    let version = text.trim().rsplit(' ').next().unwrap_or_default();
    let mut parts = version
        .split(['.', '-'])
        .map(|part| part.parse::<u32>().unwrap_or(0));
    (parts.next().unwrap_or(0), parts.next().unwrap_or(0)) >= (1, 11)
}

#[test]
fn ext_data_control_copy_round_trips_through_wl_paste() {
    if sway_offers_ext_data_control() {
        assert_round_trip(vec![DataControl::Ext], DataControl::Ext);
    } else {
        let error = Session::start()
            .connect(vec![DataControl::Ext])
            .unwrap_err();
        assert!(matches!(error, ClipboardError::Unsupported), "{error:?}");
        eprintln!("this sway predates ext-data-control-v1 and reports it unsupported");
    }
}

#[test]
fn the_default_preference_takes_ext_and_falls_back_to_wlr() {
    let expected = if sway_offers_ext_data_control() {
        DataControl::Ext
    } else {
        DataControl::Wlr
    };
    assert_round_trip(ClipboardOptions::default().protocols, expected);
}

#[test]
fn wlr_data_control_copy_round_trips_through_wl_paste() {
    assert_round_trip(vec![DataControl::Wlr], DataControl::Wlr);
}

#[test]
fn replacement_supersession_and_drop_keep_the_clipboard_consistent() {
    let session = Session::start();
    let clipboard = session
        .connect(ClipboardOptions::default().protocols)
        .unwrap();
    let first = noisy_png(64, 1);
    copy(&clipboard, &first).unwrap();

    // Another client takes the selection; our source is cancelled.
    let mut other = session
        .client("wl-copy")
        .args(["--foreground", "--type", "text/plain", "other"])
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    // wl-copy adds its own text aliases beside the type it was given.
    while !session
        .offered_types()
        .iter()
        .any(|mime| mime == "text/plain")
    {
        assert!(
            Instant::now() < deadline,
            "wl-copy never took the selection"
        );
        thread::sleep(Duration::from_millis(20));
    }

    // Two copies in a row: the later one wins and the clipboard holds it.
    let second = noisy_png(64, 2);
    let third = noisy_png(64, 3);
    let superseded = clipboard.copy_image(ImagePng::new(second).unwrap());
    let latest = clipboard.copy_image(ImagePng::new(third.clone()).unwrap());
    let earlier = pollster::block_on(superseded);
    assert!(
        matches!(earlier, Ok(()) | Err(ClipboardError::Superseded)),
        "{earlier:?}"
    );
    pollster::block_on(latest).unwrap();
    assert!(
        !session
            .offered_types()
            .iter()
            .any(|mime| mime == "text/plain")
    );
    assert!(session.pasted_png() == third);
    // Losing the selection ends wl-copy's foreground server.
    assert!(other.wait().unwrap().success());

    // Dropping the clipboard withdraws its copy instead of leaving a dead owner.
    drop(clipboard);
    assert!(session.offered_types().is_empty());
}

#[test]
fn an_unconfirmed_copy_fails_and_is_withdrawn() {
    let session = Session::start();
    let options = ClipboardOptions {
        confirm_timeout: Duration::ZERO,
        ..ClipboardOptions::default()
    };
    let clipboard = WaylandClipboard::connect_to(&session.socket(), &options).unwrap();
    let protocol = clipboard.protocol();
    assert_eq!(
        format!("{clipboard:?}"),
        format!("WaylandClipboard {{ protocol: {protocol:?}, .. }}")
    );
    let error = copy(&clipboard, &noisy_png(8, 6)).unwrap_err();
    assert!(matches!(error, ClipboardError::NotConfirmed), "{error:?}");
    // A copy reported as failed must not linger on the clipboard either.
    assert!(session.offered_types().is_empty());
}

#[test]
fn a_compositor_without_the_wanted_protocol_is_unsupported() {
    let session = Session::start();
    let error = session.connect(Vec::new()).unwrap_err();
    assert!(matches!(error, ClipboardError::Unsupported), "{error:?}");
    assert!(error.to_string().contains("no data-control protocol"));
}

#[test]
fn a_copy_after_the_compositor_exits_fails_instead_of_hanging() {
    let mut session = Session::start();
    let clipboard = session
        .connect(ClipboardOptions::default().protocols)
        .unwrap();
    let group = Pid::from_child(&session.shell);
    kill_process_group(group, Signal::KILL).unwrap();
    session.shell.wait().unwrap();
    let error = copy(&clipboard, &noisy_png(8, 4)).unwrap_err();
    assert!(
        matches!(error, ClipboardError::Disconnected(_)),
        "{error:?}"
    );
    // The worker has stopped; later copies fail at once.
    let error = copy(&clipboard, &noisy_png(8, 5)).unwrap_err();
    assert!(
        matches!(error, ClipboardError::Disconnected(_)),
        "{error:?}"
    );
}
