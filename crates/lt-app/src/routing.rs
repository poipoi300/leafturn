//! Which window each requested book opens in.
//!
//! The command line, the shell, the picker and a drop all arrive as one
//! [`OpenRequest`]. The first book goes where the request points, which is a
//! window of the source's own (the one dropped on, the one that asked for the
//! picker) or the selected window, and every other book opens in a window of
//! its own. `--new-window` sends every book to a new window, and a launch with
//! no window yet has no selected window to use. The plan is data, so the rules
//! are tested without a window.

use std::path::PathBuf;

use lt_platform::{ActivationError, OpenRequest};

/// Where one book opens.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Target<W> {
    /// This window.
    Window(W),
    /// The selected window, or a new one when none is open.
    Selected,
    /// A new window.
    New,
}

/// One thing the request asks for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Step<W> {
    /// Open the book at `path`.
    Open {
        /// What to open.
        path: PathBuf,
        /// Where it opens.
        target: Target<W>,
    },
    /// Show why a string could not be opened, where its book would have been.
    Fail {
        /// What the reader is told.
        message: String,
        /// Where it is shown.
        target: Target<W>,
    },
    /// Open a window with no book.
    Blank,
    /// Bring the selected window forward: the request named nothing to open.
    Activate,
}

/// What a request that was refused as a string tells the reader.
pub(super) fn refusal(text: &str, error: &ActivationError) -> String {
    format!("Cannot open {text:?}: {error}. Choose another book to continue.")
}

/// The steps a request takes, in order. `first` is where its first book goes
/// when the request does not ask for new windows.
pub(super) fn plan<W: Copy>(request: &OpenRequest, first: Target<W>) -> Vec<Step<W>> {
    let mut targets = (0..).map(|index| {
        if index == 0 && !request.new_window() {
            first
        } else {
            Target::New
        }
    });
    let mut steps = Vec::new();
    for path in request.paths() {
        steps.push(Step::Open {
            path: path.clone(),
            target: targets.next().expect("the targets never end"),
        });
    }
    for (text, error) in request.rejected() {
        steps.push(Step::Fail {
            message: refusal(text, error),
            target: targets.next().expect("the targets never end"),
        });
    }
    if steps.is_empty() {
        steps.push(if request.new_window() {
            Step::Blank
        } else {
            Step::Activate
        });
    }
    steps
}

#[cfg(test)]
mod tests {
    use lt_platform::{ActivationQueue, OpenSource};
    use std::path::Path;

    use super::*;

    fn request(strings: &[&str], new_window: bool) -> OpenRequest {
        OpenRequest::new(
            OpenSource::CommandLine,
            ActivationQueue::from_strings(strings, Path::new("/work")),
            new_window,
        )
    }

    fn open(path: &str, target: Target<u8>) -> Step<u8> {
        Step::Open {
            path: Path::new("/work").join(path),
            target,
        }
    }

    #[test]
    fn the_first_book_goes_where_the_source_points_and_the_rest_open_alone() {
        let steps = plan(
            &request(&["a.cbz", "b.cbz", "c.cbz"], false),
            Target::Window(7),
        );
        assert_eq!(
            steps,
            [
                open("a.cbz", Target::Window(7)),
                open("b.cbz", Target::New),
                open("c.cbz", Target::New),
            ]
        );
        assert_eq!(
            plan(&request(&["a.cbz"], false), Target::Selected),
            [open("a.cbz", Target::Selected)]
        );
    }

    #[test]
    fn new_window_sends_every_book_to_a_window_of_its_own() {
        assert_eq!(
            plan(&request(&["a.cbz", "b.cbz"], true), Target::<u8>::Selected),
            [open("a.cbz", Target::New), open("b.cbz", Target::New)]
        );
    }

    #[test]
    fn a_refused_string_takes_the_place_of_its_book_and_says_why() {
        let steps = plan(
            &request(&["a.cbz", "https://x/y"], false),
            Target::<u8>::Selected,
        );
        assert_eq!(steps[0], open("a.cbz", Target::Selected));
        let Step::Fail { message, target } = &steps[1] else {
            panic!("{steps:?}");
        };
        assert_eq!(*target, Target::New);
        assert!(message.contains("https://x/y") && message.contains("only file: URIs"));
        assert!(message.contains("Choose another book"));
        // Alone, it is shown in the window the book would have opened in.
        let steps = plan(&request(&["https://x/y"], false), Target::Window(1));
        assert!(matches!(
            steps[..],
            [Step::Fail {
                target: Target::Window(1),
                ..
            }]
        ));
    }

    #[test]
    fn a_request_with_nothing_in_it_raises_a_window_or_opens_an_empty_one() {
        assert_eq!(
            plan(&request(&[], false), Target::<u8>::Selected),
            [Step::Activate]
        );
        assert_eq!(
            plan(&request(&[], true), Target::<u8>::Selected),
            [Step::Blank]
        );
    }
}
