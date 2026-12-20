//! The rules behind a Notes recording, kept free of audio devices and app
//! state so they can be tested on their own: where one spoken line ends,
//! which lines are the microphone hearing the speakers, and how a level is
//! shown.

/// Samples per second of the audio Notes records.
pub const RATE: usize = 16_000;

/// Audio kept before speech starts, so a line's first word isn't clipped.
const PRE_ROLL: usize = RATE * 300 / 1000;
/// Silence that ends a line.
const END_PAUSE: usize = RATE * 700 / 1000;
/// Past this length a shorter pause ends the line. Short enough that a
/// steady talker's words reach the transcript within seconds.
const LONG_LINE: usize = RATE * 8;
const LONG_LINE_PAUSE: usize = RATE * 200 / 1000;
/// A line is cut here even without a pause.
const MAX_LINE: usize = RATE * 15;
/// Less speech than this is a cough or a click, not a line.
const MIN_SPEECH: usize = RATE * 300 / 1000;

/// One spoken line, ready to transcribe.
#[derive(Debug, Clone, PartialEq)]
pub struct Utterance {
    /// Sample offset of the first sample from the start of the track.
    pub start: usize,
    pub samples: Vec<f32>,
}

impl Utterance {
    pub fn start_ms(&self) -> i64 {
        (self.start * 1000 / RATE) as i64
    }

    pub fn end_ms(&self) -> i64 {
        ((self.start + self.samples.len()) * 1000 / RATE) as i64
    }
}

/// Cuts a track into spoken lines from per-frame voice activity, as the
/// audio arrives.
pub struct Segmenter {
    /// Samples pushed so far.
    at: usize,
    /// Recent audio while nobody speaks, at most `PRE_ROLL` long.
    before: Vec<f32>,
    /// The line being spoken, when one is.
    line: Option<Line>,
}

struct Line {
    start: usize,
    samples: Vec<f32>,
    speech: usize,
    /// Silence at the end of `samples`.
    pause: usize,
}

impl Default for Segmenter {
    fn default() -> Self {
        Self::new()
    }
}

impl Segmenter {
    pub fn new() -> Self {
        Self {
            at: 0,
            before: Vec::new(),
            line: None,
        }
    }

    /// Adds one frame and whether it holds speech. Returns a line when this
    /// frame ended one.
    pub fn push(&mut self, frame: &[f32], speech: bool) -> Option<Utterance> {
        let start = self.at;
        self.at += frame.len();
        match self.line.as_mut() {
            None if speech => {
                let mut samples = std::mem::take(&mut self.before);
                let line_start = start - samples.len();
                samples.extend_from_slice(frame);
                self.line = Some(Line {
                    start: line_start,
                    samples,
                    speech: frame.len(),
                    pause: 0,
                });
                None
            }
            None => {
                self.before.extend_from_slice(frame);
                if self.before.len() > PRE_ROLL {
                    let extra = self.before.len() - PRE_ROLL;
                    self.before.drain(..extra);
                }
                None
            }
            Some(line) => {
                line.samples.extend_from_slice(frame);
                if speech {
                    line.speech += frame.len();
                    line.pause = 0;
                } else {
                    line.pause += frame.len();
                }
                let long = line.samples.len() >= LONG_LINE;
                let ended = line.pause >= END_PAUSE
                    || (long && line.pause >= LONG_LINE_PAUSE)
                    || line.samples.len() >= MAX_LINE;
                if ended {
                    self.end()
                } else {
                    None
                }
            }
        }
    }

    /// The line being spoken so far, for a preview of its words: where it
    /// starts and its audio. None between lines.
    pub fn open_line(&self) -> Option<(usize, &[f32])> {
        self.line.as_ref().map(|l| (l.start, l.samples.as_slice()))
    }

    /// Ends the line being spoken, if any; the track has stopped.
    pub fn finish(&mut self) -> Option<Utterance> {
        self.end()
    }

    fn end(&mut self) -> Option<Utterance> {
        let mut line = self.line.take()?;
        // Keep a little of the pause, and start the next pre-roll with the
        // rest of it.
        let keep = line.pause.min(RATE * 200 / 1000);
        let cut = line.samples.len() - (line.pause - keep);
        let tail = line.samples.split_off(cut);
        self.before = tail;
        if self.before.len() > PRE_ROLL {
            let extra = self.before.len() - PRE_ROLL;
            self.before.drain(..extra);
        }
        (line.speech >= MIN_SPEECH).then_some(Utterance {
            start: line.start,
            samples: line.samples,
        })
    }
}

/// How close in time two lines must be for one to be the other's echo.
const ECHO_WINDOW_MS: i64 = 2_000;

/// `text` with each whole-word `from` (one or more words, any case)
/// written as `to`; None when it has none.
pub fn replace_words(text: &str, from: &str, to: &str) -> Option<String> {
    let from = from.trim();
    if from.is_empty() {
        return None;
    }
    let lower = text.to_lowercase();
    let needle = from.to_lowercase();
    // Lowercasing can change byte lengths; then offsets wouldn't line up.
    if lower.len() != text.len() {
        return None;
    }
    let word = |c: Option<char>| c.is_some_and(char::is_alphanumeric);
    let mut out = String::with_capacity(text.len());
    let mut from_byte = 0;
    let mut found = false;
    let mut search = 0;
    while let Some(i) = lower[search..].find(&needle) {
        let at = search + i;
        let end = at + needle.len();
        if !word(text[..at].chars().next_back()) && !word(text[end..].chars().next()) {
            out.push_str(&text[from_byte..at]);
            out.push_str(to);
            from_byte = end;
            found = true;
        }
        search = end;
    }
    found.then(|| {
        out.push_str(&text[from_byte..]);
        out
    })
}

/// One speaker's turn, as the speaker model found it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Turn {
    pub speaker: i32,
    pub t0_ms: i64,
    pub t1_ms: i64,
}

/// A line counts as a speaker's when their turns cover at least this share
/// of it.
const SPEAKER_SHARE: f64 = 0.3;

/// A line no turn covers at all (a quick "yeah" the model didn't hear as
/// speech) goes to the voice of a turn this close to it.
const NEAR_TURN_MS: i64 = 1_000;

/// Who said each line, given as (start, end) in ms: the speaker whose turns
/// cover most of it, numbered 1, 2, … in the order they first speak. None
/// when no one covers enough of it, and for every line when only one
/// speaker was found, since then there's no one to tell apart. The strict
/// pass `speakers_for_lines` starts from.
#[cfg(test)]
pub fn assign_speakers(lines: &[(i64, i64)], turns: &[Turn]) -> Vec<Option<i64>> {
    number_voices(&raw_speakers(lines, turns))
}

/// Each line's voice as the model numbered it, before renumbering.
fn raw_speakers(lines: &[(i64, i64)], turns: &[Turn]) -> Vec<Option<i32>> {
    lines
        .iter()
        .map(|&(at, end)| {
            let length = (end - at).max(1) as f64;
            match most_cover(at, end, turns) {
                None => nearest_turn(at, end, turns, NEAR_TURN_MS),
                Some((speaker, ms)) => (ms as f64 >= length * SPEAKER_SHARE).then_some(speaker),
            }
        })
        .collect()
}

/// The voice whose turns cover most of a line, and for how long.
fn most_cover(at: i64, end: i64, turns: &[Turn]) -> Option<(i32, i64)> {
    let mut cover: Vec<(i32, i64)> = Vec::new();
    for turn in turns {
        let overlap = turn.t1_ms.min(end) - turn.t0_ms.max(at);
        if overlap <= 0 {
            continue;
        }
        match cover.iter_mut().find(|(s, _)| *s == turn.speaker) {
            Some((_, ms)) => *ms += overlap,
            None => cover.push((turn.speaker, overlap)),
        }
    }
    cover
        .into_iter()
        .max_by_key(|&(speaker, ms)| (ms, -speaker))
}

/// The voice of the turn nearest a line, if one is within `within` ms.
fn nearest_turn(at: i64, end: i64, turns: &[Turn], within: i64) -> Option<i32> {
    turns
        .iter()
        .map(|t| ((t.t0_ms - end).max(at - t.t1_ms), t.speaker))
        .filter(|&(gap, _)| gap <= within)
        .min()
        .map(|(_, speaker)| speaker)
}

/// Numbers voices 1, 2, … by their first line, so Speaker 1 is the first
/// to talk; with fewer than two, there's no one to tell apart.
fn number_voices(raw: &[Option<i32>]) -> Vec<Option<i64>> {
    let mut order: Vec<i32> = Vec::new();
    for speaker in raw.iter().flatten() {
        if !order.contains(speaker) {
            order.push(*speaker);
        }
    }
    if order.len() < 2 {
        return vec![None; raw.len()];
    }
    raw.iter()
        .map(|s| {
            s.and_then(|s| order.iter().position(|&o| o == s))
                .map(|i| i as i64 + 1)
        })
        .collect()
}

/// Keeps the numbers people already see. `new` is a fresh pass over the
/// same lines as `old` (the last pass); each new voice takes the number of
/// the old one it shares the most lines with, and voices the last pass
/// didn't have get the next free numbers, in the order they first speak.
pub fn keep_numbers(old: &[Option<i64>], new: &[Option<i64>]) -> Vec<Option<i64>> {
    let mut shared: Vec<((i64, i64), usize)> = Vec::new();
    for (o, n) in old.iter().zip(new) {
        if let (Some(o), Some(n)) = (o, n) {
            match shared.iter_mut().find(|(pair, _)| *pair == (*n, *o)) {
                Some((_, count)) => *count += 1,
                None => shared.push(((*n, *o), 1)),
            }
        }
    }
    shared.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    let mut map: Vec<(i64, i64)> = Vec::new();
    for ((n, o), _) in shared {
        if !map.iter().any(|&(mn, mo)| mn == n || mo == o) {
            map.push((n, o));
        }
    }
    let mut next = old.iter().flatten().copied().max().unwrap_or(0) + 1;
    new.iter()
        .map(|n| {
            let n = (*n)?;
            Some(match map.iter().find(|&&(mn, _)| mn == n) {
                Some(&(_, o)) => o,
                None => {
                    map.push((n, next));
                    next += 1;
                    next - 1
                }
            })
        })
        .collect()
}

/// How sure the speaker model is that two clips are one voice, from 0 to 1,
/// given its turns over the clips played one after the other: the first
/// clip in `[0, a_end_ms)`, the second in `[b_start_ms, b_end_ms)`. The
/// voice that holds most of the first clip must hold most of the second.
pub fn same_voice(turns: &[Turn], a_end_ms: i64, b_start_ms: i64, b_end_ms: i64) -> f64 {
    same_voices(turns, a_end_ms, &[(b_start_ms, b_end_ms)])[0]
}

/// `same_voice` for one clip followed by several: a score for each span.
pub fn same_voices(turns: &[Turn], a_end_ms: i64, spans: &[(i64, i64)]) -> Vec<f64> {
    let held = |from: i64, to: i64| -> Vec<(i32, i64)> {
        let mut cover: Vec<(i32, i64)> = Vec::new();
        for turn in turns {
            let overlap = turn.t1_ms.min(to) - turn.t0_ms.max(from);
            if overlap > 0 {
                match cover.iter_mut().find(|(s, _)| *s == turn.speaker) {
                    Some((_, ms)) => *ms += overlap,
                    None => cover.push((turn.speaker, overlap)),
                }
            }
        }
        cover
    };
    let top = |cover: &[(i32, i64)]| cover.iter().copied().max_by_key(|&(s, ms)| (ms, -s));
    let a = held(0, a_end_ms);
    let Some((voice, a_ms)) = top(&a) else {
        return vec![0.0; spans.len()];
    };
    // Mostly silence in the first clip: nothing to compare.
    if (a_ms as f64) < a_end_ms as f64 * 0.5 {
        return vec![0.0; spans.len()];
    }
    spans
        .iter()
        .map(|&(from, to)| {
            let b = held(from, to);
            if top(&b).map(|(v, _)| v) != Some(voice) {
                return 0.0;
            }
            let b_ms = b.iter().find(|(s, _)| *s == voice).map_or(0, |&(_, ms)| ms);
            (b_ms as f64 / (to - from).max(1) as f64).min(1.0)
        })
        .collect()
}

/// Two clips count as one voice from this score up.
pub const SAME_VOICE: f64 = 0.6;
/// The best saved voice must beat the next by this much to be trusted.
const VOICE_MARGIN: f64 = 0.15;

/// Which saved voice each unnamed voice is, from `scores[voice][saved]`
/// (`same_voice` for every pair). A voice gets a name only when one saved
/// voice clearly fits it best; no saved voice names two voices.
pub fn pick_voices(scores: &[Vec<f64>]) -> Vec<Option<usize>> {
    let mut picked: Vec<Option<usize>> = scores
        .iter()
        .map(|row| {
            let mut order: Vec<usize> = (0..row.len()).collect();
            order.sort_by(|&a, &b| row[b].total_cmp(&row[a]));
            let best = *order.first()?;
            let second = order.get(1).map_or(0.0, |&i| row[i]);
            (row[best] >= SAME_VOICE && row[best] - second >= VOICE_MARGIN).then_some(best)
        })
        .collect();
    // A saved voice claimed twice names neither.
    for i in 0..picked.len() {
        if let Some(saved) = picked[i] {
            if picked.iter().filter(|p| **p == Some(saved)).count() > 1 {
                for p in picked.iter_mut().filter(|p| **p == Some(saved)) {
                    *p = None;
                }
            }
        }
    }
    picked
}

// ---- More voices than the speaker model holds --------------------------

/// The speaker model keeps four voices apart. A long meeting with more is
/// heard in one-minute windows, short enough that rarely more than four talk in one;
/// neighbouring windows share a stretch, so a voice talking there links
/// them, and voices that never share a window are compared by ear.
pub const MODEL_VOICES: usize = 4;
pub const VOICE_WINDOW_MS: i64 = 60_000;
pub const VOICE_OVERLAP_MS: i64 = 20_000;
/// A voice must talk this long in a shared stretch to link two windows.
const LINK_MS: i64 = 1_500;

/// The windows `[start, end)` a recording of `duration_ms` is heard in.
pub fn voice_windows(duration_ms: i64) -> Vec<(i64, i64)> {
    windows_of(duration_ms, VOICE_WINDOW_MS, VOICE_OVERLAP_MS)
}

pub fn windows_of(duration_ms: i64, window_ms: i64, overlap_ms: i64) -> Vec<(i64, i64)> {
    let step = (window_ms - overlap_ms).max(1);
    let mut out = Vec::new();
    let mut start = 0;
    loop {
        let end = (start + window_ms).min(duration_ms);
        out.push((start, end));
        if end >= duration_ms {
            break;
        }
        start += step;
    }
    out
}

/// One window's turns, in the recording's time, with the window's own
/// voice numbers.
#[derive(Debug, Clone)]
pub struct WindowTurns {
    pub start_ms: i64,
    pub end_ms: i64,
    pub turns: Vec<Turn>,
}

impl WindowTurns {
    fn voices(&self) -> Vec<i32> {
        let mut v: Vec<i32> = self.turns.iter().map(|t| t.speaker).collect();
        v.sort_unstable();
        v.dedup();
        v
    }
}

/// How long each pair of voices talks at the same time within `[from, to)`.
fn together(a: &[Turn], b: &[Turn], from: i64, to: i64) -> Vec<((i32, i32), i64)> {
    let mut out: Vec<((i32, i32), i64)> = Vec::new();
    for x in a {
        for y in b {
            let overlap = x.t1_ms.min(y.t1_ms).min(to) - x.t0_ms.max(y.t0_ms).max(from);
            if overlap > 0 {
                match out.iter_mut().find(|(p, _)| *p == (x.speaker, y.speaker)) {
                    Some((_, ms)) => *ms += overlap,
                    None => out.push(((x.speaker, y.speaker), overlap)),
                }
            }
        }
    }
    out
}

/// The meeting's voices before any are compared by ear: each window's
/// voices, linked to the next window's where they talk in the stretch the
/// two share. `groups[w]` gives each voice of window `w` its group.
#[derive(Debug, Clone, PartialEq)]
pub struct VoiceGroups {
    pub groups: Vec<Vec<(i32, usize)>>,
    pub count: usize,
}

impl VoiceGroups {
    pub fn of(&self, window: usize, voice: i32) -> Option<usize> {
        self.groups
            .get(window)?
            .iter()
            .find(|(v, _)| *v == voice)
            .map(|&(_, g)| g)
    }

    /// The windows each group talks in.
    pub fn windows(&self) -> Vec<Vec<usize>> {
        let mut out = vec![Vec::new(); self.count];
        for (w, voices) in self.groups.iter().enumerate() {
            for &(_, g) in voices {
                if !out[g].contains(&w) {
                    out[g].push(w);
                }
            }
        }
        out
    }
}

pub fn link_windows(windows: &[WindowTurns]) -> VoiceGroups {
    let mut groups: Vec<Vec<(i32, usize)>> = Vec::with_capacity(windows.len());
    let mut count = 0;
    for (w, window) in windows.iter().enumerate() {
        let mut mine: Vec<(i32, usize)> = Vec::new();
        if w > 0 {
            let before = &windows[w - 1];
            let mut pairs = together(&before.turns, &window.turns, window.start_ms, before.end_ms);
            pairs.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
            for ((old, new), ms) in pairs {
                if ms < LINK_MS || mine.iter().any(|(v, _)| *v == new) {
                    continue;
                }
                let Some(group) = groups[w - 1].iter().find(|(v, _)| *v == old).map(|p| p.1) else {
                    continue;
                };
                if mine.iter().any(|&(_, g)| g == group) {
                    continue;
                }
                mine.push((new, group));
            }
        }
        for voice in window.voices() {
            if !mine.iter().any(|(v, _)| *v == voice) {
                mine.push((voice, count));
                count += 1;
            }
        }
        groups.push(mine);
    }
    VoiceGroups { groups, count }
}

