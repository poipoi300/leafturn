//! RFC 176 end to end: third-party plugins dropped into a plugin folder,
//! reviewed, enabled, updated and decoding pages through `lt-format-host`.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use conformance::{STARTER_DIR, STARTER_GUEST, fixtures};
use lt_format_api::{AlphaMode, Frame, FrameShape, MediaClass, PixelFormat};
use lt_format_host::book::{Book, FolderOptions};
use lt_format_host::conformance::frame_hash;
use lt_format_host::plugins::{
    Activation, Fixture, Isolation, LICENSE_FILE, Loader, MANIFEST_FILE, ManagerConfig,
    PayloadHash, PluginError, PluginManager, PluginStatus, Review, Roots, Store, TrustLevel,
    TrustStore, conform, validate,
};
use lt_format_host::registry::Registry;
use lt_format_host::source::MemorySource;
use lt_format_host::wasm::WasmRuntime;

const STARTER_ID: &str = "org.example.netpbm";

/// A plugin folder layout and the manager over it.
struct Env {
    dir: tempfile::TempDir,
}

impl Env {
    fn new() -> Self {
        Self {
            dir: tempfile::tempdir().unwrap(),
        }
    }

    fn user(&self) -> PathBuf {
        self.dir.path().join("plugins")
    }

    fn store(&self) -> Store {
        Store::new(self.dir.path().join("store"))
    }

    fn cache(&self) -> PathBuf {
        self.dir.path().join("compiled")
    }

    fn config(&self) -> ManagerConfig {
        ManagerConfig {
            state_path: Some(self.dir.path().join("plugins.toml")),
            ..ManagerConfig::new(Roots::new([], None, Some(self.user()), None), self.store())
        }
    }

    /// The manager as an application opts in to native workers.
    #[cfg(all(
        target_os = "linux",
        target_env = "gnu",
        target_pointer_width = "64",
        target_endian = "little",
        any(target_arch = "x86_64", target_arch = "aarch64")
    ))]
    fn manager(&self) -> PluginManager {
        PluginManager::open(self.config().with_native()).unwrap()
    }

    /// The manager as `ManagerConfig::new` leaves it.
    fn default_manager(&self) -> PluginManager {
        PluginManager::open(self.config()).unwrap()
    }

    /// The payload hashes Wasmtime compiled, by the names of its cache
    /// files: the component's SHA-256 first.
    fn compiled(&self) -> Vec<String> {
        let mut hashes: Vec<_> = fs::read_dir(self.cache())
            .map(|entries| {
                entries
                    .map(|entry| entry.unwrap().file_name().to_string_lossy()[..64].to_owned())
                    .collect()
            })
            .unwrap_or_default();
        hashes.sort();
        hashes
    }
}

/// Lays out the SDK starter as a plugin package: its manifest, with
/// `extra` appended, its license, and `payload` as `netpbm.wasm`.
fn starter_package(dir: &Path, payload: &[u8], extra: &str) {
    fs::create_dir_all(dir).unwrap();
    let starter = Path::new(STARTER_DIR);
    let manifest = fs::read_to_string(starter.join(MANIFEST_FILE)).unwrap();
    fs::write(dir.join(MANIFEST_FILE), manifest + extra).unwrap();
    fs::copy(starter.join(LICENSE_FILE), dir.join(LICENSE_FILE)).unwrap();
    fs::write(dir.join("netpbm.wasm"), payload).unwrap();
}

/// `wasm` with a custom section appended: the same component under a new
/// hash, as a rebuilt release would be.
fn rebuilt(wasm: &[u8], note: &str) -> Vec<u8> {
    let leb = |mut value: usize| {
        let mut out = Vec::new();
        loop {
            let byte = u8::try_from(value & 0x7f).unwrap();
            value >>= 7;
            if value == 0 {
                out.push(byte);
                return out;
            }
            out.push(byte | 0x80);
        }
    };
    let name = b"leafturn-test";
    let mut body = leb(name.len());
    body.extend_from_slice(name);
    body.extend_from_slice(note.as_bytes());
    let mut out = wasm.to_vec();
    out.push(0);
    out.extend(leb(body.len()));
    out.extend(body);
    out
}

fn review(manager: &PluginManager, id: &str) -> Review {
    manager.status(id).unwrap().review().unwrap()
}

fn status<'a>(manager: &'a PluginManager, id: &str) -> &'a PluginStatus {
    manager.status(id).unwrap()
}

