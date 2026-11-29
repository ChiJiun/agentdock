//! Task and session transition checks (ADR-0003 section 2 and 9, P2-3).
//!
//! The table is loaded from `docs/contracts/transitions.json` (the single source of truth) and
//! never copied into Rust. The checks are pure: no I/O, no clock (time is `now`), and every fact
//! comes from the store through [`TaskFacts`] / [`SessionFacts`].
//!
//! Requests carry the typed `task.state_changed` / `session.state_changed` payloads from P2-2.
//! The checks do not re-run the payload's schema rules (`PayloadRules::validate`): that is the
//! decode layer's job. They do require that a transition other than creation carries a payload
//! and that the payload agrees with the request (`from`, `to`, `trigger`, and for sessions the
//! launch method the store recorded).

pub mod conditions;
pub mod facts;

use std::collections::{BTreeMap, HashSet};
use std::sync::OnceLock;

use serde::de::DeserializeOwned;
use serde::Deserialize;

pub use conditions::Condition;
pub use facts::{ChecksSincePhase, InterruptionFacts, LaunchCapabilities, SessionFacts, TaskFacts};

use crate::payload::{SessionStateChangedPayload, TaskStateChangedPayload};
use crate::{
    ActorKind, ApprovalReturnState, ResumePhase, SessionState, SessionTrigger, TaskState,
    TaskTrigger, Timestamp,
};

/// `version` of `transitions.json` this build understands.
const SUPPORTED_TABLE_VERSION: u32 = 1;

const TRANSITIONS_JSON: &str = include_str!("../../../../docs/contracts/transitions.json");

/// What must be durable before what (`transitions.json` `durability`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Durability {
    /// Commit the event before any subscriber, UI or agent sees it.
    PersistThenReport,
    /// Commit the event before performing the side effect it authorizes.
    PersistThenAct,
}

/// One row of `transitions.json`.
#[derive(Debug, Clone)]
pub struct TransitionRule {
    /// `"T12"`, `"S20"`.
    pub id: String,
    /// `None` is creation (`T01`, `S01`) and nothing else.
    pub from: Option<String>,
    pub to: String,
    pub actors: Vec<ActorKind>,
    pub triggers: Vec<String>,
    pub durability: Durability,
    pub conditions: Vec<Condition>,
}

#[derive(Debug, Clone)]
pub struct TransitionTable {
    pub task: Vec<TransitionRule>,
    pub session: Vec<TransitionRule>,
}

/// The table could not be loaded. The store must refuse to start (fail closed).
#[derive(Debug, thiserror::Error)]
pub enum TableError {
    #[error("transitions.json: {0}")]
    Parse(String),
    #[error("unknown condition {0:?}")]
    UnknownCondition(String),
}

// The raw structs capture every key they do not know in `extra` instead of using
// `deny_unknown_fields`: the loader then rejects them itself, with a message that names the key.
#[derive(Deserialize)]
struct RawFile {
    task: RawGraph,
    session: RawGraph,
    version: serde_json::Value,
    #[serde(rename = "$comment")]
    #[allow(dead_code)]
    comment: Option<String>,
    #[serde(flatten)]
    extra: BTreeMap<String, serde_json::Value>,
}

#[derive(Deserialize)]
struct RawGraph {
    initial: String,
    terminal: Vec<String>,
    transitions: Vec<RawRule>,
    #[serde(flatten)]
    extra: BTreeMap<String, serde_json::Value>,
}

#[derive(Deserialize)]
struct RawRule {
    id: String,
    /// Required key: `null` is creation, a string is a state. A missing key is an error.
    from: serde_json::Value,
    to: String,
    actors: Vec<String>,
    triggers: Vec<String>,
    durability: String,
    #[serde(default)]
    conditions: Vec<String>,
    /// Documentation only (the event type the rule appends).
    #[allow(dead_code)]
    event: Option<String>,
    #[serde(flatten)]
    extra: BTreeMap<String, serde_json::Value>,
}

fn parse_err(msg: impl Into<String>) -> TableError {
    TableError::Parse(msg.into())
}

