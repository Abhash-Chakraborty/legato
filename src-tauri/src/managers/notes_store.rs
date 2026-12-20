//! Notes' tables: recordings with their transcript lines, tags, action items
//! and summary. Plain rusqlite, like `scratch_store`; `NotesManager` wraps
//! it with files and events.

use anyhow::{anyhow, Result};
use chrono::{Duration, NaiveDate};
use rusqlite::{params, Connection, OptionalExtension, Row};
use serde::{Deserialize, Serialize};
use specta::Type;
use std::collections::HashMap;

use crate::document::{self, Block, Run};
use crate::notes_rules::{clock, NoteOutline, NotesSummary};

/// A voice memo is the microphone alone; a meeting adds what the PC plays.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum NoteKind {
    Memo,
    Meeting,
}

impl NoteKind {
    pub fn as_str(self) -> &'static str {
        match self {
            NoteKind::Memo => "memo",
            NoteKind::Meeting => "meeting",
        }
    }

    fn parse(s: &str) -> Self {
        if s == "meeting" {
            NoteKind::Meeting
        } else {
            NoteKind::Memo
        }
    }
}

/// Where a note is in its life.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum NoteStatus {
    Recording,
    /// Stopped; the last lines are still being transcribed.
    Transcribing,
    /// The transcript is done; a summary is being written.
    Summarising,
    Ready,
}

impl NoteStatus {
    fn as_str(self) -> &'static str {
        match self {
            NoteStatus::Recording => "recording",
            NoteStatus::Transcribing => "transcribing",
            NoteStatus::Summarising => "summarising",
            NoteStatus::Ready => "ready",
        }
    }

    fn parse(s: &str) -> Self {
        match s {
            "recording" => NoteStatus::Recording,
            "transcribing" => NoteStatus::Transcribing,
            "summarising" => NoteStatus::Summarising,
            _ => NoteStatus::Ready,
        }
    }
}

/// Who said a line: the microphone, or what the PC played.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum Speaker {
    You,
    Them,
}

impl Speaker {
    pub fn as_str(self) -> &'static str {
        match self {
            Speaker::You => "you",
            Speaker::Them => "them",
        }
    }

    fn parse(s: &str) -> Self {
        if s == "them" {
            Speaker::Them
        } else {
            Speaker::You
        }
    }
}

/// A note as the list shows it, without its transcript.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Type)]
pub struct Note {
    pub id: i64,
    pub title: String,
    pub kind: NoteKind,
    pub status: NoteStatus,
    /// The app whose sound was recorded, when one app was.
    pub app: Option<String>,
    pub app_path: Option<String>,
    /// The microphone and the system audio, by name, as recorded.
    pub microphone: Option<String>,
    pub system_audio: Option<String>,
    /// Unix seconds.
    pub started_at: i64,
    pub duration_ms: i64,
    /// The audio's file name in the notes folder, until it is deleted.
    pub audio_file: Option<String>,
    pub tags: Vec<String>,
    pub my_notes: String,
    pub summary: String,
    pub decisions: Vec<String>,
    /// "Ollama · qwen2.5:7b", the model that wrote the summary.
    pub summary_model: Option<String>,
    pub summary_at: Option<i64>,
    /// Why there is no summary, when writing one failed.
    pub summary_error: Option<String>,
    /// When a line was last corrected (Unix seconds).
    #[serde(default)]
    pub edited_at: Option<i64>,
    /// Names given to the note's voices; the rest are "Speaker 2" and so on.
    #[serde(default)]
    pub speakers: Vec<NoteSpeaker>,
    /// Lines that couldn't be transcribed.
    pub failed_lines: i64,
    /// Of those, the ones that can be tried again from the audio.
    #[serde(default)]
    pub retryable: i64,
    pub lines: i64,
    pub actions: Vec<NoteAction>,
    /// The summary's topics, timed details and the people it names.
    #[serde(default)]
    pub outline: NoteOutline,
    /// Who was invited, when the note began with a calendar meeting, and
    /// anyone seen in the call.
    #[serde(default)]
    pub attendees: Vec<String>,
    /// Who was seen in the call (a Meet window's people). None in notes
    /// from before Legato kept them apart from who was invited.
    #[serde(default)]
    pub seen: Option<Vec<String>>,
    /// The folder the note is in, by name.
    #[serde(default)]
    pub folder: Option<String>,
    /// The meeting's link, such as "https://meet.google.com/abc-defg-hij":
    /// from the calendar, or read from the Meet window when the calendar
    /// shares no link.
    #[serde(default)]
    pub link: Option<String>,
    /// The language you chose for the summary, as a code such as "es";
    /// None writes it in the conversation's own.
    #[serde(default)]
    pub summary_language: Option<String>,
    /// Corrections to the transcript will update the summary shortly.
    #[serde(default)]
    pub summary_due: bool,
    /// Screenshots taken while it recorded, in order.
    #[serde(default)]
    pub shots: Vec<NoteShot>,
}

/// A screenshot taken while a note recorded.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct NoteShot {
    pub id: i64,
    pub note_id: i64,
    /// Milliseconds from the start of the recording.
    pub at_ms: i64,
    /// The picture's file name in the notes folder.
    pub file: String,
    pub width: i64,
    pub height: i64,
    pub bytes: i64,
    /// The words Windows read on the screen, for the summary; empty when
    /// it read none.
    #[serde(default)]
    pub text: String,
}

/// A folder of notes, with how many it holds.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct NoteFolder {
    pub name: String,
    pub notes: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct NoteLine {
    pub id: i64,
    pub note_id: i64,
    /// Milliseconds from the start of the recording.
    pub at_ms: i64,
    pub end_ms: i64,
    pub who: Speaker,
    pub text: String,
    /// Which voice said it, 1, 2, …, when the speaker model told voices
    /// apart; None before that, or when it couldn't tell.
    #[serde(default)]
    pub speaker: Option<i64>,
    /// When each word of `text` was said, as (start, end) in milliseconds
    /// from the start of the recording, one pair per word; None when the
    /// speech model gave no word times (Whisper).
    #[serde(default)]
    pub word_ms: Option<Vec<(i64, i64)>>,
}

/// A name given to one of a note's voices.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct NoteSpeaker {
    pub speaker: i64,
    pub name: String,
    /// The name came from a voice saved in an earlier meeting, not from you.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub recognised: bool,
}

/// A voice saved when you named someone, so later meetings recognise them.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct Voice {
    pub id: i64,
    pub name: String,
    /// The clip's file in the voices folder.
    pub file: String,
    /// The clip's length.
    pub ms: i64,
    /// When it last named someone, or was saved (Unix seconds).
    pub used_at: i64,
}

const LINE_COLUMNS: &str = "id, note_id, at_ms, end_ms, who, text, speaker, word_ms";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct NoteAction {
    pub id: i64,
    pub owner: String,
    pub text: String,
    pub done: bool,
}

/// A note and everything in it, for Undo after a delete.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Type)]
pub struct DeletedRecording {
    pub note: Note,
    pub lines: Vec<NoteLine>,
    #[serde(default)]
    pub failed: Vec<FailedLine>,
}

/// A stretch of a recording the speech model couldn't transcribe, kept so
/// it can be tried again from the note's audio.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct FailedLine {
    pub id: i64,
    pub note_id: i64,
    pub at_ms: i64,
    pub end_ms: i64,
    pub who: Speaker,
}

/// What a search matched in a note: a line of its transcript, or None when
/// the title, a tag, the summary or My notes matched.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct NoteMatch {
    pub id: i64,
    pub line: Option<NoteLine>,
}

pub struct NewNote<'a> {
    pub title: &'a str,
    pub kind: NoteKind,
    pub app: Option<&'a str>,
    pub app_path: Option<&'a str>,
    pub microphone: Option<&'a str>,
    pub system_audio: Option<&'a str>,
    pub started_at: i64,
}

const COLUMNS: &str = "id, title, kind, status, app, app_path, microphone, system_audio,
    started_at, duration_ms, audio_file, my_notes, summary, decisions, summary_model,
    summary_at, summary_error, failed_lines, edited_at, outline, attendees, seen, folder, link,
    summary_language,
    (SELECT COUNT(*) FROM note_line l WHERE l.note_id = note.id) AS lines,
    (SELECT COUNT(*) FROM note_failed_line f WHERE f.note_id = note.id) AS retryable";

fn map(row: &Row<'_>) -> rusqlite::Result<Note> {
    let kind: String = row.get("kind")?;
    let status: String = row.get("status")?;
    let decisions: String = row.get("decisions")?;
    let outline: Option<String> = row.get("outline")?;
    let attendees: Option<String> = row.get("attendees")?;
    let seen: Option<String> = row.get("seen")?;
    Ok(Note {
        id: row.get("id")?,
        title: row.get("title")?,
        kind: NoteKind::parse(&kind),
        status: NoteStatus::parse(&status),
        app: row.get("app")?,
        app_path: row.get("app_path")?,
        microphone: row.get("microphone")?,
        system_audio: row.get("system_audio")?,
        started_at: row.get("started_at")?,
        duration_ms: row.get("duration_ms")?,
        audio_file: row.get("audio_file")?,
        tags: Vec::new(),
        my_notes: row.get("my_notes")?,
        summary: row.get("summary")?,
        decisions: serde_json::from_str(&decisions).unwrap_or_default(),
        summary_model: row.get("summary_model")?,
        summary_at: row.get("summary_at")?,
        summary_error: row.get("summary_error")?,
        edited_at: row.get("edited_at")?,
        speakers: Vec::new(),
        failed_lines: row.get("failed_lines")?,
        retryable: row.get("retryable")?,
        lines: row.get("lines")?,
        actions: Vec::new(),
        outline: outline
            .and_then(|o| serde_json::from_str(&o).ok())
            .unwrap_or_default(),
        attendees: attendees
            .and_then(|a| serde_json::from_str(&a).ok())
            .unwrap_or_default(),
        seen: seen.and_then(|a| serde_json::from_str(&a).ok()),
        folder: row.get("folder")?,
        link: row.get("link")?,
        summary_language: row.get("summary_language")?,
        summary_due: false,
        shots: Vec::new(),
    })
}

fn map_shot(r: &Row<'_>) -> rusqlite::Result<NoteShot> {
    Ok(NoteShot {
        id: r.get(0)?,
        note_id: r.get(1)?,
        at_ms: r.get(2)?,
        file: r.get(3)?,
        width: r.get(4)?,
        height: r.get(5)?,
        bytes: r.get(6)?,
        text: r.get(7)?,
    })
}

const SHOT_COLUMNS: &str = "id, note_id, at_ms, file, width, height, bytes, text";

/// A note's screenshots, in the order they were taken.
pub fn shots(conn: &Connection, note_id: i64) -> Result<Vec<NoteShot>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT {SHOT_COLUMNS} FROM note_shot WHERE note_id = ?1 ORDER BY at_ms, id"
    ))?;
    let rows = stmt
        .query_map(params![note_id], map_shot)?
        .collect::<rusqlite::Result<_>>()?;
    Ok(rows)
}

/// Saves a screenshot's row once its picture is written.
pub fn add_shot(
    conn: &Connection,
    note_id: i64,
    at_ms: i64,
    file: &str,
    size: (i64, i64),
    bytes: i64,
) -> Result<NoteShot> {
    conn.execute(
        "INSERT INTO note_shot (note_id, at_ms, file, width, height, bytes)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![note_id, at_ms, file, size.0, size.1, bytes],
    )?;
    Ok(NoteShot {
        id: conn.last_insert_rowid(),
        note_id,
        at_ms,
        file: file.to_string(),
        width: size.0,
        height: size.1,
        bytes,
        text: String::new(),
    })
}

/// Keeps the words read on a screenshot.
pub fn set_shot_text(conn: &Connection, id: i64, text: &str) -> Result<()> {
    conn.execute(
        "UPDATE note_shot SET text = ?2 WHERE id = ?1",
        params![id, text],
    )?;
    Ok(())
}

/// Removes a screenshot's row and returns it, for Undo; its picture stays
/// until Undo has gone.
pub fn delete_shot(conn: &Connection, id: i64) -> Result<Option<NoteShot>> {
    let shot = conn
        .query_row(
            &format!("SELECT {SHOT_COLUMNS} FROM note_shot WHERE id = ?1"),
            params![id],
            map_shot,
        )
        .optional()?;
    if shot.is_some() {
        conn.execute("DELETE FROM note_shot WHERE id = ?1", params![id])?;
    }
    Ok(shot)
}

/// Puts a screenshot's row back with its id.
pub fn restore_shot(conn: &Connection, shot: &NoteShot) -> Result<()> {
    conn.execute(
        "INSERT OR IGNORE INTO note_shot (id, note_id, at_ms, file, width, height, bytes, text)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        params![
            shot.id,
            shot.note_id,
            shot.at_ms,
            shot.file,
            shot.width,
            shot.height,
            shot.bytes,
            shot.text
        ],
    )?;
    Ok(())
}

/// Whether any note still shows this picture.
pub fn shot_file_in_use(conn: &Connection, file: &str) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM note_shot WHERE file = ?1)",
        params![file],
        |r| r.get(0),
    )?)
}

fn map_line(row: &Row<'_>) -> rusqlite::Result<NoteLine> {
    let who: String = row.get("who")?;
    let word_ms: Option<String> = row.get("word_ms")?;
    Ok(NoteLine {
        id: row.get("id")?,
        note_id: row.get("note_id")?,
        at_ms: row.get("at_ms")?,
        end_ms: row.get("end_ms")?,
        who: Speaker::parse(&who),
        text: row.get("text")?,
        speaker: row.get("speaker")?,
        word_ms: word_ms.and_then(|w| serde_json::from_str(&w).ok()),
    })
}

