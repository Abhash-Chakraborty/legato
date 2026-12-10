//! `--self-test`: opens the real windows, drives them through GPUI's own key dispatch
//! and input-method entry points, measures what it can and writes a JSON report.
//!
//! Exit codes: 0 passed, 1 failed, 3 skipped (no window could be created, as on a
//! machine without a desktop session or a Direct3D device).

use std::{
    cell::Cell,
    path::{Path, PathBuf},
    rc::Rc,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use gpui::{
    AnyWindowHandle, App, AsyncApp, Context, EntityInputHandler, Keystroke, Window, WindowHandle,
};
use serde::Serialize;

use crate::{
    GPUI_REV,
    bar::{self, BarState},
    dictionary_view::SYNTHETIC_WORDS,
    root_view::{Page, RootView},
    store,
};

pub const EXIT_SKIPPED: i32 = 3;
/// The whole run gives up after this long, so a hung window can't stall CI.
const WATCHDOG: Duration = Duration::from_secs(180);
const FRAME_TIMEOUT: Duration = Duration::from_secs(3);

#[derive(Serialize, Default, Clone)]
pub struct Stats {
    pub samples: usize,
    pub median: f64,
    pub p95: f64,
    pub max: f64,
    pub raw: Vec<f64>,
}

impl Stats {
    fn from(mut raw: Vec<f64>) -> Self {
        let samples = raw.len();
        let mut sorted = raw.clone();
        sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        let pick = |q: f64| -> f64 {
            if sorted.is_empty() {
                return 0.;
            }
            let ix = ((sorted.len() as f64 - 1.) * q).round() as usize;
            round3(sorted[ix.min(sorted.len() - 1)])
        };
        raw.iter_mut().for_each(|v| *v = round3(*v));
        Self {
            samples,
            median: pick(0.5),
            p95: pick(0.95),
            max: pick(1.0),
            raw,
        }
    }
}

fn round3(v: f64) -> f64 {
    (v * 1000.).round() / 1000.
}

fn ms(d: Duration) -> f64 {
    round3(d.as_secs_f64() * 1000.)
}

#[derive(Serialize, Default, Clone)]
pub struct Timings {
    /// From the first line of `main` until GPUI's `open_window` resolved, which
    /// happens after the window's first draw.
    pub start_to_first_draw_ms: Option<f64>,
    /// From the first line of `main` until the frame after that draw began, an upper
    /// bound on the first frame reaching the screen.
    pub start_to_next_frame_ms: Option<f64>,
    /// One pass of the Dictionary filter over 2,500 words, without drawing.
    pub filter_pass_us: Stats,
    /// A key typed in the filter until the frame after the redrawn list began.
    pub filter_key_to_frame_ms: Stats,
    /// The same key's synchronous part: key dispatch, filtering and state updates.
    pub filter_key_dispatch_ms: Stats,
    /// Down arrow in the list until the frame after the redraw began.
    pub list_arrow_to_frame_ms: Stats,
    /// A key typed in the Scratchpad until the frame after the redraw began.
    pub editor_key_to_frame_ms: Stats,
    /// Loading a long multilingual note until it was laid out and drawn.
    pub long_note_load_to_frame_ms: Option<f64>,
    pub long_note_chars: usize,
    pub long_note_lines: usize,
    /// A key typed at the end of the long note until the frame after the redraw began.
    pub long_note_key_to_frame_ms: Stats,
    /// Serialising the 2,500-word Dictionary to JSON.
    pub dictionary_json_ms: Option<f64>,
    /// Asking for the bar until its window existed.
    pub bar_open_ms: Option<f64>,
    /// Frames the bar drew in one second while its meter moved.
    pub bar_frames_per_second: Option<f64>,
}

#[derive(Serialize, Clone)]
pub struct Check {
    pub name: String,
    /// "pass", "fail" or "inconclusive" (the runner couldn't show it either way).
    pub result: &'static str,
    pub detail: String,
}

#[derive(Serialize, Default, Clone)]
pub struct Report {
    pub status: String,
    pub reason: Option<String>,
    pub step: String,
    pub arch: &'static str,
    pub gpui_rev: &'static str,
    pub exe_bytes: Option<u64>,
    pub synthetic_words: usize,
    /// GPUI's 30 fps cap for inactive windows is off during the run, since a CI
    /// desktop may never make the window active.
    pub inactive_frame_cap_disabled: bool,
    pub main_window_active: Option<bool>,
    pub main_window_was_foreground: Option<bool>,
    pub scale_factor: Option<f32>,
    pub timings: Timings,
    pub checks: Vec<Check>,
    pub bar_window: Option<crate::platform_win::BarWindowReport>,
    pub elapsed_ms: f64,
}

#[derive(Clone)]
pub struct Shared {
    pub report: Arc<Mutex<Report>>,
    pub out: PathBuf,
    pub started: Instant,
    pub window_opened: Arc<std::sync::atomic::AtomicBool>,
}

impl Shared {
    pub fn new(out: PathBuf, started: Instant) -> Self {
        let report = Report {
            status: "running".into(),
            step: "starting".into(),
            arch: std::env::consts::ARCH,
            gpui_rev: GPUI_REV,
            exe_bytes: std::env::current_exe()
                .ok()
                .and_then(|p| std::fs::metadata(p).ok())
                .map(|m| m.len()),
            synthetic_words: SYNTHETIC_WORDS,
            inactive_frame_cap_disabled: true,
            ..Default::default()
        };
        Self {
            report: Arc::new(Mutex::new(report)),
            out,
            started,
            window_opened: Arc::default(),
        }
    }

    fn with<R>(&self, f: impl FnOnce(&mut Report) -> R) -> R {
        let mut report = self.report.lock().unwrap_or_else(|e| e.into_inner());
        f(&mut report)
    }

    fn step(&self, step: &str) {
        self.with(|r| r.step = step.to_string());
    }

    fn check(&self, name: &str, result: &'static str, detail: impl Into<String>) {
        let detail = detail.into();
        self.with(|r| {
            r.checks.push(Check {
                name: name.to_string(),
                result,
                detail,
            })
        });
    }

    fn expect(&self, name: &str, ok: bool, detail: impl Into<String>) -> bool {
        self.check(name, if ok { "pass" } else { "fail" }, detail);
        ok
    }

    /// Writes the report and ends the process with the matching exit code.
    pub fn finish(&self, status: &str, reason: Option<String>) -> ! {
        let code = self.with(|r| {
            r.elapsed_ms = ms(self.started.elapsed());
            let failed = r.checks.iter().any(|c| c.result == "fail");
            r.status = match status {
                "done" if failed => "failed".into(),
                "done" => "passed".into(),
                other => other.into(),
            };
            r.reason = reason.or_else(|| {
                failed.then(|| {
                    let names: Vec<_> = r
                        .checks
                        .iter()
                        .filter(|c| c.result == "fail")
                        .map(|c| c.name.clone())
                        .collect();
                    format!("failed checks: {}", names.join(", "))
                })
            });
            match r.status.as_str() {
                "passed" => 0,
                "skipped" => EXIT_SKIPPED,
                _ => 1,
            }
        });
        let json = self.with(|r| serde_json::to_vec_pretty(r).unwrap_or_default());
        if let Some(parent) = self.out.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = std::fs::write(&self.out, json);
        std::process::exit(code)
    }

    /// Ends the run if it hangs, and turns a panic into a report.
    pub fn install_guards(&self) {
        let watchdog = self.clone();
        std::thread::spawn(move || {
            std::thread::sleep(WATCHDOG);
            let step = watchdog.with(|r| r.step.clone());
            watchdog.finish("failed", Some(format!("timed out during: {step}")));
        });
        let on_panic = self.clone();
        let default_hook = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            default_hook(info);
            let opened = on_panic
                .window_opened
                .load(std::sync::atomic::Ordering::SeqCst);
            let message = format!("panic: {info}");
            if opened {
                on_panic.finish("failed", Some(message));
            } else {
                on_panic.finish(
                    "skipped",
                    Some(format!("no window could be created ({message})")),
                );
            }
        }));
    }
}

