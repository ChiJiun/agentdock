//! IPC-only values: the error codes of [`policy_edit_error_code`] plus `starting` /
//! `startup_failed` of `AppState::ready`, and the `ClassState`, `PolicyFileState` and
//! `PolicyFileErrorKind` strings of the view (mirrored by
//! `src-tauri/tests/fixtures/ipc/policy_settings_view.json`). Argument keys are Tauri's default
//! camelCase (`toggles`, `digest`, `confirmLoosen`). The frontend never sends a path or a rule,
//! and loosening is confirmed again by `save_toggles`. Messages come from `PolicyEditError`'s
//! `Display`: a key path, a rule id or a class name, never file content.

use agentdock_policy::{PolicyClass, PolicyDigest, PolicyEditError, PolicySettingsView};
use serde::Deserialize;

use crate::commands::{when_ready, IpcError};
use crate::state::AppState;

/// One element of `toggles`: a class and whether it is auto-approved afterwards. No "all" and no
/// wildcard exist; an unknown key is refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClassToggle {
    pub class: PolicyClass,
    pub auto: bool,
}

/// The stable IPC code of every [`PolicyEditError`] variant (exhaustive `match`).
pub fn policy_edit_error_code(err: &PolicyEditError) -> &'static str {
    match err {
        PolicyEditError::ChangedOnDisk => "policy_changed_on_disk",
        PolicyEditError::FileInvalid => "policy_file_invalid",
        PolicyEditError::UnknownFields(_) => "policy_unknown_fields",
        PolicyEditError::NotAutoApprovable(_) => "class_not_auto_approvable",
        PolicyEditError::DuplicateToggle(_) => "policy_duplicate_toggle",
        PolicyEditError::HandWrittenRule(_) => "class_has_hand_written_rule",
        PolicyEditError::ReservedId(_) => "policy_reserved_id",
        PolicyEditError::LoosenNotConfirmed => "loosen_not_confirmed",
        PolicyEditError::TooManyRules => "policy_too_many_rules",
        PolicyEditError::Write => "policy_write_failed",
    }
}

fn policy_edit_error(err: PolicyEditError) -> IpcError {
    IpcError {
        code: policy_edit_error_code(&err).to_string(),
        message: err.to_string(),
    }
}

/// The current rules of `<app data>/policy.json` as the screen shows them.
#[tauri::command]
pub async fn policy_settings_load(
    state: tauri::State<'_, AppState>,
) -> Result<PolicySettingsView, IpcError> {
    policy_settings_load_in(&state).await
}

/// Body of `policy_settings_load`.
pub(crate) async fn policy_settings_load_in(
    state: &AppState,
) -> Result<PolicySettingsView, IpcError> {
    let ready = state.ready()?;
    when_ready(state, move || Ok(ready.approvals.policy_settings())).await
}

/// Applies the switches; `digest` is the one the screen last showed, `confirm_loosen` must equal
/// the set of classes this save turns on.
#[tauri::command]
pub async fn policy_settings_save(
    state: tauri::State<'_, AppState>,
    toggles: Vec<ClassToggle>,
    digest: String,
    confirm_loosen: Vec<PolicyClass>,
) -> Result<PolicySettingsView, IpcError> {
    policy_settings_save_in(&state, toggles, digest, confirm_loosen).await
}

