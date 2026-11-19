//! A text field that logs every input-method call it receives.
//!
//! GPUI turns Wayland text-input-v3, X11 XIM, Windows IME and macOS
//! `NSTextInputClient` activity into the [`EntityInputHandler`] operations
//! below. The field records each operation, so the log shows exactly what the
//! backend asked for during a composition and a commit or a cancel.

use std::ops::Range;

use gpui_kit::{
    App, Bounds, Context, Entity, EntityInputHandler, FocusHandle, Focusable, InteractiveElement,
    IntoElement, ParentElement, Pixels, Point, Render, SharedString, Styled, UTF16Selection,
    Window, canvas, div, point, px, size,
};
use serde_json::json;

use crate::events::EventLog;
use crate::ime::ImeBuffer;

/// The instrumented field.
pub struct ProbeField {
    name: &'static str,
    buffer: ImeBuffer,
    focus: FocusHandle,
    events: EventLog,
}

impl ProbeField {
    /// A new, empty field called `name` in the event log.
    pub fn new(name: &'static str, events: EventLog, cx: &mut Context<Self>) -> Self {
        Self {
            name,
            buffer: ImeBuffer::new(),
            focus: cx.focus_handle(),
            events,
        }
    }

    /// The text including any preedit.
    pub fn text(&self) -> &str {
        self.buffer.text()
    }

    /// The marked range in UTF-16 units.
    pub fn marked(&self) -> Option<Range<usize>> {
        self.buffer.marked_utf16()
    }

    fn log(&self, call: &str, detail: serde_json::Value) {
        self.events.emit(
            "ime.call",
            json!({
                "field": self.name,
                "call": call,
                "detail": detail,
                "text": self.buffer.text(),
                "marked": self.buffer.marked_utf16().map(|r| [r.start, r.end]),
            }),
        );
    }
}

impl Focusable for ProbeField {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl EntityInputHandler for ProbeField {
    fn text_for_range(
        &mut self,
        range: Range<usize>,
        adjusted_range: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        let (text, actual) = self.buffer.text_for_range(range);
        *adjusted_range = Some(actual);
        Some(text)
    }

    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        Some(UTF16Selection {
            range: self.buffer.selection_utf16(),
            reversed: false,
        })
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        self.buffer.marked_utf16()
    }

    fn unmark_text(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.buffer.unmark();
        self.log("unmark", json!(null));
        cx.notify();
    }

    fn replace_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.buffer.replace(range.clone(), text);
        self.log(
            "replace",
            json!({ "range": range.map(|r| [r.start, r.end]), "new": text }),
        );
        cx.notify();
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        new_text: &str,
        new_selected_range: Option<Range<usize>>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.buffer
            .replace_and_mark(range.clone(), new_text, new_selected_range.clone());
        self.log(
            "replace_and_mark",
            json!({
                "range": range.map(|r| [r.start, r.end]),
                "new": new_text,
                "selected": new_selected_range.map(|r| [r.start, r.end]),
            }),
        );
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        range: Range<usize>,
        element_bounds: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        // One 16 px cell per UTF-16 unit: enough for the input method to
        // place its candidate window next to the preedit.
        let cell = px(16.0);
        let left = element_bounds.origin.x + cell * range.start as f32;
        Some(Bounds::new(
            point(left, element_bounds.origin.y),
            size(cell * range.len().max(1) as f32, element_bounds.size.height),
        ))
    }

    fn character_index_for_point(
        &mut self,
        _: Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        Some(self.buffer.len_utf16())
    }
}

impl Render for ProbeField {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let entity: Entity<Self> = cx.entity();
        let focus = self.focus.clone();
        let (before, marked, after) = self.buffer.split_marked();
        let shown: SharedString = format!("{before}[{marked}]{after}").into();
        let handler = canvas(
            |_, _, _| (),
            move |bounds, (), window, cx| {
                window.handle_input(
                    &focus,
                    gpui_kit::ElementInputHandler::new(bounds, entity.clone()),
                    cx,
                );
            },
        )
        .size_full()
        .absolute();
        div()
            .id(self.name)
            .track_focus(&self.focus)
            .relative()
            .h(px(28.0))
            .w_full()
            .px_2()
            .border_1()
            .child(handler)
            .child(shown)
    }
}

#[cfg(test)]
mod tests {
    use gpui_kit::TestAppContext;

    use super::*;

    #[gpui_kit::test]
    fn a_composition_is_replayed_through_the_input_handler_and_logged(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let events = EventLog::in_memory();
        let log = events.clone();
        let (field, cx) = cx.add_window_view(|_, cx| ProbeField::new("probe", log, cx));
        cx.update(|window, cx| {
            field.update(cx, |field, cx| {
                field.replace_text_in_range(None, "a", window, cx);
                field.replace_and_mark_text_in_range(None, "にほ", Some(1..2), window, cx);
                let mut adjusted = None;
                let marked = field.text_for_range(1..3, &mut adjusted, window, cx);
                assert_eq!((marked.as_deref(), adjusted), (Some("にほ"), Some(1..3)));
                assert_eq!(field.marked_text_range(window, cx), Some(1..3));
                let selection = field.selected_text_range(false, window, cx).unwrap();
                assert_eq!((selection.range, selection.reversed), (2..3, false));
                field.unmark_text(window, cx);
                assert_eq!(field.marked(), None);
                field.replace_and_mark_text_in_range(None, "かな", None, window, cx);
                field.replace_and_mark_text_in_range(None, "", None, window, cx);
                field.replace_text_in_range(Some(1..3), "日本", window, cx);
                assert_eq!(field.text(), "a日本");
                assert_eq!(
                    field.character_index_for_point(point(px(0.0), px(0.0)), window, cx),
                    Some(3)
                );
                let element = Bounds::new(point(px(10.0), px(5.0)), size(px(200.0), px(28.0)));
                let bounds = field.bounds_for_range(1..3, element, window, cx).unwrap();
                assert_eq!((bounds.origin.x, bounds.size.width), (px(26.0), px(32.0)));
            });
        });
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
        });
        let calls: Vec<String> = events
            .events_of("ime.call")
            .iter()
            .map(|event| event["data"]["call"].as_str().unwrap().to_owned())
            .collect();
        assert_eq!(
            calls,
            [
                "replace",
                "replace_and_mark",
                "unmark",
                "replace_and_mark",
                "replace_and_mark",
                "replace"
            ]
        );
    }
}
