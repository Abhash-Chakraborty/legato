//! A text field built on GPUI's text input primitives: one line for the Dictionary's
//! fields, many lines (soft-wrapped) for the Scratchpad.
//!
//! GPUI at the pinned revision has no ready-made text widget outside Zed's editor. It
//! gives the pieces: `EntityInputHandler` (the bridge to Windows' input methods through
//! IMM32), text shaping and wrapping, focus, key bindings and AccessKit. This file puts
//! them together the way `examples/input.rs` does, extended to many lines, wrapping,
//! scrolling, word moves, undo and an accessibility text tree.

use std::{cell::RefCell, ops::Range, rc::Rc};

use gpui::{
    App, Bounds, ClipboardItem, ContentMask, Context, CursorStyle, Element, ElementId,
    ElementInputHandler, Entity, EntityInputHandler, EventEmitter, FocusHandle, Focusable,
    GlobalElementId, Hsla, InspectorElementId, KeyBinding, LayoutId, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, PaintQuad, Pixels, Point, Role, ScrollEvent, SharedString, Style,
    TextAlign, TextRun, UTF16Selection, UnderlineStyle, Window, WrappedLine, accesskit, actions,
    div, fill, point, prelude::*, px, relative, size,
};
use unicode_segmentation::UnicodeSegmentation;

use crate::text_buffer::{EditKind, TextBuffer};
use crate::theme::{Hue, Theme};

actions!(
    text_field,
    [
        Backspace,
        Delete,
        DeleteWordLeft,
        DeleteWordRight,
        Left,
        Right,
        Up,
        Down,
        SelectLeft,
        SelectRight,
        SelectUp,
        SelectDown,
        WordLeft,
        WordRight,
        SelectWordLeft,
        SelectWordRight,
        Home,
        End,
        SelectHome,
        SelectEnd,
        DocumentStart,
        DocumentEnd,
        SelectDocumentStart,
        SelectDocumentEnd,
        PageUp,
        PageDown,
        SelectAll,
        Copy,
        Cut,
        Paste,
        Undo,
        Redo,
        Enter,
        InsertNewline,
        Escape,
    ]
);

pub const KEY_CONTEXT: &str = "TextField";

pub fn bind_keys(cx: &mut App) {
    let c = Some(KEY_CONTEXT);
    cx.bind_keys([
        KeyBinding::new("backspace", Backspace, c),
        KeyBinding::new("shift-backspace", Backspace, c),
        KeyBinding::new("delete", Delete, c),
        KeyBinding::new("ctrl-backspace", DeleteWordLeft, c),
        KeyBinding::new("ctrl-delete", DeleteWordRight, c),
        KeyBinding::new("left", Left, c),
        KeyBinding::new("right", Right, c),
        KeyBinding::new("up", Up, c),
        KeyBinding::new("down", Down, c),
        KeyBinding::new("shift-left", SelectLeft, c),
        KeyBinding::new("shift-right", SelectRight, c),
        KeyBinding::new("shift-up", SelectUp, c),
        KeyBinding::new("shift-down", SelectDown, c),
        KeyBinding::new("ctrl-left", WordLeft, c),
        KeyBinding::new("ctrl-right", WordRight, c),
        KeyBinding::new("ctrl-shift-left", SelectWordLeft, c),
        KeyBinding::new("ctrl-shift-right", SelectWordRight, c),
        KeyBinding::new("home", Home, c),
        KeyBinding::new("end", End, c),
        KeyBinding::new("shift-home", SelectHome, c),
        KeyBinding::new("shift-end", SelectEnd, c),
        KeyBinding::new("ctrl-home", DocumentStart, c),
        KeyBinding::new("ctrl-end", DocumentEnd, c),
        KeyBinding::new("ctrl-shift-home", SelectDocumentStart, c),
        KeyBinding::new("ctrl-shift-end", SelectDocumentEnd, c),
        KeyBinding::new("pageup", PageUp, c),
        KeyBinding::new("pagedown", PageDown, c),
        KeyBinding::new("ctrl-a", SelectAll, c),
        KeyBinding::new("ctrl-c", Copy, c),
        KeyBinding::new("ctrl-insert", Copy, c),
        KeyBinding::new("ctrl-x", Cut, c),
        KeyBinding::new("shift-delete", Cut, c),
        KeyBinding::new("ctrl-v", Paste, c),
        KeyBinding::new("shift-insert", Paste, c),
        KeyBinding::new("ctrl-z", Undo, c),
        KeyBinding::new("ctrl-y", Redo, c),
        KeyBinding::new("ctrl-shift-z", Redo, c),
        KeyBinding::new("enter", Enter, c),
        KeyBinding::new("shift-enter", InsertNewline, c),
        KeyBinding::new("escape", Escape, c),
    ]);
}

pub enum FieldEvent {
    /// The text changed (typing, paste, undo, an input method).
    Changed,
    /// Enter in a one-line field.
    Submit,
    Escape,
}

/// A line of the last layout: where it starts in the text and where it sits.
struct LaidLine {
    start: usize,
    /// End of the line's text, before its line break.
    end: usize,
    top: Pixels,
    height: Pixels,
    shaped: WrappedLine,
}

