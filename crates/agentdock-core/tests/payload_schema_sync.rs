//! Keeps the hand-written payload enums and rule counts in step with the schema file: a new or
//! renamed schema value, or an extra `allOf` clause, fails here until somebody transcribes it.
//! The reverse checks (`every_property_enum_is_checked`, `every_allof_def_is_listed`) fail for a
//! schema enum or `allOf` that nobody added to the lists below.

use std::collections::BTreeSet;
use std::fmt::Debug;
use std::path::PathBuf;

use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::Value;

use agentdock_core::payload::approval::{AcpOutcomeKind, Refusal, RequestKind, ResolvedState};
use agentdock_core::payload::check::CheckFinishState;
use agentdock_core::payload::common::*;
use agentdock_core::payload::operation::{
    AbandonReason, FailureEffect, OutcomeUnknownCause, ReconcileFinding,
};
use agentdock_core::payload::project::{DeclarationStatus, TierSignalKind};
use agentdock_core::payload::session::*;
use agentdock_core::payload::task::{
    AcceptanceChange, AcceptanceStatus, TaskDeletedFinalState, Verification,
};

fn schema() -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../docs/contracts/schema/agentdock.schema.json");
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

fn schema_values(schema: &Value, pointer: &str) -> BTreeSet<String> {
    schema
        .pointer(pointer)
        .unwrap_or_else(|| panic!("schema has nothing at {pointer}"))
        .as_array()
        .unwrap_or_else(|| panic!("{pointer} is not an array"))
        .iter()
        .map(|v| v.as_str().unwrap().to_owned())
        .collect()
}

/// Every enum under the `properties` / `items` of a `$defs` entry (nested objects included)
/// that `payload_enums_match_schema` compares with a Rust enum. Top-level `$defs` enums are
/// checked by `enums.rs` `enums_match_schema` instead.
const ENUM_POINTERS: &[&str] = &[
    "/$defs/CapabilitySnapshot/properties/track/enum",
    "/$defs/Cost/properties/basis/enum",
    "/$defs/Usage/properties/scope/enum",
    "/$defs/Session/properties/archived_by/enum",
    "/$defs/Approval/properties/request_kind/enum",
    "/$defs/Approval/properties/refusal/enum",
    "/$defs/ConfigValue/properties/status/enum",
    "/$defs/ConfigValue/properties/source/enum",
    "/$defs/TaskDeletedPayload/properties/final_state/enum",
    "/$defs/AcceptanceItem/properties/status/enum",
    "/$defs/TaskAcceptanceRecordedPayload/properties/change/enum",
    "/$defs/SessionPromptSubmittedPayload/properties/origin/enum",
    "/$defs/SessionMessageDeltaPayload/properties/channel/enum",
    "/$defs/SessionToolCallPayload/properties/kind/enum",
    "/$defs/SessionToolCallPayload/properties/status/enum",
    "/$defs/SessionPlanUpdatedPayload/properties/entries/items/properties/priority/enum",
    "/$defs/SessionPlanUpdatedPayload/properties/entries/items/properties/status/enum",
    "/$defs/SessionOutputLimitedPayload/properties/limit/enum",
    "/$defs/SessionOutputLimitedPayload/properties/action/enum",
    "/$defs/SessionArchivedPayload/properties/by/enum",
    "/$defs/SessionUnarchivedPayload/properties/by/enum",
    "/$defs/SessionConfigReportedPayload/properties/trigger/enum",
    "/$defs/SessionClientMethodHandledPayload/properties/method/enum",
    "/$defs/SessionClientMethodHandledPayload/properties/decision/enum",
    "/$defs/SessionClientMethodHandledPayload/properties/deny_reason/enum",
    "/$defs/SessionDenialLimitReachedPayload/properties/trip/enum",
    "/$defs/SessionReviewVerdictRecordedPayload/properties/verdict/enum",
    "/$defs/SessionReviewVerdictRecordedPayload/properties/error/enum",
    "/$defs/ApprovalRequestedPayload/properties/request_kind/enum",
    "/$defs/ApprovalResolvedPayload/properties/state/enum",
    "/$defs/ApprovalResolvedPayload/properties/refusal/enum",
    "/$defs/ApprovalResolvedPayload/properties/acp_outcome/properties/outcome/enum",
    "/$defs/OperationFailedPayload/properties/effect/enum",
    "/$defs/OperationOutcomeUnknownPayload/properties/cause/enum",
    "/$defs/OperationReconciledPayload/properties/finding/enum",
    "/$defs/OperationAbandonedPayload/properties/reason/enum",
    "/$defs/CheckFinishedPayload/properties/state/enum",
    "/$defs/TierEvidence/properties/signal/enum",
    "/$defs/DeclarationState/properties/status/enum",
];

