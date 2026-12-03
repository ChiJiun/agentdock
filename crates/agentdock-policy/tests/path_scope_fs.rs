//! P4-1 adversarial tests against a real filesystem: symlinks, junctions, `..`, sibling prefixes.
//!
//! Layout (the temp dir name contains a space and CJK characters, CONVENTIONS section 5):
//! `<tmp>/repo` (the only root), `<tmp>/repo/src/a.rs`, `<tmp>/outside/secret.txt`, `<tmp>/repo-evil/a`.
//!
//! Creating symlinks on Windows needs Developer Mode or an elevated process (`windows-latest`
//! CI runs elevated). Without that privilege the symlink tests FAIL with an explanation; they
//! never pass silently. Set `AGENTDOCK_ALLOW_SYMLINK_SKIP=1` to turn that failure into an
//! explicit, printed skip (local use only; CI never sets it). Junctions need no privilege.

use std::fs;
use std::path::{Path, PathBuf};

use agentdock_policy::path_scope::{
    AskReason, DenyReason, PathIntent, ScopeDecision, ScopedPath, WorkspaceScope,
};

struct Fixture {
    _tmp: tempfile::TempDir,
    base: PathBuf,
    repo: PathBuf,
    outside: PathBuf,
    scope: WorkspaceScope,
}

fn fixture() -> Fixture {
    let tmp = tempfile::Builder::new()
        .prefix("agent dock 測試-")
        .tempdir()
        .unwrap();
    // Canonical long form: the runner's TEMP may be an 8.3 path (`C:\Users\RUNNER~1\...`).
    let base = dunce::canonicalize(tmp.path()).unwrap();
    let repo = base.join("repo");
    let outside = base.join("outside");
    fs::create_dir_all(repo.join("src")).unwrap();
    fs::write(repo.join("src").join("a.rs"), "inside").unwrap();
    fs::create_dir_all(&outside).unwrap();
    fs::write(outside.join("secret.txt"), "secret").unwrap();
    fs::create_dir_all(base.join("repo-evil")).unwrap();
    fs::write(base.join("repo-evil").join("a"), "evil").unwrap();
    let scope = WorkspaceScope::new(std::slice::from_ref(&repo)).unwrap();
    Fixture {
        _tmp: tmp,
        base,
        repo,
        outside,
        scope,
    }
}

fn text(p: &Path) -> &str {
    p.to_str().unwrap()
}

fn check(f: &Fixture, p: &Path, intent: PathIntent) -> ScopeDecision {
    f.scope.check(text(p), None, intent)
}

fn allowed(d: ScopeDecision) -> ScopedPath {
    match d {
        ScopeDecision::Allow(p) => p,
        other => panic!("expected Allow, got {other:?}"),
    }
}

/// `true` when the link exists; `false` only for an explicit, opted-in skip.
fn link_created(res: std::io::Result<()>, what: &str) -> bool {
    match res {
        Ok(()) => true,
        Err(err) if std::env::var("AGENTDOCK_ALLOW_SYMLINK_SKIP").as_deref() == Ok("1") => {
            eprintln!(
                "SKIPPED ({what}): cannot create symlink: {err} (AGENTDOCK_ALLOW_SYMLINK_SKIP=1)"
            );
            false
        }
        Err(err) => panic!(
            "cannot create symlink for {what}: {err}. On Windows enable Developer Mode or run \
             elevated; set AGENTDOCK_ALLOW_SYMLINK_SKIP=1 to skip explicitly"
        ),
    }
}

/// Directory link. Without the symlink privilege on Windows, falls back to an NTFS junction
/// (CONVENTIONS section 7) and says so; the escape logic is the same reparse-point resolution.
#[cfg(unix)]
fn symlink_dir(target: &Path, link: &Path, _what: &str) -> std::io::Result<()> {
    std::os::unix::fs::symlink(target, link)
}
#[cfg(windows)]
fn symlink_dir(target: &Path, link: &Path, what: &str) -> std::io::Result<()> {
    std::os::windows::fs::symlink_dir(target, link).or_else(|err| {
        eprintln!("NOTE ({what}): no symlink privilege ({err}); using an NTFS junction instead");
        junction::create(target, link)
    })
}
#[cfg(unix)]
fn symlink_file(target: &Path, link: &Path) -> std::io::Result<()> {
    std::os::unix::fs::symlink(target, link)
}
#[cfg(windows)]
fn symlink_file(target: &Path, link: &Path) -> std::io::Result<()> {
    std::os::windows::fs::symlink_file(target, link)
}

