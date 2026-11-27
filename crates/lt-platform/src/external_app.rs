//! Parameterised external-application launch rules and archive temp extraction.
//!
//! Launches external programs directly via [`std::process::Command::new`] with
//! explicit `argv` elements — never through a shell (`sh -c`, `cmd /C`, or
//! PowerShell). Token substitution (`{file}`, `{dir}`, `{uri}`, `{book}`,
//! `{page}`) operates on already-split argument templates in a single pass, so
//! filenames containing shell metacharacters (`; rm -rf /`, `$()`, backticks,
//! quotes, newlines) remain literal data inside one argument.
//!
//! Archive-backed pages are extracted into a private `0o700` directory with
//! generated/sanitised leaf names and `0o400` read-only file permissions, and
//! cleaned up explicitly or on [`Drop`].

use std::{
    ffi::{OsStr, OsString},
    fs::{self, OpenOptions},
    io::{self, Write as _},
    path::{Path, PathBuf},
    process::{Child, Command},
    sync::{Mutex, OnceLock, mpsc},
    time::Duration,
};

use url::Url;

/// Parameterised external-application rule.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExternalAppRule {
    /// Display name for menus and command entries.
    pub name: String,
    /// Path or executable name passed directly to [`Command::new`].
    pub program: PathBuf,
    /// Pre-split argument templates supporting `{file}`, `{dir}`, `{uri}`,
    /// `{book}` and `{page}`.
    pub args: Vec<String>,
    /// Whether archive-backed pages may be extracted to a private read-only
    /// temp file before launch.
    pub allow_archive_extraction: bool,
    /// When `true` (default), standalone or leading `{file}`, `{dir}`, `{page}`
    /// and `{book}` values beginning with `-` are prefixed with `./` (or `.\`
    /// on Windows) so target programs never treat them as CLI options.
    pub protect_leading_dash: bool,
}

impl ExternalAppRule {
    /// Creates a rule launching `program` with `args`.
    #[must_use]
    pub fn new(name: impl Into<String>, program: impl Into<PathBuf>, args: Vec<String>) -> Self {
        Self {
            name: name.into(),
            program: program.into(),
            args,
            allow_archive_extraction: true,
            protect_leading_dash: true,
        }
    }

    /// Creates a rule by splitting a single legacy parameter template string
    /// cleanly into `argv` templates without involving a shell.
    ///
    /// # Errors
    ///
    /// Returns [`ExternalAppError::InvalidTemplate`] on unbalanced quotes or
    /// embedded NUL bytes.
    pub fn from_parameter_template(
        name: impl Into<String>,
        program: impl Into<PathBuf>,
        parameter_template: &str,
    ) -> Result<Self, ExternalAppError> {
        let args = split_command_template(parameter_template)?;
        Ok(Self::new(name, program, args))
    }

    /// Resolves `self` against `ctx` into an exact executable + `argv` list.
    ///
    /// # Errors
    ///
    /// Fails if `program` is empty, if any input contains a NUL byte, or if
    /// `{uri}` is requested for a path that cannot form a `file://` URI.
    pub fn resolve_argv(&self, ctx: &LaunchContext) -> Result<ResolvedLaunch, ExternalAppError> {
        if self.program.as_os_str().is_empty() {
            return Err(ExternalAppError::EmptyProgram);
        }
        if contains_nul(self.program.as_os_str()) {
            return Err(ExternalAppError::NulByte("program path"));
        }
        if ctx.file.as_os_str().is_empty() {
            return Err(ExternalAppError::EmptyTargetFile);
        }
        if contains_nul(ctx.file.as_os_str()) {
            return Err(ExternalAppError::NulByte("target file path"));
        }
        if ctx.book.contains('\0') || ctx.page.contains('\0') {
            return Err(ExternalAppError::NulByte("book or page token"));
        }

        let file_arg = format_path_arg(&ctx.file, self.protect_leading_dash);
        let dir_path = ctx
            .dir
            .clone()
            .or_else(|| {
                ctx.file
                    .parent()
                    .filter(|p| !p.as_os_str().is_empty())
                    .map(Path::to_path_buf)
            })
            .unwrap_or_else(|| PathBuf::from("."));
        if contains_nul(dir_path.as_os_str()) {
            return Err(ExternalAppError::NulByte("target directory"));
        }
        let dir_arg = format_path_arg(&dir_path, self.protect_leading_dash);

        let needs_uri = self.args.iter().any(|arg| arg.contains("{uri}"));
        let uri_text = if needs_uri {
            Some(file_path_to_uri(&ctx.file)?)
        } else {
            None
        };

        let mut resolved_args = Vec::with_capacity(self.args.len());
        for template in &self.args {
            if template.contains('\0') {
                return Err(ExternalAppError::NulByte("argument template"));
            }
            let substituted = substitute_tokens(
                template,
                file_arg.as_os_str(),
                dir_arg.as_os_str(),
                uri_text.as_deref().unwrap_or(""),
                &ctx.book,
                &ctx.page,
                self.protect_leading_dash,
            );
            if contains_nul(substituted.as_os_str()) {
                return Err(ExternalAppError::NulByte("resolved argument"));
            }
            resolved_args.push(substituted);
        }

        Ok(ResolvedLaunch {
            program: self.program.as_os_str().to_os_string(),
            args: resolved_args,
            working_dir: ctx.working_dir.clone(),
        })
    }
}