/// Body of `policy_settings_save`.
pub(crate) async fn policy_settings_save_in(
    state: &AppState,
    toggles: Vec<ClassToggle>,
    digest: String,
    confirm_loosen: Vec<PolicyClass>,
) -> Result<PolicySettingsView, IpcError> {
    let ready = state.ready()?;
    ready
        .approvals
        .save_policy_settings(
            toggles.into_iter().map(|t| (t.class, t.auto)).collect(),
            PolicyDigest(digest),
            confirm_loosen,
        )
        .await
        .map_err(policy_edit_error)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use agentdock_core::Timestamp;
    use agentdock_policy::{
        ClassState, PolicyFile, PolicyFileErrorKind, PolicyFileState, PolicyLoad, PolicyStatus,
    };
    use std::collections::BTreeSet;
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use tauri::async_runtime::block_on;

    fn fixture() -> serde_json::Value {
        serde_json::from_str(include_str!(
            "../../tests/fixtures/ipc/policy_settings_view.json"
        ))
        .unwrap()
    }

    fn fixture_set(key: &str) -> BTreeSet<String> {
        fixture()[key]
            .as_array()
            .unwrap_or_else(|| panic!("{key} is not an array"))
            .iter()
            .map(|v| v.as_str().unwrap().to_string())
            .collect()
    }

    fn wire_set<T: serde::Serialize>(items: &[T]) -> BTreeSet<String> {
        items
            .iter()
            .map(|i| {
                serde_json::to_value(i)
                    .unwrap()
                    .as_str()
                    .unwrap()
                    .to_string()
            })
            .collect()
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "agent dock 測試-policy-settings-{tag}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn ready_state(dir: &Path) -> AppState {
        let state = AppState::default();
        let boot = crate::bootstrap::bootstrap(crate::bootstrap::BootstrapInput {
            data_dir: dir.join("app data"),
            host_env: &[],
            home_dirs: vec![],
            now: Timestamp::now(),
        })
        .unwrap();
        state.set(Ok(Arc::new(boot)));
        state
    }

    fn policy_path(dir: &Path) -> PathBuf {
        dir.join("app data")
            .join(crate::bootstrap::POLICY_FILE_NAME)
    }

    /// One `ClassState` per arm: a new variant fails to compile here until it is listed (and the
    /// fixture's `states` is updated by the same diff).
    fn all_states() -> [ClassState; 5] {
        let all = [
            ClassState::Auto,
            ClassState::Ask,
            ClassState::DeniedByRule,
            ClassState::UserOnly,
            ClassState::NotOffered,
        ];
        for s in &all {
            match s {
                ClassState::Auto
                | ClassState::Ask
                | ClassState::DeniedByRule
                | ClassState::UserOnly
                | ClassState::NotOffered => {}
            }
        }
        all
    }

    fn all_file_states() -> [PolicyFileState; 4] {
        let all = [
            PolicyFileState::Absent,
            PolicyFileState::Loaded,
            PolicyFileState::DenyRulesOnly,
            PolicyFileState::Ignored,
        ];
        for s in &all {
            match s {
                PolicyFileState::Absent
                | PolicyFileState::Loaded
                | PolicyFileState::DenyRulesOnly
                | PolicyFileState::Ignored => {}
            }
        }
        all
    }

    fn all_file_errors() -> [PolicyFileErrorKind; 8] {
        let all = [
            PolicyFileErrorKind::Io,
            PolicyFileErrorKind::Parse,
            PolicyFileErrorKind::Version,
            PolicyFileErrorKind::TooManyRules,
            PolicyFileErrorKind::BadId,
            PolicyFileErrorKind::DuplicateId,
            PolicyFileErrorKind::ReservedPrefix,
            PolicyFileErrorKind::AllowForUserOnlyClass,
        ];
        for s in &all {
            match s {
                PolicyFileErrorKind::Io
                | PolicyFileErrorKind::Parse
                | PolicyFileErrorKind::Version
                | PolicyFileErrorKind::TooManyRules
                | PolicyFileErrorKind::BadId
                | PolicyFileErrorKind::DuplicateId
                | PolicyFileErrorKind::ReservedPrefix
                | PolicyFileErrorKind::AllowForUserOnlyClass => {}
            }
        }
        all
    }

    /// The shape and the enum strings the TS side mirrors.
    #[test]
    fn policy_settings_view_matches_fixture() {
        let file: PolicyFile = serde_json::from_str(
            r#"{"version": 1, "rules": [
                {"id": "ui.auto.read_only", "class": "read_only", "decision": "allow", "created_by_user": true},
                {"id": "my-allow", "class": "command", "decision": "allow"},
                {"id": "my-deny", "class": "git_push", "decision": "deny"},
                {"id": "push-ok", "class": "external_write", "decision": "allow", "created_by_user": true}]}"#,
        )
        .unwrap();
        let load = PolicyLoad {
            file,
            status: PolicyStatus::Loaded,
        };
        let digest = PolicyDigest("a".repeat(64));
        let mut view =
            agentdock_policy::policy_settings_view(Path::new("policy.json"), &load, &digest);
        view.file_path = "C:\\app data\\policy.json".to_owned();
        // Precondition: the sample reaches an auto, a denied and an asking class.
        for want in [ClassState::Auto, ClassState::DeniedByRule, ClassState::Ask] {
            assert!(view.classes.iter().any(|c| c.state == want), "{want:?}");
        }
        assert_eq!(view.ignored_rule_ids, ["push-ok"]);
        assert_eq!(serde_json::to_value(&view).unwrap(), fixture()["view"]);

        assert_eq!(wire_set(&all_states()), fixture_set("states"));
        assert_eq!(wire_set(&all_file_states()), fixture_set("file_states"));
        assert_eq!(wire_set(&all_file_errors()), fixture_set("file_errors"));
    }

    /// The ten `PolicyEditError` codes plus the two of `AppState::ready`, each reached for real.
    #[test]
    fn policy_settings_codes_match_fixture() {
        let class = PolicyClass::ReadOnly;
        let all = [
            (PolicyEditError::ChangedOnDisk, "policy_changed_on_disk"),
            (PolicyEditError::FileInvalid, "policy_file_invalid"),
            (
                PolicyEditError::UnknownFields("x".into()),
                "policy_unknown_fields",
            ),
            (
                PolicyEditError::NotAutoApprovable(class),
                "class_not_auto_approvable",
            ),
            (
                PolicyEditError::DuplicateToggle(class),
                "policy_duplicate_toggle",
            ),
            (
                PolicyEditError::HandWrittenRule(class),
                "class_has_hand_written_rule",
            ),
            (
                PolicyEditError::ReservedId("ui.auto.x".into()),
                "policy_reserved_id",
            ),
            (PolicyEditError::LoosenNotConfirmed, "loosen_not_confirmed"),
            (PolicyEditError::TooManyRules, "policy_too_many_rules"),
            (PolicyEditError::Write, "policy_write_failed"),
        ];
        // A new variant fails to compile here until it is listed above and in the fixture.
        for (err, _) in &all {
            match err {
                PolicyEditError::ChangedOnDisk
                | PolicyEditError::FileInvalid
                | PolicyEditError::UnknownFields(_)
                | PolicyEditError::NotAutoApprovable(_)
                | PolicyEditError::DuplicateToggle(_)
                | PolicyEditError::HandWrittenRule(_)
                | PolicyEditError::ReservedId(_)
                | PolicyEditError::LoosenNotConfirmed
                | PolicyEditError::TooManyRules
                | PolicyEditError::Write => {}
            }
        }
        for (err, code) in &all {
            assert_eq!(policy_edit_error_code(err), *code, "{err:?}");
        }
        let mut codes: BTreeSet<String> = all
            .iter()
            .map(|(e, _)| policy_edit_error_code(e).to_string())
            .collect();
        assert_eq!(codes.len(), all.len(), "two variants share a code");
        let starting = AppState::default().ready().unwrap_err();
        let failed = AppState::default();
        failed.set(Err(crate::state::StartupStatus::Failed {
            code: "x".into(),
            message: "x".into(),
            backup: None,
            data_dir: None,
        }));
        let failed = failed.ready().unwrap_err();
        codes.insert(starting.code);
        codes.insert(failed.code);
        assert_eq!(codes.len(), 12);
        for code in &codes {
            assert!(
                code.bytes().all(|b| b.is_ascii_lowercase() || b == b'_'),
                "{code}"
            );
        }
        assert_eq!(codes, fixture_set("error_codes"));
        // The message is the error's Display: a rule id or class name, never a file's text.
        let reserved = policy_edit_error(PolicyEditError::ReservedId("ui.auto.x".into()));
        assert_eq!(reserved.code, "policy_reserved_id");
        assert!(reserved.message.contains("ui.auto.x"));
    }

    /// `pr_merge` is user-only: the save is refused with its code and `policy.json` is unchanged.
    /// Precondition: the file exists, and the same call with a legal class does write.
    #[test]
    fn save_rejects_user_only_class_over_ipc() {
        let dir = temp_dir("user-only");
        let state = ready_state(&dir);
        let path = policy_path(&dir);
        let view = block_on(policy_settings_load_in(&state)).unwrap();
        assert_eq!(view.file_state, PolicyFileState::Absent);
        let bytes = br#"{"version": 1, "rules": []}"#;
        std::fs::write(&path, bytes).unwrap();
        let digest = block_on(policy_settings_load_in(&state)).unwrap().digest.0;
        let err = block_on(policy_settings_save_in(
            &state,
            vec![ClassToggle {
                class: PolicyClass::PrMerge,
                auto: true,
            }],
            digest.clone(),
            vec![PolicyClass::PrMerge],
        ))
        .unwrap_err();
        assert_eq!(err.code, "class_not_auto_approvable");
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
        let ok = block_on(policy_settings_save_in(
            &state,
            vec![ClassToggle {
                class: PolicyClass::ReadOnly,
                auto: true,
            }],
            digest,
            vec![PolicyClass::ReadOnly],
        ))
        .unwrap();
        assert!(ok
            .classes
            .iter()
            .any(|c| c.class == PolicyClass::ReadOnly && c.state == ClassState::Auto));
        assert_ne!(std::fs::read(&path).unwrap(), bytes);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The file changed after the screen read it: `policy_changed_on_disk`, the new bytes stay.
    /// Precondition: the digest was valid when read, and the same call with the new digest writes.
    #[test]
    fn save_with_stale_digest_is_changed_on_disk() {
        let dir = temp_dir("stale");
        let state = ready_state(&dir);
        let path = policy_path(&dir);
        std::fs::write(&path, br#"{"version": 1, "rules": []}"#).unwrap();
        let stale = block_on(policy_settings_load_in(&state)).unwrap().digest.0;
        let newer =
            br#"{"version": 1, "rules": [{"id": "d", "class": "git_push", "decision": "deny"}]}"#;
        std::fs::write(&path, newer).unwrap();
        let toggle = || {
            vec![ClassToggle {
                class: PolicyClass::ReadOnly,
                auto: true,
            }]
        };
        let err = block_on(policy_settings_save_in(
            &state,
            toggle(),
            stale,
            vec![PolicyClass::ReadOnly],
        ))
        .unwrap_err();
        assert_eq!(err.code, "policy_changed_on_disk");
        assert_eq!(std::fs::read(&path).unwrap(), newer);
        let fresh = block_on(policy_settings_load_in(&state)).unwrap().digest.0;
        block_on(policy_settings_save_in(
            &state,
            toggle(),
            fresh,
            vec![PolicyClass::ReadOnly],
        ))
        .unwrap();
        assert_ne!(std::fs::read(&path).unwrap(), newer);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A file that does not parse is `policy_file_invalid` and is never rewritten. Precondition:
    /// the digest is current (the failure is not `policy_changed_on_disk`).
    #[test]
    fn save_over_corrupt_file_is_file_invalid_and_keeps_bytes() {
        let dir = temp_dir("corrupt");
        let state = ready_state(&dir);
        let path = policy_path(&dir);
        let bytes = b"{ not json \xff";
        std::fs::write(&path, bytes).unwrap();
        let view = block_on(policy_settings_load_in(&state)).unwrap();
        assert_eq!(view.file_state, PolicyFileState::Ignored);
        let err = block_on(policy_settings_save_in(
            &state,
            vec![ClassToggle {
                class: PolicyClass::ReadOnly,
                auto: true,
            }],
            view.digest.0,
            vec![PolicyClass::ReadOnly],
        ))
        .unwrap_err();
        assert_eq!(err.code, "policy_file_invalid");
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Loosening needs the exact set, through the command body too.
    #[test]
    fn save_needs_loosen_confirmation_over_ipc() {
        let dir = temp_dir("loosen");
        let state = ready_state(&dir);
        let digest = block_on(policy_settings_load_in(&state)).unwrap().digest.0;
        let err = block_on(policy_settings_save_in(
            &state,
            vec![ClassToggle {
                class: PolicyClass::Command,
                auto: true,
            }],
            digest,
            vec![PolicyClass::ReadOnly],
        ))
        .unwrap_err();
        assert_eq!(err.code, "loosen_not_confirmed");
        assert!(!policy_path(&dir).exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Tauri reads each argument of a command from `payload[camelCase(parameter name)]`
    /// (`rename_all` defaults to camelCase). `tauri::test` cannot run here (the test binary does
    /// not load on Windows, STATUS_ENTRYPOINT_NOT_FOUND), so the keys are derived from this file's
    /// own command signature and the payload is read the way Tauri reads it: one key per
    /// parameter, a missing key is an error, an unknown key is not looked at.
    #[test]
    fn save_reads_camel_case_keys() {
        let source = include_str!("policy_settings.rs");
        let head = source
            .split("pub async fn policy_settings_save(")
            .next()
            .unwrap();
        assert!(
            head.trim_end().ends_with("#[tauri::command]"),
            "a `rename_all` on the command changes the IPC keys"
        );
        let params = source
            .split("pub async fn policy_settings_save(")
            .nth(1)
            .unwrap()
            .split(") -> ")
            .next()
            .unwrap();
        let keys: Vec<String> = params
            .split(',')
            .filter(|p| p.contains(':'))
            .filter_map(|p| p.split(':').next())
            .map(str::trim)
            .filter(|n| *n != "state")
            .map(|n| {
                let mut out = String::new();
                let mut up = false;
                for c in n.chars() {
                    if c == '_' {
                        up = true;
                    } else if up {
                        out.extend(c.to_uppercase());
                        up = false;
                    } else {
                        out.push(c);
                    }
                }
                out
            })
            .collect();
        assert_eq!(keys, ["toggles", "digest", "confirmLoosen"]);

        let dir = temp_dir("camel");
        let state = ready_state(&dir);
        let digest = block_on(policy_settings_load_in(&state)).unwrap().digest.0;
        let read = |payload: &serde_json::Value| -> Result<_, String> {
            let get = |key: &str| {
                payload
                    .get(key)
                    .cloned()
                    .ok_or_else(|| format!("missing required key {key}"))
            };
            let toggles: Vec<ClassToggle> =
                serde_json::from_value(get(&keys[0])?).map_err(|e| e.to_string())?;
            let digest: String =
                serde_json::from_value(get(&keys[1])?).map_err(|e| e.to_string())?;
            let confirm: Vec<PolicyClass> =
                serde_json::from_value(get(&keys[2])?).map_err(|e| e.to_string())?;
            Ok((toggles, digest, confirm))
        };
        let toggles = serde_json::json!([{ "class": "command", "auto": true }]);

        let snake = serde_json::json!({
            "toggles": toggles, "digest": digest, "confirm_loosen": ["command"]
        });
        let err = read(&snake).unwrap_err();
        assert!(err.contains("confirmLoosen"), "{err}");
        assert!(!policy_path(&dir).exists());

        let camel = serde_json::json!({
            "toggles": toggles, "digest": digest, "confirmLoosen": ["command"]
        });
        let (toggles, digest, confirm) = read(&camel).unwrap();
        block_on(policy_settings_save_in(&state, toggles, digest, confirm)).unwrap();
        assert!(policy_path(&dir).exists());

        // A toggle with a key of its own (a wildcard, "all") is refused by `ClassToggle`.
        let wild = serde_json::json!({
            "toggles": [{ "class": "command", "auto": true, "all": true }],
            "digest": "x", "confirmLoosen": []
        });
        assert!(read(&wild).unwrap_err().contains("unknown field"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn load_before_ready_is_starting() {
        let state = AppState::default();
        assert_eq!(
            block_on(policy_settings_load_in(&state)).unwrap_err().code,
            "starting"
        );
        let err =
            block_on(policy_settings_save_in(&state, vec![], "x".into(), vec![])).unwrap_err();
        assert_eq!(err.code, "starting");
    }
}