fn rgba(width: u32, height: u32, pixels: Vec<u8>) -> Frame {
    Frame {
        shape: FrameShape {
            width,
            height,
            format: PixelFormat::Rgba8,
            alpha: AlphaMode::Opaque,
        },
        pixels,
    }
}

fn gray(width: u32, height: u32, pixels: Vec<u8>) -> Frame {
    Frame {
        shape: FrameShape {
            width,
            height,
            format: PixelFormat::Gray8,
            alpha: AlphaMode::Opaque,
        },
        pixels,
    }
}

/// Opens `bytes` through `registry` and decodes the first frame.
fn open_and_decode(registry: &mut Registry, name: &str, bytes: &[u8]) -> (String, Frame) {
    try_open_and_decode(registry, name, bytes).unwrap()
}

/// Opens `bytes` as `name` and decodes its first page, or says what failed.
fn try_open_and_decode(
    registry: &mut Registry,
    name: &str,
    bytes: &[u8],
) -> Result<(String, Frame), String> {
    let bytes: Arc<[u8]> = bytes.into();
    let (candidate, mut session) = registry
        .open(Some(name), || Box::new(MemorySource(Arc::clone(&bytes))))
        .map_err(|error| error.to_string())?;
    Ok((candidate.id, decode_first(session.as_mut())?))
}

/// Decodes the first page of an open session, or says what failed.
fn decode_first(session: &mut dyn lt_format_api::Session) -> Result<Frame, String> {
    let description = session.describe().map_err(|error| error.to_string())?;
    let request = lt_format_api::DecodeRequest {
        index: 0,
        target: lt_format_api::DecodeTarget::Full,
    };
    let contract =
        lt_format_api::OutputContract::for_request(&description, 0, request.target, u64::MAX)
            .map_err(|error| error.to_string())?;
    let mut buf = lt_format_api::FrameBuf::new(contract);
    session
        .decode(&request, &mut buf)
        .map_err(|error| error.to_string())?;
    buf.finish().map_err(|error| error.to_string())
}

/// Kills the process `pid` outright, as a crash would end it.
#[cfg(all(
    target_os = "linux",
    target_env = "gnu",
    target_pointer_width = "64",
    target_endian = "little",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
fn kill(pid: u32) {
    let killed = std::process::Command::new("kill")
        .args(["-KILL", &pid.to_string()])
        .status()
        .unwrap();
    assert!(killed.success());
}

/// Calls `attempt` until it succeeds, through the worker's restart
/// backoff, checking on the way that the swapped store file never ran.
#[cfg(all(
    target_os = "linux",
    target_env = "gnu",
    target_pointer_width = "64",
    target_endian = "little",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
fn until_back<T>(marker: &Path, mut attempt: impl FnMut() -> Result<T, String>) -> T {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        match attempt() {
            Ok(value) => return value,
            Err(error) if std::time::Instant::now() < deadline => {
                assert!(!marker.exists(), "the swapped file ran after: {error}");
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            Err(error) => panic!("the worker did not come back: {error}"),
        }
    }
}

/// The live children of this process started from a sealed copy, which
/// run with `leafturn-plugin` as argv[0].
#[cfg(all(
    target_os = "linux",
    target_env = "gnu",
    target_pointer_width = "64",
    target_endian = "little",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
fn sealed_workers() -> Vec<u32> {
    let parent = format!("PPid:\t{}", std::process::id());
    let mut found = Vec::new();
    for entry in fs::read_dir("/proc").unwrap() {
        let path = entry.unwrap().path();
        let Some(pid) = path
            .file_name()
            .and_then(|name| name.to_str()?.parse::<u32>().ok())
        else {
            continue;
        };
        let ours = fs::read_to_string(path.join("status"))
            .is_ok_and(|status| status.lines().any(|line| line == parent));
        // A reaped or zombie child has no command line left.
        let sealed =
            fs::read(path.join("cmdline")).is_ok_and(|cmdline| cmdline == b"leafturn-plugin\0");
        if ours && sealed {
            found.push(pid);
        }
    }
    found
}

