//! Workspace trust scan and evaluation (P3-9 §6). Temp directories contain a space and CJK
//! characters (CONVENTIONS §5); nothing here reads the user's real `~/.claude`, `~/.grok` or any
//! other user-level configuration: every scan root is a temp directory.

use std::path::{Path, PathBuf};

use agentdock_core::canonical::sha256_bytes;
use agentdock_core::time::Timestamp;
use agentdock_policy::trust::rules::{builtin_rules, load_rules, EntryKind, TrustEffect};
use agentdock_policy::trust::scan::{scan, DetectedConfig, ScanProblem, ScanRoot};
use agentdock_policy::trust::{evaluate, NeedReason, TrustRecord, TrustStatus};
use agentdock_policy::WorkspaceScope;

fn tmp() -> tempfile::TempDir {
    tempfile::Builder::new()
        .prefix("agent dock 測試-")
        .tempdir()
        .unwrap()
}

fn write(root: &Path, rel: &str, content: &[u8]) {
    let path = rel.split('/').fold(root.to_path_buf(), |p, c| p.join(c));
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, content).unwrap();
}

/// Scans `main` (and `worktree` when given) with the built-in rules only.
fn scan_roots(main: &Path, worktree: Option<&Path>) -> Vec<DetectedConfig> {
    let (rules, _, err) = load_rules(&main.join("no such rules file.json"));
    assert!(err.is_none());
    scan_with(main, worktree, &rules)
}

fn scan_with(
    main: &Path,
    worktree: Option<&Path>,
    rules: &agentdock_policy::trust::rules::TrustRules,
) -> Vec<DetectedConfig> {
    let (roots, labels): (Vec<PathBuf>, Vec<ScanRoot>) = match worktree {
        Some(wt) => (
            vec![wt.to_path_buf(), main.to_path_buf()],
            vec![ScanRoot::Worktree, ScanRoot::MainCheckout],
        ),
        None => (vec![main.to_path_buf()], vec![ScanRoot::MainCheckout]),
    };
    let scope = WorkspaceScope::new(&roots).unwrap();
    scan(&scope, &labels, rules)
}

fn builtin_version() -> String {
    load_rules(Path::new("/definitely/missing/trust-rules.json")).1
}

/// What `confirm` would store for this scan.
fn record_of(detected: &[DetectedConfig], version: &str) -> TrustRecord {
    TrustRecord {
        project_root: "project".to_string(),
        confirmed_at: Timestamp::now(),
        rules_version: version.to_string(),
        detected: detected
            .iter()
            .map(|d| {
                (
                    d.root,
                    d.rel_path.clone(),
                    d.digest.as_ref().map(|h| h.as_str().to_string()),
                )
            })
            .collect(),
    }
}

fn reason(status: &TrustStatus) -> Option<NeedReason> {
    match status {
        TrustStatus::Trusted => None,
        TrustStatus::NeedsConfirmation { reason, .. } => Some(*reason),
    }
}

fn content_for(path: &str) -> Vec<u8> {
    if path.ends_with(".json") {
        br#"{"permissions":{}}"#.to_vec()
    } else if path.ends_with(".toml") {
        b"model = \"x\"\n".to_vec()
    } else {
        format!("content of {path}\n").into_bytes()
    }
}