/// Each voice linked to the window before: (window, voice, earlier voice).
pub fn window_links(groups: &VoiceGroups) -> Vec<(usize, i32, i32)> {
    let mut out = Vec::new();
    for w in 1..groups.groups.len() {
        for &(voice, g) in &groups.groups[w] {
            if let Some(&(earlier, _)) = groups.groups[w - 1].iter().find(|&&(_, h)| h == g) {
                out.push((w, voice, earlier));
            }
        }
    }
    out
}

/// A link is doubted when the model, hearing the two voices one after the
/// other, scores them below this.
pub const LINK_DOUBT: f64 = 0.3;

/// A stretch `(start, end)` of the recording, in ms.
pub type Span = (i64, i64);

/// What to play to check each link by ear: the later voice's clearest
/// stretch after the shared part, and the earlier voice's before it. None
/// when either has no stretch long enough.
pub fn link_clips(
    windows: &[WindowTurns],
    links: &[(usize, i32, i32)],
    min_ms: i64,
    max_ms: i64,
) -> Vec<Option<(Span, Span)>> {
    links
        .iter()
        .map(|&(w, voice, earlier)| {
            let (now, before) = (windows.get(w)?, windows.get(w.checked_sub(1)?)?);
            let after: Vec<Turn> = now
                .turns
                .iter()
                .filter(|t| t.t0_ms >= before.end_ms)
                .copied()
                .collect();
            let ahead: Vec<Turn> = before
                .turns
                .iter()
                .filter(|t| t.t1_ms <= now.start_ms)
                .copied()
                .collect();
            let slot = |v: i32| usize::try_from(v - 1).ok();
            let a = *clearest_turns(&after, MODEL_VOICES, min_ms, max_ms).get(slot(voice)?)?;
            let b = *clearest_turns(&ahead, MODEL_VOICES, min_ms, max_ms).get(slot(earlier)?)?;
            Some((a?, b?))
        })
        .collect()
}

/// The groups again without the links in `broken` (window, voice): that
/// voice and the windows after it that were linked through it start a new
/// group. Groups are numbered in the order they first talk.
pub fn unlink(groups: &VoiceGroups, broken: &[(usize, i32)]) -> VoiceGroups {
    let mut out: Vec<Vec<(i32, usize)>> = Vec::with_capacity(groups.groups.len());
    let mut count = 0;
    for (w, voices) in groups.groups.iter().enumerate() {
        let mut mine = Vec::new();
        for &(voice, g) in voices {
            let earlier = (w > 0 && !broken.contains(&(w, voice)))
                .then(|| groups.groups[w - 1].iter().position(|&(_, h)| h == g))
                .flatten();
            let group = match earlier {
                Some(i) => out[w - 1][i].1,
                None => {
                    count += 1;
                    count - 1
                }
            };
            mine.push((voice, group));
        }
        out.push(mine);
    }
    VoiceGroups { groups: out, count }
}

/// Joins groups the comparisons say are one voice, the surest first. Two
/// groups that talk in the same window stay apart: the model told them
/// apart there. `pairs` are (group, group, score); returns each group's
/// voice, numbered from 0 in group order.
pub fn join_voices(groups: &VoiceGroups, pairs: &[(usize, usize, f64)]) -> Vec<usize> {
    let mut root: Vec<usize> = (0..groups.count).collect();
    let mut windows = groups.windows();
    fn find(root: &mut [usize], g: usize) -> usize {
        let mut g = g;
        while root[g] != g {
            root[g] = root[root[g]];
            g = root[g];
        }
        g
    }
    let mut sure: Vec<&(usize, usize, f64)> = pairs.iter().filter(|p| p.2 >= SAME_VOICE).collect();
    sure.sort_by(|a, b| b.2.total_cmp(&a.2).then((a.0, a.1).cmp(&(b.0, b.1))));
    for &&(a, b, _) in &sure {
        if a >= groups.count || b >= groups.count {
            continue;
        }
        let (ra, rb) = (find(&mut root, a), find(&mut root, b));
        if ra == rb || windows[ra].iter().any(|w| windows[rb].contains(w)) {
            continue;
        }
        let (keep, gone) = (ra.min(rb), ra.max(rb));
        root[gone] = keep;
        let moved = std::mem::take(&mut windows[gone]);
        windows[keep].extend(moved);
    }
    let mut number: Vec<usize> = Vec::new();
    (0..groups.count)
        .map(|g| {
            let r = find(&mut root, g);
            match number.iter().position(|&n| n == r) {
                Some(i) => i,
                None => {
                    number.push(r);
                    number.len() - 1
                }
            }
        })
        .collect()
}

/// The whole recording's turns from its windows: each window keeps the
/// part up to the middle of the stretch it shares with the next, and each
/// turn takes its voice's number (from 1).
pub fn stitch_turns(windows: &[WindowTurns], groups: &VoiceGroups, voice: &[usize]) -> Vec<Turn> {
    let mut out = Vec::new();
    for (w, window) in windows.iter().enumerate() {
        let from = match w {
            0 => i64::MIN,
            _ => (window.start_ms + windows[w - 1].end_ms) / 2,
        };
        let to = match windows.get(w + 1) {
            Some(next) => (next.start_ms + window.end_ms) / 2,
            None => i64::MAX,
        };
        for turn in &window.turns {
            let (t0, t1) = (turn.t0_ms.max(from), turn.t1_ms.min(to));
            let Some(g) = groups.of(w, turn.speaker) else {
                continue;
            };
            if t1 > t0 {
                out.push(Turn {
                    speaker: voice.get(g).map_or(g, |&v| v) as i32 + 1,
                    t0_ms: t0,
                    t1_ms: t1,
                });
            }
        }
    }
    out.sort_by_key(|t| (t.t0_ms, t.speaker));
    out
}

/// The clearest stretch of each voice in `turns`, at least `min_ms` long:
/// its longest turn that no one talks over, cut to `max_ms`. Indexed by
/// voice number - 1.
pub fn clearest_turns(
    turns: &[Turn],
    voices: usize,
    min_ms: i64,
    max_ms: i64,
) -> Vec<Option<(i64, i64)>> {
    let mut best: Vec<Option<(i64, i64)>> = vec![None; voices];
    for (i, turn) in turns.iter().enumerate() {
        let Some(slot) = usize::try_from(turn.speaker - 1)
            .ok()
            .filter(|&s| s < voices)
        else {
            continue;
        };
        let talked_over = turns.iter().enumerate().any(|(j, o)| {
            j != i && o.speaker != turn.speaker && o.t0_ms < turn.t1_ms && o.t1_ms > turn.t0_ms
        });
        let length = turn.t1_ms - turn.t0_ms;
        if talked_over || length < min_ms {
            continue;
        }
        if best[slot].is_none_or(|(a, b)| b - a < length.min(max_ms)) {
            best[slot] = Some((turn.t0_ms, turn.t0_ms + length.min(max_ms)));
        }
    }
    best
}

/// Pairs of groups worth comparing: they never talk in the same window,
/// and both have a clip. Groups that talk most come first, each with the
/// others in the same order, so when there are too many to run, the ones
/// left out are the least heard.
pub fn voice_pairs(
    groups: &VoiceGroups,
    has_clip: &[bool],
    speech_ms: &[i64],
) -> Vec<(usize, usize)> {
    let windows = groups.windows();
    let mut order: Vec<usize> = (0..groups.count)
        .filter(|&g| has_clip.get(g) == Some(&true))
        .collect();
    order.sort_by_key(|&g| (std::cmp::Reverse(speech_ms.get(g).copied().unwrap_or(0)), g));
    let mut out = Vec::new();
    for (i, &a) in order.iter().enumerate() {
        for &b in &order[i + 1..] {
            if !windows[a].iter().any(|w| windows[b].contains(w)) {
                out.push((a, b));
            }
        }
    }
    out
}

/// How long each voice talks in `turns`, indexed by voice number - 1.
pub fn speech_ms(turns: &[Turn], voices: usize) -> Vec<i64> {
    let mut out = vec![0; voices];
    for t in turns {
        if let Some(ms) = usize::try_from(t.speaker - 1)
            .ok()
            .and_then(|i| out.get_mut(i))
        {
            *ms += t.t1_ms - t.t0_ms;
        }
    }
    out
}

/// A voice heard for less than this, or for less than `MIN_VOICE_SHARE` of
/// all the speech, is most likely someone the model split in two, a laugh
/// or a click, rather than another person.
pub const MIN_VOICE_MS: i64 = 8_000;
pub const MIN_VOICE_SHARE: f64 = 0.02;

/// The voices again with the ones the model most likely made up folded
/// into others: down to `cap` voices when it's known how many people there
/// are, and without any voice heard for only a few seconds. A folded voice
/// joins the one it talks over least (two people talking at once are two
/// people), then the one heard most. The least heard go first.
pub fn fold_voices(turns: &[Turn], cap: Option<usize>) -> Vec<Turn> {
    let mut out = turns.to_vec();
    loop {
        let mut heard: Vec<(i32, i64)> = Vec::new();
        for t in &out {
            match heard.iter_mut().find(|(s, _)| *s == t.speaker) {
                Some((_, ms)) => *ms += t.t1_ms - t.t0_ms,
                None => heard.push((t.speaker, t.t1_ms - t.t0_ms)),
            }
        }
        if heard.len() < 2 {
            return out;
        }
        let total: i64 = heard.iter().map(|h| h.1).sum();
        let &(voice, ms) = heard
            .iter()
            .min_by_key(|&&(s, ms)| (ms, std::cmp::Reverse(s)))
            .expect("two voices");
        let over_cap = cap.is_some_and(|c| heard.len() > c.max(1));
        let barely = ms < MIN_VOICE_MS.max((total as f64 * MIN_VOICE_SHARE) as i64);
        if !over_cap && !barely {
            return out;
        }
        if !fold_into_another(&mut out, voice, &heard) {
            return out;
        }
    }
}

/// Moves one voice's turns to the voice it talks over least, then the one
/// heard most (`heard` gives how long each was heard). False when there's
/// no other voice.
fn fold_into_another(turns: &mut [Turn], voice: i32, heard: &[(i32, i64)]) -> bool {
    let mine: Vec<Turn> = turns
        .iter()
        .filter(|t| t.speaker == voice)
        .copied()
        .collect();
    let Some(&(into, _)) =
        heard
            .iter()
            .filter(|&&(s, _)| s != voice)
            .min_by_key(|&&(s, theirs)| {
                let over: i64 = turns
                    .iter()
                    .filter(|t| t.speaker == s)
                    .flat_map(|t| {
                        mine.iter()
                            .map(move |m| (t.t1_ms.min(m.t1_ms) - t.t0_ms.max(m.t0_ms)).max(0))
                    })
                    .sum();
                (over, std::cmp::Reverse(theirs), s)
            })
    else {
        return false;
    };
    for t in turns.iter_mut().filter(|t| t.speaker == voice) {
        t.speaker = into;
    }
    true
}

/// A line the strict pass left without a voice, in a meeting where there
/// are several, goes to the voice of the nearest turn this close to it.
const FILL_TURN_MS: i64 = 5_000;

/// Who said each line of a finished pass, for the lines people read: the
/// voices folded as `fold_voices` does, then again by how much of the
/// transcript each one gets (a voice the model heard for a while can still
/// end up with a word or two of the lines), and every line left without a
/// voice given the one that covers most of it, or the nearest turn's.
/// Numbered 1, 2, … in the order they first speak.
pub fn speakers_for_lines(
    lines: &[(i64, i64)],
    turns: &[Turn],
    cap: Option<usize>,
) -> Vec<Option<i64>> {
    let mut turns = fold_voices(turns, cap);
    let raw = loop {
        let raw = raw_speakers(lines, &turns);
        // Every voice left, with how long its lines run.
        let mut heard: Vec<(i32, i64)> = Vec::new();
        for t in &turns {
            if !heard.iter().any(|h| h.0 == t.speaker) {
                heard.push((t.speaker, 0));
            }
        }
        for (&(at, end), voice) in lines.iter().zip(&raw) {
            if let Some(h) = voice.and_then(|v| heard.iter_mut().find(|h| h.0 == v)) {
                h.1 += end - at;
            }
        }
        if heard.len() < 2 {
            break raw;
        }
        let total: i64 = heard.iter().map(|h| h.1).sum();
        let &(voice, ms) = heard
            .iter()
            .min_by_key(|&&(s, ms)| (ms, std::cmp::Reverse(s)))
            .expect("two voices");
        if ms >= MIN_VOICE_MS.max((total as f64 * MIN_VOICE_SHARE) as i64)
            || !fold_into_another(&mut turns, voice, &heard)
        {
            break raw;
        }
    };
    let voices = {
        let mut v: Vec<i32> = raw.iter().flatten().copied().collect();
        v.sort_unstable();
        v.dedup();
        v.len()
    };
    if voices < 2 {
        return number_voices(&raw);
    }
    let filled: Vec<Option<i32>> = lines
        .iter()
        .zip(&raw)
        .map(|(&(at, end), voice)| {
            voice.or_else(|| {
                most_cover(at, end, &turns)
                    .map(|(speaker, _)| speaker)
                    .or_else(|| nearest_turn(at, end, &turns, FILL_TURN_MS))
            })
        })
        .collect();
    number_voices(&filled)
}

/// How many voices the other side of a meeting can have, from the people
/// known to be in it (the calendar or the call window): everyone but you.
/// None when no one is known.
pub fn voice_cap(people: &[String], your_name: &str) -> Option<usize> {
    if people.is_empty() {
        return None;
    }
    let others = people.iter().filter(|p| !is_you(p, your_name)).count();
    Some(others.max(1))
}

/// Whether a microphone line is the speakers playing a line of the call back
/// into the microphone: said within two seconds, mostly the same words.
pub fn is_echo(you: (&str, i64, i64), them: (&str, i64, i64)) -> bool {
    let (you_text, you_at, you_end) = you;
    let (them_text, them_at, them_end) = them;
    if you_at > them_end + ECHO_WINDOW_MS || them_at > you_end + ECHO_WINDOW_MS {
        return false;
    }
    let words = |s: &str| -> Vec<String> {
        s.split(|c: char| !c.is_alphanumeric() && c != '\'')
            .filter(|w| !w.is_empty())
            .map(|w| w.to_lowercase())
            .collect()
    };
    let you_words = words(you_text);
    let them_words = words(them_text);
    if you_words.len() < 2 || them_words.is_empty() {
        return false;
    }
    let shared = you_words.iter().filter(|w| them_words.contains(w)).count();
    shared as f64 / you_words.len() as f64 >= 0.6
}

/// A level from 0 to 1 for a meter, from a frame's RMS on a decibel scale
/// (-60 dB to 0 dB).
pub fn level(frame: &[f32]) -> f32 {
    if frame.is_empty() {
        return 0.0;
    }
    let rms = (frame.iter().map(|s| s * s).sum::<f32>() / frame.len() as f32).sqrt();
    let db = 20.0 * rms.max(1e-6).log10();
    ((db + 60.0) / 60.0).clamp(0.0, 1.0)
}

/// Mixes two tracks into one, sample by sample, clipped.
pub fn mix(a: &[i16], b: &[i16]) -> Vec<i16> {
    let len = a.len().max(b.len());
    (0..len)
        .map(|i| {
            let x = *a.get(i).unwrap_or(&0) as i32 + *b.get(i).unwrap_or(&0) as i32;
            x.clamp(i16::MIN as i32, i16::MAX as i32) as i16
        })
        .collect()
}

/// Whether a summary error saved on a note (`AiStatusKind` in snake case)
/// can clear up by itself: the provider out of reach, slow or rate limiting.
pub fn summary_error_passes(code: &str) -> bool {
    matches!(code, "unreachable" | "slow" | "rate_limited")
}

/// Whether a summary that failed with `code` is worth trying again once
/// your AI answers again: a rejected key, a model it didn't have, no AI
/// set up, or a failed answer. Not one whose transcript was too short.
pub fn summary_error_needs_ai(code: &str) -> bool {
    matches!(code, "rejected" | "not_found" | "none" | "failed")
}

/// How long to wait before writing a summary again that failed because
/// the provider couldn't be reached, answered too slowly or was rate
/// limiting, by attempt (1 for the first retry). After the last, the note
/// waits for Update now.
pub fn summary_retry_after(attempt: u32) -> Option<std::time::Duration> {
    const MINUTES: [u64; 4] = [2, 5, 15, 30];
    let i = attempt.checked_sub(1)? as usize;
    MINUTES
        .get(i)
        .map(|m| std::time::Duration::from_secs(m * 60))
}

/// Transcripts longer than this are summarised in parts, then the parts'
/// summaries are combined: local models often read only a few thousand
/// words.
pub const PART_WORDS: usize = 2_500;
/// Ask reads at most this much of a transcript, the lines that match the
/// question first.
pub const ASK_WORDS: usize = 3_000;
/// Shorter transcripts get no summary.
pub const MIN_SUMMARY_WORDS: usize = 40;

/// A recording with fewer words than this was likely started by mistake.
const FEW_WORDS: usize = 20;
/// A meeting where only you spoke, briefly: likely no meeting at all.
const SOLO_WORDS: usize = 60;
const SOLO_MS: i64 = 120_000;

/// Whether a finished recording looks started by mistake, so Notes asks
/// before keeping it: only a few words, or a short meeting in which nobody
/// on the call said anything. `yours` and `theirs` count the words on each
/// side (a memo's room is all `yours`).
pub fn looks_accidental(meeting: bool, yours: usize, theirs: usize, duration_ms: i64) -> bool {
    let words = yours + theirs;
    words < FEW_WORDS || (meeting && theirs == 0 && words < SOLO_WORDS && duration_ms < SOLO_MS)
}

/// One transcript line as the prompts see it.
pub struct PromptLine<'a> {
    pub at_ms: i64,
    /// "You", "Them", or a voice's name or number.
    pub who: &'a str,
    pub text: &'a str,
}

