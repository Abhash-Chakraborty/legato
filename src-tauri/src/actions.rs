use crate::ai::{self, AiProblem, AiStatusKind};
use crate::audio_feedback::{play_feedback_sound, play_feedback_sound_blocking, SoundType};
use crate::audio_toolkit::text::DictionaryCorrection;
use crate::audio_toolkit::VadPolicy;
use crate::context::{self, AppInfo, DictationContext};
use crate::managers::audio::{recording_error_type, AudioRecordingManager};
use crate::managers::dictionary::{applied_fixes, DictionaryManager};
use crate::managers::history::HistoryManager;
use crate::managers::history_store::{
    AppFields, AppliedFix, DictationStatus, FixSource, NewEntry, PasteRecord,
};
use crate::managers::model::ModelManager;
use crate::managers::transcription::policy::{live_decode, LiveDecode, ModelTraits};
use crate::managers::transcription::TranscriptionManager;
use crate::managers::transcription::{FinishedText, StreamWorkKind};
use crate::settings::{get_settings, AppSettings, CleanupLevel, OverlayStyle, PasteMethod};
use crate::shortcut;
use crate::tray::{set_tray_state, TrayIconState};
use crate::utils::{
    self, show_processing_overlay, show_recording_overlay, show_transcribing_overlay,
};
use crate::TranscriptionCoordinator;
use crate::{cleanup_rules, snippet_rules, style_rules};
use log::{debug, error, warn};
use once_cell::sync::Lazy;
use std::collections::BTreeSet;
use std::collections::HashMap;
use std::future::Future;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tauri::Manager;
use tauri::{AppHandle, Emitter};
use tauri_plugin_clipboard_manager::ClipboardExt;

const CANCELLATION_POLL_INTERVAL: Duration = Duration::from_millis(25);

#[derive(Clone, serde::Serialize)]
struct RecordingErrorEvent {
    error_type: String,
    detail: Option<String>,
}

/// Frees the shortcut for the next dictation: once the speech is
/// transcribed (`release`), so the AI step and the paste go on in the
/// background, or at the latest when the task ends, early exits included.
struct FinishGuard(AppHandle, Arc<TranscriptionManager>, AtomicBool);
impl FinishGuard {
    fn release(&self) {
        // Only once: a second drain would end the next dictation's
        // recording in the coordinator.
        if self.2.swap(true, Ordering::SeqCst) {
            return;
        }
        self.1.maybe_unload_immediately("transcription session");
        if let Some(c) = self.0.try_state::<TranscriptionCoordinator>() {
            c.notify_processing_finished();
        }
    }
}
impl Drop for FinishGuard {
    fn drop(&mut self) {
        self.release();
    }
}

/// Counts dictations as they start. One still finishing in the background
/// when the next starts leaves the bar, the bubble and the tray to it.
static DICTATION_SESSION: AtomicU64 = AtomicU64::new(0);

fn is_current(session: u64) -> bool {
    DICTATION_SESSION.load(Ordering::SeqCst) == session
}

/// Ends a dictation's bar, bubble and tray, unless a newer one has them.
fn end_session(app: &AppHandle, session: u64) {
    if is_current(session) {
        utils::end_dictation(app);
        set_tray_state(app, TrayIconState::Idle);
    }
}

/// Dictations paste in the order they were spoken, even when a later one's
/// AI step answers first. Each takes a turn when it stops.
static NEXT_TURN: AtomicU64 = AtomicU64::new(0);
static TURNS_DONE: Mutex<BTreeSet<u64>> = Mutex::new(BTreeSet::new());
static TURN_NOW: once_cell::sync::Lazy<tokio::sync::watch::Sender<u64>> =
    once_cell::sync::Lazy::new(|| tokio::sync::watch::Sender::new(0));

/// Whether a dictation that has stopped is still on its way to the paste.
pub(crate) fn dictation_pending() -> bool {
    *TURN_NOW.borrow() < NEXT_TURN.load(Ordering::SeqCst)
}

/// A dictation's place in the paste order; dropping it, once the text is
/// out or the dictation ended without any, lets the next one go.
struct PasteTurn(u64);
impl PasteTurn {
    fn take() -> Self {
        Self(NEXT_TURN.fetch_add(1, Ordering::SeqCst))
    }

    /// Whether every earlier dictation has finished.
    fn ready(&self) -> bool {
        *TURN_NOW.borrow() >= self.0
    }

    /// Waits for every earlier dictation to finish.
    async fn wait(&self) {
        let mut now = TURN_NOW.subscribe();
        let _ = now.wait_for(|n| *n >= self.0).await;
    }
}
impl Drop for PasteTurn {
    fn drop(&mut self) {
        let mut done = TURNS_DONE.lock().unwrap_or_else(|e| e.into_inner());
        done.insert(self.0);
        let mut now = *TURN_NOW.borrow();
        while done.remove(&now) {
            now += 1;
        }
        TURN_NOW.send_replace(now);
    }
}

/// What a dictation is doing after you stop talking, named on the bar so a
/// slow step doesn't look stuck.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Stage {
    /// The AI is checking for misheard Dictionary words.
    Fixing,
    /// The AI is cleaning up the text (Cleanup at Medium).
    Polishing,
    /// A transform is rewriting the text.
    Transforming,
    /// An earlier dictation is still being finished and pastes first.
    Waiting,
    Pasting,
}

impl Stage {
    fn key(self) -> &'static str {
        match self {
            Stage::Fixing => "fixing",
            Stage::Polishing => "polishing",
            Stage::Transforming => "transforming",
            Stage::Waiting => "waiting",
            Stage::Pasting => "pasting",
        }
    }
}

/// For callers whose dictation has no bar to tell.
pub(crate) fn no_stage(_: Stage) {}

// Shortcut Action Trait
pub trait ShortcutAction: Send + Sync {
    fn start(&self, app: &AppHandle, binding_id: &str, shortcut_str: &str);
    fn stop(&self, app: &AppHandle, binding_id: &str, shortcut_str: &str);
}

/// What a dictation shortcut does with the text.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum DictationMode {
    /// Dictate: pasted, after the transform set to run after every
    /// dictation, if any.
    Plain,
    /// Dictate then transform.
    Transform,
    /// Ask: the words are an instruction for the selection.
    Ask,
    /// Into the Scratchpad instead of the app in front.
    Scratchpad,
    /// An answer to an agent waiting in Inyon, from the mic on its card.
    Agent,
}

// Transcribe Action
struct TranscribeAction {
    mode: DictationMode,
}

/// Returns `true` when a transcription has no meaningful content to
/// post-process (empty or whitespace-only). Used to skip the post-processing
/// LLM call when nothing was actually transcribed, which would otherwise make
/// the model reply with an error message such as "you need to provide the
/// transcription".
fn is_blank_transcription(transcription: &str) -> bool {
    transcription.trim().is_empty()
}

async fn complete_unless_cancelled<F, C>(operation: F, is_cancelled: C) -> Option<F::Output>
where
    F: Future,
    C: Fn() -> bool,
{
    tokio::pin!(operation);

    loop {
        if is_cancelled() {
            return None;
        }

        if let Ok(result) =
            tokio::time::timeout(CANCELLATION_POLL_INTERVAL, operation.as_mut()).await
        {
            return Some(result);
        }
    }
}

fn should_use_streaming_overlay(style: OverlayStyle, is_streaming: bool) -> bool {
    style == OverlayStyle::Live && is_streaming
}

/// History's app for a dictation into the Scratchpad.
fn scratchpad_fields() -> AppFields {
    AppFields {
        name: "Scratchpad".to_string(),
        category: crate::context::AppCategory::Other.as_str().to_string(),
        ..Default::default()
    }
}

fn app_fields(info: AppInfo) -> AppFields {
    AppFields {
        exe: info.exe,
        path: info.exe_path,
        name: info.name,
        title: info.title,
        site: info.site,
        category: info.category.as_str().to_string(),
    }
}

/// What the dictation being recorded is for, so a cancel can keep it.
static RECORDING_FOR: Mutex<Option<(DictationMode, Option<context::ForegroundWindow>)>> =
    Mutex::new(None);

/// Under a second of speech is a slip of the shortcut, not words to keep.
const KEEP_AT_LEAST: usize = 16_000;