struct FieldLayout {
    /// The element's own bounds: the viewport.
    bounds: Bounds<Pixels>,
    /// Where the text's top-left corner is, after scrolling.
    origin: Point<Pixels>,
    line_height: Pixels,
    lines: Vec<LaidLine>,
    content_height: Pixels,
    /// The buffer version this layout was made from.
    version: u64,
    /// The layout shows the placeholder, so every offset maps to the start.
    placeholder: bool,
}

pub struct TextField {
    pub(crate) focus_handle: FocusHandle,
    buffer: TextBuffer,
    shared_text: SharedString,
    multiline: bool,
    placeholder: SharedString,
    label: SharedString,
    automation_id: SharedString,
    hue: Hue,
    layout: Option<Rc<FieldLayout>>,
    /// x for one line, y for many lines; positive means scrolled right or down.
    scroll: Point<Pixels>,
    autoscroll: bool,
    selecting: bool,
    goal_x: Option<Pixels>,
    /// The accessibility text runs of the last frame and the offsets their lines start at.
    a11y_runs: Rc<RefCell<Vec<(accesskit::NodeId, usize)>>>,
}

impl EventEmitter<FieldEvent> for TextField {}

impl Focusable for TextField {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl TextField {
    pub fn new(
        multiline: bool,
        automation_id: &str,
        label: &str,
        placeholder: &str,
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            focus_handle: cx.focus_handle().tab_stop(true),
            buffer: TextBuffer::default(),
            shared_text: SharedString::default(),
            multiline,
            placeholder: SharedString::from(placeholder.to_string()),
            label: SharedString::from(label.to_string()),
            automation_id: SharedString::from(automation_id.to_string()),
            hue: Hue::Brand,
            layout: None,
            scroll: Point::default(),
            autoscroll: false,
            selecting: false,
            goal_x: None,
            a11y_runs: Rc::default(),
        }
    }

    /// Uses a page's colour for the focus border and caret.
    pub fn with_hue(mut self, hue: Hue) -> Self {
        self.hue = hue;
        self
    }

    pub fn text(&self) -> &str {
        self.buffer.text()
    }

    pub fn buffer(&self) -> &TextBuffer {
        &self.buffer
    }

    /// Replaces the text without an Undo step (loading a file or a selected word).
    pub fn set_text(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.buffer.set_text(text);
        self.buffer.move_to(text.len());
        self.scroll = Point::default();
        self.after_change(window, cx, false);
    }

    pub fn set_placeholder(&mut self, placeholder: &str, cx: &mut Context<Self>) {
        self.placeholder = SharedString::from(placeholder.to_string());
        cx.notify();
    }

    pub fn select_all_text(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.buffer.select_all();
        self.after_selection(window, cx);
    }

    /// Inserts text at the caret as if it had been typed or pasted.
    pub fn insert(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.normalise(text);
        self.buffer.replace(None, &text, EditKind::Other);
        self.after_change(window, cx, true);
    }

    pub fn undo(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let undone = self.buffer.undo();
        if undone {
            self.after_change(window, cx, true);
        }
        undone
    }

    pub fn redo(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let redone = self.buffer.redo();
        if redone {
            self.after_change(window, cx, true);
        }
        redone
    }

    fn normalise(&self, text: &str) -> String {
        let text = text.replace("\r\n", "\n").replace('\r', "\n");
        if self.multiline {
            text
        } else {
            text.replace('\n', " ")
        }
    }

    fn after_change(&mut self, window: &mut Window, cx: &mut Context<Self>, emit: bool) {
        self.shared_text = SharedString::from(self.buffer.text().to_string());
        self.autoscroll = true;
        self.goal_x = None;
        window.notify_text_input_changed(&self.focus_handle);
        if emit {
            cx.emit(FieldEvent::Changed);
        }
        cx.notify();
    }

