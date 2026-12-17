//! Parent-side supervision. All pipe I/O is nonblocking on the caller's
//! thread. Each invocation owns its pipes and exactly one child.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, Read, Write};
use std::os::fd::AsFd;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use rustix::event::{PollFd, PollFlags, Timespec};
use rustix::fs::{OFlags, fcntl_getfl, fcntl_setfl};

use crate::{
    Book, CancelToken, Grant, Limits, LoadError, Operation, Scalar, Script, ScriptError, Setting,
    Snapshot,
};

use super::operation::WireOperation;
use super::{DIAGNOSTIC_BYTES, REQUEST_BYTES, RESPONSE_BYTES, Request, Response, decode, encode};

/// Failure to prepare source for review in the worker.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum WorkerLoadError {
    /// The script's name, source, metadata or syntax was invalid.
    #[error(transparent)]
    Load(#[from] LoadError),
    /// The worker failed, timed out or was cancelled.
    #[error(transparent)]
    Run(#[from] ScriptError),
}

/// Launcher for a trusted local `lt-script-worker` executable.
///
/// The caller supplies a path from trusted installation or developer build
/// metadata. Script source, book paths and profile configuration never select
/// the executable or its arguments.
pub struct ScriptWorker {
    executable: PathBuf,
}

type BorrowedRequest<'a> =
    Request<&'a str, &'a Option<Book>, &'a BTreeMap<String, Setting>, &'a [Scalar]>;

impl ScriptWorker {
    /// Uses an absolute executable path, with no PATH lookup.
    pub fn new(executable: impl Into<PathBuf>) -> io::Result<Self> {
        let executable = executable.into();
        if !executable.is_absolute() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "script worker needs an absolute executable path",
            ));
        }
        Ok(Self { executable })
    }

    /// Prepares source for review, compiling only inside the worker.
    /// Approving the returned script remains a separate action.
    pub fn load(
        &self,
        stem: impl Into<String>,
        source: impl Into<String>,
        time: Duration,
        cancel: &CancelToken,
    ) -> Result<Script, WorkerLoadError> {
        let deadline = Deadline::new(time, cancel)?;
        let script = Script::prepare(stem.into(), source.into())?;
        let request = BorrowedRequest::Check {
            stem: script.stem(),
            source: script.source(),
        };
        let result = match self.request(request, &deadline)? {
            Response::Checked(Ok(())) => Ok(script),
            Response::Checked(Err(message)) if message.len() <= DIAGNOSTIC_BYTES => {
                Err(LoadError::Syntax(message).into())
            }
            _ => Err(invalid_response().into()),
        };
        deadline.check()?;
        result
    }

    pub(crate) fn run(
        &self,
        script: &Script,
        grants: &BTreeSet<Grant>,
        snapshot: &Snapshot,
        args: &[Scalar],
        limits: Limits,
        cancel: &CancelToken,
    ) -> Result<Vec<Operation>, ScriptError> {
        let deadline = Deadline::new(limits.time, cancel)?;
        let request = BorrowedRequest::Run {
            stem: script.stem(),
            source: script.source(),
            digest: script.digest(),
            grants: grants.clone(),
            book: &snapshot.book,
            config: &snapshot.config.0,
            args,
            limits,
        };
        let operations = match self.request(request, &deadline)? {
            Response::Ran(Ok(operations)) if operations.len() <= limits.operations => operations,
            Response::Ran(Err(ScriptError::Runtime(message)))
                if message.len() <= DIAGNOSTIC_BYTES =>
            {
                return Err(ScriptError::Runtime(message));
            }
            Response::Ran(Err(
                error
                @ (ScriptError::TimedOut | ScriptError::OutOfMemory | ScriptError::BatchLimit),
            )) => return Err(error),
            _ => return Err(invalid_response()),
        };
        validate_operations(operations, snapshot, grants, limits.text, &deadline)
    }

    fn request(
        &self,
        request: BorrowedRequest<'_>,
        deadline: &Deadline<'_>,
    ) -> Result<Response, ScriptError> {
        let bytes = encode(request, REQUEST_BYTES);
        deadline.check()?;
        let response = exchange(
            &mut Command::new(&self.executable),
            &bytes.map_err(worker_error)?,
            deadline,
        )?;
        let result = decode(&response).map_err(worker_error);
        deadline.check()?;
        result
    }
}

