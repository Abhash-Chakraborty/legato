//! API keys for AI providers. They live in Windows Credential Manager, one
//! generic credential per provider ("Legato/anthropic"), and never in the
//! settings file, so a copied settings file or a bug report can't carry them.
//!
//! Legato started as administrator by its scheduled task can read Credential
//! Manager but not write to it: Windows answers "A specified logon session
//! does not exist" (ERROR_NO_SUCH_LOGON_SESSION). A key saved then goes into a
//! file in Legato's data folder instead, encrypted with DPAPI for this Windows
//! account, and that file wins over Credential Manager until a save there
//! works again.

use crate::settings::{self, AppSettings};
use log::{info, warn};
use std::collections::HashMap;
use tauri::AppHandle;

fn target(provider_id: &str) -> String {
    format!("Legato/{provider_id}")
}

#[cfg(windows)]
mod vault {
    use windows::core::{HSTRING, PWSTR};
    use windows::Win32::Foundation::{ERROR_NOT_FOUND, ERROR_NO_SUCH_LOGON_SESSION};
    use windows::Win32::Security::Credentials::{
        CredDeleteW, CredFree, CredReadW, CredWriteW, CREDENTIALW, CRED_PERSIST_LOCAL_MACHINE,
        CRED_TYPE_GENERIC,
    };

    fn not_found(error: &windows::core::Error) -> bool {
        error.code() == ERROR_NOT_FOUND.to_hresult()
    }

    fn no_session(error: &windows::core::Error) -> bool {
        error.code() == ERROR_NO_SUCH_LOGON_SESSION.to_hresult()
    }

    /// A saved file overrides Credential Manager; an empty one means removed.
    pub fn read(target: &str) -> Result<Option<String>, String> {
        match super::sealed::read(target) {
            Some(Ok(value)) if value.is_empty() => Ok(None),
            Some(Ok(value)) => Ok(Some(value)),
            Some(Err(e)) => {
                log::warn!("Couldn't read {target} from Legato's key file: {e}");
                read_vault(target)
            }
            None => read_vault(target),
        }
    }

    fn read_vault(target: &str) -> Result<Option<String>, String> {
        let name = HSTRING::from(target);
        let mut credential: *mut CREDENTIALW = std::ptr::null_mut();
        match unsafe { CredReadW(&name, CRED_TYPE_GENERIC, None, &mut credential) } {
            Ok(()) => {
                // SAFETY: CredReadW succeeded, so `credential` points at a
                // CREDENTIALW it allocated; it is freed once, after the copy.
                let bytes = unsafe {
                    let c = &*credential;
                    let bytes = if c.CredentialBlob.is_null() || c.CredentialBlobSize == 0 {
                        Vec::new()
                    } else {
                        std::slice::from_raw_parts(c.CredentialBlob, c.CredentialBlobSize as usize)
                            .to_vec()
                    };
                    CredFree(credential as *const _);
                    bytes
                };
                String::from_utf8(bytes)
                    .map(Some)
                    .map_err(|_| "the saved key isn't valid text".to_string())
            }
            Err(e) if not_found(&e) => Ok(None),
            Err(e) => Err(e.message()),
        }
    }

    pub fn write(target: &str, secret: &str) -> Result<(), String> {
        let mut name: Vec<u16> = target.encode_utf16().chain(Some(0)).collect();
        let mut user: Vec<u16> = "Legato".encode_utf16().chain(Some(0)).collect();
        let mut blob = secret.as_bytes().to_vec();
        let credential = CREDENTIALW {
            Type: CRED_TYPE_GENERIC,
            TargetName: PWSTR(name.as_mut_ptr()),
            CredentialBlobSize: blob.len() as u32,
            CredentialBlob: blob.as_mut_ptr(),
            Persist: CRED_PERSIST_LOCAL_MACHINE,
            UserName: PWSTR(user.as_mut_ptr()),
            ..Default::default()
        };
        // SAFETY: every pointer in `credential` outlives the call.
        match unsafe { CredWriteW(&credential, 0) } {
            Ok(()) => {
                super::sealed::remove(target);
                Ok(())
            }
            Err(e) if no_session(&e) => {
                log::info!("Credential Manager won't take {target} in this session; keeping it in Legato's key file");
                super::sealed::write(target, secret)
            }
            Err(e) => Err(e.message()),
        }
    }

    pub fn delete(target: &str) -> Result<(), String> {
        let name = HSTRING::from(target);
        match unsafe { CredDeleteW(&name, CRED_TYPE_GENERIC, None) } {
            Ok(()) => {
                super::sealed::remove(target);
                Ok(())
            }
            Err(e) if not_found(&e) => {
                super::sealed::remove(target);
                Ok(())
            }
            // The old value stays in Credential Manager, so an empty file
            // stands in front of it.
            Err(e) if no_session(&e) => super::sealed::write(target, ""),
            Err(e) => Err(e.message()),
        }
    }

