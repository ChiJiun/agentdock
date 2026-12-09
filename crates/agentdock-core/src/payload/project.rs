//! `project.*` payloads (P2-9a): the project registry and the user-only policy tier.

use serde::{Deserialize, Serialize};

use super::PayloadRules;
use crate::ids::Sha256Hex;

pub mod rule {
    pub const REGISTERED_NAME: &str = "project.registered: name holds 1 to 200 characters";
    pub const REGISTERED_PATH: &str = "project.registered: local_path holds 1 to 4096 characters";
    pub const REGISTERED_TIER_BASIS: &str =
        "project.registered: policy_tier and tier_basis are both present or both absent";
    pub const TIER_UNCHANGED: &str = "project.policy_tier_changed: from must differ from to";
    pub const RULES_VERSION: &str = "tier basis: rules_version holds 1 to 64 characters";
    pub const EVIDENCE_COUNT: &str = "tier basis: at most 32 evidence entries";
    pub const EVIDENCE_FIELDS: &str =
        "tier evidence: rule_id holds 1 to 64 characters, path at most 1024 and detail at most 200";
    pub const DECLARATION_TIER: &str = "declaration: tier is present exactly when status is valid";
    pub const DECLARATION_SHA: &str = "declaration: sha256 is required when status is valid and absent when it is absent, not_read_untrusted or too_large";
}

/// Most evidence entries one `TierBasis` carries (schema `maxItems`).
pub const MAX_TIER_EVIDENCE: usize = 32;

/// 0 static site / notes, 1 personal tool, 2 team product (default), 3 money / permissions /
/// personal data, 4 distributed / protocol core. Serialized as the integer.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize,
)]
#[serde(try_from = "u8", into = "u8")]
pub enum PolicyTier {
    Tier0 = 0,
    Tier1 = 1,
    /// A project without a recorded tier (also every project registered before P2-9a).
    #[default]
    Tier2 = 2,
    Tier3 = 3,
    Tier4 = 4,
}

impl PolicyTier {
    pub const ALL: [PolicyTier; 5] = [
        PolicyTier::Tier0,
        PolicyTier::Tier1,
        PolicyTier::Tier2,
        PolicyTier::Tier3,
        PolicyTier::Tier4,
    ];

    pub fn as_u8(self) -> u8 {
        self as u8
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("policy tier {0} is outside 0..=4")]
pub struct PolicyTierRange(pub u8);

impl TryFrom<u8> for PolicyTier {
    type Error = PolicyTierRange;

    fn try_from(v: u8) -> Result<Self, Self::Error> {
        PolicyTier::ALL
            .into_iter()
            .find(|t| t.as_u8() == v)
            .ok_or(PolicyTierRange(v))
    }
}

impl From<PolicyTier> for u8 {
    fn from(t: PolicyTier) -> u8 {
        t.as_u8()
    }
}

string_enum!(
    /// What a piece of tier evidence looked at (no author count in alpha, P2-10 §1).
    TierSignalKind { FileName, FileExtension, DirHasFiles, OnlyDocs, Dependency, Declaration }
);
string_enum!(DeclarationStatus {
    Absent,
    NotReadUntrusted,
    Valid,
    Invalid,
    TooLarge
});

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TierEvidence {
    pub rule_id: String,
    pub signal: TierSignalKind,
    pub tier: PolicyTier,
    /// Repository-relative, `/`-separated.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// For example `npm: stripe`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

fn chars_within(s: &str, min: usize, max: usize) -> bool {
    (min..=max).contains(&s.chars().count())
}

impl PayloadRules for TierEvidence {
    fn validate(&self) -> Result<(), &'static str> {
        let ok = chars_within(&self.rule_id, 1, 64)
            && self
                .path
                .as_deref()
                .is_none_or(|p| chars_within(p, 0, 1024))
            && self
                .detail
                .as_deref()
                .is_none_or(|d| chars_within(d, 0, 200));
        if !ok {
            return Err(rule::EVIDENCE_FIELDS);
        }
        Ok(())
    }
}

/// The project's declaration file as the user saw it when confirming a tier.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeclarationState {
    pub status: DeclarationStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tier: Option<PolicyTier>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<Sha256Hex>,
}

