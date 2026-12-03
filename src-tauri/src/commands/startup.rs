//! `startup_status` (P3-7): the only command that does not call `AppState::ready()` (every other
//! command, `app_info` included, answers `starting` / `startup_failed` until startup is Ready).

use crate::state::{AppState, StartupStatus};

/// Event emitted once when startup finished (ready or failed), with a [`StartupStatus`] payload.
pub const STARTUP_EVENT: &str = "startup-status";

#[tauri::command]
pub fn startup_status(state: tauri::State<'_, AppState>) -> StartupStatus {
    state.status()
}