/// Values substituted into an [`ExternalAppRule`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LaunchContext {
    /// Real file path or safely extracted temporary file path (`{file}`).
    pub file: PathBuf,
    /// Directory for `{dir}`; defaults to `file.parent()` when `None`.
    pub dir: Option<PathBuf>,
    /// Book name or path for `{book}`.
    pub book: String,
    /// Page name for `{page}`.
    pub page: String,
    /// Optional working directory for the spawned process.
    pub working_dir: Option<PathBuf>,
}

/// Concrete direct-exec launch plan (no shell).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedLaunch {
    /// Executable path or name.
    pub program: OsString,
    /// Exact argument vector passed directly to `execve` / `CreateProcessW`.
    pub args: Vec<OsString>,
    /// Optional working directory.
    pub working_dir: Option<PathBuf>,
}

/// Why resolving, extracting for, or launching an external application failed.
#[derive(Debug, thiserror::Error)]
pub enum ExternalAppError {
    /// The rule has no program configured.
    #[error("external application program path is empty")]
    EmptyProgram,
    /// The launch target file path is empty.
    #[error("external application target file path is empty")]
    EmptyTargetFile,
    /// An argument template or value contained a NUL byte.
    #[error("{0} contains a NUL byte")]
    NulByte(&'static str),
    /// A single-string parameter template had invalid quoting.
    #[error("invalid argument template: {0}")]
    InvalidTemplate(&'static str),
    /// `{uri}` was requested for a path that cannot form a local `file://` URI.
    #[error("cannot convert path to file:// URI: {}", .0.display())]
    InvalidUriPath(PathBuf),
    /// The rule disallows extracting archive-backed pages to temporary files.
    #[error("external application rule {0:?} disallows archive extraction")]
    ArchiveExtractionDisallowed(String),
    /// Filesystem or process-spawn IO failed.
    #[error("external application IO error: {0}")]
    Io(#[from] io::Error),
}

/// Splits a legacy single-string argument template into discrete `argv`
/// templates without invoking a shell.
///
/// Supports `'single quoted'`, `"double quoted"` (with `\"` and `\\` escapes),
/// and backslash escaping outside single quotes.
///
/// # Errors
///
/// Fails with [`ExternalAppError::InvalidTemplate`] on NUL bytes, trailing
/// dangling backslashes, or unclosed quotes.
pub fn split_command_template(input: &str) -> Result<Vec<String>, ExternalAppError> {
    if input.contains('\0') {
        return Err(ExternalAppError::NulByte("command template"));
    }
    let mut args = Vec::new();
    let mut current = String::new();
    let mut in_token = false;
    let mut chars = input.chars().peekable();

    while let Some(c) = chars.next() {
        match c {
            c if c.is_whitespace() => {
                if in_token {
                    args.push(std::mem::take(&mut current));
                    in_token = false;
                }
            }
            '\'' => {
                in_token = true;
                let mut closed = false;
                for inner in chars.by_ref() {
                    if inner == '\'' {
                        closed = true;
                        break;
                    }
                    current.push(inner);
                }
                if !closed {
                    return Err(ExternalAppError::InvalidTemplate("unclosed single quote"));
                }
            }
            '"' => {
                in_token = true;
                let mut closed = false;
                while let Some(inner) = chars.next() {
                    match inner {
                        '"' => {
                            closed = true;
                            break;
                        }
                        '\\' => {
                            if let Some(&next) = chars.peek() {
                                if matches!(next, '"' | '\\') {
                                    current.push(chars.next().expect("peeked char"));
                                } else {
                                    current.push('\\');
                                }
                            } else {
                                return Err(ExternalAppError::InvalidTemplate(
                                    "dangling backslash inside double quotes",
                                ));
                            }
                        }
                        other => current.push(other),
                    }
                }
                if !closed {
                    return Err(ExternalAppError::InvalidTemplate("unclosed double quote"));
                }
            }
            '\\' => {
                in_token = true;
                let next = chars.next().ok_or(ExternalAppError::InvalidTemplate(
                    "dangling trailing backslash",
                ))?;
                current.push(next);
            }
            other => {
                in_token = true;
                current.push(other);
            }
        }
    }
    if in_token {
        args.push(current);
    }
    Ok(args)
}

/// Process launch abstraction allowing safe mock testing alongside direct OS
/// spawning.
pub trait LaunchRunner: Send + Sync {
    /// Launches `resolved` directly without a shell and returns a process ID
    /// when available.
    ///
    /// # Errors
    ///
    /// Returns [`ExternalAppError::Io`] if spawning fails.
    fn launch(&self, resolved: &ResolvedLaunch) -> Result<Option<u32>, ExternalAppError>;
}

/// Production launcher invoking [`Command::new`] directly (never a shell).
#[derive(Clone, Copy, Debug, Default)]
pub struct OsLaunchRunner;

impl OsLaunchRunner {
    /// Spawns `resolved` and returns the [`Child`] handle for callers that wish
    /// to wait on the external process before cleaning up a temporary extract.
    ///
    /// # Errors
    ///
    /// Returns [`ExternalAppError::Io`] if spawning fails.
    pub fn spawn_child(resolved: &ResolvedLaunch) -> Result<Child, ExternalAppError> {
        let mut command = Command::new(&resolved.program);
        command.args(&resolved.args);
        if let Some(dir) = &resolved.working_dir {
            command.current_dir(dir);
        }
        Ok(command.spawn()?)
    }
}

impl LaunchRunner for OsLaunchRunner {
    fn launch(&self, resolved: &ResolvedLaunch) -> Result<Option<u32>, ExternalAppError> {
        let child = Self::spawn_child(resolved)?;
        let pid = child.id();
        reap_child_in_background(child);
        Ok(Some(pid))
    }
}

/// Reaps detached external child processes on a single background reaper thread
/// so exited children never remain as zombies in the OS process table.
fn reap_child_in_background(child: Child) {
    static REAPER: OnceLock<mpsc::Sender<Child>> = OnceLock::new();
    let tx = REAPER.get_or_init(|| {
        let (tx, rx) = mpsc::channel::<Child>();
        let _ = std::thread::Builder::new()
            .name("lt-ext-reaper".to_owned())
            .spawn(move || reaper_loop(rx));
        tx
    });
    if let Err(mpsc::SendError(mut orphan)) = tx.send(child) {
        let _ = orphan.try_wait();
    }
}

fn reaper_loop(rx: mpsc::Receiver<Child>) {
    let mut active: Vec<Child> = Vec::new();
    loop {
        if active.is_empty() {
            match rx.recv() {
                Ok(child) => active.push(child),
                Err(_) => return,
            }
        } else {
            match rx.recv_timeout(Duration::from_millis(10)) {
                Ok(child) => active.push(child),
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => {}
            }
        }
        while let Ok(child) = rx.try_recv() {
            active.push(child);
        }
        active.retain_mut(|child| matches!(child.try_wait(), Ok(None)));
    }
}

/// Recording launcher for tests that never spawns an external process.
#[derive(Debug, Default)]
pub struct MockLaunchRunner {
    launches: Mutex<Vec<ResolvedLaunch>>,
}

impl MockLaunchRunner {
    /// Creates an empty recording launcher.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Snapshot of all recorded launches in order.
    ///
    /// # Panics
    ///
    /// Panics only if the internal mutex is poisoned.
    #[must_use]
    pub fn recorded(&self) -> Vec<ResolvedLaunch> {
        self.launches.lock().expect("mock launch mutex").clone()
    }
}

impl LaunchRunner for MockLaunchRunner {
    fn launch(&self, resolved: &ResolvedLaunch) -> Result<Option<u32>, ExternalAppError> {
        let mut list = self.launches.lock().expect("mock launch mutex");
        let synthetic_pid = u32::try_from(list.len() + 1).unwrap_or(u32::MAX);
        list.push(resolved.clone());
        Ok(Some(synthetic_pid))
    }
}

/// A read-only extracted archive member inside a private `0o700` directory.
///
/// The extracted file is created with `create_new(true)`, flushed with
/// `sync_all()`, and locked to read-only (`0o400` on Unix, read-only attribute
/// on Windows). Dropping the handle or calling [`Self::cleanup`] removes both
/// the file and its private directory.
#[derive(Debug)]
pub struct ExtractedTempFile {
    dir: PathBuf,
    path: PathBuf,
    cleaned: bool,
}

impl ExtractedTempFile {
    /// Extracts `bytes` for archive member `(ordinal, member_name)` into a new
    /// private `0o700` directory with a safe read-only (`0o400`) leaf file.
    ///
    /// # Errors
    ///
    /// Fails if OS randomness or filesystem IO fails.
    pub fn create(ordinal: u64, member_name: &str, bytes: &[u8]) -> Result<Self, ExternalAppError> {
        let mut random = [0u8; 16];
        getrandom::fill(&mut random).map_err(|err| {
            ExternalAppError::Io(io::Error::other(format!("getrandom failed: {err}")))
        })?;
        let dir = std::env::temp_dir().join(format!("leafturn-ext-{}", encode_hex(&random)));
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt as _;
            fs::DirBuilder::new().mode(0o700).create(&dir)?;
        }
        #[cfg(not(unix))]
        fs::create_dir(&dir)?;

        let leaf = safe_extracted_leaf(ordinal, member_name);
        let path = dir.join(&leaf);
        let handle_guard = Self {
            dir,
            path: path.clone(),
            cleaned: false,
        };

        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.mode(0o600);
        }
        let mut file = options.open(&path)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);

        lock_readonly(&path)?;
        Ok(handle_guard)
    }

