//! Reader startup, XDND file drops and display scaling on a real X11 server.
//!
//! Each test starts its own headless sway with Xwayland in a fresh runtime
//! directory, launches `lt-app` with an environment that names only that X
//! display, and checks from `/proc` that the process and the X server belong
//! to the lane before any X11 request reaches the reader. Nothing appears on
//! the user's screens. The tests skip when sway or Xwayland is missing.
#![cfg(target_os = "linux")]

use std::{
    collections::HashMap,
    ffi::OsStr,
    fs::{self, File, Permissions},
    io::{Read as _, Write as _},
    os::unix::{fs::PermissionsExt as _, net::UnixStream},
    path::{Path, PathBuf},
    process::{Child, Command},
    time::{Duration, Instant},
};

use x11rb::{
    CURRENT_TIME, NONE,
    connection::Connection as _,
    protocol::{
        Event,
        xproto::{
            AtomEnum, ChangeWindowAttributesAux, ClientMessageEvent, ConnectionExt as _,
            CreateWindowAux, EventMask, KEY_PRESS_EVENT, KEY_RELEASE_EVENT, KeyButMask,
            KeyPressEvent, PropMode, SELECTION_NOTIFY_EVENT, SelectionNotifyEvent, Window,
            WindowClass,
        },
    },
    rust_connection::RustConnection,
    wrapper::ConnectionExt as _,
};

x11rb::atom_manager! {
    Atoms: AtomsCookie {
        _NET_CLIENT_LIST,
        _NET_WM_PID,
        _NET_WM_NAME,
        UTF8_STRING,
        RESOURCE_MANAGER,
        WM_PROTOCOLS,
        WM_DELETE_WINDOW,
        XdndAware,
        XdndEnter,
        XdndPosition,
        XdndStatus,
        XdndDrop,
        XdndFinished,
        XdndSelection,
        XdndActionCopy,
        TARGETS,
        TEXT_URI_LIST: b"text/uri-list",
    }
}

/// How long a lane, a window or a drop may take, generous for debug builds
/// under a parallel test run.
const PATIENCE: Duration = Duration::from_secs(60);
/// The window `lt-app` asks for, in logical pixels
/// (`lt_layout::workspace::DEFAULT_WINDOW_SIZE`), standalone or as the first
/// window of a new workspace.
const WINDOW: (u16, u16) = (900, 720);
/// The lane's only output: large enough that the window, at the largest
/// scale tested, is never clamped to the display.
const OUTPUT: (u32, u32) = (3840, 2160);
/// Environment that could point a child at the user's own session.
const SESSION_VARIABLES: [&str; 9] = [
    "WAYLAND_DISPLAY",
    "WAYLAND_SOCKET",
    "SWAYSOCK",
    "NIRI_SOCKET",
    "I3SOCK",
    "DBUS_SESSION_BUS_ADDRESS",
    "HYPRLAND_INSTANCE_SIGNATURE",
    "PULSE_SERVER",
    "PIPEWIRE_REMOTE",
];

