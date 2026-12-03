//! Workspace path scope (P4-1, issue #8 requirement 2, ADR-0002 APR-4/APR-5/WT-9).
//!
//! [`WorkspaceScope::check`] decides whether AgentDock may use a path (session cwd, check runner
//! cwd, worktree paths, ACP permission `locations`, future `fs/*`):
//!
//! 1. [`lexical::lexical_check`] rules on the **raw** string, before any filesystem call (device
//!    and UNC paths, ADS, trailing dots/spaces, reserved device names, 8.3 short names, `..`
//!    above the start). Windows rules apply on Windows only.
//! 2. Relative inputs are joined to `base` (the session cwd, itself a [`ScopedPath`]).
//! 3. The deepest existing ancestor is resolved with `dunce::canonicalize` (symlinks and
//!    junctions; no `\\?\` prefix where avoidable); missing components are appended again.
//! 4. Containment is decided component by component against the canonical roots
//!    (case-insensitive on Windows, case-sensitive elsewhere). Never by string `starts_with`.
//!
//! # Rules for callers
//!
//! * Use [`ScopedPath::as_path`], never the raw input. The decision is about the resolved path.
//! * [`ScopeDecision::Ask`] needs a user approval (P4-3). Never treat it as `Allow`.
//! * **TOCTOU.** Between `check` and use, an agent can replace a directory with a symlink or
//!   junction. Call `check` again right before use; when AgentDock writes a file itself, check the
//!   opened file again afterwards. Full protection needs handle-level APIs and is not implemented
//!   (`docs/tasks/README.md` "Not yet covered").
//! * Hard links cannot be detected by path resolution: a hard link inside a root to a file
//!   outside it passes. Not handled here.
//!
//! # Platform semantics
//!
//! * Windows collapses `..` lexically before touching the filesystem, so the check does too.
//!   Unix resolves `..` after following symlinks, so on Unix the existing part is canonicalized
//!   with its `..` components kept (`<root>/link/../x` is judged where the kernel would open it).
//! * Any filesystem error other than "not found" while locating the existing ancestor, and any
//!   canonicalization failure (dangling link, link loop, access denied), fails closed.
//! * More than one missing trailing component gives [`AskReason::NonExistentParentChain`]; a deny
//!   always wins over an ask.

use std::ffi::{OsStr, OsString};
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf, Prefix};

pub mod lexical;

/// What the caller intends to do with the path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PathIntent {
    Read,
    Write,
    Delete,
    Cwd,
}

/// A path that passed the scope check: absolute, canonical for its existing part (no `\\?\`
/// prefix unless the path is too long for the plain form, real casing) and inside one of the
/// roots. Only constructible by this module.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScopedPath {
    path: PathBuf,
    root_index: usize,
}

impl ScopedPath {
    pub fn as_path(&self) -> &Path {
        &self.path
    }

