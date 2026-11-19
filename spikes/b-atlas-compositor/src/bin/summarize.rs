//! `summarize RUN_DIR…`: one JSON line per run from its probe and memwatch files.

fn main() {
    for dir in std::env::args().skip(1) {
        let read =
            |name: &str| std::fs::read_to_string(format!("{dir}/{name}")).unwrap_or_default();
        let probe = spike_b_atlas_compositor::analyze::parse_lines(&read("probe.jsonl"))
            .expect("probe JSON");
        let memory = spike_b_atlas_compositor::analyze::parse_lines(&read("memwatch.jsonl"))
            .expect("memwatch JSON");
        let line = serde_json::json!({
            "run": std::path::Path::new(&dir).file_name().map(|n| n.to_string_lossy().into_owned()),
            "probe": spike_b_atlas_compositor::analyze::summarize_probe(&probe, 5),
            "memory": spike_b_atlas_compositor::analyze::summarize_memory(&memory),
        });
        println!("{line}");
    }
}
