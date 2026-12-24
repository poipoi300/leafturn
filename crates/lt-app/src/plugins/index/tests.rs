//! `lt-app plugins fetch`, `install` and `interval`, and the reader's
//! overdue fetch, against a local HTTPS server under a certificate
//! authority and an index key made for the test.

use std::collections::HashMap;
use std::fs;
use std::io::{BufRead as _, BufReader, Write as _};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use conformance::{STARTER_DIR, STARTER_GUEST};
use lt_format_host::plugins::testing::{TestKey, index_json, wasm_manifest};
use lt_format_host::plugins::{
    FetchPolicy, IndexSource, Isolation, KeyOrigin, LICENSE_FILE, MANIFEST_FILE, PayloadHash,
    TrustStore, WorkerBound, WorkerProbeError,
};
use lt_platform::profile::{Environment, Os, Profile, ProfileMode};
use lt_plugin_fetch::HttpsSource;
use lt_provider_zip::builder::{MemberSpec, Storage, Zip64, ZipBuilder};
use lt_settings::neeview::apply::ProfileTarget;
use rcgen::{BasicConstraints, CertificateParams, IsCa, Issuer, KeyPair};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};

use super::{Catalog, IndexKey, OFFICIAL, OfficialIndex, refresh};
use crate::arguments;
use crate::book_open::ReaderLaunch;
use crate::import::session_lock;
use crate::plugin_cost_tests::confined_worker;
use crate::plugins::tests::isolation;
use crate::plugins::{AppPlugins, PluginPaths, WasmStart, command, execute_with};

const ID: &str = "org.example.indexed";
const PAYLOAD: &[u8] = b"\0asm a test payload";

/// A local HTTPS server under a certificate authority made for one test,
/// answering by path.
struct Server {
    authority: CertificateDer<'static>,
    port: u16,
    answers: Arc<Mutex<HashMap<String, Vec<u8>>>>,
}

impl Server {
    fn start() -> Self {
        let mut params = CertificateParams::new(Vec::<String>::new()).unwrap();
        params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        let ca_key = KeyPair::generate().unwrap();
        let authority = params.self_signed(&ca_key).unwrap().der().clone();
        let issuer = Issuer::new(params, ca_key);
        let key = KeyPair::generate().unwrap();
        let leaf = CertificateParams::new(vec!["127.0.0.1".to_owned()])
            .unwrap()
            .signed_by(&key, &issuer)
            .unwrap();
        let key: PrivateKeyDer<'static> = PrivatePkcs8KeyDer::from(key.serialize_der()).into();
        let config = Arc::new(
            rustls::ServerConfig::builder_with_provider(Arc::new(
                rustls::crypto::ring::default_provider(),
            ))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![leaf.der().clone()], key)
            .unwrap(),
        );
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let answers: Arc<Mutex<HashMap<String, Vec<u8>>>> = Arc::default();
        let served = Arc::clone(&answers);
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { continue };
                let connection = rustls::ServerConnection::new(Arc::clone(&config)).unwrap();
                let _ = answer(&mut rustls::StreamOwned::new(connection, stream), &served);
            }
        });
        Self {
            authority,
            port,
            answers,
        }
    }

    fn url(&self, path: &str) -> String {
        format!("https://127.0.0.1:{}{path}", self.port)
    }

    fn serve(&self, path: &str, body: impl Into<Vec<u8>>) {
        self.answers
            .lock()
            .unwrap()
            .insert(path.into(), body.into());
    }

    /// The server's index, as a build naming it with these keys ships it.
    fn catalog(&self, index_keys: &[IndexKey], plugin_keys: &[(&str, &str)]) -> Catalog {
        let url = self.url("/index.json");
        let mut catalog = Catalog::of(Some(&OfficialIndex {
            url: &url,
            index_keys,
            plugin_keys,
        }))
        .unwrap();
        catalog.source = catalog
            .source
            .map(|source| source.trusting(&[self.authority.as_ref()]));
        catalog
    }

    /// The server's index, as a build that bundles `key` to sign it, at
    /// the first floor, ships it.
    fn signed_by(&self, key: &TestKey) -> Catalog {
        self.with_floor(key, 1)
    }

    fn with_floor(&self, key: &TestKey, floor: u64) -> Catalog {
        let key = key.public();
        let index_keys = [IndexKey {
            name: "Test index",
            key: &key,
            floor,
        }];
        self.catalog(&index_keys, &[])
    }

    /// Serves an index at `serial` listing `entries`, signed by `key`.
    fn publish(&self, key: &TestKey, serial: u64, entries: &[String]) {
        let json = index_json(serial, entries);
        self.serve("/index.json.minisig", key.sign(json.as_bytes()));
        self.serve("/index.json", json);
    }
}