/// The self-test's own profile folder, emptied first so every run starts the same.
pub fn prepare_profile(profile_dir: &Path) -> std::io::Result<PathBuf> {
    let dir = profile_dir.join("self-test");
    if dir.exists() {
        std::fs::remove_dir_all(&dir)?;
    }
    std::fs::create_dir_all(&dir)?;
    Ok(dir)
}

type Stamp = Rc<Cell<Option<Instant>>>;

fn schedule_frames(window: &Window, remaining: usize, stamp: Stamp) {
    window.on_next_frame(move |window, _| {
        if remaining <= 1 {
            stamp.set(Some(Instant::now()));
        } else {
            schedule_frames(window, remaining - 1, stamp);
        }
    });
}

async fn wait_stamp(cx: &mut AsyncApp, stamp: &Stamp) -> Option<Instant> {
    let deadline = Instant::now() + FRAME_TIMEOUT;
    loop {
        if let Some(at) = stamp.get() {
            return Some(at);
        }
        if Instant::now() > deadline {
            return None;
        }
        cx.background_executor()
            .timer(Duration::from_millis(1))
            .await;
    }
}

async fn sleep(cx: &mut AsyncApp, millis: u64) {
    cx.background_executor()
        .timer(Duration::from_millis(millis))
        .await;
}

fn root<R>(
    cx: &mut AsyncApp,
    main: WindowHandle<RootView>,
    f: impl FnOnce(&mut RootView, &mut Window, &mut Context<RootView>) -> R,
) -> Result<R, String> {
    cx.update(|cx: &mut App| main.update(cx, f))
        .map_err(|e| format!("{e:#}"))
}

/// Runs `f` with the main window but without leasing its root view, so actions the
/// call dispatches can still reach `RootView`'s own handlers.
fn win<R>(
    cx: &mut AsyncApp,
    main: WindowHandle<RootView>,
    f: impl FnOnce(&mut Window, &mut App) -> R,
) -> Result<R, String> {
    let any: AnyWindowHandle = main.into();
    cx.update(|cx: &mut App| any.update(cx, |_, window, cx| f(window, cx)))
        .map_err(|e| format!("{e:#}"))
}

