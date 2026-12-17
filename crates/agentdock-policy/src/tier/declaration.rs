//! The repository's policy declaration `.agentdock/policy.json` (P2-10 §5 step 4; format in
//! `docs/architecture/project-policy-file.md`). Untrusted input: read only when the main
//! checkout is trusted (P3-9), never through a link, at most [`MAX_DECLARATION_BYTES`].

use std::path::Path;

use agentdock_core::payload::project::{DeclarationState, DeclarationStatus, PolicyTier};
use agentdock_core::sha256_bytes;

use super::detect::{plain, read_no_follow, FileRead};
use crate::path_scope::WorkspaceScope;

pub const DECLARATION_PATH: &str = ".agentdock/policy.json";
pub const MAX_DECLARATION_BYTES: u64 = 16 * 1024;

/// Not IPC: the repository file's format (`docs/architecture/project-policy-file.md`).
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Declaration {
    pub schema_version: u32,
    pub tier: PolicyTier,
    pub reason: String,
}

const MAX_REASON_CHARS: usize = 500;

/// `main_checkout_trusted`: P2-10b passes `TrustGate::main_checkout_trusted(root)` (the
/// declaration is read from the main checkout only). Untrusted → not opened at all. A link at any
/// component, a non-file or a read error → `Invalid` without a hash; more than
/// [`MAX_DECLARATION_BYTES`] → `TooLarge`; bytes that are not a valid declaration → `Invalid`
/// with their hash.
pub fn read_declaration(
    scope: &WorkspaceScope,
    root: &Path,
    main_checkout_trusted: bool,
) -> (DeclarationState, Option<Declaration>) {
    read_declaration_with(scope, root, main_checkout_trusted, &mut |_| {})
}

/// `before_open` runs between the first path check and the open (a test swaps a directory).
fn read_declaration_with(
    scope: &WorkspaceScope,
    root: &Path,
    main_checkout_trusted: bool,
    before_open: &mut dyn FnMut(&Path),
) -> (DeclarationState, Option<Declaration>) {
    if !main_checkout_trusted {
        return (state(DeclarationStatus::NotReadUntrusted), None);
    }
    let Ok(base) = dunce::canonicalize(root) else {
        return (state(DeclarationStatus::Invalid), None);
    };
    let path = DECLARATION_PATH
        .split('/')
        .fold(plain(&base), |p, c| p.join(c));
    // Missing only when nothing is there; whatever is there goes through the no-follow read.
    match std::fs::symlink_metadata(&path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return (state(DeclarationStatus::Absent), None)
        }
        Err(_) => return (state(DeclarationStatus::Invalid), None),
        Ok(_) => {}
    }
    let bytes = match read_no_follow(scope, &path, MAX_DECLARATION_BYTES, before_open) {
        FileRead::Bytes(bytes) => bytes,
        FileRead::Missing => return (state(DeclarationStatus::Absent), None),
        FileRead::TooLarge => return (state(DeclarationStatus::TooLarge), None),
        FileRead::NotRegular | FileRead::Moved => return (state(DeclarationStatus::Invalid), None),
    };
    let sha256 = Some(sha256_bytes(&bytes));
    // A derived `Deserialize` also accepts the fields as an array (`[1, 4, "x"]`).
    let object = bytes.iter().find(|b| !b" \t\n\r".contains(b)) == Some(&b'{');
    match serde_json::from_slice::<Declaration>(&bytes) {
        Ok(decl) if object && decl.schema_version == 1 && reason_ok(&decl.reason) => (
            DeclarationState {
                status: DeclarationStatus::Valid,
                tier: Some(decl.tier),
                sha256,
            },
            Some(decl),
        ),
        _ => (
            DeclarationState {
                status: DeclarationStatus::Invalid,
                tier: None,
                sha256,
            },
            None,
        ),
    }
}

fn state(status: DeclarationStatus) -> DeclarationState {
    DeclarationState {
        status,
        tier: None,
        sha256: None,
    }
}

