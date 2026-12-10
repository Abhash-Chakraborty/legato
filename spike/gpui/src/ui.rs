//! Small shared pieces: buttons and section labels in Legato's style.

use gpui::{Div, ElementId, Role, SharedString, Stateful, div, prelude::*, px};

use crate::theme::{Hue, Theme};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ButtonKind {
    /// Filled with the page's colour; the main action.
    Primary,
    /// Quiet: text on the surface, a tint on hover.
    Subtle,
    /// Quiet, in the danger colour.
    Danger,
}

/// A button that works with the mouse, Tab plus Enter or Space, and screen readers
/// (role Button, its label as the name, Invoke from UI Automation).
pub fn button(
    id: impl Into<ElementId>,
    automation_id: &'static str,
    label: impl Into<SharedString>,
    kind: ButtonKind,
    hue: Hue,
    theme: &Theme,
) -> Stateful<Div> {
    let label: SharedString = label.into();
    let (bg, fg, hover) = match kind {
        ButtonKind::Primary => (
            theme.hue_fill(hue),
            theme.on_accent,
            theme.hue_fill(hue).opacity(0.88),
        ),
        ButtonKind::Subtle => (theme.surface, theme.text, theme.surface_3),
        ButtonKind::Danger => (theme.surface, theme.danger, theme.danger_soft),
    };
    let ring = theme.focus_ring;
    div()
        .id(id)
        .accessibility_id(automation_id)
        .role(Role::Button)
        .aria_label(label.clone())
        .tab_index(0)
        .h(px(32.))
        .px(px(14.))
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .rounded(px(16.))
        .border_1()
        .border_color(if kind == ButtonKind::Primary {
            bg
        } else {
            theme.border_strong
        })
        .bg(bg)
        .text_color(fg)
        .text_size(px(13.))
        .cursor_pointer()
        .hover(move |style| style.bg(hover))
        .focus_visible(move |style| style.border_2().border_color(ring))
        .child(label)
}

/// A small label above a field.
pub fn field_label(text: &'static str, theme: &Theme) -> Div {
    div()
        .text_size(px(12.))
        .text_color(theme.text_3)
        .child(text)
}
