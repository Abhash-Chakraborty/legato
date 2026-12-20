//! Shared slides while a meeting's note records (Settings › Context &
//! calls › Capture shared slides, off to start with). Every few seconds the
//! call's window, and only it, is shrunk to a 32 by 18 grey thumbnail.
//! When it has changed and then held still, the part that changed is read
//! with Windows' text recognition, and a picture of the window is kept when
//! it has enough words to be a slide or a document rather than faces.
//! Slides shown before aren't kept again. Pictures are kept like
//! screenshots taken by hand: beside the note's audio, in its transcript,
//! read for its summary, and never leave the PC. `slides_rules` decides;
//! this module only looks.

use crate::notes_rules;
use crate::screen::{self, Frame};
use crate::settings::get_settings;
use crate::slides_rules::{self as rules, Look, SlideWatch};
use log::{debug, info, warn};
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::Duration;
use tauri::AppHandle;

/// The note whose slides are being watched, 0 for none, so turning the
/// setting on during a meeting doesn't start a second watch. A watch whose
/// note stopped may sleep a moment longer; the next note's doesn't wait.
static WATCHING: AtomicI64 = AtomicI64::new(0);

/// Clears [`WATCHING`] however the watch ends, unless the next note's
/// watch has it already.
struct Watching(i64);

impl Drop for Watching {
    fn drop(&mut self) {
        let _ = WATCHING.compare_exchange(self.0, 0, Ordering::SeqCst, Ordering::SeqCst);
    }
}

/// Watches the call window for the note `note_id` until it stops or the
/// setting is turned off. `recorded` is the app whose sound the note
/// records, to find the call by when Legato didn't notice one. `position`
/// says whether the note is paused and how far into it the recording is,
/// or None once it stopped.
pub fn watch(
    app: &AppHandle,
    note_id: i64,
    recorded: Option<&str>,
    position: impl Fn() -> Option<(bool, i64)>,
) {
    if WATCHING.swap(note_id, Ordering::SeqCst) == note_id {
        return;
    }
    let _watching = Watching(note_id);
    screen::lower_priority();
    let mut slides = SlideWatch::default();
    let mut watching = false;
    loop {
        std::thread::sleep(Duration::from_millis(rules::SAMPLE_EVERY_MS));
        let Some((paused, at_ms)) = position() else {
            break;
        };
        if !get_settings(app).notes_capture_slides {
            debug!("Capture shared slides was turned off");
            break;
        }
        if paused {
            slides.pause();
            continue;
        }
        if slides.full() {
            info!("This note has all the slides it keeps");
            break;
        }
        let Some(frame) = grab_call(recorded) else {
            slides.pause();
            continue;
        };
        if !watching {
            watching = true;
            debug!("Watching the call window for shared slides");
        }
        let Some(print) = rules::fingerprint(&frame.bgra, frame.width, frame.height) else {
            continue;
        };
        let Look::Read {
            cells,
            min_words,
            shown_at,
        } = slides.sample(print, at_ms)
        else {
            continue;
        };
        let area = rules::area(cells, frame.width, frame.height);
        let part = Frame {
            width: area.width,
            height: area.height,
            bgra: rules::crop(&frame.bgra, frame.width, area),
        };
        let text = match screen::recognise(&part) {
            Ok(text) => notes_rules::screen_text(&text),
            Err(e) => {
                debug!("The call window wasn't read: {e}");
                String::new()
            }
        };
        let words = rules::slide_words(&text);
        if !slides.read(print, words, min_words, at_ms) {
            debug!("The call window changed, but with {words} words it isn't a slide");
            continue;
        }
        match crate::note_shots::keep(app, note_id, shown_at, &frame, &text) {
            Ok(shot) => info!(
                "Kept a shared slide of {} KB ({} so far)",
                shot.bytes / 1024,
                slides.kept()
            ),
            Err(e) => warn!("Couldn't keep a shared slide: {e}"),
        }
    }
}

/// The call's window as it shows now, when Legato can tell which window it
/// is, nothing covers it, and it's big enough to show a slide.
fn grab_call(recorded: Option<&str>) -> Option<Frame> {
    let live = crate::calls::live_call();
    let place = rules::call_place(
        live.as_ref()
            .map(|(call, browser)| (*call, browser.as_deref())),
        recorded,
    )?;
    let windows = crate::context::open_windows();
    let named: Vec<(&str, &str)> = windows
        .iter()
        .map(|(_, w)| (w.exe_path.as_str(), w.title.as_str()))
        .collect();
    let handle = windows[rules::call_window(&named, &place)?].0;
    if !screen::window_in_view(handle) {
        return None;
    }
    let frame = screen::grab_window(handle)
        .map_err(|e| debug!("The call window wasn't grabbed: {e}"))
        .ok()?;
    rules::big_enough(frame.width, frame.height).then_some(frame)
}
