//! P2-10b §6 `project_tier.rs`: `ProjectTierService` and the tier of a registration, against a
//! temp store and real folders. Trust is confirmed as a task launch does it (with a worktree).

mod common;

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use agentdock_core::payload::project::{
    DeclarationStatus, PolicyTier, ProjectPolicyTierChangedPayload, ProjectRegisteredPayload,
};
use agentdock_core::redact::Redactor;
use agentdock_core::{sha256_bytes, ActorKind, AuthorityId, EventEnvelope, ProjectId};
use agentdock_orchestrator::project_tier::{
    ConfirmedTier, ProjectTierService, TierAssessment, TierError,
};
use agentdock_orchestrator::projects::{ProjectError, ProjectService, RegisterProject};
use agentdock_orchestrator::TrustGate;
use agentdock_policy::trust::TrustStatus;
use agentdock_store::{OpenOptions, ProjectRow, Store};
use common::{all_events, assert_replays, change_tier, TempDir};

const DECLARATION: &str = ".agentdock/policy.json";
/// Matches `builtin.payments_auth` (tier 3).
const STRIPE: &str = r#"{"dependencies": {"stripe": "1"}}"#;

static GIT_HOME: OnceLock<PathBuf> = OnceLock::new();

/// Points git's user configuration at a private directory, once per test process.
fn isolate_git_env() {
    GIT_HOME.get_or_init(|| {
        let home = TempDir::new("home");
        let path = home.path().to_path_buf();
        std::mem::forget(home);
        for key in ["HOME", "USERPROFILE", "XDG_CONFIG_HOME", "GNUPGHOME"] {
            std::env::set_var(key, &path);
        }
        std::env::set_var("GIT_CONFIG_GLOBAL", path.join(".gitconfig"));
        path
    });
}

fn path_dirs() -> Vec<PathBuf> {
    std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()).collect()
}

fn git_init(dir: &Path) {
    let exe = path_dirs()
        .into_iter()
        .map(|d| d.join(if cfg!(windows) { "git.exe" } else { "git" }))
        .find(|c| c.is_absolute() && c.is_file())
        .expect("no git on PATH");
    let out = Command::new(exe)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .arg("-C")
        .arg(dir)
        .args(["init", "-q", "-b", "main"])
        .output()
        .unwrap();
    assert!(out.status.success(), "git init");
}

fn write(root: &Path, rel: &str, content: &str) {
    let path = rel.split('/').fold(root.to_path_buf(), |p, c| p.join(c));
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, content).unwrap();
}

fn declaration(tier: u8, reason: &str) -> String {
    serde_json::json!({"schema_version": 1, "tier": tier, "reason": reason}).to_string()
}

struct Fx {
    projects: ProjectService,
    tiers: Arc<ProjectTierService>,
    trust: Arc<TrustGate>,
    store: Arc<Store>,
    /// Canonical; an empty repository.
    repo: PathBuf,
    /// Stands for a task worktree of `repo`.
    worktree: PathBuf,
    _dir: TempDir,
}

fn fx_with(tag: &str, budget: Option<Duration>) -> Fx {
    isolate_git_env();
    let dir = TempDir::new(tag);
    let root = dunce::canonicalize(dir.path()).unwrap();
    let (app_data, repo, worktree) = (
        root.join("app data"),
        root.join("repo 專案"),
        root.join("工作 tree"),
    );
    for d in [&app_data, &repo, &worktree] {
        std::fs::create_dir_all(d).unwrap();
    }
    git_init(&repo);
    let store = Arc::new(
        Store::open(OpenOptions {
            path: app_data.join("事件 store.db"),
            authority: AuthorityId::local(),
        })
        .unwrap(),
    );
    let trust = Arc::new(TrustGate::new(
        app_data.join("workspace-trust.json"),
        app_data.join("trust-rules.json"),
    ));
    let (s, t) = (Arc::clone(&store), Arc::clone(&trust));
    let tiers = Arc::new(match budget {
        Some(budget) => ProjectTierService::with_budget(s, t, budget),
        None => ProjectTierService::new(s, t),
    });
    let projects = ProjectService::new(
        Arc::clone(&store),
        Arc::new(Redactor::new(&[], &[])),
        app_data,
        path_dirs(),
        Arc::clone(&tiers),
    );
    Fx {
        projects,
        tiers,
        trust,
        store,
        repo,
        worktree,
        _dir: dir,
    }
}