/// Whether a cancelled dictation of this kind is worth keeping: Ask's words
/// are an instruction and an agent's answer goes nowhere else, and a setup
/// practice scene is only practice.
fn keeps_when_cancelled(mode: DictationMode) -> bool {
    matches!(
        mode,
        DictationMode::Plain | DictationMode::Transform | DictationMode::Scratchpad
    ) && crate::setup::scene_target().is_none()
}

fn kept_app(
    remember_app: bool,
    mode: DictationMode,
    front: Option<&context::ForegroundWindow>,
) -> Option<AppFields> {
    if mode == DictationMode::Scratchpad {
        Some(scratchpad_fields())
    } else {
        front
            .filter(|_| remember_app)
            .map(context::resolve)
            .map(app_fields)
    }
}

/// Keeps a dictation cancelled while it was still recording (a stray Escape,
/// say) in Home, so its words can still be copied or transformed. They are
/// transcribed when the model is loaded anyway; otherwise Home offers to.
/// Called once the cancel has stopped any transcription in flight, with
/// what the recording heard, if one was going.
pub(crate) fn keep_cancelled(app: &AppHandle, heard: Option<Vec<f32>>) {
    let recording = RECORDING_FOR
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take();
    let (Some((mode, front)), Some(samples)) = (recording, heard) else {
        return;
    };
    if samples.len() < KEEP_AT_LEAST || !keeps_when_cancelled(mode) {
        return;
    }
    let tm = Arc::clone(&app.state::<Arc<TranscriptionManager>>());
    let hm = Arc::clone(&app.state::<Arc<HistoryManager>>());
    let models = Arc::clone(&app.state::<Arc<ModelManager>>());
    // Loading a model just for this would cost more than a click in Home.
    let transcribe = tm.is_model_loaded()
        && get_settings(app).model_unload_timeout
            != crate::settings::ModelUnloadTimeout::Immediately;
    let app_info = kept_app(get_settings(app).remember_app, mode, front.as_ref());
    tauri::async_runtime::spawn_blocking(move || {
        let speech_ms = (samples.len() / 16) as i64;
        let file_name = format!("legato-{}.wav", chrono::Utc::now().timestamp_millis());
        let path = hm.recordings_dir().join(&file_name);
        if let Err(e) = crate::audio_toolkit::save_wav_file(&path, &samples) {
            warn!("Couldn't keep the cancelled dictation's audio: {e}");
            return;
        }
        let entry = match hm.save_entry(NewEntry {
            file_name,
            post_process_requested: mode == DictationMode::Transform,
            app: app_info,
            speech_ms: Some(speech_ms),
            status: Some(DictationStatus::Cancelled),
            ..Default::default()
        }) {
            Ok(entry) => entry,
            Err(e) => {
                error!("Couldn't keep the cancelled dictation: {e}");
                return;
            }
        };
        log::info!("Kept a cancelled dictation ({speech_ms} ms of speech) in Home");
        if !transcribe {
            return;
        }
        match tm.transcribe(samples) {
            Ok(done) if !done.text.trim().is_empty() => {
                let model = tm.get_current_model().map(|id| {
                    let name = models.get_model_info(&id).map(|m| m.name);
                    let name = name.unwrap_or_else(|| id.clone());
                    (id, name)
                });
                if let Err(e) = hm.update_transcription(
                    entry.id,
                    done.text,
                    None,
                    None,
                    None,
                    model,
                    &applied_fixes(&done.fixes),
                    Some(&done.heard),
                ) {
                    error!("Couldn't save the cancelled dictation's words: {e}");
                }
            }
            Ok(_) => debug!("The cancelled dictation had no words"),
            // Another cancel, say; Home can try again.
            Err(e) => debug!("Didn't transcribe the cancelled dictation: {e}"),
        }
    });
}

/// Keeps a dictation cancelled after it stopped recording, with whatever
/// words it had by then.
fn keep_stopped(hm: &HistoryManager, entry: NewEntry) {
    if let Err(e) = hm.save_entry(NewEntry {
        status: Some(DictationStatus::Cancelled),
        ..entry
    }) {
        error!("Couldn't keep the cancelled dictation: {e}");
    } else {
        log::info!("Kept a cancelled dictation in Home");
    }
}

pub(crate) struct ProcessedTranscription {
    /// The transcript after the correction pass, snippets, cleanup and Style.
    pub transcription: String,
    /// Words the correction pass fixed, as (heard text, Dictionary word).
    pub ai_fixes: Vec<(String, String)>,
    /// Words spelled the way the window in front had them, as (heard
    /// text, term on screen).
    pub screen_fixes: Vec<(String, String)>,
    pub final_text: String,
    pub post_processed_text: Option<String>,
    pub post_process_prompt: Option<String>,
    /// Name of the prompt that rewrote the text.
    pub transform: Option<String>,
    /// The transform that ran, for the bar and Recent runs.
    pub transform_run: Option<crate::transforms::DictationTransform>,
    /// An AI step that was skipped because the provider didn't answer.
    pub ai_problem: Option<AiProblem>,
    /// Snippets the dictation pasted.
    pub snippet_hits: Vec<i64>,
}

impl ProcessedTranscription {
    /// The fixes to save with the dictation: the Dictionary's, then the AI's.
    pub fn all_fixes(&self, rule_fixes: &[DictionaryCorrection]) -> Vec<AppliedFix> {
        let mut fixes = applied_fixes(rule_fixes);
        fixes.extend(self.ai_fixes.iter().map(|(from, to)| AppliedFix {
            from: from.clone(),
            to: to.clone(),
            source: FixSource::Ai,
        }));
        fixes.extend(self.screen_fixes.iter().map(|(from, to)| AppliedFix {
            from: from.clone(),
            to: to.clone(),
            source: FixSource::Screen,
        }));
        fixes
    }
}

/// Apps whose windows are never read: password managers and the like, the
/// ones the shared clipboard never sends from either.
fn screen_is_private(settings: &AppSettings, window: &context::ForegroundWindow) -> bool {
    let exe = window
        .exe_path
        .rsplit(['\\', '/'])
        .next()
        .unwrap_or_default();
    settings
        .sync
        .clipboard_never
        .iter()
        .any(|never| never.eq_ignore_ascii_case(exe))
}

/// Starts reading the window in front for the dictation that just began,
/// when Use words on screen is on.
pub(crate) fn look_at_screen(app: &AppHandle, front: Option<&context::ForegroundWindow>) {
    let settings = get_settings(app);
    let (Some(front), Some(handle)) = (front, context::foreground_handle()) else {
        return;
    };
    if !settings.screen_context || screen_is_private(&settings, front) {
        crate::screen::forget();
        return;
    }
    crate::screen::look(handle, crate::spelling::checker());
}

/// What a dictation knows of the window it goes to, with Use words on
/// screen on: the terms seen there that the Dictionary doesn't have, the
/// window's title, and the end of what was dictated into it just before.
struct ScreenContext {
    terms: Vec<String>,
    /// Every Dictionary word and other form, as spelled.
    spelled: std::collections::HashSet<String>,
    title: Option<String>,
    before: Option<String>,
}

fn screen_context(
    app: &AppHandle,
    settings: &AppSettings,
    target: Option<&AppInfo>,
) -> Option<ScreenContext> {
    if !settings.screen_context {
        return None;
    }
    let spelled: std::collections::HashSet<String> = app
        .try_state::<Arc<DictionaryManager>>()
        .and_then(|d| d.list().ok())
        .unwrap_or_default()
        .into_iter()
        .flat_map(|e| std::iter::once(e.text).chain(e.also))
        .collect();
    let known: std::collections::HashSet<String> =
        spelled.iter().map(|w| w.to_lowercase()).collect();
    let terms = crate::screen_rules::fresh(crate::screen::seen(), &|w| known.contains(w));
    let title =
        target.and_then(|a| crate::screen_rules::title_for_prompt(&a.title, &a.name, TITLE_CHARS));
    // Only what went into this very window, a short while ago.
    let before = context::foreground_handle().and_then(|here| {
        crate::clipboard::last_paste(BEFORE_WITHIN)
            .filter(|(window, _)| *window == here)
            .and_then(|(_, text)| crate::screen_rules::tail_for_prompt(&text, BEFORE_CHARS))
    });
    Some(ScreenContext {
        terms,
        spelled,
        title,
        before,
    })
}

