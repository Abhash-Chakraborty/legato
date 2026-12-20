//! Rules for capturing shared slides while a meeting's note records: which
//! window is the call, a tiny grey thumbnail of it (a "print"), and when a
//! new print is a slide worth keeping. A slide is kept when the window
//! changed from the last one looked at, then held still for a sample (so
//! video and scrolling don't count), wasn't shown before in this note, and
//! the part that changed has enough words to be a slide or a document
//! rather than faces. Free of Windows calls, so it can be tested anywhere.

use crate::calls_rules::{self, CallApp, Holder};

/// How often the call window is looked at.
pub const SAMPLE_EVERY_MS: u64 = 3_000;
/// A print's size in cells: 32 across, 18 down, whatever the window's shape.
pub const COLS: usize = 32;
pub const ROWS: usize = 18;
pub const CELLS: usize = COLS * ROWS;
/// A cell whose average grey moved more than this has changed.
pub const CELL_DELTA: u8 = 8;
/// More than this share of cells changing between two samples is motion:
/// video, scrolling, or a slide still sliding in.
pub const MAX_MOVING: f32 = 0.25;
/// At least this share of cells has to differ from the last picture looked
/// at, and from every slide kept, to be a new slide.
pub const NEW_SLIDE: f32 = 0.08;
/// Words are read at most this often, so a gallery of faces that drifts
/// slowly isn't read on every sample.
pub const READ_GAP_MS: i64 = 6_000;
/// Slides are kept at most this often.
pub const COOLDOWN_MS: i64 = 10_000;
/// The most slides one note keeps.
pub const MAX_SHOTS: usize = 200;
/// The part that changed needs this many words to be a slide.
pub const MIN_WORDS: usize = 12;
/// The first look reads the whole window, the call's own buttons and
/// names too, so it needs more.
pub const FIRST_MIN_WORDS: usize = 30;
/// Smaller windows (a call shrunk to a corner) aren't looked at.
pub const MIN_WIDTH: u32 = 480;
pub const MIN_HEIGHT: u32 = 270;

/// A window as a 32 by 18 grid of average greys, row by row.
pub type Print = [u8; CELLS];

/// Whether a window is big enough to show a slide worth reading.
pub fn big_enough(width: u32, height: u32) -> bool {
    width >= MIN_WIDTH && height >= MIN_HEIGHT
}

/// The print of a picture given as 32-bit pixels, blue first, top row
/// first. Every other pixel in each direction is enough. None when the
/// pixels don't match the size.
pub fn fingerprint(bgra: &[u8], width: u32, height: u32) -> Option<Print> {
    let (w, h) = (width as usize, height as usize);
    if w == 0 || h == 0 || bgra.len() != w * h * 4 {
        return None;
    }
    let mut sums = [0u32; CELLS];
    let mut counts = [0u32; CELLS];
    for y in (0..h).step_by(2) {
        let row = y * ROWS / h;
        for x in (0..w).step_by(2) {
            let col = x * COLS / w;
            let i = (y * w + x) * 4;
            let (b, g, r) = (bgra[i] as u32, bgra[i + 1] as u32, bgra[i + 2] as u32);
            let cell = row * COLS + col;
            sums[cell] += (r * 77 + g * 150 + b * 29) >> 8;
            counts[cell] += 1;
        }
    }
    let mut print = [0u8; CELLS];
    for (cell, grey) in print.iter_mut().enumerate() {
        *grey = sums[cell].checked_div(counts[cell]).unwrap_or(0) as u8;
    }
    Some(print)
}

/// The cells that differ between two prints, leaving out those in `skip`.
pub fn changed(a: &Print, b: &Print, skip: Option<&[bool; CELLS]>) -> [bool; CELLS] {
    let mut out = [false; CELLS];
    for (cell, differs) in out.iter_mut().enumerate() {
        *differs = !skip.is_some_and(|s| s[cell]) && a[cell].abs_diff(b[cell]) > CELL_DELTA;
    }
    out
}

/// The share of cells set, 0 to 1.
pub fn share(cells: &[bool; CELLS]) -> f32 {
    cells.iter().filter(|c| **c).count() as f32 / CELLS as f32
}

