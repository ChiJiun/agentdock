//! Content-addressed artifact files (P3-5b): redacted raw tool I/O today; check logs and
//! compacted transcripts later (`docs/contracts/events.md` "Retention", line 113).
//!
//! Layout: `<root>/sha256/<first 2 hex>/<full hex>.<ext>`. The root is `artifacts/` under the app
//! data directory and **never inside a user repository or worktree** (an agent could read the
//! files there and they could be committed); choosing it is the caller's job (P3-7 app bootstrap).
//! Callers redact the bytes before `put`: this module stores exactly what it is given.

use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use agentdock_core::payload::common::ArtifactRef;
use agentdock_core::Sha256Hex;
use sha2::{Digest, Sha256};

use crate::error::{Error, Result};

/// Writes and locates artifact files under one root directory.
#[derive(Debug)]
pub struct ArtifactStore {
    root: PathBuf,
}

impl ArtifactStore {
    /// Creates `root` if needed. Blocking (file system).
    pub fn open(root: &Path) -> Result<Self> {
        fs::create_dir_all(root)?;
        Ok(ArtifactStore {
            root: root.to_path_buf(),
        })
    }

    /// The root directory (`ArtifactRef::path` is relative to it).
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Writes `bytes` to `sha256/<first 2 hex>/<full hex>.<ext>` atomically (a temporary file in
    /// the same directory, then `rename`) and returns the schema `ArtifactRef { path (relative to
    /// the root, `/` separators), sha256, bytes }`. The same content always gives the same path;
    /// a file that is already there with the right size is not written again.
    ///
    /// `ext` must match `^[a-z0-9]{1,16}$`. Blocking (file system).
    pub fn put(&self, bytes: &[u8], ext: &str) -> Result<ArtifactRef> {
        if ext.is_empty()
            || ext.len() > 16
            || !ext
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        {
            return Err(Error::Rejected(
                "artifact extension must match ^[a-z0-9]{1,16}$".to_owned(),
            ));
        }
        let hex = to_hex(Sha256::digest(bytes).as_slice());
        let sha256 = Sha256Hex::parse(&hex).map_err(|e| Error::Rejected(e.to_string()))?;
        let prefix = &hex[..2];
        let name = format!("{hex}.{ext}");
        let dir = self.root.join("sha256").join(prefix);
        let target = dir.join(&name);
        let len = bytes.len() as u64;
        let artifact = ArtifactRef {
            path: format!("sha256/{prefix}/{name}"),
            sha256,
            bytes: len,
        };
        if is_complete(&target, len) {
            return Ok(artifact);
        }
        fs::create_dir_all(&dir)?;
        let tmp = dir.join(temp_name(&hex));
        if let Err(e) = write_synced(&tmp, bytes) {
            let _ = fs::remove_file(&tmp);
            return Err(e.into());
        }
        if let Err(e) = fs::rename(&tmp, &target) {
            let _ = fs::remove_file(&tmp);
            // A concurrent writer of the same content won the rename (on Windows the target may
            // be open, which makes our rename fail); its file is identical by construction.
            if is_complete(&target, len) {
                return Ok(artifact);
            }
            return Err(e.into());
        }
        Ok(artifact)
    }
}

fn to_hex(digest: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(digest.len() * 2);
    for &byte in digest {
        out.push(char::from(HEX[usize::from(byte >> 4)]));
        out.push(char::from(HEX[usize::from(byte & 0x0f)]));
    }
    out
}

/// The file exists and has the expected size (a rename is atomic, so a file of the right size at
/// the content address is the complete content).
fn is_complete(path: &Path, len: u64) -> bool {
    fs::metadata(path).is_ok_and(|m| m.is_file() && m.len() == len)
}

/// Unique per process and call; the leading dot and the `.tmp-` part keep it apart from every
/// content-addressed name.
fn temp_name(hex: &str) -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or_default();
    format!(".{hex}.tmp-{}-{n}-{nanos}", std::process::id())
}

fn write_synced(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut file = File::create_new(path)?;
    file.write_all(bytes)?;
    file.sync_all()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn artifact_put_is_content_addressed() {
        let dir = tempfile::Builder::new()
            .prefix("agent dock 測試-")
            .tempdir()
            .unwrap();
        let store = ArtifactStore::open(&dir.path().join("artifacts")).unwrap();
        let content = br#"{"rawInput":{"command":"[REDACTED:github_token]"}}"#;

        let first = store.put(content, "json").unwrap();
        let second = store.put(content, "json").unwrap();
        assert_eq!(first, second, "same content, same reference");
        assert_eq!(first.bytes, content.len() as u64);
        let hex = first.sha256.as_str().to_owned();
        assert_eq!(first.path, format!("sha256/{}/{hex}.json", &hex[..2]));
        assert!(!first.path.contains('\\'), "only '/' separators");

        // Exactly one file, holding the content; no temporary file left behind.
        let shard = store.root().join("sha256").join(&hex[..2]);
        let names: Vec<_> = fs::read_dir(&shard)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        assert_eq!(names, vec![format!("{hex}.json")]);
        let on_disk = store
            .root()
            .join(first.path.replace('/', std::path::MAIN_SEPARATOR_STR));
        assert_eq!(fs::read(on_disk).unwrap(), content);

        // Different content, different address; a bad extension is refused.
        let other = store.put(b"other", "json").unwrap();
        assert_ne!(other.path, first.path);
        assert!(store.put(content, "../x").is_err());
        assert!(store.put(content, "").is_err());
    }
}
