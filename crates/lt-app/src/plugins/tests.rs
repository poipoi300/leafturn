use std::fs;
use std::path::{Path, PathBuf};

use conformance::{STARTER_DIR, STARTER_GUEST, fixtures};
use lt_format_host::plugins::{
    Isolation, LICENSE_FILE, MANIFEST_FILE, PayloadHash, RootKind, WorkerBound, WorkerProbeError,
};
use lt_format_host::still::StillPolicy;
use lt_platform::profile::Os;

use std::sync::mpsc;

use super::*;
use crate::book_open::ReaderLaunch;
use crate::{OpenOptions, arguments, load_page, open, still_version_with, stills_with};

const STARTER: &str = "org.example.netpbm";

/// A profile directory with a plugin folder, driven as `lt-app plugins
/// --profile` and the reader drive it.
pub(crate) struct Home {
    dir: tempfile::TempDir,
}

impl Home {
    pub(crate) fn new() -> Self {
        Self {
            dir: tempfile::tempdir().unwrap(),
        }
    }

    fn profile(&self) -> PathBuf {
        self.dir.path().join("profile")
    }

    fn target(&self) -> ProfileTarget {
        ProfileTarget::single(self.profile())
    }

    fn paths(&self) -> PluginPaths {
        PluginPaths::new(&self.target(), false)
    }

    fn folder(&self) -> PathBuf {
        self.profile().join("plugins/netpbm")
    }

    fn state(&self) -> PathBuf {
        self.profile().join("plugins.toml")
    }

    fn store(&self) -> PathBuf {
        self.profile().join("plugin-store")
    }

    /// Drops the SDK starter into the plugin folder: its manifest with
    /// `extra` appended, its license and `payload`.
    pub(crate) fn drop_starter(&self, payload: &[u8], extra: &str) {
        let folder = self.folder();
        fs::create_dir_all(&folder).unwrap();
        let starter = Path::new(STARTER_DIR);
        let manifest = fs::read_to_string(starter.join(MANIFEST_FILE)).unwrap();
        fs::write(folder.join(MANIFEST_FILE), manifest + extra).unwrap();
        fs::copy(starter.join(LICENSE_FILE), folder.join(LICENSE_FILE)).unwrap();
        fs::write(folder.join("netpbm.wasm"), payload).unwrap();
    }

    fn cli(&self, args: &[&str]) -> Result<String, String> {
        let profile = self.profile();
        let matches = command()
            .try_get_matches_from(
                ["plugins", "--profile", profile.to_str().unwrap()]
                    .iter()
                    .chain(args),
            )
            .unwrap();
        let mut out = Vec::new();
        execute(&matches, &Environment::from_process(), &mut out)
            .map(|()| String::from_utf8(out).unwrap())
    }

    /// The review code `show` prints.
    fn code(&self) -> String {
        let shown = self.cli(&["show", STARTER]).unwrap();
        let line = shown
            .lines()
            .find_map(|line| line.strip_prefix("Review code: "))
            .unwrap_or_else(|| panic!("no review code in {shown}"));
        line.split_whitespace().next().unwrap().to_owned()
    }

    pub(crate) fn enable(&self) -> String {
        let code = self.code();
        self.cli(&["enable", STARTER, "--review", &code]).unwrap()
    }

    /// The reader's launch from this profile, as a portable copy beside the
    /// program makes it, before its plugins start.
    pub(crate) fn launch(&self) -> ReaderLaunch {
        let environment = Environment {
            os: Os::Linux,
            home: None,
            xdg_config_home: None,
            xdg_data_home: None,
            app_data: None,
            executable_directory: Some(self.profile()),
        };
        let profile = Profile::resolve(ProfileMode::Portable, &environment).unwrap();
        let args = arguments().try_get_matches_from(["lt-app"]).unwrap();
        ReaderLaunch::from_args_with(&args, Some(&profile)).unwrap()
    }

    /// The plugins a reader installed in this home starts. No confined
    /// Wasm worker is installed beside it.
    pub(crate) fn started(&self) -> AppPlugins {
        self.started_beside(&self.profile().join("lt-app"))
    }

    /// The plugins the reader `program` starts from this home, in the
    /// confined Wasm worker installed beside it when the system can run it.
    pub(crate) fn started_beside(&self, program: &Path) -> AppPlugins {
        AppPlugins::discover(Some(&self.paths()), &[]).start_beside(Ok(program.to_owned()))
    }
}

/// Where each of `plugins` runs.
pub(crate) fn isolation(plugins: &AppPlugins) -> Vec<Isolation> {
    plugins
        .0
        .running
        .plugins()
        .iter()
        .map(|started| started.isolation)
        .collect()
}

/// An `ask_again` for a start whose probe answered at once.
fn never_asked(_: &Path) -> Result<WorkerBound, WorkerProbeError> {
    unreachable!("the probe answered, so nothing asks again")
}