    fn after_selection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.autoscroll = true;
        window.notify_text_selection_changed(&self.focus_handle);
        cx.notify();
    }

    fn move_to(&mut self, offset: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.buffer.move_to(offset);
        self.goal_x = None;
        self.after_selection(window, cx);
    }

    fn select_to(&mut self, offset: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.buffer.select_to(offset);
        self.goal_x = None;
        self.after_selection(window, cx);
    }

    fn left(&mut self, _: &Left, window: &mut Window, cx: &mut Context<Self>) {
        let selection = self.buffer.selection();
        let target = if selection.is_empty() {
            self.buffer.previous_boundary(self.buffer.cursor())
        } else {
            selection.start
        };
        self.move_to(target, window, cx);
    }

    fn right(&mut self, _: &Right, window: &mut Window, cx: &mut Context<Self>) {
        let selection = self.buffer.selection();
        let target = if selection.is_empty() {
            self.buffer.next_boundary(self.buffer.cursor())
        } else {
            selection.end
        };
        self.move_to(target, window, cx);
    }

    fn select_left(&mut self, _: &SelectLeft, window: &mut Window, cx: &mut Context<Self>) {
        let target = self.buffer.previous_boundary(self.buffer.cursor());
        self.select_to(target, window, cx);
    }

    fn select_right(&mut self, _: &SelectRight, window: &mut Window, cx: &mut Context<Self>) {
        let target = self.buffer.next_boundary(self.buffer.cursor());
        self.select_to(target, window, cx);
    }

    fn word_left(&mut self, _: &WordLeft, window: &mut Window, cx: &mut Context<Self>) {
        let target = self.buffer.previous_word_start(self.buffer.cursor());
        self.move_to(target, window, cx);
    }

    fn word_right(&mut self, _: &WordRight, window: &mut Window, cx: &mut Context<Self>) {
        let target = self.buffer.next_word_end(self.buffer.cursor());
        self.move_to(target, window, cx);
    }

    fn select_word_left(
        &mut self,
        _: &SelectWordLeft,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let target = self.buffer.previous_word_start(self.buffer.cursor());
        self.select_to(target, window, cx);
    }

    fn select_word_right(
        &mut self,
        _: &SelectWordRight,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let target = self.buffer.next_word_end(self.buffer.cursor());
        self.select_to(target, window, cx);
    }

    fn home(&mut self, _: &Home, window: &mut Window, cx: &mut Context<Self>) {
        let target = self.buffer.line_start(self.buffer.cursor());
        self.move_to(target, window, cx);
    }

    fn end(&mut self, _: &End, window: &mut Window, cx: &mut Context<Self>) {
        let target = self.buffer.line_end(self.buffer.cursor());
        self.move_to(target, window, cx);
    }

    fn select_home(&mut self, _: &SelectHome, window: &mut Window, cx: &mut Context<Self>) {
        let target = self.buffer.line_start(self.buffer.cursor());
        self.select_to(target, window, cx);
    }

    fn select_end(&mut self, _: &SelectEnd, window: &mut Window, cx: &mut Context<Self>) {
        let target = self.buffer.line_end(self.buffer.cursor());
        self.select_to(target, window, cx);
    }

    fn document_start(&mut self, _: &DocumentStart, window: &mut Window, cx: &mut Context<Self>) {
        self.move_to(0, window, cx);
    }

    fn document_end(&mut self, _: &DocumentEnd, window: &mut Window, cx: &mut Context<Self>) {
        self.move_to(self.buffer.len(), window, cx);
    }

    fn select_document_start(
        &mut self,
        _: &SelectDocumentStart,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.select_to(0, window, cx);
    }

    fn select_document_end(
        &mut self,
        _: &SelectDocumentEnd,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.select_to(self.buffer.len(), window, cx);
    }

    /// Moves the caret `rows` visual rows up (negative) or down, keeping its x.
    fn vertical(&mut self, rows: f32, select: bool, window: &mut Window, cx: &mut Context<Self>) {
        if !self.multiline {
            cx.propagate();
            return;
        }
        let Some(layout) = self.layout.clone() else {
            return;
        };
        let caret = position_for_offset(&layout, self.buffer.cursor());
        let goal_x = self.goal_x.unwrap_or(caret.x);
        let target_y = caret.y + layout.line_height * rows + layout.line_height / 2.;
        let target = if target_y < px(0.) {
            0
        } else if target_y >= layout.content_height {
            self.buffer.len()
        } else {
            offset_for_position(&layout, point(goal_x, target_y))
        };
        if select {
            self.buffer.select_to(target);
        } else {
            self.buffer.move_to(target);
        }
        self.goal_x = Some(goal_x);
        self.after_selection(window, cx);
    }

    fn up(&mut self, _: &Up, window: &mut Window, cx: &mut Context<Self>) {
        self.vertical(-1., false, window, cx);
    }

    fn down(&mut self, _: &Down, window: &mut Window, cx: &mut Context<Self>) {
        self.vertical(1., false, window, cx);
    }

    fn select_up(&mut self, _: &SelectUp, window: &mut Window, cx: &mut Context<Self>) {
        self.vertical(-1., true, window, cx);
    }

    fn select_down(&mut self, _: &SelectDown, window: &mut Window, cx: &mut Context<Self>) {
        self.vertical(1., true, window, cx);
    }

    fn page_rows(&self) -> f32 {
        self.layout
            .as_ref()
            .map(|l| (l.bounds.size.height / l.line_height).floor().max(1.))
            .unwrap_or(10.)
    }

    fn page_up(&mut self, _: &PageUp, window: &mut Window, cx: &mut Context<Self>) {
        let rows = self.page_rows();
        self.vertical(-rows, false, window, cx);
    }

    fn page_down(&mut self, _: &PageDown, window: &mut Window, cx: &mut Context<Self>) {
        let rows = self.page_rows();
        self.vertical(rows, false, window, cx);
    }

    fn select_all(&mut self, _: &SelectAll, window: &mut Window, cx: &mut Context<Self>) {
        self.select_all_text(window, cx);
    }

    fn backspace(&mut self, _: &Backspace, window: &mut Window, cx: &mut Context<Self>) {
        let mut range = self.buffer.selection();
        if range.is_empty() {
            let start = self.buffer.previous_boundary(range.start);
            if start == range.start {
                window.play_system_bell();
                return;
            }
            range = start..range.end;
        }
        self.buffer.replace(Some(range), "", EditKind::Deleting);
        self.after_change(window, cx, true);
    }

    fn delete(&mut self, _: &Delete, window: &mut Window, cx: &mut Context<Self>) {
        let mut range = self.buffer.selection();
        if range.is_empty() {
            let end = self.buffer.next_boundary(range.end);
            if end == range.end {
                window.play_system_bell();
                return;
            }
            range = range.start..end;
        }
        self.buffer.replace(Some(range), "", EditKind::Deleting);
        self.after_change(window, cx, true);
    }

    fn delete_word_left(
        &mut self,
        _: &DeleteWordLeft,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut range = self.buffer.selection();
        if range.is_empty() {
            range = self.buffer.previous_word_start(range.start)..range.end;
        }
        if !range.is_empty() {
            self.buffer.replace(Some(range), "", EditKind::Other);
            self.after_change(window, cx, true);
        }
    }

    fn delete_word_right(
        &mut self,
        _: &DeleteWordRight,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut range = self.buffer.selection();
        if range.is_empty() {
            range = range.start..self.buffer.next_word_end(range.end);
        }
        if !range.is_empty() {
            self.buffer.replace(Some(range), "", EditKind::Other);
            self.after_change(window, cx, true);
        }
    }

    fn copy(&mut self, _: &Copy, _: &mut Window, cx: &mut Context<Self>) {
        let selected = self.buffer.selected_text();
        if !selected.is_empty() {
            cx.write_to_clipboard(ClipboardItem::new_string(selected.to_string()));
        }
    }

    fn cut(&mut self, _: &Cut, window: &mut Window, cx: &mut Context<Self>) {
        let selected = self.buffer.selected_text().to_string();
        if !selected.is_empty() {
            cx.write_to_clipboard(ClipboardItem::new_string(selected));
            self.buffer.replace(None, "", EditKind::Other);
            self.after_change(window, cx, true);
        }
    }

    fn paste(&mut self, _: &Paste, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
            self.insert(&text, window, cx);
        }
    }

    fn undo_action(&mut self, _: &Undo, window: &mut Window, cx: &mut Context<Self>) {
        if !self.undo(window, cx) {
            // Nothing left in the field: let the page undo its own last change.
            cx.propagate();
        }
    }

    fn redo_action(&mut self, _: &Redo, window: &mut Window, cx: &mut Context<Self>) {
        if !self.redo(window, cx) {
            cx.propagate();
        }
    }

    fn enter(&mut self, _: &Enter, window: &mut Window, cx: &mut Context<Self>) {
        if self.multiline {
            self.buffer.replace(None, "\n", EditKind::Other);
            self.after_change(window, cx, true);
        } else {
            // Not propagated: a propagated Enter would also reach the input handler
            // as a typed newline (GPUI's Windows backend and `dispatch_keystroke`
            // both fall through to text input when no action stops the key).
            cx.emit(FieldEvent::Submit);
        }
    }

    fn insert_newline(&mut self, _: &InsertNewline, window: &mut Window, cx: &mut Context<Self>) {
        if self.multiline {
            self.buffer.replace(None, "\n", EditKind::Other);
            self.after_change(window, cx, true);
        } else {
            cx.emit(FieldEvent::Submit);
        }
    }

    fn escape(&mut self, _: &Escape, _: &mut Window, cx: &mut Context<Self>) {
        cx.emit(FieldEvent::Escape);
        cx.propagate();
    }

    fn offset_for_window_point(&self, position: Point<Pixels>) -> usize {
        match &self.layout {
            Some(layout) => offset_for_position(layout, position - layout.origin),
            None => self.buffer.len(),
        }
    }

    fn on_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let offset = self.offset_for_window_point(event.position);
        self.selecting = true;
        match event.click_count {
            2 => {
                let word = self.buffer.word_range_at(offset);
                self.buffer.select_range(word, false);
            }
            n if n >= 3 => {
                let line = self.buffer.line_start(offset)..self.buffer.line_end(offset);
                self.buffer.select_range(line, false);
            }
            _ if event.modifiers.shift => self.buffer.select_to(offset),
            _ => self.buffer.move_to(offset),
        }
        self.goal_x = None;
        self.after_selection(window, cx);
    }

    fn on_mouse_move(
        &mut self,
        event: &MouseMoveEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.selecting && event.pressed_button == Some(MouseButton::Left) {
            let offset = self.offset_for_window_point(event.position);
            self.select_to(offset, window, cx);
        }
    }

    fn on_mouse_up(&mut self, _: &MouseUpEvent, _: &mut Window, _: &mut Context<Self>) {
        self.selecting = false;
    }

    fn on_scroll(&mut self, event: &ScrollEvent, window: &mut Window, cx: &mut Context<Self>) {
        let delta = event.delta.pixel_delta(window.line_height());
        if self.multiline {
            self.scroll.y -= delta.y;
        } else {
            self.scroll.x -= if delta.x != px(0.) { delta.x } else { delta.y };
        }
        // The next layout clamps the offset to the content.
        cx.notify();
    }

    /// The accessibility text runs: one per line, each with its grapheme lengths, and
    /// the selection as positions in them (AccessKit's model for text fields).
    fn a11y_tree(&self, window: &Window) -> Box<dyn FnOnce(&mut gpui::A11ySubtreeBuilder)> {
        let text = self.buffer.text().to_string();
        let anchor = self.buffer.anchor();
        let cursor = self.buffer.cursor();
        let runs = self.a11y_runs.clone();
        let scale = window.scale_factor();
        // Line boxes from the last layout, if it matches the text, so each run has bounds.
        let boxes: Option<Vec<Bounds<Pixels>>> = self.layout.as_ref().and_then(|layout| {
            (layout.version == self.buffer.version() && !layout.placeholder).then(|| {
                layout
                    .lines
                    .iter()
                    .map(|line| {
                        Bounds::new(
                            point(layout.origin.x, layout.origin.y + line.top),
                            size(layout.bounds.size.width, line.height),
                        )
                    })
                    .collect()
            })
        });
        Box::new(move |builder: &mut gpui::A11ySubtreeBuilder| {
            let lines: Vec<&str> = text.split('\n').collect();
            let mut ids = Vec::with_capacity(lines.len());
            let mut anchor_pos = None;
            let mut focus_pos = None;
            let mut start = 0;
            for (ix, line) in lines.iter().enumerate() {
                let last = ix + 1 == lines.len();
                let id = builder.synthetic_node_id(ix);
                let mut value = line.to_string();
                let mut lengths: Vec<u8> = line
                    .graphemes(true)
                    .map(|g| g.len().min(u8::MAX as usize) as u8)
                    .collect();
                if !last {
                    value.push('\n');
                    lengths.push(1);
                }
                for (offset, slot) in [(anchor, &mut anchor_pos), (cursor, &mut focus_pos)] {
                    if offset >= start && offset <= start + line.len() {
                        let character_index = line[..offset - start].graphemes(true).count();
                        *slot = Some(accesskit::TextPosition {
                            node: id,
                            character_index,
                        });
                    }
                }
                let mut node = accesskit::Node::new(Role::TextRun);
                node.set_value(value);
                node.set_character_lengths(lengths);
                if let Some(b) = boxes.as_ref().and_then(|boxes| boxes.get(ix)) {
                    node.set_bounds(accesskit::Rect {
                        x0: (b.origin.x.as_f32() * scale) as f64,
                        y0: (b.origin.y.as_f32() * scale) as f64,
                        x1: ((b.origin.x + b.size.width).as_f32() * scale) as f64,
                        y1: ((b.origin.y + b.size.height).as_f32() * scale) as f64,
                    });
                }
                builder.push_child(id, node);
                ids.push((id, start));
                start += line.len() + 1;
            }
            if let (Some(anchor), Some(focus)) = (anchor_pos, focus_pos) {
                builder
                    .parent_node()
                    .set_text_selection(accesskit::TextSelection { anchor, focus });
            }
            *runs.borrow_mut() = ids;
        })
    }

    /// A screen reader moved the caret or selection (UI Automation TextRange.Select).
    fn a11y_set_selection(
        &mut self,
        selection: &accesskit::TextSelection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let runs = self.a11y_runs.borrow().clone();
        let to_offset = |position: &accesskit::TextPosition| -> Option<usize> {
            let (_, start) = runs.iter().find(|(id, _)| *id == position.node)?;
            let line_end = self.buffer.line_end(*start);
            let line = &self.buffer.text()[*start..line_end];
            let within = line
                .grapheme_indices(true)
                .nth(position.character_index)
                .map(|(ix, _)| ix)
                .unwrap_or(line.len());
            Some(start + within)
        };
        if let (Some(anchor), Some(focus)) =
            (to_offset(&selection.anchor), to_offset(&selection.focus))
        {
            self.buffer
                .select_range(anchor.min(focus)..anchor.max(focus), focus < anchor);
            self.after_selection(window, cx);
        }
    }
}

