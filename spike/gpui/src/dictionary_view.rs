//! The Dictionary page: a filter, a virtualized list of words and an edit pane.

use std::{
    ops::Range,
    path::PathBuf,
    time::{Duration, Instant},
};

use gpui::{
    App, Context, Entity, FocusHandle, FontWeight, HighlightStyle, KeyBinding, Role,
    ScrollStrategy, SharedString, StyledText, Subscription, Task, UniformListScrollHandle, Window,
    actions, div, prelude::*, px, uniform_list,
};

use crate::{
    dictionary::{Dictionary, EditError, find_ignoring_case},
    store,
    text_field::{self, FieldEvent, TextField},
    theme::{Hue, Theme},
    ui::{ButtonKind, button, field_label},
};

actions!(
    dictionary,
    [
        SelectPrevious,
        SelectNext,
        SelectFirst,
        SelectLast,
        SelectPageUp,
        SelectPageDown,
        EditSelected,
        DeleteSelected,
        NewWord,
        SaveWord,
        UndoChange,
        FocusFilter,
    ]
);

pub const KEY_CONTEXT: &str = "Dictionary";
const LIST_CONTEXT: &str = "DictionaryList";
const ROW_HEIGHT: f32 = 36.;
const TOAST_FOR: Duration = Duration::from_secs(6);
pub const SYNTHETIC_WORDS: usize = 2_500;

pub fn bind_keys(cx: &mut App) {
    let list = Some(LIST_CONTEXT);
    let page = Some(KEY_CONTEXT);
    cx.bind_keys([
        KeyBinding::new("up", SelectPrevious, list),
        KeyBinding::new("down", SelectNext, list),
        KeyBinding::new("home", SelectFirst, list),
        KeyBinding::new("end", SelectLast, list),
        KeyBinding::new("pageup", SelectPageUp, list),
        KeyBinding::new("pagedown", SelectPageDown, list),
        KeyBinding::new("enter", EditSelected, list),
        KeyBinding::new("f2", EditSelected, list),
        KeyBinding::new("delete", DeleteSelected, list),
        KeyBinding::new("ctrl-n", NewWord, page),
        KeyBinding::new("ctrl-enter", SaveWord, page),
        KeyBinding::new("ctrl-s", SaveWord, page),
        KeyBinding::new("ctrl-z", UndoChange, page),
        KeyBinding::new("ctrl-f", FocusFilter, page),
    ]);
}

pub struct Toast {
    pub message: SharedString,
    pub undo: bool,
}

pub struct DictionaryView {
    pub(crate) dictionary: Dictionary,
    /// Indices into the Dictionary's entries that pass the filter, in list order.
    pub(crate) filtered: Vec<usize>,
    query: String,
    pub(crate) selected: Option<u64>,
    /// The edit pane holds a word that isn't saved yet.
    pub(crate) adding: bool,
    pub(crate) filter: Entity<TextField>,
    pub(crate) word: Entity<TextField>,
    pub(crate) heard: Entity<TextField>,
    pub(crate) list_focus: FocusHandle,
    scroll: UniformListScrollHandle,
    pub(crate) error: Option<String>,
    pub(crate) toast: Option<Toast>,
    toast_task: Option<Task<()>>,
    profile_dir: PathBuf,
    /// A note from loading, such as an unreadable file that was kept aside.
    load_note: Option<String>,
    /// How long the last filter pass over the words took.
    pub(crate) last_filter: Duration,
    _subscriptions: Vec<Subscription>,
}

