//! App data directory (P1-4): Local app data (`app_local_data_dir`), plus a one-time,
//! user-confirmed copy of the data an earlier build kept in Roaming (`app_data_dir`).
//!
//! The legacy directory is only ever read: nothing under it is created, written, moved or deleted
//! (its lock file is opened without `create`). Everything written goes into the new directory,
//! and only entries this module put there itself are ever replaced or removed.

use std::fs::{self, File, TryLockError};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use tauri::Manager;

use crate::bootstrap::{DB_FILE_NAME, WORKTREES_DIR};
use crate::commands::IpcError;

/// The user's choice, in the new directory; once it exists the prompt never returns.
pub const LEGACY_MARKER: &str = "legacy-data.json";
/// AgentDock's own staging directory inside the new directory.
const STAGING_DIR: &str = ".legacy-import";
/// Top-level names a copy renamed into the new directory (so a retry or "start empty" can remove
/// them). A name is added only after its target place was found free, and before the rename.
const IMPORT_LIST: &str = ".legacy-import.json";
/// Not copied: the single-instance lock, git hook stubs rebuilt on demand, unused worktree root.
const NOT_COPIED: [&str; 3] = [LOCK_FILE, "git-empty-hooks", WORKTREES_DIR];
/// The store's single-instance lock (`agentdock-store` `open.rs` `take_lock`).
const LOCK_FILE: &str = "agentdock.sqlite3.lock";
/// Temp files of [`write_atomic`] an interrupted write may leave behind.
const TMP_LIST: &str = ".legacy-import.json.tmp";
const TMP_MARKER: &str = "legacy-data.json.tmp";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DataDirs {
    pub data_dir: PathBuf,
    /// `None` when equal to `data_dir` (Linux, macOS) or when one contains the other.
    pub legacy_dir: Option<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LegacyState {
    None,
    Pending { legacy_dir: PathBuf },
}

#[derive(Debug, thiserror::Error)]
pub enum LegacyDataError {
    #[error("there is no old data to copy")]
    NothingToCopy,
    #[error("the new folder already has a database")]
    TargetHasDatabase,
    #[error("an older AgentDock is still using the old folder")]
    LegacyInUse,
    /// The `io::ErrorKind` name only, never a path or file content.
    #[error("copying failed: {0}")]
    Io(String),
    /// The database is already in place; only saving the choice failed (retrying finishes it).
    #[error("the data was copied but the choice could not be saved: {0}")]
    MarkerFailed(String),
    #[error("the choice was already made")]
    AlreadyDecided,
}

impl LegacyDataError {
    /// Stable IPC code; `tests/fixtures/ipc/startup_states.json` lists every one.
    pub fn code(&self) -> &'static str {
        match self {
            LegacyDataError::NothingToCopy => "nothing_to_copy",
            LegacyDataError::TargetHasDatabase => "target_has_database",
            LegacyDataError::LegacyInUse => "legacy_in_use",
            LegacyDataError::Io(_) => "copy_failed",
            LegacyDataError::MarkerFailed(_) => "marker_failed",
            LegacyDataError::AlreadyDecided => "already_decided",
        }
    }
}

impl From<io::Error> for LegacyDataError {
    fn from(e: io::Error) -> Self {
        LegacyDataError::Io(format!("{:?}", e.kind()))
    }
}

/// The only place that decides the app data directory.
pub fn resolve_data_dirs(app: &tauri::AppHandle) -> Result<DataDirs, IpcError> {
    let local = app.path().app_local_data_dir().map_err(|_| IpcError {
        code: "app_data_unavailable".to_string(),
        message: "the app data directory could not be resolved".to_string(),
    })?;
    Ok(dirs_from(local, app.path().app_data_dir().ok()))
}

