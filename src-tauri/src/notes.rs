//! Notes: meetings and voice memos recorded on this PC. A memo records the
//! microphone; a meeting adds what the PC plays (one app's sound, or
//! everything). Each track is cut into spoken lines at pauses, and every
//! line is transcribed while the recording runs, so a note is ready seconds
//! after it stops. Audio is kept as one WAV next to the history recordings
//! and deleted with the note.

use crate::learn_rules;
use crate::loopback::{self, Capture, Source};
use crate::managers::dictionary::DictionaryManager;
use crate::managers::dictionary_store::{self, DictionarySource, Learned, WordKind};
use crate::managers::notes_store::{
    self as store, DeletedRecording, MergedNotes, NewNote, Note, NoteKind, NoteLine, NoteMatch,
    NoteStatus, Speaker,
};
use crate::managers::transcription::{FinishedText, TranscriptionManager};
use crate::managers::trash_store::{self, NewTrash, TrashKind};
use crate::notes_rules::{self, Segmenter, Utterance, RATE};
use crate::settings::get_settings;
use crate::transforms::BarNotice;
use anyhow::{anyhow, Result};
use handy_recorder::{AudioChunk, Recorder, RecorderConfig, Sink};
use log::{debug, error, info, warn};
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use specta::Type;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use tauri::{AppHandle, Manager};
use tauri_specta::Event;

/// How often the meters and the clock update.
const TICK: Duration = Duration::from_millis(125);
/// The most screenshots a note's Word file carries, so it stays a size
/// that syncs and opens quickly.
const WORD_PICTURES: usize = 40;

/// The silence between two merged recordings, so the join is heard.
const MERGE_GAP_MS: i64 = 1000;
/// How long a merge can be undone, with the audio it set aside kept.
const MERGE_UNDO_FOR: Duration = Duration::from_secs(120);
/// How often a track's WAV header is rewritten, so a crash keeps the audio.
const FLUSH_EVERY: Duration = Duration::from_secs(10);
/// A line being spoken is previewed once it's this long, then again each
/// time it grows by `PREVIEW_EVERY`, while the transcriber has nothing else.
const PREVIEW_AFTER: usize = RATE * 6 / 5;
const PREVIEW_EVERY: usize = RATE * 3 / 2;
/// System audio that falls this far behind the clock (nothing playing) is
/// filled with silence, so both tracks stay in step.
const PAD_AFTER: u64 = (RATE as u64) * 3 / 10;

/// Sent when a note is added, changed or removed.
#[derive(Clone, Debug, Serialize, Deserialize, Type, tauri_specta::Event)]
pub struct NotesChanged;

/// A line transcribed during a recording.
#[derive(Clone, Debug, Serialize, Deserialize, Type, tauri_specta::Event)]
pub struct NoteLineAdded {
    pub line: NoteLine,
}

/// Many of a note's lines changed at once (speakers were found), so an
/// open transcript reloads.
#[derive(Clone, Debug, Serialize, Deserialize, Type, tauri_specta::Event)]
pub struct NoteLinesChanged {
    pub note_id: i64,
}

/// A line corrected, or given to the other side.
#[derive(Clone, Debug, Serialize, Deserialize, Type, tauri_specta::Event)]
pub struct NoteLineChanged {
    pub line: NoteLine,
}

/// The words of the line being spoken, before it ends, for the live
/// transcript. Empty text clears the preview.
#[derive(Clone, Debug, Serialize, Deserialize, Type, tauri_specta::Event)]
pub struct NotePreview {
    pub note_id: i64,
    pub who: Speaker,
    pub at_ms: i64,
    pub text: String,
}

/// A microphone line dropped because it was the speakers' echo of the call.
#[derive(Clone, Debug, Serialize, Deserialize, Type, tauri_specta::Event)]
pub struct NoteLineRemoved {
    pub note_id: i64,
    pub line_id: i64,
}

/// A recording started, paused, stopped or finished.
#[derive(Clone, Debug, Serialize, Deserialize, Type, tauri_specta::Event)]
pub struct NotesSessionChanged {
    pub session: Option<SessionInfo>,
}

/// The clock and the meters, a few times a second while recording.
#[derive(Clone, Debug, Serialize, Deserialize, Type, tauri_specta::Event)]
pub struct NotesTick {
    pub elapsed_ms: i64,
    pub you: f32,
    pub them: Option<f32>,
    pub paused: bool,
    /// Lines heard and not yet transcribed.
    pub pending: u32,
}

/// Dictated words for My notes, inserted at its cursor.
#[derive(Clone, Debug, Serialize, Deserialize, Type, tauri_specta::Event)]
pub struct NoteInsert {
    pub note_id: i64,
    pub text: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum SessionPhase {
    Recording,
    /// Stopped; the last lines are being transcribed.
    Finishing,
}

/// The recording in progress, for the Notes page and the Legato bar.
#[derive(Clone, Debug, Serialize, Deserialize, Type)]
pub struct SessionInfo {
    pub note_id: i64,
    pub kind: NoteKind,
    pub title: String,
    pub started_at: i64,
    pub phase: SessionPhase,
    pub paused: bool,
    pub elapsed_ms: i64,
    pub pending: u32,
    pub microphone: String,
    /// What the meeting records as the other side, by name.
    pub system_audio: Option<String>,
    /// One app was asked for, but this Windows records everything.
    pub system_fallback: bool,
    /// The recording stops at this length; 0 is no limit.
    pub max_ms: i64,
}

/// What Record asks for.
#[derive(Clone, Debug, Deserialize, Type)]
pub struct StartNotes {
    pub kind: NoteKind,
    pub title: Option<String>,
    /// A microphone by name; None uses the one dictation uses.
    pub microphone: Option<String>,
    /// The app whose sound a meeting records; None records everything.
    pub app_pid: Option<u32>,
}

/// When a note was recorded, as the copied and exported note shows it.
fn when(note: &Note) -> String {
    chrono::DateTime::from_timestamp(note.started_at, 0)
        .map(|t| {
            t.with_timezone(&chrono::Local)
                .format("%b %-d, %Y, %-I:%M %p")
                .to_string()
        })
        .unwrap_or_default()
}

/// The note list, the transcript and the audio files.
pub struct NotesManager {
    app: AppHandle,
    db_path: PathBuf,
    dir: PathBuf,
}

impl NotesManager {
    /// Opens the notes in the history database, which `HistoryManager` has
    /// already migrated, and finishes notes a crash or a quit left open.
    pub fn new(app: &AppHandle) -> Result<Self> {
        let data = crate::portable::app_data_dir(app)?;
        let manager = Self {
            app: app.clone(),
            db_path: data.join("history.db"),
            dir: data.join("recordings"),
        };
        std::fs::create_dir_all(&manager.dir)?;
        manager.recover();
        Ok(manager)
    }

    pub(crate) fn conn(&self) -> Result<Connection> {
        Ok(crate::utils::open_db(&self.db_path)?)
    }

    pub(crate) fn changed(&self) {
        if let Err(e) = NotesChanged.emit(&self.app) {
            error!("Failed to emit notes-changed: {}", e);
        }
        crate::note_copies::nudge(&self.app);
    }

    fn recover(&self) {
        let ids = match self.conn().and_then(|c| store::recover_unfinished(&c)) {
            Ok(ids) => ids,
            Err(e) => {
                error!("Couldn't check for unfinished notes: {}", e);
                return;
            }
        };
        for id in ids {
            info!("Note {id} was left unfinished; keeping what was transcribed");
            let you = self.track_path(id, Speaker::You);
            let them = self.track_path(id, Speaker::Them);
            if !you.exists() {
                continue;
            }
            let out = self.audio_path(id);
            match mix_tracks(&you, them.exists().then_some(them.as_path()), &out, false) {
                Ok(samples) => {
                    let duration = samples as i64 * 1000 / RATE as i64;
                    let file = file_name(&out);
                    if let Err(e) = self
                        .conn()
                        .and_then(|c| store::finish_recording(&c, id, duration, Some(&file), 0))
                    {
                        error!("Couldn't save the recovered note's audio: {e}");
                    }
                }
                Err(e) => warn!("The unfinished note's audio couldn't be kept: {e}"),
            }
        }
        self.sweep_orphaned_audio();
        self.expire_audio();
        self.retry_failed_summaries();
    }

    /// Recent notes whose summary failed for want of the provider are tried
    /// again, as when Legato closed before the network came back.
    fn retry_failed_summaries(&self) {
        let since = chrono::Utc::now().timestamp() - RETRY_SUMMARIES_FOR.as_secs() as i64;
        let Ok(notes) = self.list() else {
            return;
        };
        for note in notes.iter().filter(|n| {
            n.started_at >= since
                && n.summary.trim().is_empty()
                && n.summary_error
                    .as_deref()
                    .is_some_and(notes_rules::summary_error_passes)
        }) {
            retry_summary_later(&self.app, note.id);
        }
    }

    /// Deletes the audio of notes older than Settings › Notes › Keep note
    /// audio, with any tracks left beside it. The transcript, summary and
    /// the rest of the note stay.
    pub fn expire_audio(&self) {
        let days = get_settings(&self.app).notes_audio_keep_days;
        if days == 0 {
            return;
        }
        let before = chrono::Utc::now().timestamp() - i64::from(days) * 86_400;
        let Ok(conn) = self.conn() else {
            return;
        };
        let old = match store::audio_started_before(&conn, before) {
            Ok(old) => old,
            Err(e) => {
                warn!("Couldn't look for old Notes audio: {e}");
                return;
            }
        };
        let mut removed = 0;
        for (id, file) in old {
            // A bare file name in the recordings folder, never a path.
            let path = Path::new(&file);
            if path.file_name() != Some(path.as_os_str()) {
                continue;
            }
            let gone = |p: &Path| match std::fs::remove_file(p) {
                Ok(()) => true,
                Err(e) => e.kind() == std::io::ErrorKind::NotFound,
            };
            if !gone(&self.dir.join(path)) {
                debug!("Couldn't remove the audio of note {id}");
                continue;
            }
            gone(&self.track_path(id, Speaker::You));
            gone(&self.track_path(id, Speaker::Them));
            if store::clear_audio(&conn, id).is_ok() {
                removed += 1;
            }
        }
        if removed > 0 {
            info!("Removed the audio of {removed} notes older than {days} days");
            self.changed();
        }
    }

