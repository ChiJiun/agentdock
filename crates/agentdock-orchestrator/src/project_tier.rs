//! Project policy tier service (P2-10b): assesses a repository (detector, declaration file) and
//! records the tier the user confirmed.
//!
//! - An assessment never writes anything. The only writers are [`ProjectTierService::set_tier`]
//!   (`project.policy_tier_changed`) and `ProjectService::register`, both for a user command and
//!   with actor `user`; no orchestrator code calls them on its own.
//! - A confirmation names the digest of the assessment the user saw. That assessment is kept in
//!   memory ([`SHOWN_CACHE_ENTRIES`], [`SHOWN_CACHE_TTL`]) and its basis is what the event
//!   records. The detector is not run again (a truncated listing would never give the same
//!   digest twice); only the declaration is re-read and must be unchanged.
//! - Lowering the tier needs `confirm_lower`, checked against the tier read in the transaction
//!   that writes the event.

use std::collections::{BTreeSet, VecDeque};
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use agentdock_core::payload::ProjectPolicyTierChangedPayload;
use agentdock_core::redact::{RedactionRule, Redactor};
use agentdock_core::{canonical_sha256, EventBody, ProjectId};
use agentdock_policy::tier::declaration::read_declaration;
use agentdock_policy::tier::detect::{builtin_tier_rules, collect_facts, detect, TierRules};
use agentdock_policy::tier::{combine, PolicyTier, TierBasis};
use agentdock_policy::WorkspaceScope;
use agentdock_store::{ProjectRow, Store};

use crate::bound::bound_within;
use crate::projects::{append, blocking, resolve_folder, ProjectError};
use crate::trust_gate::{TrustError, TrustGate};

pub const SHOWN_CACHE_ENTRIES: usize = 16;
pub const SHOWN_CACHE_TTL: Duration = Duration::from_secs(600);
/// How long one assessment may list the repository; what was found by then is used.
pub const ASSESS_BUDGET: Duration = Duration::from_secs(10);
/// `TierEvidence` limits (schema `maxLength`).
const EVIDENCE_PATH: usize = 1024;
const EVIDENCE_DETAIL: usize = 200;
/// `Declaration.reason` (schema `maxLength`), again after redaction.
const DECLARATION_REASON: usize = 500;

/// What the user is shown before choosing a tier.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TierAssessment {
    pub current: PolicyTier,
    pub basis: TierBasis,
    /// The declaration is valid and looser than the detector (it is then not applied).
    pub conflict: bool,
    /// `basis.suggested_tier > current`.
    pub upgrade_suggested: bool,
    pub declaration_reason: Option<String>,
    /// sha256 of the canonical JSON of `basis`; [`ConfirmedTier::shown_digest`] names it.
    pub digest: String,
}