/// `legacy` is kept only when neither directory is the other or inside it, compared after
/// canonicalizing the existing prefix of both (case-insensitively on Windows, CONVENTIONS §7).
/// Nested directories would make the copy read its own output.
pub fn dirs_from(data_dir: PathBuf, legacy: Option<PathBuf>) -> DataDirs {
    let new = comparable(&data_dir);
    let legacy_dir = legacy.filter(|l| {
        let old = comparable(l);
        !old.starts_with(&new) && !new.starts_with(&old)
    });
    DataDirs {
        data_dir,
        legacy_dir,
    }
}

fn comparable(path: &Path) -> PathBuf {
    let mut rest = Vec::new();
    let mut cur = path;
    let base = loop {
        if let Ok(c) = fs::canonicalize(cur) {
            break c;
        }
        match (cur.parent(), cur.file_name()) {
            (Some(parent), Some(name)) => {
                rest.push(name.to_os_string());
                cur = parent;
            }
            _ => break cur.to_path_buf(),
        }
    };
    let full = rest.iter().rev().fold(base, |acc, n| acc.join(n));
    if cfg!(windows) {
        PathBuf::from(full.to_string_lossy().to_lowercase())
    } else {
        full
    }
}

/// Whether `dir` has a database file of its own (a symlink does not count: it is never copied).
pub fn has_database(dir: &Path) -> bool {
    fs::symlink_metadata(dir.join(DB_FILE_NAME)).is_ok_and(|m| m.is_file())
}

/// Pure over the file system state; never writes. Leftovers of an interrupted copy also keep the
/// prompt, so its cleanup exit stays reachable even if the old folder was deleted meanwhile.
pub fn legacy_state(dirs: &DataDirs) -> LegacyState {
    let Some(legacy) = &dirs.legacy_dir else {
        return LegacyState::None;
    };
    let data = &dirs.data_dir;
    if data.join(DB_FILE_NAME).exists() || data.join(LEGACY_MARKER).exists() {
        return LegacyState::None;
    }
    let leftovers = data.join(IMPORT_LIST).exists() || data.join(STAGING_DIR).exists();
    if has_database(legacy) || leftovers {
        LegacyState::Pending {
            legacy_dir: legacy.clone(),
        }
    } else {
        LegacyState::None
    }
}

/// Copies into `<data_dir>/.legacy-import/`, then renames each top-level entry into place, the
/// database files last, then writes the `copied` marker. Holds the legacy store's lock for the
/// whole copy. Skips `worktrees`, `git-empty-hooks`, the lock and symlinks. Reads the legacy dir only.
pub fn copy_legacy(dirs: &DataDirs) -> Result<(), LegacyDataError> {
    copy_legacy_with(dirs, &mut |_| Ok(()))
}

/// [`copy_legacy`] with `before` called before each rename into place (entry name) and before the
/// marker is written ([`LEGACY_MARKER`]); an error from it aborts there (fault injection in tests).
#[doc(hidden)]
pub fn copy_legacy_with(
    dirs: &DataDirs,
    before: &mut dyn FnMut(&str) -> io::Result<()>,
) -> Result<(), LegacyDataError> {
    let legacy = dirs
        .legacy_dir
        .as_ref()
        .ok_or(LegacyDataError::NothingToCopy)?;
    let data = &dirs.data_dir;
    if data.join(LEGACY_MARKER).exists() {
        return Err(LegacyDataError::AlreadyDecided);
    }
    if data.join(DB_FILE_NAME).exists() {
        // Review r4 #23: our own copy already renamed the database (only the marker is missing).
        if read_list(data).iter().any(|n| n == DB_FILE_NAME) {
            return finish(data, legacy, before);
        }
        return Err(LegacyDataError::TargetHasDatabase);
    }
    if !has_database(legacy) {
        return Err(LegacyDataError::NothingToCopy);
    }
    let _lock = lock_legacy(legacy)?;
    // A retry starts from scratch (§5 step 4): what an earlier run renamed into place goes first,
    // so nothing of it (a stale `-wal` above all) can outlive this run.
    remove_listed(data, |_| true)?;
    remove_path(&data.join(IMPORT_LIST))?;
    let staging = data.join(STAGING_DIR);
    remove_path(&staging)?;
    fs::create_dir_all(&staging)?;
    let mut names = Vec::new();
    for entry in fs::read_dir(legacy)? {
        let entry = entry?;
        let Ok(name) = entry.file_name().into_string() else {
            eprintln!("agentdock: legacy copy skipped an entry with a non-UTF-8 name");
            continue;
        };
        if !NOT_COPIED.contains(&name.as_str()) && copy_entry(&entry.path(), &staging.join(&name))?
        {
            names.push(name);
        }
    }
    if !names.iter().any(|n| n == DB_FILE_NAME) {
        return Err(LegacyDataError::NothingToCopy);
    }
    names.sort_by_key(|n| (rename_rank(n), n.clone()));
    let mut list: Vec<String> = Vec::new();
    for name in &names {
        before(name)?;
        // Only a free place is taken (review r1 B1): the name is listed once nothing of the user's
        // is there, and before the rename, so a retry or "start empty" removes only our own copy.
        clear_target(&data.join(name))?;
        list.push(name.clone());
        write_atomic(
            &data.join(IMPORT_LIST),
            &serde_json::to_vec(&list).map_err(io::Error::from)?,
        )?;
        fs::rename(staging.join(name), data.join(name))?;
    }
    finish(data, legacy, before)
}

