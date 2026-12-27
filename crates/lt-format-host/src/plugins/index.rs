//! The plugin index (PLAN §6.7): an optional catalog of installable plugins
//! as minisign-signed JSON.
//!
//! The index is fetched only when the user asks or on an interval the user
//! opted into, from a source that sends nothing about the user. Its
//! signature is checked offline against the bundled index keys before a
//! byte of it is parsed. Its serial may never go backwards, nor fall below
//! the floor the release was cut with, so an old signed index cannot be
//! replayed, even to a profile that never fetched one. An entry pins the
//! payload's hash and grant; a staged download is installed only when it
//! matches.

use std::io::Write;
use std::path::PathBuf;
use std::time::{Duration, SystemTime};

use lt_format_api::{API_VERSION, ApiVersion};
use serde::Deserialize;

use super::PayloadHash;
use super::capability::{Grant, parse_request};
use super::discovery::{
    Discovered, MAX_LICENSE_BYTES, MAX_MANIFEST_BYTES, MAX_PAYLOAD_BYTES, MAX_SIGNATURE_BYTES,
    read_optional,
};
use super::manifest::{PluginKind, parse_api, text, valid_id, valid_version};
use super::trust::{TrustStore, Verdict};

/// The index schema this host reads.
pub const INDEX_SCHEMA: u32 = 1;
/// The largest index read.
pub const MAX_INDEX_BYTES: usize = 4 << 20;
/// The largest serial: JSON numbers stay exact up to 2^53 - 1.
pub(crate) const MAX_SERIAL: u64 = (1 << 53) - 1;
const MAX_URL: usize = 2048;
const MAX_INTERVAL_DAYS: u32 = 90;
/// What a package download may hold beyond its payload: the other package
/// files at their caps, and room for the archive's own headers.
pub(crate) const PACKAGE_OVERHEAD: u64 =
    MAX_MANIFEST_BYTES + MAX_LICENSE_BYTES + MAX_SIGNATURE_BYTES + (64 << 10);

/// When the index is fetched. Leafturn never fetches it unless the user asks
/// or opted into an interval.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FetchPolicy {
    /// Only when the user asks.
    #[default]
    Manual,
    /// When the user asks, and once the last fetch is this many days old.
    Interval {
        /// Days between fetches, 1 to 90.
        days: u32,
    },
}

impl FetchPolicy {
    /// An interval policy, if `days` is within 1 to 90.
    #[must_use]
    pub fn interval(days: u32) -> Option<Self> {
        (1..=MAX_INTERVAL_DAYS)
            .contains(&days)
            .then_some(Self::Interval { days })
    }

    /// Whether an unattended fetch is due at `now`.
    #[must_use]
    pub fn due(self, last_fetch: Option<SystemTime>, now: SystemTime) -> bool {
        let Self::Interval { days } = self else {
            return false;
        };
        let interval = Duration::from_secs(u64::from(days) * 86_400);
        last_fetch.is_none_or(|last| {
            now.duration_since(last)
                .is_ok_and(|elapsed| elapsed >= interval)
        })
    }
}

/// One installable plugin the index lists.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IndexEntry {
    /// Provider ID.
    pub id: String,
    /// Display name.
    pub name: String,
    /// The version offered.
    pub version: String,
    /// How it executes.
    pub kind: PluginKind,
    /// The `lt:format` version it was built against.
    pub api: ApiVersion,
    /// One line about it.
    pub summary: String,
    /// Its SPDX license expression.
    pub license: String,
    /// Where it comes from, shown as text.
    pub homepage: Option<String>,
    /// Where the plugin package downloads from; always `https`.
    pub url: String,
    /// The payload's SHA-256.
    pub sha256: PayloadHash,
    /// The payload's size in bytes.
    pub size: u64,
    /// What its manifest requests.
    pub grant: Grant,
}

impl IndexEntry {
    /// Whether this host can load it.
    #[must_use]
    pub fn loads_here(&self) -> bool {
        self.api.loads_on(API_VERSION)
    }