/// How much of a window's title and of the dictation before the AI gets.
const TITLE_CHARS: usize = 80;
const BEFORE_CHARS: usize = 240;
/// A dictation this long ago is no longer what this one carries on from.
const BEFORE_WITHIN: Duration = Duration::from_secs(120);

/// Offers the terms a dictation took from the screen to the Dictionary, so
/// the next one gets them right without the screen: under Needs review, or
/// added straight away, as Learn from my edits is set.
fn learn_from_screen(
    app: &AppHandle,
    settings: &AppSettings,
    used: &[(String, String)],
    target: Option<&AppInfo>,
    text: &str,
) {
    // A change of capitals alone has nothing misheard to remember.
    let learnt: Vec<(String, String, String)> = used
        .iter()
        .filter(|(heard, term)| !heard.eq_ignore_ascii_case(term))
        .map(|(heard, term)| {
            let at = text.find(term.as_str()).unwrap_or(0);
            let context = crate::learn_rules::context(text, at, at + term.len());
            (term.clone(), heard.clone(), context)
        })
        .collect();
    if learnt.is_empty() {
        return;
    }
    let Some(dictionary) = app.try_state::<Arc<DictionaryManager>>() else {
        return;
    };
    let fix_app = target
        .filter(|_| settings.remember_app)
        .map(|t| (t.name.as_str(), Some(t.exe_path.as_str())));
    match settings.learn_mode {
        crate::settings::LearnMode::Ask => match dictionary.add_pending(&learnt, fix_app) {
            Ok(added) => debug!("{} term(s) from the screen wait for review", added.len()),
            Err(e) => warn!("Couldn't keep terms from the screen for review: {e}"),
        },
        crate::settings::LearnMode::Auto => {
            for (word, heard, _) in &learnt {
                if let Err(e) = dictionary.learn(
                    word,
                    Some(heard),
                    crate::managers::dictionary_store::DictionarySource::Fixed,
                    false,
                    fix_app,
                ) {
                    warn!("Couldn't learn a term from the screen: {e}");
                }
            }
        }
    }
}

/// The transform a dictation runs, if any: Dictate then transform runs the
/// one set to run after every dictation, or else the Dictate then transform
/// choice; a plain dictation runs the former unless its skips apply.
fn dictation_transform(
    settings: &AppSettings,
    mode: DictationMode,
    category: Option<&str>,
    text: &str,
) -> Option<crate::settings::Transform> {
    if !settings.post_process_enabled || is_blank_transcription(text) {
        return None;
    }
    let auto = settings
        .auto_transform_id
        .as_deref()
        .and_then(|id| settings.transform(id))
        .filter(|t| t.enabled);
    // The kind of app may have a choice of its own (Style).
    use crate::transform_rules::After;
    let own = category.and_then(|c| settings.styles.get(c).after_transform);
    let own = crate::transform_rules::after_for(own.as_deref(), |id| {
        settings.transform(id).is_some_and(|t| t.enabled)
    });
    match mode {
        DictationMode::Transform => match own {
            After::Run(id) => settings.transform(id).cloned(),
            _ => auto
                .or_else(|| settings.transform(&settings.dictate_transform_id))
                .cloned(),
        },
        DictationMode::Plain if own == After::Nothing => None,
        // Chosen for this kind of app, so the skips for kinds of app don't
        // apply; a few words are still left as they were said.
        DictationMode::Plain if matches!(own, After::Run(_)) => {
            let After::Run(id) = own else { return None };
            settings.transform(id).cloned().filter(|_| {
                crate::transform_rules::word_count(text)
                    >= settings.auto_transform_min_words as usize
            })
        }
        DictationMode::Plain => {
            let rules = crate::transform_rules::AutoRules {
                skip_code: settings.auto_transform_skip_code,
                skip_ai: settings.auto_transform_skip_ai,
                min_words: settings.auto_transform_min_words,
            };
            auto.filter(|_| {
                crate::transform_rules::auto_applies(
                    &rules,
                    category,
                    crate::transform_rules::word_count(text),
                )
            })
            .cloned()
        }
        DictationMode::Ask | DictationMode::Scratchpad | DictationMode::Agent => None,
    }
}

/// Whether a dictation goes to the AI before it's pasted, so the bar can
/// say it's polishing rather than leave the transcribing spinner up.
fn polishes(
    settings: &AppSettings,
    text: &str,
    mode: DictationMode,
    category: Option<&str>,
) -> bool {
    let ai = ai::AiConfig::for_task(settings, crate::settings::AiTask::Dictation).is_some();
    let words = text.split_whitespace().count() as u32;
    (ai && settings.cleanup_level == CleanupLevel::Medium)
        || (ai && settings.ai_correction_enabled && words >= settings.ai_min_words)
        || dictation_transform(settings, mode, category, text).is_some()
}

