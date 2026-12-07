//! Markdown bodies in the user's Documents folder; metadata stays in the sealed store.
use std::io::Write;
use std::path::PathBuf;
use super::{unavailable, NoteError, Storage, BODY_MAX};

pub(super) fn directory(storage: &Storage) -> Result<PathBuf, NoteError> {
    let path = storage.documents_dir().join(super::FOLDER);
    std::fs::create_dir_all(&path).map_err(unavailable)?;
    let meta = std::fs::symlink_metadata(&path).map_err(unavailable)?;
    if !meta.is_dir() || meta.file_type().is_symlink() {
        return Err(NoteError::Unavailable("the memo directory must be a directory, not a symbolic link".into()));
    }
    Ok(path)
}

pub(super) fn path(storage: &Storage, id: &str) -> Result<PathBuf, NoteError> {
    validate_id(id)?;
    let name = super::metadata(storage, id)?.and_then(|m| m.file_name).unwrap_or_else(|| format!("{id}.md"));
    named_path(storage, &name)
}

fn validate_id(id: &str) -> Result<(), NoteError> {
    if id.is_empty() || id.len() > 64 || !id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-') {
        return Err(NoteError::Invalid("invalid note id".into()));
    }
    Ok(())
}

fn named_path(storage: &Storage, name: &str) -> Result<PathBuf, NoteError> {
    if name.is_empty() || name.len() > 240 || !name.ends_with(".md") || name.chars().any(|c| c.is_control() || "/\\:*?\"<>|".contains(c)) {
        return Err(NoteError::Invalid("invalid Markdown filename".into()));
    }
    Ok(directory(storage)?.join(name))
}

/// Leave room for the creation timestamp, a collision suffix and the Markdown extension even
/// when the title uses multi-byte characters. The prefix also avoids Windows reserved bare names.
fn title_prefix(title: &str) -> String {
    let safe: String = title.chars().map(|c| if c.is_control() || "/\\:*?\"<>|".contains(c) { '_' } else { c }).collect();
    let mut short = String::new();
    for c in safe.trim().trim_end_matches(['.', ' ']).chars() {
        if short.len() + c.len_utf8() > 160 { break; }
        short.push(c);
    }
    let short = short.trim().trim_end_matches(['.', ' ']);
    if short.is_empty() { "Memo".into() } else { short.into() }
}

fn timestamp(created_at: u64) -> String {
    use chrono::TimeZone;
    chrono::Local.timestamp_millis_opt(created_at.min(i64::MAX as u64) as i64).single()
        .map(|time| time.format("%Y%m%d_%H%M%S").to_string())
        .unwrap_or_else(|| "19700101_000000".into())
}

fn name_key(name: &str) -> String {
    use unicode_normalization::UnicodeNormalization;
    name.nfc().flat_map(char::to_lowercase).collect()
}

/// Reserve distinct names even for notes whose body is missing: another note must never adopt a
/// filename still tracked by their metadata.
fn available_name(storage: &Storage, id: &str, title: &str, created_at: u64, source: Option<&std::path::Path>) -> Result<String, NoteError> {
    let reserved: std::collections::HashSet<String> = super::reserved_names(storage, id)?.iter().map(|name| name_key(name)).collect();
    let stem = format!("{}_{}", title_prefix(title), timestamp(created_at));
    for suffix in 0_u64.. {
        let name = if suffix == 0 { format!("{stem}.md") } else { format!("{stem}_{}.md", suffix + 1) };
        if reserved.contains(&name_key(&name)) { continue; }
        let target = named_path(storage, &name)?;
        match std::fs::symlink_metadata(&target) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(name),
            Err(e) => return Err(unavailable(e)),
            Ok(_) if source.is_some_and(|old| same_file(old, &target)) && std::fs::read_dir(directory(storage)?).map_err(unavailable)?
                .filter_map(Result::ok).any(|entry| entry.file_name() == std::ffi::OsStr::new(&name)) => return Ok(name),
            Ok(_) => {},
        }
    }
    unreachable!("the filesystem cannot hold every u64 suffix")
}

fn same_file(a: &std::path::Path, b: &std::path::Path) -> bool {
    let (Ok(a_meta), Ok(b_meta)) = (std::fs::symlink_metadata(a), std::fs::symlink_metadata(b)) else { return false; };
    if !a_meta.is_file() || !b_meta.is_file() || a_meta.file_type().is_symlink() || b_meta.file_type().is_symlink() { return false; }
    same_file::is_same_file(a, b).unwrap_or(false)
}