/// Where `offset` sits, relative to the top-left of the text.
fn position_for_offset(layout: &FieldLayout, offset: usize) -> Point<Pixels> {
    if layout.placeholder || layout.lines.is_empty() {
        return Point::default();
    }
    let ix = layout
        .lines
        .partition_point(|line| line.start <= offset)
        .saturating_sub(1);
    let line = &layout.lines[ix];
    let local = offset.clamp(line.start, line.end) - line.start;
    let p = line
        .shaped
        .position_for_index(local, layout.line_height)
        .unwrap_or_else(|| point(line.shaped.width(), line.height - layout.line_height));
    point(p.x, p.y + line.top)
}

/// The text offset nearest to a point given relative to the top-left of the text.
fn offset_for_position(layout: &FieldLayout, position: Point<Pixels>) -> usize {
    if layout.placeholder || layout.lines.is_empty() {
        return 0;
    }
    if position.y < px(0.) {
        return 0;
    }
    let ix = layout
        .lines
        .partition_point(|line| line.top <= position.y)
        .saturating_sub(1);
    let line = &layout.lines[ix];
    let local_y = (position.y - line.top).min(line.height - layout.line_height / 2.);
    let local = line
        .shaped
        .closest_index_for_position(point(position.x.max(px(0.)), local_y), layout.line_height)
        .unwrap_or_else(|ix| ix);
    (line.start + local).min(line.end)
}

