//! App data directory (P1-4): Local app data (`app_local_data_dir`), plus a one-time,
//! user-confirmed copy of the data an earlier build kept in Roaming (`app_data_dir`).
//!
//! The legacy directory is only ever read: nothing under it is created, written, moved or deleted
//! (its lock file is opened without `create`). Everything written goes into the new directory,
//! and only entries this module put there itself are ever replaced or removed.

use std::fs::{self, File, OpenOptions, TryLockError};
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
/// An empty file in the new directory; every decision holds its lock throughout, so two AgentDock
/// processes never decide at the same time (review r2). It is kept afterwards.
const DECISION_LOCK: &str = ".legacy-import.lock";
/// The store's single-instance lock (`agentdock-store` `open.rs` `take_lock`).
const LOCK_FILE: &str = "agentdock.sqlite3.lock";
/// Temp files of [`write_atomic`] an interrupted write may leave behind.
const TMP_LIST: &str = ".legacy-import.json.tmp";
const TMP_MARKER: &str = "legacy-data.json.tmp";
/// An empty file written once the copy's own database was renamed into place (review r3 #7/#16):
/// the list names the database before that rename, so the list alone cannot tell it happened.
const DB_PLACED: &str = ".legacy-import.db-placed";
/// Never copied, and never removed through the import list: the single-instance lock, git hook
/// stubs rebuilt on demand, the unused worktree root, and this module's own control files.
const NOT_COPIED: [&str; 10] = [
    LOCK_FILE,
    "git-empty-hooks",
    WORKTREES_DIR,
    LEGACY_MARKER,
    STAGING_DIR,
    IMPORT_LIST,
    DECISION_LOCK,
    TMP_LIST,
    TMP_MARKER,
    DB_PLACED,
];
/// Windows device names, reserved with any extension (`con.txt`); `COM`/`LPT` take a digit.
const DEVICE_NAMES: [&str; 6] = ["CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$"];
/// Files SQLite pairs with the database; one the copy did not bring must not meet the copied one.
const DB_COMPANIONS: [&str; 3] = ["-wal", "-shm", "-journal"];
/// Added to a listed companion set aside next to a kept database (see `set_aside`).
const SET_ASIDE: &str = ".agentdock-skipped";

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
    /// The database is already in place; only saving the choice failed (retrying or the next
    /// start finishes it, unless [`DB_PLACED`] was what failed: the next start then uses the
    /// database without a marker, and a retry reports `TargetHasDatabase`).
    #[error("the data was copied but the choice could not be saved: {0}")]
    MarkerFailed(String),
    #[error("the choice was already made")]
    AlreadyDecided,
    #[error("another AgentDock window is applying a choice")]
    InProgress,
    /// The message is only the top-level name in the way (a plain file name, never a path); the
    /// frontend shows it.
    #[error("{0}")]
    TargetNotEmpty(String),
    /// The `io::ErrorKind` name only.
    #[error("starting with empty data failed: {0}")]
    SkipFailed(String),
}

impl LegacyDataError {
    /// One value of every variant, in the order of `tests/fixtures/ipc/startup_states.json`.
    /// A new variant goes here, into that fixture, and into `error_position` in `state.rs` (whose
    /// exhaustive match only catches the last; the length here must grow by hand).
    #[doc(hidden)]
    pub const ALL: [LegacyDataError; 9] = [
        LegacyDataError::NothingToCopy,
        LegacyDataError::TargetHasDatabase,
        LegacyDataError::LegacyInUse,
        LegacyDataError::Io(String::new()),
        LegacyDataError::MarkerFailed(String::new()),
        LegacyDataError::AlreadyDecided,
        LegacyDataError::InProgress,
        LegacyDataError::TargetNotEmpty(String::new()),
        LegacyDataError::SkipFailed(String::new()),
    ];

