//! A profile's scripts folder and the reviews saved beside it (RFC 0009).
//!
//! The folder holds one `<stem>.luau` file per script. [`scan`] lists them
//! in name order and reads their text. It never waits on what a name leads
//! to: a pipe or a device named like a script is listed, not read.
//!
//! [`Store`] keeps the reviews a person recorded: for each stem, the SHA-256
//! of the text they approved and the grants they allowed. A record approves
//! nothing by itself. The host applies it only to the exact text it names
//! ([`crate::ScriptHost::approve_exact`]), so editing, copying or importing a
//! file never approves it.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::fmt::Write as _;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read as _, Write as _};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::metadata::script_event;
use crate::{Grant, MAX_SOURCE_BYTES};

/// Script files one scan reads, in name order. The rest are counted.
pub const MAX_SCRIPTS: usize = 256;
/// The largest review file a store reads.
pub const MAX_STORE_BYTES: usize = 1 << 20;

const EXTENSION: &str = ".luau";
const VERSION: u32 = 1;

/// The script files of one folder.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Scan {
    /// At most [`MAX_SCRIPTS`] files, in name order.
    pub files: Vec<Found>,
    /// Script files past the limit, which were not read.
    pub omitted: usize,
}

/// One file named like a script.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Found {
    /// The file name, with any bytes that are not UTF-8 replaced.
    pub name: String,
    /// The name without `.luau`: the script's stem, if it is one.
    pub stem: String,
    /// The file's text, or why it could not be read.
    pub text: Result<String, ScanError>,
}

/// Why a script file's text could not be read.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ScanError {
    /// The name cannot be a script's: stems are text.
    #[error("the file name is not UTF-8")]
    NameNotUtf8,
    /// A folder, pipe, device or socket.
    #[error("it is not a regular file")]
    NotAFile,
    /// Longer than any script the host compiles.
    #[error("the file has more than {MAX_SOURCE_BYTES} bytes")]
    TooLarge,
    /// The bytes are not UTF-8 text.
    #[error("the file is not UTF-8 text")]
    NotUtf8,
    /// The system refused to open or read it.
    #[error("{0}")]
    Io(String),
}

/// Lists the `.luau` files directly in `folder`, which need not exist.
/// Only that exact, lowercase extension names a script, so two spellings
/// of one stem cannot both claim it. A link is followed to the file it
/// names; anything but a regular file is listed with [`ScanError::NotAFile`].
///
/// # Errors
///
/// The folder exists but cannot be listed.
pub fn scan(folder: &Path) -> io::Result<Scan> {
    let entries = match fs::read_dir(folder) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Scan::default()),
        Err(error) => return Err(error),
    };
    let mut names: Vec<OsString> = Vec::new();
    for entry in entries {
        let name = entry?.file_name();
        let bytes = name.as_encoded_bytes();
        if bytes.len() > EXTENSION.len() && bytes.ends_with(EXTENSION.as_bytes()) {
            names.push(name);
        }
    }
    names.sort();
    let omitted = names.len().saturating_sub(MAX_SCRIPTS);
    names.truncate(MAX_SCRIPTS);
    let files = names
        .into_iter()
        .map(|name| {
            let display = name.to_string_lossy().into_owned();
            let stem = display[..display.len() - EXTENSION.len()].to_owned();
            let text = if name.to_str().is_some() {
                read_script(&folder.join(&name))
            } else {
                Err(ScanError::NameNotUtf8)
            };
            Found {
                name: display,
                stem,
                text,
            }
        })
        .collect();
    Ok(Scan { files, omitted })
}

fn read_script(path: &Path) -> Result<String, ScanError> {
    let io = |error: io::Error| ScanError::Io(error.to_string());
    let Some(file) = open_regular(path).map_err(io)? else {
        return Err(ScanError::NotAFile);
    };
    let bytes = read_capped(file, MAX_SOURCE_BYTES).map_err(io)?;
    if bytes.len() > MAX_SOURCE_BYTES {
        return Err(ScanError::TooLarge);
    }
    String::from_utf8(bytes).map_err(|_| ScanError::NotUtf8)
}

