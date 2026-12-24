//! The single-host lock is released when the owning process dies. Its own test binary: the spawned
//! child must not share a process with tests that close and reopen a store (#225).

use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdout, Command, Stdio};
use std::time::{Duration, Instant};

use agentdock_core::AuthorityId;
use agentdock_store::{Error, OpenOptions, Store};
use tempfile::TempDir;

fn temp() -> TempDir {
    tempfile::Builder::new()
        .prefix("agent dock 測試-")
        .tempdir()
        .unwrap()
}

fn db_path(dir: &TempDir) -> PathBuf {
    dir.path().join("事件 store.db")
}

fn opts(path: &Path) -> OpenOptions {
    OpenOptions {
        path: path.to_path_buf(),
        authority: AuthorityId::local(),
    }
}

/// Retries while the OS has not yet released a dead process's lock (Windows may be late).
fn open_retrying(path: &Path) -> Store {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        match Store::open(opts(path)) {
            Ok(store) => return store,
            Err(Error::AlreadyOpen) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(e) => panic!("reopen failed: {e:?}"),
        }
    }
}

/// The append-loop child; killed on drop so a failing test leaves no process behind.
struct AppendLoop {
    child: Child,
    out: BufReader<ChildStdout>,
}

impl AppendLoop {
    fn spawn(db: &Path) -> AppendLoop {
        let mut child = Command::new(env!("CARGO_BIN_EXE_agentdock-store-append-loop"))
            .arg(db)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap();
        let out = BufReader::new(child.stdout.take().unwrap());
        AppendLoop { child, out }
    }

    fn next_seq(&mut self) -> u64 {
        let mut line = String::new();
        assert!(self.out.read_line(&mut line).unwrap() > 0, "child exited");
        line.trim().parse().unwrap()
    }
}

impl Drop for AppendLoop {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn lock_released_when_process_dies() {
    let dir = temp();
    let path = db_path(&dir);
    let mut child = AppendLoop::spawn(&path);
    let printed = child.next_seq();
    assert!(matches!(Store::open(opts(&path)), Err(Error::AlreadyOpen)));
    child.child.kill().unwrap();
    child.child.wait().unwrap();
    let store = open_retrying(&path);
    assert!(store.head_seq(&AuthorityId::local()).unwrap() >= printed);
}
