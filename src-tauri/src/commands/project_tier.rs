//! Project policy tier commands (P2-10b). An assessment writes nothing; only `project_tier_set`
//! (and `project_register` with a tier) records a tier, for the user's own click. The backend
//! checks the digest of the assessment that was shown and the second confirmation for a lower
//! tier (`ProjectTierService`).
//!
//! IPC error codes (stable snake_case, mirrored by
//! `src-tauri/tests/fixtures/ipc/project_tier_view.json` `error_codes`): see [`tier_error_code`],
//! plus `bad_tier` for a number outside 0 to 4; a malformed project id is `unknown_project`.

use agentdock_core::ProjectId;
use agentdock_orchestrator::project_tier::{ConfirmedTier, TierAssessment, TierError};
use agentdock_policy::tier::{DeclarationState, PolicyTier, TierEvidence};
use serde::Serialize;

use crate::commands::projects::{project_error, project_error_code};
use crate::commands::IpcError;
use crate::state::AppState;

/// What the user is shown before choosing a tier (IPC-only; this type is the authority, mirrored
/// to TS through `project_tier_view.json` `view`). Absent fields are omitted, never `null`
/// (CONVENTIONS §3). Evidence and `declaration_reason` are repository text, already redacted.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TierAssessmentView {
    pub current: u8,
    pub suggested: u8,
    pub detector: u8,
    pub conflict: bool,
    pub upgrade_suggested: bool,
    pub rules_version: String,
    pub evidence: Vec<TierEvidence>,
    pub evidence_truncated: bool,
    pub listing_truncated: bool,
    pub declaration: DeclarationState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub declaration_reason: Option<String>,
    pub digest: String,
}

impl From<TierAssessment> for TierAssessmentView {
    fn from(a: TierAssessment) -> Self {
        Self {
            current: a.current.as_u8(),
            suggested: a.basis.suggested_tier.as_u8(),
            detector: a.basis.detector_tier.as_u8(),
            conflict: a.conflict,
            upgrade_suggested: a.upgrade_suggested,
            rules_version: a.basis.rules_version,
            evidence: a.basis.evidence,
            evidence_truncated: a.basis.evidence_truncated,
            listing_truncated: a.basis.listing_truncated,
            declaration: a.basis.declaration,
            declaration_reason: a.declaration_reason,
            digest: a.digest,
        }
    }
}

/// The stable IPC code of every `TierError` variant.
pub fn tier_error_code(err: &TierError) -> &'static str {
    match err {
        TierError::UnknownProject => "unknown_project",
        TierError::AssessmentChanged => "assessment_changed",
        TierError::LowerNotConfirmed => "lower_not_confirmed",
        TierError::Unchanged => "tier_unchanged",
        TierError::Project(e) => project_error_code(e),
        TierError::Trust(_) => "trust_failed",
        TierError::Store(_) => "store_failed",
    }
}

pub(crate) fn tier_error(err: TierError) -> IpcError {
    let code = tier_error_code(&err).to_string();
    let message = match err {
        TierError::Project(e) => return project_error(e),
        // May quote SQL text.
        TierError::Store(_) => "the project's tier could not be read or saved".to_string(),
        other => other.to_string(),
    };
    IpcError { code, message }
}

/// The user's choice as the frontend sends it. A choice without the digest of an assessment gets
/// a digest nothing matches, so the backend answers `assessment_changed`.
pub(crate) fn confirmed_tier(
    tier: u8,
    shown_digest: Option<String>,
    confirm_lower: Option<bool>,
) -> Result<ConfirmedTier, IpcError> {
    Ok(ConfirmedTier {
        tier: PolicyTier::try_from(tier).map_err(|e| IpcError {
            code: "bad_tier".to_string(),
            message: e.to_string(),
        })?,
        shown_digest: shown_digest.unwrap_or_default(),
        confirm_lower: confirm_lower.unwrap_or(false),
    })
}

/// Assesses a folder that is not registered yet; `path` is what the user typed.
#[tauri::command]
pub async fn project_tier_preview(
    state: tauri::State<'_, AppState>,
    path: String,
) -> Result<TierAssessmentView, IpcError> {
    project_tier_preview_in(&state, &path).await
}

pub(crate) async fn project_tier_preview_in(
    state: &AppState,
    path: &str,
) -> Result<TierAssessmentView, IpcError> {
    let ready = state.ready()?;
    let assessment = ready.project_tiers.preview(path).await;
    Ok(assessment.map_err(tier_error)?.into())
}

/// Assesses a registered project.
#[tauri::command]
pub async fn project_tier_assess(
    state: tauri::State<'_, AppState>,
    project_id: String,
) -> Result<TierAssessmentView, IpcError> {
    project_tier_assess_in(&state, &project_id).await
}