impl DictionaryView {
    pub fn new(profile_dir: PathBuf, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let (dictionary, load_note) = match store::load_dictionary(&profile_dir, SYNTHETIC_WORDS) {
            store::Loaded::Saved(d) | store::Loaded::Fresh(d) => (d, None),
            store::Loaded::Recovered(d, note) => (d, Some(note)),
        };
        let filter = cx.new(|cx| {
            TextField::new(
                false,
                "dictionary.filter",
                "Filter words",
                "Filter words",
                cx,
            )
            .with_hue(Hue::Dictionary)
        });
        let word = cx.new(|cx| {
            TextField::new(
                false,
                "dictionary.word",
                "Word",
                "How it should be spelled",
                cx,
            )
            .with_hue(Hue::Dictionary)
        });
        let heard = cx.new(|cx| {
            TextField::new(
                false,
                "dictionary.heard",
                "Heard as",
                "What the model writes instead",
                cx,
            )
            .with_hue(Hue::Dictionary)
        });
        let subscriptions = vec![
            cx.subscribe_in(&filter, window, |this, _, event, window, cx| match event {
                FieldEvent::Changed => this.refilter(window, cx),
                FieldEvent::Submit => {
                    if this.selected.is_some() {
                        window.focus(&this.list_focus, cx);
                    }
                }
                FieldEvent::Escape => {
                    this.filter.update(cx, |f, cx| f.set_text("", window, cx));
                    this.refilter(window, cx);
                }
            }),
            cx.subscribe_in(&word, window, Self::on_editor_event),
            cx.subscribe_in(&heard, window, Self::on_editor_event),
        ];
        let filtered = dictionary.filter("");
        let selected = filtered.first().map(|ix| dictionary.entries()[*ix].id);
        let mut view = Self {
            dictionary,
            filtered,
            query: String::new(),
            selected,
            adding: false,
            filter,
            word,
            heard,
            list_focus: cx.focus_handle().tab_stop(true),
            scroll: UniformListScrollHandle::new(),
            error: None,
            toast: None,
            toast_task: None,
            profile_dir,
            load_note,
            last_filter: Duration::ZERO,
            _subscriptions: subscriptions,
        };
        view.load_selected_into_editor(window, cx);
        view
    }