/// Word times as the `word_ms` column keeps them.
fn word_ms_json(word_ms: Option<&[(i64, i64)]>) -> Option<String> {
    word_ms.and_then(|w| serde_json::to_string(w).ok())
}

fn fill(conn: &Connection, mut note: Note) -> Result<Note> {
    let mut stmt =
        conn.prepare("SELECT tag FROM note_tag WHERE note_id = ?1 ORDER BY tag COLLATE NOCASE")?;
    note.tags = stmt
        .query_map(params![note.id], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    let mut stmt = conn.prepare(
        "SELECT id, owner, text, done FROM note_action WHERE note_id = ?1 ORDER BY position, id",
    )?;
    let mut speakers = conn.prepare(
        "SELECT speaker, name, recognised FROM note_speaker WHERE note_id = ?1 ORDER BY speaker",
    )?;
    note.speakers = speakers
        .query_map(params![note.id], |r| {
            Ok(NoteSpeaker {
                speaker: r.get(0)?,
                name: r.get(1)?,
                recognised: r.get(2)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?;
    note.actions = stmt
        .query_map(params![note.id], |r| {
            Ok(NoteAction {
                id: r.get(0)?,
                owner: r.get(1)?,
                text: r.get(2)?,
                done: r.get(3)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?;
    note.shots = shots(conn, note.id)?;
    Ok(note)
}

/// Every note, newest first.
pub fn list(conn: &Connection) -> Result<Vec<Note>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT {COLUMNS} FROM note ORDER BY started_at DESC, id DESC"
    ))?;
    let notes = stmt
        .query_map([], map)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    notes.into_iter().map(|n| fill(conn, n)).collect()
}

pub fn get(conn: &Connection, id: i64) -> Result<Option<Note>> {
    let note = conn
        .query_row(
            &format!("SELECT {COLUMNS} FROM note WHERE id = ?1"),
            params![id],
            map,
        )
        .optional()?;
    note.map(|n| fill(conn, n)).transpose()
}

pub fn create(conn: &Connection, new: &NewNote<'_>) -> Result<Note> {
    conn.execute(
        "INSERT INTO note (title, kind, status, app, app_path, microphone, system_audio, started_at,
            seen)
         VALUES (?1, ?2, 'recording', ?3, ?4, ?5, ?6, ?7, '[]')",
        params![
            new.title,
            new.kind.as_str(),
            new.app,
            new.app_path,
            new.microphone,
            new.system_audio,
            new.started_at
        ],
    )?;
    get(conn, conn.last_insert_rowid())?.ok_or_else(|| anyhow!("The new note wasn't saved"))
}

/// The transcript, in order.
pub fn lines(conn: &Connection, note_id: i64) -> Result<Vec<NoteLine>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT {LINE_COLUMNS} FROM note_line WHERE note_id = ?1 ORDER BY at_ms, id"
    ))?;
    let lines = stmt
        .query_map(params![note_id], map_line)?
        .collect::<rusqlite::Result<_>>()?;
    Ok(lines)
}

/// A line without word times, as tests add them.
#[cfg(test)]
pub fn add_line(
    conn: &Connection,
    note_id: i64,
    at_ms: i64,
    end_ms: i64,
    who: Speaker,
    text: &str,
) -> Result<NoteLine> {
    add_timed_line(conn, note_id, at_ms, end_ms, who, text, None)
}

/// A line with when each of its words was said, when the model said so.
pub fn add_timed_line(
    conn: &Connection,
    note_id: i64,
    at_ms: i64,
    end_ms: i64,
    who: Speaker,
    text: &str,
    word_ms: Option<Vec<(i64, i64)>>,
) -> Result<NoteLine> {
    conn.execute(
        "INSERT INTO note_line (note_id, at_ms, end_ms, who, text, word_ms)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![
            note_id,
            at_ms,
            end_ms,
            who.as_str(),
            text,
            word_ms_json(word_ms.as_deref())
        ],
    )?;
    Ok(NoteLine {
        id: conn.last_insert_rowid(),
        note_id,
        at_ms,
        end_ms,
        who,
        text: text.to_string(),
        speaker: None,
        word_ms,
    })
}

pub fn remove_line(conn: &Connection, line_id: i64) -> Result<()> {
    conn.execute("DELETE FROM note_line WHERE id = ?1", params![line_id])?;
    Ok(())
}

pub fn line(conn: &Connection, line_id: i64) -> Result<Option<NoteLine>> {
    Ok(conn
        .query_row(
            &format!("SELECT {LINE_COLUMNS} FROM note_line WHERE id = ?1"),
            params![line_id],
            map_line,
        )
        .optional()?)
}

/// A line's corrected words, or who said it. New words keep to the audio:
/// their times follow from the line's old words (`align_words`).
pub fn update_line(
    conn: &Connection,
    line_id: i64,
    who: Speaker,
    speaker: Option<i64>,
    text: &str,
) -> Result<NoteLine> {
    let text = text.trim();
    if text.is_empty() {
        return Err(anyhow!("A line needs some words; delete it instead"));
    }
    let before = line(conn, line_id)?.ok_or_else(|| anyhow!("That line is gone"))?;
    if before.text != text {
        let word_ms = crate::notes_rules::realign_words(
            &before.text,
            before.word_ms.as_deref(),
            text,
            before.at_ms,
            before.end_ms,
        );
        conn.execute(
            "UPDATE note_line SET word_ms = ?2 WHERE id = ?1",
            params![line_id, word_ms_json(word_ms.as_deref())],
        )?;
    }
    // Given to someone by hand: later passes of the speaker model leave it.
    conn.execute(
        "UPDATE note_line SET speaker_fixed = 1
         WHERE id = ?1 AND (who != ?2 OR speaker IS NOT ?3)",
        params![line_id, who.as_str(), speaker],
    )?;
    conn.execute(
        "UPDATE note_line SET who = ?2, speaker = ?3, text = ?4 WHERE id = ?1",
        params![line_id, who.as_str(), speaker, text],
    )?;
    line(conn, line_id)?.ok_or_else(|| anyhow!("That line is gone"))
}

/// Notes that the transcript was corrected now.
pub fn mark_edited(conn: &Connection, note_id: i64, at: i64) -> Result<()> {
    conn.execute(
        "UPDATE note SET edited_at = ?2 WHERE id = ?1",
        params![note_id, at],
    )?;
    Ok(())
}

/// Puts a deleted line back as it was, id and all.
pub fn restore_line(conn: &Connection, line: &NoteLine) -> Result<()> {
    conn.execute(
        "INSERT OR REPLACE INTO note_line (id, note_id, at_ms, end_ms, who, text, speaker, word_ms)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        params![
            line.id,
            line.note_id,
            line.at_ms,
            line.end_ms,
            line.who.as_str(),
            line.text,
            line.speaker,
            word_ms_json(line.word_ms.as_deref())
        ],
    )?;
    Ok(())
}

/// Lines the speaker model may give to a voice: not given to someone by
/// hand, and on `side` when there is one.
pub fn speaker_lines(
    conn: &Connection,
    note_id: i64,
    side: Option<Speaker>,
) -> Result<Vec<NoteLine>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT {LINE_COLUMNS} FROM note_line
         WHERE note_id = ?1 AND speaker_fixed = 0 AND (?2 IS NULL OR who = ?2)
         ORDER BY at_ms, id"
    ))?;
    let lines = stmt
        .query_map(params![note_id, side.map(|s| s.as_str())], map_line)?
        .collect::<rusqlite::Result<_>>()?;
    Ok(lines)
}

/// Who said each line, from the speaker model. Names stay with their
/// numbers; a name whose voice no longer says anything goes.
pub fn set_speakers(
    conn: &mut Connection,
    note_id: i64,
    lines: &[(i64, Option<i64>)],
) -> Result<()> {
    let tx = conn.transaction()?;
    for (line_id, speaker) in lines {
        tx.execute(
            "UPDATE note_line SET speaker = ?3 WHERE id = ?1 AND note_id = ?2",
            params![line_id, note_id, speaker],
        )?;
    }
    tx.execute(
        "DELETE FROM note_speaker WHERE note_id = ?1 AND speaker <> ?2 AND speaker NOT IN
         (SELECT speaker FROM note_line WHERE note_id = ?1 AND speaker IS NOT NULL)",
        params![note_id, THEM_SIDE],
    )?;
    tx.commit()?;
    Ok(())
}

/// Names a voice; an empty name goes back to "Speaker 2".
pub fn name_speaker(conn: &Connection, note_id: i64, speaker: i64, name: &str) -> Result<()> {
    let name = name.trim();
    if name.is_empty() {
        conn.execute(
            "DELETE FROM note_speaker WHERE note_id = ?1 AND speaker = ?2",
            params![note_id, speaker],
        )?;
    } else {
        conn.execute(
            "INSERT INTO note_speaker (note_id, speaker, name) VALUES (?1, ?2, ?3)
             ON CONFLICT (note_id, speaker)
             DO UPDATE SET name = excluded.name, recognised = 0, voice_id = NULL",
            params![note_id, speaker, name],
        )?;
    }
    Ok(())
}

/// Names a voice after the saved voice it sounds like.
pub fn recognise_speaker(
    conn: &Connection,
    note_id: i64,
    speaker: i64,
    voice: &Voice,
    now: i64,
) -> Result<()> {
    conn.execute(
        "INSERT INTO note_speaker (note_id, speaker, name, recognised, voice_id)
         VALUES (?1, ?2, ?3, 1, ?4)
         ON CONFLICT (note_id, speaker) DO NOTHING",
        params![note_id, speaker, voice.name, voice.id],
    )?;
    conn.execute(
        "UPDATE voice SET used_at = ?2 WHERE id = ?1",
        params![voice.id, now],
    )?;
    Ok(())
}

fn map_voice(r: &rusqlite::Row) -> rusqlite::Result<Voice> {
    Ok(Voice {
        id: r.get("id")?,
        name: r.get("name")?,
        file: r.get("file")?,
        ms: r.get("ms")?,
        used_at: r.get("used_at")?,
    })
}

/// The saved voices, the most recently heard first.
pub fn voices(conn: &Connection) -> Result<Vec<Voice>> {
    let mut stmt = conn.prepare("SELECT * FROM voice ORDER BY used_at DESC, id DESC")?;
    let voices = stmt
        .query_map([], map_voice)?
        .collect::<rusqlite::Result<_>>()?;
    Ok(voices)
}

pub fn voice_named(conn: &Connection, name: &str) -> Result<Option<Voice>> {
    Ok(conn
        .query_row(
            "SELECT * FROM voice WHERE name = ?1",
            params![name.trim()],
            map_voice,
        )
        .optional()?)
}

/// Saves a voice under a name, or gives a saved one a new clip. Returns
/// the clip file it replaced, to remove.
pub fn save_voice(
    conn: &Connection,
    name: &str,
    file: &str,
    ms: i64,
    now: i64,
) -> Result<Option<String>> {
    let old = voice_named(conn, name)?;
    conn.execute(
        "INSERT INTO voice (name, file, ms, created_at, used_at) VALUES (?1, ?2, ?3, ?4, ?4)
         ON CONFLICT (name) DO UPDATE SET file = excluded.file, ms = excluded.ms, used_at = excluded.used_at",
        params![name.trim(), file, ms, now],
    )?;
    Ok(old.map(|v| v.file).filter(|f| f != file))
}

/// Forgets a saved voice; returns its clip file, to remove.
pub fn delete_voice(conn: &Connection, id: i64) -> Result<Option<String>> {
    let file = conn
        .query_row("SELECT file FROM voice WHERE id = ?1", params![id], |r| {
            r.get(0)
        })
        .optional()?;
    conn.execute("DELETE FROM voice WHERE id = ?1", params![id])?;
    conn.execute(
        "UPDATE note_speaker SET voice_id = NULL WHERE voice_id = ?1",
        params![id],
    )?;
    Ok(file)
}

/// Lines by the other speaker that overlap `[from_ms, to_ms]`.
pub fn lines_near(
    conn: &Connection,
    note_id: i64,
    who: Speaker,
    from_ms: i64,
    to_ms: i64,
) -> Result<Vec<NoteLine>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT {LINE_COLUMNS} FROM note_line
         WHERE note_id = ?1 AND who = ?2 AND end_ms >= ?3 AND at_ms <= ?4"
    ))?;
    let lines = stmt
        .query_map(params![note_id, who.as_str(), from_ms, to_ms], map_line)?
        .collect::<rusqlite::Result<_>>()?;
    Ok(lines)
}

pub fn set_status(conn: &Connection, id: i64, status: NoteStatus) -> Result<()> {
    conn.execute(
        "UPDATE note SET status = ?2 WHERE id = ?1",
        params![id, status.as_str()],
    )?;
    Ok(())
}

pub fn add_failed_line(
    conn: &Connection,
    note_id: i64,
    at_ms: i64,
    end_ms: i64,
    who: Speaker,
) -> Result<()> {
    conn.execute(
        "INSERT INTO note_failed_line (note_id, at_ms, end_ms, who) VALUES (?1, ?2, ?3, ?4)",
        params![note_id, at_ms, end_ms, who.as_str()],
    )?;
    Ok(())
}