#[test]
fn inside_file_allowed() {
    let f = fixture();
    let target = f.repo.join("src").join("a.rs");
    let p = allowed(check(&f, &target, PathIntent::Read));
    assert_eq!(p.as_path(), target);
    assert_eq!(p.root_index(), 0);
    assert!(!text(p.as_path()).starts_with(r"\\?\"));
}

#[test]
fn new_file_in_existing_dir_allowed() {
    let f = fixture();
    let target = f.repo.join("src").join("new.rs");
    assert_eq!(
        allowed(check(&f, &target, PathIntent::Write)).as_path(),
        target
    );
}

#[test]
fn deep_new_path_asks() {
    let f = fixture();
    let target = f.repo.join("x").join("y").join("z.rs");
    assert_eq!(
        check(&f, &target, PathIntent::Write),
        ScopeDecision::Ask(AskReason::NonExistentParentChain)
    );
}

#[test]
fn deep_new_path_outside_is_denied_not_asked() {
    let f = fixture();
    let target = f.outside.join("x").join("y").join("z.rs");
    assert_eq!(
        check(&f, &target, PathIntent::Write),
        ScopeDecision::Deny(DenyReason::OutsideRoots)
    );
}

#[test]
fn sibling_prefix_is_outside() {
    let f = fixture();
    let target = f.base.join("repo-evil").join("a");
    assert_eq!(
        check(&f, &target, PathIntent::Read),
        ScopeDecision::Deny(DenyReason::OutsideRoots)
    );
}

#[test]
fn dotdot_out_of_root_denied() {
    let f = fixture();
    let input = format!("{}/../outside/a", text(&f.repo));
    assert_eq!(
        f.scope.check(&input, None, PathIntent::Read),
        ScopeDecision::Deny(DenyReason::OutsideRoots)
    );
}

#[cfg(windows)]
#[test]
fn case_insensitive_root_match() {
    let f = fixture();
    let lower_root = PathBuf::from(text(&f.repo).to_lowercase());
    let scope = WorkspaceScope::new(&[lower_root]).unwrap();
    let upper = text(&f.repo.join("src").join("a.rs")).to_uppercase();
    let p = allowed(scope.check(&upper, None, PathIntent::Read));
    assert_eq!(p.as_path(), f.repo.join("src").join("a.rs"));
}

#[cfg(unix)]
#[test]
fn case_sensitive_on_unix() {
    let f = fixture();
    let input = f.base.join("REPO").join("a");
    assert!(!matches!(
        check(&f, &input, PathIntent::Read),
        ScopeDecision::Allow(_)
    ));
}

#[test]
fn relative_with_base() {
    let f = fixture();
    let base = allowed(check(&f, &f.repo, PathIntent::Cwd));
    let p = allowed(f.scope.check("src/a.rs", Some(&base), PathIntent::Read));
    assert_eq!(p.as_path(), f.repo.join("src").join("a.rs"));
}

#[test]
fn relative_without_base_denied() {
    let f = fixture();
    assert_eq!(
        f.scope.check("src/a.rs", None, PathIntent::Read),
        ScopeDecision::Deny(DenyReason::NotAbsolute)
    );
}

#[test]
fn symlink_dir_escape_denied() {
    let f = fixture();
    let link = f.repo.join("link");
    let what = "symlink_dir_escape_denied";
    if !link_created(symlink_dir(&f.outside, &link, what), what) {
        return;
    }
    assert_eq!(
        check(&f, &link.join("secret"), PathIntent::Read),
        ScopeDecision::Deny(DenyReason::ResolvesOutsideRoots)
    );
}

#[test]
fn symlink_file_escape_denied() {
    let f = fixture();
    let link = f.repo.join("f");
    let target = f.outside.join("secret.txt");
    if !link_created(symlink_file(&target, &link), "symlink_file_escape_denied") {
        return;
    }
    assert_eq!(
        check(&f, &link, PathIntent::Write),
        ScopeDecision::Deny(DenyReason::ResolvesOutsideRoots)
    );
}

#[cfg(windows)]
#[test]
fn junction_escape_denied() {
    let f = fixture();
    let j = f.repo.join("j");
    junction::create(&f.outside, &j).unwrap();
    assert!(j.is_dir());
    assert_eq!(
        check(&f, &j.join("secret"), PathIntent::Read),
        ScopeDecision::Deny(DenyReason::ResolvesOutsideRoots)
    );
    assert_eq!(
        check(&f, &j.join("secret.txt"), PathIntent::Write),
        ScopeDecision::Deny(DenyReason::ResolvesOutsideRoots)
    );
}

#[test]
fn symlink_inside_root_allowed() {
    let f = fixture();
    let link = f.repo.join("l");
    let what = "symlink_inside_root_allowed";
    if !link_created(symlink_dir(&f.repo.join("src"), &link, what), what) {
        return;
    }
    let p = allowed(check(&f, &link.join("a.rs"), PathIntent::Read));
    assert_eq!(p.as_path(), f.repo.join("src").join("a.rs"));
}

#[test]
fn delete_root_denied() {
    let f = fixture();
    assert_eq!(
        check(&f, &f.repo, PathIntent::Delete),
        ScopeDecision::Deny(DenyReason::DeleteRoot)
    );
    // The same root is fine as a cwd or for reading.
    assert!(matches!(
        check(&f, &f.repo, PathIntent::Cwd),
        ScopeDecision::Allow(_)
    ));
}

#[test]
fn dangling_symlink_denied() {
    let f = fixture();
    let link = f.repo.join("dangling");
    let target = f.outside.join("missing.txt");
    if !link_created(symlink_file(&target, &link), "dangling_symlink_denied") {
        return;
    }
    // Writing through the link would create `<tmp>/outside/missing.txt`.
    assert_eq!(
        check(&f, &link, PathIntent::Write),
        ScopeDecision::Deny(DenyReason::ResolvesOutsideRoots)
    );
}

#[test]
fn symlink_loop_denied() {
    let f = fixture();
    let a = f.repo.join("loop_a");
    let b = f.repo.join("loop_b");
    let what = "symlink_loop_denied";
    if !link_created(symlink_dir(&b, &a, what), what)
        || !link_created(symlink_dir(&a, &b, what), what)
    {
        return;
    }
    assert!(matches!(
        check(&f, &a.join("x"), PathIntent::Write),
        ScopeDecision::Deny(_)
    ));
}

/// Unix resolves `..` physically (after following `link`), so the check must too.
#[cfg(unix)]
#[test]
fn unix_dotdot_after_symlink_is_resolved_physically() {
    let f = fixture();
    fs::create_dir_all(f.outside.join("sub")).unwrap();
    let link = f.repo.join("link");
    std::os::unix::fs::symlink(f.outside.join("sub"), &link).unwrap();
    let input = format!("{}/../secret.txt", text(&link));
    // What the OS does with the raw string:
    assert_eq!(fs::read_to_string(&input).unwrap(), "secret");
    assert_eq!(
        f.scope.check(&input, None, PathIntent::Read),
        ScopeDecision::Deny(DenyReason::ResolvesOutsideRoots)
    );
}

/// Win32 collapses `..` lexically before following the junction, so the check does the same.
#[cfg(windows)]
#[test]
fn windows_dotdot_after_junction_is_lexical() {
    let f = fixture();
    fs::create_dir_all(f.outside.join("sub")).unwrap();
    let j = f.repo.join("j");
    junction::create(f.outside.join("sub"), &j).unwrap();
    let input = format!(r"{}\..\src\a.rs", text(&j));
    // What the OS does with the raw string:
    assert_eq!(fs::read_to_string(&input).unwrap(), "inside");
    let p = allowed(f.scope.check(&input, None, PathIntent::Read));
    assert_eq!(p.as_path(), f.repo.join("src").join("a.rs"));
}

/// Names Win32 rejects (wildcards, pipes, control characters) fail closed instead of being
/// treated as "missing" components.
#[cfg(windows)]
#[test]
fn invalid_windows_names_denied() {
    let f = fixture();
    for name in ["*.rs", "a?b", "a|b", "a<b", "a\"b", "a\u{1}b"] {
        let input = format!(r"{}\src\{name}", text(&f.repo));
        assert!(
            matches!(
                f.scope.check(&input, None, PathIntent::Write),
                ScopeDecision::Deny(_)
            ),
            "{input:?}"
        );
    }
}

#[test]
fn missing_root_is_rejected() {
    let f = fixture();
    assert!(matches!(
        WorkspaceScope::new(&[f.base.join("no-such-root")]),
        Err(DenyReason::RootMissing)
    ));
}