/// Property enums no Rust enum mirrors, each with the reason.
const NOT_TRANSCRIBED_ENUMS: &[(&str, &str)] = &[(
    "/$defs/StreamMessage/properties/kind/enum",
    "no Rust type serializes StreamMessage yet; the store's in-process StreamItem \
     (subscribe.rs) is not the wire shape, and models.sample.json is its only instance",
)];

/// Number of `allOf` clauses per schema definition that Rust transcribes (`validate()` of the
/// payload, or of the nested type of the same name).
const ALLOF_CLAUSES: &[(&str, usize)] = &[
    ("TaskStateChangedPayload", 8),
    ("TaskAcceptanceRecordedPayload", 1),
    ("SessionReviewVerdictRecordedPayload", 1),
    ("SessionStateChangedPayload", 7),
    ("SessionCreatedPayload", 1),
    ("SessionOutputLimitedPayload", 1),
    ("SessionClientMethodHandledPayload", 2),
    ("ConfigValue", 2),
    ("ApprovalRequestedPayload", 2),
    ("ApprovalResolvedPayload", 2),
    ("Interruption", 1),
    ("RetryHint", 1),
    ("Usage", 3),
    ("DeclarationState", 2),
    ("OperationKindRules", 9),
    // Its only clause is a `$ref` to `OperationKindRules`, which `validate()` applies.
    ("OperationRecordedPayload", 1),
];

/// `$defs` with an `allOf` that no Rust `validate()` transcribes clause by clause.
const NOT_TRANSCRIBED_ALLOF: &[(&str, &str)] = &[
    (
        "Approval",
        "read model: no Rust type validates it; the store builds the row from \
         approval.requested, whose ApprovalRequestedPayload rule is the same clause",
    ),
    (
        "Operation",
        "read model: its only clause is a $ref to OperationKindRules, which \
         OperationRecordedPayload::validate applies to the event the row is built from",
    ),
    (
        "EventEnvelope",
        "clauses 1, 2 (prefix-based, so a new session.* type needs no edit) and the empty \
         tombstone payload of 4 are EventEnvelope::validate; clause 3 (acp_replay types) is the \
         store's lifecycle::acp_replay; the per-type arms of 4 are decode_body",
    ),
    (
        "StreamMessage",
        "no Rust type serializes StreamMessage yet (see NOT_TRANSCRIBED_ENUMS)",
    ),
];

/// Compares Rust enums with schema enums and records every pointer it checked.
struct Checker {
    schema: Value,
    seen: BTreeSet<String>,
}

impl Checker {
    fn check<T>(&mut self, pointer: &str, all: &[T])
    where
        T: Serialize + DeserializeOwned + PartialEq + Debug,
    {
        let mut rust = BTreeSet::new();
        for variant in all {
            let value = serde_json::to_value(variant).unwrap();
            let back: T = serde_json::from_value(value.clone()).unwrap();
            assert_eq!(&back, variant, "{pointer}: does not round-trip");
            assert!(
                rust.insert(value.as_str().unwrap().to_owned()),
                "{pointer}: duplicate"
            );
        }
        assert_eq!(
            rust,
            schema_values(&self.schema, pointer),
            "enum at {pointer} differs from schema"
        );
        assert!(self.seen.insert(pointer.to_owned()), "{pointer} twice");
    }
}

