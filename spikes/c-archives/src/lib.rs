//! Phase 0 spike C: decode budgets and solid access.
//!
//! Generates synthetic archive fixtures, runs each candidate backend over
//! them in isolation, and records the measurements the report quotes. Nothing
//! here ships; the production pieces live in `lt-source` and
//! `lt-provider-zip`.

pub mod backend;
pub mod cli;
pub mod corpus;
pub mod environment;
pub mod fixtures;
pub mod matrix;
pub mod metrics;
pub mod probe;
pub mod registry;
pub mod scenarios;

/// An entry position as the `u32` ordinal backends use.
///
/// # Panics
///
/// If `position` exceeds `u32::MAX`, which no supported archive can hold.
pub fn ordinal(position: usize) -> u32 {
    u32::try_from(position).expect("entry positions fit in u32")
}
