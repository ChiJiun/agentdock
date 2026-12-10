//! Test helpers for files a test executes: a cargo-built helper under another name, and a
//! script (hook, remote helper) that git runs.
#![allow(dead_code)]

use std::path::Path;

/// Makes `src` (a `CARGO_BIN_EXE_*` binary) runnable as `dest`. `dest` must be under
/// `CARGO_TARGET_TMPDIR`, which is on the same volume as the target directory.
///
/// Unix: a hard link, never a copy, and no fallback to one. Copying opens `dest` for writing in
/// the test process; a child that another test thread forks meanwhile inherits that descriptor
/// and keeps it until its own exec, and Linux refuses to exec a file that is open for writing
/// (ETXTBSY), so the copy's first start fails at random (the `github_read` CI flake;
/// `fake_gh_copy_held_open_for_writing_cannot_start` shows the mechanism). A link opens nothing
/// for writing. Other platforms: a copy (std opens files non-inheritable on Windows, so a
/// spawned child never holds the copy open).
pub fn install_exe(src: &Path, dest: &Path) {
    #[cfg(unix)]
    std::fs::hard_link(src, dest).unwrap_or_else(|e| {
        panic!(
            "hard link {} -> {}: {e} (dest must be on the target directory's volume)",
            src.display(),
            dest.display()
        )
    });
    #[cfg(not(unix))]
    std::fs::copy(src, dest)
        .unwrap_or_else(|e| panic!("copy {} -> {}: {e}", src.display(), dest.display()));
}

/// Writes `body` to `path` (created or replaced) as an executable script that a test later has
/// git run. Unix: a `sh` child writes it from stdin and sets mode 755, so the test process only
/// ever holds the pipe, never a writable descriptor to the script (ETXTBSY, see [`install_exe`];
/// a link cannot help because the test writes this file itself). Other platforms: `fs::write`.
pub fn write_exec_script(path: &Path, body: &str) {
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::process::{Command, Stdio};
        let mut child = Command::new("sh")
            .args(["-c", r#"cat > "$0" && chmod 755 "$0""#])
            .arg(path)
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(body.as_bytes())
            .unwrap();
        let status = child.wait().unwrap();
        assert!(status.success(), "writing {}: {status}", path.display());
    }
    #[cfg(not(unix))]
    std::fs::write(path, body).unwrap_or_else(|e| panic!("write {}: {e}", path.display()));
}