    /// The most bytes a download of this entry's package may take: the
    /// payload, with room for compression that does not shrink it, the
    /// other package files at their caps and 64 KiB of archive headers.
    #[must_use]
    pub const fn package_limit(&self) -> u64 {
        self.size + self.size / 1024 + PACKAGE_OVERHEAD
    }

    /// Checks a staged download against the entry: same provider, version,
    /// kind, API and payload, requesting exactly what the entry lists.
    ///
    /// # Errors
    ///
    /// What differs.
    pub fn matches(&self, staged: &Discovered) -> Result<(), String> {
        let manifest = &staged.manifest;
        let checks = [
            (manifest.id == self.id, "provider ID"),
            (manifest.version == self.version, "version"),
            (manifest.kind == self.kind, "kind"),
            (manifest.api == self.api, "API version"),
            (staged.hash == self.sha256, "payload SHA-256"),
            (staged.payload_bytes == self.size, "payload size"),
            (manifest.requested == self.grant, "requested grant"),
        ];
        match checks.iter().find(|(same, _)| !same) {
            Some((_, what)) => Err(format!("the download's {what} differs from the index")),
            None => Ok(()),
        }
    }
}

/// A verified index.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Index {
    /// The index's serial; it only grows.
    pub serial: u64,
    /// The name of the trusted key that signed it.
    pub signer: String,
    /// Its entries, in index order.
    pub entries: Vec<IndexEntry>,
}

impl Index {
    /// The entry for `id`.
    #[must_use]
    pub fn entry(&self, id: &str) -> Option<&IndexEntry> {
        self.entries.iter().find(|entry| entry.id == id)
    }
}