    /// The names of every credential matching `filter` ("Legato/*").
    pub fn list(filter: &str) -> Vec<String> {
        use windows::Win32::Security::Credentials::CredEnumerateW;
        let filter = HSTRING::from(filter);
        let mut count = 0u32;
        let mut list: *mut *mut CREDENTIALW = std::ptr::null_mut();
        let mut names = super::sealed::list();
        // SAFETY: on success Windows hands back `count` credential pointers
        // in one allocation, read here and freed once.
        unsafe {
            if CredEnumerateW(&filter, None, &mut count, &mut list).is_err() {
                names.sort();
                names.dedup();
                return names;
            }
            for i in 0..count as usize {
                let c = &**list.add(i);
                if let Ok(name) = c.TargetName.to_string() {
                    names.push(name);
                }
            }
            CredFree(list as *const _);
        }
        names.sort();
        names.dedup();
        names
    }
}

/// Secrets Credential Manager refused, as DPAPI-encrypted files in
/// `<data folder>/keys`, one per target ("Legato/openai" → `Legato~openai.key`).
#[cfg(windows)]
mod sealed {
    use std::path::PathBuf;
    use windows::Win32::Foundation::{LocalFree, HLOCAL};
    use windows::Win32::Security::Cryptography::{
        CryptProtectData, CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
    };

    const IDENTIFIER: &str = "io.github.abhash-chakraborty.legato";

    fn dir() -> Option<PathBuf> {
        if let Some(dir) = crate::portable::data_dir() {
            return Some(dir.join("keys"));
        }
        std::env::var_os("APPDATA").map(|d| PathBuf::from(d).join(IDENTIFIER).join("keys"))
    }

    fn file(target: &str) -> Option<PathBuf> {
        dir().map(|d| d.join(format!("{}.key", super::file_stem(target))))
    }

    /// Runs DPAPI over `data` and returns its output, freeing Windows' copy.
    fn crypt(data: &[u8], protect: bool) -> Result<Vec<u8>, String> {
        let input = CRYPT_INTEGER_BLOB {
            cbData: data.len() as u32,
            pbData: data.as_ptr() as *mut u8,
        };
        let mut output = CRYPT_INTEGER_BLOB::default();
        // SAFETY: `input` borrows `data` for the call; on success Windows
        // allocates `output`, which is copied and freed once with LocalFree.
        unsafe {
            if protect {
                CryptProtectData(
                    &input,
                    None,
                    None,
                    None,
                    None,
                    CRYPTPROTECT_UI_FORBIDDEN,
                    &mut output,
                )
            } else {
                CryptUnprotectData(
                    &input,
                    None,
                    None,
                    None,
                    None,
                    CRYPTPROTECT_UI_FORBIDDEN,
                    &mut output,
                )
            }
            .map_err(|e| e.message())?;
            if output.pbData.is_null() {
                return Ok(Vec::new());
            }
            let bytes = std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec();
            LocalFree(Some(HLOCAL(output.pbData as *mut _)));
            Ok(bytes)
        }
    }

    /// None when there's no file for `target`.
    pub fn read(target: &str) -> Option<Result<String, String>> {
        let bytes = std::fs::read(file(target)?).ok()?;
        Some(crypt(&bytes, false).and_then(|plain| {
            String::from_utf8(plain).map_err(|_| "the saved key isn't valid text".to_string())
        }))
    }

    pub fn write(target: &str, secret: &str) -> Result<(), String> {
        let path = file(target).ok_or("there's no data folder")?;
        let sealed = crypt(secret.as_bytes(), true)?;
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let temp = path.with_extension("tmp");
        std::fs::write(&temp, sealed).map_err(|e| e.to_string())?;
        std::fs::rename(&temp, &path).map_err(|e| e.to_string())
    }

    pub fn remove(target: &str) {
        if let Some(path) = file(target) {
            let _ = std::fs::remove_file(path);
        }
    }

    pub fn list() -> Vec<String> {
        let Some(dir) = dir() else { return Vec::new() };
        std::fs::read_dir(dir)
            .map(|entries| {
                entries
                    .flatten()
                    .filter_map(|e| {
                        let name = e.file_name().into_string().ok()?;
                        Some(super::target_of(name.strip_suffix(".key")?))
                    })
                    .collect()
            })
            .unwrap_or_default()
    }
}

/// A file name for a target: "/" can't be in one, "~" can't be in a target.
#[cfg(windows)]
fn file_stem(target: &str) -> String {
    target.replace('/', "~")
}

#[cfg(windows)]
fn target_of(stem: &str) -> String {
    stem.replace('~', "/")
}

/// Legato only ships on Windows; this keeps other builds compiling.
#[cfg(not(windows))]
mod vault {
    use std::collections::HashMap;
    use std::sync::Mutex;

    static KEYS: Mutex<Option<HashMap<String, String>>> = Mutex::new(None);