pub(crate) async fn process_transcription_output(
    app: &AppHandle,
    transcription: &str,
    mode: DictationMode,
    target: Option<&AppInfo>,
    stage: &(dyn Fn(Stage) + Sync),
) -> ProcessedTranscription {
    let settings = get_settings(app);
    let mut text = transcription.to_string();
    let mut ai_fixes = Vec::new();
    let mut ai_problem = None;
    let category = target.map(|a| a.category.as_str()).unwrap_or("other");

    // What the window in front shows: its terms spell the words that are
    // close to them, by rule first and then with the AI's ear.
    let screen = screen_context(app, &settings, target);
    let no_terms: Vec<String> = Vec::new();
    let terms = screen.as_ref().map_or(&no_terms, |s| &s.terms);
    let mut screen_fixes: Vec<(String, String)> = Vec::new();
    if let Some(screen) = screen.as_ref().filter(|s| !s.terms.is_empty()) {
        let (spelled, changes) = crate::audio_toolkit::text::apply_screen_terms(
            &text,
            &screen.terms,
            &screen.spelled,
            settings.word_correction_threshold,
            &crate::spelling::checker(),
        );
        text = spelled;
        screen_fixes = changes;
    }

    // With Cleanup at Medium the correction pass rides along in its request,
    // so a dictation waits for one round trip, not two.
    let medium = settings.cleanup_level == CleanupLevel::Medium
        && ai::AiConfig::for_task(&settings, crate::settings::AiTask::Dictation).is_some();
    if !medium {
        if settings.ai_correction_enabled
            && text.split_whitespace().count() as u32 >= settings.ai_min_words
            && ai::AiConfig::for_task(&settings, crate::settings::AiTask::Dictation).is_some()
        {
            stage(Stage::Fixing);
        }
        match ai::correction_pass(app, &settings, &text, terms).await {
            Ok(Some(corrected)) => {
                text = corrected.text;
                // A fix to a term from the screen is the screen's.
                for change in corrected.changes {
                    if terms.contains(&change.1) {
                        screen_fixes.push(change);
                    } else {
                        ai_fixes.push(change);
                    }
                }
            }
            Ok(None) => {}
            Err(problem) => ai_problem = Some(problem),
        }
    }

    // Snippets become placeholders, so cleanup, the AI and Style never touch
    // the saved text.
    let snippets = crate::managers::snippets::snippet_set();
    let marked = snippet_rules::mark(&text, &snippets.rules);
    let mut styled = marked.text.clone();
    if !marked.whole {
        let tone = if settings.style_enabled {
            settings.styles.get(category).tone
        } else {
            style_rules::Tone::Raw
        };
        if settings.cleanup_level != CleanupLevel::None {
            let lists = style_rules::list_style(category, tone, settings.cleanup_rules.lists);
            let rules = style_rules::cleanup_rules_for(category, settings.cleanup_rules);
            styled = cleanup_rules::light(&styled, &rules, lists);
        }
        if medium {
            stage(Stage::Polishing);
            let place = crate::ai_rules::Place {
                app: target.map(|a| a.place()),
                category,
                your_name: Some(settings.your_name.as_str()),
                markup: target.map(|a| a.markup),
                title: screen.as_ref().and_then(|s| s.title.as_deref()),
                before: screen.as_ref().and_then(|s| s.before.as_deref()),
            };
            match ai::medium_pass(app, &settings, &styled, marked.hits.len(), &place, terms).await {
                Ok(Some(cleaned)) => {
                    // Which of the screen's terms the cleanup put in, and
                    // for what.
                    for edit in crate::learn_rules::find_edits(
                        &styled,
                        &cleaned,
                        settings.word_correction_threshold,
                    ) {
                        if terms.contains(&edit.word) {
                            screen_fixes.push((edit.heard, edit.word));
                        }
                    }
                    styled = cleaned;
                }
                Ok(None) => {}
                Err(problem) => ai_problem = Some(problem),
            }
        }
        styled = style_rules::apply(&styled, category, tone);
    }
    let restore: Box<dyn Fn(&str) -> String + Send + Sync> = if marked.hits.is_empty() {
        Box::new(|text: &str| text.to_string())
    } else {
        let wanted = |test: fn(&str) -> bool| {
            marked
                .hits
                .iter()
                .any(|id| snippets.text_of(*id).is_some_and(test))
        };
        let vars = snippet_rules::Variables {
            now: chrono::Local::now(),
            clipboard: wanted(snippet_rules::uses_clipboard)
                .then(|| app.clipboard().read_text().ok())
                .flatten(),
            selection: wanted(snippet_rules::uses_selection)
                .then(|| crate::selection::copy_selection(app).ok().flatten())
                .flatten(),
        };
        // Each snippet is filled once, so the dictated text and a
        // transform's version of it carry the same date and clipboard.
        let filled: Vec<String> = marked
            .hits
            .iter()
            .map(|id| snippet_rules::fill(snippets.text_of(*id).unwrap_or_default(), &vars))
            .collect();
        let hits = marked.hits.clone();
        Box::new(move |text: &str| {
            snippet_rules::unmark(text, &hits, |id| {
                hits.iter()
                    .position(|h| *h == id)
                    .and_then(|i| filled.get(i).cloned())
                    .unwrap_or_default()
            })
        })
    };
    let text = restore(&styled);
    let snippet_hits = marked.hits;

    let mut final_text = text.clone();
    let mut post_processed_text: Option<String> = None;
    let mut post_process_prompt: Option<String> = None;
    let mut transform: Option<String> = None;
    let mut transform_run = None;

    if let Some(chosen) =
        dictation_transform(&settings, mode, target.map(|_| category), &final_text)
    {
        stage(Stage::Transforming);
        let started = Instant::now();
        let timeout = crate::ai::dictation_timeout(&settings);
        // The transform sees snippets as markers, so saved text comes out
        // as saved; a dictation that is one snippet has nothing to rewrite.
        let placeholders = snippet_hits.len();
        let given = if placeholders > 0 {
            snippet_rules::to_ai(&styled)
        } else {
            final_text.clone()
        };
        let result = if marked.whole {
            Ok(None)
        } else {
            crate::transforms::apply(
                app,
                &settings,
                &chosen,
                &given,
                &crate::transforms::destination(target, settings.screen_context, terms),
                placeholders,
                timeout,
            )
            .await
        };
        let result = result.map(|answer| {
            answer.and_then(|answer| {
                if placeholders == 0 {
                    return Some(answer);
                }
                snippet_rules::from_ai(&answer, placeholders).map(|marked| restore(&marked))
            })
        });
        match result {
            Ok(Some(processed_text)) => {
                transform_run = Some(crate::transforms::DictationTransform {
                    id: chosen.id.clone(),
                    name: chosen.name.clone(),
                    before: final_text.clone(),
                    after: processed_text.clone(),
                    ms: started.elapsed().as_millis() as i64,
                    show_changes: chosen.show_changes,
                });
                post_processed_text = Some(processed_text.clone());
                final_text = processed_text;
                post_process_prompt = Some(chosen.prompt.clone());
                transform = Some(chosen.name.clone());
            }
            Ok(None) => debug!("Transform '{}' answered with nothing", chosen.id),
            // Nothing is set up: the text goes out as dictated, as before
            // transforms existed, with no warning on every dictation.
            Err(problem) if problem.kind == AiStatusKind::None => {}
            Err(problem) => ai_problem = Some(problem),
        }
    }

    if !screen_fixes.is_empty() {
        learn_from_screen(app, &settings, &screen_fixes, target, &final_text);
    }

    ProcessedTranscription {
        transcription: text,
        ai_fixes,
        screen_fixes,
        final_text,
        post_processed_text,
        post_process_prompt,
        transform,
        transform_run,
        ai_problem,
        snippet_hits,
    }
}

impl ShortcutAction for TranscribeAction {
    fn start(&self, app: &AppHandle, binding_id: &str, _shortcut_str: &str) {
        let start_time = Instant::now();
        debug!("TranscribeAction::start called for binding: {}", binding_id);

        // During setup the shortcut records only in a practice scene.
        if crate::setup::intercept_start(app) {
            return;
        }
        DICTATION_SESSION.fetch_add(1, Ordering::SeqCst);
        // Correct open on the bar has the keyboard; the app gets it back
        // before it's read as the dictation's target.
        crate::correct::give_back(app);

        // Load model in the background
        let tm = app.state::<Arc<TranscriptionManager>>();
        let rm = app.state::<Arc<AudioRecordingManager>>();

        // The app the text is meant for, which may have its own speech model
        // in Style. Read before the overlay shows, though the overlay never
        // takes focus.
        let front = context::foreground_window();
        // The window is read while you speak, so what you're looking at
        // can be spelled the way it's written there.
        look_at_screen(app, front.as_ref());
        let speech_model = {
            let settings = get_settings(app);
            let models = app.state::<Arc<ModelManager>>();
            let category = front.as_ref().map(|w| context::resolve(w).category);
            settings.speech_model_for(category.map(|c| c.as_str()), |id| {
                models.get_model_info(id).is_some_and(|m| m.is_downloaded)
            })
        };

        // Load ASR model and VAD model in parallel
        let kickoff_started = Instant::now();
        tm.initiate_model_load_of(&speech_model);
        crate::ai::warm_up(app);
        let rm_clone = Arc::clone(&rm);
        std::thread::spawn(move || {
            if let Err(e) = rm_clone.preload_vad() {
                debug!("VAD pre-load failed: {}", e);
            }
        });
        let kickoff_elapsed = kickoff_started.elapsed();

        // Don't open the mic if nothing can transcribe the recording; the load
        // kicked off above fails and reports why.
        if !tm.is_model_loaded() {
            if let Err(e) = app
                .state::<Arc<ModelManager>>()
                .get_model_path(&speech_model)
            {
                warn!("Not starting recording: no model can transcribe it ({})", e);
                return;
            }
        }

        // Style needs the app in front even when Legato keeps no app names;
        // with Settings › Privacy › Remember which app off, nothing stores it.
        *RECORDING_FOR.lock().unwrap_or_else(|e| e.into_inner()) = Some((self.mode, front.clone()));
        app.state::<DictationContext>().set(front);

        let binding_id = binding_id.to_string();
        let tray_started = Instant::now();
        set_tray_state(app, TrayIconState::Recording);
        let tray_elapsed = tray_started.elapsed();

        // Get the microphone mode to determine audio feedback timing
        let plan_started = Instant::now();
        let settings = get_settings(app);
        let is_always_on = settings.always_on_microphone;

        let selected_model_info = app
            .state::<Arc<ModelManager>>()
            .get_model_info(&speech_model);

        // Use the app-facing model capability as the single pre-recording source
        // for live streaming decisions. Unknown support is represented as false
        // until the model registry is updated by discovery or runtime load.
        let model_supports_streaming = selected_model_info
            .as_ref()
            .map(|m| m.supports_streaming)
            .unwrap_or(false);
        let vad_policy = if !settings.vad_enabled {
            VadPolicy::Disabled
        } else if model_supports_streaming {
            VadPolicy::Streaming
        } else {
            VadPolicy::Offline
        };
        // Before the model loads, whether it keeps its accuracy on long audio
        // is unknown, so assume not: the worker decides again with the loaded
        // model, and a wrong guess costs only an idle worker.
        let expected_model = ModelTraits {
            streaming: model_supports_streaming,
            long_form: false,
        };
        if live_decode(expected_model, settings.long_form_chunking) != LiveDecode::None {
            tm.start_stream();
        }
        let plan_elapsed = plan_started.elapsed();

        // Sizing the overlay follows the same advertised capability. A model that
        // doesn't stream (or whose capability is not known yet) gets the compact
        // pill instead of an oversized transparent live window.
        let overlay_started = Instant::now();
        match settings.overlay_style {
            OverlayStyle::Live if model_supports_streaming => utils::show_streaming_overlay(app),
            OverlayStyle::Live | OverlayStyle::Minimal => show_recording_overlay(app),
            // The bar stays off, but the bubble still shows the dictation.
            OverlayStyle::None => show_recording_overlay(app),
        }
        // Everything above runs before capture can begin, so each span here is
        // added keypress->capture latency.
        debug!(
            "start-path pre-recording steps: model_kickoff={:?} tray={:?} settings+stream_plan={:?} overlay={:?}",
            kickoff_elapsed,
            tray_elapsed,
            plan_elapsed,
            overlay_started.elapsed()
        );
        debug!("Microphone mode - always_on: {}", is_always_on);

        let mut recording_error: Option<anyhow::Error> = None;
        let recording_start_time = Instant::now();
        match rm.try_start_recording(&binding_id, vad_policy) {
            Ok(readiness) => {
                debug!(
                    "Recording request accepted in {:?}; waiting for first microphone samples",
                    recording_start_time.elapsed()
                );
                crate::setup::status(app, crate::setup::PracticePhase::Recording);
                let generation = readiness.generation();
                let app_clone = app.clone();
                let rm_clone = Arc::clone(&rm);
                std::thread::spawn(move || {
                    if !readiness.wait() {
                        debug!("Microphone readiness wait ended without receiving samples");
                        return;
                    }

                    // Development-only preview hook for evaluating the brief
                    // arming animation on hardware that normally starts too fast
                    // to make it visible.
                    #[cfg(debug_assertions)]
                    if let Ok(delay_ms) = std::env::var("LEGATO_DEBUG_MIC_READY_DELAY_MS")
                        .unwrap_or_default()
                        .parse::<u64>()
                    {
                        let delay_ms = delay_ms.min(10_000);
                        if delay_ms > 0 {
                            debug!("Delaying microphone-ready cue by {delay_ms}ms for UI preview");
                            std::thread::sleep(Duration::from_millis(delay_ms));
                        }
                    }

                    if !rm_clone.is_recording_readiness_current(generation) {
                        debug!("Microphone became ready for an inactive recording");
                        return;
                    }

                    debug!("Microphone is receiving samples; recording is ready");
                    utils::emit_recording_ready(&app_clone);

                    // The start chime is a readiness cue, so it must follow the
                    // first real input callback rather than Stream::play() or a
                    // fixed delay. The helper returns immediately when feedback
                    // is disabled; mute still follows the same readiness point.
                    if rm_clone.is_recording_readiness_current(generation) {
                        play_feedback_sound_blocking(&app_clone, SoundType::Start);
                    }
                    if rm_clone.is_recording_readiness_current(generation) {
                        rm_clone.apply_mute();
                    }
                });
            }
            Err(e) => {
                debug!("Failed to start recording: {}", e);
                recording_error = Some(e);
            }
        }

        if recording_error.is_none() {
            // Dynamically register the cancel shortcut in a separate task to avoid deadlock
            shortcut::register_cancel_shortcut(app);
        } else {
            // Starting failed (for example due to blocked microphone permissions).
            // Revert UI state so we don't stay stuck in the recording overlay.
            tm.cancel_stream();
            utils::end_dictation(app);
            set_tray_state(app, TrayIconState::Idle);
            if let Some(err) = recording_error {
                let _ = app.emit(
                    "recording-error",
                    RecordingErrorEvent {
                        error_type: recording_error_type(&err).to_string(),
                        detail: Some(format!("{err:#}")),
                    },
                );
            }
        }

        debug!(
            "TranscribeAction::start completed in {:?}",
            start_time.elapsed()
        );
    }