/// The plugins started from `home` when the probe gets no answer, with
/// `helper` as the confined worker. The background probe answers with what
/// is sent on the returned channel.
fn held(
    home: &Home,
    helper: &Path,
) -> (
    AppPlugins,
    mpsc::Sender<Result<WorkerBound, WorkerProbeError>>,
) {
    let (answer, answered) = mpsc::channel();
    let helper = helper.to_owned();
    let plugins = AppPlugins::discover(Some(&home.paths()), &[]).start_with(
        |wasm| {
            assert!(wasm);
            Ok(WasmStart::Held {
                helper,
                reason: "systemd-run did not finish within 5s".into(),
            })
        },
        move |_: &Path| answered.recv().unwrap(),
    );
    (plugins, answer)
}

/// Waits until the background probe of `plugins` has answered and its
/// plugins are published.
fn wait_until_settled(plugins: &AppPlugins) {
    let settled = plugins.settled().expect("the probe is being asked again");
    assert!(settled.recv_blocking().is_err(), "settling only closes it");
    assert!(
        plugins.0.held.as_ref().unwrap().later.get().is_some(),
        "published before the channel closed"
    );
}

/// `wasm` with a custom section appended: the same component under a new
/// hash, as a rebuilt release would be.
fn rebuilt(wasm: &[u8]) -> Vec<u8> {
    let name = b"leafturn-test";
    let body_len = 1 + name.len() + 3;
    let mut out = wasm.to_vec();
    out.extend([
        0,
        u8::try_from(body_len).unwrap(),
        u8::try_from(name.len()).unwrap(),
    ]);
    out.extend_from_slice(name);
    out.extend_from_slice(b"0.2");
    out
}

/// Opens `name` holding `bytes` as a one-page folder book with `plugins`,
/// the way the reader opens a folder, and decodes its page.
fn decode_with(plugins: &AppPlugins, name: &str, bytes: &[u8]) -> Result<Vec<u8>, String> {
    let book = tempfile::tempdir().unwrap();
    fs::write(book.path().join(name), bytes).unwrap();
    let providers = StillProviders {
        svg: false,
        plugins: plugins.clone(),
    };
    let mut book = open(
        book.path(),
        &OpenOptions::default(),
        stills_with(StillPolicy::default(), &providers),
    )?;
    let request = book.order().request(0).ok_or("the folder has no pages")?;
    let pixels = book
        .decode_request(request)
        .map_err(|error| error.to_string())?
        .frame
        .pixels;
    assert_eq!(load_page(&mut book, request)?.name, name);
    Ok(pixels)
}

#[test]
fn a_profile_searches_command_line_dirs_then_its_own_then_the_system() {
    let target = ProfileTarget::new("/config", "/data");
    let kinds = |portable| {
        PluginPaths::new(&target, portable)
            .roots(&[PathBuf::from("/given")])
            .iter()
            .map(|root| (root.kind, root.path.clone()))
            .collect::<Vec<_>>()
    };
    let system = system_root().map(|path| (RootKind::System, path));
    let expected = |kind| {
        [
            (RootKind::CommandLine, PathBuf::from("/given")),
            (kind, PathBuf::from("/data/plugins")),
        ]
        .into_iter()
        .chain(system.clone())
        .collect::<Vec<_>>()
    };
    assert_eq!(kinds(false), expected(RootKind::User));
    // Beside the program, the one folder is the portable one, searched once.
    assert_eq!(kinds(true), expected(RootKind::Portable));
    let paths = PluginPaths::new(&target, false);
    assert_eq!(paths.store, Path::new("/data/plugin-store"));
    assert_eq!(paths.state, Path::new("/config/plugins.toml"));

    let elsewhere = tempfile::tempdir().unwrap();
    let args = arguments()
        .try_get_matches_from([
            std::ffi::OsStr::new("lt-app"),
            std::ffi::OsStr::new("--plugin-dir"),
            std::ffi::OsStr::new("relative"),
            std::ffi::OsStr::new("--plugin-dir"),
            elsewhere.path().as_os_str(),
        ])
        .unwrap();
    assert_eq!(
        command_line_dirs(&args),
        [
            std::path::absolute("relative").unwrap(),
            elsewhere.path().to_path_buf()
        ]
    );
    // Such a launch keeps its books: it takes the profile first.
    assert!(crate::never_hands_off(&args));
    let plain = arguments()
        .try_get_matches_from(["lt-app", "a.png"])
        .unwrap();
    assert!(!crate::never_hands_off(&plain));
}

#[test]
fn terminal_text_keeps_its_lines_and_loses_its_escapes() {
    assert_eq!(
        for_terminal("line 1\x1b[2K\nline\r2\u{202e}"),
        "line 1\\u{1b}[2K\nline\\u{d}2\\u{202e}"
    );
}