#[test]
fn payload_enums_match_schema() {
    let mut c = Checker {
        schema: schema(),
        seen: BTreeSet::new(),
    };
    // Top-level payload enums (`enums.rs` lists them as deferred to P2-2); not property enums,
    // so they are not in `ENUM_POINTERS`.
    c.check("/$defs/HintSource/enum", HintSource::ALL);
    c.check("/$defs/AcpStopReason/enum", AcpStopReason::ALL);
    c.check(
        "/$defs/AcpPermissionOptionKind/enum",
        AcpPermissionOptionKind::ALL,
    );
    c.check("/$defs/UsageSource/enum", UsageSource::ALL);
    c.check("/$defs/UsageReporter/enum", UsageReporter::ALL);
    c.check("/$defs/SummarySource/enum", SummarySource::ALL);
    c.check("/$defs/SummaryPurpose/enum", SummaryPurpose::ALL);
    c.check(
        "/$defs/AcknowledgementMethod/enum",
        AcknowledgementMethod::ALL,
    );
    c.seen.clear();

    c.check(
        "/$defs/CapabilitySnapshot/properties/track/enum",
        CapabilityTrack::ALL,
    );
    assert_eq!(
        c.schema
            .pointer("/$defs/CapabilitySnapshot/properties/protocol/const"),
        Some(&Value::String("acp".into()))
    );
    assert_eq!(CapabilityProtocol::ALL.len(), 1);
    c.check("/$defs/Cost/properties/basis/enum", CostBasis::ALL);
    c.check("/$defs/Usage/properties/scope/enum", UsageScope::ALL);
    // The read model's `archived_by` has the values of `session.archived.by`.
    c.check(
        "/$defs/Session/properties/archived_by/enum",
        ArchivedBy::ALL,
    );
    // The read model's `request_kind` and `refusal` have the values of the approval events.
    c.check(
        "/$defs/Approval/properties/request_kind/enum",
        RequestKind::ALL,
    );
    c.check("/$defs/Approval/properties/refusal/enum", Refusal::ALL);
    c.check(
        "/$defs/ConfigValue/properties/status/enum",
        ConfigValueStatus::ALL,
    );
    c.check(
        "/$defs/ConfigValue/properties/source/enum",
        ConfigValueSource::ALL,
    );
    c.check(
        "/$defs/TaskDeletedPayload/properties/final_state/enum",
        TaskDeletedFinalState::ALL,
    );
    c.check(
        "/$defs/AcceptanceItem/properties/status/enum",
        AcceptanceStatus::ALL,
    );
    c.check(
        "/$defs/TaskAcceptanceRecordedPayload/properties/change/enum",
        AcceptanceChange::ALL,
    );
    c.check(
        "/$defs/SessionPromptSubmittedPayload/properties/origin/enum",
        PromptOrigin::ALL,
    );
    c.check(
        "/$defs/SessionMessageDeltaPayload/properties/channel/enum",
        MessageChannel::ALL,
    );
    c.check(
        "/$defs/SessionToolCallPayload/properties/kind/enum",
        ToolKind::ALL,
    );
    c.check(
        "/$defs/SessionToolCallPayload/properties/status/enum",
        ToolStatus::ALL,
    );
    let entry = "/$defs/SessionPlanUpdatedPayload/properties/entries/items/properties";
    c.check(&format!("{entry}/priority/enum"), PlanPriority::ALL);
    c.check(&format!("{entry}/status/enum"), PlanStatus::ALL);
    c.check(
        "/$defs/SessionOutputLimitedPayload/properties/limit/enum",
        OutputLimit::ALL,
    );
    c.check(
        "/$defs/SessionOutputLimitedPayload/properties/action/enum",
        OutputLimitAction::ALL,
    );
    c.check(
        "/$defs/SessionArchivedPayload/properties/by/enum",
        ArchivedBy::ALL,
    );
    c.check(
        "/$defs/SessionUnarchivedPayload/properties/by/enum",
        UnarchivedBy::ALL,
    );
    c.check(
        "/$defs/SessionConfigReportedPayload/properties/trigger/enum",
        ConfigTrigger::ALL,
    );
    c.check(
        "/$defs/SessionClientMethodHandledPayload/properties/method/enum",
        ClientFsMethod::ALL,
    );
    c.check(
        "/$defs/SessionClientMethodHandledPayload/properties/decision/enum",
        ClientMethodDecision::ALL,
    );
    c.check(
        "/$defs/SessionClientMethodHandledPayload/properties/deny_reason/enum",
        ClientFsDenyReason::ALL,
    );
    c.check(
        "/$defs/SessionDenialLimitReachedPayload/properties/trip/enum",
        DenialTrip::ALL,
    );
    c.check(
        "/$defs/SessionReviewVerdictRecordedPayload/properties/verdict/enum",
        ReviewVerdict::ALL,
    );
    c.check(
        "/$defs/SessionReviewVerdictRecordedPayload/properties/error/enum",
        ReviewVerdictError::ALL,
    );
    c.check(
        "/$defs/ApprovalRequestedPayload/properties/request_kind/enum",
        RequestKind::ALL,
    );
    c.check(
        "/$defs/ApprovalResolvedPayload/properties/state/enum",
        ResolvedState::ALL,
    );
    c.check(
        "/$defs/ApprovalResolvedPayload/properties/refusal/enum",
        Refusal::ALL,
    );
    c.check(
        "/$defs/ApprovalResolvedPayload/properties/acp_outcome/properties/outcome/enum",
        AcpOutcomeKind::ALL,
    );
    c.check(
        "/$defs/OperationFailedPayload/properties/effect/enum",
        FailureEffect::ALL,
    );
    c.check(
        "/$defs/OperationOutcomeUnknownPayload/properties/cause/enum",
        OutcomeUnknownCause::ALL,
    );
    c.check(
        "/$defs/OperationReconciledPayload/properties/finding/enum",
        ReconcileFinding::ALL,
    );
    c.check(
        "/$defs/OperationAbandonedPayload/properties/reason/enum",
        AbandonReason::ALL,
    );
    c.check(
        "/$defs/CheckFinishedPayload/properties/state/enum",
        CheckFinishState::ALL,
    );
    c.check(
        "/$defs/TierEvidence/properties/signal/enum",
        TierSignalKind::ALL,
    );
    c.check(
        "/$defs/DeclarationState/properties/status/enum",
        DeclarationStatus::ALL,
    );
    // `AcceptanceItem.verification` is a `oneOf` whose shapes differ by a `kind` `const`; the
    // enum walk does not see it. One Rust variant per shape (match keeps this exhaustive).
    let kinds: BTreeSet<String> = [
        Verification::Check {
            check_name: "cargo test".into(),
        },
        Verification::Manual,
    ]
    .iter()
    .map(|v| {
        match v {
            Verification::Check { .. } | Verification::Manual => {}
        }
        let value = serde_json::to_value(v).unwrap();
        assert_eq!(
            &serde_json::from_value::<Verification>(value.clone()).unwrap(),
            v
        );
        value["kind"].as_str().unwrap().to_owned()
    })
    .collect();
    let schema_kinds: BTreeSet<String> = c
        .schema
        .pointer("/$defs/AcceptanceItem/properties/verification/oneOf")
        .and_then(Value::as_array)
        .unwrap()
        .iter()
        .map(|shape| {
            shape["properties"]["kind"]["const"]
                .as_str()
                .unwrap()
                .to_owned()
        })
        .collect();
    assert_eq!(kinds, schema_kinds, "Verification kinds differ from schema");

    let listed: BTreeSet<String> = ENUM_POINTERS.iter().map(|p| (*p).to_owned()).collect();
    assert_eq!(c.seen, listed, "ENUM_POINTERS is not what this test checks");
}

