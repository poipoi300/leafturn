//! A launch from Explorer gets a console of its own, which closes when the
//! launch ends. The messages that stop it, or that say how to restore what
//! it goes on without, show in an alert there, and only there.
#![cfg(windows)]

use std::ffi::OsString;
use std::os::windows::ffi::OsStrExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use lt_platform::instance::ProfileLock;
use lt_platform::profile::{Environment, Os, Profile, ProfileMode};
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, HWND, LPARAM, WAIT_OBJECT_0};
use windows_sys::Win32::System::Threading::{
    CREATE_NEW_CONSOLE, CREATE_UNICODE_ENVIRONMENT, CreateProcessW, GetExitCodeProcess,
    PROCESS_INFORMATION, STARTUPINFOW, TerminateProcess, WaitForSingleObject,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetClassNameW, GetDlgItemTextW, GetWindowThreadProcessId, IsWindowVisible,
    PostMessageW, WM_CLOSE,
};
use windows_sys::core::BOOL;

/// How long a launch may take to show its alert or to end.
const DEADLINE: Duration = Duration::from_secs(60);

/// The instance directory of the native profile under `app_data`.
fn instance_directory(app_data: &Path) -> PathBuf {
    let environment = Environment {
        os: Os::Windows,
        home: None,
        xdg_config_home: None,
        xdg_data_home: None,
        app_data: Some(app_data.to_owned()),
        executable_directory: None,
    };
    Profile::resolve(ProfileMode::Native, &environment)
        .unwrap()
        .instance_directory()
        .to_owned()
}

/// A reader started as Explorer starts one: in a new console, with the
/// standard handles that console gives it. It is ended when dropped.
struct Launched {
    process: HANDLE,
    id: u32,
}

impl Launched {
    /// Starts the reader with `arguments` and its profile under `app_data`.
    fn from_explorer(app_data: &Path, arguments: &str) -> Self {
        let program = env!("CARGO_BIN_EXE_lt-app");
        let mut command = wide(&format!("\"{program}\" {arguments}"));
        let mut entries: Vec<(OsString, OsString)> = std::env::vars_os()
            .filter(|(name, _)| !name.eq_ignore_ascii_case("APPDATA"))
            .chain([(OsString::from("APPDATA"), app_data.as_os_str().to_owned())])
            .collect();
        entries.sort_by(|(left, _), (right, _)| {
            left.to_string_lossy()
                .to_uppercase()
                .encode_utf16()
                .cmp(right.to_string_lossy().to_uppercase().encode_utf16())
        });
        let mut environment: Vec<u16> = entries
            .into_iter()
            .flat_map(|(name, value)| {
                let mut entry = name;
                entry.push("=");
                entry.push(value);
                entry.encode_wide().chain([0]).collect::<Vec<_>>()
            })
            .collect();
        environment.push(0);
        // SAFETY: an all-zero `STARTUPINFOW` is its documented empty value.
        let mut startup: STARTUPINFOW = unsafe { std::mem::zeroed() };
        startup.cb = u32::try_from(size_of::<STARTUPINFOW>()).unwrap();
        // SAFETY: an all-zero `PROCESS_INFORMATION` is a valid output buffer.
        let mut started: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: the command line is a writable NUL-terminated string, the
        // environment a double-NUL-terminated wide block, and the other
        // pointers live locals or null, as the call allows.
        let made = unsafe {
            CreateProcessW(
                std::ptr::null(),
                command.as_mut_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                0,
                CREATE_NEW_CONSOLE | CREATE_UNICODE_ENVIRONMENT,
                environment.as_ptr().cast(),
                std::ptr::null(),
                &raw const startup,
                &raw mut started,
            )
        };
        assert_ne!(made, 0, "{}", std::io::Error::last_os_error());
        // SAFETY: the thread handle is ours and used nowhere else.
        unsafe { CloseHandle(started.hThread) };
        Self {
            process: started.hProcess,
            id: started.dwProcessId,
        }
    }

    /// The text of the launch's alert, once it shows. Fails if the launch
    /// ends first, or shows none by the deadline.
    fn alert(&self) -> (HWND, String) {
        let start = Instant::now();
        while start.elapsed() < DEADLINE {
            if let Some(window) = alert_of(self.id) {
                let text = dialog_text(window);
                if !text.is_empty() {
                    return (window, text);
                }
            }
            assert!(
                self.exit_code(Duration::from_millis(100)).is_none(),
                "the launch ended without an alert"
            );
        }
        panic!("no alert in {DEADLINE:?}");
    }

    /// The exit code, if the launch ends within `wait`.
    fn exit_code(&self, wait: Duration) -> Option<u32> {
        let milliseconds = u32::try_from(wait.as_millis()).unwrap();
        // SAFETY: the process handle is open until `drop`.
        if unsafe { WaitForSingleObject(self.process, milliseconds) } != WAIT_OBJECT_0 {
            return None;
        }
        let mut code = 0;
        // SAFETY: as above, and `code` is a live local.
        assert_ne!(
            unsafe { GetExitCodeProcess(self.process, &raw mut code) },
            0
        );
        Some(code)
    }
}

