//! P1-4 legacy data tests: `DataDirs` built directly over temporary directories (a space and CJK
//! characters in every path), no Tauri runtime, never the user's real app data folders.

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

use agentdock_desktop::data_dir::{
    copy_legacy, copy_legacy_with, dirs_from, legacy_state, skip_legacy, DataDirs, LegacyDataError,
    LegacyState, LEGACY_MARKER,
};

const DB: &str = "agentdock.sqlite3";
const LOCK: &str = "agentdock.sqlite3.lock";

struct Fixture {
    root: PathBuf,
    dirs: DataDirs,
}

impl Fixture {
    fn new(tag: &str) -> Self {
        static N: AtomicU32 = AtomicU32::new(0);
        let n = N.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "agent dock 測試-legacy-{tag}-{}-{n}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        let legacy = root.join("Roaming 漫遊").join("dev.agentdock.desktop");
        fs::create_dir_all(&legacy).unwrap();
        let data_dir = root.join("Local 本機").join("dev.agentdock.desktop");
        Fixture {
            root,
            dirs: DataDirs {
                data_dir,
                legacy_dir: Some(legacy),
            },
        }
    }

    fn legacy(&self) -> &Path {
        self.dirs.legacy_dir.as_deref().unwrap()
    }

    fn data(&self) -> &Path {
        &self.dirs.data_dir
    }

