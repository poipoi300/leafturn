//! Per-call deadlines shared by the Wasm and worker executors.

use std::time::Duration;

/// How long each provider call may run before the host stops it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CallDeadlines {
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
    /// deadline; open and describe parse headers, so they get decode's.
    fn default() -> Self {
        Self {
            probe: Duration::from_secs(2),
            open: Duration::from_secs(15),
            decode: Duration::from_secs(15),
            list: Duration::from_secs(15),
        }
    }
}