/// Parses a wire name into a contract enum through its serde representation.
fn wire<T: DeserializeOwned>(kind: &str, rule: &str, name: &str) -> Result<T, TableError> {
    serde_json::from_value(serde_json::Value::String(name.to_owned()))
        .map_err(|_| parse_err(format!("{rule}: unknown {kind} {name:?}")))
}

fn convert_graph<S, Tr>(
    raw: RawGraph,
    domain: &str,
    condition_ok: fn(Condition) -> bool,
) -> Result<Vec<TransitionRule>, TableError>
where
    S: DeserializeOwned,
    Tr: DeserializeOwned,
{
    let mut ids = HashSet::new();
    let mut pairs = HashSet::new();
    let mut rules = Vec::with_capacity(raw.transitions.len());
    if let Some(key) = raw.extra.keys().next() {
        return Err(parse_err(format!("{domain}: unknown key {key:?}")));
    }
    let initial = raw.initial;
    let terminal = raw.terminal;
    wire::<S>("initial state", domain, &initial)?;
    for t in &terminal {
        wire::<S>("terminal state", domain, t)?;
    }
    for r in raw.transitions {
        if let Some(key) = r.extra.keys().next() {
            return Err(parse_err(format!("{}: unknown key {key:?}", r.id)));
        }
        let from = match &r.from {
            serde_json::Value::Null => None,
            serde_json::Value::String(s) => Some(s.clone()),
            _ => return Err(parse_err(format!("{}: from must be null or a state", r.id))),
        };
        if !ids.insert(r.id.clone()) {
            return Err(parse_err(format!("duplicate rule id {}", r.id)));
        }
        if !pairs.insert((from.clone(), r.to.clone())) {
            return Err(parse_err(format!(
                "{}: second rule for {:?} -> {}",
                r.id, from, r.to
            )));
        }
        if let Some(from) = &from {
            wire::<S>("state", &r.id, from)?;
        }
        wire::<S>("state", &r.id, &r.to)?;
        if r.actors.is_empty() || r.triggers.is_empty() {
            return Err(parse_err(format!("{}: no actors or triggers", r.id)));
        }
        let actors = r
            .actors
            .iter()
            .map(|a| wire::<ActorKind>("actor", &r.id, a))
            .collect::<Result<Vec<_>, _>>()?;
        for t in &r.triggers {
            wire::<Tr>("trigger", &r.id, t)?;
        }
        let durability = match r.durability.as_str() {
            "persist_then_report" => Durability::PersistThenReport,
            "persist_then_act" => Durability::PersistThenAct,
            other => return Err(parse_err(format!("{}: unknown durability {other:?}", r.id))),
        };
        let mut conditions = Vec::with_capacity(r.conditions.len());
        for name in &r.conditions {
            let cond = Condition::from_name(name)
                .ok_or_else(|| TableError::UnknownCondition(name.clone()))?;
            if !condition_ok(cond) {
                return Err(parse_err(format!(
                    "{}: condition {name} does not apply to {domain} rules",
                    r.id
                )));
            }
            conditions.push(cond);
        }
        // Creation (`from: null`) is only ever the first state, never a guarded transition.
        if from.is_none() && !conditions.is_empty() {
            return Err(parse_err(format!("{}: creation rule has conditions", r.id)));
        }
        rules.push(TransitionRule {
            id: r.id,
            from,
            to: r.to,
            actors,
            triggers: r.triggers,
            durability,
            conditions,
        });
    }
    // Shape of the graph: one creation rule, into `initial`, and nothing leaves a terminal state.
    let creation: Vec<&TransitionRule> = rules.iter().filter(|r| r.from.is_none()).collect();
    match creation.as_slice() {
        [only] if only.to == initial => {}
        [_] => {
            return Err(parse_err(format!(
                "{domain}: the creation rule must enter initial state {initial}"
            )))
        }
        other => {
            return Err(parse_err(format!(
                "{domain}: need exactly one creation rule, found {}",
                other.len()
            )))
        }
    }
    if let Some(rule) = rules
        .iter()
        .find(|r| r.from.as_ref().is_some_and(|f| terminal.contains(f)))
    {
        return Err(parse_err(format!(
            "{}: leaves terminal state {:?}",
            rule.id, rule.from
        )));
    }
    Ok(rules)
}

