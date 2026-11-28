//! Shell activations: files a file manager, `Open With` or a second launch
//! hands to the running program.
//!
//! Every source delivers strings: a command line carries paths, a Linux
//! `%U` desktop entry and a macOS open event carry `file://` URIs. All of them
//! become one [`ActivationQueue`] with a stable order and no duplicates, and
//! anything unusable is reported next to its source text instead of dropped.
//! A string is data, never an option: a file called `-x.cbz` is a file.

use std::collections::HashSet;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use url::Url;

/// Why one activation string is not a usable path.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ActivationError {
    /// The string is empty.
    #[error("empty path")]
    Empty,
    /// The string contains a NUL byte, directly or as `%00`.
    #[error("path contains a NUL byte")]
    Nul,
    /// A URI with a scheme other than `file`.
    #[error("unsupported scheme {0:?}; only file: URIs can be opened")]
    UnsupportedScheme(String),
    /// A `file:` URI that does not name a local path.
    #[error("not a local file URI")]
    NotLocal,
    /// The URI itself is malformed.
    #[error("malformed URI: {0}")]
    Malformed(String),
}

/// Turn one activation string into a path.
///
/// `file://` URIs are decoded (percent-escapes, `localhost`); a string with
/// another URI scheme is refused; anything else is taken as a path verbatim.
/// A relative path is returned as given; the queue resolves it.
pub fn parse_activation(text: &str) -> Result<PathBuf, ActivationError> {
    if text.is_empty() {
        return Err(ActivationError::Empty);
    }
    let path = match uri_scheme(text) {
        None => PathBuf::from(text),
        Some(scheme) if scheme.eq_ignore_ascii_case("file") => {
            // The URL parser silently drops tabs and newlines; refuse them.
            if text.chars().any(char::is_control) {
                return Err(ActivationError::Malformed(
                    "control character in URI".to_owned(),
                ));
            }
            let url =
                Url::parse(text).map_err(|error| ActivationError::Malformed(error.to_string()))?;
            url.to_file_path().map_err(|()| ActivationError::NotLocal)?
        }
        Some(scheme) => return Err(ActivationError::UnsupportedScheme(scheme.to_owned())),
    };
    if path.to_string_lossy().contains('\0') {
        return Err(ActivationError::Nul);
    }
    Ok(path)
}

/// The scheme of `text` when it is written as a URI: `name://…`, or `file:`
/// followed by a slash (`file:/tmp/a`). `file:notes.cbz` has no slash, so it
/// stays a literal relative file name.
///
/// A Windows drive path such as `C:\a` has a single-letter prefix and no
/// slashes after the colon, so it is not mistaken for a scheme.
fn uri_scheme(text: &str) -> Option<&str> {
    let (scheme, rest) = scheme_prefix(text)?;
    (rest.starts_with("//") || (rest.starts_with('/') && scheme.eq_ignore_ascii_case("file")))
        .then_some(scheme)
}

fn scheme_prefix(text: &str) -> Option<(&str, &str)> {
    let (scheme, rest) = text.split_once(':')?;
    let valid = scheme.len() > 1
        && scheme.starts_with(|c: char| c.is_ascii_alphabetic())
        && scheme
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'));
    valid.then_some((scheme, rest))
}

/// An ordered, duplicate-free batch of activated paths.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct ActivationQueue {
    paths: Vec<PathBuf>,
    /// The members of `paths`, so a long batch is checked for repeats in
    /// constant time per path.
    seen: HashSet<PathBuf>,
    rejected: Vec<(String, ActivationError)>,
}

