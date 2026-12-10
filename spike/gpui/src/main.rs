//! Legato GPUI spike: the Dictionary, the Scratchpad and the recording bar, built with
//! GPUI to judge it as a replacement for the app's web view.
//!
//! It reads no user data and makes no network calls. Its only folder on disk is the
//! profile directory, which can never be the real app's. Every word in it is made up.

#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod bar;
mod dictionary;
mod dictionary_view;
mod platform_win;
mod root_view;
mod scratchpad_view;
mod self_test;
mod store;
mod text_buffer;
mod text_field;
mod theme;
mod ui;

use std::{
    cell::Cell,
    env,
    ffi::OsString,
    path::{Component, Path, PathBuf},
    process::ExitCode,
    rc::Rc,
    time::Instant,
};

use gpui::{App, Bounds, TitlebarOptions, WindowBounds, WindowOptions, prelude::*, px, size};
use gpui_platform::application;

use crate::{bar::BarState, root_view::RootView};

const WINDOW_TITLE: &str = "Legato GPUI spike";
/// The spike's own identifier, used for its windows and default data folder.
pub const SPIKE_ID: &str = "io.github.abhash-chakraborty.legato.gpui-spike";
/// The GPUI revision in Cargo.toml, for reports.
pub const GPUI_REV: &str = "72729192efec27c9f1072f5fba3c272dc38ee2fa";
/// Data folders of the real app (Legato, and Handy before it) the spike must never use.
const PROTECTED_DIR_NAMES: [&str; 2] = ["io.github.abhash-chakraborty.legato", "com.pais.handy"];

const USAGE: &str = "\
Usage: legato-gpui-spike [options]

  --profile-dir <DIR>       Folder for the spike's own data.
                            Default: %APPDATA%\\io.github.abhash-chakraborty.legato.gpui-spike
  --bar                     Open the recording bar at startup.
  --bar-exclude-capture     Keep the recording bar out of screenshots and screen sharing.
  --self-test               Drive the windows through a scripted run, write a JSON report
                            and exit: 0 passed, 1 failed, 3 skipped (no window possible).
  --self-test-out <FILE>    Where the report goes. Default: <profile>\\self-test.json
  -h, --help                Show this help.

The release build has no console, so this text only shows from a debug build.";

#[derive(Default)]
struct Args {
    profile_dir: Option<PathBuf>,
    bar: bool,
    bar_exclude_capture: bool,
    self_test: bool,
    self_test_out: Option<PathBuf>,
}

fn main() -> ExitCode {
    let started = Instant::now();
    let args = match parse_args(env::args_os().skip(1)) {
        Ok(Some(args)) => args,
        Ok(None) => {
            println!("{USAGE}");
            return ExitCode::SUCCESS;
        }
        Err(message) => {
            eprintln!("{message}\n\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    let profile_dir = match args
        .profile_dir
        .clone()
        .map_or_else(default_profile_dir, Ok)
    {
        Ok(dir) => dir,
        Err(message) => {
            eprintln!("{message}");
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

    // The self-test works in a fresh folder of its own inside the profile.
    let (data_dir, shared) = if args.self_test {
        let out = args
            .self_test_out
            .clone()
            .unwrap_or_else(|| profile_dir.join("self-test.json"));
        let shared = self_test::Shared::new(out, started);
        shared.install_guards();
        match self_test::prepare_profile(&profile_dir) {
            Ok(dir) => (dir, Some(shared)),
            Err(e) => shared.finish("failed", Some(format!("couldn't prepare the profile: {e}"))),
        }
    } else {
        (profile_dir, None)
    };

    application().run(move |cx: &mut App| {
        theme::init_font(cx);
        text_field::bind_keys(cx);
        dictionary_view::bind_keys(cx);
        scratchpad_view::bind_keys(cx);
        root_view::bind_keys(cx);
        cx.set_global(BarState::default());

        // Closing the main window ends the app, even while the bar is open.
        let main_id = Rc::new(Cell::new(None));
        let closed_id = main_id.clone();
        cx.on_window_closed(move |cx, window_id| {
            if closed_id.get() == Some(window_id) || cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();

        let bounds = Bounds::centered(None, size(px(940.0), px(640.0)), cx);
        let exclude = args.bar_exclude_capture;
        let dir = data_dir.clone();
        let opening = cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: Some(TitlebarOptions {
                    title: Some(WINDOW_TITLE.into()),
                    ..Default::default()
                }),
                app_id: Some(SPIKE_ID.into()),
                // The self-test can't count on its window becoming active on a CI
                // desktop, so it lifts GPUI's 30 fps cap for inactive windows.
                inactive_frame_interval: if shared.is_some() {
                    None
                } else {
                    WindowOptions::default().inactive_frame_interval
                },
                ..Default::default()
            },
            move |window, cx| {
                main_id.set(Some(window.window_handle().window_id()));
                cx.new(|cx| RootView::new(dir, exclude, window, cx))
            },
        );
        cx.activate(true);

        match shared {
            Some(shared) => {
                cx.spawn(async move |cx| self_test::run(opening, shared, data_dir, cx).await)
                    .detach();
            }
            None => {
                opening.detach_and_log_err(cx);
                if args.bar {
                    bar::open(cx, exclude);
                }
            }
        }
    });

    ExitCode::SUCCESS
}

/// Returns the parsed arguments, or `None` when help was asked for.
fn parse_args(mut args: impl Iterator<Item = OsString>) -> Result<Option<Args>, String> {
    let mut parsed = Args::default();
    while let Some(arg) = args.next() {
        let text = arg.to_str().map(str::to_string);
        match text.as_deref() {
            Some("-h" | "--help") => return Ok(None),
            Some("--bar") => parsed.bar = true,
            Some("--bar-exclude-capture") => parsed.bar_exclude_capture = true,
            Some("--self-test") => parsed.self_test = true,
            Some("--profile-dir") => {
                let value = args
                    .next()
                    .ok_or_else(|| "--profile-dir needs a folder".to_string())?;
                parsed.profile_dir = Some(PathBuf::from(value));
            }
            Some("--self-test-out") => {
                let value = args
                    .next()
                    .ok_or_else(|| "--self-test-out needs a file".to_string())?;
                parsed.self_test_out = Some(PathBuf::from(value));
            }
            Some(text) if text.starts_with("--profile-dir=") => {
                parsed.profile_dir = Some(PathBuf::from(&text["--profile-dir=".len()..]));
            }
            Some(text) if text.starts_with("--self-test-out=") => {
                parsed.self_test_out = Some(PathBuf::from(&text["--self-test-out=".len()..]));
            }
            _ => return Err(format!("Unknown argument: {}", arg.to_string_lossy())),
        }
    }
    Ok(Some(parsed))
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