    pub fn read(target: &str) -> Result<Option<String>, String> {
        let keys = KEYS.lock().map_err(|e| e.to_string())?;
        Ok(keys.as_ref().and_then(|k| k.get(target).cloned()))
    }

    pub fn write(target: &str, secret: &str) -> Result<(), String> {
        let mut keys = KEYS.lock().map_err(|e| e.to_string())?;
        keys.get_or_insert_with(HashMap::new)
            .insert(target.to_string(), secret.to_string());
        Ok(())
    }

    pub fn delete(target: &str) -> Result<(), String> {
        let mut keys = KEYS.lock().map_err(|e| e.to_string())?;
        if let Some(keys) = keys.as_mut() {
            keys.remove(target);
        }
        Ok(())
    }

    pub fn list(filter: &str) -> Vec<String> {
        let prefix = filter.trim_end_matches('*');
        KEYS.lock()
            .ok()
            .and_then(|k| k.as_ref().map(|k| k.keys().cloned().collect::<Vec<_>>()))
            .unwrap_or_default()
            .into_iter()
            .filter(|k| k.starts_with(prefix))
            .collect()
    }
}

/// Removes every "Legato/…" credential: API keys, the Inyon token, calendar
/// addresses, the phone sync identity. For uninstalling with its data.
pub fn delete_all() -> usize {
    let mut removed = 0;
    for name in vault::list("Legato/*") {
        if vault::delete(&name).is_ok() {
            removed += 1;
        }
    }
    removed
}

/// Something other than an API key kept in Credential Manager, such as the
/// phone sync identity, as "Legato/<name>".
pub fn read_secret(name: &str) -> Result<Option<String>, String> {
    vault::read(&target(name))
}

pub fn write_secret(name: &str, value: &str) -> Result<(), String> {
    vault::write(&target(name), value)
}

pub fn delete_secret(name: &str) -> Result<(), String> {
    vault::delete(&target(name))
}

/// The key for a provider, or an empty string when none is saved. A key
/// still in the settings file (one Credential Manager refused to take) is
/// used until it can be moved.
pub fn api_key(settings: &AppSettings, provider_id: &str) -> String {
    let stored = || {
        settings
            .post_process_api_keys
            .get(provider_id)
            .cloned()
            .unwrap_or_default()
    };
    match vault::read(&target(provider_id)) {
        Ok(Some(key)) if !key.is_empty() => key,
        Ok(_) => stored(),
        Err(e) => {
            warn!("Couldn't read the {provider_id} key from Credential Manager: {e}");
            stored()
        }
    }
}

/// Saves a provider's key, or removes it when `key` is blank, and clears any
/// copy left in the settings file.
pub fn set_api_key(app: &AppHandle, provider_id: &str, key: &str) -> Result<(), String> {
    let key = key.trim();
    let target = target(provider_id);
    if key.is_empty() {
        vault::delete(&target)
    } else {
        vault::write(&target, key)
    }
    .map_err(|e| format!("Windows Credential Manager said: {e}"))?;

    let mut settings = settings::get_settings(app);
    if settings
        .post_process_api_keys
        .get(provider_id)
        .is_some_and(|k| !k.is_empty())
    {
        settings
            .post_process_api_keys
            .insert(provider_id.to_string(), String::new());
        settings::write_settings(app, settings);
    }
    Ok(())
}

/// The last four characters of each saved key, for the key fields.
pub fn key_hints(settings: &AppSettings) -> HashMap<String, String> {
    settings
        .post_process_providers
        .iter()
        .filter_map(|provider| {
            let key = api_key(settings, &provider.id);
            if key.is_empty() {
                return None;
            }
            let chars: Vec<char> = key.chars().collect();
            let hint: String = chars[chars.len().saturating_sub(4)..].iter().collect();
            Some((provider.id.clone(), hint))
        })
        .collect()
}

/// Moves keys an older version kept in the settings file into Credential
/// Manager and blanks them in the file. Runs once per start; a key that can't
/// be moved stays where it was and is tried again next time.
pub fn move_keys_out_of_settings(app: &AppHandle) {
    let mut settings = settings::get_settings(app);
    let mut moved = 0;
    let ids: Vec<String> = settings
        .post_process_api_keys
        .iter()
        .filter(|(_, key)| !key.trim().is_empty())
        .map(|(id, _)| id.clone())
        .collect();
    for id in ids {
        let key = settings.post_process_api_keys[&id].trim().to_string();
        match vault::write(&target(&id), &key) {
            Ok(()) => {
                settings.post_process_api_keys.insert(id, String::new());
                moved += 1;
            }
            Err(e) => warn!("Couldn't move the {id} key into Credential Manager: {e}"),
        }
    }
    if moved > 0 {
        settings::write_settings(app, settings);
        info!("Moved {moved} API key(s) from the settings file into Credential Manager");
    }
}