impl ActivationQueue {
    /// Build a queue from activation strings, resolving relative paths
    /// against `base` (the sender's working directory).
    pub fn from_strings<I, S>(strings: I, base: &Path) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let mut queue = Self::default();
        for text in strings {
            queue.push(text.as_ref(), base);
        }
        queue
    }

    /// Build a queue from the operating system's own strings, which keep the
    /// bytes a command line carried even when they are not Unicode.
    pub fn from_os_strings<I, S>(strings: I, base: &Path) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        let mut queue = Self::default();
        for text in strings {
            queue.push_os(text.as_ref(), base);
        }
        queue
    }

    /// Build a queue from paths a dialog or a drop chose. They are paths, not
    /// activation strings, so a file called `file:notes.cbz` stays a file.
    pub fn from_paths<I, P>(paths: I, base: &Path) -> Self
    where
        I: IntoIterator<Item = P>,
        P: Into<PathBuf>,
    {
        let mut queue = Self::default();
        for path in paths {
            queue.push_path(path.into(), base);
        }
        queue
    }

    /// Add one activation string, keeping the first of any duplicate.
    pub fn push(&mut self, text: &str, base: &Path) {
        match parse_activation(text) {
            Ok(path) => self.insert(base.join(path)),
            Err(error) => self.rejected.push((text.to_owned(), error)),
        }
    }

    /// Add one string from the operating system. A string that is not Unicode
    /// cannot be a URI, so it is a path as it stands.
    pub fn push_os(&mut self, text: &OsStr, base: &Path) {
        match text.to_str() {
            Some(text) => self.push(text, base),
            None => self.push_path(PathBuf::from(text), base),
        }
    }

    /// Add a path as it stands, keeping the first of any duplicate. An empty
    /// path, or one with a NUL byte, is refused like the same activation string.
    pub fn push_path(&mut self, path: PathBuf, base: &Path) {
        let text = path.to_string_lossy();
        if text.is_empty() {
            self.rejected.push((String::new(), ActivationError::Empty));
        } else if text.contains('\0') {
            self.rejected
                .push((text.into_owned(), ActivationError::Nul));
        } else {
            self.insert(base.join(path));
        }
    }

    fn insert(&mut self, path: PathBuf) {
        if self.seen.insert(path.clone()) {
            self.paths.push(path);
        }
    }

    /// The accepted paths, in the order they first arrived.
    pub fn paths(&self) -> &[PathBuf] {
        &self.paths
    }

    /// The strings that were refused, with the reason, in arrival order.
    pub fn rejected(&self) -> &[(String, ActivationError)] {
        &self.rejected
    }
}

/// Where an open request came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OpenSource {
    /// Arguments of a launch, cold or handed to the running program.
    CommandLine,
    /// A file manager's `Open With` or a platform open event.
    Shell,
    /// The file or folder dialog.
    Picker,
    /// Files dropped on a reader window.
    Drop,
}

/// What to open, from where, and in which window.
///
/// Every source builds one of these, so the program decides a window and
/// reports a bad string in one place.
#[derive(Debug, PartialEq, Eq)]
pub struct OpenRequest {
    source: OpenSource,
    queue: ActivationQueue,
    new_window: bool,
}

impl OpenRequest {
    /// A request for the paths in `queue`. `new_window` asks that each opens in
    /// a window of its own (`--new-window`).
    pub fn new(source: OpenSource, queue: ActivationQueue, new_window: bool) -> Self {
        Self {
            source,
            queue,
            new_window,
        }
    }

    /// Where the request came from.
    pub fn source(&self) -> OpenSource {
        self.source
    }

    /// The paths to open, in order and without repeats.
    pub fn paths(&self) -> &[PathBuf] {
        self.queue.paths()
    }

    /// The strings that could not be paths, with the reason.
    pub fn rejected(&self) -> &[(String, ActivationError)] {
        self.queue.rejected()
    }

    /// Whether every path opens in a window of its own.
    pub fn new_window(&self) -> bool {
        self.new_window
    }

    /// Whether there is nothing to open and nothing to report.
    pub fn is_empty(&self) -> bool {
        self.queue.paths().is_empty() && self.queue.rejected().is_empty()
    }
}