/// A block of cells: columns `left..right`, rows `top..bottom`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cells {
    pub left: usize,
    pub top: usize,
    pub right: usize,
    pub bottom: usize,
}

/// The smallest block holding every cell set; None when none is.
pub fn bounds(cells: &[bool; CELLS]) -> Option<Cells> {
    let mut found: Option<Cells> = None;
    for (i, _) in cells.iter().enumerate().filter(|(_, c)| **c) {
        let (col, row) = (i % COLS, i / COLS);
        found = Some(match found {
            None => Cells {
                left: col,
                top: row,
                right: col + 1,
                bottom: row + 1,
            },
            Some(b) => Cells {
                left: b.left.min(col),
                top: b.top.min(row),
                right: b.right.max(col + 1),
                bottom: b.bottom.max(row + 1),
            },
        });
    }
    found
}

/// Part of a picture, in pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Area {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

/// The pixels a block of cells covers in a picture of `width` by `height`,
/// with a cell more on each side so words on its edge are whole.
pub fn area(cells: Cells, width: u32, height: u32) -> Area {
    let left = cells.left.saturating_sub(1) as u64;
    let top = cells.top.saturating_sub(1) as u64;
    let right = (cells.right + 1).min(COLS) as u64;
    let bottom = (cells.bottom + 1).min(ROWS) as u64;
    let (w, h) = (width as u64, height as u64);
    let x = left * w / COLS as u64;
    let y = top * h / ROWS as u64;
    Area {
        x: x as u32,
        y: y as u32,
        width: (right * w / COLS as u64 - x) as u32,
        height: (bottom * h / ROWS as u64 - y) as u32,
    }
}

/// The pixels of `area` cut from a picture `width` pixels wide; empty when
/// the area doesn't fit in it.
pub fn crop(bgra: &[u8], width: u32, area: Area) -> Vec<u8> {
    let (w, row) = (width as usize, area.width as usize * 4);
    if area.x as usize + area.width as usize > w {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(row * area.height as usize);
    for y in area.y as usize..(area.y + area.height) as usize {
        let start = (y * w + area.x as usize) * 4;
        match bgra.get(start..start + row) {
            Some(line) => out.extend_from_slice(line),
            None => return Vec::new(),
        }
    }
    out
}

/// How many of the words read look like words: two letters or digits or
/// more, so stray marks and icons read as letters don't count.
pub fn slide_words(text: &str) -> usize {
    text.split_whitespace()
        .filter(|w| w.chars().filter(|c| c.is_alphanumeric()).count() >= 2)
        .count()
}

/// What to do with a sample.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Look {
    /// Nothing new, or not settled yet.
    Skip,
    /// Read the words in `cells`; it's a slide with at least `min_words`.
    /// `shown_at` is when the picture first showed, in the recording.
    Read {
        cells: Cells,
        min_words: usize,
        shown_at: i64,
    },
}

/// Follows the call window's prints through one note.
#[derive(Debug, Clone, Default)]
pub struct SlideWatch {
    previous: Option<Print>,
    /// When what the samples show now first showed.
    since_ms: i64,
    /// The last picture read: kept, or found not to be a slide.
    looked: Option<Print>,
    last_read_ms: Option<i64>,
    saved: Vec<Print>,
    last_saved_ms: Option<i64>,
}

impl SlideWatch {
    /// A new sample, `at_ms` into the recording: whether to read it.
    pub fn sample(&mut self, print: Print, at_ms: i64) -> Look {
        let Some(previous) = self.previous.replace(print) else {
            self.since_ms = at_ms;
            return Look::Skip;
        };
        let moving = changed(&previous, &print, None);
        if share(&moving) > MAX_MOVING {
            self.since_ms = at_ms;
            return Look::Skip;
        }
        if self.full()
            || self.last_read_ms.is_some_and(|t| at_ms - t < READ_GAP_MS)
            || self.last_saved_ms.is_some_and(|t| at_ms - t < COOLDOWN_MS)
        {
            return Look::Skip;
        }
        // Only what holds still counts: a video tile beside a slide keeps
        // moving.
        let differs = |other: &Print| changed(other, &print, Some(&moving));
        if let Some(looked) = &self.looked {
            if share(&differs(looked)) < NEW_SLIDE {
                return Look::Skip;
            }
        }
        // A slide shown before, come back to.
        if self.saved.iter().any(|s| share(&differs(s)) < NEW_SLIDE) {
            self.looked = Some(print);
            return Look::Skip;
        }
        let (cells, min_words) = match &self.looked {
            Some(looked) => (bounds(&differs(looked)), MIN_WORDS),
            None => {
                let mut still = moving;
                still.iter_mut().for_each(|c| *c = !*c);
                (bounds(&still), FIRST_MIN_WORDS)
            }
        };
        match cells {
            Some(cells) => Look::Read {
                cells,
                min_words,
                shown_at: self.since_ms,
            },
            None => Look::Skip,
        }
    }

