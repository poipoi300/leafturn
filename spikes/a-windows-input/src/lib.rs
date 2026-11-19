//! Phase 0 spike A: what GPUI Kit 0.10.0 gives a NeeView-class desktop app.
//!
//! The probe is throwaway code with tested parts. Pure logic lives in small
//! modules; the binary only parses arguments and starts the application.

pub mod app;
pub mod args;
pub mod bridge;
pub mod chords;
pub mod command;
pub mod engine;
pub mod events;
pub mod field;
pub mod ime;
pub mod panels;
pub mod pattern;
pub mod reader;