    /// Path to the read-only extracted file.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Path to the private `0o700` directory holding the extracted file.
    #[must_use]
    pub fn directory(&self) -> &Path {
        &self.dir
    }

    /// Explicitly removes the extracted file and its private directory.
    ///
    /// # Errors
    ///
    /// Returns any filesystem error encountered while removing the file or dir.
    pub fn cleanup(mut self) -> Result<(), ExternalAppError> {
        self.remove_now()?;
        self.cleaned = true;
        Ok(())
    }

    fn remove_now(&self) -> io::Result<()> {
        if self.path.exists() {
            let _ = unlock_for_delete(&self.path);
            fs::remove_file(&self.path)?;
        }
        if self.dir.exists() {
            fs::remove_dir(&self.dir)?;
        }
        Ok(())
    }
}

impl Drop for ExtractedTempFile {
    fn drop(&mut self) {
        if !self.cleaned {
            let _ = self.remove_now();
            self.cleaned = true;
        }
    }
}

/// Launches `rule` on an archive-backed page by safely extracting it first.
///
/// Returns the [`ExtractedTempFile`] guard (which must be kept alive while the
/// external app reads the file and cleaned up on drop/exit) together with the
/// resolved launch and spawned PID.
///
/// # Errors
///
/// Fails with [`ExternalAppError::ArchiveExtractionDisallowed`] if the rule
/// forbids archive extraction, or with any extraction/launch error.
pub fn launch_archive_page(
    rule: &ExternalAppRule,
    ordinal: u64,
    member_name: &str,
    book_name: &str,
    member_bytes: &[u8],
    runner: &impl LaunchRunner,
) -> Result<(ExtractedTempFile, ResolvedLaunch, Option<u32>), ExternalAppError> {
    if !rule.allow_archive_extraction {
        return Err(ExternalAppError::ArchiveExtractionDisallowed(
            rule.name.clone(),
        ));
    }
    let extracted = ExtractedTempFile::create(ordinal, member_name, member_bytes)?;
    let ctx = LaunchContext {
        file: extracted.path().to_path_buf(),
        dir: Some(extracted.directory().to_path_buf()),
        book: book_name.to_owned(),
        page: member_name.to_owned(),
        working_dir: None,
    };
    let resolved = rule.resolve_argv(&ctx)?;
    let pid = runner.launch(&resolved)?;
    Ok((extracted, resolved, pid))
}

