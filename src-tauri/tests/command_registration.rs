//! CONVENTIONS §0 rule 8: every Tauri command is registered in all three places. A command
//! missing from one of them is refused by Tauri at run time and no other test notices.
//!
//! Set equalities, never substring searches: (1) the quoted names in `build.rs`'s
//! `.commands(&[..])`; (2) the `allow-*` permissions of `capabilities/default.json`, `allow-`
//! removed and `-` replaced by `_` (other entries such as `core:default` are ignored); (3) the
//! items of `generate_handler![..]` in `src/lib.rs`, each reduced to its last `::` segment.

use std::collections::BTreeSet;

/// Every `#[tauri::command]` of the app. A packet that adds a command adds it here.
const COMMANDS: &[&str] = &[
    "app_info",
    "adapters_list",
    "adapters_discover",
    "adapters_save",
    "adapter_test",
    "adapter_launch_preview",
    "startup_status",
    "attention_list",
    "acknowledge_opened",
    "workspace_trust_status",
    "workspace_trust_confirm",
    "workspace_trust_revoke",
    "environment_report",
    "changes_summary",
    "changes_file_diff",
    "checks_list",
    "checks_run",
    "checks_cancel",
    "checks_hold",
    "check_log",
    "session_config",
    "acceptance_define",
    "acceptance_confirm",
    "acceptance_reset",
    "approvals_pending",
    "approval_resolve",
    "approval_reveal",
    "legacy_data_copy",
    "legacy_data_skip",
    "projects_list",
    "project_register",
    "project_remove",
    "project_tier_preview",
    "project_tier_assess",
    "project_tier_set",
    "tasks_list",
    "task_create",
    "task_done",
    "task_prompt",
    "task_pause",
    "task_stop_turn",
    "task_cancel",
    "task_resume",
    "task_retry",
    "review_accept_without_pr",
    "review_findings",
    "review_proceed_to_pr",
    "review_send_back",
    "review_rerun",
    "task_push",
    "task_pr_preview",
    "task_create_pr",
    "operation_reconcile",
    "task_pr_status",
    "task_pr_check",
    "task_accept_ci",
    "task_ci_send_back",
    "task_fail_pr",
    "task_sessions",
    "transcript_page",
    "update_check",
    "update_install",
    "update_settings_get",
    "update_settings_set",
    "policy_settings_load",
    "policy_settings_save",
    "checks_load",
    "checks_save",
    "check_templates",
    "dogfood_summary",
    "dogfood_export",
];

const BUILD_RS: &str = include_str!("../build.rs");
const CAPABILITY: &str = include_str!("../capabilities/default.json");
const LIB_RS: &str = include_str!("../src/lib.rs");

fn expected() -> BTreeSet<String> {
    let set: BTreeSet<String> = COMMANDS.iter().map(|c| c.to_string()).collect();
    assert_eq!(set.len(), COMMANDS.len(), "duplicate in COMMANDS");
    set
}

/// The text between `open` (first occurrence) and the next `close`.
fn between<'a>(text: &'a str, open: &str, close: &str) -> &'a str {
    let start = text
        .find(open)
        .unwrap_or_else(|| panic!("{open} not found"))
        + open.len();
    let len = text[start..]
        .find(close)
        .unwrap_or_else(|| panic!("{close} not found after {open}"));
    &text[start..start + len]
}

fn build_rs_commands() -> BTreeSet<String> {
    let list = between(BUILD_RS, ".commands(&[", "]");
    let names: Vec<String> = list
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| {
            s.strip_prefix('"')
                .and_then(|s| s.strip_suffix('"'))
                .unwrap_or_else(|| panic!("not a quoted name in build.rs: {s}"))
                .to_string()
        })
        .collect();
    let set: BTreeSet<String> = names.iter().cloned().collect();
    assert_eq!(set.len(), names.len(), "duplicate in build.rs");
    set
}

fn capability_commands() -> BTreeSet<String> {
    let json: serde_json::Value = serde_json::from_str(CAPABILITY).unwrap();
    let permissions = json["permissions"].as_array().expect("permissions array");
    let names: Vec<String> = permissions
        .iter()
        .filter_map(|p| p.as_str())
        .filter_map(|p| p.strip_prefix("allow-"))
        .map(|p| p.replace('-', "_"))
        .collect();
    let set: BTreeSet<String> = names.iter().cloned().collect();
    assert_eq!(set.len(), names.len(), "duplicate in default.json");
    set
}

fn handler_commands() -> BTreeSet<String> {
    let list = between(LIB_RS, "generate_handler![", "]");
    let names: Vec<String> = list
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.rsplit("::").next().unwrap_or(s).to_string())
        .collect();
    let set: BTreeSet<String> = names.iter().cloned().collect();
    assert_eq!(set.len(), names.len(), "duplicate in generate_handler!");
    set
}

#[test]
fn every_command_is_registered() {
    let want = expected();
    assert_eq!(
        build_rs_commands(),
        want,
        "src-tauri/build.rs AppManifest commands"
    );
    assert_eq!(
        capability_commands(),
        want,
        "capabilities/default.json allow-*"
    );
    assert_eq!(handler_commands(), want, "src/lib.rs generate_handler!");
}