/// The database goes last (its `-wal`/`-shm` just before), so an interrupted copy has no database.
fn rename_rank(name: &str) -> u8 {
    match name.strip_prefix(DB_FILE_NAME) {
        Some("-wal") => 1,
        Some("-shm") => 2,
        Some("") => 3,
        _ => 0,
    }
}

/// The database is in place. Once the marker is written the copy is done; the cleanup after it
/// is best effort (a leftover list or staging dir is harmless once the marker exists).
fn finish(
    data: &Path,
    legacy: &Path,
    before: &mut dyn FnMut(&str) -> io::Result<()>,
) -> Result<(), LegacyDataError> {
    before(LEGACY_MARKER)
        .and_then(|()| write_marker(data, Decision::Copied, Some(legacy)))
        .map_err(|e| LegacyDataError::MarkerFailed(format!("{:?}", e.kind())))?;
    for leftover in [IMPORT_LIST, STAGING_DIR, TMP_LIST, TMP_MARKER] {
        if remove_path(&data.join(leftover)).is_err() {
            eprintln!("agentdock: could not remove {leftover} after the legacy copy");
        }
    }
    Ok(())
}

/// "Start with empty data": removes the staging dir and every entry listed in the import list
/// (what an interrupted or failed copy renamed into place), then the list, then writes the
/// `skipped` marker. Touches nothing it did not copy itself; never the legacy dir. A database
/// that is in place is kept with its `-wal`/`-shm` (review r1: never delete a database in place).
pub fn skip_legacy(dirs: &DataDirs) -> Result<(), LegacyDataError> {
    let data = &dirs.data_dir;
    if data.join(LEGACY_MARKER).exists() {
        return Err(LegacyDataError::AlreadyDecided);
    }
    remove_path(&data.join(STAGING_DIR))?;
    let keep_db = data.join(DB_FILE_NAME).exists();
    remove_listed(data, |name| !(keep_db && name.starts_with(DB_FILE_NAME)))?;
    remove_path(&data.join(IMPORT_LIST))?;
    write_marker(data, Decision::Skipped, dirs.legacy_dir.as_deref())?;
    for tmp in [TMP_LIST, TMP_MARKER] {
        let _ = remove_path(&data.join(tmp));
    }
    Ok(())
}

/// Removes the listed entries `which` selects; a name that is not a plain file name is ignored.
fn remove_listed(data: &Path, which: impl Fn(&str) -> bool) -> io::Result<()> {
    for name in read_list(data) {
        if !is_plain_name(&name) {
            eprintln!("agentdock: ignored a non-plain name in {IMPORT_LIST}");
        } else if which(&name) {
            remove_path(&data.join(&name))?;
        }
    }
    Ok(())
}

