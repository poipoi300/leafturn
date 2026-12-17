//! One-shot Luau worker protocol and entry point.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, Read, Write};
use std::process::ExitCode;

use serde::{Deserialize, Serialize};

use crate::runtime::{self, RunConfig};
use crate::snapshot::OwnedSetting;
use crate::{Book, CancelToken, Grant, Limits, Scalar, Script, ScriptError};

#[cfg(target_os = "linux")]
mod linux;
mod operation;
#[cfg(unix)]
mod supervisor;

#[cfg(unix)]
pub use supervisor::{ScriptWorker, WorkerLoadError};

use operation::WireOperation;

const REQUEST_BYTES: usize = 8 << 20;
const RESPONSE_BYTES: usize = 512 << 10;
const DIAGNOSTIC_BYTES: usize = 4 << 10;
const VERSION: u32 = 1;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Frame<T> {
    version: u32,
    body: T,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
enum Request<S, B, C, A> {
    Check {
        stem: S,
        source: S,
    },
    Run {
        stem: S,
        source: S,
        digest: [u8; 32],
        grants: BTreeSet<Grant>,
        book: B,
        config: C,
        args: A,
        limits: Limits,
    },
}

type OwnedRequest = Request<String, Option<Book>, BTreeMap<String, OwnedSetting>, Vec<Scalar>>;

#[derive(Serialize, Deserialize)]
enum Response {
    Checked(Result<(), String>),
    Ran(Result<Vec<WireOperation>, ScriptError>),
}

fn protocol_error(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn diagnostic(mut text: String) -> String {
    text.truncate(text.floor_char_boundary(DIAGNOSTIC_BYTES));
    text
}

fn encode(body: impl Serialize, max: usize) -> io::Result<Vec<u8>> {
    struct Bounded {
        bytes: Vec<u8>,
        max: usize,
    }

    impl Write for Bounded {
        fn write(&mut self, input: &[u8]) -> io::Result<usize> {
            if input.len() > self.max - self.bytes.len() {
                return Err(protocol_error("frame exceeds byte limit"));
            }
            self.bytes.extend_from_slice(input);
            Ok(input.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    let mut output = Bounded {
        bytes: Vec::new(),
        max,
    };
    serde_json::to_writer(
        &mut output,
        &Frame {
            version: VERSION,
            body,
        },
    )?;
    Ok(output.bytes)
}

fn decode<T: for<'a> Deserialize<'a>>(bytes: &[u8]) -> io::Result<T> {
    let frame: Frame<T> = serde_json::from_slice(bytes)?;
    if frame.version != VERSION {
        return Err(protocol_error("unexpected protocol version"));
    }
    Ok(frame.body)
}

/// Starts the dedicated worker and serves exactly one request on its standard streams.
/// Call only as the worker executable's entry point. Startup restricts the process.
pub fn run() -> ExitCode {
    #[cfg(target_os = "linux")]
    if disable_core_dumps()
        .and_then(|()| linux::confine())
        .is_err()
    {
        return ExitCode::from(linux::STARTUP_REFUSED);
    }
    #[cfg(all(unix, not(target_os = "linux")))]
    if disable_core_dumps().is_err() {
        return ExitCode::FAILURE;
    }

    match serve() {
        Ok(()) => ExitCode::SUCCESS,
        Err(_) => ExitCode::FAILURE,
    }
}

#[cfg(unix)]
fn disable_core_dumps() -> io::Result<()> {
    // Crash dumps can contain the reviewed source and snapshot data.
    use rustix::process::{Resource, Rlimit, setrlimit};
    Ok(setrlimit(
        Resource::Core,
        Rlimit {
            current: Some(0),
            maximum: Some(0),
        },
    )?)
}

fn serve() -> io::Result<()> {
    let mut request = Vec::new();
    io::stdin()
        .lock()
        .take(u64::try_from(REQUEST_BYTES + 1).expect("request cap fits u64"))
        .read_to_end(&mut request)?;
    if request.len() > REQUEST_BYTES {
        return Err(protocol_error("request exceeds byte limit"));
    }
    let response = handle(decode(&request)?)?;
    drop(request);
    let mut output = io::stdout().lock();
    output.write_all(&encode(response, RESPONSE_BYTES)?)?;
    output.flush()
}

fn handle(request: OwnedRequest) -> io::Result<Response> {
    match request {
        Request::Check { stem, source } => {
            let script = Script::from_text(stem, source)
                .map_err(|_| protocol_error("invalid script source"))?;
            let result = script.check_syntax().map_err(diagnostic);
            Ok(Response::Checked(result))
        }
        Request::Run {
            stem,
            source,
            digest,
            grants,
            book,
            config,
            args,
            limits,
        } => {
            let script = Script::from_text(stem, source)
                .map_err(|_| protocol_error("invalid script source"))?;
            if script.digest() != digest || !grants.is_subset(&script.header().grants) {
                return Err(protocol_error("source or grants do not match the review"));
            }
            let result = runtime::run_with_config(
                &script,
                &grants,
                book,
                RunConfig::Worker(config),
                &args,
                &limits,
                &CancelToken::new(),
            )
            .map(|operations| operations.into_iter().map(WireOperation::from).collect())
            .map_err(|error| match error {
                ScriptError::Runtime(message) => ScriptError::Runtime(diagnostic(message)),
                other => other,
            });
            Ok(Response::Ran(result))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run_request(source: &str, digest: [u8; 32], grants: BTreeSet<Grant>) -> OwnedRequest {
        Request::Run {
            stem: "Read".into(),
            source: source.into(),
            digest,
            grants,
            book: None,
            config: BTreeMap::new(),
            args: Vec::new(),
            limits: Limits::default(),
        }
    }

    #[test]
    fn worker_checks_the_digest_and_grant_subset_before_execution() {
        let source = "-- @grant message\nreturn";
        let script = Script::prepare("Read".into(), source.into()).unwrap();
        for request in [
            run_request("return", script.digest(), BTreeSet::new()),
            run_request(source, script.digest(), BTreeSet::from([Grant::Command])),
        ] {
            assert!(
                matches!(handle(request), Err(error) if error.kind() == io::ErrorKind::InvalidData)
            );
        }
        assert!(matches!(
            handle(run_request(source, script.digest(), BTreeSet::new())),
            Ok(Response::Ran(Ok(operations))) if operations.is_empty()
        ));
    }

    #[test]
    fn response_needs_one_complete_frame_at_the_expected_version() {
        for bytes in [
            &b""[..],
            br#"{"version":2,"body":{"Checked":{"Ok":null}}}"#,
            br#"{"version":1,"body":{"Checked":{"Ok":null}}"#,
            br#"{"version":1,"body":{"Checked":{"Ok":null}}}{}"#,
            br#"{"version":1,"extra":0,"body":{"Checked":{"Ok":null}}}"#,
        ] {
            assert!(decode::<Response>(bytes).is_err());
        }
        let bytes = encode(Response::Checked(Ok(())), RESPONSE_BYTES).unwrap();
        assert!(matches!(decode(&bytes), Ok(Response::Checked(Ok(())))));
    }

    #[test]
    fn request_decode_validates_numeric_setting_rules() {
        let base = |config_json: &str| {
            format!(
                r#"{{"version":1,"body":{{"Run":{{"stem":"Read","source":"return","digest":[0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0],"grants":[],"book":null,"config":{config_json},"args":[],"limits":{{"memory":16777216,"time":{{"secs":1,"nanos":0}},"operations":256,"text":65536,"runs":64}}}}}}}}"#
            )
        };
        let valid = base(
            r#"{"A":{"Number":{"value":0.5,"rule":{"min":-0.0,"max":1.0,"decimal_places":5}}},"B":{"Integer":{"value":8,"rule":{"min":0,"max":100}}}}"#,
        );
        let Request::Run { config, .. } = decode::<OwnedRequest>(valid.as_bytes()).unwrap() else {
            panic!("expected Run request");
        };
        match config.get("A").unwrap() {
            OwnedSetting::Number { value, rule } => {
                assert_eq!(*value, 0.5);
                assert_eq!(rule.min().unwrap().to_bits(), 0.0_f64.to_bits());
                assert_eq!(rule.max(), Some(1.0));
                assert_eq!(rule.decimal_places(), Some(5));
            }
            _ => panic!("expected Number"),
        }
        match config.get("B").unwrap() {
            OwnedSetting::Integer { value, rule } => {
                assert_eq!(*value, 8);
                assert_eq!(rule.min(), Some(0));
                assert_eq!(rule.max(), Some(100));
            }
            _ => panic!("expected Integer"),
        }

        for malformed in [
            r#"{"A":{"Number":{"value":0.5,"rule":{"min":2.0,"max":1.0,"decimal_places":5}}}}"#,
            r#"{"A":{"Number":{"value":0.5,"rule":{"min":null,"max":null,"decimal_places":16}}}}"#,
            r#"{"A":{"Number":{"value":0.5,"rule":{"min":null,"max":null,"decimal_places":5,"extra":1}}}}"#,
            r#"{"A":{"Number":{"value":0.5,"rule":{"min":null,"max":null}}}}"#,
            r#"{"B":{"Integer":{"value":8,"rule":{"min":10,"max":5}}}}"#,
            r#"{"B":{"Integer":{"value":8,"rule":{"min":0,"max":10,"extra":1}}}}"#,
            r#"{"B":{"Integer":{"value":8,"rule":{"min":0}}}}"#,
        ] {
            let frame = base(malformed);
            assert!(
                decode::<OwnedRequest>(frame.as_bytes()).is_err(),
                "{malformed}"
            );
        }
    }
}
