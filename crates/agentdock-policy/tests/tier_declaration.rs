//! Declaration file and `combine` (P2-10 §6). Temp directories contain a space and CJK characters
//! (CONVENTIONS §5).

use std::path::Path;

use agentdock_core::payload::project::MAX_TIER_EVIDENCE;
use agentdock_core::sha256_bytes;
use agentdock_policy::tier::declaration::{
    read_declaration, Declaration, DECLARATION_PATH, MAX_DECLARATION_BYTES,
};
use agentdock_policy::tier::detect::Detection;
use agentdock_policy::tier::{
    combine, DeclarationState, DeclarationStatus, PolicyTier, TierEvidence, TierSignalKind,
};
use agentdock_policy::WorkspaceScope;

fn tmp() -> tempfile::TempDir {
    tempfile::Builder::new()
        .prefix("agent dock 測試-")
        .tempdir()
        .unwrap()
}

fn write_declaration(root: &Path, content: &[u8]) {
    let dir = root.join(".agentdock");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("policy.json"), content).unwrap();
}

fn read(root: &Path, trusted: bool) -> (DeclarationState, Option<Declaration>) {
    let scope = WorkspaceScope::new(&[root.to_path_buf()]).unwrap();
    read_declaration(&scope, root, trusted)
}

const TIER4: &[u8] = br#"{"schema_version": 1, "tier": 4, "reason": "Raft core."}"#;

#[test]
fn declaration_path_and_limit() {
    assert_eq!(DECLARATION_PATH, ".agentdock/policy.json");
    assert_eq!(MAX_DECLARATION_BYTES, 16 * 1024);
}

#[test]
fn untrusted_declaration_not_read() {
    let repo = tmp();
    write_declaration(repo.path(), TIER4);
    let (state, decl) = read(repo.path(), false);
    assert_eq!(
        state,
        DeclarationState {
            status: DeclarationStatus::NotReadUntrusted,
            tier: None,
            sha256: None,
        }
    );
    assert!(decl.is_none());
}

fn status(content: &[u8]) -> DeclarationState {
    let repo = tmp();
    write_declaration(repo.path(), content);
    read(repo.path(), true).0
}