    /// Stable IPC code; `tests/fixtures/ipc/startup_states.json` lists every one.
    pub fn code(&self) -> &'static str {
        match self {
            LegacyDataError::NothingToCopy => "nothing_to_copy",
            LegacyDataError::TargetHasDatabase => "target_has_database",
            LegacyDataError::LegacyInUse => "legacy_in_use",
            LegacyDataError::Io(_) => "copy_failed",
            LegacyDataError::MarkerFailed(_) => "marker_failed",
            LegacyDataError::AlreadyDecided => "already_decided",
            LegacyDataError::InProgress => "in_progress",
            LegacyDataError::TargetNotEmpty(_) => "target_not_empty",
            LegacyDataError::SkipFailed(_) => "skip_failed",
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
/// database files last, then writes the `copied` marker. Holds the decision lock and the legacy
/// store's lock for the whole copy. Skips [`NOT_COPIED`] and symlinks. Reads the legacy dir only.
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
    let _decision = lock_decision(data)?;
    if data.join(LEGACY_MARKER).exists() {
        return Err(LegacyDataError::AlreadyDecided);
    }
    if data.join(DB_FILE_NAME).exists() {
        // Review r4 #23: our own copy already renamed the database (only the marker is missing).
        if copied_database_in_place(data) {
            return finish(data, Some(legacy.as_path()), before);
        }
        return Err(LegacyDataError::TargetHasDatabase);
    }
    if !has_database(legacy) {
        return Err(LegacyDataError::NothingToCopy);
    }
    let _lock = lock_legacy(legacy)?;
    // A retry starts from scratch (§5 step 4): what an earlier run renamed into place goes first,
    // so nothing of it (a stale `-wal` above all) can outlive this run.
    remove_path(&data.join(DB_PLACED))?;
    remove_listed(data, false, &mut |_| Ok(()))?;
    remove_path(&data.join(IMPORT_LIST))?;
    for suffix in DB_COMPANIONS {
        let name = format!("{DB_FILE_NAME}{suffix}");
        if fs::symlink_metadata(data.join(&name)).is_ok() {
            return Err(LegacyDataError::TargetNotEmpty(name));
        }
    }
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
        if is_plain_name(&name) && copy_entry(&entry.path(), &staging.join(&name))? {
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
        clear_target(&data.join(name)).map_err(|e| match e.kind() {
            io::ErrorKind::AlreadyExists => LegacyDataError::TargetNotEmpty(name.clone()),
            _ => e.into(),
        })?;
        list.push(name.clone());
        write_atomic(
            &data.join(IMPORT_LIST),
            &serde_json::to_vec(&list).map_err(io::Error::from)?,
        )?;
        fs::rename(staging.join(name), data.join(name))?;
        if name == DB_FILE_NAME {
            File::create(data.join(DB_PLACED))
                .and_then(|note| note.sync_all())
                .map_err(|e| LegacyDataError::MarkerFailed(format!("{:?}", e.kind())))?;
        }
    }
    finish(data, Some(legacy.as_path()), before)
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

/// The database in the new folder is the one a copy renamed there: the copy is complete except
/// for the marker.
fn copied_database_in_place(data: &Path) -> bool {
    data.join(DB_FILE_NAME).exists() && data.join(DB_PLACED).exists()
}

/// The database is in place. Once the marker is written the copy is done; the cleanup after it
/// is best effort (a leftover list or staging dir is harmless once the marker exists).
fn finish(
    data: &Path,
    legacy: Option<&Path>,
    before: &mut dyn FnMut(&str) -> io::Result<()>,
) -> Result<(), LegacyDataError> {
    before(LEGACY_MARKER)
        .and_then(|()| write_marker(data, Decision::Copied, legacy))
        .map_err(|e| LegacyDataError::MarkerFailed(format!("{:?}", e.kind())))?;
    for leftover in [IMPORT_LIST, STAGING_DIR, TMP_LIST, TMP_MARKER, DB_PLACED] {
        if remove_path(&data.join(leftover)).is_err() {
            eprintln!("agentdock: could not remove {leftover} after the legacy copy");
        }
    }
    Ok(())
}

/// Review r2 #4/#8: on start, a copy whose database is in place but whose marker was never
/// written (`marker_failed` and then closed, or a crash in between) is finished: the `copied`
/// marker is written and the list and staging dir are removed. `Ok(true)` when it did that.
pub fn finish_interrupted_copy(dirs: &DataDirs) -> Result<bool, LegacyDataError> {
    finish_interrupted_copy_with(dirs, &mut || {})
}

/// [`finish_interrupted_copy`] with `between` called after the first check, before the lock.
#[doc(hidden)]
pub fn finish_interrupted_copy_with(
    dirs: &DataDirs,
    between: &mut dyn FnMut(),
) -> Result<bool, LegacyDataError> {
    let data = &dirs.data_dir;
    if data.join(LEGACY_MARKER).exists() || !data.join(DB_PLACED).exists() {
        return Ok(false);
    }
    between();
    let _decision = lock_decision(data)?;
    if data.join(LEGACY_MARKER).exists() {
        return Ok(false);
    }
    // #174 review r1: the note outlived its database (removed by hand); a database a later start
    // creates, even with no old folder resolved, must not find it.
    if !data.join(DB_FILE_NAME).exists() {
        remove_path(&data.join(DB_PLACED))?;
        return Ok(false);
    }
    if !copied_database_in_place(data) {
        return Ok(false);
    }
    finish(data, dirs.legacy_dir.as_deref(), &mut |_| Ok(()))?;
    Ok(true)
}

/// "Start with empty data": removes the staging dir and every entry listed in the import list
/// (what an interrupted or failed copy renamed into place), then the list, then writes the
/// `skipped` marker. Touches nothing it did not copy itself; never the legacy dir. The list names
/// the database before its rename, so only [`DB_PLACED`] tells a database in place is the copy's:
/// then the copy is complete and this refuses (review r2 #5) instead of deleting the rest of it.
/// A database without it is not the copy's and is kept, even when listed (§5 `TargetHasDatabase`,
/// #174 review r1 B1); its listed `-wal`/`-shm`/`-journal` are set aside, not removed.
pub fn skip_legacy(dirs: &DataDirs) -> Result<(), LegacyDataError> {
    skip_legacy_with(dirs, &mut |_| Ok(()))
}

/// [`skip_legacy`] with `before` called with the new name before each set-aside rename (see
/// [`set_aside`]); an error from it aborts there (fault injection in tests).
#[doc(hidden)]
pub fn skip_legacy_with(
    dirs: &DataDirs,
    before: &mut dyn FnMut(&str) -> io::Result<()>,
) -> Result<(), LegacyDataError> {
    let data = &dirs.data_dir;
    let _decision = lock_decision(data).map_err(as_skip)?;
    if data.join(LEGACY_MARKER).exists() {
        return Err(LegacyDataError::AlreadyDecided);
    }
    if copied_database_in_place(data) {
        return Err(LegacyDataError::MarkerFailed(
            "the copy is already complete".to_string(),
        ));
    }
    let keep_database = fs::symlink_metadata(data.join(DB_FILE_NAME)).is_ok();
    let mut skip = || -> io::Result<()> {
        remove_path(&data.join(DB_PLACED))?;
        remove_path(&data.join(STAGING_DIR))?;
        remove_listed(data, keep_database, before)?;
        remove_path(&data.join(IMPORT_LIST))?;
        write_marker(data, Decision::Skipped, dirs.legacy_dir.as_deref())
    };
    skip().map_err(|e| as_skip(e.into()))?;
    for tmp in [TMP_LIST, TMP_MARKER] {
        let _ = remove_path(&data.join(tmp));
    }
    Ok(())
}

fn as_skip(e: LegacyDataError) -> LegacyDataError {
    match e {
        LegacyDataError::Io(kind) => LegacyDataError::SkipFailed(kind),
        other => other,
    }
}

/// Removes the listed entries; a name the copy would never list is ignored. When
/// `keep_database`, the database is left alone and its listed `-wal`/`-shm`/`-journal` are set
/// aside (#174 review r1): deleting them could lose the kept database's own data, leaving them
/// would let SQLite apply them to it.
fn remove_listed(
    data: &Path,
    keep_database: bool,
    before: &mut dyn FnMut(&str) -> io::Result<()>,
) -> io::Result<()> {
    for name in read_list(data) {
        let companion = DB_COMPANIONS
            .iter()
            .any(|s| name.eq_ignore_ascii_case(&format!("{DB_FILE_NAME}{s}")));
        if !is_plain_name(&name) {
            eprintln!("agentdock: ignored a name in {IMPORT_LIST} the copy never lists");
        } else if keep_database && companion {
            set_aside(data, &name, before)?;
        } else if !(keep_database && name.eq_ignore_ascii_case(DB_FILE_NAME)) {
            remove_path(&data.join(&name))?;
        }
    }
    Ok(())
}

/// Renames `name` to the first free `<name>.agentdock-skipped[-N]`, a name SQLite never reads;
/// a taken name is never overwritten. `before` gets the new name first. A failed rename leaves
/// the file where it was and is returned; nothing is deleted.
fn set_aside(
    data: &Path,
    name: &str,
    before: &mut dyn FnMut(&str) -> io::Result<()>,
) -> io::Result<()> {
    let from = data.join(name);
    match fs::symlink_metadata(&from) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
        Ok(_) => {}
    }
    let mut n = 0u32;
    let target = loop {
        let candidate = match n {
            0 => format!("{name}{SET_ASIDE}"),
            _ => format!("{name}{SET_ASIDE}-{n}"),
        };
        match fs::symlink_metadata(data.join(&candidate)) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => break candidate,
            Err(e) => return Err(e),
            Ok(_) => n += 1,
        }
    };
    before(&target)?;
    fs::rename(&from, data.join(&target))
}

