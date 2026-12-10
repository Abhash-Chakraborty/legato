//! The main window: a sidebar with the two pages and the recording bar's switch.

use std::path::PathBuf;

use gpui::{
    App, Context, Entity, FocusHandle, FontWeight, KeyBinding, Role, SharedString, Toggled, Window,
    actions, div, prelude::*, px,
};

use crate::{
    bar::{self, BarState},
    dictionary_view::DictionaryView,
    scratchpad_view::ScratchpadView,
    theme::{Hue, Theme, ui_font},
};

actions!(
    root,
    [
        ShowDictionary,
        ShowScratchpad,
        ToggleBar,
        FocusNext,
        FocusPrevious
    ]
);

pub fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("ctrl-1", ShowDictionary, None),
        KeyBinding::new("ctrl-2", ShowScratchpad, None),
        KeyBinding::new("ctrl-b", ToggleBar, None),
        KeyBinding::new("tab", FocusNext, None),
        KeyBinding::new("shift-tab", FocusPrevious, None),
    ]);
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Page {
    Dictionary,
    Scratchpad,
}

pub struct RootView {
    pub(crate) page: Page,
    pub(crate) dictionary: Entity<DictionaryView>,
    pub(crate) scratchpad: Entity<ScratchpadView>,
    pub(crate) focus: FocusHandle,
    profile_label: SharedString,
    exclude_bar_from_capture: bool,
    _subscriptions: Vec<gpui::Subscription>,
}

impl RootView {
    pub fn new(
        profile_dir: PathBuf,
        exclude_bar_from_capture: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let dictionary = cx.new(|cx| DictionaryView::new(profile_dir.clone(), window, cx));
        let scratchpad = cx.new(|cx| ScratchpadView::new(profile_dir.clone(), window, cx));
        let subscriptions = vec![
            cx.observe_global::<BarState>(|_, cx| cx.notify()),
            cx.observe_window_appearance(window, |_, _, cx| cx.notify()),
        ];
        let focus = cx.focus_handle();
        // Start in the filter, so typing narrows the list straight away.
        let filter = dictionary.read(cx).filter.read(cx).focus_handle.clone();
        window.focus(&filter, cx);
        Self {
            page: Page::Dictionary,
            dictionary,
            scratchpad,
            focus,
            profile_label: profile_dir.display().to_string().into(),
            exclude_bar_from_capture,
            _subscriptions: subscriptions,
        }
    }

    pub(crate) fn show(&mut self, page: Page, window: &mut Window, cx: &mut Context<Self>) {
        self.page = page;
        let handle = match page {
            Page::Dictionary => self
                .dictionary
                .read(cx)
                .filter
                .read(cx)
                .focus_handle
                .clone(),
            Page::Scratchpad => self
                .scratchpad
                .read(cx)
                .editor
                .read(cx)
                .focus_handle
                .clone(),
        };
        window.focus(&handle, cx);
        cx.notify();
    }

    fn show_dictionary(&mut self, _: &ShowDictionary, window: &mut Window, cx: &mut Context<Self>) {
        self.show(Page::Dictionary, window, cx);
    }

    fn show_scratchpad(&mut self, _: &ShowScratchpad, window: &mut Window, cx: &mut Context<Self>) {
        self.show(Page::Scratchpad, window, cx);
    }

    fn toggle_bar(&mut self, _: &ToggleBar, _: &mut Window, cx: &mut Context<Self>) {
        bar::toggle(cx, self.exclude_bar_from_capture);
    }

    fn focus_next(&mut self, _: &FocusNext, window: &mut Window, cx: &mut Context<Self>) {
        window.focus_next(cx);
    }

    fn focus_previous(&mut self, _: &FocusPrevious, window: &mut Window, cx: &mut Context<Self>) {
        window.focus_prev(cx);
    }

    fn nav_item(
        &self,
        page: Page,
        label: &'static str,
        automation_id: &'static str,
        shortcut: &'static str,
        hue: Hue,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let selected = self.page == page;
        let ring = theme.focus_ring;
        div()
            .id(automation_id)
            .accessibility_id(automation_id)
            .role(Role::Tab)
            .aria_label(label)
            .aria_selected(selected)
            .aria_keyshortcuts(shortcut)
            .tab_index(0)
            .h(px(36.))
            .px(px(10.))
            .flex()
            .items_center()
            .gap(px(10.))
            .rounded(px(10.))
            .border_1()
            .border_color(gpui::transparent_black())
            .cursor_pointer()
            .when(selected, |el| el.bg(theme.sidebar_active))
            .when(!selected, |el| el.hover(|s| s.bg(theme.surface_3)))
            .focus_visible(move |s| s.border_2().border_color(ring))
            .on_click(cx.listener(move |this, _, window, cx| this.show(page, window, cx)))
            // The page's colour, as a small mark beside its name.
            .child(div().size(px(8.)).rounded_full().bg(theme.hue(hue)))
            .child(
                div()
                    .text_size(px(14.))
                    .when(selected, |el| el.font_weight(FontWeight::MEDIUM))
                    .child(label),
            )
    }
}