#[test]
fn a_dropped_plugin_starts_off_shows_its_hash_and_request_and_runs_nothing() {
    let home = Home::new();
    home.drop_starter(STARTER_GUEST, "");
    let hash = PayloadHash::of(STARTER_GUEST);

    let listed = home.cli(&["list"]).unwrap();
    assert_eq!(listed, format!("{STARTER}\t0.1.0\tUnsigned Wasm\tOff\n"));
    let shown = home.cli(&["show", STARTER]).unwrap();
    for line in [
        "org.example.netpbm — Netpbm images",
        "Version: 0.1.0",
        "Trust: Unsigned Wasm",
        "Signature: None",
        &format!("Payload: Wasm component, {} bytes", STARTER_GUEST.len()),
        &format!("SHA-256: {hash}"),
        "License: MIT",
        "Status: Off",
        "Asks for:",
        "  Opens: still",
        "  Memory up to 256 MiB",
    ] {
        assert!(
            shown.lines().any(|shown| shown == line),
            "{line} in {shown}"
        );
    }

    let folder = shown.lines().find_map(|line| {
        line.strip_prefix("Folder: ")?
            .strip_suffix(" (User)")
            .map(Path::new)
    });
    assert_eq!(folder, Some(home.folder().as_path()));

    // The reader finds it and runs nothing: no Wasm runtime is made, no
    // page opens with it, and no banner shows.
    let mut asked_for_wasm = None;
    let plugins = AppPlugins::discover(Some(&home.paths()), &[]).start_with(
        |wasm| {
            asked_for_wasm = Some(wasm);
            Ok(WasmStart::Now(Loader::new()))
        },
        never_asked,
    );
    assert_eq!(asked_for_wasm, Some(false));
    assert!(!plugins.lists(Path::new("page.ppm")));
    assert_eq!(plugins.banner(), None);
    assert_eq!(plugins.fingerprint(), "");
    assert_eq!(
        decode_with(&plugins, "page.ppm", &fixtures::ppm(4, 2)).unwrap_err(),
        "the folder has no pages"
    );
    assert!(!home.state().exists(), "looking writes nothing");
    assert!(!home.store().exists());
}

/// Done when (#176): the SDK's starter, built outside the reader, decodes
/// pages in it once the user enables exactly what `show` showed.
#[test]
fn the_sdk_starter_decodes_pages_in_the_reader_once_enabled_as_shown() {
    let home = Home::new();
    home.drop_starter(STARTER_GUEST, "");
    let hash = PayloadHash::of(STARTER_GUEST);
    assert_eq!(
        home.enable(),
        format!("Enabled {STARTER} with payload {hash}. The reader runs it from its next start.\n")
    );
    assert!(home.store().join(hash.to_string()).is_file());
    assert_eq!(
        home.cli(&["list"]).unwrap(),
        format!("{STARTER}\t0.1.0\tUnsigned Wasm\tOn\n")
    );
    let shown = home.cli(&["show", STARTER]).unwrap();
    assert!(!shown.contains("Review code"), "{shown}");

    // No confined Wasm worker sits beside this reader, so the plugin runs
    // inside it and the banner says so (#332).
    let plugins = home.started();
    assert!(plugins.lists(Path::new("scan.PPM")));
    assert_eq!(
        plugins.banner().as_deref(),
        Some(
            "Unsigned plugins are running: Netpbm images (org.example.netpbm, Unsigned Wasm, \
             inside Leafturn)"
        )
    );
    assert_eq!(plugins.fingerprint(), format!("{STARTER}@{hash}"));
    assert_eq!(
        decode_with(&plugins, "page.ppm", &fixtures::ppm(24, 16)).unwrap(),
        fixtures::ppm_rgba(24, 16)
    );
    // Every registry shares the one started instance; a PGM page is gray.
    assert_eq!(
        decode_with(&plugins, "gray.pgm", &fixtures::pgm(5, 3, 255))
            .unwrap()
            .len(),
        5 * 3
    );
    // Cached decodes name the plugin's payload.
    let with = still_version_with(
        &StillPolicy::default(),
        &StillProviders {
            svg: true,
            plugins: plugins.clone(),
        },
    );
    let without = still_version_with(&StillPolicy::default(), &StillProviders::builtin(true));
    assert!(
        with.ends_with(&format!("plugins:{STARTER}@{hash}")),
        "{with}"
    );
    assert_ne!(with, without);

    // The reader launch takes a book of the plugin's type from the
    // command line before it starts, and starts the plugin itself.
    let launch = home.launch();
    let book = home.dir.path().join("scan.ppm");
    fs::write(&book, fixtures::ppm(2, 2)).unwrap();
    assert!(launch.supports(&book));
    let unrelated = home.dir.path().join("notes.txt");
    fs::write(&unrelated, "text").unwrap();
    assert!(!launch.supports(&unrelated));
    let started = launch.with_plugins();
    assert!(started.supports(&book));
}

