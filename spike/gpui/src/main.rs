//! Legato GPUI spike: one window with a synthetic Dictionary list.
//!
//! It reads no user data and makes no network calls. Its only folder on disk is the
//! profile directory, which can never be the real app's.

#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

use std::{
    env,
    ffi::OsString,
    path::{Component, Path, PathBuf},
    process::ExitCode,
};

use gpui::{
    App, Bounds, Context, SharedString, TitlebarOptions, Window, WindowBounds, WindowOptions, div,
    prelude::*, px, rgb, size, uniform_list,
};
use gpui_platform::application;

const WINDOW_TITLE: &str = "Legato GPUI spike";
/// The spike's own identifier, used for its window and default data folder.
const SPIKE_ID: &str = "io.github.abhash-chakraborty.legato.gpui-spike";
/// Data folders of the real app (Legato, and Handy before it) the spike must never use.
const PROTECTED_DIR_NAMES: [&str; 2] = ["io.github.abhash-chakraborty.legato", "com.pais.handy"];
const WORD_COUNT: usize = 2_500;

const USAGE: &str = "\
Usage: legato-gpui-spike [--profile-dir <DIR>]

  --profile-dir <DIR>  Folder for the spike's own data.
                       Default: %APPDATA%\\io.github.abhash-chakraborty.legato.gpui-spike
  -h, --help           Show this help.";

fn main() -> ExitCode {
    let profile_dir = match parse_args(env::args_os().skip(1)) {
        Ok(Some(dir)) => dir,
        Ok(None) => {
            println!("{USAGE}");
            return ExitCode::SUCCESS;
        }
        Err(message) => {
            eprintln!("{message}\n\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    if let Err(message) = check_profile_dir(&profile_dir) {
        eprintln!("{message}");
        return ExitCode::from(2);
    }
    if let Err(error) = std::fs::create_dir_all(&profile_dir) {
        eprintln!("Could not create {}: {error}", profile_dir.display());
        return ExitCode::FAILURE;
    }

    let words = synthetic_words(WORD_COUNT);
    let profile_label: SharedString = profile_dir.display().to_string().into();

    application().run(move |cx: &mut App| {
        cx.on_window_closed(|cx, _window_id| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();

        let bounds = Bounds::centered(None, size(px(520.0), px(680.0)), cx);
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: Some(TitlebarOptions {
                    title: Some(WINDOW_TITLE.into()),
                    ..Default::default()
                }),
                app_id: Some(SPIKE_ID.into()),
                ..Default::default()
            },
            |_window, cx| {
                cx.new(|_cx| DictionaryList {
                    words,
                    profile_dir: profile_label,
                })
            },
        )
        .detach_and_log_err(cx);
        cx.activate(true);
    });

    ExitCode::SUCCESS
}

/// Returns the profile directory to use, or `None` when help was asked for.
fn parse_args(mut args: impl Iterator<Item = OsString>) -> Result<Option<PathBuf>, String> {
    let mut profile_dir = None;
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("-h" | "--help") => return Ok(None),
            Some("--profile-dir") => {
                let value = args
                    .next()
                    .ok_or_else(|| "--profile-dir needs a folder".to_string())?;
                profile_dir = Some(PathBuf::from(value));
            }
            Some(text) if text.starts_with("--profile-dir=") => {
                profile_dir = Some(PathBuf::from(&text["--profile-dir=".len()..]));
            }
            _ => return Err(format!("Unknown argument: {}", arg.to_string_lossy())),
        }
    }
    match profile_dir {
        Some(dir) => Ok(Some(dir)),
        None => default_profile_dir().map(Some),
    }
}

fn default_profile_dir() -> Result<PathBuf, String> {
    let base = if cfg!(windows) {
        env::var_os("APPDATA").map(PathBuf::from)
    } else {
        env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .or_else(|| env::var_os("HOME").map(|home| Path::new(&home).join(".local/share")))
    };
    base.map(|base| base.join(SPIKE_ID))
        .ok_or_else(|| "No data folder found; pass --profile-dir".to_string())
}

/// Refuses any folder that is, or sits inside, the real app's data folder.
fn check_profile_dir(dir: &Path) -> Result<(), String> {
    let protected = dir.components().any(|component| match component {
        Component::Normal(name) => name.to_str().is_some_and(|name| {
            PROTECTED_DIR_NAMES
                .iter()
                .any(|protected| name.eq_ignore_ascii_case(protected))
        }),
        _ => false,
    });
    if protected {
        Err(format!(
            "{} belongs to the real app; the spike keeps its data apart",
            dir.display()
        ))
    } else {
        Ok(())
    }
}

struct SyntheticWord {
    word: SharedString,
    heard_as: SharedString,
}

/// Made-up Dictionary entries, numbered so a row is easy to find while scrolling.
fn synthetic_words(count: usize) -> Vec<SyntheticWord> {
    (1..=count)
        .map(|n| SyntheticWord {
            word: format!("Word {n:04}").into(),
            heard_as: format!("wurd {n:04}").into(),
        })
        .collect()
}

struct DictionaryList {
    words: Vec<SyntheticWord>,
    profile_dir: SharedString,
}

impl Render for DictionaryList {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .flex()
            .flex_col()
            .size_full()
            .bg(rgb(0xfafaf9))
            .text_color(rgb(0x1c1917))
            .font_family("Segoe UI")
            .text_sm()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .px_4()
                    .py_3()
                    .border_b_1()
                    .border_color(rgb(0xe7e5e4))
                    .child(div().text_lg().child("Dictionary"))
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(0x78716c))
                            .child(format!(
                                "{} synthetic words · profile {}",
                                self.words.len(),
                                self.profile_dir
                            )),
                    ),
            )
            .child(
                uniform_list(
                    "dictionary-words",
                    self.words.len(),
                    cx.processor(|this, range, _window, _cx| {
                        let mut rows = Vec::new();
                        for ix in range {
                            let entry: &SyntheticWord = &this.words[ix];
                            rows.push(
                                div()
                                    .id(ix)
                                    .flex()
                                    .justify_between()
                                    .px_4()
                                    .py_1()
                                    .border_b_1()
                                    .border_color(rgb(0xf0efed))
                                    .child(entry.word.clone())
                                    .child(
                                        div()
                                            .text_color(rgb(0x78716c))
                                            .child(entry.heard_as.clone()),
                                    ),
                            );
                        }
                        rows
                    }),
                )
                .flex_1(),
            )
    }
}