    /// Removes audio whose note is gone and isn't in Recently deleted.
    fn sweep_orphaned_audio(&self) {
        let Ok(conn) = self.conn() else {
            return;
        };
        let Ok(kept) = trash_store::item_ids(&conn, TrashKind::Note) else {
            return;
        };
        let Ok(entries) = std::fs::read_dir(&self.dir) else {
            return;
        };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            // "note-12.wav" or a track, "note-12-you.wav".
            let Some(id) = name
                .strip_prefix("note-")
                .and_then(|rest| rest.strip_suffix(".wav"))
                .and_then(|rest| rest.split('-').next())
                .and_then(|id| id.parse::<i64>().ok())
            else {
                continue;
            };
            if matches!(store::get(&conn, id), Ok(None)) && !kept.contains(&id) {
                match std::fs::remove_file(entry.path()) {
                    Ok(()) => info!("Removed audio left by deleted note {id}"),
                    Err(e) => debug!("Couldn't remove {name}: {e}"),
                }
            } else if name.ends_with("-premerge.wav") {
                // Set aside by a merge whose Undo ended with the last run.
                let _ = std::fs::remove_file(entry.path());
            } else if name.ends_with("-them.wav") {
                // Kept for telling voices apart after Stop, and Legato quit
                // first; unfinished notes were mixed above, so it's spare.
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }

    fn track_path(&self, id: i64, who: Speaker) -> PathBuf {
        self.dir.join(format!("note-{id}-{}.wav", who.as_str()))
    }

    /// Where recordings are kept.
    pub(crate) fn audio_dir(&self) -> &std::path::Path {
        &self.dir
    }

    fn audio_path(&self, id: i64) -> PathBuf {
        self.dir.join(format!("note-{id}.wav"))
    }

    pub fn list(&self) -> Result<Vec<Note>> {
        let mut notes = store::list(&self.conn()?)?;
        let due = lock(&SUMMARY_DUE);
        for note in &mut notes {
            note.summary_due = due.iter().any(|(id, _)| *id == note.id);
        }
        Ok(notes)
    }

    pub fn get(&self, id: i64) -> Result<Option<Note>> {
        let mut note = store::get(&self.conn()?, id)?;
        if let Some(note) = &mut note {
            note.summary_due = lock(&SUMMARY_DUE).iter().any(|(n, _)| *n == id);
        }
        Ok(note)
    }

    pub fn lines(&self, id: i64) -> Result<Vec<NoteLine>> {
        store::lines(&self.conn()?, id)
    }

    pub fn search(&self, query: &str) -> Result<Vec<NoteMatch>> {
        store::search(&self.conn()?, query)
    }

    pub fn tags(&self) -> Result<Vec<String>> {
        store::tags(&self.conn()?)
    }

    /// Insights' Meetings tab for a range ending today.
    pub fn meeting_insights(
        &self,
        range: crate::managers::history_store::InsightsRange,
    ) -> Result<store::MeetingInsights> {
        let rows = store::meeting_rows(&self.conn()?)?;
        let me = get_settings(&self.app).your_name;
        Ok(store::meeting_insights(
            &rows,
            range,
            chrono::Local::now().date_naive(),
            &me,
        ))
    }

    pub fn rename(&self, id: i64, title: &str) -> Result<()> {
        store::rename(&self.conn()?, id, title)?;
        self.changed();
        Ok(())
    }

    pub fn folders(&self) -> Result<Vec<store::NoteFolder>> {
        store::folders(&self.conn()?)
    }

    pub fn add_folder(&self, name: &str) -> Result<String> {
        let name = store::add_folder(&self.conn()?, name)?;
        self.changed();
        Ok(name)
    }

    pub fn rename_folder(&self, from: &str, to: &str) -> Result<String> {
        let name = store::rename_folder(&mut self.conn()?, from, to)?;
        self.changed();
        Ok(name)
    }

    pub fn delete_folder(&self, name: &str) -> Result<Vec<i64>> {
        let ids = store::delete_folder(&mut self.conn()?, name)?;
        self.changed();
        Ok(ids)
    }

    pub fn set_folder(&self, ids: &[i64], folder: Option<&str>) -> Result<()> {
        store::set_folder(&mut self.conn()?, ids, folder)?;
        self.changed();
        Ok(())
    }

    /// Saves My notes without telling other windows; the page that typed it
    /// already has it.
    pub fn set_my_notes(&self, id: i64, text: &str) -> Result<()> {
        store::set_my_notes(&self.conn()?, id, text)
    }

    pub fn add_tag(&self, id: i64, tag: &str) -> Result<()> {
        store::add_tag(&self.conn()?, id, tag)?;
        self.changed();
        Ok(())
    }

    pub fn remove_tag(&self, id: i64, tag: &str) -> Result<()> {
        store::remove_tag(&self.conn()?, id, tag)?;
        self.changed();
        Ok(())
    }

    /// Notes the transcript changed, so an older summary says so, and
    /// writes the summary again shortly.
    fn mark_edited(&self, conn: &Connection, note_id: i64) {
        if let Err(e) = store::mark_edited(conn, note_id, chrono::Utc::now().timestamp()) {
            error!("Couldn't note a transcript edit: {e}");
        }
        self.summary_soon(note_id);
    }

    /// Writes the summary again `RESUMMARISE_AFTER` the last correction, so
    /// it, the next steps and a title it gave follow the fixed words. Only
    /// for a note that has a summary, when Notes may use an AI.
    fn summary_soon(&self, note_id: i64) {
        if notes_ai(&self.app).is_err() || current_note() == Some(note_id) {
            return;
        }
        match self.get(note_id) {
            Ok(Some(note)) if !note.summary.trim().is_empty() => {}
            _ => return,
        }
        let mark = SUMMARY_DUE_NEXT.fetch_add(1, Ordering::Relaxed);
        {
            let mut due = lock(&SUMMARY_DUE);
            due.retain(|(id, _)| *id != note_id);
            due.push((note_id, mark));
        }
        let app = self.app.clone();
        tauri::async_runtime::spawn(async move {
            tokio::time::sleep(RESUMMARISE_AFTER).await;
            {
                let mut due = lock(&SUMMARY_DUE);
                // A later correction waits on its own.
                if !due.contains(&(note_id, mark)) {
                    return;
                }
                due.retain(|(id, _)| *id != note_id);
            }
            update_summary(&app, note_id).await;
        });
    }

    /// Corrects a line's words, or who said it.
    pub fn edit_line(
        &self,
        line_id: i64,
        who: Speaker,
        speaker: Option<i64>,
        text: &str,
    ) -> Result<LineEdit> {
        let conn = self.conn()?;
        let before = store::line(&conn, line_id)?.ok_or_else(|| anyhow!("That line is gone"))?;
        let line = store::update_line(&conn, line_id, who, speaker, text)?;
        self.mark_edited(&conn, line.note_id);
        let _ = NoteLineChanged { line: line.clone() }.emit(&self.app);
        self.changed();
        let threshold = get_settings(&self.app).word_correction_threshold;
        let fix = match learn_rules::find_edits(&before.text, &line.text, threshold)
            .into_iter()
            .next()
        {
            Some(edit) => {
                // A real word ("Neon" for "Inyon") isn't wrong everywhere it
                // appears, so it isn't offered for every line; Find misheard
                // words reads each sentence instead.
                let ordinary = crate::spelling::is_word(edit.heard.trim());
                let others = store::lines(&conn, line.note_id)?
                    .into_iter()
                    .filter(|l| {
                        !ordinary
                            && l.id != line_id
                            && notes_rules::replace_words(&l.text, &edit.heard, &edit.word)
                                .is_some()
                    })
                    .map(|l| l.id)
                    .collect();
                Some(WordFix {
                    note_id: line.note_id,
                    heard: edit.heard,
                    word: edit.word,
                    others,
                    kind: None,
                })
            }
            None => None,
        };
        Ok(LineEdit { line, fix })
    }

    /// Adds words picked out of a transcript to the Dictionary: `word` as
    /// it should be written, `heard` as the model wrote it, fixed in every
    /// line of the note that has it.
    pub fn add_word(
        &self,
        note_id: i64,
        heard: &str,
        word: &str,
        kind: Option<WordKind>,
    ) -> Result<WordFixed> {
        // Punctuation at either end of a selection isn't part of the word.
        let (heard, word) = (
            dictionary_store::clean_heard(heard),
            dictionary_store::clean_heard(word),
        );
        let (heard, word) = (heard.as_str(), word.as_str());
        if word.is_empty() || heard.is_empty() {
            return Err(anyhow!("Type the word as it should be written"));
        }
        let others = store::lines(&self.conn()?, note_id)?
            .into_iter()
            .filter(|l| {
                notes_rules::replace_words(&l.text, heard, word).is_some_and(|t| t != l.text)
            })
            .map(|l| l.id)
            .collect();
        self.fix_word(
            &WordFix {
                note_id,
                heard: heard.trim().to_string(),
                word: word.to_string(),
                others,
                kind,
            },
            true,
        )
    }

    /// Fixes a corrected word in the note's other lines and, if asked,
    /// teaches it to the Dictionary.
    pub fn fix_word(&self, fix: &WordFix, learn: bool) -> Result<WordFixed> {
        let conn = self.conn()?;
        let mut originals = Vec::new();
        for &id in &fix.others {
            let Some(line) = store::line(&conn, id)? else {
                continue;
            };
            if line.note_id != fix.note_id {
                continue;
            }
            let Some(text) = notes_rules::replace_words(&line.text, &fix.heard, &fix.word) else {
                continue;
            };
            let changed = store::update_line(&conn, id, line.who, line.speaker, &text)?;
            let _ = NoteLineChanged { line: changed }.emit(&self.app);
            originals.push(line);
        }
        let learned = if learn {
            let dictionary = self
                .app
                .try_state::<Arc<DictionaryManager>>()
                .ok_or_else(|| anyhow!("The Dictionary isn't ready"))?;
            let word = dictionary_store::clean_word(&fix.word);
            let heard = fix.heard.trim();
            let heard = (!heard.is_empty() && !heard.eq_ignore_ascii_case(&word)).then_some(heard);
            let mut learned =
                dictionary.learn(&word, heard, DictionarySource::Fixed, false, None)?;
            if let Some(kind) = fix.kind.filter(|k| learned.entry.kind != Some(*k)) {
                learned.entry = dictionary.set_kind(learned.entry.id, Some(kind))?;
            }
            Some(learned)
        } else {
            None
        };
        if !originals.is_empty() {
            self.mark_edited(&conn, fix.note_id);
            self.changed();
        }
        Ok(WordFixed {
            lines: originals.len() as u32,
            learned: learned.is_some(),
            undo_token: stash_undo(FixUndo {
                lines: originals,
                learned,
            }),
        })
    }

    /// Applies the AI's fixes that were accepted, as one change for Undo.
    pub fn apply_fixes(&self, note_id: i64, fixes: &[SuggestedFix]) -> Result<WordFixed> {
        let conn = self.conn()?;
        // A line can have more than one fix; each applies to the text so far.
        let mut changed: Vec<(NoteLine, String)> = Vec::new();
        for fix in fixes {
            let i = match changed.iter().position(|(l, _)| l.id == fix.line_id) {
                Some(i) => i,
                None => match store::line(&conn, fix.line_id)? {
                    Some(line) if line.note_id == note_id => {
                        let text = line.text.clone();
                        changed.push((line, text));
                        changed.len() - 1
                    }
                    _ => continue,
                },
            };
            let entry = &mut changed[i];
            if let Some(text) = notes_rules::replace_words(&entry.1, &fix.heard, &fix.word) {
                entry.1 = text;
            }
        }
        let mut originals = Vec::new();
        for (line, text) in changed {
            if text == line.text {
                continue;
            }
            let after = store::update_line(&conn, line.id, line.who, line.speaker, &text)?;
            let _ = NoteLineChanged { line: after }.emit(&self.app);
            originals.push(line);
        }
        if !originals.is_empty() {
            self.mark_edited(&conn, note_id);
            self.changed();
        }
        Ok(WordFixed {
            lines: originals.len() as u32,
            learned: false,
            undo_token: stash_undo(FixUndo {
                lines: originals,
                learned: None,
            }),
        })
    }

    pub fn undo_fix_word(&self, undo_token: u32) -> Result<()> {
        let undo = {
            let mut stash = lock(&FIX_UNDO);
            let i = stash
                .iter()
                .position(|(t, _)| *t == undo_token)
                .ok_or_else(|| anyhow!("That fix can no longer be undone"))?;
            stash.remove(i).1
        };
        let conn = self.conn()?;
        for line in &undo.lines {
            let back = store::update_line(&conn, line.id, line.who, line.speaker, &line.text)?;
            let _ = NoteLineChanged { line: back }.emit(&self.app);
        }
        if let Some(line) = undo.lines.first() {
            self.mark_edited(&conn, line.note_id);
        }
        if let Some(learned) = &undo.learned {
            if let Some(dictionary) = self.app.try_state::<Arc<DictionaryManager>>() {
                dictionary.unlearn(learned)?;
            }
        }
        self.changed();
        Ok(())
    }

    /// Names one of the note's voices; an empty name goes back to
    /// "Speaker 2". A name keeps a clip of the voice, so later meetings
    /// recognise it.
    pub fn name_speaker(&self, note_id: i64, speaker: i64, name: &str) -> Result<()> {
        store::name_speaker(&self.conn()?, note_id, speaker, name)?;
        self.changed();
        // A name for the whole other side has no one voice to keep.
        if speaker != store::THEM_SIDE && !name.trim().is_empty() {
            if let Some(audio) = self.voice_audio(note_id)? {
                let (app, name) = (self.app.clone(), name.to_string());
                std::thread::spawn(move || {
                    if let Err(e) = crate::speakers::remember(&app, note_id, speaker, &name, &audio)
                    {
                        warn!("Couldn't save the voice: {e}");
                    }
                });
            }
        }
        Ok(())
    }

    /// The audio a note's voices are heard in: while it records, the side
    /// with the voices (the call in a meeting); after, the recording.
    fn voice_audio(&self, note_id: i64) -> Result<Option<PathBuf>> {
        if current_note() == Some(note_id) {
            let note = self
                .get(note_id)?
                .ok_or_else(|| anyhow!("That note is gone"))?;
            let side = match note.kind {
                NoteKind::Meeting => Speaker::Them,
                NoteKind::Memo => Speaker::You,
            };
            let track = self.track_path(note_id, side);
            return Ok(track.exists().then_some(track));
        }
        self.audio_file(note_id)
    }

    /// Deletes a line; returns it for Undo.
    pub fn delete_line(&self, line_id: i64) -> Result<NoteLine> {
        let conn = self.conn()?;
        let line = store::line(&conn, line_id)?.ok_or_else(|| anyhow!("That line is gone"))?;
        store::remove_line(&conn, line_id)?;
        self.mark_edited(&conn, line.note_id);
        let _ = NoteLineRemoved {
            note_id: line.note_id,
            line_id,
        }
        .emit(&self.app);
        self.changed();
        Ok(line)
    }

    pub fn restore_line(&self, line: &NoteLine) -> Result<()> {
        let conn = self.conn()?;
        store::restore_line(&conn, line)?;
        self.mark_edited(&conn, line.note_id);
        let _ = NoteLineAdded { line: line.clone() }.emit(&self.app);
        self.changed();
        Ok(())
    }

    pub fn set_action_done(&self, action_id: i64, done: bool) -> Result<()> {
        store::set_action_done(&self.conn()?, action_id, done)?;
        self.changed();
        Ok(())
    }

    /// The audio file to play, if it is still there.
    pub fn audio_file(&self, id: i64) -> Result<Option<PathBuf>> {
        let Some(note) = self.get(id)? else {
            return Ok(None);
        };
        Ok(note
            .audio_file
            .map(|f| self.dir.join(f))
            .filter(|p| p.exists()))
    }

    /// The note as HTML for Google Docs or Word, with its Markdown for apps
    /// that only take text.
    pub fn formatted(&self, id: i64) -> Result<(String, String)> {
        let note = self.get(id)?.ok_or_else(|| anyhow!("That note is gone"))?;
        let html = store::html(&note, &when(&note), &get_settings(&self.app).your_name);
        Ok((html, self.markdown(id)?))
    }

    /// The note as a Word file with its transcript, which Google Docs opens
    /// with the same formatting.
    pub fn docx(&self, id: i64) -> Result<Vec<u8>> {
        let note = self.get(id)?.ok_or_else(|| anyhow!("That note is gone"))?;
        let lines = self.lines(id)?;
        let me = get_settings(&self.app).your_name;
        // Word shows no WebP, so each screenshot goes in as a JPEG.
        let pictures: Vec<(i64, Vec<u8>)> = note
            .shots
            .iter()
            .take(WORD_PICTURES)
            .filter_map(|s| Some((s.id, crate::note_shots::as_jpeg(&self.dir, s)?)))
            .collect();
        store::docx(&note, &when(&note), &lines, ("You", "Them", &me), &pictures)
    }

    pub fn markdown(&self, id: i64) -> Result<String> {
        let note = self.get(id)?.ok_or_else(|| anyhow!("That note is gone"))?;
        let lines = self.lines(id)?;
        let me = get_settings(&self.app).your_name;
        Ok(store::markdown(&note, &lines, ("You", "Them", &me)))
    }

    /// Removes a note to Recently deleted, where it keeps its audio for
    /// `trash_store::KEEP_DAYS`.
    pub fn delete(&self, id: i64) -> Result<Option<DeletedRecording>> {
        if current_note() == Some(id) {
            return Err(anyhow!("Stop the recording before deleting it"));
        }
        let mut conn = self.conn()?;
        let deleted = store::delete(&mut conn, id)?;
        if let Some(d) = &deleted {
            if let Err(e) = self.trash(&conn, id, d) {
                // Never gone with no way back: put it back and say so.
                store::restore(&mut conn, d)?;
                return Err(e);
            }
            crate::trash::changed(&self.app);
        }
        self.changed();
        Ok(deleted)
    }

    /// Keeps a deleted note in Recently deleted.
    fn trash(&self, conn: &Connection, id: i64, d: &DeletedRecording) -> Result<()> {
        let text = if d.note.summary.trim().is_empty() {
            d.lines
                .iter()
                .map(|l| l.text.as_str())
                .take(6)
                .collect::<Vec<_>>()
                .join(" ")
        } else {
            d.note.summary.clone()
        };
        trash_store::put(
            conn,
            &NewTrash {
                kind: TrashKind::Note,
                item_id: id,
                title: &d.note.title,
                preview: &trash_store::preview(&text),
                duration_ms: Some(d.note.duration_ms),
                payload: serde_json::to_string(d)?,
            },
            chrono::Utc::now().timestamp(),
        )?;
        Ok(())
    }

    /// Puts a deleted note back, from the toast's Undo or Recently deleted.
    pub fn restore(&self, deleted: &DeletedRecording) -> Result<()> {
        let mut conn = self.conn()?;
        store::restore(&mut conn, deleted)?;
        // Deleted while its summary was being written: that work stopped
        // with it, so it mustn't come back stuck on "Summarising".
        if deleted.note.status != NoteStatus::Ready && current_note() != Some(deleted.note.id) {
            store::set_status(&conn, deleted.note.id, NoteStatus::Ready)?;
        }
        trash_store::forget(&conn, TrashKind::Note, deleted.note.id)?;
        crate::trash::changed(&self.app);
        self.changed();
        Ok(())
    }

    /// Merges `a` and `b` into the one that started first, as one meeting
    /// (a call that dropped and came back): the later one's audio follows a
    /// second of silence, its transcript moves along with it, and the
    /// summary is written again. Returns both as they were, for Undo.
    pub fn merge(&self, a: i64, b: i64) -> Result<MergedNotes> {
        let (Some(a), Some(b)) = (self.get(a)?, self.get(b)?) else {
            return Err(anyhow!("That note is gone"));
        };
        for n in [&a, &b] {
            if current_note() == Some(n.id) || n.status == NoteStatus::Recording {
                return Err(anyhow!("Stop the recording before merging it"));
            }
        }
        let (earlier, later) = if (b.started_at, b.id) < (a.started_at, a.id) {
            (b, a)
        } else {
            (a, b)
        };
        let path_of = |n: &Note| {
            n.audio_file
                .as_ref()
                .map(|f| self.dir.join(f))
                .filter(|p| p.exists())
        };
        let (first, second) = (path_of(&earlier), path_of(&later));
        let gap = MERGE_GAP_MS;
        let (offset_ms, duration_ms, audio_file) = match (&first, &second) {
            (Some(first), Some(second)) => {
                let out = self.audio_path(earlier.id);
                let tmp = out.with_extension("wav.part");
                let (first_ms, total_ms) =
                    join_wavs(first, second, gap, &tmp).inspect_err(|_| {
                        let _ = std::fs::remove_file(&tmp);
                    })?;
                std::fs::rename(first, self.premerge_path(earlier.id))?;
                std::fs::rename(&tmp, &out)?;
                (first_ms + gap, total_ms, Some(file_name(&out)))
            }
            // The later note's audio is gone: its lines still follow on.
            (Some(first), None) => {
                let first_ms = hound::WavReader::open(first)?.len() as i64 * 1000 / RATE as i64;
                let offset = first_ms + gap;
                (
                    offset,
                    offset + later.duration_ms,
                    earlier.audio_file.clone(),
                )
            }
            // With no audio to put it after, the later audio can't be kept.
            (None, _) => {
                let offset = earlier.duration_ms + gap;
                (offset, offset + later.duration_ms, None)
            }
        };
        let merged = self.conn().and_then(|mut c| {
            store::merge(
                &mut c,
                earlier.id,
                later.id,
                offset_ms,
                duration_ms,
                audio_file.as_deref(),
            )
        });
        let mut merged = match merged {
            Ok(m) => m,
            Err(e) => {
                // Nothing changed in the notes: the audio goes back too.
                if let (Some(first), Some(_)) = (&first, &second) {
                    let _ = std::fs::remove_file(self.audio_path(earlier.id));
                    let _ = std::fs::rename(self.premerge_path(earlier.id), first);
                }
                return Err(e);
            }
        };
        merged.joined_audio = first.is_some() && second.is_some();
        info!("Merged note {} into note {}", later.id, earlier.id);
        self.forget_merge_audio_later(&merged);
        crate::calls::note_merged(&self.app, later.id, earlier.id);
        self.changed();
        Ok(merged)
    }

    /// Puts two merged notes back as they were, audio included, while the
    /// audio set aside by the merge is still there.
    pub fn unmerge(&self, before: &MergedNotes) -> Result<()> {
        let kept = before.kept.note.id;
        if current_note() == Some(kept) {
            return Err(anyhow!("Stop the recording first"));
        }
        let premerge = self.premerge_path(kept);
        if before.joined_audio && !premerge.exists() {
            return Err(anyhow!("Undo has run out for this merge"));
        }
        if premerge.exists() {
            let _ = std::fs::remove_file(self.audio_path(kept));
            // Back under its own name, which the note keeps.
            let own = before
                .kept
                .note
                .audio_file
                .as_deref()
                .map(Path::new)
                .filter(|p| p.file_name() == Some(p.as_os_str()))
                .map_or_else(|| self.audio_path(kept), |p| self.dir.join(p));
            std::fs::rename(&premerge, own)?;
        }
        store::unmerge(&mut self.conn()?, before)?;
        info!(
            "Undid merging note {} into note {kept}",
            before.merged.note.id
        );
        self.changed();
        Ok(())
    }

    /// The first note's own audio while a merge can still be undone.
    fn premerge_path(&self, id: i64) -> PathBuf {
        self.dir.join(format!("note-{id}-premerge.wav"))
    }

    /// Once Undo has gone, the audio a merge set aside goes: the first
    /// note's own recording and the merged note's. A restart's sweep takes
    /// whatever is left.
    fn forget_merge_audio_later(&self, merged: &MergedNotes) {
        let app = self.app.clone();
        let (kept, gone) = (merged.kept.note.id, merged.merged.clone());
        std::thread::spawn(move || {
            std::thread::sleep(MERGE_UNDO_FOR);
            let m = manager(&app);
            if m.get(gone.note.id).ok().flatten().is_some() {
                return;
            }
            let _ = std::fs::remove_file(m.premerge_path(kept));
            m.remove_deleted_audio(&gone);
        });
    }

    /// Removes the audio of a note that leaves Recently deleted for good.
    pub(crate) fn remove_deleted_audio(&self, deleted: &DeletedRecording) {
        let id = deleted.note.id;
        let mut files = vec![self.audio_path(id), self.track_path(id, Speaker::You)];
        files.push(self.track_path(id, Speaker::Them));
        if let Some(file) = &deleted.note.audio_file {
            // A bare file name in the recordings folder, never a path.
            let path = Path::new(file);
            if path.file_name() == Some(path.as_os_str()) {
                files.push(self.dir.join(path));
            }
        }
        for file in files {
            match std::fs::remove_file(&file) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => debug!("Couldn't remove a deleted note's audio: {e}"),
            }
        }
        // Its screenshots go with it.
        let pictures: Vec<String> = deleted.note.shots.iter().map(|s| s.file.clone()).collect();
        crate::note_shots::remove_pictures(&self.dir, &pictures);
    }