#[test]
fn the_reader_starts_only_plugins_for_still_images() {
    let home = Home::new();
    home.drop_starter(STARTER_GUEST, "");
    let manifest = home.folder().join(MANIFEST_FILE);
    let text = fs::read_to_string(&manifest).unwrap();
    fs::write(
        &manifest,
        text.replace("media = [\"still\"]", "media = [\"still\", \"archive\"]"),
    )
    .unwrap();
    home.enable();
    assert!(home.cli(&["list"]).unwrap().ends_with("\tOn\n"));
    let mut asked_for_wasm = false;
    let plugins = AppPlugins::discover(Some(&home.paths()), &[]);
    assert!(!plugins.lists(Path::new("page.ppm")));
    // A loader that could run it, so only the reader's choice keeps it off.
    let plugins = plugins.start_with(
        |wasm| {
            asked_for_wasm = wasm;
            Ok(WasmStart::Now(
                Loader::new().with_wasm(WasmRuntime::new(None).unwrap()),
            ))
        },
        never_asked,
    );
    assert!(!asked_for_wasm, "no engine for a plugin the reader skips");
    assert_eq!(
        plugins.fingerprint(),
        "",
        "approved and active, but not started"
    );
    assert!(!plugins.lists(Path::new("page.ppm")));
}

#[test]
fn an_approval_without_its_folder_is_listed_and_can_be_forgotten() {
    let home = Home::new();
    home.drop_starter(STARTER_GUEST, "");
    home.enable();
    fs::remove_dir_all(home.folder()).unwrap();
    assert_eq!(
        home.cli(&["list"]).unwrap(),
        format!("{STARTER}\t-\tUnsigned Wasm\tApproved, but not found; runs if it returns\n")
    );
    assert!(home.cli(&["show", STARTER]).is_err());
    assert_eq!(
        home.cli(&["forget", STARTER]).unwrap(),
        format!("Forgot the approval of {STARTER}.\n")
    );
    assert_eq!(home.cli(&["list"]).unwrap(), "");
    // The same payload returning is a new plugin, off until reviewed.
    home.drop_starter(STARTER_GUEST, "");
    assert!(home.cli(&["list"]).unwrap().ends_with("\tOff\n"));
}

/// A folder name can hold terminal escapes; `show` writes them as text.
#[cfg(unix)]
#[test]
fn a_hostile_folder_name_cannot_rewrite_the_review() {
    let home = Home::new();
    home.drop_starter(STARTER_GUEST, "");
    let hostile = home
        .profile()
        .join("plugins/x\u{1b}[2A\u{1b}[2KTrust: Signed\n");
    fs::rename(home.folder(), &hostile).unwrap();
    let shown = home.cli(&["show", STARTER]).unwrap();
    assert!(!shown.contains('\u{1b}'), "{shown:?}");
    assert!(
        shown.contains("x\\u{1b}[2A\\u{1b}[2KTrust: Signed\\u{a} (User)"),
        "{shown:?}"
    );
    assert_eq!(
        shown
            .lines()
            .filter(|line| line.starts_with("Trust:"))
            .count(),
        1
    );
}

#[test]
fn enabling_takes_exactly_what_was_shown() {
    let home = Home::new();
    home.drop_starter(STARTER_GUEST, "");
    let code = home.code();
    // Meanwhile the plugin asks for more memory.
    home.drop_starter(STARTER_GUEST, "\n[capabilities]\nmemory-mib = 512\n");
    let refused = home
        .cli(&["enable", STARTER, "--review", &code])
        .unwrap_err();
    assert!(
        refused.contains("is not what that review code was shown for"),
        "{refused}"
    );
    assert!(!home.state().exists() && !home.store().exists());
    assert!(home.cli(&["enable", STARTER, "--review", "0123"]).is_err());
    // A code for the plugin as it is now enables exactly that.
    home.enable();
    assert_eq!(
        home.started().fingerprint(),
        format!("{STARTER}@{}", PayloadHash::of(STARTER_GUEST))
    );
}

#[test]
fn an_update_waits_while_the_approved_payload_keeps_serving() {
    let home = Home::new();
    home.drop_starter(STARTER_GUEST, "");
    home.enable();
    let approved = PayloadHash::of(STARTER_GUEST);
    let update = rebuilt(STARTER_GUEST);
    home.drop_starter(&update, "\n[capabilities]\nmemory-mib = 512\n");

    let shown = home.cli(&["show", STARTER]).unwrap();
    for line in [
        "Status: Update waiting for review; the approved version runs",
        &format!("SHA-256: {}", PayloadHash::of(&update)),
        "Update waiting for review:",
        &format!(
            "  New payload: SHA-256 {}, replacing the approved {approved}",
            PayloadHash::of(&update)
        ),
        "  Memory from 256 to 512 MiB",
    ] {
        assert!(
            shown.lines().any(|shown| shown == line),
            "{line} in {shown}"
        );
    }
    let plugins = home.started();
    assert_eq!(plugins.fingerprint(), format!("{STARTER}@{approved}"));
    assert_eq!(
        decode_with(&plugins, "page.ppm", &fixtures::ppm(3, 3)).unwrap(),
        fixtures::ppm_rgba(3, 3)
    );

    // Accepting it runs the update from the next start.
    home.enable();
    assert_eq!(
        home.started().fingerprint(),
        format!("{STARTER}@{}", PayloadHash::of(&update))
    );
}

