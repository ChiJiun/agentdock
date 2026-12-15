// Build scripts may use `expect`; the no-expect rule applies to crate code (CONVENTIONS §3).
#![allow(clippy::expect_used)]

fn main() {
    let attrs =
        tauri_build::Attributes::new().app_manifest(tauri_build::AppManifest::new().commands(&[
            "app_info",
            "adapters_list",
            "adapters_discover",
            "adapters_save",
            "adapter_test",
            "adapter_launch_preview",
            "startup_status",
            "attention_list",
            "workspace_trust_status",
            "workspace_trust_confirm",
            "workspace_trust_revoke",
            "environment_report",
            "changes_summary",
            "changes_file_diff",
            "checks_list",
            "checks_run",
            "checks_cancel",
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
            "tasks_list",
            "task_create",
            "task_prompt",
            "task_pause",
            "task_stop_turn",
            "task_cancel",
            "task_resume",
            "task_retry",
            "task_sessions",
            "transcript_page",
        ]));
    tauri_build::try_build(attrs).expect("tauri build script failed");
}