fn validate_operations(
    operations: Vec<WireOperation>,
    snapshot: &Snapshot,
    grants: &BTreeSet<Grant>,
    mut text_left: usize,
    deadline: &Deadline<'_>,
) -> Result<Vec<Operation>, ScriptError> {
    let operations = operations
        .into_iter()
        .map(|operation| {
            deadline.check()?;
            let operation = operation
                .validate(&snapshot.config, grants)
                .ok_or_else(invalid_response)?;
            text_left = text_left
                .checked_sub(operation.text_bytes())
                .ok_or_else(invalid_response)?;
            Ok(operation)
        })
        .collect();
    deadline.check()?;
    operations
}

fn worker_error(error: io::Error) -> ScriptError {
    ScriptError::Worker(error.to_string())
}

fn invalid_response() -> ScriptError {
    ScriptError::Worker("invalid response".to_owned())
}

/// Short polls bound cancellation latency even when the worker never makes
/// either pipe ready. Every retry uses the original absolute deadline.
const POLL_INTERVAL: Duration = Duration::from_millis(5);

struct Deadline<'a> {
    end: Instant,
    cancel: &'a CancelToken,
}

impl<'a> Deadline<'a> {
    fn new(time: Duration, cancel: &'a CancelToken) -> Result<Self, ScriptError> {
        let end = Instant::now().checked_add(time).ok_or_else(|| {
            ScriptError::Worker("wall-time limit is not representable".to_owned())
        })?;
        let deadline = Self { end, cancel };
        deadline.check()?;
        Ok(deadline)
    }

    fn remaining(&self) -> Result<Duration, ScriptError> {
        if self.cancel.is_cancelled() {
            return Err(ScriptError::Cancelled);
        }
        let remaining = self.end.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(ScriptError::TimedOut);
        }
        Ok(remaining)
    }

    fn check(&self) -> Result<(), ScriptError> {
        self.remaining().map(|_| ())
    }

    fn poll(&self, fds: &mut [PollFd<'_>]) -> Result<(), ScriptError> {
        let slice = self.remaining()?.min(POLL_INTERVAL);
        let timeout = Timespec::try_from(slice).expect("poll interval fits timespec");
        match rustix::event::poll(fds, Some(&timeout)) {
            Ok(_) | Err(rustix::io::Errno::INTR) => Ok(()),
            Err(error) => Err(worker_error(error.into())),
        }
    }
}

