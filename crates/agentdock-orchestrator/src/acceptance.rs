//! Acceptance checklist per task (P6-3, gate G6: an agent never reports its own PASS).
//!
//! Only the user writes through this service (actor `user`): [`AcceptanceService::define`] while
//! the task is `queued` / `preparing` / `running`, every item `failing`;
//! [`AcceptanceService::confirm_item`] (`failing` / `claimed` → `passed`, evidence
//! `user_confirmed_at`) and [`AcceptanceService::reset_item`] (→ `failing`). Each write is one
//! `task.acceptance_recorded` carrying the whole checklist (P2-8c); the store's projector checks
//! it again (P2-8 §5 line 180). The checklist is never read from the repository or worktree (the
//! agent can write there). No agent channel exists: `claimed` has no writer in alpha.
//!
//! Every method blocks on the store: call it from `spawn_blocking` (the Tauri commands do).

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::Arc;

use agentdock_core::payload::task::{
    AcceptanceChange, AcceptanceEvidence, TaskAcceptanceRecordedPayload, MAX_ACCEPTANCE_ITEMS,
};
pub use agentdock_core::payload::task::{
    AcceptanceChecklist, AcceptanceItem, AcceptanceStatus, Verification,
}; // re-export (P2-8c)
use agentdock_core::redact::{Redactor, REDACTION_POLICY_VERSION};
use agentdock_core::{
    Actor, ActorKind, EventBody, EventEnvelope, PayloadRules, Redaction, TaskId, TaskState,
    Timestamp,
};
use agentdock_integrations::checks::CheckFile;
use agentdock_store::{NewEvent, Store, TaskRow, Tx};

/// Schema `AcceptanceItem.description` `maxLength`.
pub const MAX_DESCRIPTION_CHARS: usize = 2000;
/// Schema `AcceptanceItem.verification.check_name` `maxLength`.
pub const MAX_CHECK_NAME_CHARS: usize = 256;
/// Upper bound of the raw input (64 items of 2000 characters fit easily).
const MAX_INPUT_BYTES: usize = 1024 * 1024;

/// What the user typed in the "Define checklist" editor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChecklistInput {
    /// One `manual` item per non-empty line (trimmed), ids `ac_1`, `ac_2`, … in order.
    Lines(String),
    /// An `AcceptanceChecklist` with every item `failing` and no evidence.
    Json(String),
}

