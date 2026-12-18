//! The HTTPS source against a local HTTPS server: what each request carries,
//! which servers and redirects it accepts, and an index fetched and a
//! package installed end to end through the plugin manager.

use std::collections::HashMap;
use std::io::{BufRead as _, BufReader, Write as _};
use std::net::TcpListener;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use lt_format_host::plugins::testing::{TestKey, index_json, wasm_manifest};
use lt_format_host::plugins::{
    Activation, IndexError, IndexSource as _, KeyOrigin, MAX_INDEX_BYTES, ManagerConfig,
    ManagerError, PackageSource as _, PayloadHash, PluginKind, PluginManager, Roots, Store,
    TrustStore,
};
use lt_plugin_fetch::{HttpsSource, MAX_REDIRECTS};
use lt_provider_zip::builder::{MemberSpec, Storage, Zip64, ZipBuilder};
use rcgen::{BasicConstraints, CertificateParams, IsCa, Issuer, KeyPair};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};

/// A certificate authority made for one test.
struct Authority {
    der: CertificateDer<'static>,
    issuer: Issuer<'static, KeyPair>,
}

impl Authority {
    fn new() -> Self {
        let mut params = CertificateParams::new(Vec::<String>::new()).unwrap();
        params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        let key = KeyPair::generate().unwrap();
        let der = params.self_signed(&key).unwrap().der().clone();
        Self {
            der,
            issuer: Issuer::new(params, key),
        }
    }

    /// A server certificate for `names` and its key.
    fn leaf(&self, names: &[&str]) -> (CertificateDer<'static>, PrivateKeyDer<'static>) {
        let params = CertificateParams::new(
            names
                .iter()
                .map(|&name| name.to_owned())
                .collect::<Vec<_>>(),
        )
        .unwrap();
        let key = KeyPair::generate().unwrap();
        let cert = params.signed_by(&key, &self.issuer).unwrap();
        (
            cert.der().clone(),
            PrivatePkcs8KeyDer::from(key.serialize_der()).into(),
        )
    }
}

/// One answer: a status, extra header lines and a body.
#[derive(Clone)]
struct Answer {
    status: &'static str,
    headers: Vec<String>,
    body: Vec<u8>,
}

impl Answer {
    fn ok(body: impl Into<Vec<u8>>) -> Self {
        Self {
            status: "200 OK",
            // A server may set a cookie; it must never come back.
            headers: vec!["Set-Cookie: visitor=1234; Path=/".into()],
            body: body.into(),
        }
    }

    fn redirect(to: &str) -> Self {
        Self {
            status: "302 Found",
            headers: vec![format!("Location: {to}")],
            body: Vec::new(),
        }
    }
}

/// A local HTTPS server that answers by path and keeps every request head
/// it reads, byte for byte.
struct Server {
    port: u16,
    answers: Arc<Mutex<HashMap<String, Answer>>>,
    heads: Arc<Mutex<Vec<String>>>,
}

impl Server {
    fn start(authority: &Authority, names: &[&str]) -> Self {
        let (cert, key) = authority.leaf(names);
        let config = rustls::ServerConfig::builder_with_provider(Arc::new(
            rustls::crypto::ring::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![cert, authority.der.clone()], key)
        .unwrap();
        let config = Arc::new(config);
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let answers: Arc<Mutex<HashMap<String, Answer>>> = Arc::default();
        let heads: Arc<Mutex<Vec<String>>> = Arc::default();
        let (served, seen) = (Arc::clone(&answers), Arc::clone(&heads));
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { continue };
                let connection = rustls::ServerConnection::new(Arc::clone(&config)).unwrap();
                let mut tls = rustls::StreamOwned::new(connection, stream);
                let _ = answer(&mut tls, &served, &seen);
            }
        });
        Self {
            port,
            answers,
            heads,
        }
    }

    fn url(&self, path: &str) -> String {
        format!("https://127.0.0.1:{}{path}", self.port)
    }

    fn serve(&self, path: &str, answer: Answer) {
        self.answers.lock().unwrap().insert(path.into(), answer);
    }

    /// The request heads read so far, and forgets them.
    fn take_heads(&self) -> Vec<String> {
        std::mem::take(&mut self.heads.lock().unwrap())
    }

    /// The only head a request for `path` may have.
    fn plain_get(&self, path: &str) -> String {
        format!(
            "GET {path} HTTP/1.1\r\nhost: 127.0.0.1:{}\r\n\r\n",
            self.port
        )
    }
}

