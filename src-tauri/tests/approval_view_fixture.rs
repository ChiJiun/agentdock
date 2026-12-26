//! P4-4: the approval IPC shapes and IPC-only value sets that `src/ipc/approvals.ts` mirrors
//! (CONVENTIONS §0 rule 10 (a)). The TS tests read the same two JSON files.

use std::collections::BTreeSet;

use agentdock_core::redact::RedactionRule;
use agentdock_core::{ApprovalId, ApprovalSource, PolicyClass, Sha256Hex, TaskId, Timestamp};
use agentdock_desktop::commands::approvals::{
    approval_error_code, ApprovalRevealView, ApprovalView, Decision, PolicyHint,
};
use agentdock_orchestrator::{ApprovalError, ReportedChange, ReportedEffect, Segment};

fn set(value: &serde_json::Value, key: &str) -> BTreeSet<String> {
    value[key]
        .as_array()
        .unwrap_or_else(|| panic!("{key} is not an array"))
        .iter()
        .map(|v| v.as_str().unwrap().to_string())
        .collect()
}

/// The values of an enum, walked from `first` through `next`. `next` is one exhaustive `match`,
/// so a new variant fails to compile until it has an arm. Limit (#149 review): that forces only
/// the new variant's own arm; nothing proves some other arm leads to it, so an arm that is never
/// reached still compiles and the walk then misses the variant. Whoever adds the arm must also
/// make the variant before it point to it.
fn walk<T>(first: T, next: impl Fn(&T) -> Option<T>) -> Vec<T> {
    let mut all = vec![];
    let mut cur = Some(first);
    while let Some(v) = cur {
        cur = next(&v);
        all.push(v);
    }
    all
}

fn all_errors() -> Vec<ApprovalError> {
    walk(ApprovalError::NotFound, |e| match e {
        ApprovalError::NotFound => Some(ApprovalError::NotPending),
        ApprovalError::NotPending => Some(ApprovalError::Expired),
        ApprovalError::Expired => Some(ApprovalError::WrongTask),
        ApprovalError::WrongTask => Some(ApprovalError::FingerprintMismatch),
        ApprovalError::FingerprintMismatch => Some(ApprovalError::RevealRequired),
        ApprovalError::RevealRequired => Some(ApprovalError::Incomplete),
        ApprovalError::Incomplete => Some(ApprovalError::Rejected("x".into())),
        ApprovalError::Rejected(_) => None,
    })
}

fn all_hints() -> Vec<PolicyHint> {
    walk(PolicyHint::AskUser, |h| match h {
        PolicyHint::AskUser => Some(PolicyHint::PolicyDenied),
        PolicyHint::PolicyDenied => Some(PolicyHint::PolicyApproved),
        PolicyHint::PolicyApproved => None,
    })
}

/// One of each `Segment` kind, in the order of the fixture's `segments`.
fn all_segments() -> Vec<Segment> {
    walk(
        Segment::Text {
            text: "curl -H 'Cookie: ".into(),
        },
        |s| match s {
            Segment::Text { .. } => Some(Segment::Redacted {
                rule: "auth_header".into(),
            }),
            Segment::Redacted { .. } => Some(Segment::Truncated { omitted: 9 }),
            Segment::Truncated { .. } => None,
        },
    )
}

/// Every rule a `[REDACTED:<rule>]` marker can name; the TS `KNOWN_RULES` plus `DEPTH_RULE` mirror it.
fn all_rules() -> Vec<RedactionRule> {
    walk(RedactionRule::ApiKey, |r| match r {
        RedactionRule::ApiKey => Some(RedactionRule::GithubToken),
        RedactionRule::GithubToken => Some(RedactionRule::AuthHeader),
        RedactionRule::AuthHeader => Some(RedactionRule::PrivateKey),
        RedactionRule::PrivateKey => Some(RedactionRule::KnownSecret),
        RedactionRule::KnownSecret => Some(RedactionRule::HomePath),
        RedactionRule::HomePath => Some(RedactionRule::Truncated),
        RedactionRule::Truncated => None,
    })
}

fn all_effects() -> Vec<ReportedEffect> {
    walk(ReportedEffect::NewFile, |e| match e {
        ReportedEffect::NewFile => Some(ReportedEffect::Emptied),
        ReportedEffect::Emptied => Some(ReportedEffect::Edited),
        ReportedEffect::Edited => Some(ReportedEffect::NoText),
        ReportedEffect::NoText => Some(ReportedEffect::NotReported),
        ReportedEffect::NotReported => None,
    })
}

fn all_decisions() -> Vec<Decision> {
    walk(Decision::Approve, |d| match d {
        Decision::Approve => Some(Decision::Deny),
        Decision::Deny => None,
    })
}

