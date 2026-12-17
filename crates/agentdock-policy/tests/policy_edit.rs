use std::path::{Path, PathBuf};

use agentdock_core::canonical::sha256_bytes;
use agentdock_policy::rules::load_policy;
use agentdock_policy::{
    auto_approvable, load_with_digest, policy_settings_view, save_toggles, ClassState, PolicyClass,
    PolicyDigest, PolicyEditError, PolicyFileErrorKind, PolicyFileState, PolicySettingsView,
    PolicyStatus,
};
use PolicyClass::{Command, ReadOnly, WorkspaceEdit};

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

#[test]
fn ui_rule_needs_its_own_class_and_allow() {
    let dir = tmp();
    let path = policy_path(dir.path());
    std::fs::write(
        &path,
        file(&[
            rule("ui.auto.command", "read_only", "allow"),
            rule("ui.auto.workspace_edit", "workspace_edit", "deny"),
        ]),
    )
    .unwrap();
    let view = view_of(&path);
    assert_eq!(view.file_state, PolicyFileState::Loaded);
    let get = |class| view.classes.iter().find(|c| c.class == class).unwrap();
    assert_eq!(get(Command).state, ClassState::Ask);
    assert!(!get(Command).ui_managed);
    assert_eq!(get(ReadOnly).state, ClassState::Auto);
    assert!(!get(ReadOnly).ui_managed);
    assert_eq!(get(ReadOnly).rule_ids, vec!["ui.auto.command".to_owned()]);
    assert_eq!(get(WorkspaceEdit).state, ClassState::DeniedByRule);
    assert!(!get(WorkspaceEdit).ui_managed);
}

fn tmp_of(path: &Path) -> PathBuf {
    path.with_file_name("policy.json.tmp")
}

fn digest(path: &Path) -> PolicyDigest {
    load_with_digest(path).1
}

fn save(
    path: &Path,
    toggles: &[(PolicyClass, bool)],
    confirm: &[PolicyClass],
) -> Result<PolicySettingsView, PolicyEditError> {
    save_toggles(path, toggles, &digest(path), confirm)
}

/// The save is refused with `error`, and neither `policy.json` nor a temp file changed.
fn refused(
    path: &Path,
    toggles: &[(PolicyClass, bool)],
    confirm: &[PolicyClass],
    error: PolicyEditError,
) {
    let before = std::fs::read(path).ok();
    assert_eq!(save(path, toggles, confirm), Err(error));
    assert_eq!(std::fs::read(path).ok(), before);
    assert!(!tmp_of(path).exists());
}

fn rule_ids(path: &Path) -> Vec<String> {
    let load = load_policy(path);
    assert_eq!(load.status, PolicyStatus::Loaded);
    load.file.rules.into_iter().map(|r| r.id).collect()
}

fn empty_policy() -> (tempfile::TempDir, PathBuf) {
    let dir = tmp();
    let path = policy_path(dir.path());
    std::fs::write(&path, file(&[])).unwrap();
    (dir, path)
}

#[test]
fn user_only_class_cannot_be_set_auto() {
    let (_dir, path) = empty_policy();
    let others: Vec<_> = view_of(&path)
        .classes
        .iter()
        .map(|c| c.class)
        .filter(|c| !auto_approvable(*c))
        .collect();
    assert_eq!(others.len(), 10);
    for class in others {
        refused(
            &path,
            &[(class, true)],
            &[class],
            PolicyEditError::NotAutoApprovable(class),
        );
    }
    save(&path, &[(Command, true)], &[Command]).unwrap();
    assert_eq!(rule_ids(&path), ["ui.auto.command"]);
}

#[test]
fn invalid_file_refuses_save_and_stays_unchanged() {
    let dir = tmp();
    let path = policy_path(dir.path());
    let deny_only = file(&[rule("a", "pr_merge", "allow")]);
    for content in [deny_only.as_str(), "not json", ""] {
        std::fs::write(&path, content).unwrap();
        let status = load_policy(&path).status;
        assert_ne!(status, PolicyStatus::Loaded);
        let invalid = PolicyEditError::FileInvalid;
        refused(&path, &[(Command, true)], &[Command], invalid);
    }
    let view = view_of(&path);
    assert_eq!(view.file_state, PolicyFileState::Ignored);
    assert_eq!(view.file_error, Some(PolicyFileErrorKind::Parse));
    assert_eq!(view.digest.0, sha256_bytes(b"").to_string());
    assert!(view.classes.iter().all(|c| c.state != ClassState::Auto));
    std::fs::remove_file(&path).unwrap();
    std::fs::create_dir(&path).unwrap();
    let unreadable = PolicyDigest("unreadable".to_owned());
    let result = save_toggles(&path, &[(Command, true)], &unreadable, &[Command]);
    assert_eq!(result, Err(PolicyEditError::FileInvalid));
}

