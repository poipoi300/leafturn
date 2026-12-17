//! A launch's windows, and the requests that arrive while it runs: a second
//! launch's hand-off and the open events a macOS shell sends.
//!
//! Each piece takes what it needs as arguments, so tests drive them with a
//! headless app and in-process channels.

use std::{io, path::Path, thread};

use async_channel::{Receiver, Sender};
use gpui_kit::{App, WindowHandle};
use lt_platform::{
    ActivationQueue, OpenRequest, OpenSource,
    instance::{Handoff, Server},
};
use lt_ui::reader::ReaderView;

use crate::{ReaderLaunch, open_probe_window, routing::Target};

/// Forwards each hand-off the running program receives to `sender`, on a
/// thread of its own. The thread ends when the program stops listening to
/// `sender`, or when the socket fails, which it reports.
pub(super) fn listen(server: Server, sender: Sender<OpenRequest>) -> io::Result<()> {
    thread::Builder::new()
        .name("lt-instance".to_owned())
        .spawn(move || {
            loop {
                match server.wait().map(Handoff::into_request) {
                    Ok(request) => {
                        if sender.send_blocking(request).is_err() {
                            return;
                        }
                    }
                    Err(error) => {
                        eprintln!("The single-instance hand-off stopped — {error}");
                        return;
                    }
                }
            }
        })
        .map(drop)
}

/// Sends the URIs a shell asked the program to open to `sender`.
pub(super) fn open_urls(urls: &[String], sender: &Sender<OpenRequest>) {
    let queue = ActivationQueue::from_strings(urls, Path::new(""));
    let request = OpenRequest::new(OpenSource::Shell, queue, false);
    if let Err(error) = sender.try_send(request) {
        eprintln!("Could not open {urls:?} — {error}");
    }
}

/// Opens the windows a launch starts with. A measurement run opens
/// `probing` windows on its one book; a launch with no book opens an empty
/// window; any other opens `request`, whose first book has no selected window
/// to go to and so gets one of its own.
pub(super) fn start(
    launch: &ReaderLaunch,
    request: &OpenRequest,
    probing: Option<usize>,
    cx: &mut App,
) -> gpui_kit::Result<Vec<WindowHandle<ReaderView>>> {
    if let Some(windows) = probing {
        let path = request.paths()[0].clone();
        return (0..windows)
            .map(|_| open_probe_window(path.clone(), launch.clone(), cx))
            .collect();
    }
    if request.is_empty() {
        let blank = OpenRequest::new(OpenSource::CommandLine, ActivationQueue::default(), true);
        launch.open_request(&blank, Target::Selected, cx)?;
    } else {
        launch.open_request(request, Target::Selected, cx)?;
    }
    Ok(Vec::new())
}

