//! Distant seeks on remote ZIP books, measured through the product path.
//!
//! The medium is simulated: [`lt_source::Link`] bills each read a round trip
//! plus its transfer time on a virtual clock, so a run replays exactly and
//! costs no wall-clock time. Decode time is wall-clock. A blocked mount is
//! either a gate the harness holds shut or a real kernel-blocked read.

pub mod blocked;
pub mod fixture;
pub mod measure;
pub mod report;
