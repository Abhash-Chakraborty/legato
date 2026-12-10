//! The spike's Dictionary model: words, their "heard as" forms, filtering and undo.
//!
//! It follows the real app's rules where they matter for the UI (see
//! `src-tauri/src/managers/dictionary_store.rs`): words are trimmed to single spaces,
//! an empty word or one over 60 characters is refused, a word that is already there
//! (ignoring case) is refused, and a heard form that is the word itself is dropped.
//! It has no GPUI types, so it is tested on any OS.

use serde::{Deserialize, Serialize};

/// The real app's limit on a word's length.
pub const MAX_WORD_CHARS: usize = 60;
/// How many changes Undo can step back through.
const UNDO_LIMIT: usize = 100;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    pub id: u64,
    pub word: String,
    #[serde(default)]
    pub heard: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EditError {
    Empty,
    TooLong,
    Duplicate(String),
    Missing,
}

impl EditError {
    pub fn message(&self) -> String {
        match self {
            EditError::Empty => "Type the word the way it should be spelled".into(),
            EditError::TooLong => format!("Words can be up to {MAX_WORD_CHARS} characters"),
            EditError::Duplicate(word) => {
                format!("\u{201c}{word}\u{201d} is already in the Dictionary")
            }
            EditError::Missing => "That word is no longer in the Dictionary".into(),
        }
    }
}

#[derive(Clone, Debug)]
enum Change {
    Added { id: u64, word: String },
    Edited { before: Entry },
    Deleted { entry: Entry },
}

/// What an Undo did, for the toast and to select the row again.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Undone {
    /// The word to select afterwards, if it still exists.
    pub id: Option<u64>,
    pub message: String,
}

/// The file format on disk.
#[derive(Serialize, Deserialize)]
pub struct DictionaryFile {
    pub version: u32,
    pub next_id: u64,
    pub entries: Vec<Entry>,
}

pub struct Dictionary {
    /// Kept sorted by `sort_key`, so the list reads A to Z.
    entries: Vec<Entry>,
    /// Lowercased word and heard forms per entry, in the same order, for filtering.
    search_keys: Vec<String>,
    next_id: u64,
    undo: Vec<Change>,
}