pub(crate) async fn project_tier_assess_in(
    state: &AppState,
    project_id: &str,
) -> Result<TierAssessmentView, IpcError> {
    let ready = state.ready()?;
    let assessment = ready.project_tiers.assess(&parse_id(project_id)?).await;
    Ok(assessment.map_err(tier_error)?.into())
}

/// Records the tier the user confirmed and returns it.
#[tauri::command]
pub async fn project_tier_set(
    state: tauri::State<'_, AppState>,
    project_id: String,
    tier: u8,
    shown_digest: String,
    confirm_lower: bool,
) -> Result<u8, IpcError> {
    project_tier_set_in(&state, &project_id, tier, shown_digest, confirm_lower).await
}

pub(crate) async fn project_tier_set_in(
    state: &AppState,
    project_id: &str,
    tier: u8,
    shown_digest: String,
    confirm_lower: bool,
) -> Result<u8, IpcError> {
    let ready = state.ready()?;
    let id = parse_id(project_id)?;
    let choice = confirmed_tier(tier, Some(shown_digest), Some(confirm_lower))?;
    let set = ready.project_tiers.set_tier(&id, choice).await;
    Ok(set.map_err(tier_error)?.as_u8())
}

fn parse_id(project_id: &str) -> Result<ProjectId, IpcError> {
    ProjectId::parse(project_id).map_err(|_| tier_error(TierError::UnknownProject))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use crate::commands::projects::{project_register_in, projects_list_in};
    use agentdock_core::Sha256Hex;
    use agentdock_orchestrator::projects::ProjectError;
    use agentdock_orchestrator::TrustError;
    use agentdock_policy::tier::{DeclarationStatus, TierBasis, TierSignalKind};
    use std::path::Path;
    use std::process::Command;
    use tauri::async_runtime::block_on;

    fn fixture() -> serde_json::Value {
        serde_json::from_str(include_str!(
            "../../tests/fixtures/ipc/project_tier_view.json"
        ))
        .unwrap()
    }

    #[test]
    fn project_tier_view_matches_fixture() {
        let assessment = TierAssessment {
            current: PolicyTier::Tier2,
            basis: TierBasis {
                suggested_tier: PolicyTier::Tier3,
                detector_tier: PolicyTier::Tier3,
                rules_version: "builtin-2".into(),
                evidence: vec![
                    TierEvidence {
                        rule_id: "builtin.payments_auth".into(),
                        signal: TierSignalKind::Dependency,
                        tier: PolicyTier::Tier3,
                        path: Some("web/package.json".into()),
                        detail: Some("npm: stripe".into()),
                    },
                    TierEvidence {
                        rule_id: "declaration".into(),
                        signal: TierSignalKind::Declaration,
                        tier: PolicyTier::Tier0,
                        path: Some(".agentdock/policy.json".into()),
                        detail: None,
                    },
                ],
                evidence_truncated: false,
                listing_truncated: true,
                declaration: DeclarationState {
                    status: DeclarationStatus::Valid,
                    tier: Some(PolicyTier::Tier0),
                    sha256: Some(Sha256Hex::parse(&"a".repeat(64)).unwrap()),
                },
            },
            conflict: true,
            upgrade_suggested: true,
            declaration_reason: Some("只有文件 <b>docs</b>".into()),
            digest: "b".repeat(64),
        };
        let view = TierAssessmentView::from(assessment.clone());
        assert_eq!(serde_json::to_value(&view).unwrap(), fixture()["view"]);

        let mut other = assessment;
        other.declaration_reason = None;
        other.basis.suggested_tier = PolicyTier::Tier4;
        let json = serde_json::to_value(TierAssessmentView::from(other)).unwrap();
        assert!(json.get("declaration_reason").is_none());
        assert_eq!([&json["suggested"], &json["detector"]], [4, 3]);
    }

    #[test]
    fn tier_error_codes_match_fixture() {
        let all = [
            TierError::UnknownProject,
            TierError::AssessmentChanged,
            TierError::LowerNotConfirmed,
            TierError::Unchanged,
            TierError::Project(ProjectError::NotFound),
            TierError::Trust(TrustError::Store("x".into())),
            TierError::Store(agentdock_store::Error::Busy),
        ];
        // A new variant fails to compile here until it is listed above and in the fixture.
        let position = |e: &TierError| match e {
            TierError::UnknownProject => 0,
            TierError::AssessmentChanged => 1,
            TierError::LowerNotConfirmed => 2,
            TierError::Unchanged => 3,
            TierError::Project(_) => 4,
            TierError::Trust(_) => 5,
            TierError::Store(_) => 6,
        };
        for (i, e) in all.iter().enumerate() {
            assert_eq!(position(e), i);
        }
        let mut codes: Vec<String> = all.iter().map(|e| tier_error_code(e).into()).collect();
        codes.push(confirmed_tier(5, None, None).unwrap_err().code);
        assert_eq!(fixture()["error_codes"], serde_json::json!(codes));

        let err = tier_error(TierError::Store(agentdock_store::Error::Rejected(
            "SELECT secret".into(),
        )));
        assert_eq!(err.code, "store_failed");
        assert!(!err.message.contains("SELECT"), "{}", err.message);
    }

    #[test]
    fn a_choice_without_digest_or_confirmation_is_not_a_confirmation() {
        let choice = confirmed_tier(3, None, None).unwrap();
        assert_eq!(choice.tier, PolicyTier::Tier3);
        assert_eq!(choice.shown_digest, "");
        assert!(!choice.confirm_lower);
    }

    fn temp_dir(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "agent dock 測試-tier-ipc-{tag}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn ready_state(dir: &Path) -> AppState {
        let path = std::env::var("PATH").unwrap_or_default();
        let state = AppState::default();
        let boot = crate::bootstrap::bootstrap(crate::bootstrap::BootstrapInput {
            data_dir: dir.join("app data"),
            host_env: &[("PATH".to_string(), path)],
            home_dirs: vec![],
            now: agentdock_core::time::Timestamp::now(),
        })
        .unwrap();
        state.set(Ok(std::sync::Arc::new(boot)));
        state
    }

    /// The commands end to end: preview, register with the chosen tier, assess, set.
    #[test]
    fn preview_register_assess_and_set_a_tier() {
        let dir = temp_dir("flow");
        let state = ready_state(&dir);
        let repo = dir.join("repo 專案");
        std::fs::create_dir_all(&repo).unwrap();
        std::fs::write(
            repo.join("package.json"),
            r#"{"dependencies":{"stripe":"1"}}"#,
        )
        .unwrap();
        let init = Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args(["init", "-q", "-b", "main"])
            .status()
            .unwrap();
        assert!(init.success());
        let typed = repo.to_str().unwrap().to_owned();

        let seen = block_on(project_tier_preview_in(&state, &typed)).unwrap();
        assert_eq!((seen.current, seen.suggested), (2, 3));
        assert!(seen.upgrade_suggested);
        let register = |tier, digest: Option<&str>, lower| {
            let digest = digest.map(str::to_owned);
            block_on(project_register_in(
                &state,
                typed.clone(),
                None,
                tier,
                digest,
                lower,
            ))
        };
        let refused = [
            (register(Some(3), None, None), "assessment_changed"),
            (register(Some(5), Some(&seen.digest), None), "bad_tier"),
            (
                register(Some(1), Some(&seen.digest), Some(false)),
                "lower_not_confirmed",
            ),
        ];
        for (result, code) in refused {
            assert_eq!(result.unwrap_err().code, code);
        }
        assert!(block_on(projects_list_in(&state)).unwrap().is_empty());
        let view = register(Some(3), Some(&seen.digest), None).unwrap();
        assert_eq!(view.policy_tier, 3);

        let id = view.project_id;
        let seen = block_on(project_tier_assess_in(&state, &id)).unwrap();
        assert_eq!((seen.current, seen.upgrade_suggested), (3, false));
        let set = |tier, digest: &str, lower| {
            block_on(project_tier_set_in(&state, &id, tier, digest.into(), lower))
        };
        for (tier, digest, code) in [
            (5, seen.digest.as_str(), "bad_tier"),
            (4, "unknown", "assessment_changed"),
            (3, seen.digest.as_str(), "tier_unchanged"),
            (2, seen.digest.as_str(), "lower_not_confirmed"),
        ] {
            assert_eq!(set(tier, digest, false).unwrap_err().code, code);
        }
        assert_eq!(set(2, &seen.digest, true).unwrap(), 2);
        assert_eq!(
            block_on(projects_list_in(&state)).unwrap()[0].policy_tier,
            2
        );

        for bad in ["../etc", ProjectId::generate().as_str()] {
            let err = block_on(project_tier_assess_in(&state, bad)).unwrap_err();
            assert_eq!(err.code, "unknown_project");
        }
        let gone = dir.join("missing");
        let err = block_on(project_tier_preview_in(&state, gone.to_str().unwrap())).unwrap_err();
        assert_eq!(err.code, "not_found");
        drop(state);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn tier_commands_are_refused_until_ready() {
        let state = AppState::default();
        let id = ProjectId::generate();
        let err = block_on(project_tier_preview_in(&state, "x")).unwrap_err();
        assert_eq!(err.code, "starting");
        let err = block_on(project_tier_assess_in(&state, id.as_str())).unwrap_err();
        assert_eq!(err.code, "starting");
        let set = project_tier_set_in(&state, id.as_str(), 3, "x".into(), false);
        let err = block_on(set).unwrap_err();
        assert_eq!(err.code, "starting");
    }
}