/// Waits for `n` frames to begin, so focus, layout and input handlers have settled.
async fn settle(cx: &mut AsyncApp, main: WindowHandle<RootView>, n: usize) -> Result<(), String> {
    let stamp: Stamp = Rc::default();
    let s = stamp.clone();
    win(cx, main, move |window, _| schedule_frames(window, n, s))?;
    wait_stamp(cx, &stamp)
        .await
        .map(|_| ())
        .ok_or_else(|| "no frame arrived".to_string())
}

/// Presses a key through GPUI's dispatch (key bindings, then the input handler) and
/// returns how long until the frame after the redraw began, and the synchronous part.
async fn key_to_frame(
    cx: &mut AsyncApp,
    main: WindowHandle<RootView>,
    keystroke: &'static str,
) -> Result<(Duration, Duration), String> {
    let stamp: Stamp = Rc::default();
    let s = stamp.clone();
    let key = Keystroke::parse(keystroke).map_err(|e| format!("{keystroke}: {e}"))?;
    let (started, dispatched) = win(cx, main, move |window, cx| {
        let started = Instant::now();
        window.dispatch_keystroke(key, cx);
        let dispatched = started.elapsed();
        // The first callback runs as the next frame begins, before it draws; the
        // second runs once that frame has drawn and presented.
        schedule_frames(window, 2, s);
        (started, dispatched)
    })?;
    let at = wait_stamp(cx, &stamp)
        .await
        .ok_or_else(|| format!("no frame after {keystroke}"))?;
    Ok((at - started, dispatched))
}

async fn press(
    cx: &mut AsyncApp,
    main: WindowHandle<RootView>,
    keystroke: &'static str,
) -> Result<(), String> {
    key_to_frame(cx, main, keystroke).await.map(|_| ())
}

fn dictionary_state(cx: &mut AsyncApp, main: WindowHandle<RootView>) -> Result<DictState, String> {
    root(cx, main, |root, _, cx| {
        let d = root.dictionary.read(cx);
        let selected = d
            .selected
            .and_then(|id| d.dictionary.get(id))
            .map(|e| (e.word.clone(), e.heard.clone()));
        DictState {
            total: d.dictionary.len(),
            shown: d.filtered.len(),
            selected_index: d.selected_index(),
            selected,
            error: d.error.clone(),
            toast: d.toast.as_ref().map(|t| t.message.to_string()),
            query: d.query().to_string(),
        }
    })
}

#[derive(Debug)]
struct DictState {
    total: usize,
    shown: usize,
    selected_index: Option<usize>,
    selected: Option<(String, Vec<String>)>,
    error: Option<String>,
    toast: Option<String>,
    query: String,
}

/// Types text the way Windows' input method does: through the focused field's
/// `EntityInputHandler`, which is what IMM32 composition and committed text call.
fn type_into(
    cx: &mut AsyncApp,
    main: WindowHandle<RootView>,
    field: Field,
    text: &'static str,
) -> Result<(), String> {
    root(cx, main, move |root, window, cx| {
        let entity = field.entity(root, cx);
        entity.update(cx, |f, cx| f.replace_text_in_range(None, text, window, cx));
    })
}

#[derive(Clone, Copy)]
enum Field {
    Filter,
    Word,
    Heard,
    Editor,
}

impl Field {
    fn entity(self, root: &RootView, cx: &App) -> gpui::Entity<crate::text_field::TextField> {
        match self {
            Field::Filter => root.dictionary.read(cx).filter.clone(),
            Field::Word => root.dictionary.read(cx).word.clone(),
            Field::Heard => root.dictionary.read(cx).heard.clone(),
            Field::Editor => root.scratchpad.read(cx).editor.clone(),
        }
    }
}

fn focus(cx: &mut AsyncApp, main: WindowHandle<RootView>, field: Field) -> Result<(), String> {
    root(cx, main, move |root, window, cx| {
        let handle = field.entity(root, cx).read(cx).focus_handle.clone();
        window.focus(&handle, cx);
    })
}

fn field_text(
    cx: &mut AsyncApp,
    main: WindowHandle<RootView>,
    field: Field,
) -> Result<String, String> {
    root(cx, main, move |root, _, cx| {
        field.entity(root, cx).read(cx).text().to_string()
    })
}