/// Why an index was refused.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum IndexError {
    /// The source could not be read.
    #[error("the index could not be fetched: {0}")]
    Fetch(String),
    /// Larger than [`MAX_INDEX_BYTES`].
    #[error("the index is larger than {MAX_INDEX_BYTES} bytes")]
    TooLarge,
    /// No trusted key signed it.
    #[error("the index is not signed by a trusted key")]
    Untrusted,
    /// The signature does not hold.
    #[error("the index signature does not verify: {0}")]
    BadSignature(String),
    /// Not the index's JSON.
    #[error("the index is not valid: {0}")]
    Syntax(String),
    /// A schema this host does not read.
    #[error("index schema {0} is not supported; this host reads schema {INDEX_SCHEMA}")]
    Schema(u32),
    /// A serial beyond what JSON keeps exact.
    #[error("index serial {0} is too large")]
    Serial(u64),
    /// Older than an index already accepted.
    #[error("index serial {serial} is older than the accepted serial {last}")]
    Rollback {
        /// This index's serial.
        serial: u64,
        /// The newest serial accepted.
        last: u64,
    },
    /// Older than the newest index published when this release was cut.
    #[error(
        "index serial {serial} is older than serial {minimum}, the oldest this release \
         accepts; the source may be replaying an old index"
    )]
    Stale {
        /// This index's serial.
        serial: u64,
        /// The highest floor among the bundled index keys.
        minimum: u64,
    },
    /// An entry breaks the rules.
    #[error("index entry {id}: {problem}")]
    Entry {
        /// The entry's ID as written.
        id: String,
        /// What is wrong.
        problem: String,
    },
    /// Two entries for one provider.
    #[error("index lists {0} twice")]
    Duplicate(String),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawIndex {
    schema: u32,
    serial: u64,
    plugins: Vec<RawEntry>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
struct RawEntry {
    id: String,
    name: String,
    version: String,
    kind: PluginKind,
    api: String,
    summary: String,
    license: String,
    homepage: Option<String>,
    url: String,
    sha256: String,
    size: u64,
    media: Vec<String>,
    #[serde(default)]
    capabilities: Vec<String>,
    memory_mib: Option<u32>,
}

impl RawEntry {
    fn check(self) -> Result<IndexEntry, IndexError> {
        let problem = |problem: String| IndexError::Entry {
            id: self.id.clone(),
            problem,
        };
        if !valid_id(&self.id) {
            return Err(problem("not a reverse-DNS provider ID".into()));
        }
        if !valid_version(&self.version) {
            return Err(problem(format!(
                "`{}` is not a version label",
                self.version
            )));
        }
        let api =
            parse_api(&self.api).ok_or_else(|| problem("api must be `major.minor`".into()))?;
        if !plain_https_url(&self.url) {
            return Err(problem(
                "url must be an https URL with a host and no user name, password or fragment"
                    .into(),
            ));
        }
        let sha256 = PayloadHash::parse(&self.sha256)
            .ok_or_else(|| problem("sha256 must be 64 hexadecimal digits".into()))?;
        if self.size > MAX_PAYLOAD_BYTES {
            return Err(problem(format!("size is above {MAX_PAYLOAD_BYTES} bytes")));
        }
        let grant = parse_request(self.kind, &self.media, &self.capabilities, self.memory_mib)
            .map_err(|error| problem(error.to_string()))?;
        let field = |name, value: &str, max| {
            text(name, value, max).map_err(|error| problem(error.to_string()))
        };
        Ok(IndexEntry {
            name: field("name", &self.name, 64)?,
            summary: field("summary", &self.summary, 256)?,
            license: field("license", &self.license, 128)?,
            homepage: self
                .homepage
                .as_deref()
                .map(|homepage| field("homepage", homepage, 256))
                .transpose()?,
            id: self.id.clone(),
            version: self.version.clone(),
            kind: self.kind,
            api,
            url: self.url.clone(),
            sha256,
            size: self.size,
            grant,
        })
    }
}

/// Whether `url` is an `https` URL a fetch can request as it stands: it
/// names a host, and carries no user name or password, which would be sent
/// as a header, and no fragment.
#[must_use]
pub fn plain_https_url(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("https://") else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    url.len() <= MAX_URL
        && !authority.is_empty()
        && !authority.contains('@')
        && !url.contains('#')
        && !url.chars().any(|c| c.is_whitespace() || c.is_control())
}

/// Verifies and reads an index: the signature first, by one of the index
/// keys in `trust`, then the JSON, then that its serial is no older than
/// `last_serial` or the highest floor among those keys.
///
/// # Errors
///
/// The [`IndexError`] for the first check that fails.
pub fn verify_index(
    bytes: &[u8],
    signature: &str,
    trust: &TrustStore,
    last_serial: Option<u64>,
) -> Result<Index, IndexError> {
    if bytes.len() > MAX_INDEX_BYTES {
        return Err(IndexError::TooLarge);
    }
    let signer = match trust.verify(bytes, signature) {
        Verdict::Trusted { name, encoded, .. } if is_index_key(trust, &encoded) => name,
        Verdict::Trusted { .. } | Verdict::UnknownKey => return Err(IndexError::Untrusted),
        Verdict::Invalid(reason) => return Err(IndexError::BadSignature(reason)),
    };
    let raw: RawIndex =
        serde_json::from_slice(bytes).map_err(|error| IndexError::Syntax(error.to_string()))?;
    if raw.schema != INDEX_SCHEMA {
        return Err(IndexError::Schema(raw.schema));
    }
    if raw.serial > MAX_SERIAL {
        return Err(IndexError::Serial(raw.serial));
    }
    let minimum = trust
        .index_floor()
        .expect("an index key signed, so the store has a floor");
    match last_serial {
        Some(last) if last >= minimum && raw.serial < last => {
            return Err(IndexError::Rollback {
                serial: raw.serial,
                last,
            });
        }
        _ if raw.serial < minimum => {
            return Err(IndexError::Stale {
                serial: raw.serial,
                minimum,
            });
        }
        _ => {}
    }
    let mut entries: Vec<IndexEntry> = Vec::with_capacity(raw.plugins.len());
    for entry in raw.plugins {
        let entry = entry.check()?;
        if entries.iter().any(|known| known.id == entry.id) {
            return Err(IndexError::Duplicate(entry.id));
        }
        entries.push(entry);
    }
    Ok(Index {
        serial: raw.serial,
        signer,
        entries,
    })
}

/// Whether the trusted key `encoded` was bundled to sign the index.
fn is_index_key(trust: &TrustStore, encoded: &str) -> bool {
    trust
        .keys()
        .iter()
        .any(|key| key.encoded == encoded && key.index_floor().is_some())
}

/// Where the index comes from. A source sends no identifier, cookie or
/// usage data; it fetches the index and its signature and nothing else.
pub trait IndexSource {
    /// The index's bytes and its minisign signature.
    ///
    /// # Errors
    ///
    /// Why they could not be fetched.
    fn fetch(&self) -> Result<(Vec<u8>, String), String>;
}

/// Where plugin packages come from. A source requests the entry's `url` and
/// sends nothing else.
pub trait PackageSource {
    /// Writes the package `entry` lists into `out`. A source should stop
    /// past [`IndexEntry::package_limit`]; the plugin manager refuses more
    /// whatever the source does.
    ///
    /// # Errors
    ///
    /// Why it could not be downloaded.
    fn download(&self, entry: &IndexEntry, out: &mut dyn Write) -> Result<(), String>;
}

/// An index already on disk, such as one the user downloaded: verified
/// exactly as a fetched one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileSource {
    /// The index JSON.
    pub index: PathBuf,
    /// Its `.minisig`.
    pub signature: PathBuf,
}

