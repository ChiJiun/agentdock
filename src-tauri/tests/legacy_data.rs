//! P1-4 legacy data tests: `DataDirs` built directly over temporary directories (a space and CJK
//! characters in every path), no Tauri runtime, never the user's real app data folders.

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{RwLock, RwLockReadGuard};
use std::time::{Duration, Instant};

use agentdock_desktop::data_dir::{
    copy_legacy, copy_legacy_with, dirs_from, finish_interrupted_copy,
    finish_interrupted_copy_with, legacy_state, skip_legacy, skip_legacy_with, DataDirs,
    LegacyDataError, LegacyState, LEGACY_MARKER,
};

const DB: &str = "agentdock.sqlite3";
const LOCK: &str = "agentdock.sqlite3.lock";
/// The empty file both decisions hold a lock on (review r2: one decision across processes).
const DECISION_LOCK: &str = ".legacy-import.lock";

/// On Linux a spawned child holds a copy of every open descriptor until it execs, and a `flock`
/// outlives the closing of the file that took it while a copy remains. A test thread spawning the
/// child of `two_processes_never_interleave` could so keep another test's already released
/// decision lock, and that test's next call failed with `InProgress` (flaky
/// `skip_keeps_a_database_that_appeared_after_a_failed_rename`). Every fixture holds the read side
/// for its whole life and the spawn takes the write side, so no lock-taking call overlaps a spawn.
static SPAWN_GATE: RwLock<()> = RwLock::new(());

thread_local! {
    /// Fixtures alive on this thread (a test may hold two); only the first takes the read side, so
    /// a waiting writer never blocks a second fixture of a thread that already holds it.
    static GATE_DEPTH: Cell<usize> = const { Cell::new(0) };
    static GATE_READ: RefCell<Option<RwLockReadGuard<'static, ()>>> = const { RefCell::new(None) };
}

fn gate_read() -> RwLockReadGuard<'static, ()> {
    SPAWN_GATE.read().unwrap_or_else(|e| e.into_inner())
}

fn gate_enter() {
    GATE_DEPTH.with(|d| {
        if d.get() == 0 {
            GATE_READ.with(|g| *g.borrow_mut() = Some(gate_read()));
        }
        d.set(d.get() + 1);
    });
}

fn gate_leave() {
    GATE_DEPTH.with(|d| {
        d.set(d.get() - 1);
        if d.get() == 0 {
            GATE_READ.with(|g| *g.borrow_mut() = None);
        }
    });
}

/// Spawns with no other fixture alive. The caller's own fixture may exist but must hold no lock.
fn spawn_alone(cmd: &mut Command) -> io::Result<Child> {
    let mine = GATE_READ.with(|g| g.borrow_mut().take());
    drop(mine);
    let child = {
        let _write = SPAWN_GATE.write().unwrap_or_else(|e| e.into_inner());
        cmd.spawn()
    };
    GATE_READ.with(|g| *g.borrow_mut() = Some(gate_read()));
    child
}

struct Fixture {
    root: PathBuf,
    dirs: DataDirs,
}

impl Fixture {
    fn new(tag: &str) -> Self {
        gate_enter();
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
        gate_leave();
    }
}

