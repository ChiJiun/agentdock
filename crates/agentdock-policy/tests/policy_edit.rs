use std::path::{Path, PathBuf};

use agentdock_core::canonical::sha256_bytes;
use agentdock_policy::rules::load_policy;
use agentdock_policy::{
    load_with_digest, policy_settings_view, ClassState, PolicyClass, PolicyFileErrorKind,
    PolicyFileState, PolicyStatus,
};

fn tmp() -> tempfile::TempDir {
    tempfile::Builder::new()
        .prefix("agent dock 測試-")
        .tempdir()
        .unwrap()
}

fn policy_path(dir: &Path) -> PathBuf {
    dir.join("policy.json")
}

fn rule(id: &str, class: &str, decision: &str) -> String {
    format!(r#"{{"id":"{id}","class":"{class}","decision":"{decision}","created_by_user":true}}"#)
}

fn file(rules: &[String]) -> String {
    format!(r#"{{"version":1,"rules":[{}]}}"#, rules.join(","))
}

fn state_of(view: &agentdock_policy::PolicySettingsView, class: PolicyClass) -> ClassState {
    view.classes
        .iter()
        .find(|c| c.class == class)
        .unwrap()
        .state
}

fn view_of(path: &Path) -> agentdock_policy::PolicySettingsView {
    let (load, digest) = load_with_digest(path);
    policy_settings_view(path, &load, &digest)
}

#[test]
fn load_policy_bytes_matches_load_policy() {
    let dir = tmp();
    let cases = [
        (None, PolicyFileState::Absent),
        (
            Some(file(&[rule("ui.auto.command", "command", "allow")])),
            PolicyFileState::Loaded,
        ),
        (
            Some(file(&[
                rule("d", "command", "deny"),
                rule("a", "pr_merge", "allow"),
            ])),
            PolicyFileState::DenyRulesOnly,
        ),
        (
            Some(
                r#"{"version":1,"rules":[{"id":"a","class":"command","decision":"allow"}"#
                    .to_owned(),
            ),
            PolicyFileState::Ignored,
        ),
    ];
    for (i, (content, expected)) in cases.iter().enumerate() {
        let path = dir.path().join(format!("p{i}.json"));
        if let Some(content) = content {
            std::fs::write(&path, content).unwrap();
        }
        let view = view_of(&path);
        assert_eq!(view.file_state, *expected, "case {i}");
        let load = load_policy(&path);
        let (via_digest, _) = load_with_digest(&path);
        assert_eq!(load, via_digest, "case {i}");
        match &load.status {
            PolicyStatus::DenyRulesOnly { .. } => {
                assert_eq!(load.file.rules.len(), 1);
                assert_eq!(load.file.rules[0].id, "d");
            }
            PolicyStatus::Ignored { .. } => {
                assert!(load.file.rules.is_empty());
                assert_eq!(state_of(&view, PolicyClass::Command), ClassState::Ask);
            }
            PolicyStatus::Loaded => {}
        }
    }
}

#[test]
fn view_digest_and_load_share_one_read() {
    let dir = tmp();
    let path = policy_path(dir.path());
    let versions = [
        file(&[rule("ui.auto.command", "command", "allow")]),
        file(&[rule("ui.auto.read_only", "read_only", "allow")]),
    ];
    for round in 0..4 {
        let text = &versions[round % 2];
        std::fs::write(&path, text).unwrap();
        let (load, digest) = load_with_digest(&path);
        assert_eq!(digest.0, sha256_bytes(text.as_bytes()).to_string());
        let expected = if round % 2 == 0 {
            "ui.auto.command"
        } else {
            "ui.auto.read_only"
        };
        assert_eq!(load.file.rules.len(), 1);
        assert_eq!(load.file.rules[0].id, expected);
    }
}

#[test]
fn hand_deny_beats_ui_allow_in_view() {
    let dir = tmp();
    let path = policy_path(dir.path());
    std::fs::write(
        &path,
        file(&[
            rule("ui.auto.command", "command", "allow"),
            rule("hand-deny", "command", "deny"),
            rule("hand-merge", "pr_merge", "deny"),
        ]),
    )
    .unwrap();
    let view = view_of(&path);
    assert_eq!(view.file_state, PolicyFileState::Loaded);
    let command = view
        .classes
        .iter()
        .find(|c| c.class == PolicyClass::Command)
        .unwrap();
    assert_eq!(command.state, ClassState::DeniedByRule);
    assert!(command.ui_managed);
    assert_eq!(command.rule_ids, vec!["hand-deny".to_owned()]);
    assert_eq!(
        state_of(&view, PolicyClass::PrMerge),
        ClassState::DeniedByRule
    );
}

#[test]
fn view_lists_ignored_allow_rules() {
    let dir = tmp();
    let path = policy_path(dir.path());
    std::fs::write(&path, file(&[rule("hand-push", "git_push", "allow")])).unwrap();
    let view = view_of(&path);
    assert_eq!(view.file_state, PolicyFileState::Loaded);
    assert_eq!(view.ignored_rule_ids, vec!["hand-push".to_owned()]);
    assert_eq!(
        state_of(&view, PolicyClass::GitPush),
        ClassState::NotOffered
    );
}

#[test]
fn view_states_cover_every_class() {
    let expected = [
        (PolicyClass::ReadOnly, ClassState::Ask),
        (PolicyClass::WorkspaceEdit, ClassState::Ask),
        (PolicyClass::Command, ClassState::Ask),
        (PolicyClass::ConfigWrite, ClassState::UserOnly),
        (PolicyClass::ExternalWrite, ClassState::NotOffered),
        (PolicyClass::PrWrite, ClassState::NotOffered),
        (PolicyClass::GitPush, ClassState::NotOffered),
        (PolicyClass::WorktreeRemove, ClassState::UserOnly),
        (PolicyClass::BranchDelete, ClassState::UserOnly),
        (PolicyClass::PrMerge, ClassState::UserOnly),
        (PolicyClass::ForcePush, ClassState::UserOnly),
        (PolicyClass::DestructiveCommand, ClassState::UserOnly),
        (PolicyClass::Unclassified, ClassState::UserOnly),
    ];
    let dir = tmp();
    let path = policy_path(dir.path());
    for content in [None, Some(r#"{"version":1,"rules":[]}"#)] {
        if let Some(content) = content {
            std::fs::write(&path, content).unwrap();
        }
        let view = view_of(&path);
        match content {
            None => {
                assert_eq!(view.file_state, PolicyFileState::Absent);
                assert_eq!(view.digest.0, "absent");
            }
            Some(_) => {
                assert_eq!(view.file_state, PolicyFileState::Loaded);
                assert_eq!(view.digest.0.len(), 64);
                assert!(view.digest.0.bytes().all(|b| b.is_ascii_hexdigit()));
            }
        }
        assert_eq!(view.file_error, None);
        assert!(view.ignored_rule_ids.is_empty());
        assert!(!view.file_path.starts_with(r"\\?\"));
        let got: Vec<_> = view.classes.iter().map(|c| (c.class, c.state)).collect();
        assert_eq!(got, expected);
    }
}

#[test]
fn auto_state_and_rule_ids() {
    let dir = tmp();
    let path = policy_path(dir.path());
    let not_user_made = r#"{"id":"ui.auto.read_only","class":"read_only","decision":"allow","created_by_user":false}"#;
    std::fs::write(
        &path,
        file(&[
            rule("ui.auto.command", "command", "allow"),
            rule("mine", "workspace_edit", "allow"),
            not_user_made.to_owned(),
            rule("ui.auto.git_push", "git_push", "allow"),
            rule("hand-ext", "external_write", "deny"),
        ]),
    )
    .unwrap();
    let view = view_of(&path);
    assert_eq!(view.file_state, PolicyFileState::Loaded);
    let get = |class| view.classes.iter().find(|c| c.class == class).unwrap();
    let command = get(PolicyClass::Command);
    assert_eq!(command.state, ClassState::Auto);
    assert!(command.ui_managed);
    assert!(command.rule_ids.is_empty());
    let edit = get(PolicyClass::WorkspaceEdit);
    assert_eq!(edit.state, ClassState::Auto);
    assert!(!edit.ui_managed);
    assert_eq!(edit.rule_ids, vec!["mine".to_owned()]);
    let read = get(PolicyClass::ReadOnly);
    assert_eq!(read.state, ClassState::Auto);
    assert!(!read.ui_managed);
    assert_eq!(read.rule_ids, vec!["ui.auto.read_only".to_owned()]);
    let push = get(PolicyClass::GitPush);
    assert_eq!(push.state, ClassState::NotOffered);
    assert!(!push.ui_managed);
    assert_eq!(
        get(PolicyClass::ExternalWrite).state,
        ClassState::DeniedByRule
    );
    assert_eq!(view.ignored_rule_ids, vec!["ui.auto.git_push".to_owned()]);
}

#[test]
fn broken_files_show_their_error_kind() {
    let dir = tmp();
    let path = policy_path(dir.path());
    std::fs::write(&path, "{").unwrap();
    let view = view_of(&path);
    assert_eq!(view.file_state, PolicyFileState::Ignored);
    assert_eq!(view.file_error, Some(PolicyFileErrorKind::Parse));
    std::fs::write(&path, file(&[rule("a", "pr_merge", "allow")])).unwrap();
    let view = view_of(&path);
    assert_eq!(view.file_state, PolicyFileState::DenyRulesOnly);
    assert_eq!(
        view.file_error,
        Some(PolicyFileErrorKind::AllowForUserOnlyClass)
    );
    std::fs::remove_file(&path).unwrap();
    std::fs::create_dir(&path).unwrap();
    let (load, digest) = load_with_digest(&path);
    assert_eq!(digest.0, "unreadable");
    assert!(matches!(load.status, PolicyStatus::Ignored { .. }));
}