    /// Saves a line, unless it's the microphone hearing the call through the
    /// speakers; a call line drops the microphone's echo of it. `words` are
    /// the model's, timed from the start of the utterance; the line keeps
    /// when each of its final words was said.
    fn save_line(
        &self,
        note_id: i64,
        meeting: bool,
        who: Speaker,
        utterance: &Utterance,
        text: &str,
        words: &[notes_rules::TimedWord],
    ) -> Result<()> {
        let conn = self.conn()?;
        let (at, end) = (utterance.start_ms(), utterance.end_ms());
        if meeting {
            let other = match who {
                Speaker::You => Speaker::Them,
                Speaker::Them => Speaker::You,
            };
            for line in store::lines_near(&conn, note_id, other, at - 2_000, end + 2_000)? {
                let theirs = (line.text.as_str(), line.at_ms, line.end_ms);
                match who {
                    Speaker::You if notes_rules::is_echo((text, at, end), theirs) => {
                        debug!("Dropped a microphone line that echoed the call");
                        return Ok(());
                    }
                    Speaker::Them if notes_rules::is_echo(theirs, (text, at, end)) => {
                        store::remove_line(&conn, line.id)?;
                        let _ = NoteLineRemoved {
                            note_id,
                            line_id: line.id,
                        }
                        .emit(&self.app);
                    }
                    _ => {}
                }
            }
        }
        let word_ms = (!words.is_empty()).then(|| {
            let heard: Vec<notes_rules::TimedWord> = words
                .iter()
                .map(|(w, s, e)| (w.clone(), at + s, at + e))
                .collect();
            notes_rules::align_words(&heard, text, at, end)
        });
        let line = store::add_timed_line(&conn, note_id, at, end, who, text, word_ms)?;
        let _ = NoteLineAdded { line }.emit(&self.app);
        Ok(())
    }
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|f| f.to_string_lossy().into_owned())
        .unwrap_or_default()
}

pub fn manager(app: &AppHandle) -> Arc<NotesManager> {
    app.state::<Arc<NotesManager>>().inner().clone()
}

/* ------------------------------------------------------------ recording */

/// Recorded time, without pauses.
struct Clock {
    started: Instant,
    paused_for: Duration,
    paused_at: Option<Instant>,
}

impl Clock {
    fn elapsed(&self) -> Duration {
        let now = self.paused_at.unwrap_or_else(Instant::now);
        now.saturating_duration_since(self.started)
            .saturating_sub(self.paused_for)
    }
}

/// A level that the tracks raise and the ticker lets fall.
#[derive(Default)]
struct Level(AtomicU32);

impl Level {
    fn raise(&self, value: f32) {
        // Levels are never negative, and non-negative floats order like
        // their bits.
        self.0
            .fetch_max(value.max(0.0).to_bits(), Ordering::Relaxed);
    }

    fn take(&self) -> f32 {
        f32::from_bits(self.0.swap(0f32.to_bits(), Ordering::Relaxed))
    }
}

/// What correcting a line came to: the line, and the word it swapped, if
/// it swapped one, for fixing elsewhere in the note or the Dictionary.
#[derive(Clone, Debug, Serialize, Type)]
pub struct LineEdit {
    pub line: NoteLine,
    pub fix: Option<WordFix>,
}

/// A word corrected in one line.
#[derive(Clone, Debug, Serialize, Deserialize, Type)]
pub struct WordFix {
    pub note_id: i64,
    /// What the model wrote.
    pub heard: String,
    /// What it should be.
    pub word: String,
    /// The note's other lines with the same miss.
    pub others: Vec<i64>,
    /// What the word is, when it was said.
    #[serde(default)]
    pub kind: Option<WordKind>,
}

/// What fixing a word across a note came to.
#[derive(Clone, Debug, Serialize, Type)]
pub struct WordFixed {
    /// Pass to `undo_note_word_fix`.
    pub undo_token: u32,
    pub lines: u32,
    pub learned: bool,
}

struct FixUndo {
    lines: Vec<NoteLine>,
    learned: Option<Learned>,
}

/// Recent word fixes, for Undo; the oldest go first.
static FIX_UNDO: Mutex<Vec<(u32, FixUndo)>> = Mutex::new(Vec::new());
const FIX_UNDO_KEEP: usize = 10;

/// Keeps a fix for Undo; returns its token.
fn stash_undo(undo: FixUndo) -> u32 {
    let mut stash = lock(&FIX_UNDO);
    let token = stash.last().map_or(1, |(t, _)| t + 1);
    stash.push((token, undo));
    if stash.len() > FIX_UNDO_KEEP {
        stash.remove(0);
    }
    token
}

/// A word the AI thinks was misheard, for review before it's applied.
#[derive(Clone, Debug, Serialize, Deserialize, Type)]
pub struct SuggestedFix {
    pub line_id: i64,
    pub at_ms: i64,
    pub heard: String,
    pub word: String,
    /// The line as it reads now.
    pub text: String,
}

/// What a recording shares between its threads.
struct Shared {
    clock: Mutex<Clock>,
    paused: AtomicBool,
    pending: AtomicU32,
    /// A preview is queued or being transcribed.
    previewing: AtomicBool,
    you: Level,
    them: Level,
    stop_ticker: AtomicBool,
    /// The recording stops at this length in milliseconds; 0 is no limit.
    /// Keep recording on the bar's question moves it on.
    limit_ms: AtomicU64,
}

impl Shared {
    fn elapsed(&self) -> Duration {
        self.clock
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .elapsed()
    }
}

struct MicSink {
    tx: Sender<Vec<f32>>,
    shared: Arc<Shared>,
}

impl Sink for MicSink {
    fn process_chunk(&mut self, chunk: AudioChunk<'_>) {
        if self.shared.paused.load(Ordering::Relaxed) {
            return;
        }
        let real = chunk.valid_frames * chunk.channels as usize;
        let _ = self.tx.send(chunk.samples[..real].to_vec());
    }
}

struct Job {
    who: Speaker,
    utterance: Utterance,
    /// The line so far, for the live transcript: shown, not saved.
    preview: bool,
}

struct Session {
    info: SessionInfo,
    shared: Arc<Shared>,
    recorder: Recorder<MicSink>,
    capture: Option<Capture>,
    tracks: Vec<JoinHandle<Result<u64>>>,
    transcriber: JoinHandle<(u32, u32)>,
}

/// After Stop, while the last lines are transcribed.
struct Finishing {
    info: SessionInfo,
    shared: Arc<Shared>,
}

static SESSION: Mutex<Option<Session>> = Mutex::new(None);
static FINISHING: Mutex<Option<Finishing>> = Mutex::new(None);

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Recording now.
pub fn is_recording() -> bool {
    lock(&SESSION).is_some()
}

/// Recording, or transcribing the end of a recording.
pub fn is_busy() -> bool {
    is_recording() || lock(&FINISHING).is_some()
}

/// The note being recorded and how far into it the recording is, in
/// milliseconds; None when nothing records.
pub fn recording_position() -> Option<(i64, i64)> {
    lock(&SESSION)
        .as_ref()
        .map(|s| (s.info.note_id, s.shared.elapsed().as_millis() as i64))
}

fn current_note() -> Option<i64> {
    lock(&SESSION)
        .as_ref()
        .map(|s| s.info.note_id)
        .or_else(|| lock(&FINISHING).as_ref().map(|f| f.info.note_id))
}

/// The recording in progress, with its clock up to date.
pub fn session() -> Option<SessionInfo> {
    let fresh = |info: &SessionInfo, shared: &Shared| SessionInfo {
        elapsed_ms: shared.elapsed().as_millis() as i64,
        paused: shared.paused.load(Ordering::Relaxed),
        pending: shared.pending.load(Ordering::Relaxed),
        max_ms: shared.limit_ms.load(Ordering::Relaxed) as i64,
        ..info.clone()
    };
    if let Some(s) = lock(&SESSION).as_ref() {
        return Some(fresh(&s.info, &s.shared));
    }
    lock(&FINISHING).as_ref().map(|f| fresh(&f.info, &f.shared))
}

