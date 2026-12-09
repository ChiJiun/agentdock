//! Test helper: puts a cargo-built helper executable under another name so a test can run it.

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