    fn stop(&self, app: &AppHandle, binding_id: &str, _shortcut_str: &str) {
        // Prevent a slow microphone from emitting a ready event or start chime
        // after the user has already requested stop.
        app.state::<Arc<AudioRecordingManager>>()
            .invalidate_recording_readiness();

        // Unregister the cancel shortcut when transcription stops
        shortcut::unregister_cancel_shortcut(app);

        let stop_time = Instant::now();
        debug!("TranscribeAction::stop called for binding: {}", binding_id);

        let ah = app.clone();
        let rm = Arc::clone(&app.state::<Arc<AudioRecordingManager>>());
        let tm = Arc::clone(&app.state::<Arc<TranscriptionManager>>());
        let hm = Arc::clone(&app.state::<Arc<HistoryManager>>());

        set_tray_state(app, TrayIconState::Transcribing);
        // Stop should give immediate visual feedback. Live streaming can keep
        // the larger panel, but it still switches from listening to a working
        // spinner while the stream finalizes. Non-streaming paths use the
        // compact transcribing pill (None no-ops in show_*).
        let style = get_settings(app).overlay_style;
        // Capture this before finalizing the stream so every later working state
        // targets the same overlay that was shown for this transcription.
        // With the bubble on, the bar's live view is hidden, so its working
        // states would reach nobody and the bubble would keep its recording
        // meter until the paste; the plain states go to the bubble, and to
        // the bar with the step's name when it takes a while.
        let use_streaming_overlay = should_use_streaming_overlay(style, tm.is_streaming())
            && !crate::bubble::takes_dictation(app);
        if use_streaming_overlay {
            tm.emit_stream_working(StreamWorkKind::Transcribing);
        } else {
            show_transcribing_overlay(app);
        }

        // Unmute before playing audio feedback so the stop sound is audible
        rm.remove_mute();

        // Play audio feedback for recording stop
        play_feedback_sound(app, SoundType::Stop);

        let binding_id = binding_id.to_string(); // Clone binding_id for the async task
        let mode = self.mode;
        let post_process = mode == DictationMode::Transform;
        let started_in = app.state::<DictationContext>().take();
        RECORDING_FOR
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        let remember_app = get_settings(app).remember_app;
        let cancel_generation = rm.cancel_generation();
        // A practice scene in setup gets the text instead of the app in front.
        let practice = crate::setup::scene_target();
        crate::setup::status(app, crate::setup::PracticePhase::Transcribing);
        let session = DICTATION_SESSION.load(Ordering::SeqCst);
        let turn = PasteTurn::take();

        tauri::async_runtime::spawn(async move {
            let guard = FinishGuard(ah.clone(), Arc::clone(&tm), AtomicBool::new(false));
            // A cancel stops this dictation only while it's the current one,
            // never one finishing in the background behind the next.
            let cancelled = || rm.was_cancelled_since(cancel_generation) && is_current(session);
            let _practice = practice
                .is_some()
                .then(|| crate::setup::PracticeGuard(ah.clone()));
            debug!(
                "Starting async transcription task for binding: {}",
                binding_id
            );

            let stop_recording_time = Instant::now();
            if let Some(samples) = rm.stop_recording(&binding_id, cancel_generation) {
                debug!(
                    "Recording stopped and samples retrieved in {:?}, sample count: {}",
                    stop_recording_time.elapsed(),
                    samples.len()
                );

                if cancelled() {
                    debug!("Transcription operation cancelled after recording stop");
                    tm.cancel_stream();
                    end_session(&ah, session);
                    if keeps_when_cancelled(mode) {
                        *RECORDING_FOR.lock().unwrap_or_else(|e| e.into_inner()) =
                            Some((mode, started_in));
                        keep_cancelled(&ah, Some(samples));
                    }
                    return;
                }

                if samples.is_empty() {
                    debug!("Recording produced no audio samples; skipping persistence");
                    // Tear down any streaming worker so its channel doesn't leak
                    // and block the next start_stream.
                    tm.cancel_stream();
                    end_session(&ah, session);
                } else {
                    // Save WAV concurrently with transcription
                    let sample_count = samples.len();
                    // 16 kHz mono; with voice detection on, silence is
                    // already gone, so this is speaking time.
                    let speech_ms = (sample_count / 16) as i64;
                    let file_name = format!("legato-{}.wav", chrono::Utc::now().timestamp_millis());
                    let wav_path = hm.recordings_dir().join(&file_name);
                    let wav_path_for_verify = wav_path.clone();
                    let samples_for_wav = samples.clone();
                    let wav_handle = tauri::async_runtime::spawn_blocking(move || {
                        crate::audio_toolkit::save_wav_file(&wav_path, &samples_for_wav)
                    });

                    // Transcribe concurrently with WAV save: the live decode's
                    // result when it has one (all audio was already fed to it),
                    // otherwise a batch run of the samples. A cancel is surfaced
                    // as an error, so it never starts a batch run.
                    let transcription_time = Instant::now();
                    let transcription_result = tm.transcribe_recording(samples);
                    // For Insights: the wait once you stopped, and where it ran.
                    let transcribe_ms = transcription_time.elapsed().as_millis() as i64;
                    let on_gpu = tm.on_gpu();
                    // The model that did the work, which Style may have picked
                    // for this kind of app.
                    let model_id = tm
                        .get_current_model()
                        .unwrap_or_else(|| get_settings(&ah).selected_model);
                    let model_name = ah
                        .state::<Arc<ModelManager>>()
                        .get_model_info(&model_id)
                        .map(|m| m.name);

                    // Await WAV save and verify
                    let wav_saved = match wav_handle.await {
                        Ok(Ok(())) => {
                            match crate::audio_toolkit::verify_wav_file(
                                &wav_path_for_verify,
                                sample_count,
                            ) {
                                Ok(()) => true,
                                Err(e) => {
                                    error!("WAV verification failed: {}", e);
                                    false
                                }
                            }
                        }
                        Ok(Err(e)) => {
                            error!("Failed to save WAV file: {}", e);
                            false
                        }
                        Err(e) => {
                            error!("WAV save task panicked: {}", e);
                            false
                        }
                    };

                    if cancelled() {
                        debug!("Transcription operation cancelled before output handling");
                        end_session(&ah, session);
                        // Words lost to a stray Escape stay in Home; a
                        // transcription the cancel stopped can be run there.
                        if wav_saved && keeps_when_cancelled(mode) {
                            let (text, fixes, heard) = match transcription_result {
                                Ok(done) => {
                                    (done.text, applied_fixes(&done.fixes), Some(done.heard))
                                }
                                Err(_) => (String::new(), Vec::new(), None),
                            };
                            keep_stopped(
                                &hm,
                                NewEntry {
                                    file_name,
                                    transcription_text: text,
                                    post_process_requested: post_process,
                                    app: kept_app(remember_app, mode, started_in.as_ref()),
                                    speech_ms: Some(speech_ms),
                                    model_id: Some(model_id),
                                    model_name,
                                    fixes,
                                    heard_text: heard,
                                    ..Default::default()
                                },
                            );
                        } else {
                            let _ = std::fs::remove_file(hm.recordings_dir().join(&file_name));
                        }
                        return;
                    }

                    match transcription_result {
                        Ok(FinishedText {
                            text: transcription,
                            fixes,
                            heard,
                            fillers,
                            ..
                        }) => {
                            debug!(
                                "Transcription completed in {:?}: '{}'",
                                transcription_time.elapsed(),
                                utils::redact_text(&transcription)
                            );

                            if let Some(target) = practice.as_ref() {
                                let _ = std::fs::remove_file(hm.recordings_dir().join(&file_name));
                                let ms = transcription_time.elapsed().as_millis() as u32;
                                crate::setup::finish(
                                    &ah,
                                    target,
                                    heard,
                                    transcription,
                                    fillers,
                                    &fixes,
                                    ms,
                                )
                                .await;
                                end_session(&ah, session);
                                return;
                            }

                            // Ask: the words are the instruction, not text to paste.
                            if mode == DictationMode::Ask {
                                let _ = std::fs::remove_file(hm.recordings_dir().join(&file_name));
                                end_session(&ah, session);
                                crate::transforms::ask(&ah, transcription);
                                return;
                            }

                            // "…, press enter" comes off before cleanup or a
                            // transform can reword or drop it.
                            let (transcription, enter_said_early) =
                                if matches!(mode, DictationMode::Plain | DictationMode::Transform)
                                    && get_settings(&ah).press_enter_by_voice
                                {
                                    crate::style_rules::spoken_enter(&transcription)
                                } else {
                                    (transcription, false)
                                };

                            // The Scratchpad and agents aren't apps with a style.
                            let app_info = started_in
                                .as_ref()
                                .filter(|_| {
                                    !matches!(
                                        mode,
                                        DictationMode::Scratchpad | DictationMode::Agent
                                    )
                                })
                                .map(context::resolve);
                            let polishing = post_process
                                || polishes(
                                    &get_settings(&ah),
                                    &transcription,
                                    mode,
                                    app_info.as_ref().map(|a| a.category.as_str()),
                                );
                            if polishing {
                                if use_streaming_overlay {
                                    tm.emit_stream_working(StreamWorkKind::Polishing);
                                } else {
                                    show_processing_overlay(&ah);
                                }
                            }
                            // The speech is text now: the shortcut can start
                            // the next dictation while this one is polished
                            // and pasted.
                            guard.release();
                            // Steps of a dictation still finishing after the
                            // next one started stay off that one's bar.
                            let stage = |s: Stage| {
                                if is_current(session) {
                                    crate::overlay::set_stage(&ah, Some(s.key()));
                                }
                            };
                            // Cancelled while it's polished: the words it had
                            // stay in Home.
                            let keep_words = |text: &str| {
                                if !(wav_saved && keeps_when_cancelled(mode)) {
                                    return;
                                }
                                keep_stopped(
                                    &hm,
                                    NewEntry {
                                        file_name: file_name.clone(),
                                        transcription_text: text.to_string(),
                                        post_process_requested: post_process,
                                        app: kept_app(remember_app, mode, started_in.as_ref()),
                                        speech_ms: Some(speech_ms),
                                        model_id: Some(model_id.clone()),
                                        model_name: model_name.clone(),
                                        fixes: applied_fixes(&fixes),
                                        heard_text: Some(heard.clone()),
                                        ..Default::default()
                                    },
                                );
                            };
                            let Some(processed) = complete_unless_cancelled(
                                process_transcription_output(
                                    &ah,
                                    &transcription,
                                    mode,
                                    app_info.as_ref(),
                                    &stage,
                                ),
                                &cancelled,
                            )
                            .await
                            else {
                                debug!("Transcription operation cancelled during output handling");
                                end_session(&ah, session);
                                keep_words(&transcription);
                                return;
                            };

                            if cancelled() {
                                debug!("Transcription operation cancelled before paste");
                                end_session(&ah, session);
                                keep_words(&processed.transcription);
                                return;
                            }

                            // Earlier dictations still polishing paste first.
                            if !turn.ready() {
                                stage(Stage::Waiting);
                            }
                            turn.wait().await;
                            stage(Stage::Pasting);
                            let quiet = !is_current(session);
                            // The next dictation's shortcut may be held: a
                            // Ctrl+V now would reach the app as Win+Ctrl+V
                            // and let go of Ctrl under the hold.
                            if quiet {
                                let deadline = Instant::now() + Duration::from_secs(120);
                                while crate::selection::modifiers_down()
                                    && Instant::now() < deadline
                                {
                                    tokio::time::sleep(Duration::from_millis(20)).await;
                                }
                            }

                            let fixes = processed.all_fixes(&fixes);
                            if !fixes.is_empty() {
                                // Counted off to the side: it reloads the
                                // Dictionary, which the paste needn't wait
                                // for.
                                let dictionary =
                                    ah.state::<Arc<DictionaryManager>>().inner().clone();
                                let words: Vec<String> =
                                    fixes.iter().map(|f| f.to.clone()).collect();
                                let fixed_in = app_info
                                    .as_ref()
                                    .filter(|_| remember_app)
                                    .map(|a| (a.name.clone(), a.exe_path.clone()));
                                std::thread::spawn(move || {
                                    let words: Vec<&str> =
                                        words.iter().map(String::as_str).collect();
                                    dictionary.record_fixes(
                                        &words,
                                        fixed_in.as_ref().map(|(name, path)| {
                                            (name.as_str(), Some(path.as_str()))
                                        }),
                                    );
                                });
                            }

                            ah.state::<Arc<crate::managers::snippets::SnippetManager>>()
                                .record_use(
                                    &processed.snippet_hits,
                                    app_info
                                        .as_ref()
                                        .filter(|_| remember_app)
                                        .map(|a| (a.name.as_str(), Some(a.exe_path.as_str()))),
                                );

                            // Save to history if WAV was saved
                            let saved_id = if wav_saved {
                                match hm.save_entry(NewEntry {
                                    file_name,
                                    transcription_text: processed.transcription.clone(),
                                    post_process_requested: post_process,
                                    post_processed_text: processed.post_processed_text.clone(),
                                    post_process_prompt: processed.post_process_prompt.clone(),
                                    transform: processed.transform.clone(),
                                    app: if mode == DictationMode::Scratchpad {
                                        Some(scratchpad_fields())
                                    } else {
                                        app_info.clone().filter(|_| remember_app).map(app_fields)
                                    },
                                    speech_ms: Some(speech_ms),
                                    model_id: Some(model_id.clone()),
                                    model_name: model_name.clone(),
                                    fixes,
                                    heard_text: Some(heard),
                                    fillers,
                                    snippets: processed.snippet_hits.len() as i64,
                                    transcribe_ms: Some(transcribe_ms),
                                    on_gpu,
                                    ai_skipped: processed
                                        .ai_problem
                                        .as_ref()
                                        .map(crate::transforms::problem_text),
                                    ..Default::default()
                                }) {
                                    Ok(entry) => Some(entry.id),
                                    Err(err) => {
                                        error!("Failed to save history entry: {}", err);
                                        None
                                    }
                                }
                            } else {
                                None
                            };

                            if mode == DictationMode::Scratchpad {
                                if let Some(id) = saved_id {
                                    let record = PasteRecord {
                                        status: DictationStatus::Pasted,
                                        error: None,
                                        paste_ms: Some(stop_time.elapsed().as_millis() as i64),
                                        paste_app: None,
                                    };
                                    if let Err(e) = hm.record_paste(id, record) {
                                        error!("Failed to record the paste: {}", e);
                                    }
                                }
                                end_session(&ah, session);
                                crate::scratchpad::receive(&ah, processed.final_text);
                            } else if mode == DictationMode::Agent {
                                end_session(&ah, session);
                                crate::inyon::receive(&ah, processed.final_text);
                            } else if processed.final_text.is_empty() && !enter_said_early {
                                end_session(&ah, session);
                            } else {
                                let ah_clone = ah.clone();
                                let paste_time = Instant::now();
                                let settings_now = get_settings(&ah);
                                // "…, press enter" at the end sends the text.
                                // Cleanup may also have kept it, capitalised.
                                let (final_text, enter_said) = if settings_now.press_enter_by_voice
                                {
                                    let (text, said) =
                                        crate::style_rules::spoken_enter(&processed.final_text);
                                    (text, said || enter_said_early)
                                } else {
                                    (processed.final_text, false)
                                };
                                let category = app_info.as_ref().map(|a| a.category.as_str());
                                // Stacked messages: a paragraph per message in chat apps.
                                let stacked = if settings_now.stacked_messages
                                    && category.is_some_and(crate::style_rules::sends_messages)
                                {
                                    crate::style_rules::stack_messages(&final_text)
                                } else {
                                    Vec::new()
                                };
                                let stacked_sent = stacked.len() > 1;
                                let words = crate::transform_rules::word_count(&final_text);
                                let ai_problem = processed.ai_problem;
                                let transform_run = processed.transform_run;
                                let rm_for_paste = Arc::clone(&rm);
                                let hm_for_paste = Arc::clone(&hm);
                                let mut paste_overrides =
                                    crate::clipboard::PasteOverrides::for_category(
                                        &settings_now,
                                        category,
                                    );
                                if enter_said {
                                    paste_overrides.after_paste =
                                        Some(crate::settings::AfterPaste::Enter);
                                }
                                let not_pasted = paste_overrides
                                    .paste_method
                                    .unwrap_or(settings_now.paste_method)
                                    == PasteMethod::None;
                                ah.run_on_main_thread(move || {
                                    if rm_for_paste.was_cancelled_since(cancel_generation) && is_current(session) {
                                        debug!("Transcription operation cancelled before paste");
                                        end_session(&ah_clone, session);
                                        return;
                                    }

                                    // The app in front now, in case focus moved
                                    // while the dictation was transcribed.
                                    let paste_into = if remember_app {
                                        context::foreground_window()
                                    } else {
                                        None
                                    };
                                    // Windows drops input sent to an app
                                    // running as administrator; don't try.
                                    let admin = !not_pasted && context::foreground_is_elevated();
                                    let fallback_text = final_text.clone();
                                    let paste_result = if admin {
                                        let name = app_info
                                            .as_ref()
                                            .map(|a| a.name.clone())
                                            .unwrap_or_else(|| "The app".to_string());
                                        let _ = ah_clone.clipboard().write_text(final_text);
                                        Err(format!(
                                            "{name} runs as administrator, so Windows blocks typing into it from Legato. The text is on the clipboard."
                                        ))
                                    } else if final_text.is_empty() && enter_said {
                                        // "Press enter" on its own.
                                        crate::clipboard::press_enter(&ah_clone)
                                    } else if stacked.len() > 1 {
                                        crate::clipboard::paste_stacked(
                                            stacked,
                                            ah_clone.clone(),
                                            paste_overrides,
                                        )
                                    } else {
                                        crate::clipboard::paste_dictation(
                                            final_text,
                                            ah_clone.clone(),
                                            paste_overrides,
                                        )
                                    };
                                    let pasted = paste_result.is_ok() && !not_pasted;
                                    // A sent message leaves nothing to read back.
                                    if pasted && !enter_said && !stacked_sent {
                                        // Learn from my edits reads the field
                                        // again in ten seconds.
                                        crate::edit_reader::watch(
                                            &ah_clone,
                                            &fallback_text,
                                            app_info.as_ref().filter(|_| remember_app),
                                        );
                                    }
                                    if let Err(reason) = &paste_result {
                                        let note_id = crate::scratchpad::save_failed_paste(
                                            &ah_clone,
                                            &fallback_text,
                                            app_info.as_ref().filter(|_| remember_app),
                                            reason,
                                        );
                                        if !quiet {
                                        crate::overlay::show_overlay_notice(
                                            &ah_clone,
                                            &crate::scratchpad::failed_paste_notice(
                                                app_info.as_ref(),
                                                admin,
                                                note_id,
                                            ),
                                        );
                                        }
                                    }
                                    match &paste_result {
                                        Ok(()) => debug!(
                                            "Text pasted successfully in {:?}",
                                            paste_time.elapsed()
                                        ),
                                        Err(e) => {
                                            error!("Failed to paste transcription: {}", e);
                                            let _ = ah_clone.emit("paste-error", ());
                                        }
                                    }
                                    if let Some(id) = saved_id {
                                        let paste_app = match (&started_in, paste_into) {
                                            (Some(start), Some(now))
                                                if start.exe_path != now.exe_path =>
                                            {
                                                let info = context::resolve(&now);
                                                Some((info.name, info.title))
                                            }
                                            _ => None,
                                        };
                                        let record = match paste_result {
                                            Ok(()) if not_pasted => PasteRecord {
                                                status: DictationStatus::NotPasted,
                                                error: None,
                                                paste_ms: None,
                                                paste_app: None,
                                            },
                                            Ok(()) => PasteRecord {
                                                status: DictationStatus::Pasted,
                                                error: None,
                                                paste_ms: Some(
                                                    stop_time.elapsed().as_millis() as i64
                                                ),
                                                paste_app,
                                            },
                                            Err(e) => PasteRecord {
                                                status: DictationStatus::PasteFailed,
                                                error: Some(e),
                                                paste_ms: None,
                                                paste_app,
                                            },
                                        };
                                        if let Err(e) = hm_for_paste.record_paste(id, record) {
                                            error!("Failed to record the paste: {}", e);
                                        }
                                    }
                                    end_session(&ah_clone, session);
                                    // The bar says what happened: a skipped AI
                                    // step, the transform's changes, or the paste.
                                    crate::transforms::after_dictation_paste(
                                        &ah_clone,
                                        crate::transforms::AfterPaste {
                                            pasted,
                                            words,
                                            app: app_info,
                                            history_id: saved_id,
                                            transform: transform_run,
                                            problem: ai_problem,
                                            // The next dictation may have
                                            // started during the paste.
                                            quiet: quiet || !is_current(session),
                                        },
                                    );
                                    // The text is out: the next dictation's
                                    // paste may go.
                                    drop(turn);
                                })
                                .unwrap_or_else(|e| {
                                    error!("Failed to run paste on main thread: {:?}", e);
                                    end_session(&ah, session);
                                });
                            }
                        }
                        Err(err) => {
                            if cancelled() {
                                debug!(
                                    "Transcription operation cancelled after transcription error"
                                );
                                end_session(&ah, session);
                                return;
                            }

                            error!("Transcription failed: {}", err);
                            // Surface the failure to the UI (toast). The full
                            // message is also in legato.log via the line above.
                            let _ = ah.emit("transcription-error", err.to_string());
                            // Save entry with empty text so user can retry
                            if wav_saved && mode != DictationMode::Ask {
                                let app_info = started_in
                                    .as_ref()
                                    .filter(|_| remember_app)
                                    .map(context::resolve);
                                if let Err(save_err) = hm.save_entry(NewEntry {
                                    file_name,
                                    post_process_requested: post_process,
                                    app: app_info.map(app_fields),
                                    speech_ms: Some(speech_ms),
                                    model_id: Some(model_id.clone()),
                                    model_name: model_name.clone(),
                                    status: Some(DictationStatus::Failed),
                                    ..Default::default()
                                }) {
                                    error!("Failed to save failed history entry: {}", save_err);
                                }
                            }
                            end_session(&ah, session);
                        }
                    }
                }
            } else {
                debug!("No samples retrieved from recording stop");
                // Tear down any streaming worker so its channel doesn't leak.
                tm.cancel_stream();
                end_session(&ah, session);
            }
        });

        debug!(
            "TranscribeAction::stop completed in {:?}",
            stop_time.elapsed()
        );
    }
}

