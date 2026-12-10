//! Text, selection and undo history for the spike's text fields and the Scratchpad.
//!
//! Offsets are UTF-8 byte offsets that always sit on a grapheme boundary, so a caret
//! never lands inside "é" written as e + combining accent, or inside an emoji
//! sequence. Windows' input methods speak UTF-16, so conversions live here too.
//! It has no GPUI types, so it is tested on any OS.

use std::ops::Range;
use std::time::{Duration, Instant};

use unicode_segmentation::UnicodeSegmentation;

/// Typing within this long of the last keystroke joins the same Undo step.
const TYPING_GROUP: Duration = Duration::from_millis(1_000);
const UNDO_LIMIT: usize = 500;

/// Where an edit came from, which decides how edits group into Undo steps.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EditKind {
    /// Characters typed one at a time; runs of them undo together.
    Typing,
    /// Backspace or Delete; runs of them undo together.
    Deleting,
    /// Text from an input method still being composed; the whole composition is one step.
    Composing,
    /// Paste, cut, a newline or anything else; always its own step.
    Other,
}

#[derive(Clone, Debug)]
struct Edit {
    /// Start of the replaced range, in the text before this edit.
    start: usize,
    old: String,
    new: String,
}

#[derive(Clone, Debug)]
struct Group {
    edits: Vec<Edit>,
    kind: EditKind,
    selection_before: (Range<usize>, bool),
    selection_after: (Range<usize>, bool),
    at: Instant,
}

#[derive(Clone, Debug)]
pub struct TextBuffer {
    text: String,
    selection: Range<usize>,
    reversed: bool,
    marked: Option<Range<usize>>,
    undo: Vec<Group>,
    redo: Vec<Group>,
    /// Changes whenever the text changes, so layouts know when they are stale.
    version: u64,
    /// Set by the next edit so it never joins the previous Undo step.
    break_group: bool,
}

impl Default for TextBuffer {
    fn default() -> Self {
        Self::new("")
    }
}