fn fx(tag: &str) -> Fx {
    fx_with(tag, None)
}

fn choose(a: &TierAssessment, tier: PolicyTier, confirm_lower: bool) -> ConfirmedTier {
    ConfirmedTier {
        tier,
        shown_digest: a.digest.clone(),
        confirm_lower,
    }
}

impl Fx {
    fn repo_text(&self) -> String {
        self.repo.to_str().unwrap().to_owned()
    }

    async fn register(&self, tier: Option<ConfirmedTier>) -> Result<ProjectId, TierError> {
        self.projects
            .register(RegisterProject {
                path: self.repo_text(),
                name: None,
                tier,
            })
            .await
    }

    /// What the dialog before a launch does.
    fn trust_with_worktree(&self) {
        let status = self.trust.status(&self.repo, Some(&self.worktree)).unwrap();
        let TrustStatus::NeedsConfirmation { shown_digest, .. } = status else {
            panic!("nothing to confirm");
        };
        self.trust
            .confirm(&self.repo, Some(&self.worktree), &shown_digest)
            .unwrap();
    }

    async fn preview(&self) -> TierAssessment {
        self.tiers.preview(&self.repo_text()).await.unwrap()
    }

    async fn assess(&self, id: &ProjectId) -> TierAssessment {
        self.tiers.assess(id).await.unwrap()
    }

    fn row(&self, id: &ProjectId) -> ProjectRow {
        self.store.project(id).unwrap().unwrap()
    }

    fn tier(&self, id: &ProjectId) -> PolicyTier {
        self.row(id).policy_tier
    }

    fn of_type(&self, ty: &str) -> Vec<EventEnvelope> {
        all_events(&self.store)
            .into_iter()
            .filter(|e| e.event_type.as_str() == ty)
            .collect()
    }

    fn changes(&self) -> Vec<ProjectPolicyTierChangedPayload> {
        self.of_type("project.policy_tier_changed")
            .into_iter()
            .map(|e| {
                assert_eq!(e.actor.kind, ActorKind::User);
                serde_json::from_value(e.payload).unwrap()
            })
            .collect()
    }

    fn registered(&self) -> ProjectRegisteredPayload {
        let last = self.of_type("project.registered").pop().unwrap();
        serde_json::from_value(last.payload).unwrap()
    }
}

#[tokio::test]
async fn set_tier_writes_user_event_with_basis() {
    let f = fx("basis");
    let text = declaration(3, "Handles payments.");
    write(&f.repo, DECLARATION, &text);
    f.trust_with_worktree();
    let id = f.register(None).await.unwrap();
    let shown = f.assess(&id).await;
    assert_eq!(shown.current, PolicyTier::Tier2);
    assert!(shown.upgrade_suggested && !shown.conflict);
    assert_eq!(
        shown.declaration_reason.as_deref(),
        Some("Handles payments.")
    );

    let new = f
        .tiers
        .set_tier(&id, choose(&shown, PolicyTier::Tier3, false))
        .await
        .unwrap();
    assert_eq!((new, f.tier(&id)), (PolicyTier::Tier3, PolicyTier::Tier3));
    let changes = f.changes();
    assert_eq!(changes.len(), 1);
    assert_eq!(
        (changes[0].from, changes[0].to),
        (PolicyTier::Tier2, PolicyTier::Tier3)
    );
    assert_eq!(changes[0].basis, shown.basis);
    assert_eq!(changes[0].basis.rules_version, "builtin-2");
    let declared = &changes[0].basis.declaration;
    assert_eq!(declared.status, DeclarationStatus::Valid);
    assert_eq!(declared.sha256, Some(sha256_bytes(text.as_bytes())));

    let again = f
        .tiers
        .set_tier(&id, choose(&shown, PolicyTier::Tier3, false))
        .await;
    assert!(matches!(again, Err(TierError::Unchanged)), "{again:?}");
    assert_eq!(f.changes().len(), 1);
    assert_replays(&f.store);
}