/// Rectangles covering `range`, relative to the top-left of the text.
fn selection_rects(
    layout: &FieldLayout,
    range: Range<usize>,
    wrap_width: Pixels,
) -> Vec<Bounds<Pixels>> {
    let mut rects = Vec::new();
    if range.is_empty() || layout.placeholder {
        return rects;
    }
    let lh = layout.line_height;
    for line in &layout.lines {
        if line.end < range.start || line.start > range.end {
            continue;
        }
        let a = range.start.max(line.start) - line.start;
        let b = range.end.min(line.end) - line.start;
        let pa = line.shaped.position_for_index(a, lh).unwrap_or_default();
        let pb = line
            .shaped
            .position_for_index(b, lh)
            .unwrap_or_else(|| point(line.shaped.width(), line.height - lh));
        // A selection that runs on past the line break shows a little of it.
        let tail = if range.end > line.end { px(6.) } else { px(0.) };
        if pa.y == pb.y {
            rects.push(Bounds::from_corners(
                point(pa.x, line.top + pa.y),
                point(pb.x + tail, line.top + pa.y + lh),
            ));
        } else {
            rects.push(Bounds::from_corners(
                point(pa.x, line.top + pa.y),
                point(wrap_width, line.top + pa.y + lh),
            ));
            if pb.y > pa.y + lh {
                rects.push(Bounds::from_corners(
                    point(px(0.), line.top + pa.y + lh),
                    point(wrap_width, line.top + pb.y),
                ));
            }
            rects.push(Bounds::from_corners(
                point(px(0.), line.top + pb.y),
                point(pb.x + tail, line.top + pb.y + lh),
            ));
        }
    }
    rects
}

