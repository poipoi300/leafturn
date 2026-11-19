//! Phase 0 spike B harness: process memory sampling, decode cost and the
//! rung 2 and rung 3 compositor benchmarks. The GPUI probe itself is
//! `lt-render-probe` in lt-app, because only the UI crates may reach GPUI.

pub mod analyze;
pub mod bench;
pub mod decode;
pub mod procmem;
pub mod rotate;
pub mod seams_live;
