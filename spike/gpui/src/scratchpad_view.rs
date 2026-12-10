//! The Scratchpad page: one multi-line note, saved to the profile folder as you type.

use std::{path::PathBuf, time::Duration};

use gpui::{
    App, Context, Entity, FontWeight, KeyBinding, Role, Subscription, Task, Window, actions, div,
    prelude::*, px,
};

use crate::{
    store,
    text_field::{FieldEvent, TextField},
    theme::{Hue, Theme},
};

actions!(scratchpad, [SaveNow]);

pub const KEY_CONTEXT: &str = "Scratchpad";
/// Typing pauses this long before the note is written to disk.
const AUTOSAVE_AFTER: Duration = Duration::from_millis(800);

pub fn bind_keys(cx: &mut App) {
    cx.bind_keys([KeyBinding::new("ctrl-s", SaveNow, Some(KEY_CONTEXT))]);
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SaveState {
    Saved,
    Pending,
    Failed,
}

pub struct ScratchpadView {
    pub(crate) editor: Entity<TextField>,
    profile_dir: PathBuf,
    pub(crate) save_state: SaveState,
    save_error: Option<String>,
    autosave: Option<Task<()>>,
    /// Counts edits, so a save that finishes after newer typing doesn't say "Saved".
    edit_generation: u64,
    _subscription: Subscription,
}

impl ScratchpadView {
    pub fn new(profile_dir: PathBuf, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let (text, save_error) = match store::load_scratchpad(&profile_dir) {
            Ok(text) => (text, None),
            Err(e) => (
                String::new(),
                Some(format!("Couldn't read the saved note: {e}")),
            ),
        };
        let editor = cx.new(|cx| {
            TextField::new(
                true,
                "scratchpad.editor",
                "Scratchpad note",
                "Write anything. It saves as you type.",
                cx,
            )
            .with_hue(Hue::Scratchpad)
        });
        editor.update(cx, |field, cx| field.set_text(&text, window, cx));
        let subscription = cx.subscribe_in(&editor, window, |this, _, event, _, cx| {
            if let FieldEvent::Changed = event {
                this.schedule_save(cx);
            }
        });
        Self {
            editor,
            profile_dir,
            save_state: if save_error.is_some() {
                SaveState::Failed
            } else {
                SaveState::Saved
            },
            save_error,
            autosave: None,
            edit_generation: 0,
            _subscription: subscription,
        }
    }

    fn schedule_save(&mut self, cx: &mut Context<Self>) {
        self.save_state = SaveState::Pending;
        self.edit_generation += 1;
        // Replacing the task drops the previous one, which cancels its wait.
        self.autosave = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(AUTOSAVE_AFTER).await;
            this.update(cx, |this, cx| this.save(cx)).ok();
        }));
        cx.notify();
    }

    fn save_now(&mut self, _: &SaveNow, _: &mut Window, cx: &mut Context<Self>) {
        self.autosave = None;
        self.save(cx);
    }

    /// Writes the note off the UI thread and marks it saved when the write lands.
    pub(crate) fn save(&mut self, cx: &mut Context<Self>) {
        let text = self.editor.read(cx).text().as_bytes().to_vec();
        let path = self.profile_dir.join(store::SCRATCHPAD_FILE);
        let sequence = store::Slot::Scratchpad.next_sequence();
        let generation = self.edit_generation;
        let write = cx.background_executor().spawn(async move {
            store::write_if_newest(store::Slot::Scratchpad, sequence, &path, &text)
        });
        cx.spawn(async move |this, cx| {
            let result = write.await;
            this.update(cx, |this, cx| {
                match result {
                    // A newer save is on its way; it will report.
                    Ok(false) => {}
                    Ok(true) => {
                        if this.edit_generation == generation {
                            this.save_state = SaveState::Saved;
                            this.save_error = None;
                        }
                    }
                    Err(e) => {
                        this.save_state = SaveState::Failed;
                        this.save_error = Some(format!("Couldn't save: {e}"));
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }
}

impl Render for ScratchpadView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::for_window(window);
        let text = self.editor.read(cx).text();
        let words = text.split_whitespace().count();
        let characters = text.chars().count();
        let (status, status_color) = match self.save_state {
            SaveState::Saved => ("Saved".to_string(), theme.text_3),
            SaveState::Pending => ("Saving\u{2026}".to_string(), theme.text_3),
            SaveState::Failed => (
                self.save_error
                    .clone()
                    .unwrap_or_else(|| "Couldn't save".into()),
                theme.danger,
            ),
        };
        let counts = format!(
            "{} {} \u{b7} {} {}",
            words,
            if words == 1 { "word" } else { "words" },
            characters,
            if characters == 1 {
                "character"
            } else {
                "characters"
            }
        );

        div()
            .id("scratchpad-page")
            .key_context(KEY_CONTEXT)
            .on_action(cx.listener(Self::save_now))
            .size_full()
            .flex()
            .flex_col()
            .gap(px(12.))
            .p(px(20.))
            .child(
                div()
                    .flex()
                    .items_baseline()
                    .justify_between()
                    .child(
                        div()
                            .id("scratchpad-title")
                            .role(Role::Heading)
                            .aria_level(1)
                            .aria_label("Scratchpad")
                            .text_size(px(20.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("Scratchpad"),
                    )
                    .child(
                        div()
                            .id("scratchpad-status")
                            .accessibility_id("scratchpad.status")
                            .role(Role::Status)
                            .aria_label(status.clone())
                            .text_size(px(12.))
                            .text_color(status_color)
                            .child(status),
                    ),
            )
            .child(div().flex_1().min_h_0().child(self.editor.clone()))
            .child(
                div()
                    .flex()
                    .justify_between()
                    .text_size(px(12.))
                    .text_color(theme.text_3)
                    .child(counts)
                    .child("Ctrl+S saves now \u{b7} Ctrl+Z undo \u{b7} Ctrl+Y redo"),
            )
    }
}