/// The decision lock in the new directory (created there if needed, never in the legacy dir).
/// Another process holding it → `InProgress`.
fn lock_decision(data: &Path) -> Result<File, LegacyDataError> {
    fs::create_dir_all(data)?;
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(data.join(DECISION_LOCK))?;
    match file.try_lock() {
        Ok(()) => Ok(file),
        Err(TryLockError::WouldBlock) => Err(LegacyDataError::InProgress),
        Err(TryLockError::Error(e)) => Err(e.into()),
    }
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

/// A single path component that names an entry of its own: Win32 turns a trailing `.` or space
/// away (`...`, `. ` would name the folder itself, review r2 #2), a `:` names a stream or drive,
/// a device name opens a device, and [`NOT_COPIED`] (in any case, as Windows compares) is never
/// the copy's.
fn is_plain_name(name: &str) -> bool {
    let mut parts = Path::new(name).components();
    let single = matches!(
        (parts.next(), parts.next()),
        (Some(std::path::Component::Normal(_)), None)
    );
    let stream_drive_or_device = cfg!(windows) && (name.contains(':') || is_device_name(name));
    single
        && !stream_drive_or_device
        && !name.ends_with(['.', ' '])
        && !NOT_COPIED.iter().any(|n| n.eq_ignore_ascii_case(name))
}

/// Review r3 #9: Win32 opens a device for these (`NUL`, `con.txt`, `COM1`, `aux .txt`), so
/// removing one through the list fails every time. `COM`/`LPT` also take `¹`, `²`, `³`, which
/// Win32 counts as digits.
fn is_device_name(name: &str) -> bool {
    let base = name.split('.').next().unwrap_or(name).trim_end_matches(' ');
    let numbered = match (base.get(..3), base.get(3..)) {
        (Some(prefix), Some(n)) => {
            let mut digit = n.chars();
            ["COM", "LPT"]
                .iter()
                .any(|p| p.eq_ignore_ascii_case(prefix))
                && matches!(
                    (digit.next(), digit.next()),
                    (Some(d), None) if d.is_ascii_digit() || matches!(d, '¹' | '²' | '³')
                )
        }
        _ => false,
    };
    numbered || DEVICE_NAMES.iter().any(|d| d.eq_ignore_ascii_case(base))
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

#[cfg(test)]
mod tests {
    use super::is_device_name;

    #[test]
    fn device_names_follow_win32() {
        for name in [
            "NUL",
            "con.txt",
            "con.a.b",
            "Com1",
            "COM0",
            "lpt0.x",
            "lpt9.log",
            "COM¹",
            "Com²",
            "lpt³.txt",
            "CONIN$",
            "conout$.x",
            "aux .txt",
        ] {
            assert!(is_device_name(name), "{name}");
        }
        for name in [
            "console.json",
            "COM10",
            "comx",
            "lpt",
            "COM¹0",
            "COM¹¹",
            "nul_",
            "x.con",
        ] {
            assert!(!is_device_name(name), "{name}");
        }
    }
}