impl PayloadRules for DeclarationState {
    /// Schema `DeclarationState.allOf`: 2 clauses.
    fn validate(&self) -> Result<(), &'static str> {
        use DeclarationStatus as S;
        if (self.status == S::Valid) != self.tier.is_some() {
            return Err(rule::DECLARATION_TIER);
        }
        let sha_ok = match self.status {
            S::Valid => self.sha256.is_some(),
            S::Invalid => true,
            S::Absent | S::NotReadUntrusted | S::TooLarge => self.sha256.is_none(),
        };
        if !sha_ok {
            return Err(rule::DECLARATION_SHA);
        }
        Ok(())
    }
}

/// What the user saw when a tier was chosen (P2-10 shows the same fields).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TierBasis {
    pub suggested_tier: PolicyTier,
    pub detector_tier: PolicyTier,
    pub rules_version: String,
    pub evidence: Vec<TierEvidence>,
    pub evidence_truncated: bool,
    pub listing_truncated: bool,
    pub declaration: DeclarationState,
}

impl PayloadRules for TierBasis {
    fn validate(&self) -> Result<(), &'static str> {
        if !chars_within(&self.rules_version, 1, 64) {
            return Err(rule::RULES_VERSION);
        }
        if self.evidence.len() > MAX_TIER_EVIDENCE {
            return Err(rule::EVIDENCE_COUNT);
        }
        for e in &self.evidence {
            e.validate()?;
        }
        self.declaration.validate()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectRegisteredPayload {
    /// Redacted like other user text.
    pub name: String,
    /// Absolute and canonical (P2-9b).
    pub local_path: String,
    /// Without userinfo.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_origin: Option<String>,
    /// `local` in alpha.
    pub environment_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_branch: Option<String>,
    /// `None` reads as [`PolicyTier::Tier2`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub policy_tier: Option<PolicyTier>,
    /// Present exactly when `policy_tier` is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tier_basis: Option<TierBasis>,
}

impl PayloadRules for ProjectRegisteredPayload {
    /// Schema `ProjectRegisteredPayload.dependentRequired` (both directions) and lengths.
    fn validate(&self) -> Result<(), &'static str> {
        if !chars_within(&self.name, 1, 200) {
            return Err(rule::REGISTERED_NAME);
        }
        if !chars_within(&self.local_path, 1, 4096) {
            return Err(rule::REGISTERED_PATH);
        }
        if self.policy_tier.is_some() != self.tier_basis.is_some() {
            return Err(rule::REGISTERED_TIER_BASIS);
        }
        self.tier_basis.as_ref().map_or(Ok(()), TierBasis::validate)
    }
}

/// The user changed the project's tier; the store accepts it from the user only.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectPolicyTierChangedPayload {
    pub from: PolicyTier,
    pub to: PolicyTier,
    pub basis: TierBasis,
}

impl PayloadRules for ProjectPolicyTierChangedPayload {
    fn validate(&self) -> Result<(), &'static str> {
        if self.from == self.to {
            return Err(rule::TIER_UNCHANGED);
        }
        self.basis.validate()
    }
}

/// Schema `$defs/EmptyPayload` (`project.removed`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct EmptyPayload {}