/// Convert a Finder or other shell open event into a reader request.
///
/// File URLs are decoded and literal paths are resolved against `base`.
/// Non-file schemes are reported alongside valid paths. The same request
/// can start the reader or enter an already running session's open queue.
pub fn open_request_from_shell_urls<I, S>(urls: I, base: &Path, new_window: bool) -> OpenRequest
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut queue = ActivationQueue::default();
    for url in urls {
        let text = url.as_ref();
        if let Some((scheme, _)) = scheme_prefix(text)
            && !scheme.eq_ignore_ascii_case("file")
        {
            queue.rejected.push((
                text.to_owned(),
                ActivationError::UnsupportedScheme(scheme.to_owned()),
            ));
        } else {
            queue.push(text, base);
        }
    }
    OpenRequest::new(OpenSource::Shell, queue, new_window)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    fn absolute(path: &str) -> String {
        path.to_owned()
    }

    #[cfg(windows)]
    fn absolute(path: &str) -> String {
        format!("C:{path}")
    }

    #[cfg(unix)]
    fn file_uri(path: &str) -> String {
        format!("file://{path}")
    }

    #[cfg(windows)]
    fn file_uri(path: &str) -> String {
        format!("file:///C:{path}")
    }

    fn base() -> PathBuf {
        PathBuf::from(absolute("/work"))
    }

    #[test]
    fn finder_events_use_the_same_ordered_paths_for_cold_and_warm_opens() {
        use crate::instance::Handoff;

        let book = file_uri("/%E6%BC%AB%E7%94%BB/a%20b.cbz");
        let folder = file_uri("/%E6%BC%AB%E7%94%BB");
        let urls = [
            book.as_str(),
            &folder,
            &book,
            "https://example.com/book.cbz",
            "mailto:reader@example.com",
            "-flag.cbz",
        ];
        let cold = open_request_from_shell_urls(urls, &base(), false);
        let warm = open_request_from_shell_urls(urls, &base(), true);
        let handoff = Handoff {
            directory: base(),
            arguments: [book.as_str(), &folder, &book, "-flag.cbz"]
                .into_iter()
                .map(Into::into)
                .collect(),
            new_window: true,
        }
        .into_request();
        let paths = [
            PathBuf::from(absolute("/漫画/a b.cbz")),
            PathBuf::from(absolute("/漫画")),
            base().join("-flag.cbz"),
        ];
        assert_eq!(warm.paths(), handoff.paths());
        assert!(!cold.new_window());
        assert!(warm.new_window());
        for request in [cold, warm] {
            assert_eq!(request.source(), OpenSource::Shell);
            assert_eq!(request.paths(), paths);
            assert_eq!(
                request.rejected(),
                [
                    (
                        urls[3].into(),
                        ActivationError::UnsupportedScheme("https".into())
                    ),
                    (
                        urls[4].into(),
                        ActivationError::UnsupportedScheme("mailto".into())
                    ),
                ]
            );
        }
    }

    #[test]
    fn a_plain_path_is_taken_verbatim() {
        let path = absolute("/books/a.cbz");
        assert_eq!(parse_activation(&path), Ok(PathBuf::from(&path)));
    }

    #[test]
    fn a_file_uri_is_decoded_into_a_path() {
        let uri = file_uri("/books/a%20b.cbz");
        assert_eq!(
            parse_activation(&uri),
            Ok(PathBuf::from(absolute("/books/a b.cbz")))
        );
    }

    #[test]
    fn percent_encoded_japanese_names_decode_to_unicode() {
        let uri = file_uri("/%E6%BC%AB%E7%94%BB/%E3%83%9A%E3%83%BC%E3%82%B8.cbz");
        assert_eq!(
            parse_activation(&uri),
            Ok(PathBuf::from(absolute("/漫画/ページ.cbz")))
        );
    }

    #[test]
    fn the_file_scheme_is_case_insensitive() {
        let uri = file_uri("/a.cbz").replacen("file", "FILE", 1);
        assert_eq!(
            parse_activation(&uri),
            Ok(PathBuf::from(absolute("/a.cbz")))
        );
    }

    #[test]
    fn a_name_that_starts_with_a_dash_is_a_file_not_an_option() {
        assert_eq!(parse_activation("-x.cbz"), Ok(PathBuf::from("-x.cbz")));
        assert_eq!(parse_activation("--help"), Ok(PathBuf::from("--help")));
    }

    #[test]
    fn a_literal_percent_in_a_plain_path_is_not_decoded() {
        assert_eq!(
            parse_activation("100%25.cbz"),
            Ok(PathBuf::from("100%25.cbz"))
        );
    }

    #[test]
    fn empty_and_nul_strings_are_refused() {
        assert_eq!(parse_activation(""), Err(ActivationError::Empty));
        assert_eq!(parse_activation("a\0b"), Err(ActivationError::Nul));
        assert_eq!(
            parse_activation(&file_uri("/a%00b.cbz")),
            Err(ActivationError::Nul)
        );
    }

    #[test]
    fn other_schemes_are_named_and_refused() {
        assert_eq!(
            parse_activation("https://example.com/a.cbz"),
            Err(ActivationError::UnsupportedScheme("https".into()))
        );
        assert_eq!(
            parse_activation("smb://host/share"),
            Err(ActivationError::UnsupportedScheme("smb".into()))
        );
    }

    #[test]
    fn a_file_uri_without_an_authority_is_decoded_too() {
        let uri = if cfg!(windows) {
            "file:/C:/books/a%20b.cbz"
        } else {
            "file:/books/a%20b.cbz"
        };
        assert_eq!(
            parse_activation(uri),
            Ok(PathBuf::from(absolute("/books/a b.cbz")))
        );
    }

    #[test]
    fn a_literal_name_that_starts_with_file_colon_stays_a_file_name() {
        assert_eq!(
            parse_activation("file:notes.cbz"),
            Ok(PathBuf::from("file:notes.cbz"))
        );
    }

    #[test]
    fn raw_control_characters_in_a_file_uri_are_refused() {
        for control in ["\t", "\n", "\r"] {
            let uri = file_uri(&format!("/a{control}b.cbz"));
            assert!(matches!(
                parse_activation(&uri),
                Err(ActivationError::Malformed(_))
            ));
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_file_uri_with_a_remote_host_is_not_local() {
        assert_eq!(
            parse_activation("file://example.com/a.cbz"),
            Err(ActivationError::NotLocal)
        );
    }

    #[cfg(windows)]
    #[test]
    fn a_file_uri_with_a_host_is_a_unc_path() {
        assert_eq!(
            parse_activation("file://server/share/a.cbz"),
            Ok(PathBuf::from(r"\\server\share\a.cbz"))
        );
    }

    #[test]
    fn a_malformed_file_uri_reports_the_parser_message() {
        let error = parse_activation("file://[::1").unwrap_err();
        assert!(matches!(error, ActivationError::Malformed(_)));
        assert!(error.to_string().starts_with("malformed URI"));
    }

    #[test]
    fn a_windows_drive_path_is_not_mistaken_for_a_uri() {
        assert_eq!(uri_scheme(r"C:\books\a.cbz"), None);
        assert_eq!(uri_scheme("C://odd"), None);
        assert_eq!(uri_scheme("file:///a"), Some("file"));
        assert_eq!(uri_scheme("no colon"), None);
        assert_eq!(uri_scheme("1http://x"), None);
    }

    #[test]
    fn the_queue_keeps_arrival_order_and_drops_repeats() {
        let a = absolute("/a.cbz");
        let b = absolute("/b.cbz");
        let queue = ActivationQueue::from_strings([&a, &b, &file_uri("/a.cbz"), &a], &base());
        assert_eq!(queue.paths(), [PathBuf::from(&a), PathBuf::from(&b)]);
        assert!(queue.rejected().is_empty());
    }

    #[test]
    fn relative_paths_are_resolved_against_the_senders_directory() {
        let queue = ActivationQueue::from_strings(["x/y.cbz", "./z.cbz"], &base());
        assert_eq!(
            queue.paths(),
            [base().join("x/y.cbz"), base().join("./z.cbz")]
        );
    }

    #[test]
    fn rejected_strings_are_reported_in_order_beside_the_accepted_ones() {
        let queue = ActivationQueue::from_strings(["", "http://x/y", "ok.cbz"], &base());
        assert_eq!(queue.paths(), [base().join("ok.cbz")]);
        assert_eq!(
            queue.rejected(),
            [
                (String::new(), ActivationError::Empty),
                (
                    "http://x/y".to_owned(),
                    ActivationError::UnsupportedScheme("http".into())
                ),
            ]
        );
    }

    #[test]
    fn a_thousand_files_arrive_in_order() {
        let strings: Vec<String> = (0..1000).map(|n| format!("book-{n:04}.cbz")).collect();
        let queue = ActivationQueue::from_strings(&strings, &base());
        let expected: Vec<PathBuf> = strings.iter().map(|s| base().join(s)).collect();
        assert_eq!(queue.paths(), expected);
    }
    /// Every kind of source ends in one queue: the same path from a command
    /// line, a URI, a dialog and a drop is one entry, and nothing a name
    /// contains is read as an option, an escape or a separator.
    #[test]
    fn book_activation_preserves_spaces_unicode_dash_and_unc_paths() {
        use crate::instance::Handoff;

        let spaced = absolute("/my books/vol 1 (2nd).cbz");
        let unicode = absolute("/漫画/ページ １.cbz");
        let dashed = absolute("/shelf/-x.cbz");
        let long = absolute(&format!("/{}/book.cbz", vec!["d".repeat(120); 3].join("/")));
        assert!(long.len() > 300, "past the classic Windows limit");
        let (unc_path, unc_uri) = (
            r"\\server\share\comics\b c.cbz",
            "file://server/share/comics/b%20c.cbz",
        );

        // A launch's arguments, as typed: several paths, a relative name that
        // starts with `-`, escapes, and both spellings of a UNC path.
        let arguments = [
            spaced.clone(),
            "-x.cbz".to_owned(),
            "--help".to_owned(),
            file_uri("/%E6%BC%AB%E7%94%BB/%E3%83%9A%E3%83%BC%E3%82%B8%20%EF%BC%91.cbz"),
            file_uri("/shelf/%2Dx.cbz"),
            long.clone(),
            unc_path.to_owned(),
            unc_uri.to_owned(),
            spaced.clone(),
        ];
        let sent = Handoff {
            directory: base(),
            arguments: arguments.iter().map(Into::into).collect(),
            new_window: true,
        };
        let request = sent.into_request();
        assert!(request.new_window());
        assert_eq!(request.source(), OpenSource::CommandLine);

        let mut expected = vec![
            PathBuf::from(&spaced),
            base().join("-x.cbz"),
            base().join("--help"),
            PathBuf::from(&unicode),
            PathBuf::from(&dashed),
            PathBuf::from(&long),
        ];
        if cfg!(windows) {
            // Both spellings name one share, so the second is a repeat.
            expected.push(PathBuf::from(unc_path));
            assert!(request.rejected().is_empty(), "{:?}", request.rejected());
        } else {
            // Without UNC, a backslash name is a file name and the URI names
            // a remote host: refused, beside its text, not dropped.
            expected.push(base().join(unc_path));
            assert_eq!(
                request.rejected(),
                [(unc_uri.to_owned(), ActivationError::NotLocal)]
            );
        }
        assert_eq!(request.paths(), expected);

        // A dialog and a drop hand over paths, which are never parsed as
        // URIs: a file called `file:notes.cbz` is a file.
        let picked = ActivationQueue::from_paths(
            [
                PathBuf::from(&unicode),
                PathBuf::from("file:notes.cbz"),
                PathBuf::from(&spaced),
            ],
            &base(),
        );
        assert_eq!(
            picked.paths(),
            [
                PathBuf::from(&unicode),
                base().join("file:notes.cbz"),
                PathBuf::from(&spaced)
            ]
        );
        let mut dropped = ActivationQueue::default();
        dropped.push_path(PathBuf::new(), &base());
        dropped.push_path(PathBuf::from("a\0b"), &base());
        assert_eq!(
            dropped.rejected(),
            [
                (String::new(), ActivationError::Empty),
                ("a\0b".to_owned(), ActivationError::Nul),
            ]
        );
        let request = OpenRequest::new(OpenSource::Drop, picked, false);
        assert_eq!(request.source(), OpenSource::Drop);
        assert!(!request.new_window() && !request.is_empty());
        assert!(OpenRequest::new(OpenSource::Shell, ActivationQueue::default(), false).is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn a_name_that_is_not_unicode_still_refuses_a_nul_byte() {
        use std::{ffi::OsString, os::unix::ffi::OsStringExt as _};
        let raw = OsString::from_vec(b"caf\xe9\0.cbz".to_vec());
        let queue = ActivationQueue::from_os_strings([raw], &base());
        assert!(queue.paths().is_empty());
        assert_eq!(queue.rejected()[0].1, ActivationError::Nul);
    }

    #[cfg(unix)]
    #[test]
    fn a_name_that_is_not_unicode_is_a_path_as_it_stands() {
        use std::{ffi::OsString, os::unix::ffi::OsStringExt as _};
        let raw = OsString::from_vec(b"caf\xe9.cbz".to_vec());
        let queue = ActivationQueue::from_os_strings([raw.clone()], &base());
        assert_eq!(queue.paths(), [base().join(raw)]);
        assert!(queue.rejected().is_empty());
    }
}