#[test]
fn a_tampered_store_copy_never_runs() {
    let home = Home::new();
    home.drop_starter(STARTER_GUEST, "");
    home.enable();
    let stored = home
        .store()
        .join(PayloadHash::of(STARTER_GUEST).to_string());
    fs::write(&stored, rebuilt(STARTER_GUEST)).unwrap();
    let plugins = home.started();
    assert_eq!(plugins.fingerprint(), "");
    assert_eq!(plugins.banner(), None);
    assert!(decode_with(&plugins, "page.ppm", &fixtures::ppm(2, 2)).is_err());
}

#[test]
fn hostile_packages_are_blocked_or_not_listed() {
    let home = Home::new();
    // A plugin that claims a Leafturn ID without Leafturn's signature.
    home.drop_starter(STARTER_GUEST, "");
    let manifest = home.folder().join(MANIFEST_FILE);
    let text = fs::read_to_string(&manifest).unwrap();
    fs::write(&manifest, text.replace(STARTER, "org.leafturn.netpbm")).unwrap();
    let shown = home.cli(&["show", "org.leafturn.netpbm"]).unwrap();
    assert!(shown.contains("Cannot be enabled:"), "{shown}");
    assert!(!shown.contains("Review code"), "{shown}");
    let refused = home
        .cli(&["enable", "org.leafturn.netpbm", "--review", "x"])
        .unwrap_err();
    assert!(
        refused.contains("cannot be enabled until its problems are fixed"),
        "{refused}"
    );

    // A payload that is a link to a file elsewhere is never read.
    #[cfg(unix)]
    {
        fs::write(&manifest, text).unwrap();
        let outside = home.dir.path().join("elsewhere.wasm");
        fs::write(&outside, STARTER_GUEST).unwrap();
        let payload = home.folder().join("netpbm.wasm");
        fs::remove_file(&payload).unwrap();
        std::os::unix::fs::symlink(&outside, &payload).unwrap();
        assert_eq!(home.cli(&["list"]).unwrap(), "");
        let missing = home.cli(&["show", STARTER]).unwrap_err();
        assert_eq!(
            missing,
            "No plugin is called org.example.netpbm. `list` shows the plugins found."
        );
    }
}

#[test]
fn a_plugins_file_that_does_not_load_turns_plugins_off_and_stays_as_it_is() {
    let home = Home::new();
    home.drop_starter(STARTER_GUEST, "");
    fs::create_dir_all(home.profile()).unwrap();
    let broken = b"schema = 1\n[[approval]]\nid = \"org.example.netpbm\"\n";
    fs::write(home.state(), broken).unwrap();
    let plugins = home.started();
    assert_eq!(plugins.fingerprint(), "");
    assert!(home.cli(&["list"]).is_err());
    assert!(home.cli(&["disable", STARTER]).is_err());
    assert_eq!(fs::read(home.state()).unwrap(), broken);
}

#[test]
fn without_a_profile_no_plugin_is_found_or_started() {
    let plugins = AppPlugins::discover(None, &[PathBuf::from("/given")]);
    assert!(!plugins.lists(Path::new("page.ppm")));
    let plugins = plugins.start_with(|_| unreachable!("nothing to start"), never_asked);
    assert_eq!(plugins.fingerprint(), "");
    assert_eq!(plugins.banner(), None);
}

#[test]
fn a_plugin_that_cannot_start_is_reported_and_leaves_the_reader_working() {
    let home = Home::new();
    home.drop_starter(STARTER_GUEST, "");
    home.enable();
    let plugins = AppPlugins::discover(Some(&home.paths()), &[]).start_with(
        |wasm| {
            assert!(wasm);
            Err("no runtime".into())
        },
        never_asked,
    );
    assert_eq!(plugins.fingerprint(), "");
    assert!(decode_with(&plugins, "page.ppm", &fixtures::ppm(1, 1)).is_err());
}