impl EntityInputHandler for TextField {
    fn text_for_range(
        &mut self,
        range_utf16: Range<usize>,
        actual_range: &mut Option<Range<usize>>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<String> {
        let range = self.buffer.range_from_utf16(&range_utf16);
        actual_range.replace(self.buffer.range_to_utf16(&range));
        Some(self.buffer.text()[range].to_string())
    }

    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        Some(UTF16Selection {
            range: self.buffer.range_to_utf16(&self.buffer.selection()),
            reversed: self.buffer.is_reversed(),
        })
    }

    fn set_selected_text_range(
        &mut self,
        range_utf16: Range<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let range = self.buffer.range_from_utf16(&range_utf16);
        self.buffer.select_range(range, false);
        self.after_selection(window, cx);
    }

    fn text_length_utf16(
        &mut self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        Some(self.buffer.utf16_len())
    }

    fn marked_text_range(
        &self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Range<usize>> {
        self.buffer
            .marked()
            .map(|range| self.buffer.range_to_utf16(&range))
    }

    fn unmark_text(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.buffer.unmark();
        window.notify_text_input_changed(&self.focus_handle);
        cx.notify();
    }

    fn replace_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let range = range_utf16.map(|r| self.buffer.range_from_utf16(&r));
        let composing = self.buffer.marked().is_some();
        let text = self.normalise(text);
        let kind = if composing {
            EditKind::Composing
        } else if text.graphemes(true).count() == 1 && text != "\n" {
            EditKind::Typing
        } else {
            EditKind::Other
        };
        self.buffer.replace(range, &text, kind);
        self.after_change(window, cx, true);
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        new_selected_range_utf16: Option<Range<usize>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let range = range_utf16.map(|r| self.buffer.range_from_utf16(&r));
        let new_text = self.normalise(new_text);
        // The selection inside the composition arrives in UTF-16 units of `new_text`.
        let selected = new_selected_range_utf16.map(|r| {
            let to_bytes = |units: usize| {
                let mut count = 0;
                for (ix, ch) in new_text.char_indices() {
                    if count >= units {
                        return ix;
                    }
                    count += ch.len_utf16();
                }
                new_text.len()
            };
            to_bytes(r.start)..to_bytes(r.end)
        });
        self.buffer.replace_and_mark(range, &new_text, selected);
        self.after_change(window, cx, true);
    }

    fn bounds_for_range(
        &mut self,
        range_utf16: Range<usize>,
        _element_bounds: Bounds<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        // Tells the input method where to put its candidate window.
        let layout = self.layout.as_ref()?;
        let range = self.buffer.range_from_utf16(&range_utf16);
        let start = position_for_offset(layout, range.start);
        let end = position_for_offset(layout, range.end);
        let end = if end.y == start.y {
            end.x
        } else {
            start.x + px(1.)
        };
        Some(Bounds::from_corners(
            layout.origin + start,
            layout.origin + point(end.max(start.x + px(1.)), start.y + layout.line_height),
        ))
    }

