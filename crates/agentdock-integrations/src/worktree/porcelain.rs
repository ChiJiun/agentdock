//! Pure parser for `git worktree list --porcelain -z` (P5-2).
//!
//! Fields are separated by NUL and records by an empty field. Known fields: `worktree <path>`,
//! `HEAD <sha>`, `branch <ref>`, `bare`, `detached`, `locked[ <reason>]` and
//! `prunable[ <reason>]`; unknown fields (newer git) are ignored. Paths are kept verbatim (Git
//! for Windows prints forward slashes); callers normalize before comparing.

use std::path::PathBuf;

/// One registered worktree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Registered {
    pub path: PathBuf,
    pub head: Option<String>,
    /// Full ref name (`refs/heads/...`); `None` when detached or bare.
    pub branch: Option<String>,
    pub bare: bool,
    pub detached: bool,
    pub locked: bool,
    pub prunable: bool,
}

/// Parses the whole output. Fields before the first `worktree` line are ignored.
pub fn parse_porcelain_z(stdout: &[u8]) -> Vec<Registered> {
    let mut out = Vec::new();
    let mut current: Option<Registered> = None;
    for field in stdout.split(|b| *b == 0) {
        if field.is_empty() {
            out.extend(current.take());
            continue;
        }
        if let Some(path) = field.strip_prefix(b"worktree ") {
            out.extend(current.take());
            current = Some(Registered {
                path: bytes_to_path(path),
                head: None,
                branch: None,
                bare: false,
                detached: false,
                locked: false,
                prunable: false,
            });
            continue;
        }
        let Some(rec) = current.as_mut() else {
            continue;
        };
        if let Some(head) = field.strip_prefix(b"HEAD ") {
            rec.head = Some(String::from_utf8_lossy(head).into_owned());
        } else if let Some(branch) = field.strip_prefix(b"branch ") {
            rec.branch = Some(String::from_utf8_lossy(branch).into_owned());
        } else if field == b"bare" {
            rec.bare = true;
        } else if field == b"detached" {
            rec.detached = true;
        } else if is_flag(field, b"locked") {
            rec.locked = true;
        } else if is_flag(field, b"prunable") {
            rec.prunable = true;
        }
    }
    out.extend(current);
    out
}

/// `name` alone or `name <reason>`.
fn is_flag(field: &[u8], name: &[u8]) -> bool {
    field == name
        || field
            .strip_prefix(name)
            .is_some_and(|rest| rest.first() == Some(&b' '))
}

#[cfg(unix)]
fn bytes_to_path(bytes: &[u8]) -> PathBuf {
    use std::os::unix::ffi::OsStrExt;
    PathBuf::from(std::ffi::OsStr::from_bytes(bytes))
}

#[cfg(not(unix))]
fn bytes_to_path(bytes: &[u8]) -> PathBuf {
    // Git for Windows prints paths as UTF-8.
    PathBuf::from(String::from_utf8_lossy(bytes).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use agentdock_core::ids::TaskId;

    #[test]
    fn parses_two_records_with_branch_and_detached() {
        let raw = b"worktree /r\0HEAD 1111111111111111111111111111111111111111\0branch refs/heads/main\0\0worktree /r.worktrees/task-0123456789ab\0HEAD 2222222222222222222222222222222222222222\0detached\0\0";
        let v = parse_porcelain_z(raw);
        assert_eq!(v.len(), 2);
        assert_eq!(v[0].path, PathBuf::from("/r"));
        assert_eq!(
            v[0].head.as_deref(),
            Some("1111111111111111111111111111111111111111")
        );
        assert_eq!(v[0].branch.as_deref(), Some("refs/heads/main"));
        assert!(!v[0].detached && !v[0].bare && !v[0].locked && !v[0].prunable);
        assert_eq!(v[1].path, PathBuf::from("/r.worktrees/task-0123456789ab"));
        assert!(v[1].detached && v[1].branch.is_none());
    }

    #[test]
    fn parses_locked_and_prunable_with_reason() {
        let raw = b"worktree /r\0bare\0\0worktree /a b/\xe6\xb8\xac\0HEAD 3333333333333333333333333333333333333333\0branch refs/heads/x\0locked reason text\0\0worktree /c\0HEAD 4444444444444444444444444444444444444444\0detached\0locked\0prunable gitdir file points to non-existent location\0\0worktree /d\0prunable\0lockedness\0\0";
        let v = parse_porcelain_z(raw);
        assert_eq!(v.len(), 4);
        assert!(v[0].bare && v[0].head.is_none());
        assert_eq!(v[1].path, PathBuf::from("/a b/測"));
        assert!(v[1].locked && !v[1].prunable);
        assert_eq!(v[1].branch.as_deref(), Some("refs/heads/x"));
        assert!(v[2].locked && v[2].prunable && v[2].detached);
        // `lockedness` is an unknown field, not `locked <reason>`.
        assert!(v[3].prunable && !v[3].locked);
    }

    #[test]
    fn empty_input_is_empty() {
        assert!(parse_porcelain_z(b"").is_empty());
        assert!(parse_porcelain_z(b"\0\0").is_empty());
        // A record without the closing empty field is still returned.
        assert_eq!(
            parse_porcelain_z(b"worktree /r\0branch refs/heads/m").len(),
            1
        );
    }

    #[test]
    fn slug_is_stable_12_hex() {
        let id = TaskId::parse("tsk_01JD0000000000000000000000").unwrap();
        let a = crate::worktree::slug_for_task(&id);
        assert_eq!(a, crate::worktree::slug_for_task(&id.clone()));
        assert_eq!(a.len(), 12);
        assert!(a.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')));
        // First 12 hex characters of sha256("tsk_01JD0000000000000000000000").
        assert_eq!(a, EXPECTED_SLUG);
        let other = crate::worktree::slug_for_task(&TaskId::generate());
        assert_ne!(a, other);
    }

    /// Computed independently: `printf %s tsk_01JD0000000000000000000000 | sha256sum | cut -c1-12`.
    const EXPECTED_SLUG: &str = "3042b6f15b0b";
}
