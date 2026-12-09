//! P7-3 test helper: installs the fake `gh` (`agentdock-test-fake-gh`) into a directory together
//! with its script, and reads its call log back.

use std::path::{Path, PathBuf};

use serde_json::Value;

pub const FAKE_GH_BIN: &str = env!("CARGO_BIN_EXE_agentdock-test-fake-gh");

/// Installs the fake binary into `dir` as `gh` (`gh.exe` on Windows) and writes `script` next to
/// it.
pub fn install(dir: &Path, script: &Value) -> PathBuf {
    install_as(dir, "gh", script)
}

/// Like [`install`] with another file stem (`.exe` is added on Windows). Through
/// [`crate::exe::install_exe`] (a hard link on Unix, see there for ETXTBSY); the fake gh finds
/// its script and log through the directory it was started from (`current_exe`), so every test
/// still has its own.
pub fn install_as(dir: &Path, stem: &str, script: &Value) -> PathBuf {
    let dest = dir.join(if cfg!(windows) {
        format!("{stem}.exe")
    } else {
        stem.to_string()
    });
    crate::exe::install_exe(Path::new(FAKE_GH_BIN), &dest);
    write_script(dir, script);
    dest
}

/// A pid file written by a `pid_tree` rule: `(pid, start token)`, `None` while it is missing.
pub fn read_pid_file(dir: &Path, name: &str) -> Option<(u32, String)> {
    let text = std::fs::read_to_string(dir.join(name)).ok()?;
    let (pid, token) = text.trim().split_once(' ')?;
    Some((pid.parse().ok()?, token.to_string()))
}

/// Whether the process `pid` is still the one that wrote the pid file and has not exited.
///
/// PID reuse: on Linux the start time in `/proc/<pid>/stat` must equal the token the process
/// wrote itself, and a zombie (`Z`) or dead (`X`) entry counts as gone. On Windows (no start
/// token without unsafe code) the image name must equal `image` (each test installs the fake
/// under a name unique to its test process), so a reused pid of another program never counts.
pub fn process_alive(pid: u32, token: &str, image: &str) -> bool {
    #[cfg(windows)]
    {
        let _ = token;
        let out = std::process::Command::new("tasklist")
            .args(["/FI", &format!("PID eq {pid}"), "/FO", "CSV", "/NH"])
            .output()
            .unwrap();
        assert!(out.status.success(), "tasklist failed");
        let text = String::from_utf8_lossy(&out.stdout).to_ascii_lowercase();
        let row = format!("\"{}\",\"{pid}\"", image.to_ascii_lowercase());
        text.lines().any(|l| l.starts_with(&row))
    }
    #[cfg(unix)]
    {
        let _ = image;
        let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
            return false;
        };
        let Some((_, after)) = stat.rsplit_once(')') else {
            return false;
        };
        let fields: Vec<&str> = after.split_whitespace().collect();
        let state = fields.first().copied().unwrap_or("X");
        let start = fields.get(19).copied().unwrap_or("");
        !matches!(state, "Z" | "X") && start == token
    }
}

/// Replaces the script of an installed fake gh.
pub fn write_script(dir: &Path, script: &Value) {
    std::fs::write(
        dir.join("fake-gh.json"),
        serde_json::to_vec(script).unwrap(),
    )
    .unwrap();
}

/// One entry per call, oldest first; empty when gh was never called.
pub fn log(dir: &Path) -> Vec<Value> {
    std::fs::read_to_string(dir.join("fake-gh.log"))
        .unwrap_or_default()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

/// The argv of every logged call.
pub fn argvs(dir: &Path) -> Vec<Vec<String>> {
    log(dir)
        .iter()
        .map(|e| {
            e["argv"]
                .as_array()
                .unwrap()
                .iter()
                .map(|a| a.as_str().unwrap().to_string())
                .collect()
        })
        .collect()
}
