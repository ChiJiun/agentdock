//! `legacy_data_copy` / `legacy_data_skip` (P1-4): the two exits of the `legacy_data` startup
//! state. Both refuse in every other state, take no path from the frontend (the directories are
//! resolved again in Rust) and restart the app after the response was delivered.

use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use crate::commands::{join_error, IpcError};
use crate::data_dir::{copy_legacy, resolve_data_dirs, skip_legacy, DataDirs, LegacyDataError};
use crate::state::{AppState, StartupStatus};

/// One decision at a time (a second click waits instead of racing on the staging dir), and only
/// one per process: once a decision succeeded, everything until the restart is refused.
static DECIDED: Mutex<bool> = Mutex::new(false);
/// Lets the `Ok` response reach the frontend before the process is replaced.
const RESTART_DELAY: Duration = Duration::from_millis(500);

type Job = fn(&DataDirs) -> Result<(), LegacyDataError>;

/// "Copy old data and restart".
#[tauri::command]
pub async fn legacy_data_copy(
    app: tauri::AppHandle,
    state: tauri::State<'_, AppState>,
) -> Result<(), IpcError> {
    decide(app, &state, copy_legacy).await
}

/// "Start with empty data".
#[tauri::command]
pub async fn legacy_data_skip(
    app: tauri::AppHandle,
    state: tauri::State<'_, AppState>,
) -> Result<(), IpcError> {
    decide(app, &state, skip_legacy).await
}

async fn decide(app: tauri::AppHandle, state: &AppState, job: Job) -> Result<(), IpcError> {
    legacy_gate(state)?;
    let dirs = resolve_data_dirs(&app)?;
    tauri::async_runtime::spawn_blocking(move || once(&DECIDED, || job(&dirs)))
        .await
        .map_err(join_error)?
        .map_err(|e| IpcError {
            code: e.code().to_string(),
            message: e.to_string(),
        })?;
    std::thread::spawn(move || {
        std::thread::sleep(RESTART_DELAY);
        app.restart();
    });
    Ok(())
}

/// Runs `job` unless an earlier decision succeeded; records a success.
fn once(
    decided: &Mutex<bool>,
    job: impl FnOnce() -> Result<(), LegacyDataError>,
) -> Result<(), LegacyDataError> {
    let mut decided = decided.lock().unwrap_or_else(PoisonError::into_inner);
    if *decided {
        return Err(LegacyDataError::AlreadyDecided);
    }
    job()?;
    *decided = true;
    Ok(())
}

/// Only the `legacy_data` state may decide; every other state (starting, ready, failed) refuses.
pub(crate) fn legacy_gate(state: &AppState) -> Result<(), IpcError> {
    match state.status() {
        StartupStatus::LegacyData { .. } => Ok(()),
        _ => Err(IpcError {
            code: "not_legacy_data".to_string(),
            message: "there is no pending legacy data decision".to_string(),
        }),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn refused_unless_legacy_data() {
        let state = AppState::default();
        assert_eq!(legacy_gate(&state).unwrap_err().code, "not_legacy_data");
        let legacy = AppState::default();
        legacy.set(Err(StartupStatus::LegacyData {
            legacy_dir: "old".into(),
            data_dir: "new".into(),
            legacy_found: true,
        }));
        legacy_gate(&legacy).unwrap();
        let failed = AppState::default();
        failed.set(Err(StartupStatus::Failed {
            code: "x".into(),
            message: "m".into(),
            backup: None,
            data_dir: None,
        }));
        assert_eq!(legacy_gate(&failed).unwrap_err().code, "not_legacy_data");
        // Every other command keeps answering "not ready".
        assert_eq!(legacy.ready().unwrap_err().code, "startup_failed");
    }

    /// Review r1: after a successful decision the gate stays shut until the restart; a failed
    /// one may be retried.
    #[test]
    fn only_one_decision_succeeds() {
        let decided = Mutex::new(false);
        let err = once(&decided, || Err(LegacyDataError::LegacyInUse)).unwrap_err();
        assert_eq!(err.code(), "legacy_in_use");
        once(&decided, || Ok(())).unwrap();
        let mut ran = false;
        let err = once(&decided, || {
            ran = true;
            Ok(())
        })
        .unwrap_err();
        assert_eq!(err.code(), "already_decided");
        assert!(!ran);
    }
}
