#![forbid(unsafe_code)]
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

pub mod bootstrap;
pub mod commands;
pub mod data_dir;
pub mod events;
mod smoke;
pub mod state;

use std::sync::Arc;

use tauri::{Emitter, Manager};

use crate::bootstrap::{bootstrap, BootstrapInput};
use crate::commands::startup::STARTUP_EVENT;
use crate::data_dir::{
    finish_interrupted_copy, has_database, legacy_state, resolve_data_dirs, take_copied_notice,
    LegacyState,
};
use crate::state::{AppState, StartupStatus};

/// Builds the Tauri app and runs it. On failure prints the error and exits with code 1.
pub fn run() {
    let result = tauri::Builder::default()
        .manage(AppState::default())
        .invoke_handler(tauri::generate_handler![
            commands::app_info,
            commands::adapters_list,
            commands::adapters_discover,
            commands::adapters_save,
            commands::adapter_test::adapter_test,
            commands::adapter_test::adapter_launch_preview,
            commands::startup::startup_status,
            commands::attention::attention_list,
            commands::acknowledge::acknowledge_opened,
            commands::trust::workspace_trust_status,
            commands::trust::workspace_trust_confirm,
            commands::trust::workspace_trust_revoke,
            commands::environment::environment_report,
            commands::changes::changes_summary,
            commands::changes::changes_file_diff,
            commands::checks::checks_list,
            commands::checks::checks_run,
            commands::checks::checks_cancel,
            commands::checks::checks_hold,
            commands::checks::check_log,
            commands::session_config::session_config,
            commands::acceptance::acceptance_define,
            commands::acceptance::acceptance_confirm,
            commands::acceptance::acceptance_reset,
            commands::approvals::approvals_pending,
            commands::approvals::approval_resolve,
            commands::approvals::approval_reveal,
            commands::legacy_data::legacy_data_copy,
            commands::legacy_data::legacy_data_skip,
            commands::projects::projects_list,
            commands::projects::project_register,
            commands::projects::project_remove,
            commands::project_tier::project_tier_preview,
            commands::project_tier::project_tier_assess,
            commands::project_tier::project_tier_set,
            commands::tasks::tasks_list,
            commands::tasks::task_create,
            commands::tasks::task_done,
            commands::tasks::task_prompt,
            commands::tasks::task_pause,
            commands::tasks::task_stop_turn,
            commands::tasks::task_cancel,
            commands::tasks::task_resume,
            commands::tasks::task_retry,
            commands::review::review_accept_without_pr,
            commands::review::review_findings,
            commands::review::review_proceed_to_pr,
            commands::review::review_send_back,
            commands::review::review_rerun,
            commands::publish::task_push,
            commands::publish::task_pr_preview,
            commands::publish::task_create_pr,
            commands::publish::operation_reconcile,
            commands::ci::task_pr_status,
            commands::ci::task_pr_check,
            commands::ci::task_accept_ci,
            commands::ci::task_ci_send_back,
            commands::ci::task_fail_pr,
            commands::transcript::task_sessions,
            commands::transcript::transcript_page,
            commands::update::update_check,
            commands::update::update_install,
            commands::update::update_settings_get,
            commands::update::update_settings_set,
            commands::policy_settings::policy_settings_load,
            commands::policy_settings::policy_settings_save,
            commands::check_settings::checks_load,
            commands::check_settings::checks_save,
            commands::check_settings::check_templates,
            commands::dogfood::dogfood_summary,
            commands::dogfood::dogfood_export
        ])
        .setup(|app| {
            smoke::install(app);
            start(app.handle());
            Ok(())
        })
        .run(tauri::generate_context!());
    if let Err(err) = result {
        eprintln!("agentdock: failed to run the Tauri application: {err}");
        std::process::exit(1);
    }
}

/// Runs `bootstrap` off the UI thread (the window shows "starting" meanwhile), then fills
/// `AppState` once and emits `startup-status`. Never panics; a failure is reported, not retried.
/// Data of an earlier build in the legacy folder (P1-4) stops here, before anything opens a store:
/// the user decides through `legacy_data_copy` / `legacy_data_skip`.
fn start(app: &tauri::AppHandle) {
    let handle = app.clone();
    let dirs = resolve_data_dirs(app);
    let home_dirs: Vec<_> = app.path().home_dir().into_iter().collect();
    tauri::async_runtime::spawn(async move {
        let mut notice = None;
        let result = match dirs {
            Err(_) => Err(failed(
                "startup_io",
                "the app data directory could not be resolved",
            )),
            Ok(dirs) => tauri::async_runtime::spawn_blocking(move || {
                if let Err(e) = finish_interrupted_copy(&dirs) {
                    eprintln!(
                        "agentdock: could not finish an interrupted legacy copy: {}",
                        e.code()
                    );
                }
                if let LegacyState::Pending { legacy_dir } = legacy_state(&dirs) {
                    return (
                        Err(StartupStatus::LegacyData {
                            legacy_found: has_database(&legacy_dir),
                            legacy_dir: legacy_dir.display().to_string(),
                            data_dir: dirs.data_dir.display().to_string(),
                        }),
                        None,
                    );
                }
                let data_dir = dirs.data_dir;
                // Non-UTF-8 entries cannot be secrets the redactor matches; skip them.
                let host_env: Vec<(String, String)> = std::env::vars_os()
                    .filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?)))
                    .collect();
                let ready = bootstrap(BootstrapInput {
                    data_dir: data_dir.clone(),
                    host_env: &host_env,
                    home_dirs,
                    now: agentdock_core::time::Timestamp::now(),
                })
                .map(Arc::new);
                let notice = ready
                    .is_ok()
                    .then(|| take_copied_notice(&data_dir))
                    .flatten();
                (ready, notice)
            })
            .await
            .map(|(ready, shown)| {
                notice = shown;
                ready
            })
            .unwrap_or_else(|_| Err(failed("startup_internal", "the startup task stopped"))),
        };
        // Approval expiry (P4-3a) runs only once startup succeeded (after recovery).
        if let Ok(ready) = &result {
            tauri::async_runtime::spawn(Arc::clone(&ready.approvals).run_expiry_loop());
            events::spawn_store_change_emitter(handle.clone(), Arc::clone(&ready.store));
            // Project services, then the 1 s task scheduler (P8-3a), also only after recovery.
            tauri::async_runtime::spawn(commands::tasks::warm_projects_then_tick(Arc::clone(
                ready,
            )));
        }
        // `try_state` instead of `state`: never panic (AppState is managed in `run`).
        if let Some(state) = handle.try_state::<AppState>() {
            if let Some(old) = notice {
                state.set_legacy_notice(old);
            }
            state.set(result);
            let _ = handle.emit(STARTUP_EVENT, state.status());
        }
    });
}

fn failed(code: &str, message: &str) -> StartupStatus {
    StartupStatus::Failed {
        code: code.to_string(),
        message: message.to_string(),
        backup: None,
        data_dir: None,
    }
}