#[test]
fn approval_view_serializes_exactly_like_shared_fixture() {
    let expected: serde_json::Value =
        serde_json::from_str(include_str!("fixtures/ipc/approval_view.json")).unwrap();
    let view = ApprovalView {
        approval_id: ApprovalId::parse("apr_01JD0000000000000000000000").unwrap(),
        task_id: TaskId::parse("tsk_01JD0000000000000000000000").unwrap(),
        source: ApprovalSource::AcpPermission,
        classified_kind: Some(PolicyClass::Command),
        operation_kind: "tool_call".into(),
        title: "Run the unit tests".into(),
        command: Some(vec![Segment::Text {
            text: "npm test -- --run".into(),
        }]),
        command_truncated: false,
        command_redacted: false,
        locations: vec![vec![Segment::Text {
            text: "src/app.ts".into(),
        }]],
        locations_redacted: false,
        reported_changes: vec![ReportedChange {
            path: vec![Segment::Text {
                text: "src/app.ts".into(),
            }],
            effect: ReportedEffect::Edited,
            listed: true,
        }],
        reported_more: false,
        changes_unseen: false,
        marker_lookalike: false,
        incomplete: false,
        agent_review: Some("approved".into()),
        operation_fingerprint: Sha256Hex::parse(&"a".repeat(64)).unwrap(),
        expires_at: Some(Timestamp::parse("2026-12-04T02:10:00.000Z").unwrap()),
        user_only: false,
        policy_hint: PolicyHint::AskUser,
    };
    assert_eq!(
        serde_json::to_value(&view).unwrap(),
        expected,
        "Rust ApprovalView drifted from the TS contract fixture"
    );
}

#[test]
fn approval_reveal_serializes_exactly_like_shared_fixture() {
    let expected: serde_json::Value =
        serde_json::from_str(include_str!("fixtures/ipc/approval_reveal.json")).unwrap();
    let view = ApprovalRevealView {
        command: Some("curl -H 'Cookie: sid=example-only' https://example.test".into()),
        locations: vec!["src/app.ts".into()],
        reported: vec!["src/app.ts".into()],
    };
    assert_eq!(
        serde_json::to_value(&view).unwrap(),
        expected,
        "Rust ApprovalRevealView drifted from the TS contract fixture"
    );
}

#[test]
fn approval_values_match_fixture() {
    let fixture: serde_json::Value =
        serde_json::from_str(include_str!("fixtures/ipc/approval_values.json")).unwrap();

    let errors = all_errors();
    let codes: BTreeSet<String> = errors
        .iter()
        .map(|e| approval_error_code(e).to_string())
        .collect();
    assert_eq!(codes.len(), errors.len(), "two variants share a code");
    assert_eq!(codes, set(&fixture, "resolve_errors"));

    let hints: BTreeSet<String> = all_hints()
        .into_iter()
        .map(|h| {
            serde_json::to_value(h)
                .unwrap()
                .as_str()
                .unwrap()
                .to_string()
        })
        .collect();
    assert_eq!(hints, set(&fixture, "policy_hints"));

    let effects: BTreeSet<String> = all_effects()
        .into_iter()
        .map(|e| {
            serde_json::to_value(e)
                .unwrap()
                .as_str()
                .unwrap()
                .to_string()
        })
        .collect();
    assert_eq!(effects, set(&fixture, "reported_effects"));

    // The accepted strings of `Decision`: every fixture value parses, and the parsed variants
    // are exactly the walked ones.
    let decisions = set(&fixture, "decisions");
    let mut parsed = vec![];
    for text in &decisions {
        let d: Decision = serde_json::from_value(serde_json::json!(text))
            .unwrap_or_else(|_| panic!("{text} is not accepted by approval_resolve"));
        parsed.push(d);
    }
    let all = all_decisions();
    assert_eq!(
        parsed.len(),
        all.len(),
        "a Decision variant has no fixture value"
    );
    for d in &all {
        assert!(parsed.contains(d), "{d:?} has no fixture value");
    }

    // #204 round 1 review: the rule names of redaction markers (CONVENTIONS §0 rule 10 (a)).
    let rules: Vec<&str> = all_rules().into_iter().map(RedactionRule::as_str).collect();
    let unique: BTreeSet<String> = rules.iter().map(|r| (*r).to_string()).collect();
    assert_eq!(unique.len(), rules.len(), "two rules share a name");
    assert_eq!(unique, set(&fixture, "redaction_rules"));

    // #176 round 2 review: one segment of each kind, exactly as the TS guard reads them.
    assert_eq!(
        serde_json::to_value(all_segments()).unwrap(),
        fixture["segments"],
        "a Segment kind or its fields drifted from the TS contract fixture"
    );
}
