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
//!    With [`PathIntent::Delete`], see "Delete" below for a last component that is a link.
//! 4. Containment is decided component by component against the canonical roots, by **exact**
//!    UTF-16 (Windows) or byte (Unix) equality; only the drive letter ignores case. Never by
//!    string `starts_with`.
//! 5. [`PathIntent::Delete`] on a root or on an ancestor of a root (which would delete the root
//!    with it, e.g. the directory above a nested root) is [`DenyReason::DeleteRoot`].
//!
//! # Delete
//!
//! Delete tools disagree on links. `rd /s /q <link>`, `Remove-Item <link>`, `rm -rf <link>` and
//! `std::fs::remove_dir` remove the link only; `del /s /q <link>` on Windows follows a symlink or
//! junction and deletes the files in its target; any tool given `<link>\`, `<link>/.` or
//! `<link>/..` acts on the target. The caller's tool is not known here, so a Delete is allowed
//! only when it is safe for all of them:
//!
//! * When the last component is a symlink or junction and the raw input does not end with a
//!   separator, `.` or `..`, the returned [`ScopedPath`] is the link itself (its parent is
//!   resolved, its name is kept as typed), so a caller that removes links without following them
//!   never removes the target. The link must be inside the roots, and its **target** is resolved
//!   fully and must be inside the roots and must not be a root or an ancestor of one: a target
//!   that is (an ancestor of) a root gives [`DenyReason::DeleteRoot`] (so `del /s /q
//!   <root>\self` cannot empty the root), any other target outside the roots gives
//!   [`DenyReason::ResolvesOutsideRoots`] (so `del /s /q <root>\out` cannot delete outside
//!   files). A dangling link, a link loop or an unreadable target fails closed with
//!   [`DenyReason::ResolvesOutsideRoots`] (or [`DenyReason::OutsideRoots`] when the input did not
//!   look inside a root), not with an ask: `del` would act on whatever the target becomes later,
//!   which cannot be checked now, so a user approval would approve an unknown path.
//! * When the input ends with a separator, `.` or `..`, the link is followed and the target is
//!   the path to delete, as for any other intent.
//! * Anything else is resolved fully, so `REPO` or `SUBROO~1` naming a root is still
//!   [`DenyReason::DeleteRoot`].
//!
//! # Case on Windows (ADR-0002 WT-9)
//!
//! Case-insensitive matching is done by the filesystem itself: canonicalization maps `c:\REPO`
//! to the real `C:\Repo`, so differently cased input reaches the same root. The canonical forms
//! are then compared exactly. Comparing with our own case folding would be wider than NTFS
//! (`char::to_lowercase` folds the Kelvin sign U+212A to `k`, while NTFS keeps `agentdocK` and
//! `agentdock` as two names) and wrong in case-sensitive directories (`fsutil file
//! setCaseSensitiveInfo`, WSL), where `REPO` and `repo` are different directories. A missing
//! component is appended as typed and therefore only matches a root component that is exactly
//! equal. Case folding is used only to pick the deny reason ([`DenyReason::ResolvesOutsideRoots`]
//! vs [`DenyReason::OutsideRoots`]).
//!
//! # Rules for callers
//!
//! * Use [`ScopedPath::as_path`], never the raw input. The decision is about the resolved path.
//! * [`ScopeDecision::Ask`] needs a user approval (P4-3). Never treat it as `Allow`.
//! * For [`PathIntent::Delete`] the returned path may be a symlink or junction: remove it with an
//!   operation that does not follow links (`remove_file` / `remove_dir` on the link itself). Its
//!   target was checked too (see "Delete"), but only at check time.
//! * A relative input cannot use `..` to climb above `base`, even if the result would still be
//!   inside a root (`../Cargo.toml` from `<root>/src` is [`DenyReason::ParentEscapesRoot`]). Pass
//!   an absolute path instead (relevant for the check runner, P6).
//! * Fail-closed denials reuse the fixed [`DenyReason`] set, so the reason is not always precise:
//!   a dangling link, a link loop, access denied or a name Windows rejects (`*`, `?`, `|`, control
//!   characters) gives [`DenyReason::ResolvesOutsideRoots`] (or [`DenyReason::OutsideRoots`]
//!   when the input did not even look inside a root).
//! * Network paths: UNC *input* (`\\server\share\x`) is always denied by the lexical rules. A
//!   path on a mapped drive (`Z:\x`) is not UNC text, so it passes the lexical rules and is
//!   canonicalized; Windows then normally returns the UNC form (`\\server\share\x`), and that form
//!   is what is compared with the roots. A root configured through the same mapped drive is
//!   canonicalized the same way and would match; a root on a local disk never matches. **Not
//!   verified**: no test covers network drives (there is no share in CI), and the exact form
//!   `dunce::canonicalize` returns for them was not checked.
//! * Long paths: when a canonical path is longer than the plain Windows form allows (about 260
//!   characters), `dunce` keeps the verbatim prefix, so [`ScopedPath::as_path`] starts with
//!   `\\?\` (`\\?\C:\...`). Rust's `std::fs` accepts it, but an external program (check runner,
//!   P6) may not, and `\\?\` disables Win32 normalization; pass it on knowingly.
//! * **TOCTOU.** Between `check` and use, an agent can replace a directory with a symlink or
//!   junction. Call `check` again right before use; when AgentDock writes a file itself, check the
//!   opened file again afterwards. Full protection needs handle-level APIs and is not implemented
//!   (`docs/tasks/README.md` "Not yet covered").
//! * **Re-check with the original input** (or a path relative to `base`), not with
//!   `ScopedPath::as_path()`: a long canonical path starts with `\\?\`, which the lexical rules
//!   deny as [`DenyReason::DevicePath`], so re-checking it always fails (closed).
//! * Hard links cannot be detected by path resolution: a hard link inside a root to a file
//!   outside it passes, and Read, Write and Delete through it act on that outside file. Not
//!   handled here.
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
/// roots. Only constructible by this module. Exceptions: missing components, and the last
/// component of a [`PathIntent::Delete`] of a symlink or junction (the link itself is not
/// canonicalized), are kept as typed.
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
    /// Delete intent on a root itself or on an ancestor of a root.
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