    /// What reading a sample found: `words` in it, at `at_ms`. True when
    /// it's a slide to keep.
    pub fn read(&mut self, print: Print, words: usize, min_words: usize, at_ms: i64) -> bool {
        self.looked = Some(print);
        self.last_read_ms = Some(at_ms);
        if words < min_words || self.full() {
            return false;
        }
        self.saved.push(print);
        self.last_saved_ms = Some(at_ms);
        true
    }

    /// The note paused, or the window went out of sight: the next samples
    /// start afresh, and nothing seen before the gap counts as settled.
    pub fn pause(&mut self) {
        self.previous = None;
    }

    /// The note has all the slides it keeps.
    pub fn full(&self) -> bool {
        self.saved.len() >= MAX_SHOTS
    }

    pub fn kept(&self) -> usize {
        self.saved.len()
    }
}

/// Where a call is shown.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CallPlace {
    /// The call app's own window.
    App(CallApp),
    /// A tab in a browser, by its executable's file name; the call when
    /// Legato knows which.
    Tab {
        browser: String,
        call: Option<CallApp>,
    },
}

/// Where the note's call is: the call Legato noticed (with the browser it's
/// in, for a call in a tab), else the app whose sound the note records.
pub fn call_place(
    live: Option<(CallApp, Option<&str>)>,
    recorded: Option<&str>,
) -> Option<CallPlace> {
    if let Some((call, browser)) = live {
        return Some(match browser {
            Some(b) => CallPlace::Tab {
                browser: calls_rules::exe_of(b),
                call: Some(call),
            },
            None => CallPlace::App(call),
        });
    }
    match calls_rules::holder_for_exe(recorded?) {
        Holder::App(call) => Some(CallPlace::App(call)),
        Holder::Browser(browser) => Some(CallPlace::Tab {
            browser,
            call: None,
        }),
        _ => None,
    }
}

/// Teams' main window, by the start of its title ("Chat | Microsoft
/// Teams"): never the call.
const TEAMS_VIEWS: [&str; 12] = [
    "chat",
    "activity",
    "calendar",
    "teams",
    "teams and channels",
    "calls",
    "files",
    "apps",
    "onedrive",
    "communities",
    "copilot",
    "people",
];

/// How much a window's title looks like the call's: below 0 when it's the
/// app's home rather than a call, 2 when it names a meeting or call.
fn call_title(call: CallApp, title: &str) -> i32 {
    let t = title.trim().to_lowercase();
    let home = match call {
        CallApp::Teams => {
            let view = t.split(" | ").next().unwrap_or_default().trim();
            t.contains("microsoft teams") && TEAMS_VIEWS.contains(&view)
        }
        CallApp::Zoom => matches!(
            t.as_str(),
            "zoom" | "zoom workplace" | "zoom cloud meetings"
        ),
        _ => false,
    };
    if home {
        -1
    } else if ["meeting", "call", "huddle", "webinar", "sharing", "screen"]
        .iter()
        .any(|w| t.contains(w))
    {
        2
    } else {
        0
    }
}

/// The call's window among the open ones, given front to back as
/// (executable path, title): the front-most that shows the call, a window
/// naming a meeting or call before the app's others. None when no window
/// shows it, as when its browser has another tab in front.
pub fn call_window(windows: &[(&str, &str)], place: &CallPlace) -> Option<usize> {
    let mut best: Option<(i32, usize)> = None;
    for (i, (exe, title)) in windows.iter().enumerate() {
        let score = match place {
            CallPlace::Tab { browser, call } => {
                let shows = calls_rules::exe_of(exe) == *browser
                    && calls_rules::web_call(title)
                        .is_some_and(|c| call.is_none_or(|want| want == c));
                if !shows {
                    continue;
                }
                0
            }
            CallPlace::App(call) => {
                if calls_rules::holder_for_exe(exe) != Holder::App(*call) {
                    continue;
                }
                call_title(*call, title)
            }
        };
        if score >= 0 && best.is_none_or(|(s, _)| score > s) {
            best = Some((score, i));
        }
    }
    best.map(|(_, i)| i)
}