/// The bar's Notes pill shows while a recording runs and its side panel
/// is closed.
/// The bar's Notes pill shows while notes record with the panel closed,
/// unless the bubble is on: then the bubble shows them instead.
pub fn refresh_pill(app: &AppHandle) {
    let recording = session().is_some_and(|s| s.phase == SessionPhase::Recording);
    crate::overlay::set_notes_pill(
        app,
        recording && !crate::notes_panel::is_open() && !crate::bubble::takes_dictation(app),
    );
}

fn announce(app: &AppHandle) {
    let session = session();
    refresh_pill(app);
    // The panel goes with the recording.
    if session.is_none() && crate::notes_panel::is_open() {
        crate::notes_panel::hide(app);
    }
    let _ = NotesSessionChanged { session }.emit(app);
}

fn default_title(kind: NoteKind) -> String {
    let when = chrono::Local::now().format("%b %-d, %-I:%M %p");
    match kind {
        NoteKind::Meeting => format!("Meeting · {when}"),
        NoteKind::Memo => format!("Voice memo · {when}"),
    }
}

/// The microphone's device id from its name, else the next in your order
/// that's plugged in, else the system default.
fn microphone_device(name: Option<&str>, order: &[String]) -> Option<String> {
    let devices = handy_recorder::list_input_devices().ok()?;
    let present: Vec<&str> = devices.iter().map(|d| d.name.as_str()).collect();
    let name = crate::mic_rules::pick_microphone(name, order, &present)?;
    devices.into_iter().find(|d| d.name == name).map(|d| d.id)
}

/// Starts a recording.
pub fn start(app: &AppHandle, options: StartNotes) -> Result<Note> {
    let mut slot = lock(&SESSION);
    if slot.is_some() {
        return Err(anyhow!("A recording is already running"));
    }
    if lock(&FINISHING).is_some() {
        return Err(anyhow!(
            "The last recording is still being saved; try again in a moment"
        ));
    }
    let settings = get_settings(app);
    if settings.selected_model.is_empty() {
        return Err(anyhow!("Download a speech model in Models first"));
    }
    // Settings › Context & calls › Stop recording after; 0 is no limit.
    let max = (settings.calls.max_minutes > 0)
        .then(|| Duration::from_secs(settings.calls.max_minutes as u64 * 60));
    let m = manager(app);
    let shared = Arc::new(Shared {
        clock: Mutex::new(Clock {
            started: Instant::now(),
            paused_for: Duration::ZERO,
            paused_at: None,
        }),
        paused: AtomicBool::new(false),
        pending: AtomicU32::new(0),
        previewing: AtomicBool::new(false),
        you: Level::default(),
        them: Level::default(),
        stop_ticker: AtomicBool::new(false),
        limit_ms: AtomicU64::new(max.map_or(0, |m| m.as_millis() as u64)),
    });

    let microphone = options
        .microphone
        .clone()
        .or_else(|| settings.selected_microphone.clone());
    let recorder: Recorder<MicSink> = Recorder::open(RecorderConfig {
        device: microphone_device(microphone.as_deref(), &settings.microphone_order),
        ..RecorderConfig::speech()
    })
    .map_err(|e| anyhow!("The microphone didn't open: {e}"))?;
    let microphone = recorder.info().device.name.clone();

    let (them_tx, them_rx) = channel::<Vec<f32>>();
    let capture = match options.kind {
        NoteKind::Meeting => {
            let source = options.app_pid.map_or(Source::Everything, Source::App);
            let shared = Arc::clone(&shared);
            let capture = loopback::start(source, move |samples| {
                if !shared.paused.load(Ordering::Relaxed) {
                    let _ = them_tx.send(samples.to_vec());
                }
            })
            .map_err(|e| anyhow!("System audio didn't start: {e}"))?;
            Some(capture)
        }
        NoteKind::Memo => {
            drop(them_tx);
            None
        }
    };
    // Telling voices apart needs the speaker model; the first meeting
    // fetches it, so the passes start once it lands.
    if capture.is_some() && settings.notes_speakers && !crate::speakers::is_downloaded(app) {
        let app = app.clone();
        tauri::async_runtime::spawn(async move {
            let _ = crate::speakers::download(&app).await;
        });
    }
    let app_info = options
        .app_pid
        .filter(|_| capture.as_ref().is_some_and(|c| !c.fallback))
        .and_then(crate::context::app_for_process);

    let on_calendar = (options.kind == NoteKind::Meeting)
        .then(|| crate::calendar::meeting_now(app))
        .flatten();
    let title = options
        .title
        .as_deref()
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map(str::to_string)
        // A meeting on the calendar names the note, unless the calendar
        // says only that the time is taken.
        .or_else(|| {
            on_calendar
                .as_ref()
                .and_then(|m| m.name().map(str::to_string))
        })
        .unwrap_or_else(|| default_title(options.kind));
    let started_at = chrono::Utc::now().timestamp();
    let note = store::create(
        &m.conn()?,
        &NewNote {
            title: &title,
            kind: options.kind,
            app: app_info.as_ref().map(|a| a.name.as_str()),
            app_path: app_info.as_ref().map(|a| a.exe_path.as_str()),
            microphone: Some(&microphone),
            system_audio: capture.as_ref().map(|c| c.name.as_str()),
            started_at,
        },
    )?;
    if let Some(link) = on_calendar.as_ref().and_then(|m| m.link.as_deref()) {
        if let Err(e) = store::set_link(&m.conn()?, note.id, link) {
            warn!("Couldn't keep the meeting's link: {e}");
        }
    }
    // Who was invited, for the summary to name; you aren't among them.
    let me = get_settings(app).your_name;
    let invited = on_calendar.map(|m| {
        m.people
            .into_iter()
            .filter(|p| !notes_rules::is_you(p, &me))
            .collect::<Vec<_>>()
    });
    if let Some(people) = invited.filter(|p| !p.is_empty()) {
        if let Err(e) = store::set_attendees(&m.conn()?, note.id, &people) {
            warn!("Couldn't keep who was invited: {e}");
        }
    }
    let meeting = options.kind == NoteKind::Meeting;

    let (jobs_tx, jobs_rx) = channel::<Job>();
    let transcriber = {
        let app = app.clone();
        let shared = Arc::clone(&shared);
        std::thread::Builder::new()
            .name("notes-transcribe".into())
            .spawn(move || transcribe_lines(&app, note.id, meeting, jobs_rx, &shared))?
    };
    let (mic_tx, mic_rx) = channel::<Vec<f32>>();
    let mut tracks = vec![spawn_track(
        app,
        Speaker::You,
        m.track_path(note.id, Speaker::You),
        mic_rx,
        false,
        &shared,
        jobs_tx.clone(),
    )?];
    if capture.is_some() {
        tracks.push(spawn_track(
            app,
            Speaker::Them,
            m.track_path(note.id, Speaker::Them),
            them_rx,
            true,
            &shared,
            jobs_tx.clone(),
        )?);
    }
    drop(jobs_tx);
    if let Err(e) = recorder.start(MicSink {
        tx: mic_tx,
        shared: Arc::clone(&shared),
    }) {
        let _ = store::delete(&mut m.conn()?, note.id);
        return Err(anyhow!("The microphone didn't start: {}", e.error));
    }

    let info = SessionInfo {
        note_id: note.id,
        kind: options.kind,
        title,
        started_at,
        phase: SessionPhase::Recording,
        paused: false,
        elapsed_ms: 0,
        pending: 0,
        microphone,
        system_audio: capture.as_ref().map(|c| c.name.clone()),
        system_fallback: capture.as_ref().is_some_and(|c| c.fallback),
        max_ms: max.map_or(0, |m| m.as_millis() as i64),
    };
    info!(
        "Notes started: {:?}{}",
        options.kind,
        info.system_audio
            .as_deref()
            .map(|s| format!(" with {s}"))
            .unwrap_or_default()
    );
    spawn_ticker(app, Arc::clone(&shared), meeting);
    spawn_speaker_passes(app, note.id, meeting, Arc::clone(&shared));
    if meeting {
        spawn_call_people(app, note.id, Arc::clone(&shared));
        if settings.notes_capture_slides {
            spawn_slide_watch(
                app,
                note.id,
                app_info.as_ref().map(|a| a.exe_path.clone()),
                Arc::clone(&shared),
            );
        }
    }
    *slot = Some(Session {
        info,
        shared,
        recorder,
        capture,
        tracks,
        transcriber,
    });
    drop(slot);
    // Load the speech model now: previews never wait for a load, so without
    // this the live transcript stays empty until the first line ends.
    if let Some(tm) = app.try_state::<Arc<TranscriptionManager>>() {
        tm.initiate_model_load();
    }
    m.changed();
    announce(app);
    Ok(note)
}

/// Pauses or resumes the recording; paused time isn't recorded.
pub fn set_paused(app: &AppHandle, paused: bool) -> Result<()> {
    {
        let slot = lock(&SESSION);
        let s = slot
            .as_ref()
            .ok_or_else(|| anyhow!("Nothing is recording"))?;
        let mut clock = lock(&s.shared.clock);
        match (paused, clock.paused_at) {
            (true, None) => clock.paused_at = Some(Instant::now()),
            (false, Some(at)) => {
                clock.paused_for += at.elapsed();
                clock.paused_at = None;
            }
            _ => {}
        }
        s.shared.paused.store(paused, Ordering::Relaxed);
    }
    announce(app);
    Ok(())
}

/// Stops the recording; the note is ready once its last lines are
/// transcribed.
pub fn stop(app: &AppHandle) -> Result<()> {
    let session = lock(&SESSION)
        .take()
        .ok_or_else(|| anyhow!("Nothing is recording"))?;
    session.shared.stop_ticker.store(true, Ordering::Relaxed);
    crate::calls::notes_stopped(app);
    *lock(&FINISHING) = Some(Finishing {
        info: SessionInfo {
            phase: SessionPhase::Finishing,
            ..session.info.clone()
        },
        shared: Arc::clone(&session.shared),
    });
    announce(app);
    let app = app.clone();
    std::thread::spawn(move || {
        let after = finish(&app, session);
        // The next recording can start now; voices and the summary follow.
        *lock(&FINISHING) = None;
        announce(&app);
        crate::calls::notes_free(&app);
        match after {
            Some(after) if after.words.is_some() => ask_keep(&app, after),
            Some(after) => after.run(&app),
            None => {}
        }
    });
    Ok(())
}

/// A recording that looks started by mistake, waiting for Keep or Discard
/// on the bar. Left alone, it's kept.
static UNSURE: Mutex<Option<FollowUp>> = Mutex::new(None);
/// How long the bar asks before the note is kept.
const ASK_FOR: Duration = Duration::from_secs(15);

/// Whether a note waits for Keep or Discard.
pub fn is_unsure(note_id: i64) -> bool {
    lock(&UNSURE).as_ref().is_some_and(|a| a.note_id == note_id)
}

/// Asks on the bar whether to keep a recording with only a few words. The
/// summary and voices wait for the answer.
fn ask_keep(app: &AppHandle, after: FollowUp) {
    let note_id = after.note_id;
    let words = after.words.unwrap_or(0);
    // A question nobody answered before this one: that note stays.
    if let Some(older) = lock(&UNSURE).replace(after) {
        let app = app.clone();
        std::thread::spawn(move || older.run(&app));
    }
    info!("Notes heard only {words} words; asking whether to keep the note");
    crate::overlay::show_overlay_notice_for(
        app,
        &BarNotice::NoteShort { id: note_id, words },
        ASK_FOR.as_millis() as u64,
    );
    let app = app.clone();
    std::thread::spawn(move || {
        std::thread::sleep(ASK_FOR + Duration::from_secs(1));
        while crate::overlay::bar_held() {
            std::thread::sleep(Duration::from_millis(500));
        }
        if let Err(e) = answer_unsure(&app, note_id, true) {
            warn!("Couldn't keep the short note: {e}");
        }
    });
}

/// Keep or Discard for a note that looked started by mistake. Discarding
/// moves it to Recently deleted, so it can still come back.
pub fn answer_unsure(app: &AppHandle, note_id: i64, keep: bool) -> Result<()> {
    let after = {
        let mut unsure = lock(&UNSURE);
        if unsure.as_ref().is_some_and(|a| a.note_id == note_id) {
            unsure.take()
        } else {
            None
        }
    };
    // Answered already, or kept when the question timed out.
    let Some(after) = after else {
        return Ok(());
    };
    if keep {
        info!("Keeping the short note");
        let app = app.clone();
        std::thread::spawn(move || after.run(&app));
        return Ok(());
    }
    info!("Discarding a note started by mistake");
    if let Some(track) = &after.leftover {
        let _ = std::fs::remove_file(track);
    }
    manager(app).delete(note_id)?;
    Ok(())
}

/// Starts a meeting with the defaults, or stops the recording: the Start or
/// stop notes shortcut.
pub fn toggle(app: &AppHandle) {
    if !is_recording() && !get_settings(app).notes_enabled {
        debug!("Notes are off in Settings › Features");
        return;
    }
    let result = if is_recording() {
        stop(app)
    } else {
        let app_pid = loopback::audio_apps()
            .into_iter()
            .find(|a| a.call)
            .map(|a| a.pid);
        start(
            app,
            StartNotes {
                kind: NoteKind::Meeting,
                title: None,
                microphone: None,
                app_pid,
            },
        )
        .map(|_| ())
    };
    if let Err(e) = result {
        warn!("Start or stop notes: {e}");
        crate::overlay::show_overlay_notice(
            app,
            &BarNotice::NotesFailed {
                reason: e.to_string(),
            },
        );
    }
}

fn spawn_ticker(app: &AppHandle, shared: Arc<Shared>, meeting: bool) {
    let app = app.clone();
    std::thread::spawn(move || {
        // The limit the bar last asked about, so it asks once per limit.
        let mut asked = 0;
        while !shared.stop_ticker.load(Ordering::Relaxed) {
            std::thread::sleep(TICK);
            let elapsed = shared.elapsed();
            let _ = NotesTick {
                elapsed_ms: elapsed.as_millis() as i64,
                you: shared.you.take(),
                them: meeting.then(|| shared.them.take()),
                paused: shared.paused.load(Ordering::Relaxed),
                pending: shared.pending.load(Ordering::Relaxed),
            }
            .emit(&app);
            let limit = shared.limit_ms.load(Ordering::Relaxed);
            let ms = elapsed.as_millis() as u64;
            if limit > 0 && ms >= limit {
                info!("Notes reached the recording limit; stopping");
                let _ = stop(&app);
                break;
            }
            let warn = LIMIT_WARN.as_millis() as u64;
            if limit > 2 * warn && ms + warn >= limit && asked != limit {
                asked = limit;
                let minutes = (limit - ms).div_ceil(60_000);
                info!("Notes stop in {minutes} min; asking whether to keep recording");
                crate::overlay::show_overlay_notice_for(
                    &app,
                    &BarNotice::NoteLimit { minutes },
                    LIMIT_ASK_FOR.as_millis() as u64,
                );
            }
        }
    });
}