/// A word with single spaces and no padding.
pub fn clean_word(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// A heard form starts and ends with a letter or digit, as the real app matches
/// heard forms as whole words.
pub fn clean_heard(text: &str) -> String {
    clean_word(text.trim_matches(|c: char| !c.is_alphanumeric()))
}

/// Splits the "Heard as" field on commas, semicolons and line breaks, dropping
/// empty forms, repeats (ignoring case) and the word itself.
pub fn parse_heard(field: &str, word: &str) -> Vec<String> {
    let word = word.to_lowercase();
    let mut forms: Vec<String> = Vec::new();
    for form in field.split([',', ';', '\n']).map(clean_heard) {
        let lower = form.to_lowercase();
        if form.is_empty() || lower == word || forms.iter().any(|f| f.to_lowercase() == lower) {
            continue;
        }
        forms.push(form);
    }
    forms
}

fn sort_key(word: &str) -> String {
    word.to_lowercase()
}

fn search_key(entry: &Entry) -> String {
    let mut key = entry.word.to_lowercase();
    for form in &entry.heard {
        // A separator no query can contain, so a match never spans two forms.
        key.push('\u{1f}');
        key.push_str(&form.to_lowercase());
    }
    key
}

/// Finds `needle` in `haystack` ignoring case, returning the byte range in
/// `haystack`. Used to highlight the match in a row.
pub fn find_ignoring_case(haystack: &str, needle: &str) -> Option<std::ops::Range<usize>> {
    let needle: Vec<char> = needle.chars().flat_map(char::to_lowercase).collect();
    if needle.is_empty() {
        return None;
    }
    for (start, _) in haystack.char_indices() {
        let mut matched = 0;
        let mut end = start;
        for (offset, ch) in haystack[start..].char_indices() {
            let mut lowered = ch.to_lowercase();
            let all = lowered.all(|l| {
                if matched < needle.len() && needle[matched] == l {
                    matched += 1;
                    true
                } else {
                    false
                }
            });
            if !all {
                break;
            }
            end = start + offset + ch.len_utf8();
            if matched == needle.len() {
                return Some(start..end);
            }
        }
    }
    None
}

impl Dictionary {
    pub fn new() -> Self {
        Self {
            entries: Vec::new(),
            search_keys: Vec::new(),
            next_id: 1,
            undo: Vec::new(),
        }
    }

    /// Made-up entries, numbered so a row is easy to find while scrolling.
    pub fn synthetic(count: usize) -> Self {
        let mut dictionary = Self::new();
        for n in 1..=count {
            dictionary.entries.push(Entry {
                id: n as u64,
                word: format!("Word {n:04}"),
                heard: vec![format!("wurd {n:04}")],
            });
        }
        dictionary.next_id = count as u64 + 1;
        dictionary.resort();
        dictionary
    }

    pub fn from_file(file: DictionaryFile) -> Self {
        let mut dictionary = Self::new();
        dictionary.next_id = file
            .entries
            .iter()
            .map(|e| e.id + 1)
            .max()
            .unwrap_or(1)
            .max(file.next_id);
        dictionary.entries = file.entries;
        dictionary.resort();
        dictionary
    }

    pub fn to_file(&self) -> DictionaryFile {
        DictionaryFile {
            version: 1,
            next_id: self.next_id,
            entries: self.entries.clone(),
        }
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    pub fn get(&self, id: u64) -> Option<&Entry> {
        self.entries.iter().find(|e| e.id == id)
    }

    pub fn index_of(&self, id: u64) -> Option<usize> {
        self.entries.iter().position(|e| e.id == id)
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    /// Indices of the entries whose word or heard forms contain `query`, ignoring
    /// case and padding. An empty query matches everything.
    pub fn filter(&self, query: &str) -> Vec<usize> {
        let query = clean_word(query).to_lowercase();
        if query.is_empty() {
            return (0..self.entries.len()).collect();
        }
        self.search_keys
            .iter()
            .enumerate()
            .filter(|(_, key)| key.contains(&query))
            .map(|(ix, _)| ix)
            .collect()
    }

    fn resort(&mut self) {
        self.entries.sort_by(|a, b| {
            sort_key(&a.word)
                .cmp(&sort_key(&b.word))
                .then(a.id.cmp(&b.id))
        });
        self.search_keys = self.entries.iter().map(search_key).collect();
    }

    fn validate(&self, word: &str, except: Option<u64>) -> Result<String, EditError> {
        let word = clean_word(word);
        if word.is_empty() {
            return Err(EditError::Empty);
        }
        if word.chars().count() > MAX_WORD_CHARS {
            return Err(EditError::TooLong);
        }
        let lower = word.to_lowercase();
        if let Some(other) = self
            .entries
            .iter()
            .find(|e| e.word.to_lowercase() == lower && Some(e.id) != except)
        {
            return Err(EditError::Duplicate(other.word.clone()));
        }
        Ok(word)
    }

    fn push_undo(&mut self, change: Change) {
        self.undo.push(change);
        if self.undo.len() > UNDO_LIMIT {
            self.undo.remove(0);
        }
    }

    /// Adds a word with its heard forms (the raw "Heard as" field) and returns its id.
    pub fn add(&mut self, word: &str, heard_field: &str) -> Result<u64, EditError> {
        let word = self.validate(word, None)?;
        let id = self.next_id;
        self.next_id += 1;
        let heard = parse_heard(heard_field, &word);
        self.entries.push(Entry {
            id,
            word: word.clone(),
            heard,
        });
        self.resort();
        self.push_undo(Change::Added { id, word });
        Ok(id)
    }

    /// Saves a new spelling and heard forms for a word. Returns `Ok(false)` when
    /// nothing changed, so no Undo step is made.
    pub fn update(&mut self, id: u64, word: &str, heard_field: &str) -> Result<bool, EditError> {
        let before = self.get(id).cloned().ok_or(EditError::Missing)?;
        let word = self.validate(word, Some(id))?;
        let heard = parse_heard(heard_field, &word);
        if before.word == word && before.heard == heard {
            return Ok(false);
        }
        let ix = self.index_of(id).ok_or(EditError::Missing)?;
        self.entries[ix] = Entry { id, word, heard };
        self.resort();
        self.push_undo(Change::Edited { before });
        Ok(true)
    }

    pub fn delete(&mut self, id: u64) -> Result<Entry, EditError> {
        let ix = self.index_of(id).ok_or(EditError::Missing)?;
        let entry = self.entries.remove(ix);
        self.search_keys.remove(ix);
        self.push_undo(Change::Deleted {
            entry: entry.clone(),
        });
        Ok(entry)
    }

    /// Steps back one change.
    pub fn undo(&mut self) -> Option<Undone> {
        let change = self.undo.pop()?;
        let undone = match change {
            Change::Added { id, word } => {
                if let Some(ix) = self.index_of(id) {
                    self.entries.remove(ix);
                }
                Undone {
                    id: None,
                    message: format!("Removed \u{201c}{word}\u{201d} again"),
                }
            }
            Change::Edited { before } => {
                let id = before.id;
                let word = before.word.clone();
                match self.index_of(id) {
                    Some(ix) => self.entries[ix] = before,
                    None => self.entries.push(before),
                }
                Undone {
                    id: Some(id),
                    message: format!("Restored \u{201c}{word}\u{201d}"),
                }
            }
            Change::Deleted { entry } => {
                let id = entry.id;
                let word = entry.word.clone();
                // A word added since with the same spelling keeps its place; the
                // restored one is skipped rather than duplicated.
                let lower = word.to_lowercase();
                if self.entries.iter().any(|e| e.word.to_lowercase() == lower) {
                    return Some(Undone {
                        id: None,
                        message: format!("\u{201c}{word}\u{201d} is already back"),
                    });
                }
                self.entries.push(entry);
                Undone {
                    id: Some(id),
                    message: format!("Brought back \u{201c}{word}\u{201d}"),
                }
            }
        };
        self.resort();
        Some(undone)
    }
}

impl Default for Dictionary {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn synthetic_words_are_sorted_and_filterable() {
        let d = Dictionary::synthetic(2_500);
        assert_eq!(d.len(), 2_500);
        assert_eq!(d.entries()[0].word, "Word 0001");
        assert_eq!(d.filter("").len(), 2_500);
        assert_eq!(d.filter("word 0042"), vec![41]);
        assert_eq!(d.filter("  WURD   0042 ").len(), 1);
        assert_eq!(d.filter("zzz").len(), 0);
        // "Word 0010", "0100".."0109", "1000".."1099" and so on.
        assert!(d.filter("10").len() > 100);
    }

    #[test]
    fn add_refuses_empty_long_and_duplicate_words() {
        let mut d = Dictionary::synthetic(3);
        assert_eq!(d.add("   ", ""), Err(EditError::Empty));
        assert_eq!(d.add(&"x".repeat(61), ""), Err(EditError::TooLong));
        assert!(
            d.add(&"ö".repeat(60), "").is_ok(),
            "60 characters, not bytes"
        );
        assert_eq!(
            d.add(" word   0002 ", ""),
            Err(EditError::Duplicate("Word 0002".into()))
        );
        let id = d
            .add("  Größe  ", "groesse, Grose ;, größe, GROESSE")
            .unwrap();
        let entry = d.get(id).unwrap();
        assert_eq!(entry.word, "Größe");
        assert_eq!(entry.heard, vec!["groesse", "Grose"]);
        assert_eq!(
            d.add("GRÖßE", ""),
            Err(EditError::Duplicate("Größe".into()))
        );
    }

    #[test]
    fn unicode_words_sort_filter_and_highlight() {
        let mut d = Dictionary::new();
        d.add("Façade", "fasad").unwrap();
        d.add("日本", "nihon").unwrap();
        d.add("Öl", "oel").unwrap();
        assert_eq!(d.filter("FAÇ").len(), 1);
        assert_eq!(d.filter("日本").len(), 1);
        assert_eq!(d.filter("öl").len(), 1);
        assert_eq!(find_ignoring_case("Façade", "ÇA"), Some(2..5));
        assert_eq!(find_ignoring_case("日本語", "本"), Some(3..6));
        assert_eq!(find_ignoring_case("abc", ""), None);
        assert_eq!(find_ignoring_case("abc", "x"), None);
    }

    #[test]
    fn edit_delete_and_undo_round_trip() {
        let mut d = Dictionary::synthetic(5);
        let id = d.entries()[2].id;
        assert_eq!(d.update(id, "Word 0003", "wurd 0003"), Ok(false));
        assert!(!d.can_undo());
        assert_eq!(
            d.update(id, "word 0004", ""),
            Err(EditError::Duplicate("Word 0004".into()))
        );
        assert_eq!(d.update(id, "Zebra 日本", "zeebra"), Ok(true));
        assert_eq!(d.entries().last().unwrap().word, "Zebra 日本");
        let undone = d.undo().unwrap();
        assert_eq!(undone.id, Some(id));
        assert_eq!(d.get(id).unwrap().word, "Word 0003");
        assert_eq!(d.entries()[2].id, id);

        let deleted = d.delete(id).unwrap();
        assert_eq!(d.len(), 4);
        assert_eq!(d.filter("0003").len(), 0);
        assert_eq!(d.undo().unwrap().id, Some(id));
        assert_eq!(d.get(id), Some(&deleted));
        assert_eq!(d.filter("0003").len(), 1);

        let added = d.add("Ça va", "").unwrap();
        assert_eq!(d.undo().unwrap().id, None);
        assert!(d.get(added).is_none());
        assert!(d.undo().is_none());
    }

    #[test]
    fn file_round_trip_keeps_ids_moving_forward() {
        let mut d = Dictionary::synthetic(10);
        d.add("Neu", "noy").unwrap();
        let json = serde_json::to_string(&d.to_file()).unwrap();
        let file: DictionaryFile = serde_json::from_str(&json).unwrap();
        let mut back = Dictionary::from_file(file);
        assert_eq!(back.entries(), d.entries());
        let id = back.add("Later", "").unwrap();
        assert_eq!(id, 12);
    }
}