/// JSON pointers of every `enum` reachable from a `$defs` entry through `properties` and
/// `items` (not through `$ref`, `allOf` or other combinators).
fn property_enums(schema: &Value) -> BTreeSet<String> {
    fn walk(node: &Value, ptr: &str, out: &mut BTreeSet<String>) {
        if let Some(props) = node.get("properties").and_then(Value::as_object) {
            for (name, sub) in props {
                let p = format!("{ptr}/properties/{name}");
                if sub.get("enum").is_some() {
                    out.insert(format!("{p}/enum"));
                }
                walk(sub, &p, out);
            }
        }
        if let Some(items) = node.get("items").filter(|i| i.is_object()) {
            let p = format!("{ptr}/items");
            if items.get("enum").is_some() {
                out.insert(format!("{p}/enum"));
            }
            walk(items, &p, out);
        }
    }
    let mut out = BTreeSet::new();
    for (name, def) in schema["$defs"].as_object().unwrap() {
        walk(def, &format!("/$defs/{name}"), &mut out);
    }
    out
}

#[test]
fn every_property_enum_is_checked() {
    let walked = property_enums(&schema());
    let checked: BTreeSet<String> = ENUM_POINTERS.iter().map(|p| (*p).to_owned()).collect();
    let skipped: BTreeSet<String> = NOT_TRANSCRIBED_ENUMS
        .iter()
        .map(|(p, _)| (*p).to_owned())
        .collect();
    assert!(
        checked.is_disjoint(&skipped),
        "listed as checked and skipped"
    );
    let missing: Vec<_> = walked
        .iter()
        .filter(|p| !checked.contains(*p) && !skipped.contains(*p))
        .collect();
    assert!(
        missing.is_empty(),
        "schema enums nobody checks (add a check, or a NOT_TRANSCRIBED_ENUMS entry): {missing:?}"
    );
    let stale: Vec<_> = checked
        .union(&skipped)
        .filter(|p| !walked.contains(*p))
        .collect();
    assert!(stale.is_empty(), "listed but not in the schema: {stale:?}");
}

