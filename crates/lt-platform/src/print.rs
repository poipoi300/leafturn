//! Cross-platform OS print dispatch without shell invocation.
//!
//! Print jobs are rendered to PNG or PDF payloads by `lt-raster::print` and
//! submitted here through platform adapters. On Linux/CUPS and macOS, jobs
//! invoke `lp` or `lpr` directly via [`std::process::Command::new`] with `--`
//! argument termination so file paths can never be parsed as flags or shell
//! commands. Tests use [`MockPrintBackend`] or an injected [`CommandRunner`]
//! so real printers are never touched.

use std::{
    ffi::OsString,
    fs::{self, OpenOptions},
    io::{self, Write as _},
    path::{Path, PathBuf},
    process::Command,
    sync::Mutex,
};

use crate::profile::Os;

/// Maximum copies accepted in one print job.
pub const MAX_COPIES: u16 = 999;

/// Payload format submitted to the OS print system.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PrintDocumentFormat {
    /// Single- or multi-page PDF document.
    Pdf,
    /// Raster PNG sheet.
    Png,
}

impl PrintDocumentFormat {
    /// Lowercase file extension for staged spool files.
    #[must_use]
    pub const fn extension(self) -> &'static str {
        match self {
            Self::Pdf => "pdf",
            Self::Png => "png",
        }
    }
}

/// Sheet orientation communicated to the print spooler.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PrintJobOrientation {
    /// Upright sheet (IPP `orientation-requested=3`).
    #[default]
    Portrait,
    /// Wide sheet (IPP `orientation-requested=4`).
    Landscape,
}

impl PrintJobOrientation {
    /// IPP `orientation-requested` integer value (RFC 8011 §4.2.10).
    #[must_use]
    pub const fn ipp_code(self) -> &'static str {
        match self {
            Self::Portrait => "3",
            Self::Landscape => "4",
        }
    }
}

/// Which CUPS command-line client to invoke on Unix systems.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CupsTool {
    /// System V `lp` client (default on Linux and macOS CUPS).
    #[default]
    Lp,
    /// Berkeley `lpr` client.
    Lpr,
}

impl CupsTool {
    /// Executable name passed directly to [`Command::new`].
    #[must_use]
    pub const fn program(self) -> &'static str {
        match self {
            Self::Lp => "lp",
            Self::Lpr => "lpr",
        }
    }
}

/// Self-contained print job handed to a [`PrintBackend`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrintJobRequest {
    /// Human-readable job title shown in the spooler queue.
    pub title: String,
    /// Target printer queue name, or `None` for the OS default printer.
    pub printer: Option<String>,
    /// Number of copies (`1..=999`).
    pub copies: u16,
    /// Sheet orientation.
    pub orientation: PrintJobOrientation,
    /// Optional IPP media keyword (e.g. `"iso_a4_210x297mm"`).
    pub media: Option<String>,
    /// Payload encoding.
    pub format: PrintDocumentFormat,
    /// Encoded PDF or PNG bytes.
    pub payload: Vec<u8>,
}

/// Cross-platform descriptor of how an OS target submits print jobs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PrintPlatformDescriptor {
    /// Target operating system.
    pub os: Os,
    /// Native print subsystem name.
    pub subsystem: &'static str,
    /// Default payload format preferred by the subsystem.
    pub preferred_format: PrintDocumentFormat,
    /// Direct CLI tool when command dispatch is used (`None` for native API).
    pub direct_program: Option<&'static str>,
    /// Always `false`: Leafturn never dispatches print jobs through a shell.
    pub uses_shell: bool,
}

impl PrintPlatformDescriptor {
    /// Returns the print adapter descriptor for `os`.
    #[must_use]
    pub const fn for_os(os: Os) -> Self {
        match os {
            Os::Linux => Self {
                os,
                subsystem: "CUPS (lp/lpr)",
                preferred_format: PrintDocumentFormat::Pdf,
                direct_program: Some("lp"),
                uses_shell: false,
            },
            Os::MacOs => Self {
                os,
                subsystem: "CUPS / macOS PrintKit",
                preferred_format: PrintDocumentFormat::Pdf,
                direct_program: Some("lp"),
                uses_shell: false,
            },
            Os::Windows => Self {
                os,
                subsystem: "Win32 Print Spooler",
                preferred_format: PrintDocumentFormat::Pdf,
                direct_program: None,
                uses_shell: false,
            },
        }
    }
}