fn answer(
    tls: &mut rustls::StreamOwned<rustls::ServerConnection, std::net::TcpStream>,
    answers: &Mutex<HashMap<String, Vec<u8>>>,
) -> std::io::Result<()> {
    let mut head = String::new();
    let mut reader = BufReader::new(&mut *tls);
    while reader.read_line(&mut head)? != 0 && !head.ends_with("\r\n\r\n") {}
    let path = head.split(' ').nth(1).unwrap_or_default();
    let found = answers.lock().unwrap().get(path).cloned();
    let (status, body) = found.map_or(("404 Not Found", Vec::new()), |body| ("200 OK", body));
    write!(
        tls,
        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    )?;
    tls.write_all(&body)?;
    tls.conn.send_close_notify();
    tls.flush()
}

/// The index key the build under test bundles.
fn index_key() -> TestKey {
    TestKey::new(31)
}

/// An index entry for `id` built against `api`, whose package is at `url`
/// and holds `payload`.
fn entry(id: &str, api: &str, url: &str, payload: &[u8]) -> String {
    format!(
        r#"{{"id": "{id}", "name": "Test plugin", "version": "1.2.0", "kind": "wasm",
            "api": "{api}", "summary": "Reads \u202etest files.", "license": "MIT",
            "url": "{url}", "sha256": "{}", "size": {}, "media": ["still"]}}"#,
        PayloadHash::of(payload),
        payload.len()
    )
}

/// The package of the test plugin holding `payload`, as ZIP bytes.
fn package(dir: &Path, payload: &[u8]) -> Vec<u8> {
    let manifest = wasm_manifest(ID, "plugin.wasm");
    zip(
        dir,
        &[
            ("leafturn-plugin.toml", manifest.as_bytes()),
            ("plugin.wasm", payload),
            ("LICENSE", b"MIT License\n".as_slice()),
        ],
    )
}

/// The SDK's starter Wasm plugin, a working Netpbm reader, packaged as the
/// index lists it.
fn starter_package(dir: &Path) -> Vec<u8> {
    let starter = Path::new(STARTER_DIR);
    let manifest = fs::read(starter.join(MANIFEST_FILE)).unwrap();
    let license = fs::read(starter.join(LICENSE_FILE)).unwrap();
    zip(
        dir,
        &[
            (MANIFEST_FILE, &manifest),
            ("netpbm.wasm", STARTER_GUEST),
            (LICENSE_FILE, &license),
        ],
    )
}

/// A ZIP archive of `members`, deflated, as bytes.
fn zip(dir: &Path, members: &[(&str, &[u8])]) -> Vec<u8> {
    let path = dir.join("package.zip");
    let mut builder = ZipBuilder::new(fs::File::create(&path).unwrap());
    for &(name, bytes) in members {
        let spec = MemberSpec {
            storage: Storage::Deflated,
            ..MemberSpec::stored(name.as_bytes())
        };
        builder.add(spec, bytes).unwrap();
    }
    builder.finish(b"", Zip64::Auto).unwrap();
    fs::read(path).unwrap()
}

/// A profile directory, driven as `lt-app plugins --profile` drives it.
struct Home {
    dir: tempfile::TempDir,
}

