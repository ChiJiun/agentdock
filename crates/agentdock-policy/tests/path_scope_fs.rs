//! P4-1 adversarial tests against a real filesystem: symlinks, junctions, `..`, sibling prefixes.
//!
//! Layout (the temp dir name contains a space and CJK characters, CONVENTIONS section 5):
//! `<tmp>/repo` (the only root), `<tmp>/repo/src/a.rs`, `<tmp>/outside/secret.txt`, `<tmp>/repo-evil/a`.
//!
//! Creating symlinks on Windows needs Developer Mode or an elevated process (`windows-latest`
//! CI runs elevated). Without that privilege the symlink tests FAIL with an explanation; they
//! never pass silently. Set `AGENTDOCK_ALLOW_SYMLINK_SKIP=1` to turn that failure into an
//! explicit, printed skip (local use only; CI never sets it). Junctions need no privilege.
//! `case_sensitive_parent_sibling_denied` runs `fsutil file setCaseSensitiveInfo`; when that
//! fails the test fails, unless `AGENTDOCK_ALLOW_CASE_SENSITIVE_SKIP=1` asks for a printed skip.
//! `delete_root_by_short_name_denied` needs 8.3 name generation on the temp volume; without it
//! the test fails unless `AGENTDOCK_ALLOW_SHORT_NAME_SKIP=1`. Every `*_SKIP` variable is refused
//! (panic) when `CI` is set.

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

/// `true` when the opt-in skip variable `var` is `1`. Setting it in CI (`CI` is set, as on
/// GitHub Actions) is refused, so CI can never turn a missing capability into a skip.
fn skip_requested(var: &str) -> bool {
    if std::env::var(var).as_deref() != Ok("1") {
        return false;
    }
    if std::env::var_os("CI").is_some() {
        panic!("{var}=1 is not allowed in CI: these tests must run there");
    }
    true
}

