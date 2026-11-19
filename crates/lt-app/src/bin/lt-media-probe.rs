//! Plays a clip through a media worker in a real window and records what
//! the window saw: `lt-media-probe OUT.jsonl --worker W --backend B --clip C`.
//! See `lt_ui::media_probe` for the arguments and the per-second record.

use std::fs::File;
use std::io::BufWriter;
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use lt_format_host::stream::PcmSink;
use lt_format_host::stream::pulse::PulseSink;
use lt_ui::media_probe::{AUDIO, Args, MediaProbe};

fn main() -> ExitCode {
    let args = match Args::parse(std::env::args().skip(1)) {
        Ok(args) => args,
        Err(error) => {
            eprintln!("{error}\n{}", Args::USAGE);
            return ExitCode::from(2);
        }
    };
    let sink = args.sink.as_deref().map(|name| {
        PulseSink::open(
            name,
            "leafturn media probe",
            AUDIO,
            Duration::from_millis(100),
        )
        .map(|sink| Box::new(sink) as Box<dyn PcmSink>)
    });
    let sink = match sink.transpose() {
        Ok(sink) => sink,
        Err(error) => {
            eprintln!("audio sink: {error}");
            return ExitCode::FAILURE;
        }
    };
    let session = match args.start(sink) {
        Ok(session) => Arc::new(session),
        Err(error) => {
            eprintln!("{error}");
            return ExitCode::FAILURE;
        }
    };
    if let Err(error) = session.play() {
        eprintln!("{error}");
        return ExitCode::FAILURE;
    }
    let out = BufWriter::new(File::create(&args.out).expect("the output file opens"));
    let failed = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&failed);
    let config = args.config();
    gpui_kit::application().run(move |cx| {
        let probe = MediaProbe::run(&config, session, Box::new(out), cx).expect("the window opens");
        cx.spawn(async move |_| {
            if let Err(error) = probe.await {
                eprintln!("recording failed: {error}");
                flag.store(true, Ordering::SeqCst);
            }
        })
        .detach();
    });
    if failed.load(Ordering::SeqCst) {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}
