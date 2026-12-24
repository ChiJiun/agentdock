//! P6-4: reads and replaces one project's checks in `<app data>/checks.json`.
//!
//! The file decides which programs AgentDock runs, so a save writes only when the file is still
//! the one the caller read (SHA-256 of its bytes), loads cleanly, has no key AgentDock would drop
//! by rewriting it, and the whole new file passes [`CheckFile::validate`]. The write is a temp
//! file, `sync_all` and `rename`.

use std::io::Write;
use std::path::Path;
use std::sync::{Mutex, PoisonError};

use sha2::{Digest, Sha256};

use super::config::{strip_bom, CheckConfigError, CheckDef, CheckFile, MAX_CHECKS_PER_PROJECT};

/// Digest of a file that does not exist.
const ABSENT: &str = "absent";

/// Makes compare-and-write one step among the saves of this process (they also share one temp
/// file). It cannot stop an editor outside AgentDock that writes between the read and the rename.
static SAVE_LOCK: Mutex<()> = Mutex::new(());

/// Lowercase hex SHA-256 of the file bytes, or `"absent"`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct FileDigest(pub String);

#[derive(Debug, thiserror::Error)]
pub enum CheckEditError {
    #[error("checks.json changed on disk; reload it")]
    ChangedOnDisk,
    #[error("invalid check {index}: {reason}")]
    Invalid { index: usize, reason: &'static str },
    #[error("checks.json cannot be read: {0}")]
    Config(#[from] CheckConfigError),
    #[error("checks.json cannot be written")]
    Io,
    /// The key path only, never a value.
    #[error("checks.json has a field AgentDock does not know: {0}")]
    UnknownFields(String),
}

/// The project's checks and the digest of the bytes they were read from.
pub fn load_project_checks(
    path: &Path,
    project_id: &str,
) -> Result<(Vec<CheckDef>, FileDigest), CheckEditError> {
    let bytes = read(path)?;
    let file = parse(bytes.as_deref())?;
    Ok((
        file.for_project(project_id).to_vec(),
        digest_of(bytes.as_deref()),
    ))
}

/// Replaces the project's checks (an empty list removes its entry) and returns the digest of the
/// new file. Nothing is written on any error.
pub fn save_project_checks(
    path: &Path,
    project_id: &str,
    checks: Vec<CheckDef>,
    expected: &FileDigest,
) -> Result<FileDigest, CheckEditError> {
    let _guard = SAVE_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
    let bytes = read(path)?;
    if digest_of(bytes.as_deref()) != *expected {
        return Err(CheckEditError::ChangedOnDisk);
    }
    let mut file = parse(bytes.as_deref())?;
    if let Some(bytes) = &bytes {
        check_known_fields(bytes)?;
    }
    // These two are not `Invalid` in `validate`, which names the project instead of the entry.
    if checks.len() > MAX_CHECKS_PER_PROJECT {
        return Err(CheckEditError::Invalid {
            index: MAX_CHECKS_PER_PROJECT,
            reason: "at most 16 checks per project",
        });
    }
    let repeated = checks
        .iter()
        .enumerate()
        .find(|(i, def)| checks.iter().take(*i).any(|d| d.name == def.name))
        .map(|(index, _)| index);
    if checks.is_empty() {
        file.projects.remove(project_id);
    } else {
        file.projects.insert(project_id.to_string(), checks);
    }
    file.validate().map_err(|e| match (e, repeated) {
        (CheckConfigError::Invalid { index, reason }, _) => {
            CheckEditError::Invalid { index, reason }
        }
        (CheckConfigError::DuplicateName(_), Some(index)) => CheckEditError::Invalid {
            index,
            reason: "duplicate check name",
        },
        (other, _) => CheckEditError::Config(other),
    })?;
    let mut new_bytes = serde_json::to_vec_pretty(&file).map_err(|_| CheckEditError::Io)?;
    new_bytes.push(b'\n');
    write_atomic(path, &new_bytes).map_err(|_| CheckEditError::Io)?;
    Ok(digest_of(Some(&new_bytes)))
}

/// The file's bytes; `None` when it does not exist.
fn read(path: &Path) -> Result<Option<Vec<u8>>, CheckConfigError> {
    match std::fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(CheckConfigError::Io(e.kind())),
    }
}

/// The same parse and rules as [`CheckFile::load`].
fn parse(bytes: Option<&[u8]>) -> Result<CheckFile, CheckConfigError> {
    bytes.map_or_else(|| Ok(CheckFile::empty()), CheckFile::from_bytes)
}

fn digest_of(bytes: Option<&[u8]>) -> FileDigest {
    FileDigest(bytes.map_or_else(
        || ABSENT.to_string(),
        |b| {
            Sha256::digest(b)
                .iter()
                .map(|x| format!("{x:02x}"))
                .collect()
        },
    ))
}

/// Every object key at the file and check level must be a field of [`CheckFile`] / [`CheckDef`]:
/// serde ignores other keys, so rewriting the file would drop them. (The keys of `projects` are
/// project ids, already checked by `validate`.) A value that is not an object has no keys.
fn check_known_fields(bytes: &[u8]) -> Result<(), CheckEditError> {
    const FILE: [&str; 2] = ["version", "projects"];
    const CHECK: [&str; 7] = [
        "name",
        "program",
        "args",
        "cwd",
        "timeout_secs",
        "extra_env",
        "platforms",
    ];
    let json: serde_json::Value =
        serde_json::from_slice(strip_bom(bytes)).map_err(|_| CheckConfigError::Json)?;
    let Some(top) = json.as_object() else {
        return Ok(());
    };
    if let Some(key) = top.keys().find(|k| !FILE.contains(&k.as_str())) {
        return Err(CheckEditError::UnknownFields(shown_key(key)));
    }
    let projects = top.get("projects").and_then(serde_json::Value::as_object);
    for (project, checks) in projects.into_iter().flatten() {
        let checks = checks.as_array().into_iter().flatten();
        for (i, check) in checks.enumerate() {
            let keys = check.as_object().into_iter().flat_map(|c| c.keys());
            for key in keys {
                if !CHECK.contains(&key.as_str()) {
                    return Err(CheckEditError::UnknownFields(format!(
                        "projects.{project}[{i}].{}",
                        shown_key(key)
                    )));
                }
            }
        }
    }
    Ok(())
}

/// A key as shown in the error: escaped and cut (it may be anything).
fn shown_key(key: &str) -> String {
    key.chars().take(64).flat_map(char::escape_debug).collect()
}

/// `checks.json.tmp` in the same folder, `sync_all`, `rename`; the temp file is removed on any
/// failure. `create_new` after removing a leftover never writes through a link at that name.
fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(".tmp");
    let tmp = path.with_file_name(name);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    // A failure to remove it shows up in `create_new`.
    let _ = std::fs::remove_file(&tmp);
    let written = (|| {
        let mut out = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)?;
        out.write_all(bytes)?;
        out.sync_all()?;
        drop(out);
        std::fs::rename(&tmp, path)
    })();
    if written.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    written
}