// Cancel Action
struct CancelAction;

impl ShortcutAction for CancelAction {
    fn start(&self, app: &AppHandle, _binding_id: &str, _shortcut_str: &str) {
        utils::cancel_current_operation(app);
    }

    fn stop(&self, _app: &AppHandle, _binding_id: &str, _shortcut_str: &str) {
        // Nothing to do on stop for cancel
    }
}

// Test Action
struct TestAction;

impl ShortcutAction for TestAction {
    fn start(&self, app: &AppHandle, binding_id: &str, shortcut_str: &str) {
        log::info!(
            "Shortcut ID '{}': Started - {} (App: {})", // Changed "Pressed" to "Started" for consistency
            binding_id,
            shortcut_str,
            app.package_info().name
        );
    }

    fn stop(&self, app: &AppHandle, binding_id: &str, shortcut_str: &str) {
        log::info!(
            "Shortcut ID '{}': Stopped - {} (App: {})", // Changed "Released" to "Stopped" for consistency
            binding_id,
            shortcut_str,
            app.package_info().name
        );
    }
}

/// Runs on the shortcut's press; the release does nothing.
struct PressAction(fn(&AppHandle));

impl ShortcutAction for PressAction {
    fn start(&self, app: &AppHandle, _binding_id: &str, _shortcut_str: &str) {
        (self.0)(app);
    }

