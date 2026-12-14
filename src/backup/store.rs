//! Common profile files, password and cookie records for both native engines.
use super::{self as backup, BackupPassword, CookieRecord, Entry, Summary};
use crate::passwords::PasswordStore;
use std::path::Path;

pub(crate) fn now_secs() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// The largest backup file read for a restore.
pub(crate) fn read_backup_file(path: &Path) -> Result<Vec<u8>, String> {
    use std::io::Read;
    let file = std::fs::File::open(path).map_err(|error| format!("The backup could not be opened: {error}."))?;
    let meta = file.metadata().map_err(|error| format!("The backup could not be read: {error}."))?;
    if !meta.is_file() || meta.len() > backup::MAX_FILE_BYTES as u64 {
        return Err(backup::BackupError::TooLarge.to_string());
    }
    let mut bytes = Vec::with_capacity(meta.len() as usize);
    file.take(backup::MAX_FILE_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| format!("The backup could not be read: {error}."))?;
    Ok(bytes)
}

/// After the cookies: merges the passwords and stages the files for the restart.
pub(crate) fn restore_rest(root: &Path, entries: &[Entry], cookies_set: usize) -> Result<Summary, String> {
    let mut summary = Summary { cookies: Some(cookies_set), ..Summary::default() };
    // Passwords: only logins the vault does not have yet are added; nothing is overwritten.
    if let Some(csv) = entries.iter().find(|e| e.name == backup::PASSWORDS_ENTRY) {
        summary.passwords = PasswordStore::open_default()
            .and_then(|mut store| {
                let plan = store.preview_csv(&csv.data)?;
                store.commit(plan)
            })
            .map_err(|error| format!("The saved passwords could not be restored: {error}"))?;
    }
    summary.files = backup::stage_restore(root, entries, now_secs())
        .map_err(|error| format!("The restore could not be prepared: {error}"))?;
    Ok(summary)
}

/// Gathers the profile's files and passwords, adds `cookies`, seals and writes the file.
pub(crate) fn write_backup(
    root: &Path,
    path: &Path,
    password: &BackupPassword,
    cookies: Vec<CookieRecord>,
) -> Result<Summary, String> {
    let mut entries = backup::collect_files(root).map_err(|error| error.to_string())?;
    let mut summary = Summary { files: entries.len(), ..Summary::default() };
    match PasswordStore::open_default() {
        Ok(store) => {
            summary.passwords = store.list().len();
            if summary.passwords > 0 {
                let csv = store.export_csv();
                entries.push(Entry::new(backup::PASSWORDS_ENTRY, csv.as_bytes().to_vec()));
            }
        }
        Err(crate::passwords::PasswordError::Disabled) => {}
        Err(error) => return Err(format!("The saved passwords could not be read: {error}")),
    }
    summary.cookies = Some(cookies.len());
    entries.push(Entry::new(backup::COOKIES_ENTRY, backup::encode_cookies(&cookies).to_vec()));
    let file = backup::seal(password.as_str(), &entries).map_err(|error| error.to_string())?;
    crate::productivity::atomic_write(path, &file).map_err(|error| format!("The backup could not be saved: {error}."))?;
    Ok(summary)
}