fn answer(
    tls: &mut rustls::StreamOwned<rustls::ServerConnection, std::net::TcpStream>,
    answers: &Mutex<HashMap<String, Answer>>,
    heads: &Mutex<Vec<String>>,
) -> std::io::Result<()> {
    let mut reader = BufReader::new(&mut *tls);
    let mut head = String::new();
    loop {
        let read = reader.read_line(&mut head)?;
        if read == 0 || head.ends_with("\r\n\r\n") {
            break;
        }
    }
    heads.lock().unwrap().push(head.clone());
    let path = head.split(' ').nth(1).unwrap_or_default().to_owned();
    let answer = answers
        .lock()
        .unwrap()
        .get(&path)
        .cloned()
        .unwrap_or(Answer {
            status: "404 Not Found",
            headers: Vec::new(),
            body: Vec::new(),
        });
    let mut out = format!(
        "HTTP/1.1 {}\r\nContent-Length: {}\r\nConnection: close\r\n",
        answer.status,
        answer.body.len()
    );
    for header in &answer.headers {
        out.push_str(header);
        out.push_str("\r\n");
    }
    out.push_str("\r\n");
    tls.write_all(out.as_bytes())?;
    tls.write_all(&answer.body)?;
    tls.flush()?;
    tls.conn.send_close_notify();
    tls.flush()
}

/// A plain TCP listener that never answers: a request a redirect sends
/// here would have left TLS.
struct Plain {
    listener: TcpListener,
}

impl Plain {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        Self { listener }
    }

    fn url(&self, path: &str) -> String {
        format!(
            "http://127.0.0.1:{}{path}",
            self.listener.local_addr().unwrap().port()
        )
    }

    /// Whether anything connected.
    fn connected(&self) -> bool {
        self.listener.accept().is_ok()
    }
}

/// The index signing key the application under test bundles.
fn index_key() -> TestKey {
    TestKey::new(21)
}

fn entry_json(id: &str, url: &str, payload: &[u8]) -> String {
    format!(
        r#"{{"id": "{id}", "name": "Test plugin", "version": "1.2.0", "kind": "wasm",
            "api": "1.0", "summary": "Reads test files.", "license": "MIT",
            "url": "{url}", "sha256": "{}", "size": {}, "media": ["still"]}}"#,
        PayloadHash::of(payload),
        payload.len()
    )
}

/// A Wasm plugin package for `id` as ZIP bytes.
fn package(dir: &Path, id: &str, payload: &[u8]) -> Vec<u8> {
    let manifest = wasm_manifest(id, "plugin.wasm");
    let path = dir.join("package.zip");
    let mut builder = ZipBuilder::new(std::fs::File::create(&path).unwrap());
    for (name, bytes) in [
        ("leafturn-plugin.toml", manifest.as_bytes()),
        ("plugin.wasm", payload),
        ("LICENSE", b"MIT License\n".as_slice()),
    ] {
        let spec = MemberSpec {
            storage: Storage::Deflated,
            ..MemberSpec::stored(name.as_bytes())
        };
        builder.add(spec, bytes).unwrap();
    }
    builder.finish(b"", Zip64::Auto).unwrap();
    std::fs::read(path).unwrap()
}

/// Serves an index of `entries` at `serial`, signed by the index key.
fn publish(server: &Server, serial: u64, entries: &[String]) -> String {
    let json = index_json(serial, entries);
    server.serve("/index.json", Answer::ok(json.clone()));
    server.serve(
        "/index.json.minisig",
        Answer::ok(index_key().sign(json.as_bytes())),
    );
    json
}

fn manager(dir: &Path) -> PluginManager {
    let mut bundled = TrustStore::default();
    bundled
        .add("Leafturn index", &index_key().public(), KeyOrigin::Bundled)
        .unwrap();
    let config = ManagerConfig {
        state_path: Some(dir.join("plugins.toml")),
        bundled_keys: bundled,
        runnable: vec![PluginKind::Wasm],
        ..ManagerConfig::new(
            Roots::new([], None, Some(dir.join("plugins")), None),
            Store::new(dir.join("store")),
        )
    };
    PluginManager::open(config).unwrap()
}

fn source(server: &Server, authority: &Authority) -> HttpsSource {
    HttpsSource::new(&server.url("/index.json"))
        .unwrap()
        .trusting(&[authority.der.as_ref()])
}