/// Builds a table from `transitions.json` text. An unknown condition name is
/// [`TableError::UnknownCondition`]; any other mismatch with the code is [`TableError::Parse`].
pub(crate) fn parse_table(json: &str) -> Result<TransitionTable, TableError> {
    let raw: RawFile = serde_json::from_str(json).map_err(|e| parse_err(e.to_string()))?;
    if let Some(key) = raw.extra.keys().next() {
        return Err(parse_err(format!("unknown top-level key {key:?}")));
    }
    if raw.version != serde_json::json!(SUPPORTED_TABLE_VERSION) {
        return Err(parse_err(format!(
            "unsupported table version {} (this build reads {SUPPORTED_TABLE_VERSION})",
            raw.version
        )));
    }
    Ok(TransitionTable {
        task: convert_graph::<TaskState, TaskTrigger>(
            raw.task,
            "task",
            Condition::applies_to_tasks,
        )?,
        session: convert_graph::<SessionState, SessionTrigger>(
            raw.session,
            "session",
            Condition::applies_to_sessions,
        )?,
    })
}

/// The table, parsed once from `docs/contracts/transitions.json`. Store init calls this at
/// startup and must not start on `Err`.
pub fn try_table() -> Result<&'static TransitionTable, &'static TableError> {
    static TABLE: OnceLock<Result<TransitionTable, TableError>> = OnceLock::new();
    TABLE.get_or_init(|| parse_table(TRANSITIONS_JSON)).as_ref()
}

pub struct TaskTransitionRequest<'a> {
    /// `None` for `task.created`.
    pub from: Option<TaskState>,
    pub to: TaskState,
    pub actor: ActorKind,
    pub trigger: TaskTrigger,
    /// `None` only for `task.created`; required for every other transition.
    pub payload: Option<&'a TaskStateChangedPayload>,
    pub now: Timestamp,
}

