//! The Luau host through its public API: review gating, the `nv` facade,
//! command batches, resource limits, and the `.nvjs` report.

mod common;
mod dispatch;
mod facade;
mod nvjs;
mod page_change;
mod review;
mod sample_ports;