#[test]
fn a_fetch_and_a_download_request_their_urls_and_send_nothing_else() {
    let authority = Authority::new();
    let server = Server::start(&authority, &["127.0.0.1"]);
    let dir = tempfile::tempdir().unwrap();
    let payload = b"payload";
    let entry = entry_json("org.example.a", &server.url("/a.zip"), payload);
    let json = publish(&server, 3, &[entry]);
    server.serve(
        "/a.zip",
        Answer::ok(package(dir.path(), "org.example.a", payload)),
    );
    let source = source(&server, &authority);

    let (bytes, signature) = source.fetch().unwrap();
    assert_eq!(bytes, json.as_bytes());
    assert_eq!(signature, index_key().sign(json.as_bytes()));
    assert_eq!(
        server.take_heads(),
        [
            server.plain_get("/index.json"),
            server.plain_get("/index.json.minisig")
        ],
        "the cookie the index set is not sent back"
    );

    let mut manager = manager(dir.path());
    let index = manager.refresh_index(&source, SystemTime::now()).unwrap();
    assert_eq!((index.serial, index.signer.as_str()), (3, "Leafturn index"));
    let installed = manager.install_indexed("org.example.a", &source).unwrap();
    assert_eq!(installed, dir.path().join("plugins/org.example.a"));
    assert_eq!(
        server.take_heads(),
        [
            server.plain_get("/index.json"),
            server.plain_get("/index.json.minisig"),
            server.plain_get("/a.zip"),
        ]
    );
    let status = manager.status("org.example.a").unwrap();
    assert_eq!(
        status.activation,
        Activation::Disabled,
        "an install starts off"
    );
    assert_eq!(
        status.plugin.as_ref().unwrap().hash,
        PayloadHash::of(payload)
    );
}

#[test]
fn an_old_tampered_or_oversized_index_is_refused() {
    let authority = Authority::new();
    let server = Server::start(&authority, &["127.0.0.1"]);
    let dir = tempfile::tempdir().unwrap();
    let source = source(&server, &authority);
    let mut manager = manager(dir.path());
    publish(&server, 5, &[]);
    manager.refresh_index(&source, SystemTime::now()).unwrap();

    publish(&server, 4, &[]);
    assert_eq!(
        manager.refresh_index(&source, SystemTime::now()),
        Err(ManagerError::Index(IndexError::Rollback {
            serial: 4,
            last: 5
        }))
    );

    let json = publish(&server, 6, &[]);
    server.serve("/index.json", Answer::ok(json.replace("6", "60")));
    assert!(matches!(
        manager.refresh_index(&source, SystemTime::now()),
        Err(ManagerError::Index(IndexError::BadSignature(_)))
    ));

    let stranger = TestKey::new(22);
    server.serve("/index.json", Answer::ok(json.clone()));
    server.serve(
        "/index.json.minisig",
        Answer::ok(stranger.sign(json.as_bytes())),
    );
    assert_eq!(
        manager.refresh_index(&source, SystemTime::now()),
        Err(ManagerError::Index(IndexError::Untrusted))
    );

    server.serve("/index.json", Answer::ok(vec![b' '; MAX_INDEX_BYTES + 1]));
    let Err(ManagerError::Index(IndexError::Fetch(error))) =
        manager.refresh_index(&source, SystemTime::now())
    else {
        panic!("an oversized index was read");
    };
    assert!(error.starts_with(&server.url("/index.json")), "{error}");

    publish(&server, 7, &[]);
    server.serve("/index.json.minisig", Answer::ok(vec![0xff, 0xfe]));
    assert_eq!(
        source.fetch(),
        Err(format!(
            "{}: the signature is not UTF-8",
            server.url("/index.json.minisig")
        ))
    );
    server.serve("/index.json.minisig", Answer::ok(vec![b'a'; 4097]));
    assert!(source.fetch().is_err(), "an oversized signature is refused");
    server.answers.lock().unwrap().remove("/index.json");
    let error = source.fetch().unwrap_err();
    assert!(error.contains("404"), "{error}");
    assert_eq!(
        manager.index().unwrap().serial,
        5,
        "the accepted index stays"
    );
}