/// The bar asks whether to keep recording this long before the limit.
const LIMIT_WARN: Duration = Duration::from_secs(120);
/// How long the question stays on the bar.
const LIMIT_ASK_FOR: Duration = Duration::from_secs(60);
/// Keep recording moves the limit on by this much.
const KEEP_FOR: Duration = Duration::from_secs(30 * 60);

/// Keep recording, from the bar's question before the limit: the recording
/// runs another half hour.
pub fn keep_recording() -> Result<()> {
    let session = lock(&SESSION);
    let Some(s) = session.as_ref() else {
        return Err(anyhow!("No notes are recording"));
    };
    let limit = s.shared.limit_ms.load(Ordering::Relaxed);
    if limit > 0 {
        let next = limit + KEEP_FOR.as_millis() as u64;
        s.shared.limit_ms.store(next, Ordering::Relaxed);
        info!("Notes keep recording until {} min", next / 60_000);
    }
    Ok(())
}

/// One track: writes it to a WAV and cuts it into lines for the
/// transcriber.
/// The first live pass of the speaker model waits for this much talk.
const SPEAKERS_FIRST: Duration = Duration::from_secs(30);
/// Live passes are at least this far apart, and twice as far as the last
/// one took, so a long meeting never piles up work.
const SPEAKERS_EVERY: Duration = Duration::from_secs(40);

/// Tells the voices apart while the recording runs, so lines get their
/// speakers (and names you give, or saved voices it recognises) during the
/// call. Each pass reads the side with the voices as written so far.
fn spawn_speaker_passes(app: &AppHandle, note_id: i64, meeting: bool, shared: Arc<Shared>) {
    let app = app.clone();
    let side = if meeting { Speaker::Them } else { Speaker::You };
    let _ = std::thread::Builder::new()
        .name("notes-speakers".into())
        .spawn(move || {
            let m = manager(&app);
            let track = m.track_path(note_id, side);
            let mut wait = SPEAKERS_FIRST;
            let mut since = Instant::now();
            let mut heard = 0;
            while !shared.stop_ticker.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_secs(1));
                if shared.paused.load(Ordering::Relaxed) || since.elapsed() < wait {
                    continue;
                }
                let settings = get_settings(&app);
                if !settings.notes_speakers || !crate::speakers::is_downloaded(&app) {
                    continue;
                }
                // Only when the side has new lines to give out.
                let lines = m
                    .conn()
                    .and_then(|c| store::speaker_lines(&c, note_id, meeting.then_some(side)))
                    .map(|l| l.len())
                    .unwrap_or(0);
                if lines < 2 || lines == heard {
                    since = Instant::now();
                    wait = Duration::from_secs(10);
                    continue;
                }
                let started = Instant::now();
                match find_speakers_in(&app, note_id, &track, meeting.then_some(side), false) {
                    Ok(count) => debug!(
                        "Live speaker pass: {count} voices in {:?}",
                        started.elapsed()
                    ),
                    Err(e) => warn!("A live speaker pass failed: {e}"),
                }
                heard = lines;
                since = Instant::now();
                wait = SPEAKERS_EVERY.max(started.elapsed() * 2);
            }
        });
}

/// How often a meeting's note reads who is in the Meet call.
const PEOPLE_EVERY: Duration = Duration::from_secs(20);

/// While a meeting records, keeps the people a Meet window shows as seen in
/// the call, and adds them to the note's attendees: the summary names them,
/// and naming a voice offers them. You aren't kept.
fn spawn_call_people(app: &AppHandle, note_id: i64, shared: Arc<Shared>) {
    let app = app.clone();
    let _ = std::thread::Builder::new()
        .name("notes-people".into())
        .spawn(move || {
            let m = manager(&app);
            let mut seen: Vec<String> = Vec::new();
            let mut last: Option<Instant> = None;
            while !shared.stop_ticker.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_secs(1));
                if last.is_some_and(|t| t.elapsed() < PEOPLE_EVERY) {
                    continue;
                }
                last = Some(Instant::now());
                take_meet_link_and_name(&m, note_id);
                let me = get_settings(&app).your_name;
                let found: Vec<String> = crate::call_people::in_meet()
                    .into_iter()
                    .filter(|p| !notes_rules::is_you(p, &me))
                    .collect();
                if found
                    .iter()
                    .all(|p| seen.iter().any(|s| s.eq_ignore_ascii_case(p)))
                {
                    continue;
                }
                seen = notes_rules::merge_people([seen, found].iter().map(Vec::as_slice));
                let Ok(conn) = m.conn() else {
                    continue;
                };
                let Ok(Some(note)) = store::get(&conn, note_id) else {
                    continue;
                };
                let in_call = notes_rules::merge_people(
                    [note.seen.clone().unwrap_or_default(), seen.clone()]
                        .iter()
                        .map(Vec::as_slice),
                );
                if note.seen.as_ref() != Some(&in_call) {
                    if let Err(e) = store::set_seen(&conn, note_id, &in_call) {
                        warn!("Couldn't keep who was seen in the call: {e}");
                    }
                }
                let people = notes_rules::merge_people(
                    [note.attendees.clone(), seen.clone()]
                        .iter()
                        .map(Vec::as_slice),
                );
                if people != note.attendees {
                    match store::set_attendees(&conn, note_id, &people) {
                        Ok(()) => {
                            info!("{} people seen in the Meet call", seen.len());
                            m.changed();
                        }
                        Err(e) => warn!("Couldn't keep who is in the call: {e}"),
                    }
                }
            }
        });
}

/// Capture shared slides was turned on: a meeting recording now starts
/// keeping its slides.
pub fn capture_slides_turned_on(app: &AppHandle) {
    let found = lock(&SESSION)
        .as_ref()
        .filter(|s| s.info.kind == NoteKind::Meeting)
        .map(|s| (s.info.note_id, Arc::clone(&s.shared)));
    let Some((note_id, shared)) = found else {
        return;
    };
    let recorded = manager(app)
        .get(note_id)
        .ok()
        .flatten()
        .and_then(|n| n.app_path);
    spawn_slide_watch(app, note_id, recorded, shared);
}

/// While a meeting records with Settings › Context & calls › Capture
/// shared slides on, keeps the slides shared in the call window. The
/// thread sleeps between looks, and ends with the recording or when the
/// setting is turned off.
fn spawn_slide_watch(app: &AppHandle, note_id: i64, recorded: Option<String>, shared: Arc<Shared>) {
    let app = app.clone();
    let _ = std::thread::Builder::new()
        .name("notes-slides".into())
        .spawn(move || {
            crate::note_slides::watch(&app, note_id, recorded.as_deref(), || {
                if shared.stop_ticker.load(Ordering::Relaxed) {
                    return None;
                }
                Some((
                    shared.paused.load(Ordering::Relaxed),
                    shared.elapsed().as_millis() as i64,
                ))
            });
        });
}

/// When the calendar gave the note no link (a calendar that shares only
/// busy times, or a call that wasn't on it), the Meet window's title gives
/// the meeting code; when it shows the meeting's name, that names a note
/// still under its default title.
fn take_meet_link_and_name(m: &NotesManager, note_id: i64) {
    let Ok(Some(note)) = m.get(note_id) else {
        return;
    };
    let call = crate::call_people::meet_call();
    let Ok(conn) = m.conn() else {
        return;
    };
    let mut changed = false;
    if let Some(link) = call.link.filter(|_| note.link.is_none()) {
        match store::set_link(&conn, note_id, &link) {
            Ok(()) => {
                info!("Took the meeting's link from the Meet window");
                changed = true;
            }
            Err(e) => warn!("Couldn't keep the meeting's link: {e}"),
        }
    }
    if let Some(name) = call
        .name
        .filter(|_| notes_rules::is_default_title(&note.title))
    {
        match store::rename(&conn, note_id, &name) {
            Ok(()) => {
                info!("Named the note from the Meet window");
                changed = true;
            }
            Err(e) => warn!("Couldn't name the note from the Meet window: {e}"),
        }
    }
    if changed {
        m.changed();
    }
}

struct Track {
    who: Speaker,
    writer: hound::WavWriter<std::io::BufWriter<std::fs::File>>,
    vad: Option<Box<dyn crate::audio_toolkit::SpeechScorer>>,
    frame: usize,
    buffer: Vec<f32>,
    segmenter: Segmenter,
    /// How much of the open line the last preview covered.
    previewed: usize,
    written: u64,
    shared: Arc<Shared>,
    jobs: Sender<Job>,
}

impl Track {
    fn feed(&mut self, samples: &[f32]) -> Result<()> {
        for &s in samples {
            self.writer
                .write_sample((s.clamp(-1.0, 1.0) * i16::MAX as f32) as i16)?;
        }
        self.written += samples.len() as u64;
        self.buffer.extend_from_slice(samples);
        while self.buffer.len() >= self.frame {
            let frame: Vec<f32> = self.buffer.drain(..self.frame).collect();
            let level = notes_rules::level(&frame);
            match self.who {
                Speaker::You => self.shared.you.raise(level),
                Speaker::Them => self.shared.them.raise(level),
            }
            let speech = match self.vad.as_mut() {
                Some(vad) => vad.is_voice(&frame).unwrap_or(false),
                // Without a VAD, loud enough counts as speech.
                None => level > 0.35,
            };
            if let Some(utterance) = self.segmenter.push(&frame, speech) {
                self.previewed = 0;
                self.send(utterance);
            }
        }
        self.preview();
        Ok(())
    }

    fn send(&self, utterance: Utterance) {
        self.shared.pending.fetch_add(1, Ordering::Relaxed);
        if self
            .jobs
            .send(Job {
                who: self.who,
                utterance,
                preview: false,
            })
            .is_err()
        {
            self.shared.pending.fetch_sub(1, Ordering::Relaxed);
        }
    }

    /// Hands the line being spoken to the transcriber for a preview, when
    /// it has grown enough and nothing waits to be transcribed. Lines only
    /// end at a pause, so without this a long turn shows nothing until
    /// its speaker stops.
    fn preview(&mut self) {
        let Some((start, samples)) = self.segmenter.open_line() else {
            return;
        };
        let due = if self.previewed == 0 {
            PREVIEW_AFTER
        } else {
            self.previewed + PREVIEW_EVERY
        };
        if samples.len() < due || self.shared.pending.load(Ordering::Relaxed) > 0 {
            return;
        }
        if self.shared.previewing.swap(true, Ordering::Relaxed) {
            return;
        }
        self.previewed = samples.len();
        let job = Job {
            who: self.who,
            utterance: Utterance {
                start,
                samples: samples.to_vec(),
            },
            preview: true,
        };
        if self.jobs.send(job).is_err() {
            self.shared.previewing.store(false, Ordering::Relaxed);
        }
    }
}