#[test]
fn changes_wait_for_the_profile_and_off_keeps_the_approval() {
    let home = Home::new();
    home.drop_starter(STARTER_GUEST, "");
    home.enable();
    {
        let _reader = session_lock(&home.target()).unwrap();
        let busy = home.cli(&["disable", STARTER]).unwrap_err();
        assert!(
            busy.contains("Could not acquire the profile lock"),
            "{busy}"
        );
        // Looking needs no lock.
        assert!(home.cli(&["list"]).is_ok());
    }
    assert_eq!(
        home.cli(&["disable", STARTER]).unwrap(),
        format!("Turned {STARTER} off. The reader stops running it at its next start.\n")
    );
    assert_eq!(home.started().fingerprint(), "");
    // Off keeps the approval: the same payload is listed as approved and
    // needs no new review to run again, while forgetting drops it.
    assert!(
        home.cli(&["show", STARTER])
            .unwrap()
            .contains("Review code")
    );
    assert_eq!(
        home.cli(&["forget", STARTER]).unwrap(),
        format!("Forgot the approval of {STARTER}.\n")
    );
    assert!(home.cli(&["disable", "org.example.absent"]).is_err());
    assert!(home.cli(&["forget", "org.example.absent"]).is_err());
}

/// The Wasm start `wasm_loader` chose, as a loader.
fn now(start: Result<WasmStart, String>) -> Loader {
    match start.unwrap() {
        WasmStart::Now(loader) => loader,
        WasmStart::Held { reason, .. } => panic!("held: {reason}"),
    }
}

#[test]
fn wasm_plugins_run_in_the_confined_worker_when_the_system_can_run_it() {
    let helper = PathBuf::from("/opt/leafturn/lt-wasm-worker");
    let mut probed = None;
    let loader = now(wasm_loader(
        Ok(helper.clone()),
        |path| {
            probed = Some(path.to_owned());
            Ok(WorkerBound::AddressSpace)
        },
        || panic!("the reader makes no Wasm engine of its own"),
    ));
    assert_eq!(probed, Some(helper));
    assert_eq!(loader.isolation(PluginKind::Wasm), Isolation::Worker);
    assert!(format!("{loader:?}").contains("/opt/leafturn/lt-wasm-worker"));
}

#[test]
fn without_a_usable_worker_wasm_plugins_run_inside_leafturn() {
    let runtime = || WasmRuntime::new(None).map_err(|error| error.to_string());
    // Neither a scope nor an address-space limit holds a confined helper,
    // as on a kernel without Landlock.
    let loader = now(wasm_loader(
        Ok(PathBuf::from("/usr/lib/leafturn/lt-wasm-worker")),
        |_| {
            Err(WorkerProbeError::Unavailable(
                "no capped scope: Failed to connect to user scope bus; no address-space limit: \
                 Wasm worker: confinement is incomplete"
                    .into(),
            ))
        },
        runtime,
    ));
    assert_eq!(loader.isolation(PluginKind::Wasm), Isolation::InProcess);
    // The program's own path is unknown, so no helper is asked.
    let loader = now(wasm_loader(
        Err("no program path".into()),
        |_| panic!("no helper to probe"),
        runtime,
    ));
    assert_eq!(loader.isolation(PluginKind::Wasm), Isolation::InProcess);
    // Without an engine either, no Wasm plugin runs.
    assert_eq!(
        wasm_loader(
            Err("no program path".into()),
            |_| Ok(WorkerBound::Scope),
            || Err("no engine".into())
        )
        .err(),
        Some("no engine".into())
    );
}

/// #387: a probe that only runs out of time is no answer, so Wasm plugins
/// wait for the worker instead of running inside the reader.
#[test]
fn a_probe_that_gets_no_answer_holds_wasm_plugins_for_the_worker() {
    let helper = PathBuf::from("/usr/libexec/leafturn/lt-wasm-worker");
    let start = wasm_loader(
        Ok(helper.clone()),
        |_| {
            Err(WorkerProbeError::NoAnswer(
                "/usr/bin/systemd-run did not finish within 5s".into(),
            ))
        },
        || panic!("no Wasm engine of the reader's own"),
    )
    .unwrap();
    let WasmStart::Held {
        helper: held,
        reason,
    } = start
    else {
        panic!("the reader must not run Wasm plugins in process");
    };
    assert_eq!(held, helper);
    assert_eq!(reason, "/usr/bin/systemd-run did not finish within 5s");
}

