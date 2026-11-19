//! The editing model behind the probe's instrumented text field.
//!
//! GPUI delivers input-method activity as a handful of operations on UTF-16
//! ranges: replace the marked or selected text, replace and keep it marked
//! (the preedit string), unmark (commit in place). [`ImeBuffer`] applies them
//! to a `String` so a test can replay a Japanese composition and check what
//! the field holds at each step.

use std::ops::Range;

/// Text, a selection and an optional marked (preedit) range.
///
/// Ranges are stored as UTF-8 byte offsets, always on character boundaries.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ImeBuffer {
    text: String,
    selection: Range<usize>,
    marked: Option<Range<usize>>,
}

impl ImeBuffer {
    /// An empty buffer with the cursor at the start.
    pub fn new() -> Self {
        Self::default()
    }

    /// The text, including any marked preedit text.
    pub fn text(&self) -> &str {
        &self.text
    }

    /// The text before, inside and after the marked range; the middle is
    /// empty when nothing is marked.
    pub fn split_marked(&self) -> (&str, &str, &str) {
        match &self.marked {
            Some(marked) => (
                &self.text[..marked.start],
                &self.text[marked.clone()],
                &self.text[marked.end..],
            ),
            None => (&self.text, "", ""),
        }
    }

    /// The selection in UTF-16 units.
    pub fn selection_utf16(&self) -> Range<usize> {
        self.to_utf16_range(&self.selection)
    }

    /// The marked range in UTF-16 units, if any.
    pub fn marked_utf16(&self) -> Option<Range<usize>> {
        self.marked.as_ref().map(|range| self.to_utf16_range(range))
    }

    /// The text in a UTF-16 range, clamped to the buffer, and the range
    /// actually returned.
    pub fn text_for_range(&self, range: Range<usize>) -> (String, Range<usize>) {
        let bytes = self.to_bytes_range(&range);
        (
            self.text[bytes.clone()].to_owned(),
            self.to_utf16_range(&bytes),
        )
    }

    /// The length in UTF-16 units.
    pub fn len_utf16(&self) -> usize {
        self.text.encode_utf16().count()
    }

    /// Commit the marked text where it stands.
    pub fn unmark(&mut self) {
        self.marked = None;
    }

    /// Replace a range with `new_text` and commit it. Without a range the
    /// marked text is replaced, or the selection when nothing is marked.
    pub fn replace(&mut self, range: Option<Range<usize>>, new_text: &str) {
        let bytes = self.target(range);
        self.splice(&bytes, new_text);
        let end = bytes.start + new_text.len();
        self.selection = end..end;
        self.marked = None;
    }

    /// Replace a range with preedit text and mark it. `selected` is the
    /// cursor or selection inside `new_text`, in UTF-16 units relative to its
    /// start; without it the cursor goes to the end. Empty preedit text ends
    /// the composition, which is how an input method cancels.
    pub fn replace_and_mark(
        &mut self,
        range: Option<Range<usize>>,
        new_text: &str,
        selected: Option<Range<usize>>,
    ) {
        let bytes = self.target(range);
        self.splice(&bytes, new_text);
        let start = bytes.start;
        let end = start + new_text.len();
        self.marked = (!new_text.is_empty()).then_some(start..end);
        self.selection = match selected {
            Some(inside) => {
                let local = Self::utf16_to_byte(new_text, inside.start)
                    ..Self::utf16_to_byte(new_text, inside.end);
                start + local.start..start + local.end
            }
            None => end..end,
        };
    }

    fn target(&self, range: Option<Range<usize>>) -> Range<usize> {
        match range {
            Some(range) => self.to_bytes_range(&range),
            None => self
                .marked
                .clone()
                .unwrap_or_else(|| self.selection.clone()),
        }
    }

    fn splice(&mut self, bytes: &Range<usize>, new_text: &str) {
        self.text.replace_range(bytes.clone(), new_text);
    }

    fn to_bytes_range(&self, range: &Range<usize>) -> Range<usize> {
        let start = Self::utf16_to_byte(&self.text, range.start);
        let end = Self::utf16_to_byte(&self.text, range.end).max(start);
        start..end
    }

    fn to_utf16_range(&self, bytes: &Range<usize>) -> Range<usize> {
        Self::byte_to_utf16(&self.text, bytes.start)..Self::byte_to_utf16(&self.text, bytes.end)
    }

    /// The byte offset of a UTF-16 offset, clamped to the text and rounded
    /// down to a character boundary.
    fn utf16_to_byte(text: &str, offset: usize) -> usize {
        let mut units = 0;
        for (index, ch) in text.char_indices() {
            if units + ch.len_utf16() > offset {
                return index;
            }
            units += ch.len_utf16();
        }
        text.len()
    }