#[tokio::test]
async fn lower_requires_confirm() {
    let f = fx("lower");
    let id = f.register(None).await.unwrap();
    change_tier(&f.store, &id, PolicyTier::Tier2, PolicyTier::Tier3);
    let shown = f.assess(&id).await;
    let got = f
        .tiers
        .set_tier(&id, choose(&shown, PolicyTier::Tier1, false))
        .await;
    assert!(matches!(got, Err(TierError::LowerNotConfirmed)), "{got:?}");
    assert_eq!((f.changes().len(), f.tier(&id)), (1, PolicyTier::Tier3));
    f.tiers
        .set_tier(&id, choose(&shown, PolicyTier::Tier1, true))
        .await
        .unwrap();
    assert_eq!((f.changes().len(), f.tier(&id)), (2, PolicyTier::Tier1));
    assert_replays(&f.store);
}

/// The lowering is judged against the tier in the store, not the one the dialog showed.
#[tokio::test]
async fn raise_since_shown_makes_the_choice_a_lowering() {
    let f = fx("raised since");
    let id = f.register(None).await.unwrap();
    let shown = f.assess(&id).await;
    assert_eq!(shown.current, PolicyTier::Tier2);
    change_tier(&f.store, &id, PolicyTier::Tier2, PolicyTier::Tier4);
    let got = f
        .tiers
        .set_tier(&id, choose(&shown, PolicyTier::Tier3, false))
        .await;
    assert!(matches!(got, Err(TierError::LowerNotConfirmed)), "{got:?}");
    assert_eq!(f.tier(&id), PolicyTier::Tier4);
}

#[tokio::test]
async fn assessment_changed_rejected() {
    let f = fx("changed");
    write(&f.repo, DECLARATION, &declaration(3, "One."));
    f.trust_with_worktree();
    // The digest of a preview is not one of the registered project.
    let previewed = f.preview().await;
    let id = f.register(None).await.unwrap();
    let got = f
        .tiers
        .set_tier(&id, choose(&previewed, PolicyTier::Tier3, false))
        .await;
    assert!(matches!(got, Err(TierError::AssessmentChanged)), "{got:?}");

    let shown = f.assess(&id).await;
    assert_eq!(shown.digest, previewed.digest);
    write(&f.repo, DECLARATION, &declaration(3, "Two."));
    let got = f
        .tiers
        .set_tier(&id, choose(&shown, PolicyTier::Tier3, false))
        .await;
    assert!(matches!(got, Err(TierError::AssessmentChanged)), "{got:?}");
    assert!(f.changes().is_empty());

    let shown = f.assess(&id).await;
    // Trust withdrawn: the declaration the user saw can no longer be read.
    f.trust.revoke(&f.repo).unwrap();
    let got = f
        .tiers
        .set_tier(&id, choose(&shown, PolicyTier::Tier3, false))
        .await;
    assert!(matches!(got, Err(TierError::AssessmentChanged)), "{got:?}");
    f.trust_with_worktree();
    f.tiers
        .set_tier(&id, choose(&shown, PolicyTier::Tier3, false))
        .await
        .unwrap();
}

#[tokio::test]
async fn truncated_assessment_can_be_confirmed() {
    let f = fx_with("truncated", Some(Duration::ZERO));
    write(&f.repo, "package.json", STRIPE);
    let id = f.register(None).await.unwrap();
    let shown = f.assess(&id).await;
    assert!(shown.basis.listing_truncated);
    assert_eq!(shown.basis.suggested_tier, PolicyTier::Tier2);
    f.tiers
        .set_tier(&id, choose(&shown, PolicyTier::Tier3, false))
        .await
        .unwrap();
    assert!(f.changes()[0].basis.listing_truncated);
}

#[tokio::test]
async fn reregister_keeps_lowering_confirmation() {
    let f = fx("reregister");
    let first = f.preview().await;
    assert_eq!(first.current, PolicyTier::Tier2);
    let id = f
        .register(Some(choose(&first, PolicyTier::Tier3, false)))
        .await
        .unwrap();
    f.projects.remove(&id).await.unwrap();

    let shown = f.preview().await;
    assert_eq!(shown.current, PolicyTier::Tier3);
    let got = f
        .register(Some(choose(&shown, PolicyTier::Tier2, false)))
        .await;
    assert!(matches!(got, Err(TierError::LowerNotConfirmed)), "{got:?}");
    assert!(f.store.projects().unwrap().is_empty());

    // Without a choice the tier stays, with a new basis.
    let id = f.register(None).await.unwrap();
    assert_eq!(f.tier(&id), PolicyTier::Tier3);
    let recorded = f.registered();
    assert_eq!(recorded.policy_tier, Some(PolicyTier::Tier3));
    assert_eq!(recorded.tier_basis, Some(shown.basis.clone()));
    f.projects.remove(&id).await.unwrap();

    let id = f
        .register(Some(choose(&shown, PolicyTier::Tier2, true)))
        .await
        .unwrap();
    assert_eq!(f.tier(&id), PolicyTier::Tier2);
    f.projects.remove(&id).await.unwrap();
    // The latest removal counts, and tier 2 records no tier.
    let id = f.register(None).await.unwrap();
    assert_eq!(f.registered().policy_tier, None);
    assert_eq!(f.tier(&id), PolicyTier::Tier2);
    assert_replays(&f.store);
}

