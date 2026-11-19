//! `seams-live RUN_DIR…`: compares the tiled and unsplit captures of seams runs.

fn main() {
    for dir in std::env::args().skip(1) {
        let reports = spike_b_atlas_compositor::seams_live::analyze_run(std::path::Path::new(&dir))
            .unwrap_or_else(|e| panic!("{dir}: {e}"));
        for mut report in reports {
            report["run"] = serde_json::json!(dir);
            println!("{report}");
        }
    }
}