    /// What an earlier build left in Roaming (no lock file unless a test adds one).
    fn old_store(self) -> Self {
        let l = self.legacy().to_path_buf();
        fs::write(l.join(DB), b"old database").unwrap();
        fs::write(l.join("agentdock.sqlite3-wal"), b"old wal").unwrap();
        fs::write(l.join("policy.json"), b"{\"rules\":[\"allow\"]}").unwrap();
        fs::write(l.join("adapters.json"), b"{\"version\":1}").unwrap();
        fs::create_dir_all(l.join("artifacts")).unwrap();
        fs::write(l.join("artifacts").join("a"), b"artifact").unwrap();
        fs::create_dir_all(l.join("worktrees").join("t1")).unwrap();
        fs::write(l.join("worktrees").join("t1").join("x"), b"x").unwrap();
        fs::create_dir_all(l.join("git-empty-hooks")).unwrap();
        self
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

/// Every entry below `dir` with its bytes (`None` for a directory).
fn snapshot(dir: &Path) -> BTreeMap<String, Option<Vec<u8>>> {
    fn walk(base: &Path, dir: &Path, out: &mut BTreeMap<String, Option<Vec<u8>>>) {
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        for entry in entries {
            let path = entry.unwrap().path();
            let rel = path
                .strip_prefix(base)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
            if path.is_dir() {
                out.insert(rel, None);
                walk(base, &path, out);
            } else {
                out.insert(rel, Some(fs::read(&path).unwrap()));
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(dir, dir, &mut out);
    out
}

fn names(dir: &Path) -> Vec<String> {
    let mut v: Vec<String> = fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    v.sort();
    v
}

fn decision(dir: &Path) -> String {
    let v: serde_json::Value =
        serde_json::from_slice(&fs::read(dir.join(LEGACY_MARKER)).unwrap()).unwrap();
    v["decision"].as_str().unwrap().to_string()
}

fn fail_at_database(name: &str) -> io::Result<()> {
    if name.starts_with(DB) {
        Err(io::Error::other("injected"))
    } else {
        Ok(())
    }
}

#[test]
fn same_dirs_never_pending() {
    let fx = Fixture::new("same").old_store();
    let same = DataDirs {
        data_dir: fx.data().to_path_buf(),
        legacy_dir: None,
    };
    assert_eq!(legacy_state(&same), LegacyState::None);
    // The resolver drops the legacy dir when both paths are equal (Linux, macOS).
    let p = fx.legacy().to_path_buf();
    assert_eq!(dirs_from(p.clone(), Some(p.clone())).legacy_dir, None);
    assert_eq!(
        dirs_from(fx.data().to_path_buf(), Some(p.clone())).legacy_dir,
        Some(p)
    );
}

#[test]
fn pending_only_when_old_db_and_no_new_db() {
    let fx = Fixture::new("pending").old_store();
    assert_eq!(
        legacy_state(&fx.dirs),
        LegacyState::Pending {
            legacy_dir: fx.legacy().to_path_buf()
        }
    );
    fs::create_dir_all(fx.data()).unwrap();
    fs::write(fx.data().join(DB), b"new").unwrap();
    assert_eq!(legacy_state(&fx.dirs), LegacyState::None);
    fs::remove_file(fx.data().join(DB)).unwrap();
    fs::write(fx.data().join(LEGACY_MARKER), b"{\"decision\":\"skipped\"}").unwrap();
    assert_eq!(legacy_state(&fx.dirs), LegacyState::None);

    let no_old_db = Fixture::new("pending-none");
    assert_eq!(legacy_state(&no_old_db.dirs), LegacyState::None);
}

#[test]
fn copy_moves_db_last_and_skips_worktrees() {
    let fx = Fixture::new("copy").old_store();
    let before = snapshot(fx.legacy());
    let mut order = Vec::new();
    copy_legacy_with(&fx.dirs, &mut |name: &str| {
        order.push(name.to_string());
        Ok(())
    })
    .unwrap();
    assert_eq!(
        order,
        [
            "adapters.json",
            "artifacts",
            "policy.json",
            "agentdock.sqlite3-wal",
            DB,
            LEGACY_MARKER
        ]
    );
    assert_eq!(
        names(fx.data()),
        [
            "adapters.json",
            "agentdock.sqlite3",
            "agentdock.sqlite3-wal",
            "artifacts",
            LEGACY_MARKER,
            "policy.json"
        ]
    );
    assert_eq!(fs::read(fx.data().join(DB)).unwrap(), b"old database");
    assert_eq!(
        fs::read(fx.data().join("artifacts").join("a")).unwrap(),
        b"artifact"
    );
    assert_eq!(decision(fx.data()), "copied");
    assert_eq!(
        snapshot(fx.legacy()),
        before,
        "the legacy dir is never written"
    );
    assert_eq!(legacy_state(&fx.dirs), LegacyState::None);
}

#[test]
fn copy_refuses_when_target_has_db() {
    let fx = Fixture::new("target-db").old_store();
    fs::create_dir_all(fx.data()).unwrap();
    fs::write(fx.data().join(DB), b"new").unwrap();
    let (old, new) = (snapshot(fx.legacy()), snapshot(fx.data()));
    assert!(matches!(
        copy_legacy(&fx.dirs),
        Err(LegacyDataError::TargetHasDatabase)
    ));
    assert_eq!(snapshot(fx.data()), new, "nothing written");
    assert_eq!(snapshot(fx.legacy()), old);
}

#[test]
fn copy_refuses_when_legacy_locked() {
    let fx = Fixture::new("locked").old_store();
    // Test setup only: an older AgentDock created and holds this lock (`Store::open`).
    fs::write(fx.legacy().join(LOCK), b"1234\n").unwrap();
    let before = snapshot(fx.legacy());
    let held = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(fx.legacy().join(LOCK))
        .unwrap();
    held.try_lock().unwrap();
    assert!(matches!(
        copy_legacy(&fx.dirs),
        Err(LegacyDataError::LegacyInUse)
    ));
    assert!(!fx.data().exists(), "nothing written to the new dir");
    drop(held);
    assert_eq!(snapshot(fx.legacy()), before);
    copy_legacy(&fx.dirs).unwrap();
    assert!(
        !fx.data().join(LOCK).exists(),
        "the lock file is not copied"
    );
    assert_eq!(snapshot(fx.legacy()), before);

    let unlocked = Fixture::new("no-lock").old_store();
    copy_legacy(&unlocked.dirs).unwrap();
    assert!(
        !unlocked.legacy().join(LOCK).exists(),
        "no lock file is created in the legacy dir"
    );
}

#[test]
fn interrupted_copy_leaves_no_db() {
    let fx = Fixture::new("interrupted").old_store();
    assert!(matches!(
        copy_legacy_with(&fx.dirs, &mut fail_at_database),
        Err(LegacyDataError::Io(_))
    ));
    assert!(fx.data().join("policy.json").exists(), "JSON renamed first");
    assert!(!fx.data().join(DB).exists());
    assert!(!fx.data().join(LEGACY_MARKER).exists());
    assert!(matches!(
        legacy_state(&fx.dirs),
        LegacyState::Pending { .. }
    ));
    copy_legacy(&fx.dirs).unwrap();
    assert_eq!(fs::read(fx.data().join(DB)).unwrap(), b"old database");
    assert_eq!(decision(fx.data()), "copied");
    assert!(!fx.data().join(".legacy-import").exists());
    assert!(!fx.data().join(".legacy-import.json").exists());
}

#[test]
fn skip_writes_marker_only() {
    let fx = Fixture::new("skip").old_store();
    let before = snapshot(fx.legacy());
    skip_legacy(&fx.dirs).unwrap();
    assert_eq!(names(fx.data()), [LEGACY_MARKER]);
    assert_eq!(decision(fx.data()), "skipped");
    assert_eq!(snapshot(fx.legacy()), before);
    assert_eq!(legacy_state(&fx.dirs), LegacyState::None);
}

#[test]
fn skip_after_failed_copy_leaves_no_partial_config() {
    let fx = Fixture::new("skip-after-fail").old_store();
    let before = snapshot(fx.legacy());
    assert!(copy_legacy_with(&fx.dirs, &mut fail_at_database).is_err());
    assert!(fx.data().join("policy.json").exists());
    assert!(fx.data().join("adapters.json").exists());
    skip_legacy(&fx.dirs).unwrap();
    assert_eq!(names(fx.data()), [LEGACY_MARKER]);
    assert_eq!(decision(fx.data()), "skipped");
    assert_eq!(snapshot(fx.legacy()), before);
}

/// Review round 4 #23: the copy renamed the database but writing the marker failed. Retrying only
/// writes the marker; it never reports `TargetHasDatabase` for the database it copied itself.
#[test]
fn marker_failure_after_db_rename_finishes_on_retry() {
    let fx = Fixture::new("marker-fail").old_store();
    let result = copy_legacy_with(&fx.dirs, &mut |name: &str| {
        if name == LEGACY_MARKER {
            Err(io::Error::other("injected"))
        } else {
            Ok(())
        }
    });
    assert!(matches!(result, Err(LegacyDataError::MarkerFailed(_))));
    assert!(fx.data().join(DB).exists());
    copy_legacy(&fx.dirs).unwrap();
    assert_eq!(decision(fx.data()), "copied");
    assert!(!fx.data().join(".legacy-import.json").exists());
}

/// Review round 4 #23: "Start with empty data" after `TargetHasDatabase` keeps that database; it
/// removes only what the copy itself put there.
#[test]
fn skip_keeps_a_database_it_did_not_copy() {
    let fx = Fixture::new("foreign-db").old_store();
    assert!(copy_legacy_with(&fx.dirs, &mut fail_at_database).is_err());
    fs::write(fx.data().join(DB), b"someone else's").unwrap();
    assert!(matches!(
        copy_legacy(&fx.dirs),
        Err(LegacyDataError::TargetHasDatabase)
    ));
    skip_legacy(&fx.dirs).unwrap();
    assert_eq!(fs::read(fx.data().join(DB)).unwrap(), b"someone else's");
    assert!(!fx.data().join("policy.json").exists());
    assert_eq!(decision(fx.data()), "skipped");
}

/// What an interrupted copy left in the new dir keeps the prompt (and so the cleanup exit) even
/// when the old folder was deleted meanwhile: a stray `-wal` must never meet a fresh database.
#[test]
fn leftovers_keep_the_prompt_when_old_folder_is_gone() {
    let fx = Fixture::new("leftovers").old_store();
    let fail_at_db_only = |name: &str| {
        if name == DB {
            Err(io::Error::other("injected"))
        } else {
            Ok(())
        }
    };
    assert!(copy_legacy_with(&fx.dirs, &mut { fail_at_db_only }).is_err());
    assert!(fx.data().join("agentdock.sqlite3-wal").exists());
    fs::remove_dir_all(fx.legacy()).unwrap();
    assert!(matches!(
        legacy_state(&fx.dirs),
        LegacyState::Pending { .. }
    ));
    assert!(matches!(
        copy_legacy(&fx.dirs),
        Err(LegacyDataError::NothingToCopy)
    ));
    skip_legacy(&fx.dirs).unwrap();
    assert_eq!(names(fx.data()), [LEGACY_MARKER]);
    assert_eq!(legacy_state(&fx.dirs), LegacyState::None);
}

/// Review r1 B1/B3/B4: a non-empty entry the copy did not put in the new folder is never listed,
/// so neither a retry nor "start empty" overwrites or deletes it.
#[test]
fn foreign_entries_survive_retry_and_skip() {
    let fx = Fixture::new("foreign").old_store();
    fs::create_dir_all(fx.data().join("artifacts")).unwrap();
    fs::write(fx.data().join("adapters.json"), b"mine").unwrap();
    fs::write(fx.data().join("artifacts").join("x"), b"mine too").unwrap();
    let before = snapshot(fx.data());
    for _ in 0..2 {
        assert!(matches!(copy_legacy(&fx.dirs), Err(LegacyDataError::Io(_))));
        let list = fs::read(fx.data().join(".legacy-import.json")).unwrap_or_default();
        assert!(!String::from_utf8_lossy(&list).contains("adapters.json"));
    }
    skip_legacy(&fx.dirs).unwrap();
    let mut after = snapshot(fx.data());
    after.remove(LEGACY_MARKER);
    assert_eq!(after, before);
}

/// Review r1 B2: a retry removes what the earlier run renamed into place, so a `-wal` the old
/// folder no longer has never meets the newly copied database.
#[test]
fn retry_removes_what_the_old_folder_no_longer_has() {
    let fx = Fixture::new("stale-wal").old_store();
    let fail_at_db_only = |name: &str| {
        if name == DB {
            Err(io::Error::other("injected"))
        } else {
            Ok(())
        }
    };
    assert!(copy_legacy_with(&fx.dirs, &mut { fail_at_db_only }).is_err());
    assert!(fx.data().join("agentdock.sqlite3-wal").exists());
    fs::remove_file(fx.legacy().join("agentdock.sqlite3-wal")).unwrap();
    copy_legacy(&fx.dirs).unwrap();
    assert!(!fx.data().join("agentdock.sqlite3-wal").exists());
    assert_eq!(fs::read(fx.data().join(DB)).unwrap(), b"old database");
}

/// Review r1: once a choice is saved, both actions refuse instead of running again.
#[test]
fn a_saved_choice_is_final() {
    let fx = Fixture::new("decided").old_store();
    copy_legacy(&fx.dirs).unwrap();
    let after_copy = snapshot(fx.data());
    assert!(matches!(
        skip_legacy(&fx.dirs),
        Err(LegacyDataError::AlreadyDecided)
    ));
    assert!(matches!(
        copy_legacy(&fx.dirs),
        Err(LegacyDataError::AlreadyDecided)
    ));
    assert_eq!(snapshot(fx.data()), after_copy);
}

/// Review r1: "start empty" never deletes a database that is already in place, even one the copy
/// renamed before saving the choice failed.
#[test]
fn skip_keeps_a_database_in_place() {
    let fx = Fixture::new("skip-db").old_store();
    let fail_at_marker = |name: &str| {
        if name == LEGACY_MARKER {
            Err(io::Error::other("injected"))
        } else {
            Ok(())
        }
    };
    assert!(copy_legacy_with(&fx.dirs, &mut { fail_at_marker }).is_err());
    skip_legacy(&fx.dirs).unwrap();
    assert_eq!(fs::read(fx.data().join(DB)).unwrap(), b"old database");
    assert!(fx.data().join("agentdock.sqlite3-wal").exists());
    assert!(!fx.data().join("policy.json").exists());
}

/// Review r1: the same folder under another spelling or through a link, and nested folders, are
/// never a legacy folder (a nested copy would read its own output).
#[test]
fn aliased_or_nested_dirs_are_not_legacy() {
    let fx = Fixture::new("alias");
    let real = fx.legacy().to_path_buf();
    let inner = real.join("inner 內層");
    assert_eq!(
        dirs_from(real.clone(), Some(inner.clone())).legacy_dir,
        None
    );
    assert_eq!(dirs_from(inner, Some(real.clone())).legacy_dir, None);
    let link = fx.root.join("link 連結");
    #[cfg(windows)]
    junction::create(&real, &link).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&real, &link).unwrap();
    assert_eq!(dirs_from(real.clone(), Some(link)).legacy_dir, None);
    #[cfg(windows)]
    {
        let upper = PathBuf::from(real.to_string_lossy().to_uppercase());
        assert_eq!(dirs_from(real.clone(), Some(upper)).legacy_dir, None);
    }
}

/// Review r1: names in the import list that are not plain file names are never followed.
#[test]
fn skip_never_leaves_the_new_folder() {
    let fx = Fixture::new("escape").old_store();
    fs::create_dir_all(fx.data()).unwrap();
    let outside = fx.root.join("outside.txt");
    let sibling = fx.data().parent().unwrap().join("x");
    fs::write(&outside, b"keep").unwrap();
    fs::write(&sibling, b"keep").unwrap();
    let list = serde_json::json!(["..\\x", "../x", outside.to_string_lossy(), "C:x", ".."]);
    fs::write(fx.data().join(".legacy-import.json"), list.to_string()).unwrap();
    skip_legacy(&fx.dirs).unwrap();
    assert_eq!(fs::read(&outside).unwrap(), b"keep");
    assert_eq!(fs::read(&sibling).unwrap(), b"keep");
    assert!(fx.legacy().join(DB).exists());
}

/// Review r1: a symlinked old database is never copied, so it does not prompt either.
#[cfg(unix)]
#[test]
fn symlinked_legacy_db_is_not_pending() {
    let fx = Fixture::new("db-link");
    let real = fx.root.join("real.sqlite3");
    fs::write(&real, b"db").unwrap();
    std::os::unix::fs::symlink(&real, fx.legacy().join(DB)).unwrap();
    assert_eq!(legacy_state(&fx.dirs), LegacyState::None);
    assert!(matches!(
        copy_legacy(&fx.dirs),
        Err(LegacyDataError::NothingToCopy)
    ));
    assert!(!fx.data().join(LEGACY_MARKER).exists());
}