pub fn failed_lines(conn: &Connection, note_id: i64) -> Result<Vec<FailedLine>> {
    let mut stmt = conn.prepare(
        "SELECT id, note_id, at_ms, end_ms, who FROM note_failed_line
         WHERE note_id = ?1 ORDER BY at_ms",
    )?;
    let rows = stmt.query_map(params![note_id], |row| {
        let who: String = row.get("who")?;
        Ok(FailedLine {
            id: row.get("id")?,
            note_id: row.get("note_id")?,
            at_ms: row.get("at_ms")?,
            end_ms: row.get("end_ms")?,
            who: Speaker::parse(&who),
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// A failed line that was transcribed on a retry; the note's count follows.
pub fn resolve_failed_line(conn: &Connection, line: &FailedLine) -> Result<()> {
    conn.execute(
        "DELETE FROM note_failed_line WHERE id = ?1",
        params![line.id],
    )?;
    conn.execute(
        "UPDATE note SET failed_lines = MAX(failed_lines - 1, 0) WHERE id = ?1",
        params![line.note_id],
    )?;
    Ok(())
}

pub fn finish_recording(
    conn: &Connection,
    id: i64,
    duration_ms: i64,
    audio_file: Option<&str>,
    failed_lines: i64,
) -> Result<()> {
    conn.execute(
        "UPDATE note SET duration_ms = ?2, audio_file = ?3, failed_lines = ?4 WHERE id = ?1",
        params![id, duration_ms, audio_file, failed_lines],
    )?;
    Ok(())
}

pub fn rename(conn: &Connection, id: i64, title: &str) -> Result<()> {
    let title = title.trim();
    if title.is_empty() {
        return Err(anyhow!("A note needs a title"));
    }
    conn.execute(
        "UPDATE note SET title = ?2 WHERE id = ?1",
        params![id, title],
    )?;
    Ok(())
}

pub fn set_my_notes(conn: &Connection, id: i64, text: &str) -> Result<()> {
    conn.execute(
        "UPDATE note SET my_notes = ?2 WHERE id = ?1",
        params![id, text],
    )?;
    Ok(())
}

pub fn add_tag(conn: &Connection, id: i64, tag: &str) -> Result<()> {
    let tag = tag.trim();
    if tag.is_empty() {
        return Ok(());
    }
    conn.execute(
        "INSERT OR IGNORE INTO note_tag (note_id, tag) VALUES (?1, ?2)",
        params![id, tag],
    )?;
    Ok(())
}

pub fn remove_tag(conn: &Connection, id: i64, tag: &str) -> Result<()> {
    conn.execute(
        "DELETE FROM note_tag WHERE note_id = ?1 AND tag = ?2",
        params![id, tag],
    )?;
    Ok(())
}

pub fn set_action_done(conn: &Connection, action_id: i64, done: bool) -> Result<()> {
    conn.execute(
        "UPDATE note_action SET done = ?2 WHERE id = ?1",
        params![action_id, done],
    )?;
    Ok(())
}

/// Replaces the summary, its decisions and its action items.
pub fn set_summary(
    conn: &mut Connection,
    id: i64,
    summary: &NotesSummary,
    model: &str,
    at: i64,
) -> Result<()> {
    let tx = conn.transaction()?;
    tx.execute(
        "UPDATE note SET summary = ?2, decisions = ?3, summary_model = ?4, summary_at = ?5,
            summary_error = NULL, outline = ?6 WHERE id = ?1",
        params![
            id,
            summary.summary,
            serde_json::to_string(&summary.decisions)?,
            model,
            at,
            serde_json::to_string(&summary.outline)?
        ],
    )?;
    // A step ticked off stays ticked when the new summary lists it again.
    let done: Vec<String> = {
        let mut stmt = tx.prepare("SELECT text FROM note_action WHERE note_id = ?1 AND done")?;
        let rows = stmt.query_map(params![id], |r| r.get::<_, String>(0))?;
        rows.map(|t| t.map(|t| t.trim().to_lowercase()))
            .collect::<rusqlite::Result<_>>()?
    };
    tx.execute("DELETE FROM note_action WHERE note_id = ?1", params![id])?;
    for (position, (owner, text)) in summary.actions.iter().enumerate() {
        let was_done = done.contains(&text.trim().to_lowercase());
        tx.execute(
            "INSERT INTO note_action (note_id, owner, text, done, position)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![id, owner, text, was_done, position as i64],
        )?;
    }
    tx.commit()?;
    Ok(())
}

/// Longest folder name.
pub const FOLDER_CHARS: usize = 60;

fn folder_name(name: &str) -> Result<String> {
    let name = name.split_whitespace().collect::<Vec<_>>().join(" ");
    if name.is_empty() {
        return Err(anyhow!("A folder needs a name"));
    }
    if name.chars().count() > FOLDER_CHARS {
        return Err(anyhow!(
            "Keep a folder's name under {FOLDER_CHARS} characters"
        ));
    }
    Ok(name)
}

/// Makes a folder unless one by that name (in any case) is there; returns
/// the name as kept.
pub fn add_folder(conn: &Connection, name: &str) -> Result<String> {
    let name = folder_name(name)?;
    conn.execute(
        "INSERT OR IGNORE INTO note_folder (name, created_at) VALUES (?1, ?2)",
        params![name, chrono::Utc::now().timestamp()],
    )?;
    Ok(conn.query_row(
        "SELECT name FROM note_folder WHERE name = ?1",
        [&name],
        |r| r.get(0),
    )?)
}

/// Every folder, A to Z, with its finished notes counted.
pub fn folders(conn: &Connection) -> Result<Vec<NoteFolder>> {
    let mut stmt = conn.prepare(
        "SELECT f.name, (SELECT COUNT(*) FROM note n
            WHERE n.folder = f.name COLLATE NOCASE AND n.status = 'ready')
         FROM note_folder f ORDER BY f.name COLLATE NOCASE",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok(NoteFolder {
            name: r.get(0)?,
            notes: r.get(1)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Renames a folder; into a folder that's already there, its notes join
/// that one.
pub fn rename_folder(conn: &mut Connection, from: &str, to: &str) -> Result<String> {
    let to = folder_name(to)?;
    let tx = conn.transaction()?;
    let existing: Option<String> = tx
        .query_row(
            "SELECT name FROM note_folder WHERE name = ?1 AND name <> ?2",
            params![to, from],
            |r| r.get(0),
        )
        .optional()?;
    let kept = match existing {
        Some(name) => {
            tx.execute("DELETE FROM note_folder WHERE name = ?1", [from])?;
            name
        }
        None => {
            tx.execute(
                "UPDATE note_folder SET name = ?2 WHERE name = ?1",
                params![from, to],
            )?;
            to
        }
    };
    tx.execute(
        "UPDATE note SET folder = ?2 WHERE folder = ?1 COLLATE NOCASE",
        params![from, kept],
    )?;
    tx.commit()?;
    Ok(kept)
}

/// Removes a folder; its notes stay, in no folder. Returns them, so the
/// folder can be put back.
pub fn delete_folder(conn: &mut Connection, name: &str) -> Result<Vec<i64>> {
    let tx = conn.transaction()?;
    let ids = {
        let mut stmt = tx.prepare("SELECT id FROM note WHERE folder = ?1 COLLATE NOCASE")?;
        let rows = stmt.query_map([name], |r| r.get(0))?;
        rows.collect::<rusqlite::Result<Vec<i64>>>()?
    };
    tx.execute(
        "UPDATE note SET folder = NULL WHERE folder = ?1 COLLATE NOCASE",
        [name],
    )?;
    tx.execute("DELETE FROM note_folder WHERE name = ?1", [name])?;
    tx.commit()?;
    Ok(ids)
}

/// Puts notes in a folder (made if it isn't there), or in none.
pub fn set_folder(conn: &mut Connection, ids: &[i64], folder: Option<&str>) -> Result<()> {
    let tx = conn.transaction()?;
    let folder = match folder {
        Some(name) => Some(add_folder(&tx, name)?),
        None => None,
    };
    for id in ids {
        tx.execute(
            "UPDATE note SET folder = ?2 WHERE id = ?1",
            params![id, folder],
        )?;
    }
    tx.commit()?;
    Ok(())
}

/// The people seen in the call.
pub fn set_seen(conn: &Connection, id: i64, people: &[String]) -> Result<()> {
    conn.execute(
        "UPDATE note SET seen = ?2 WHERE id = ?1",
        params![id, serde_json::to_string(people)?],
    )?;
    Ok(())
}

/// The meeting's link.
pub fn set_link(conn: &Connection, id: i64, link: &str) -> Result<()> {
    conn.execute("UPDATE note SET link = ?2 WHERE id = ?1", params![id, link])?;
    Ok(())
}

/// The language you chose for the note's summary, or None for the
/// conversation's own.
pub fn set_summary_language(conn: &Connection, id: i64, language: Option<&str>) -> Result<()> {
    conn.execute(
        "UPDATE note SET summary_language = ?2 WHERE id = ?1",
        params![id, language],
    )?;
    Ok(())
}

/// The people invited to the meeting the note began with, and anyone seen
/// in the call.
pub fn set_attendees(conn: &Connection, id: i64, people: &[String]) -> Result<()> {
    conn.execute(
        "UPDATE note SET attendees = ?2 WHERE id = ?1",
        params![id, serde_json::to_string(people)?],
    )?;
    Ok(())
}

/// Saves the summary's outline on its own: the kind you chose.
pub fn set_outline(conn: &Connection, id: i64, outline: &NoteOutline) -> Result<()> {
    conn.execute(
        "UPDATE note SET outline = ?2 WHERE id = ?1",
        params![id, serde_json::to_string(outline)?],
    )?;
    Ok(())
}

pub fn set_summary_error(conn: &Connection, id: i64, error: Option<&str>) -> Result<()> {
    conn.execute(
        "UPDATE note SET summary_error = ?2 WHERE id = ?1",
        params![id, error],
    )?;
    Ok(())
}

/// Every tag in use, for Add tag and the filter.
pub fn tags(conn: &Connection) -> Result<Vec<String>> {
    let mut stmt = conn.prepare("SELECT DISTINCT tag FROM note_tag ORDER BY tag COLLATE NOCASE")?;
    let tags = stmt
        .query_map([], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(tags)
}

/// Notes whose title, tags, summary, My notes or transcript contain `query`,
/// newest first, each with the first matching line when the transcript
/// matched.
pub fn search(conn: &Connection, query: &str) -> Result<Vec<NoteMatch>> {
    let query = query.trim();
    if query.is_empty() {
        return Ok(Vec::new());
    }
    let pattern = format!(
        "%{}%",
        query
            .replace('\\', "\\\\")
            .replace('%', "\\%")
            .replace('_', "\\_")
    );
    let mut stmt = conn.prepare(
        "SELECT n.id,
            (SELECT l.id FROM note_line l WHERE l.note_id = n.id
                AND l.text LIKE ?1 ESCAPE '\\' ORDER BY l.at_ms LIMIT 1) AS line_id,
            n.title LIKE ?1 ESCAPE '\\' OR n.summary LIKE ?1 ESCAPE '\\'
                OR n.my_notes LIKE ?1 ESCAPE '\\'
                OR EXISTS (SELECT 1 FROM note_tag t WHERE t.note_id = n.id
                    AND t.tag LIKE ?1 ESCAPE '\\') AS direct
         FROM note n ORDER BY n.started_at DESC, n.id DESC",
    )?;
    let rows = stmt
        .query_map(params![pattern], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, Option<i64>>(1)?,
                r.get::<_, bool>(2)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut matches = Vec::new();
    for (id, line_id, direct) in rows {
        if line_id.is_none() && !direct {
            continue;
        }
        let line = match line_id {
            Some(line_id) if !direct => conn
                .query_row(
                    &format!("SELECT {LINE_COLUMNS} FROM note_line WHERE id = ?1"),
                    params![line_id],
                    map_line,
                )
                .optional()?,
            _ => None,
        };
        matches.push(NoteMatch { id, line });
    }
    Ok(matches)
}

/// Removes a note and returns it whole, for Undo.
pub fn delete(conn: &mut Connection, id: i64) -> Result<Option<DeletedRecording>> {
    let Some(note) = get(conn, id)? else {
        return Ok(None);
    };
    let lines = lines(conn, id)?;
    let failed = failed_lines(conn, id)?;
    let tx = conn.transaction()?;
    // The note carries its screenshots, so a restore brings them back.
    for table in [
        "note_line",
        "note_tag",
        "note_action",
        "note_failed_line",
        "note_speaker",
        "note_shot",
    ] {
        tx.execute(
            &format!("DELETE FROM {table} WHERE note_id = ?1"),
            params![id],
        )?;
    }
    tx.execute("DELETE FROM note WHERE id = ?1", params![id])?;
    tx.commit()?;
    Ok(Some(DeletedRecording {
        note,
        lines,
        failed,
    }))
}

/// Puts a deleted note back with its id.
pub fn restore(conn: &mut Connection, deleted: &DeletedRecording) -> Result<()> {
    let n = &deleted.note;
    let tx = conn.transaction()?;
    tx.execute(
        "INSERT INTO note (id, title, kind, status, app, app_path, microphone, system_audio,
            started_at, duration_ms, audio_file, my_notes, summary, decisions, summary_model,
            summary_at, summary_error, failed_lines, edited_at, outline, attendees, folder, seen,
            link, summary_language)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18,
            ?19, ?20, ?21, ?22, ?23, ?24, ?25)",
        params![
            n.id,
            n.title,
            n.kind.as_str(),
            n.status.as_str(),
            n.app,
            n.app_path,
            n.microphone,
            n.system_audio,
            n.started_at,
            n.duration_ms,
            n.audio_file,
            n.my_notes,
            n.summary,
            serde_json::to_string(&n.decisions)?,
            n.summary_model,
            n.summary_at,
            n.summary_error,
            n.failed_lines,
            n.edited_at,
            serde_json::to_string(&n.outline)?,
            serde_json::to_string(&n.attendees)?,
            n.folder,
            n.seen.as_ref().map(serde_json::to_string).transpose()?,
            n.link,
            n.summary_language
        ],
    )?;
    if let Some(folder) = &n.folder {
        add_folder(&tx, folder)?;
    }
    for tag in &n.tags {
        tx.execute(
            "INSERT INTO note_tag (note_id, tag) VALUES (?1, ?2)",
            params![n.id, tag],
        )?;
    }
    for (position, a) in n.actions.iter().enumerate() {
        tx.execute(
            "INSERT INTO note_action (id, note_id, owner, text, done, position)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![a.id, n.id, a.owner, a.text, a.done, position as i64],
        )?;
    }
    for l in &deleted.lines {
        tx.execute(
            "INSERT INTO note_line (id, note_id, at_ms, end_ms, who, text, speaker, word_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                l.id,
                n.id,
                l.at_ms,
                l.end_ms,
                l.who.as_str(),
                l.text,
                l.speaker,
                word_ms_json(l.word_ms.as_deref())
            ],
        )?;
    }
    for s in &n.speakers {
        tx.execute(
            "INSERT INTO note_speaker (note_id, speaker, name, recognised) VALUES (?1, ?2, ?3, ?4)",
            params![n.id, s.speaker, s.name, s.recognised],
        )?;
    }
    for f in &deleted.failed {
        tx.execute(
            "INSERT INTO note_failed_line (id, note_id, at_ms, end_ms, who)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![f.id, n.id, f.at_ms, f.end_ms, f.who.as_str()],
        )?;
    }
    for shot in &n.shots {
        restore_shot(&tx, shot)?;
    }
    tx.commit()?;
    Ok(())
}

/// Two notes as they were before one was merged into the other, so Undo
/// can put both back.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Type)]
pub struct MergedNotes {
    pub kept: DeletedRecording,
    pub merged: DeletedRecording,
    /// What a restore leaves out: the saved voice behind each named voice
    /// (note, number, voice) and the lines whose speaker was set by hand.
    #[serde(default)]
    pub voices: Vec<(i64, i64, i64)>,
    #[serde(default)]
    pub fixed: Vec<i64>,
    /// The two recordings were joined into one, so Undo needs the first
    /// one's audio, set aside until Undo runs out.
    #[serde(default)]
    pub joined_audio: bool,
}

/// The note and what's in it, without removing anything.
fn snapshot(conn: &Connection, id: i64) -> Result<DeletedRecording> {
    let note = get(conn, id)?.ok_or_else(|| anyhow!("Note {id} is gone"))?;
    Ok(DeletedRecording {
        lines: lines(conn, id)?,
        failed: failed_lines(conn, id)?,
        note,
    })
}

/// One named voice of a note: number, name, recognised, saved voice.
type SpeakerRow = (i64, String, bool, Option<i64>);

/// A note's named voices.
fn speaker_rows(conn: &Connection, id: i64) -> Result<Vec<SpeakerRow>> {
    let mut stmt = conn.prepare(
        "SELECT speaker, name, recognised, voice_id FROM note_speaker WHERE note_id = ?1",
    )?;
    let rows = stmt
        .query_map(params![id], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
        })?
        .collect::<rusqlite::Result<_>>()?;
    Ok(rows)
}

/// Puts `later`'s transcript after `earlier`'s, as one meeting, and removes
/// `later`. Its lines and the stretches that couldn't be transcribed move on
/// by `offset_ms`, where its audio starts in the joined recording; its voices
/// get numbers after `earlier`'s, except one saved voice heard in both,
/// which keeps `earlier`'s number; its tags, tasks, attendees and My notes
/// join `earlier`'s. `duration_ms` and `audio_file` describe the joined
/// recording. Returns both notes as they were, for Undo.
pub fn merge(
    conn: &mut Connection,
    earlier: i64,
    later: i64,
    offset_ms: i64,
    duration_ms: i64,
    audio_file: Option<&str>,
) -> Result<MergedNotes> {
    if earlier == later {
        return Err(anyhow!("A note can't be merged into itself"));
    }
    let kept = snapshot(conn, earlier)?;
    let merged = snapshot(conn, later)?;
    let ours = speaker_rows(conn, earlier)?;
    let theirs = speaker_rows(conn, later)?;
    let voices = [(earlier, &ours), (later, &theirs)]
        .into_iter()
        .flat_map(|(id, rows)| rows.iter().filter_map(move |s| Some((id, s.0, s.3?))))
        .collect();
    let fixed = {
        let mut stmt = conn
            .prepare("SELECT id FROM note_line WHERE note_id IN (?1, ?2) AND speaker_fixed = 1")?;
        let ids = stmt
            .query_map(params![earlier, later], |r| r.get(0))?
            .collect::<rusqlite::Result<Vec<i64>>>()?;
        ids
    };

    let mut next = kept
        .lines
        .iter()
        .filter_map(|l| l.speaker)
        .chain(ours.iter().map(|s| s.0))
        .max()
        .unwrap_or(0)
        .max(0);
    let numbers: std::collections::BTreeSet<i64> = merged
        .lines
        .iter()
        .filter_map(|l| l.speaker)
        .chain(theirs.iter().map(|s| s.0))
        .collect();
    let mut map = std::collections::HashMap::new();
    for n in numbers {
        let voice = theirs.iter().find(|s| s.0 == n).and_then(|s| s.3);
        let same = voice.and_then(|v| ours.iter().find(|s| s.3 == Some(v)).map(|s| s.0));
        // THEM_SIDE names the whole other side in both notes alike.
        let to = match same {
            _ if n < 1 => n,
            Some(s) => s,
            None => {
                next += 1;
                next
            }
        };
        map.insert(n, to);
    }
    let shift = |w: Vec<(i64, i64)>| -> Vec<(i64, i64)> {
        w.into_iter()
            .map(|(s, e)| (s + offset_ms, e + offset_ms))
            .collect()
    };

    let tx = conn.transaction()?;
    for l in &merged.lines {
        tx.execute(
            "UPDATE note_line SET note_id = ?2, at_ms = ?3, end_ms = ?4, speaker = ?5, word_ms = ?6
             WHERE id = ?1",
            params![
                l.id,
                earlier,
                l.at_ms + offset_ms,
                l.end_ms + offset_ms,
                l.speaker.map(|s| map.get(&s).copied().unwrap_or(s)),
                word_ms_json(l.word_ms.clone().map(shift).as_deref())
            ],
        )?;
    }
    tx.execute(
        "UPDATE note_failed_line SET note_id = ?2, at_ms = at_ms + ?3, end_ms = end_ms + ?3
         WHERE note_id = ?1",
        params![later, earlier, offset_ms],
    )?;
    tx.execute(
        "UPDATE note_shot SET note_id = ?2, at_ms = at_ms + ?3 WHERE note_id = ?1",
        params![later, earlier, offset_ms],
    )?;
    for (speaker, name, recognised, voice) in &theirs {
        tx.execute(
            "INSERT OR IGNORE INTO note_speaker (note_id, speaker, name, recognised, voice_id)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![
                earlier,
                map.get(speaker).copied().unwrap_or(*speaker),
                name,
                recognised,
                voice
            ],
        )?;
    }
    tx.execute(
        "INSERT OR IGNORE INTO note_tag (note_id, tag) SELECT ?2, tag FROM note_tag WHERE note_id = ?1",
        params![later, earlier],
    )?;
    let base: i64 = tx.query_row(
        "SELECT COALESCE(MAX(position) + 1, 0) FROM note_action WHERE note_id = ?1",
        params![earlier],
        |r| r.get(0),
    )?;
    tx.execute(
        "UPDATE note_action SET note_id = ?2, position = position + ?3 WHERE note_id = ?1",
        params![later, earlier, base],
    )?;
    let (a, b) = (&kept.note, &merged.note);
    let my_notes = [a.my_notes.trim(), b.my_notes.trim()]
        .into_iter()
        .filter(|t| !t.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n");
    let attendees = crate::notes_rules::merge_people(
        [&a.attendees, &b.attendees].map(Vec::as_slice).into_iter(),
    );
    let seen = match (&a.seen, &b.seen) {
        (None, None) => None,
        (a, b) => Some(crate::notes_rules::merge_people(
            [a, b].into_iter().map(|s| s.as_deref().unwrap_or_default()),
        )),
    };
    let kind = if b.kind == NoteKind::Meeting {
        b.kind
    } else {
        a.kind
    };
    tx.execute(
        "UPDATE note SET duration_ms = ?2, audio_file = ?3, my_notes = ?4, attendees = ?5,
            failed_lines = failed_lines + ?6, kind = ?7, seen = ?8, link = ?9,
            summary_language = ?10
         WHERE id = ?1",
        params![
            earlier,
            duration_ms,
            audio_file,
            my_notes,
            serde_json::to_string(&attendees)?,
            b.failed_lines,
            kind.as_str(),
            seen.as_ref().map(serde_json::to_string).transpose()?,
            a.link.as_ref().or(b.link.as_ref()),
            a.summary_language.as_ref().or(b.summary_language.as_ref())
        ],
    )?;
    for table in ["note_tag", "note_speaker"] {
        tx.execute(
            &format!("DELETE FROM {table} WHERE note_id = ?1"),
            params![later],
        )?;
    }
    tx.execute("DELETE FROM note WHERE id = ?1", params![later])?;
    tx.commit()?;
    Ok(MergedNotes {
        kept,
        merged,
        voices,
        fixed,
        joined_audio: false,
    })
}

/// Undoes `merge`: both notes as they were, with their ids.
pub fn unmerge(conn: &mut Connection, before: &MergedNotes) -> Result<()> {
    delete(conn, before.kept.note.id)?;
    restore(conn, &before.kept)?;
    restore(conn, &before.merged)?;
    for (note, speaker, voice) in &before.voices {
        conn.execute(
            "UPDATE note_speaker SET voice_id = ?3 WHERE note_id = ?1 AND speaker = ?2",
            params![note, speaker, voice],
        )?;
    }
    for id in &before.fixed {
        conn.execute(
            "UPDATE note_line SET speaker_fixed = 1 WHERE id = ?1",
            params![id],
        )?;
    }
    Ok(())
}

/// Finished notes started before `before` (Unix seconds) that still have
/// audio, with its file name.
pub fn audio_started_before(conn: &Connection, before: i64) -> Result<Vec<(i64, String)>> {
    let mut stmt = conn.prepare(
        "SELECT id, audio_file FROM note
         WHERE audio_file IS NOT NULL AND status = 'ready' AND started_at < ?1",
    )?;
    let rows = stmt
        .query_map([before], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(rows)
}

/// Forgets a note's audio file; the transcript and the rest stay.
pub fn clear_audio(conn: &Connection, id: i64) -> Result<()> {
    conn.execute("UPDATE note SET audio_file = NULL WHERE id = ?1", [id])?;
    Ok(())
}

/// Notes left in Recording or Transcribing by a crash or a quit: they keep
/// what was transcribed and become ready.
pub fn recover_unfinished(conn: &Connection) -> Result<Vec<i64>> {
    let mut stmt = conn.prepare(
        "SELECT id FROM note WHERE status IN ('recording', 'transcribing', 'summarising')",
    )?;
    let ids: Vec<i64> = stmt
        .query_map([], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    conn.execute(
        "UPDATE note SET status = 'ready' WHERE status IN ('recording', 'transcribing', 'summarising')",
        [],
    )?;
    Ok(ids)
}

/// The speaker number a name for the whole other side goes under: the
/// people on a call before (or without) the speaker model tells them apart.
pub const THEM_SIDE: i64 = -1;

/// What a line's speaker is called: their name, "Speaker 2" (`numbered`
/// with `{n}`), the other side's name, or You or Them.
pub fn speaker_label(
    note: &Note,
    line: &NoteLine,
    you: &str,
    them: &str,
    numbered: &str,
) -> String {
    match (line.who, line.speaker) {
        (_, Some(n)) => note
            .speakers
            .iter()
            .find(|s| s.speaker == n)
            .map(|s| s.name.clone())
            .unwrap_or_else(|| numbered.replace("{n}", &n.to_string())),
        (Speaker::You, None) => you.to_string(),
        (Speaker::Them, None) => note
            .speakers
            .iter()
            .find(|s| s.speaker == THEM_SIDE)
            .map(|s| s.name.clone())
            .unwrap_or_else(|| them.to_string()),
    }
}

/// The note as Markdown, for Copy and Export.
/// A decision or task written "Title: what it means" as (title, rest);
/// anything else is all rest.
pub fn split_title(text: &str) -> (Option<&str>, &str) {
    match text.split_once(": ") {
        Some((title, rest))
            if !rest.trim().is_empty()
                && title.chars().count() <= 60
                && !title.contains(['.', '!', '?']) =>
        {
            (Some(title.trim()), rest.trim())
        }
        _ => (None, text.trim()),
    }
}

/// The people the note names, apart (see `notes_rules::people_groups`),
/// leaving out `me`, the person who recorded.
pub fn people(note: &Note, me: &str) -> crate::notes_rules::PeopleGroups {
    let voices: Vec<String> = note.speakers.iter().map(|s| s.name.clone()).collect();
    crate::notes_rules::people_groups(
        &note.attendees,
        note.seen.as_deref(),
        &voices,
        &note.outline,
        me,
    )
}

/// The groups as one line: "Attended: Priya Shah, Sahil · Mentioned: Simon".
fn people_line(people: &crate::notes_rules::PeopleGroups) -> String {
    [
        ("Attended", &people.attended),
        ("Invited", &people.invited),
        ("Mentioned", &people.mentioned),
    ]
    .iter()
    .filter(|(_, names)| !names.is_empty())
    .map(|(label, names)| format!("{label}: {}", names.join(", ")))
    .collect::<Vec<_>>()
    .join(" · ")
}

/// The note as Markdown; `names` are the transcript's labels for you and
/// the other side, then your name.
pub fn markdown(note: &Note, lines: &[NoteLine], names: (&str, &str, &str)) -> String {
    let (you, them, me) = names;
    let mut out = format!("# {}\n\n", note.title);
    let people = people(note, me);
    if !people.is_empty() {
        out.push_str(&format!("{}\n\n", people_line(&people)));
    }
    if !note.tags.is_empty() {
        out.push_str(&format!("Tags: {}\n\n", note.tags.join(", ")));
    }
    if !note.summary.is_empty() {
        out.push_str(&format!("## Summary\n\n{}\n\n", note.summary));
        for t in &note.outline.topics {
            out.push_str(&format!("**{}**  \n{}\n\n", t.heading, t.text));
        }
    }
    if !note.decisions.is_empty() {
        out.push_str("## Decisions\n\n");
        for d in &note.decisions {
            match split_title(d) {
                (Some(title), rest) => out.push_str(&format!("- **{title}**: {rest}\n")),
                (None, rest) => out.push_str(&format!("- {rest}\n")),
            }
        }
        out.push('\n');
    }
    for section in &note.outline.sections {
        out.push_str(&format!("## {}\n\n", section.heading));
        for point in &section.points {
            out.push_str(&format!("- {point}\n"));
        }
        out.push('\n');
    }
    if !note.actions.is_empty() {
        out.push_str("## Next steps\n\n");
        for a in &note.actions {
            let mark = if a.done { "x" } else { " " };
            let text = match split_title(&a.text) {
                (Some(title), rest) => format!("**{title}**: {rest}"),
                (None, rest) => rest.to_string(),
            };
            out.push_str(&format!("- [{mark}] [{}] {text}\n", a.owner));
        }
        out.push('\n');
    }
    if !note.outline.details.is_empty() {
        out.push_str("## Details\n\n");
        for d in &note.outline.details {
            let at = d
                .at_ms
                .map(|ms| format!(" ({})", clock(ms)))
                .unwrap_or_default();
            out.push_str(&format!("**{}**: {}{at}\n\n", d.heading, d.text));
        }
    }
    if !note.my_notes.trim().is_empty() {
        out.push_str(&format!("## My notes\n\n{}\n\n", note.my_notes.trim()));
    }
    if !lines.is_empty() {
        out.push_str("## Transcript\n\n");
        for l in lines {
            let who = speaker_label(note, l, you, them, "Speaker {n}");
            out.push_str(&format!("{} {}: {}\n", clock(l.at_ms), who, l.text));
        }
    }
    out.trim_end().to_string() + "\n"
}

/// The note as HTML for pasting into Google Docs or Word, which keep its
/// headings, lists and bold titles. The transcript stays out: it belongs
/// in the export, not in notes someone reads.
/// The note as HTML for Copy for Google Docs, without its transcript; `me`
/// is your name, left out of its people.
pub fn html(note: &Note, when: &str, me: &str) -> String {
    document::html(&blocks(note, when, me, None))
}

/// The note as a Word file, transcript included, for Export and for the
/// copy kept in a folder (Google Drive's, say).
pub fn docx(
    note: &Note,
    when: &str,
    lines: &[NoteLine],
    names: (&str, &str, &str),
    pictures: &[(i64, Vec<u8>)],
) -> Result<Vec<u8>> {
    let (you, them, me) = names;
    let mut blocks = blocks(note, when, me, Some((lines, you, them)));
    let shots = shot_blocks(note, pictures);
    if !shots.is_empty() {
        // Before the transcript, which runs long.
        let at = blocks
            .iter()
            .position(|b| matches!(b, Block::Heading(h) if h == "Transcript"))
            .unwrap_or(blocks.len());
        blocks.splice(at..at, shots);
    }
    document::docx(&blocks)
}

/// A note's screenshots for a Word file, each with when it was taken.
/// `pictures` are the JPEGs by screenshot; one without its picture is left
/// out.
fn shot_blocks(note: &Note, pictures: &[(i64, Vec<u8>)]) -> Vec<Block> {
    let mut out = Vec::new();
    for shot in &note.shots {
        let Some((_, jpeg)) = pictures.iter().find(|(id, _)| *id == shot.id) else {
            continue;
        };
        if out.is_empty() {
            out.push(Block::Heading("Screenshots".into()));
        }
        out.push(Block::Image {
            jpeg: jpeg.clone(),
            width: shot.width.max(1) as u32,
            height: shot.height.max(1) as u32,
            caption: format!("Screenshot at {}", clock(shot.at_ms)),
        });
    }
    out
}

/// The note's parts in reading order: the summary and its topics, then
/// decisions, next steps, details, your own notes and, when given, the
/// transcript.
fn blocks(
    note: &Note,
    when: &str,
    me: &str,
    transcript: Option<(&[NoteLine], &str, &str)>,
) -> Vec<Block> {
    let mut out = vec![Block::Title(note.title.clone())];
    let people = people(note, me);
    let mut meta = vec![when.to_string()];
    if !people.is_empty() {
        meta.push(people_line(&people));
    }
    out.push(Block::Para(vec![Run::italic(meta.join(" · "))]));
    if !note.summary.is_empty() {
        out.push(Block::Heading("Summary".into()));
        out.push(Block::Para(vec![Run::plain(note.summary.as_str())]));
        for t in &note.outline.topics {
            out.push(Block::Para(vec![
                Run::bold(t.heading.as_str()),
                Run::plain(format!("\n{}", t.text)),
            ]));
        }
    }
    let item = |lead: String, text: &str| match split_title(text) {
        (Some(title), rest) => vec![
            Run::plain(lead),
            Run::bold(title),
            Run::plain(format!(": {rest}")),
        ],
        (None, rest) => vec![Run::plain(format!("{lead}{rest}"))],
    };
    let tidy =
        |runs: Vec<Run>| -> Vec<Run> { runs.into_iter().filter(|r| !r.text.is_empty()).collect() };
    if !note.decisions.is_empty() {
        out.push(Block::Heading("Decisions".into()));
        for d in &note.decisions {
            out.push(Block::Bullet(tidy(item(String::new(), d))));
        }
    }
    for section in &note.outline.sections {
        out.push(Block::Heading(section.heading.clone()));
        for point in &section.points {
            out.push(Block::Bullet(vec![Run::plain(point.as_str())]));
        }
    }
    if !note.actions.is_empty() {
        out.push(Block::Heading("Next steps".into()));
        for a in &note.actions {
            let mark = if a.done { "☑" } else { "☐" };
            out.push(Block::Bullet(tidy(item(
                format!("{mark} [{}] ", a.owner),
                &a.text,
            ))));
        }
    }
    if !note.outline.details.is_empty() {
        out.push(Block::Heading("Details".into()));
        for d in &note.outline.details {
            let at = d
                .at_ms
                .map(|ms| format!(" ({})", clock(ms)))
                .unwrap_or_default();
            out.push(Block::Para(vec![
                Run::bold(d.heading.as_str()),
                Run::plain(format!(": {}{at}", d.text)),
            ]));
        }
    }
    if !note.my_notes.trim().is_empty() {
        out.push(Block::Heading("My notes".into()));
        for para in note.my_notes.trim().split("\n\n") {
            out.push(Block::Para(vec![Run::plain(para)]));
        }
    }
    if let Some((lines, you, them)) = transcript.filter(|(lines, ..)| !lines.is_empty()) {
        out.push(Block::Heading("Transcript".into()));
        for l in lines {
            let who = speaker_label(note, l, you, them, "Speaker {n}");
            out.push(Block::Para(vec![
                Run::plain(format!("{} ", clock(l.at_ms))),
                Run::bold(format!("{who}:")),
                Run::plain(format!(" {}", l.text)),
            ]));
        }
    }
    out
}

// ----------------------------------------------------------- Insights

/// A finished meeting, as Insights' Meetings tab counts it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MeetingRow {
    /// The local day it started.
    pub day: NaiveDate,
    pub duration_ms: i64,
    pub tags: Vec<String>,
    pub attendees: Vec<String>,
    pub seen: Option<Vec<String>>,
    /// Names given to its voices.
    pub voices: Vec<String>,
}

/// Every finished meeting, oldest first: notes recorded as meetings that
/// the summary didn't call a memo. Voice memos aren't meetings.
pub fn meeting_rows(conn: &Connection) -> Result<Vec<MeetingRow>> {
    let mut tags: HashMap<i64, Vec<String>> = HashMap::new();
    let mut stmt = conn.prepare("SELECT note_id, tag FROM note_tag ORDER BY tag COLLATE NOCASE")?;
    for row in stmt.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))? {
        let (id, tag) = row?;
        tags.entry(id).or_default().push(tag);
    }
    let mut voices: HashMap<i64, Vec<String>> = HashMap::new();
    let mut stmt = conn.prepare("SELECT note_id, name FROM note_speaker ORDER BY speaker")?;
    for row in stmt.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))? {
        let (id, name) = row?;
        voices.entry(id).or_default().push(name);
    }
    let mut stmt = conn.prepare(
        "SELECT id, date(started_at, 'unixepoch', 'localtime'), duration_ms, outline, attendees,
            seen
         FROM note
         WHERE kind = 'meeting' AND status <> 'recording' AND duration_ms > 0
         ORDER BY started_at, id",
    )?;
    let rows = stmt
        .query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, Option<String>>(3)?,
                r.get::<_, Option<String>>(4)?,
                r.get::<_, Option<String>>(5)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut out = Vec::with_capacity(rows.len());
    for (id, day, duration_ms, outline, attendees, seen) in rows {
        let Ok(day) = NaiveDate::parse_from_str(&day, "%Y-%m-%d") else {
            continue;
        };
        let kind = outline
            .and_then(|o| serde_json::from_str::<NoteOutline>(&o).ok())
            .and_then(|o| o.kind);
        if kind.as_deref() == Some("memo") {
            continue;
        }
        out.push(MeetingRow {
            day,
            duration_ms,
            tags: tags.remove(&id).unwrap_or_default(),
            attendees: attendees
                .and_then(|a| serde_json::from_str(&a).ok())
                .unwrap_or_default(),
            seen: seen.and_then(|s| serde_json::from_str(&s).ok()),
            voices: voices.remove(&id).unwrap_or_default(),
        });
    }
    Ok(out)
}

/// Meetings and their time.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct MeetingTotals {
    pub meetings: i64,
    pub ms: i64,
}