/// Exact non-shell executable and `argv` prepared for one print job.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrintCommandPlan {
    /// Executable name (never a shell).
    pub program: String,
    /// Argument vector ending with `["--", <payload_path>]`.
    pub args: Vec<OsString>,
    /// Path to the staged payload file passed after `--`.
    pub payload_path: PathBuf,
}

/// Receipt returned after a print backend accepts a job.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrintReceipt {
    /// Backend subsystem identifier.
    pub backend: String,
    /// Spooler output or synthetic job ID when available.
    pub job_id: Option<String>,
}

/// Why print submission failed.
#[derive(Debug, thiserror::Error)]
pub enum PrintError {
    /// One of the print job parameters is invalid or unsafe.
    #[error("invalid print request: {0}")]
    InvalidRequest(&'static str),
    /// The target platform requires a native spooler backend not available here.
    #[error("print dispatch unsupported on {0:?}: {1}")]
    UnsupportedPlatform(Os, &'static str),
    /// Spooler executable returned a non-zero exit status.
    #[error("print command {program:?} exited with status {status:?}: {stderr}")]
    CommandFailed {
        /// Invoked executable name.
        program: String,
        /// Exit code when terminated normally.
        status: Option<i32>,
        /// Captured standard error output.
        stderr: String,
    },
    /// Filesystem or process spawn IO failed.
    #[error("print IO error: {0}")]
    Io(#[from] io::Error),
}

/// Validates a print request and returns a sanitised job title.
///
/// # Errors
///
/// Fails with [`PrintError::InvalidRequest`] on empty payloads, out-of-range
/// copy counts, NUL/control characters, or flag-prefixed printer/media names.
pub fn validate_print_request(request: &PrintJobRequest) -> Result<String, PrintError> {
    if request.payload.is_empty() {
        return Err(PrintError::InvalidRequest("print payload is empty"));
    }
    if request.copies == 0 || request.copies > MAX_COPIES {
        return Err(PrintError::InvalidRequest(
            "copies must be between 1 and 999",
        ));
    }
    if request.title.contains('\0') {
        return Err(PrintError::InvalidRequest("job title contains a NUL byte"));
    }
    if let Some(printer) = &request.printer
        && (printer.is_empty()
            || printer.starts_with('-')
            || printer.chars().any(|c| c == '\0' || c.is_control()))
    {
        return Err(PrintError::InvalidRequest(
            "printer name must be non-empty, must not start with '-', and must not contain control characters",
        ));
    }
    if let Some(media) = &request.media
        && (media.is_empty()
            || media.starts_with('-')
            || !media
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.')))
    {
        return Err(PrintError::InvalidRequest(
            "media name must be a safe IPP media keyword",
        ));
    }
    let clean_title: String = request
        .title
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let trimmed = clean_title.trim();
    Ok(if trimmed.is_empty() {
        "Leafturn".to_owned()
    } else {
        trimmed.to_owned()
    })
}

/// Builds a direct, non-shell CUPS `lp` or `lpr` invocation with `--` before
/// `payload_path`.
///
/// # Errors
///
/// Returns [`PrintError::InvalidRequest`] if the request or payload path fails
/// validation.
pub fn build_cups_command(
    tool: CupsTool,
    request: &PrintJobRequest,
    payload_path: &Path,
) -> Result<PrintCommandPlan, PrintError> {
    let title = validate_print_request(request)?;
    if payload_path.as_os_str().is_empty() || payload_path.to_string_lossy().contains('\0') {
        return Err(PrintError::InvalidRequest(
            "payload path must be non-empty and contain no NUL bytes",
        ));
    }

    let mut args: Vec<OsString> = Vec::with_capacity(12);
    match tool {
        CupsTool::Lp => {
            args.push("-t".into());
            args.push(title.into());
            args.push("-n".into());
            args.push(request.copies.to_string().into());
            if let Some(printer) = &request.printer {
                args.push("-d".into());
                args.push(printer.into());
            }
        }
        CupsTool::Lpr => {
            args.push("-T".into());
            args.push(title.into());
            args.push("-#".into());
            args.push(request.copies.to_string().into());
            if let Some(printer) = &request.printer {
                args.push("-P".into());
                args.push(printer.into());
            }
        }
    }
    args.push("-o".into());
    args.push(format!("orientation-requested={}", request.orientation.ipp_code()).into());
    if let Some(media) = &request.media {
        args.push("-o".into());
        args.push(format!("media={media}").into());
    }
    // Always terminate options with `--` so the file path can never be treated as a flag.
    args.push("--".into());
    args.push(payload_path.as_os_str().to_os_string());

    Ok(PrintCommandPlan {
        program: tool.program().to_owned(),
        args,
        payload_path: payload_path.to_path_buf(),
    })
}

/// Outcome of running a print command via [`CommandRunner`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommandOutcome {
    /// Exit code if terminated normally.
    pub status: Option<i32>,
    /// Captured standard output.
    pub stdout: String,
    /// Captured standard error.
    pub stderr: String,
}

impl CommandOutcome {
    /// Whether the command exited with status 0.
    #[must_use]
    pub const fn success(&self) -> bool {
        matches!(self.status, Some(0))
    }
}

/// Abstraction over process execution so tests verify staging and exact `argv`
/// without invoking a real printer.
pub trait CommandRunner: Send + Sync {
    /// Executes `program` directly with `args` (never through a shell).
    ///
    /// # Errors
    ///
    /// Returns [`PrintError::Io`] if spawning fails.
    fn run(&self, program: &str, args: &[OsString]) -> Result<CommandOutcome, PrintError>;
}

/// Production runner executing commands directly via [`Command::new`].
#[derive(Clone, Copy, Debug, Default)]
pub struct OsCommandRunner;

impl CommandRunner for OsCommandRunner {
    fn run(&self, program: &str, args: &[OsString]) -> Result<CommandOutcome, PrintError> {
        let output = Command::new(program).args(args).output()?;
        Ok(CommandOutcome {
            status: output.status.code(),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        })
    }
}

/// Abstract print submission backend.
pub trait PrintBackend: Send + Sync {
    /// Submits a rendered print job to the target print subsystem.
    ///
    /// # Errors
    ///
    /// Fails if validation, staging, or OS dispatch fails.
    fn submit(&self, request: &PrintJobRequest) -> Result<PrintReceipt, PrintError>;
}

/// Print backend that stages the payload in a private `0o700` temp directory
/// and dispatches it via a direct CUPS command (`lp` or `lpr`).
#[derive(Debug)]
pub struct SpoolCommandPrintBackend<R = OsCommandRunner> {
    tool: CupsTool,
    os: Os,
    runner: R,
}

impl SpoolCommandPrintBackend<OsCommandRunner> {
    /// Creates a production backend for the current OS using CUPS `lp`.
    #[must_use]
    pub const fn native() -> Self {
        Self {
            tool: CupsTool::Lp,
            os: Os::current(),
            runner: OsCommandRunner,
        }
    }
}

impl<R: CommandRunner> SpoolCommandPrintBackend<R> {
    /// Creates a backend with an explicit CUPS tool, target OS, and runner.
    #[must_use]
    pub const fn with_runner(tool: CupsTool, os: Os, runner: R) -> Self {
        Self { tool, os, runner }
    }
}

impl<R: CommandRunner> PrintBackend for SpoolCommandPrintBackend<R> {
    fn submit(&self, request: &PrintJobRequest) -> Result<PrintReceipt, PrintError> {
        if self.os == Os::Windows {
            return Err(PrintError::UnsupportedPlatform(
                self.os,
                "CUPS command backend is for Linux and macOS; use the Win32 spooler backend on Windows",
            ));
        }
        let _ = validate_print_request(request)?;
        let staged = StagedPrintFile::create(&request.payload, request.format)?;
        let plan = build_cups_command(self.tool, request, staged.path())?;
        let outcome = self.runner.run(&plan.program, &plan.args)?;
        if !outcome.success() {
            return Err(PrintError::CommandFailed {
                program: plan.program,
                status: outcome.status,
                stderr: outcome.stderr,
            });
        }
        let job_id = outcome
            .stdout
            .lines()
            .next()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .map(ToOwned::to_owned);
        Ok(PrintReceipt {
            backend: format!("cups-{}", plan.program),
            job_id,
        })
    }
}

/// Record stored by [`MockPrintBackend`] for each submitted job.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecordedPrintJob {
    /// The submitted request.
    pub request: PrintJobRequest,
    /// The exact CUPS command plan that would be executed.
    pub command_plan: PrintCommandPlan,
}

/// In-memory print backend for tests that never touches a real printer.
#[derive(Debug, Default)]
pub struct MockPrintBackend {
    jobs: Mutex<Vec<RecordedPrintJob>>,
}

impl MockPrintBackend {
    /// Creates an empty recording backend.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Snapshot of all submitted jobs in order.
    ///
    /// # Panics
    ///
    /// Panics only if the internal mutex is poisoned.
    #[must_use]
    pub fn recorded(&self) -> Vec<RecordedPrintJob> {
        self.jobs.lock().expect("mock print mutex").clone()
    }
}

impl PrintBackend for MockPrintBackend {
    fn submit(&self, request: &PrintJobRequest) -> Result<PrintReceipt, PrintError> {
        let synthetic_path = PathBuf::from(format!("mock-job.{}", request.format.extension()));
        let command_plan = build_cups_command(CupsTool::Lp, request, &synthetic_path)?;
        let mut jobs = self.jobs.lock().expect("mock print mutex");
        let id = jobs.len() + 1;
        jobs.push(RecordedPrintJob {
            request: request.clone(),
            command_plan,
        });
        Ok(PrintReceipt {
            backend: "mock".to_owned(),
            job_id: Some(format!("mock-{id}")),
        })
    }
}

struct StagedPrintFile {
    dir: PathBuf,
    file: PathBuf,
}

impl StagedPrintFile {
    fn create(payload: &[u8], format: PrintDocumentFormat) -> Result<Self, PrintError> {
        let mut random = [0u8; 16];
        getrandom::fill(&mut random)
            .map_err(|err| PrintError::Io(io::Error::other(format!("getrandom failed: {err}"))))?;
        let hex = encode_hex(&random);
        let dir = std::env::temp_dir().join(format!("leafturn-print-{hex}"));

        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt as _;
            builder.mode(0o700);
        }
        builder.create(&dir)?;

        let file = dir.join(format!("sheet.{}", format.extension()));
        let guard = Self {
            dir,
            file: file.clone(),
        };
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.mode(0o600);
        }
        let mut handle = options.open(&file)?;
        handle.write_all(payload)?;
        handle.sync_all()?;
        Ok(guard)
    }