/// Where to check that nothing covers a window of this size at this place:
/// its middle and the four points halfway from there to its corners.
pub fn view_points(left: i32, top: i32, width: i32, height: i32) -> [(i32, i32); 5] {
    let at = |fx: i32, fy: i32| (left + width * fx / 4, top + height * fy / 4);
    [at(2, 2), at(1, 1), at(3, 1), at(1, 3), at(3, 3)]
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A picture `width` by `height` whose pixel at (x, y) has grey `f`.
    fn picture(width: u32, height: u32, f: impl Fn(u32, u32) -> u8) -> Vec<u8> {
        let mut out = Vec::with_capacity((width * height * 4) as usize);
        for y in 0..height {
            for x in 0..width {
                let g = f(x, y);
                out.extend_from_slice(&[g, g, g, 255]);
            }
        }
        out
    }

    /// A print of one grey, with `f` changing some cells.
    fn print(base: u8, f: impl Fn(usize, usize) -> Option<u8>) -> Print {
        let mut p = [base; CELLS];
        for (i, cell) in p.iter_mut().enumerate() {
            if let Some(g) = f(i % COLS, i / COLS) {
                *cell = g;
            }
        }
        p
    }

    /// A slide: the left 24 columns patterned by `seed`, the rest plain.
    fn slide(seed: u8) -> Print {
        print(240, |c, r| {
            (c < 24).then(|| ((c * 7 + r * 13 + seed as usize * 31) % 200) as u8)
        })
    }

    #[test]
    fn prints_average_each_cell() {
        // Left half black, right half white.
        let px = picture(640, 360, |x, _| if x < 320 { 0 } else { 255 });
        let p = fingerprint(&px, 640, 360).unwrap();
        assert_eq!(p[0], 0);
        assert_eq!(p[COLS - 1], 255);
        assert_eq!(p[(ROWS - 1) * COLS + 15], 0);
        assert_eq!(p[(ROWS - 1) * COLS + 16], 255);
        // Grey, with the eye's weights for colour.
        let red: Vec<u8> = [0u8, 0, 255, 255].repeat(64 * 36);
        assert_eq!(fingerprint(&red, 64, 36).unwrap()[0], 76);
        // Pixels that don't match the size.
        assert_eq!(fingerprint(&px, 641, 360), None);
        assert_eq!(fingerprint(&[], 0, 0), None);
    }

    #[test]
    fn differences_count_cells_that_moved_enough() {
        let a = [100u8; CELLS];
        let mut b = a;
        b[0] = 100 + CELL_DELTA; // just within
        b[1] = 100 + CELL_DELTA + 1;
        b[2] = 100 - CELL_DELTA - 1;
        let d = changed(&a, &b, None);
        assert!(!d[0] && d[1] && d[2]);
        assert!((share(&d) - 2.0 / CELLS as f32).abs() < 1e-6);
        let mut skip = [false; CELLS];
        skip[1] = true;
        assert!(!changed(&a, &b, Some(&skip))[1]);
        assert_eq!(
            bounds(&d),
            Some(Cells {
                left: 1,
                top: 0,
                right: 3,
                bottom: 1
            })
        );
        assert_eq!(bounds(&[false; CELLS]), None);
    }

    #[test]
    fn areas_cover_the_cells_with_a_margin() {
        let cells = Cells {
            left: 0,
            top: 2,
            right: 16,
            bottom: 9,
        };
        assert_eq!(
            area(cells, 1280, 720),
            Area {
                x: 0,
                y: 40,
                width: 680,
                height: 360
            }
        );
        let all = Cells {
            left: 0,
            top: 0,
            right: COLS,
            bottom: ROWS,
        };
        assert_eq!(
            area(all, 1000, 500),
            Area {
                x: 0,
                y: 0,
                width: 1000,
                height: 500
            }
        );
        // Cutting it out.
        let px = picture(4, 3, |x, y| (y * 4 + x) as u8);
        let part = crop(
            &px,
            4,
            Area {
                x: 1,
                y: 1,
                width: 2,
                height: 2,
            },
        );
        let greys: Vec<u8> = part.chunks(4).map(|p| p[0]).collect();
        assert_eq!(greys, vec![5, 6, 9, 10]);
        let outside = Area {
            x: 3,
            y: 0,
            width: 2,
            height: 1,
        };
        assert!(crop(&px, 4, outside).is_empty());
    }

    #[test]
    fn words_are_counted_without_stray_marks() {
        assert_eq!(slide_words("Q3 revenue — up 12 % in EMEA\n• •"), 6);
        assert_eq!(slide_words(""), 0);
        assert!(big_enough(1280, 720));
        assert!(!big_enough(400, 720));
    }

    #[test]
    fn a_new_slide_is_read_once_it_holds_still() {
        let mut w = SlideWatch::default();
        // The first sample has nothing to compare with.
        assert_eq!(w.sample(slide(1), 0), Look::Skip);
        // Held still: the first look reads the whole window and wants more
        // words, the call's own buttons being in it.
        let Look::Read {
            cells,
            min_words,
            shown_at,
        } = w.sample(slide(1), 3_000)
        else {
            panic!("the first steady window is read");
        };
        assert_eq!(min_words, FIRST_MIN_WORDS);
        assert_eq!(shown_at, 0);
        assert_eq!(
            (cells.left, cells.right, cells.top, cells.bottom),
            (0, COLS, 0, ROWS)
        );
        assert!(w.read(slide(1), 40, min_words, 3_000));
        assert_eq!(w.kept(), 1);

        // The same slide again: nothing to do.
        assert_eq!(w.sample(slide(1), 15_000), Look::Skip);
        // The next slide comes in: first it's motion...
        assert_eq!(w.sample(slide(2), 18_000), Look::Skip);
        // ...then it holds still and only the part that changed is read.
        let Look::Read {
            cells,
            min_words,
            shown_at,
        } = w.sample(slide(2), 21_000)
        else {
            panic!("a new steady slide is read");
        };
        assert_eq!(min_words, MIN_WORDS);
        assert_eq!(shown_at, 18_000);
        assert!(cells.right <= 24);
        assert!(w.read(slide(2), 20, min_words, 21_000));

        // Back to the first slide: a repeat, not read again.
        assert_eq!(w.sample(slide(1), 33_000), Look::Skip);
        assert_eq!(w.sample(slide(1), 36_000), Look::Skip);
        assert_eq!(w.kept(), 2);
    }

    #[test]
    fn video_and_faces_are_not_slides() {
        let mut w = SlideWatch::default();
        // Video: every sample differs from the last.
        for i in 0..6 {
            assert_eq!(w.sample(slide(i), i as i64 * 3_000), Look::Skip);
        }
        // Faces hold still, but few words are read: not kept, and not read
        // again while they stay.
        let faces = print(90, |c, r| (r > 4 && r < 14).then_some((c * 5) as u8));
        w.sample(faces, 30_000);
        let Look::Read { min_words, .. } = w.sample(faces, 33_000) else {
            panic!("steady faces are read once");
        };
        assert!(!w.read(faces, 6, min_words, 33_000));
        assert_eq!(w.sample(faces, 45_000), Look::Skip);
        assert_eq!(w.kept(), 0);

        // A slide beside a strip of moving video still counts: the strip
        // is left out.
        let mut w = SlideWatch::default();
        let with_video = |s: u8, frame: u8| {
            let mut p = slide(s);
            for r in 0..ROWS {
                for c in 28..COLS {
                    p[r * COLS + c] = frame.wrapping_mul(53).wrapping_add((r * 11) as u8);
                }
            }
            p
        };
        w.sample(with_video(1, 0), 0);
        let Look::Read { cells, .. } = w.sample(with_video(1, 1), 3_000) else {
            panic!("a slide beside video is read");
        };
        assert!(cells.right <= 28);
    }

    #[test]
    fn slides_wait_their_turn_and_stop_at_the_cap() {
        let mut w = SlideWatch::default();
        w.sample(slide(1), 0);
        assert!(matches!(w.sample(slide(1), 3_000), Look::Read { .. }));
        assert!(w.read(slide(1), 50, FIRST_MIN_WORDS, 3_000));
        // A new slide within the cooldown waits...
        w.sample(slide(2), 6_000);
        assert_eq!(w.sample(slide(2), 9_000), Look::Skip);
        // ...and is read once the cooldown is over, from when it showed.
        assert!(matches!(
            w.sample(slide(2), 13_000),
            Look::Read {
                shown_at: 6_000,
                ..
            }
        ));
        // A read that found no slide keeps the next read back a while.
        assert!(!w.read(slide(2), 3, MIN_WORDS, 13_000));
        w.sample(slide(3), 15_000);
        assert_eq!(w.sample(slide(3), 18_000), Look::Skip);
        assert!(matches!(w.sample(slide(3), 19_000), Look::Read { .. }));

        // A pause starts afresh: the first sample after it isn't settled.
        w.pause();
        assert_eq!(w.sample(slide(4), 40_000), Look::Skip);

        // Full: nothing more is read or kept.
        let mut w = SlideWatch::default();
        for _ in 0..MAX_SHOTS {
            w.saved.push(slide(0));
        }
        assert!(w.full());
        w.sample(slide(9), 0);
        assert_eq!(w.sample(slide(9), 3_000), Look::Skip);
        assert!(!w.read(slide(9), 99, MIN_WORDS, 3_000));
    }

    #[test]
    fn the_call_window_is_found() {
        let teams = "C:\\Program Files\\WindowsApps\\MSTeams\\ms-teams.exe";
        let chrome = "C:\\Program Files\\Google\\Chrome\\Application\\chrome.exe";
        let windows = [
            (chrome, "Inbox - Gmail - Google Chrome"),
            (teams, "Chat | Microsoft Teams"),
            (teams, "Weekly sync | Microsoft Teams"),
            (chrome, "Meet - abc-defg-hij - Google Chrome"),
        ];
        // Teams' call, not its chat.
        let place = call_place(Some((CallApp::Teams, None)), None).unwrap();
        assert_eq!(call_window(&windows, &place), Some(2));
        // Only the chat is open: no call window.
        assert_eq!(call_window(&windows[..2], &place), None);
        // Meet in a Chrome tab: the window whose tab is the call.
        let place = call_place(Some((CallApp::Meet, Some(chrome))), None).unwrap();
        assert_eq!(
            place,
            CallPlace::Tab {
                browser: "chrome.exe".into(),
                call: Some(CallApp::Meet)
            }
        );
        assert_eq!(call_window(&windows, &place), Some(3));
        // Another tab in front: nothing.
        assert_eq!(call_window(&windows[..3], &place), None);
        // No call noticed: the app the note records.
        assert_eq!(
            call_place(None, Some(teams)),
            Some(CallPlace::App(CallApp::Teams))
        );
        let tab = call_place(None, Some(chrome)).unwrap();
        assert_eq!(call_window(&windows, &tab), Some(3));
        assert_eq!(call_place(None, Some("C:\\notepad.exe")), None);
        assert_eq!(call_place(None, None), None);
        // Zoom: the meeting before the home window, front-most first.
        let zoom = "C:\\Users\\a\\AppData\\Roaming\\Zoom\\bin\\Zoom.exe";
        let place = CallPlace::App(CallApp::Zoom);
        let windows = [(zoom, "Zoom Workplace"), (zoom, "Zoom Meeting")];
        assert_eq!(call_window(&windows, &place), Some(1));
        assert_eq!(call_window(&windows[..1], &place), None);
        // An app with one window: that one.
        let slack = "C:\\slack.exe";
        let windows = [(slack, "general - Acme - Slack")];
        assert_eq!(
            call_window(&windows, &CallPlace::App(CallApp::Slack)),
            Some(0)
        );
    }

    #[test]
    fn view_points_sit_inside_the_window() {
        assert_eq!(
            view_points(100, 50, 800, 400),
            [(500, 250), (300, 150), (700, 150), (300, 350), (700, 350)]
        );
    }
}