fn reason_ok(reason: &str) -> bool {
    (1..=MAX_REASON_CHARS).contains(&reason.trim().chars().count())
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    const TIER0: &[u8] = br#"{"schema_version": 1, "tier": 0, "reason": "Notes."}"#;

    fn tmp() -> tempfile::TempDir {
        tempfile::Builder::new()
            .prefix("agent dock 測試-")
            .tempdir()
            .unwrap()
    }

    #[cfg(unix)]
    fn link_dir(target: &Path, link: &Path) {
        std::os::unix::fs::symlink(target, link).unwrap();
    }

    #[cfg(windows)]
    fn link_dir(target: &Path, link: &Path) {
        junction::create(target, link).unwrap();
    }

    /// `.agentdock` becomes a link to a folder outside the root between the first path check and
    /// the open: the open goes through the link, and the check after the read discards it.
    #[test]
    fn declaration_behind_swapped_dir_invalid() {
        let repo = tmp();
        let outside = tmp();
        let dir = repo.path().join(".agentdock");
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(
            dir.join("policy.json"),
            br#"{"schema_version": 1, "tier": 4, "reason": "x"}"#,
        )
        .unwrap();
        std::fs::write(outside.path().join("policy.json"), TIER0).unwrap();
        let scope = WorkspaceScope::new(&[repo.path().to_path_buf()]).unwrap();
        let mut swapped = false;
        let (state, decl) = read_declaration_with(&scope, repo.path(), true, &mut |path| {
            assert!(path.ends_with(".agentdock/policy.json"));
            std::fs::rename(&dir, repo.path().join("old")).unwrap();
            link_dir(outside.path(), &dir);
            swapped = true;
        });
        assert!(swapped);
        assert_eq!(state.status, DeclarationStatus::Invalid);
        assert_eq!(state.tier, None);
        assert_eq!(state.sha256, None);
        assert!(decl.is_none());
    }

    /// `.agentdock` becomes a link to another folder inside the root between the first path check
    /// and the open: the open succeeds, but the path no longer resolves to itself, so what was
    /// read (a valid tier 0 here) is discarded.
    #[test]
    fn declaration_behind_dir_swapped_within_root_invalid() {
        let repo = tmp();
        let dir = repo.path().join(".agentdock");
        let other = repo.path().join("other");
        std::fs::create_dir(&dir).unwrap();
        std::fs::create_dir(&other).unwrap();
        std::fs::write(
            dir.join("policy.json"),
            br#"{"schema_version": 1, "tier": 4, "reason": "x"}"#,
        )
        .unwrap();
        std::fs::write(other.join("policy.json"), TIER0).unwrap();
        let scope = WorkspaceScope::new(&[repo.path().to_path_buf()]).unwrap();
        let mut swapped = false;
        let (state, decl) = read_declaration_with(&scope, repo.path(), true, &mut |_| {
            std::fs::rename(&dir, repo.path().join("old")).unwrap();
            link_dir(&other, &dir);
            swapped = true;
        });
        assert!(swapped);
        assert_eq!(state.status, DeclarationStatus::Invalid);
        assert_eq!(state.tier, None);
        assert_eq!(state.sha256, None);
        assert!(decl.is_none());
    }

    /// The last component becomes a link to a folder inside the root between the first path check
    /// and the open: the open itself must not follow it (nor read what is behind it).
    #[test]
    fn declaration_last_component_swapped_to_link_invalid() {
        let repo = tmp();
        let dir = repo.path().join(".agentdock");
        let other = repo.path().join("other");
        std::fs::create_dir(&dir).unwrap();
        std::fs::create_dir(&other).unwrap();
        std::fs::write(
            dir.join("policy.json"),
            br#"{"schema_version": 1, "tier": 4, "reason": "x"}"#,
        )
        .unwrap();
        std::fs::write(other.join("policy.json"), TIER0).unwrap();
        let scope = WorkspaceScope::new(&[repo.path().to_path_buf()]).unwrap();
        let mut swapped = false;
        let (state, decl) = read_declaration_with(&scope, repo.path(), true, &mut |path| {
            std::fs::remove_file(path).unwrap();
            link_dir(&other, path);
            swapped = true;
        });
        assert!(swapped);
        assert_eq!(state.status, DeclarationStatus::Invalid);
        assert_eq!(state.tier, None);
        assert_eq!(state.sha256, None);
        assert!(decl.is_none());
    }

    /// A parent that is a file: Unix reports `NotADirectory` (not `NotFound`), which is not
    /// "nothing is there".
    #[cfg(unix)]
    #[test]
    fn declaration_parent_that_is_a_file_is_invalid() {
        let repo = tmp();
        std::fs::write(repo.path().join(".agentdock"), b"x").unwrap();
        let scope = WorkspaceScope::new(&[repo.path().to_path_buf()]).unwrap();
        let (state, decl) = read_declaration(&scope, repo.path(), true);
        assert_eq!(state.status, DeclarationStatus::Invalid);
        assert_eq!(state.sha256, None);
        assert!(decl.is_none());
    }

    #[test]
    fn untrusted_root_is_not_opened() {
        let repo = tmp();
        std::fs::create_dir(repo.path().join(".agentdock")).unwrap();
        std::fs::write(repo.path().join(".agentdock").join("policy.json"), TIER0).unwrap();
        let scope = WorkspaceScope::new(&[repo.path().to_path_buf()]).unwrap();
        let mut opened = 0;
        let (state, _) = read_declaration_with(&scope, repo.path(), false, &mut |_| opened += 1);
        assert_eq!(state.status, DeclarationStatus::NotReadUntrusted);
        assert_eq!(opened, 0);
        let (state, _) = read_declaration_with(&scope, repo.path(), true, &mut |_| opened += 1);
        assert_eq!(state.status, DeclarationStatus::Valid);
        assert_eq!(opened, 1);
    }
}