pub struct SessionTransitionRequest<'a> {
    /// `None` for `session.created`.
    pub from: Option<SessionState>,
    pub to: SessionState,
    pub actor: ActorKind,
    pub trigger: SessionTrigger,
    /// `None` only for `session.created`; required for every other transition.
    pub payload: Option<&'a SessionStateChangedPayload>,
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum TransitionError {
    #[error("{0} transition needs a state_changed payload")]
    MissingPayload(&'static str),
    #[error("payload {field} differs from the request")]
    PayloadMismatch { field: &'static str },
    /// `interruption.phase` is not the phase being left (`None` expected: cannot be determined).
    #[error("{rule}: interruption.phase {got:?} is not the phase being left ({expected:?})")]
    InterruptionPhase {
        rule: String,
        expected: Option<ResumePhase>,
        got: Option<ResumePhase>,
    },
    #[error("illegal transition {from:?} -> {to:?}")]
    Illegal { from: Option<String>, to: String },
    #[error("{rule}: actor {actor:?} not allowed")]
    Actor { rule: String, actor: ActorKind },
    #[error("{rule}: trigger {trigger} not allowed")]
    Trigger { rule: String, trigger: String },
    /// `host_recovery` belongs to the recovery actor and `process_exited` to the adapter
    /// (state-machines.md, "Triggers and actors"); the table cannot express the pairing.
    #[error("{rule}: actor {actor:?} may not use trigger {trigger}")]
    ActorTriggerPairing {
        rule: String,
        actor: ActorKind,
        trigger: String,
    },
    #[error("{rule}: condition {condition:?} failed: {detail}")]
    Condition {
        rule: String,
        condition: Condition,
        detail: &'static str,
    },
}

fn mismatch(field: &'static str) -> TransitionError {
    TransitionError::PayloadMismatch { field }
}

/// Creation carries no `state_changed` payload; every other transition must, and it must say the
/// same `from`, `to` and `trigger` as the request.
fn cross_check_task(req: &TaskTransitionRequest<'_>) -> Result<(), TransitionError> {
    match (req.from, req.payload) {
        (None, None) => Ok(()),
        (None, Some(_)) => Err(mismatch("from")),
        (Some(_), None) => Err(TransitionError::MissingPayload("task")),
        (Some(from), Some(p)) => {
            if p.from != from {
                Err(mismatch("from"))
            } else if p.to != req.to {
                Err(mismatch("to"))
            } else if p.trigger != req.trigger {
                Err(mismatch("trigger"))
            } else {
                Ok(())
            }
        }
    }
}

fn cross_check_session(
    req: &SessionTransitionRequest<'_>,
    facts: &SessionFacts,
) -> Result<(), TransitionError> {
    match (req.from, req.payload) {
        (None, None) => Ok(()),
        (None, Some(_)) => Err(mismatch("from")),
        (Some(_), None) => Err(TransitionError::MissingPayload("session")),
        (Some(from), Some(p)) => {
            if p.from != from {
                Err(mismatch("from"))
            } else if p.to != req.to {
                Err(mismatch("to"))
            } else if p.trigger != req.trigger {
                Err(mismatch("trigger"))
            } else if p.trigger != SessionTrigger::ReattachAttempt
                && p.launch_method.is_some()
                && p.launch_method != facts.launch_method
            {
                // Outside a reattach the method is the one the store recorded for this launch;
                // the payload may not claim another (validate_fixtures.py check_launch).
                Err(mismatch("launch_method"))
            } else {
                Ok(())
            }
        }
    }
}

fn find_rule<'t>(
    rules: &'t [TransitionRule],
    from: Option<&'static str>,
    to: &'static str,
) -> Result<&'t TransitionRule, TransitionError> {
    rules
        .iter()
        .find(|r| r.from.as_deref() == from && r.to == to)
        .ok_or_else(|| TransitionError::Illegal {
            from: from.map(str::to_owned),
            to: to.to_owned(),
        })
}

fn check_actor_and_trigger(
    rule: &TransitionRule,
    actor: ActorKind,
    trigger: &'static str,
) -> Result<(), TransitionError> {
    if !rule.actors.contains(&actor) {
        return Err(TransitionError::Actor {
            rule: rule.id.clone(),
            actor,
        });
    }
    if !rule.triggers.iter().any(|t| t == trigger) {
        return Err(TransitionError::Trigger {
            rule: rule.id.clone(),
            trigger: trigger.to_owned(),
        });
    }
    Ok(())
}

/// Rules that list both `host_recovery` and `process_exited` (S04, S08, S12, S16, S19) are the
/// "process went away" edges: the recovery actor must use `host_recovery` and only the recovery
/// actor may (state-machines.md, "Triggers and actors"). Derived from the table, not hard-coded.
fn check_recovery_pairing(
    rule: &TransitionRule,
    actor: ActorKind,
    trigger: SessionTrigger,
) -> Result<(), TransitionError> {
    let lists = |name: &str| rule.triggers.iter().any(|t| t == name);
    if lists(SessionTrigger::HostRecovery.as_str()) && lists(SessionTrigger::ProcessExited.as_str())
    {
        let is_recovery = actor == ActorKind::Recovery;
        let is_host_recovery = trigger == SessionTrigger::HostRecovery;
        if is_recovery != is_host_recovery {
            return Err(TransitionError::ActorTriggerPairing {
                rule: rule.id.clone(),
                actor,
                trigger: trigger.as_str().to_owned(),
            });
        }
    }
    Ok(())
}