fn spawn_track(
    app: &AppHandle,
    who: Speaker,
    path: PathBuf,
    rx: Receiver<Vec<f32>>,
    pad: bool,
    shared: &Arc<Shared>,
    jobs: Sender<Job>,
) -> Result<JoinHandle<Result<u64>>> {
    let spec = hound::WavSpec {
        channels: 1,
        sample_rate: RATE as u32,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let writer = hound::WavWriter::create(&path, spec)?;
    let vad = match crate::managers::audio::create_detector(get_settings(app).vad_backend, app) {
        Ok(vad) => Some(vad),
        Err(e) => {
            warn!("Notes has no voice detection ({e}); cutting lines by loudness");
            None
        }
    };
    let frame = vad.as_ref().map_or(512, |v| v.frame_samples());
    let mut track = Track {
        who,
        writer,
        vad,
        frame,
        buffer: Vec::new(),
        segmenter: Segmenter::new(),
        previewed: 0,
        written: 0,
        shared: Arc::clone(shared),
        jobs,
    };
    Ok(std::thread::Builder::new()
        .name(format!("notes-{}", who.as_str()))
        .spawn(move || {
            let mut flushed = Instant::now();
            loop {
                match rx.recv_timeout(Duration::from_millis(100)) {
                    Ok(samples) => track.feed(&samples)?,
                    Err(RecvTimeoutError::Timeout) => {}
                    Err(RecvTimeoutError::Disconnected) => break,
                }
                if pad && !track.shared.paused.load(Ordering::Relaxed) {
                    let expected = track.shared.elapsed().as_millis() as u64 * RATE as u64 / 1000;
                    if expected > track.written + PAD_AFTER {
                        let silence = vec![0.0; (expected - track.written) as usize];
                        track.feed(&silence)?;
                    }
                }
                if flushed.elapsed() >= FLUSH_EVERY {
                    track.writer.flush()?;
                    flushed = Instant::now();
                }
            }
            if let Some(utterance) = track.segmenter.finish() {
                track.send(utterance);
            }
            let written = track.written;
            track.writer.finalize()?;
            Ok(written)
        })?)
}

/// Waits for the speech model, loading it if needed.
pub(crate) fn ensure_model(tm: &TranscriptionManager) -> Result<()> {
    if tm.is_model_loaded() {
        return Ok(());
    }
    tm.initiate_model_load();
    let until = Instant::now() + Duration::from_secs(120);
    while Instant::now() < until {
        std::thread::sleep(Duration::from_millis(200));
        if tm.is_model_loaded() {
            return Ok(());
        }
    }
    Err(anyhow!("The speech model didn't load"))
}

/// Transcribes lines as the tracks hand them over, until both tracks end.
/// Returns how many lines were saved and how many failed.
fn transcribe_lines(
    app: &AppHandle,
    note_id: i64,
    meeting: bool,
    jobs: Receiver<Job>,
    shared: &Shared,
) -> (u32, u32) {
    let m = manager(app);
    let Some(tm) = app.try_state::<Arc<TranscriptionManager>>() else {
        return (0, 0);
    };
    let (mut saved, mut failed) = (0, 0);
    // A failed line keeps its place, so it can be tried again from the audio.
    let keep_failed = |job: &Job| {
        let (at, end) = (job.utterance.start_ms(), job.utterance.end_ms());
        if let Err(e) = m
            .conn()
            .and_then(|c| store::add_failed_line(&c, note_id, at, end, job.who))
        {
            error!("Couldn't keep a failed Notes line: {e}");
        }
    };
    let clear = |who: Speaker| {
        let _ = NotePreview {
            note_id,
            who,
            at_ms: 0,
            text: String::new(),
        }
        .emit(app);
    };
    for job in jobs {
        if job.preview {
            // Only with the model already loaded and the live transcript
            // shown; a preview is never worth a wait.
            if tm.is_model_loaded() && get_settings(app).notes_live_transcript {
                if let Ok(f) = tm.transcribe(job.utterance.samples.clone()) {
                    let _ = NotePreview {
                        note_id,
                        who: job.who,
                        at_ms: job.utterance.start_ms(),
                        text: f.text.trim().to_string(),
                    }
                    .emit(app);
                }
            }
            shared.previewing.store(false, Ordering::Relaxed);
            continue;
        }
        // A cancelled dictation can stop a run in flight; one retry covers it.
        let finished = ensure_model(&tm)
            .and_then(|_| tm.transcribe(job.utterance.samples.clone()))
            .or_else(|e| {
                debug!("A Notes line failed once ({e}); retrying");
                ensure_model(&tm).and_then(|_| tm.transcribe(job.utterance.samples.clone()))
            });
        shared.pending.fetch_sub(1, Ordering::Relaxed);
        match finished {
            Ok(f) if f.text.trim().is_empty() => {}
            Ok(f) => match m.save_line(
                note_id,
                meeting,
                job.who,
                &job.utterance,
                f.text.trim(),
                &f.words,
            ) {
                Ok(()) => saved += 1,
                Err(e) => {
                    error!("Couldn't save a Notes line: {e}");
                    keep_failed(&job);
                    failed += 1;
                }
            },
            Err(e) => {
                warn!("A Notes line couldn't be transcribed: {e}");
                keep_failed(&job);
                failed += 1;
            }
        }
        // The line is in (or dropped as an echo): its preview goes.
        clear(job.who);
    }
    (saved, failed)
}

/// What trying a note's failed lines again came to.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, Type)]
pub struct RetryResult {
    pub transcribed: u32,
    pub failed: u32,
}

/// Tries the lines that failed again, from the note's audio. In a meeting
/// the audio is the mix of both tracks, so a line can pick up the other
/// side; the echo check drops what repeats a line already there.
pub fn retry_failed_lines(app: &AppHandle, note_id: i64) -> Result<RetryResult> {
    let m = manager(app);
    let note = m
        .get(note_id)?
        .ok_or_else(|| anyhow!("That note is gone"))?;
    if note.status != NoteStatus::Ready {
        return Err(anyhow!("The note is still being worked on"));
    }
    let path = m
        .audio_file(note_id)?
        .ok_or_else(|| anyhow!("The note's audio isn't kept"))?;
    let tm = app
        .try_state::<Arc<TranscriptionManager>>()
        .ok_or_else(|| anyhow!("The speech model isn't ready"))?;
    let meeting = note.kind == NoteKind::Meeting;
    let mut reader = hound::WavReader::open(&path)?;
    let total = reader.duration();
    let mut result = RetryResult {
        transcribed: 0,
        failed: 0,
    };
    for line in store::failed_lines(&m.conn()?, note_id)? {
        let at = |ms: i64| (ms.max(0) as u64 * RATE as u64 / 1000).min(total as u64) as u32;
        let (start, end) = (at(line.at_ms), at(line.end_ms));
        reader.seek(start)?;
        let samples: Vec<f32> = reader
            .samples::<i16>()
            .take(end.saturating_sub(start) as usize)
            .map_while(Result::ok)
            .map(|s| s as f32 / i16::MAX as f32)
            .collect();
        let finished = if samples.is_empty() {
            Ok(Default::default())
        } else {
            ensure_model(&tm).and_then(|_| tm.transcribe(samples.clone()))
        };
        match finished {
            Ok(FinishedText { text, words, .. }) => {
                let utterance = Utterance {
                    start: start as usize,
                    samples,
                };
                if !text.trim().is_empty() {
                    m.save_line(note_id, meeting, line.who, &utterance, text.trim(), &words)?;
                }
                store::resolve_failed_line(&m.conn()?, &line)?;
                result.transcribed += 1;
            }
            Err(e) => {
                warn!("A Notes line failed again: {e}");
                result.failed += 1;
            }
        }
    }
    m.changed();
    Ok(result)
}

/// Mixes the tracks into the note's audio file and removes them. Returns
/// the samples written.
/// Mixes the tracks into `out` and removes them, except the call's when
/// `keep_them` asks: its voices are told apart afterwards.
fn mix_tracks(you: &Path, them: Option<&Path>, out: &Path, keep_them: bool) -> Result<u64> {
    let Some(them) = them else {
        let samples = hound::WavReader::open(you)?.len() as u64;
        std::fs::rename(you, out)?;
        return Ok(samples);
    };
    let mut a = hound::WavReader::open(you)?;
    let mut b = hound::WavReader::open(them)?;
    let mut writer = hound::WavWriter::create(out, a.spec())?;
    let mut a = a.samples::<i16>().map_while(Result::ok);
    let mut b = b.samples::<i16>().map_while(Result::ok);
    let mut written = 0u64;
    loop {
        let x: Vec<i16> = a.by_ref().take(RATE).collect();
        let y: Vec<i16> = b.by_ref().take(RATE).collect();
        if x.is_empty() && y.is_empty() {
            break;
        }
        for s in notes_rules::mix(&x, &y) {
            writer.write_sample(s)?;
            written += 1;
        }
    }
    writer.finalize()?;
    let _ = std::fs::remove_file(you);
    if !keep_them {
        let _ = std::fs::remove_file(them);
    }
    Ok(written)
}

/// Writes `first`, `gap_ms` of silence, then `second` into `out`. Returns
/// how long `first` is and the whole, in milliseconds.
fn join_wavs(first: &Path, second: &Path, gap_ms: i64, out: &Path) -> Result<(i64, i64)> {
    let a = hound::WavReader::open(first)?;
    let b = hound::WavReader::open(second)?;
    if a.spec() != b.spec() {
        return Err(anyhow!("The two recordings aren't in the same format"));
    }
    let ms = |samples: u64| samples as i64 * 1000 / RATE as i64;
    let mut writer = hound::WavWriter::create(out, a.spec())?;
    let mut written = 0u64;
    let mut first_len = 0u64;
    for s in a.into_samples::<i16>().map_while(Result::ok) {
        writer.write_sample(s)?;
        first_len += 1;
    }
    for _ in 0..gap_ms * RATE as i64 / 1000 {
        writer.write_sample(0i16)?;
        written += 1;
    }
    for s in b.into_samples::<i16>().map_while(Result::ok) {
        writer.write_sample(s)?;
        written += 1;
    }
    writer.finalize()?;
    Ok((ms(first_len), ms(first_len + written)))
}

/// What's left after a recording is saved: the slow part, kept off the
/// path of the next recording.
struct FollowUp {
    note_id: i64,
    duration_ms: i64,
    /// The audio to tell voices apart in and the side its lines are on,
    /// when the speaker model should run.
    voices: Option<(PathBuf, Option<Speaker>)>,
    /// The call's track, kept for the voices and removed after.
    leftover: Option<PathBuf>,
    /// How many words were heard, when so few that the recording looks
    /// started by mistake.
    words: Option<usize>,
}

impl FollowUp {
    /// Tells the voices apart, then writes the summary with their names.
    /// With another recording running, the summary goes first and the
    /// voices wait until it stops, so the speaker model doesn't compete
    /// with it for the processor.
    fn run(self, app: &AppHandle) {
        let busy = is_recording();
        if !busy {
            self.find_voices(app);
        }
        // Notes that carry on a call's earlier note join it, once their
        // voices are known; with another recording running they'd be told
        // apart later, so they stay a note of their own.
        let (id, duration_ms) = match crate::calls::carries_on(self.note_id) {
            Some(earlier) if !busy => match manager(app).merge(earlier, self.note_id) {
                Ok(before) => {
                    let id = before.kept.note.id;
                    let joined = manager(app).get(id).ok().flatten();
                    (id, joined.map_or(self.duration_ms, |n| n.duration_ms))
                }
                Err(e) => {
                    warn!("Couldn't join note {} to note {earlier}: {e}", self.note_id);
                    (self.note_id, self.duration_ms)
                }
            },
            _ => (self.note_id, self.duration_ms),
        };
        tauri::async_runtime::block_on(summarise(app, id));
        // The bar belongs to a recording that started meanwhile.
        if !is_recording() {
            crate::overlay::show_overlay_notice_for(
                app,
                &BarNotice::NoteReady { id, duration_ms },
                5000,
            );
        }
        crate::calls::note_ready(app, self.note_id, id);
        if busy {
            while is_recording() {
                std::thread::sleep(Duration::from_secs(10));
            }
            self.find_voices(app);
        }
    }

    fn find_voices(&self, app: &AppHandle) {
        if let Some((audio, side)) = &self.voices {
            match find_speakers_in(app, self.note_id, audio, *side, true) {
                Ok(count) => info!("Told {count} voices apart"),
                Err(e) => warn!("Couldn't tell the voices apart: {e}"),
            }
        }
        if let Some(track) = &self.leftover {
            let _ = std::fs::remove_file(track);
        }
    }
}

/// Saves the recording: the last lines, the mixed audio. Returns what's
/// left to do, or None when nothing was kept.
fn finish(app: &AppHandle, session: Session) -> Option<FollowUp> {
    let m = manager(app);
    let note_id = session.info.note_id;
    let meeting = session.info.kind == NoteKind::Meeting;
    if let Err(e) = m
        .conn()
        .and_then(|c| store::set_status(&c, note_id, NoteStatus::Transcribing))
    {
        error!("Couldn't mark the note as transcribing: {e}");
    }
    m.changed();
    if let Err(e) = session.recorder.stop() {
        warn!("The Notes microphone didn't stop cleanly: {e}");
    }
    drop(session.recorder);
    drop(session.capture);
    for track in session.tracks {
        match track.join() {
            Ok(Ok(_)) => {}
            Ok(Err(e)) => error!("A Notes track failed: {e}"),
            Err(_) => error!("A Notes track panicked"),
        }
    }
    let (saved, failed) = session.transcriber.join().unwrap_or((0, 0));

    let you = m.track_path(note_id, Speaker::You);
    let them = m.track_path(note_id, Speaker::Them);
    // Voices are told apart on the side that has several: the call in a
    // meeting, the room in a memo. A memo's room becomes the recording; a
    // meeting's call is kept beside it until then.
    let find_voices = saved > 1
        && get_settings(app).notes_speakers
        && crate::speakers::is_downloaded(app)
        && (if meeting { &them } else { &you }).exists();
    let out = m.audio_path(note_id);
    let audio = mix_tracks(
        &you,
        meeting.then_some(them.as_path()),
        &out,
        find_voices && meeting,
    );
    let duration_ms = match &audio {
        Ok(samples) => *samples as i64 * 1000 / RATE as i64,
        Err(e) => {
            error!("Couldn't keep the Notes audio: {e}");
            session.shared.elapsed().as_millis() as i64
        }
    };

    // A screenshot was taken on purpose: the note stays for it, even with
    // nothing said.
    let has_shots = m
        .conn()
        .and_then(|c| store::shots(&c, note_id))
        .is_ok_and(|shots| !shots.is_empty());
    if saved == 0 && failed == 0 && !has_shots {
        info!("Notes heard nothing; the note isn't kept");
        let _ = m.conn().and_then(|mut c| store::delete(&mut c, note_id));
        let _ = std::fs::remove_file(&out);
        m.changed();
        crate::overlay::show_overlay_notice(app, &BarNotice::NoteEmpty { duration_ms });
        let _ = std::fs::remove_file(&them);
        return None;
    }
    let file = audio.is_ok().then(|| file_name(&out));
    let saved_note = m.conn().and_then(|c| {
        store::finish_recording(&c, note_id, duration_ms, file.as_deref(), failed as i64)?;
        store::set_status(&c, note_id, NoteStatus::Ready)
    });
    if let Err(e) = saved_note {
        error!("Couldn't finish the note: {e}");
    }
    info!("Notes ready: {saved} lines, {failed} failed, {duration_ms} ms");
    let words = m
        .conn()
        .and_then(|c| store::lines(&c, note_id))
        .ok()
        .and_then(|lines| {
            let (yours, theirs) = lines.iter().fold((0, 0), |(y, t), l| {
                let n = l.text.split_whitespace().count();
                match l.who {
                    Speaker::You => (y + n, t),
                    Speaker::Them => (y, t + n),
                }
            });
            notes_rules::looks_accidental(meeting, yours, theirs, duration_ms)
                .then_some(yours + theirs)
        });
    m.expire_audio();
    m.changed();
    let keeps_track = find_voices && meeting && audio.is_ok();
    let voices = match (find_voices, meeting) {
        (true, true) if keeps_track => Some((them.clone(), Some(Speaker::Them))),
        (true, false) if audio.is_ok() => Some((out, None)),
        _ => None,
    };
    Some(FollowUp {
        note_id,
        duration_ms,
        voices,
        leftover: keeps_track.then_some(them),
        words,
    })
}

/// One pass of the speaker model at a time: the live passes and the last
/// one after Stop.
static SPEAKER_PASS: Mutex<()> = Mutex::new(());

/// Tells the voices in `audio` apart and gives each line of `side` (every
/// line when None) to one of them. Numbers (and so names) stay with the
/// voices they had, and lines given to someone by hand stay theirs. Then
/// unnamed voices that sound like a saved one get its name. Returns how
/// many voices were found. The last pass (`wide`) also tells apart more
/// voices than the model holds at once, which takes longer.
fn find_speakers_in(
    app: &AppHandle,
    note_id: i64,
    audio: &Path,
    side: Option<Speaker>,
    wide: bool,
) -> Result<usize> {
    let _pass = lock(&SPEAKER_PASS);
    let m = manager(app);
    // The other side of a call holds everyone known to be in it but you.
    let cap = match side {
        Some(Speaker::Them) => m
            .get(note_id)?
            .and_then(|n| notes_rules::voice_cap(&n.attendees, &get_settings(app).your_name)),
        _ => None,
    };
    let turns = if wide {
        crate::speakers::turns_wide(app, audio, cap)?
    } else {
        crate::speakers::turns(app, audio)?
    };
    let conn = m.conn()?;
    let open = store::speaker_lines(&conn, note_id, side)?;
    let spans: Vec<(i64, i64)> = open.iter().map(|l| (l.at_ms, l.end_ms)).collect();
    let fresh = notes_rules::speakers_for_lines(&spans, &turns, cap);
    // Numbers taken by hand count as taken, so a new voice can't get one.
    let mut old: Vec<Option<i64>> = open.iter().map(|l| l.speaker).collect();
    let mut new = fresh;
    for line in store::lines(&conn, note_id)? {
        if line.speaker.is_some() && !open.iter().any(|o| o.id == line.id) {
            old.push(line.speaker);
            new.push(None);
        }
    }
    let speakers = notes_rules::keep_numbers(&old, &new);
    let mut voices: Vec<i64> = speakers.iter().flatten().copied().collect();
    voices.sort_unstable();
    voices.dedup();
    let assigned: Vec<(i64, Option<i64>)> = open.iter().map(|l| l.id).zip(speakers).collect();
    if open
        .iter()
        .zip(&assigned)
        .any(|(l, (_, s))| l.speaker != *s)
    {
        store::set_speakers(&mut m.conn()?, note_id, &assigned)?;
        let _ = NoteLinesChanged { note_id }.emit(app);
        m.changed();
    }
    // The other side was named before its voices were told apart: with
    // just one voice there, that's who it is.
    if let ([voice], Some(note)) = (voices.as_slice(), m.get(note_id)?) {
        let side_name = note.speakers.iter().find(|s| s.speaker == store::THEM_SIDE);
        if let Some(side_name) = side_name {
            if !note.speakers.iter().any(|s| s.speaker == *voice) {
                store::name_speaker(&m.conn()?, note_id, *voice, &side_name.name)?;
                m.changed();
            }
        }
    }
    if let Err(e) = crate::speakers::recognise(app, note_id, audio) {
        warn!("Couldn't compare the voices with saved ones: {e}");
    }
    Ok(voices.len())
}

/// Finds the speakers in a finished note from its audio: for notes from
/// before the speaker model, or to try again. Blocks for a while.
pub fn find_speakers(app: &AppHandle, note_id: i64) -> Result<usize> {
    if !crate::speakers::is_downloaded(app) {
        return Err(anyhow!(
            "Download the speaker model in Settings › Notes first"
        ));
    }
    if current_note() == Some(note_id) {
        return Err(anyhow!("The note is still recording"));
    }
    let m = manager(app);
    let note = m
        .get(note_id)?
        .ok_or_else(|| anyhow!("That note is gone"))?;
    let audio = m
        .audio_file(note_id)?
        .ok_or_else(|| anyhow!("The note's audio isn't kept"))?;
    let side = (note.kind == NoteKind::Meeting).then_some(Speaker::Them);
    find_speakers_in(app, note_id, &audio, side, true)
}

/// Why a note has no summary, as Notes words it: "short", or how the
/// provider answered.
fn problem_code(kind: crate::ai::AiStatusKind) -> String {
    serde_json::to_value(kind)
        .ok()
        .and_then(|v| v.as_str().map(str::to_string))
        .unwrap_or_else(|| "failed".to_string())
}

/// Who said each line, as the prompts name them: You, Them, or a voice's
/// name or number.
fn speaker_labels(note: &Note, lines: &[NoteLine]) -> Vec<String> {
    lines
        .iter()
        .map(|l| store::speaker_label(note, l, "You", "Them", "Speaker {n}"))
        .collect()
}

/// The transcript as the prompts see it.
fn prompt_lines<'a>(
    lines: &'a [NoteLine],
    labels: &'a [String],
) -> Vec<notes_rules::PromptLine<'a>> {
    lines
        .iter()
        .zip(labels)
        .map(|(l, who)| notes_rules::PromptLine {
            at_ms: l.at_ms,
            who,
            text: &l.text,
        })
        .collect()
}