#[test]
fn allof_clause_counts_match_the_transcription() {
    let s = schema();
    for (name, clauses) in ALLOF_CLAUSES {
        let got = s
            .pointer(&format!("/$defs/{name}/allOf"))
            .and_then(Value::as_array)
            .map_or(0, Vec::len);
        assert_eq!(got, *clauses, "{name}.allOf clause count");
    }
    // Rules on nested objects that are not an `allOf` of a `$defs` entry.
    assert!(s
        .pointer("/$defs/ApprovalResolvedPayload/properties/acp_outcome/allOf")
        .is_some());
    assert!(s.pointer("/$defs/TextOrRef/oneOf").is_some());
}

#[test]
fn every_allof_def_is_listed() {
    let s = schema();
    let with_allof: BTreeSet<&str> = s["$defs"]
        .as_object()
        .unwrap()
        .iter()
        .filter(|(_, def)| def.get("allOf").is_some())
        .map(|(name, _)| name.as_str())
        .collect();
    let listed: BTreeSet<&str> = ALLOF_CLAUSES.iter().map(|(n, _)| *n).collect();
    let skipped: BTreeSet<&str> = NOT_TRANSCRIBED_ALLOF.iter().map(|(n, _)| *n).collect();
    assert!(
        listed.is_disjoint(&skipped),
        "listed as counted and skipped"
    );
    let missing: Vec<_> = with_allof
        .iter()
        .filter(|n| !listed.contains(*n) && !skipped.contains(*n))
        .collect();
    assert!(
        missing.is_empty(),
        "$defs with an allOf in neither list (add a clause count or a NOT_TRANSCRIBED_ALLOF \
         entry): {missing:?}"
    );
    let stale: Vec<_> = listed
        .union(&skipped)
        .filter(|n| !with_allof.contains(*n))
        .collect();
    assert!(stale.is_empty(), "listed but without an allOf: {stale:?}");
}
