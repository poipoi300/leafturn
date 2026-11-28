//! OS handles, directory snapshots, positional reads, spooling, disk quotas and watcher reconciliation.
//! May use lt-core, platform IO and filesystem crates. Decoder selection belongs to lt-format-host.

mod accounting;
mod byte_source;
mod cancel;
mod cursor;
mod file;
mod folder;
mod mount;
mod pool;
mod shaped;
mod span_cache;
mod spool;
mod watch;
mod window;

pub use accounting::{CountingSource, IoStats};
pub use byte_source::{ByteSource, MAX_READ_AT, SeekClass, read_exact_at};
pub use cancel::{CancelToken, CancellableSource, Cancelled, is_cancelled};
pub use cursor::ReadAtCursor;
pub use file::FileSource;
pub use folder::{
    FolderFile, FolderLimits, FolderRecursion, FolderSnapshot, SnapshotError, is_folder_changed,
};
pub use pool::{GLOBAL as RANGE_POOL, RANGE_POOL_BYTES, RangeLease, RangePool};
pub use shaped::{Link, LinkProfile, ReadRecord, ShapedSource};
pub use span_cache::{Cached, SPAN_CACHE_BYTES, SpanCache};
pub use spool::{
    AncestryBudget, BudgetSource, BudgetUsage, Spool, SpoolError, SpoolFile, SpooledFile,
    WriteFailure, extract_budget_limit,
};
pub use watch::{MountBlocked, ReadWatch, WatchedSource, is_mount_blocked};
pub use window::Window;