/// "12:04" or "1:02:05".
pub fn clock(ms: i64) -> String {
    let secs = ms.max(0) / 1000;
    let (h, m, s) = (secs / 3600, (secs / 60) % 60, secs % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

fn format_line(line: &PromptLine<'_>) -> String {
    format!("[{}] {}: {}", clock(line.at_ms), line.who, line.text)
}

fn word_count(text: &str) -> usize {
    text.split_whitespace().count()
}

pub fn transcript_words(lines: &[PromptLine<'_>]) -> usize {
    lines.iter().map(|l| word_count(l.text)).sum()
}

/// The transcript in parts of about `PART_WORDS` words, cut between lines.
pub fn transcript_parts(lines: &[PromptLine<'_>]) -> Vec<String> {
    let mut parts = Vec::new();
    let mut part = String::new();
    let mut words = 0;
    for line in lines {
        let n = word_count(line.text);
        if words > 0 && words + n > PART_WORDS {
            parts.push(std::mem::take(&mut part));
            words = 0;
        }
        part.push_str(&format_line(line));
        part.push('\n');
        words += n;
    }
    if !part.is_empty() {
        parts.push(part);
    }
    parts
}

pub const SUMMARY_SYSTEM: &str = "You summarise one recorded conversation for the person who recorded it. Lines marked You are that person; every other line is someone else, from the call or the room, marked Them or with their name or a speaker number. Them is a label, not a name: in what you write, call that person \"the other person\" (or \"the others\" when there may be several), never Them. Use only what the transcript says. Lines marked Screen are words read from a screenshot that person took at that moment: what was on their screen, not something anyone said. Use them to tell what was being shown, and never quote them as speech. A line marked Title is what the meeting is called in that person's calendar, and a line marked Notes is what they typed during the conversation: what mattered to them, so give those points their due, though neither was said aloud. Write in the transcript's language. Answer with JSON only.";

/// The sentence of [`SUMMARY_SYSTEM`] that a summary in a chosen language
/// says otherwise.
const TRANSCRIPT_LANGUAGE: &str = "Write in the transcript's language.";

/// The languages a note's summary can be written in instead of the
/// conversation's own: the code a note keeps, and the name prompts use.
pub const SUMMARY_LANGUAGES: [(&str, &str); 11] = [
    ("en", "English"),
    ("es", "Spanish"),
    ("fr", "French"),
    ("de", "German"),
    ("pt", "Portuguese"),
    ("it", "Italian"),
    ("nl", "Dutch"),
    ("hi", "Hindi"),
    ("ja", "Japanese"),
    ("ko", "Korean"),
    ("zh", "Chinese"),
];

/// A summary language's name by its code; None for a code not offered.
pub fn summary_language(code: &str) -> Option<&'static str> {
    let code = code.trim().to_lowercase();
    SUMMARY_LANGUAGES
        .iter()
        .find(|(c, _)| *c == code)
        .map(|(_, name)| *name)
}

/// The system prompt for a summary: [`SUMMARY_SYSTEM`] as it is in the
/// conversation's language, or naming `language` in its place.
pub fn summary_system(language: Option<&str>) -> String {
    match language.map(str::trim).filter(|l| !l.is_empty()) {
        None => SUMMARY_SYSTEM.to_string(),
        Some(name) => SUMMARY_SYSTEM.replace(
            TRANSCRIPT_LANGUAGE,
            &format!("Write in {name}, whatever language the transcript is in."),
        ),
    }
}

/// Screens wider than this are scaled down to it when saved.
pub const SHOT_MAX_WIDTH: u32 = 2560;

/// A screenshot saved without loss that comes out bigger than this (a
/// video or a photo on screen) is saved as a JPEG instead.
pub const SHOT_LOSSLESS_MAX: usize = 700 * 1024;

/// The most a note keeps of the words read on one screenshot.
const SHOT_TEXT_MAX: usize = 4000;

/// How much of a screenshot's words a summary request carries.
const SHOT_PROMPT_CHARS: usize = 600;

/// The size a screen of `width` by `height` is saved at: as it is, or
/// scaled down to [`SHOT_MAX_WIDTH`] with its shape kept.
pub fn shot_size(width: u32, height: u32) -> (u32, u32) {
    if width <= SHOT_MAX_WIDTH || width == 0 {
        return (width, height);
    }
    let scaled = (height as u64 * SHOT_MAX_WIDTH as u64 + width as u64 / 2) / width as u64;
    (SHOT_MAX_WIDTH, scaled.max(1) as u32)
}

/// A screenshot's file name in the notes folder: the note, where in the
/// recording it was taken, and `n` when two fall in the same moment.
pub fn shot_file_name(note_id: i64, at_ms: i64, n: u32, ext: &str) -> String {
    if n == 0 {
        format!("note-{note_id}-shot-{at_ms}.{ext}")
    } else {
        format!("note-{note_id}-shot-{at_ms}-{n}.{ext}")
    }
}

/// The words read on a screen as a note keeps them: one line per line
/// read, no empty ones, cut at a word past [`SHOT_TEXT_MAX`].
pub fn screen_text(raw: &str) -> String {
    let mut out = String::new();
    for line in raw.lines() {
        let line = line.split_whitespace().collect::<Vec<_>>().join(" ");
        if line.is_empty() {
            continue;
        }
        if out.chars().count() + line.chars().count() + 1 > SHOT_TEXT_MAX {
            break;
        }
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(&line);
    }
    out
}

/// What a summary request says of a screenshot: the start of its words on
/// one line, or None when none were read.
pub fn screen_line(text: &str) -> Option<String> {
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.is_empty() {
        return None;
    }
    if flat.chars().count() <= SHOT_PROMPT_CHARS {
        return Some(flat);
    }
    let cut: String = flat.chars().take(SHOT_PROMPT_CHARS).collect();
    let cut = cut.rsplit_once(' ').map_or(cut.as_str(), |(head, _)| head);
    Some(format!("{cut}…"))
}

/// How much of the person's own notes a summary request carries.
const OWN_NOTES_CHARS: usize = 1500;

/// The person's own notes as one line for a summary request, or None when
/// they wrote none.
pub fn own_notes_line(my_notes: &str) -> Option<String> {
    let flat = my_notes
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join("; ");
    if flat.is_empty() {
        return None;
    }
    if flat.chars().count() <= OWN_NOTES_CHARS {
        return Some(flat);
    }
    let cut: String = flat.chars().take(OWN_NOTES_CHARS).collect();
    let cut = cut.rsplit_once(' ').map_or(cut.as_str(), |(head, _)| head);
    Some(format!("{cut}…"))
}

/// The transcript opened by what the meeting is called and what the person
/// typed while it ran, as lines marked Title and Notes.
pub fn with_context<'a>(
    lines: Vec<PromptLine<'a>>,
    title: Option<&'a str>,
    own_notes: Option<&'a str>,
) -> Vec<PromptLine<'a>> {
    let lead = [("Title", title), ("Notes", own_notes)]
        .into_iter()
        .filter_map(|(who, text)| {
            Some(PromptLine {
                at_ms: 0,
                who,
                text: text.map(str::trim).filter(|t| !t.is_empty())?,
            })
        });
    lead.chain(lines).collect()
}

/// The transcript with each screenshot's words where it was taken, as a
/// line marked Screen. `screens` are (time, words) in order.
pub fn with_screens<'a>(
    lines: Vec<PromptLine<'a>>,
    screens: &'a [(i64, String)],
) -> Vec<PromptLine<'a>> {
    if screens.is_empty() {
        return lines;
    }
    let mut out = Vec::with_capacity(lines.len() + screens.len());
    let mut screens = screens.iter().peekable();
    for line in lines {
        while let Some((at, text)) = screens.next_if(|(at, _)| *at <= line.at_ms) {
            out.push(PromptLine {
                at_ms: *at,
                who: "Screen",
                text,
            });
        }
        out.push(line);
    }
    out.extend(screens.map(|(at, text)| PromptLine {
        at_ms: *at,
        who: "Screen",
        text,
    }));
    out
}

/// At most this many tags are suggested for a note.
pub const TAG_MAX: usize = 3;

/// The kinds of conversation a summary shapes itself to, each with what it
/// is (for the model) and the two sections it adds. `other` adds none.
pub const MEETING_KINDS: [(&str, &str, [&str; 2]); 10] = [
    ("team", "a team meeting", ["Updates", "Still open"]),
    (
        "one_on_one",
        "two people, such as a manager and a report",
        ["Blockers", "Feedback"],
    ),
    ("sales", "selling to a prospect", ["Questions", "Concerns"]),
    ("interview", "a job interview", ["Background", "Answers"]),
    (
        "client",
        "with a client or partner about their work",
        ["Issue", "Status"],
    ),
    (
        "executive",
        "with investors, a board or leadership",
        ["Questions", "Feedback"],
    ),
    (
        "lecture",
        "a class or a talk",
        ["Key ideas", "Terms explained"],
    ),
    (
        "catch_up",
        "friends or colleagues catching up",
        ["News", "Plans"],
    ),
    (
        "memo",
        "one person thinking aloud",
        ["Ideas", "To remember"],
    ),
    ("other", "anything else", ["", ""]),
];

/// A kind's id as the model or the page gave it, when it's one of ours.
pub fn meeting_kind(id: &str) -> Option<&'static str> {
    let id = id.trim().to_lowercase().replace(['-', ' '], "_");
    MEETING_KINDS
        .iter()
        .find(|(k, _, _)| *k == id)
        .map(|(k, _, _)| *k)
}

/// The two section headings a kind adds; none for `other`.
pub fn kind_sections(kind: &str) -> Vec<&'static str> {
    MEETING_KINDS
        .iter()
        .find(|(k, _, _)| *k == kind)
        .map(|(_, _, s)| s.iter().copied().filter(|h| !h.is_empty()).collect())
        .unwrap_or_default()
}

/// The request for one transcript, or one part of a long one. `tags_in_use`
/// are the tags on other notes, offered first so the same topic keeps one
/// name. `language` is the language you chose for the summary, by name;
/// None writes it in the conversation's own.
#[allow(clippy::too_many_arguments)]
pub fn summary_request(
    transcript: &str,
    json_hint: bool,
    tags_in_use: &[String],
    people: &[String],
    words: &[String],
    you: Option<&str>,
    kind: Option<&str>,
    language: Option<&str>,
) -> String {
    let language = language.map(str::trim).filter(|l| !l.is_empty());
    let mut request = String::from(
        "Summarise this transcript.\n\n\
         title: a short name for the conversation, three to six words, in sentence case, naming its main topic; no date, no quotes.\n\
         tags: one to three short topic tags, lowercase, one or two words each.\n\
         summary: one sentence of at most 25 words on what the conversation was about and where it landed.\n\
         people: the names of everyone who spoke in the conversation; leave out anyone the transcript doesn't name, and the labels You, Them and Speaker 2.\n\
         mentioned: the names of people who were talked about or addressed but never spoke; empty when there are none.\n\
         topics: two to five topics in the order they came up, each with a heading of two to six words, one to three sentences on what was said and concluded, and at: the time in square brackets of the line where it starts, copied from the transcript, such as 2:10.\n\
         decisions: only what was settled, each as a short title, a colon, then one sentence on what it means; leave out ideas, proposals and questions still open; empty when nothing was settled.\n\
         actions: tasks someone took on that are still to do, each with its owner (\"You\" for the person who recorded, a name when the transcript gives one, else \"Them\") and text as a short title, a colon, then exactly what to do. Give an offer (\"I can send the slides\") to the person who made it, and keep its condition as said (\"if the budget is approved\"); leave out tasks finished during the conversation.\n\
         details: one entry per topic or notable exchange, in order, each with a heading, three to six sentences on who said what (by name when known, with the numbers, names and reasons given), and at: the time in square brackets of the first line it draws on, copied from the transcript, such as 5:48.\n\
         Spell names, products and organisations the way the people list and the transcript's corrected lines do.\n",
    );
    request.push_str("kind: what kind of conversation this was, one of: ");
    let kinds: Vec<String> = MEETING_KINDS
        .iter()
        .map(|(id, what, _)| format!("{id} ({what})"))
        .collect();
    request.push_str(&kinds.join(", "));
    request.push_str(".\nsections: for the kind, these headings, each with two to five short points from the transcript; leave a heading out when nothing fits, and give none for other: ");
    let sections: Vec<String> = MEETING_KINDS
        .iter()
        .filter(|(_, _, s)| !s[0].is_empty())
        .map(|(id, _, s)| format!("{id}: {} and {}", s[0], s[1]))
        .collect();
    request.push_str(&sections.join("; "));
    request.push_str(".\n");
    if let Some(kind) = kind.and_then(meeting_kind) {
        let headings = kind_sections(kind);
        let sections = if headings.is_empty() {
            "no sections".to_string()
        } else {
            format!("the sections {}", headings.join(" and "))
        };
        request.push_str(&format!(
            "The person who recorded says this conversation is {kind}; answer with that kind and {sections}.\n"
        ));
    }
    if let Some(language) = language {
        request.push_str(&format!(
            "The person who recorded wants this summary in {language}. Write every field in {language}, whatever language the transcript is in: the title, tags, summary, topics, decisions, actions, details, and the sections' headings and points. Write people's names as they were spoken, and keep the owners \"You\" and \"Them\", the times and the kind as they are.\n"
        ));
    }
    if let Some(name) = you.map(str::trim).filter(|n| !n.is_empty()) {
        request.push_str(&format!(
            "The person who recorded is {name}; their lines say You. When someone speaks to or about {name}, they mean the person who recorded: tasks for {name} have the owner \"You\", and {name} isn't listed in people or mentioned.\n"
        ));
    }
    if !people.is_empty() {
        request.push_str("People invited to the meeting or seen in the call: ");
        request.push_str(&people.join(", "));
        request.push('\n');
    }
    if !words.is_empty() {
        request.push_str(
            "Names and terms this person uses, spelled right (the transcript may have them misheard; write them this way): ",
        );
        request.push_str(&words.join("; "));
        request.push('\n');
    }
    if !tags_in_use.is_empty() {
        match language {
            Some(language) => request.push_str(&format!(
                "Tags already in use, to pick from when one fits and is in {language}: "
            )),
            None => request.push_str("Tags already in use, to pick from when one fits: "),
        }
        request.push_str(&tags_in_use.join(", "));
        request.push('\n');
    }
    if json_hint {
        request.push_str(
            "\nAnswer exactly like this, with no other text:\n\
             {\"title\": \"…\", \"tags\": [\"…\"], \"summary\": \"…\", \"people\": [\"…\"], \"mentioned\": [\"…\"], \"topics\": [{\"heading\": \"…\", \"text\": \"…\", \"at\": \"2:10\"}], \"decisions\": [\"Title: …\"], \"actions\": [{\"owner\": \"You\", \"text\": \"Title: …\"}], \"details\": [{\"heading\": \"…\", \"text\": \"…\", \"at\": \"5:48\"}], \"kind\": \"team\", \"sections\": [{\"heading\": \"Still open\", \"points\": [\"…\"]}]}\n",
        );
    }
    request.push_str("\nTranscript:\n");
    request.push_str(transcript);
    request
}

/// The request that combines the summaries of a long transcript's parts.
pub fn combine_request(
    parts: &[NotesSummary],
    json_hint: bool,
    tags_in_use: &[String],
    words: &[String],
    you: Option<&str>,
    kind: Option<&str>,
    language: Option<&str>,
) -> String {
    let mut text = String::new();
    for (i, part) in parts.iter().enumerate() {
        text.push_str(&format!("Part {}: {}\n", i + 1, part.summary));
        for t in &part.outline.topics {
            match t.at_ms {
                Some(at) => text.push_str(&format!(
                    "Topic [{}]: {}: {}\n",
                    clock(at),
                    t.heading,
                    t.text
                )),
                None => text.push_str(&format!("Topic: {}: {}\n", t.heading, t.text)),
            }
        }
        for d in &part.decisions {
            text.push_str(&format!("Decision: {d}\n"));
        }
        for (owner, task) in &part.actions {
            text.push_str(&format!("Action ({owner}): {task}\n"));
        }
        for section in &part.outline.sections {
            for point in &section.points {
                text.push_str(&format!("{}: {point}\n", section.heading));
            }
        }
    }
    let people: Vec<String> = merge_people(parts.iter().map(|p| p.outline.people.as_slice()));
    summary_request(
        &text,
        json_hint,
        tags_in_use,
        &people,
        words,
        you,
        kind,
        language,
    )
    .replace(
        "Summarise this transcript.",
        "These are summaries of consecutive parts of one long conversation. Combine them into one summary, removing repeats; details may stay empty, since each part keeps its own.",
    )
}

pub use crate::learn_rules::same_person;

/// Whether a name is the person who recorded, by their name in Settings
/// (see `same_person`). False when that isn't set.
pub fn is_you(name: &str, your_name: &str) -> bool {
    !your_name.trim().is_empty() && same_person(name, your_name)
}

/// The people a note names, apart: who attended, who was invited but never
/// seen, and who was only talked about. You are in none of them.
#[derive(
    Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize, specta::Type,
)]
pub struct PeopleGroups {
    pub attended: Vec<String>,
    pub invited: Vec<String>,
    pub mentioned: Vec<String>,
}

impl PeopleGroups {
    pub fn is_empty(&self) -> bool {
        self.attended.is_empty() && self.invited.is_empty() && self.mentioned.is_empty()
    }
}

/// Sorts a note's names into `PeopleGroups`.
///
/// Attended: seen in the call, a voice given a name, or (in summaries that
/// ask apart) someone who spoke. Invited: on the calendar invite, never
/// seen. Mentioned: the rest the summary names. A note from before Legato
/// kept who it saw (`seen` None) counts everyone it knew of as attended,
/// and everyone else its summary named as mentioned.
///
/// One person under two spellings is listed once, under the fuller one.
pub fn people_groups(
    attendees: &[String],
    seen: Option<&[String]>,
    voices: &[String],
    outline: &NoteOutline,
    your_name: &str,
) -> PeopleGroups {
    let mut groups = PeopleGroups::default();
    let add = |group: usize, name: &String, groups: &mut PeopleGroups| {
        let name = name.trim();
        if name.is_empty() || is_line_label(name) || is_you(name, your_name) {
            return;
        }
        let lists = [
            &mut groups.attended,
            &mut groups.invited,
            &mut groups.mentioned,
        ];
        for list in lists {
            if let Some(known) = list.iter_mut().find(|n| same_person(n, name)) {
                let letters = |s: &str| s.chars().filter(|c| c.is_alphabetic()).count();
                if letters(name) > letters(known) && !name.contains('.') {
                    *known = name.to_string();
                }
                return;
            }
        }
        let list = match group {
            0 => &mut groups.attended,
            1 => &mut groups.invited,
            _ => &mut groups.mentioned,
        };
        list.push(name.to_string());
    };
    match seen {
        Some(seen) => seen.iter().for_each(|n| add(0, n, &mut groups)),
        None => attendees.iter().for_each(|n| add(0, n, &mut groups)),
    }
    voices.iter().for_each(|n| add(0, n, &mut groups));
    match &outline.mentioned {
        Some(mentioned) => {
            outline.people.iter().for_each(|n| add(0, n, &mut groups));
            if seen.is_some() {
                attendees.iter().for_each(|n| add(1, n, &mut groups));
            }
            mentioned.iter().for_each(|n| add(2, n, &mut groups));
        }
        None => {
            if seen.is_some() {
                attendees.iter().for_each(|n| add(1, n, &mut groups));
            }
            outline.people.iter().for_each(|n| add(2, n, &mut groups));
        }
    }
    groups
}