    fn byte_to_utf16(text: &str, byte: usize) -> usize {
        text[..byte.min(text.len())].encode_utf16().count()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typing_commits_text_and_moves_the_cursor() {
        let mut buffer = ImeBuffer::new();
        buffer.replace(None, "abc");
        assert_eq!(buffer.text(), "abc");
        assert_eq!(buffer.selection_utf16(), 3..3);
        assert_eq!(buffer.marked_utf16(), None);
    }

    #[test]
    fn a_japanese_composition_replaces_the_preedit_at_each_step_and_commits() {
        let mut buffer = ImeBuffer::new();
        buffer.replace(None, "本:");
        for preedit in ["に", "にほ", "にほん"] {
            buffer.replace_and_mark(None, preedit, None);
            assert_eq!(buffer.marked_utf16(), Some(2..2 + preedit.chars().count()));
        }
        assert_eq!(buffer.text(), "本:にほん");
        buffer.replace(None, "日本");
        assert_eq!(buffer.text(), "本:日本");
        assert_eq!(buffer.marked_utf16(), None);
        assert_eq!(buffer.selection_utf16(), 4..4);
    }

    #[test]
    fn cancelling_a_composition_removes_the_preedit_and_leaves_the_rest() {
        let mut buffer = ImeBuffer::new();
        buffer.replace(None, "ab");
        buffer.replace_and_mark(None, "にほん", None);
        buffer.replace_and_mark(None, "", None);
        assert_eq!(buffer.text(), "ab");
        assert_eq!(buffer.marked_utf16(), None);
        assert_eq!(buffer.selection_utf16(), 2..2);
    }

    #[test]
    fn unmark_commits_the_preedit_in_place() {
        let mut buffer = ImeBuffer::new();
        buffer.replace_and_mark(None, "かな", None);
        buffer.unmark();
        assert_eq!(buffer.text(), "かな");
        assert_eq!(buffer.marked_utf16(), None);
    }

    #[test]
    fn the_cursor_inside_the_preedit_is_relative_to_its_start() {
        let mut buffer = ImeBuffer::new();
        buffer.replace(None, "x");
        buffer.replace_and_mark(None, "にほん", Some(1..2));
        assert_eq!(buffer.selection_utf16(), 2..3);
    }

    #[test]
    fn split_marked_separates_before_preedit_and_after() {
        let mut buffer = ImeBuffer::new();
        buffer.replace(None, "ab");
        buffer.replace(Some(1..1), "XY");
        buffer.replace_and_mark(Some(1..3), "にほ", None);
        assert_eq!(buffer.split_marked(), ("a", "にほ", "b"));
        buffer.unmark();
        assert_eq!(buffer.split_marked(), ("aにほb", "", ""));
    }

    #[test]
    fn utf16_offsets_count_surrogate_pairs_as_two_units() {
        let mut buffer = ImeBuffer::new();
        buffer.replace(None, "a😀b");
        assert_eq!(buffer.len_utf16(), 4);
        assert_eq!(buffer.selection_utf16(), 4..4);
        assert_eq!(buffer.text_for_range(1..3), ("😀".to_owned(), 1..3));
    }

    #[test]
    fn a_range_that_splits_a_surrogate_pair_rounds_down_to_a_boundary() {
        let mut buffer = ImeBuffer::new();
        buffer.replace(None, "a😀b");
        assert_eq!(buffer.text_for_range(2..4), ("😀b".to_owned(), 1..4));
    }

    #[test]
    fn ranges_past_the_end_clamp_and_reversed_ranges_become_empty() {
        let mut buffer = ImeBuffer::new();
        buffer.replace(None, "abc");
        assert_eq!(buffer.text_for_range(1..99), ("bc".to_owned(), 1..3));
        let (start, end) = (3, 1);
        assert_eq!(buffer.text_for_range(start..end), (String::new(), 3..3));
        buffer.replace(Some(99..120), "!");
        assert_eq!(buffer.text(), "abc!");
    }

    #[test]
    fn replacing_an_explicit_range_overrides_the_marked_text() {
        let mut buffer = ImeBuffer::new();
        buffer.replace(None, "abcd");
        buffer.replace_and_mark(Some(2..4), "ZZ", None);
        buffer.replace(Some(0..1), "Q");
        assert_eq!(buffer.text(), "QbZZ");
        assert_eq!(buffer.marked_utf16(), None);
    }

    #[test]
    fn replacing_without_a_range_replaces_the_selection() {
        let mut buffer = ImeBuffer::new();
        buffer.replace(None, "abc");
        buffer.replace(Some(1..3), "");
        buffer.replace(None, "Z");
        assert_eq!(buffer.text(), "aZ");
    }
}