pub async fn run(
    main_open: gpui::Task<gpui::Result<WindowHandle<RootView>>>,
    shared: Shared,
    profile_dir: PathBuf,
    cx: &mut AsyncApp,
) {
    shared.step("opening the main window");
    let main = match main_open.await {
        Ok(main) => main,
        Err(e) => shared.finish(
            "skipped",
            Some(format!("no window could be created: {e:#}")),
        ),
    };
    shared
        .window_opened
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let opened = shared.started.elapsed();
    shared.with(|r| r.timings.start_to_first_draw_ms = Some(ms(opened)));

    let stamp: Stamp = Rc::default();
    let s = stamp.clone();
    let _ = root(cx, main, move |_, window, _| schedule_frames(window, 1, s));
    if let Some(at) = wait_stamp(cx, &stamp).await {
        shared.with(|r| r.timings.start_to_next_frame_ms = Some(ms(at - shared.started)));
    }
    if let Ok((active, scale, hwnd)) = root(cx, main, |_, window, _| {
        (
            window.is_window_active(),
            window.scale_factor(),
            crate::platform_win::window_hwnd(window),
        )
    }) {
        let foreground = crate::platform_win::foreground_window();
        shared.with(|r| {
            r.main_window_active = Some(active);
            r.scale_factor = Some(scale);
            r.main_window_was_foreground = Some(hwnd != 0 && hwnd == foreground);
        });
    }

    let steps: [(&str, StepFn); 5] = [
        ("dictionary: filter", |c, m, s| {
            Box::pin(dictionary_filter(c, m, s))
        }),
        ("dictionary: keyboard selection", |c, m, s| {
            Box::pin(dictionary_keyboard(c, m, s))
        }),
        ("dictionary: add, edit, delete, undo", |c, m, s| {
            Box::pin(dictionary_edit(c, m, s))
        }),
        ("scratchpad: editing", |c, m, s| {
            Box::pin(scratchpad(c, m, s))
        }),
        ("recording bar", |c, m, s| Box::pin(recording_bar(c, m, s))),
    ];
    for (name, step) in steps {
        shared.step(name);
        if let Err(e) = step(cx, main, shared.clone()).await {
            shared.check(name, "fail", format!("stopped: {e}"));
        }
    }

    shared.step("persistence");
    if let Err(e) = persistence(cx, main, &shared, &profile_dir).await {
        shared.check("persistence", "fail", format!("stopped: {e}"));
    }
    shared.step("done");
    shared.finish("done", None)
}

type StepFuture<'a> = std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), String>> + 'a>>;
type StepFn = for<'a> fn(&'a mut AsyncApp, WindowHandle<RootView>, Shared) -> StepFuture<'a>;

async fn dictionary_filter(
    cx: &mut AsyncApp,
    main: WindowHandle<RootView>,
    shared: Shared,
) -> Result<(), String> {
    // A pure pass over the words, many times, for a stable figure.
    let passes = root(cx, main, |root, _, cx| {
        let d = root.dictionary.read(cx);
        let mut samples = Vec::new();
        for query in ["word 1", "wurd 24", "0042", "zzz", "9", "word"] {
            for _ in 0..40 {
                let started = Instant::now();
                let found = d.dictionary.filter(query);
                samples.push(started.elapsed().as_secs_f64() * 1_000_000.);
                std::hint::black_box(found);
            }
        }
        samples
    })?;
    shared.with(|r| r.timings.filter_pass_us = Stats::from(passes));

    root(cx, main, |root, window, cx| {
        root.show(Page::Dictionary, window, cx)
    })?;
    focus(cx, main, Field::Filter)?;
    settle(cx, main, 2).await?;

    let mut to_frame = Vec::new();
    let mut dispatch = Vec::new();
    for _round in 0..5 {
        for key in ["0", "0", "4", "2"] {
            let (frame, sync) = key_to_frame(cx, main, key).await?;
            to_frame.push(ms(frame));
            dispatch.push(ms(sync));
        }
        let state = dictionary_state(cx, main)?;
        shared.expect(
            "filter narrows to one word",
            state.shown == 1
                && state
                    .selected
                    .as_ref()
                    .is_some_and(|(w, _)| w == "Word 0042"),
            format!(
                "query {:?} shows {} rows, selected {:?}",
                state.query, state.shown, state.selected
            ),
        );
        for _ in 0..4 {
            let (frame, sync) = key_to_frame(cx, main, "backspace").await?;
            to_frame.push(ms(frame));
            dispatch.push(ms(sync));
        }
    }
    let state = dictionary_state(cx, main)?;
    shared.expect(
        "clearing the filter shows every word",
        state.shown == SYNTHETIC_WORDS && state.query.is_empty(),
        format!("{} rows for {:?}", state.shown, state.query),
    );
    shared.with(|r| {
        r.timings.filter_key_to_frame_ms = Stats::from(to_frame);
        r.timings.filter_key_dispatch_ms = Stats::from(dispatch);
    });

    // Heard forms are searched too, and Unicode needs no special handling.
    type_into(cx, main, Field::Filter, "WURD 2500")?;
    let state = dictionary_state(cx, main)?;
    shared.expect(
        "filter matches heard forms, ignoring case",
        state.shown == 1,
        format!("{} rows for {:?}", state.shown, state.query),
    );
    type_into(cx, main, Field::Filter, "日本")?;
    let state = dictionary_state(cx, main)?;
    shared.expect(
        "no-results state for an unmatched filter",
        state.shown == 0,
        format!("{} rows for {:?}", state.shown, state.query),
    );
    press(cx, main, "escape").await?;
    let state = dictionary_state(cx, main)?;
    shared.expect(
        "Esc clears the filter",
        state.query.is_empty() && state.shown == state.total,
        format!(
            "query {:?}, {} of {} rows",
            state.query, state.shown, state.total
        ),
    );
    Ok(())
}