fn contains_nul(s: &OsStr) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt as _;
        s.as_bytes().contains(&0)
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt as _;
        s.encode_wide().any(|unit| unit == 0)
    }
    #[cfg(not(any(unix, windows)))]
    {
        s.to_string_lossy().contains('\0')
    }
}

fn dash_prefix() -> &'static str {
    if cfg!(windows) { ".\\" } else { "./" }
}

/// Preserves exact raw OS path bytes (including non-UTF-8 Unix paths) while
/// prefixing relative leading-dash paths with `./` (or `.\` on Windows).
fn format_path_arg(path: &Path, protect_leading_dash: bool) -> OsString {
    let raw = path.as_os_str();
    if protect_leading_dash && path.is_relative() && raw.as_encoded_bytes().starts_with(b"-") {
        let mut out = OsString::from(dash_prefix());
        out.push(raw);
        out
    } else {
        raw.to_os_string()
    }
}

fn file_path_to_uri(path: &Path) -> Result<String, ExternalAppError> {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()?.join(path)
    };
    Url::from_file_path(&absolute)
        .map(|url| url.to_string())
        .map_err(|()| ExternalAppError::InvalidUriPath(absolute))
}

/// Single-pass token substitution into a raw [`OsString`] so non-UTF-8 `{file}`
/// and `{dir}` paths survive verbatim, substituted values are never re-scanned,
/// and leading-dash `{book}` / `{page}` values at the start of an argument are
/// prefixed when `protect_leading_dash` is enabled.
fn substitute_tokens(
    template: &str,
    file: &OsStr,
    dir: &OsStr,
    uri: &str,
    book: &str,
    page: &str,
    protect_leading_dash: bool,
) -> OsString {
    let mut out = OsString::with_capacity(template.len() + file.len());
    let mut rest = template;
    while let Some(open) = rest.find('{') {
        out.push(&rest[..open]);
        let after = &rest[open + 1..];
        let Some(close) = after.find('}') else {
            out.push(&rest[open..]);
            return out;
        };
        let at_start = out.is_empty();
        let token = &after[..close];
        match token {
            "file" => out.push(file),
            "dir" => out.push(dir),
            "uri" => out.push(uri),
            "book" => {
                if protect_leading_dash && at_start && book.starts_with('-') {
                    out.push(dash_prefix());
                }
                out.push(book);
            }
            "page" => {
                if protect_leading_dash && at_start && page.starts_with('-') {
                    out.push(dash_prefix());
                }
                out.push(page);
            }
            _ => {
                out.push("{");
                out.push(token);
                out.push("}");
            }
        }
        rest = &after[close + 1..];
    }
    out.push(rest);
    out
}

