//! The Scripts page: the profile's script files and their reviews (RFC 0009).
//!
//! The page shows what a review covers for the selected file: what runs it,
//! the grants it asks for, the SHA-256 of its text and the text itself, line
//! by line as Luau reads it, with hidden characters spelled out and long
//! lines wrapped rather than cut. Approving applies to that exact text: a
//! file that changed since the page drew it is refused and read again.
//! Opening the page reads the folder again.

#[cfg(any(target_os = "linux", test))]
mod review;

use gpui_kit::{
    App, Context, Div, FontWeight, InteractiveElement as _, ParentElement as _, Role, ScrollHandle,
    Stateful, StatefulInteractiveElement as _, Styled as _, Window, div, px,
};

use super::{Palette, SettingsWindow};
#[cfg(any(target_os = "linux", test))]
use crate::reader::scripts::ScriptsModel;

const SUMMARY: &str = "Scripts are .luau files in your profile's scripts folder. A script \
runs only after you approve it, and an approval covers one exact text: if the file \
changes, it stops until you approve it again.";

/// The page's scroll position and, where scripts run, its review side.
pub(super) struct State {
    pub(super) scroll: ScrollHandle,
    #[cfg(any(target_os = "linux", test))]
    review: review::Review,
}

impl State {
    pub(super) fn new(cx: &mut App) -> Self {
        #[cfg(not(any(target_os = "linux", test)))]
        let _ = cx;
        Self {
            scroll: ScrollHandle::new(),
            #[cfg(any(target_os = "linux", test))]
            review: review::Review::new(cx),
        }
    }
}

impl SettingsWindow {
    /// The page opened: read the folder again.
    pub(super) fn scripts_opened(&mut self, cx: &mut Context<Self>) {
        #[cfg(any(target_os = "linux", test))]
        {
            self.scripts.review.notice = None;
            if let Some(model) = ScriptsModel::global(cx) {
                self._scripts_subscription = Some(cx.observe(&model, |_, _, cx| cx.notify()));
                model.update(cx, |model, cx| model.rescan(cx));
            }
        }
        #[cfg(not(any(target_os = "linux", test)))]
        let _ = cx;
    }

    /// The footer's line about where reviews are saved.
    pub(super) fn scripts_saved_line(cx: &App) -> String {
        #[cfg(any(target_os = "linux", test))]
        if let Some(file) = ScriptsModel::global(cx).and_then(|model| {
            model
                .read(cx)
                .reviews_file()
                .map(std::path::Path::to_path_buf)
        }) {
            return format!("Approvals are saved to {}", file.display());
        }
        #[cfg(not(any(target_os = "linux", test)))]
        let _ = cx;
        "Scripts are not available".to_owned()
    }

    /// The footer's alert for a failed save of the reviews.
    pub(super) fn scripts_save_failure(cx: &App) -> Option<String> {
        #[cfg(any(target_os = "linux", test))]
        {
            let model = ScriptsModel::global(cx)?;
            let model = model.read(cx);
            model
                .save_error()
                .map(|error| format!("Could not save the approvals: {error}"))
        }
        #[cfg(not(any(target_os = "linux", test)))]
        {
            let _ = cx;
            None
        }
    }

    pub(super) fn scripts_page(
        &mut self,
        palette: Palette,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let mut panel = div()
            .id("settings-panel")
            .role(Role::TabPanel)
            .aria_label("Scripts")
            .flex_1()
            .min_w_0()
            .overflow_y_scroll()
            .track_scroll(&self.scripts.scroll)
            .flex()
            .flex_col()
            .gap_3()
            .px_4()
            .py_4()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .px_3()
                    .pb_2()
                    .child(
                        div()
                            .text_size(px(18.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("Scripts"),
                    )
                    .child(div().text_color(palette.muted()).child(SUMMARY)),
            );
        #[cfg(any(target_os = "linux", test))]
        {
            panel = self.scripts_body(panel, palette, window, cx);
        }
        #[cfg(not(any(target_os = "linux", test)))]
        {
            let _ = (window, cx);
            panel = panel.child(note(
                "Leafturn runs scripts on Linux for now. Other systems get them once their \
                 script worker is qualified.",
                palette,
            ));
        }
        panel
    }
}

fn note(text: &str, palette: Palette) -> Div {
    div()
        .px_3()
        .text_color(palette.muted())
        .child(text.to_owned())
}

#[cfg(test)]
mod tests;
