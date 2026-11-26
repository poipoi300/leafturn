//! `seams-live RUN_DIR…`: compares the tiled and unsplit captures of seams
//! runs, one JSON line per capture, and exits with failure when any capture
//! shows a crack or a difference above the tolerance.

use spike_b_atlas_compositor::seams_live::{all_pass, analyze_run};

fn main() -> std::process::ExitCode {
    let mut passed = true;
    for dir in std::env::args().skip(1) {
        let reports =
            analyze_run(std::path::Path::new(&dir)).unwrap_or_else(|e| panic!("{dir}: {e}"));
        passed &= all_pass(&reports);
        for mut report in reports {
            report["run"] = serde_json::json!(dir);
            println!("{report}");
        }
    }
    if passed {
        std::process::ExitCode::SUCCESS
    } else {
        std::process::ExitCode::FAILURE
    }
}