/// Derives a safe leaf filename for an extracted archive member: always
/// prefixed with the hex ordinal so names stay collision-free, never starts
/// with `-`, never contains separators or Windows reserved names.
fn safe_extracted_leaf(ordinal: u64, member_name: &str) -> String {
    let raw_leaf = member_name
        .rsplit_once(['/', '\\'])
        .map_or(member_name, |(_, tail)| tail);
    let cleaned: String = raw_leaf
        .chars()
        .map(|c| {
            if c == '\0'
                || c.is_control()
                || matches!(c, '/' | '\\' | '<' | '>' | ':' | '"' | '|' | '?' | '*')
            {
                '_'
            } else {
                c
            }
        })
        .collect();
    let trimmed = cleaned.trim_end_matches(['.', ' ']);
    let safe_body = if trimmed.is_empty() || trimmed == "." || trimmed == ".." {
        "page"
    } else {
        trimmed
    };
    let prefix = format!("{ordinal:08x}_");
    // Bound total filename length to 128 UTF-8 bytes while preserving short ASCII extension.
    const MAX_LEAF_BYTES: usize = 128;
    let combined = format!("{prefix}{safe_body}");
    if combined.len() <= MAX_LEAF_BYTES {
        return combined;
    }
    let ext = safe_body
        .rsplit_once('.')
        .map(|(_, e)| e)
        .filter(|e| !e.is_empty() && e.len() <= 12 && e.bytes().all(|b| b.is_ascii_alphanumeric()));
    match ext {
        Some(ext) => {
            let room = MAX_LEAF_BYTES.saturating_sub(prefix.len() + ext.len() + 1);
            let stem = &safe_body[..safe_body.floor_char_boundary(room)];
            let stem = stem.trim_end_matches(['.', ' ']);
            format!("{prefix}{stem}.{ext}")
        }
        None => {
            let room = MAX_LEAF_BYTES.saturating_sub(prefix.len());
            let cut = &safe_body[..safe_body.floor_char_boundary(room)];
            format!("{prefix}{cut}")
        }
    }
}