/// `interruption.phase` must be the phase being left (state-machines.md "Interruption phase",
/// `validate_fixtures.py` lines 480-487): the state left if it is a phase; the approval's
/// `return_state` when leaving `awaiting_approval`; the recorded `resume_phase` (or `running`)
/// when leaving `preparing`. Without this a task could be interrupted with a later phase than it
/// reached and then resumed there, skipping verifying and review.
fn check_interruption_phase(
    rule: &TransitionRule,
    req: &TaskTransitionRequest<'_>,
    facts: &TaskFacts,
) -> Result<(), TransitionError> {
    let expected = match req.from {
        Some(TaskState::AwaitingApproval) => facts.awaiting.as_ref().map(|(_, rs)| match rs {
            ApprovalReturnState::Running => ResumePhase::Running,
            ApprovalReturnState::Pr => ResumePhase::Pr,
            ApprovalReturnState::Ci => ResumePhase::Ci,
        }),
        Some(TaskState::Preparing) => {
            Some(facts.recorded_resume_phase.unwrap_or(ResumePhase::Running))
        }
        Some(state) => conditions::phase_of(state),
        None => None,
    };
    let got = req
        .payload
        .and_then(|p| p.interruption.as_ref())
        .map(|i| i.phase);
    if expected.is_some() && expected == got {
        Ok(())
    } else {
        Err(TransitionError::InterruptionPhase {
            rule: rule.id.clone(),
            expected,
            got,
        })
    }
}

/// Finds the rule for `from -> to`, then checks actor, trigger and each condition in order.
/// Returns the rule, or the first reason for rejection.
pub fn check_task_transition<'t>(
    table: &'t TransitionTable,
    req: &TaskTransitionRequest<'_>,
    facts: &TaskFacts,
) -> Result<&'t TransitionRule, TransitionError> {
    cross_check_task(req)?;
    let rule = find_rule(
        &table.task,
        req.from.map(TaskState::as_str),
        req.to.as_str(),
    )?;
    check_actor_and_trigger(rule, req.actor, req.trigger.as_str())?;
    for &condition in &rule.conditions {
        conditions::check_task_condition(condition, req, facts).map_err(|detail| {
            TransitionError::Condition {
                rule: rule.id.clone(),
                condition,
                detail,
            }
        })?;
    }
    if req.to == TaskState::Interrupted {
        check_interruption_phase(rule, req, facts)?;
    }
    Ok(rule)
}