async fn dictionary_keyboard(
    cx: &mut AsyncApp,
    main: WindowHandle<RootView>,
    shared: Shared,
) -> Result<(), String> {
    focus(cx, main, Field::Filter)?;
    settle(cx, main, 2).await?;
    // Down in the filter moves the list's selection, as in a combobox.
    let before = dictionary_state(cx, main)?.selected_index.unwrap_or(0);
    press(cx, main, "down").await?;
    let after = dictionary_state(cx, main)?.selected_index.unwrap_or(0);
    shared.expect(
        "Down in the filter selects the next word",
        after == before + 1,
        format!("row {before} to {after}"),
    );

    root(cx, main, |root, window, cx| {
        let handle = root.dictionary.read(cx).list_focus.clone();
        window.focus(&handle, cx);
    })?;
    settle(cx, main, 2).await?;
    let mut samples = Vec::new();
    for _ in 0..20 {
        let (frame, _) = key_to_frame(cx, main, "down").await?;
        samples.push(ms(frame));
    }
    let moved = dictionary_state(cx, main)?.selected_index.unwrap_or(0);
    shared.expect(
        "arrow keys move the selection in the list",
        moved == after + 20,
        format!("row {after} to {moved} after 20 presses of Down"),
    );
    shared.with(|r| r.timings.list_arrow_to_frame_ms = Stats::from(samples));
    press(cx, main, "end").await?;
    let last = dictionary_state(cx, main)?;
    shared.expect(
        "End selects the last word",
        last.selected_index == Some(last.shown - 1),
        format!("{:?} of {}", last.selected_index, last.shown),
    );
    press(cx, main, "home").await?;
    let first = dictionary_state(cx, main)?;
    shared.expect(
        "Home selects the first word",
        first.selected_index == Some(0),
        format!("{:?}", first.selected_index),
    );
    Ok(())
}

async fn dictionary_edit(
    cx: &mut AsyncApp,
    main: WindowHandle<RootView>,
    shared: Shared,
) -> Result<(), String> {
    let total = dictionary_state(cx, main)?.total;

    // Add a word with Unicode and two heard forms, keyboard only.
    press(cx, main, "ctrl-n").await?;
    settle(cx, main, 2).await?;
    type_into(cx, main, Field::Word, "Größe 日本")?;
    focus(cx, main, Field::Heard)?;
    settle(cx, main, 2).await?;
    type_into(cx, main, Field::Heard, "groesse, grose, größe 日本")?;
    press(cx, main, "enter").await?;
    let state = dictionary_state(cx, main)?;
    shared.expect(
        "add a Unicode word from the keyboard",
        state.total == total + 1
            && state.selected
                == Some(("Größe 日本".into(), vec!["groesse".into(), "grose".into()])),
        format!(
            "{} words, selected {:?}, error {:?}",
            state.total, state.selected, state.error
        ),
    );

    // The same word in other case is refused, and so is an empty one.
    press(cx, main, "ctrl-n").await?;
    settle(cx, main, 2).await?;
    type_into(cx, main, Field::Word, "  GRÖSSE 日本 ")?;
    press(cx, main, "enter").await?;
    let state = dictionary_state(cx, main)?;
    // "GRÖSSE" lowercases to "grösse", not "größe", so this one is a different word.
    let distinct_ok = state.error.is_none() && state.total == total + 2;
    shared.expect(
        "ß and SS stay distinct words (lowercase comparison, no full case folding)",
        distinct_ok,
        format!("{} words, error {:?}", state.total, state.error),
    );
    press(cx, main, "ctrl-n").await?;
    settle(cx, main, 2).await?;
    type_into(cx, main, Field::Word, "größe 日本")?;
    press(cx, main, "enter").await?;
    let state = dictionary_state(cx, main)?;
    shared.expect(
        "a duplicate word is refused with a message",
        state.total == total + 2
            && state
                .error
                .as_deref()
                .is_some_and(|e| e.contains("already in the Dictionary")),
        format!("{} words, error {:?}", state.total, state.error),
    );
    root(cx, main, |root, window, cx| {
        root.dictionary.update(cx, |d, cx| {
            d.word.update(cx, |f, cx| f.set_text("   ", window, cx));
        })
    })?;
    press(cx, main, "enter").await?;
    let state = dictionary_state(cx, main)?;
    shared.expect(
        "an empty word is refused with a message",
        state.total == total + 2
            && state
                .error
                .as_deref()
                .is_some_and(|e| e.contains("Type the word")),
        format!("error {:?}", state.error),
    );
    press(cx, main, "escape").await?;

    // Edit the first added word, then undo the edit.
    let id = root(cx, main, |root, _, cx| {
        let d = root.dictionary.read(cx);
        d.dictionary
            .entries()
            .iter()
            .find(|e| e.word == "Größe 日本")
            .map(|e| e.id)
    })?
    .ok_or("the added word is missing")?;
    root(cx, main, move |root, window, cx| {
        root.dictionary
            .update(cx, |d, cx| d.select_id(id, window, cx))
    })?;
    focus(cx, main, Field::Word)?;
    settle(cx, main, 2).await?;
    press(cx, main, "ctrl-a").await?;
    type_into(cx, main, Field::Word, "Façade Öl")?;
    press(cx, main, "enter").await?;
    let state = dictionary_state(cx, main)?;
    shared.expect(
        "edit a word's spelling",
        state
            .selected
            .as_ref()
            .is_some_and(|(w, _)| w == "Façade Öl"),
        format!("selected {:?}, error {:?}", state.selected, state.error),
    );
    // Focus went back to the list after saving; Ctrl+Z there undoes the change.
    press(cx, main, "ctrl-z").await?;
    let state = dictionary_state(cx, main)?;
    shared.expect(
        "Ctrl+Z undoes the edit",
        state
            .selected
            .as_ref()
            .is_some_and(|(w, _)| w == "Größe 日本")
            && state
                .toast
                .as_deref()
                .is_some_and(|t| t.starts_with("Restored")),
        format!("selected {:?}, toast {:?}", state.selected, state.toast),
    );

    // Delete from the keyboard, then undo.
    press(cx, main, "delete").await?;
    let state = dictionary_state(cx, main)?;
    shared.expect(
        "Delete removes the selected word",
        state.total == total + 1
            && state
                .toast
                .as_deref()
                .is_some_and(|t| t.starts_with("Deleted")),
        format!("{} words, toast {:?}", state.total, state.toast),
    );
    press(cx, main, "ctrl-z").await?;
    let state = dictionary_state(cx, main)?;
    shared.expect(
        "Ctrl+Z brings the deleted word back",
        state.total == total + 2
            && state
                .selected
                .as_ref()
                .is_some_and(|(w, _)| w == "Größe 日本"),
        format!("{} words, selected {:?}", state.total, state.selected),
    );

    let json_ms = root(cx, main, |root, _, cx| {
        let started = Instant::now();
        let json = store::dictionary_json(&root.dictionary.read(cx).dictionary);
        std::hint::black_box(json);
        ms(started.elapsed())
    })?;
    shared.with(|r| r.timings.dictionary_json_ms = Some(json_ms));
    Ok(())
}