/// Opens `path` for reading if it is a regular file, checked on the open
/// file itself. Opening never blocks, so a pipe cannot hold the caller, and
/// a terminal it leads to never becomes the process's controlling one.
#[cfg(unix)]
fn open_regular(path: &Path) -> io::Result<Option<File>> {
    use std::os::unix::fs::OpenOptionsExt as _;

    let flags = rustix::fs::OFlags::NONBLOCK | rustix::fs::OFlags::NOCTTY;
    let flags = i32::try_from(flags.bits()).expect("open flags fit an int");
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(flags)
        .open(path)?;
    Ok(file.metadata()?.is_file().then_some(file))
}

/// Opens `path` for reading if it is a regular file.
#[cfg(not(unix))]
fn open_regular(path: &Path) -> io::Result<Option<File>> {
    if !fs::metadata(path)?.is_file() {
        return Ok(None);
    }
    let file = File::open(path)?;
    Ok(file.metadata()?.is_file().then_some(file))
}

/// Reads at most `limit + 1` bytes, so a longer file shows as too long.
fn read_capped(file: File, limit: usize) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    let cap = u64::try_from(limit).map_or(u64::MAX, |limit| limit.saturating_add(1));
    file.take(cap).read_to_end(&mut bytes)?;
    Ok(bytes)
}

/// The text a review shows for each line Luau reads. Lines end where the
/// Luau lexer ends a comment, at `\n`, `\r\n` or a bare `\r`, so a call
/// that runs never shares a line with a comment. Tabs are four spaces.
/// Control, bidirectional and invisible characters show as `<U+XXXX>`,
/// so the text cannot read differently from how it runs.
pub fn review_lines(source: &str) -> Vec<String> {
    crate::script::lines(source).map(visible).collect()
}

/// `text` as a review shows it: tabs as four spaces, and control,
/// bidirectional and invisible characters as `<U+XXXX>`. For one line, or
/// a name that should read as exactly what it is.
pub fn visible(text: &str) -> String {
    let mut shown = String::with_capacity(text.len());
    for ch in text.chars() {
        if ch == '\t' {
            shown.push_str("    ");
        } else if hidden(ch) {
            write!(shown, "<U+{:04X}>", u32::from(ch)).expect("writing to a string");
        } else {
            shown.push(ch);
        }
    }
    shown
}

/// Characters that draw nothing, reorder text or break lines in a renderer
/// though Luau reads them as part of the line.
const fn hidden(ch: char) -> bool {
    ch.is_control()
        || matches!(
            ch,
            '\u{00AD}'
                | '\u{034F}'
                | '\u{061C}'
                | '\u{115F}'
                | '\u{1160}'
                | '\u{17B4}'
                | '\u{17B5}'
                | '\u{180B}'..='\u{180F}'
                | '\u{200B}'..='\u{200F}'
                | '\u{2028}'..='\u{202E}'
                | '\u{2060}'..='\u{206F}'
                | '\u{3164}'
                | '\u{FE00}'..='\u{FE0F}'
                | '\u{FEFF}'
                | '\u{FFA0}'
                | '\u{FFF0}'..='\u{FFFB}'
                | '\u{E0000}'..='\u{E0FFF}'
        )
}

/// What a person approved for one script.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Review {
    /// The SHA-256 of the approved text.
    pub digest: [u8; 32],
    /// The grants allowed, among those the text declares.
    pub grants: BTreeSet<Grant>,
}

/// The saved reviews, by stem.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Reviews(BTreeMap<String, Review>);

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Wire<R> {
    version: u32,
    reviews: Vec<R>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    stem: String,
    sha256: String,
    grants: Vec<String>,
}

/// The one field every version of the file shares.
#[derive(Deserialize)]
struct Versioned {
    version: u32,
}

