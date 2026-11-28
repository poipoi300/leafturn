//! The Luau script host: sandboxed runs, the NeeView-compatible `nv`
//! facade, review gating, serialised command batches, and the report-only
//! importer for NeeView `.nvjs` scripts. RFC 0009 is the contract.
//! May use lt-core, lt-command, scripting runtimes and broker interfaces.

mod command;
mod host;
pub mod nvjs_report;
mod runtime;
mod script;
mod snapshot;

pub use command::{
    CommandBinding, CommandParameter, ExecuteParameter, ParameterField, ParameterFieldType,
    StructuredParameter, command_bindings,
};
pub use host::{Call, CancelToken, Coordinator, Limits, Outcome, ReviewError, Run, ScriptHost};
pub use runtime::{NEEVIEW_COMPAT, ScriptError};
pub use script::{
    Approval, Grant, Header, LoadError, MAX_SOURCE_BYTES, Refusal, Script, Trigger, UndeclaredGrant,
};
pub use snapshot::{Batch, Book, Config, Operation, Page, Scalar, Setting, Snapshot, ViewPage};