/// Publish the existing inode under the requested title, never overwriting a collision. Keep the
/// original until the caller commits its metadata, including if an earlier attempt was interrupted.
pub(super) fn link_for_title(storage: &Storage, id: &str, title: &str, created_at: u64) -> Result<Option<String>, NoteError> {
    if read(storage, id)?.is_none() { return Ok(None); }
    let source = path(storage, id)?;
    loop {
        let name = available_name(storage, id, title, created_at, Some(&source))?;
        let target = named_path(storage, &name)?;
        if same_file(&source, &target) { sync(storage)?; return Ok(Some(name)); }
        match std::fs::hard_link(&source, &target) {
            Ok(()) => { sync(storage)?; return Ok(Some(name)); },
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(unavailable(e)),
        }
    }
}

/// Called only after the filename's DB commit. An editor may have replaced the old path since
/// publication; keep it if it no longer names the same file so its newer text is never removed.
pub(super) fn cleanup_link(storage: &Storage, old: &std::path::Path, name: &str) -> Result<(), NoteError> {
    let target = named_path(storage, name)?;
    // Case/normalization aliases may be a single directory entry on macOS or Windows. Never
    // unlink that entry merely because the two path strings differ.
    let old_name = old.file_name().and_then(|name| name.to_str()).unwrap_or_default();
    if old != target && name_key(old_name) != name_key(name) && same_file(old, &target) {
        std::fs::remove_file(old).map_err(unavailable)?;
        sync(storage)?;
    }
    Ok(())
}

pub(super) fn create_for_title(storage: &Storage, id: &str, title: &str, created_at: u64, body: &str) -> Result<String, NoteError> {
    loop {
        let name = available_name(storage, id, title, created_at, None)?;
        match write_named(storage, &name, body, true) {
            Ok(()) => return Ok(name),
            Err(NoteError::FileExists) => continue,
            Err(error) => return Err(error),
        }
    }
}

pub(super) fn read(storage: &Storage, id: &str) -> Result<Option<String>, NoteError> {
    let path = path(storage, id)?;
    let meta = match std::fs::symlink_metadata(&path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(unavailable(e)),
    };
    if !meta.is_file() || meta.file_type().is_symlink() || meta.len() > (BODY_MAX * 4) as u64 {
        return Err(NoteError::Unavailable("the memo file is not a regular Markdown file or is too large".into()));
    }
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(unavailable(e)),
    }
}

/// Write all bytes before publishing the file. `create` is atomic and never replaces a file that
/// another program restored or that an interrupted migration already created.
pub(super) fn write(storage: &Storage, id: &str, body: &str, create: bool) -> Result<(), NoteError> {
    let destination = path(storage, id)?;
    let name = destination.file_name().and_then(|n| n.to_str()).ok_or_else(|| NoteError::Invalid("invalid filename".into()))?;
    write_named(storage, name, body, create)
}

fn write_named(storage: &Storage, name: &str, body: &str, create: bool) -> Result<(), NoteError> {
    let destination = named_path(storage, name)?;
    if !create && !destination.try_exists().map_err(unavailable)? { return Err(NoteError::FileMissing); }
    let temp = destination.with_extension(format!("{}.tmp", uuid::Uuid::new_v4()));
    let result = (|| {
        let mut file = std::fs::OpenOptions::new().write(true).create_new(true).open(&temp).map_err(unavailable)?;
        file.write_all(body.as_bytes()).map_err(unavailable)?;
        file.sync_all().map_err(unavailable)?;
        if create {
            std::fs::hard_link(&temp, &destination).map_err(|e| {
                if e.kind() == std::io::ErrorKind::AlreadyExists { NoteError::FileExists } else { unavailable(e) }
            })?;
        } else {
            // Recheck after writing: an absent body is never silently replaced by a draft.
            if !destination.try_exists().map_err(unavailable)? { return Err(NoteError::FileMissing); }
            std::fs::rename(&temp, &destination).map_err(unavailable)?;
        }
        sync(storage)?;
        Ok(())
    })();
    let _ = std::fs::remove_file(temp);
    result
}

pub(super) fn remove(storage: &Storage, id: &str) -> Result<(), NoteError> {
    match std::fs::remove_file(path(storage, id)?) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(unavailable(e)),
    }
}

/// Sync both the memo entry and its parent before removing the last legacy DB copy. Repeated for
/// an already matching file so a failed sync remains retryable without skipping the durability step.
pub(super) fn sync(storage: &Storage) -> Result<(), NoteError> {
    #[cfg(unix)]
    {
        std::fs::File::open(directory(storage)?).and_then(|d| d.sync_all()).map_err(unavailable)?;
        std::fs::File::open(storage.documents_dir()).and_then(|d| d.sync_all()).map_err(unavailable)?;
    }
    // Opening directories with File::open is unsupported on Windows. File contents are synced in
    // write(); its native publication operations remain available there.
    #[cfg(not(unix))]
    let _ = storage;
    Ok(())
}

pub(super) fn remove_named(storage: &Storage, name: &str) -> Result<(), NoteError> {
    std::fs::remove_file(named_path(storage, name)?).map_err(unavailable)
}