    fn stop(&self, _app: &AppHandle, _binding_id: &str, _shortcut_str: &str) {}
}

/// A transform's own shortcut (`transform:<id>`).
struct TransformAction;

impl ShortcutAction for TransformAction {
    fn start(&self, app: &AppHandle, binding_id: &str, _shortcut_str: &str) {
        if let Some(id) = crate::transform_rules::transform_id_of(binding_id) {
            crate::transforms::run_shortcut(app, id);
        }
    }

    fn stop(&self, _app: &AppHandle, _binding_id: &str, _shortcut_str: &str) {}
}

static TRANSFORM_ACTION: Lazy<Arc<dyn ShortcutAction>> =
    Lazy::new(|| Arc::new(TransformAction) as Arc<dyn ShortcutAction>);

/// The action for a binding, including each transform's.
pub fn action_for(binding_id: &str) -> Option<Arc<dyn ShortcutAction>> {
    if crate::transform_rules::transform_id_of(binding_id).is_some() {
        return Some(TRANSFORM_ACTION.clone());
    }
    ACTION_MAP.get(binding_id).cloned()
}

/// Adds the text selected in another app to the Dictionary.
struct AddSelectionAction;

impl ShortcutAction for AddSelectionAction {
    fn start(&self, app: &AppHandle, _binding_id: &str, _shortcut_str: &str) {
        crate::selection::add_selection_to_dictionary(app);
    }

