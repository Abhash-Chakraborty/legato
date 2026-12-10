//! Files in the spike's profile folder: the Dictionary as JSON and the Scratchpad as
//! plain UTF-8 text. Every write goes to a temporary file first and is then renamed
//! over the old one, so a crash mid-write leaves the previous version intact.

use std::{
    fs, io,
    path::{Path, PathBuf},
    sync::{
        Mutex,
        atomic::{AtomicU64, Ordering},
    },
};

use crate::dictionary::{Dictionary, DictionaryFile};

pub const DICTIONARY_FILE: &str = "dictionary.json";
pub const SCRATCHPAD_FILE: &str = "scratchpad.txt";

/// Serialises writes so two background saves never interleave their renames.
static WRITE_LOCK: Mutex<()> = Mutex::new(());
/// The newest save asked for, per call site, so a stale one that runs late is skipped.
static NEWEST_DICTIONARY: AtomicU64 = AtomicU64::new(0);
static NEWEST_SCRATCHPAD: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Copy, Debug)]
pub enum Slot {
    Dictionary,
    Scratchpad,
}

impl Slot {
    fn newest(self) -> &'static AtomicU64 {
        match self {
            Slot::Dictionary => &NEWEST_DICTIONARY,
            Slot::Scratchpad => &NEWEST_SCRATCHPAD,
        }
    }

    /// Reserves a sequence number for a save that is about to be queued.
    pub fn next_sequence(self) -> u64 {
        self.newest().fetch_add(1, Ordering::SeqCst) + 1
    }
}

/// Writes `contents` to `path` through a temporary file in the same folder.
pub fn write_atomic(path: &Path, contents: &[u8]) -> io::Result<()> {
    let _guard = WRITE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let tmp = tmp_path(path);
    fs::write(&tmp, contents)?;
    fs::rename(&tmp, path)
}

/// Writes only if no newer save was queued for the same slot since `sequence`.
pub fn write_if_newest(
    slot: Slot,
    sequence: u64,
    path: &Path,
    contents: &[u8],
) -> io::Result<bool> {
    if slot.newest().load(Ordering::SeqCst) != sequence {
        return Ok(false);
    }
    write_atomic(path, contents).map(|()| true)
}

fn tmp_path(path: &Path) -> PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(".tmp");
    path.with_file_name(name)
}

/// What loading the Dictionary found.
pub enum Loaded {
    /// The saved file.
    Saved(Dictionary),
    /// No file yet; the synthetic words were made.
    Fresh(Dictionary),
    /// The file couldn't be read; it was moved aside and synthetic words were made.
    Recovered(Dictionary, String),
}

pub fn load_dictionary(dir: &Path, synthetic_count: usize) -> Loaded {
    let path = dir.join(DICTIONARY_FILE);
    let bytes = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            return Loaded::Fresh(Dictionary::synthetic(synthetic_count));
        }
        Err(e) => {
            return Loaded::Recovered(
                Dictionary::synthetic(synthetic_count),
                format!("Couldn't read {}: {e}", path.display()),
            );
        }
    };
    match serde_json::from_slice::<DictionaryFile>(&bytes) {
        Ok(file) => Loaded::Saved(Dictionary::from_file(file)),
        Err(e) => {
            let aside = path.with_extension("json.unreadable");
            let moved = fs::rename(&path, &aside).is_ok();
            Loaded::Recovered(
                Dictionary::synthetic(synthetic_count),
                if moved {
                    format!(
                        "The saved Dictionary was unreadable ({e}); kept it as {}",
                        aside.display()
                    )
                } else {
                    format!("The saved Dictionary was unreadable ({e})")
                },
            )
        }
    }
}

pub fn dictionary_json(dictionary: &Dictionary) -> Vec<u8> {
    serde_json::to_vec_pretty(&dictionary.to_file()).unwrap_or_default()
}

pub fn load_scratchpad(dir: &Path) -> io::Result<String> {
    match fs::read(dir.join(SCRATCHPAD_FILE)) {
        Ok(bytes) => Ok(String::from_utf8_lossy(&bytes).into_owned()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(String::new()),
        Err(e) => Err(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "legato-gpui-spike-test-{name}-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn dictionary_saves_and_loads() {
        let dir = temp_dir("dict");
        let fresh = match load_dictionary(&dir, 25) {
            Loaded::Fresh(d) => d,
            _ => panic!("expected fresh"),
        };
        let mut d = fresh;
        d.add("Ölçü", "olcu").unwrap();
        write_atomic(&dir.join(DICTIONARY_FILE), &dictionary_json(&d)).unwrap();
        match load_dictionary(&dir, 25) {
            Loaded::Saved(back) => assert_eq!(back.entries(), d.entries()),
            _ => panic!("expected saved"),
        }
        assert!(!dir.join("dictionary.json.tmp").exists());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn unreadable_dictionary_is_kept_aside() {
        let dir = temp_dir("bad");
        fs::write(dir.join(DICTIONARY_FILE), b"{ not json").unwrap();
        match load_dictionary(&dir, 5) {
            Loaded::Recovered(d, message) => {
                assert_eq!(d.len(), 5);
                assert!(message.contains("unreadable"), "{message}");
            }
            _ => panic!("expected recovered"),
        }
        assert!(dir.join("dictionary.json.unreadable").exists());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn stale_saves_are_skipped() {
        let dir = temp_dir("seq");
        let path = dir.join(SCRATCHPAD_FILE);
        let first = Slot::Scratchpad.next_sequence();
        let second = Slot::Scratchpad.next_sequence();
        assert!(write_if_newest(Slot::Scratchpad, second, &path, "new".as_bytes()).unwrap());
        assert!(!write_if_newest(Slot::Scratchpad, first, &path, "old".as_bytes()).unwrap());
        assert_eq!(load_scratchpad(&dir).unwrap(), "new");
        fs::remove_dir_all(&dir).unwrap();
    }
}
