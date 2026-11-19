//! `summarize RUN_DIR…`: one JSON line per run from its probe and memwatch files.

fn main() {
    for dir in std::env::args().skip(1) {
        let summary = spike_b_atlas_compositor::analyze::summarize_run(std::path::Path::new(&dir))
            .unwrap_or_else(|e| panic!("{e}"));
        println!("{summary}");
    }
}