/// Each name once, in the order first seen.
pub fn merge_people<'a>(lists: impl Iterator<Item = &'a [String]>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for name in lists.flatten() {
        let name = name.trim();
        if !name.is_empty() && !out.iter().any(|n| n.eq_ignore_ascii_case(name)) {
            out.push(name.to_string());
        }
    }
    out
}

/// A transcript's label rather than a person's name: You, Them, Speaker 3,
/// or how the prompt asks the model to write Them.
pub fn is_line_label(name: &str) -> bool {
    let name = name.trim().to_lowercase();
    matches!(
        name.as_str(),
        "you" | "them" | "the other person" | "the others" | "other person"
    ) || name
        .strip_prefix("speaker ")
        .is_some_and(|n| n.trim().parse::<u32>().is_ok())
}

/// A time written like the transcript's ("5:48", "[1:02:03]") in ms.
pub fn parse_clock(text: &str) -> Option<i64> {
    let text = text
        .trim()
        .trim_matches(|c| c == '[' || c == ']' || c == '(' || c == ')');
    let parts: Vec<i64> = text
        .split(':')
        .map(|p| p.trim().parse::<i64>().ok().filter(|n| *n >= 0))
        .collect::<Option<_>>()?;
    let secs = match parts.as_slice() {
        [m, s] if *s < 60 => m * 60 + s,
        [h, m, s] if *m < 60 && *s < 60 => h * 3600 + m * 60 + s,
        _ => return None,
    };
    Some(secs * 1000)
}

pub fn summary_schema() -> serde_json::Value {
    serde_json::json!({
        "type": "object",
        "properties": {
            "title": { "type": "string" },
            "tags": { "type": "array", "items": { "type": "string" } },
            "summary": { "type": "string" },
            "people": { "type": "array", "items": { "type": "string" } },
            "mentioned": { "type": "array", "items": { "type": "string" } },
            "topics": {
                "type": "array",
                "items": {
                    "type": "object",
                    "properties": {
                        "heading": { "type": "string" },
                        "text": { "type": "string" },
                        "at": { "type": "string" }
                    },
                    "required": ["heading", "text", "at"],
                    "additionalProperties": false
                }
            },
            "decisions": { "type": "array", "items": { "type": "string" } },
            "actions": {
                "type": "array",
                "items": {
                    "type": "object",
                    "properties": {
                        "owner": { "type": "string" },
                        "text": { "type": "string" }
                    },
                    "required": ["owner", "text"],
                    "additionalProperties": false
                }
            },
            "details": {
                "type": "array",
                "items": {
                    "type": "object",
                    "properties": {
                        "heading": { "type": "string" },
                        "text": { "type": "string" },
                        "at": { "type": "string" }
                    },
                    "required": ["heading", "text", "at"],
                    "additionalProperties": false
                }
            },
            "kind": {
                "type": "string",
                "enum": MEETING_KINDS.iter().map(|(id, _, _)| *id).collect::<Vec<_>>()
            },
            "sections": {
                "type": "array",
                "items": {
                    "type": "object",
                    "properties": {
                        "heading": { "type": "string" },
                        "points": { "type": "array", "items": { "type": "string" } }
                    },
                    "required": ["heading", "points"],
                    "additionalProperties": false
                }
            }
        },
        "required": ["title", "tags", "summary", "people", "mentioned", "topics", "decisions", "actions", "details", "kind", "sections"],
        "additionalProperties": false
    })
}

/// What a summary found: a suggested title and tags, the overview,
/// decisions, (owner, task) pairs, and the longer parts in `outline`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NotesSummary {
    pub title: String,
    pub tags: Vec<String>,
    pub summary: String,
    pub decisions: Vec<String>,
    pub actions: Vec<(String, String)>,
    pub outline: NoteOutline,
}

/// A summary's longer parts: who took part, a short paragraph per topic,
/// and details tied to the moment in the recording they come from.
#[derive(
    Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize, specta::Type,
)]
pub struct NoteOutline {
    /// Who spoke, by name; in summaries written before `mentioned`, also
    /// anyone addressed by name.
    #[serde(default)]
    pub people: Vec<String>,
    /// Who was talked about or addressed but never spoke. None in summaries
    /// written before the two were asked for apart.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mentioned: Option<Vec<String>>,
    #[serde(default)]
    pub topics: Vec<OutlineTopic>,
    #[serde(default)]
    pub details: Vec<OutlineDetail>,
    /// What kind of conversation it was (`MEETING_KINDS`), from the model
    /// or from you.
    #[serde(default)]
    pub kind: Option<String>,
    /// You chose the kind, so the next summary keeps it.
    #[serde(default)]
    pub kind_by_you: bool,
    /// The kind's own sections, such as Blockers in a 1:1.
    #[serde(default)]
    pub sections: Vec<OutlineSection>,
    /// The title the summary suggested, so a later summary may replace it
    /// while the note still has it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// The tags a summary gave the note, so a summary in another language
    /// may replace them while the note still has just those. None in
    /// summaries written before, and when you had tagged the note first.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tags: Option<Vec<String>>,
}

/// Whether a note's tags are still the ones its summary gave it (`given`),
/// in any order: none you added or removed since.
pub fn tags_are_given(tags: &[String], given: Option<&[String]>) -> bool {
    let Some(given) = given else {
        return false;
    };
    !tags.is_empty()
        && tags.len() == given.len()
        && tags
            .iter()
            .all(|t| given.iter().any(|g| g.eq_ignore_ascii_case(t)))
}

#[derive(
    Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize, specta::Type,
)]
pub struct OutlineSection {
    pub heading: String,
    pub points: Vec<String>,
}

#[derive(
    Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize, specta::Type,
)]
pub struct OutlineTopic {
    pub heading: String,
    pub text: String,
    /// Where in the recording it starts, when the answer gave a time that
    /// fits. Summaries written before topics had times have none.
    #[serde(default)]
    pub at_ms: Option<i64>,
}

#[derive(
    Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize, specta::Type,
)]
pub struct OutlineDetail {
    pub heading: String,
    pub text: String,
    /// Where in the recording it starts, when the answer gave a time that
    /// fits.
    pub at_ms: Option<i64>,
}

impl NoteOutline {
    /// Drops times past the end of the recording: a topic or a detail never
    /// points at audio that isn't there.
    pub fn fit_to(&mut self, last_ms: i64) {
        let times = self
            .topics
            .iter_mut()
            .map(|t| &mut t.at_ms)
            .chain(self.details.iter_mut().map(|d| &mut d.at_ms));
        for at_ms in times {
            if at_ms.is_some_and(|at| at > last_ms) {
                *at_ms = None;
            }
        }
    }
}

/// "You" is the transcript's label for the person who recorded. Copied into
/// prose mid-sentence it read as a name ("and tasked You to"), so there it
/// becomes "you", as do "Your", "Yours" and "Yourself".
fn lower_you(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(i) = rest.find("You") {
        out.push_str(&rest[..i]);
        let after = &rest[i + 3..];
        let tail: String = after.chars().take_while(|c| c.is_alphabetic()).collect();
        let whole_word = matches!(tail.as_str(), "" | "r" | "rs" | "rself")
            && !out.ends_with(char::is_alphanumeric);
        // Mid-sentence: a space after a word or a comma, not after a full stop.
        let mid = out.ends_with(' ')
            && out
                .trim_end()
                .ends_with(|c: char| c.is_alphanumeric() || c == ',' || c == ';');
        out.push_str(if whole_word && mid { "you" } else { "You" });
        rest = after;
    }
    out.push_str(rest);
    out
}

/// Reads the model's JSON, also when it is wrapped in a code fence or text.
pub fn parse_summary(answer: &str) -> Option<NotesSummary> {
    let start = answer.find('{')?;
    let end = answer.rfind('}')?;
    let value: serde_json::Value = serde_json::from_str(answer.get(start..=end)?).ok()?;
    let summary = lower_you(value.get("summary")?.as_str()?.trim());
    let strings = |key: &str| -> Vec<String> {
        value
            .get(key)
            .and_then(|v| v.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|d| d.as_str())
                    .map(|d| d.trim().to_string())
                    .filter(|d| !d.is_empty())
                    .collect()
            })
            .unwrap_or_default()
    };
    let decisions: Vec<String> = strings("decisions").iter().map(|d| lower_you(d)).collect();
    let actions = value
        .get("actions")
        .and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|item| {
                    let text = item.get("text")?.as_str()?.trim();
                    let owner = item
                        .get("owner")
                        .and_then(|o| o.as_str())
                        .map(str::trim)
                        .filter(|o| !o.is_empty())
                        .unwrap_or("You");
                    (!text.is_empty()).then(|| (owner.to_string(), lower_you(text)))
                })
                .collect()
        })
        .unwrap_or_default();
    let title = value
        .get("title")
        .and_then(|t| t.as_str())
        .map(clean_title)
        .unwrap_or_default();
    let tags = clean_tags(&strings("tags"));
    let pairs = |key: &str| -> Vec<(String, String, Option<String>)> {
        value
            .get(key)
            .and_then(|v| v.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|item| {
                        let heading = item.get("heading")?.as_str()?.trim().to_string();
                        let text = lower_you(item.get("text")?.as_str()?.trim());
                        let at = item.get("at").and_then(|v| v.as_str()).map(str::to_string);
                        (!text.is_empty()).then_some((heading, text, at))
                    })
                    .collect()
            })
            .unwrap_or_default()
    };
    let outline = NoteOutline {
        people: merge_people(std::iter::once(strings("people").as_slice()))
            .into_iter()
            .filter(|name| !is_line_label(name))
            .collect(),
        mentioned: Some(
            merge_people(std::iter::once(strings("mentioned").as_slice()))
                .into_iter()
                .filter(|name| !is_line_label(name))
                .collect(),
        ),
        topics: pairs("topics")
            .into_iter()
            .map(|(heading, text, at)| OutlineTopic {
                heading,
                text,
                at_ms: at.as_deref().and_then(parse_clock),
            })
            .collect(),
        details: pairs("details")
            .into_iter()
            .map(|(heading, text, at)| OutlineDetail {
                heading,
                text,
                at_ms: at.as_deref().and_then(parse_clock),
            })
            .collect(),
        kind: value
            .get("kind")
            .and_then(|k| k.as_str())
            .and_then(meeting_kind)
            .map(str::to_string),
        kind_by_you: false,
        title: None,
        tags: None,
        sections: value
            .get("sections")
            .and_then(|v| v.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|item| {
                        let heading = item.get("heading")?.as_str()?.trim().to_string();
                        let points: Vec<String> = item
                            .get("points")?
                            .as_array()?
                            .iter()
                            .filter_map(|p| p.as_str())
                            .map(|p| lower_you(p.trim()))
                            .filter(|p| !p.is_empty())
                            .collect();
                        (!heading.is_empty() && !points.is_empty())
                            .then_some(OutlineSection { heading, points })
                    })
                    .collect()
            })
            .unwrap_or_default(),
    };
    (!summary.is_empty()).then_some(NotesSummary {
        title,
        tags,
        summary,
        decisions,
        actions,
        outline,
    })
}

/// The longest suggested title kept; longer ones are dropped, not cut.
const TITLE_MAX_CHARS: usize = 70;

/// A suggested title without quotes or a closing period, starting with a
/// capital, or empty when it is too long to be a title.
fn clean_title(title: &str) -> String {
    let t = title
        .trim()
        .trim_matches(|c: char| matches!(c, '"' | '\'' | '“' | '”' | '‘' | '’'))
        .trim_end_matches('.')
        .trim();
    if t.chars().count() > TITLE_MAX_CHARS || t.contains('\n') {
        return String::new();
    }
    // Asked for sentence case, models still answer "deploy current build
    // now". A first word with a capital inside (iPhone, macOS) is a name.
    let first = t.split_whitespace().next().unwrap_or_default();
    let mut chars = t.chars();
    match chars.next() {
        Some(c) if c.is_lowercase() && !first.chars().any(char::is_uppercase) => {
            c.to_uppercase().chain(chars).collect()
        }
        _ => t.to_string(),
    }
}

pub const TITLE_SYSTEM: &str = "You name a recorded conversation. Give it a short title of three to six words, in sentence case, that names its main topic so it can be told apart from other meetings: the project, decision or problem discussed, not \"Meeting\" or \"Discussion\". No date, no quotes, no closing period. Write in the conversation's language. Reply with the title only.";

/// How much of a transcript a title request reads when the note has no
/// summary: the opening usually says what the conversation is about.
const TITLE_TRANSCRIPT_CHARS: usize = 6000;

/// The request for a note's title: its summary, topics and decisions when
/// it has them, else the start of the transcript.
pub fn title_request(
    summary: &str,
    topics: &[String],
    decisions: &[String],
    people: &[String],
    lines: &[PromptLine],
) -> String {
    let mut request = String::new();
    let summary = summary.trim();
    if !summary.is_empty() {
        request.push_str(&format!("Summary: {summary}\n"));
        for topic in topics.iter().filter(|t| !t.trim().is_empty()) {
            request.push_str(&format!("Topic: {}\n", topic.trim()));
        }
        for d in decisions {
            request.push_str(&format!("Decision: {d}\n"));
        }
    } else {
        request.push_str("Transcript:\n");
        let mut used = 0;
        for l in lines {
            let line = format!("{}: {}\n", l.who, l.text.trim());
            used += line.len();
            if used > TITLE_TRANSCRIPT_CHARS {
                break;
            }
            request.push_str(&line);
        }
    }
    if !people.is_empty() {
        request.push_str(&format!("People: {}\n", people.join(", ")));
    }
    request
}

/// The title in an answer to [`title_request`], or None when the answer
/// isn't one: empty, a paragraph, or a stand-in such as "Meeting".
pub fn parse_title(answer: &str) -> Option<String> {
    let line = answer.lines().map(str::trim).find(|l| !l.is_empty())?;
    let line = line
        .strip_prefix("Title:")
        .or_else(|| line.strip_prefix("title:"))
        .unwrap_or(line)
        .trim()
        .trim_matches(|c: char| matches!(c, '*' | '#' | '`'))
        .trim();
    let title = clean_title(line);
    let plain = matches!(
        title.to_lowercase().as_str(),
        "meeting" | "discussion" | "conversation" | "call" | "untitled" | "notes"
    );
    Some(title).filter(|t| !t.is_empty() && !plain && !crate::calendar_rules::placeholder_title(t))
}

/// The longest tag kept.
const TAG_MAX_CHARS: usize = 24;

/// Suggested tags without a leading "#", repeats or ones too long, at most
/// [`TAG_MAX`].
fn clean_tags(tags: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for tag in tags {
        let tag = tag.trim().trim_start_matches('#').trim();
        if tag.is_empty() || tag.chars().count() > TAG_MAX_CHARS {
            continue;
        }
        if out.iter().any(|t| t.eq_ignore_ascii_case(tag)) {
            continue;
        }
        out.push(tag.to_string());
        if out.len() == TAG_MAX {
            break;
        }
    }
    out
}

/// Whether a note still has the name Legato gave it when it began, such as
/// "Meeting · Oct 22, 2:29 PM" or "Zoom call · Oct 22, 2:29 PM" from a
/// call's card, or "Voice memo · 20:00" from a phone on a 24-hour clock, so
/// a suggested title may replace it. So may "Busy", which a calendar that
/// hides its details gives every meeting. A title you typed, or a meeting's
/// name from your calendar, stays.
pub fn is_default_title(title: &str) -> bool {
    if crate::calendar_rules::placeholder_title(title) {
        return true;
    }
    let Some((kind, when)) = title.split_once(" · ") else {
        return false;
    };
    (matches!(kind, "Meeting" | "Voice memo") || kind.ends_with(" call"))
        && when.chars().any(|c| c.is_ascii_digit())
        && (when.ends_with(" AM") || when.ends_with(" PM") || ends_with_clock(when))
}

/// Whether text ends in a 24-hour time such as "9:05" or "20:00".
fn ends_with_clock(text: &str) -> bool {
    let last = text.rsplit(' ').next().unwrap_or_default();
    let Some((h, m)) = last.split_once(':') else {
        return false;
    };
    let digits = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_digit());
    digits(h) && digits(m) && h.len() <= 2 && m.len() == 2
}

/// The suggested tags written the way an existing tag is, so "Backend"
/// joins "backend" rather than starting a second one.
pub fn match_existing_tags(suggested: &[String], in_use: &[String]) -> Vec<String> {
    suggested
        .iter()
        .map(|tag| {
            in_use
                .iter()
                .find(|t| t.eq_ignore_ascii_case(tag))
                .cloned()
                .unwrap_or_else(|| tag.clone())
        })
        .collect()
}

pub const FIX_SYSTEM: &str = "You proofread a speech-to-text transcript of one conversation. Speech models mishear names, product names, jargon and acronyms, writing words that sound alike, such as \"cube cuddle\" for \"kubectl\". Find the words that are clearly misheard, judging from the rest of the conversation, its title and the person's own word list, and give the word that was meant. Words in that list are spelled exactly as listed: a person, project, organisation or term from it is never turned into a similar ordinary word, and a misheard form listed for a word is that word wherever the sentence is about it. Fix only misheard words: never rephrase, fix grammar or style, change punctuation, or translate. When unsure, leave the word alone. Answer with JSON only.";