fn long_note() -> String {
    let lines = [
        "The quick brown fox jumps over the lazy dog, then naps in the sun.",
        "Größe, Straße und Übermaß: schöne Grüße aus der Werkstatt.",
        "Ça va très bien, merci ; la façade du garçon est peinte.",
        "日本語のテキストを長く書きます。漢字とかなを混ぜて表示します。",
        "Съешь же ещё этих мягких французских булок да выпей чаю.",
        "مرحبا بالعالم، هذا نص تجريبي لاختبار الكتابة من اليمين.",
        "Ölçü, çiçek, ağaç ve göz; Türkçe harfler doğru görünmeli.",
        "Emoji and marks: 🙂 👍🏽 e\u{301} n\u{303}, kept as single characters.",
    ];
    let mut text = String::new();
    for n in 0..2_000 {
        text.push_str(&format!("{:04} {}\n", n + 1, lines[n % lines.len()]));
    }
    text
}

async fn scratchpad(
    cx: &mut AsyncApp,
    main: WindowHandle<RootView>,
    shared: Shared,
) -> Result<(), String> {
    press(cx, main, "ctrl-2").await?;
    root(cx, main, |root, window, cx| {
        root.scratchpad.update(cx, |s, cx| {
            s.editor.update(cx, |f, cx| f.set_text("", window, cx));
        })
    })?;
    focus(cx, main, Field::Editor)?;
    settle(cx, main, 2).await?;

    let mut samples = Vec::new();
    for key in ["shift-h", "e", "l", "l", "o"] {
        let (frame, _) = key_to_frame(cx, main, key).await?;
        samples.push(ms(frame));
    }
    shared.with(|r| r.timings.editor_key_to_frame_ms = Stats::from(samples));
    let text = field_text(cx, main, Field::Editor)?;
    shared.expect(
        "typed keys reach the editor",
        text == "Hello",
        format!("{text:?}"),
    );

    // Committed text from an input method, then a composition step by step.
    type_into(
        cx,
        main,
        Field::Editor,
        " \u{2014} Grüße, ça va? Привет مرحبا 🙂",
    )?;
    root(cx, main, |root, window, cx| {
        root.scratchpad.update(cx, |s, cx| {
            s.editor.update(cx, |f, cx| {
                f.replace_and_mark_text_in_range(None, " に", Some(2..2), window, cx);
                f.replace_and_mark_text_in_range(None, " にほ", Some(3..3), window, cx);
                f.replace_and_mark_text_in_range(None, " 日本", Some(3..3), window, cx);
            })
        })
    })?;
    settle(cx, main, 1).await?;
    let marked = root(cx, main, |root, _, cx| {
        root.scratchpad.read(cx).editor.read(cx).buffer().marked()
    })?;
    shared.expect(
        "composition text is marked while it's being written",
        marked.is_some(),
        format!("marked range {marked:?}"),
    );
    type_into(cx, main, Field::Editor, " 日本")?;
    press(cx, main, "enter").await?;
    let full = field_text(cx, main, Field::Editor)?;
    let expected = "Hello \u{2014} Grüße, ça va? Привет مرحبا 🙂 日本\n";
    shared.expect(
        "multilingual text and a committed composition",
        full == expected,
        format!("{full:?}"),
    );

    // Select all and copy to the system clipboard.
    press(cx, main, "ctrl-a").await?;
    press(cx, main, "ctrl-c").await?;
    let clipboard = cx.update(|cx| cx.read_from_clipboard().and_then(|i| i.text()));
    match clipboard {
        Some(text) => {
            shared.expect(
                "Ctrl+C copies the selection",
                text == expected,
                format!("{} chars", text.chars().count()),
            );
        }
        None => shared.check(
            "Ctrl+C copies the selection",
            "inconclusive",
            "the clipboard couldn't be read on this desktop",
        ),
    }
    press(cx, main, "ctrl-end").await?;

    // Undo steps: the newline, the composition, the pasted-in text, the typed word.
    let mut states = Vec::new();
    for _ in 0..4 {
        press(cx, main, "ctrl-z").await?;
        states.push(field_text(cx, main, Field::Editor)?);
    }
    let want = [
        "Hello \u{2014} Grüße, ça va? Привет مرحبا 🙂 日本",
        "Hello \u{2014} Grüße, ça va? Привет مرحبا 🙂",
        "Hello",
        "",
    ];
    shared.expect(
        "Ctrl+Z steps back through edits in groups",
        states.iter().map(String::as_str).eq(want.iter().copied()),
        format!("{states:?}"),
    );
    for _ in 0..4 {
        press(cx, main, "ctrl-y").await?;
    }
    let redone = field_text(cx, main, Field::Editor)?;
    shared.expect(
        "Ctrl+Y redoes them",
        redone == expected,
        format!("{redone:?}"),
    );

    // Paste with Ctrl+V puts back what was copied, replacing the selection.
    if clipboard_ok(&shared) {
        press(cx, main, "ctrl-a").await?;
        press(cx, main, "ctrl-v").await?;
        let pasted = field_text(cx, main, Field::Editor)?;
        shared.expect(
            "Ctrl+V pastes over the selection",
            pasted == expected,
            format!("{pasted:?}"),
        );
    }

    // A long note: load, lay out and draw it, then type at its end.
    let note = long_note();
    let chars = note.chars().count();
    let lines = note.lines().count();
    let stamp: Stamp = Rc::default();
    let s = stamp.clone();
    let started = root(cx, main, move |root, window, cx| {
        let started = Instant::now();
        root.scratchpad.update(cx, |sp, cx| {
            sp.editor.update(cx, |f, cx| f.set_text(&note, window, cx));
        });
        schedule_frames(window, 2, s);
        started
    })?;
    let loaded = wait_stamp(cx, &stamp).await.map(|at| ms(at - started));
    shared.with(|r| {
        r.timings.long_note_load_to_frame_ms = loaded;
        r.timings.long_note_chars = chars;
        r.timings.long_note_lines = lines;
    });
    press(cx, main, "ctrl-end").await?;
    let mut samples = Vec::new();
    for key in ["x", "y", "z", "backspace", "backspace", "backspace"] {
        let (frame, _) = key_to_frame(cx, main, key).await?;
        samples.push(ms(frame));
    }
    shared.with(|r| r.timings.long_note_key_to_frame_ms = Stats::from(samples));
    press(cx, main, "ctrl-home").await?;
    for _ in 0..3 {
        press(cx, main, "pagedown").await?;
    }
    let cursor = root(cx, main, |root, _, cx| {
        root.scratchpad.read(cx).editor.read(cx).buffer().cursor()
    })?;
    shared.expect(
        "Page Down moves through a long note",
        cursor > 0,
        format!("caret at byte {cursor} after three Page Downs"),
    );

    // Back to the short text, and save it through Ctrl+S.
    root(cx, main, move |root, window, cx| {
        root.scratchpad.update(cx, |sp, cx| {
            sp.editor
                .update(cx, |f, cx| f.set_text(expected, window, cx));
        })
    })?;
    press(cx, main, "ctrl-s").await?;
    sleep(cx, 300).await;
    Ok(())
}