/// The AI to use for Notes, or why there is none: "off" when summaries
/// aren't allowed, "none" when no model is set up.
fn notes_ai(app: &AppHandle) -> Result<crate::ai::AiConfig, String> {
    let settings = get_settings(app);
    if !settings.ai_notes_enabled {
        return Err("off".to_string());
    }
    crate::ai::AiConfig::for_task(&settings, crate::settings::AiTask::Notes)
        .ok_or_else(|| "none".to_string())
}

/// Writes the note's summary with your AI, when Notes may use it. Without
/// an AI the note simply has none; a failure is saved, so the page can say
/// why.
pub async fn summarise(app: &AppHandle, note_id: i64) {
    let Ok(config) = notes_ai(app) else {
        return;
    };
    let m = manager(app);
    // The summary is as new as the transcript it reads: a correction made
    // while it's written leaves it out of date.
    let read_at = chrono::Utc::now().timestamp();
    let lines = match m.lines(note_id) {
        Ok(lines) => lines,
        Err(e) => {
            error!("Couldn't read the note to summarise it: {e}");
            return;
        }
    };
    let note = m.get(note_id).ok().flatten();
    let labels = note
        .as_ref()
        .map(|n| speaker_labels(n, &lines))
        .unwrap_or_default();
    // Who was invited, then the voices you named.
    let people = note
        .as_ref()
        .map(|n| {
            notes_rules::merge_people(
                [
                    n.attendees.clone(),
                    n.speakers.iter().map(|s| s.name.clone()).collect(),
                ]
                .iter()
                .map(Vec::as_slice),
            )
        })
        .unwrap_or_default();
    let last_ms = lines
        .iter()
        .map(|l| l.end_ms.max(l.at_ms))
        .max()
        .unwrap_or(0);
    let prompt = prompt_lines(&lines, &labels);
    let save = |result: Result<()>| {
        if let Err(e) = result {
            error!("Couldn't save the note's summary: {e}");
        }
    };
    if notes_rules::transcript_words(&prompt) < notes_rules::MIN_SUMMARY_WORDS {
        save(
            m.conn()
                .and_then(|c| store::set_summary_error(&c, note_id, Some("short"))),
        );
        m.changed();
        return;
    }
    // What was on screen when a screenshot was taken goes in where it
    // happened, so the summary can say what was shown.
    let screens: Vec<(i64, String)> = note
        .iter()
        .flat_map(|n| &n.shots)
        .filter_map(|s| Some((s.at_ms, notes_rules::screen_line(&s.text)?)))
        .collect();
    let prompt = notes_rules::with_screens(prompt, &screens);
    // What the meeting is called, when you or the calendar named it, and
    // what you typed while it ran say what mattered.
    let own_notes = note
        .as_ref()
        .and_then(|n| notes_rules::own_notes_line(&n.my_notes));
    let named = note.as_ref().map(|n| n.title.as_str()).filter(|t| {
        !notes_rules::is_default_title(t)
            && note.as_ref().and_then(|n| n.outline.title.as_deref()) != Some(*t)
    });
    let prompt = notes_rules::with_context(prompt, named, own_notes.as_deref());
    save(
        m.conn()
            .and_then(|c| store::set_status(&c, note_id, NoteStatus::Summarising)),
    );
    m.changed();
    let started = Instant::now();
    let tags_in_use = m.tags().unwrap_or_default();
    let words = dictionary_for_ai(app, SUMMARY_WORDS);
    let you = get_settings(app).your_name;
    let you = Some(you.trim()).filter(|n| !n.is_empty());
    // The title the last summary gave, which this one may replace.
    let given_title = note.as_ref().and_then(|n| n.outline.title.clone());
    // A kind you chose stays for every summary after, and so does a
    // language.
    let chosen = note
        .as_ref()
        .filter(|n| n.outline.kind_by_you)
        .and_then(|n| n.outline.kind.clone());
    let language = note
        .as_ref()
        .and_then(|n| n.summary_language.as_deref())
        .and_then(notes_rules::summary_language);
    match crate::ai::summarise_note(
        app,
        &config,
        &prompt,
        &tags_in_use,
        &people,
        &words,
        you,
        chosen.as_deref(),
        language,
    )
    .await
    {
        Ok(mut summary) => {
            summary.outline.fit_to(last_ms);
            summary.outline.title =
                Some(summary.title.trim().to_string()).filter(|t| !t.is_empty());
            // The tags this summary gives a note that has none, or the ones
            // the last summary gave, so a summary in another language can
            // replace them.
            summary.outline.tags = match note.as_ref() {
                Some(n) if !n.tags.is_empty() => n.outline.tags.clone(),
                _ => Some(notes_rules::match_existing_tags(
                    &summary.tags,
                    &tags_in_use,
                ))
                .filter(|t| !t.is_empty()),
            };
            if chosen.is_some() {
                summary.outline.kind = chosen;
                summary.outline.kind_by_you = true;
            }
            let local = if crate::ai::is_local(&config.provider) {
                "local"
            } else {
                "cloud"
            };
            let model = format!("{} · {} · {local}", config.provider.label, config.model);
            save(
                m.conn().and_then(|mut c| {
                    store::set_summary(&mut c, note_id, &summary, &model, read_at)
                }),
            );
            name_from_summary(&m, note_id, &summary, &tags_in_use, given_title.as_deref());
            info!("Note summarised in {:?}", started.elapsed());
            lock(&SUMMARY_RETRIES).retain(|(id, _)| *id != note_id);
        }
        Err(problem) => {
            warn!("No summary for the note: {:?}", problem.kind);
            let code = problem_code(problem.kind);
            save(
                m.conn()
                    .and_then(|c| store::set_summary_error(&c, note_id, Some(&code))),
            );
            use crate::ai::AiStatusKind as Kind;
            if matches!(
                problem.kind,
                Kind::Unreachable | Kind::Slow | Kind::RateLimited
            ) {
                retry_summary_later(app, note_id);
            }
        }
    }
    save(
        m.conn()
            .and_then(|c| store::set_status(&c, note_id, NoteStatus::Ready)),
    );
    m.changed();
}

/// Gives the note the summary's title while it still has the one Legato
/// or the last summary (`given_title`) gave it, and the summary's tags
/// while it has none. A title or tags you set are never changed, and
/// either can be edited afterwards.
fn name_from_summary(
    m: &NotesManager,
    note_id: i64,
    summary: &notes_rules::NotesSummary,
    tags_in_use: &[String],
    given_title: Option<&str>,
) {
    let Ok(Some(note)) = m.get(note_id) else {
        return;
    };
    let ours = notes_rules::is_default_title(&note.title)
        || given_title.is_some_and(|t| t.trim() == note.title.trim());
    let result = m.conn().and_then(|c| {
        if !summary.title.is_empty() && ours {
            store::rename(&c, note_id, &summary.title)?;
        }
        if note.tags.is_empty() {
            for tag in notes_rules::match_existing_tags(&summary.tags, tags_in_use) {
                store::add_tag(&c, note_id, &tag)?;
            }
        }
        Ok(())
    });
    if let Err(e) = result {
        error!("Couldn't name the note from its summary: {e}");
    }
}

/// How long after the last correction a note's summary is written again.
const RESUMMARISE_AFTER: Duration = Duration::from_secs(20);

/// Notes whose summary waits on corrections, each with the number of its
/// latest correction; only that one's timer writes the summary.
static SUMMARY_DUE: Mutex<Vec<(i64, u64)>> = Mutex::new(Vec::new());
/// Summaries that failed while the provider was out of reach, slow or rate
/// limiting, and how many times each has been tried again.
static SUMMARY_RETRIES: Mutex<Vec<(i64, u32)>> = Mutex::new(Vec::new());
/// How far back a failed summary is tried again when Legato starts.
const RETRY_SUMMARIES_FOR: Duration = Duration::from_secs(2 * 24 * 3600);

/// Notes already tried again after your AI started answering, so a key that
/// works for dictation but fails for a summary doesn't loop.
static TRIED_WHEN_AI_WORKS: Mutex<Vec<i64>> = Mutex::new(Vec::new());

/// Your AI answered after failing (a new key, another model): recent notes
/// whose summary failed for that reason are written again, one at a time.
pub fn retry_when_ai_works(app: &AppHandle) {
    let since = chrono::Utc::now().timestamp() - RETRY_SUMMARIES_FOR.as_secs() as i64;
    let Ok(notes) = manager(app).list() else {
        return;
    };
    let due: Vec<i64> = {
        let mut tried = lock(&TRIED_WHEN_AI_WORKS);
        let due: Vec<i64> = notes
            .iter()
            .filter(|n| {
                n.started_at >= since
                    && n.status == NoteStatus::Ready
                    && n.summary.trim().is_empty()
                    && n.lines > 0
                    && n.summary_error
                        .as_deref()
                        .is_some_and(notes_rules::summary_error_needs_ai)
                    && !tried.contains(&n.id)
            })
            .map(|n| n.id)
            .collect();
        tried.extend(&due);
        due
    };
    if due.is_empty() {
        return;
    }
    info!(
        "Your AI answers again; writing {} failed summaries",
        due.len()
    );
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        for id in due {
            if current_note() != Some(id) {
                summarise(&app, id).await;
            }
        }
    });
}

/// Writes a summary again a while after the provider couldn't give one,
/// as when the PC was offline, a few times, further apart each time.
fn retry_summary_later(app: &AppHandle, note_id: i64) {
    let attempt = {
        let mut retries = lock(&SUMMARY_RETRIES);
        let attempt = retries
            .iter()
            .find(|(id, _)| *id == note_id)
            .map_or(1, |(_, n)| n + 1);
        retries.retain(|(id, _)| *id != note_id);
        retries.push((note_id, attempt));
        attempt
    };
    let Some(wait) = notes_rules::summary_retry_after(attempt) else {
        lock(&SUMMARY_RETRIES).retain(|(id, _)| *id != note_id);
        return;
    };
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(wait).await;
        // Written meanwhile, by Update now or after a correction, or gone.
        let failed = manager(&app)
            .get(note_id)
            .ok()
            .flatten()
            .is_some_and(|n| n.summary_error.is_some());
        let tried = lock(&SUMMARY_RETRIES).contains(&(note_id, attempt));
        if !failed || !tried || current_note() == Some(note_id) {
            return;
        }
        info!("Writing note {note_id}'s summary again, try {attempt}");
        summarise(&app, note_id).await;
    });
}
static SUMMARY_DUE_NEXT: AtomicU64 = AtomicU64::new(1);

/// The summary written again after corrections, unless Update summary
/// already did it or the note went away.
async fn update_summary(app: &AppHandle, note_id: i64) {
    let m = manager(app);
    let note = match m.get(note_id) {
        Ok(Some(note)) => note,
        _ => return m.changed(),
    };
    if note.edited_at <= note.summary_at || current_note() == Some(note_id) {
        return m.changed();
    }
    match note.status {
        NoteStatus::Ready => {}
        // One is being written now, maybe from the words before these.
        NoteStatus::Summarising => return m.summary_soon(note_id),
        // Still being finished: its summary comes then.
        _ => return m.changed(),
    }
    match resummarise(app, note_id).await {
        Ok(()) => info!("Updated a note's summary after corrections"),
        Err(code) => warn!("Couldn't update a note's summary after corrections: {code}"),
    }
}