impl Render for RootView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::for_window(window);
        let bar_open = bar::is_open(cx);
        let ring = theme.focus_ring;
        let page: gpui::AnyElement = match self.page {
            Page::Dictionary => self.dictionary.clone().into_any_element(),
            Page::Scratchpad => self.scratchpad.clone().into_any_element(),
        };

        div()
            .id("root")
            .role(Role::Application)
            .aria_label("Legato GPUI spike")
            .key_context("Root")
            .track_focus(&self.focus)
            .on_action(cx.listener(Self::show_dictionary))
            .on_action(cx.listener(Self::show_scratchpad))
            .on_action(cx.listener(Self::toggle_bar))
            .on_action(cx.listener(Self::focus_next))
            .on_action(cx.listener(Self::focus_previous))
            .size_full()
            .flex()
            .bg(theme.bg)
            .text_color(theme.text)
            .font_family(ui_font(cx))
            .text_size(px(14.))
            .child(
                div()
                    .id("sidebar")
                    .role(Role::Navigation)
                    .aria_label("Pages")
                    .w(px(200.))
                    .flex_none()
                    .flex()
                    .flex_col()
                    .justify_between()
                    .p(px(12.))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(2.))
                            .child(
                                div()
                                    .px(px(10.))
                                    .pt(px(6.))
                                    .pb(px(14.))
                                    .text_size(px(15.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child("Legato"),
                            )
                            .child(
                                div()
                                    .id("page-tabs")
                                    .role(Role::TabList)
                                    .aria_label("Pages")
                                    .flex()
                                    .flex_col()
                                    .gap(px(2.))
                                    .child(self.nav_item(
                                        Page::Dictionary,
                                        "Dictionary",
                                        "nav.dictionary",
                                        "Control+1",
                                        Hue::Dictionary,
                                        &theme,
                                        cx,
                                    ))
                                    .child(self.nav_item(
                                        Page::Scratchpad,
                                        "Scratchpad",
                                        "nav.scratchpad",
                                        "Control+2",
                                        Hue::Scratchpad,
                                        &theme,
                                        cx,
                                    )),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(8.))
                            .child(
                                div()
                                    .id("bar-toggle")
                                    .accessibility_id("bar.toggle")
                                    .role(Role::Switch)
                                    .aria_label("Recording bar")
                                    .aria_toggled(if bar_open {
                                        Toggled::True
                                    } else {
                                        Toggled::False
                                    })
                                    .aria_keyshortcuts("Control+B")
                                    .tab_index(0)
                                    .px(px(10.))
                                    .py(px(8.))
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .rounded(px(10.))
                                    .border_1()
                                    .border_color(gpui::transparent_black())
                                    .cursor_pointer()
                                    .hover(|s| s.bg(theme.surface_3))
                                    .focus_visible(move |s| s.border_2().border_color(ring))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        bar::toggle(cx, this.exclude_bar_from_capture)
                                    }))
                                    .child(
                                        div()
                                            .flex()
                                            .flex_col()
                                            .child(div().text_size(px(13.)).child("Recording bar"))
                                            .child(
                                                div()
                                                    .text_size(px(11.))
                                                    .text_color(theme.text_3)
                                                    .child("Ctrl+B"),
                                            ),
                                    )
                                    .child(switch(bar_open, &theme)),
                            )
                            .child(
                                div()
                                    .px(px(10.))
                                    .text_size(px(11.))
                                    .text_color(theme.text_4)
                                    .child(self.profile_label.clone()),
                            ),
                    ),
            )
            .child(
                div()
                    .id("content")
                    .role(Role::Main)
                    .flex_1()
                    .min_w_0()
                    .py(px(8.))
                    .pr(px(8.))
                    .child(
                        div()
                            .size_full()
                            .rounded(px(18.))
                            .border_1()
                            .border_color(theme.border)
                            .bg(theme.surface_2)
                            .child(page),
                    ),
            )
    }
}

/// The switch's look; the row around it carries the role and state.
fn switch(on: bool, theme: &Theme) -> impl IntoElement {
    div()
        .w(px(34.))
        .h(px(20.))
        .flex_none()
        .rounded_full()
        .p(px(2.))
        .bg(if on {
            theme.accent_fill
        } else {
            theme.border_strong
        })
        .flex()
        .when(on, |el| el.justify_end())
        .child(div().size(px(16.)).rounded_full().bg(gpui::white()))
}