fn clipboard_ok(shared: &Shared) -> bool {
    shared.with(|r| {
        r.checks
            .iter()
            .any(|c| c.name == "Ctrl+C copies the selection" && c.result == "pass")
    })
}

async fn recording_bar(
    cx: &mut AsyncApp,
    main: WindowHandle<RootView>,
    shared: Shared,
) -> Result<(), String> {
    // Put focus somewhere real first, so "the bar didn't take it" means something.
    press(cx, main, "ctrl-1").await?;
    settle(cx, main, 2).await?;
    let foreground_before = crate::platform_win::foreground_window();

    let asked = Instant::now();
    cx.update(|cx| bar::open(cx, true));
    let deadline = Instant::now() + Duration::from_secs(5);
    let handle = loop {
        if let Some(handle) = cx.update(|cx| cx.try_global::<BarState>().and_then(|s| s.window)) {
            break handle;
        }
        if Instant::now() > deadline {
            return Err("the bar's window never opened".into());
        }
        sleep(cx, 5).await;
    };
    shared.with(|r| r.timings.bar_open_ms = Some(ms(asked.elapsed())));
    let report = cx.update(|cx| cx.try_global::<BarState>().and_then(|s| s.report.clone()));
    shared.with(|r| r.bar_window = report.clone());
    let report = report.ok_or("no report from the bar's window")?;

    const WS_EX_APPWINDOW: u32 = 0x0004_0000;
    shared.expect(
        "bar window is non-activating, a tool window and topmost",
        report.no_activate && report.tool_window && report.topmost,
        format!(
            "extended style {:#x} (was {:#x})",
            report.ex_style_after, report.ex_style_before
        ),
    );
    shared.expect(
        "bar has no taskbar button",
        report.tool_window && report.ex_style_after & WS_EX_APPWINDOW == 0,
        format!("extended style {:#x}", report.ex_style_after),
    );
    shared.expect(
        "bar is excluded from screen capture",
        report.display_affinity == Some(0x11),
        format!(
            "display affinity {:?}, errors {:?}",
            report.display_affinity, report.errors
        ),
    );
    let foreground_after_open = crate::platform_win::foreground_window();
    shared.expect(
        "opening the bar leaves the foreground window alone",
        foreground_after_open != report.hwnd && foreground_after_open == foreground_before,
        format!(
            "foreground {foreground_before:#x} before, {foreground_after_open:#x} after; bar {:#x}",
            report.hwnd
        ),
    );

    // Frame rate while the meter moves.
    let bar_any: AnyWindowHandle = handle.into();
    let frames_at = |cx: &mut AsyncApp| -> Option<u64> {
        cx.update(|cx| handle.update(cx, |bar, _, _| bar.frames).ok())
    };
    sleep(cx, 300).await;
    let (f0, t0) = (frames_at(cx), Instant::now());
    sleep(cx, 1_000).await;
    let (f1, t1) = (frames_at(cx), Instant::now());
    if let (Some(f0), Some(f1)) = (f0, f1) {
        let fps = (f1 - f0) as f64 / (t1 - t0).as_secs_f64();
        shared.with(|r| r.timings.bar_frames_per_second = Some(round3(fps)));
        shared.expect(
            "the bar's meter animates",
            fps >= 10.,
            format!("{fps:.1} frames a second"),
        );
    }

    // A real click on the pill: it should arrive, and the foreground should not move.
    match crate::platform_win::window_rect(report.hwnd) {
        Some((left, top, right, bottom)) => {
            let before = crate::platform_win::foreground_window();
            let presses_before = cx
                .update(|cx| handle.update(cx, |bar, _, _| bar.presses).ok())
                .unwrap_or(0);
            let clicked = crate::platform_win::click_at((left + right) / 2, (top + bottom) / 2);
            sleep(cx, 400).await;
            let after = crate::platform_win::foreground_window();
            let presses = cx
                .update(|cx| handle.update(cx, |bar, _, _| bar.presses).ok())
                .unwrap_or(0);
            let delivered = presses > presses_before;
            let detail = format!(
                "click {clicked:?}, presses {presses_before} to {presses}, foreground {before:#x} to {after:#x}, bar {:#x}",
                report.hwnd
            );
            if after == report.hwnd {
                shared.check("clicking the bar doesn't activate it", "fail", detail);
            } else if delivered && after == before {
                shared.check("clicking the bar doesn't activate it", "pass", detail);
            } else {
                shared.check(
                    "clicking the bar doesn't activate it",
                    "inconclusive",
                    detail,
                );
            }
        }
        None => shared.check(
            "clicking the bar doesn't activate it",
            "inconclusive",
            "no window rectangle",
        ),
    }

    // The main window's switch closes it again.
    press(cx, main, "ctrl-b").await?;
    sleep(cx, 200).await;
    let open = cx.update(|cx| bar::is_open(cx));
    let still_there = cx.update(|cx| cx.windows().iter().any(|w| *w == bar_any));
    shared.expect(
        "Ctrl+B closes the bar",
        !open && !still_there,
        format!("open {open}, window listed {still_there}"),
    );
    Ok(())
}

