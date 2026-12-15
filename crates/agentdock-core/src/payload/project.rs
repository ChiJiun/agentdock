//! `project.*` payloads (P2-9a): the project registry and the user-only policy tier.

use serde::{Deserialize, Serialize};

use super::PayloadRules;
use crate::ids::Sha256Hex;

pub mod rule {
    pub const REGISTERED_NAME: &str = "project.registered: name holds 1 to 200 characters";
    pub const REGISTERED_PATH: &str = "project.registered: local_path holds 1 to 4096 characters";
    pub const REGISTERED_ENVIRONMENT: &str = "project.registered: environment_id is local, wsl:<1 to 64 of A-Z a-z 0-9 . _ -> or remote:<a-z 0-9, then up to 47 of a-z 0-9 ->";
    pub const REGISTERED_REMOTE: &str =
        "project.registered: remote_origin holds at most 2048 characters and no userinfo";
    pub const REGISTERED_BRANCH: &str =
        "project.registered: default_branch holds at most 256 characters";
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
        if !environment_id_ok(&self.environment_id) {
            return Err(rule::REGISTERED_ENVIRONMENT);
        }
        if let Some(remote) = &self.remote_origin {
            if !chars_within(remote, 0, 2048) || has_userinfo(remote) {
                return Err(rule::REGISTERED_REMOTE);
            }
        }
        if let Some(branch) = &self.default_branch {
            if !chars_within(branch, 0, 256) {
                return Err(rule::REGISTERED_BRANCH);
            }
        }
        if self.policy_tier.is_some() != self.tier_basis.is_some() {
            return Err(rule::REGISTERED_TIER_BASIS);
        }
        self.tier_basis.as_ref().map_or(Ok(()), TierBasis::validate)
    }
}

/// Schema pattern `^(local|wsl:[A-Za-z0-9._-]{1,64}|remote:[a-z0-9][a-z0-9-]{0,47})$`.
fn environment_id_ok(id: &str) -> bool {
    if id == "local" {
        return true;
    }
    if let Some(distro) = id.strip_prefix("wsl:") {
        return (1..=64).contains(&distro.len())
            && distro
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'));
    }
    if let Some(host) = id.strip_prefix("remote:") {
        let lower_or_digit = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit();
        return (1..=48).contains(&host.len())
            && host.bytes().next().is_some_and(lower_or_digit)
            && host.bytes().all(|b| lower_or_digit(b) || b == b'-');
    }
    false
}

/// Schema `not` pattern `://[^/@]*@`: some `://` is followed by `@` before any `/`.
fn has_userinfo(url: &str) -> bool {
    url.match_indices("://").any(|(i, sep)| {
        url[i + sep.len()..]
            .chars()
            .find(|c| matches!(c, '/' | '@'))
            == Some('@')
    })
}

/// `git remote get-url` output (the user's `insteadOf` already applied) as a remote safe to
/// record, or `None`. An allow-list, never a best-effort strip, because the event log cannot be
/// edited afterwards:
/// * `<scheme>://[<user>@]<host>[:<port>]/<path>` with scheme `https`, `http`, `ssh` or `git`
///   (lower case), nothing between `://` and the host and a non-empty path without `@`;
/// * scp form `[<user>@]<host>:<path>`: a host of two or more characters and a non-empty path
///   without `@` that does not start with `:`. That refuses git's remote-helper form
///   `<helper>::<address>` (`^[A-Za-z][A-Za-z0-9+.-]*::`), whose "host" is a helper name and whose
///   address may hold a secret, and anything that reads as one once the user is dropped.
///
/// The whole string is printable ASCII without `\`, `?`, `#`, `[`, `]` or spaces; `host` is
/// letters, digits, `.`, `-` and `_` (no IPv6 literal); at most one `@` comes before the host. The
/// user part is dropped, so the result names the host git and curl connect to and has no
/// userinfo. The result must not carry a [`CREDENTIAL_MARKERS`] entry (ASCII case ignored): the
/// redactor is not trusted to recognise every token shape left in a host or path.
pub fn recordable_remote(url: &str) -> Option<String> {
    let out = remote_shape(url)?;
    let lower = out.to_ascii_lowercase();
    (!CREDENTIAL_MARKERS.iter().any(|m| lower.contains(m))).then_some(out)
}