/// #387 done when: with a probe that times out, no Wasm plugin starts in
/// process. When the probe later answers, they start in the confined
/// worker, and the banner says what happened.
#[test]
fn wasm_plugins_held_for_the_worker_start_in_it_once_it_answers() {
    let home = Home::new();
    home.drop_starter(STARTER_GUEST, "");
    home.enable();
    let worker = crate::plugin_cost_tests::confined_worker();
    let (helper, bound) = worker
        .clone()
        .unwrap_or_else(|| (home.profile().join("lt-wasm-worker"), WorkerBound::Scope));
    let (plugins, answer) = held(&home, &helper);
    // Nothing runs while the worker has not answered, and the banner says
    // why the plugin is off.
    assert!(isolation(&plugins).is_empty());
    assert_eq!(plugins.fingerprint(), "");
    assert!(!plugins.lists(Path::new("page.ppm")));
    assert_eq!(
        plugins.banner().as_deref(),
        Some("Wasm plugins are off until the confined worker answers")
    );
    assert_eq!(plugins.current().fingerprint(), "");
    let before = plugins.current();

    answer.send(Ok(bound)).unwrap();
    wait_until_settled(&plugins);
    let late = plugins.current();
    // What was taken before keeps its plugins: a page decoded under one
    // set is never cached under another's fingerprint.
    assert_eq!(before.fingerprint(), "");
    assert!(isolation(&before).is_empty());
    if worker.is_some() {
        assert_eq!(isolation(&late), [Isolation::Worker]);
        assert_eq!(
            late.banner().as_deref(),
            Some("Unsigned plugins are running: Netpbm images (org.example.netpbm, Unsigned Wasm)")
        );
        assert!(late.lists(Path::new("scan.ppm")));
        assert_eq!(
            decode_with(&late, "page.ppm", &fixtures::ppm(3, 2)).unwrap(),
            fixtures::ppm_rgba(3, 2)
        );
    } else {
        // Here the worker cannot start, so the plugin does not run at all.
        assert!(isolation(&late).is_empty());
        assert_eq!(late.banner(), None);
    }
    assert!(late.settled().is_none(), "the answer is final");
}

#[test]
fn wasm_plugins_stay_off_for_the_session_when_the_worker_never_answers() {
    let home = Home::new();
    home.drop_starter(STARTER_GUEST, "");
    home.enable();
    for (answer, banner) in [
        (
            WorkerProbeError::NoAnswer("systemd-run did not finish within 15s".into()),
            "Wasm plugins are off for this session: the confined worker did not answer",
        ),
        // A refusal after a probe ran out of time can still be about timing,
        // so it does not let them run in process either.
        (
            WorkerProbeError::Unavailable("Failed to connect to bus".into()),
            "Wasm plugins are off for this session: the confined worker cannot run",
        ),
    ] {
        let (plugins, sender) = held(&home, &home.profile().join("lt-wasm-worker"));
        sender.send(Err(answer)).unwrap();
        wait_until_settled(&plugins);
        let late = plugins.current();
        assert!(isolation(&late).is_empty());
        assert_eq!(late.fingerprint(), "");
        assert_eq!(late.banner().as_deref(), Some(banner));
    }
}

#[test]
fn the_worker_is_asked_again_until_it_answers_or_the_tries_run_out() {
    let helper = Path::new("/usr/lib/leafturn/lt-wasm-worker");
    let no_answer = || WorkerProbeError::NoAnswer("did not finish within 15s".into());
    let ask = |answers: Vec<Result<WorkerBound, WorkerProbeError>>| {
        let mut answers = answers.into_iter();
        let mut pauses = Vec::new();
        let mut waits = Vec::new();
        let answer = ask_again(
            helper,
            |asked, within| {
                assert_eq!(asked, helper);
                waits.push(within);
                answers.next().expect("asked once too often")
            },
            |pause| pauses.push(pause),
        );
        assert!(waits.iter().all(|&within| within == ASK_AGAIN_WITHIN));
        assert_eq!(waits.len(), pauses.len());
        (answer, pauses)
    };
    let (answer, pauses) = ask(vec![
        Err(no_answer()),
        Err(no_answer()),
        Ok(WorkerBound::AddressSpace),
    ]);
    assert_eq!(answer, Ok(WorkerBound::AddressSpace));
    assert_eq!(pauses, ASK_AGAIN_AFTER[..3]);
    let refused = WorkerProbeError::Unavailable("Failed to connect to bus".into());
    let (answer, pauses) = ask(vec![Err(no_answer()), Err(refused.clone())]);
    assert_eq!(answer, Err(refused));
    assert_eq!(pauses.len(), 2);
    let (answer, pauses) = ask(vec![Err(no_answer()); ASK_AGAIN_AFTER.len()]);
    assert_eq!(answer, Err(no_answer()));
    assert_eq!(pauses, ASK_AGAIN_AFTER);
}

/// The banner of a window opened while Wasm plugins wait changes once the
/// worker answers.
#[test]
fn an_open_window_shows_what_the_late_answer_changed() {
    let home = Home::new();
    home.drop_starter(STARTER_GUEST, "");
    home.enable();
    let (answer, answered) = mpsc::channel();
    let helper = home.profile().join("lt-wasm-worker");
    let launch = home.launch().with_plugins_from(|plugins| {
        plugins.start_with(
            |_| {
                Ok(WasmStart::Held {
                    helper,
                    reason: "did not finish within 5s".into(),
                })
            },
            move |_: &Path| answered.recv().unwrap(),
        )
    });
    let plugins = launch.still_providers().plugins;
    let app = gpui_kit::TestAppContext::single();
    let window = app.update(|cx| {
        launch.bind_open(cx);
        crate::open_window_for(crate::book_open::Opening::empty(), launch, cx).unwrap()
    });
    let banner = |app: &gpui_kit::TestAppContext| {
        app.update(|cx| window.read(cx).unwrap().plugin_banner().map(str::to_owned))
    };
    assert_eq!(
        banner(&app).as_deref(),
        Some("Wasm plugins are off until the confined worker answers")
    );
    answer
        .send(Err(WorkerProbeError::NoAnswer("no answer".into())))
        .unwrap();
    wait_until_settled(&plugins);
    app.run_until_parked();
    assert_eq!(
        banner(&app).as_deref(),
        Some("Wasm plugins are off for this session: the confined worker did not answer")
    );
    app.update(gpui_kit::App::shutdown);
}