/// How components are compared.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Match {
    /// Containment: exact, except the drive letter.
    Exact,
    /// Deny reason only: case-folded on Windows (still exact on Unix).
    Folded,
}

/// The allowed roots, canonicalized once.
#[derive(Debug)]
pub struct WorkspaceScope {
    roots: Vec<PathBuf>,
    /// Exact keys of the canonical roots: the only keys that decide containment.
    root_keys: Vec<Keys>,
    /// Folded keys of the canonical roots and of the roots as given; only used to pick between
    /// the two "outside" deny reasons.
    reason_keys: Vec<Keys>,
}

impl WorkspaceScope {
    /// Roots must be existing directories given as absolute paths; each is canonicalized once
    /// (`dunce::canonicalize`). Duplicate and nested roots are allowed.
    pub fn new(roots: &[PathBuf]) -> Result<Self, DenyReason> {
        let mut scope = Self {
            roots: Vec::with_capacity(roots.len()),
            root_keys: Vec::with_capacity(roots.len()),
            reason_keys: Vec::with_capacity(roots.len() * 2),
        };
        for root in roots {
            if !root.is_absolute() {
                return Err(DenyReason::NotAbsolute);
            }
            let canonical = dunce::canonicalize(root).map_err(|_| DenyReason::RootMissing)?;
            if !std::fs::metadata(&canonical).is_ok_and(|m| m.is_dir()) {
                return Err(DenyReason::RootMissing);
            }
            scope.root_keys.push(path_keys(&canonical, Match::Exact));
            scope.reason_keys.push(path_keys(&canonical, Match::Folded));
            scope.reason_keys.push(path_keys(root, Match::Folded));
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
        let lexical_keys = path_keys(&lexical_path, Match::Folded);
        let looked_inside = self
            .reason_keys
            .iter()
            .any(|root| within(&lexical_keys, root));
        let outside = if looked_inside {
            DenyReason::ResolvesOutsideRoots
        } else {
            DenyReason::OutsideRoots
        };

        // 3. Resolve the deepest existing ancestor; re-append the missing components. A delete
        //    of a link returns the link itself, and its target is resolved separately (step 5).
        //    A trailing separator, `.` or `..` makes delete tools act through the link, so then
        //    the link is followed like for any other intent.
        let (resolved, missing, link_target) =
            if intent == PathIntent::Delete && !lex.ends_with_non_name {
                resolve_delete(&os_path, &outside)?
            } else {
                let (resolved, missing) = resolve(&os_path, &outside)?;
                (resolved, missing, None)
            };

        // 4. Exact component-wise containment; the most specific root wins.
        let keys = path_keys(&resolved, Match::Exact);
        let root_index = self
            .root_keys
            .iter()
            .enumerate()
            .filter(|(_, root)| within(&keys, root))
            .max_by_key(|(i, root)| (root.len(), std::cmp::Reverse(*i)))
            .map(|(i, _)| i)
            .ok_or(outside)?;

        // 5. Never delete a root, nor an ancestor of one (that deletes the root with it), e.g. the
        //    directory above a nested root. Exact component comparison; checked before any ask
        //    (8.3 or missing chain). For a link, its target must pass too, because some delete
        //    tools (`del /s /q <link>`) follow the link and delete the files in its target: the
        //    target must not be a root or an ancestor of one, and must be inside the roots.
        if intent == PathIntent::Delete {
            let target_keys = link_target.as_deref().map(|t| path_keys(t, Match::Exact));
            let hits_root = |k: &Keys| self.root_keys.iter().any(|root| within(root, k));
            if hits_root(&keys) || target_keys.as_ref().is_some_and(hits_root) {
                return Err(DenyReason::DeleteRoot);
            }
            if let Some(target_keys) = &target_keys {
                if !self.root_keys.iter().any(|root| within(target_keys, root)) {
                    return Err(DenyReason::ResolvesOutsideRoots);
                }
            }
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

/// Resolved delete target: the path to delete, the number of missing components, and for a link
/// the fully resolved link target.
type DeleteTarget = (PathBuf, usize, Option<PathBuf>);

/// Delete target. A symlink or junction (`FileType::is_symlink`, which on Windows covers every
/// name-surrogate reparse point) is returned as the link itself: only its parent is resolved and
/// the name is appended as typed (not in real casing), so the path to delete is never the
/// target. The target is resolved fully as well and returned for the caller to check; a dangling
/// target, a link loop or an unreadable target fails closed (`outside`). Anything else is
/// resolved fully like [`resolve`], so a differently cased or 8.3 spelling of a root still
/// resolves to that root and hits [`DenyReason::DeleteRoot`].
fn resolve_delete(path: &Path, outside: &DenyReason) -> Result<DeleteTarget, DenyReason> {
    let full = |path: &Path| resolve(path, outside).map(|(p, missing)| (p, missing, None));
    let (parent, name) = match (path.parent(), path.components().next_back()) {
        (Some(parent), Some(Component::Normal(name))) => (parent, name),
        // Unix `x/..` as the target: deleting it would delete `x`'s parent.
        (_, Some(Component::ParentDir)) => return Err(DenyReason::ParentEscapesRoot),
        // A drive or filesystem root: resolve it as is (never inside a root unless it is one).
        _ => return full(path),
    };
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => {
            // The link exists, so this follows it to the target (or fails).
            let (target, _) = resolve(path, outside)?;
            let (mut resolved, missing) = resolve(parent, outside)?;
            resolved.push(name);
            Ok((resolved, missing, Some(target)))
        }
        Ok(_) => full(path),
        Err(err) if err.kind() == ErrorKind::NotFound => full(path),
        Err(_) => Err(outside.clone()),
    }
}

/// `true` when `path` equals `root` or lies below it (whole components only).
fn within(path: &[Vec<u32>], root: &[Vec<u32>]) -> bool {
    !root.is_empty() && path.len() >= root.len() && path[..root.len()] == *root
}

fn path_keys(path: &Path, mode: Match) -> Keys {
    path.components()
        .map(|comp| match comp {
            // `C:`, `c:` and `\\?\C:` (long canonical paths) are the same drive.
            Component::Prefix(prefix) => match prefix.kind() {
                Prefix::Disk(d) | Prefix::VerbatimDisk(d) => {
                    str_key(&format!("{}:", char::from(d.to_ascii_uppercase())), false)
                }
                Prefix::UNC(server, share) | Prefix::VerbatimUNC(server, share) => {
                    let mut key = str_key(r"\\", false);
                    key.extend(os_key(server, mode));
                    key.extend(str_key(r"\", false));
                    key.extend(os_key(share, mode));
                    key
                }
                _ => os_key(prefix.as_os_str(), mode),
            },
            other => os_key(other.as_os_str(), mode),
        })
        .collect()
}

/// Comparison key of one component: exact UTF-16 units on Windows unless `mode` is
/// [`Match::Folded`]; always exact bytes elsewhere (Unix names are case-sensitive).
#[cfg(windows)]
fn os_key(s: &OsStr, mode: Match) -> Vec<u32> {
    use std::os::windows::ffi::OsStrExt;
    utf16_key(s.encode_wide(), mode == Match::Folded)
}

#[cfg(not(windows))]
fn os_key(s: &OsStr, _mode: Match) -> Vec<u32> {
    use std::os::unix::ffi::OsStrExt;
    s.as_bytes().iter().copied().map(u32::from).collect()
}

fn str_key(s: &str, case_insensitive: bool) -> Vec<u32> {
    utf16_key(s.encode_utf16(), case_insensitive)
}

/// Exact code points, or (deny reason only) ASCII and simple Unicode case folding
/// (`char::to_lowercase`), which is wider than NTFS. Unpaired surrogates (possible in Windows
/// names) are kept as distinct values above the Unicode range, never replaced.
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
            path_keys(Path::new(r"\\?\C:\Repo\a"), Match::Exact),
            path_keys(Path::new(r"c:\Repo\a"), Match::Exact)
        );
        assert_ne!(
            path_keys(Path::new(r"C:\repo"), Match::Exact),
            path_keys(Path::new(r"D:\repo"), Match::Exact)
        );
    }

    /// Containment never folds case beyond the drive letter (B1: NTFS keeps `agentdocK` with a
    /// Kelvin sign and `agentdock` apart, and case-sensitive directories keep `REPO` and `repo`).
    #[cfg(windows)]
    #[test]
    fn containment_is_exact_except_the_drive_letter() {
        let root = path_keys(Path::new(r"C:\work\agentdock"), Match::Exact);
        for other in [
            "C:\\work\\agentdoc\u{212A}\\x",
            r"C:\work\AGENTDOCK\x",
            r"C:\WORK\agentdock\x",
        ] {
            assert!(
                !within(&path_keys(Path::new(other), Match::Exact), &root),
                "{other:?}"
            );
            // The folded keys (deny reason only) do match.
            assert!(within(
                &path_keys(Path::new(other), Match::Folded),
                &path_keys(Path::new(r"C:\work\agentdock"), Match::Folded)
            ));
        }
        assert!(within(
            &path_keys(Path::new(r"c:\work\agentdock\x"), Match::Exact),
            &root
        ));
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