/// The legacy store's lock, opened read-only without `create`. A missing file means no lock-taking
/// AgentDock ever opened that store, so nothing can hold it.
fn lock_legacy(legacy: &Path) -> Result<Option<File>, LegacyDataError> {
    let file = match File::open(legacy.join(LOCK_FILE)) {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(TryLockError::WouldBlock) => Err(LegacyDataError::LegacyInUse),
        Err(TryLockError::Error(e)) => Err(e.into()),
    }
}

/// Copies a file byte for byte (flushed to disk) or a directory recursively; a symlink (or
/// junction) is not followed and not copied (`false`).
fn copy_entry(src: &Path, dst: &Path) -> io::Result<bool> {
    let meta = fs::symlink_metadata(src)?;
    if meta.file_type().is_symlink() {
        eprintln!("agentdock: legacy copy skipped a link: {}", src.display());
        return Ok(false);
    }
    if meta.is_dir() {
        fs::create_dir(dst)?;
        for entry in fs::read_dir(src)? {
            let entry = entry?;
            copy_entry(&entry.path(), &dst.join(entry.file_name()))?;
        }
    } else {
        let mut to = File::create(dst)?;
        io::copy(&mut File::open(src)?, &mut to)?;
        to.sync_all()?;
    }
    Ok(true)
}

/// Makes room for a staged entry without touching anything of the user's: only an empty directory
/// (for example `artifacts` from a failed start) is removed, anything else is refused.
fn clear_target(target: &Path) -> io::Result<()> {
    match fs::symlink_metadata(target) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
        Ok(m) if m.is_dir() => fs::remove_dir(target),
        Ok(_) => Err(io::ErrorKind::AlreadyExists.into()),
    }
}

fn remove_path(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
        Ok(m) if m.is_dir() => fs::remove_dir_all(path),
        Ok(_) => fs::remove_file(path),
    }
}

fn is_plain_name(name: &str) -> bool {
    let mut parts = Path::new(name).components();
    matches!(
        (parts.next(), parts.next()),
        (Some(std::path::Component::Normal(_)), None)
    )
}

fn read_list(data: &Path) -> Vec<String> {
    fs::read(data.join(IMPORT_LIST))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Decision {
    Copied,
    Skipped,
}

// not IPC: the on-disk format of `legacy-data.json`.
#[derive(Debug, Serialize, Deserialize)]
struct Marker {
    decision: Decision,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    legacy_dir: Option<String>,
    decided_at: String,
    /// Set once the next start has shown where the old folder is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    notice_shown: Option<bool>,
}

fn write_marker(data: &Path, decision: Decision, legacy: Option<&Path>) -> io::Result<()> {
    let marker = Marker {
        decision,
        legacy_dir: legacy.map(|p| p.display().to_string()),
        decided_at: agentdock_core::time::Timestamp::now().to_rfc3339_millis(),
        notice_shown: None,
    };
    write_atomic(
        &data.join(LEGACY_MARKER),
        &serde_json::to_vec_pretty(&marker)?,
    )
}

/// After a `copied` decision, the old folder to name once on the next start; marks it shown.
pub fn take_copied_notice(data: &Path) -> Option<String> {
    let path = data.join(LEGACY_MARKER);
    let mut marker: Marker = serde_json::from_slice(&fs::read(&path).ok()?).ok()?;
    if marker.decision != Decision::Copied || marker.notice_shown == Some(true) {
        return None;
    }
    marker.notice_shown = Some(true);
    // Best effort: if this write fails the line is shown again next time.
    if let Ok(bytes) = serde_json::to_vec_pretty(&marker) {
        let _ = write_atomic(&path, &bytes);
    }
    marker.legacy_dir
}

fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("json.tmp");
    let mut file = File::create(&tmp)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    drop(file);
    fs::rename(&tmp, path)
}