    /// Index into [`WorkspaceScope::roots`] of the most specific (longest) root that contains
    /// the path; the lowest index on a tie.
    pub fn root_index(&self) -> usize {
        self.root_index
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DenyReason {
    NotAbsolute,
    OutsideRoots,
    DevicePath,
    UncPath,
    AlternateDataStream,
    TrailingDotOrSpace,
    ReservedDeviceName,
    ParentEscapesRoot,
    NulByte,
    TooLong,
    RootMissing,
    ResolvesOutsideRoots,
    /// Delete intent on a root itself.
    DeleteRoot,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AskReason {
    ShortName83,
    NonExistentParentChain,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScopeDecision {
    Allow(ScopedPath),
    Ask(AskReason),
    Deny(DenyReason),
}

/// One comparison key per path component.
type Keys = Vec<Vec<u32>>;

/// The allowed roots, canonicalized once.
#[derive(Debug)]
pub struct WorkspaceScope {
    roots: Vec<PathBuf>,
    root_keys: Vec<Keys>,
    /// Keys of the roots as given; only used to pick between the two "outside" deny reasons.
    given_keys: Vec<Keys>,
}

impl WorkspaceScope {
    /// Roots must be existing directories given as absolute paths; each is canonicalized once
    /// (`dunce::canonicalize`). Duplicate and nested roots are allowed.
    pub fn new(roots: &[PathBuf]) -> Result<Self, DenyReason> {
        let mut scope = Self {
            roots: Vec::with_capacity(roots.len()),
            root_keys: Vec::with_capacity(roots.len()),
            given_keys: Vec::with_capacity(roots.len()),
        };
        for root in roots {
            if !root.is_absolute() {
                return Err(DenyReason::NotAbsolute);
            }
            let canonical = dunce::canonicalize(root).map_err(|_| DenyReason::RootMissing)?;
            if !std::fs::metadata(&canonical).is_ok_and(|m| m.is_dir()) {
                return Err(DenyReason::RootMissing);
            }
            scope.root_keys.push(path_keys(&canonical));
            scope.given_keys.push(path_keys(root));
            scope.roots.push(canonical);
        }
        Ok(scope)
    }

    /// `base` is the session cwd used for relative inputs (APR-4); it must itself be a
    /// [`ScopedPath`]. The result is computed from the resolved path, so a `base` from another
    /// scope cannot widen this one.
    pub fn check(
        &self,
        input: &str,
        base: Option<&ScopedPath>,
        intent: PathIntent,
    ) -> ScopeDecision {
        match self.decide(input, base, intent) {
            Ok(decision) => decision,
            Err(reason) => ScopeDecision::Deny(reason),
        }
    }

    /// The canonical roots, in the order given to [`WorkspaceScope::new`].
    pub fn roots(&self) -> &[PathBuf] {
        &self.roots
    }

    fn decide(
        &self,
        input: &str,
        base: Option<&ScopedPath>,
        intent: PathIntent,
    ) -> Result<ScopeDecision, DenyReason> {
        if input.is_empty() {
            return Err(DenyReason::NotAbsolute);
        }
        // 1. Lexical rules on the raw input, before any filesystem call.
        let lex = lexical::analyze(input, cfg!(windows))?;

        // 2. The path the OS would open, and the lexically normalized one.
        let (os_path, lexical_path) = if lex.absolute {
            (
                absolute_path(&lex.os_components),
                absolute_path(&lex.components),
            )
        } else {
            let base = base.ok_or(DenyReason::NotAbsolute)?.as_path();
            (
                join_all(base, &lex.os_components),
                join_all(base, &lex.components),
            )
        };
        let lexical_keys = path_keys(&lexical_path);
        let looked_inside = self
            .root_keys
            .iter()
            .chain(&self.given_keys)
            .any(|root| within(&lexical_keys, root));
        let outside = if looked_inside {
            DenyReason::ResolvesOutsideRoots
        } else {
            DenyReason::OutsideRoots
        };

        // 3. Resolve the deepest existing ancestor; re-append the missing components.
        let (resolved, missing) = resolve(&os_path, &outside)?;

        // 4. Component-wise containment; the most specific root wins.
        let keys = path_keys(&resolved);
        let root_index = self
            .root_keys
            .iter()
            .enumerate()
            .filter(|(_, root)| within(&keys, root))
            .max_by_key(|(i, root)| (root.len(), std::cmp::Reverse(*i)))
            .map(|(i, _)| i)
            .ok_or(outside)?;

        // 5. Never delete a root.
        if intent == PathIntent::Delete && self.root_keys.contains(&keys) {
            return Err(DenyReason::DeleteRoot);
        }
        if lex.short_name {
            return Ok(ScopeDecision::Ask(AskReason::ShortName83));
        }
        if missing > 1 {
            return Ok(ScopeDecision::Ask(AskReason::NonExistentParentChain));
        }
        Ok(ScopeDecision::Allow(ScopedPath {
            path: resolved,
            root_index,
        }))
    }
}

/// Builds an absolute path from lexical components (`C:` or `/` first).
fn absolute_path(components: &[String]) -> PathBuf {
    let mut path = match components.split_first() {
        Some((first, _)) if first == "/" => PathBuf::from("/"),
        Some((drive, _)) => PathBuf::from(format!("{drive}\\")),
        None => PathBuf::new(),
    };
    for comp in components.iter().skip(1) {
        path.push(comp);
    }
    path
}

fn join_all(base: &Path, components: &[String]) -> PathBuf {
    let mut path = base.to_path_buf();
    for comp in components {
        path.push(comp);
    }
    path
}

/// Canonicalizes the deepest existing ancestor of `path` and re-appends the missing components.
/// Returns the resolved path and the number of missing components.
fn resolve(path: &Path, outside: &DenyReason) -> Result<(PathBuf, usize), DenyReason> {
    let mut existing = path.to_path_buf();
    let mut missing: Vec<OsString> = Vec::new();
    loop {
        match std::fs::symlink_metadata(&existing) {
            Ok(_) => break,
            Err(err) if err.kind() == ErrorKind::NotFound => {}
            // Access denied, link loop, invalid name ...: the real target is unknown.
            Err(_) => return Err(outside.clone()),
        }
        match existing.components().next_back() {
            Some(Component::Normal(name)) => missing.push(name.to_os_string()),
            // Unix `missing/..`: the kernel would fail, and a lexical guess could skip a link.
            Some(Component::ParentDir) => return Err(DenyReason::ParentEscapesRoot),
            // A drive or filesystem root that does not exist.
            _ => return Err(DenyReason::OutsideRoots),
        }
        existing.pop();
    }
    // Dangling links, link loops and unreadable targets fail here.
    let mut resolved = dunce::canonicalize(&existing).map_err(|_| outside.clone())?;
    let count = missing.len();
    for name in missing.into_iter().rev() {
        resolved.push(name);
    }
    Ok((resolved, count))
}

/// `true` when `path` equals `root` or lies below it (whole components only).
fn within(path: &[Vec<u32>], root: &[Vec<u32>]) -> bool {
    !root.is_empty() && path.len() >= root.len() && path[..root.len()] == *root
}

fn path_keys(path: &Path) -> Keys {
    path.components()
        .map(|comp| match comp {
            // `C:` and `\\?\C:` (long canonical paths) are the same drive.
            Component::Prefix(prefix) => match prefix.kind() {
                Prefix::Disk(d) | Prefix::VerbatimDisk(d) => {
                    str_key(&format!("{}:", char::from(d)), true)
                }
                Prefix::UNC(server, share) | Prefix::VerbatimUNC(server, share) => {
                    let mut key = str_key(r"\\", true);
                    key.extend(os_key(server));
                    key.extend(str_key(r"\", true));
                    key.extend(os_key(share));
                    key
                }
                _ => os_key(prefix.as_os_str()),
            },
            other => os_key(other.as_os_str()),
        })
        .collect()
}

/// Comparison key of one component: case-folded on Windows (WT-9), exact bytes elsewhere.
#[cfg(windows)]
fn os_key(s: &OsStr) -> Vec<u32> {
    use std::os::windows::ffi::OsStrExt;
    utf16_key(s.encode_wide(), true)
}

#[cfg(not(windows))]
fn os_key(s: &OsStr) -> Vec<u32> {
    use std::os::unix::ffi::OsStrExt;
    s.as_bytes().iter().copied().map(u32::from).collect()
}

fn str_key(s: &str, case_insensitive: bool) -> Vec<u32> {
    utf16_key(s.encode_utf16(), case_insensitive)
}

/// ASCII and simple Unicode case folding (`char::to_lowercase`). Unpaired surrogates (possible
/// in Windows names) are kept as distinct values above the Unicode range, never replaced.
fn utf16_key(units: impl Iterator<Item = u16>, case_insensitive: bool) -> Vec<u32> {
    let mut key = Vec::new();
    for unit in char::decode_utf16(units) {
        match unit {
            Ok(c) if case_insensitive => key.extend(c.to_lowercase().map(u32::from)),
            Ok(c) => key.push(u32::from(c)),
            Err(e) => key.push(0x11_0000 + u32::from(e.unpaired_surrogate())),
        }
    }
    key
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys(parts: &[&str], ci: bool) -> Keys {
        parts.iter().map(|p| str_key(p, ci)).collect()
    }

    #[test]
    fn sibling_with_common_string_prefix_is_not_within() {
        let root = keys(&["/", "work", "repo"], false);
        assert!(!within(
            &keys(&["/", "work", "repo-evil", "a"], false),
            &root
        ));
        assert!(!within(&keys(&["/", "work", "rep"], false), &root));
        assert!(!within(&keys(&["/", "work"], false), &root));
        assert!(within(&keys(&["/", "work", "repo"], false), &root));
        assert!(within(&keys(&["/", "work", "repo", "a"], false), &root));
        let no_root: Keys = Vec::new();
        assert!(!within(&keys(&["/"], false), &no_root));
    }

    #[test]
    fn case_folding_only_when_requested() {
        let root = keys(&["C:", "\\", "Work", "Repo"], true);
        assert!(within(
            &keys(&["c:", "\\", "WORK", "repo", "x"], true),
            &root
        ));
        // Simple Unicode folding (Windows).
        assert!(within(
            &keys(&["c:", "\\", "work", "repo", "ÉTÉ"], true),
            &keys(&["C:", "\\", "WORK", "REPO", "été"], true)
        ));
        // Case-sensitive (Unix).
        let unix_root = keys(&["/", "work", "repo"], false);
        assert!(!within(
            &keys(&["/", "work", "REPO", "a"], false),
            &unix_root
        ));
    }

    #[test]
    fn unpaired_surrogates_stay_distinct() {
        let lone = utf16_key([0xD800u16].into_iter(), true);
        let replacement = str_key("\u{FFFD}", true);
        assert_ne!(lone, replacement);
    }

    #[cfg(windows)]
    #[test]
    fn verbatim_and_plain_drive_prefixes_compare_equal() {
        assert_eq!(
            path_keys(Path::new(r"\\?\C:\Repo\a")),
            path_keys(Path::new(r"c:\repo\A"))
        );
        assert_ne!(
            path_keys(Path::new(r"C:\repo")),
            path_keys(Path::new(r"D:\repo"))
        );
    }

    #[test]
    fn absolute_path_builds_from_components() {
        let comps = |v: &[&str]| v.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        assert_eq!(
            absolute_path(&comps(&["/", "a", "b"])),
            PathBuf::from("/a/b")
        );
        assert_eq!(
            absolute_path(&comps(&["C:", "a"])),
            PathBuf::from("C:\\").join("a")
        );
    }
}