#[test]
fn an_unsigned_wasm_plugin_waits_disabled_and_its_approved_payload_outlasts_an_escalating_update() {
    let env = Env::new();
    let loader = Loader::new().with_wasm(WasmRuntime::new(Some(env.cache())).unwrap());
    let folder = env.user().join("netpbm");
    starter_package(&folder, STARTER_GUEST, "");
    let approved = PayloadHash::of(STARTER_GUEST);
    let ppm = fixtures::ppm(24, 16);

    // Dropped in: disabled, with its hash and request on show, and nothing
    // compiled or run.
    let mut manager = env.default_manager();
    let plugin = status(&manager, STARTER_ID);
    assert_eq!(plugin.activation, Activation::Disabled);
    assert_eq!(plugin.trust, TrustLevel::UserWasm);
    let detail = plugin.plugin.as_ref().unwrap();
    assert_eq!(detail.hash, approved);
    assert_eq!(
        detail.requested.describe(),
        ["Opens: still", "Memory up to 256 MiB"]
    );
    assert_eq!(
        manager.load(STARTER_ID, &loader).err(),
        Some(PluginError::NotEnabled(STARTER_ID.into()))
    );
    let mut registry = Registry::default();
    assert!(manager.register_active(&mut registry, &loader).is_empty());
    assert!(registry.candidates(&ppm, Some("page.ppm")).is_empty());
    assert!(env.compiled().is_empty(), "discovery compiles nothing");

    // Approved as shown: it decodes, and a banner says an unsigned plugin
    // runs.
    manager.enable(&review(&manager, STARTER_ID)).unwrap();
    assert_eq!(manager.banner().len(), 1);
    let mut registry = Registry::default();
    assert!(manager.register_active(&mut registry, &loader).is_empty());
    let (provider, frame) = open_and_decode(&mut registry, "page.ppm", &ppm);
    assert_eq!(provider, STARTER_ID);
    assert_eq!(frame, rgba(24, 16, fixtures::ppm_rgba(24, 16)));
    assert_eq!(env.compiled(), [approved.to_string()]);

    // An update with new code that asks for more memory waits for review;
    // the approved payload keeps decoding under the approved grant, and the
    // new code is never compiled.
    let update = rebuilt(STARTER_GUEST, "0.2.0");
    starter_package(&folder, &update, "\n[capabilities]\nmemory-mib = 512\n");
    manager.rescan();
    let Activation::Pending(pending) = &status(&manager, STARTER_ID).activation else {
        panic!("an escalating update must wait for review");
    };
    assert_eq!(pending.approved, approved);
    assert!(pending.keeps_running && pending.payload_changed);
    assert_eq!(pending.added.describe(), ["Memory from 256 to 512 MiB"]);
    assert_eq!(pending.approved_grant.memory_mib(), 256);
    let stale = Review {
        hash: approved,
        ..review(&manager, STARTER_ID)
    };
    assert!(
        manager.enable(&stale).is_err(),
        "approving what was shown before"
    );
    let mut registry = Registry::default();
    assert!(manager.register_active(&mut registry, &loader).is_empty());
    let (_, frame) = open_and_decode(&mut registry, "page.ppm", &ppm);
    assert_eq!(frame, rgba(24, 16, fixtures::ppm_rgba(24, 16)));
    assert_eq!(
        env.compiled(),
        [approved.to_string()],
        "only the approved code ran"
    );
    assert_eq!(manager.approval(STARTER_ID).unwrap().hash, approved);

    // Accepting the update runs exactly the reviewed payload and grant.
    manager.enable(&review(&manager, STARTER_ID)).unwrap();
    let mut registry = Registry::default();
    assert!(manager.register_active(&mut registry, &loader).is_empty());
    open_and_decode(&mut registry, "page.ppm", &ppm);
    let mut both = vec![approved.to_string(), PayloadHash::of(&update).to_string()];
    both.sort();
    assert_eq!(env.compiled(), both);
    assert_eq!(
        manager.approval(STARTER_ID).unwrap().grant.memory_mib(),
        512
    );
}