struct ChildGuard(Child);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        if !matches!(self.0.try_wait(), Ok(Some(_))) {
            // A concurrent exit can race kill. wait reaps either way.
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

fn nonblocking(pipe: &impl AsFd) -> io::Result<()> {
    fcntl_setfl(pipe, fcntl_getfl(pipe)? | OFlags::NONBLOCK)?;
    Ok(())
}

fn exchange(
    command: &mut Command,
    request: &[u8],
    deadline: &Deadline<'_>,
) -> Result<Vec<u8>, ScriptError> {
    deadline.check()?;
    communicate(launch(command)?, request, deadline)
}

fn launch(command: &mut Command) -> Result<ChildGuard, ScriptError> {
    command
        .env_clear()
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    // Instrumented workers write their profiles alongside the host's.
    #[cfg(coverage)]
    if let Some(profile) = std::env::var_os("LLVM_PROFILE_FILE") {
        command.env("LLVM_PROFILE_FILE", profile);
    }
    Ok(ChildGuard(command.spawn().map_err(worker_error)?))
}

fn communicate(
    mut child: ChildGuard,
    request: &[u8],
    deadline: &Deadline<'_>,
) -> Result<Vec<u8>, ScriptError> {
    let mut input = child.0.stdin.take().expect("spawn requested stdin");
    let mut output = child.0.stdout.take().expect("spawn requested stdout");
    nonblocking(&input).map_err(worker_error)?;
    nonblocking(&output).map_err(worker_error)?;

    // The response starts only after request EOF. A peer that violates this
    // ordering can fill its pipes, but neither direction blocks the parent.
    let sent = send(&mut input, request, deadline)?;
    drop(input);
    let response = receive(&mut output, deadline)?;
    loop {
        deadline.check()?;
        if let Some(status) = child.0.try_wait().map_err(worker_error)? {
            #[cfg(target_os = "linux")]
            if status.code() == Some(i32::from(super::linux::STARTUP_REFUSED)) {
                return Err(ScriptError::Worker(
                    "could not install Linux confinement or resource limits".to_owned(),
                ));
            }
            if !status.success() {
                return Err(ScriptError::Worker(format!("process exited with {status}")));
            }
            if !sent {
                return Err(ScriptError::Worker("request pipe closed".to_owned()));
            }
            deadline.check()?;
            return Ok(response);
        }
        deadline.poll(&mut [])?;
    }
}

fn send(
    pipe: &mut (impl AsFd + Write),
    mut bytes: &[u8],
    deadline: &Deadline<'_>,
) -> Result<bool, ScriptError> {
    while !bytes.is_empty() {
        deadline.check()?;
        match pipe.write(bytes) {
            Ok(0) => return Err(ScriptError::Worker("request pipe closed".to_owned())),
            Ok(written) => bytes = &bytes[written..],
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                deadline.poll(&mut [PollFd::new(pipe, PollFlags::OUT)])?;
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            // A startup refusal can close stdin before a complete write. Read
            // the exit status so this race still reports the startup failure.
            #[cfg(target_os = "linux")]
            Err(error) if error.kind() == io::ErrorKind::BrokenPipe => return Ok(false),
            Err(error) => return Err(worker_error(error)),
        }
    }
    Ok(true)
}

fn receive(pipe: &mut (impl AsFd + Read), deadline: &Deadline<'_>) -> Result<Vec<u8>, ScriptError> {
    let mut response = Vec::new();
    let mut buffer = [0; 8192];
    loop {
        deadline.check()?;
        let cap = buffer.len().min(RESPONSE_BYTES - response.len() + 1);
        match pipe.read(&mut buffer[..cap]) {
            Ok(0) => return Ok(response),
            Ok(read) => {
                if read > RESPONSE_BYTES - response.len() {
                    return Err(ScriptError::Worker(
                        "response exceeds byte limit".to_owned(),
                    ));
                }
                response.extend_from_slice(&buffer[..read]);
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                deadline.poll(&mut [PollFd::new(pipe, PollFlags::IN)])?;
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(worker_error(error)),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use rustix::process::{Pid, WaitOptions, test_kill_process, waitpid};

    use super::*;

    const TEST_TIMEOUT: Duration = Duration::from_millis(250);
    const TEST_WATCHDOG: Duration = Duration::from_secs(5);
    const DRAIN_REQUEST: &str = "while IFS= read -r line; do :; done;";

    fn peer(body: &str) -> (ChildGuard, Pid) {
        let child = launch(Command::new("/bin/sh").args(["-c", body])).unwrap();
        let pid = Pid::from_child(&child.0);
        (child, pid)
    }

    fn assert_reaped(pid: Pid) {
        assert!(matches!(
            waitpid(Some(pid), WaitOptions::NOHANG),
            Err(rustix::io::Errno::CHILD)
        ));
        assert_eq!(test_kill_process(pid), Err(rustix::io::Errno::SRCH));
    }

    #[test]
    fn relative_executable_paths_are_refused() {
        assert!(matches!(
            ScriptWorker::new("lt-script-worker"),
            Err(error) if error.kind() == io::ErrorKind::InvalidInput
        ));
    }

    #[test]
    fn deadline_covers_stalled_input_partial_output_and_exit() {
        for (body, request) in [
            ("exec /bin/sleep 30".to_owned(), vec![b'x'; 2 << 20]),
            (
                format!("{DRAIN_REQUEST} printf '{{'; exec /bin/sleep 30"),
                vec![b'x'],
            ),
            (
                format!("{DRAIN_REQUEST} printf '{{}}'; exec 1>&-; exec /bin/sleep 30"),
                vec![b'x'],
            ),
        ] {
            let (child, pid) = peer(&body);
            let cancel = CancelToken::new();
            let deadline = Deadline::new(TEST_TIMEOUT, &cancel).unwrap();
            let start = Instant::now();
            assert_eq!(
                communicate(child, &request, &deadline),
                Err(ScriptError::TimedOut)
            );
            assert!(start.elapsed() < TEST_WATCHDOG);
            assert_reaped(pid);
        }
    }

    #[test]
    fn cancellation_discards_a_complete_response_from_a_still_running_peer() {
        let (child, pid) = peer(&format!(
            "{DRAIN_REQUEST} printf '%s' '{{\"version\":1,\"body\":{{\"Ran\":{{\"Ok\":[{{\"Toast\":\"pending\"}}]}}}}}}'; exec 1>&-; exec /bin/sleep 30"
        ));
        let cancel = CancelToken::new();
        let deadline = Deadline::new(TEST_WATCHDOG, &cancel).unwrap();
        let start = Instant::now();
        std::thread::scope(|scope| {
            scope.spawn(|| {
                std::thread::sleep(Duration::from_millis(60));
                cancel.cancel();
            });
            assert_eq!(
                communicate(child, b"request", &deadline),
                Err(ScriptError::Cancelled)
            );
        });
        assert!(start.elapsed() < TEST_WATCHDOG);
        assert_reaped(pid);
    }

    #[test]
    fn nonzero_exit_and_oversized_output_are_worker_failures() {
        let cancel = CancelToken::new();
        for (body, reason) in [
            (
                format!("{DRAIN_REQUEST} printf '{{}}'; exit 7"),
                "process exited",
            ),
            (
                format!(
                    "{DRAIN_REQUEST} i=0; while [ \"$i\" -lt 1536 ]; do printf '%0512d' 0; i=$((i + 1)); done"
                ),
                "response exceeds byte limit",
            ),
        ] {
            let (child, pid) = peer(&body);
            let deadline = Deadline::new(TEST_WATCHDOG, &cancel).unwrap();
            assert!(matches!(
                communicate(child, b"request", &deadline),
                Err(ScriptError::Worker(message)) if message.contains(reason)
            ));
            assert_reaped(pid);
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_successful_exit_does_not_excuse_an_incomplete_request() {
        let (child, pid) = peer("exec 0<&-; printf '%s' '{}'");
        let cancel = CancelToken::new();
        let deadline = Deadline::new(TEST_WATCHDOG, &cancel).unwrap();
        assert!(matches!(
            communicate(child, &vec![b'x'; 2 << 20], &deadline),
            Err(ScriptError::Worker(message)) if message == "request pipe closed"
        ));
        assert_reaped(pid);
    }

    #[test]
    fn invalid_effects_discard_the_whole_response() {
        let cancel = CancelToken::new();
        let deadline = Deadline::new(TEST_WATCHDOG, &cancel).unwrap();
        let snapshot = Snapshot {
            config: Arc::new(
                [(
                    "View.Mode".to_owned(),
                    Setting::Enum {
                        value: "Old",
                        members: &["Old", "New"],
                    },
                )]
                .into_iter()
                .collect(),
            ),
            ..Snapshot::default()
        };
        let grants = BTreeSet::from([Grant::Config, Grant::Command]);
        for invalid in [
            r#"{"Toast":"unapproved"}"#,
            r#"{"SetConfig":{"path":"View.Missing","value":{"Text":"New"}}}"#,
            r#"{"SetConfig":{"path":"View.Mode","value":{"Bool":true}}}"#,
            r#"{"SetConfig":{"path":"View.Mode","value":{"Text":"Unknown"}}}"#,
            r#"{"Execute":{"id":"no.such.command","argument":null}}"#,
            r#"{"Execute":{"id":"page.next","argument":null}}"#,
            r#"{"Execute":{"id":"page.next","argument":{"Rotate":{"degrees":1,"stretch":true}}}}"#,
            r#"{"Execute":{"id":"page.jump","argument":{"PageNumber":0}}}"#,
            r#"{"Execute":{"id":"view.pan","argument":{"Pan":{"direction":"Left","fraction":2.0,"allow_cross_scroll":true}}}}"#,
            r#"{"Execute":{"id":"effect.profile.set","argument":{"EffectProfile":123}}}"#,
        ] {
            let operations = serde_json::from_str(&format!(
                r#"[{{"SetConfig":{{"path":"View.Mode","value":{{"Text":"New"}}}}}},{invalid}]"#
            ))
            .unwrap();
            assert_eq!(
                validate_operations(operations, &snapshot, &grants, 42, &deadline),
                Err(invalid_response()),
                "{invalid}"
            );
        }
        assert_eq!(
            validate_operations(
                vec![WireOperation::Message("five!".to_owned())],
                &snapshot,
                &BTreeSet::from([Grant::Message]),
                4,
                &deadline
            ),
            Err(invalid_response())
        );
    }

    #[test]
    fn validate_operations_enforces_numeric_setting_rules() {
        use crate::{IntegerRule, NumberRule};

        let cancel = CancelToken::new();
        let deadline = Deadline::new(TEST_WATCHDOG, &cancel).unwrap();
        let snapshot = Snapshot {
            config: Arc::new(
                [
                    (
                        "Archive.Media.Volume".to_owned(),
                        Setting::number_with(0.5, NumberRule::NEEVIEW_ROUND),
                    ),
                    (
                        "SlideShow.SlideShowInterval".to_owned(),
                        Setting::number_with(
                            5.0,
                            NumberRule::NEEVIEW_ROUND.with_bounds(0.1, 30.0).unwrap(),
                        ),
                    ),
                    ("Plain.Number".to_owned(), Setting::number(1.0)),
                    (
                        "System.SearchHistorySize".to_owned(),
                        Setting::integer_with(8, IntegerRule::NONE.with_bounds(0, 100).unwrap()),
                    ),
                    ("View.IsBaseScaleEnabled".to_owned(), Setting::Bool(false)),
                ]
                .into_iter()
                .collect(),
            ),
            ..Snapshot::default()
        };
        let grants = BTreeSet::from([Grant::Config]);

        // Valid normalized effects pass validation.
        let valid: Vec<WireOperation> = serde_json::from_str(
            r#"[
                {"SetConfig":{"path":"Archive.Media.Volume","value":{"Number":0.6}}},
                {"SetConfig":{"path":"SlideShow.SlideShowInterval","value":{"Number":0.1}}},
                {"SetConfig":{"path":"SlideShow.SlideShowInterval","value":{"Number":0.6}}},
                {"SetConfig":{"path":"Plain.Number","value":{"Number":5e-324}}},
                {"SetConfig":{"path":"System.SearchHistorySize","value":{"Integer":0}}},
                {"SetConfig":{"path":"System.SearchHistorySize","value":{"Integer":100}}},
                {"SetConfig":{"path":"View.IsBaseScaleEnabled","value":{"Bool":true}}}
            ]"#,
        )
        .unwrap();
        let validated = validate_operations(valid, &snapshot, &grants, 64, &deadline).unwrap();
        assert_eq!(validated.len(), 7);

        // Unrounded, out-of-bounds, -0.0, subnormal-when-rounded, and wrong-type effects are rejected.
        for invalid in [
            r#"{"SetConfig":{"path":"Archive.Media.Volume","value":{"Number":0.6000000000000001}}}"#,
            r#"{"SetConfig":{"path":"Archive.Media.Volume","value":{"Number":5e-324}}}"#,
            r#"{"SetConfig":{"path":"SlideShow.SlideShowInterval","value":{"Number":0.6000000000000001}}}"#,
            r#"{"SetConfig":{"path":"SlideShow.SlideShowInterval","value":{"Number":0.05}}}"#,
            r#"{"SetConfig":{"path":"SlideShow.SlideShowInterval","value":{"Number":30.1}}}"#,
            r#"{"SetConfig":{"path":"SlideShow.SlideShowInterval","value":{"Number":-0.0}}}"#,
            r#"{"SetConfig":{"path":"SlideShow.SlideShowInterval","value":{"Integer":1}}}"#,
            r#"{"SetConfig":{"path":"Plain.Number","value":{"Number":-0.0}}}"#,
            r#"{"SetConfig":{"path":"System.SearchHistorySize","value":{"Integer":-1}}}"#,
            r#"{"SetConfig":{"path":"System.SearchHistorySize","value":{"Integer":101}}}"#,
            r#"{"SetConfig":{"path":"System.SearchHistorySize","value":{"Number":1.0}}}"#,
        ] {
            let operations: Vec<WireOperation> =
                serde_json::from_str(&format!("[{invalid}]")).unwrap();
            assert_eq!(
                validate_operations(operations, &snapshot, &grants, 64, &deadline),
                Err(invalid_response()),
                "{invalid}"
            );
        }
    }

    #[test]
    fn oversized_snapshot_is_refused_before_spawn() {
        let worker = ScriptWorker::new("/no/worker").unwrap();
        let script = Script::new("Read", "").unwrap();
        let snapshot = Snapshot {
            config: Arc::new(
                [(
                    "Large.Value".into(),
                    Setting::Text("x".repeat(REQUEST_BYTES)),
                )]
                .into_iter()
                .collect(),
            ),
            ..Snapshot::default()
        };
        assert!(matches!(
            worker.run(&script, &BTreeSet::new(), &snapshot, &[],
                Limits { time: TEST_WATCHDOG, ..Limits::default() }, &CancelToken::new()),
            Err(ScriptError::Worker(message)) if message.contains("frame exceeds byte limit")
        ));
    }
}