impl Home {
    fn new() -> Self {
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

    fn state(&self) -> String {
        fs::read_to_string(self.profile().join("plugins.toml")).unwrap_or_default()
    }

    fn cli(&self, catalog: &Catalog, args: &[&str]) -> Result<String, String> {
        let profile = self.profile();
        let matches = command()
            .try_get_matches_from(
                ["plugins", "--profile", profile.to_str().unwrap()]
                    .iter()
                    .chain(args),
            )
            .unwrap();
        let mut out = Vec::new();
        execute_with(&matches, &Environment::from_process(), &mut out, catalog)
            .map(|()| String::from_utf8(out).unwrap())
    }

    /// Approves and enables `id` with the review code `show` prints.
    fn enable(&self, catalog: &Catalog, id: &str) {
        let shown = self.cli(catalog, &["show", id]).unwrap();
        let code = shown
            .lines()
            .find_map(|line| line.strip_prefix("Review code: "))
            .and_then(|line| line.split_whitespace().next())
            .unwrap()
            .to_owned();
        self.cli(catalog, &["enable", id, "--review", &code])
            .unwrap();
    }

    /// The reader's plugins, started as a reader start starts them.
    fn started(&self) -> AppPlugins {
        AppPlugins::discover(Some(&PluginPaths::new(&self.target(), false)), &[]).start()
    }
}

#[test]
fn this_build_names_no_index_and_bundles_no_key_until_both_are_chosen() {
    // Where the index is hosted and who keeps its key are open (#368).
    assert!(OFFICIAL.is_none());
    let official = Catalog::official();
    assert!(official.keys().keys().is_empty());

    // tests/integration/plugins_cli.rs drives `fetch` and `install` through the binary.
    let home = Home::new();
    assert_eq!(
        home.cli(&official, &["interval", "7"]).unwrap(),
        "The reader fetches the plugin index every 7 days. This build names no plugin index to fetch.\n"
    );
    // A reader with an interval due fetches nothing.
    assert!(home.started().refresh_index_if_due(&official).is_none());
}

#[test]
fn an_official_index_names_a_fetchable_url_and_keys_that_read() {
    let (index, plugins) = (index_key().public(), TestKey::new(34).public());
    let index_keys = [IndexKey {
        name: "Leafturn index",
        key: &index,
        floor: 7,
    }];
    let plugin_keys = [("Leafturn plugins", plugins.as_str())];
    let official = |url, index_keys| OfficialIndex {
        url,
        index_keys,
        plugin_keys: &plugin_keys,
    };
    let catalog = Catalog::of(Some(&official(
        "https://plugins.example.org/v1/index.json",
        &index_keys,
    )))
    .unwrap();
    let source = catalog.source().unwrap();
    assert_eq!(
        source.signature_url(),
        "https://plugins.example.org/v1/index.json.minisig"
    );
    // Only the index key may sign the index (#369), from its release's floor.
    let bundled: Vec<_> = catalog
        .keys()
        .keys()
        .iter()
        .map(|key| (key.name.as_str(), key.origin, key.index_floor()))
        .collect();
    assert_eq!(
        bundled,
        [
            ("Leafturn index", KeyOrigin::Bundled, Some(7)),
            ("Leafturn plugins", KeyOrigin::Bundled, None),
        ]
    );
    assert_eq!(catalog.keys().index_floor(), Some(7));

    let zero = [IndexKey {
        name: "Leafturn index",
        key: &index,
        floor: 0,
    }];
    let unreadable = [IndexKey {
        name: "Leafturn index",
        key: "not a key",
        floor: 1,
    }];
    for (url, index_keys, error) in [
        (
            "https://plugins.example.org/index.json",
            [].as_slice(),
            "https://plugins.example.org/index.json names no key to sign it",
        ),
        (
            "http://plugins.example.org/index.json",
            &index_keys,
            "http://plugins.example.org/index.json is not an https URL with a host and no user name, password or fragment",
        ),
        (
            "https://plugins.example.org/index.json",
            &zero,
            "index key Leafturn index has floor 0; the first official index carries serial 1",
        ),
    ] {
        assert_eq!(
            Catalog::of(Some(&official(url, index_keys))).unwrap_err(),
            error
        );
    }
    let error = Catalog::of(Some(&official(
        "https://plugins.example.org/index.json",
        &unreadable,
    )))
    .unwrap_err();
    assert!(error.contains("not a key"), "{error}");
    let error = Catalog::of(Some(&OfficialIndex {
        url: "https://plugins.example.org/index.json",
        index_keys: &index_keys,
        plugin_keys: &[("Leafturn plugins", "not a key")],
    }))
    .unwrap_err();
    assert!(error.contains("not a key"), "{error}");
}

#[test]
fn fetch_lists_a_signed_index_and_records_its_serial() {
    let server = Server::start();
    let key = index_key();
    let url = server.url("/indexed.zip");
    server.publish(
        &key,
        4,
        &[
            entry(ID, "1.0", &url, PAYLOAD),
            entry("org.example.future", "9.0", &url, PAYLOAD),
        ],
    );
    let home = Home::new();
    let listed = home.cli(&server.signed_by(&key), &["fetch"]).unwrap();
    assert_eq!(
        listed,
        format!(
            "{ID}\t1.2.0\twasm\tinstallable\tReads \\u{{202e}}test files.\n\
             org.example.future\t1.2.0\twasm\tfor another Leafturn API\tReads \\u{{202e}}test files.\n"
        )
    );
    let state = home.state();
    assert!(state.contains("last-serial = 4"), "{state}");
    assert!(state.contains("last-fetch = "), "{state}");

    server.publish(&key, 4, &[]);
    assert_eq!(
        home.cli(&server.signed_by(&key), &["fetch"]).unwrap(),
        "The index lists no plugins.\n"
    );
    // An older index is a replay.
    server.publish(&key, 3, &[]);
    let error = home.cli(&server.signed_by(&key), &["fetch"]).unwrap_err();
    assert_eq!(error, "index serial 3 is older than the accepted serial 4");
}

#[test]
fn an_index_from_no_bundled_index_key_or_below_the_floor_is_refused_and_nothing_is_saved() {
    let server = Server::start();
    let key = index_key();
    server.publish(&key, 4, &[]);
    let home = Home::new();
    let (public, other) = (key.public(), TestKey::new(32).public());
    let other = [IndexKey {
        name: "Other index",
        key: &other,
        floor: 1,
    }];
    let untrusted = "the index is not signed by a trusted key";
    for (catalog, error) in [
        (server.signed_by(&TestKey::new(32)), untrusted),
        (server.catalog(&other, &[("Plugins", &public)]), untrusted),
        (
            server.with_floor(&key, 5),
            "index serial 4 is older than serial 5, the oldest this release accepts; \
             the source may be replaying an old index",
        ),
    ] {
        for args in [["fetch"].as_slice(), &["install", ID]] {
            assert_eq!(home.cli(&catalog, args).unwrap_err(), error);
        }
    }
    assert_eq!(home.state(), "");
    assert!(!home.profile().join("plugins").exists());
    // At the floor, the same index is accepted.
    assert!(home.cli(&server.with_floor(&key, 4), &["fetch"]).is_ok());
}

#[test]
fn install_puts_the_listed_plugin_in_the_profile_switched_off() {
    let server = Server::start();
    let key = index_key();
    let home = Home::new();
    server.serve("/indexed.zip", package(home.dir.path(), PAYLOAD));
    let url = server.url("/indexed.zip");
    server.publish(&key, 1, &[entry(ID, "1.0", &url, PAYLOAD)]);
    let catalog = server.signed_by(&key);

    let installed = home.cli(&catalog, &["install", ID]).unwrap();
    let folder = home.profile().join("plugins").join(ID);
    assert_eq!(
        installed,
        format!(
            "Installed {ID} 1.2.0 in {}.\nStatus: Off\nReview it with `show {ID}`.\n",
            folder.display()
        )
    );
    assert_eq!(fs::read(folder.join("plugin.wasm")).unwrap(), PAYLOAD);
    assert_eq!(
        home.cli(&catalog, &["list"]).unwrap(),
        format!("{ID}\t1.2.0\tUnsigned Wasm\tOff\n")
    );
    let shown = home.cli(&catalog, &["show", ID]).unwrap();
    assert!(shown.contains("Status: Off"), "{shown}");
    assert!(shown.contains("Review code: "), "{shown}");

    // Installing the approved payload again changes nothing.
    home.enable(&catalog, ID);
    assert_eq!(
        home.cli(&catalog, &["install", ID]).unwrap(),
        format!(
            "Installed {ID} 1.2.0 in {}.\nStatus: On\n",
            folder.display()
        )
    );

    // An update waits for review while the approved payload keeps running.
    let update = b"\0asm an updated payload";
    server.serve("/indexed.zip", package(home.dir.path(), update));
    server.publish(&key, 2, &[entry(ID, "1.0", &url, update)]);
    assert_eq!(
        home.cli(&catalog, &["install", ID]).unwrap(),
        format!(
            "Installed {ID} 1.2.0 in {}.\nStatus: Update waiting for review; the approved version runs\nReview it with `show {ID}`.\n",
            folder.display()
        )
    );
    assert_eq!(fs::read(folder.join("plugin.wasm")).unwrap(), update);

    // The index does not list everything.
    assert_eq!(
        home.cli(&catalog, &["install", "org.example.absent"])
            .unwrap_err(),
        "the index does not list org.example.absent"
    );
}

#[test]
fn the_interval_is_saved_in_plugins_toml_and_shown() {
    let server = Server::start();
    let catalog = server.signed_by(&index_key());
    let home = Home::new();
    let manual = "The plugin index is fetched only when you ask.\n";
    assert_eq!(home.cli(&catalog, &["interval"]).unwrap(), manual);
    assert_eq!(home.state(), "");

    assert_eq!(
        home.cli(&catalog, &["interval", "1"]).unwrap(),
        "The reader fetches the plugin index once a day.\n"
    );
    let weekly = "The reader fetches the plugin index every 7 days.\n";
    assert_eq!(home.cli(&catalog, &["interval", "7"]).unwrap(), weekly);
    assert!(
        home.state().contains("interval-days = 7"),
        "{}",
        home.state()
    );
    assert_eq!(home.cli(&catalog, &["interval"]).unwrap(), weekly);

    for wrong in ["0", "91", "1.5", "weekly", "Manual"] {
        assert_eq!(
            home.cli(&catalog, &["interval", wrong]).unwrap_err(),
            format!("{wrong} is not 1 to 90 days, or manual.")
        );
    }
    assert!(home.state().contains("interval-days = 7"));

    assert_eq!(home.cli(&catalog, &["interval", "manual"]).unwrap(), manual);
    assert!(!home.state().contains("interval-days"), "{}", home.state());
}

#[test]
fn changing_the_index_state_waits_for_the_profile_lock() {
    let server = Server::start();
    let key = index_key();
    server.publish(&key, 1, &[]);
    let catalog = server.signed_by(&key);
    let home = Home::new();
    let lock = session_lock(&home.target()).unwrap();
    for args in [
        ["fetch"].as_slice(),
        &["install", ID],
        &["interval", "7"],
        &["interval", "manual"],
    ] {
        let error = home.cli(&catalog, args).unwrap_err();
        assert!(
            error.starts_with("Could not acquire the profile lock."),
            "{args:?}: {error}"
        );
    }
    // Reading the interval changes nothing.
    assert!(home.cli(&catalog, &["interval"]).is_ok());
    drop(lock);
    assert_eq!(home.state(), "");
    assert!(home.cli(&catalog, &["fetch"]).is_ok());
}

#[test]
fn the_reader_fetches_an_overdue_index_without_waiting_for_it() {
    let server = Server::start();
    let key = index_key();
    server.publish(&key, 6, &[]);
    let catalog = server.signed_by(&key);
    let home = Home::new();

    // Manual: never fetched unattended.
    assert!(home.started().refresh_index_if_due(&catalog).is_none());

    home.cli(&catalog, &["interval", "3"]).unwrap();
    let fetched = home.started().refresh_index_if_due(&catalog).unwrap();
    assert_eq!(fetched.join().unwrap(), Ok(()));
    let state = home.state();
    assert!(state.contains("last-serial = 6"), "{state}");
    assert!(state.contains("interval-days = 3"), "{state}");

    // Fetched just now: not due again for three days.
    assert!(home.started().refresh_index_if_due(&catalog).is_none());
    // Found, but not started: not yet the program that runs.
    let found = AppPlugins::discover(Some(&PluginPaths::new(&home.target(), false)), &[]);
    assert!(found.refresh_index_if_due(&catalog).is_none());
    // No profile, nothing to record a fetch in.
    assert!(
        AppPlugins::default()
            .refresh_index_if_due(&catalog)
            .is_none()
    );
}

#[test]
fn a_failed_overdue_fetch_saves_nothing_and_is_tried_again() {
    let server = Server::start();
    server.publish(&TestKey::new(33), 1, &[]);
    let catalog = server.signed_by(&index_key());
    let home = Home::new();
    home.cli(&catalog, &["interval", "1"]).unwrap();
    let before = home.state();

    let fetched = home.started().refresh_index_if_due(&catalog).unwrap();
    assert_eq!(
        fetched.join().unwrap(),
        Err("the index is not signed by a trusted key".to_owned())
    );
    assert_eq!(home.state(), before);
    // Unreachable: the download fails before plugins.toml is read.
    let missing = Server::start().signed_by(&index_key());
    let fetched = home.started().refresh_index_if_due(&missing).unwrap();
    assert!(fetched.join().unwrap().unwrap_err().contains("404"));
    assert_eq!(home.state(), before);
}

#[test]
fn a_reader_launch_fetches_only_the_index_this_build_names() {
    let home = Home::new();
    let environment = Environment {
        os: Os::Linux,
        home: None,
        xdg_config_home: None,
        xdg_data_home: None,
        app_data: None,
        executable_directory: Some(home.profile()),
    };
    let profile = Profile::resolve(ProfileMode::Portable, &environment).unwrap();
    let args = arguments().try_get_matches_from(["lt-app"]).unwrap();
    // Due, but this build names no index.
    PluginPaths::of(&profile)
        .open(&[], &TrustStore::default())
        .unwrap()
        .set_fetch_policy(FetchPolicy::Interval { days: 1 })
        .unwrap();
    let launch = ReaderLaunch::from_args_with(&args, Some(&profile)).unwrap();
    assert!(launch.refresh_plugin_index().is_none());
    assert!(launch.with_plugins().refresh_plugin_index().is_none());
}

/// A source that runs `during` while it "downloads", then hands over the
/// index `inner` serves.
struct Slow<S, F> {
    inner: S,
    during: F,
}

impl<S: IndexSource, F: Fn()> IndexSource for Slow<S, F> {
    fn fetch(&self) -> Result<(Vec<u8>, String), String> {
        (self.during)();
        self.inner.fetch()
    }
}

#[test]
fn a_change_made_while_the_index_downloads_survives_the_save() {
    let server = Server::start();
    let key = index_key();
    server.publish(&key, 2, &[]);
    let catalog = server.signed_by(&key);
    let home = Home::new();
    let paths = PluginPaths::new(&home.target(), false);
    let source = Slow {
        inner: catalog.source.clone().unwrap(),
        during: || {
            paths
                .open(&[], &TrustStore::default())
                .unwrap()
                .set_fetch_policy(FetchPolicy::Interval { days: 9 })
                .unwrap();
        },
    };
    refresh(&paths, &source, catalog.keys()).unwrap();
    let state = home.state();
    assert!(state.contains("interval-days = 9"), "{state}");
    assert!(state.contains("last-serial = 2"), "{state}");
}

#[test]
fn a_reader_start_does_not_wait_for_a_server_that_never_answers() {
    let silent = TcpListener::bind("127.0.0.1:0").unwrap();
    let mut catalog = Server::start().signed_by(&index_key());
    catalog.source = Some(
        HttpsSource::new(&format!(
            "https://127.0.0.1:{}/index.json",
            silent.local_addr().unwrap().port()
        ))
        .unwrap(),
    );
    let home = Home::new();
    home.cli(&catalog, &["interval", "1"]).unwrap();
    let started = std::time::Instant::now();
    let fetching = home.started().refresh_index_if_due(&catalog).unwrap();
    assert!(started.elapsed() < std::time::Duration::from_secs(5));
    std::thread::sleep(std::time::Duration::from_millis(200));
    assert!(!fetching.is_finished());
}

/// The reader's plugins from `home`, started while the confined worker
/// does not answer, with `helper` as the worker. The background probe
/// answers with what is sent on the returned channel.
fn held_start(
    home: &Home,
    helper: PathBuf,
) -> (
    AppPlugins,
    std::sync::mpsc::Sender<Result<WorkerBound, WorkerProbeError>>,
) {
    let (answer, answered) = std::sync::mpsc::channel();
    let plugins = AppPlugins::discover(Some(&PluginPaths::new(&home.target(), false)), &[])
        .start_with(
            |wasm| {
                assert!(wasm, "an enabled Wasm plugin waits for the worker");
                Ok(WasmStart::Held {
                    helper,
                    reason: "systemd-run did not finish within 5s".into(),
                })
            },
            move |_: &Path| answered.recv().unwrap(),
        );
    (plugins, answer)
}

/// #387 holds Wasm plugins until the confined worker answers, then starts
/// them in a new set of plugins: a plugin the index installed starts in
/// it, an overdue fetch made meanwhile keeps its approval, and the new set
/// keeps what the reader's fetch of the index needs.
#[test]
fn an_index_installed_plugin_starts_once_held_wasm_plugins_do() {
    const STARTER: &str = "org.example.netpbm";
    let server = Server::start();
    let key = index_key();
    let home = Home::new();
    server.serve("/netpbm.zip", starter_package(home.dir.path()));
    let url = server.url("/netpbm.zip");
    let listed = entry(STARTER, "1.0", &url, STARTER_GUEST).replace("1.2.0", "0.1.0");
    server.publish(&key, 3, &[listed]);
    let catalog = server.signed_by(&key);
    home.cli(&catalog, &["install", STARTER]).unwrap();
    home.enable(&catalog, STARTER);
    home.cli(&catalog, &["interval", "1"]).unwrap();
    // Installing fetched the index; make that fetch two days old.
    let state = home.state();
    let fetched = state
        .lines()
        .find_map(|line| line.strip_prefix("last-fetch = "))
        .unwrap();
    let old = fetched.parse::<u64>().unwrap() - 2 * 86_400;
    let state = state.replace(
        &format!("last-fetch = {fetched}"),
        &format!("last-fetch = {old}"),
    );
    fs::write(home.profile().join("plugins.toml"), state).unwrap();
    server.publish(&key, 4, &[]);

    let worker = confined_worker();
    let (helper, bound) = worker
        .clone()
        .unwrap_or_else(|| (home.profile().join("lt-wasm-worker"), WorkerBound::Scope));
    let (plugins, answer) = held_start(&home, helper);
    assert!(isolation(&plugins).is_empty(), "held for the worker");
    // The fetch saves plugins.toml while the plugin waits.
    let fetched = plugins.refresh_index_if_due(&catalog).unwrap();
    assert_eq!(fetched.join().unwrap(), Ok(()));
    assert!(home.state().contains("last-serial = 4"), "{}", home.state());

    answer.send(Ok(bound)).unwrap();
    let settled = plugins.settled().unwrap();
    assert!(settled.recv_blocking().is_err(), "settling only closes it");
    let late = plugins.current();
    if worker.is_some() {
        assert_eq!(isolation(&late), [Isolation::Worker]);
        assert!(late.lists(Path::new("scan.ppm")));
    } else {
        // Here the worker cannot start, so the plugin does not run at all.
        assert!(isolation(&late).is_empty());
    }
    // The new set still knows the profile and that a fetch was due.
    assert_eq!(
        (late.0.index.paths.as_ref(), late.0.index.due),
        (plugins.0.index.paths.as_ref(), true)
    );
    let refetched = late.refresh_index_if_due(&catalog).unwrap();
    assert_eq!(refetched.join().unwrap(), Ok(()));

    // Its approval survived both saves: the next start runs it at once.
    let next = AppPlugins::discover(Some(&PluginPaths::new(&home.target(), false)), &[]);
    let status = next
        .0
        .found
        .as_ref()
        .unwrap()
        .as_ref()
        .unwrap()
        .status(STARTER);
    assert!(status.unwrap().is_active(), "still approved and on");

    // A set that gave up on the worker keeps it too.
    let (plugins, answer) = held_start(&home, home.profile().join("lt-wasm-worker"));
    answer
        .send(Err(WorkerProbeError::NoAnswer(
            "did not finish within 15s".into(),
        )))
        .unwrap();
    assert!(plugins.settled().unwrap().recv_blocking().is_err());
    let off = plugins.current();
    assert!(isolation(&off).is_empty());
    assert_eq!(off.0.index.paths, plugins.0.index.paths);
}