fn remote_shape(url: &str) -> Option<String> {
    if url.is_empty()
        || !url.bytes().all(|b| b.is_ascii_graphic())
        || url.contains(['\\', '?', '#', '[', ']'])
    {
        return None;
    }
    if let Some((scheme, rest)) = url.split_once("://") {
        if !matches!(scheme, "https" | "http" | "ssh" | "git") {
            return None;
        }
        let (authority, path) = rest.split_once('/')?;
        let hostport = without_user(authority)?;
        let (host, port) = match hostport.split_once(':') {
            Some((host, port)) => (host, Some(port)),
            None => (hostport, None),
        };
        let port_ok = |p: &str| (1..=5).contains(&p.len()) && p.bytes().all(|b| b.is_ascii_digit());
        return (!path.is_empty()
            && !path.contains('@')
            && host_ok(host)
            && port.is_none_or(port_ok))
        .then(|| format!("{scheme}://{hostport}/{path}"));
    }
    let (user_host, path) = url.split_once(':')?;
    if user_host.contains('/') {
        return None;
    }
    let host = without_user(user_host)?;
    // `C:path` is a drive-relative path to git on Windows, not a host; a one-letter host would
    // read as one once the user is dropped.
    let drive = host.len() == 1;
    let helper_like = path.starts_with(':');
    (host_ok(host) && !drive && !helper_like && !path.is_empty() && !path.contains('@'))
        .then(|| format!("{host}:{path}"))
}

/// Text that marks a token, or a user name that stands for one, in a remote URL.
pub const CREDENTIAL_MARKERS: &[&str] = &[
    "x-access-token",
    "x-token-auth",
    "oauth2",
    "gitlab-ci-token",
    "private-token",
    "private_token",
    "access-token",
    "access_token",
    "ghp_",
    "gho_",
    "ghu_",
    "ghs_",
    "ghr_",
    "github_pat_",
    "glpat-",
];

/// `[<user>@]<host...>` without the user; `None` for an empty user. A second `@` stays in the
/// host, which [`host_ok`] refuses.
fn without_user(authority: &str) -> Option<&str> {
    match authority.split_once('@') {
        None => Some(authority),
        Some((user, host)) if !user.is_empty() => Some(host),
        Some(_) => None,
    }
}