fn lock_readonly(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(path, fs::Permissions::from_mode(0o400))
    }
    #[cfg(not(unix))]
    {
        let mut perms = fs::metadata(path)?.permissions();
        perms.set_readonly(true);
        fs::set_permissions(path, perms)
    }
}

fn unlock_for_delete(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))
    }
    #[cfg(not(unix))]
    {
        let mut perms = fs::metadata(path)?.permissions();
        #[expect(
            clippy::permissions_set_readonly_false,
            reason = "Windows requires clearing the read-only attribute before deletion"
        )]
        perms.set_readonly(false);
        fs::set_permissions(path, perms)
    }
}

fn encode_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[usize::from(b >> 4)] as char);
        out.push(HEX[usize::from(b & 0x0f)] as char);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shell_injection_payloads_stay_literal_single_argv_elements() {
        let rule = ExternalAppRule::from_parameter_template(
            "Image Editor",
            "/usr/bin/gimp",
            "--new-instance --title '{book}: {page}' --dir={dir} {file} {uri}",
        )
        .unwrap();

        let evil_name = "; rm -rf ~; $(touch lt-pwned) `id` 'single' \"double\"\nline2.png";
        let abs_dir = if cfg!(windows) {
            PathBuf::from(r"C:\books\vol 1")
        } else {
            PathBuf::from("/books/vol 1")
        };
        let evil_path = abs_dir.join(evil_name);
        let ctx = LaunchContext {
            file: evil_path.clone(),
            dir: None,
            book: "; rm -rf /; $(whoami) {file}".to_owned(),
            page: "`uname`".to_owned(),
            working_dir: None,
        };

        let resolved = rule.resolve_argv(&ctx).unwrap();
        assert_eq!(resolved.program, OsString::from("/usr/bin/gimp"));
        // Exactly 6 argv elements; metacharacters never split or re-expand `{file}` inside `{book}`!
        assert_eq!(resolved.args.len(), 6);
        assert_eq!(resolved.args[0], OsString::from("--new-instance"));
        assert_eq!(resolved.args[1], OsString::from("--title"));
        assert_eq!(
            resolved.args[2],
            OsString::from("; rm -rf /; $(whoami) {file}: `uname`")
        );
        assert_eq!(
            resolved.args[3],
            OsString::from(format!("--dir={}", abs_dir.display()))
        );
        assert_eq!(resolved.args[4], evil_path.as_os_str());
        assert!(resolved.args[5].to_string_lossy().starts_with("file://"));
    }

    #[test]
    fn leading_dash_relative_filenames_are_protected_against_flag_injection() {
        let rule = ExternalAppRule::new("Viewer", "viewer", vec!["{file}".to_owned()]);
        let ctx = LaunchContext {
            file: PathBuf::from("--delete-all.png"),
            dir: Some(PathBuf::from(".")),
            book: "book".to_owned(),
            page: "p1".to_owned(),
            working_dir: None,
        };
        let resolved = rule.resolve_argv(&ctx).unwrap();
        let expected = if cfg!(windows) {
            r".\--delete-all.png"
        } else {
            "./--delete-all.png"
        };
        assert_eq!(resolved.args, vec![OsString::from(expected)]);
    }

    #[cfg(unix)]
    #[test]
    fn direct_os_exec_passes_shell_metacharacters_verbatim_without_executing_them() {
        // Prove against a real OS process (direct exec via `Command::new`) that
        // shell payloads never execute even when passed to a real binary.
        let canary =
            std::env::temp_dir().join(format!("leafturn-no-shell-canary-{}", std::process::id()));
        let _ = fs::remove_file(&canary);
        let payload = format!(
            "; touch {}; $(touch {}) `touch {}`",
            canary.display(),
            canary.display(),
            canary.display()
        );
        let rule = ExternalAppRule::new(
            "Echo",
            "/bin/echo",
            vec!["--".to_owned(), "{file}".to_owned()],
        );
        let ctx = LaunchContext {
            file: PathBuf::from(format!("/tmp/{payload}")),
            dir: Some(PathBuf::from("/tmp")),
            book: "book".to_owned(),
            page: "page".to_owned(),
            working_dir: None,
        };
        let resolved = rule.resolve_argv(&ctx).unwrap();
        let output = Command::new(&resolved.program)
            .args(&resolved.args)
            .output()
            .unwrap();
        assert!(output.status.success());
        assert!(!canary.exists(), "shell command injection must never run");
        let stdout = String::from_utf8(output.stdout).unwrap();
        assert_eq!(stdout.trim_end_matches('\n'), format!("-- /tmp/{payload}"));
    }

    #[test]
    fn archive_temp_extraction_uses_private_dir_readonly_file_and_cleans_up_on_drop() {
        let rule = ExternalAppRule::new(
            "Inspector",
            "/usr/bin/inspector",
            vec!["--open".to_owned(), "{file}".to_owned(), "{uri}".to_owned()],
        );
        let mock = MockLaunchRunner::new();
        let payload = b"\x89PNG\r\n\x1a\nfake-image-bytes";
        let (extracted, resolved, pid) = launch_archive_page(
            &rule,
            42,
            "../../etc/CON; $(id).png",
            "MyBook.cbz",
            payload,
            &mock,
        )
        .unwrap();

        assert_eq!(pid, Some(1));
        assert_eq!(mock.recorded(), vec![resolved.clone()]);

        let file_path = extracted.path().to_path_buf();
        let dir_path = extracted.directory().to_path_buf();
        assert_eq!(file_path.parent(), Some(dir_path.as_path()));
        assert_eq!(fs::read(&file_path).unwrap(), payload);

        let leaf = file_path.file_name().unwrap().to_string_lossy();
        assert!(leaf.starts_with("0000002a_"));
        assert!(!leaf.contains(['/', '\\', '\0']));
        assert!(!leaf.contains(".."));

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let dir_mode = fs::metadata(&dir_path).unwrap().permissions().mode() & 0o777;
            let file_mode = fs::metadata(&file_path).unwrap().permissions().mode() & 0o777;
            assert_eq!(dir_mode, 0o700, "private extraction directory must be 0700");
            assert_eq!(file_mode, 0o400, "extracted member must be read-only 0400");
        }
        #[cfg(not(unix))]
        {
            assert!(fs::metadata(&file_path).unwrap().permissions().readonly());
        }

        // URI token starts with file://
        assert!(resolved.args[2].to_string_lossy().starts_with("file://"));

        // Dropping removes both read-only file and private directory.
        drop(extracted);
        assert!(!file_path.exists());
        assert!(!dir_path.exists());
    }

    #[test]
    fn disallowed_archive_extraction_and_bad_templates_fail_cleanly() {
        let mut rule = ExternalAppRule::new("LocalOnly", "/bin/true", vec!["{file}".to_owned()]);
        rule.allow_archive_extraction = false;
        let mock = MockLaunchRunner::new();
        let err = launch_archive_page(&rule, 0, "p1.png", "b.cbz", b"x", &mock).unwrap_err();
        assert!(matches!(
            err,
            ExternalAppError::ArchiveExtractionDisallowed(_)
        ));
        assert!(mock.recorded().is_empty());

        assert!(matches!(
            split_command_template("--arg 'unterminated"),
            Err(ExternalAppError::InvalidTemplate(_))
        ));
        assert!(matches!(
            split_command_template("--arg \"unterminated"),
            Err(ExternalAppError::InvalidTemplate(_))
        ));
        assert!(matches!(
            split_command_template("--arg a\0b"),
            Err(ExternalAppError::NulByte(_))
        ));
        assert!(matches!(
            split_command_template("--arg \\"),
            Err(ExternalAppError::InvalidTemplate(_))
        ));
        assert!(matches!(
            split_command_template("--arg \"\\"),
            Err(ExternalAppError::InvalidTemplate(_))
        ));
        assert_eq!(
            split_command_template(r#"--name "a\"b\\c" --esc a\ b"#).unwrap(),
            vec!["--name", "a\"b\\c", "--esc", "a b"]
        );

        let empty_prog = ExternalAppRule::new("Bad", "", vec!["{file}".to_owned()]);
        let ctx = LaunchContext {
            file: PathBuf::from("page.png"),
            dir: None,
            book: "b".to_owned(),
            page: "p".to_owned(),
            working_dir: None,
        };
        assert!(matches!(
            empty_prog.resolve_argv(&ctx),
            Err(ExternalAppError::EmptyProgram)
        ));

        let empty_file = LaunchContext {
            file: PathBuf::new(),
            ..ctx.clone()
        };
        assert!(matches!(
            rule.resolve_argv(&empty_file),
            Err(ExternalAppError::EmptyTargetFile)
        ));

        // Explicit cleanup removes extracted file and directory cleanly.
        let long_name = format!("{}.webp", "x".repeat(200));
        let extracted = ExtractedTempFile::create(7, &long_name, b"bytes").unwrap();
        let path = extracted.path().to_path_buf();
        assert!(path.file_name().unwrap().to_string_lossy().len() <= 128);
        extracted.cleanup().unwrap();
        assert!(!path.exists());
    }

    #[test]
    fn leading_dash_protection_covers_dir_book_and_page_tokens() {
        let rule = ExternalAppRule::new(
            "Inspector",
            "/usr/bin/inspector",
            vec![
                "{file}".to_owned(),
                "{dir}".to_owned(),
                "{book}".to_owned(),
                "{page}".to_owned(),
                "--title={book}".to_owned(),
            ],
        );
        let ctx = LaunchContext {
            file: PathBuf::from("-file.png"),
            dir: Some(PathBuf::from("-dir")),
            book: "-rf".to_owned(),
            page: "--help".to_owned(),
            working_dir: None,
        };
        let resolved = rule.resolve_argv(&ctx).unwrap();
        let p = dash_prefix();
        assert_eq!(
            resolved.args,
            vec![
                OsString::from(format!("{p}-file.png")),
                OsString::from(format!("{p}-dir")),
                OsString::from(format!("{p}-rf")),
                OsString::from(format!("{p}--help")),
                OsString::from("--title=-rf"),
            ]
        );
    }

    #[cfg(unix)]
    #[test]
    fn non_utf8_unix_file_and_dir_paths_are_preserved_byte_for_byte() {
        use std::os::unix::ffi::OsStrExt as _;

        let raw_dir = OsStr::from_bytes(b"/tmp/books\xffdir");
        let raw_file = OsStr::from_bytes(b"/tmp/books\xffdir/page\xfe.png");
        let rule = ExternalAppRule::new(
            "Viewer",
            "/usr/bin/viewer",
            vec!["--dir={dir}".to_owned(), "{file}".to_owned()],
        );
        let ctx = LaunchContext {
            file: PathBuf::from(raw_file),
            dir: None,
            book: "book".to_owned(),
            page: "page".to_owned(),
            working_dir: None,
        };
        let resolved = rule.resolve_argv(&ctx).unwrap();
        let mut expected_dir_arg = b"--dir=".to_vec();
        expected_dir_arg.extend_from_slice(raw_dir.as_bytes());
        assert_eq!(resolved.args[0].as_bytes(), expected_dir_arg.as_slice());
        assert_eq!(resolved.args[1].as_bytes(), raw_file.as_bytes());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn os_launch_runner_reaps_exited_children_without_leaking_zombies() {
        let runner = OsLaunchRunner;
        let resolved = ResolvedLaunch {
            program: OsString::from("/bin/true"),
            args: Vec::new(),
            working_dir: None,
        };
        let pid = runner.launch(&resolved).unwrap().expect("spawned pid");
        let status_path = PathBuf::from(format!("/proc/{pid}/status"));
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        let mut reaped = false;
        while std::time::Instant::now() < deadline {
            match fs::read_to_string(&status_path) {
                Err(err) if err.kind() == io::ErrorKind::NotFound => {
                    reaped = true;
                    break;
                }
                Ok(_) => std::thread::sleep(Duration::from_millis(10)),
                Err(_) => {
                    reaped = true;
                    break;
                }
            }
        }
        assert!(
            reaped,
            "child pid {pid} remained as a zombie in /proc after exiting"
        );
    }
}