/// Polls `probe` until it returns a value; panics after [`PATIENCE`].
fn eventually<T>(what: &str, mut probe: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + PATIENCE;
    loop {
        if let Some(value) = probe() {
            return value;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// The state letter of process `pid` in `/proc`, `None` once it is reaped.
fn process_state(pid: u32) -> Option<char> {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    stat.rsplit_once(") ")?.1.chars().next()
}

/// Panics with `log` once the child `pid` has exited: an unreaped child
/// stays a zombie, so a crash is seen at once instead of as a timeout.
fn assert_running(pid: u32, name: &str, log: &Path) {
    if matches!(process_state(pid), None | Some('Z')) {
        panic!(
            "{name} exited early; {}:\n{}",
            log.display(),
            fs::read_to_string(log).unwrap_or_default()
        );
    }
}

/// Sends `signal` (`-TERM`, `-KILL`) to `pid` through kill(1).
fn signal(pid: u32, name: &str) {
    let _ = Command::new("kill").args([name, &pid.to_string()]).status();
}

fn on_path(tool: &str) -> bool {
    std::env::var_os("PATH")
        .is_some_and(|path| std::env::split_paths(&path).any(|dir| dir.join(tool).is_file()))
}

/// A private headless sway whose Xwayland serves one X display.
struct Lane {
    sway: Child,
    /// The Xwayland serving `display`; wlroots double-forks it, so sway is
    /// not its parent and a killed sway would leave it running.
    xwayland: Option<u32>,
    display: String,
    runtime: PathBuf,
    directory: tempfile::TempDir,
}

impl Lane {
    /// Starts a lane, or returns `None` when sway or Xwayland is missing.
    /// Under CI, which installs both, a missing one fails the test instead.
    fn start() -> Option<Self> {
        let missing: Vec<_> = ["sway", "Xwayland"]
            .into_iter()
            .filter(|tool| !on_path(tool))
            .collect();
        if !missing.is_empty() {
            let missing = missing.join(" and ");
            assert!(
                std::env::var_os("CI").is_none(),
                "{missing} not on PATH; CI installs sway and xwayland for these tests"
            );
            eprintln!("skipped: {missing} not on PATH");
            return None;
        }
        // A Unix socket path holds at most 108 bytes, so the runtime
        // directory stays short whatever TMPDIR says.
        let directory = tempfile::Builder::new()
            .prefix("lt-x11-")
            .tempdir_in("/tmp")
            .unwrap();
        let runtime = directory.path().join("rt");
        fs::create_dir(&runtime).unwrap();
        fs::set_permissions(&runtime, Permissions::from_mode(0o700)).unwrap();
        let announced = directory.path().join("display");
        let config = directory.path().join("sway.conf");
        fs::write(
            &config,
            format!(
                "xwayland force\ndefault_border none\n\
                 output HEADLESS-1 mode {}x{} scale 1\n\
                 exec printf %s \"$DISPLAY\" > {}\n",
                OUTPUT.0,
                OUTPUT.1,
                announced.display()
            ),
        )
        .unwrap();
        let log_path = directory.path().join("sway.log");
        let log = File::create(&log_path).unwrap();
        let sway = Command::new("sway")
            .arg("-c")
            .arg(&config)
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", directory.path())
            .env("XDG_RUNTIME_DIR", &runtime)
            .env("WLR_BACKENDS", "headless")
            .env("WLR_LIBINPUT_NO_DEVICES", "1")
            .env(
                "WLR_RENDERER",
                std::env::var_os("WLR_RENDERER").unwrap_or_else(|| "pixman".into()),
            )
            .stdout(log.try_clone().unwrap())
            .stderr(log)
            .spawn()
            .expect("start sway");
        let mut lane = Self {
            sway,
            xwayland: None,
            display: String::new(),
            runtime,
            directory,
        };
        let sway = lane.sway.id();
        lane.display = eventually("sway to announce its Xwayland display", || {
            assert_running(sway, "sway", &log_path);
            fs::read_to_string(&announced)
                .ok()
                .filter(|display| display.starts_with(':'))
        });
        lane.xwayland = Some(eventually(
            "the lane's Xwayland serving its display",
            || {
                assert_running(sway, "sway", &log_path);
                lane.own_x_server()
            },
        ));
        Some(lane)
    }

    /// The pid of the Xwayland serving the lane's display from inside this
    /// lane's private runtime directory, if there is one. X display sockets
    /// live in `/tmp/.X11-unix` for every session, so the display number alone
    /// proves nothing, and wlroots double-forks Xwayland, so neither does its
    /// parent.
    fn own_x_server(&self) -> Option<u32> {
        fs::read_dir("/proc").ok()?.flatten().find_map(|entry| {
            let pid = entry.file_name().to_str()?.parse().ok()?;
            let arguments = fs::read(entry.path().join("cmdline")).ok()?;
            let mut arguments = arguments.split(|byte| *byte == 0);
            let serves = arguments
                .next()
                .is_some_and(|program| program.ends_with(b"Xwayland"))
                && arguments.next() == Some(self.display.as_bytes());
            (serves && self.runs_inside(pid)).then_some(pid)
        })
    }

    /// Whether process `pid` runs with this lane's runtime directory.
    fn runs_inside(&self, pid: u32) -> bool {
        let runtime = format!("XDG_RUNTIME_DIR={}", self.runtime.display());
        fs::read(format!("/proc/{pid}/environ"))
            .unwrap_or_default()
            .split(|byte| *byte == 0)
            .any(|variable| variable == runtime.as_bytes())
    }

    /// An isolated profile with the first-run importer dismissed.
    fn profile(&self, name: &str) -> PathBuf {
        let profile = self.directory.path().join(name);
        fs::create_dir(&profile).unwrap();
        lt_settings::neeview::apply::ProfileTarget::new(
            profile.join("config/leafturn"),
            profile.join("data/leafturn"),
        )
        .dismiss_first_run_import()
        .unwrap();
        profile
    }

    /// `lt-app` with `args`, its profile in `profile`, and an environment
    /// built from nothing but this lane's X display and runtime directory.
    fn app<I, S>(&self, profile: &Path, args: I) -> Command
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        let log = File::options()
            .create(true)
            .append(true)
            .open(profile.join("lt-app.log"))
            .unwrap();
        let mut command = Command::new(env!("CARGO_BIN_EXE_lt-app"));
        command
            .args(args)
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", profile)
            .env("XDG_CONFIG_HOME", profile.join("config"))
            .env("XDG_DATA_HOME", profile.join("data"))
            .env("XDG_CACHE_HOME", profile.join("cache"))
            .env("XDG_RUNTIME_DIR", &self.runtime)
            .env("DISPLAY", &self.display)
            .current_dir(profile)
            .stdout(log.try_clone().unwrap())
            .stderr(log);
        // An instrumented run writes the reader's coverage where the harness
        // says, not as `default.profraw` in the working directory.
        // The reader runs in its profile, so a relative path is made absolute.
        if let Some(profile_file) = std::env::var_os("LLVM_PROFILE_FILE") {
            command.env(
                "LLVM_PROFILE_FILE",
                std::path::absolute(profile_file).unwrap(),
            );
        }
        command
    }

    /// Spawns `command` and proves from `/proc` that the process sees only
    /// this lane's X display and runtime directory.
    fn spawn(&self, command: &mut Command) -> App {
        // `app` runs the reader in its profile, beside its log.
        let log = command.get_current_dir().unwrap().join("lt-app.log");
        let app = App {
            child: command.spawn().expect("launch lt-app"),
            log,
        };
        let pid = app.pid();
        // Before exec, /proc shows the test's own environment, and `spawn`
        // returns while the kernel is still finishing exec, when it shows
        // none. The program and its own environment arrive in that order.
        let environ = eventually("lt-app to exec", || {
            app.assert_running();
            let exe = fs::read_link(format!("/proc/{pid}/exe")).ok()?;
            let environ = fs::read(format!("/proc/{pid}/environ")).ok()?;
            (exe.file_name() == Some(OsStr::new("lt-app")) && !environ.is_empty())
                .then_some(environ)
        });
        let environment: HashMap<_, _> = environ
            .split(|byte| *byte == 0)
            .filter_map(|entry| std::str::from_utf8(entry).ok()?.split_once('='))
            .collect();
        assert_eq!(environment.get("DISPLAY"), Some(&self.display.as_str()));
        assert_eq!(
            environment.get("XDG_RUNTIME_DIR").map(Path::new),
            Some(self.runtime.as_path())
        );
        for variable in SESSION_VARIABLES {
            assert!(
                !environment.contains_key(variable),
                "lt-app inherited {variable}"
            );
        }
        app
    }
}

impl Drop for Lane {
    fn drop(&mut self) {
        // Asked to stop, sway takes its Xwayland down and removes the display's
        // socket and lock from /tmp; killed, it would leave both behind.
        signal(self.sway.id(), "-TERM");
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline && matches!(self.sway.try_wait(), Ok(None)) {
            std::thread::sleep(Duration::from_millis(20));
        }
        let _ = self.sway.kill();
        let _ = self.sway.wait();
        // After a crash or a kill, stop the orphaned Xwayland if it is still
        // this lane's, and remove the lock and socket if the lock still names
        // this sway (a new server on the same display writes its own pid).
        if let Some(xwayland) = self.xwayland.filter(|&pid| self.runs_inside(pid)) {
            signal(xwayland, "-TERM");
            let deadline = Instant::now() + Duration::from_secs(5);
            while Instant::now() < deadline && process_state(xwayland).is_some() {
                std::thread::sleep(Duration::from_millis(20));
            }
            if self.runs_inside(xwayland) {
                signal(xwayland, "-KILL");
            }
        }
        let number = self.display.trim_start_matches(':');
        let lock = PathBuf::from(format!("/tmp/.X{number}-lock"));
        let owner = fs::read_to_string(&lock).unwrap_or_default();
        // The lock holds the pid padded with spaces and ended by a NUL.
        if owner.trim_matches([' ', '\0', '\n']) == self.sway.id().to_string() {
            let _ = fs::remove_file(format!("/tmp/.X11-unix/X{number}"));
            let _ = fs::remove_file(lock);
        }
    }
}

/// A running `lt-app`, killed when the test lets go of it.
struct App {
    child: Child,
    log: PathBuf,
}

impl App {
    fn pid(&self) -> u32 {
        self.child.id()
    }

    /// Panics with the reader's log once it has exited.
    fn assert_running(&self) {
        assert_running(self.pid(), "lt-app", &self.log);
    }
}

impl Drop for App {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// A test client on the lane's X display.
struct X {
    connection: RustConnection,
    root: Window,
    atoms: Atoms,
    /// Sizes of top-level windows as their clients created them.
    created: HashMap<Window, (u16, u16)>,
}

impl X {
    fn connect(lane: &Lane) -> Self {
        let (connection, screen) = eventually("the lane's X display", || {
            RustConnection::connect(Some(&lane.display)).ok()
        });
        let root = connection.setup().roots[screen].root;
        let atoms = Atoms::new(&connection).unwrap().reply().unwrap();
        Self {
            connection,
            root,
            atoms,
            created: HashMap::new(),
        }
    }

    fn property(&self, window: Window, property: u32, kind: impl Into<u32>) -> Vec<u8> {
        self.connection
            .get_property(false, window, property, kind, 0, u32::MAX / 4)
            .unwrap()
            .reply()
            .map(|reply| reply.value)
            .unwrap_or_default()
    }

    fn cardinals(&self, window: Window, property: u32, kind: impl Into<u32>) -> Vec<u32> {
        self.property(window, property, kind)
            .as_chunks::<4>()
            .0
            .iter()
            .map(|word| u32::from_ne_bytes(*word))
            .collect()
    }

    fn atom_name(&self, atom: u32) -> String {
        let name = self
            .connection
            .get_atom_name(atom)
            .unwrap()
            .reply()
            .unwrap();
        String::from_utf8_lossy(&name.name).into_owned()
    }

    /// The managed top-level windows of process `pid`.
    fn windows_of(&self, pid: u32) -> Vec<Window> {
        self.cardinals(self.root, self.atoms._NET_CLIENT_LIST, AtomEnum::WINDOW)
            .into_iter()
            .filter(|&window| {
                self.cardinals(window, self.atoms._NET_WM_PID, AtomEnum::CARDINAL) == [pid]
            })
            .collect()
    }

    /// Where the X server has the pointer, in root coordinates.
    fn pointer(&self) -> (u16, u16) {
        let pointer = self
            .connection
            .query_pointer(self.root)
            .unwrap()
            .reply()
            .unwrap();
        (
            pointer.root_x.cast_unsigned(),
            pointer.root_y.cast_unsigned(),
        )
    }

    fn title(&self, window: Window) -> String {
        String::from_utf8_lossy(&self.property(
            window,
            self.atoms._NET_WM_NAME,
            self.atoms.UTF8_STRING,
        ))
        .into_owned()
    }

    /// Waits until `window`'s title satisfies `wanted`, and returns it.
    fn title_when(&self, window: Window, wanted: impl Fn(&str) -> bool) -> String {
        let mut last = String::new();
        let deadline = Instant::now() + PATIENCE;
        while Instant::now() < deadline {
            last = self.title(window);
            if wanted(&last) {
                return last;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        panic!("the window title stayed {last:?}");
    }

    fn type_keys(&self, window: Window, keysyms: impl IntoIterator<Item = (u32, KeyButMask)>) {
        let setup = self.connection.setup();
        let mapping = self
            .connection
            .get_keyboard_mapping(setup.min_keycode, setup.max_keycode - setup.min_keycode + 1)
            .unwrap()
            .reply()
            .unwrap();
        for (keysym, state) in keysyms {
            let offset = mapping
                .keysyms
                .chunks_exact(usize::from(mapping.keysyms_per_keycode))
                .position(|row| row[0] == keysym)
                .expect("key in the Xwayland keyboard map");
            let mut event = KeyPressEvent {
                response_type: KEY_PRESS_EVENT,
                detail: setup.min_keycode + u8::try_from(offset).unwrap(),
                time: CURRENT_TIME,
                root: self.root,
                event: window,
                child: NONE,
                state,
                same_screen: true,
                ..Default::default()
            };
            self.connection
                .send_event(false, window, EventMask::KEY_PRESS, event)
                .unwrap()
                .check()
                .unwrap();
            event.response_type = KEY_RELEASE_EVENT;
            self.connection
                .send_event(false, window, EventMask::KEY_RELEASE, event)
                .unwrap()
                .check()
                .unwrap();
        }
    }

    fn close(&self, window: Window, app: &mut App) {
        let request = ClientMessageEvent::new(
            32,
            window,
            self.atoms.WM_PROTOCOLS,
            [self.atoms.WM_DELETE_WINDOW, CURRENT_TIME, 0, 0, 0],
        );
        self.connection
            .send_event(false, window, EventMask::NO_EVENT, request)
            .unwrap()
            .check()
            .unwrap();
        let status = eventually("lt-app to quit", || app.child.try_wait().unwrap());
        assert!(
            status.success(),
            "{}",
            fs::read_to_string(&app.log).unwrap()
        );
    }

    /// Sets the X resource database the way `xrdb` does, so the next X
    /// client to start reads `Xft.dpi` from it.
    fn set_xft_dpi(&self, dpi: u32) {
        self.connection
            .change_property8(
                PropMode::REPLACE,
                self.root,
                self.atoms.RESOURCE_MANAGER,
                AtomEnum::STRING,
                format!("Xft.dpi:\t{dpi}\n").as_bytes(),
            )
            .unwrap()
            .check()
            .unwrap();
    }

    /// Records the size of every window created on the root from now on.
    fn watch_creation(&self) {
        self.connection
            .change_window_attributes(
                self.root,
                &ChangeWindowAttributesAux::new().event_mask(EventMask::SUBSTRUCTURE_NOTIFY),
            )
            .unwrap()
            .check()
            .unwrap();
    }

    /// The size `window`'s client asked for when it created it, in device
    /// pixels, before any window manager resized it.
    fn created_size(&mut self, window: Window) -> (u16, u16) {
        while let Some(event) = self.connection.poll_for_event().unwrap() {
            if let Event::CreateNotify(created) = event {
                self.created
                    .insert(created.window, (created.width, created.height));
            }
        }
        self.created[&window]
    }

    /// The one window `app` opens, once the window manager has it.
    fn window_of(&self, app: &App) -> Window {
        eventually("the reader window", || {
            app.assert_running();
            let windows = self.windows_of(app.pid());
            (windows.len() == 1).then(|| windows[0])
        })
    }

    /// Drags `uri_list` onto `target` and drops it as an XDND source
    /// following the protocol's version 5, as a file manager does: it drops
    /// once the target accepts, with `before_drop` run at that moment, and
    /// answers the target's requests for the data before or after the drop
    /// until the target finishes. Returns the transcript of the conversation.
    fn drop_uri_list(
        &self,
        target: Window,
        uri_list: &[u8],
        before_drop: impl FnOnce(),
    ) -> Vec<String> {
        let atoms = self.atoms;
        let x = &self.connection;
        let source = x.generate_id().unwrap();
        x.create_window(
            0,
            source,
            self.root,
            -10,
            -10,
            1,
            1,
            0,
            WindowClass::INPUT_ONLY,
            0,
            &CreateWindowAux::new().override_redirect(1),
        )
        .unwrap()
        .check()
        .unwrap();
        x.set_selection_owner(source, atoms.XdndSelection, CURRENT_TIME)
            .unwrap()
            .check()
            .unwrap();
        // GPUI 0.3.12 types XdndAware with an interned atom named "XA_ATOM"
        // rather than the predefined ATOM, so read it with any type.
        let version = self.cardinals(target, atoms.XdndAware, AtomEnum::ANY);
        assert!(
            version.first().is_some_and(|&version| version >= 5),
            "the target is not XdndAware v5: {version:?}"
        );
        // A source reports where the pointer is, in root coordinates.
        let (left, top) = self.pointer();
        let send = |kind: u32, data: [u32; 5]| {
            let message = ClientMessageEvent::new(32, target, kind, data);
            x.send_event(false, target, EventMask::NO_EVENT, message)
                .unwrap()
                .check()
                .unwrap();
        };
        let mut transcript = Vec::new();
        send(
            atoms.XdndEnter,
            [source, 5 << 24, atoms.TEXT_URI_LIST, 0, 0],
        );
        transcript.push(format!("-> XdndEnter v5 [text/uri-list] to {target:#x}"));
        let position = (u32::from(left) << 16) | u32::from(top);
        send(
            atoms.XdndPosition,
            [source, 0, position, CURRENT_TIME, atoms.XdndActionCopy],
        );
        transcript.push(format!("-> XdndPosition root ({left}, {top}) action copy"));
        x.flush().unwrap();

        let (mut served, mut accepted, mut dropped) = (false, false, false);
        let mut before_drop = Some(before_drop);
        let deadline = Instant::now() + PATIENCE;
        loop {
            assert!(
                Instant::now() < deadline,
                "the drop never finished: {transcript:#?}"
            );
            let Some(event) = x.poll_for_event().unwrap() else {
                std::thread::sleep(Duration::from_millis(10));
                continue;
            };
            match event {
                // The reader asks for the data; sway's Xwayland window manager
                // also asks for TARGETS whenever XdndSelection changes owner.
                // Like any ICCCM owner, answer both and refuse anything else.
                Event::SelectionRequest(request) if request.selection == atoms.XdndSelection => {
                    assert_eq!(request.owner, source);
                    let property = if request.target == atoms.TARGETS {
                        x.change_property32(
                            PropMode::REPLACE,
                            request.requestor,
                            request.property,
                            AtomEnum::ATOM,
                            &[atoms.TARGETS, atoms.TEXT_URI_LIST],
                        )
                        .unwrap()
                        .check()
                        .unwrap();
                        request.property
                    } else if request.target == atoms.TEXT_URI_LIST {
                        x.change_property8(
                            PropMode::REPLACE,
                            request.requestor,
                            request.property,
                            atoms.TEXT_URI_LIST,
                            uri_list,
                        )
                        .unwrap()
                        .check()
                        .unwrap();
                        served |= request.requestor == target;
                        request.property
                    } else {
                        NONE
                    };
                    let notify = SelectionNotifyEvent {
                        response_type: SELECTION_NOTIFY_EVENT,
                        sequence: 0,
                        time: request.time,
                        requestor: request.requestor,
                        selection: request.selection,
                        target: request.target,
                        property,
                    };
                    x.send_event(false, request.requestor, EventMask::NO_EVENT, notify)
                        .unwrap()
                        .check()
                        .unwrap();
                    transcript.push(format!(
                        "<- SelectionRequest {} from {}; -> {}",
                        self.atom_name(request.target),
                        if request.requestor == target {
                            "the reader".to_owned()
                        } else {
                            format!("{:#x}", request.requestor)
                        },
                        if property == NONE {
                            "refused".to_owned()
                        } else {
                            format!("SelectionNotify {}", self.atom_name(property))
                        }
                    ));
                }
                Event::ClientMessage(message) if message.type_ == atoms.XdndStatus => {
                    let data = message.data.as_data32();
                    accepted = data[1] & 1 == 1;
                    transcript.push(format!(
                        "<- XdndStatus accept={accepted} action={:#x}",
                        data[4]
                    ));
                }
                Event::ClientMessage(message) if message.type_ == atoms.XdndFinished => {
                    let data = message.data.as_data32();
                    transcript.push(format!(
                        "<- XdndFinished accepted={} action={}",
                        data[1] & 1 == 1,
                        if data[2] == atoms.XdndActionCopy {
                            "copy".to_owned()
                        } else {
                            format!("{:#x}", data[2])
                        }
                    ));
                    assert!(dropped, "finished before the drop: {transcript:#?}");
                    // A target that accepts a drop has read its data.
                    assert!(served, "finished without the data: {transcript:#?}");
                    assert_eq!(data[0], target);
                    assert_eq!(data[1] & 1, 1, "{transcript:#?}");
                    assert_eq!(data[2], atoms.XdndActionCopy, "{transcript:#?}");
                    return transcript;
                }
                _ => {}
            }
            // A source drops once the target accepts; a version 5 target may
            // still ask for the data afterwards.
            if accepted && !dropped {
                before_drop.take().unwrap()();
                send(atoms.XdndDrop, [source, 0, CURRENT_TIME, 0, 0]);
                x.flush().unwrap();
                dropped = true;
                transcript.push("-> XdndDrop".to_owned());
            }
        }
    }
}

/// The Wayland object ids the pointer uses, in the order it creates them.
/// Every `wl_display.sync` reuses `WL_CALLBACK`, freed once sway deletes it.
const WL_DISPLAY: u32 = 1;
const WL_REGISTRY: u32 = 2;
const WL_CALLBACK: u32 = 3;
const POINTER_MANAGER: u32 = 4;
const POINTER: u32 = 5;
const POINTER_MANAGER_INTERFACE: &[u8] = b"zwlr_virtual_pointer_manager_v1";

/// One Wayland request: object, size and opcode, then the arguments.
fn wire(object: u32, opcode: u32, arguments: &[u32]) -> Vec<u8> {
    let size = u32::try_from(8 + 4 * arguments.len()).unwrap();
    [object, size << 16 | opcode]
        .iter()
        .chain(arguments)
        .flat_map(|word| word.to_ne_bytes())
        .collect()
}

/// A Wayland string argument: its length with the NUL, then the padded bytes.
fn wire_string(text: &[u8]) -> Vec<u32> {
    let mut bytes = text.to_vec();
    bytes.resize((text.len() + 4) & !3, 0);
    std::iter::once(u32::try_from(text.len() + 1).unwrap())
        .chain(
            bytes
                .as_chunks::<4>()
                .0
                .iter()
                .map(|word| u32::from_ne_bytes(*word)),
        )
        .collect()
}

/// The native-endian word at byte `at` of a Wayland message.
fn word(bytes: &[u8], at: usize) -> u32 {
    u32::from_ne_bytes(bytes[at..at + 4].try_into().unwrap())
}

/// A virtual pointer on the lane's sway (`zwlr_virtual_pointer_v1`), spoken
/// in the raw Wayland wire format. Headless sway has no input devices, so
/// without one Xwayland's pointer never moves.
struct Pointer {
    socket: UnixStream,
    started: Instant,
    /// Bytes read from sway and not yet handled.
    pending: Vec<u8>,
}

impl Pointer {
    fn connect(lane: &Lane) -> Self {
        let path = fs::read_dir(&lane.runtime)
            .unwrap()
            .flatten()
            .map(|entry| entry.path())
            .find(|path| {
                path.file_name()
                    .and_then(OsStr::to_str)
                    .is_some_and(|name| name.starts_with("wayland-") && !name.ends_with(".lock"))
            })
            .expect("the lane's Wayland socket");
        let socket = UnixStream::connect(path).unwrap();
        socket.set_read_timeout(Some(PATIENCE)).unwrap();
        let mut pointer = Self {
            socket,
            started: Instant::now(),
            pending: Vec::new(),
        };
        pointer
            .socket
            .write_all(&wire(WL_DISPLAY, 1, &[WL_REGISTRY]))
            .unwrap();
        // The registry lists its globals before the sync callback fires.
        let mut manager = None;
        pointer.roundtrip(|object, opcode, message| {
            // wl_registry.global: name, then the interface as a string (its
            // length with the NUL, the bytes), then the version. Every other
            // event is skipped unread.
            if object != WL_REGISTRY || opcode != 0 || message.len() < 16 {
                return;
            }
            let length = usize::try_from(word(message, 12)).unwrap();
            let interface = message.get(16..(16 + length).saturating_sub(1));
            if length >= 1 && interface == Some(POINTER_MANAGER_INTERFACE) {
                manager = Some(word(message, 8));
            }
        });
        let manager = manager.expect("sway offers zwlr_virtual_pointer_manager_v1");
        let mut bind = vec![manager];
        bind.extend(wire_string(POINTER_MANAGER_INTERFACE));
        bind.extend([1, POINTER_MANAGER]);
        pointer
            .socket
            .write_all(&wire(WL_REGISTRY, 0, &bind))
            .unwrap();
        // create_virtual_pointer on the default seat.
        pointer
            .socket
            .write_all(&wire(POINTER_MANAGER, 0, &[0, POINTER]))
            .unwrap();
        pointer
    }

    /// Sends `wl_display.sync` and reads events, each passed to `event` as
    /// object, opcode and message, until sway deletes the callback after
    /// firing it. sway has then handled every earlier request.
    fn roundtrip(&mut self, mut event: impl FnMut(u32, u32, &[u8])) {
        self.socket
            .write_all(&wire(WL_DISPLAY, 0, &[WL_CALLBACK]))
            .unwrap();
        loop {
            while self.pending.len() >= 8 {
                let size = usize::try_from(word(&self.pending, 4) >> 16).unwrap();
                assert!(size >= 8, "sway sent a {size}-byte Wayland event");
                if self.pending.len() < size {
                    break;
                }
                let message: Vec<u8> = self.pending.drain(..size).collect();
                let (object, opcode) = (word(&message, 0), word(&message, 4) & 0xffff);
                match (object, opcode) {
                    // wl_display.error: the object, a code, then a message.
                    (WL_DISPLAY, 0) => panic!(
                        "sway refused a request to object {} with error {}: {}",
                        word(&message, 8),
                        word(&message, 12),
                        String::from_utf8_lossy(message.get(20..).unwrap_or_default())
                            .trim_end_matches('\0')
                    ),
                    // wl_display.delete_id
                    (WL_DISPLAY, 1) if word(&message, 8) == WL_CALLBACK => return,
                    _ => event(object, opcode, &message),
                }
            }
            let mut chunk = [0; 4096];
            let read = self
                .socket
                .read(&mut chunk)
                .unwrap_or_else(|error| panic!("sway did not answer a Wayland sync: {error}"));
            assert!(read > 0, "sway closed the Wayland connection");
            self.pending.extend_from_slice(&chunk[..read]);
        }
    }

    /// Waits until sway has handled every request sent so far.
    fn sync(&mut self) {
        self.roundtrip(|_, _, _| {});
    }

    /// Asks sway to move the pointer to `(left, top)` on the output, stamped
    /// with the time now, without waiting for it.
    fn send_motion(&mut self, (left, top): (u16, u16)) {
        let time = u32::try_from(self.started.elapsed().as_millis()).unwrap();
        let motion = [time, left.into(), top.into(), OUTPUT.0, OUTPUT.1];
        self.socket.write_all(&wire(POINTER, 1, &motion)).unwrap();
        self.socket.write_all(&wire(POINTER, 4, &[])).unwrap();
    }

    /// Moves the pointer to `at` on the output and waits until the X server
    /// has it there too.
    fn move_to(&mut self, x: &X, at: (u16, u16)) {
        self.send_motion(at);
        self.wait_for_x(x, at);
    }

    /// Waits until the X server has the pointer at `at`, moving it there
    /// again on every poll that finds it elsewhere.
    ///
    /// A move sway handles while no X window is under the cursor never reaches
    /// X, even once a window maps or grows there, and under load the reader's
    /// window can reach full size after the move. Every repeat names the same
    /// position and sway handles them in order, so one that arrives after X
    /// has the pointer there leaves it where it is, and a later move still
    /// comes after all of them.
    fn wait_for_x(&mut self, x: &X, at: (u16, u16)) {
        eventually("the X pointer to follow", || {
            if x.pointer() == at {
                return Some(());
            }
            self.send_motion(at);
            None
        });
    }
}

/// Copies the sample book into the lane as `name`, a file manager's URI list
/// for it, with percent-escapes for anything RFC 3986 does not leave
/// unreserved.
fn book(lane: &Lane, name: &str) -> String {
    use std::os::unix::ffi::OsStrExt as _;
    let books = lane.directory.path().join("dropped books");
    fs::create_dir_all(&books).unwrap();
    let book = books.join(name);
    fs::copy(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/kill-test/sample.cbz"),
        &book,
    )
    .unwrap();
    let mut uri = String::from("file://");
    for &byte in book.as_os_str().as_bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~/".contains(&byte) {
            uri.push(char::from(byte));
        } else {
            uri.push_str(&format!("%{byte:02X}"));
        }
    }
    uri + "\r\n"
}

/// A blank reader on the lane, its window, and that window's size.
fn blank_reader(lane: &Lane, x: &X) -> (App, Window, (u16, u16)) {
    let app = lane.spawn(&mut lane.app(&lane.profile("profile"), ["--blank"]));
    let window = x.window_of(&app);
    assert_eq!(x.title_when(window, |title| !title.is_empty()), "Leafturn");
    let geometry = x.connection.get_geometry(window).unwrap().reply().unwrap();
    (app, window, (geometry.width, geometry.height))
}

const XK_RETURN: u32 = 0xff0d;
const XK_ESCAPE: u32 = 0xff1b;
const IMPORT_WINDOW_TITLE: &str = "Leafturn — Import from NeeView";

#[test]
fn first_run_dismissal_opens_the_book_and_is_remembered() {
    use lt_settings::neeview::apply::ProfileTarget;

    let Some(lane) = Lane::start() else { return };
    let x = X::connect(&lane);
    let profile = lane.directory.path().join("fresh-profile");
    fs::create_dir(&profile).unwrap();
    let target = ProfileTarget::new(
        profile.join("config/leafturn"),
        profile.join("data/leafturn"),
    );
    let uri = book(&lane, "first-run.cbz");
    let mut app = lane.spawn(&mut lane.app(&profile, [uri.trim()]));
    let wizard = x.window_of(&app);
    assert_eq!(
        x.title_when(wizard, |title| !title.is_empty()),
        IMPORT_WINDOW_TITLE
    );
    assert!(target.needs_first_run_import());
    assert!(!target.library_path().exists());

    x.type_keys(wizard, [(XK_ESCAPE, KeyButMask::default())]);
    let reader = eventually("the wizard to close and the reader to open", || {
        app.assert_running();
        let windows = x.windows_of(app.pid());
        matches!(windows.as_slice(), [reader] if *reader != wizard).then(|| windows[0])
    });
    assert!(
        x.title_when(reader, |title| title.contains("page 10.png"))
            .contains("first-run.cbz")
    );
    assert!(target.data_dir.join("neeview-import-skipped").is_file());
    assert!(!target.settings_path().exists());
    assert!(!target.import_state_path().exists());
    x.close(reader, &mut app);

    let mut app = lane.spawn(&mut lane.app(&profile, ["--blank"]));
    let reader = x.window_of(&app);
    assert_eq!(x.title_when(reader, |title| !title.is_empty()), "Leafturn");
    x.close(reader, &mut app);
}

#[test]
fn first_run_acceptance_waits_for_continue_and_releases_the_profile_lock() {
    use lt_settings::native::SettingsFile;
    use lt_settings::neeview::apply::ProfileTarget;

    let Some(lane) = Lane::start() else { return };
    let x = X::connect(&lane);
    let profile = lane.directory.path().join("fresh-profile");
    let source = profile.join("neeview");
    fs::create_dir_all(&source).unwrap();
    fs::write(
        source.join("UserSetting.json"),
        r#"{"Format":"NeeView/46.3.0","Config":{"Theme":{"ThemeType":"Light"}}}"#,
    )
    .unwrap();
    let target = ProfileTarget::new(
        profile.join("config/leafturn"),
        profile.join("data/leafturn"),
    );
    let mut app = lane.spawn(&mut lane.app(&profile, ["--blank"]));
    let wizard = x.window_of(&app);
    assert_eq!(
        x.title_when(wizard, |title| !title.is_empty()),
        IMPORT_WINDOW_TITLE
    );

    let status = lane.app(&profile, ["--import-wizard"]).status().unwrap();
    assert_eq!(status.code(), Some(1));
    assert!(
        fs::read_to_string(&app.log)
            .unwrap()
            .contains("Could not acquire the profile lock")
    );

    let unmodified = KeyButMask::default();
    x.type_keys(
        wizard,
        [(XK_RETURN, unmodified)]
            .into_iter()
            .chain(b"neeview".iter().map(|&key| (u32::from(key), unmodified)))
            .chain([(XK_RETURN, KeyButMask::CONTROL); 2]),
    );
    eventually("the wizard to save the import", || {
        app.assert_running();
        target.import_state_path().is_file().then_some(())
    });
    assert_eq!(
        x.windows_of(app.pid()),
        [wizard],
        "the reader opened before Continue"
    );
    let settings = SettingsFile::new(target.settings_path()).load().unwrap();
    assert_eq!(format!("{:?}", settings.settings().theme), "Light");

    x.type_keys(wizard, [(XK_RETURN, unmodified)]);
    let reader = eventually("the reader to open after Continue", || {
        app.assert_running();
        let windows = x.windows_of(app.pid());
        matches!(windows.as_slice(), [reader] if *reader != wizard).then(|| windows[0])
    });
    assert_eq!(x.title_when(reader, |title| !title.is_empty()), "Leafturn");
    x.close(reader, &mut app);

    let mut app = lane.spawn(&mut lane.app(&profile, ["--import-wizard"]));
    let wizard = x.window_of(&app);
    assert_eq!(
        x.title_when(wizard, |title| !title.is_empty()),
        IMPORT_WINDOW_TITLE
    );
    x.close(wizard, &mut app);
}

/// After a pointer move that sway handled before any X window was under the
/// cursor, waiting for X still brings the X pointer there once a window
/// covers it. An override-redirect window stands in for the reader's tiled
/// window, which under load can reach full size after the drop tests' move.
#[test]
fn the_x_pointer_follows_a_move_made_before_a_window_is_under_it() {
    let Some(lane) = Lane::start() else { return };
    let x = X::connect(&lane);
    let mut pointer = Pointer::connect(&lane);
    let at = (
        u16::try_from(OUTPUT.0 / 3).unwrap(),
        u16::try_from(OUTPUT.1 / 3).unwrap(),
    );
    let before = x.pointer();
    assert_ne!(before, at, "the X pointer starts where the move goes");

    pointer.send_motion(at);
    // sway has now handled the move. Xwayland may still lag behind, so this
    // check could miss a move that did reach X, but never reports a false one.
    pointer.sync();
    assert_eq!(x.pointer(), before, "a move over no X window reached X");

    // Drawn with a background, so Xwayland commits a buffer and sway has a
    // surface under the cursor.
    let window = x.connection.generate_id().unwrap();
    x.connection
        .create_window(
            0,
            window,
            x.root,
            0,
            0,
            u16::try_from(OUTPUT.0).unwrap(),
            u16::try_from(OUTPUT.1).unwrap(),
            0,
            WindowClass::INPUT_OUTPUT,
            0,
            &CreateWindowAux::new()
                .override_redirect(1)
                .background_pixel(0xff_ff_ff),
        )
        .unwrap()
        .check()
        .unwrap();
    x.connection.map_window(window).unwrap().check().unwrap();
    pointer.wait_for_x(&x, at);
}

/// A real XDND drop of a book onto a blank reader opens that book there.
#[test]
fn an_xdnd_drop_opens_the_book_in_the_window_it_landed_on() {
    let Some(lane) = Lane::start() else { return };
    let x = X::connect(&lane);
    let mut pointer = Pointer::connect(&lane);
    let (app, window, (width, height)) = blank_reader(&lane, &x);
    // GPUI 0.3.12 places an X11 drop where it finds the pointer, not where
    // the source says, so the pointer stands over the window as in a drag.
    pointer.move_to(&x, (width / 3, height / 3));

    // A space and a non-ASCII name make the URI carry percent-escapes.
    let uri_list = book(&lane, "ページ.cbz");
    assert!(uri_list.contains("dropped%20books/%E3%83%9A"), "{uri_list}");
    let transcript = x.drop_uri_list(window, uri_list.as_bytes(), || {});
    // The title names the book at once and adds the page once one is shown.
    let title = x.title_when(window, |title| title.contains("page 10.png"));
    println!("XDND transcript:\n  {}", transcript.join("\n  "));
    println!("window title after the drop: {title}");
    assert!(
        title.starts_with("Leafturn — ページ.cbz — "),
        "the dropped book did not open: {title:?}"
    );
    assert_eq!(
        x.windows_of(app.pid()),
        [window],
        "the drop opened a window"
    );
}

/// GPUI 0.3.12 places an X11 drop at the pointer's window position in device
/// pixels but reads it as logical pixels (`XdndPosition` in its X11
/// `client.rs`), while its other pointer events divide by the scale. At scale
/// 2 a drop therefore lands at twice its real position: one past half the
/// window lands outside it and is lost, although GPUI tells the source it
/// accepted the drop. When an upgrade fixes this, the first drop here opens
/// its book; then retire this test and the disposition in `docs/x11/`.
#[test]
fn at_scale_2_gpui_loses_an_xdnd_drop_past_half_the_window() {
    let Some(lane) = Lane::start() else { return };
    let x = X::connect(&lane);
    let mut pointer = Pointer::connect(&lane);
    x.set_xft_dpi(192);
    let (_app, window, (width, height)) = blank_reader(&lane, &x);
    // sway tiles the window over the whole output: 1920 × 1080 logical.
    assert_eq!((u32::from(width), u32::from(height)), OUTPUT);

    // Three quarters of the way in: GPUI reads (2880, 1620) logical.
    pointer.move_to(&x, (width / 4 * 3, height / 4 * 3));
    let lost = x.drop_uri_list(window, book(&lane, "lost.cbz").as_bytes(), || {});
    assert!(lost.last().unwrap().contains("XdndFinished accepted=true"));

    // A quarter of the way in, GPUI's reading stays inside the window. By the
    // time the reader accepts this drag it has handled the first drop, and
    // an open sets the title at once, so the title proves that drop was lost.
    pointer.move_to(&x, (width / 4, height / 4));
    let landed = x.drop_uri_list(window, book(&lane, "landed.cbz").as_bytes(), || {
        assert_eq!(
            x.title(window),
            "Leafturn",
            "the first drop opened its book"
        );
    });
    let title = x.title_when(window, |title| title.contains("page 10.png"));
    println!("lost drop:\n  {}", lost.join("\n  "));
    println!("landed drop:\n  {}", landed.join("\n  "));
    println!("window title after both drops: {title}");
    assert!(title.starts_with("Leafturn — landed.cbz — "), "{title:?}");
}

/// GPUI 0.3.12 reads the X11 scale once, when the process connects
/// (`GPUI_X11_SCALE_FACTOR`, else `Xft.dpi`, else RandR, else 1). A later
/// `Xft.dpi` change does not reach even a window the same process opens
/// afterwards; a restart applies it. See `docs/x11/`.
#[test]
fn the_x11_scale_is_fixed_until_restart() {
    let Some(lane) = Lane::start() else { return };
    let mut x = X::connect(&lane);
    x.watch_creation();
    let device = |scale: f32| {
        let side = |logical: u16| {
            let pixels = (f32::from(logical) * scale).round();
            assert!((0.0..=f32::from(u16::MAX)).contains(&pixels));
            // Bounded by the assertion above, so the cast cannot truncate.
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let pixels = pixels as u16;
            pixels
        };
        (side(WINDOW.0), side(WINDOW.1))
    };

    x.set_xft_dpi(192);
    let first = lane.profile("first");
    let app = lane.spawn(&mut lane.app(&first, ["--blank"]));
    let window = x.window_of(&app);
    assert_eq!(x.created_size(window), device(2.0), "Xft.dpi 192 at launch");

    // The running process ignores the change, even for a window it opens
    // afterwards: a second launch hands `--blank` to it for a new window. That
    // launch exits before GPUI starts, so it never connects to the display.
    x.set_xft_dpi(96);
    let handoff = lane
        .app(&first, ["--blank"])
        .status()
        .expect("hand off to the running lt-app");
    assert!(handoff.success());
    let second = eventually("the handed-off window", || {
        x.windows_of(app.pid())
            .into_iter()
            .find(|&other| other != window)
    });
    assert_eq!(
        x.created_size(second),
        device(2.0),
        "Xft.dpi 96 after launch"
    );
    drop(app);

    let restarted = lane.spawn(&mut lane.app(&lane.profile("restarted"), ["--blank"]));
    let window = x.window_of(&restarted);
    assert_eq!(x.created_size(window), device(1.0), "Xft.dpi 96 at launch");
    drop(restarted);

    // The variable wins over Xft.dpi.
    x.set_xft_dpi(192);
    let mut command = lane.app(&lane.profile("forced"), ["--blank"]);
    command.env("GPUI_X11_SCALE_FACTOR", "1.5");
    let forced = lane.spawn(&mut command);
    let window = x.window_of(&forced);
    assert_eq!(
        x.created_size(window),
        device(1.5),
        "GPUI_X11_SCALE_FACTOR=1.5 over Xft.dpi 192"
    );
}