impl IndexSource for FileSource {
    fn fetch(&self) -> Result<(Vec<u8>, String), String> {
        // A regular file only, and never more than the limit: no FIFO, device
        // or oversized download is read into memory.
        let read = |path: &PathBuf, limit: u64| {
            let name = path.display().to_string();
            read_optional(path, &name, limit)
                .map_err(|error| error.to_string())?
                .ok_or_else(|| format!("{name} is missing"))
        };
        let index = read(&self.index, MAX_INDEX_BYTES as u64)?;
        let signature = read(&self.signature, MAX_SIGNATURE_BYTES)?;
        let signature = String::from_utf8(signature)
            .map_err(|_| format!("{} is not UTF-8", self.signature.display()))?;
        Ok((index, signature))
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use lt_format_api::MediaClass;

    use super::*;
    use crate::plugins::discovery::{RootKind, inspect, tests::wasm_plugin};
    use crate::plugins::testing::TestKey;
    pub(crate) use crate::plugins::testing::index_json;
    use crate::plugins::trust::KeyOrigin;

    pub(crate) fn entry_json(id: &str, sha256: PayloadHash) -> String {
        format!(
            r#"{{"id": "{id}", "name": "Test plugin", "version": "1.2.0", "kind": "wasm",
                "api": "1.0", "summary": "Reads test files.", "license": "MIT",
                "url": "https://plugins.example.org/{id}.zip", "sha256": "{sha256}",
                "size": 7, "media": ["still"]}}"#
        )
    }

    fn trusted(key: &TestKey) -> TrustStore {
        let mut trust = TrustStore::default();
        trust.add_index_key("Index", &key.public(), 0).unwrap();
        trust
    }

    #[test]
    fn a_first_fetch_refuses_an_index_older_than_the_release_floor() {
        let key = TestKey::new(7);
        let mut trust = TrustStore::default();
        trust.add_index_key("Index", &key.public(), 5).unwrap();
        let check = |serial, last| {
            let json = index_json(serial, &[]);
            verify_index(json.as_bytes(), &key.sign(json.as_bytes()), &trust, last)
                .map(|index| index.serial)
        };
        let stale = |serial| Err(IndexError::Stale { serial, minimum: 5 });
        assert_eq!(check(4, None), stale(4), "a first fetch");
        assert_eq!(check(5, None), Ok(5));
        assert_eq!(
            check(4, Some(3)),
            stale(4),
            "a profile an older release fetched with"
        );
        assert_eq!(check(5, Some(3)), Ok(5));
        assert_eq!(
            check(6, Some(7)),
            Err(IndexError::Rollback { serial: 6, last: 7 }),
            "the accepted serial binds once past the floor"
        );
        assert_eq!(check(7, Some(7)), Ok(7));
        assert_eq!(
            stale(4).unwrap_err().to_string(),
            "index serial 4 is older than serial 5, the oldest this release accepts; \
             the source may be replaying an old index"
        );
    }

    #[test]
    fn the_highest_floor_holds_whichever_index_key_signed() {
        let (old, new) = (TestKey::new(7), TestKey::new(8));
        let mut trust = TrustStore::default();
        trust.add_index_key("Retiring", &old.public(), 2).unwrap();
        trust.add_index_key("Current", &new.public(), 9).unwrap();
        let json = index_json(5, &[]);
        assert_eq!(
            verify_index(json.as_bytes(), &old.sign(json.as_bytes()), &trust, None),
            Err(IndexError::Stale {
                serial: 5,
                minimum: 9
            })
        );
        let json = index_json(9, &[]);
        let index =
            verify_index(json.as_bytes(), &old.sign(json.as_bytes()), &trust, None).unwrap();
        assert_eq!((index.serial, index.signer.as_str()), (9, "Retiring"));
    }

    #[test]
    fn only_a_bundled_index_key_signs_the_index() {
        let (index_key, plugin_key, pinned) = (TestKey::new(7), TestKey::new(8), TestKey::new(9));
        let mut trust = TrustStore::default();
        let json = index_json(1, &[]);
        let bytes = json.as_bytes();
        trust
            .add("Plugins", &plugin_key.public(), KeyOrigin::Bundled)
            .unwrap();
        trust
            .add("Publisher", &pinned.public(), KeyOrigin::Pinned)
            .unwrap();
        for key in [&plugin_key, &pinned, &index_key] {
            assert_eq!(
                verify_index(bytes, &key.sign(bytes), &trust, None),
                Err(IndexError::Untrusted)
            );
        }
        trust
            .add_index_key("Index", &index_key.public(), 0)
            .unwrap();
        assert_eq!(
            verify_index(bytes, &index_key.sign(bytes), &trust, None).map(|index| index.signer),
            Ok("Index".into())
        );
        for key in [&plugin_key, &pinned] {
            assert_eq!(
                verify_index(bytes, &key.sign(bytes), &trust, None),
                Err(IndexError::Untrusted),
                "a key that signs plugins does not sign the index"
            );
        }
    }

    #[test]
    fn a_signed_index_reads_and_its_entries_are_checked() {
        let key = TestKey::new(7);
        let hash = PayloadHash::of(b"payload");
        let json = index_json(3, &[entry_json("org.example.a", hash)]);
        let index = verify_index(
            json.as_bytes(),
            &key.sign(json.as_bytes()),
            &trusted(&key),
            Some(3),
        )
        .unwrap();
        assert_eq!(index.serial, 3);
        assert_eq!(index.signer, "Index");
        let entry = index.entry("org.example.a").unwrap();
        assert_eq!(entry.name, "Test plugin");
        assert_eq!(entry.sha256, hash);
        assert_eq!(entry.grant, Grant::new([MediaClass::Still], [], 256));
        assert_eq!(entry.homepage, None);
        assert!(entry.loads_here());
        assert!(index.entry("org.example.b").is_none());
    }

    #[test]
    fn signature_checks_come_before_parsing() {
        let (key, stranger) = (TestKey::new(7), TestKey::new(8));
        let json = index_json(1, &[]);
        let bytes = json.as_bytes();
        let trust = trusted(&key);
        assert_eq!(
            verify_index(bytes, &stranger.sign(bytes), &trust, None),
            Err(IndexError::Untrusted)
        );
        assert!(matches!(
            verify_index(b"{\"schema\": 1}", &key.sign(bytes), &trust, None),
            Err(IndexError::BadSignature(_))
        ));
        let long = "a".repeat(usize::try_from(MAX_SIGNATURE_BYTES).unwrap() + 1);
        assert_eq!(
            verify_index(bytes, &long, &trust, None),
            Err(IndexError::BadSignature(
                "the signature is larger than 4096 bytes".into()
            ))
        );
        let huge = vec![b' '; MAX_INDEX_BYTES + 1];
        assert_eq!(
            verify_index(&huge, &key.sign(&huge), &trust, None),
            Err(IndexError::TooLarge)
        );
        assert!(matches!(
            verify_index(b"not json", &key.sign(b"not json"), &trust, None),
            Err(IndexError::Syntax(_))
        ));
    }

    #[test]
    fn old_and_malformed_indexes_are_refused() {
        let key = TestKey::new(7);
        let trust = trusted(&key);
        let check = |json: &str, last| {
            verify_index(json.as_bytes(), &key.sign(json.as_bytes()), &trust, last)
        };
        assert_eq!(
            check(&index_json(4, &[]), Some(5)),
            Err(IndexError::Rollback { serial: 4, last: 5 })
        );
        assert_eq!(
            check(r#"{"schema": 2, "serial": 1, "plugins": []}"#, None),
            Err(IndexError::Schema(2))
        );
        assert_eq!(
            check(&index_json(1 << 53, &[]), None),
            Err(IndexError::Serial(1 << 53))
        );
        let hash = PayloadHash::of(b"x");
        let entry = entry_json("org.example.a", hash);
        assert_eq!(
            check(&index_json(1, &[entry.clone(), entry.clone()]), None),
            Err(IndexError::Duplicate("org.example.a".into()))
        );
        let cases = [
            (
                entry.replace("org.example.a\", \"name", "Bad\", \"name"),
                "not a reverse-DNS provider ID",
            ),
            (
                entry.replace("\"1.2.0\"", "\"1 2\""),
                "is not a version label",
            ),
            (
                entry.replace("\"api\": \"1.0\"", "\"api\": \"one\""),
                "api must be",
            ),
            (
                entry.replace("https://plugins", "http://plugins"),
                "url must be an https URL",
            ),
            (
                entry.replace("https://plugins", "https://user:secret@plugins"),
                "no user name, password",
            ),
            (entry.replace(".zip\"", ".zip#part\""), "or fragment"),
            (
                entry.replace("https://plugins.example.org", "https://"),
                "with a host",
            ),
            (
                entry.replace("https://plugins.example.org", "https://?q"),
                "with a host",
            ),
            (entry.replace(&hash.to_string(), "abc"), "sha256 must be 64"),
            (
                entry.replace("\"size\": 7", "\"size\": 99999999999"),
                "size is above",
            ),
            (
                entry.replace("[\"still\"]", "[\"still\"], \"capabilities\": [\"net\"]"),
                "`net` is reserved",
            ),
            (
                entry.replace("\"Test plugin\"", "\"\""),
                "name: must be 1-64",
            ),
            (
                entry.replace("\"MIT\"", "\"MIT\", \"homepage\": \"\""),
                "homepage: must be",
            ),
        ];
        for (entry, expected) in cases {
            let error = check(&index_json(1, &[entry]), None)
                .unwrap_err()
                .to_string();
            assert!(error.starts_with("index entry "), "{error}");
            assert!(error.contains(expected), "{expected:?} not in {error:?}");
        }
        let query = entry.replace(".zip\"", ".zip?mirror=2\"");
        let index = check(&index_json(1, &[query]), None).unwrap();
        assert!(
            index.entries[0].url.ends_with("?mirror=2"),
            "a query is kept"
        );
        let newer = entry.replace("\"api\": \"1.0\"", "\"api\": \"2.0\"");
        let index = check(&index_json(1, &[newer]), None).unwrap();
        assert!(
            !index.entries[0].loads_here(),
            "listed, but not for this host"
        );
    }

    #[test]
    fn a_staged_download_must_match_its_entry() {
        let key = TestKey::new(7);
        let dir = tempfile::tempdir().unwrap();
        wasm_plugin(dir.path(), "org.example.a", b"payload");
        let staged = inspect(dir.path(), RootKind::User).unwrap();
        let json = index_json(
            1,
            &[entry_json("org.example.a", PayloadHash::of(b"payload"))],
        );
        let index = verify_index(
            json.as_bytes(),
            &key.sign(json.as_bytes()),
            &trusted(&key),
            None,
        )
        .unwrap();
        let entry = &index.entries[0];
        assert_eq!(entry.matches(&staged), Ok(()));
        let mut other = staged.clone();
        other.hash = PayloadHash::of(b"other");
        assert_eq!(
            entry.matches(&other),
            Err("the download's payload SHA-256 differs from the index".into())
        );
        let mut resized = staged.clone();
        resized.payload_bytes = 8;
        assert_eq!(
            entry.matches(&resized),
            Err("the download's payload size differs from the index".into())
        );
        let mut later = staged.clone();
        later.manifest.api = ApiVersion { major: 2, minor: 0 };
        assert_eq!(
            entry.matches(&later),
            Err("the download's API version differs from the index".into())
        );
        let mut wider = staged;
        wider.manifest.requested = Grant::new([MediaClass::Still], [], 512);
        assert_eq!(
            entry.matches(&wider),
            Err("the download's requested grant differs from the index".into())
        );
    }

    #[test]
    fn a_package_may_exceed_its_payload_only_by_the_other_files_and_headers() {
        let key = TestKey::new(7);
        let json = index_json(1, &[entry_json("org.example.a", PayloadHash::of(b"x"))]);
        let index = verify_index(
            json.as_bytes(),
            &key.sign(json.as_bytes()),
            &trusted(&key),
            None,
        )
        .unwrap();
        let mut entry = index.entries[0].clone();
        assert_eq!(entry.package_limit(), 7 + PACKAGE_OVERHEAD);
        entry.size = MAX_PAYLOAD_BYTES;
        assert_eq!(
            entry.package_limit(),
            MAX_PAYLOAD_BYTES + (512 << 10) + PACKAGE_OVERHEAD
        );
    }

    #[test]
    fn fetches_are_manual_unless_an_interval_is_opted_into() {
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(100 * 86_400);
        let day = Duration::from_secs(86_400);
        assert!(!FetchPolicy::Manual.due(None, now));
        let weekly = FetchPolicy::interval(7).unwrap();
        assert!(weekly.due(None, now));
        assert!(!weekly.due(Some(now - day * 6), now));
        assert!(weekly.due(Some(now - day * 7), now));
        assert!(!weekly.due(Some(now + day), now), "a clock set back waits");
        assert_eq!(FetchPolicy::interval(0), None);
        assert_eq!(FetchPolicy::interval(91), None);
        assert_eq!(FetchPolicy::default(), FetchPolicy::Manual);
    }

    #[test]
    fn a_file_source_reads_an_index_and_its_signature() {
        let dir = tempfile::tempdir().unwrap();
        let source = FileSource {
            index: dir.path().join("index.json"),
            signature: dir.path().join("index.json.minisig"),
        };
        assert!(source.fetch().unwrap_err().contains("index.json"));
        std::fs::write(&source.index, "{}").unwrap();
        std::fs::write(&source.signature, b"\xff").unwrap();
        assert!(source.fetch().unwrap_err().ends_with("is not UTF-8"));
        std::fs::write(&source.signature, "sig").unwrap();
        assert_eq!(source.fetch(), Ok((b"{}".to_vec(), "sig".into())));
        std::fs::write(
            &source.signature,
            vec![b'a'; usize::try_from(MAX_SIGNATURE_BYTES).unwrap() + 1],
        )
        .unwrap();
        assert!(source.fetch().unwrap_err().contains("is larger than"));
    }

    #[cfg(unix)]
    #[test]
    fn a_file_source_reads_no_device_or_fifo() {
        let source = FileSource {
            index: "/dev/zero".into(),
            signature: "/dev/null".into(),
        };
        assert_eq!(
            source.fetch(),
            Err("/dev/zero is not a regular file".into())
        );
    }
}