/// `true` when the link exists; `false` only for an explicit, opted-in skip.
fn link_created(res: std::io::Result<()>, what: &str) -> bool {
    match res {
        Ok(()) => true,
        Err(err) if skip_requested("AGENTDOCK_ALLOW_SYMLINK_SKIP") => {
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
/// In CI (`CI` is set, as on GitHub Actions) the fallback is refused: `windows-latest` runs
/// elevated, so a failure there must be visible instead of silently testing a junction.
#[cfg(windows)]
fn symlink_dir(target: &Path, link: &Path, what: &str) -> std::io::Result<()> {
    std::os::windows::fs::symlink_dir(target, link).or_else(|err| {
        if std::env::var_os("CI").is_some() {
            panic!("{what}: cannot create a directory symlink in CI ({err}); no junction fallback");
        }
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

/// Names that `char::to_lowercase` folds together but NTFS (and every Unix filesystem) keeps as
/// two different names: Kelvin sign, dotted capital I, capital sharp s, Angstrom sign, Ohm sign.
const LOOKALIKES: [(&str, &str); 5] = [
    ("agentdock", "agentdoc\u{212A}"),
    ("\u{130}repo", "i\u{307}repo"),
    ("stra\u{DF}e", "stra\u{1E9E}e"),
    ("\u{E5}sa", "\u{212B}sa"),
    ("\u{3C9}repo", "\u{2126}repo"),
];

fn is_outside_deny(d: &ScopeDecision) -> bool {
    matches!(
        d,
        ScopeDecision::Deny(DenyReason::OutsideRoots | DenyReason::ResolvesOutsideRoots)
    )
}

fn lookalike_scope(f: &Fixture, root_name: &str) -> (PathBuf, WorkspaceScope) {
    let root = f.base.join(root_name);
    fs::create_dir(&root).unwrap();
    let scope = WorkspaceScope::new(std::slice::from_ref(&root)).unwrap();
    // The root itself works.
    assert!(matches!(
        scope.check(text(&root.join("a.txt")), None, PathIntent::Write),
        ScopeDecision::Allow(_)
    ));
    (root, scope)
}

/// Review round 1, B1: a missing sibling whose name only case-folds to the root's name.
#[test]
fn unicode_lookalike_missing_sibling_denied() {
    for (root_name, evil) in LOOKALIKES {
        let f = fixture();
        let (_root, scope) = lookalike_scope(&f, root_name);
        let target = f.base.join(evil);
        for intent in [
            PathIntent::Write,
            PathIntent::Cwd,
            PathIntent::Delete,
            PathIntent::Read,
        ] {
            let d = scope.check(text(&target), None, intent);
            assert!(is_outside_deny(&d), "{evil:?} {intent:?}: {d:?}");
        }
        let d = scope.check(text(&target.join("payload.txt")), None, PathIntent::Write);
        assert!(is_outside_deny(&d), "{evil:?}/payload.txt: {d:?}");
    }
}

/// Review round 1, B1: the look-alike sibling exists next to the root.
#[test]
fn unicode_lookalike_existing_sibling_denied() {
    for (root_name, evil) in LOOKALIKES {
        let f = fixture();
        let (root, scope) = lookalike_scope(&f, root_name);
        let target = f.base.join(evil);
        fs::create_dir(&target)
            .unwrap_or_else(|e| panic!("{evil:?} is not a separate name here: {e}"));
        fs::write(target.join("payload.txt"), "outside").unwrap();
        assert_ne!(dunce::canonicalize(&target).unwrap(), root);
        for (path, intent) in [
            (target.clone(), PathIntent::Cwd),
            (target.clone(), PathIntent::Delete),
            (target.join("payload.txt"), PathIntent::Read),
            (target.join("payload.txt"), PathIntent::Write),
            (target.join("new.txt"), PathIntent::Write),
        ] {
            let d = scope.check(text(&path), None, intent);
            assert!(is_outside_deny(&d), "{path:?} {intent:?}: {d:?}");
        }
    }
}

/// Review round 1, B1: in a case-sensitive directory `REPO` and `repo` are two directories.
#[cfg(windows)]
#[test]
fn case_sensitive_parent_sibling_denied() {
    let f = fixture();
    let parent = f.base.join("cs");
    fs::create_dir(&parent).unwrap();
    let fsutil =
        PathBuf::from(std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into()))
            .join("System32")
            .join("fsutil.exe");
    let out = std::process::Command::new(&fsutil)
        .args(["file", "setCaseSensitiveInfo"])
        .arg(&parent)
        .arg("enable")
        .output();
    let failure = match &out {
        Ok(o) if o.status.success() => None,
        Ok(o) => Some(format!(
            "exit {:?}: {}",
            o.status.code(),
            String::from_utf8_lossy(&o.stdout).trim()
        )),
        Err(e) => Some(e.to_string()),
    };
    if let Some(why) = failure {
        if skip_requested("AGENTDOCK_ALLOW_CASE_SENSITIVE_SKIP") {
            eprintln!(
                "SKIPPED (case_sensitive_parent_sibling_denied): fsutil failed: {why} \
                 (AGENTDOCK_ALLOW_CASE_SENSITIVE_SKIP=1)"
            );
            return;
        }
        panic!(
            "`fsutil file setCaseSensitiveInfo` failed: {why}. The test needs per-directory case \
             sensitivity; set AGENTDOCK_ALLOW_CASE_SENSITIVE_SKIP=1 to skip explicitly"
        );
    }
    let root = parent.join("repo");
    let evil = parent.join("REPO");
    fs::create_dir(&root).unwrap();
    fs::create_dir(&evil).expect("the directory should be case-sensitive now");
    fs::write(evil.join("secret.txt"), "outside").unwrap();
    let scope = WorkspaceScope::new(std::slice::from_ref(&root)).unwrap();
    assert!(matches!(
        scope.check(text(&root.join("x")), None, PathIntent::Write),
        ScopeDecision::Allow(_)
    ));
    for (path, intent) in [
        (evil.join("secret.txt"), PathIntent::Read),
        (evil.join("new.txt"), PathIntent::Write),
        (evil.clone(), PathIntent::Cwd),
        (evil.clone(), PathIntent::Delete),
        // Missing in a case-sensitive directory: creating it makes a third, different directory.
        (parent.join("Repo"), PathIntent::Write),
    ] {
        let d = scope.check(text(&path), None, intent);
        assert!(is_outside_deny(&d), "{path:?} {intent:?}: {d:?}");
    }
}

/// Review round 1, suggestion 1: Delete judges (and returns) the link itself, not its target.
#[test]
fn delete_acts_on_the_link_not_its_target() {
    let f = fixture();
    let what = "delete_acts_on_the_link_not_its_target";
    let inner = f.repo.join("l");
    if !link_created(symlink_dir(&f.repo.join("src"), &inner, what), what) {
        return;
    }
    assert_eq!(
        allowed(check(&f, &inner, PathIntent::Delete)).as_path(),
        inner
    );
    // Other intents still resolve the link.
    assert_eq!(
        allowed(check(&f, &inner, PathIntent::Read)).as_path(),
        f.repo.join("src")
    );
    // Components before the last one are still resolved.
    assert_eq!(
        allowed(check(&f, &inner.join("a.rs"), PathIntent::Delete)).as_path(),
        f.repo.join("src").join("a.rs")
    );
    let out = f.repo.join("out");
    if !link_created(symlink_dir(&f.outside, &out, what), what) {
        return;
    }
    // Review round 4, B1: the link's target is outside, and `del /s /q <repo>\out` follows the
    // link, so even the link itself is denied. Deleting through it is denied too.
    assert_eq!(
        check(&f, &out, PathIntent::Delete),
        ScopeDecision::Deny(DenyReason::ResolvesOutsideRoots)
    );
    assert_eq!(
        check(&f, &out.join("secret.txt"), PathIntent::Delete),
        ScopeDecision::Deny(DenyReason::ResolvesOutsideRoots)
    );
}

/// Review round 1, suggestion 1, with a real junction (no privilege needed).
#[cfg(windows)]
#[test]
fn delete_junction_acts_on_the_junction() {
    let f = fixture();
    let j = f.repo.join("j");
    junction::create(f.repo.join("src"), &j).unwrap();
    // `resolve_delete` relies on std reporting a junction as a (name-surrogate) symlink.
    assert!(fs::symlink_metadata(&j).unwrap().file_type().is_symlink());
    // The target `repo\src` is inside the root and not a root, so the junction itself may go;
    // the returned path is the junction, not its target.
    assert_eq!(allowed(check(&f, &j, PathIntent::Delete)).as_path(), j);
    assert_eq!(
        allowed(check(&f, &j, PathIntent::Write)).as_path(),
        f.repo.join("src")
    );
}

/// Review round 2, B1: another spelling of a root (case on a case-insensitive volume) is still
/// that root for Delete, also when it is nested inside another root.
#[cfg(windows)]
#[test]
fn delete_root_with_other_case_denied() {
    let f = fixture();
    // Single root.
    assert_eq!(
        check(&f, &f.base.join("REPO"), PathIntent::Delete),
        ScopeDecision::Deny(DenyReason::DeleteRoot)
    );
    // Nested roots.
    let outer = f.base.join("outer");
    let inner = outer.join("sub");
    fs::create_dir_all(&inner).unwrap();
    let scope = WorkspaceScope::new(&[outer.clone(), inner.clone()]).unwrap();
    for spelling in ["sub", "SUB", "Sub"] {
        let d = scope.check(text(&outer.join(spelling)), None, PathIntent::Delete);
        assert_eq!(d, ScopeDecision::Deny(DenyReason::DeleteRoot), "{spelling}");
    }
    let p = allowed(scope.check(text(&outer.join("SUB").join("x")), None, PathIntent::Write));
    assert_eq!(p.as_path(), inner.join("x"));
    assert_eq!(p.root_index(), 1);
}

/// Review round 2, B1: an 8.3 short name of a nested root is `DeleteRoot`, not an ask.
#[cfg(windows)]
#[test]
fn delete_root_by_short_name_denied() {
    let f = fixture();
    let outer = f.base.join("outer");
    let inner = outer.join("subroot-long-name");
    fs::create_dir_all(&inner).unwrap();
    let short = outer.join("SUBROO~1");
    let has_short_name = dunce::canonicalize(&short).is_ok_and(|p| p == inner);
    if !has_short_name {
        if skip_requested("AGENTDOCK_ALLOW_SHORT_NAME_SKIP") {
            eprintln!(
                "SKIPPED (delete_root_by_short_name_denied): the volume generated no 8.3 name \
                 for {inner:?} (AGENTDOCK_ALLOW_SHORT_NAME_SKIP=1)"
            );
            return;
        }
        panic!(
            "no 8.3 name `SUBROO~1` for {inner:?}: 8.3 name generation is off on this volume \
             (`fsutil 8dot3name query`); set AGENTDOCK_ALLOW_SHORT_NAME_SKIP=1 to skip explicitly"
        );
    }
    let scope = WorkspaceScope::new(&[outer.clone(), inner.clone()]).unwrap();
    assert_eq!(
        scope.check(text(&short), None, PathIntent::Delete),
        ScopeDecision::Deny(DenyReason::DeleteRoot)
    );
    // Other intents through the short name still ask (APR-5).
    assert_eq!(
        scope.check(text(&short.join("x")), None, PathIntent::Write),
        ScopeDecision::Ask(AskReason::ShortName83)
    );
}

/// A root longer than the plain Windows path limit (CONVENTIONS section 7).
#[test]
fn long_root_path_allowed() {
    let f = fixture();
    let mut root = f.base.clone();
    for i in 0..6 {
        root.push(format!("{i}-{}", "長路徑-long-segment".repeat(3)));
    }
    fs::create_dir_all(&root).unwrap();
    fs::write(root.join("a.rs"), "long").unwrap();
    assert!(text(&root).encode_utf16().count() > 260, "{root:?}");
    let scope = WorkspaceScope::new(std::slice::from_ref(&root)).unwrap();
    for (name, intent) in [("a.rs", PathIntent::Read), ("new.rs", PathIntent::Write)] {
        let p = allowed(scope.check(text(&root.join(name)), None, intent));
        // Windows: `dunce` keeps the verbatim form for long paths.
        #[cfg(windows)]
        assert!(text(p.as_path()).starts_with(r"\\?\"), "{p:?}");
        assert!(p.as_path().ends_with(name));
        assert_eq!(fs::read_to_string(root.join("a.rs")).unwrap(), "long");
    }
    assert_eq!(
        scope.check(text(&root), None, PathIntent::Delete),
        ScopeDecision::Deny(DenyReason::DeleteRoot)
    );
}

/// Review round 3, B1: a trailing separator or `.` makes delete tools act on the link's target
/// (`rm -rf link/`, `rd /s /q link\`), so the link must be resolved then.
#[test]
fn delete_with_trailing_separator_follows_the_link() {
    let f = fixture();
    let what = "delete_with_trailing_separator_follows_the_link";
    let out = f.repo.join("out");
    let me = f.repo.join("self");
    if !link_created(symlink_dir(&f.outside, &out, what), what)
        || !link_created(symlink_dir(&f.repo, &me, what), what)
    {
        return;
    }
    // Review round 4, B1: without a trailing separator the target is still checked.
    assert_eq!(
        check(&f, &out, PathIntent::Delete),
        ScopeDecision::Deny(DenyReason::ResolvesOutsideRoots)
    );
    for suffix in ["/", "/."] {
        let input = format!("{}{suffix}", text(&out));
        assert_eq!(
            f.scope.check(&input, None, PathIntent::Delete),
            ScopeDecision::Deny(DenyReason::ResolvesOutsideRoots),
            "{input:?}"
        );
    }
    // `out/src` does not exist: Windows collapses the input to `out` (target followed), Unix
    // cannot walk `missing/..`. Either way it must not be the link-only `Allow`.
    let input = format!("{}/src/..", text(&out));
    let d = f.scope.check(&input, None, PathIntent::Delete);
    assert!(matches!(d, ScopeDecision::Deny(_)), "{input:?}: {d:?}");
    for suffix in ["/", "/.", "/src/.."] {
        let input = format!("{}{suffix}", text(&me));
        assert_eq!(
            f.scope.check(&input, None, PathIntent::Delete),
            ScopeDecision::Deny(DenyReason::DeleteRoot),
            "{input:?}"
        );
    }
    // Nested roots: `outer/j` points to the second root.
    let outer = f.base.join("outer");
    let real = f.base.join("real");
    fs::create_dir_all(&outer).unwrap();
    fs::create_dir_all(&real).unwrap();
    let j = outer.join("j");
    if !link_created(symlink_dir(&real, &j, what), what) {
        return;
    }
    let scope = WorkspaceScope::new(&[outer.clone(), j.clone()]).unwrap();
    for suffix in ["/", "/."] {
        let input = format!("{}{suffix}", text(&j));
        assert_eq!(
            scope.check(&input, None, PathIntent::Delete),
            ScopeDecision::Deny(DenyReason::DeleteRoot),
            "{input:?}"
        );
    }
}

/// Review round 3, B1, with real junctions and Windows separators.
#[cfg(windows)]
#[test]
fn delete_junction_with_trailing_separator_follows_it() {
    let f = fixture();
    let out = f.repo.join("out");
    let me = f.repo.join("self");
    junction::create(&f.outside, &out).unwrap();
    junction::create(&f.repo, &me).unwrap();
    for suffix in [r"\", r"\.", r"\\"] {
        let input = format!("{}{suffix}", text(&out));
        assert_eq!(
            f.scope.check(&input, None, PathIntent::Delete),
            ScopeDecision::Deny(DenyReason::ResolvesOutsideRoots),
            "{input:?}"
        );
    }
    for suffix in [r"\", r"\.", r"\src\.."] {
        let input = format!("{}{suffix}", text(&me));
        assert_eq!(
            f.scope.check(&input, None, PathIntent::Delete),
            ScopeDecision::Deny(DenyReason::DeleteRoot),
            "{input:?}"
        );
    }
    let outer = f.base.join("outer");
    let real = f.base.join("real");
    fs::create_dir_all(&outer).unwrap();
    fs::create_dir_all(&real).unwrap();
    let j = outer.join("j");
    junction::create(&real, &j).unwrap();
    let scope = WorkspaceScope::new(&[outer.clone(), j.clone()]).unwrap();
    assert_eq!(
        scope.check(&format!(r"{}\", text(&j)), None, PathIntent::Delete),
        ScopeDecision::Deny(DenyReason::DeleteRoot)
    );
    // Review round 4, B1: without the separator the target (a root) is still checked.
    assert_eq!(
        scope.check(text(&j), None, PathIntent::Delete),
        ScopeDecision::Deny(DenyReason::DeleteRoot)
    );
}

/// Review round 4, B1: `del /s /q <link>` follows a symlink or junction and deletes the files in
/// its target, so a Delete of a link is allowed only when the target is inside the roots and is
/// neither a root nor an ancestor of one. The returned path is still the link itself.
fn assert_delete_link_targets(f: &Fixture, link: &dyn Fn(&Path, &Path, &str) -> bool) {
    let what = "assert_delete_link_targets";
    let out = f.repo.join("out");
    let me = f.repo.join("self");
    let up = f.repo.join("up");
    let inner = f.repo.join("inner");
    let gone = f.base.join("gone");
    let dangling = f.repo.join("dangling");
    fs::create_dir_all(&gone).unwrap();
    if !link(&f.outside, &out, what)
        || !link(&f.repo, &me, what)
        || !link(&f.base, &up, what)
        || !link(&f.repo.join("src"), &inner, what)
        || !link(&gone, &dangling, what)
    {
        return;
    }
    fs::remove_dir(&gone).unwrap();
    let deny = |input: &str, base: Option<&ScopedPath>, reason: DenyReason| {
        assert_eq!(
            f.scope.check(input, base, PathIntent::Delete),
            ScopeDecision::Deny(reason),
            "{input:?}"
        );
    };
    deny(text(&out), None, DenyReason::ResolvesOutsideRoots);
    deny(text(&me), None, DenyReason::DeleteRoot);
    deny(text(&up), None, DenyReason::DeleteRoot);
    // Relative to the session cwd.
    let cwd = allowed(check(f, &f.repo, PathIntent::Cwd));
    deny("self", Some(&cwd), DenyReason::DeleteRoot);
    deny("out", Some(&cwd), DenyReason::ResolvesOutsideRoots);
    // A dangling link: where `del` would act is unknown, so fail closed.
    deny(text(&dangling), None, DenyReason::ResolvesOutsideRoots);
    // `out/../out`: Windows collapses it to `out`; Unix walks `..` physically (to `<tmp>/out`,
    // which does not exist). Either way not an Allow.
    let input = format!(
        "{}{}..{}out",
        text(&out),
        std::path::MAIN_SEPARATOR,
        std::path::MAIN_SEPARATOR
    );
    let d = f.scope.check(&input, None, PathIntent::Delete);
    assert!(matches!(d, ScopeDecision::Deny(_)), "{input:?}: {d:?}");
    // A link to a non-root directory inside the roots: the link itself is returned.
    assert_eq!(
        allowed(check(f, &inner, PathIntent::Delete)).as_path(),
        inner
    );

    // Nested roots [outer, outer/j, outer/sub]: `j` is a root (through its target `real`) and
    // `lnk` points at the root `sub`.
    let outer = f.base.join("outer");
    let real = f.base.join("real");
    let sub = outer.join("sub");
    fs::create_dir_all(&sub).unwrap();
    fs::create_dir_all(&real).unwrap();
    let j = outer.join("j");
    let lnk = outer.join("lnk");
    if !link(&real, &j, what) || !link(&sub, &lnk, what) {
        return;
    }
    let scope = WorkspaceScope::new(&[outer.clone(), j.clone(), sub.clone()]).unwrap();
    for target in [&j, &lnk] {
        assert_eq!(
            scope.check(text(target), None, PathIntent::Delete),
            ScopeDecision::Deny(DenyReason::DeleteRoot),
            "{target:?}"
        );
    }
}

#[test]
fn delete_link_target_must_be_in_scope() {
    let f = fixture();
    assert_delete_link_targets(&f, &|target, link, what| {
        link_created(symlink_dir(target, link, what), what)
    });
    // A file symlink to a file outside the roots.
    let what = "delete_link_target_must_be_in_scope (file)";
    let s = f.repo.join("s.txt");
    if !link_created(symlink_file(&f.outside.join("secret.txt"), &s), what) {
        return;
    }
    assert_eq!(
        check(&f, &s, PathIntent::Delete),
        ScopeDecision::Deny(DenyReason::ResolvesOutsideRoots)
    );
}

/// Review round 4, B1, with real junctions (no privilege needed) and other spellings.
#[cfg(windows)]
#[test]
fn delete_junction_target_must_be_in_scope() {
    let f = fixture();
    assert_delete_link_targets(&f, &|target, link, _| {
        junction::create(target, link).unwrap();
        assert!(fs::symlink_metadata(link).unwrap().file_type().is_symlink());
        true
    });
    let deny = |input: &Path, scope: &WorkspaceScope, reason: DenyReason| {
        assert_eq!(
            scope.check(text(input), None, PathIntent::Delete),
            ScopeDecision::Deny(reason),
            "{input:?}"
        );
    };
    deny(&f.repo.join("SELF"), &f.scope, DenyReason::DeleteRoot);
    deny(
        &f.repo.join("OUT"),
        &f.scope,
        DenyReason::ResolvesOutsideRoots,
    );
    deny(&f.repo.join("Up"), &f.scope, DenyReason::DeleteRoot);
    let input = f.repo.join("out").join("..").join("out");
    deny(&input, &f.scope, DenyReason::ResolvesOutsideRoots);
    let outer = f.base.join("outer");
    let scope = WorkspaceScope::new(&[outer.clone(), outer.join("j"), outer.join("sub")]).unwrap();
    for name in ["j", "J", "lnk", "LNK"] {
        deny(&outer.join(name), &scope, DenyReason::DeleteRoot);
    }
    // The returned path keeps the link's name as typed (the link itself is not canonicalized).
    let p = allowed(
        f.scope
            .check(text(&f.repo.join("INNER")), None, PathIntent::Delete),
    );
    assert_eq!(p.as_path(), f.repo.join("INNER"));
}

/// Review round 3, suggestion 1: deleting an ancestor of a root deletes the root too.
#[test]
fn delete_ancestor_of_a_root_denied() {
    let f = fixture();
    let outer = f.base.join("outer");
    let inner = outer.join("x").join("sub");
    fs::create_dir_all(&inner).unwrap();
    fs::create_dir_all(outer.join("y")).unwrap();
    fs::create_dir_all(outer.join("x").join("other")).unwrap();
    fs::write(inner.join("f.txt"), "f").unwrap();
    let scope = WorkspaceScope::new(&[outer.clone(), inner.clone()]).unwrap();
    for target in [outer.clone(), outer.join("x"), inner.clone()] {
        assert_eq!(
            scope.check(text(&target), None, PathIntent::Delete),
            ScopeDecision::Deny(DenyReason::DeleteRoot),
            "{target:?}"
        );
    }
    for target in [
        outer.join("y"),
        outer.join("x").join("other"),
        inner.join("f.txt"),
    ] {
        assert!(
            matches!(
                scope.check(text(&target), None, PathIntent::Delete),
                ScopeDecision::Allow(_)
            ),
            "{target:?}"
        );
    }
    // Only Delete is affected.
    assert!(matches!(
        scope.check(text(&outer.join("x")), None, PathIntent::Write),
        ScopeDecision::Allow(_)
    ));
}

#[test]
fn missing_root_is_rejected() {
    let f = fixture();
    assert!(matches!(
        WorkspaceScope::new(&[f.base.join("no-such-root")]),
        Err(DenyReason::RootMissing)
    ));
}