/// A week of the meetings chart.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct MeetingWeek {
    /// Its first day, YYYY-MM-DD; the last week ends today.
    pub start: String,
    pub meetings: i64,
    pub ms: i64,
    /// Time under each of `MeetingInsights::topics` in order, then Other.
    pub topics: Vec<i64>,
}

/// Someone you met with, and the time you spent in meetings together.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct MeetingPerson {
    pub name: String,
    pub meetings: i64,
    pub ms: i64,
}

/// What Insights' Meetings tab shows for a range.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct MeetingInsights {
    /// In the range.
    pub current: MeetingTotals,
    /// In the same span just before it; None for All.
    pub previous: Option<MeetingTotals>,
    /// Every meeting kept, whatever the range.
    pub all_meetings: i64,
    /// The tags with the most meeting time over the chart's weeks, most
    /// first.
    pub topics: Vec<String>,
    /// Oldest first.
    pub weeks: Vec<MeetingWeek>,
    /// The people you spent the most time in meetings with in the range.
    pub people: Vec<MeetingPerson>,
}

pub const MEETING_TOPICS_SHOWN: usize = 4;
pub const MEETING_PEOPLE_SHOWN: usize = 5;
/// Weeks the chart shows for 7 and 30 days, and at least for All.
const MEETING_WEEKS: i64 = 4;
/// At most a year of weeks for All.
const MEETING_WEEKS_MAX: i64 = 52;