#[test]
fn a_download_that_differs_from_its_entry_is_never_installed() {
    let authority = Authority::new();
    let server = Server::start(&authority, &["127.0.0.1"]);
    let dir = tempfile::tempdir().unwrap();
    let source = source(&server, &authority);
    publish(
        &server,
        1,
        &[entry_json(
            "org.example.a",
            &server.url("/a.zip"),
            b"payload",
        )],
    );
    let mut manager = manager(dir.path());
    manager.refresh_index(&source, SystemTime::now()).unwrap();

    server.serve(
        "/a.zip",
        Answer::ok(package(dir.path(), "org.example.a", b"PAYLOAD")),
    );
    assert_eq!(
        manager.install_indexed("org.example.a", &source),
        Err(ManagerError::NotInIndex(
            "the download's payload SHA-256 differs from the index".into()
        ))
    );
    let limit = manager.index().unwrap().entries[0].package_limit();
    server.serve(
        "/a.zip",
        Answer::ok(vec![0; usize::try_from(limit).unwrap() + 1]),
    );
    assert!(matches!(
        manager.install_indexed("org.example.a", &source),
        Err(ManagerError::Download(error)) if error.contains("larger than request limit")
    ));
    let plain = Plain::start();
    server.serve("/a.zip", Answer::redirect(&plain.url("/a.zip")));
    assert!(matches!(
        manager.install_indexed("org.example.a", &source),
        Err(ManagerError::Download(error)) if error.contains("https only")
    ));
    assert!(!plain.connected(), "never to plain http");
    assert!(manager.status("org.example.a").is_none());
    let left: Vec<_> = std::fs::read_dir(dir.path().join("plugins"))
        .unwrap()
        .collect();
    assert!(left.is_empty(), "nothing is left behind");
}

#[test]
fn redirects_stay_on_https_and_are_bounded() {
    let authority = Authority::new();
    let server = Server::start(&authority, &["127.0.0.1"]);
    let mirror = Server::start(&authority, &["127.0.0.1"]);
    let source = source(&server, &authority);
    // To another server, as a mirror or a CDN would.
    server.serve("/index.json", Answer::redirect(&mirror.url("/i")));
    server.serve("/index.json.minisig", Answer::ok("sig"));
    mirror.serve("/i", Answer::ok("{}"));
    assert_eq!(source.fetch(), Ok((b"{}".to_vec(), "sig".into())));
    assert_eq!(server.take_heads()[0], server.plain_get("/index.json"));
    assert_eq!(mirror.take_heads(), [mirror.plain_get("/i")]);

    let plain = Plain::start();
    server.serve("/index.json", Answer::redirect(&plain.url("/i")));
    let error = source.fetch().unwrap_err();
    assert!(error.contains("https only"), "{error}");
    assert!(!plain.connected(), "never to plain http");
    assert_eq!(server.take_heads().len(), 1);

    server.serve("/index.json", Answer::redirect(&server.url("/index.json")));
    assert!(source.fetch().is_err(), "a loop ends");
    assert_eq!(
        server.take_heads().len(),
        usize::try_from(MAX_REDIRECTS).unwrap() + 1
    );
}

#[test]
fn a_server_must_prove_its_name_to_a_trusted_authority() {
    let authority = Authority::new();
    let server = Server::start(&authority, &["127.0.0.1"]);
    server.serve("/index.json", Answer::ok("{}"));
    // The system's roots do not include a test authority.
    let system = HttpsSource::new(&server.url("/index.json")).unwrap();
    assert!(system.fetch().is_err());
    let stranger = Authority::new();
    assert!(source(&server, &stranger).fetch().is_err());
    // A certificate for another name, from the trusted authority.
    let misnamed = Server::start(&authority, &["plugins.example.org"]);
    misnamed.serve("/index.json", Answer::ok("{}"));
    assert!(source(&misnamed, &authority).fetch().is_err());
    assert!(server.take_heads().is_empty(), "no request was sent");
    assert!(misnamed.take_heads().is_empty());
}

#[test]
fn a_download_takes_no_more_than_its_limit() {
    let authority = Authority::new();
    let server = Server::start(&authority, &["127.0.0.1"]);
    let dir = tempfile::tempdir().unwrap();
    let source = source(&server, &authority);
    publish(
        &server,
        1,
        &[entry_json(
            "org.example.a",
            &server.url("/a.zip"),
            b"payload",
        )],
    );
    let mut manager = manager(dir.path());
    let index = manager.refresh_index(&source, SystemTime::now()).unwrap();
    let entry = index.entries[0].clone();
    let limit = usize::try_from(entry.package_limit()).unwrap();
    server.serve("/a.zip", Answer::ok(vec![7; limit]));
    let mut out = Vec::new();
    source.download(&entry, &mut out).unwrap();
    assert_eq!(out.len(), limit, "a package of exactly its limit is read");
    server.serve("/a.zip", Answer::ok(vec![7; limit + 1]));
    let mut out = Vec::new();
    let error = source.download(&entry, &mut out).unwrap_err();
    assert!(error.starts_with(&server.url("/a.zip")), "{error}");
    assert!(error.contains("larger than request limit"), "{error}");
    let mut entry = entry;
    entry.url = "https://user:pass@127.0.0.1/a.zip".into();
    assert!(source.download(&entry, &mut Vec::new()).is_err());
}
