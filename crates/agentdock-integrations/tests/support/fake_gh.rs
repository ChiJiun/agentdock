//! P7-3 test helper: installs the fake `gh` (`agentdock-test-fake-gh`) into a directory together
//! with its script, and reads its call log back.

use std::path::{Path, PathBuf};

use serde_json::Value;

pub const FAKE_GH_BIN: &str = env!("CARGO_BIN_EXE_agentdock-test-fake-gh");

/// Copies the fake binary into `dir` as `gh` (`gh.exe` on Windows) and writes `script` next to it.
pub fn install(dir: &Path, script: &Value) -> PathBuf {
    let dest = dir.join(if cfg!(windows) { "gh.exe" } else { "gh" });
    std::fs::copy(FAKE_GH_BIN, &dest).unwrap();
    write_script(dir, script);
    dest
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