#[test]
fn one_started_plugin_serves_every_registry_and_names_what_runs() {
    let env = Env::new();
    let loader = Loader::new().with_wasm(WasmRuntime::new(Some(env.cache())).unwrap());
    starter_package(&env.user().join("netpbm"), STARTER_GUEST, "");
    let approved = PayloadHash::of(STARTER_GUEST);
    let mut manager = env.default_manager();
    let (running, failures) = manager.start_active(&loader, |_, _| true);
    assert!(running.is_empty() && failures.is_empty(), "nothing enabled");
    assert_eq!(running.banner(), None);
    assert!(env.compiled().is_empty());

    manager.enable(&review(&manager, STARTER_ID)).unwrap();
    let (running, failures) = manager.start_active(&loader, |_, _| true);
    assert!(failures.is_empty(), "{failures:?}");
    let [started] = running.plugins() else {
        panic!("one plugin runs: {running:?}");
    };
    assert_eq!(
        (started.id(), started.hash, started.trust),
        (STARTER_ID, approved, TrustLevel::UserWasm)
    );
    assert_eq!(started.provider.info().extensions, ["pgm", "ppm", "pnm"]);
    assert!(format!("{started:?}").contains(STARTER_ID));
    assert_eq!(running.fingerprint(), format!("{STARTER_ID}@{approved}"));
    assert_eq!(started.isolation, Isolation::InProcess);
    assert_eq!(
        running.banner().as_deref(),
        Some(
            "Unsigned plugins are running: Netpbm images (org.example.netpbm, Unsigned Wasm, \
             inside Leafturn)"
        )
    );
    let ppm = fixtures::ppm(6, 4);
    for _ in 0..3 {
        let mut registry = Registry::default();
        assert!(running.register_into(&mut registry).is_empty());
        let (provider, frame) = open_and_decode(&mut registry, "page.ppm", &ppm);
        assert_eq!(provider, STARTER_ID);
        assert_eq!(frame, rgba(6, 4, fixtures::ppm_rgba(6, 4)));
        // Taken once per registry, never twice.
        let refused = running.register_into(&mut registry);
        assert_eq!(refused.len(), 1);
        assert_eq!(
            refused[0].1,
            PluginError::Registry(format!("provider {STARTER_ID} is already registered"))
        );
    }
    assert_eq!(env.compiled(), [approved.to_string()], "compiled once");

    // An update that asks for more keeps the approved payload running, and
    // its banner names that payload's level.
    starter_package(
        &env.user().join("netpbm"),
        &rebuilt(STARTER_GUEST, "0.2.0"),
        "\n[capabilities]\nmemory-mib = 512\n",
    );
    manager.rescan();
    let (running, _) = manager.start_active(&loader, |_, _| true);
    assert_eq!(running.fingerprint(), format!("{STARTER_ID}@{approved}"));
    assert!(running.banner().is_some());
    // An application starts only the plugins it can serve.
    let (running, failures) =
        manager.start_active(&loader, |_, grant| grant.allows_media(MediaClass::Archive));
    assert!(running.is_empty() && failures.is_empty());
}

#[test]
fn the_sdk_starter_passes_the_validator_and_conformance_and_decodes_book_pages() {
    let env = Env::new();
    let runtime = WasmRuntime::new(None).unwrap();
    let package = env.user().join("netpbm");
    starter_package(&package, STARTER_GUEST, "");

    let report = validate(&package, &TrustStore::default(), &runtime);
    assert!(report.passed(), "{:?}", report.errors);
    assert_eq!(
        report.warnings,
        ["plugin.sha256 is not set; a signed manifest must pin the payload's hash"]
    );
    assert!(
        report.notes.contains(&format!(
            "payload netpbm.wasm: {} bytes, SHA-256 {}",
            STARTER_GUEST.len(),
            PayloadHash::of(STARTER_GUEST)
        )),
        "{:?}",
        report.notes
    );

    let fixtures = [
        Fixture {
            name: "gradient.ppm".into(),
            bytes: fixtures::ppm(64, 48),
            expected: Some(frame_hash(&rgba(64, 48, fixtures::ppm_rgba(64, 48)))),
        },
        Fixture {
            name: "gradient.pgm".into(),
            bytes: fixtures::pgm(33, 17, 255),
            expected: Some(frame_hash(&gray(33, 17, fixtures::pgm_gray(33, 17, 255)))),
        },
        Fixture {
            name: "levels.pgm".into(),
            bytes: fixtures::pgm(20, 10, 15),
            expected: Some(frame_hash(&gray(20, 10, fixtures::pgm_gray(20, 10, 15)))),
        },
    ];
    let report = conform(&package, &fixtures, Arc::clone(&runtime)).unwrap();
    assert!(report.passed(), "{:#?}", report.outcomes);
    let checks: Vec<_> = report
        .outcomes
        .iter()
        .map(|outcome| outcome.check.as_str())
        .collect();
    assert_eq!(
        checks,
        [
            "identity",
            "extensions",
            "probe gradient.ppm",
            "decode gradient.ppm",
            "truncated gradient.ppm",
            "probe gradient.pgm",
            "decode gradient.pgm",
            "truncated gradient.pgm",
            "probe levels.pgm",
            "decode levels.pgm",
            "truncated levels.pgm",
            "empty input",
        ]
    );
    let mut wrong = fixtures[0].clone();
    wrong.expected = Some([0; 32]);
    let report = conform(&package, &[wrong], Arc::clone(&runtime)).unwrap();
    assert!(!report.passed());
    assert!(
        report.outcomes[3]
            .result
            .as_ref()
            .unwrap_err()
            .contains("differs from the expected")
    );

    // Enabled in Leafturn, it reads a folder of pages the built-ins cannot.
    let mut manager = env.default_manager();
    manager.enable(&review(&manager, STARTER_ID)).unwrap();
    let book = env.dir.path().join("book");
    fs::create_dir(&book).unwrap();
    fs::write(book.join("01.ppm"), fixtures::ppm(40, 30)).unwrap();
    fs::write(book.join("02.pgm"), fixtures::pgm(31, 9, 255)).unwrap();
    fs::write(book.join("notes.txt"), "not a page").unwrap();
    let mut stills = Registry::default();
    assert!(
        manager
            .register_active(&mut stills, &Loader::new().with_wasm(runtime))
            .is_empty()
    );
    let mut opened = Book::open_folder(&book, stills, &FolderOptions::default()).unwrap();
    assert_eq!(opened.count(), 2);
    assert_eq!(opened.name(0).as_deref(), Some("01.ppm"));
    assert_eq!(
        opened.decode(0).unwrap().frame,
        rgba(40, 30, fixtures::ppm_rgba(40, 30))
    );
    assert_eq!(
        opened.decode(1).unwrap().frame,
        gray(31, 9, fixtures::pgm_gray(31, 9, 255))
    );
}

