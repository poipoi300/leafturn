//! The probe's evidence stream: one JSON object per line.
//!
//! Every observation the probe makes (a scale change, a key chord, a drop, an
//! IME call) is appended here with the time since start. The log is flushed
//! per line, so a crash loses nothing, and the orchestration scripts read it
//! to decide pass or fail.

use std::cell::RefCell;
use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::path::Path;
use std::rc::Rc;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

enum Sink {
    File(File),
    Memory(Vec<String>),
}

/// A shared handle to the event stream.
#[derive(Clone)]
pub struct EventLog {
    start: Instant,
    sink: Rc<RefCell<Sink>>,
}

impl EventLog {
    /// A log that appends to `path`, creating it if needed. A restarted probe
    /// continues the same stream; `app.start` marks each start.
    pub fn to_file(path: &Path) -> io::Result<Self> {
        let file = OpenOptions::new().create(true).append(true).open(path)?;
        Ok(Self::new(Sink::File(file)))
    }

    /// A log that keeps its lines in memory, for tests.
    pub fn in_memory() -> Self {
        Self::new(Sink::Memory(Vec::new()))
    }

    fn new(sink: Sink) -> Self {
        Self {
            start: Instant::now(),
            sink: Rc::new(RefCell::new(sink)),
        }
    }

    /// Milliseconds since the log was created.
    pub fn elapsed_ms(&self) -> u64 {
        u64::try_from(self.start.elapsed().as_millis()).unwrap_or(u64::MAX)
    }

    /// Append one event, stamped with time since start and wall-clock time so
    /// a script can compare it with its own timestamps. A write failure panics: evidence that silently
    /// vanishes is worse than a crash.
    pub fn emit(&self, kind: &str, data: Value) {
        let wall_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |since| {
                u64::try_from(since.as_millis()).unwrap_or(u64::MAX)
            });
        let line = json!({
            "t_ms": self.elapsed_ms(),
            "wall_ms": wall_ms,
            "kind": kind,
            "data": data,
        })
        .to_string();
        match &mut *self.sink.borrow_mut() {
            Sink::File(file) => {
                writeln!(file, "{line}").expect("the event log must stay writable");
                file.flush().expect("the event log must stay writable");
            }
            Sink::Memory(lines) => lines.push(line),
        }
    }

    /// The lines of an in-memory log; empty for a file log.
    pub fn lines(&self) -> Vec<String> {
        match &*self.sink.borrow() {
            Sink::File(_) => Vec::new(),
            Sink::Memory(lines) => lines.clone(),
        }
    }

    /// The events of kind `kind` in an in-memory log, parsed.
    pub fn events_of(&self, kind: &str) -> Vec<Value> {
        self.lines()
            .iter()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .filter(|event| event["kind"] == kind)
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_event_is_one_json_line_with_kind_data_and_time() {
        let log = EventLog::in_memory();
        log.emit("window.opened", json!({ "scale": 1.25 }));
        let lines = log.lines();
        assert_eq!(lines.len(), 1);
        let event: Value = serde_json::from_str(&lines[0]).unwrap();
        assert_eq!(event["kind"], "window.opened");
        assert_eq!(event["data"]["scale"], 1.25);
        assert!(event["t_ms"].is_u64());
        assert!(event["wall_ms"].as_u64().unwrap() > 1_700_000_000_000);
    }

    #[test]
    fn events_of_filters_by_kind_in_order() {
        let log = EventLog::in_memory();
        log.emit("a", json!(1));
        log.emit("b", json!(2));
        log.emit("a", json!(3));
        let values: Vec<_> = log
            .events_of("a")
            .iter()
            .map(|e| e["data"].clone())
            .collect();
        assert_eq!(values, [json!(1), json!(3)]);
    }

    #[test]
    fn clones_share_one_stream() {
        let log = EventLog::in_memory();
        log.clone().emit("x", json!(null));
        assert_eq!(log.lines().len(), 1);
    }

    #[test]
    fn a_file_log_is_flushed_per_line() {
        let dir = std::env::temp_dir().join(format!("spike-a-events-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("events.jsonl");
        let log = EventLog::to_file(&path).unwrap();
        log.emit("k", json!({ "v": 1 }));
        let text = std::fs::read_to_string(&path).unwrap();
        assert_eq!(text.lines().count(), 1);
        assert!(log.lines().is_empty());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_second_log_on_the_same_file_continues_the_stream() {
        let dir = std::env::temp_dir().join(format!("spike-a-append-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("events.jsonl");
        let _ = std::fs::remove_file(&path);
        EventLog::to_file(&path).unwrap().emit("first", json!(1));
        EventLog::to_file(&path).unwrap().emit("second", json!(2));
        let text = std::fs::read_to_string(&path).unwrap();
        assert_eq!(text.lines().count(), 2);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_log_that_cannot_be_created_reports_the_io_error() {
        let missing = std::env::temp_dir()
            .join("spike-a-no-such-dir")
            .join("e.jsonl");
        assert!(EventLog::to_file(&missing).is_err());
    }
}