/// Opens each request that arrives on `incoming` in the selected window, for
/// as long as the program runs.
pub(super) fn serve(launch: ReaderLaunch, incoming: Receiver<OpenRequest>, cx: &mut App) {
    cx.spawn(async move |cx| {
        while let Ok(request) = incoming.recv().await {
            let opened = cx.update(|cx| launch.open_request(&request, Target::Selected, cx));
            if let Err(error) = opened {
                eprintln!("Could not open the reader window: {error}");
            }
        }
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use gpui_kit::TestAppContext;
    use lt_platform::instance::{Claim, claim};

    use super::*;
    use crate::adjacent::{ActiveBooks, Status};

    fn sample() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/kill-test/sample.cbz")
    }

    fn command_line(paths: &[&Path], new_window: bool) -> OpenRequest {
        let queue =
            ActivationQueue::from_paths(paths.iter().map(|path| path.to_path_buf()), Path::new(""));
        OpenRequest::new(OpenSource::CommandLine, queue, new_window)
    }

    fn windows(app: &TestAppContext) -> Vec<crate::reader_window::ReaderWindow> {
        app.update(|cx| {
            cx.windows()
                .into_iter()
                .filter_map(|handle| crate::reader_window::ReaderWindow::from_window(handle, cx))
                .collect()
        })
    }

    /// Runs the app until `done`, for up to ten seconds.
    fn wait_for(app: &mut TestAppContext, done: impl Fn(&TestAppContext) -> bool) {
        for _ in 0..10_000 {
            app.run_until_parked();
            if done(app) {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        panic!("the request did not arrive");
    }

    #[test]
    fn a_launch_opens_its_books_a_blank_window_or_the_probes_windows() {
        let launch = ReaderLaunch::default();
        let book = sample();
        let directory = tempfile::tempdir().unwrap();
        let other = directory.path().join("other.cbz");
        std::fs::copy(&book, &other).unwrap();
        let app = TestAppContext::single();
        app.update(|cx| launch.bind_open(cx));
        let opened = app
            .update(|cx| start(&launch, &command_line(&[&book, &other], false), None, cx))
            .unwrap();
        assert!(opened.is_empty());
        app.run_until_parked();
        assert_eq!(windows(&app).len(), 2);
        // No book is a blank window.
        app.update(|cx| start(&launch, &command_line(&[], false), None, cx))
            .unwrap();
        app.run_until_parked();
        let all = windows(&app);
        assert_eq!(all.len(), 3);
        let blank = all[2];
        assert_eq!(
            app.update(|cx| ActiveBooks::status(blank.window_id(), cx)),
            Some(Status::Empty)
        );
        // A measurement run opens one window per probe on its one book.
        let probed = app
            .update(|cx| start(&launch, &command_line(&[&book], false), Some(2), cx))
            .unwrap();
        assert_eq!(probed.len(), 2);
        // At its display's size, so a fullscreen compositor does not resize it.
        let display = app.update(|cx| cx.displays()[0].bounds().size);
        let shown = app.update(|cx| {
            probed[0]
                .update(cx, |_, window, _| window.bounds().size)
                .unwrap()
        });
        assert_eq!(shown, display);
        app.update(|cx| cx.shutdown());
    }

    #[test]
    fn requests_that_arrive_while_running_open_in_the_selected_window() {
        let directory = tempfile::tempdir().unwrap();
        let launch = ReaderLaunch::default();
        let book = sample();
        let mut app = TestAppContext::single();
        app.update(|cx| launch.bind_open(cx));
        app.update(|cx| start(&launch, &command_line(&[&book], false), None, cx))
            .unwrap();
        app.run_until_parked();
        let only = windows(&app)[0];
        assert!(matches!(
            app.update(|cx| ActiveBooks::status(only.window_id(), cx)),
            Some(Status::Loading | Status::Open(_))
        ));

        let (sender, incoming) = async_channel::unbounded();
        app.update(|cx| serve(launch.clone(), incoming, cx));
        // A second launch's hand-off.
        let Claim::Primary(running) = claim(
            directory.path(),
            &Handoff {
                directory: directory.path().to_path_buf(),
                arguments: Vec::new(),
                new_window: false,
            },
        )
        .unwrap() else {
            panic!("nothing was running");
        };
        listen(running.server, sender.clone()).unwrap();
        let missing = directory.path().join("gone.cbz");
        let sent = Handoff {
            directory: directory.path().to_path_buf(),
            arguments: vec![missing.clone().into_os_string()],
            new_window: false,
        };
        assert!(matches!(
            claim(directory.path(), &sent).unwrap(),
            Claim::Delivered
        ));
        // The hand-off arrives from another thread, so wait for its effect.
        let status =
            |app: &TestAppContext| app.update(|cx| ActiveBooks::status(only.window_id(), cx));
        wait_for(&mut app, |app| status(app) == Some(Status::Failed));
        // A shell's open event is the same request from another source.
        open_urls(&[format!("file://{}", book.display())], &sender);
        wait_for(&mut app, |app| matches!(status(app), Some(Status::Open(_))));
        assert_eq!(windows(&app).len(), 1);
        drop(sender);
        drop(running.lock);
        app.update(|cx| cx.shutdown());
    }

    #[test]
    fn a_hand_off_with_no_one_listening_ends_the_listener_and_a_closed_channel_is_reported() {
        let directory = tempfile::tempdir().unwrap();
        let handoff = Handoff {
            directory: directory.path().to_path_buf(),
            arguments: Vec::new(),
            new_window: false,
        };
        let Claim::Primary(running) = claim(directory.path(), &handoff).unwrap() else {
            panic!("nothing was running");
        };
        let (sender, incoming) = async_channel::unbounded();
        drop(incoming);
        listen(running.server, sender.clone()).unwrap();
        // The listener reads this one, finds no one to give it to and ends.
        assert!(matches!(
            claim(directory.path(), &handoff).unwrap(),
            Claim::Delivered
        ));
        open_urls(&["file:///a.cbz".to_owned()], &sender);
    }
}