    fn selection_bounds_for_range(
        &mut self,
        range_utf16: Range<usize>,
        _element_bounds: Bounds<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Vec<Bounds<Pixels>> {
        let Some(layout) = self.layout.as_ref() else {
            return Vec::new();
        };
        let range = self.buffer.range_from_utf16(&range_utf16);
        selection_rects(layout, range, layout.bounds.size.width)
            .into_iter()
            .map(|b| Bounds::new(layout.origin + b.origin, b.size))
            .collect()
    }

    fn character_index_for_point(
        &mut self,
        point: Point<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        let layout = self.layout.as_ref()?;
        let offset = offset_for_position(layout, point - layout.origin);
        Some(self.buffer.offset_to_utf16(offset))
    }
}

impl Render for TextField {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::for_window(window);
        let focused = self.focus_handle.is_focused(window);
        let role = if self.multiline {
            Role::MultilineTextInput
        } else {
            Role::TextInput
        };
        let entity = cx.entity().downgrade();
        let set_selection =
            move |data: Option<&accesskit::ActionData>, window: &mut Window, cx: &mut App| {
                if let Some(accesskit::ActionData::SetTextSelection(selection)) = data {
                    let selection = *selection;
                    entity
                        .update(cx, |field, cx| {
                            field.a11y_set_selection(&selection, window, cx)
                        })
                        .ok();
                }
            };
        let entity = cx.entity().downgrade();
        let set_value =
            move |data: Option<&accesskit::ActionData>, window: &mut Window, cx: &mut App| {
                if let Some(accesskit::ActionData::Value(value)) = data {
                    let value = value.to_string();
                    entity
                        .update(cx, |field, cx| {
                            field.buffer.select_all();
                            field.insert(&value, window, cx);
                        })
                        .ok();
                }
            };
        let entity = cx.entity().downgrade();
        let replace_selected =
            move |data: Option<&accesskit::ActionData>, window: &mut Window, cx: &mut App| {
                if let Some(accesskit::ActionData::Value(value)) = data {
                    let value = value.to_string();
                    entity
                        .update(cx, |field, cx| field.insert(&value, window, cx))
                        .ok();
                }
            };

        div()
            .id(ElementId::Name(self.automation_id.clone()))
            .accessibility_id(self.automation_id.clone())
            .role(role)
            .aria_label(self.label.clone())
            .aria_placeholder(self.placeholder.clone())
            .on_a11y_action(accesskit::Action::SetTextSelection, set_selection)
            .on_a11y_action(accesskit::Action::SetValue, set_value)
            .on_a11y_action(accesskit::Action::ReplaceSelectedText, replace_selected)
            .when(window.is_a11y_active(), |el| {
                let tree = self.a11y_tree(window);
                el.a11y_synthetic_children(move |builder| tree(builder))
            })
            .key_context(KEY_CONTEXT)
            .track_focus(&self.focus_handle)
            .cursor(CursorStyle::IBeam)
            .on_action(cx.listener(Self::backspace))
            .on_action(cx.listener(Self::delete))
            .on_action(cx.listener(Self::delete_word_left))
            .on_action(cx.listener(Self::delete_word_right))
            .on_action(cx.listener(Self::left))
            .on_action(cx.listener(Self::right))
            .on_action(cx.listener(Self::up))
            .on_action(cx.listener(Self::down))
            .on_action(cx.listener(Self::select_left))
            .on_action(cx.listener(Self::select_right))
            .on_action(cx.listener(Self::select_up))
            .on_action(cx.listener(Self::select_down))
            .on_action(cx.listener(Self::word_left))
            .on_action(cx.listener(Self::word_right))
            .on_action(cx.listener(Self::select_word_left))
            .on_action(cx.listener(Self::select_word_right))
            .on_action(cx.listener(Self::home))
            .on_action(cx.listener(Self::end))
            .on_action(cx.listener(Self::select_home))
            .on_action(cx.listener(Self::select_end))
            .on_action(cx.listener(Self::document_start))
            .on_action(cx.listener(Self::document_end))
            .on_action(cx.listener(Self::select_document_start))
            .on_action(cx.listener(Self::select_document_end))
            .on_action(cx.listener(Self::page_up))
            .on_action(cx.listener(Self::page_down))
            .on_action(cx.listener(Self::select_all))
            .on_action(cx.listener(Self::copy))
            .on_action(cx.listener(Self::cut))
            .on_action(cx.listener(Self::paste))
            .on_action(cx.listener(Self::undo_action))
            .on_action(cx.listener(Self::redo_action))
            .on_action(cx.listener(Self::enter))
            .on_action(cx.listener(Self::insert_newline))
            .on_action(cx.listener(Self::escape))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_move(cx.listener(Self::on_mouse_move))
            .on_scroll(cx.listener(Self::on_scroll))
            .w_full()
            .when(self.multiline, |el| el.h_full())
            .px(px(10.))
            .py(px(6.))
            .rounded(px(8.))
            .border_1()
            .border_color(if focused {
                theme.hue(self.hue)
            } else {
                theme.border_strong
            })
            .bg(theme.surface)
            .text_color(theme.text)
            .overflow_hidden()
            .child(FieldElement {
                field: cx.entity(),
                selection_color: theme.selection,
                caret_color: theme.hue(self.hue),
                placeholder_color: theme.text_4,
            })
    }
}

/// The element that lays out, paints and hit-tests the text.
struct FieldElement {
    field: Entity<TextField>,
    selection_color: Hsla,
    caret_color: Hsla,
    placeholder_color: Hsla,
}

struct FieldPrepaint {
    layout: Rc<FieldLayout>,
    selections: Vec<PaintQuad>,
    caret: Option<PaintQuad>,
}