    fn on_editor_event(
        &mut self,
        _: &Entity<TextField>,
        event: &FieldEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            FieldEvent::Changed => {
                if self.error.take().is_some() {
                    cx.notify();
                }
            }
            FieldEvent::Submit => self.save(window, cx),
            FieldEvent::Escape => {
                // Esc puts the fields back the way the selected word has them.
                self.adding = false;
                self.error = None;
                self.load_selected_into_editor(window, cx);
                window.focus(&self.list_focus, cx);
                cx.notify();
            }
        }
    }

    pub fn query(&self) -> &str {
        &self.query
    }

    pub fn selected_index(&self) -> Option<usize> {
        let id = self.selected?;
        self.filtered
            .iter()
            .position(|ix| self.dictionary.entries()[*ix].id == id)
    }

    pub(crate) fn refilter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.query = self.filter.read(cx).text().to_string();
        let started = Instant::now();
        self.filtered = self.dictionary.filter(&self.query);
        self.last_filter = started.elapsed();
        // Keep the selected word if it still shows, else select the first match.
        if self.selected_index().is_none() && !self.adding {
            self.selected = self
                .filtered
                .first()
                .map(|ix| self.dictionary.entries()[*ix].id);
            self.load_selected_into_editor(window, cx);
        }
        if let Some(ix) = self.selected_index() {
            self.scroll.scroll_to_item(ix, ScrollStrategy::Nearest);
        }
        cx.notify();
    }

    fn load_selected_into_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (word, heard) = match self.selected.and_then(|id| self.dictionary.get(id)) {
            Some(entry) if !self.adding => (entry.word.clone(), entry.heard.join(", ")),
            _ => (String::new(), String::new()),
        };
        self.word.update(cx, |f, cx| f.set_text(&word, window, cx));
        self.heard
            .update(cx, |f, cx| f.set_text(&heard, window, cx));
    }

    pub(crate) fn select_id(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        self.selected = Some(id);
        self.adding = false;
        self.error = None;
        self.load_selected_into_editor(window, cx);
        if let Some(ix) = self.selected_index() {
            self.scroll.scroll_to_item(ix, ScrollStrategy::Nearest);
        }
        cx.notify();
    }

    fn select_row(&mut self, row: usize, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(ix) = self.filtered.get(row) {
            let id = self.dictionary.entries()[*ix].id;
            self.select_id(id, window, cx);
        }
    }

    fn move_selection(&mut self, delta: isize, window: &mut Window, cx: &mut Context<Self>) {
        if self.filtered.is_empty() {
            return;
        }
        let last = self.filtered.len() as isize - 1;
        let row = match self.selected_index() {
            Some(row) => (row as isize + delta).clamp(0, last),
            None if delta < 0 => last,
            None => 0,
        };
        self.select_row(row as usize, window, cx);
    }

    fn page_rows(&self) -> isize {
        let height = self.scroll.0.borrow().base_handle.bounds().size.height;
        ((height / px(ROW_HEIGHT)).floor() as isize - 1).max(1)
    }

    fn select_previous(&mut self, _: &SelectPrevious, window: &mut Window, cx: &mut Context<Self>) {
        self.move_selection(-1, window, cx);
    }

    fn select_next(&mut self, _: &SelectNext, window: &mut Window, cx: &mut Context<Self>) {
        self.move_selection(1, window, cx);
    }

    fn select_first(&mut self, _: &SelectFirst, window: &mut Window, cx: &mut Context<Self>) {
        self.select_row(0, window, cx);
    }

    fn select_last(&mut self, _: &SelectLast, window: &mut Window, cx: &mut Context<Self>) {
        self.select_row(self.filtered.len().saturating_sub(1), window, cx);
    }

    fn select_page_up(&mut self, _: &SelectPageUp, window: &mut Window, cx: &mut Context<Self>) {
        let rows = self.page_rows();
        self.move_selection(-rows, window, cx);
    }

    fn select_page_down(
        &mut self,
        _: &SelectPageDown,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let rows = self.page_rows();
        self.move_selection(rows, window, cx);
    }

    /// Up and Down in the filter move through the list, as in a combobox.
    /// The edit pane's fields ignore them, so an edit in progress isn't swapped out.
    fn filter_up(&mut self, _: &text_field::Up, window: &mut Window, cx: &mut Context<Self>) {
        if self.filter.read(cx).focus_handle.is_focused(window) {
            self.move_selection(-1, window, cx);
        }
    }

    fn filter_down(&mut self, _: &text_field::Down, window: &mut Window, cx: &mut Context<Self>) {
        if self.filter.read(cx).focus_handle.is_focused(window) {
            self.move_selection(1, window, cx);
        }
    }

    fn edit_selected(&mut self, _: &EditSelected, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected.is_some() {
            let handle = self.word.read(cx).focus_handle.clone();
            window.focus(&handle, cx);
            self.word.update(cx, |f, cx| f.select_all_text(window, cx));
        }
    }

    pub(crate) fn new_word(&mut self, _: &NewWord, window: &mut Window, cx: &mut Context<Self>) {
        self.adding = true;
        self.error = None;
        self.load_selected_into_editor(window, cx);
        let handle = self.word.read(cx).focus_handle.clone();
        window.focus(&handle, cx);
        cx.notify();
    }

    fn save_action(&mut self, _: &SaveWord, window: &mut Window, cx: &mut Context<Self>) {
        self.save(window, cx);
    }

    /// Adds or updates the word in the edit pane.
    pub(crate) fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let word = self.word.read(cx).text().to_string();
        let heard = self.heard.read(cx).text().to_string();
        let result = match (self.adding, self.selected) {
            (false, Some(id)) => self
                .dictionary
                .update(id, &word, &heard)
                .map(|changed| (id, changed)),
            _ => self.dictionary.add(&word, &heard).map(|id| (id, true)),
        };
        match result {
            Ok((id, changed)) => {
                let was_adding = self.adding;
                self.adding = false;
                self.error = None;
                // A new word the filter would hide clears the filter, so it shows.
                self.filtered = self.dictionary.filter(&self.query);
                self.selected = Some(id);
                if self.selected_index().is_none() {
                    self.filter.update(cx, |f, cx| f.set_text("", window, cx));
                    self.query.clear();
                    self.filtered = self.dictionary.filter("");
                }
                if let Some(ix) = self.selected_index() {
                    self.scroll.scroll_to_item(ix, ScrollStrategy::Center);
                }
                self.load_selected_into_editor(window, cx);
                if changed {
                    let word = self
                        .dictionary
                        .get(id)
                        .map(|e| e.word.clone())
                        .unwrap_or_default();
                    let verb = if was_adding { "Added" } else { "Saved" };
                    self.show_toast(format!("{verb} \u{201c}{word}\u{201d}"), true, cx);
                    self.persist(cx);
                }
                window.focus(&self.list_focus, cx);
            }
            Err(error) => {
                self.error = Some(error.message());
                // Back to the field that needs fixing.
                let field = match error {
                    EditError::Missing => &self.filter,
                    _ => &self.word,
                };
                let handle = field.read(cx).focus_handle.clone();
                window.focus(&handle, cx);
            }
        }
        cx.notify();
    }

    fn delete_selected(&mut self, _: &DeleteSelected, window: &mut Window, cx: &mut Context<Self>) {
        self.delete(window, cx);
    }

    pub(crate) fn delete(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self.selected else {
            return;
        };
        let row = self.selected_index().unwrap_or(0);
        let Ok(entry) = self.dictionary.delete(id) else {
            return;
        };
        self.filtered = self.dictionary.filter(&self.query);
        self.selected = None;
        let row = row.min(self.filtered.len().saturating_sub(1));
        self.select_row(row, window, cx);
        self.show_toast(format!("Deleted \u{201c}{}\u{201d}", entry.word), true, cx);
        self.persist(cx);
        window.focus(&self.list_focus, cx);
        cx.notify();
    }

    fn undo_action(&mut self, _: &UndoChange, window: &mut Window, cx: &mut Context<Self>) {
        self.undo(window, cx);
    }

    /// Ctrl+Z in a field with nothing left to undo reaches the page.
    fn field_undo(&mut self, _: &text_field::Undo, window: &mut Window, cx: &mut Context<Self>) {
        self.undo(window, cx);
    }

    pub(crate) fn undo(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(undone) = self.dictionary.undo() else {
            window.play_system_bell();
            return;
        };
        self.filtered = self.dictionary.filter(&self.query);
        self.adding = false;
        self.error = None;
        match undone.id {
            Some(id) => {
                self.selected = Some(id);
                if self.selected_index().is_none() {
                    self.filter.update(cx, |f, cx| f.set_text("", window, cx));
                    self.query.clear();
                    self.filtered = self.dictionary.filter("");
                }
                self.select_id(id, window, cx);
            }
            None => {
                if self.selected_index().is_none() {
                    self.selected = None;
                    self.select_row(0, window, cx);
                }
            }
        }
        self.show_toast(undone.message, false, cx);
        self.persist(cx);
        cx.notify();
    }

    fn focus_filter(&mut self, _: &FocusFilter, window: &mut Window, cx: &mut Context<Self>) {
        let handle = self.filter.read(cx).focus_handle.clone();
        window.focus(&handle, cx);
        self.filter
            .update(cx, |f, cx| f.select_all_text(window, cx));
    }

    fn show_toast(&mut self, message: String, undo: bool, cx: &mut Context<Self>) {
        self.toast = Some(Toast {
            message: message.into(),
            undo: undo && self.dictionary.can_undo(),
        });
        self.toast_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(TOAST_FOR).await;
            this.update(cx, |this, cx| {
                this.toast = None;
                cx.notify();
            })
            .ok();
        }));
    }

    /// Saves the Dictionary off the UI thread; a newer save makes an older one skip.
    fn persist(&mut self, cx: &mut Context<Self>) {
        let json = store::dictionary_json(&self.dictionary);
        let path = self.profile_dir.join(store::DICTIONARY_FILE);
        let sequence = store::Slot::Dictionary.next_sequence();
        cx.background_executor()
            .spawn(async move {
                if let Err(e) =
                    store::write_if_newest(store::Slot::Dictionary, sequence, &path, &json)
                {
                    eprintln!("Couldn't save the Dictionary: {e}");
                }
            })
            .detach();
    }

    fn render_rows(
        &mut self,
        range: Range<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<gpui::AnyElement> {
        let theme = Theme::for_window(window);
        let total = self.filtered.len();
        let query = self.query.trim().to_string();
        let mark = HighlightStyle {
            background_color: Some(theme.highlight),
            font_weight: Some(FontWeight::SEMIBOLD),
            ..Default::default()
        };
        range
            .filter_map(|row| {
                let ix = *self.filtered.get(row)?;
                let entry = &self.dictionary.entries()[ix];
                let id = entry.id;
                let selected = self.selected == Some(id);
                let heard = entry.heard.join(", ");
                let label = if heard.is_empty() {
                    entry.word.clone()
                } else {
                    format!("{}, heard as {}", entry.word, heard)
                };
                let word_text = StyledText::new(entry.word.clone())
                    .with_highlights(find_ignoring_case(&entry.word, &query).map(|r| (r, mark)));
                let heard_text = StyledText::new(heard.clone())
                    .with_highlights(find_ignoring_case(&heard, &query).map(|r| (r, mark)));
                Some(
                    div()
                        .id(("word", id as usize))
                        .role(Role::ListBoxOption)
                        .aria_label(label)
                        .aria_selected(selected)
                        .aria_position_in_set(row)
                        .aria_size_of_set(total)
                        .when(selected, |el| el.aria_active_descendant())
                        .h(px(ROW_HEIGHT))
                        .px(px(12.))
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(16.))
                        .rounded(px(8.))
                        .when(selected, |el| el.bg(theme.sidebar_active))
                        .when(!selected, |el| el.hover(|s| s.bg(theme.surface_2)))
                        .cursor_pointer()
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.select_id(id, window, cx);
                            window.focus(&this.list_focus, cx);
                        }))
                        .child(
                            div()
                                .flex_none()
                                .text_color(theme.text)
                                .when(selected, |el| el.font_weight(FontWeight::MEDIUM))
                                .child(word_text),
                        )
                        .child(
                            div()
                                .min_w_0()
                                .text_color(theme.text_3)
                                .truncate()
                                .child(heard_text),
                        )
                        .into_any_element(),
                )
            })
            .collect()
    }
}