fn host_ok(host: &str) -> bool {
    !host.is_empty()
        && !host.starts_with(['-', '.'])
        && host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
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
    fn recordable_remote_examples() {
        for (url, want) in [
            (
                "https://u:p@example.invalid/o/r.git",
                Some("https://example.invalid/o/r.git"),
            ),
            (
                "http://h.example:8080/o/r.git",
                Some("http://h.example:8080/o/r.git"),
            ),
            ("ssh://git@h.example:22/o/r", Some("ssh://h.example:22/o/r")),
            ("git://h.example/o/r.git", Some("git://h.example/o/r.git")),
            ("https://h/o@r", None),
            ("https://h.example/oauth2:tok/o", None),
            ("https://h.example/x-access-token/o/r.git", None),
            ("https://h.example/X-Access-Token/o", None),
            ("https://h.example/glpat-abc/o", None),
            (
                "https://x-access-token:ghp_abc@github.com/o/r.git",
                Some("https://github.com/o/r.git"),
            ),
            ("https://h.example/o/GHP_abc", None),
            ("ssh://h.example/o:r", Some("ssh://h.example/o:r")),
            (
                "https://h.example/o/tokenizers.git",
                Some("https://h.example/o/tokenizers.git"),
            ),
            ("git@github.com:o/r.git", Some("github.com:o/r.git")),
            ("github.com:o/r.git", Some("github.com:o/r.git")),
            ("h.example:/srv/r.git", Some("h.example:/srv/r.git")),
            ("https:///someone:secret@h.example/o/r.git", None),
            ("https:////u:p@h/x", None),
            ("https://a@b@c/x", None),
            ("https://@h/x", None),
            ("https://evil\\@github.com/o", None),
            ("https://h.example/o/r.git?private_token=abc", None),
            ("https://example.invalid?tok@en/o/r.git", None),
            ("https://evil.example#@github.com/v/r.git", None),
            ("https://h.example/o/r.git#frag", None),
            ("https://[::1]/o/r.git", None),
            ("ssh://git@[2001:db8::1]:22/o/r", None),
            ("[::1]:o/r.git", None),
            ("HTTPS://u:p@h.example/o", None),
            ("Https://h.example/o", None),
            ("file:///c/repo", None),
            ("ftp://h.example/o", None),
            ("x::https://a@b/c", None),
            ("https://h.example", None),
            ("https://h.example/", None),
            ("https://h.example:/o", None),
            ("https://h.example:x/o", None),
            ("https://-oProxy/o", None),
            ("https://h ex/o", None),
            ("https://h.example/o\tr", None),
            ("https://hé.example/o", None),
            ("C:repo", None),
            ("./repo", None),
            ("/srv/repo.git", None),
            ("a@b@h:o/r", None),
            ("git@h:o/r", None),
            ("h:o@r", None),
            ("h.example:o/r:x", Some("h.example:o/r:x")),
            ("h.example:x-access-token/o", None),
            ("mytok::SECRET/o", None),
            ("fd::3", None),
            ("hg::/p", None),
            ("a.b::x", None),
            ("h_1::x", None),
            ("git@a.b::x", None),
            ("us:secret@github.com:o/r", None),
            ("hh:o@r", None),
            ("hh:o/r", Some("hh:o/r")),
            ("[git@github.com:22]:o/r", None),
            ("https://h.example/r/https://u:p@h/o", None),
            ("", None),
        ] {
            assert_eq!(recordable_remote(url).as_deref(), want, "{url}");
        }
    }

    /// The host curl and git connect to: scheme-relative slashes skipped, the authority ends at
    /// `/`, `?` or `#`, the userinfo ends at the first `@`, the port starts at the last `:`.
    /// scp form: the host is what lies between the first `@` and the first `:`.
    fn curl_host(url: &str) -> String {
        if let Some((_, rest)) = url.split_once("://") {
            let rest = rest.trim_start_matches('/');
            let authority = &rest[..rest.find(['/', '?', '#']).unwrap_or(rest.len())];
            let hostport = authority.split_once('@').map_or(authority, |(_, h)| h);
            hostport
                .rsplit_once(':')
                .map_or(hostport, |(h, _)| h)
                .to_owned()
        } else {
            let before = url.split_once(':').map_or(url, |(h, _)| h);
            before.split_once('@').map_or(before, |(_, h)| h).to_owned()
        }
    }

    /// Remote-shaped strings: scheme, userinfo, host, port, separator and path, each mostly
    /// well-formed and sometimes with characters out of place, so that about a fifth of them are
    /// recorded and the rest probe the refusals.
    fn remote_like() -> impl proptest::strategy::Strategy<Value = String> {
        use proptest::collection::vec;
        use proptest::prop_oneof;
        use proptest::sample::select;
        use proptest::strategy::Strategy;
        let text = |chars: Vec<char>, len: std::ops::Range<usize>| {
            vec(select(chars), len).prop_map(|v| v.into_iter().collect::<String>())
        };
        let noisy = || {
            text(
                vec![
                    'a', '.', '-', '1', ':', '/', '@', '?', '#', '\\', ' ', '[', ']',
                ],
                0..6,
            )
        };
        let fixed = |options: Vec<&'static str>| select(options).prop_map(str::to_owned);
        (
            prop_oneof![
                6 => fixed(vec!["https://", "http://", "ssh://", "git://", ""]),
                1 => fixed(vec!["https:///", "HTTPS://", "file://", "ftp://"]),
            ],
            prop_oneof![
                6 => fixed(vec!["", "", "git@", "u:p@"]),
                1 => fixed(vec!["@", "a@b@"]),
                1 => noisy(),
            ],
            prop_oneof![
                6 => text(vec!['a', 'b', '.', '-', '1'], 0..7).prop_map(|h| format!("h{h}")),
                1 => noisy(),
            ],
            prop_oneof![
                6 => fixed(vec!["", "", ":22"]),
                1 => fixed(vec![":", ":x", ":123456"]),
            ],
            prop_oneof![
                6 => fixed(vec!["/", ":"]),
                1 => fixed(vec!["?", "#", ""]),
            ],
            prop_oneof![
                6 => text(vec!['o', 'r', '/', '.', '-'], 1..8),
                1 => text(vec!['o', '@', ':'], 1..4),
                1 => noisy(),
            ],
        )
            .prop_map(|(scheme, user, host, port, sep, path)| {
                format!("{scheme}{user}{host}{port}{sep}{path}")
            })
    }

    #[test]
    fn recorded_remote_keeps_the_curl_host_and_no_userinfo() {
        use proptest::test_runner::{Config, RngAlgorithm, TestCaseError, TestRng, TestRunner};
        let cases = 2048;
        let recorded = std::cell::Cell::new(0u32);
        let mut runner = TestRunner::new_with_rng(
            Config::with_cases(cases),
            TestRng::deterministic_rng(RngAlgorithm::ChaCha),
        );
        runner
            .run(&remote_like(), |url| {
                let Some(out) = recordable_remote(&url) else {
                    return Ok(());
                };
                recorded.set(recorded.get() + 1);
                let fail =
                    |what: &str| Err(TestCaseError::fail(format!("{what}: {url:?} -> {out:?}")));
                if curl_host(&out) != curl_host(&url) {
                    return fail("host");
                }
                if out.contains(['?', '#', '\\']) || has_userinfo(&out) {
                    return fail("query, fragment, backslash or userinfo");
                }
                let authority = out.split_once("://").map_or(out.as_str(), |(_, r)| r);
                if authority[..authority.find(['/', ':']).unwrap_or(authority.len())].contains('@')
                {
                    return fail("user before the host");
                }
                if recordable_remote(&out).as_ref() != Some(&out) {
                    return fail("not a fixed point");
                }
                Ok(())
            })
            .unwrap();
        // Not vacuous: enough generated remotes are recorded for the checks above to bite. The
        // seed is fixed, so the count is the same on every run: about a fifth of the cases, and the
        // threshold is about half of that.
        assert!(
            recorded.get() >= cases / 10,
            "only {} recorded",
            recorded.get()
        );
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
    fn registered_environment_remote_and_branch_follow_the_schema() {
        let check = |key: &str, value: serde_json::Value| {
            let mut v = json!({"name": "a", "local_path": "C:\\src\\a", "environment_id": "local"});
            v[key] = value;
            serde_json::from_value::<ProjectRegisteredPayload>(v)
                .unwrap()
                .validate()
        };
        // environment_id: ^(local|wsl:[A-Za-z0-9._-]{1,64}|remote:[a-z0-9][a-z0-9-]{0,47})$
        let wsl_max = format!("wsl:{}", "a".repeat(64));
        let remote_max = format!("remote:a{}", "-".repeat(47));
        for ok in [
            "local",
            "wsl:Ubuntu-22.04",
            "wsl:a_b",
            wsl_max.as_str(),
            "remote:a",
            remote_max.as_str(),
        ] {
            assert_eq!(check("environment_id", json!(ok)), Ok(()), "{ok}");
        }
        let wsl_long = format!("wsl:{}", "a".repeat(65));
        let remote_long = format!("remote:a{}", "-".repeat(48));
        for bad in [
            "",
            "Local",
            "local ",
            "wsl:",
            "wsl:a b",
            "wsl:ä",
            wsl_long.as_str(),
            "remote:",
            "remote:-a",
            "remote:A",
            "remote:a_b",
            remote_long.as_str(),
            "ssh:a",
        ] {
            assert_eq!(
                check("environment_id", json!(bad)),
                Err(rule::REGISTERED_ENVIRONMENT),
                "{bad}"
            );
        }
        // remote_origin: at most 2048 characters and no userinfo (schema `not` pattern `://[^/@]*@`).
        for ok in [
            "https://github.com/acme/widget.git".to_owned(),
            "git@github.com:acme/widget.git".to_owned(),
            "https://github.com/acme/w@x.git".to_owned(),
            format!("https://h/{}", "é".repeat(2038)),
        ] {
            assert_eq!(check("remote_origin", json!(ok)), Ok(()), "{ok}");
        }
        for bad in [
            "https://user:token@github.com/acme/widget.git".to_owned(),
            "https://token@github.com/acme/widget.git".to_owned(),
            "ssh://git@github.com/acme/widget.git".to_owned(),
            "x https://h/a then https://u@h/b".to_owned(),
            format!("https://h/{}", "é".repeat(2039)),
        ] {
            assert_eq!(
                check("remote_origin", json!(bad)),
                Err(rule::REGISTERED_REMOTE),
                "{bad}"
            );
        }
        // default_branch: at most 256 characters.
        assert_eq!(check("default_branch", json!("é".repeat(256))), Ok(()));
        assert_eq!(
            check("default_branch", json!("é".repeat(257))),
            Err(rule::REGISTERED_BRANCH)
        );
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