#[test]
fn a_plugin_thumbnail_is_made_again_after_the_plugin_payload_changes() {
    use std::sync::{Arc, atomic::AtomicBool};

    use lt_raster::thumbnail::ThumbnailPolicy;
    use lt_sched::still::Limits;
    use lt_ui::reader::ThumbnailSource as _;

    use crate::thumbnails::{BookThumbnails, open_cache};

    let home = Home::new();
    home.drop_starter(STARTER_GUEST, "");
    home.enable();
    let folder = home.dir.path().join("book");
    fs::create_dir_all(&folder).unwrap();
    fs::write(folder.join("gray.pgm"), fixtures::pgm(64, 48, 255)).unwrap();
    let cache = open_cache(&home.dir.path().join("thumbnails"), Limits::default()).unwrap();
    // The folder's one page as the reader thumbnails it with `plugins`. A
    // cancelled job cannot make a thumbnail, so it succeeds only by
    // recalling a kept one.
    let thumbnail = |plugins: &AppPlugins, cancelled: bool| {
        let providers = StillProviders {
            svg: false,
            plugins: plugins.clone(),
        };
        let policy = StillPolicy::default();
        let book = open(
            &folder,
            &OpenOptions::default(),
            stills_with(policy.clone(), &providers),
        )
        .unwrap();
        let source = BookThumbnails {
            reader: book.page_reader(),
            provider: still_version_with(&policy, &providers),
            policy,
            providers,
            cache: Some(Arc::clone(&cache)),
        };
        let page = book.order().request(0).unwrap().handle();
        let job = source
            .job(page, ThumbnailPolicy::default(), None, Limits::default())
            .unwrap();
        (job.work.data)(Arc::new(AtomicBool::new(cancelled)))
            .map(|image| image.width())
            .map_err(|failure| format!("{failure:?}"))
    };

    let approved = home.started();
    assert_eq!(thumbnail(&approved, false), Ok(64));
    assert_eq!(cache.stats().unwrap().entries, 1);
    assert_eq!(thumbnail(&approved, true), Ok(64));

    let update = rebuilt(STARTER_GUEST);
    home.drop_starter(&update, "");
    home.enable();
    let updated = home.started();
    assert_eq!(
        updated.fingerprint(),
        format!("{STARTER}@{}", PayloadHash::of(&update))
    );
    assert!(
        thumbnail(&updated, true).is_err(),
        "the previous payload's thumbnail was served"
    );
    assert_eq!(thumbnail(&updated, false), Ok(64));
    assert_eq!(thumbnail(&updated, true), Ok(64));
    // The new payload's thumbnail replaced the old one.
    assert_eq!(cache.stats().unwrap().entries, 1);
}

/// A thread asking the worker that panics still settles the plugins, with
/// Wasm plugins off for the session rather than waiting forever.
#[test]
fn a_probe_thread_that_fails_leaves_wasm_plugins_off_for_the_session() {
    let home = Home::new();
    home.drop_starter(STARTER_GUEST, "");
    home.enable();
    let plugins = AppPlugins::discover(Some(&home.paths()), &[]).start_with(
        |_| {
            Ok(WasmStart::Held {
                helper: PathBuf::from("lt-wasm-worker"),
                reason: "did not finish within 5s".into(),
            })
        },
        |_: &Path| panic!("the probe thread failed"),
    );
    wait_until_settled(&plugins);
    assert_eq!(
        plugins.current().banner().as_deref(),
        Some("Wasm plugins are off for this session: the confined worker did not answer")
    );
}

#[test]
fn the_banner_says_why_wasm_plugins_are_off_before_what_runs() {
    let running =
        || Some("Unsigned plugins are running: Raw (org.example.raw, Unsigned native)".to_owned());
    assert_eq!(
        banner_text(Some(HELD), running()).as_deref(),
        Some(
            "Wasm plugins are off until the confined worker answers. Unsigned plugins are \
             running: Raw (org.example.raw, Unsigned native)"
        )
    );
    assert_eq!(banner_text(Some(HELD), None).as_deref(), Some(HELD));
    assert_eq!(banner_text(None, running()), running());
    assert_eq!(banner_text(None, None), None);
}