#[test]
fn declaration_states() {
    let repo = tmp();
    assert_eq!(
        read(repo.path(), true),
        (
            DeclarationState {
                status: DeclarationStatus::Absent,
                tier: None,
                sha256: None,
            },
            None
        )
    );
    // The directory without the file is absent too.
    std::fs::create_dir(repo.path().join(".agentdock")).unwrap();
    assert_eq!(read(repo.path(), true).0.status, DeclarationStatus::Absent);

    write_declaration(repo.path(), TIER4);
    let (state, decl) = read(repo.path(), true);
    assert_eq!(
        state,
        DeclarationState {
            status: DeclarationStatus::Valid,
            tier: Some(PolicyTier::Tier4),
            sha256: Some(sha256_bytes(TIER4)),
        }
    );
    assert_eq!(
        decl,
        Some(Declaration {
            schema_version: 1,
            tier: PolicyTier::Tier4,
            reason: "Raft core.".to_string(),
        })
    );

    // Anything else read from the file is invalid, with the hash of what was read.
    for bad in [
        br#"{"schema_version": 1, "tier": 4, "reason": "x", "extra": 1}"#.as_slice(),
        br#"{"schema_version": 2, "tier": 4, "reason": "x"}"#,
        br#"{"schema_version": 1, "tier": 5, "reason": "x"}"#,
        br#"{"schema_version": 1, "tier": -1, "reason": "x"}"#,
        br#"{"schema_version": 1, "tier": "4", "reason": "x"}"#,
        br#"{"schema_version": 1, "tier": 4}"#,
        br#"{"schema_version": 1, "tier": 4, "reason": ""}"#,
        br#"{"schema_version": 1, "tier": 4, "reason": " \t\n "}"#,
        br#"{"schema_version": 1, "tier": 0, "tier": 4, "reason": "x"}"#,
        br#"{"schema_version": 1, "tier": 4, "reason": "x"} {}"#,
        br#"[1, 4, "x"]"#,
        b"\xEF\xBB\xBF{\"schema_version\": 1, \"tier\": 4, \"reason\": \"x\"}",
        b"{\"schema_version\": 1, \"tier\": 4, \"reason\": \"\xFF\"}",
        b"",
    ] {
        let state = status(bad);
        let label = String::from_utf8_lossy(bad);
        assert_eq!(state.status, DeclarationStatus::Invalid, "{label}");
        assert_eq!(state.tier, None, "{label}");
        assert_eq!(state.sha256, Some(sha256_bytes(bad)), "{label}");
    }

    // `reason`: 1..=500 characters after trimming.
    let reason = |r: &str| {
        format!(r#"{{"schema_version": 1, "tier": 3, "reason": "  {r}  "}}"#).into_bytes()
    };
    assert_eq!(
        status(&reason(&"界".repeat(500))).status,
        DeclarationStatus::Valid
    );
    assert_eq!(
        status(&reason(&"界".repeat(501))).status,
        DeclarationStatus::Invalid
    );
    assert_eq!(status(&reason("a")).status, DeclarationStatus::Valid);

    // 16 KiB is read; 16 KiB + 1 is too large, without a hash.
    let padded = |len: usize| {
        let mut text = br#"{"schema_version": 1, "tier": 1, "reason": "x"}"#.to_vec();
        let close = text.pop().unwrap();
        text.resize(len - 1, b' ');
        text.push(close);
        text
    };
    let at = padded(MAX_DECLARATION_BYTES as usize);
    assert_eq!(status(&at).status, DeclarationStatus::Valid);
    let over = padded(MAX_DECLARATION_BYTES as usize + 1);
    assert_eq!(
        status(&over),
        DeclarationState {
            status: DeclarationStatus::TooLarge,
            tier: None,
            sha256: None,
        }
    );
}

#[test]
fn declaration_that_is_a_directory_is_invalid() {
    let repo = tmp();
    std::fs::create_dir_all(repo.path().join(".agentdock").join("policy.json")).unwrap();
    let (state, decl) = read(repo.path(), true);
    assert_eq!(state.status, DeclarationStatus::Invalid);
    assert_eq!(state.sha256, None);
    assert!(decl.is_none());
}

/// A directory link: Unix a symlink, Windows a junction (the reparse point a non-admin can
/// create), so no test here needs the file-symlink privilege.
fn link_dir(target: &Path, link: &Path) {
    #[cfg(unix)]
    std::os::unix::fs::symlink(target, link).unwrap();
    #[cfg(windows)]
    junction::create(target, link).unwrap();
}

/// The declaration (Unix: a symlink; Windows: a junction, the reparse point a non-admin can
/// create) leads to a valid tier-0 declaration outside the root.
#[test]
fn declaration_that_is_a_link_is_invalid() {
    let repo = tmp();
    let outside = tmp();
    let tier0 = br#"{"schema_version": 1, "tier": 0, "reason": "Notes."}"#;
    std::fs::create_dir(repo.path().join(".agentdock")).unwrap();
    let link = repo.path().join(".agentdock").join("policy.json");
    #[cfg(unix)]
    {
        std::fs::write(outside.path().join("policy.json"), tier0).unwrap();
        std::os::unix::fs::symlink(outside.path().join("policy.json"), &link).unwrap();
    }
    #[cfg(windows)]
    {
        // A junction points to a directory; the file inside it is never reached.
        std::fs::write(outside.path().join("policy.json"), tier0).unwrap();
        junction::create(outside.path(), &link).unwrap();
    }
    let (state, decl) = read(repo.path(), true);
    assert_eq!(state.status, DeclarationStatus::Invalid);
    assert_eq!(state.tier, None);
    assert_eq!(state.sha256, None);
    assert!(decl.is_none());

    // The `.agentdock` directory itself is a link to a folder holding a valid declaration.
    let repo = tmp();
    let outside = tmp();
    std::fs::write(outside.path().join("policy.json"), tier0).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(outside.path(), repo.path().join(".agentdock")).unwrap();
    #[cfg(windows)]
    junction::create(outside.path(), repo.path().join(".agentdock")).unwrap();
    let (state, decl) = read(repo.path(), true);
    assert_eq!(state.status, DeclarationStatus::Invalid);
    assert_eq!(state.tier, None);
    assert_eq!(state.sha256, None);
    assert!(decl.is_none());
}

/// The link exists before the read starts (no hook): `.agentdock` leads to a folder inside the
/// root holding a valid tier 0. The scope check resolves the link, so only the identity check in
/// `allowed()` (the path must resolve to itself) rejects it.
#[test]
fn declaration_behind_link_within_root_invalid() {
    let repo = tmp();
    let other = repo.path().join("other");
    std::fs::create_dir(&other).unwrap();
    std::fs::write(
        other.join("policy.json"),
        br#"{"schema_version": 1, "tier": 0, "reason": "Notes."}"#,
    )
    .unwrap();
    link_dir(&other, &repo.path().join(".agentdock"));
    let (state, decl) = read(repo.path(), true);
    assert_eq!(state.status, DeclarationStatus::Invalid);
    assert_eq!(state.tier, None);
    assert_eq!(state.sha256, None);
    assert!(decl.is_none());
}

/// A link whose target is gone is still a link: `Invalid`, not `Absent`.
#[test]
fn declaration_dangling_link_is_invalid() {
    let repo = tmp();
    let gone = repo.path().join("gone");
    std::fs::create_dir(&gone).unwrap();
    std::fs::create_dir(repo.path().join(".agentdock")).unwrap();
    link_dir(&gone, &repo.path().join(".agentdock").join("policy.json"));
    std::fs::remove_dir(&gone).unwrap();
    let (state, decl) = read(repo.path(), true);
    assert_eq!(state.status, DeclarationStatus::Invalid);
    assert_eq!(state.sha256, None);
    assert!(decl.is_none());
}

/// Known residual (PR description): with `.agentdock` itself a dangling link, nothing is found at
/// `.agentdock/policy.json`, so the result is `Absent`, not `Invalid`. It raises nothing; P2-10b
/// must warn when a confirmed declaration hash later becomes `Absent` or `Invalid`.
#[test]
fn declaration_dangling_parent_link_is_absent() {
    let repo = tmp();
    let gone = repo.path().join("gone");
    std::fs::create_dir(&gone).unwrap();
    link_dir(&gone, &repo.path().join(".agentdock"));
    std::fs::remove_dir(&gone).unwrap();
    let (state, decl) = read(repo.path(), true);
    assert_eq!(state.status, DeclarationStatus::Absent);
    assert_eq!(state.sha256, None);
    assert!(decl.is_none());
}

fn detection(tier: PolicyTier, evidence: usize) -> Detection {
    Detection {
        tier,
        evidence: (0..evidence)
            .map(|i| TierEvidence {
                rule_id: format!("r{i:02}"),
                signal: TierSignalKind::FileName,
                tier,
                path: Some(format!("f{i}")),
                detail: None,
            })
            .collect(),
        evidence_truncated: false,
        listing_truncated: false,
        rules_version: "builtin-1".to_string(),
    }
}

fn valid(tier: PolicyTier) -> DeclarationState {
    DeclarationState {
        status: DeclarationStatus::Valid,
        tier: Some(tier),
        sha256: Some(sha256_bytes(b"x")),
    }
}

fn declaration_entry(tier: PolicyTier) -> TierEvidence {
    TierEvidence {
        rule_id: "declaration".to_string(),
        signal: TierSignalKind::Declaration,
        tier,
        path: Some(DECLARATION_PATH.to_string()),
        detail: None,
    }
}

#[test]
fn looser_declaration_flags_conflict() {
    let s = combine(&detection(PolicyTier::Tier3, 1), &valid(PolicyTier::Tier0));
    assert_eq!(s.basis.suggested_tier, PolicyTier::Tier3);
    assert_eq!(s.basis.detector_tier, PolicyTier::Tier3);
    assert!(s.conflict);
    assert_eq!(s.basis.declaration, valid(PolicyTier::Tier0));
    assert_eq!(s.basis.evidence[0], declaration_entry(PolicyTier::Tier0));
    assert_eq!(s.basis.evidence.len(), 2);
}

#[test]
fn stricter_declaration_raises_suggestion() {
    let s = combine(&detection(PolicyTier::Tier1, 0), &valid(PolicyTier::Tier3));
    assert_eq!(s.basis.suggested_tier, PolicyTier::Tier3);
    assert_eq!(s.basis.detector_tier, PolicyTier::Tier1);
    assert!(!s.conflict);
    assert_eq!(s.basis.evidence, [declaration_entry(PolicyTier::Tier3)]);
}

#[test]
fn combine_every_pair_takes_the_stricter() {
    for d in PolicyTier::ALL {
        for t in PolicyTier::ALL {
            let s = combine(&detection(d, 0), &valid(t));
            assert_eq!(s.basis.suggested_tier, d.max(t), "{d:?} {t:?}");
            assert_eq!(s.conflict, t < d, "{d:?} {t:?}");
            assert!(s.basis.suggested_tier >= d);
        }
    }
}

#[test]
fn combine_without_valid_declaration_keeps_detector() {
    let det = Detection {
        evidence_truncated: true,
        listing_truncated: true,
        ..detection(PolicyTier::Tier3, 2)
    };
    let none = |status| DeclarationState {
        status,
        tier: None,
        sha256: None,
    };
    for (state, listed) in [
        (none(DeclarationStatus::Absent), false),
        (none(DeclarationStatus::NotReadUntrusted), false),
        (none(DeclarationStatus::TooLarge), true),
        (none(DeclarationStatus::Invalid), true),
        (
            DeclarationState {
                status: DeclarationStatus::Invalid,
                tier: None,
                sha256: Some(sha256_bytes(b"{")),
            },
            true,
        ),
    ] {
        let s = combine(&det, &state);
        assert_eq!(s.basis.suggested_tier, PolicyTier::Tier3, "{state:?}");
        assert_eq!(s.basis.detector_tier, PolicyTier::Tier3);
        assert!(!s.conflict);
        assert_eq!(s.basis.declaration, state);
        assert!(s.basis.evidence_truncated);
        assert!(s.basis.listing_truncated);
        assert_eq!(s.basis.rules_version, "builtin-1");
        if listed {
            assert_eq!(s.basis.evidence.len(), 3, "{state:?}");
            let entry = &s.basis.evidence[0];
            assert_eq!(entry.rule_id, "declaration");
            assert_eq!(entry.signal, TierSignalKind::Declaration);
            assert_eq!(entry.path.as_deref(), Some(DECLARATION_PATH));
            // The entry does not raise anything: it carries the detector's tier.
            assert_eq!(entry.tier, PolicyTier::Tier3);
            assert_eq!(s.basis.evidence[1..], det.evidence[..]);
        } else {
            assert_eq!(s.basis.evidence, det.evidence, "{state:?}");
        }
    }
}

/// `combine` takes the tier only from a `Valid` state: a state of any other status that still
/// carries a tier (a malformed value from a caller) never raises or lowers the suggestion.
#[test]
fn combine_ignores_tier_of_a_state_that_is_not_valid() {
    for status in [
        DeclarationStatus::Absent,
        DeclarationStatus::NotReadUntrusted,
        DeclarationStatus::TooLarge,
        DeclarationStatus::Invalid,
    ] {
        for tier in [PolicyTier::Tier0, PolicyTier::Tier4] {
            let state = DeclarationState {
                status,
                tier: Some(tier),
                sha256: None,
            };
            let s = combine(&detection(PolicyTier::Tier2, 0), &state);
            assert_eq!(
                s.basis.suggested_tier,
                PolicyTier::Tier2,
                "{status:?} {tier:?}"
            );
            assert!(!s.conflict, "{status:?} {tier:?}");
        }
    }
}

/// A detection already at the schema's maximum still gets the declaration entry; the last
/// detector entry is dropped and the basis says so.
#[test]
fn combine_keeps_evidence_within_schema_limit() {
    let full = detection(PolicyTier::Tier2, MAX_TIER_EVIDENCE);
    let s = combine(&full, &valid(PolicyTier::Tier4));
    assert_eq!(s.basis.evidence.len(), MAX_TIER_EVIDENCE);
    assert_eq!(s.basis.evidence[0], declaration_entry(PolicyTier::Tier4));
    assert_eq!(
        s.basis.evidence[1..],
        full.evidence[..MAX_TIER_EVIDENCE - 1]
    );
    assert!(s.basis.evidence_truncated);

    let room = detection(PolicyTier::Tier2, MAX_TIER_EVIDENCE - 1);
    let s = combine(&room, &valid(PolicyTier::Tier4));
    assert_eq!(s.basis.evidence.len(), MAX_TIER_EVIDENCE);
    assert!(!s.basis.evidence_truncated);
}
