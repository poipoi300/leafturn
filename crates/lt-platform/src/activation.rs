//! Shell activations: files a file manager, `Open With` or a second launch
//! hands to the running program.
//!
//! Every source delivers strings: a command line carries paths, a Linux
//! `%U` desktop entry and a macOS open event carry `file://` URIs. All of them
//! become one [`ActivationQueue`] with a stable order and no duplicates, and
//! anything unusable is reported next to its source text instead of dropped.
//! A string is data, never an option: a file called `-x.cbz` is a file.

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
    let (scheme, rest) = text.split_once(':')?;
    let valid = scheme.len() > 1
        && scheme.starts_with(|c: char| c.is_ascii_alphabetic())
        && scheme
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'));
    (valid
        && (rest.starts_with("//")
            || (rest.starts_with('/') && scheme.eq_ignore_ascii_case("file"))))
    .then_some(scheme)
}

/// An ordered, duplicate-free batch of activated paths.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct ActivationQueue {
    paths: Vec<PathBuf>,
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

    /// Add one activation string, keeping the first of any duplicate.
    pub fn push(&mut self, text: &str, base: &Path) {
        match parse_activation(text) {
            Ok(path) => {
                let path = base.join(path);
                if !self.paths.contains(&path) {
                    self.paths.push(path);
                }
            }
            Err(error) => self.rejected.push((text.to_owned(), error)),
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
}