    fn path(&self) -> &Path {
        &self.file
    }
}

impl Drop for StagedPrintFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.file);
        let _ = fs::remove_dir(&self.dir);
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
    use std::sync::Arc;

    use super::*;

    fn sample_request() -> PrintJobRequest {
        PrintJobRequest {
            title: "Chapter 1 - Page 3".to_owned(),
            printer: Some("Office_Laser".to_owned()),
            copies: 2,
            orientation: PrintJobOrientation::Landscape,
            media: Some("iso_a4_210x297mm".to_owned()),
            format: PrintDocumentFormat::Pdf,
            payload: b"%PDF-1.4\n%%EOF\n".to_vec(),
        }
    }

    #[test]
    fn cups_lp_and_lpr_commands_terminate_options_with_double_dash_and_never_use_a_shell() {
        let request = sample_request();
        let weird_path = Path::new("/tmp/-rf; touch /tmp/pwn $(id)/sheet.pdf");
        let lp = build_cups_command(CupsTool::Lp, &request, weird_path).unwrap();
        assert_eq!(lp.program, "lp");
        let args: Vec<String> = lp
            .args
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            args,
            vec![
                "-t",
                "Chapter 1 - Page 3",
                "-n",
                "2",
                "-d",
                "Office_Laser",
                "-o",
                "orientation-requested=4",
                "-o",
                "media=iso_a4_210x297mm",
                "--",
                "/tmp/-rf; touch /tmp/pwn $(id)/sheet.pdf",
            ]
        );

        let lpr = build_cups_command(CupsTool::Lpr, &request, weird_path).unwrap();
        assert_eq!(lpr.program, "lpr");
        assert!(
            lpr.args
                .windows(2)
                .any(|w| { w[0] == "--" && w[1] == weird_path.as_os_str() })
        );
    }

    #[test]
    fn spool_backend_stages_with_private_permissions_invokes_runner_and_cleans_up() {
        struct CapturedCall {
            program: String,
            args: Vec<OsString>,
            bytes: Vec<u8>,
            dir_mode: Option<u32>,
        }

        #[derive(Default)]
        struct CaptureRunner {
            seen: Mutex<Vec<CapturedCall>>,
        }

        impl CommandRunner for Arc<CaptureRunner> {
            fn run(&self, program: &str, args: &[OsString]) -> Result<CommandOutcome, PrintError> {
                let path = PathBuf::from(args.last().unwrap());
                let bytes = fs::read(&path).unwrap();
                #[cfg(unix)]
                let dir_mode = {
                    use std::os::unix::fs::PermissionsExt as _;
                    let parent = path.parent().unwrap();
                    Some(fs::metadata(parent).unwrap().permissions().mode() & 0o777)
                };
                #[cfg(not(unix))]
                let dir_mode = None;
                self.seen.lock().unwrap().push(CapturedCall {
                    program: program.to_owned(),
                    args: args.to_vec(),
                    bytes,
                    dir_mode,
                });
                Ok(CommandOutcome {
                    status: Some(0),
                    stdout: "request id is Office_Laser-42 (1 file(s))\n".to_owned(),
                    stderr: String::new(),
                })
            }
        }

        let runner = Arc::new(CaptureRunner::default());
        let backend =
            SpoolCommandPrintBackend::with_runner(CupsTool::Lp, Os::Linux, Arc::clone(&runner));
        let req = sample_request();
        let receipt = backend.submit(&req).unwrap();
        assert_eq!(receipt.backend, "cups-lp");
        assert_eq!(
            receipt.job_id.as_deref(),
            Some("request id is Office_Laser-42 (1 file(s))")
        );

        let captured = runner.seen.lock().unwrap();
        assert_eq!(captured.len(), 1);
        assert_eq!(captured[0].program, "lp");
        assert_eq!(captured[0].bytes, req.payload);
        #[cfg(unix)]
        assert_eq!(captured[0].dir_mode, Some(0o700));

        // Staged file and temp directory were cleaned up on return.
        let staged_path = PathBuf::from(captured[0].args.last().unwrap());
        assert!(!staged_path.exists());
        assert!(!staged_path.parent().unwrap().exists());
    }

    #[test]
    fn mock_backend_and_platform_descriptors_cover_all_targets() {
        let mock = MockPrintBackend::new();
        let receipt = mock.submit(&sample_request()).unwrap();
        assert_eq!(receipt.backend, "mock");
        assert_eq!(receipt.job_id.as_deref(), Some("mock-1"));
        assert_eq!(mock.recorded().len(), 1);

        for os in [Os::Linux, Os::MacOs, Os::Windows] {
            let desc = PrintPlatformDescriptor::for_os(os);
            assert!(!desc.uses_shell);
            assert!(!desc.subsystem.is_empty());
        }
    }

    #[test]
    fn unsafe_print_inputs_are_refused() {
        let mut req = sample_request();
        req.printer = Some("-evil".to_owned());
        assert!(matches!(
            validate_print_request(&req),
            Err(PrintError::InvalidRequest(_))
        ));

        let mut req = sample_request();
        req.media = Some("a4;rm -rf /".to_owned());
        assert!(matches!(
            validate_print_request(&req),
            Err(PrintError::InvalidRequest(_))
        ));

        let mut req = sample_request();
        req.copies = 0;
        assert!(matches!(
            validate_print_request(&req),
            Err(PrintError::InvalidRequest(_))
        ));

        let mut req = sample_request();
        req.payload.clear();
        assert!(matches!(
            validate_print_request(&req),
            Err(PrintError::InvalidRequest(_))
        ));

        let mut req = sample_request();
        req.title = "bad\0title".to_owned();
        assert!(matches!(
            validate_print_request(&req),
            Err(PrintError::InvalidRequest(_))
        ));

        let mut blank_title = sample_request();
        blank_title.title = "  \n\t ".to_owned();
        blank_title.format = PrintDocumentFormat::Png;
        blank_title.orientation = PrintJobOrientation::Portrait;
        assert_eq!(validate_print_request(&blank_title).unwrap(), "Leafturn");
        assert_eq!(blank_title.format.extension(), "png");
        assert_eq!(blank_title.orientation.ipp_code(), "3");

        assert!(matches!(
            build_cups_command(CupsTool::Lp, &blank_title, Path::new("")),
            Err(PrintError::InvalidRequest(_))
        ));
    }

    #[test]
    fn spool_backend_reports_windows_unsupported_and_nonzero_exit() {
        struct FailRunner;
        impl CommandRunner for FailRunner {
            fn run(
                &self,
                _program: &str,
                _args: &[OsString],
            ) -> Result<CommandOutcome, PrintError> {
                Ok(CommandOutcome {
                    status: Some(1),
                    stdout: String::new(),
                    stderr: "printer offline".to_owned(),
                })
            }
        }

        let win = SpoolCommandPrintBackend::with_runner(CupsTool::Lp, Os::Windows, FailRunner);
        assert!(matches!(
            win.submit(&sample_request()),
            Err(PrintError::UnsupportedPlatform(Os::Windows, _))
        ));

        let failing = SpoolCommandPrintBackend::with_runner(CupsTool::Lpr, Os::MacOs, FailRunner);
        let err = failing.submit(&sample_request()).unwrap_err();
        assert!(matches!(
            err,
            PrintError::CommandFailed {
                status: Some(1),
                ..
            }
        ));
        assert!(err.to_string().contains("printer offline"));
    }
}