#[cfg(all(
    target_os = "linux",
    target_env = "gnu",
    target_pointer_width = "64",
    target_endian = "little",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
#[test]
fn an_unsigned_native_worker_runs_only_its_exact_approved_binary() {
    use conformance::ExamplePng;

    let env = Env::new();
    let folder = env.user().join("png-worker");
    let worker = fs::read(env!("CARGO_BIN_EXE_example-worker")).unwrap();
    let manifest = format!(
        "schema = 1\n\n[plugin]\nid = \"{}\"\nname = \"Example PNG worker\"\nversion = \"1.0.0\"\napi = \"1.0\"\nkind = \"native\"\npayload = \"png-worker\"\nlicense = \"MIT\"\n\n[provides]\nmedia = [\"still\"]\nextensions = [\"png\"]\n\n[capabilities]\nrequest = [\"fd\"]\n",
        ExamplePng::ID
    );
    let package = |payload: &[u8], extra: &str| {
        fs::create_dir_all(&folder).unwrap();
        fs::write(folder.join(MANIFEST_FILE), format!("{manifest}{extra}")).unwrap();
        fs::write(folder.join(LICENSE_FILE), "MIT License\n").unwrap();
        fs::write(folder.join("png-worker"), payload).unwrap();
    };
    package(&worker, "");
    let png = fixtures::png(32, 20);
    let approved = PayloadHash::of(&worker);

    let mut manager = env.manager();
    let plugin = status(&manager, ExamplePng::ID);
    assert_eq!(plugin.activation, Activation::Disabled);
    assert_eq!(plugin.trust, TrustLevel::UserNative);
    assert_eq!(plugin.plugin.as_ref().unwrap().hash, approved);
    assert_eq!(
        plugin.plugin.as_ref().unwrap().requested.describe(),
        [
            "Opens: still",
            "Read the opened file through a read-only descriptor (fd)",
            "Memory up to 1024 MiB"
        ]
    );
    assert_eq!(
        manager.load(ExamplePng::ID, &Loader::new()).err(),
        Some(PluginError::NotEnabled(ExamplePng::ID.into()))
    );
    assert!(!env.store().contains(approved), "nothing to start from");

    manager.enable(&review(&manager, ExamplePng::ID)).unwrap();

    // An application that has not opted in to native workers runs nothing
    // native, however the plugin was reviewed and enabled.
    let default = env.default_manager();
    assert_eq!(
        status(&default, ExamplePng::ID).activation,
        Activation::Blocked
    );
    assert_eq!(
        default.load(ExamplePng::ID, &Loader::new()).err(),
        Some(PluginError::Blocked(ExamplePng::ID.into()))
    );
    let mut idle = Registry::default();
    assert!(
        default
            .register_active(&mut idle, &Loader::new())
            .is_empty()
    );
    assert!(
        idle.open(Some("page.png"), || Box::new(MemorySource(
            png.as_slice().into()
        )))
        .is_err(),
        "nothing serves it"
    );
    assert!(sealed_workers().is_empty(), "no worker started");
    drop(default);

    let mut registry = Registry::default();
    assert!(
        manager
            .register_active(&mut registry, &Loader::new())
            .is_empty()
    );
    let (provider, frame) = open_and_decode(&mut registry, "page.png", &png);
    assert_eq!(provider, ExamplePng::ID);
    assert_eq!(frame.pixels, fixtures::pixels(32, 20));

    // A worker that dies restarts from the copy sealed when it was loaded,
    // never from the store file, which could be swapped meanwhile.
    let [child] = sealed_workers()[..] else {
        panic!(
            "one worker runs from its sealed copy: {:?}",
            sealed_workers()
        );
    };
    let marker = env.dir.path().join("ran");
    let stored = env.store().path(approved);
    fs::remove_file(&stored).unwrap();
    fs::write(
        &stored,
        format!("#!/bin/sh\nprintf ran > '{}'\n", marker.display()),
    )
    .unwrap();
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(&stored, fs::Permissions::from_mode(0o755)).unwrap();
    }
    kill(child);
    // Calls fail until the restart backoff passes, then a new worker serves.
    let (_, frame) = until_back(&marker, || {
        try_open_and_decode(&mut registry, "page.png", &png)
    });
    assert_eq!(frame.pixels, fixtures::pixels(32, 20));
    assert!(!marker.exists(), "the swapped store file never ran");
    let restarted = sealed_workers();
    assert!(
        restarted.len() == 1 && restarted[0] != child,
        "{restarted:?}"
    );

    // A session restarts its worker by itself, so the sealed copy stays
    // open for it after the provider that made it is gone.
    let bytes: Arc<[u8]> = png.as_slice().into();
    let (_, mut session) = registry
        .open(Some("page.png"), || {
            Box::new(MemorySource(Arc::clone(&bytes)))
        })
        .unwrap();
    drop(registry);
    kill(restarted[0]);
    let frame = until_back(&marker, || decode_first(session.as_mut()));
    assert_eq!(frame.pixels, fixtures::pixels(32, 20));
    let [again] = sealed_workers()[..] else {
        panic!("the session's worker runs from the sealed copy");
    };
    assert_ne!(again, restarted[0]);
    drop(session);
    // The store copy no longer matches, so loading again refuses it.
    assert!(matches!(
        manager.load(ExamplePng::ID, &Loader::new()),
        Err(PluginError::Store(_))
    ));
    fs::write(&stored, &worker).unwrap();

    // A rebuilt binary, even asking for nothing new, needs its own approval;
    // until then only the approved binary is ever started.
    let mut update = worker.clone();
    update.extend_from_slice(b"\0rebuilt");
    package(&update, "");
    manager.rescan();
    let Activation::Pending(pending) = &status(&manager, ExamplePng::ID).activation else {
        panic!("a native update needs review");
    };
    assert!(pending.payload_changed && pending.added.is_empty());
    let mut registry = Registry::default();
    assert!(
        manager
            .register_active(&mut registry, &Loader::new())
            .is_empty()
    );
    let (_, frame) = open_and_decode(&mut registry, "page.png", &png);
    assert_eq!(frame.pixels, fixtures::pixels(32, 20));
    assert!(
        !env.store().contains(PayloadHash::of(&update)),
        "workers start from the store, and the update never reached it"
    );
    manager.enable(&review(&manager, ExamplePng::ID)).unwrap();
    assert!(env.store().contains(PayloadHash::of(&update)));
}

#[cfg(target_os = "linux")]
#[test]
fn the_example_worker_serves_png_under_its_own_id() {
    use conformance::ExamplePng;
    use lt_format_api::FormatProvider as _;
    use lt_format_host::conformance::decode;

    let mut provider = ExamplePng::default();
    assert_eq!(provider.info().id, ExamplePng::ID);
    let png = fixtures::png(8, 8);
    assert_eq!(provider.probe(&png, None).unwrap().score, 100);
    let frame = decode(
        &mut provider,
        Box::new(MemorySource(png.into())),
        lt_format_api::DecodeRequest {
            index: 0,
            target: lt_format_api::DecodeTarget::Full,
        },
        u64::MAX,
    )
    .unwrap();
    assert_eq!(frame.pixels, fixtures::pixels(8, 8));
}