#[derive(Debug, thiserror::Error)]
pub enum TierError {
    #[error("project not found")]
    UnknownProject,
    #[error("the assessment changed since it was shown")]
    AssessmentChanged,
    #[error("lowering the tier needs a second confirmation")]
    LowerNotConfirmed,
    #[error("the tier is already set to this value")]
    Unchanged,
    #[error(transparent)]
    Project(#[from] ProjectError),
    #[error(transparent)]
    Trust(#[from] TrustError),
    #[error(transparent)]
    Store(#[from] agentdock_store::Error),
}

/// The user's choice, after seeing the assessment `shown_digest` names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfirmedTier {
    pub tier: PolicyTier,
    pub shown_digest: String,
    pub confirm_lower: bool,
}

/// A basis as an event records it, with the redaction rules that fired in it.
#[derive(Debug, Clone)]
pub(crate) struct RecordedBasis {
    pub(crate) basis: TierBasis,
    pub(crate) applied_rules: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ShownKey {
    Project(ProjectId),
    /// Canonical, as `ProjectService::register` records it.
    Path(String),
}

#[derive(Debug, Clone)]
struct Shown {
    key: ShownKey,
    digest: String,
    recorded: RecordedBasis,
    at: Instant,
}

/// The assessments shown last, oldest first.
#[derive(Default)]
struct ShownCache(VecDeque<Shown>);

impl ShownCache {
    fn put(&mut self, shown: Shown) {
        self.0
            .retain(|s| s.key != shown.key || s.digest != shown.digest);
        while self.0.len() >= SHOWN_CACHE_ENTRIES {
            self.0.pop_front();
        }
        self.0.push_back(shown);
    }

    fn get(&self, key: &ShownKey, digest: &str, now: Instant) -> Option<RecordedBasis> {
        self.0
            .iter()
            .find(|s| &s.key == key && s.digest == digest)
            .filter(|s| now.saturating_duration_since(s.at) < SHOWN_CACHE_TTL)
            .map(|s| s.recorded.clone())
    }
}

/// One assessment without the project's current tier.
struct Assessed {
    recorded: RecordedBasis,
    conflict: bool,
    declaration_reason: Option<String>,
    digest: String,
}

/// The blocking part, cloned into `spawn_blocking`.
#[derive(Clone)]
struct Assessor {
    trust: Arc<TrustGate>,
    redactor: Arc<Redactor>,
    rules: Arc<TierRules>,
    budget: Duration,
}

impl Assessor {
    fn run(&self, root: &Path) -> Result<Assessed, TierError> {
        let scope = scope_of(root)?;
        let trusted = self.trust.main_checkout_trusted(root)?;
        self.assess(&scope, root, trusted)
    }

    fn assess(
        &self,
        scope: &WorkspaceScope,
        root: &Path,
        trusted: bool,
    ) -> Result<Assessed, TierError> {
        let deadline = Instant::now() + self.budget;
        let detection = detect(
            &collect_facts(scope, root, &self.rules, deadline),
            &self.rules,
        );
        let (state, declaration) = read_declaration(scope, root, trusted);
        let suggestion = combine(&detection, &state);
        let mut basis = suggestion.basis;
        let mut applied = BTreeSet::new();
        let mut clean = |text: &str, max: usize| {
            let red = self.redactor.redact_text(text);
            applied.extend(red.applied);
            let (text, cut) = bound_within(&red.value, max);
            if cut {
                applied.insert(RedactionRule::Truncated);
            }
            text
        };
        for e in &mut basis.evidence {
            e.path = e.path.as_deref().map(|p| clean(p, EVIDENCE_PATH));
            e.detail = e.detail.as_deref().map(|d| clean(d, EVIDENCE_DETAIL));
        }
        let applied_rules = applied.iter().map(|r| r.as_str().to_owned()).collect();
        let declaration_reason = declaration.map(|d| {
            let red = self.redactor.redact_text(&d.reason);
            bound_within(&red.value, DECLARATION_REASON).0
        });
        let digest = serde_json::to_value(&basis)
            .ok()
            .and_then(|v| canonical_sha256(&v).ok())
            .ok_or_else(|| {
                agentdock_store::Error::Rejected("internal: the basis has no digest".into())
            })?;
        Ok(Assessed {
            recorded: RecordedBasis {
                basis,
                applied_rules,
            },
            conflict: suggestion.conflict,
            declaration_reason,
            digest: digest.as_str().to_owned(),
        })
    }

    /// The declaration (its state and hash) is still the one in `basis`.
    fn check_declaration(&self, root: &Path, basis: &TierBasis) -> Result<(), TierError> {
        let scope = scope_of(root)?;
        let trusted = self.trust.main_checkout_trusted(root)?;
        let (state, _) = read_declaration(&scope, root, trusted);
        if state != basis.declaration {
            return Err(TierError::AssessmentChanged);
        }
        Ok(())
    }
}

pub struct ProjectTierService {
    store: Arc<Store>,
    assessor: Assessor,
    shown: Mutex<ShownCache>,
}

impl ProjectTierService {
    /// Reads nothing and writes no event at construction.
    pub fn new(store: Arc<Store>, trust: Arc<TrustGate>) -> Self {
        Self::with_budget(store, trust, ASSESS_BUDGET)
    }

    /// [`ProjectTierService::new`] with another assessment budget (tests use `Duration::ZERO` to
    /// get a listing cut by the deadline).
    pub fn with_budget(store: Arc<Store>, trust: Arc<TrustGate>, budget: Duration) -> Self {
        Self {
            store,
            assessor: Assessor {
                trust,
                redactor: Arc::new(Redactor::new(&[], &[])),
                rules: Arc::new(builtin_tier_rules()),
                budget,
            },
            shown: Mutex::new(ShownCache::default()),
        }
    }

    /// The redactor of evidence and declaration text (the app's). Without it only the built-in
    /// patterns apply.
    pub fn with_redactor(mut self, redactor: Arc<Redactor>) -> Self {
        self.assessor.redactor = redactor;
        self
    }

    /// Assesses a folder that is not registered yet. `current` is [`registration_floor`].
    pub async fn preview(&self, path: &str) -> Result<TierAssessment, TierError> {
        let (store, assessor, path) = (
            Arc::clone(&self.store),
            self.assessor.clone(),
            path.to_owned(),
        );
        let (local_path, current, assessed) = blocking(move || -> Result<_, TierError> {
            let folder = resolve_folder(&path)?;
            let assessed = assessor.run(&folder.path)?;
            let current = registration_floor(store.last_removed_tier(&folder.local_path)?);
            Ok((folder.local_path, current, assessed))
        })
        .await??;
        Ok(self.show(ShownKey::Path(local_path), current, assessed))
    }

    pub async fn assess(&self, project: &ProjectId) -> Result<TierAssessment, TierError> {
        let (store, assessor, id) = (
            Arc::clone(&self.store),
            self.assessor.clone(),
            project.clone(),
        );
        let (current, assessed) = blocking(move || -> Result<_, TierError> {
            let row = live(store.project(&id)?)?;
            let assessed = assessor.run(Path::new(&row.local_path))?;
            // Read again: the user can change the tier while the repository is listed.
            Ok((live(store.project(&id)?)?.policy_tier, assessed))
        })
        .await??;
        Ok(self.show(ShownKey::Project(project.clone()), current, assessed))
    }

    /// Records the user's choice. Called only from the user's command, never by orchestrator
    /// code. Returns the new tier.
    pub async fn set_tier(
        &self,
        project: &ProjectId,
        choice: ConfirmedTier,
    ) -> Result<PolicyTier, TierError> {
        let shown = self.shown(&ShownKey::Project(project.clone()), &choice.shown_digest)?;
        let (store, assessor, id) = (
            Arc::clone(&self.store),
            self.assessor.clone(),
            project.clone(),
        );
        blocking(move || {
            let row = live(store.project(&id)?)?;
            assessor.check_declaration(Path::new(&row.local_path), &shown.basis)?;
            store.transact(|tx| {
                let from = match live(tx.project(&id)?) {
                    Ok(row) => row.policy_tier,
                    Err(e) => return Ok(Err(e)),
                };
                if choice.tier == from {
                    return Ok(Err(TierError::Unchanged));
                }
                if let Err(e) = check_lowering(from, &choice) {
                    return Ok(Err(e));
                }
                let body = EventBody::ProjectPolicyTierChanged(ProjectPolicyTierChangedPayload {
                    from,
                    to: choice.tier,
                    basis: shown.basis,
                });
                append(&store, tx, &id, &body, shown.applied_rules)?;
                Ok(Ok(choice.tier))
            })?
        })
        .await?
    }

    /// The basis the user saw in the preview of `local_path`, for a registration with a chosen
    /// tier. The caller checks the lowering in its own transaction ([`check_lowering`]).
    pub(crate) async fn confirmed_preview(
        &self,
        local_path: &str,
        choice: &ConfirmedTier,
    ) -> Result<RecordedBasis, TierError> {
        let key = ShownKey::Path(local_path.to_owned());
        let shown = self.shown(&key, &choice.shown_digest)?;
        let (assessor, root) = (self.assessor.clone(), local_path.to_owned());
        blocking(move || {
            assessor.check_declaration(Path::new(&root), &shown.basis)?;
            Ok(shown)
        })
        .await?
    }

    /// A new basis for a registration without a chosen tier that keeps a removed project's tier.
    /// The basis decides nothing there, so an unreadable trust file only means that the
    /// declaration is not read.
    pub(crate) async fn fresh_basis(&self, local_path: &str) -> Result<RecordedBasis, TierError> {
        let (assessor, root) = (self.assessor.clone(), local_path.to_owned());
        blocking(move || {
            let root = Path::new(&root);
            let trusted = assessor.trust.main_checkout_trusted(root).unwrap_or(false);
            Ok(assessor.assess(&scope_of(root)?, root, trusted)?.recorded)
        })
        .await?
    }

    fn show(&self, key: ShownKey, current: PolicyTier, a: Assessed) -> TierAssessment {
        self.lock().put(Shown {
            key,
            digest: a.digest.clone(),
            recorded: a.recorded.clone(),
            at: Instant::now(),
        });
        TierAssessment {
            current,
            conflict: a.conflict,
            upgrade_suggested: a.recorded.basis.suggested_tier > current,
            basis: a.recorded.basis,
            declaration_reason: a.declaration_reason,
            digest: a.digest,
        }
    }

    fn shown(&self, key: &ShownKey, digest: &str) -> Result<RecordedBasis, TierError> {
        self.lock()
            .get(key, digest, Instant::now())
            .ok_or(TierError::AssessmentChanged)
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, ShownCache> {
        self.shown.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The tier a new registration of a path starts from: what the project removed from it last had
/// when that is above the default, so that remove + register never lowers a tier silently.
pub(crate) fn registration_floor(last_removed: Option<PolicyTier>) -> PolicyTier {
    last_removed.unwrap_or_default().max(PolicyTier::default())
}

pub(crate) fn check_lowering(from: PolicyTier, choice: &ConfirmedTier) -> Result<(), TierError> {
    if choice.tier < from && !choice.confirm_lower {
        return Err(TierError::LowerNotConfirmed);
    }
    Ok(())
}

fn live(row: Option<ProjectRow>) -> Result<ProjectRow, TierError> {
    row.filter(|r| r.removed_at.is_none())
        .ok_or(TierError::UnknownProject)
}

fn scope_of(root: &Path) -> Result<WorkspaceScope, TierError> {
    WorkspaceScope::new(&[root.to_path_buf()])
        .map_err(|_| TierError::Project(ProjectError::NotFound))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use agentdock_policy::tier::{DeclarationState, DeclarationStatus};

    fn shown(key: ShownKey, digest: &str, at: Instant) -> Shown {
        Shown {
            key,
            digest: digest.into(),
            recorded: RecordedBasis {
                basis: TierBasis {
                    suggested_tier: PolicyTier::Tier2,
                    detector_tier: PolicyTier::Tier2,
                    rules_version: digest.into(),
                    evidence: vec![],
                    evidence_truncated: false,
                    listing_truncated: false,
                    declaration: DeclarationState {
                        status: DeclarationStatus::Absent,
                        tier: None,
                        sha256: None,
                    },
                },
                applied_rules: vec![],
            },
            at,
        }
    }

    fn path(p: &str) -> ShownKey {
        ShownKey::Path(p.into())
    }

    #[test]
    fn shown_cache_expires_evicts_and_separates_keys() {
        let t0 = Instant::now();
        let mut cache = ShownCache::default();
        cache.put(shown(path("a"), "d0", t0));
        assert!(cache.get(&path("a"), "d0", t0).is_some());
        assert!(cache.get(&path("b"), "d0", t0).is_none(), "another folder");
        assert!(cache.get(&path("a"), "d1", t0).is_none(), "another digest");
        let last = t0 + SHOWN_CACHE_TTL - Duration::from_millis(1);
        assert!(cache.get(&path("a"), "d0", last).is_some());
        assert!(cache.get(&path("a"), "d0", t0 + SHOWN_CACHE_TTL).is_none());

        // Shown again: one entry, with the new time.
        cache.put(shown(path("a"), "d0", last));
        assert_eq!(cache.0.len(), 1);
        assert!(cache.get(&path("a"), "d0", t0 + SHOWN_CACHE_TTL).is_some());

        for i in 1..SHOWN_CACHE_ENTRIES {
            cache.put(shown(path("a"), &format!("d{i}"), last));
        }
        assert!(cache.get(&path("a"), "d0", last).is_some());
        cache.put(shown(path("a"), "one more", last));
        assert_eq!(cache.0.len(), SHOWN_CACHE_ENTRIES);
        assert!(cache.get(&path("a"), "d0", last).is_none(), "the oldest");
        assert!(cache.get(&path("a"), "d1", last).is_some());
    }
}