impl PayloadRules for EmptyPayload {}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn basis() -> serde_json::Value {
        json!({"suggested_tier": 3, "detector_tier": 3, "rules_version": "2026-12-08",
               "evidence": [{"rule_id": "money.payment_sdk", "signal": "dependency", "tier": 3,
                             "path": "package.json", "detail": "npm: stripe"}],
               "evidence_truncated": false, "listing_truncated": false,
               "declaration": {"status": "absent"}})
    }

    #[test]
    fn policy_tier_is_an_integer_0_to_4() {
        for t in PolicyTier::ALL {
            let v = serde_json::to_value(t).unwrap();
            assert_eq!(v, json!(t.as_u8()));
            assert_eq!(serde_json::from_value::<PolicyTier>(v).unwrap(), t);
        }
        for bad in [
            json!(5),
            json!(255),
            json!(256),
            json!(-1),
            json!("2"),
            json!(2.5),
        ] {
            assert!(
                serde_json::from_value::<PolicyTier>(bad.clone()).is_err(),
                "{bad}"
            );
        }
        assert_eq!(PolicyTier::try_from(5), Err(PolicyTierRange(5)));
        assert_eq!(PolicyTier::default(), PolicyTier::Tier2);
    }

    #[test]
    fn registered_tier_and_basis_go_together() {
        let base =
            json!({"name": "notes", "local_path": "C:\\src\\notes", "environment_id": "local"});
        let p: ProjectRegisteredPayload = serde_json::from_value(base.clone()).unwrap();
        assert_eq!(p.validate(), Ok(()));
        let mut only_tier = base.clone();
        only_tier["policy_tier"] = json!(1);
        let p: ProjectRegisteredPayload = serde_json::from_value(only_tier).unwrap();
        assert_eq!(p.validate(), Err(rule::REGISTERED_TIER_BASIS));
        let mut only_basis = base.clone();
        only_basis["tier_basis"] = basis();
        let p: ProjectRegisteredPayload = serde_json::from_value(only_basis).unwrap();
        assert_eq!(p.validate(), Err(rule::REGISTERED_TIER_BASIS));
        let mut both = base.clone();
        both["policy_tier"] = json!(3);
        both["tier_basis"] = basis();
        let p: ProjectRegisteredPayload = serde_json::from_value(both.clone()).unwrap();
        assert_eq!(p.validate(), Ok(()));
        assert_eq!(serde_json::to_value(&p).unwrap(), both);
        let mut empty_name = base;
        empty_name["name"] = json!("");
        let p: ProjectRegisteredPayload = serde_json::from_value(empty_name).unwrap();
        assert_eq!(p.validate(), Err(rule::REGISTERED_NAME));
    }

    #[test]
    fn tier_change_must_change_the_tier() {
        let p: ProjectPolicyTierChangedPayload =
            serde_json::from_value(json!({"from": 2, "to": 2, "basis": basis()})).unwrap();
        assert_eq!(p.validate(), Err(rule::TIER_UNCHANGED));
        let p: ProjectPolicyTierChangedPayload =
            serde_json::from_value(json!({"from": 2, "to": 3, "basis": basis()})).unwrap();
        assert_eq!(p.validate(), Ok(()));
    }

    #[test]
    fn declaration_rules() {
        let sha = "a".repeat(64);
        let cases = [
            (json!({"status": "absent"}), Ok(())),
            (json!({"status": "valid", "tier": 3, "sha256": sha}), Ok(())),
            (json!({"status": "invalid"}), Ok(())),
            (json!({"status": "invalid", "sha256": sha}), Ok(())),
            (
                json!({"status": "valid", "sha256": sha}),
                Err(rule::DECLARATION_TIER),
            ),
            (
                json!({"status": "invalid", "tier": 1}),
                Err(rule::DECLARATION_TIER),
            ),
            (
                json!({"status": "valid", "tier": 3}),
                Err(rule::DECLARATION_SHA),
            ),
            (
                json!({"status": "too_large", "sha256": sha}),
                Err(rule::DECLARATION_SHA),
            ),
            (
                json!({"status": "not_read_untrusted", "sha256": sha}),
                Err(rule::DECLARATION_SHA),
            ),
        ];
        for (v, want) in cases {
            let d: DeclarationState = serde_json::from_value(v.clone()).unwrap();
            assert_eq!(d.validate(), want, "{v}");
        }
    }

    #[test]
    fn basis_limits() {
        let mut b: TierBasis = serde_json::from_value(basis()).unwrap();
        assert_eq!(b.validate(), Ok(()));
        b.evidence = vec![b.evidence[0].clone(); MAX_TIER_EVIDENCE + 1];
        assert_eq!(b.validate(), Err(rule::EVIDENCE_COUNT));
        b.evidence.truncate(MAX_TIER_EVIDENCE);
        assert_eq!(b.validate(), Ok(()));
        b.rules_version = String::new();
        assert_eq!(b.validate(), Err(rule::RULES_VERSION));
    }

    #[test]
    fn empty_payload_is_an_empty_object() {
        assert_eq!(serde_json::to_value(EmptyPayload {}).unwrap(), json!({}));
        assert!(serde_json::from_value::<EmptyPayload>(json!({})).is_ok());
    }
}