#[derive(Deserialize)]
struct Named {
    stem: String,
}

impl Reviews {
    /// The review saved for `stem`.
    pub fn get(&self, stem: &str) -> Option<&Review> {
        self.0.get(stem)
    }

    /// Saves `review` for `stem`, replacing any earlier one.
    pub fn insert(&mut self, stem: String, review: Review) {
        self.0.insert(stem, review);
    }

    /// Forgets the review for `stem`. Returns whether there was one.
    pub fn remove(&mut self, stem: &str) -> bool {
        self.0.remove(stem).is_some()
    }

    /// Keeps the reviews whose stem `keep` accepts.
    pub fn retain(&mut self, mut keep: impl FnMut(&str) -> bool) {
        self.0.retain(|stem, _| keep(stem));
    }

    /// The stems with a review, in order.
    pub fn stems(&self) -> impl Iterator<Item = &str> {
        self.0.keys().map(String::as_str)
    }

    /// Reads a review file. A stem with a malformed, unknown-grant or
    /// repeated record has no review, so nothing doubtful approves.
    ///
    /// # Errors
    ///
    /// The file is not version 1 of the format: it may be a newer
    /// Leafturn's, so it is left for that Leafturn or the person to fix
    /// rather than read as empty and overwritten.
    pub fn parse(bytes: &[u8]) -> Result<Self, ParseError> {
        let malformed = |error: serde_json::Error| ParseError::Malformed(error.to_string());
        // The version decides the form, so another version is named as such
        // even when its fields differ.
        let Versioned { version } = serde_json::from_slice(bytes).map_err(malformed)?;
        if version != VERSION {
            return Err(ParseError::Version(version));
        }
        let wire = serde_json::from_slice::<Wire<serde_json::Value>>(bytes).map_err(malformed)?;
        let mut reviews = BTreeMap::new();
        let mut doubtful = BTreeSet::new();
        for value in wire.reviews {
            let Ok(record) = serde_json::from_value::<Record>(value.clone()) else {
                if let Ok(Named { stem }) = serde_json::from_value(value) {
                    doubtful.insert(stem);
                }
                continue;
            };
            match record.review() {
                Some(review) if !reviews.contains_key(&record.stem) => {
                    reviews.insert(record.stem, review);
                }
                _ => {
                    doubtful.insert(record.stem);
                }
            }
        }
        reviews.retain(|stem, _| !doubtful.contains(stem));
        Ok(Self(reviews))
    }

    /// The review file's bytes, records in stem order.
    pub fn to_bytes(&self) -> Vec<u8> {
        let wire = Wire {
            version: VERSION,
            reviews: self
                .0
                .iter()
                .map(|(stem, review)| Record {
                    stem: stem.clone(),
                    sha256: sha256_hex(&review.digest),
                    grants: review
                        .grants
                        .iter()
                        .map(|grant| grant.name().to_owned())
                        .collect(),
                })
                .collect(),
        };
        let mut bytes = serde_json::to_vec_pretty(&wire).expect("reviews serialise");
        bytes.push(b'\n');
        bytes
    }
}

impl Record {
    /// The review this record makes, if every field is exact: a stem that
    /// names a script, 64 lowercase hex digits and distinct known grants.
    fn review(&self) -> Option<Review> {
        if script_event(&self.stem).is_err() || self.sha256.len() != 64 {
            return None;
        }
        let mut digest = [0; 32];
        for (byte, pair) in digest.iter_mut().zip(self.sha256.as_bytes().chunks(2)) {
            *byte = (lower_hex(pair[0])? << 4) | lower_hex(pair[1])?;
        }
        let mut grants = BTreeSet::new();
        for name in &self.grants {
            if !grants.insert(Grant::from_name(name)?) {
                return None;
            }
        }
        Some(Review { digest, grants })
    }
}