/// Every entry below `dir` with its bytes (`None` for a directory), except the empty decision lock.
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
            if rel == DECISION_LOCK {
                assert_eq!(
                    fs::read(&path).unwrap(),
                    b"",
                    "the decision lock stays empty"
                );
            } else if path.is_dir() {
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
        .filter(|n| n != DECISION_LOCK)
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

fn fail_at_marker(name: &str) -> io::Result<()> {
    if name == LEGACY_MARKER {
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
    assert!(!fx.legacy().join(DECISION_LOCK).exists());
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
    assert!(
        snapshot(fx.data()).is_empty(),
        "nothing written to the new dir"
    );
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
        assert!(matches!(
            copy_legacy(&fx.dirs),
            Err(LegacyDataError::TargetNotEmpty(name)) if name == "adapters.json"
        ));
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

/// Review r2 #5/#9: once the copied database is in place the copy is complete except for the
/// marker; "start empty" refuses instead of deleting half of it, and the next start finishes it.
#[test]
fn a_complete_copy_is_finished_not_undone() {
    let fx = Fixture::new("skip-db").old_store();
    let fail_at_marker = |name: &str| {
        if name == LEGACY_MARKER {
            Err(io::Error::other("injected"))
        } else {
            Ok(())
        }
    };
    assert!(copy_legacy_with(&fx.dirs, &mut { fail_at_marker }).is_err());
    let copied = snapshot(fx.data());
    assert!(matches!(
        skip_legacy(&fx.dirs),
        Err(LegacyDataError::MarkerFailed(_))
    ));
    assert_eq!(snapshot(fx.data()), copied, "nothing of the copy removed");
    assert!(finish_interrupted_copy(&fx.dirs).unwrap());
    assert_eq!(decision(fx.data()), "copied");
    assert!(!fx.data().join(".legacy-import.json").exists());
    assert!(!fx.data().join(".legacy-import").exists());
    assert!(fx.data().join("policy.json").exists());
    assert_eq!(legacy_state(&fx.dirs), LegacyState::None);
    assert!(!finish_interrupted_copy(&fx.dirs).unwrap());
}

/// Review r2 #4: a database the copy did not put there is never claimed as a finished copy.
#[test]
fn a_foreign_database_is_not_a_finished_copy() {
    let fx = Fixture::new("own-db").old_store();
    fs::create_dir_all(fx.data()).unwrap();
    fs::write(fx.data().join(DB), b"mine").unwrap();
    assert!(!finish_interrupted_copy(&fx.dirs).unwrap());
    assert!(!fx.data().join(LEGACY_MARKER).exists());
}

/// Review r3 #7/#16: only a database the copy renamed into place counts as a finished copy. Here
/// the database was listed but its rename failed (its staged file is gone); a start that could
/// not resolve the old folder then created a fresh one.
#[test]
fn a_database_a_start_created_is_not_the_copy() {
    let fx = Fixture::new("fresh-db").old_store();
    let staged = fx.data().join(".legacy-import").join(DB);
    let result = copy_legacy_with(&fx.dirs, &mut |name: &str| {
        if name == DB {
            fs::remove_file(&staged)?;
        }
        Ok(())
    });
    assert_eq!(result.unwrap_err().code(), "copy_failed");
    let list = fs::read_to_string(fx.data().join(".legacy-import.json")).unwrap();
    assert!(
        list.contains(&format!("\"{DB}\"")),
        "the database was listed"
    );
    let no_legacy = DataDirs {
        data_dir: fx.data().to_path_buf(),
        legacy_dir: None,
    };
    assert_eq!(legacy_state(&no_legacy), LegacyState::None);
    fs::write(fx.data().join(DB), b"fresh").unwrap();
    assert!(!finish_interrupted_copy(&no_legacy).unwrap());
    assert!(!finish_interrupted_copy(&fx.dirs).unwrap());
    assert!(matches!(
        copy_legacy(&fx.dirs),
        Err(LegacyDataError::TargetHasDatabase)
    ));
    assert!(!fx.data().join(LEGACY_MARKER).exists());
    assert_eq!(fs::read(fx.data().join(DB)).unwrap(), b"fresh");
}

/// #174 review r1 B1: the list names the database before its rename, so after a failed rename a
/// database that appeared later is listed too. "Start with empty data" keeps it (§5
/// `TargetHasDatabase`) and removes only what the copy renamed into place.
#[test]
fn skip_keeps_a_database_that_appeared_after_a_failed_rename() {
    let fx = Fixture::new("fresh-db-skip").old_store();
    let staged = fx.data().join(".legacy-import").join(DB);
    let result = copy_legacy_with(&fx.dirs, &mut |name: &str| {
        if name == DB {
            fs::remove_file(&staged)?;
        }
        Ok(())
    });
    assert_eq!(result.unwrap_err().code(), "copy_failed");
    fs::write(fx.data().join(DB), b"fresh").unwrap();
    assert!(matches!(
        copy_legacy(&fx.dirs),
        Err(LegacyDataError::TargetHasDatabase)
    ));
    skip_legacy(&fx.dirs).unwrap();
    assert_eq!(fs::read(fx.data().join(DB)).unwrap(), b"fresh");
    assert!(!fx.data().join("policy.json").exists());
    assert!(!fx.data().join("agentdock.sqlite3-wal").exists());
    assert_eq!(decision(fx.data()), "skipped");
}

/// A copy whose database rename failed (the list names the database, its `-wal` and `-shm`, which
/// are in place), then a database that is not the copy's.
fn kept_database_after_a_failed_rename(tag: &str) -> Fixture {
    let fx = Fixture::new(tag).old_store();
    fs::write(fx.legacy().join("agentdock.sqlite3-shm"), b"old shm").unwrap();
    let staged = fx.data().join(".legacy-import").join(DB);
    assert!(copy_legacy_with(&fx.dirs, &mut |name: &str| {
        if name == DB {
            fs::remove_file(&staged)?;
        }
        Ok(())
    })
    .is_err());
    fs::write(fx.data().join(DB), b"fresh").unwrap();
    fx
}

/// #174 review r1 follow-up: next to a kept database, the listed `-wal`/`-shm` are neither
/// deleted (they may be its own) nor left in place (SQLite would apply them to it): they are set
/// aside under a name SQLite never reads, and a name already taken is never overwritten.
#[test]
fn skip_sets_aside_the_companions_of_a_kept_database() {
    let fx = kept_database_after_a_failed_rename("set-aside");
    fs::write(
        fx.data().join("agentdock.sqlite3-wal.agentdock-skipped"),
        b"earlier",
    )
    .unwrap();
    skip_legacy(&fx.dirs).unwrap();
    assert_eq!(fs::read(fx.data().join(DB)).unwrap(), b"fresh");
    assert!(fs::symlink_metadata(fx.data().join("agentdock.sqlite3-wal")).is_err());
    assert!(fs::symlink_metadata(fx.data().join("agentdock.sqlite3-shm")).is_err());
    assert_eq!(
        fs::read(fx.data().join("agentdock.sqlite3-wal.agentdock-skipped")).unwrap(),
        b"earlier"
    );
    assert_eq!(
        fs::read(fx.data().join("agentdock.sqlite3-wal.agentdock-skipped-1")).unwrap(),
        b"old wal"
    );
    assert_eq!(
        fs::read(fx.data().join("agentdock.sqlite3-shm.agentdock-skipped")).unwrap(),
        b"old shm"
    );
    assert!(!fx.data().join("policy.json").exists());
    assert_eq!(decision(fx.data()), "skipped");
}

/// #174 review r1 follow-up: when setting a `-wal` aside fails (here a directory takes the new
/// name just before the rename), "start empty" reports it and deletes nothing of it; once the way
/// is clear it succeeds.
#[test]
fn a_failed_set_aside_deletes_nothing() {
    let fx = kept_database_after_a_failed_rename("set-aside-fail");
    let data = fx.data().to_path_buf();
    let result = skip_legacy_with(&fx.dirs, &mut |target: &str| {
        if target.starts_with("agentdock.sqlite3-wal") {
            fs::create_dir(data.join(target))?;
        }
        Ok(())
    });
    assert!(matches!(result, Err(LegacyDataError::SkipFailed(_))));
    assert_eq!(
        fs::read(fx.data().join("agentdock.sqlite3-wal")).unwrap(),
        b"old wal"
    );
    assert_eq!(fs::read(fx.data().join(DB)).unwrap(), b"fresh");
    assert!(!fx.data().join(LEGACY_MARKER).exists());
    fs::remove_dir(fx.data().join("agentdock.sqlite3-wal.agentdock-skipped")).unwrap();
    skip_legacy(&fx.dirs).unwrap();
    assert_eq!(
        fs::read(fx.data().join("agentdock.sqlite3-wal.agentdock-skipped")).unwrap(),
        b"old wal"
    );
    assert_eq!(decision(fx.data()), "skipped");
}

/// #174 review r1: the database was renamed into place but its note could not be written. The
/// error says the data is there (`marker_failed`, not `copy_failed`), and "start empty" keeps it.
/// A directory in the note's place makes writing the note fail; it is then removed, as a failed
/// write leaves no note.
#[test]
fn a_failed_placed_note_is_not_a_failed_copy() {
    let fx = Fixture::new("note-fail").old_store();
    let note = fx.data().join(".legacy-import.db-placed");
    let result = copy_legacy_with(&fx.dirs, &mut |name: &str| {
        if name == DB {
            fs::create_dir(&note)?;
        }
        Ok(())
    });
    assert!(matches!(result, Err(LegacyDataError::MarkerFailed(_))));
    assert_eq!(fs::read(fx.data().join(DB)).unwrap(), b"old database");
    fs::remove_dir(&note).unwrap();
    assert!(matches!(
        copy_legacy(&fx.dirs),
        Err(LegacyDataError::TargetHasDatabase)
    ));
    skip_legacy(&fx.dirs).unwrap();
    assert_eq!(fs::read(fx.data().join(DB)).unwrap(), b"old database");
    assert_eq!(decision(fx.data()), "skipped");
}

/// #174 review r1: a note left after the database was removed by hand is cleared by the next
/// start, so a database a later start creates (no old folder resolved) is never marked copied.
#[test]
fn a_stale_placed_note_is_cleared_on_start() {
    let fx = Fixture::new("stale-note-start").old_store();
    assert!(copy_legacy_with(&fx.dirs, &mut fail_at_marker).is_err());
    fs::remove_file(fx.data().join(DB)).unwrap();
    let no_legacy = DataDirs {
        data_dir: fx.data().to_path_buf(),
        legacy_dir: None,
    };
    assert!(!finish_interrupted_copy(&no_legacy).unwrap());
    fs::write(fx.data().join(DB), b"fresh").unwrap();
    assert!(!finish_interrupted_copy(&no_legacy).unwrap());
    assert!(!fx.data().join(LEGACY_MARKER).exists());
}

/// Review r3 #7: the note that the copy's database is in place goes with that database: a retry
/// or "start empty" after the database was removed by hand clears it, so it never vouches for a
/// database created later.
#[test]
fn a_stale_placed_note_is_cleared() {
    let fx = Fixture::new("stale-note").old_store();
    assert!(copy_legacy_with(&fx.dirs, &mut fail_at_marker).is_err());
    fs::remove_file(fx.data().join(DB)).unwrap();
    assert!(copy_legacy_with(&fx.dirs, &mut fail_at_database).is_err());
    fs::write(fx.data().join(DB), b"fresh").unwrap();
    assert!(!finish_interrupted_copy(&fx.dirs).unwrap());
    let fx = Fixture::new("stale-note-skip").old_store();
    assert!(copy_legacy_with(&fx.dirs, &mut fail_at_marker).is_err());
    fs::remove_file(fx.data().join(DB)).unwrap();
    skip_legacy(&fx.dirs).unwrap();
    assert_eq!(names(fx.data()), [LEGACY_MARKER]);
}

/// Review r3 #1: the saved choice is read only under the decision lock, so while another process
/// still holds it (here a second handle in this process) both actions report `InProgress`.
#[test]
fn the_saved_choice_is_read_under_the_lock() {
    let fx = Fixture::new("lock-first").old_store();
    copy_legacy(&fx.dirs).unwrap();
    let held = fs::OpenOptions::new()
        .write(true)
        .open(fx.data().join(DECISION_LOCK))
        .unwrap();
    held.try_lock().unwrap();
    assert!(matches!(
        skip_legacy(&fx.dirs),
        Err(LegacyDataError::InProgress)
    ));
    assert!(matches!(
        copy_legacy(&fx.dirs),
        Err(LegacyDataError::InProgress)
    ));
    drop(held);
    assert!(matches!(
        skip_legacy(&fx.dirs),
        Err(LegacyDataError::AlreadyDecided)
    ));
}

/// Review r3 #1: the start-up finish checks again once it holds the lock, so a decision made
/// between its first check and the lock is never written over.
#[test]
fn finishing_on_start_checks_again_under_the_lock() {
    let fx = Fixture::new("recheck").old_store();
    assert!(copy_legacy_with(&fx.dirs, &mut fail_at_marker).is_err());
    let finished = finish_interrupted_copy_with(&fx.dirs, &mut || {
        copy_legacy(&fx.dirs).unwrap();
    })
    .unwrap();
    assert!(!finished);
    assert_eq!(decision(fx.data()), "copied");
}

/// Review r3 #9: Windows device names (`NUL`, `con.txt`, `COM1`, `CONIN$`, ...) are never the
/// copy's: neither copied from the old folder nor removed through the list. The files are made
/// through verbatim paths, the only way to name them.
#[cfg(windows)]
#[test]
fn device_names_are_never_the_copys() {
    let fx = Fixture::new("devices").old_store();
    fs::create_dir_all(fx.data()).unwrap();
    let verbatim = |dir: &Path, name: &str| PathBuf::from(format!(r"\\?\{}\{name}", dir.display()));
    let devices = [
        "NUL",
        "con.txt",
        "Com1",
        "lpt9.log",
        "CONIN$",
        "conout$.x",
        "aux .txt",
        "COM0",
        "lpt0.x",
        "con.a.b",
        "COM¹",
        "lpt³.txt",
    ];
    for name in devices {
        fs::write(verbatim(fx.data(), name), b"keep").unwrap();
        fs::write(verbatim(fx.legacy(), name), b"old").unwrap();
    }
    fs::write(
        fx.data().join(".legacy-import.json"),
        serde_json::json!(devices).to_string(),
    )
    .unwrap();
    skip_legacy(&fx.dirs).unwrap();
    for name in devices {
        assert_eq!(
            fs::read(verbatim(fx.data(), name)).unwrap(),
            b"keep",
            "{name}"
        );
    }
    let fx = Fixture::new("devices-copy").old_store();
    for name in devices {
        fs::write(verbatim(fx.legacy(), name), b"old").unwrap();
    }
    copy_legacy(&fx.dirs).unwrap();
    for name in devices {
        assert!(
            fs::symlink_metadata(verbatim(fx.data(), name)).is_err(),
            "{name}"
        );
    }
}

/// Review r3 #2: a junction in the old folder (top level or deeper) is not followed: the copy has
/// no entry for it, and what it points to is untouched. Junctions need no extra rights.
#[cfg(windows)]
#[test]
fn junctions_in_the_old_folder_are_not_followed() {
    let fx = Fixture::new("junction").old_store();
    let outside = fx.root.join("outside 外部");
    fs::create_dir_all(&outside).unwrap();
    fs::write(outside.join("keep.txt"), b"keep").unwrap();
    junction::create(&outside, fx.legacy().join("top-link")).unwrap();
    junction::create(&outside, fx.legacy().join("artifacts").join("deep-link")).unwrap();
    copy_legacy(&fx.dirs).unwrap();
    assert!(fs::symlink_metadata(fx.data().join("top-link")).is_err());
    assert!(fs::symlink_metadata(fx.data().join("artifacts").join("deep-link")).is_err());
    assert!(fx.data().join("artifacts").join("a").exists());
    assert_eq!(fs::read(outside.join("keep.txt")).unwrap(), b"keep");
    assert_eq!(names(&outside), ["keep.txt"]);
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

/// Review r2 #2: names Win32 turns into the folder itself (`...`, `. `), names with a trailing dot
/// or space, and names the copy never lists are ignored, so "start empty" cannot remove the new
/// folder or anything of the user's.
#[test]
fn odd_names_in_the_list_are_ignored() {
    let fx = Fixture::new("odd-names").old_store();
    fs::create_dir_all(fx.data().join("worktrees").join("t1")).unwrap();
    fs::write(fx.data().join("worktrees").join("t1").join("x"), b"keep").unwrap();
    fs::write(fx.data().join("a"), b"keep").unwrap();
    let list = serde_json::json!([
        "...",
        ". ",
        ".. ",
        " ",
        "",
        "a.",
        "a ",
        "WORKTREES",
        "worktrees",
        ".legacy-import.lock",
        "NUL",
        "con.txt"
    ]);
    fs::write(fx.data().join(".legacy-import.json"), list.to_string()).unwrap();
    skip_legacy(&fx.dirs).unwrap();
    assert_eq!(fs::read(fx.data().join("a")).unwrap(), b"keep");
    assert_eq!(
        fs::read(fx.data().join("worktrees").join("t1").join("x")).unwrap(),
        b"keep"
    );
    assert_eq!(decision(fx.data()), "skipped");
}

/// Review r2 #3: files named like AgentDock's own control files in the old folder stay behind; a
/// copy that fails before the database therefore leaves no marker.
#[test]
fn control_files_in_the_old_folder_are_not_copied() {
    let fx = Fixture::new("control").old_store();
    fs::write(
        fx.legacy().join(LEGACY_MARKER),
        b"{\"decision\":\"skipped\",\"decided_at\":\"x\"}",
    )
    .unwrap();
    fs::write(
        fx.legacy().join(".legacy-import.json"),
        b"[\"policy.json\"]",
    )
    .unwrap();
    fs::write(fx.legacy().join(DECISION_LOCK), b"").unwrap();
    fs::write(fx.legacy().join(".legacy-import.db-placed"), b"").unwrap();
    assert!(copy_legacy_with(&fx.dirs, &mut fail_at_database).is_err());
    assert!(!fx.data().join(LEGACY_MARKER).exists());
    assert!(!fx.data().join(".legacy-import.db-placed").exists());
    assert!(matches!(
        legacy_state(&fx.dirs),
        LegacyState::Pending { .. }
    ));
    copy_legacy(&fx.dirs).unwrap();
    assert_eq!(decision(fx.data()), "copied");
    assert!(!fx.data().join(".legacy-import.json").exists());
}

/// Review r2 #6: a `-wal`/`-shm` the copy did not bring stops it before anything is renamed, so
/// the copied database never meets someone else's log.
#[test]
fn a_foreign_wal_blocks_the_copy() {
    let fx = Fixture::new("foreign-wal").old_store();
    fs::remove_file(fx.legacy().join("agentdock.sqlite3-wal")).unwrap();
    fs::create_dir_all(fx.data()).unwrap();
    fs::write(fx.data().join("agentdock.sqlite3-shm"), b"not ours").unwrap();
    assert!(matches!(
        copy_legacy(&fx.dirs),
        Err(LegacyDataError::TargetNotEmpty(name)) if name == "agentdock.sqlite3-shm"
    ));
    assert_eq!(names(fx.data()), ["agentdock.sqlite3-shm"]);
}

/// Review r2 #12: a failing "start empty" has its own code, not the copy's.
#[test]
fn a_failed_skip_has_its_own_code() {
    let fx = Fixture::new("skip-fail").old_store();
    let blocker = fx.root.join("a file");
    fs::write(&blocker, b"x").unwrap();
    let dirs = DataDirs {
        data_dir: blocker.join("dev.agentdock.desktop"),
        legacy_dir: fx.dirs.legacy_dir.clone(),
    };
    assert_eq!(skip_legacy(&dirs).unwrap_err().code(), "skip_failed");
    assert_eq!(copy_legacy(&dirs).unwrap_err().code(), "copy_failed");
    // Failing later, while writing the marker (its temp path is taken by a directory).
    fs::create_dir_all(fx.data().join("legacy-data.json.tmp").join("x")).unwrap();
    assert_eq!(skip_legacy(&fx.dirs).unwrap_err().code(), "skip_failed");
    assert!(!fx.data().join(LEGACY_MARKER).exists());
}

const CHILD_ENV: &str = "AGENTDOCK_TEST_P1_4_CHILD";

fn wait_for(path: &Path) -> io::Result<()> {
    let start = Instant::now();
    while !path.exists() {
        if start.elapsed() > Duration::from_secs(120) {
            return Err(io::Error::other(format!(
                "timed out waiting for {}",
                path.display()
            )));
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    Ok(())
}

/// Review r2 #1/#7/#14: while another process is in the middle of a copy, neither decision runs
/// here; afterwards the choice is final. The other process is this test binary started again
/// (`child_copies_and_waits_before_the_database`).
#[test]
fn two_processes_never_interleave() {
    let fx = Fixture::new("two-proc").old_store();
    let (ready, go) = (fx.root.join("ready"), fx.root.join("go"));
    let spec = serde_json::json!({
        "data": fx.data(), "legacy": fx.legacy(), "ready": ready, "go": go,
    });
    let child = spawn_alone(
        Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "child_copies_and_waits_before_the_database",
                "--ignored",
                "--test-threads=1",
            ])
            .env(CHILD_ENV, spec.to_string())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped()),
    )
    .unwrap();
    let mut guard = ChildGuard {
        child: Some(child),
        go: go.clone(),
    };
    wait_for(&ready).unwrap();
    assert!(matches!(
        skip_legacy(&fx.dirs),
        Err(LegacyDataError::InProgress)
    ));
    assert!(matches!(
        copy_legacy(&fx.dirs),
        Err(LegacyDataError::InProgress)
    ));
    fs::write(&go, b"").unwrap();
    let out = guard.child.take().unwrap().wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(decision(fx.data()), "copied");
    assert_eq!(
        fs::read(fx.data().join("policy.json")).unwrap(),
        b"{\"rules\":[\"allow\"]}"
    );
    assert!(fx.data().join("artifacts").join("a").exists());
    assert!(matches!(
        skip_legacy(&fx.dirs),
        Err(LegacyDataError::AlreadyDecided)
    ));
}

/// Review r3 #5/#10: if the parent fails before letting the child go, the child is released and
/// stopped instead of holding the decision lock until its wait times out.
struct ChildGuard {
    child: Option<std::process::Child>,
    go: PathBuf,
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = fs::write(&self.go, b"");
        if let Some(child) = &mut self.child {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

/// The second process of `two_processes_never_interleave`; does nothing unless started by it
/// (so `--include-ignored` passes it too).
#[test]
#[ignore = "started as a child process by two_processes_never_interleave"]
fn child_copies_and_waits_before_the_database() {
    let Ok(spec) = std::env::var(CHILD_ENV) else {
        return;
    };
    let spec: serde_json::Value = serde_json::from_str(&spec).unwrap();
    let path = |k: &str| PathBuf::from(spec[k].as_str().unwrap());
    let dirs = DataDirs {
        data_dir: path("data"),
        legacy_dir: Some(path("legacy")),
    };
    let (ready, go) = (path("ready"), path("go"));
    copy_legacy_with(&dirs, &mut |name: &str| {
        if name == DB {
            fs::write(&ready, b"")?;
            wait_for(&go)?;
        }
        Ok(())
    })
    .unwrap();
}