/// At most this many fixes are suggested for one note.
pub const FIX_MAX: usize = 40;

/// The transcript numbered line by line, in parts of about `PART_WORDS`
/// words; the numbers run on across parts.
pub fn numbered_parts(lines: &[PromptLine<'_>]) -> Vec<String> {
    let mut parts = Vec::new();
    let mut part = String::new();
    let mut words = 0;
    for (i, line) in lines.iter().enumerate() {
        let n = word_count(line.text);
        if words > 0 && words + n > PART_WORDS {
            parts.push(std::mem::take(&mut part));
            words = 0;
        }
        part.push_str(&format!("{} {}: {}\n", i + 1, line.who, line.text));
        words += n;
    }
    if !part.is_empty() {
        parts.push(part);
    }
    parts
}

/// A Dictionary word for a note's AI requests: what it is and how it gets
/// misheard, as in "AIPS (a project name; misheard as IPS, IPES)".
pub fn describe_word(text: &str, kind: Option<&str>, heard: &[String]) -> String {
    let mut about: Vec<String> = Vec::new();
    if let Some(kind) = kind {
        about.push(kind.to_string());
    }
    if !heard.is_empty() {
        about.push(format!("misheard as {}", heard.join(", ")));
    }
    if about.is_empty() {
        text.to_string()
    } else {
        format!("{text} ({})", about.join("; "))
    }
}

/// The request for misheard words in one numbered part.
pub fn fix_request(part: &str, title: &str, words: &[String], json_hint: bool) -> String {
    let mut request = format!("Title: {title}\n");
    if !words.is_empty() {
        request.push_str(&format!(
            "Words this person uses, spelled right: {}\n",
            words.join("; ")
        ));
    }
    request.push_str(
        "\nList the misheard words. line: the line's number. heard: the words exactly as that line has them. word: what was meant. An empty list when nothing is misheard.\n",
    );
    if json_hint {
        request.push_str(
            "\nAnswer exactly like this, with no other text:\n\
             {\"fixes\": [{\"line\": 12, \"heard\": \"…\", \"word\": \"…\"}]}\n",
        );
    }
    request.push_str("\nTranscript, one numbered line per row:\n");
    request.push_str(part);
    request
}

pub fn fix_schema() -> serde_json::Value {
    serde_json::json!({
        "type": "object",
        "properties": {
            "fixes": {
                "type": "array",
                "items": {
                    "type": "object",
                    "properties": {
                        "line": { "type": "integer" },
                        "heard": { "type": "string" },
                        "word": { "type": "string" }
                    },
                    "required": ["line", "heard", "word"],
                    "additionalProperties": false
                }
            }
        },
        "required": ["fixes"],
        "additionalProperties": false
    })
}

/// A misheard word the model found: the line's index, what it says, and
/// what was meant.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LineFix {
    pub index: usize,
    pub heard: String,
    pub word: String,
}

/// The fixes in the model's answer that hold up: the line exists and has
/// the heard words, whole, and the word differs. `texts` are the lines in
/// the order they were numbered.
pub fn parse_fixes(answer: &str, texts: &[&str]) -> Vec<LineFix> {
    let (Some(start), Some(end)) = (answer.find('{'), answer.rfind('}')) else {
        return Vec::new();
    };
    let Some(value) = answer
        .get(start..=end)
        .and_then(|json| serde_json::from_str::<serde_json::Value>(json).ok())
    else {
        return Vec::new();
    };
    let Some(items) = value.get("fixes").and_then(|f| f.as_array()) else {
        return Vec::new();
    };
    let mut fixes: Vec<LineFix> = Vec::new();
    for item in items {
        let Some(line) = item.get("line").and_then(|l| l.as_u64()) else {
            continue;
        };
        let text = |key: &str| {
            item.get(key)
                .and_then(|v| v.as_str())
                .map(|v| v.trim().to_string())
                .unwrap_or_default()
        };
        let (heard, word) = (text("heard"), text("word"));
        let Some(index) = (line as usize).checked_sub(1).filter(|&i| i < texts.len()) else {
            continue;
        };
        if heard.is_empty()
            || word.is_empty()
            || heard == word
            || word_count(&heard) > 4
            || word_count(&word) > 6
            || replace_words(texts[index], &heard, &word).is_none()
            || fixes
                .iter()
                .any(|f| f.index == index && f.heard.eq_ignore_ascii_case(&heard))
        {
            continue;
        }
        fixes.push(LineFix { index, heard, word });
        if fixes.len() == FIX_MAX {
            break;
        }
    }
    fixes
}

pub const FOLLOW_UP_SYSTEM: &str = "You write a short follow-up email after a meeting, for the person who recorded it to send to the others. Use only the notes given. Plain text, no subject line, no markdown: a one-line greeting, two or three sentences on what was discussed, then what was agreed and who does what, one per line starting with a dash, and a one-line sign-off with the sender's name when it is given, else without a name. Write in the notes' language.";

/// The request for a follow-up email from a note's summary.
pub fn follow_up_request(
    title: &str,
    summary: &NotesSummary,
    my_notes: &str,
    your_name: Option<&str>,
) -> String {
    let mut request = format!("Meeting: {title}\n\nSummary: {}\n", summary.summary);
    for d in &summary.decisions {
        request.push_str(&format!("Decision: {d}\n"));
    }
    for (owner, task) in &summary.actions {
        request.push_str(&format!("Action ({owner}): {task}\n"));
    }
    let mine = my_notes.trim();
    if !mine.is_empty() {
        request.push_str(&format!("\nTheir own notes:\n{mine}\n"));
    }
    if let Some(name) = your_name.map(str::trim).filter(|n| !n.is_empty()) {
        request.push_str(&format!("\nSender: {name}\n"));
    }
    request
}

pub const ASK_SYSTEM: &str = "You answer questions about one recorded conversation, using only its transcript. Lines marked You are the person asking; every other line is someone else, marked Them or with their name or a speaker number. Them is a label, not a name: call that person \"the other person\", never Them. After each statement, put the time of the line it comes from in square brackets, like [12:04]. If the transcript doesn't answer the question, say so in one sentence. Answer in two to four sentences, in the question's language, as plain text.";

const STOPWORDS: &[&str] = &[
    "a", "an", "and", "are", "about", "did", "do", "does", "for", "from", "has", "have", "how",
    "i", "in", "is", "it", "me", "my", "of", "on", "or", "so", "that", "the", "their", "them",
    "they", "this", "to", "was", "we", "were", "what", "when", "where", "which", "who", "why",
    "will", "with", "you",
];

fn keywords(text: &str) -> Vec<String> {
    text.split(|c: char| !c.is_alphanumeric())
        .map(|w| w.to_lowercase())
        .filter(|w| w.chars().count() > 2 && !STOPWORDS.contains(&w.as_str()))
        .collect()
}

/// The transcript Ask reads: all of it when it's short, else the lines
/// that share words with the question and the lines around them, in order.
pub fn ask_transcript(lines: &[PromptLine<'_>], question: &str) -> String {
    let render = |keep: &[bool]| -> String {
        let mut out = String::new();
        let mut gap = false;
        for (line, &k) in lines.iter().zip(keep) {
            if k {
                if gap && !out.is_empty() {
                    out.push_str("…\n");
                }
                out.push_str(&format_line(line));
                out.push('\n');
                gap = false;
            } else {
                gap = true;
            }
        }
        out
    };
    if transcript_words(lines) <= ASK_WORDS {
        return render(&vec![true; lines.len()]);
    }
    let wanted = keywords(question);
    let mut scored: Vec<(usize, usize)> = lines
        .iter()
        .enumerate()
        .map(|(i, l)| {
            let words = keywords(l.text);
            (i, wanted.iter().filter(|w| words.contains(w)).count())
        })
        .filter(|&(_, score)| score > 0)
        .collect();
    scored.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    let mut keep = vec![false; lines.len()];
    let mut words = 0;
    for (i, _) in scored {
        let from = i.saturating_sub(2);
        let to = (i + 2).min(lines.len() - 1);
        for (j, k) in keep.iter_mut().enumerate().take(to + 1).skip(from) {
            if !*k {
                *k = true;
                words += word_count(lines[j].text);
            }
        }
        if words >= ASK_WORDS {
            break;
        }
    }
    // No line matched: the start of the conversation, where it's set up.
    if words == 0 {
        for (j, k) in keep.iter_mut().enumerate() {
            if words >= ASK_WORDS {
                break;
            }
            *k = true;
            words += word_count(lines[j].text);
        }
    }
    render(&keep)
}

const MONTHS: [&str; 25] = [
    "jan",
    "feb",
    "mar",
    "apr",
    "may",
    "jun",
    "jul",
    "aug",
    "sep",
    "sept",
    "oct",
    "nov",
    "dec",
    "january",
    "february",
    "march",
    "april",
    "june",
    "july",
    "august",
    "september",
    "october",
    "november",
    "december",
    "week",
];

/// A meeting's title as a series: lower case, without dates, numbers and
/// month names, so "Standup 26 Oct" and "Standup" are one meeting.
pub fn series_title(title: &str) -> String {
    title
        .split(|c: char| !c.is_alphanumeric())
        .map(str::to_lowercase)
        .filter(|w| {
            !w.is_empty() && !w.chars().any(|c| c.is_ascii_digit()) && !MONTHS.contains(&w.as_str())
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Whether a note is an earlier one of the meeting on the calendar: the
/// same title as a series, or mostly the same people (at least two, and
/// more than half of the larger list).
pub fn same_meeting(
    title: &str,
    people: &[String],
    note_title: &str,
    attendees: &[String],
) -> bool {
    let series = series_title(title);
    if !series.is_empty() && series == series_title(note_title) {
        return true;
    }
    let shared = people
        .iter()
        .filter(|p| {
            attendees
                .iter()
                .any(|a| a.trim().eq_ignore_ascii_case(p.trim()))
        })
        .count();
    shared >= 2 && shared * 2 > people.len().max(attendees.len())
}

/// The first sentence of a summary, cut at a word to about `max`
/// characters, for the meeting card's last time.
pub fn first_sentence(text: &str, max: usize) -> String {
    let text = text.trim();
    let end = text
        .char_indices()
        .find(|&(i, c)| {
            matches!(c, '.' | '!' | '?')
                && text[i + c.len_utf8()..]
                    .chars()
                    .next()
                    .is_none_or(char::is_whitespace)
        })
        .map(|(i, c)| i + c.len_utf8())
        .unwrap_or(text.len());
    let sentence = &text[..end];
    if sentence.chars().count() <= max {
        return sentence.to_string();
    }
    let cut: String = sentence.chars().take(max).collect();
    let cut = cut.rsplit_once(' ').map_or(cut.as_str(), |(head, _)| head);
    format!("{}…", cut.trim_end_matches([',', ';', ':']))
}

/// Ask across notes reads at most this many words of notes.
pub const ASK_ALL_WORDS: usize = 6_000;

pub const ASK_ALL_SYSTEM: &str = "You answer questions about someone's recorded meetings and voice memos, using only the notes given. Each note starts with a line like [note 12] Title, then when it was recorded. Next steps owned by You belong to the person asking. After each statement, put the note it comes from in square brackets, like [note 12]. If the notes don't answer the question, say so in one sentence. Answer in two to five sentences, or a short list when the question asks for one, in the question's language, as plain text.";

/// One note as Ask across notes reads it: its summary, decisions and next
/// steps, already written out.
pub struct NoteDigest<'a> {
    pub id: i64,
    pub title: &'a str,
    /// When it was recorded, in words.
    pub when: String,
    pub body: String,
}

/// A note's summary, sections, decisions and next steps as plain lines.
/// `actions` are (owner, text, done).
pub fn digest_body(
    summary: &str,
    sections: &[(String, Vec<String>)],
    decisions: &[String],
    actions: &[(&str, &str, bool)],
) -> String {
    let mut out = summary.trim().to_string();
    for (heading, points) in sections {
        if !points.is_empty() {
            out.push_str(&format!("\n{heading}: {}", points.join("; ")));
        }
    }
    if !decisions.is_empty() {
        out.push_str(&format!("\nDecided: {}", decisions.join("; ")));
    }
    for (owner, text, done) in actions {
        let state = if *done { "done" } else { "open" };
        out.push_str(&format!("\nNext step ({owner}, {state}): {text}"));
    }
    out
}

/// The request for Ask across notes. `digests` come newest first; notes
/// that share words with the question go in first, then the newest, until
/// the word budget is spent, and they're written out newest first.
pub fn ask_all_request(digests: &[NoteDigest<'_>], question: &str, today: &str) -> String {
    let wanted = keywords(question);
    let mut order: Vec<(usize, usize)> = digests
        .iter()
        .enumerate()
        .map(|(i, d)| {
            let words = keywords(&format!("{} {}", d.title, d.body));
            (i, wanted.iter().filter(|w| words.contains(w)).count())
        })
        .collect();
    // Most matches first; among equals, the newer note.
    order.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    let mut keep = vec![false; digests.len()];
    let mut words = 0;
    for (i, _) in order {
        let size = word_count(digests[i].title) + word_count(&digests[i].body);
        if words > 0 && words + size > ASK_ALL_WORDS {
            continue;
        }
        keep[i] = true;
        words += size;
    }
    let mut out = format!("Today is {today}.\nNotes:\n");
    for (d, _) in digests.iter().zip(&keep).filter(|(_, &k)| k) {
        out.push_str(&format!(
            "[note {}] {}\nRecorded {}\n{}\n\n",
            d.id, d.title, d.when, d.body
        ));
    }
    out.push_str(&format!("Question: {}", question.trim()));
    out
}

/// What did I miss? looks back this far from the newest line.
pub const MISSED_MS: i64 = 5 * 60_000;

/// The question What did I miss? asks about the last few minutes.
pub const MISSED_QUESTION: &str = "What did I miss? Recap these last minutes for someone who looked away: what was said, anything decided, and anything asked of You.";

/// The lines of the last `window_ms`, counted back from the newest line.
pub fn recent_lines<'a, 'b>(lines: &'b [PromptLine<'a>], window_ms: i64) -> &'b [PromptLine<'a>] {
    let Some(last) = lines.last() else {
        return lines;
    };
    let from = last.at_ms - window_ms;
    let start = lines.iter().position(|l| l.at_ms >= from).unwrap_or(0);
    &lines[start..]
}

pub fn ask_request(transcript: &str, question: &str) -> String {
    format!("Transcript:\n{transcript}\nQuestion: {}", question.trim())
}

/// The file name a note's Word copy gets in its folder, before any
/// " (2)": the day it was recorded first, so the folder sorts by date, then
/// the title with what Windows refuses in a file name taken out.
pub fn copy_name(title: &str, date: &str) -> String {
    let mut clean: String = title
        .chars()
        .map(|c| match c {
            '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => ' ',
            c if c.is_control() => ' ',
            c => c,
        })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if clean.chars().count() > 80 {
        clean = clean.chars().take(80).collect();
    }
    // Windows drops trailing dots and spaces, so "Plan." and "Plan" collide.
    let clean = clean.trim_end_matches(['.', ' ']);
    let title = if clean.is_empty() { "Note" } else { clean };
    format!("{date} {title}")
}

/// `base` as a .docx name no one else has: "base.docx", then "base (2).docx"
/// and so on. `taken` says whether a name (any case) is already used.
pub fn unique_docx(base: &str, taken: impl Fn(&str) -> bool) -> String {
    let mut n = 1;
    loop {
        let name = if n == 1 {
            format!("{base}.docx")
        } else {
            format!("{base} ({n}).docx")
        };
        if !taken(&name) {
            return name;
        }
        n += 1;
    }
}

/// A word and when it was said: (word, start, end), in milliseconds.
pub type TimedWord = (String, i64, i64);

/// Past this many old words times new ones, a line isn't compared word by
/// word; its words are spread across it instead. Lines are 15 s at most,
/// so only text pasted into a line gets near it.
const ALIGN_MAX_CELLS: usize = 250_000;

/// When each word of `new_text` was said, from an earlier text of the same
/// line and its word times: what the model heard, or the line before a
/// correction. A word that matches keeps its time. Words put in place of
/// others share those words' time, split by length. A word only added
/// fits in the gap between its neighbours. With no times at all, the words
/// are spread across the line by length. One pair per whitespace-separated
/// word of `new_text`, in the same units as the times given.
pub fn align_words(
    old: &[TimedWord],
    new_text: &str,
    line_start: i64,
    line_end: i64,
) -> Vec<(i64, i64)> {
    let new: Vec<&str> = new_text.split_whitespace().collect();
    if new.is_empty() {
        return Vec::new();
    }
    let line_end = line_end.max(line_start);
    // One old entry can hold several words (a model's "New York").
    let old: Vec<(&str, i64, i64)> = old
        .iter()
        .flat_map(|(text, start, end)| {
            let parts: Vec<&str> = text.split_whitespace().collect();
            let times = split_span(&parts, *start, (*end).max(*start));
            parts
                .into_iter()
                .zip(times)
                .map(|(w, (s, e))| (w, s, e))
                .collect::<Vec<_>>()
        })
        .collect();
    if old.is_empty() || old.len() * new.len() > ALIGN_MAX_CELLS {
        return split_span(&new, line_start, line_end);
    }
    let a: Vec<String> = old.iter().map(|w| align_key(w.0)).collect();
    let b: Vec<String> = new.iter().map(|w| align_key(w)).collect();
    let mut out = vec![(line_start, line_start); new.len()];
    // The next old and new word not yet placed, and where the last placed
    // word ended.
    let (mut oi, mut ni, mut last_end) = (0, 0, line_start);
    let end_mark = (old.len(), new.len());
    for (i, j) in common_words(&a, &b).into_iter().chain([end_mark]) {
        // new[ni..j] took the place of old[oi..i].
        let next_start = old.get(i).map_or(line_end, |w| w.1).max(last_end);
        if ni < j {
            let (start, end) = if oi < i {
                (old[oi].1, old[i - 1].2.max(old[oi].1))
            } else {
                (last_end, next_start)
            };
            for (k, time) in split_span(&new[ni..j], start, end).into_iter().enumerate() {
                out[ni + k] = time;
            }
        }
        if oi < i {
            last_end = last_end.max(old[i - 1].2);
        }
        if let Some(&(_, start, end)) = old.get(i) {
            out[j] = (start, end.max(start));
            last_end = last_end.max(end);
        }
        (oi, ni) = (i + 1, j + 1);
    }
    out
}

/// Word times for a line's new text from its old text and times; None when
/// the old line had no times, or not one pair per word.
pub fn realign_words(
    old_text: &str,
    old_ms: Option<&[(i64, i64)]>,
    new_text: &str,
    line_start: i64,
    line_end: i64,
) -> Option<Vec<(i64, i64)>> {
    let old = timed_words(old_text, old_ms?)?;
    Some(align_words(&old, new_text, line_start, line_end))
}

/// A line's words with their times, when there is one pair per word.
pub fn timed_words(text: &str, ms: &[(i64, i64)]) -> Option<Vec<TimedWord>> {
    let words: Vec<&str> = text.split_whitespace().collect();
    (words.len() == ms.len()).then(|| {
        words
            .into_iter()
            .zip(ms)
            .map(|(w, &(s, e))| (w.to_string(), s, e))
            .collect()
    })
}

/// A word as compared: lowercase letters and digits only, so "Hello," and
/// "hello" match. A word of punctuation alone compares as itself.
fn align_key(word: &str) -> String {
    let key: String = word
        .chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect();
    if key.is_empty() {
        word.to_lowercase()
    } else {
        key
    }
}

/// The longest run of words `a` and `b` share in order, as index pairs.
fn common_words(a: &[String], b: &[String]) -> Vec<(usize, usize)> {
    let (n, m) = (a.len(), b.len());
    // dp[i * (m + 1) + j]: how many words a[i..] and b[j..] share.
    let mut dp = vec![0u32; (n + 1) * (m + 1)];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            dp[i * (m + 1) + j] = if a[i] == b[j] {
                dp[(i + 1) * (m + 1) + j + 1] + 1
            } else {
                dp[(i + 1) * (m + 1) + j].max(dp[i * (m + 1) + j + 1])
            };
        }
    }
    let (mut i, mut j, mut pairs) = (0, 0, Vec::new());
    while i < n && j < m {
        if a[i] == b[j] {
            pairs.push((i, j));
            i += 1;
            j += 1;
        } else if dp[(i + 1) * (m + 1) + j] >= dp[i * (m + 1) + j + 1] {
            i += 1;
        } else {
            j += 1;
        }
    }
    pairs
}

