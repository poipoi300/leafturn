//! Per-call deadlines shared by the Wasm and worker executors.

use std::time::Duration;

/// How long each provider call may run before the host stops it.
///
/// Each deadline is added to the current `Instant`, so it must be a real
/// duration: `Duration::MAX` overflows and panics.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CallDeadlines {
    /// A worker's start up to its hello, which includes provider
    /// initialisation: plugin loading, or compiling a hosted component.
    pub start: Duration,
    /// `probe` and `info`.
    pub probe: Duration,
    /// `open`, `describe`, session drops and instantiation.
    pub open: Duration,
    /// `decode`.
    pub decode: Duration,
    /// `list`.
    pub list: Duration,
}

impl Default for CallDeadlines {
    /// PLAN §6.3: probe 2 s, decode 15 s, list 15 s. The plan names no open
    /// or start deadline; open and describe parse headers, and a start may
    /// compile code, so both get decode's.
    fn default() -> Self {
        Self {
            start: Duration::from_secs(15),
            probe: Duration::from_secs(2),
            open: Duration::from_secs(15),
            decode: Duration::from_secs(15),
            list: Duration::from_secs(15),
        }
    }
}