/// The basis of a kept tier decides nothing, so a broken trust file does not block it.
#[tokio::test]
async fn kept_tier_survives_unreadable_trust_file() {
    let f = fx("trust file");
    let shown = f.preview().await;
    let id = f
        .register(Some(choose(&shown, PolicyTier::Tier4, false)))
        .await
        .unwrap();
    f.projects.remove(&id).await.unwrap();
    write(&f.repo, DECLARATION, &declaration(0, "x"));
    let app_data = f.repo.parent().unwrap().join("app data");
    std::fs::write(app_data.join("workspace-trust.json"), "{").unwrap();
    let got = f.tiers.preview(&f.repo_text()).await;
    assert!(matches!(got, Err(TierError::Trust(_))), "{got:?}");
    let id = f.register(None).await.unwrap();
    assert_eq!(f.tier(&id), PolicyTier::Tier4);
    assert_eq!(
        f.registered().tier_basis.unwrap().declaration.status,
        DeclarationStatus::NotReadUntrusted
    );
}

#[tokio::test]
async fn upgrade_suggested_never_applies_itself() {
    let f = fx("upgrade");
    write(&f.repo, "package.json", STRIPE);
    let id = f.register(None).await.unwrap();
    let before = all_events(&f.store).len();
    let shown = f.assess(&id).await;
    assert!(shown.upgrade_suggested);
    assert_eq!(shown.basis.suggested_tier, PolicyTier::Tier3);
    assert_eq!(all_events(&f.store).len(), before);
    assert_eq!(f.tier(&id), PolicyTier::Tier2);
}

#[tokio::test]
async fn declaration_looser_not_applied() {
    let f = fx("looser");
    write(&f.repo, "package.json", STRIPE);
    write(&f.repo, ".mcp.json", "{}");
    write(&f.worktree, ".mcp.json", "{}");
    write(&f.repo, DECLARATION, &declaration(0, "Notes."));
    f.trust_with_worktree();
    let id = f.register(None).await.unwrap();
    change_tier(&f.store, &id, PolicyTier::Tier2, PolicyTier::Tier3);
    let shown = f.assess(&id).await;
    assert!(shown.conflict && !shown.upgrade_suggested);
    assert_eq!(shown.basis.declaration.tier, Some(PolicyTier::Tier0));
    assert_eq!(shown.basis.suggested_tier, PolicyTier::Tier3);
    assert_eq!((f.changes().len(), f.tier(&id)), (1, PolicyTier::Tier3));
}

#[tokio::test]
async fn untrusted_workspace_ignores_declaration() {
    let f = fx("untrusted");
    write(&f.repo, DECLARATION, &declaration(4, "Raft core."));
    let id = f.register(None).await.unwrap();
    for shown in [f.preview().await, f.assess(&id).await] {
        assert_eq!(
            shown.basis.declaration.status,
            DeclarationStatus::NotReadUntrusted
        );
        assert_eq!(shown.basis.suggested_tier, PolicyTier::Tier2);
        assert_eq!(shown.declaration_reason, None);
    }
}