fn meeting_totals<'a>(rows: impl Iterator<Item = &'a MeetingRow>) -> MeetingTotals {
    rows.fold(MeetingTotals::default(), |t, r| MeetingTotals {
        meetings: t.meetings + 1,
        ms: t.ms + r.duration_ms,
    })
}

/// The Meetings tab's numbers from `meeting_rows`, for a range ending
/// `today`. `me` is the person who recorded (Settings' your name); they
/// aren't among the people, and neither are the transcript's labels.
pub fn meeting_insights(
    rows: &[MeetingRow],
    range: crate::managers::history_store::InsightsRange,
    today: NaiveDate,
    me: &str,
) -> MeetingInsights {
    fn between(r: &MeetingRow, from: Option<NaiveDate>, to: NaiveDate) -> bool {
        r.day <= to && !matches!(from, Some(f) if r.day < f)
    }
    let day = |n: i64| today - Duration::days(n);
    let span = range.days();
    let start = span.map(|n| day(n - 1));
    let in_range: Vec<&MeetingRow> = rows.iter().filter(|r| between(r, start, today)).collect();
    let previous = span.map(|n| {
        meeting_totals(
            rows.iter()
                .filter(|r| between(r, Some(day(2 * n - 1)), day(n))),
        )
    });

    // Weeks end on today's weekday, like Words by week.
    let count = match (span, rows.iter().map(|r| r.day).min()) {
        (None, Some(first)) => {
            ((today - first).num_days() / 7 + 1).clamp(MEETING_WEEKS, MEETING_WEEKS_MAX)
        }
        _ => MEETING_WEEKS,
    };
    let chart_start = day(7 * count - 1);
    let charted: Vec<&MeetingRow> = rows
        .iter()
        .filter(|r| between(r, Some(chart_start), today))
        .collect();

    // Topics: the tags with the most time, spelled as first seen. A
    // meeting with two of them counts under the one with more.
    let mut tag_ms: Vec<(String, i64)> = Vec::new();
    for r in &charted {
        for tag in &r.tags {
            match tag_ms.iter_mut().find(|(t, _)| t.eq_ignore_ascii_case(tag)) {
                Some((_, ms)) => *ms += r.duration_ms,
                None => tag_ms.push((tag.clone(), r.duration_ms)),
            }
        }
    }
    tag_ms.sort_by(|a, b| {
        b.1.cmp(&a.1)
            .then_with(|| a.0.to_lowercase().cmp(&b.0.to_lowercase()))
    });
    let topics: Vec<String> = tag_ms
        .into_iter()
        .take(MEETING_TOPICS_SHOWN)
        .map(|(t, _)| t)
        .collect();
    let topic_of = |r: &MeetingRow| {
        topics
            .iter()
            .position(|t| r.tags.iter().any(|tag| tag.eq_ignore_ascii_case(t)))
            .unwrap_or(topics.len())
    };
    let weeks = (0..count)
        .map(|i| {
            let end = day(7 * (count - 1 - i));
            let from = end - Duration::days(6);
            let mut week = MeetingWeek {
                start: from.format("%Y-%m-%d").to_string(),
                topics: vec![0; topics.len() + 1],
                ..Default::default()
            };
            for r in charted.iter().filter(|r| between(r, Some(from), end)) {
                week.meetings += 1;
                week.ms += r.duration_ms;
                week.topics[topic_of(r)] += r.duration_ms;
            }
            week
        })
        .collect();

    // People: who was invited, seen in the call or named as a voice. The
    // same person under a shorter name in another meeting is one person.
    let mut people: Vec<MeetingPerson> = Vec::new();
    for r in &in_range {
        let groups = crate::notes_rules::people_groups(
            &r.attendees,
            r.seen.as_deref(),
            &r.voices,
            &NoteOutline::default(),
            me,
        );
        for name in groups.attended.iter().chain(&groups.invited) {
            match people
                .iter_mut()
                .find(|p| crate::notes_rules::same_person(&p.name, name))
            {
                Some(p) => {
                    p.meetings += 1;
                    p.ms += r.duration_ms;
                    let letters = |s: &str| s.chars().filter(|c| c.is_alphabetic()).count();
                    if letters(name) > letters(&p.name) && !name.contains('.') {
                        p.name = name.clone();
                    }
                }
                None => people.push(MeetingPerson {
                    name: name.clone(),
                    meetings: 1,
                    ms: r.duration_ms,
                }),
            }
        }
    }
    people.sort_by(|a, b| {
        b.ms.cmp(&a.ms)
            .then_with(|| b.meetings.cmp(&a.meetings))
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    people.truncate(MEETING_PEOPLE_SHOWN);

    MeetingInsights {
        current: meeting_totals(in_range.iter().copied()),
        previous,
        all_meetings: rows.len() as i64,
        topics,
        weeks,
        people,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn titles_split_off_decisions_and_tasks() {
        assert_eq!(
            split_title("Switch the workers: the code predates the new builds."),
            (
                Some("Switch the workers"),
                "the code predates the new builds."
            )
        );
        assert_eq!(
            split_title("Ship it. Then: rest"),
            (None, "Ship it. Then: rest")
        );
        assert_eq!(split_title("Plain task"), (None, "Plain task"));
    }

    fn db() -> Connection {
        let mut conn = Connection::open_in_memory().unwrap();
        rusqlite_migration::Migrations::new(super::super::history_store::MIGRATIONS.to_vec())
            .to_latest(&mut conn)
            .unwrap();
        conn
    }

    fn meeting(conn: &Connection) -> Note {
        create(
            conn,
            &NewNote {
                title: "Infra sync",
                kind: NoteKind::Meeting,
                app: Some("Microsoft Teams"),
                app_path: None,
                microphone: Some("Yeti X"),
                system_audio: Some("Microsoft Teams"),
                started_at: 1_760_700_000,
            },
        )
        .unwrap()
    }

    #[test]
    fn a_note_keeps_its_lines_tags_and_summary() {
        let mut conn = db();
        let note = meeting(&conn);
        assert_eq!(note.status, NoteStatus::Recording);
        add_line(
            &conn,
            note.id,
            11_000,
            14_000,
            Speaker::Them,
            "Netbird routes are up.",
        )
        .unwrap();
        add_line(
            &conn,
            note.id,
            4_000,
            9_000,
            Speaker::You,
            "Where are we with the ARM box?",
        )
        .unwrap();
        add_tag(&conn, note.id, "AIGHT RE").unwrap();
        add_tag(&conn, note.id, "aight re").unwrap();
        set_summary(
            &mut conn,
            note.id,
            &NotesSummary {
                summary: "Dokploy moves to the ARM box.".into(),
                decisions: vec!["Consolidate on the ARM box".into()],
                actions: vec![("Samir".into(), "Move Dokploy".into())],
                ..Default::default()
            },
            "Ollama · qwen2.5:7b",
            1_760_703_000,
        )
        .unwrap();
        let got = get(&conn, note.id).unwrap().unwrap();
        assert_eq!(got.tags, vec!["AIGHT RE"]);
        assert_eq!(got.lines, 2);
        assert_eq!(got.decisions, vec!["Consolidate on the ARM box"]);
        assert_eq!(got.actions[0].owner, "Samir");
        let lines = lines(&conn, note.id).unwrap();
        assert_eq!(lines[0].who, Speaker::You);
        set_action_done(&conn, got.actions[0].id, true).unwrap();
        assert!(get(&conn, note.id).unwrap().unwrap().actions[0].done);

        // A summary written again keeps the steps already ticked off.
        set_summary(
            &mut conn,
            note.id,
            &NotesSummary {
                summary: "Dokploy moves to the ARM box.".into(),
                actions: vec![
                    ("Abhash".into(), "Check the routes".into()),
                    ("Samir".into(), "move dokploy ".into()),
                ],
                ..Default::default()
            },
            "Ollama · qwen2.5:7b",
            1_760_704_000,
        )
        .unwrap();
        let actions = get(&conn, note.id).unwrap().unwrap().actions;
        assert_eq!(
            actions.iter().map(|a| a.done).collect::<Vec<_>>(),
            vec![false, true]
        );
    }

    #[test]
    fn word_times_follow_a_corrected_line() {
        let conn = db();
        let note = meeting(&conn);
        let timed = add_timed_line(
            &conn,
            note.id,
            1_000,
            3_000,
            Speaker::Them,
            "ship cubernetes today",
            Some(vec![(1_100, 1_400), (1_500, 2_200), (2_300, 2_900)]),
        )
        .unwrap();
        assert_eq!(super::line(&conn, timed.id).unwrap().unwrap(), timed);
        let fixed = update_line(
            &conn,
            timed.id,
            Speaker::Them,
            None,
            "ship Kube r netes today",
        )
        .unwrap();
        assert_eq!(
            fixed.word_ms,
            Some(vec![
                (1_100, 1_400),
                (1_500, 1_780),
                (1_780, 1_850),
                (1_850, 2_200),
                (2_300, 2_900)
            ])
        );
        // Who said it changes; the times don't.
        let given = update_line(&conn, timed.id, Speaker::You, None, &fixed.text).unwrap();
        assert_eq!(given.word_ms, fixed.word_ms);
        remove_line(&conn, timed.id).unwrap();
        restore_line(&conn, &given).unwrap();
        assert_eq!(super::line(&conn, timed.id).unwrap().unwrap(), given);

        // A line without times stays without them.
        let plain = add_line(&conn, note.id, 4_000, 5_000, Speaker::You, "hello").unwrap();
        let plain = update_line(&conn, plain.id, Speaker::You, None, "hello there").unwrap();
        assert_eq!(plain.word_ms, None);
    }

    #[test]
    fn search_finds_titles_tags_and_transcript_lines() {
        let conn = db();
        let note = meeting(&conn);
        add_line(
            &conn,
            note.id,
            58_000,
            61_000,
            Speaker::Them,
            "Blocked on the ADB API keys.",
        )
        .unwrap();
        add_tag(&conn, note.id, "AIGHT RE").unwrap();
        let by_line = search(&conn, "adb api").unwrap();
        assert_eq!(by_line.len(), 1);
        assert_eq!(by_line[0].line.as_ref().unwrap().at_ms, 58_000);
        let by_tag = search(&conn, "aight").unwrap();
        assert!(by_tag[0].line.is_none());
        assert!(search(&conn, "50%").unwrap().is_empty());
    }

    #[test]
    fn delete_and_restore_bring_everything_back() {
        let mut conn = db();
        let note = meeting(&conn);
        add_line(
            &conn,
            note.id,
            4_000,
            9_000,
            Speaker::You,
            "Okay, let's start.",
        )
        .unwrap();
        add_tag(&conn, note.id, "ALV").unwrap();
        let deleted = delete(&mut conn, note.id).unwrap().unwrap();
        assert!(get(&conn, note.id).unwrap().is_none());
        assert!(lines(&conn, note.id).unwrap().is_empty());
        restore(&mut conn, &deleted).unwrap();
        let back = get(&conn, note.id).unwrap().unwrap();
        assert_eq!(back.tags, vec!["ALV"]);
        assert_eq!(lines(&conn, note.id).unwrap().len(), 1);
    }

    #[test]
    fn unfinished_notes_become_ready() {
        let conn = db();
        let note = meeting(&conn);
        assert_eq!(recover_unfinished(&conn).unwrap(), vec![note.id]);
        assert_eq!(
            get(&conn, note.id).unwrap().unwrap().status,
            NoteStatus::Ready
        );
    }

    #[test]
    fn old_audio_is_found_and_forgotten() {
        let conn = db();
        let note = meeting(&conn);
        finish_recording(&conn, note.id, 60_000, Some("note-1.wav"), 0).unwrap();
        // Still recording counts as unfinished, so it isn't offered yet.
        assert!(audio_started_before(&conn, note.started_at + 1)
            .unwrap()
            .is_empty());
        recover_unfinished(&conn).unwrap();
        assert!(audio_started_before(&conn, note.started_at)
            .unwrap()
            .is_empty());
        assert_eq!(
            audio_started_before(&conn, note.started_at + 1).unwrap(),
            vec![(note.id, "note-1.wav".to_string())]
        );
        clear_audio(&conn, note.id).unwrap();
        let kept = get(&conn, note.id).unwrap().unwrap();
        assert_eq!(kept.audio_file, None);
        assert_eq!(kept.title, "Infra sync");
        assert!(audio_started_before(&conn, i64::MAX).unwrap().is_empty());
    }

    #[test]
    fn markdown_has_every_part() {
        let conn = db();
        let note = meeting(&conn);
        let line = add_line(
            &conn,
            note.id,
            1_410_000,
            1_412_000,
            Speaker::Them,
            "Extension, right?",
        )
        .unwrap();
        assert_eq!(note.seen, Some(vec![]));
        let names = |n: &[&str]| n.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        set_attendees(
            &conn,
            note.id,
            &names(&["Priya Shah", "Jo Park", "a.chakraborty"]),
        )
        .unwrap();
        set_seen(
            &conn,
            note.id,
            &names(&["Priya Shah", "Abhash Chakraborty"]),
        )
        .unwrap();
        let md = markdown(
            &get(&conn, note.id).unwrap().unwrap(),
            &[line],
            ("You", "Them", "Abhash Chakraborty"),
        );
        assert!(md.starts_with("# Infra sync\n\nAttended: Priya Shah · Invited: Jo Park\n"));
        assert!(md.contains("23:30 Them: Extension, right?"));
        assert_eq!(clock(3_725_000), "1:02:05");
    }

    #[test]
    fn copied_notes_keep_their_shape_and_word_files_add_the_transcript() {
        let conn = db();
        let mut note = meeting(&conn);
        let line = add_line(&conn, note.id, 65_000, 67_000, Speaker::Them, "Ship <it>.").unwrap();
        note.summary = "Workers move to Cloudflare.".into();
        note.outline.topics = vec![crate::notes_rules::OutlineTopic {
            heading: "Workers".into(),
            text: "They predate the builds.".into(),
            at_ms: None,
        }];
        note.outline.details = vec![crate::notes_rules::OutlineDetail {
            heading: "Builds".into(),
            text: "Twice as fast".into(),
            at_ms: Some(65_000),
        }];
        note.decisions = vec!["Switch: on Friday.".into(), "Plain one".into()];
        note.actions = vec![NoteAction {
            id: 1,
            owner: "You".into(),
            text: "Write it up: with images.".into(),
            done: true,
        }];
        note.my_notes = "First\nline\n\nSecond".into();
        assert_eq!(
            html(&note, "Oct 17", ""),
            "<h1>Infra sync</h1><p><i>Oct 17</i></p><h2>Summary</h2><p>Workers move to Cloudflare.</p>\
             <p><b>Workers</b><br>They predate the builds.</p><h2>Decisions</h2>\
             <ul><li><b>Switch</b>: on Friday.</li><li>Plain one</li></ul><h2>Next steps</h2>\
             <ul><li>☑ [You] <b>Write it up</b>: with images.</li></ul><h2>Details</h2>\
             <p><b>Builds</b>: Twice as fast (1:05)</p><h2>My notes</h2><p>First<br>line</p><p>Second</p>"
        );
        let bytes = docx(&note, "Oct 17", &[line], ("You", "Them", ""), &[]).unwrap();
        let mut zip = zip::ZipArchive::new(std::io::Cursor::new(bytes)).unwrap();
        let mut doc = String::new();
        std::io::Read::read_to_string(&mut zip.by_name("word/document.xml").unwrap(), &mut doc)
            .unwrap();
        assert!(doc.contains(">Transcript</w:t>"));
        assert!(doc.contains(">Them:</w:t>"));
        assert!(doc.contains("> Ship &lt;it&gt;.</w:t>"));
    }

    #[test]
    fn failed_lines_wait_for_a_retry_and_survive_undo() {
        let mut conn = db();
        let note = meeting(&conn);
        add_failed_line(&conn, note.id, 9_000, 12_000, Speaker::Them).unwrap();
        add_failed_line(&conn, note.id, 2_000, 4_000, Speaker::You).unwrap();
        finish_recording(&conn, note.id, 60_000, Some("a.wav"), 2).unwrap();

        let failed = failed_lines(&conn, note.id).unwrap();
        assert_eq!(failed.len(), 2);
        assert_eq!(failed[0].at_ms, 2_000);
        assert_eq!(failed[1].who, Speaker::Them);
        assert_eq!(get(&conn, note.id).unwrap().unwrap().retryable, 2);

        resolve_failed_line(&conn, &failed[0]).unwrap();
        let after = get(&conn, note.id).unwrap().unwrap();
        assert_eq!((after.failed_lines, after.retryable), (1, 1));

        let deleted = delete(&mut conn, note.id).unwrap().unwrap();
        assert!(failed_lines(&conn, note.id).unwrap().is_empty());
        restore(&mut conn, &deleted).unwrap();
        assert_eq!(
            failed_lines(&conn, note.id).unwrap(),
            vec![failed[1].clone()]
        );
    }

    #[test]
    fn a_line_is_corrected_and_comes_back_after_delete() {
        let conn = db();
        let note = meeting(&conn);
        let line = add_line(
            &conn,
            note.id,
            1_000,
            3_000,
            Speaker::Them,
            "ship cubernetes",
        )
        .unwrap();
        let fixed =
            update_line(&conn, line.id, Speaker::You, Some(2), " ship Kubernetes ").unwrap();
        assert_eq!(fixed.text, "ship Kubernetes");
        assert_eq!(fixed.who, Speaker::You);
        assert_eq!(fixed.speaker, Some(2));
        assert!(update_line(&conn, line.id, Speaker::You, None, "  ").is_err());

        remove_line(&conn, line.id).unwrap();
        assert!(super::line(&conn, line.id).unwrap().is_none());
        restore_line(&conn, &fixed).unwrap();
        assert_eq!(lines(&conn, note.id).unwrap(), vec![fixed]);
    }

    #[test]
    fn voices_are_told_apart_named_and_survive_undo() {
        let mut conn = db();
        let note = meeting(&conn);
        let a = add_line(&conn, note.id, 0, 2_000, Speaker::Them, "shall we start").unwrap();
        let b = add_line(&conn, note.id, 2_000, 4_000, Speaker::Them, "yes please").unwrap();
        let c = add_line(&conn, note.id, 4_000, 6_000, Speaker::You, "go ahead").unwrap();
        set_speakers(&mut conn, note.id, &[(a.id, Some(1)), (b.id, Some(2))]).unwrap();
        name_speaker(&conn, note.id, 2, " Priya ").unwrap();

        let note = get(&conn, note.id).unwrap().unwrap();
        let lines = lines(&conn, note.id).unwrap();
        let label = |l: &NoteLine| speaker_label(&note, l, "You", "Them", "Speaker {n}");
        assert_eq!(
            lines.iter().map(label).collect::<Vec<_>>(),
            ["Speaker 1", "Priya", "You"]
        );
        assert_eq!(lines[2].id, c.id);

        // Undo of a delete brings the names back.
        let deleted = delete(&mut conn, note.id).unwrap().unwrap();
        assert!(get(&conn, note.id).unwrap().is_none());
        restore(&mut conn, &deleted).unwrap();
        let back = get(&conn, note.id).unwrap().unwrap();
        assert_eq!(back.speakers, note.speakers);
        assert_eq!(super::lines(&conn, note.id).unwrap(), lines);

        // A line given to someone by hand is left out of the next pass.
        update_line(&conn, a.id, Speaker::Them, Some(2), "shall we start").unwrap();
        let open: Vec<i64> = speaker_lines(&conn, note.id, Some(Speaker::Them))
            .unwrap()
            .iter()
            .map(|l| l.id)
            .collect();
        assert_eq!(open, vec![b.id]);
        // A pass that no longer hears Priya drops her name; numbers keep theirs.
        set_speakers(&mut conn, note.id, &[(b.id, Some(1))]).unwrap();
        assert_eq!(get(&conn, note.id).unwrap().unwrap().speakers.len(), 1);
        set_speakers(&mut conn, note.id, &[(a.id, None), (b.id, None)]).unwrap();
        assert!(get(&conn, note.id).unwrap().unwrap().speakers.is_empty());

        set_speakers(&mut conn, note.id, &[(b.id, Some(1))]).unwrap();
        name_speaker(&conn, note.id, 1, "Sam").unwrap();
        name_speaker(&conn, note.id, 1, "").unwrap();
        assert!(get(&conn, note.id).unwrap().unwrap().speakers.is_empty());
    }

    #[test]
    fn the_other_side_can_be_named_before_its_voices_are_told_apart() {
        let mut conn = db();
        let note = meeting(&conn);
        let a = add_line(&conn, note.id, 0, 2_000, Speaker::Them, "hi there").unwrap();
        add_line(&conn, note.id, 2_000, 4_000, Speaker::You, "hello").unwrap();
        name_speaker(&conn, note.id, THEM_SIDE, "Alex").unwrap();
        let label = |conn: &Connection, note: &Note| {
            lines(conn, note.id)
                .unwrap()
                .iter()
                .map(|l| speaker_label(note, l, "You", "Them", "Speaker {n}"))
                .collect::<Vec<_>>()
        };
        let named = get(&conn, note.id).unwrap().unwrap();
        assert_eq!(label(&conn, &named), ["Alex", "You"]);
        // A speaker pass keeps the side's name; a voice it finds is numbered.
        set_speakers(&mut conn, note.id, &[(a.id, Some(1))]).unwrap();
        let passed = get(&conn, note.id).unwrap().unwrap();
        assert!(passed.speakers.iter().any(|s| s.speaker == THEM_SIDE));
        assert_eq!(label(&conn, &passed), ["Speaker 1", "You"]);
        name_speaker(&conn, note.id, THEM_SIDE, "").unwrap();
        set_speakers(&mut conn, note.id, &[(a.id, None)]).unwrap();
        let cleared = get(&conn, note.id).unwrap().unwrap();
        assert_eq!(label(&conn, &cleared), ["Them", "You"]);
    }

    #[test]
    fn named_voices_are_saved_recognised_and_forgotten() {
        let mut conn = db();
        let note = meeting(&conn);
        let a = add_line(&conn, note.id, 0, 4_000, Speaker::Them, "morning all").unwrap();
        set_speakers(&mut conn, note.id, &[(a.id, Some(1))]).unwrap();

        assert_eq!(
            save_voice(&conn, "Priya", "v1.wav", 6_000, 100).unwrap(),
            None
        );
        // The same name, any case, gets the new clip; the old file goes.
        assert_eq!(
            save_voice(&conn, "priya", "v2.wav", 8_000, 200).unwrap(),
            Some("v1.wav".to_string())
        );
        let saved = voices(&conn).unwrap();
        assert_eq!(saved.len(), 1);
        assert_eq!((saved[0].file.as_str(), saved[0].ms), ("v2.wav", 8_000));

        recognise_speaker(&conn, note.id, 1, &saved[0], 300).unwrap();
        let named = get(&conn, note.id).unwrap().unwrap().speakers;
        assert_eq!(named[0].name, "Priya");
        assert!(named[0].recognised);
        assert_eq!(voices(&conn).unwrap()[0].used_at, 300);
        // A name you give wins over a recognised one, and isn't overwritten.
        name_speaker(&conn, note.id, 1, "Priya S").unwrap();
        recognise_speaker(&conn, note.id, 1, &saved[0], 400).unwrap();
        let named = get(&conn, note.id).unwrap().unwrap().speakers;
        assert_eq!(
            (named[0].name.as_str(), named[0].recognised),
            ("Priya S", false)
        );

        assert_eq!(
            delete_voice(&conn, saved[0].id).unwrap(),
            Some("v2.wav".to_string())
        );
        assert!(voices(&conn).unwrap().is_empty());
    }

    #[test]
    fn notes_go_in_folders() {
        let mut conn = db();
        let a = meeting(&conn);
        let b = meeting(&conn);
        for id in [a.id, b.id] {
            set_status(&conn, id, NoteStatus::Ready).unwrap();
        }
        assert_eq!(
            add_folder(&conn, "  Client   calls ").unwrap(),
            "Client calls"
        );
        assert_eq!(add_folder(&conn, "client CALLS").unwrap(), "Client calls");
        assert!(add_folder(&conn, " ").is_err());
        set_folder(&mut conn, &[a.id, b.id], Some("client calls")).unwrap();
        assert_eq!(
            get(&conn, a.id).unwrap().unwrap().folder.as_deref(),
            Some("Client calls")
        );
        // Moving into a folder that isn't there makes it.
        set_folder(&mut conn, &[b.id], Some("Interviews")).unwrap();
        let names = |conn: &Connection| -> Vec<(String, i64)> {
            folders(conn)
                .unwrap()
                .into_iter()
                .map(|f| (f.name, f.notes))
                .collect()
        };
        assert_eq!(
            names(&conn),
            [
                ("Client calls".to_string(), 1),
                ("Interviews".to_string(), 1)
            ]
        );
        // Renamed onto another folder, the notes join it.
        assert_eq!(
            rename_folder(&mut conn, "Interviews", "client calls").unwrap(),
            "Client calls"
        );
        assert_eq!(names(&conn), [("Client calls".to_string(), 2)]);
        assert_eq!(
            rename_folder(&mut conn, "Client calls", "Clients").unwrap(),
            "Clients"
        );
        assert_eq!(
            get(&conn, b.id).unwrap().unwrap().folder.as_deref(),
            Some("Clients")
        );
        // A deleted note comes back to its folder.
        let gone = delete(&mut conn, a.id).unwrap().unwrap();
        delete_folder(&mut conn, "Clients").unwrap();
        restore(&mut conn, &gone).unwrap();
        assert_eq!(names(&conn), [("Clients".to_string(), 1)]);
        // Deleting a folder keeps its notes, in no folder.
        assert_eq!(delete_folder(&mut conn, "clients").unwrap(), vec![a.id]);
        assert!(folders(&conn).unwrap().is_empty());
        assert_eq!(get(&conn, a.id).unwrap().unwrap().folder, None);
        set_folder(&mut conn, &[b.id], None).unwrap();
        assert_eq!(get(&conn, b.id).unwrap().unwrap().folder, None);
    }

    #[test]
    fn screenshots_stay_with_their_note() {
        let mut conn = db();
        let note = meeting(&conn);
        let first = add_shot(
            &conn,
            note.id,
            4_000,
            "note-1-shot-4000.webp",
            (1920, 1080),
            180_000,
        )
        .unwrap();
        add_shot(
            &conn,
            note.id,
            1_000,
            "note-1-shot-1000.jpg",
            (1920, 1080),
            240_000,
        )
        .unwrap();
        set_shot_text(&conn, first.id, "Q3 revenue by region").unwrap();
        let got = get(&conn, note.id).unwrap().unwrap();
        // In the order they were taken.
        assert_eq!(
            got.shots.iter().map(|s| s.at_ms).collect::<Vec<_>>(),
            [1_000, 4_000]
        );
        assert_eq!(got.shots[1].text, "Q3 revenue by region");
        assert!(shot_file_in_use(&conn, "note-1-shot-4000.webp").unwrap());

        // One comes off and back.
        let gone = delete_shot(&conn, first.id).unwrap().unwrap();
        assert_eq!(shots(&conn, note.id).unwrap().len(), 1);
        assert!(!shot_file_in_use(&conn, &gone.file).unwrap());
        restore_shot(&conn, &gone).unwrap();
        assert_eq!(shots(&conn, note.id).unwrap(), got.shots);
        assert_eq!(delete_shot(&conn, 999).unwrap(), None);

        // A deleted note takes them along, and Undo brings them back.
        let deleted = delete(&mut conn, note.id).unwrap().unwrap();
        assert!(shots(&conn, note.id).unwrap().is_empty());
        restore(&mut conn, &deleted).unwrap();
        assert_eq!(get(&conn, note.id).unwrap().unwrap().shots, got.shots);

        // Merged into an earlier note, they move on with the transcript.
        let later = meeting(&conn);
        add_shot(
            &conn,
            later.id,
            2_000,
            "note-2-shot-2000.webp",
            (1280, 720),
            90_000,
        )
        .unwrap();
        let before = merge(&mut conn, note.id, later.id, 60_000, 120_000, None).unwrap();
        let joined = get(&conn, note.id).unwrap().unwrap();
        assert_eq!(
            joined.shots.iter().map(|s| s.at_ms).collect::<Vec<_>>(),
            [1_000, 4_000, 62_000]
        );
        unmerge(&mut conn, &before).unwrap();
        assert_eq!(get(&conn, note.id).unwrap().unwrap().shots.len(), 2);
        assert_eq!(get(&conn, later.id).unwrap().unwrap().shots[0].at_ms, 2_000);
    }

    #[test]
    fn a_cut_off_meeting_merges_into_the_note_before_and_comes_apart_again() {
        let mut conn = db();
        let a = meeting(&conn);
        let b = meeting(&conn);
        add_timed_line(
            &conn,
            a.id,
            0,
            900,
            Speaker::Them,
            "Let's start",
            Some(vec![(0, 400), (400, 900)]),
        )
        .unwrap();
        add_timed_line(
            &conn,
            b.id,
            0,
            700,
            Speaker::Them,
            "Sorry, I dropped",
            Some(vec![(0, 300), (300, 700)]),
        )
        .unwrap();
        add_timed_line(&conn, b.id, 800, 1500, Speaker::Them, "Where were we", None).unwrap();
        let a_lines = lines(&conn, a.id).unwrap();
        let b_lines = lines(&conn, b.id).unwrap();
        set_speakers(&mut conn, a.id, &[(a_lines[0].id, Some(1))]).unwrap();
        set_speakers(
            &mut conn,
            b.id,
            &[(b_lines[0].id, Some(1)), (b_lines[1].id, Some(2))],
        )
        .unwrap();
        name_speaker(&conn, a.id, 1, "Priya").unwrap();
        name_speaker(&conn, b.id, 2, "Sahil").unwrap();
        add_failed_line(&conn, b.id, 1600, 2000, Speaker::You).unwrap();
        add_tag(&conn, a.id, "roadmap").unwrap();
        add_tag(&conn, b.id, "Roadmap").unwrap();
        add_tag(&conn, b.id, "hiring").unwrap();
        set_my_notes(&conn, b.id, "ask about the budget").unwrap();
        finish_recording(&conn, a.id, 60_000, Some("note-a.wav"), 0).unwrap();
        finish_recording(&conn, b.id, 30_000, Some("note-b.wav"), 1).unwrap();

        let before = merge(&mut conn, a.id, b.id, 61_000, 91_000, Some("note-a.wav")).unwrap();
        assert_eq!(get(&conn, b.id).unwrap(), None);
        let m = get(&conn, a.id).unwrap().unwrap();
        assert_eq!((m.duration_ms, m.failed_lines, m.lines), (91_000, 1, 3));
        assert_eq!(m.tags, vec!["hiring", "roadmap"]);
        assert_eq!(m.my_notes, "ask about the budget");
        let l = lines(&conn, a.id).unwrap();
        assert_eq!((l[1].at_ms, l[1].end_ms), (61_000, 61_700));
        assert_eq!(l[1].word_ms, Some(vec![(61_000, 61_300), (61_300, 61_700)]));
        assert_eq!(l[0].word_ms, Some(vec![(0, 400), (400, 900)]));
        // The second note's voices come after the first's: its 1 is 2 now,
        // and Sahil, its 2, is 3.
        assert_eq!(
            l.iter().map(|l| l.speaker).collect::<Vec<_>>(),
            vec![Some(1), Some(2), Some(3)]
        );
        let names: Vec<_> = m
            .speakers
            .iter()
            .map(|s| (s.speaker, s.name.as_str()))
            .collect();
        assert_eq!(names, vec![(1, "Priya"), (3, "Sahil")]);
        assert_eq!(failed_lines(&conn, a.id).unwrap()[0].at_ms, 62_600);

        unmerge(&mut conn, &before).unwrap();
        assert_eq!(get(&conn, a.id).unwrap().unwrap(), before.kept.note);
        assert_eq!(get(&conn, b.id).unwrap().unwrap(), before.merged.note);
        assert_eq!(lines(&conn, b.id).unwrap(), before.merged.lines);
        assert!(merge(&mut conn, a.id, a.id, 0, 0, None).is_err());
    }

    #[test]
    fn a_meeting_that_drops_twice_merges_twice_and_the_second_undoes_alone() {
        let mut conn = db();
        let a = meeting(&conn);
        let b = meeting(&conn);
        let c = meeting(&conn);
        add_timed_line(&conn, a.id, 0, 500, Speaker::Them, "First part", None).unwrap();
        add_timed_line(&conn, b.id, 0, 500, Speaker::Them, "Second part", None).unwrap();
        add_timed_line(&conn, c.id, 0, 500, Speaker::Them, "Third part", None).unwrap();
        for (note, text) in [(a.id, "Send the deck"), (c.id, "Book a room")] {
            conn.execute(
                "INSERT INTO note_action (note_id, owner, text, done, position) VALUES (?1, '', ?2, 0, 0)",
                params![note, text],
            )
            .unwrap();
        }
        finish_recording(&conn, a.id, 10_000, Some("note-a.wav"), 0).unwrap();
        finish_recording(&conn, b.id, 5_000, Some("note-b.wav"), 0).unwrap();
        finish_recording(&conn, c.id, 4_000, Some("note-c.wav"), 0).unwrap();

        merge(&mut conn, a.id, b.id, 11_000, 16_000, Some("note-a.wav")).unwrap();
        let joined = get(&conn, a.id).unwrap().unwrap();
        let before = merge(&mut conn, a.id, c.id, 17_000, 21_000, Some("note-a.wav")).unwrap();
        assert_eq!(before.kept.note, joined);
        let l = lines(&conn, a.id).unwrap();
        assert_eq!(
            l.iter().map(|l| l.at_ms).collect::<Vec<_>>(),
            vec![0, 11_000, 17_000]
        );
        let tasks: Vec<_> = get(&conn, a.id)
            .unwrap()
            .unwrap()
            .actions
            .into_iter()
            .map(|t| t.text)
            .collect();
        assert_eq!(tasks, vec!["Send the deck", "Book a room"]);

        // Undoing the second merge leaves the first in place.
        unmerge(&mut conn, &before).unwrap();
        assert_eq!(get(&conn, a.id).unwrap().unwrap(), joined);
        assert_eq!(lines(&conn, a.id).unwrap().len(), 2);
        assert_eq!(get(&conn, c.id).unwrap().unwrap(), before.merged.note);
        assert_eq!(get(&conn, b.id).unwrap(), None);
    }

    #[test]
    fn a_saved_voice_heard_in_both_notes_keeps_one_number() {
        let mut conn = db();
        let a = meeting(&conn);
        let b = meeting(&conn);
        add_timed_line(&conn, a.id, 0, 500, Speaker::Them, "Hi", None).unwrap();
        add_timed_line(&conn, b.id, 0, 500, Speaker::Them, "Back", None).unwrap();
        let (la, lb) = (lines(&conn, a.id).unwrap(), lines(&conn, b.id).unwrap());
        set_speakers(&mut conn, a.id, &[(la[0].id, Some(2))]).unwrap();
        set_speakers(&mut conn, b.id, &[(lb[0].id, Some(1))]).unwrap();
        for (note, speaker) in [(a.id, 2), (b.id, 1)] {
            conn.execute(
                "INSERT INTO note_speaker (note_id, speaker, name, recognised, voice_id) VALUES (?1, ?2, 'Priya', 1, 7)",
                params![note, speaker],
            )
            .unwrap();
        }
        let before = merge(&mut conn, a.id, b.id, 1_000, 2_000, None).unwrap();
        let l = lines(&conn, a.id).unwrap();
        assert_eq!(l[1].speaker, Some(2));
        assert_eq!(get(&conn, a.id).unwrap().unwrap().speakers.len(), 1);
        unmerge(&mut conn, &before).unwrap();
        let voice: Option<i64> = conn
            .query_row(
                "SELECT voice_id FROM note_speaker WHERE note_id = ?1 AND speaker = 1",
                params![b.id],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(voice, Some(7));
    }

    fn finished(conn: &Connection, kind: NoteKind, minutes: i64) -> Note {
        let note = create(
            conn,
            &NewNote {
                title: "Call",
                kind,
                app: None,
                app_path: None,
                microphone: None,
                system_audio: None,
                started_at: 1_760_700_000,
            },
        )
        .unwrap();
        finish_recording(conn, note.id, minutes * 60_000, None, 0).unwrap();
        set_status(conn, note.id, NoteStatus::Ready).unwrap();
        note
    }

    #[test]
    fn meeting_rows_leave_out_memos_and_recordings() {
        let conn = db();
        let call = finished(&conn, NoteKind::Meeting, 30);
        add_tag(&conn, call.id, "Hiring").unwrap();
        set_attendees(&conn, call.id, &["Priya Shah".to_string()]).unwrap();
        name_speaker(&conn, call.id, 2, "Sam Lee").unwrap();
        finished(&conn, NoteKind::Memo, 5);
        // A meeting recording the summary called a memo isn't a meeting.
        let aloud = finished(&conn, NoteKind::Meeting, 10);
        set_outline(
            &conn,
            aloud.id,
            &NoteOutline {
                kind: Some("memo".into()),
                ..Default::default()
            },
        )
        .unwrap();
        // Still recording: no length yet.
        meeting(&conn);

        let rows = meeting_rows(&conn).unwrap();
        assert_eq!(rows.len(), 1);
        let r = &rows[0];
        assert_eq!(r.duration_ms, 30 * 60_000);
        assert_eq!(r.tags, vec!["Hiring"]);
        assert_eq!(r.attendees, vec!["Priya Shah"]);
        assert_eq!(r.seen, Some(Vec::new()));
        assert_eq!(r.voices, vec!["Sam Lee"]);
        let local = chrono::DateTime::from_timestamp(1_760_700_000, 0)
            .unwrap()
            .with_timezone(&chrono::Local)
            .date_naive();
        assert_eq!(r.day, local);
    }

    fn row(
        day: &str,
        minutes: i64,
        tags: &[&str],
        attendees: &[&str],
        seen: Option<&[&str]>,
        voices: &[&str],
    ) -> MeetingRow {
        let names = |n: &[&str]| n.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        MeetingRow {
            day: NaiveDate::parse_from_str(day, "%Y-%m-%d").unwrap(),
            duration_ms: minutes * 60_000,
            tags: names(tags),
            attendees: names(attendees),
            seen: seen.map(names),
            voices: names(voices),
        }
    }

    #[test]
    fn meeting_insights_count_time_topics_and_people() {
        use crate::managers::history_store::InsightsRange;
        let today = NaiveDate::from_ymd_opt(2026, 12, 20).unwrap();
        let me = "Abhash Chakraborty";
        let rows = vec![
            row("2026-11-30", 20, &[], &["Priya"], None, &[]),
            row("2026-12-10", 45, &["Infra"], &["Sam"], None, &["Speaker 2"]),
            row(
                "2026-12-15",
                30,
                &["infra", "Hiring"],
                &["Sam Lee"],
                None,
                &["You"],
            ),
            row(
                "2026-12-19",
                60,
                &["Hiring"],
                &["Priya Shah", "Abhash Chakraborty"],
                Some(&[]),
                &["Priya"],
            ),
        ];

        let week = meeting_insights(&rows, InsightsRange::Week, today, me);
        assert_eq!(
            week.current,
            MeetingTotals {
                meetings: 2,
                ms: 90 * 60_000
            }
        );
        assert_eq!(
            week.previous,
            Some(MeetingTotals {
                meetings: 1,
                ms: 45 * 60_000
            })
        );
        assert_eq!(week.all_meetings, 4);

        let month = meeting_insights(&rows, InsightsRange::Month, today, me);
        assert_eq!(month.current.meetings, 4);
        assert_eq!(month.previous, Some(MeetingTotals::default()));
        // Hiring has 90 minutes, Infra (spelled as first seen) 75. The
        // meeting with both counts under Hiring.
        assert_eq!(month.topics, vec!["Hiring", "Infra"]);
        let starts: Vec<&str> = month.weeks.iter().map(|w| w.start.as_str()).collect();
        assert_eq!(
            starts,
            vec!["2026-11-23", "2026-11-30", "2026-12-07", "2026-12-14"]
        );
        let m = 60_000;
        assert_eq!(month.weeks[0].topics, vec![0, 0, 0]);
        assert_eq!(month.weeks[1].topics, vec![0, 0, 20 * m]);
        assert_eq!(month.weeks[2].topics, vec![0, 45 * m, 0]);
        assert_eq!(month.weeks[3].topics, vec![90 * m, 0, 0]);
        assert_eq!(month.weeks[3].meetings, 2);
        assert_eq!(month.weeks[3].ms, 90 * m);
        // You and the transcript's labels aren't people; a first name in
        // one meeting and the full name in another are one person.
        assert_eq!(
            month.people,
            vec![
                MeetingPerson {
                    name: "Priya Shah".into(),
                    meetings: 2,
                    ms: 80 * m
                },
                MeetingPerson {
                    name: "Sam Lee".into(),
                    meetings: 2,
                    ms: 75 * m
                },
            ]
        );

        let all = meeting_insights(&rows, InsightsRange::All, today, me);
        assert_eq!(all.previous, None);
        assert_eq!(all.current.meetings, 4);
        assert_eq!(all.weeks.len(), 4);
    }

    #[test]
    fn meeting_insights_fold_small_topics_and_keep_five_people() {
        use crate::managers::history_store::InsightsRange;
        let today = NaiveDate::from_ymd_opt(2026, 12, 20).unwrap();
        let tags = ["A", "B", "C", "D", "E", "F"];
        let people = ["Ana", "Ben", "Cho", "Dev", "Eli", "Fay"];
        let rows: Vec<MeetingRow> = tags
            .iter()
            .zip(people)
            .enumerate()
            .map(|(i, (tag, who))| row("2026-12-18", 60 - i as i64, &[*tag], &[who], None, &[]))
            .collect();
        let got = meeting_insights(&rows, InsightsRange::Week, today, "");
        assert_eq!(got.topics, vec!["A", "B", "C", "D"]);
        let last = got.weeks.last().unwrap();
        assert_eq!(last.topics[4], (55 + 56) * 60_000);
        let names: Vec<&str> = got.people.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, vec!["Ana", "Ben", "Cho", "Dev", "Eli"]);

        // A year of meetings shows at most 52 weeks under All.
        let old = vec![row("2020-01-01", 30, &[], &[], None, &[])];
        let got = meeting_insights(&old, InsightsRange::All, today, "");
        assert_eq!(got.weeks.len(), 52);
        assert_eq!(got.current.meetings, 1);
        assert!(got.weeks.iter().all(|w| w.meetings == 0));
    }
}