impl Render for DictionaryView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::for_window(window);
        let hue = Hue::Dictionary;
        let total = self.dictionary.len();
        let shown = self.filtered.len();
        let list_focused = self.list_focus.is_focused(window);
        let count_label = if self.query.trim().is_empty() {
            format!("{} words", group_thousands(total))
        } else {
            format!(
                "{} of {} words",
                group_thousands(shown),
                group_thousands(total)
            )
        };

        let list: gpui::AnyElement = if total == 0 {
            empty_state("No words yet", "Add one with New word.", &theme).into_any_element()
        } else if shown == 0 {
            empty_state(
                &format!("No words match \u{201c}{}\u{201d}", self.query.trim()),
                "Esc in the filter clears it.",
                &theme,
            )
            .into_any_element()
        } else {
            uniform_list(
                "dictionary-rows",
                shown,
                cx.processor(|this, range: Range<usize>, window, cx| {
                    this.render_rows(range, window, cx)
                }),
            )
            .track_scroll(&self.scroll)
            .size_full()
            .into_any_element()
        };

        let editing_title = if self.adding { "New word" } else { "Edit word" };
        let can_delete = !self.adding && self.selected.is_some();

        div()
            .id("dictionary-page")
            .key_context(KEY_CONTEXT)
            .on_action(cx.listener(Self::new_word))
            .on_action(cx.listener(Self::save_action))
            .on_action(cx.listener(Self::undo_action))
            .on_action(cx.listener(Self::field_undo))
            .on_action(cx.listener(Self::focus_filter))
            .on_action(cx.listener(Self::filter_up))
            .on_action(cx.listener(Self::filter_down))
            .size_full()
            .flex()
            .flex_col()
            .gap(px(12.))
            .p(px(20.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .flex()
                            .items_baseline()
                            .gap(px(10.))
                            .child(
                                div()
                                    .id("dictionary-title")
                                    .role(Role::Heading)
                                    .aria_level(1)
                                    .aria_label("Dictionary")
                                    .text_size(px(20.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child("Dictionary"),
                            )
                            .child(
                                div()
                                    .id("dictionary-count")
                                    .role(Role::Label)
                                    // AccessKit names a label from its value, not its label.
                                    .aria_value(count_label.clone())
                                    .text_size(px(13.))
                                    .text_color(theme.text_3)
                                    .child(count_label),
                            ),
                    )
                    .child(
                        button(
                            "new-word",
                            "dictionary.new",
                            "New word",
                            ButtonKind::Primary,
                            hue,
                            &theme,
                        )
                        .on_click(
                            cx.listener(|this, _, window, cx| this.new_word(&NewWord, window, cx)),
                        ),
                    ),
            )
            .when_some(self.load_note.clone(), |el, note| {
                el.child(
                    div()
                        .text_size(px(12.))
                        .text_color(theme.danger)
                        .child(note),
                )
            })
            .child(div().w_full().child(self.filter.clone()))
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .gap(px(16.))
                    .child(
                        div()
                            .id("dictionary-list")
                            .accessibility_id("dictionary.list")
                            // A list box, so UI Automation offers the Selection pattern.
                            .role(Role::ListBox)
                            .aria_label("Words")
                            .aria_size_of_set(shown)
                            .key_context(LIST_CONTEXT)
                            .track_focus(&self.list_focus)
                            .on_action(cx.listener(Self::select_previous))
                            .on_action(cx.listener(Self::select_next))
                            .on_action(cx.listener(Self::select_first))
                            .on_action(cx.listener(Self::select_last))
                            .on_action(cx.listener(Self::select_page_up))
                            .on_action(cx.listener(Self::select_page_down))
                            .on_action(cx.listener(Self::edit_selected))
                            .on_action(cx.listener(Self::delete_selected))
                            .flex_1()
                            .min_w_0()
                            .p(px(4.))
                            .rounded(px(14.))
                            .border_1()
                            .border_color(if list_focused {
                                theme.hue(hue)
                            } else {
                                theme.border
                            })
                            .bg(theme.surface)
                            .overflow_hidden()
                            .child(list),
                    )
                    .child(
                        div()
                            .id("dictionary-editor")
                            .role(Role::Group)
                            .aria_label(editing_title)
                            .w(px(280.))
                            .flex_none()
                            .flex()
                            .flex_col()
                            .gap(px(8.))
                            .p(px(16.))
                            .rounded(px(14.))
                            .border_1()
                            .border_color(theme.border)
                            .bg(theme.surface)
                            .child(
                                div()
                                    .text_size(px(14.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(editing_title),
                            )
                            .child(field_label("Word", &theme))
                            .child(self.word.clone())
                            .child(field_label("Heard as", &theme))
                            .child(self.heard.clone())
                            .child(
                                div()
                                    .text_size(px(12.))
                                    .text_color(theme.text_3)
                                    .child("Separate forms with commas. Enter saves, Esc cancels."),
                            )
                            .when_some(self.error.clone(), |el, error| {
                                el.child(
                                    div()
                                        .id("dictionary-error")
                                        .accessibility_id("dictionary.error")
                                        .role(Role::Alert)
                                        .aria_label(error.clone())
                                        .text_size(px(12.))
                                        .text_color(theme.danger)
                                        .child(error),
                                )
                            })
                            .child(
                                div()
                                    .flex()
                                    .gap(px(8.))
                                    .pt(px(4.))
                                    .child(
                                        button(
                                            "save-word",
                                            "dictionary.save",
                                            "Save",
                                            ButtonKind::Primary,
                                            hue,
                                            &theme,
                                        )
                                        .on_click(
                                            cx.listener(|this, _, window, cx| {
                                                this.save(window, cx)
                                            }),
                                        ),
                                    )
                                    .when(can_delete, |el| {
                                        el.child(
                                            button(
                                                "delete-word",
                                                "dictionary.delete",
                                                "Delete",
                                                ButtonKind::Danger,
                                                hue,
                                                &theme,
                                            )
                                            .on_click(
                                                cx.listener(|this, _, window, cx| {
                                                    this.delete(window, cx)
                                                }),
                                            ),
                                        )
                                    }),
                            ),
                    ),
            )
            .when_some(self.toast.as_ref(), |el, toast| {
                el.child(
                    div()
                        .id("dictionary-toast")
                        .accessibility_id("dictionary.toast")
                        .role(Role::Status)
                        .aria_label(toast.message.clone())
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(12.))
                        .px(px(14.))
                        .py(px(8.))
                        .rounded(px(12.))
                        .bg(if theme.dark {
                            theme.surface_3
                        } else {
                            theme.text
                        })
                        .text_color(if theme.dark {
                            theme.text
                        } else {
                            theme.surface
                        })
                        .text_size(px(13.))
                        .child(toast.message.clone())
                        .when(toast.undo, |el| {
                            el.child(
                                div()
                                    .id("toast-undo")
                                    .accessibility_id("dictionary.toast.undo")
                                    .role(Role::Button)
                                    .aria_label("Undo")
                                    .aria_keyshortcuts("Control+Z")
                                    .tab_index(0)
                                    .px(px(10.))
                                    .py(px(2.))
                                    .rounded(px(8.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .cursor_pointer()
                                    .hover(|s| s.opacity(0.8))
                                    .on_click(
                                        cx.listener(|this, _, window, cx| this.undo(window, cx)),
                                    )
                                    .child("Undo  Ctrl+Z"),
                            )
                        }),
                )
            })
    }
}

fn empty_state(title: &str, hint: &str, theme: &Theme) -> gpui::Div {
    div()
        .size_full()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap(px(4.))
        .child(
            div()
                .text_size(px(14.))
                .text_color(theme.text_2)
                .child(SharedString::from(title.to_string())),
        )
        .child(
            div()
                .text_size(px(12.))
                .text_color(theme.text_3)
                .child(SharedString::from(hint.to_string())),
        )
}

pub fn group_thousands(n: usize) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, ch) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out
}
