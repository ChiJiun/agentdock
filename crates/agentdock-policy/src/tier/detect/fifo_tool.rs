//! Test support only: creates a FIFO with the system `mkfifo` tool, because libc's `mkfifo`
//! needs `unsafe`, which this crate forbids. It lives outside `detect.rs` so that
//! `tier_module_spawns_no_process` still covers every line of the detector.

use std::path::Path;

pub(super) fn make(path: &Path) {
    let status = std::process::Command::new("mkfifo").arg(path).status();
    assert!(
        status.is_ok_and(|s| s.success()),
        "mkfifo {}",
        path.display()
    );
}