impl TextBuffer {
    pub fn new(text: &str) -> Self {
        Self {
            text: text.to_string(),
            selection: 0..0,
            reversed: false,
            marked: None,
            undo: Vec::new(),
            redo: Vec::new(),
            version: 0,
            break_group: false,
        }
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn len(&self) -> usize {
        self.text.len()
    }

    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    pub fn version(&self) -> u64 {
        self.version
    }

    pub fn selection(&self) -> Range<usize> {
        self.selection.clone()
    }

    pub fn is_reversed(&self) -> bool {
        self.reversed
    }

    pub fn marked(&self) -> Option<Range<usize>> {
        self.marked.clone()
    }

    /// The end of the selection that moves: where the caret is drawn.
    pub fn cursor(&self) -> usize {
        if self.reversed {
            self.selection.start
        } else {
            self.selection.end
        }
    }

    /// The end of the selection that stays put.
    pub fn anchor(&self) -> usize {
        if self.reversed {
            self.selection.end
        } else {
            self.selection.start
        }
    }

    pub fn selected_text(&self) -> &str {
        &self.text[self.selection.clone()]
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    /// Replaces everything without an Undo step, as when a file is loaded.
    pub fn set_text(&mut self, text: &str) {
        self.text = text.to_string();
        self.selection = 0..0;
        self.reversed = false;
        self.marked = None;
        self.undo.clear();
        self.redo.clear();
        self.version += 1;
    }

    /// Keeps the next edit out of the current Undo step (after a caret move, say).
    pub fn break_undo_group(&mut self) {
        self.break_group = true;
    }

    fn clamp(&self, offset: usize) -> usize {
        let mut offset = offset.min(self.text.len());
        while !self.text.is_char_boundary(offset) {
            offset -= 1;
        }
        offset
    }

    pub fn move_to(&mut self, offset: usize) {
        let offset = self.clamp(offset);
        self.selection = offset..offset;
        self.reversed = false;
        self.break_group = true;
    }

    /// Moves the caret end of the selection, keeping the anchor.
    pub fn select_to(&mut self, offset: usize) {
        let offset = self.clamp(offset);
        let anchor = self.anchor();
        if offset < anchor {
            self.selection = offset..anchor;
            self.reversed = true;
        } else {
            self.selection = anchor..offset;
            self.reversed = false;
        }
        self.break_group = true;
    }

    pub fn select_range(&mut self, range: Range<usize>, reversed: bool) {
        let start = self.clamp(range.start);
        let end = self.clamp(range.end);
        self.selection = start.min(end)..start.max(end);
        self.reversed = reversed && start != end;
        self.break_group = true;
    }

    pub fn select_all(&mut self) {
        self.select_range(0..self.text.len(), false);
    }

    pub fn previous_boundary(&self, offset: usize) -> usize {
        self.text
            .grapheme_indices(true)
            .rev()
            .find_map(|(ix, _)| (ix < offset).then_some(ix))
            .unwrap_or(0)
    }

    pub fn next_boundary(&self, offset: usize) -> usize {
        self.text
            .grapheme_indices(true)
            .find_map(|(ix, _)| (ix > offset).then_some(ix))
            .unwrap_or(self.text.len())
    }

    /// Start of the word before `offset` (Ctrl+Left).
    pub fn previous_word_start(&self, offset: usize) -> usize {
        self.text
            .split_word_bound_indices()
            .filter(|(_, word)| word.chars().any(char::is_alphanumeric))
            .map(|(ix, _)| ix)
            .take_while(|ix| *ix < offset)
            .last()
            .unwrap_or(0)
    }

    /// End of the word after `offset` (Ctrl+Right).
    pub fn next_word_end(&self, offset: usize) -> usize {
        self.text
            .split_word_bound_indices()
            .filter(|(_, word)| word.chars().any(char::is_alphanumeric))
            .map(|(ix, word)| ix + word.len())
            .find(|end| *end > offset)
            .unwrap_or(self.text.len())
    }

    /// The word around `offset`, for a double click.
    pub fn word_range_at(&self, offset: usize) -> Range<usize> {
        for (ix, word) in self.text.split_word_bound_indices() {
            let end = ix + word.len();
            if offset >= ix && offset < end {
                return ix..end;
            }
        }
        offset..offset
    }

    pub fn line_start(&self, offset: usize) -> usize {
        self.text[..self.clamp(offset)]
            .rfind('\n')
            .map(|ix| ix + 1)
            .unwrap_or(0)
    }

    pub fn line_end(&self, offset: usize) -> usize {
        let offset = self.clamp(offset);
        self.text[offset..]
            .find('\n')
            .map(|ix| offset + ix)
            .unwrap_or(self.text.len())
    }

    /// Replaces `range` (or the marked text, or the selection) with `new_text`,
    /// recording an Undo step, and puts the caret after it.
    pub fn replace(&mut self, range: Option<Range<usize>>, new_text: &str, kind: EditKind) {
        let range = range
            .or_else(|| self.marked.clone())
            .unwrap_or_else(|| self.selection.clone());
        let start = self.clamp(range.start);
        let end = self.clamp(range.end.max(start));
        self.apply(start..end, new_text, kind);
        let caret = start + new_text.len();
        self.selection = caret..caret;
        self.reversed = false;
        self.marked = None;
        self.finish_group();
        // A committed composition, a paste or a newline ends its Undo step.
        if kind != EditKind::Typing && kind != EditKind::Deleting {
            self.break_group = true;
        }
    }

    /// Replaces text with input-method text that is still being composed, and marks it.
    /// `selected` is the caret or selection inside `new_text`, in bytes.
    pub fn replace_and_mark(
        &mut self,
        range: Option<Range<usize>>,
        new_text: &str,
        selected: Option<Range<usize>>,
    ) {
        let range = range
            .or_else(|| self.marked.clone())
            .unwrap_or_else(|| self.selection.clone());
        let start = self.clamp(range.start);
        let end = self.clamp(range.end.max(start));
        self.apply(start..end, new_text, EditKind::Composing);
        self.marked = (!new_text.is_empty()).then(|| start..start + new_text.len());
        let selected = selected.unwrap_or(new_text.len()..new_text.len());
        let a = self.clamp(start + selected.start.min(new_text.len()));
        let b = self.clamp(start + selected.end.min(new_text.len()));
        self.selection = a.min(b)..a.max(b);
        self.reversed = false;
        self.finish_group();
    }

    /// Ends a composition, keeping its text as typed.
    pub fn unmark(&mut self) {
        self.marked = None;
        self.break_group = true;
    }

    fn apply(&mut self, range: Range<usize>, new_text: &str, kind: EditKind) {
        let old = self.text[range.clone()].to_string();
        if old.is_empty() && new_text.is_empty() {
            return;
        }
        let selection_before = (self.selection.clone(), self.reversed);
        self.text.replace_range(range.clone(), new_text);
        self.version += 1;
        self.redo.clear();
        let edit = Edit {
            start: range.start,
            old,
            new: new_text.to_string(),
        };
        let now = Instant::now();
        let joins = !self.break_group
            && self.undo.last().is_some_and(|group| {
                group.kind == kind
                    && match kind {
                        EditKind::Composing => true,
                        EditKind::Typing => now.duration_since(group.at) < TYPING_GROUP,
                        EditKind::Deleting => now.duration_since(group.at) < TYPING_GROUP,
                        EditKind::Other => false,
                    }
            });
        if joins {
            let group = self.undo.last_mut().expect("checked above");
            group.edits.push(edit);
            group.at = now;
        } else {
            self.undo.push(Group {
                edits: vec![edit],
                kind,
                selection_before: selection_before.clone(),
                selection_after: selection_before,
                at: now,
            });
            if self.undo.len() > UNDO_LIMIT {
                self.undo.remove(0);
            }
        }
        // A space ends a typing run, so the next word starts its own step.
        self.break_group = kind == EditKind::Typing && new_text.contains(char::is_whitespace);
    }

    fn finish_group(&mut self) {
        let selection = (self.selection.clone(), self.reversed);
        if let Some(group) = self.undo.last_mut() {
            group.selection_after = selection;
        }
    }

    pub fn undo(&mut self) -> bool {
        let Some(group) = self.undo.pop() else {
            return false;
        };
        for edit in group.edits.iter().rev() {
            let range = edit.start..edit.start + edit.new.len();
            self.text.replace_range(range, &edit.old);
        }
        self.version += 1;
        self.marked = None;
        (self.selection, self.reversed) = group.selection_before.clone();
        self.redo.push(group);
        self.break_group = true;
        true
    }

    pub fn redo(&mut self) -> bool {
        let Some(group) = self.redo.pop() else {
            return false;
        };
        for edit in &group.edits {
            let range = edit.start..edit.start + edit.old.len();
            self.text.replace_range(range, &edit.new);
        }
        self.version += 1;
        self.marked = None;
        (self.selection, self.reversed) = group.selection_after.clone();
        self.undo.push(group);
        self.break_group = true;
        true
    }

    pub fn offset_to_utf16(&self, offset: usize) -> usize {
        self.text[..self.clamp(offset)].encode_utf16().count()
    }

    pub fn offset_from_utf16(&self, offset: usize) -> usize {
        let mut utf16 = 0;
        for (ix, ch) in self.text.char_indices() {
            if utf16 >= offset {
                return ix;
            }
            utf16 += ch.len_utf16();
        }
        self.text.len()
    }

    pub fn range_to_utf16(&self, range: &Range<usize>) -> Range<usize> {
        self.offset_to_utf16(range.start)..self.offset_to_utf16(range.end)
    }

    pub fn range_from_utf16(&self, range: &Range<usize>) -> Range<usize> {
        self.offset_from_utf16(range.start)..self.offset_from_utf16(range.end)
    }

    pub fn utf16_len(&self) -> usize {
        self.text.encode_utf16().count()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn typed(buffer: &mut TextBuffer, text: &str) {
        for g in text.graphemes(true) {
            buffer.replace(None, g, EditKind::Typing);
        }
    }

    #[test]
    fn typing_groups_by_word_and_undoes_and_redoes() {
        let mut b = TextBuffer::new("");
        typed(&mut b, "Hello world");
        assert_eq!(b.text(), "Hello world");
        assert!(b.undo());
        assert_eq!(b.text(), "Hello ");
        assert!(b.undo());
        assert_eq!(b.text(), "");
        assert!(!b.undo());
        assert!(b.redo());
        assert_eq!(b.text(), "Hello ");
        assert_eq!(b.cursor(), 6);
        assert!(b.redo());
        assert_eq!(b.text(), "Hello world");
        assert!(!b.redo());
    }

    #[test]
    fn caret_moves_split_undo_steps_and_selection_replaces() {
        let mut b = TextBuffer::new("");
        typed(&mut b, "abc");
        b.move_to(1);
        typed(&mut b, "X");
        assert_eq!(b.text(), "aXbc");
        b.select_range(0..2, false);
        b.replace(None, "日本", EditKind::Other);
        assert_eq!(b.text(), "日本bc");
        assert_eq!(b.cursor(), 6);
        b.undo();
        assert_eq!(b.text(), "aXbc");
        assert_eq!(b.selection(), 0..2);
        b.undo();
        assert_eq!(b.text(), "abc");
    }

    #[test]
    fn graphemes_and_words() {
        let b = TextBuffer::new("e\u{301}🙂 Grüße, ça va");
        assert_eq!(b.next_boundary(0), 3, "e + combining accent is one step");
        assert_eq!(b.next_boundary(3), 7, "the emoji is one step");
        assert_eq!(b.previous_boundary(7), 3);
        let g = b.text().find("Grüße").unwrap();
        assert_eq!(b.next_word_end(g), g + "Grüße".len());
        assert_eq!(b.previous_word_start(g + 3), g);
        assert_eq!(b.word_range_at(g + 2), g..g + "Grüße".len());
    }

    #[test]
    fn lines() {
        let b = TextBuffer::new("one\ntwo\n\nfour");
        assert_eq!(b.line_start(5), 4);
        assert_eq!(b.line_end(5), 7);
        assert_eq!(b.line_start(8), 8);
        assert_eq!(b.line_end(8), 8);
        assert_eq!(b.line_end(10), 13);
    }

    #[test]
    fn composition_is_one_undo_step() {
        let mut b = TextBuffer::new("A");
        b.move_to(1);
        b.replace_and_mark(None, "n", None);
        b.replace_and_mark(None, "に", None);
        b.replace_and_mark(None, "にほ", None);
        b.replace_and_mark(None, "日本", Some(6..6));
        assert_eq!(b.marked(), Some(1..7));
        b.replace(None, "日本", EditKind::Composing);
        assert_eq!(b.text(), "A日本");
        assert_eq!(b.marked(), None);
        b.undo();
        assert_eq!(b.text(), "A");
    }

    #[test]
    fn utf16_offsets() {
        let b = TextBuffer::new("e🙂漢");
        assert_eq!(b.utf16_len(), 4);
        assert_eq!(b.range_from_utf16(&(1..3)), 1..5);
        assert_eq!(b.range_to_utf16(&(1..5)), 1..3);
        assert_eq!(b.offset_from_utf16(99), b.len());
    }

    #[test]
    fn deleting_runs_group() {
        let mut b = TextBuffer::new("abcdef");
        b.move_to(6);
        for _ in 0..3 {
            let prev = b.previous_boundary(b.cursor());
            b.replace(Some(prev..b.cursor()), "", EditKind::Deleting);
        }
        assert_eq!(b.text(), "abc");
        b.undo();
        assert_eq!(b.text(), "abcdef");
        assert_eq!(b.cursor(), 6);
    }
}
