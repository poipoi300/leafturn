//! The Luau script host: sandboxed runs, the NeeView-compatible `nv`
//! facade, review gating, serialised command batches, and the report-only
//! importer for NeeView `.nvjs` scripts. RFC 0009 is the contract.
//! May use lt-core, lt-command, scripting runtimes and broker interfaces.
//! The `registry` feature adds file access: it lists and reads a profile's
//! scripts folder and keeps the saved reviews beside it, replaced whole,
//! under a private lock file from lt-platform, which it uses for nothing
//! else. The opt-in Linux worker shares the thread check and
//! coverage profile preparation in lt-codec-worker.

mod command;
#[cfg(feature = "runtime")]
mod host;
mod metadata;
pub mod nvjs_report;
#[cfg(feature = "registry")]
pub mod registry;
#[cfg(feature = "runtime")]
mod runtime;
#[cfg(feature = "runtime")]
mod script;
#[cfg(feature = "runtime")]
mod snapshot;
#[cfg(feature = "worker")]
#[doc(hidden)]
pub mod worker;

#[cfg(all(unix, feature = "worker"))]
pub use worker::{ScriptWorker, WorkerLoadError};

#[cfg(feature = "runtime")]
pub use command::{
    CommandBinding, CommandParameter, ExecuteParameter, ParameterField, ParameterFieldType,
    StructuredParameter, command_bindings,
};
#[cfg(feature = "runtime")]
pub use host::{
    Call, CancelToken, Cause, Commit, Coordinator, Dispatch, DispatchError, Executed, Limits,
    Outcome, Ready, ReviewError, Run, ScriptHost,
};
pub use metadata::{Grant, MAX_SOURCE_BYTES, Trigger};
#[cfg(feature = "runtime")]
pub use runtime::{NEEVIEW_COMPAT, ScriptError};
#[cfg(feature = "runtime")]
pub use script::{Approval, Header, LoadError, Refusal, Script, UndeclaredGrant};
#[cfg(feature = "runtime")]
pub use snapshot::{
    Batch, Book, Config, IntegerRule, NumberRule, Operation, Page, RuleError, Scalar, Setting,
    Snapshot, ViewPage,
};
