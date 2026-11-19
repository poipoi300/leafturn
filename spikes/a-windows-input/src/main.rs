//! Entry point of the spike A probe. All logic lives in the `spike_a` library.

use spike_a::{app, args, events::EventLog};

fn main() {
    let args = match args::parse(std::env::args().skip(1)) {
        Ok(args) => args,
        Err(error) => {
            eprintln!("{error}");
            std::process::exit(2);
        }
    };
    let events = match &args.events {
        Some(path) => EventLog::to_file(path).expect("the event log path must be writable"),
        None => EventLog::in_memory(),
    };
    let url_events = events.clone();
    let application = gpui_kit::application();
    application.on_open_urls(move |urls| {
        url_events.emit("app.open_urls", serde_json::json!({ "urls": urls }));
    });
    application.run(move |cx| {
        gpui_kit::init(cx);
        app::start(args, events, cx);
    });
}