    fn stop(&self, _app: &AppHandle, _binding_id: &str, _shortcut_str: &str) {}
}

// Static Action Map
pub static ACTION_MAP: Lazy<HashMap<String, Arc<dyn ShortcutAction>>> = Lazy::new(|| {
    let mut map = HashMap::new();
    map.insert(
        "transcribe".to_string(),
        Arc::new(TranscribeAction {
            mode: DictationMode::Plain,
        }) as Arc<dyn ShortcutAction>,
    );
    map.insert(
        "transcribe_with_post_process".to_string(),
        Arc::new(TranscribeAction {
            mode: DictationMode::Transform,
        }) as Arc<dyn ShortcutAction>,
    );
    map.insert(
        "ask".to_string(),
        Arc::new(TranscribeAction {
            mode: DictationMode::Ask,
        }) as Arc<dyn ShortcutAction>,
    );
    map.insert(
        crate::scratchpad::DICTATE_BINDING.to_string(),
        Arc::new(TranscribeAction {
            mode: DictationMode::Scratchpad,
        }) as Arc<dyn ShortcutAction>,
    );
    map.insert(
        crate::inyon::DICTATE_BINDING.to_string(),
        Arc::new(TranscribeAction {
            mode: DictationMode::Agent,
        }) as Arc<dyn ShortcutAction>,
    );
    for (id, run) in [
        (
            "transform_selection",
            crate::transforms::pick_for_selection as fn(&AppHandle),
        ),
        ("view_changes", crate::transforms::view_last_changes),
        ("paste_last", crate::transforms::paste_last),
        ("correct_last", crate::correct::shortcut),
        ("copy_last", crate::transforms::copy_last),
        ("toggle_notes", crate::notes::toggle),
        ("note_screenshot", crate::note_shots::shortcut),
    ] {
        map.insert(
            id.to_string(),
            Arc::new(PressAction(run)) as Arc<dyn ShortcutAction>,
        );
    }
    map.insert(
        "cancel".to_string(),
        Arc::new(CancelAction) as Arc<dyn ShortcutAction>,
    );
    map.insert(
        "add_to_dictionary".to_string(),
        Arc::new(AddSelectionAction) as Arc<dyn ShortcutAction>,
    );
    map.insert(
        "test".to_string(),
        Arc::new(TestAction) as Arc<dyn ShortcutAction>,
    );
    map
});

#[cfg(test)]
mod tests {
    use super::{complete_unless_cancelled, is_blank_transcription, should_use_streaming_overlay};
    use crate::settings::OverlayStyle;
    use std::future;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    use std::thread;
    use std::time::Duration;

    #[test]
    fn blank_transcription_is_detected() {
        assert!(is_blank_transcription(""));
        assert!(is_blank_transcription("   "));
        assert!(is_blank_transcription("\t\n  \r\n"));
    }

    #[test]
    fn non_blank_transcription_is_kept() {
        assert!(!is_blank_transcription("hello"));
        assert!(!is_blank_transcription("  hello  "));
    }

    #[test]
    fn completed_operation_returns_its_output() {
        let result = tauri::async_runtime::block_on(complete_unless_cancelled(
            future::ready("done"),
            || false,
        ));

        assert_eq!(result, Some("done"));
    }

    #[test]
    fn pending_operation_stops_after_cancellation() {
        let cancelled = Arc::new(AtomicBool::new(false));
        let cancelled_for_thread = Arc::clone(&cancelled);
        let cancel_thread = thread::spawn(move || {
            thread::sleep(Duration::from_millis(10));
            cancelled_for_thread.store(true, Ordering::Release);
        });

        let result = tauri::async_runtime::block_on(complete_unless_cancelled(
            future::pending::<()>(),
            || cancelled.load(Ordering::Acquire),
        ));

        cancel_thread.join().unwrap();
        assert_eq!(result, None);
    }

    #[test]
    fn live_overlay_uses_streaming_states_only_for_streaming_models() {
        assert!(should_use_streaming_overlay(OverlayStyle::Live, true));
        assert!(!should_use_streaming_overlay(OverlayStyle::Live, false));
        assert!(!should_use_streaming_overlay(OverlayStyle::Minimal, true));
        assert!(!should_use_streaming_overlay(OverlayStyle::None, true));
    }
}