/// P2-10 review round 4 B2: a launch confirms the main checkout together with a worktree.
/// `.mcp.json` is recorded for both roots (`AGENTS.md` only for the main checkout).
#[tokio::test]
async fn declaration_read_after_launch_time_trust() {
    let f = fx("launch trust");
    write(&f.repo, "AGENTS.md", "rules");
    write(&f.repo, ".mcp.json", "{}");
    write(&f.worktree, ".mcp.json", "{}");
    write(&f.repo, DECLARATION, &declaration(3, "Payments."));
    let id = f.register(None).await.unwrap();
    f.trust_with_worktree();
    let valid = |a: &TierAssessment| {
        assert_eq!(a.basis.declaration.status, DeclarationStatus::Valid);
        assert_eq!(a.basis.suggested_tier, PolicyTier::Tier3);
    };
    valid(&f.assess(&id).await);
    write(&f.worktree, ".mcp.json", r#"{"mcpServers": {}}"#);
    valid(&f.assess(&id).await);
    write(&f.repo, "AGENTS.md", "changed");
    let shown = f.assess(&id).await;
    assert_eq!(
        shown.basis.declaration.status,
        DeclarationStatus::NotReadUntrusted
    );
}

#[tokio::test]
async fn register_with_tier_records_basis() {
    let f = fx("register tier");
    write(&f.repo, DECLARATION, &declaration(1, "Mine."));
    f.trust_with_worktree();
    let shown = f.preview().await;
    let got = f
        .register(Some(choose(&shown, PolicyTier::Tier1, false)))
        .await;
    assert!(matches!(got, Err(TierError::LowerNotConfirmed)), "{got:?}");

    write(&f.repo, DECLARATION, &declaration(1, "Edited."));
    let got = f
        .register(Some(choose(&shown, PolicyTier::Tier1, true)))
        .await;
    assert!(matches!(got, Err(TierError::AssessmentChanged)), "{got:?}");
    let unknown = ConfirmedTier {
        tier: PolicyTier::Tier3,
        shown_digest: "0".repeat(64),
        confirm_lower: false,
    };
    let got = f.register(Some(unknown)).await;
    assert!(matches!(got, Err(TierError::AssessmentChanged)), "{got:?}");
    assert!(all_events(&f.store).is_empty());

    let shown = f.preview().await;
    let id = f
        .register(Some(choose(&shown, PolicyTier::Tier1, true)))
        .await
        .unwrap();
    assert_eq!(f.tier(&id), PolicyTier::Tier1);
    let recorded = f.registered();
    assert_eq!(recorded.policy_tier, Some(PolicyTier::Tier1));
    assert_eq!(recorded.tier_basis, Some(shown.basis));
    assert_replays(&f.store);
}

#[tokio::test]
async fn unknown_or_removed_project_is_refused() {
    let f = fx("unknown");
    let got = f.tiers.assess(&ProjectId::generate()).await;
    assert!(matches!(got, Err(TierError::UnknownProject)), "{got:?}");
    let id = f.register(None).await.unwrap();
    let shown = f.assess(&id).await;
    f.projects.remove(&id).await.unwrap();
    let got = f.tiers.assess(&id).await;
    assert!(matches!(got, Err(TierError::UnknownProject)), "{got:?}");
    let got = f
        .tiers
        .set_tier(&id, choose(&shown, PolicyTier::Tier3, false))
        .await;
    assert!(matches!(got, Err(TierError::UnknownProject)), "{got:?}");

    let gone = f.repo.join("no such folder");
    let got = f.tiers.preview(gone.to_str().unwrap()).await;
    assert!(
        matches!(got, Err(TierError::Project(ProjectError::NotFound))),
        "{got:?}"
    );
}

/// File names and the declaration's reason are repository text: secrets in them are not kept.
#[tokio::test]
async fn repository_text_is_redacted() {
    let f = fx("redacted");
    let secret = format!("ghp_{}", "0".repeat(36));
    write(&f.repo, &format!("{secret}/spec.tla"), "x");
    write(
        &f.repo,
        DECLARATION,
        &declaration(4, &format!("See {secret}.")),
    );
    f.trust_with_worktree();
    let id = f.register(None).await.unwrap();
    let shown = f.assess(&id).await;
    assert_eq!(shown.basis.detector_tier, PolicyTier::Tier4);
    let paths: Vec<_> = shown
        .basis
        .evidence
        .iter()
        .filter_map(|e| e.path.as_deref())
        .collect();
    assert!(
        paths
            .iter()
            .any(|p| p.contains("REDACTED") && p.ends_with("spec.tla")),
        "{paths:?}"
    );
    assert!(shown
        .declaration_reason
        .as_deref()
        .unwrap()
        .contains("REDACTED"));
    assert!(!format!("{shown:?}").contains(&secret));

    f.tiers
        .set_tier(&id, choose(&shown, PolicyTier::Tier4, false))
        .await
        .unwrap();
    let event = f.of_type("project.policy_tier_changed").pop().unwrap();
    assert!(!event.redaction.applied_rules.is_empty());
    assert!(!serde_json::to_string(&event).unwrap().contains(&secret));
}