/// Why a review file cannot be read at all.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ParseError {
    /// Not a JSON object with exactly `version` and `reviews`.
    #[error("the review file is not in the expected form: {0}")]
    Malformed(String),
    /// Another version of the format.
    #[error("the review file is version {0}; this Leafturn reads version 1")]
    Version(u32),
}

/// The 64 lowercase hex digits a review file and the review page spell a
/// SHA-256 with.
pub fn sha256_hex(digest: &[u8; 32]) -> String {
    digest
        .iter()
        .fold(String::with_capacity(64), |mut hex, byte| {
            write!(hex, "{byte:02x}").expect("writing to a string");
            hex
        })
}

const fn lower_hex(digit: u8) -> Option<u8> {
    match digit {
        b'0'..=b'9' => Some(digit - b'0'),
        b'a'..=b'f' => Some(digit - b'a' + 10),
        _ => None,
    }
}

/// The review file of one profile. Each change rereads the file under a
/// lock and replaces it whole, so two processes on one profile apply their
/// edits in turn and neither undoes the other's.
#[derive(Clone, Debug)]
pub struct Store {
    path: PathBuf,
}

impl Store {
    /// The store kept at `path`, which need not exist yet.
    pub const fn new(path: PathBuf) -> Self {
        Self { path }
    }

    /// Where the reviews are kept.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The saved reviews. A missing file has none.
    ///
    /// # Errors
    ///
    /// The file cannot be read, is not a regular file, is larger than
    /// [`MAX_STORE_BYTES`] or does not parse ([`Reviews::parse`]).
    pub fn load(&self) -> io::Result<Reviews> {
        let file = match open_regular(&self.path) {
            Ok(Some(file)) => file,
            Ok(None) => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "the review file is not a regular file",
                ));
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Ok(Reviews::default());
            }
            Err(error) => return Err(error),
        };
        let bytes = read_capped(file, MAX_STORE_BYTES)?;
        if bytes.len() > MAX_STORE_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("the review file is larger than {MAX_STORE_BYTES} bytes"),
            ));
        }
        Reviews::parse(&bytes).map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
    }

    /// Applies `edit` to the reviews as they are on disk now and saves the
    /// result durably, replacing the file only once the new one is whole.
    /// Returns what was saved.
    ///
    /// # Errors
    ///
    /// The file cannot be locked, read, written or replaced, and the file on
    /// disk is then unchanged; or the folder could not be synced after the
    /// new file replaced the old one, which may then not survive a crash.
    pub fn update(&self, edit: impl FnOnce(&mut Reviews)) -> io::Result<Reviews> {
        let parent = self
            .path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let name = self
            .path
            .file_name()
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "no file name"))?;
        fs::create_dir_all(parent)?;
        let mut lock_name = name.to_owned();
        lock_name.push(".lock");
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(parent.join(lock_name))?;
        lock.lock()?;
        let mut reviews = self.load()?;
        edit(&mut reviews);
        let mut temp_name = OsString::from(".");
        temp_name.push(name);
        temp_name.push(format!(".{}.tmp", std::process::id()));
        let temp = parent.join(temp_name);
        let written =
            write_durably(&temp, &reviews.to_bytes()).and_then(|()| fs::rename(&temp, &self.path));
        if let Err(error) = written {
            let _ = fs::remove_file(&temp);
            return Err(error);
        }
        sync_folder(parent)?;
        Ok(reviews)
    }
}

fn write_durably(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut file = File::create(path)?;
    file.write_all(bytes)?;
    file.sync_all()
}

/// Makes the rename itself durable.
#[cfg(unix)]
fn sync_folder(folder: &Path) -> io::Result<()> {
    File::open(folder)?.sync_all()
}

/// Windows has no handle to sync a folder through; its rename is durable
/// once the file it moves is.
#[cfg(not(unix))]
#[allow(clippy::unnecessary_wraps)]
fn sync_folder(_: &Path) -> io::Result<()> {
    Ok(())
}