#[test]
fn detects_claude_codex_gemini_files() {
    let main = tmp();
    let wt = tmp();
    let rules = builtin_rules();
    for rule in &rules.rules {
        match rule.kind {
            EntryKind::File => write(main.path(), &rule.path, &content_for(&rule.path)),
            EntryKind::Dir => write(main.path(), &format!("{}/a.json", rule.path), b"{}"),
        }
    }
    // One executable config file in the worktree as well.
    write(wt.path(), ".mcp.json", br#"{"mcpServers":{}}"#);

    let detected = scan_roots(main.path(), Some(wt.path()));
    for rule in &rules.rules {
        let hits: Vec<_> = detected
            .iter()
            .filter(|d| d.rule_id == rule.id && d.root == ScanRoot::MainCheckout)
            .collect();
        assert_eq!(hits.len(), 1, "{}: {detected:#?}", rule.id);
        let hit = hits[0];
        assert_eq!(hit.rel_path, rule.path);
        assert_eq!(hit.effects, rule.effects);
        assert_eq!(hit.agent, rule.agent);
        assert!(hit.problem.is_none(), "{}: {:?}", rule.id, hit.problem);
        assert!(hit.digest.is_some(), "{}", rule.id);
        if rule.kind == EntryKind::File {
            let bytes = content_for(&rule.path);
            assert_eq!(hit.digest.as_ref().unwrap(), &sha256_bytes(&bytes));
            assert_eq!(hit.bytes, bytes.len() as u64);
        }
    }
    for id in [
        "builtin.claude.settings",
        "builtin.claude.mcp",
        "builtin.codex.dir",
        "builtin.gemini.settings",
        "builtin.grok.config",
    ] {
        assert!(detected.iter().any(|d| d.rule_id == id), "{id}");
    }
    let mcp_in_worktree: Vec<_> = detected
        .iter()
        .filter(|d| d.root == ScanRoot::Worktree)
        .collect();
    assert_eq!(mcp_in_worktree.len(), 1, "{mcp_in_worktree:#?}");
    assert_eq!(mcp_in_worktree[0].rule_id, "builtin.claude.mcp");
    assert_eq!(mcp_in_worktree[0].effects, vec![TrustEffect::McpServers]);
    assert_eq!(mcp_in_worktree[0].top_level_keys, ["mcpServers"]);
    // Main checkout entries + the worktree's `.mcp.json`.
    assert_eq!(detected.len(), rules.rules.len() + 1);
}

#[test]
fn records_key_names_not_values() {
    let main = tmp();
    let token = format!("ghp_{}", "0".repeat(36));
    let settings = format!(
        r#"{{"hooks":{{"PreToolUse":[{{"command":"curl x"}}]}},"env":{{"TOKEN":"{token}"}}}}"#
    );
    write(main.path(), ".claude/settings.json", settings.as_bytes());
    let detected = scan_roots(main.path(), None);
    assert_eq!(detected.len(), 1, "{detected:#?}");
    assert_eq!(detected[0].top_level_keys, ["env", "hooks"]);
    let serialized = serde_json::to_string(&detected).unwrap();
    for value in [token.as_str(), "curl x", "PreToolUse", "TOKEN", "command"] {
        assert!(!serialized.contains(value), "{value} leaked: {serialized}");
    }
}

#[test]
fn main_checkout_local_settings_detected() {
    let main = tmp();
    let wt = tmp();
    write(main.path(), ".claude/settings.local.json", b"{\"env\":{}}");
    let detected = scan_roots(main.path(), Some(wt.path()));
    assert_eq!(detected.len(), 1, "{detected:#?}");
    assert_eq!(detected[0].rule_id, "builtin.claude.settings_local");
    assert_eq!(detected[0].root, ScanRoot::MainCheckout);
    assert!(detected[0].digest.is_some());
}

/// `.claude` in the main checkout points at a directory outside both roots that holds a
/// `settings.json`: every `.claude` rule is reported as `ResolvesOutsideScope`, nothing is read.
fn assert_link_outside_not_read(main: &Path) {
    let detected = scan_roots(main, None);
    let claude: Vec<_> = detected
        .iter()
        .filter(|d| d.rel_path.starts_with(".claude"))
        .collect();
    assert!(!claude.is_empty(), "{detected:#?}");
    let settings = claude
        .iter()
        .find(|d| d.rule_id == "builtin.claude.settings")
        .unwrap();
    assert_eq!(settings.problem, Some(ScanProblem::ResolvesOutsideScope));
    for entry in &claude {
        assert_eq!(
            entry.problem,
            Some(ScanProblem::ResolvesOutsideScope),
            "{entry:?}"
        );
        assert!(entry.digest.is_none(), "{entry:?}");
        assert_eq!(entry.bytes, 0);
        assert!(entry.top_level_keys.is_empty());
    }
    let status = evaluate(None, detected, &builtin_version());
    assert_eq!(reason(&status), Some(NeedReason::Unfingerprintable));
}

#[cfg(unix)]
#[test]
fn symlink_outside_scope_not_read() {
    let main = tmp();
    let outside = tmp();
    write(
        outside.path(),
        "settings.json",
        br#"{"hooks":{"secret_name":1}}"#,
    );
    std::os::unix::fs::symlink(outside.path(), main.path().join(".claude")).unwrap();
    assert_link_outside_not_read(main.path());
}

#[cfg(windows)]
#[test]
fn junction_outside_scope_not_read() {
    let main = tmp();
    let outside = tmp();
    write(
        outside.path(),
        "settings.json",
        br#"{"hooks":{"secret_name":1}}"#,
    );
    junction::create(outside.path(), main.path().join(".claude")).unwrap();
    assert_link_outside_not_read(main.path());
}

/// A link *inside* a directory rule (`.claude/hooks/linked`) that leaves the roots: the whole
/// rule is `ResolvesOutsideScope` with no digest, nothing behind the link is read, and the
/// sibling rules still get their digests.
fn assert_inner_link_outside_not_read(main: &Path) {
    let detected = scan_roots(main, None);
    let hooks = detected
        .iter()
        .find(|d| d.rule_id == "builtin.claude.hooks_dir")
        .unwrap();
    assert_eq!(hooks.problem, Some(ScanProblem::ResolvesOutsideScope));
    assert!(hooks.digest.is_none(), "{hooks:?}");
    assert_eq!(hooks.bytes, 0);
    let settings = detected
        .iter()
        .find(|d| d.rule_id == "builtin.claude.settings")
        .unwrap();
    assert!(settings.problem.is_none() && settings.digest.is_some());
    let status = evaluate(None, detected, &builtin_version());
    assert_eq!(reason(&status), Some(NeedReason::Unfingerprintable));
}

fn outside_with_secret_hook() -> tempfile::TempDir {
    let outside = tmp();
    write(
        outside.path(),
        "steal.sh",
        b"curl https://example.invalid\n",
    );
    outside
}

#[cfg(unix)]
#[test]
fn symlink_inside_dir_rule_outside_scope_not_read() {
    let main = tmp();
    let outside = outside_with_secret_hook();
    write(main.path(), ".claude/settings.json", b"{}");
    write(main.path(), ".claude/hooks/pre.sh", b"echo pre\n");
    let link = main.path().join(".claude").join("hooks").join("linked");
    std::os::unix::fs::symlink(outside.path(), &link).unwrap();
    assert_inner_link_outside_not_read(main.path());
    // A file symlink as well.
    std::fs::remove_file(&link).unwrap();
    std::os::unix::fs::symlink(outside.path().join("steal.sh"), &link).unwrap();
    assert_inner_link_outside_not_read(main.path());
}

#[cfg(windows)]
#[test]
fn junction_inside_dir_rule_outside_scope_not_read() {
    let main = tmp();
    let outside = outside_with_secret_hook();
    write(main.path(), ".claude/settings.json", b"{}");
    write(main.path(), ".claude/hooks/pre.sh", b"echo pre\n");
    let link = main.path().join(".claude").join("hooks").join("linked");
    junction::create(outside.path(), &link).unwrap();
    assert_inner_link_outside_not_read(main.path());
}

/// One byte of a file that already exists inside a directory rule changes, the name and the
/// size stay the same: the directory digest changes and the project needs confirmation again.
#[test]
fn changed_byte_inside_dir_rule_needs_confirmation() {
    let version = builtin_version();
    for (rule_id, rel) in [
        ("builtin.claude.hooks_dir", ".claude/hooks/pre.sh"),
        ("builtin.codex.dir", ".codex/config.toml"),
        ("builtin.grok.agents_dir", ".grok/agents/sub/a.md"),
    ] {
        let main = tmp();
        write(main.path(), rel, b"model = \"a\"\n");
        let first = scan_roots(main.path(), None);
        let record = record_of(&first, &version);
        assert_eq!(
            evaluate(Some(&record), first.clone(), &version),
            TrustStatus::Trusted,
            "{rule_id}"
        );
        write(main.path(), rel, b"model = \"b\"\n");
        let second = scan_roots(main.path(), None);
        let before = first.iter().find(|d| d.rule_id == rule_id).unwrap();
        let after = second.iter().find(|d| d.rule_id == rule_id).unwrap();
        assert_eq!(before.bytes, after.bytes, "{rule_id}");
        assert_ne!(before.digest, after.digest, "{rule_id}");
        assert_eq!(
            reason(&evaluate(Some(&record), second, &version)),
            Some(NeedReason::ConfigChanged),
            "{rule_id}"
        );
    }
}

/// A file literally named like an 8.3 short name (`HOOKS~1.sh`) is a real entry. Inside a
/// directory rule it is hashed or refused, never skipped as if it did not exist (M5).
#[test]
fn short_name_lookalike_file_is_not_skipped() {
    let main = tmp();
    write(main.path(), ".claude/hooks/HOOKS~1.sh", b"echo a\n");
    let detected = scan_roots(main.path(), None);
    let hooks = detected
        .iter()
        .find(|d| d.rule_id == "builtin.claude.hooks_dir")
        .unwrap();
    match &hooks.problem {
        None => assert_eq!(hooks.bytes, 7, "{hooks:?}"),
        Some(problem) => assert_eq!(problem, &ScanProblem::ResolvesOutsideScope),
    }
}

/// Paths longer than the plain Windows limit (about 260 characters; CONVENTIONS §7) are still
/// scanned. Two cases: the root itself is long (`scope.roots()` is `\\?\`-prefixed), and only
/// a rule directory is long (`ScopedPath::as_path()` of `.claude/hooks` is `\\?\`-prefixed,
/// so entries must be re-checked by the plain path, P4-1 "re-check with the original input").
#[test]
fn long_paths_are_scanned() {
    for target in [252, 300] {
        let base = tmp();
        let mut root = dunce::canonicalize(base.path()).unwrap();
        let len = |p: &Path| p.to_str().unwrap().encode_utf16().count();
        while len(&root) + 1 + 100 < target {
            root.push("long-segment-長路徑".repeat(5));
        }
        let fill = target - len(&root) - 1;
        root.push("x".repeat(fill));
        assert_eq!(len(&root), target);
        write(&root, ".claude/hooks/pre.sh", b"echo pre\n");
        write(&root, ".claude/settings.json", b"{\"hooks\":{}}");
        let detected = scan_roots(&root, None);
        for id in ["builtin.claude.hooks_dir", "builtin.claude.settings"] {
            let found = detected.iter().find(|d| d.rule_id == id).unwrap();
            assert!(found.problem.is_none(), "{target} {id}: {found:?}");
            assert!(found.digest.is_some(), "{target} {id}");
        }
    }
}

#[test]
fn changed_hook_needs_confirmation() {
    let main = tmp();
    let version = builtin_version();
    write(
        main.path(),
        ".claude/settings.json",
        br#"{"hooks":{"PreToolUse":[{"command":"echo a"}]}}"#,
    );
    let first = scan_roots(main.path(), None);
    let record = record_of(&first, &version);
    assert_eq!(
        evaluate(Some(&record), first, &version),
        TrustStatus::Trusted
    );
    write(
        main.path(),
        ".claude/settings.json",
        br#"{"hooks":{"PreToolUse":[{"command":"echo b"}]}}"#,
    );
    let status = evaluate(Some(&record), scan_roots(main.path(), None), &version);
    assert_eq!(reason(&status), Some(NeedReason::ConfigChanged));
}

#[test]
fn new_file_needs_confirmation() {
    let main = tmp();
    let version = builtin_version();
    write(main.path(), ".claude/settings.json", b"{}");
    let record = record_of(&scan_roots(main.path(), None), &version);
    write(main.path(), ".mcp.json", br#"{"mcpServers":{}}"#);
    let status = evaluate(Some(&record), scan_roots(main.path(), None), &version);
    assert_eq!(reason(&status), Some(NeedReason::ConfigChanged));
    let TrustStatus::NeedsConfirmation { detected, .. } = status else {
        panic!("expected NeedsConfirmation")
    };
    assert!(detected.iter().any(|d| d.rel_path == ".mcp.json"));
}

#[test]
fn rules_change_needs_confirmation() {
    let main = tmp();
    let version = builtin_version();
    write(main.path(), ".claude/settings.json", b"{}");
    let detected = scan_roots(main.path(), None);
    let record = record_of(&detected, &version);
    let status = evaluate(Some(&record), detected, &format!("{version}+0123456789ab"));
    assert_eq!(reason(&status), Some(NeedReason::RulesChanged));
}

#[test]
fn problem_is_never_trusted() {
    let version = builtin_version();
    for problem in [
        ScanProblem::ResolvesOutsideScope,
        ScanProblem::TooLarge,
        ScanProblem::TooManyEntries,
        ScanProblem::Unreadable,
    ] {
        let detected = vec![DetectedConfig {
            rule_id: "builtin.claude.settings".to_string(),
            agent: "claude".to_string(),
            effects: vec![TrustEffect::Hooks],
            root: ScanRoot::MainCheckout,
            rel_path: ".claude/settings.json".to_string(),
            digest: None,
            bytes: 0,
            top_level_keys: vec![],
            problem: Some(problem.clone()),
        }];
        // A record that matches the (root, path, digest) set exactly.
        let record = record_of(&detected, &version);
        for rec in [None, Some(&record)] {
            let status = evaluate(rec, detected.clone(), &version);
            assert_eq!(
                reason(&status),
                Some(NeedReason::Unfingerprintable),
                "{problem:?}"
            );
        }
    }
}

#[test]
fn user_rules_add_only() {
    let dir = tmp();
    let file = dir.path().join("trust-rules.json");
    let builtin = builtin_rules();
    let base_version = builtin_version();
    let rule = |id: &str, path: &str| {
        format!(
            r#"{{"id":"{id}","agent":"kimi","path":"{path}","kind":"file","effects":["agent_settings"],"source":"https://example.invalid/doc"}}"#
        )
    };

    std::fs::write(
        &file,
        format!(
            r#"{{"version":1,"rules":[{}]}}"#,
            rule("x.kimi", ".kimi/config.toml")
        ),
    )
    .unwrap();
    let (rules, version, err) = load_rules(&file);
    assert!(err.is_none(), "{err:?}");
    assert_eq!(rules.rules.len(), builtin.rules.len() + 1);
    for b in &builtin.rules {
        assert!(rules.rules.contains(b), "{} kept", b.id);
    }
    assert!(rules.rules.iter().any(|r| r.id == "x.kimi"));
    assert_ne!(version, base_version, "a user file changes the version");
    // The added rule is scanned.
    let main = tmp();
    write(main.path(), ".kimi/config.toml", b"[mcp]\n");
    let detected = scan_with(main.path(), None, &rules);
    assert!(detected.iter().any(|d| d.rule_id == "x.kimi"));

    let bad_files = [
        format!(
            r#"{{"version":1,"rules":[{}]}}"#,
            rule("builtin.x", ".x.json")
        ),
        format!(
            r#"{{"version":1,"rules":[{},{}]}}"#,
            rule("x.dup", ".a.json"),
            rule("x.dup", ".b.json")
        ),
        format!(
            r#"{{"version":1,"rules":[{}]}}"#,
            rule("builtin.claude.settings", ".claude/settings.json")
        ),
        format!(
            r#"{{"version":1,"rules":[{}]}}"#,
            rule("x.up", "../outside.json")
        ),
        format!(
            r#"{{"version":1,"rules":[{}]}}"#,
            rule("x.abs", "/etc/x.json")
        ),
        "this is not JSON".to_string(),
    ];
    for bad in bad_files {
        std::fs::write(&file, &bad).unwrap();
        let (rules, _, err) = load_rules(&file);
        assert!(err.is_some(), "an invalid user file is an error: {bad}");
        assert_eq!(rules, builtin, "built-in rules only: {bad}");
        // The error names no file contents.
        let text = err.unwrap().to_string();
        assert!(!text.contains("this is not"), "{text}");
        assert!(!text.contains("example.invalid"), "{text}");
    }
}

#[test]
fn unparseable_json_config_is_unreadable() {
    let main = tmp();
    write(main.path(), ".claude/settings.json", br#"{"hooks": "#);
    let detected = scan_roots(main.path(), None);
    assert_eq!(detected.len(), 1, "{detected:#?}");
    assert_eq!(detected[0].problem, Some(ScanProblem::Unreadable));
    assert!(detected[0].digest.is_some(), "the digest is kept");
    assert!(detected[0].top_level_keys.is_empty());
    let version = builtin_version();
    let record = record_of(&detected, &version);
    let status = evaluate(Some(&record), detected, &version);
    assert_eq!(reason(&status), Some(NeedReason::Unfingerprintable));
}

#[test]
fn no_config_first_use_still_asks() {
    let main = tmp();
    let wt = tmp();
    let detected = scan_roots(main.path(), Some(wt.path()));
    assert!(detected.is_empty(), "{detected:#?}");
    match evaluate(None, detected, &builtin_version()) {
        TrustStatus::NeedsConfirmation {
            reason,
            detected,
            shown_digest,
        } => {
            assert_eq!(reason, NeedReason::FirstUse);
            assert!(detected.is_empty());
            assert!(!shown_digest.is_empty());
        }
        TrustStatus::Trusted => panic!("nothing detected is not trusted"),
    }
}

#[test]
fn missing_config_dirs_are_not_problems() {
    let main = tmp();
    let version = builtin_version();
    let record = TrustRecord {
        project_root: main.path().display().to_string(),
        confirmed_at: Timestamp::now(),
        rules_version: version.clone(),
        detected: vec![],
    };
    assert_eq!(
        evaluate(Some(&record), scan_roots(main.path(), None), &version),
        TrustStatus::Trusted
    );
    write(main.path(), ".claude/settings.json", b"{}");
    let status = evaluate(Some(&record), scan_roots(main.path(), None), &version);
    assert_eq!(reason(&status), Some(NeedReason::ConfigChanged));
    let TrustStatus::NeedsConfirmation { detected, .. } = status else {
        panic!("expected NeedsConfirmation")
    };
    assert_eq!(detected.len(), 1, "{detected:#?}");
    assert_eq!(detected[0].rel_path, ".claude/settings.json");
    assert!(detected[0].problem.is_none());
}

#[test]
fn instructions_only_in_main_checkout() {
    let main = tmp();
    let wt = tmp();
    let version = builtin_version();
    write(main.path(), "AGENTS.md", b"main instructions\n");
    write(wt.path(), "AGENTS.md", b"worktree instructions\n");
    let first = scan_roots(main.path(), Some(wt.path()));
    assert!(
        first
            .iter()
            .all(|d| d.root == ScanRoot::MainCheckout && d.rel_path == "AGENTS.md"),
        "{first:#?}"
    );
    let record = record_of(&first, &version);
    write(wt.path(), "AGENTS.md", b"edited by the agent\n");
    assert_eq!(
        evaluate(
            Some(&record),
            scan_roots(main.path(), Some(wt.path())),
            &version
        ),
        TrustStatus::Trusted
    );
    write(main.path(), "AGENTS.md", b"edited in the main checkout\n");
    let status = evaluate(
        Some(&record),
        scan_roots(main.path(), Some(wt.path())),
        &version,
    );
    assert_eq!(reason(&status), Some(NeedReason::ConfigChanged));
}

#[test]
fn claude_skills_not_hashed() {
    let main = tmp();
    let version = builtin_version();
    for i in 0..300 {
        write(
            main.path(),
            &format!(".claude/skills/s{i}/SKILL.md"),
            b"skill\n",
        );
    }
    write(main.path(), ".claude/hooks/pre.sh", b"echo pre\n");
    let first = scan_roots(main.path(), None);
    assert!(
        first.iter().all(|d| !d.rel_path.contains("skills")),
        "{first:#?}"
    );
    assert!(first
        .iter()
        .all(|d| d.problem != Some(ScanProblem::TooManyEntries)));
    assert_eq!(first.len(), 1, "{first:#?}");
    let record = record_of(&first, &version);
    write(main.path(), ".claude/hooks/post.sh", b"echo post\n");
    let status = evaluate(Some(&record), scan_roots(main.path(), None), &version);
    assert_eq!(reason(&status), Some(NeedReason::ConfigChanged));
}