async fn persistence(
    cx: &mut AsyncApp,
    main: WindowHandle<RootView>,
    shared: &Shared,
    profile_dir: &Path,
) -> Result<(), String> {
    // Background saves have had time to land; compare the files with what's shown.
    sleep(cx, 500).await;
    let (entries, note) = root(cx, main, |root, _, cx| {
        (
            root.dictionary.read(cx).dictionary.entries().to_vec(),
            root.scratchpad.read(cx).editor.read(cx).text().to_string(),
        )
    })?;
    match store::load_dictionary(profile_dir, SYNTHETIC_WORDS) {
        store::Loaded::Saved(saved) => {
            shared.expect(
                "the Dictionary on disk matches the list",
                saved.entries() == entries.as_slice(),
                format!("{} words on disk, {} shown", saved.len(), entries.len()),
            );
        }
        _ => {
            shared.check(
                "the Dictionary on disk matches the list",
                "fail",
                "no saved Dictionary was found",
            );
        }
    }
    let saved_note = store::load_scratchpad(profile_dir).map_err(|e| e.to_string())?;
    shared.expect(
        "the Scratchpad on disk matches the editor",
        saved_note == note,
        format!(
            "{} chars on disk, {} in the editor",
            saved_note.chars().count(),
            note.chars().count()
        ),
    );
    Ok(())
}