/// Session counterpart of [`check_task_transition`].
pub fn check_session_transition<'t>(
    table: &'t TransitionTable,
    req: &SessionTransitionRequest<'_>,
    facts: &SessionFacts,
) -> Result<&'t TransitionRule, TransitionError> {
    cross_check_session(req, facts)?;
    let rule = find_rule(
        &table.session,
        req.from.map(SessionState::as_str),
        req.to.as_str(),
    )?;
    check_actor_and_trigger(rule, req.actor, req.trigger.as_str())?;
    check_recovery_pairing(rule, req.actor, req.trigger)?;
    for &condition in &rule.conditions {
        conditions::check_session_condition(condition, req, facts).map_err(|detail| {
            TransitionError::Condition {
                rule: rule.id.clone(),
                condition,
                detail,
            }
        })?;
    }
    Ok(rule)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_loads_with_expected_counts() {
        let table = try_table().unwrap();
        assert_eq!(table.task.len(), 47);
        assert_eq!(table.session.len(), 25);
        assert!(table.task.iter().all(|r| r.from.is_some() || r.id == "T01"));
        assert!(table
            .session
            .iter()
            .all(|r| r.from.is_some() || r.id == "S01"));
    }

    /// The real table with `edit` applied, as JSON text.
    fn mutated(edit: impl FnOnce(&mut serde_json::Value)) -> String {
        let mut v: serde_json::Value = serde_json::from_str(TRANSITIONS_JSON).unwrap();
        edit(&mut v);
        v.to_string()
    }

    fn assert_parse_err(json: &str, what: &str) {
        assert!(
            matches!(parse_table(json), Err(TableError::Parse(_))),
            "{what}: {:?}",
            parse_table(json).map(|_| ())
        );
    }

    #[test]
    fn unmodified_table_parses() {
        assert!(parse_table(&mutated(|_| {})).is_ok());
    }

    #[test]
    fn unknown_enum_names_fail_closed() {
        assert_parse_err(
            &mutated(|v| v["task"]["transitions"][0]["to"] = "paused".into()),
            "state",
        );
        assert_parse_err(
            &mutated(|v| v["task"]["transitions"][1]["actors"] = serde_json::json!(["root"])),
            "actor",
        );
        assert_parse_err(
            &mutated(|v| v["task"]["transitions"][1]["triggers"] = serde_json::json!(["nope"])),
            "trigger",
        );
        assert_parse_err(
            &mutated(|v| v["task"]["transitions"][1]["durability"] = "later".into()),
            "durability",
        );
        assert_parse_err("{", "syntax");
    }

    #[test]
    fn duplicate_pair_and_misplaced_condition_fail_closed() {
        assert_parse_err(
            &mutated(|v| {
                let mut dup = v["task"]["transitions"][2].clone();
                dup["id"] = "T99".into();
                v["task"]["transitions"].as_array_mut().unwrap().push(dup);
            }),
            "duplicate pair",
        );
        assert_parse_err(
            &mutated(|v| {
                v["task"]["transitions"][2]["conditions"] =
                    serde_json::json!(["launch_method_advertised"])
            }),
            "session condition on a task rule",
        );
    }

    #[test]
    fn unsupported_version_fails_closed() {
        assert_parse_err(&mutated(|v| v["version"] = 2.into()), "version 2");
        assert_parse_err(&mutated(|v| v["version"] = "1".into()), "version as text");
        assert_parse_err(
            &mutated(|v| {
                v.as_object_mut().unwrap().remove("version");
            }),
            "no version",
        );
    }

    #[test]
    fn graph_shape_is_checked_by_the_loader() {
        // `from` must be present (null is creation, a missing key is a typo).
        assert_parse_err(
            &mutated(|v| {
                v["task"]["transitions"][1]
                    .as_object_mut()
                    .unwrap()
                    .remove("from");
            }),
            "missing from",
        );
        // Unknown keys at every level.
        assert_parse_err(
            &mutated(|v| v["task"]["transitions"][1]["guard"] = "x".into()),
            "unknown rule key",
        );
        assert_parse_err(
            &mutated(|v| v["task"]["extra"] = 1.into()),
            "unknown graph key",
        );
        assert_parse_err(&mutated(|v| v["extra"] = 1.into()), "unknown top key");
        // Exactly one creation rule, and it enters `initial`.
        assert_parse_err(
            &mutated(|v| {
                let mut second = v["task"]["transitions"][1].clone();
                second["id"] = "T98".into();
                second["from"] = serde_json::Value::Null;
                v["task"]["transitions"]
                    .as_array_mut()
                    .unwrap()
                    .push(second);
            }),
            "second creation rule",
        );
        assert_parse_err(
            &mutated(|v| {
                v["task"]["transitions"].as_array_mut().unwrap().remove(0);
            }),
            "no creation rule",
        );
        assert_parse_err(
            &mutated(|v| v["task"]["initial"] = "running".into()),
            "initial differs from creation target",
        );
        assert_parse_err(
            &mutated(|v| v["session"]["initial"] = "idle".into()),
            "session initial",
        );
        // Nothing leaves a terminal state.
        assert_parse_err(
            &mutated(|v| v["task"]["terminal"] = serde_json::json!(["completed", "queued"])),
            "terminal with exit",
        );
        assert_parse_err(
            &mutated(|v| v["task"]["terminal"] = serde_json::json!(["gone"])),
            "unknown terminal state",
        );
    }

    #[test]
    fn unknown_condition_fails_closed() {
        let json =
            mutated(|v| v["task"]["transitions"][2]["conditions"] = serde_json::json!(["made_up"]));
        match parse_table(&json) {
            Err(TableError::UnknownCondition(name)) => assert_eq!(name, "made_up"),
            other => panic!("expected UnknownCondition, got {other:?}"),
        }
    }

    #[test]
    fn condition_names_roundtrip() {
        for c in Condition::ALL {
            assert_eq!(Condition::from_name(c.name()), Some(c));
        }
    }
}