#[test]
fn changed_on_disk_refused() {
    let (_dir, path) = empty_policy();
    let old = digest(&path);
    let changed = file(&[rule("mine", "command", "deny")]);
    std::fs::write(&path, &changed).unwrap();
    let result = save_toggles(&path, &[(ReadOnly, true)], &old, &[ReadOnly]);
    assert_eq!(result, Err(PolicyEditError::ChangedOnDisk));
    assert_eq!(std::fs::read_to_string(&path).unwrap(), changed);
    let absent = PolicyDigest("absent".to_owned());
    let result = save_toggles(&path, &[(ReadOnly, true)], &absent, &[ReadOnly]);
    assert_eq!(result, Err(PolicyEditError::ChangedOnDisk));
    std::fs::remove_file(&path).unwrap();
    let result = save_toggles(&path, &[(ReadOnly, true)], &old, &[ReadOnly]);
    assert_eq!(result, Err(PolicyEditError::ChangedOnDisk));
    assert!(!path.exists());
}

#[test]
fn unknown_field_refused() {
    let dir = tmp();
    let path = policy_path(dir.path());
    let scoped = r#"{"id":"b","class":"command","decision":"deny","scope":"x"}"#;
    let cases = [
        (r#"{"version":1,"rules":[],"note":"x"}"#.to_owned(), "note"),
        (
            file(&[rule("a", "command", "deny"), scoped.to_owned()]),
            "rules[1].scope",
        ),
    ];
    for (content, at) in cases {
        std::fs::write(&path, content).unwrap();
        assert_eq!(load_policy(&path).status, PolicyStatus::Loaded);
        let unknown = PolicyEditError::UnknownFields(at.to_owned());
        refused(&path, &[(ReadOnly, true)], &[ReadOnly], unknown);
    }
}

#[test]
fn duplicate_toggle_refused() {
    let (_dir, path) = empty_policy();
    let duplicate = PolicyEditError::DuplicateToggle(Command);
    for second in [true, false] {
        let toggles = [(Command, true), (Command, second)];
        refused(&path, &toggles, &[Command], duplicate.clone());
    }
    save(&path, &[(Command, true)], &[Command]).unwrap();
}

#[test]
fn loosen_needs_exact_confirm_set() {
    let (_dir, path) = empty_policy();
    let not_confirmed = PolicyEditError::LoosenNotConfirmed;
    for confirm in [&[][..], &[ReadOnly], &[Command, ReadOnly]] {
        refused(&path, &[(Command, true)], confirm, not_confirmed.clone());
    }
    let both = [(Command, true), (ReadOnly, true)];
    refused(&path, &both, &[Command], not_confirmed.clone());
    refused(&path, &both, &[Command, WorkspaceEdit], not_confirmed);
    save(&path, &[(Command, true)], &[Command, Command]).unwrap();
    save(&path, &both, &[ReadOnly]).unwrap();
    assert_eq!(rule_ids(&path), ["ui.auto.command", "ui.auto.read_only"]);
}

#[test]
fn tighten_needs_no_confirm() {
    let (_dir, path) = empty_policy();
    save(
        &path,
        &[(Command, true), (ReadOnly, true)],
        &[ReadOnly, Command],
    )
    .unwrap();
    assert_eq!(rule_ids(&path), ["ui.auto.command", "ui.auto.read_only"]);
    let view = save(&path, &[(Command, false)], &[]).unwrap();
    assert_eq!(rule_ids(&path), ["ui.auto.read_only"]);
    assert_eq!(state_of(&view, Command), ClassState::Ask);
    assert_eq!(view.digest, digest(&path));
    let ui_and_deny = [
        rule("ui.auto.command", "command", "allow"),
        rule("no-cmd", "command", "deny"),
    ];
    std::fs::write(&path, file(&ui_and_deny)).unwrap();
    save(&path, &[(Command, false)], &[]).unwrap();
    assert_eq!(rule_ids(&path), ["no-cmd"]);
}

#[test]
fn hand_written_rules_preserved() {
    let dir = tmp();
    let path = policy_path(dir.path());
    let mine = r#"{"id":"mine","class":"workspace_edit","decision":"allow"}"#.to_owned();
    let hand = [
        rule("ext", "external_write", "deny"),
        mine,
        rule("push", "git_push", "allow"),
    ];
    std::fs::write(&path, file(&hand)).unwrap();
    let before = load_policy(&path).file.rules;
    save(&path, &[(Command, true)], &[Command]).unwrap();
    let after = load_policy(&path).file.rules;
    assert_eq!(after[..3], before[..]);
    assert_eq!(rule_ids(&path), ["ext", "mine", "push", "ui.auto.command"]);
    assert!(after[3].created_by_user);
    save(&path, &[(Command, false)], &[]).unwrap();
    assert_eq!(load_policy(&path).file.rules, before);
}

#[test]
fn hand_written_rule_blocks_toggle() {
    let dir = tmp();
    let path = policy_path(dir.path());
    let hand = [
        rule("no-cmd", "command", "deny"),
        rule("mine", "workspace_edit", "allow"),
    ];
    std::fs::write(&path, file(&hand)).unwrap();
    let blocked = PolicyEditError::HandWrittenRule;
    refused(&path, &[(Command, true)], &[Command], blocked(Command));
    refused(
        &path,
        &[(WorkspaceEdit, false)],
        &[],
        blocked(WorkspaceEdit),
    );
}

#[test]
fn reserved_id_misuse_refused() {
    let dir = tmp();
    let path = policy_path(dir.path());
    let not_user = r#"{"id":"ui.auto.read_only","class":"read_only","decision":"allow"}"#;
    let cases = [
        rule("ui.auto.command", "git_push", "allow"),
        rule("ui.auto.command", "read_only", "allow"),
        rule("ui.auto.workspace_edit", "workspace_edit", "deny"),
        rule("ui.auto.git_push", "git_push", "allow"),
        not_user.to_owned(),
    ];
    for case in cases {
        std::fs::write(&path, file(&[case])).unwrap();
        let id = rule_ids(&path).remove(0);
        let toggles = [(Command, false)];
        refused(&path, &toggles, &[], PolicyEditError::ReservedId(id));
    }
}

#[test]
fn too_many_rules_refused() {
    let dir = tmp();
    let path = policy_path(dir.path());
    let rules: Vec<_> = (0..64)
        .map(|i| rule(&format!("r{i}"), "external_write", "deny"))
        .collect();
    std::fs::write(&path, file(&rules)).unwrap();
    assert_eq!(rule_ids(&path).len(), 64);
    let too_many = PolicyEditError::TooManyRules;
    refused(&path, &[(Command, true)], &[Command], too_many);
}

#[test]
fn absent_file_save_creates_v1() {
    let dir = tmp();
    let path = dir.path().join("新 資料夾").join("policy.json");
    assert_eq!(digest(&path).0, "absent");
    let view = save(&path, &[(Command, true)], &[Command]).unwrap();
    let load = load_policy(&path);
    assert_eq!(load.status, PolicyStatus::Loaded);
    assert_eq!(load.file.version, 1);
    assert_eq!(rule_ids(&path), ["ui.auto.command"]);
    assert_eq!(view.file_state, PolicyFileState::Loaded);
    assert_eq!(state_of(&view, Command), ClassState::Auto);
    assert_eq!(view.digest, digest(&path));
    assert!(!tmp_of(&path).exists());
}

#[test]
fn no_change_writes_nothing() {
    let (_dir, path) = empty_policy();
    save(&path, &[(Command, true)], &[Command]).unwrap();
    let bytes = std::fs::read(&path).unwrap();
    let mtime = std::fs::metadata(&path).unwrap().modified().unwrap();
    std::thread::sleep(std::time::Duration::from_millis(20));
    let view = save(&path, &[(Command, true), (ReadOnly, false)], &[]).unwrap();
    assert_eq!(view.digest, digest(&path));
    assert_eq!(std::fs::read(&path).unwrap(), bytes);
    assert_eq!(std::fs::metadata(&path).unwrap().modified().unwrap(), mtime);
}

#[test]
fn rename_over_existing_file() {
    let (_dir, path) = empty_policy();
    save(&path, &[(Command, true)], &[Command]).unwrap();
    save(&path, &[(WorkspaceEdit, true)], &[WorkspaceEdit]).unwrap();
    assert_eq!(
        rule_ids(&path),
        ["ui.auto.command", "ui.auto.workspace_edit"]
    );
    assert!(!tmp_of(&path).exists());
}

#[test]
fn failed_write_leaves_file_and_no_tmp() {
    let (_dir, path) = empty_policy();
    let before = std::fs::read(&path).unwrap();
    std::fs::create_dir(tmp_of(&path)).unwrap();
    let result = save(&path, &[(Command, true)], &[Command]);
    assert_eq!(result, Err(PolicyEditError::Write));
    assert_eq!(std::fs::read(&path).unwrap(), before);
    std::fs::remove_dir(tmp_of(&path)).unwrap();
    save(&path, &[(Command, true)], &[Command]).unwrap();
    assert_eq!(rule_ids(&path), ["ui.auto.command"]);
}
