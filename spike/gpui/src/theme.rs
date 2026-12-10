//! Legato's design tokens (src/styles/theme.css and play.css in the app), light and dark.

use gpui::{App, Global, Hsla, SharedString, Window, WindowAppearance, rgb, rgba};

#[derive(Clone, Copy)]
pub struct Theme {
    pub dark: bool,
    pub bg: Hsla,
    pub surface: Hsla,
    pub surface_2: Hsla,
    pub surface_3: Hsla,
    pub border: Hsla,
    pub border_strong: Hsla,
    pub sidebar_active: Hsla,
    pub text: Hsla,
    pub text_2: Hsla,
    pub text_3: Hsla,
    pub text_4: Hsla,
    /// Teal for text and lines.
    pub accent: Hsla,
    /// Teal for surfaces with white marks on them.
    pub accent_fill: Hsla,
    pub accent_fill_hover: Hsla,
    pub accent_soft: Hsla,
    pub on_accent: Hsla,
    pub danger: Hsla,
    pub danger_soft: Hsla,
    pub ok: Hsla,
    pub focus_ring: Hsla,
    pub selection: Hsla,
    pub highlight: Hsla,
    /// The Dictionary's page colour (violet).
    pub dictionary_hue: Hsla,
    /// The Scratchpad's page colour (orange).
    pub scratchpad_hue: Hsla,
    /// The recording bar is a dark pill in both themes, like the app's island.
    pub bar_bg: Hsla,
    pub bar_text: Hsla,
    pub bar_meter: Hsla,
    pub bar_button: Hsla,
}

impl Theme {
    pub fn for_window(window: &Window) -> Self {
        match window.appearance() {
            WindowAppearance::Dark | WindowAppearance::VibrantDark => Self::dark(),
            WindowAppearance::Light | WindowAppearance::VibrantLight => Self::light(),
        }
    }

    pub fn light() -> Self {
        Self {
            dark: false,
            bg: rgb(0xf3f2ee).into(),
            surface: rgb(0xfcfcfb).into(),
            surface_2: rgb(0xf5f4f0).into(),
            surface_3: rgb(0xedebe5).into(),
            border: rgb(0xebe8e1).into(),
            border_strong: rgb(0xd9d5cc).into(),
            sidebar_active: rgb(0xe4e9e7).into(),
            text: rgb(0x1a1a1a).into(),
            text_2: rgb(0x4a4845).into(),
            text_3: rgb(0x8a8580).into(),
            text_4: rgb(0xb3afa8).into(),
            accent: rgb(0x1a5c5c).into(),
            accent_fill: rgb(0x1a5c5c).into(),
            accent_fill_hover: rgb(0x247872).into(),
            accent_soft: rgb(0xe9f5f2).into(),
            on_accent: rgb(0xffffff).into(),
            danger: rgb(0xc7423d).into(),
            danger_soft: rgb(0xfbe7e6).into(),
            ok: rgb(0x2f9e6e).into(),
            focus_ring: rgb(0x1a1a1a).into(),
            selection: rgba(0x24787240).into(),
            highlight: rgba(0x6d4fd824).into(),
            dictionary_hue: rgb(0x6d4fd8).into(),
            scratchpad_hue: rgb(0xbd4410).into(),
            bar_bg: rgba(0x1a1a1aeb).into(),
            bar_text: rgb(0xf1f0ec).into(),
            bar_meter: rgb(0x6ec1b6).into(),
            bar_button: rgba(0xffffff1f).into(),
        }
    }

    pub fn dark() -> Self {
        Self {
            dark: true,
            bg: rgb(0x151615).into(),
            surface: rgb(0x1d1e1d).into(),
            surface_2: rgb(0x242624).into(),
            surface_3: rgb(0x2c2e2c).into(),
            border: rgb(0x2a2c2a).into(),
            border_strong: rgb(0x3a3d3a).into(),
            sidebar_active: rgb(0x273331).into(),
            text: rgb(0xf1f0ec).into(),
            text_2: rgb(0xc7c5bf).into(),
            text_3: rgb(0x8e8b85).into(),
            text_4: rgb(0x5f5d58).into(),
            accent: rgb(0x66b8ad).into(),
            accent_fill: rgb(0x1d6f6a).into(),
            accent_fill_hover: rgb(0x23807a).into(),
            accent_soft: rgb(0x1b2d2a).into(),
            on_accent: rgb(0xffffff).into(),
            danger: rgb(0xe0605a).into(),
            danger_soft: rgb(0x3a1f1e).into(),
            ok: rgb(0x2f9e6e).into(),
            focus_ring: rgb(0xf1f0ec).into(),
            selection: rgba(0x4fa49950).into(),
            highlight: rgba(0xb6a5ff30).into(),
            dictionary_hue: rgb(0xb6a5ff).into(),
            scratchpad_hue: rgb(0xfbb27a).into(),
            bar_bg: rgba(0x1d1e1df0).into(),
            bar_text: rgb(0xf1f0ec).into(),
            bar_meter: rgb(0x6ec1b6).into(),
            bar_button: rgba(0xffffff1f).into(),
        }
    }
}

/// A page's own colour. As in the app (`data-hue` in play.css), it becomes the
/// page's accent: focus borders, the caret, selected rows and primary buttons.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Hue {
    Brand,
    Dictionary,
    Scratchpad,
}

impl Theme {
    /// The hue for text, lines and the caret.
    pub fn hue(&self, hue: Hue) -> Hsla {
        match hue {
            Hue::Brand => self.accent,
            Hue::Dictionary => self.dictionary_hue,
            Hue::Scratchpad => self.scratchpad_hue,
        }
    }

    /// The hue for filled buttons with white text on them (`--hf`).
    pub fn hue_fill(&self, hue: Hue) -> Hsla {
        match hue {
            Hue::Brand => self.accent_fill,
            Hue::Dictionary => rgb(0x6d4fd8).into(),
            Hue::Scratchpad => rgb(0xc2410c).into(),
        }
    }
}

/// The UI font: Figtree is the app's, but it isn't installed on a stock Windows, so the
/// spike uses the app's fallback, Segoe UI Variable (Windows 11), then Segoe UI.
pub struct UiFont(pub SharedString);

impl Global for UiFont {}

pub fn init_font(cx: &mut App) {
    let names = cx.text_system().all_font_names();
    let family = ["Figtree", "Segoe UI Variable Text", "Segoe UI"]
        .into_iter()
        .find(|family| names.iter().any(|name| name == family))
        .unwrap_or("Segoe UI");
    cx.set_global(UiFont(family.into()));
}

pub fn ui_font(cx: &App) -> SharedString {
    cx.try_global::<UiFont>()
        .map(|font| font.0.clone())
        .unwrap_or_else(|| "Segoe UI".into())
}