/// `start..end` shared among `words` by their length in characters.
fn split_span(words: &[&str], start: i64, end: i64) -> Vec<(i64, i64)> {
    let end = end.max(start);
    let weights: Vec<i64> = words
        .iter()
        .map(|w| w.chars().count().max(1) as i64)
        .collect();
    let total: i64 = weights.iter().sum::<i64>().max(1);
    let mut done = 0;
    weights
        .iter()
        .map(|w| {
            let from = start + (end - start) * done / total;
            done += w;
            (from, start + (end - start) * done / total)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    #[test]
    fn you_label_is_lowercase_mid_sentence() {
        assert_eq!(
            lower_you(
                "You demoed it and the team tasked You to fix Your build. You agreed, as Yourself."
            ),
            "You demoed it and the team tasked you to fix your build. You agreed, as yourself."
        );
        assert_eq!(
            lower_you("Ask Youssef, then YouTube."),
            "Ask Youssef, then YouTube."
        );
        assert_eq!(lower_you("Thank You"), "Thank you");
    }
    use super::*;

    #[test]
    fn a_failed_summary_is_tried_again_four_times_further_apart() {
        let waits: Vec<u64> = (1..=5)
            .filter_map(summary_retry_after)
            .map(|d| d.as_secs() / 60)
            .collect();
        assert_eq!(waits, vec![2, 5, 15, 30]);
        assert_eq!(summary_retry_after(0), None);
        assert!(summary_error_passes("unreachable"));
        assert!(summary_error_passes("rate_limited"));
        assert!(!summary_error_passes("rejected"));
        assert!(!summary_error_passes("short"));
        assert!(summary_error_needs_ai("rejected"));
        assert!(summary_error_needs_ai("none"));
        assert!(!summary_error_needs_ai("short"));
        assert!(!summary_error_needs_ai("unreachable"));
    }

    const FRAME: usize = 512;

    fn run(pattern: &[(bool, usize)]) -> Vec<Utterance> {
        let mut seg = Segmenter::new();
        let mut out = Vec::new();
        for &(speech, frames) in pattern {
            for _ in 0..frames {
                if let Some(u) = seg.push(&[0.1; FRAME], speech) {
                    out.push(u);
                }
            }
        }
        out.extend(seg.finish());
        out
    }

    fn frames(ms: usize) -> usize {
        ms * RATE / 1000 / FRAME
    }

    #[test]
    fn a_pause_ends_a_line() {
        let lines = run(&[
            (false, frames(1000)),
            (true, frames(2000)),
            (false, frames(1000)),
            (true, frames(1500)),
        ]);
        assert_eq!(lines.len(), 2);
        // The pre-roll reaches back before the first speech.
        assert!(lines[0].start_ms() < 1000 && lines[0].start_ms() >= 650);
        assert!(lines[1].start_ms() > lines[0].end_ms() - 300);
    }

    #[test]
    fn short_pauses_stay_inside_a_line() {
        let lines = run(&[
            (true, frames(1500)),
            (false, frames(300)),
            (true, frames(1500)),
        ]);
        assert_eq!(lines.len(), 1);
    }

    #[test]
    fn long_lines_end_at_the_next_short_pause_or_are_cut() {
        let lines = run(&[
            (true, frames(9_000)),
            (false, frames(250)),
            (true, frames(500)),
        ]);
        assert_eq!(lines.len(), 2);
        assert!(lines[0].end_ms() >= 9_000 && lines[0].end_ms() < 9_500);
        let lines = run(&[(true, frames(65_000))]);
        assert_eq!(lines.len(), 5);
        assert!(lines.iter().all(|l| l.samples.len() <= MAX_LINE + FRAME));
    }

    #[test]
    fn the_open_line_grows_until_it_ends() {
        let mut seg = Segmenter::new();
        assert!(seg.open_line().is_none());
        for _ in 0..frames(1000) {
            seg.push(&[0.1; FRAME], true);
        }
        let (start, audio) = seg.open_line().unwrap();
        assert_eq!(start, 0);
        assert_eq!(audio.len(), frames(1000) * FRAME);
        for _ in 0..frames(800) {
            seg.push(&[0.0; FRAME], false);
        }
        assert!(seg.open_line().is_none());
    }

    #[test]
    fn clicks_are_dropped() {
        assert!(run(&[(false, 20), (true, 3), (false, 40)]).is_empty());
    }

    #[test]
    fn echoes_are_close_in_time_and_mostly_the_same_words() {
        let them = (
            "Netbird routes are up. Only the second instance is left.",
            11_000,
            15_000,
        );
        assert!(is_echo(
            (
                "Netbird routes are up, only the second instance left",
                11_400,
                15_200
            ),
            them
        ));
        assert!(!is_echo(
            (
                "Netbird routes are up, only the second instance left",
                19_000,
                22_000
            ),
            them
        ));
        assert!(!is_echo(
            ("Then let's consolidate both on the ARM box", 15_500, 18_000),
            them
        ));
        assert!(!is_echo(("Up.", 11_000, 11_500), them));
    }

    #[test]
    fn levels_and_mixing() {
        assert_eq!(level(&[]), 0.0);
        assert!(level(&[0.5; 100]) > 0.8);
        assert!(level(&[0.0005; 100]) < 0.1);
        assert_eq!(mix(&[30_000, 1], &[10_000]), vec![i16::MAX, 1]);
    }

    fn lines(texts: &[(i64, bool, &'static str)]) -> Vec<PromptLine<'static>> {
        texts
            .iter()
            .map(|&(at_ms, you, text)| PromptLine {
                at_ms,
                who: if you { "You" } else { "Them" },
                text,
            })
            .collect()
    }

    #[test]
    fn transcripts_split_between_lines() {
        let long = "word ".repeat(1_500);
        let long: &'static str = Box::leak(long.into_boxed_str());
        let parts = transcript_parts(&lines(&[
            (0, true, long),
            (1_000, false, long),
            (2_000, true, "Thanks."),
        ]));
        assert_eq!(parts.len(), 2);
        assert!(parts[0].starts_with("[0:00] You: "));
        assert!(parts[1].ends_with("[0:02] You: Thanks.\n"));
    }

    #[test]
    fn summaries_parse_from_fenced_or_plain_json() {
        let fenced = "```json\n{\"summary\": \"Dokploy moves.\", \"decisions\": [\"ARM box\", \"\"], \"actions\": [{\"owner\": \"Samir\", \"text\": \"Move it\"}, {\"text\": \"Send the doc\"}]}\n```";
        let s = parse_summary(fenced).unwrap();
        assert_eq!(s.decisions, vec!["ARM box"]);
        assert_eq!(
            s.actions[1],
            ("You".to_string(), "Send the doc".to_string())
        );
        assert!(parse_summary("I can't help with that.").is_none());
        assert!(parse_summary("{\"summary\": \"\"}").is_none());
    }

    #[test]
    fn one_person_under_two_spellings_is_one_person() {
        let me = "Abhash Chakraborty";
        for name in [
            "Abhash",
            "abhash chakraborty",
            "A. Chakraborty",
            "a.chakraborty",
            "A.chkraborty",
            "achakraborty",
            "abhash.chakraborty@example.com",
            "Abhash C",
        ] {
            assert!(same_person(name, me), "{name}");
            assert!(is_you(name, me), "{name}");
        }
        for name in [
            "Abhash Kumar",
            "Avash",
            "Priya Shah",
            "B. Chakraborty",
            "Ash",
        ] {
            assert!(!same_person(name, me), "{name}");
        }
        assert!(same_person("Priya", "Priya Shah"));
        assert!(!same_person("Priya Shah", "Priya Patel"));
        assert!(!is_you("Abhash", ""));
    }

    #[test]
    fn people_split_into_attended_invited_and_mentioned() {
        let names = |n: &[&str]| n.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let outline = NoteOutline {
            people: names(&["Sahil", "Abhash"]),
            mentioned: Some(names(&["Simon", "Robert", "Ivan"])),
            ..Default::default()
        };
        let groups = people_groups(
            &names(&["a.chakraborty", "Priya Shah", "Sahil Rao", "Mara Lind"]),
            Some(&names(&["Abhash Chakraborty", "Priya Shah", "P. Shah"])),
            &names(&["Mara"]),
            &outline,
            "Abhash Chakraborty",
        );
        // The invite's full names replace the shorter ones seen or heard.
        assert_eq!(
            groups.attended,
            names(&["Priya Shah", "Mara Lind", "Sahil Rao"])
        );
        assert!(groups.invited.is_empty());
        assert_eq!(groups.mentioned, names(&["Simon", "Robert", "Ivan"]));

        // A note from before: what it knew attended, the summary's other
        // names were mentioned.
        let old = NoteOutline {
            people: names(&["Priya", "Simon"]),
            ..Default::default()
        };
        let groups = people_groups(&names(&["Priya Shah"]), None, &[], &old, "Abhash");
        assert_eq!(groups.attended, names(&["Priya Shah"]));
        assert_eq!(groups.mentioned, names(&["Simon"]));
        assert!(groups.invited.is_empty());

        // Invited but never seen.
        let groups = people_groups(&names(&["Jo Park"]), Some(&[]), &[], &old, "");
        assert_eq!(groups.invited, names(&["Jo Park"]));
    }

    #[test]
    fn summaries_bring_topics_people_and_timed_details() {
        let answer = r#"{"summary": "Repos and a test plan.", "people": ["You", "Sahil", "sahil", "Them", "Abhash", "Speaker 3"],
            "topics": [{"heading": "GIS app", "text": "A map of 3.3 million buildings.", "at": "2:10"}, {"heading": "", "text": ""}],
            "details": [{"heading": "Cloudflare workers", "text": "They switch them.", "at": "[5:48]"},
                        {"heading": "Late", "text": "Past the end.", "at": "1:02:03"},
                        {"heading": "No time", "text": "Fine.", "at": "soon"}]}"#;
        let mut s = parse_summary(answer).unwrap();
        assert_eq!(s.outline.people, vec!["Sahil", "Abhash"]);
        assert_eq!(s.outline.topics.len(), 1);
        assert_eq!(s.outline.topics[0].at_ms, Some(130_000));
        assert_eq!(s.outline.details[0].at_ms, Some(348_000));
        assert_eq!(s.outline.details[1].at_ms, Some(3_723_000));
        assert_eq!(s.outline.details[2].at_ms, None);
        s.outline.fit_to(1_200_000);
        assert_eq!(s.outline.details[1].at_ms, None);
        assert_eq!(s.outline.details[0].at_ms, Some(348_000));
    }

    #[test]
    fn clocks_read_like_the_transcript_writes_them() {
        assert_eq!(parse_clock("0:54"), Some(54_000));
        assert_eq!(parse_clock("00:00:54"), Some(54_000));
        assert_eq!(parse_clock("(12:07)"), Some(727_000));
        assert_eq!(parse_clock("5:75"), None);
        assert_eq!(parse_clock("five"), None);
    }

    #[test]
    fn summaries_bring_a_title_and_tags() {
        let answer = r##"{"title": "\"AIPS backend not working.\"", "tags": ["#backend", "Backend", "deployment", "a tag far too long to be a tag at all", "api", "extra"], "summary": "The server is slow.", "decisions": [], "actions": []}"##;
        let s = parse_summary(answer).unwrap();
        assert_eq!(s.title, "AIPS backend not working");
        assert_eq!(s.tags, vec!["backend", "deployment", "api"]);
        // An answer without them still parses.
        let s = parse_summary("{\"summary\": \"Short.\"}").unwrap();
        assert!(s.title.is_empty() && s.tags.is_empty());
        // A paragraph is not a title.
        let long = format!(
            "{{\"title\": \"{}\", \"summary\": \"x\"}}",
            "word ".repeat(20)
        );
        assert!(parse_summary(&long).unwrap().title.is_empty());
        // Sentence case even when the model forgets, but names stay as written.
        let title = |t: &str| {
            parse_summary(&format!("{{\"title\": \"{t}\", \"summary\": \"x\"}}"))
                .unwrap()
                .title
        };
        assert_eq!(
            title("deploy current build now"),
            "Deploy current build now"
        );
        assert_eq!(title("iPhone setup for Robert"), "iPhone setup for Robert");
        assert_eq!(title("macOS build"), "macOS build");
        assert_eq!(title("éclair pricing"), "Éclair pricing");
    }

    #[test]
    fn only_default_titles_are_replaced() {
        assert!(is_default_title("Meeting · Oct 22, 2:29 PM"));
        assert!(is_default_title("Voice memo · Jan 3, 11:05 AM"));
        assert!(!is_default_title("AIPS backend not working"));
        assert!(!is_default_title("Meeting with Sahil"));
        assert!(!is_default_title("Meeting · design review"));
        assert!(is_default_title("Google Meet call · Oct 23, 3:04 PM"));
        assert!(!is_default_title("Sales call · pricing"));
        // A memo from a phone set to a 24-hour clock.
        assert!(is_default_title("Voice memo · 20:00"));
        assert!(is_default_title("Voice memo · 9:05"));
        assert!(!is_default_title("Voice memo · ideas for 2027"));
        assert!(!is_default_title("Meeting · room 4:30pm"));
        // What a calendar that hides its details calls every meeting.
        assert!(is_default_title("Busy"));
        assert!(is_default_title("Privater Termin"));
        assert!(!is_default_title("Busy season planning"));
    }

    #[test]
    fn screenshots_are_sized_named_and_read() {
        assert_eq!(shot_size(1920, 1080), (1920, 1080));
        assert_eq!(shot_size(3840, 2160), (2560, 1440));
        assert_eq!(shot_size(5120, 1440), (2560, 720));
        assert_eq!(
            shot_file_name(12, 754_000, 0, "webp"),
            "note-12-shot-754000.webp"
        );
        assert_eq!(
            shot_file_name(12, 754_000, 2, "jpg"),
            "note-12-shot-754000-2.jpg"
        );
        assert_eq!(
            screen_text("  Q3   revenue \r\n\n  by region\t EMEA 4.2M \n"),
            "Q3 revenue\nby region EMEA 4.2M"
        );
        assert_eq!(screen_text(" \n \n"), "");
        assert_eq!(
            screen_line("Q3 revenue\nby region").as_deref(),
            Some("Q3 revenue by region")
        );
        assert_eq!(screen_line("  "), None);
        let long = "word ".repeat(400);
        let line = screen_line(&long).unwrap();
        assert!(line.ends_with("word…") && line.chars().count() <= 601);
    }

    #[test]
    fn a_screenshots_words_sit_where_it_was_taken() {
        let lines = vec![
            PromptLine {
                at_ms: 1_000,
                who: "You",
                text: "Here is the dashboard.",
            },
            PromptLine {
                at_ms: 9_000,
                who: "Them",
                text: "The EMEA number looks low.",
            },
        ];
        let screens = vec![
            (4_000, "Revenue by region".to_string()),
            (20_000, "Pipeline".to_string()),
        ];
        let merged = with_screens(lines, &screens);
        let shape: Vec<(&str, i64)> = merged.iter().map(|l| (l.who, l.at_ms)).collect();
        assert_eq!(
            shape,
            [
                ("You", 1_000),
                ("Screen", 4_000),
                ("Them", 9_000),
                ("Screen", 20_000)
            ]
        );
        assert!(transcript_parts(&merged)[0].contains("[0:04] Screen: Revenue by region"));
        assert!(SUMMARY_SYSTEM.contains("Lines marked Screen"));

        // The meeting's name and the person's own notes open the transcript.
        let notes = own_notes_line(" ask about EMEA \n\n  budget cut?  ").unwrap();
        assert_eq!(notes, "ask about EMEA; budget cut?");
        assert_eq!(own_notes_line(" \n "), None);
        let opened = with_context(merged, Some("Quarterly review"), Some(&notes));
        assert_eq!(
            (opened[0].who, opened[0].text, opened[1].who),
            ("Title", "Quarterly review", "Notes")
        );
        assert_eq!(opened.len(), 6);
        let lines = vec![PromptLine {
            at_ms: 0,
            who: "You",
            text: "Hello.",
        }];
        assert_eq!(with_context(lines, None, Some("  ")).len(), 1);
    }

    #[test]
    fn a_title_is_asked_from_the_summary_or_the_opening() {
        let lines = [
            PromptLine {
                at_ms: 0,
                who: "You",
                text: "Let's go through the Q3 invoices.",
            },
            PromptLine {
                at_ms: 4000,
                who: "Them",
                text: "Two are still open.",
            },
        ];
        let from_lines = title_request("", &[], &[], &[], &lines);
        assert!(from_lines.starts_with("Transcript:\nYou: Let's go through"));
        let from_summary = title_request(
            "Two invoices are open.",
            &["Open invoices".into()],
            &["Chase: Sam sends reminders".into()],
            &["Sam Rao".into()],
            &lines,
        );
        assert!(from_summary.contains("Summary: Two invoices are open."));
        assert!(from_summary.contains("Topic: Open invoices"));
        assert!(from_summary.contains("People: Sam Rao"));
        assert!(!from_summary.contains("Transcript"));

        assert_eq!(
            parse_title("Title: \"open Q3 invoices.\"\n\nThis names the topic."),
            Some("Open Q3 invoices".to_string())
        );
        assert_eq!(
            parse_title("**Q3 invoice review**"),
            Some("Q3 invoice review".to_string())
        );
        assert_eq!(parse_title("Meeting"), None);
        assert_eq!(parse_title("Busy"), None);
        assert_eq!(parse_title("  \n"), None);
    }

    #[test]
    fn suggested_tags_take_the_existing_spelling() {
        let in_use = vec!["Backend".to_string(), "clients".to_string()];
        assert_eq!(
            match_existing_tags(&["backend".into(), "api".into()], &in_use),
            vec!["Backend", "api"]
        );
    }

    #[test]
    fn the_summary_request_offers_tags_in_use() {
        assert_eq!(
            describe_word(
                "AIPS",
                Some("a project name"),
                &["IPS".into(), "IPES".into()]
            ),
            "AIPS (a project name; misheard as IPS, IPES)"
        );
        assert_eq!(describe_word("Datev", None, &[]), "Datev");
        assert!(summary_request("You: hi", false, &[], &[], &["AIPS (a project name)".into()], None, None, None)
            .contains("spelled right (the transcript may have them misheard; write them this way): AIPS (a project name)"));
        let r = summary_request(
            "You: hi",
            false,
            &["backend".into(), "clients".into()],
            &[],
            &[],
            None,
            None,
            None,
        );
        assert!(r.contains("Tags already in use, to pick from when one fits: backend, clients"));
        assert!(
            !summary_request("You: hi", false, &[], &[], &[], None, None, None)
                .contains("already in use")
        );
        assert!(
            summary_request("You: hi", true, &[], &[], &[], None, None, None).contains("\"title\"")
        );
        assert!(summary_request(
            "You: hi",
            false,
            &[],
            &["Sahil Khan".into()],
            &[],
            None,
            None,
            None
        )
        .contains("People invited to the meeting or seen in the call: Sahil Khan\n"));
        let mine = summary_request(
            "You: hi",
            false,
            &[],
            &[],
            &[],
            Some(" Abhash "),
            None,
            None,
        );
        assert!(mine.contains("The person who recorded is Abhash; their lines say You."));
        assert!(mine.contains("tasks for Abhash have the owner \"You\""));
        assert!(
            !summary_request("You: hi", false, &[], &[], &[], Some("  "), None, None)
                .contains("person who recorded is")
        );
    }

    #[test]
    fn a_summary_can_be_written_in_a_chosen_language() {
        // Without a language, nothing about one is asked, and the system
        // prompt is the one every summary had before.
        let plain = summary_request(
            "You: hi",
            false,
            &["backend".into()],
            &[],
            &[],
            None,
            None,
            None,
        );
        assert!(!plain.contains("wants this summary in"));
        assert!(plain.contains("Tags already in use, to pick from when one fits: backend"));
        assert!(SUMMARY_SYSTEM.contains(TRANSCRIPT_LANGUAGE));
        assert_eq!(summary_system(None), SUMMARY_SYSTEM);
        assert_eq!(summary_system(Some("  ")), SUMMARY_SYSTEM);
        assert_eq!(
            summary_request("You: hi", false, &[], &[], &[], None, None, Some(" ")),
            summary_request("You: hi", false, &[], &[], &[], None, None, None)
        );

        // With one, every field is asked for in it; names, owners, times
        // and the kind stay as they are.
        let spanish = summary_request(
            "You: hi",
            false,
            &["backend".into()],
            &[],
            &[],
            None,
            Some("team"),
            Some("Spanish"),
        );
        assert!(spanish.contains("The person who recorded wants this summary in Spanish."));
        assert!(spanish.contains("Write every field in Spanish, whatever language the transcript is in: the title, tags, summary, topics, decisions, actions, details, and the sections' headings and points."));
        assert!(spanish.contains("Write people's names as they were spoken"));
        assert!(spanish
            .contains("keep the owners \"You\" and \"Them\", the times and the kind as they are"));
        assert!(spanish.contains("to pick from when one fits and is in Spanish: backend"));
        // It comes before the transcript, which still ends the request.
        assert!(
            spanish.find("wants this summary in").unwrap()
                < spanish.find("\nTranscript:\n").unwrap()
        );
        assert!(spanish.ends_with("\nTranscript:\nYou: hi"));
        let system = summary_system(Some("Spanish"));
        assert!(system.contains("Write in Spanish, whatever language the transcript is in."));
        assert!(!system.contains(TRANSCRIPT_LANGUAGE));
        assert!(system.ends_with("Answer with JSON only."));

        // Combining a long note's parts asks for the language too.
        let part = NotesSummary {
            summary: "Budget talk.".into(),
            ..Default::default()
        };
        let combined = combine_request(&[part], false, &[], &[], None, None, Some("Hindi"));
        assert!(combined.starts_with("These are summaries of consecutive parts"));
        assert!(combined.contains("Write every field in Hindi"));

        // The languages offered, by the code a note keeps.
        assert_eq!(summary_language("es"), Some("Spanish"));
        assert_eq!(summary_language(" ZH "), Some("Chinese"));
        assert_eq!(summary_language("xx"), None);
        assert_eq!(summary_language(""), None);
        assert_eq!(SUMMARY_LANGUAGES.len(), 11);
    }

    #[test]
    fn tags_the_summary_gave_can_be_replaced() {
        let tags = |t: &[&str]| t.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let given = tags(&["budget", "Hiring"]);
        assert!(tags_are_given(&tags(&["hiring", "budget"]), Some(&given)));
        // One you added or removed, none given, or none at all.
        assert!(!tags_are_given(&tags(&["budget"]), Some(&given)));
        assert!(!tags_are_given(
            &tags(&["budget", "hiring", "q3"]),
            Some(&given)
        ));
        assert!(!tags_are_given(&tags(&["budget", "hiring"]), None));
        assert!(!tags_are_given(&[], Some(&[])));
    }

    #[test]
    fn ask_reads_matching_lines_of_long_transcripts() {
        let filler = "nothing much here really ".repeat(60);
        let filler: &'static str = Box::leak(filler.into_boxed_str());
        let mut t: Vec<(i64, bool, &'static str)> =
            (0..60).map(|i| (i * 10_000, i % 2 == 0, filler)).collect();
        t[40] = (400_000, false, "Blocked on the ADB API keys.");
        let all = lines(&t);
        let text = ask_transcript(&all, "What's blocked on the keys?");
        assert!(text.contains("[6:40] Them: Blocked on the ADB API keys."));
        assert!(text.starts_with("[6:20]"));
        let short = lines(&[(4_000, true, "Okay, let's start.")]);
        assert_eq!(
            ask_transcript(&short, "anything"),
            "[0:04] You: Okay, let's start.\n"
        );
    }

    #[test]
    fn words_are_replaced_whole_and_in_any_case() {
        assert_eq!(
            replace_words(
                "Ship cubernetes. Cubernetes again",
                "cubernetes",
                "Kubernetes"
            )
            .as_deref(),
            Some("Ship Kubernetes. Kubernetes again")
        );
        assert_eq!(
            replace_words("ask cool if I today", "cool if I", "Coolify").as_deref(),
            Some("ask Coolify today")
        );
        // Not inside another word.
        assert_eq!(replace_words("scrumptious", "scrum", "Scrum"), None);
        assert_eq!(
            replace_words("nothing here", "cubernetes", "Kubernetes"),
            None
        );
        assert_eq!(replace_words("text", " ", "x"), None);
    }

    #[test]
    fn fixes_that_dont_hold_up_are_dropped() {
        let texts = [
            "we deploy with cube cuddle today",
            "ask Ronja about it",
            "fine",
        ];
        let answer = r#"Sure: {"fixes": [
            {"line": 1, "heard": "cube cuddle", "word": "kubectl"},
            {"line": 1, "heard": "Cube Cuddle", "word": "kubectl"},
            {"line": 2, "heard": "Ronja", "word": "Ronja"},
            {"line": 2, "heard": "Ron", "word": "Rohan"},
            {"line": 3, "heard": "nothing", "word": "else"},
            {"line": 9, "heard": "fine", "word": "find"},
            {"line": 0, "heard": "we", "word": "We"}
        ]}"#;
        assert_eq!(
            parse_fixes(answer, &texts),
            vec![LineFix {
                index: 0,
                heard: "cube cuddle".into(),
                word: "kubectl".into()
            }]
        );
        assert!(parse_fixes("no json here", &texts).is_empty());
    }

    #[test]
    fn numbered_parts_count_on_across_parts() {
        let long = "word ".repeat(PART_WORDS);
        let lines = [
            PromptLine {
                at_ms: 0,
                who: "You",
                text: &long,
            },
            PromptLine {
                at_ms: 1,
                who: "Priya",
                text: "short",
            },
        ];
        let parts = numbered_parts(&lines);
        assert_eq!(parts.len(), 2);
        assert!(parts[0].starts_with("1 You: word"));
        assert_eq!(parts[1], "2 Priya: short\n");
    }

    #[test]
    fn lines_go_to_the_speaker_who_says_most_of_them() {
        let turn = |speaker, t0_ms, t1_ms| Turn {
            speaker,
            t0_ms,
            t1_ms,
        };
        let turns = [
            turn(3, 0, 4_000),
            turn(1, 4_000, 9_000),
            turn(3, 9_500, 12_000),
            turn(1, 11_000, 11_400),
        ];
        let lines = [
            (0, 3_800),
            (4_200, 8_000),
            (3_000, 6_000),
            (9_600, 12_000),
            (20_000, 22_000),
        ];
        // Speaker 3 talks first, so becomes 1.
        assert_eq!(
            assign_speakers(&lines, &turns),
            vec![Some(1), Some(2), Some(2), Some(1), None]
        );
        // One voice: nothing to tell apart.
        assert_eq!(
            assign_speakers(&lines[..1], &[turn(2, 0, 4_000)]),
            vec![None]
        );
        // Too little of the first line covered.
        assert_eq!(
            assign_speakers(
                &[(0, 10_000), (10_000, 12_000), (12_000, 14_000)],
                &[
                    turn(1, 0, 2_000),
                    turn(2, 10_000, 12_000),
                    turn(1, 12_000, 14_000)
                ]
            ),
            vec![None, Some(1), Some(2)]
        );
        // A quick "yeah" the model missed goes to the turn right beside it.
        assert_eq!(
            assign_speakers(
                &[(0, 4_000), (4_100, 4_600), (5_000, 9_000)],
                &[turn(1, 0, 4_000), turn(2, 5_000, 9_000)]
            ),
            vec![Some(1), Some(1), Some(2)]
        );
    }

    #[test]
    fn a_fresh_pass_keeps_the_numbers_people_see() {
        // The new pass calls the voices 2 and 1, and finds a third.
        let old = [Some(1), Some(2), Some(1), None, Some(2)];
        let new = [Some(2), Some(1), Some(2), Some(3), Some(1)];
        assert_eq!(
            keep_numbers(&old, &new),
            vec![Some(1), Some(2), Some(1), Some(3), Some(2)]
        );
        // The first pass keeps its own numbers.
        assert_eq!(
            keep_numbers(&[None, None], &[Some(1), Some(2)]),
            vec![Some(1), Some(2)]
        );
        // A voice the new pass doesn't hear any more leaves its number free.
        assert_eq!(
            keep_numbers(
                &[Some(1), Some(3), Some(3), Some(2)],
                &[Some(1), Some(2), Some(2), Some(2)]
            ),
            vec![Some(1), Some(3), Some(3), Some(3)]
        );
    }

    #[test]
    fn two_clips_of_one_voice_score_high() {
        let turn = |speaker, t0_ms, t1_ms| Turn {
            speaker,
            t0_ms,
            t1_ms,
        };
        // 0–5 s, a gap, then 5.6–10.6 s.
        let same = [turn(1, 100, 4_900), turn(1, 5_700, 10_400)];
        assert!(same_voice(&same, 5_000, 5_600, 10_600) > 0.9);
        let different = [turn(1, 100, 4_900), turn(2, 5_700, 10_400)];
        assert_eq!(same_voice(&different, 5_000, 5_600, 10_600), 0.0);
        // The first clip barely heard: no answer.
        assert_eq!(
            same_voice(
                &[turn(1, 0, 1_000), turn(1, 5_700, 10_400)],
                5_000,
                5_600,
                10_600
            ),
            0.0
        );
    }

    #[test]
    fn a_name_needs_a_clear_best_match() {
        assert_eq!(
            pick_voices(&[
                vec![0.9, 0.1],
                vec![0.2, 0.8],
                vec![0.65, 0.6],
                vec![0.3, 0.2]
            ]),
            vec![Some(0), Some(1), None, None]
        );
        // Both voices sound like the same saved one: neither is named.
        assert_eq!(pick_voices(&[vec![0.9], vec![0.8]]), vec![None, None]);
        assert_eq!(pick_voices(&[vec![]]), vec![None]);
    }

    fn turn(speaker: i32, t0_s: i64, t1_s: i64) -> Turn {
        Turn {
            speaker,
            t0_ms: t0_s * 1000,
            t1_ms: t1_s * 1000,
        }
    }

    #[test]
    fn voices_the_model_made_up_are_folded_away() {
        // Three people, and two slivers: 4 talks over 1 for a second, 5
        // says one word in a gap.
        let turns = [
            turn(1, 0, 40),
            turn(4, 39, 41),
            turn(2, 41, 80),
            turn(5, 80, 81),
            turn(3, 81, 120),
            turn(1, 120, 160),
        ];
        let folded = fold_voices(&turns, None);
        let mut voices: Vec<i32> = folded.iter().map(|t| t.speaker).collect();
        voices.sort_unstable();
        voices.dedup();
        assert_eq!(voices, [1, 2, 3]);
        // 4 talked over 1, so it's 2; 5 talked over no one: the most heard.
        assert_eq!(folded[1].speaker, 2);
        assert_eq!(folded[3].speaker, 1);
        // Two people known on the other side: the least heard goes too.
        let two = fold_voices(&turns, Some(2));
        assert!(two.iter().all(|t| t.speaker != 3 && t.speaker != 4));
        // A real voice heard for a while stays.
        let pair = [turn(1, 0, 30), turn(2, 30, 45)];
        assert_eq!(fold_voices(&pair, None), pair);
        assert_eq!(
            fold_voices(&pair, Some(1))
                .iter()
                .filter(|t| t.speaker == 2)
                .count(),
            0
        );
    }

    #[test]
    fn a_voice_with_a_word_of_the_transcript_is_folded_and_no_line_is_left_out() {
        // Three people; the model also hears a fourth for 10 s, but only a
        // second of it lands on a line. Two quick lines fall between turns.
        let turns = [
            turn(1, 0, 40),
            turn(2, 40, 80),
            turn(4, 80, 90),
            turn(3, 92, 130),
            turn(1, 130, 170),
        ];
        let lines = [
            (0, 39_000),
            (41_000, 79_000),
            (88_500, 89_500),
            (91_000, 129_000),
            (131_000, 169_000),
            // A quick line across the gap before 3, too little covered.
            (89_800, 92_600),
            // Three seconds past the end of every turn.
            (173_000, 174_000),
        ];
        let strict = assign_speakers(&lines, &turns);
        assert_eq!(strict[2], Some(3));
        assert_eq!((strict[5], strict[6]), (None, None));
        let mut voices: Vec<i64> = speakers_for_lines(&lines, &turns, None)
            .into_iter()
            .map(|s| s.expect("every line has a voice"))
            .collect();
        assert_eq!(voices[0], voices[4]);
        assert_eq!(voices[5], voices[3]);
        assert_eq!(voices[6], voices[4]);
        voices.sort_unstable();
        voices.dedup();
        assert_eq!(voices, [1, 2, 3]);
        // One real voice: still nothing to tell apart.
        assert_eq!(
            speakers_for_lines(&lines[..1], &[turn(1, 0, 40)], None),
            [None]
        );
    }

    #[test]
    fn the_people_in_a_meeting_cap_its_voices() {
        let people = |names: &[&str]| names.iter().map(|n| n.to_string()).collect::<Vec<_>>();
        let four = people(&["Abhash Chakraborty", "Vansh", "Sahil", "Priya Shah"]);
        assert_eq!(voice_cap(&four, "Abhash"), Some(3));
        assert_eq!(voice_cap(&four, ""), Some(4));
        assert_eq!(voice_cap(&people(&["Vansh"]), "Abhash"), Some(1));
        assert_eq!(voice_cap(&people(&["Abhash"]), "abhash"), Some(1));
        assert_eq!(voice_cap(&[], "Abhash"), None);
    }

    #[test]
    fn long_meetings_are_heard_in_overlapping_windows() {
        assert_eq!(voice_windows(50_000), vec![(0, 50_000)]);
        assert_eq!(voice_windows(90_000), vec![(0, 60_000), (40_000, 90_000)]);
        assert_eq!(
            voice_windows(150_000),
            vec![
                (0, 60_000),
                (40_000, 100_000),
                (80_000, 140_000),
                (120_000, 150_000)
            ]
        );
        assert_eq!(windows_of(300_000, 120_000, 30_000).len(), 3);
    }

    #[test]
    fn one_clip_is_compared_with_several() {
        // A in 0-5 s, then three clips; the second is A's voice again.
        let t = [
            turn(1, 0, 5),
            turn(2, 6, 10),
            turn(1, 11, 15),
            turn(3, 16, 20),
        ];
        let scores = same_voices(
            &t,
            5_000,
            &[(5_600, 10_000), (10_600, 15_000), (15_600, 20_000)],
        );
        assert_eq!(scores[0], 0.0);
        assert!(scores[1] > 0.9);
        assert_eq!(scores[2], 0.0);
    }

    fn three_windows() -> Vec<WindowTurns> {
        vec![
            // Ana, then Ben, then Cy, who's still talking into window 2.
            WindowTurns {
                start_ms: 0,
                end_ms: 120_000,
                turns: vec![turn(1, 0, 50), turn(2, 50, 95), turn(3, 95, 120)],
            },
            // Cy carries on, then Dee, a new voice.
            WindowTurns {
                start_ms: 90_000,
                end_ms: 210_000,
                turns: vec![turn(1, 92, 95), turn(2, 95, 150), turn(3, 150, 210)],
            },
            // Dee isn't heard in the shared stretch; Ana is back.
            WindowTurns {
                start_ms: 180_000,
                end_ms: 300_000,
                turns: vec![turn(1, 212, 300)],
            },
        ]
    }

    #[test]
    fn voices_talking_in_a_shared_stretch_link_two_windows() {
        let groups = link_windows(&three_windows());
        // Window 1's voice 1 is Ben (talking 92-95 s), voice 2 is Cy.
        assert_eq!(groups.of(1, 1), groups.of(0, 2));
        assert_eq!(groups.of(1, 2), groups.of(0, 3));
        assert_eq!(groups.of(1, 3), Some(3));
        // Nothing links window 3's voice: it starts a group of its own.
        assert_eq!(groups.of(2, 1), Some(4));
        assert_eq!(groups.count, 5);
        assert_eq!(groups.windows()[2], vec![0, 1]);
    }

    #[test]
    fn voices_join_by_ear_only_if_they_never_share_a_window() {
        let groups = link_windows(&three_windows());
        // Window 3's voice sounds like Ana (group 0), and also like Cy
        // (group 2), who shares no window with it either; Ana is surer.
        // Ben and Dee share window 2, so a high score can't join them.
        let voice = join_voices(
            &groups,
            &[(2, 4, 0.7), (0, 4, 0.9), (1, 3, 0.95), (0, 3, 0.4)],
        );
        assert_eq!(voice[4], voice[0]);
        assert_ne!(voice[4], voice[2]);
        assert_ne!(voice[1], voice[3]);
        assert_eq!(voice, vec![0, 1, 2, 3, 0]);
        let turns = stitch_turns(&three_windows(), &groups, &voice);
        // Cy's turn is cut where the windows meet (105 s) and goes on in
        // window 2 under the same number.
        assert!(turns.contains(&turn(3, 95, 105)));
        assert!(turns.contains(&turn(3, 105, 150)));
        // Dee's turn ends where windows 2 and 3 meet (195 s); Ana's comes
        // back as voice 1.
        assert!(turns.contains(&turn(4, 150, 195)));
        assert_eq!(turns.last(), Some(&turn(1, 212, 300)));
    }

    #[test]
    fn voices_to_compare_have_a_clip_and_no_shared_window() {
        let groups = link_windows(&three_windows());
        let all = [true; 5];
        let has =
            |pairs: &[(usize, usize)], a, b| pairs.contains(&(a, b)) || pairs.contains(&(b, a));
        let pairs = voice_pairs(&groups, &all, &[5, 4, 3, 2, 1]);
        assert!(has(&pairs, 0, 4) && has(&pairs, 2, 4));
        assert!(!has(&pairs, 1, 3) && !has(&pairs, 0, 1));
        assert!(!has(
            &voice_pairs(&groups, &[false, true, true, true, true], &[1; 5]),
            0,
            4
        ));
        // The voice heard most goes first.
        assert_eq!(voice_pairs(&groups, &all, &[1, 1, 1, 9, 1])[0].0, 3);
        let stitched = stitch_turns(&three_windows(), &groups, &[0, 1, 2, 3, 4]);
        assert_eq!(speech_ms(&stitched, 5)[0], 50_000);
    }

    #[test]
    fn a_voice_is_clearest_where_no_one_talks_over_it() {
        let t = [
            turn(1, 0, 3),
            turn(2, 2, 12),
            turn(1, 12, 16),
            turn(2, 20, 21),
        ];
        let clips = clearest_turns(&t, 2, 2_500, 6_000);
        assert_eq!(clips[0], Some((12_000, 16_000)));
        // Voice 2's long turn is talked over at the start; its clean one is
        // too short.
        assert_eq!(clips[1], None);
    }

    #[test]
    fn a_link_that_fails_by_ear_starts_a_new_group() {
        let groups = link_windows(&three_windows());
        let links = window_links(&groups);
        assert_eq!(links.len(), 2);
        assert!(links.contains(&(1, 1, 2)) && links.contains(&(1, 2, 3)));
        // Window 2's voice 2 doesn't sound like window 1's voice 3.
        let apart = unlink(&groups, &[(1, 2)]);
        assert_eq!(apart.count, 6);
        assert_eq!(apart.of(1, 1), groups.of(0, 2));
        assert_ne!(apart.of(1, 2), apart.of(0, 3));
        assert_eq!(unlink(&groups, &[]), groups);
    }

    #[test]
    fn word_copies_get_safe_dated_names() {
        assert_eq!(
            copy_name("Sahil: project details?", "2026-10-21"),
            "2026-10-21 Sahil project details"
        );
        assert_eq!(copy_name("  ..  ", "2026-10-21"), "2026-10-21 Note");
        assert_eq!(copy_name("Plan v2.", "2026-10-21"), "2026-10-21 Plan v2");
        assert_eq!(copy_name("a\tb\nc", "2026-10-21"), "2026-10-21 a b c");
        assert_eq!(copy_name(&"x".repeat(120), "d").len(), 82);
        let taken = ["base.docx", "base (2).docx"];
        assert_eq!(
            unique_docx("base", |n| taken.iter().any(|t| t.eq_ignore_ascii_case(n))),
            "base (3).docx"
        );
        assert_eq!(unique_docx("new", |_| false), "new.docx");
    }

    #[test]
    fn a_few_words_or_a_meeting_of_one_looks_accidental() {
        // Six words, alone: started by mistake.
        assert!(looks_accidental(true, 6, 0, 8_000));
        assert!(looks_accidental(false, 6, 0, 8_000));
        // A short meeting where only you spoke.
        assert!(looks_accidental(true, 45, 0, 60_000));
        // The same words in a memo are a memo.
        assert!(!looks_accidental(false, 45, 0, 60_000));
        // Someone on the call spoke.
        assert!(!looks_accidental(true, 30, 15, 60_000));
        // You talked for a while: a real recording.
        assert!(!looks_accidental(true, 50, 0, 300_000));
        assert!(!looks_accidental(true, 80, 0, 60_000));
    }

    #[test]
    fn an_earlier_note_of_the_same_meeting_is_found() {
        let people = |names: &[&str]| names.iter().map(|n| n.to_string()).collect::<Vec<_>>();
        assert_eq!(series_title("Standup · 26 Oct"), "standup");
        assert!(same_meeting(
            "Weekly sync (Oct 26)",
            &[],
            "Weekly sync Oct 19",
            &[]
        ));
        assert!(!same_meeting("Design review", &[], "Pricing call", &[]));
        // A 1:1 under another title: the same two people.
        let us = people(&["Abhash", "Priya Shah"]);
        assert!(same_meeting(
            "Catch up",
            &us,
            "Priya / Abhash",
            &people(&["priya shah", "Abhash"])
        ));
        // Two of five people isn't the same meeting.
        let team = people(&["Abhash", "Priya Shah", "Sahil", "Mara", "Jo"]);
        assert!(!same_meeting("Planning", &team, "Lunch", &us));
        // A title of only numbers matches nothing by title.
        assert!(!same_meeting("2026", &[], "2025", &[]));
    }

    #[test]
    fn the_first_sentence_is_cut_at_a_word() {
        assert_eq!(
            first_sentence("We kept the trial. Then lunch.", 140),
            "We kept the trial."
        );
        assert_eq!(
            first_sentence("Version 2.1 ships Friday", 140),
            "Version 2.1 ships Friday"
        );
        assert_eq!(
            first_sentence(
                "Pricing, packaging and the launch plan were all discussed",
                20
            ),
            "Pricing, packaging…"
        );
    }

    #[test]
    fn ask_across_notes_reads_matching_notes_first() {
        let digest = |id, title, body: &str| NoteDigest {
            id,
            title,
            when: "Oct 26, 2026".into(),
            body: body.into(),
        };
        let body = digest_body(
            "Pricing for the Pro plan.",
            &[("Concerns".into(), vec!["Too expensive".into()])],
            &["Keep the trial".into()],
            &[
                ("You", "Send the deck", false),
                ("Priya", "Book a room", true),
            ],
        );
        assert!(body.contains("Concerns: Too expensive"));
        assert!(body.contains("Decided: Keep the trial"));
        assert!(body.contains("Next step (You, open): Send the deck"));
        assert!(body.contains("Next step (Priya, done): Book a room"));
        let filler = "word ".repeat(ASK_ALL_WORDS);
        let digests = [
            digest(3, "Standup", &filler),
            digest(2, "Pricing call", &body),
            digest(1, "Old memo", "groceries"),
        ];
        let request = ask_all_request(&digests, "What did we decide on pricing?", "Monday");
        // The matching note goes in even though a newer one is huge.
        assert!(request.contains("[note 2] Pricing call"));
        assert!(!request.contains("[note 3]"));
        assert!(request.contains("[note 1] Old memo"));
        assert!(request.starts_with("Today is Monday."));
        assert!(request.ends_with("Question: What did we decide on pricing?"));
    }

    #[test]
    fn what_did_i_miss_reads_the_last_minutes() {
        let line = |at_ms, text| PromptLine {
            at_ms,
            who: "Them",
            text,
        };
        let lines = [
            line(0, "hello"),
            line(400_000, "budget"),
            line(600_000, "launch"),
            line(700_000, "who owns it"),
        ];
        let recent = recent_lines(&lines, MISSED_MS);
        assert_eq!(recent.len(), 3);
        assert_eq!(recent[0].text, "budget");
        assert!(recent_lines(&[], MISSED_MS).is_empty());
    }

    #[test]
    fn the_summary_takes_a_kind_and_its_sections() {
        let request = summary_request("You: hi", false, &[], &[], &[], None, Some("1:1"), None);
        assert!(request.contains("one_on_one: Blockers and Feedback"));
        // An unknown kind isn't forced.
        assert!(!request.contains("says this conversation is"));
        let forced = summary_request(
            "You: hi",
            false,
            &[],
            &[],
            &[],
            None,
            Some("one-on-one"),
            None,
        );
        assert!(forced.contains("says this conversation is one_on_one; answer with that kind and the sections Blockers and Feedback"));
        assert_eq!(kind_sections("sales"), vec!["Questions", "Concerns"]);
        assert!(kind_sections("other").is_empty());

        let answer = r#"{"summary": "Weekly sync.", "kind": "Team",
            "sections": [{"heading": "Still open", "points": ["Who owns the release", " "]},
                         {"heading": "Updates", "points": []}]}"#;
        let parsed = parse_summary(answer).unwrap();
        assert_eq!(parsed.outline.kind.as_deref(), Some("team"));
        assert_eq!(parsed.outline.sections.len(), 1);
        assert_eq!(
            parsed.outline.sections[0].points,
            vec!["Who owns the release"]
        );
        // Older answers without a kind still parse.
        assert_eq!(
            parse_summary(r#"{"summary": "Hi."}"#).unwrap().outline.kind,
            None
        );
    }

    fn timed(words: &[(&str, i64, i64)]) -> Vec<TimedWord> {
        words
            .iter()
            .map(|&(w, s, e)| (w.to_string(), s, e))
            .collect()
    }

    /// "we ship on friday" said from 1 s to 3 s.
    fn heard() -> Vec<TimedWord> {
        timed(&[
            ("we", 1_000, 1_200),
            ("ship", 1_300, 1_700),
            ("on", 1_800, 1_900),
            ("friday", 2_000, 2_600),
        ])
    }

    #[test]
    fn words_that_match_keep_their_times() {
        let times = align_words(&heard(), "We ship on Friday.", 900, 3_000);
        assert_eq!(
            times,
            vec![
                (1_000, 1_200),
                (1_300, 1_700),
                (1_800, 1_900),
                (2_000, 2_600)
            ]
        );
    }

    #[test]
    fn a_replaced_word_takes_the_time_of_the_one_it_replaced() {
        let times = align_words(&heard(), "we ship on monday", 900, 3_000);
        assert_eq!(times[3], (2_000, 2_600));
        assert_eq!(times[..3], [(1_000, 1_200), (1_300, 1_700), (1_800, 1_900)]);
    }

    #[test]
    fn one_word_split_into_three_shares_its_time_by_length() {
        let old = timed(&[("call", 0, 400), ("kubernetes", 500, 1_500)]);
        let times = align_words(&old, "call cube a netties", 0, 2_000);
        assert_eq!(times[0], (0, 400));
        // 4, 1 and 7 characters of 1000 ms.
        assert_eq!(times[1..], [(500, 833), (833, 916), (916, 1_500)]);
    }

    #[test]
    fn three_words_joined_into_one_take_their_whole_span() {
        let old = timed(&[
            ("in", 0, 200),
            ("yon", 300, 600),
            ("app", 700, 1_000),
            ("works", 1_100, 1_500),
        ]);
        let times = align_words(&old, "Inyonapp works", 0, 2_000);
        // "in yon app" has nothing in common with "inyonapp".
        assert_eq!(times, vec![(0, 1_000), (1_100, 1_500)]);
        // Two of the three are replaced, one matches.
        let times = align_words(&old, "Inyon app works", 0, 2_000);
        assert_eq!(times, vec![(0, 600), (700, 1_000), (1_100, 1_500)]);
    }

    #[test]
    fn an_added_word_fits_between_its_neighbours() {
        let times = align_words(&heard(), "we ship it on friday", 900, 3_000);
        assert_eq!(times[1], (1_300, 1_700));
        assert_eq!(times[2], (1_700, 1_800));
        assert_eq!(times[3], (1_800, 1_900));
        // At either end, it fills the line up to the next word.
        let times = align_words(&heard(), "so we ship on friday then", 900, 3_000);
        assert_eq!(times[0], (900, 1_000));
        assert_eq!(times[5], (2_600, 3_000));
    }

    #[test]
    fn a_removed_word_leaves_the_others_where_they_were() {
        let times = align_words(&heard(), "we ship friday", 900, 3_000);
        assert_eq!(times, vec![(1_000, 1_200), (1_300, 1_700), (2_000, 2_600)]);
        // A word added where one was removed takes that word's time.
        let times = align_words(&heard(), "we ship by friday", 900, 3_000);
        assert_eq!(times[2], (1_800, 1_900));
    }

    #[test]
    fn without_times_words_are_spread_across_the_line() {
        let times = align_words(&[], "ab abcd ab", 1_000, 1_800);
        assert_eq!(times, vec![(1_000, 1_200), (1_200, 1_600), (1_600, 1_800)]);
        assert!(align_words(&[], "", 0, 1_000).is_empty());
        assert!(align_words(&heard(), "   ", 0, 1_000).is_empty());
        // A line whose end is before its start doesn't go backwards.
        assert_eq!(align_words(&[], "hi", 500, 100), vec![(500, 500)]);
    }

    #[test]
    fn everything_replaced_spreads_over_the_old_words() {
        let times = align_words(&heard(), "totally different", 900, 3_000);
        assert_eq!(times, vec![(1_000, 1_700), (1_700, 2_600)]);
        // The model's entry with two words in it counts as two.
        let old = timed(&[("new york", 0, 1_000), ("today", 1_000, 1_500)]);
        assert_eq!(
            align_words(&old, "New York today", 0, 2_000),
            vec![(0, 428), (428, 1_000), (1_000, 1_500)]
        );
    }

    #[test]
    fn times_follow_the_line_through_corrections() {
        let ms: Vec<(i64, i64)> = heard().iter().map(|w| (w.1, w.2)).collect();
        assert_eq!(
            realign_words(
                "we ship on friday",
                Some(&ms),
                "we ship on monday",
                900,
                3_000
            ),
            Some(ms.clone())
        );
        // No times before, none after; nor when they don't fit the words.
        assert_eq!(realign_words("we ship", None, "we sail", 0, 1_000), None);
        assert_eq!(
            realign_words("we ship", Some(&ms), "we sail", 0, 1_000),
            None
        );
        assert_eq!(
            timed_words("a b", &[(0, 1), (1, 2)]).map(|w| w.len()),
            Some(2)
        );
    }

    #[test]
    fn a_follow_up_is_signed_with_your_name_when_known() {
        let summary = NotesSummary {
            summary: "Talked about the launch.".into(),
            ..Default::default()
        };
        let signed = follow_up_request("Launch", &summary, "", Some(" Sam Rao "));
        assert!(signed.ends_with("\nSender: Sam Rao\n"));
        assert!(!follow_up_request("Launch", &summary, "", Some("")).contains("Sender"));
        assert!(!follow_up_request("Launch", &summary, "", None).contains("Sender"));
    }
}