impl Element for FieldElement {
    type RequestLayoutState = ();
    type PrepaintState = FieldPrepaint;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let multiline = self.field.read(cx).multiline;
        let mut style = Style::default();
        style.size.width = relative(1.).into();
        style.size.height = if multiline {
            relative(1.).into()
        } else {
            window.line_height().into()
        };
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        let style = window.text_style();
        let font_size = style.font_size.to_pixels(window.rem_size());
        let line_height = window.line_height();
        let field = self.field.read(cx);
        let multiline = field.multiline;
        let placeholder = field.buffer.is_empty();
        let (display, color) = if placeholder {
            (field.placeholder.clone(), self.placeholder_color)
        } else {
            (field.shared_text.clone(), style.color)
        };
        let base = TextRun {
            len: display.len(),
            font: style.font(),
            color,
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let runs = match field.buffer.marked() {
            Some(marked) if !placeholder => vec![
                TextRun {
                    len: marked.start,
                    ..base.clone()
                },
                TextRun {
                    len: marked.end - marked.start,
                    underline: Some(UnderlineStyle {
                        color: Some(color),
                        thickness: px(1.),
                        wavy: false,
                    }),
                    ..base.clone()
                },
                TextRun {
                    len: display.len() - marked.end,
                    ..base
                },
            ]
            .into_iter()
            .filter(|run| run.len > 0)
            .collect::<Vec<_>>(),
            _ => vec![base],
        };
        let wrap_width = multiline.then_some(bounds.size.width);
        let shaped = window
            .text_system()
            .shape_text(display, font_size, &runs, wrap_width, None)
            .unwrap_or_default();

        let mut lines = Vec::with_capacity(shaped.len());
        let mut start = 0;
        let mut top = px(0.);
        for line in shaped {
            let len = line.len();
            let height = line_height * (line.wrap_boundaries().len() + 1) as f32;
            lines.push(LaidLine {
                start,
                end: start + len,
                top,
                height,
                shaped: line,
            });
            start += len + 1;
            top += height;
        }
        let content_height = top.max(line_height);
        let version = field.buffer.version();
        let cursor = field.buffer.cursor();
        let selection = field.buffer.selection();
        let focused = field.focus_handle.is_focused(window);

        let mut layout = FieldLayout {
            bounds,
            origin: bounds.origin,
            line_height,
            lines,
            content_height,
            version,
            placeholder,
        };

        // Scroll so the caret stays in view after an edit or a move, then clamp.
        let caret = position_for_offset(&layout, cursor);
        let content_width = layout
            .lines
            .first()
            .map(|line| line.shaped.width())
            .unwrap_or_default();
        let scroll = self.field.update(cx, |field, _| {
            if multiline {
                if field.autoscroll {
                    if caret.y < field.scroll.y {
                        field.scroll.y = caret.y;
                    } else if caret.y + line_height > field.scroll.y + bounds.size.height {
                        field.scroll.y = caret.y + line_height - bounds.size.height;
                    }
                }
                let max = (content_height - bounds.size.height).max(px(0.));
                field.scroll.y = field.scroll.y.clamp(px(0.), max);
                field.scroll.x = px(0.);
            } else {
                let margin = px(2.);
                if field.autoscroll {
                    if caret.x < field.scroll.x {
                        field.scroll.x = caret.x;
                    } else if caret.x + margin > field.scroll.x + bounds.size.width {
                        field.scroll.x = caret.x + margin - bounds.size.width;
                    }
                }
                let max = (content_width + margin - bounds.size.width).max(px(0.));
                field.scroll.x = field.scroll.x.clamp(px(0.), max);
                field.scroll.y = px(0.);
            }
            field.autoscroll = false;
            field.scroll
        });
        layout.origin = point(bounds.origin.x - scroll.x, bounds.origin.y - scroll.y);

        let wrap = if multiline {
            bounds.size.width
        } else {
            content_width + px(6.)
        };
        let selections = selection_rects(&layout, selection.clone(), wrap)
            .into_iter()
            .map(|b| {
                fill(
                    Bounds::new(layout.origin + b.origin, b.size),
                    self.selection_color,
                )
            })
            .collect();
        let caret = (focused && selection.is_empty()).then(|| {
            fill(
                Bounds::new(layout.origin + caret, size(px(1.5), line_height)),
                self.caret_color,
            )
        });
        FieldPrepaint {
            layout: Rc::new(layout),
            selections,
            caret,
        }
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let focus_handle = self.field.read(cx).focus_handle.clone();
        window.handle_input(
            &focus_handle,
            ElementInputHandler::new(bounds, self.field.clone()),
            cx,
        );
        let layout = prepaint.layout.clone();
        let selections = std::mem::take(&mut prepaint.selections);
        let caret = prepaint.caret.take();
        window.with_content_mask(Some(ContentMask { bounds }), |window| {
            for quad in selections {
                window.paint_quad(quad);
            }
            let visible_top = bounds.origin.y - layout.origin.y;
            let visible_bottom = visible_top + bounds.size.height;
            for line in &layout.lines {
                // Lines outside the viewport aren't painted, so long notes stay cheap.
                if line.top + line.height < visible_top || line.top > visible_bottom {
                    continue;
                }
                line.shaped
                    .paint(
                        point(layout.origin.x, layout.origin.y + line.top),
                        layout.line_height,
                        TextAlign::Left,
                        None,
                        window,
                        cx,
                    )
                    .ok();
            }
            if let Some(caret) = caret {
                window.paint_quad(caret);
            }
        });
        self.field
            .update(cx, |field, _| field.layout = Some(layout));
    }
}
