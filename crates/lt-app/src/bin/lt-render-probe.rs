//! Runs the renderer probe: `lt-render-probe OUT.jsonl [--scenario …]`.
//! See `lt_ui::probe` for the scenarios and the per-second record.

use std::fs::File;
use std::io::BufWriter;
use std::process::ExitCode;

use lt_ui::probe::{Probe, ProbeConfig};

fn main() -> ExitCode {
    let mut args = std::env::args().skip(1);
    let (Some(out), Ok(config)) = (
        args.next(),
        ProbeConfig::parse(args).map_err(|e| eprintln!("{e}")),
    ) else {
        eprintln!(
            "usage: lt-render-probe OUT.jsonl [--scenario churn|open-huge|open-pages|pan|rotate] [--seconds N] …"
        );
        return ExitCode::from(2);
    };
    let sink = BufWriter::new(File::create(&out).expect("output file opens"));
    gpui_kit::application().run(move |cx| {
        Probe::run(&config, Box::new(sink), cx)
            .expect("probe windows open")
            .detach();
    });
    ExitCode::SUCCESS
}