/// Not `PartialEq`: `agentdock_store::Error` (rusqlite errors) has none.
#[derive(Debug, thiserror::Error)]
pub enum AcceptanceError {
    #[error("task not found")]
    NotFound,
    #[error("the checklist can only be defined while the task is queued, preparing or running")]
    WrongState,
    #[error("invalid checklist: {0}")]
    Invalid(&'static str),
    #[error("check {0:?} is not configured for this project")]
    UnknownCheck(String),
    #[error("item not found")]
    NoSuchItem,
    #[error("the item changed since you looked at it")]
    Stale,
    #[error(transparent)]
    Store(#[from] agentdock_store::Error),
}

type Result<T> = std::result::Result<T, AcceptanceError>;

pub struct AcceptanceService {
    store: Arc<Store>,
    redactor: Arc<Redactor>,
    /// `<app data>/checks.json` (P6-1a), read on every `define` that names a check.
    checks_path: PathBuf,
}

impl AcceptanceService {
    pub fn new(store: Arc<Store>, redactor: Arc<Redactor>, checks_path: PathBuf) -> Self {
        AcceptanceService {
            store,
            redactor,
            checks_path,
        }
    }

    /// Sets (or replaces) the task's checklist. Item ids for `Lines` input: `ac_1`, `ac_2`, ….
    pub fn define(&self, task: &TaskId, input: ChecklistInput) -> Result<AcceptanceChecklist> {
        let row = self.store.task(task)?.ok_or(AcceptanceError::NotFound)?;
        definable(row.state)?;
        let mut checklist = parse(input)?;
        self.check_names(&row, &checklist)?;
        let mut applied = BTreeSet::new();
        for item in &mut checklist.items {
            let redacted = self.redactor.redact_text(&item.description);
            applied.extend(redacted.applied);
            item.description = redacted.value;
            let chars = item.description.chars().count();
            if item.description.trim().is_empty() || chars > MAX_DESCRIPTION_CHARS {
                return Err(AcceptanceError::Invalid(
                    "each item description must be 1 to 2000 characters",
                ));
            }
        }
        let rules: Vec<String> = applied.iter().map(|r| r.as_str().to_owned()).collect();
        let authority = self.store.authority().clone();
        self.store.transact(|tx| {
            // Re-read inside the write transaction: the task may have moved on meanwhile.
            let Some(row) = tx.task(task)? else {
                return Ok(Err(AcceptanceError::NotFound));
            };
            if let Err(e) = definable(row.state) {
                return Ok(Err(e));
            }
            let body = recorded(AcceptanceChange::Defined, checklist.clone(), None);
            tx.append(user_event(&authority, &row, &body, rules))?;
            Ok(Ok(()))
        })??;
        Ok(checklist)
    }

    /// `failing` / `claimed` → `passed` with evidence `user_confirmed_at` = now. `shown_status`
    /// is what the UI displayed; a different current status is [`AcceptanceError::Stale`].
    pub fn confirm_item(
        &self,
        task: &TaskId,
        item_id: &str,
        shown_status: AcceptanceStatus,
    ) -> Result<()> {
        self.change_item(task, item_id, |item| {
            if item.status != shown_status {
                return Err(AcceptanceError::Stale);
            }
            if item.status == AcceptanceStatus::Passed {
                return Err(AcceptanceError::Invalid("the item is already verified"));
            }
            Ok(Some((
                AcceptanceStatus::Passed,
                Some(AcceptanceEvidence::UserConfirmed {
                    user_confirmed_at: Timestamp::now(),
                }),
            )))
        })
    }

    /// Any status → `failing` (no evidence). An item that is already `failing` writes nothing
    /// (`item_changed` must change the status).
    pub fn reset_item(&self, task: &TaskId, item_id: &str) -> Result<()> {
        self.change_item(task, item_id, |item| {
            Ok((item.status != AcceptanceStatus::Failing)
                .then_some((AcceptanceStatus::Failing, None)))
        })
    }

    /// For the T28/T29 guard (P8-3b): ids of items that are not `passed`, in checklist order
    /// (empty when there is no checklist).
    pub fn unverified(&self, task: &TaskId) -> Result<Vec<String>> {
        let row = self.store.task(task)?.ok_or(AcceptanceError::NotFound)?;
        Ok(not_passed(&row))
    }

    /// The same, read inside the caller's [`Store::transact`] (P8-3b writes T28 / T29 there).
    pub fn unverified_in(tx: &Tx<'_>, task: &TaskId) -> Result<Vec<String>> {
        let row = tx.task(task)?.ok_or(AcceptanceError::NotFound)?;
        Ok(not_passed(&row))
    }

    /// One `item_changed` in one transaction: re-reads the projection, lets `next` decide the new
    /// status and evidence of `item_id` (`None` = nothing to write) and appends the full list.
    #[allow(clippy::type_complexity)]
    fn change_item(
        &self,
        task: &TaskId,
        item_id: &str,
        next: impl FnOnce(
            &AcceptanceItem,
        ) -> Result<Option<(AcceptanceStatus, Option<AcceptanceEvidence>)>>,
    ) -> Result<()> {
        let authority = self.store.authority().clone();
        self.store.transact(|tx| {
            let Some(row) = tx.task(task)? else {
                return Ok(Err(AcceptanceError::NotFound));
            };
            let mut checklist = row.acceptance.clone();
            let Some(item) = checklist
                .as_mut()
                .and_then(|c| c.items.iter_mut().find(|i| i.item_id == item_id))
            else {
                return Ok(Err(AcceptanceError::NoSuchItem));
            };
            let (status, evidence) = match next(item) {
                Ok(Some(change)) => change,
                Ok(None) => return Ok(Ok(())),
                Err(e) => return Ok(Err(e)),
            };
            item.status = status;
            item.evidence = evidence;
            let Some(checklist) = checklist else {
                return Ok(Err(AcceptanceError::NoSuchItem));
            };
            let body = recorded(
                AcceptanceChange::ItemChanged,
                checklist,
                Some(item_id.to_owned()),
            );
            tx.append(user_event(&authority, &row, &body, Vec::new()))?;
            Ok(Ok(()))
        })?
    }

    /// Every `check` item names a check of the task's project in `checks.json` (P6-1a).
    fn check_names(&self, row: &TaskRow, checklist: &AcceptanceChecklist) -> Result<()> {
        let wanted: Vec<&str> = checklist
            .items
            .iter()
            .filter_map(|i| match &i.verification {
                Verification::Check { check_name } => Some(check_name.as_str()),
                Verification::Manual => None,
            })
            .collect();
        if wanted.is_empty() {
            return Ok(());
        }
        let file = CheckFile::load(&self.checks_path)
            .map_err(|_| AcceptanceError::Invalid("checks.json could not be read"))?;
        let defs = file.for_project(row.project_id.as_str());
        match wanted.iter().find(|w| !defs.iter().any(|d| d.name == **w)) {
            Some(missing) => Err(AcceptanceError::UnknownCheck((*missing).to_owned())),
            None => Ok(()),
        }
    }
}

fn definable(state: TaskState) -> Result<()> {
    match state {
        TaskState::Queued | TaskState::Preparing | TaskState::Running => Ok(()),
        _ => Err(AcceptanceError::WrongState),
    }
}

/// The checklist before redaction: the P2-8c rules, every item `failing` without evidence.
fn parse(input: ChecklistInput) -> Result<AcceptanceChecklist> {
    let (ChecklistInput::Lines(text) | ChecklistInput::Json(text)) = &input;
    if text.len() > MAX_INPUT_BYTES {
        return Err(AcceptanceError::Invalid("the input is too large"));
    }
    let checklist = match input {
        ChecklistInput::Lines(text) => {
            let lines: Vec<&str> = text
                .lines()
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .collect();
            if lines.len() > MAX_ACCEPTANCE_ITEMS {
                return Err(AcceptanceError::Invalid(
                    "a checklist holds at most 64 items",
                ));
            }
            AcceptanceChecklist {
                version: 1,
                items: lines
                    .into_iter()
                    .enumerate()
                    .map(|(n, line)| AcceptanceItem {
                        item_id: format!("ac_{}", n + 1),
                        description: line.to_owned(),
                        verification: Verification::Manual,
                        status: AcceptanceStatus::Failing,
                        evidence: None,
                    })
                    .collect(),
            }
        }
        ChecklistInput::Json(text) => serde_json::from_str(&text)
            .map_err(|_| AcceptanceError::Invalid("the JSON is not an acceptance checklist"))?,
    };
    if checklist.items.is_empty() {
        return Err(AcceptanceError::Invalid("the checklist has no items"));
    }
    // Version 1, 1..=64 items, ids `^ac_[a-z0-9_]{1,40}$`, unique.
    checklist.validate().map_err(AcceptanceError::Invalid)?;
    for item in &checklist.items {
        if item.status != AcceptanceStatus::Failing || item.evidence.is_some() {
            return Err(AcceptanceError::Invalid(
                "every item starts failing without evidence",
            ));
        }
        if let Verification::Check { check_name } = &item.verification {
            if !(1..=MAX_CHECK_NAME_CHARS).contains(&check_name.chars().count()) {
                return Err(AcceptanceError::Invalid(
                    "check_name must be 1 to 256 characters",
                ));
            }
        }
    }
    Ok(checklist)
}

fn not_passed(row: &TaskRow) -> Vec<String> {
    row.acceptance
        .iter()
        .flat_map(|c| &c.items)
        .filter(|i| i.status != AcceptanceStatus::Passed)
        .map(|i| i.item_id.clone())
        .collect()
}

fn recorded(
    change: AcceptanceChange,
    checklist: AcceptanceChecklist,
    item_id: Option<String>,
) -> EventBody {
    EventBody::TaskAcceptanceRecorded(TaskAcceptanceRecordedPayload {
        change,
        checklist,
        item_id,
    })
}

/// Actor `user`, always: this service is reached only from the user's commands.
fn user_event(
    authority: &agentdock_core::AuthorityId,
    row: &TaskRow,
    body: &EventBody,
    applied_rules: Vec<String>,
) -> NewEvent {
    let now = Timestamp::now();
    NewEvent {
        envelope: EventEnvelope::new_live(
            authority.clone(),
            Some(row.project_id.clone()),
            Some(row.id.clone()),
            None,
            Actor {
                kind: ActorKind::User,
                id: None,
            },
            body,
            Redaction {
                policy_version: REDACTION_POLICY_VERSION,
                applied_rules,
            },
            now,
            now,
        ),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    fn invalid(input: ChecklistInput) -> &'static str {
        match parse(input) {
            Err(AcceptanceError::Invalid(why)) => why,
            other => panic!("expected Invalid, got {other:?}"),
        }
    }

    #[test]
    fn lines_limits() {
        let max = "x\n".repeat(64);
        assert_eq!(parse(ChecklistInput::Lines(max)).unwrap().items.len(), 64);
        invalid(ChecklistInput::Lines("x\n".repeat(65)));
        invalid(ChecklistInput::Lines(String::new()));
        invalid(ChecklistInput::Lines("y".repeat(MAX_INPUT_BYTES + 1)));
    }

    #[test]
    fn json_rules() {
        let item = |id: &str, extra: &str| {
            format!(
                r#"{{"item_id":"{id}","description":"d","verification":{{"kind":"manual"}},"status":"failing"{extra}}}"#
            )
        };
        let list = |items: &[String]| format!(r#"{{"version":1,"items":[{}]}}"#, items.join(","));
        assert!(parse(ChecklistInput::Json(list(&[item("ac_a", "")]))).is_ok());
        let evidence = r#","evidence":{"user_confirmed_at":"2026-12-04T00:00:00.000Z"}"#;
        invalid(ChecklistInput::Json(list(&[item("ac_a", evidence)])));
        invalid(ChecklistInput::Json(list(&[
            item("ac_a", ""),
            item("ac_a", ""),
        ])));
        let many: Vec<String> = (0..65).map(|n| item(&format!("ac_{n}"), "")).collect();
        invalid(ChecklistInput::Json(list(&many)));
    }
}