impl Drop for Launched {
    fn drop(&mut self) {
        // SAFETY: the process handle is open, and closed only here. Ending
        // a process that has ended already fails harmlessly; waiting ensures
        // its open handles release before temporary directories clean up.
        unsafe {
            TerminateProcess(self.process, 1);
            WaitForSingleObject(self.process, 5_000);
            CloseHandle(self.process);
        }
    }
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

/// The visible dialog window, of the system's dialog class, that process
/// `id` shows, if any.
fn alert_of(id: u32) -> Option<HWND> {
    const DIALOG_CLASS: [u16; 6] = [
        b'#' as u16,
        b'3' as u16,
        b'2' as u16,
        b'7' as u16,
        b'7' as u16,
        b'0' as u16,
    ];
    struct Search {
        id: u32,
        found: Option<HWND>,
    }
    unsafe extern "system" fn visit(window: HWND, search: LPARAM) -> BOOL {
        // SAFETY: `search` is the `Search` that `alert_of` passes, alive
        // for the whole enumeration.
        let search = unsafe { &mut *(search as *mut Search) };
        let mut owner = 0;
        // SAFETY: `owner` is a live local the call writes the id to.
        unsafe { GetWindowThreadProcessId(window, &raw mut owner) };
        if owner != search.id {
            return 1;
        }
        // SAFETY: no pointers; checks whether the candidate dialog is visible.
        if unsafe { IsWindowVisible(window) } == 0 {
            return 1;
        }
        let mut class = [0u16; 16];
        // SAFETY: the buffer holds the length passed.
        let length = unsafe { GetClassNameW(window, class.as_mut_ptr(), 16) };
        if usize::try_from(length)
            .ok()
            .and_then(|length| class.get(..length))
            == Some(DIALOG_CLASS.as_slice())
        {
            search.found = Some(window);
            return 0;
        }
        1
    }
    let mut search = Search { id, found: None };
    // SAFETY: `visit` reads only the `Search` passed, which outlives the
    // call.
    unsafe { EnumWindows(Some(visit), &raw mut search as LPARAM) };
    search.found
}

/// The message of a system alert: its static text, whose id is `0xFFFF`.
fn dialog_text(window: HWND) -> String {
    let mut text = vec![0u16; 4096];
    // SAFETY: the buffer holds the length passed.
    let length = unsafe {
        GetDlgItemTextW(
            window,
            0xFFFF,
            text.as_mut_ptr(),
            i32::try_from(text.len()).unwrap(),
        )
    };
    String::from_utf16_lossy(&text[..usize::try_from(length).unwrap()])
}

/// Dismisses the alert `window` as its OK button would.
fn dismiss(window: HWND) {
    // SAFETY: no pointers; a window that is gone refuses the message.
    unsafe { PostMessageW(window, WM_CLOSE, 0, 0) };
}

/// Makes a junction at `path` to a new directory beside it. A junction
/// needs no privilege to make, unlike a symbolic link.
fn plant_junction(path: &Path) {
    let elsewhere = path.with_file_name("elsewhere");
    std::fs::create_dir_all(&elsewhere).unwrap();
    let made = Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(path)
        .arg(&elsewhere)
        .output()
        .unwrap();
    assert!(made.status.success(), "{made:?}");
}

#[test]
fn a_launch_from_explorer_shows_why_the_profile_is_refused() {
    let app_data = tempfile::tempdir().unwrap();
    let directory = instance_directory(app_data.path());
    let _held = ProfileLock::take(&directory).unwrap();
    let launched = Launched::from_explorer(app_data.path(), "--blank");
    let (window, text) = launched.alert();
    assert!(
        text.contains("Close other Leafturn sessions using this profile"),
        "{text}"
    );
    dismiss(window);
    assert_eq!(launched.exit_code(DEADLINE), Some(1));
}

#[test]
fn a_launch_from_explorer_shows_how_to_restore_the_instance_guard() {
    let app_data = tempfile::tempdir().unwrap();
    let directory = instance_directory(app_data.path());
    std::fs::create_dir_all(&directory).unwrap();
    let guard = directory.join("instance.guard");
    plant_junction(&guard);
    let launched = Launched::from_explorer(app_data.path(), "--blank");
    let (window, text) = launched.alert();
    assert!(text.contains("instance guard"), "{text}");
    assert!(text.contains(&guard.display().to_string()), "{text}");
    dismiss(window);
    // Wait for the alert to close, then confirm the launch goes on alone
    // while holding the profile.
    let start = Instant::now();
    while alert_of(launched.id).is_some() {
        assert!(
            launched.exit_code(Duration::from_millis(50)).is_none(),
            "it ended instead of continuing after the alert"
        );
        assert!(start.elapsed() < DEADLINE, "the alert never closed");
    }
    assert!(
        launched.exit_code(Duration::from_millis(200)).is_none(),
        "it ended after dismissing the alert"
    );
    assert!(
        ProfileLock::take(&directory).is_err(),
        "the launch dropped the profile lock"
    );
}

#[test]
fn a_launch_from_explorer_that_cannot_run_alone_shows_both_messages_at_once() {
    let app_data = tempfile::tempdir().unwrap();
    let directory = instance_directory(app_data.path());
    let _held = ProfileLock::take(&directory).unwrap();
    plant_junction(&directory.join("instance.guard"));
    let launched = Launched::from_explorer(app_data.path(), "--blank");
    let (window, text) = launched.alert();
    assert!(text.contains("instance guard"), "{text}");
    assert!(
        text.contains("Close other Leafturn sessions using this profile"),
        "{text}"
    );
    dismiss(window);
    assert_eq!(launched.exit_code(DEADLINE), Some(1));
}

#[test]
fn a_launch_whose_standard_error_is_read_shows_no_alert() {
    let app_data = tempfile::tempdir().unwrap();
    let directory = instance_directory(app_data.path());
    let _held = ProfileLock::take(&directory).unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_lt-app"))
        .arg("--blank")
        .env("APPDATA", app_data.path())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let start = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if start.elapsed() > DEADLINE || alert_of(child.id()).is_some() {
            child.kill().unwrap();
            let _ = child.wait();
            panic!("the launch waited on an alert");
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    let output = child.wait_with_output().unwrap();
    assert_eq!(status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&output.stderr)
            .contains("Close other Leafturn sessions using this profile"),
        "{output:?}"
    );
}