/// Writes the summary again, with the AI as it is set up now.
pub async fn resummarise(app: &AppHandle, note_id: i64) -> Result<(), String> {
    notes_ai(app)?;
    if current_note() == Some(note_id) {
        return Err("recording".to_string());
    }
    // This covers the corrections waiting to update it.
    let was_due = {
        let mut due = lock(&SUMMARY_DUE);
        let before = due.len();
        due.retain(|(id, _)| *id != note_id);
        due.len() != before
    };
    if was_due {
        manager(app).changed();
    }
    summarise(app, note_id).await;
    let note = manager(app)
        .get(note_id)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| "gone".to_string())?;
    match note.summary_error {
        Some(code) => Err(code),
        None => Ok(()),
    }
}

/// Writes the summary again as the kind of conversation you picked, and
/// keeps that kind for later summaries.
pub async fn resummarise_as(app: &AppHandle, note_id: i64, kind: &str) -> Result<(), String> {
    let kind = notes_rules::meeting_kind(kind).ok_or_else(|| "kind".to_string())?;
    let m = manager(app);
    let note = m
        .get(note_id)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| "gone".to_string())?;
    let mut outline = note.outline;
    outline.kind = Some(kind.to_string());
    outline.kind_by_you = true;
    m.conn()
        .and_then(|c| store::set_outline(&c, note_id, &outline))
        .map_err(|e| e.to_string())?;
    m.changed();
    resummarise(app, note_id).await
}

/// Writes the summary again in the language you picked, or in the
/// conversation's own for None, and keeps it for later summaries. Tags the
/// last summary gave go, so the new summary's come in that language; tags
/// you added or removed stay.
pub async fn resummarise_in(
    app: &AppHandle,
    note_id: i64,
    language: Option<&str>,
) -> Result<(), String> {
    let language = match language.map(str::trim).filter(|l| !l.is_empty()) {
        Some(code) => {
            notes_rules::summary_language(code).ok_or_else(|| "language".to_string())?;
            Some(code.to_lowercase())
        }
        None => None,
    };
    notes_ai(app)?;
    if current_note() == Some(note_id) {
        return Err("recording".to_string());
    }
    let m = manager(app);
    let note = m
        .get(note_id)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| "gone".to_string())?;
    let retag = notes_rules::tags_are_given(&note.tags, note.outline.tags.as_deref());
    m.conn()
        .and_then(|c| {
            store::set_summary_language(&c, note_id, language.as_deref())?;
            if retag {
                for tag in &note.tags {
                    store::remove_tag(&c, note_id, tag)?;
                }
            }
            Ok(())
        })
        .map_err(|e| e.to_string())?;
    m.changed();
    let result = resummarise(app, note_id).await;
    // No new summary, so no new tags: the old ones come back.
    if result.is_err() && retag {
        let back = m.conn().and_then(|c| {
            if store::get(&c, note_id)?.is_some_and(|n| n.tags.is_empty()) {
                for tag in &note.tags {
                    store::add_tag(&c, note_id, tag)?;
                }
            }
            Ok(())
        });
        match back {
            Ok(()) => m.changed(),
            Err(e) => warn!("Couldn't put a note's tags back: {e}"),
        }
    }
    result
}

/// Names the note with your AI, whatever its title is now, from its
/// summary or, without one, the start of its transcript. Returns the new
/// title. Errors are codes, as for Ask, or "same" when the AI has no
/// better name.
pub async fn name_with_ai(app: &AppHandle, note_id: i64) -> Result<String, String> {
    let config = notes_ai(app)?;
    let m = manager(app);
    let note = m
        .get(note_id)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| "gone".to_string())?;
    let lines = m.lines(note_id).map_err(|e| e.to_string())?;
    if lines.is_empty() && note.summary.trim().is_empty() {
        return Err("empty".to_string());
    }
    let labels = speaker_labels(&note, &lines);
    let topics: Vec<String> = note
        .outline
        .topics
        .iter()
        .map(|t| t.heading.clone())
        .collect();
    let request = notes_rules::title_request(
        &note.summary,
        &topics,
        &note.decisions,
        &note.attendees,
        &prompt_lines(&lines, &labels),
    );
    let answer = crate::ai::run(
        app,
        &config,
        notes_rules::TITLE_SYSTEM,
        request,
        config.notes_timeout,
    )
    .await
    .map_err(|p| problem_code(p.kind))?;
    let title = notes_rules::parse_title(&answer).ok_or_else(|| "same".to_string())?;
    if title == note.title.trim() {
        return Err("same".to_string());
    }
    // Kept as the AI's title, so a later summary may still improve on it.
    let mut outline = note.outline;
    outline.title = Some(title.clone());
    m.conn()
        .and_then(|c| {
            store::rename(&c, note_id, &title)?;
            store::set_outline(&c, note_id, &outline)
        })
        .map_err(|e| e.to_string())?;
    m.changed();
    info!("Named a note with the AI");
    Ok(title)
}

/// Answers a question from the note's transcript. Errors are codes the page
/// words: "off", "none", "empty", or how the provider answered.
pub async fn ask(app: &AppHandle, note_id: i64, question: &str) -> Result<String, String> {
    ask_about(app, note_id, question, None).await
}

/// What the meeting card says about the last time: an earlier note of the
/// same meeting.
#[derive(Clone, Debug, Serialize)]
pub struct LastTime {
    pub note_id: i64,
    /// Unix seconds.
    pub started_at: i64,
    /// The first sentence of its summary.
    pub summary: String,
    /// Next steps still open.
    pub open_steps: usize,
}

/// The newest summarised note of the meeting on the calendar, by its title
/// or its people.
pub fn last_time(app: &AppHandle, title: &str, people: &[String]) -> Option<LastTime> {
    let notes = manager(app).list().ok()?;
    notes
        .iter()
        .filter(|n| n.kind == NoteKind::Meeting && !n.summary.trim().is_empty())
        .filter(|n| notes_rules::same_meeting(title, people, &n.title, &n.attendees))
        .max_by_key(|n| n.started_at)
        .map(|n| LastTime {
            note_id: n.id,
            started_at: n.started_at,
            summary: notes_rules::first_sentence(&n.summary, 140),
            open_steps: n.actions.iter().filter(|a| !a.done).count(),
        })
}

/// Ask across notes, from the Notes page: the summaries, decisions and
/// next steps of every summarised note. Errors are codes, as for Ask.
pub async fn ask_all(app: &AppHandle, question: &str) -> Result<String, String> {
    let config = notes_ai(app)?;
    let mut notes = manager(app).list().map_err(|e| e.to_string())?;
    notes.retain(|n| !n.summary.trim().is_empty());
    if notes.is_empty() {
        return Err("nosummaries".to_string());
    }
    notes.sort_by_key(|n| std::cmp::Reverse(n.started_at));
    let digests: Vec<notes_rules::NoteDigest> = notes
        .iter()
        .map(|n| {
            let sections: Vec<(String, Vec<String>)> = n
                .outline
                .sections
                .iter()
                .map(|s| (s.heading.clone(), s.points.clone()))
                .collect();
            let actions: Vec<(&str, &str, bool)> = n
                .actions
                .iter()
                .map(|a| (a.owner.as_str(), a.text.as_str(), a.done))
                .collect();
            notes_rules::NoteDigest {
                id: n.id,
                title: &n.title,
                when: when(n),
                body: notes_rules::digest_body(&n.summary, &sections, &n.decisions, &actions),
            }
        })
        .collect();
    let today = chrono::Local::now().format("%A, %b %-d, %Y").to_string();
    let answer = crate::ai::run(
        app,
        &config,
        notes_rules::ASK_ALL_SYSTEM,
        notes_rules::ask_all_request(&digests, question, &today),
        config.notes_timeout,
    )
    .await
    .map_err(|p| problem_code(p.kind))?;
    Ok(answer.trim().to_string())
}

/// What did I miss? from the side panel: the last few minutes of the
/// recording, recapped. Errors are codes, as for Ask.
pub async fn what_did_i_miss(app: &AppHandle, note_id: i64) -> Result<String, String> {
    ask_about(
        app,
        note_id,
        notes_rules::MISSED_QUESTION,
        Some(notes_rules::MISSED_MS),
    )
    .await
}

/// Asks about the note's transcript, or only its last `window_ms`.
async fn ask_about(
    app: &AppHandle,
    note_id: i64,
    question: &str,
    window_ms: Option<i64>,
) -> Result<String, String> {
    let config = notes_ai(app)?;
    let lines = manager(app).lines(note_id).map_err(|e| e.to_string())?;
    if lines.is_empty() {
        return Err("empty".to_string());
    }
    let note = manager(app)
        .get(note_id)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| "gone".to_string())?;
    let labels = speaker_labels(&note, &lines);
    let all = prompt_lines(&lines, &labels);
    let asked = match window_ms {
        Some(window) => notes_rules::recent_lines(&all, window),
        None => &all[..],
    };
    crate::ai::ask_note(app, &config, asked, question)
        .await
        .map_err(|p| problem_code(p.kind))
}

/// Dictionary words sent with a transcript, so the AI knows how they're
/// spelled; pinned ones first.
const FIX_WORDS: usize = 200;
/// How many Dictionary words a summary request carries, so names come out
/// spelled your way.
const SUMMARY_WORDS: usize = 80;

/// Asks your AI for misheard words in the note. Nothing changes until the
/// fixes are accepted. Errors are codes, as for Ask.
/// The Dictionary for a note's AI requests: names, projects and terms first,
/// then pinned words, then the most used, each saying what it is and how
/// it gets misheard.
fn dictionary_for_ai(app: &AppHandle, limit: usize) -> Vec<String> {
    app.try_state::<Arc<DictionaryManager>>()
        .and_then(|d| d.list().ok())
        .map(|mut entries| {
            entries.sort_by_key(|e| (e.kind.is_none(), !e.pinned, -e.hits));
            entries
                .iter()
                .take(limit)
                .map(|e| notes_rules::describe_word(&e.text, e.kind.map(|k| k.noun()), &e.heard))
                .collect()
        })
        .unwrap_or_default()
}

pub async fn suggest_fixes(app: &AppHandle, note_id: i64) -> Result<Vec<SuggestedFix>, String> {
    let config = notes_ai(app)?;
    let m = manager(app);
    let note = m
        .get(note_id)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| "gone".to_string())?;
    let lines = m.lines(note_id).map_err(|e| e.to_string())?;
    if lines.is_empty() {
        return Err("empty".to_string());
    }
    let mut words = dictionary_for_ai(app, FIX_WORDS);
    // Names said in the meeting are most often the people in it, you too.
    let you = get_settings(app).your_name;
    let others = note
        .attendees
        .iter()
        .filter(|n| !notes_rules::is_you(n, &you));
    for name in others.chain(Some(&you)) {
        let name = name.trim();
        if !name.is_empty() && !words.iter().any(|w| w.starts_with(name)) {
            words.push(notes_rules::describe_word(
                name,
                Some("a person's name"),
                &[],
            ));
        }
    }
    let labels = speaker_labels(&note, &lines);
    let fixes = crate::ai::find_note_fixes(
        app,
        &config,
        &prompt_lines(&lines, &labels),
        &note.title,
        &words,
    )
    .await
    .map_err(|p| problem_code(p.kind))?;
    Ok(fixes
        .into_iter()
        .map(|f| {
            let line = &lines[f.index];
            SuggestedFix {
                line_id: line.id,
                at_ms: line.at_ms,
                heard: f.heard,
                word: f.word,
                text: line.text.clone(),
            }
        })
        .collect())
}

/// Drafts a follow-up email from the note's summary with your AI and opens
/// it in the Scratchpad. Errors are codes, as for Ask, plus "nosummary".
pub async fn follow_up(app: &AppHandle, note_id: i64) -> Result<(), String> {
    let config = notes_ai(app)?;
    let note = manager(app)
        .get(note_id)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| "gone".to_string())?;
    if note.summary.trim().is_empty() {
        return Err("nosummary".to_string());
    }
    let summary = notes_rules::NotesSummary {
        summary: note.summary.clone(),
        decisions: note.decisions.clone(),
        actions: note
            .actions
            .iter()
            .map(|a| (a.owner.clone(), a.text.clone()))
            .collect(),
        ..Default::default()
    };
    let your_name = crate::settings::get_settings(app).your_name;
    let request = notes_rules::follow_up_request(
        &note.title,
        &summary,
        &note.my_notes,
        Some(your_name.as_str()),
    );
    let email = crate::ai::follow_up(app, &config, request)
        .await
        .map_err(|p| problem_code(p.kind))?;
    let scratch = app
        .try_state::<Arc<crate::scratchpad::ScratchpadManager>>()
        .ok_or_else(|| "The Scratchpad isn't ready".to_string())?;
    let draft = scratch
        .create(&crate::managers::scratch_store::NewNote {
            text: format!("Follow-up: {}\n\n{email}", note.title),
            ..Default::default()
        })
        .map_err(|e| e.to_string())?;
    crate::scratchpad::show(app, Some(draft.id)).map_err(|e| e.to_string())
}

/// Dictated words for My notes: into the page when it's open, else saved at
/// the end of the note's My notes.
pub fn receive_dictation(app: &AppHandle, note_id: i64, text: String) {
    if text.trim().is_empty() {
        return;
    }
    // The side panel first: it's the one in front while you take notes.
    let open = |label: &str| {
        app.get_webview_window(label)
            .and_then(|w| w.is_visible().ok())
            .unwrap_or(false)
    };
    for label in [crate::notes_panel::WINDOW, "main"] {
        if open(label) {
            let _ = NoteInsert { note_id, text }.emit_to(app, label);
            return;
        }
    }
    let m = manager(app);
    let result = m.get(note_id).and_then(|note| {
        let note = note.ok_or_else(|| anyhow!("That note is gone"))?;
        let joined = if note.my_notes.trim().is_empty() {
            text.trim().to_string()
        } else {
            format!("{}\n{}", note.my_notes.trim_end(), text.trim())
        };
        m.set_my_notes(note_id, &joined)
    });
    match result {
        Ok(()) => m.changed(),
        Err(e) => error!("Couldn't save the dictation in My notes: {e}"),
    }
}
