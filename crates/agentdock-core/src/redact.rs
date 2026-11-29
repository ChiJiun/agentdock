//! Redaction before write, and text length bounds (P2-7).
//!
//! Every externally sourced text must pass through [`Redactor`] before it is written to an event
//! or sent to a subscriber (`docs/contracts/events.md`, "Redaction"). All matching uses the
//! `regex` crate, which guarantees linear-time matching (no backtracking; ADR-0002 APR-3).
//!
//! Limits, to be repeated in any UI or doc that mentions this module:
//!
//! - Redaction is best-effort pattern matching, not perfect secret detection. Never claim that
//!   "all secrets were removed".
//! - [`Redactor::redact_text`] and [`Redactor::redact_json`] are single-chunk functions. A secret
//!   that straddles two streamed chunks is not seen by either call. Callers that coalesce a
//!   stream (P3-5) must keep at least 256 characters of the previous chunk's tail in the scanned
//!   window.
//! - Redacting already redacted text gives the same text (`redact(redact(x)) == redact(x)`).
//!   After a truncation the rules run again on the cut text until it no longer changes (at most
//!   [`MAX_STABILIZE_PASSES`] times), because the cut can leave a fragment that only matches once
//!   the truncation marker follows it.

use std::borrow::Cow;
use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::LazyLock;

use aho_corasick::AhoCorasick;
use regex::{Regex, RegexBuilder};

/// Version of the rule table below. Later versions may only get stricter.
pub const REDACTION_POLICY_VERSION: u32 = 1;
/// Maximum number of characters (not bytes) of one text field (`RedactedText.maxLength`).
pub const MAX_TEXT_CHARS: usize = 65_536;
/// Maximum JSON nesting depth that is walked; deeper subtrees are replaced (ADR-0002 X-2).
pub const MAX_JSON_DEPTH: usize = 128;
/// Known secrets shorter than this are ignored so common words are not redacted.
pub const MIN_KNOWN_SECRET_LEN: usize = 8;

/// Upper bound for the re-redaction passes that follow a truncation.
pub const MAX_STABILIZE_PASSES: usize = 8;

const TRUNCATED_MARKER: &str = "[REDACTED:truncated]";

/// A redaction rule that can appear in `redaction.applied_rules`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum RedactionRule {
    ApiKey,
    GithubToken,
    AuthHeader,
    PrivateKey,
    KnownSecret,
    HomePath,
    Truncated,
}

impl RedactionRule {
    /// Stable rule name used in `[REDACTED:<rule>]` and `applied_rules`.
    pub fn as_str(self) -> &'static str {
        match self {
            RedactionRule::ApiKey => "api_key",
            RedactionRule::GithubToken => "github_token",
            RedactionRule::AuthHeader => "auth_header",
            RedactionRule::PrivateKey => "private_key",
            RedactionRule::KnownSecret => "known_secret",
            RedactionRule::HomePath => "home_path",
            RedactionRule::Truncated => "truncated",
        }
    }
}

/// A redacted value plus the set of rules that fired.
#[derive(Debug, Clone, PartialEq)]
pub struct Redacted<T> {
    pub value: T,
    pub applied: BTreeSet<RedactionRule>,
}

/// Rule table version 1. Review this table first: it is the security-relevant part.
struct Patterns {
    /// `-----BEGIN ... PRIVATE KEY-----` through the matching END line, or to end of string.
    private_key: Regex,
    /// Header name is kept (group 1), the rest of the line is redacted (single-line values).
    auth_header: Regex,
    /// Same header names, value is an array (`[` through the next `]`, may span lines).
    auth_header_array: Regex,
    /// `Bearer <token>`; the word is kept (group 1).
    bearer: Regex,
    github_token: Regex,
    api_key: Regex,
}

// The patterns are compile-time constants and are exercised by the unit tests below, so a failure
// to compile them is a programming error caught in CI, not a runtime condition.
#[allow(clippy::expect_used)]
fn compile(pattern: &str) -> Regex {
    Regex::new(pattern).expect("static redaction pattern must compile")
}

const AUTH_PREFIX: &str = r#"(?im)(\b(?:http_)?(?:(?:proxy[-_])?authorization|(?:set[-_])?cookie)(?:(?:\\*["'])[ \t]*[:=,]|[ \t]*[:=])[ \t]*(?:\\*["'])?)"#;

static PATTERNS: LazyLock<Patterns> = LazyLock::new(|| Patterns {
    private_key: compile(
        r"(?s)-----BEGIN [A-Z ]*PRIVATE KEY(?: BLOCK)?-----.*?(?:-----END [A-Z ]*PRIVATE KEY(?: BLOCK)?-----|\z)",
    ),
    // Header name forms: `Authorization`, `Proxy-Authorization`, `Cookie`, `Set-Cookie` and the CGI
    // environment forms `HTTP_AUTHORIZATION`, `HTTP_PROXY_AUTHORIZATION`, `HTTP_COOKIE`.
    // Separator forms: `name: v`, `name=v`, and with a quoted name (plain or JSON-escaped `\"`)
    // `"name": v`, `'name': v`, `('name', v)`. An opening quote of the value is part of group 1.
    auth_header: compile(&format!(
        r#"{AUTH_PREFIX}(?:[^\r\n\[ \t\\"']|\+[^\r\n\[\\"']|\*["'][^\r\n\[])[^\r\n]*"#
    )),
    auth_header_array: compile(&format!(r"{AUTH_PREFIX}\[[^\]]*(?:\]|\z)")),
    bearer: compile(r"(?i)(\bBearer[ \t]+)[A-Za-z0-9._~+/=-]{8,}"),
    github_token: compile(r"gh[pousr]_[A-Za-z0-9]{36,}|github_pat_[A-Za-z0-9_]{22,}"),
    // `sk-ant-...` is covered by the `sk-` alternative because `-` is in its character class.
    api_key: compile(
        r"sk-[A-Za-z0-9_-]{20,}|AKIA[0-9A-Z]{16}|xox[abprs]-[A-Za-z0-9-]{10,}|AIza[0-9A-Za-z_-]{35}",
    ),
});

/// Scrubs secrets, home directories and over-long text from externally sourced text.
///
/// Every externally sourced text must pass through this before it is written to an event.
/// See the module documentation for the single-chunk limit and the "best effort" caveat.
pub struct Redactor {
    known_ac: Option<AhoCorasick>,
    /// Used only if the combined known-secret regex could not be built (fail closed).
    known_secrets: Vec<String>,
    /// Windows-form home directories (case-insensitive; the drive letter anchors the left side).
    home_win: Option<Regex>,
    /// Unix-form home directories (group `head` is the required left boundary).
    home_unix: Option<Regex>,
}

impl std::fmt::Debug for Redactor {
    // Never print the secrets this value holds.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Redactor")
            .field("known_secrets", &self.known_secrets.len())
            .field(
                "home_dirs",
                &(self.home_win.is_some() || self.home_unix.is_some()),
            )
            .finish()
    }
}

impl Redactor {
    /// `known_secrets`: values to scrub verbatim (values shorter than 8 characters are ignored to
    /// avoid redacting common words). `home_dirs`: e.g. `["C:\\Users\\alice", "/home/alice"]`;
    /// Windows-form paths match case-insensitively and accept `\` or `/` as separator.
    pub fn new(known_secrets: &[String], home_dirs: &[PathBuf]) -> Self {
        let mut secrets: Vec<String> = known_secrets
            .iter()
            .filter(|s| s.chars().count() >= MIN_KNOWN_SECRET_LEN)
            .cloned()
            .collect();
        secrets.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
        secrets.dedup();

        let known_ac = if secrets.is_empty() {
            None
        } else {
            AhoCorasick::new(&secrets).ok()
        };

        let (home_win, home_unix) = build_home_regexes(home_dirs);
        Self {
            known_ac,
            known_secrets: secrets,
            home_win,
            home_unix,
        }
    }

    /// Redacts one text field, then bounds it to [`MAX_TEXT_CHARS`] characters.
    ///
    /// Redaction runs on the full text before truncation, so a secret that crosses the cut point
    /// is removed instead of being left half visible.
    pub fn redact_text(&self, input: &str) -> Redacted<String> {
        let mut applied = BTreeSet::new();
        let text = self.apply_rules(input, &mut applied);
        let (mut out, cut) = bound_text_within(&text, MAX_TEXT_CHARS);
        if cut {
            applied.insert(RedactionRule::Truncated);
            // The cut can leave a fragment that only matches once the marker follows it (for
            // example `C:\Users\alice` followed by `9` in the input, then by `…` after the cut).
            // Run the rules again until the text is stable so that redact(redact(x)) == redact(x).
            for _ in 0..MAX_STABILIZE_PASSES {
                let mut extra = BTreeSet::new();
                let again = self.apply_rules(&out, &mut extra);
                if again == out {
                    break;
                }
                applied.extend(extra);
                let (next, cut_again) = bound_text_within(&again, MAX_TEXT_CHARS);
                if cut_again {
                    applied.insert(RedactionRule::Truncated);
                }
                out = next;
            }
        }
        Redacted {
            value: out,
            applied,
        }
    }

    /// All rules except the length bound.
    fn apply_rules(&self, input: &str, applied: &mut BTreeSet<RedactionRule>) -> String {
        let mut text = input.to_owned();
        let applied = &mut *applied;
        let p = &*PATTERNS;

        // Known secrets first, on the original text, so no other rule's marker can split one and
        // leave its tail visible.
        self.apply_known(&mut text, applied);
        // Multi-line private keys next so later rules do not see their body.
        apply(
            &p.private_key,
            &mut text,
            "[REDACTED:private_key]",
            RedactionRule::PrivateKey,
            applied,
        );
        apply(
            &p.auth_header_array,
            &mut text,
            "${1}[REDACTED:auth_header]",
            RedactionRule::AuthHeader,
            applied,
        );
        apply(
            &p.auth_header,
            &mut text,
            "${1}[REDACTED:auth_header]",
            RedactionRule::AuthHeader,
            applied,
        );
        apply(
            &p.bearer,
            &mut text,
            "${1}[REDACTED:auth_header]",
            RedactionRule::AuthHeader,
            applied,
        );
        apply(
            &p.github_token,
            &mut text,
            "[REDACTED:github_token]",
            RedactionRule::GithubToken,
            applied,
        );
        apply(
            &p.api_key,
            &mut text,
            "[REDACTED:api_key]",
            RedactionRule::ApiKey,
            applied,
        );
        if let Some(home) = &self.home_win {
            apply(
                home,
                &mut text,
                "~${tail}",
                RedactionRule::HomePath,
                applied,
            );
        }
        if let Some(home) = &self.home_unix {
            // The match consumes the character after the path, so two paths separated by one
            // character leave the second one unmatched in the first pass; a second pass gets it.
            for _ in 0..2 {
                apply(
                    home,
                    &mut text,
                    "${head}~${tail}",
                    RedactionRule::HomePath,
                    applied,
                );
            }
        }

        text
    }

    /// Walks every string value in a JSON tree (keys are left as-is) and redacts it. Subtrees
    /// nested deeper than [`MAX_JSON_DEPTH`] become the string `"[REDACTED:truncated]"`.
    pub fn redact_json(&self, value: &serde_json::Value) -> Redacted<serde_json::Value> {
        let mut applied = BTreeSet::new();
        let value = self.walk(value, 0, &mut applied);
        Redacted { value, applied }
    }

    fn walk(
        &self,
        value: &serde_json::Value,
        depth: usize,
        applied: &mut BTreeSet<RedactionRule>,
    ) -> serde_json::Value {
        use serde_json::Value;
        if depth > MAX_JSON_DEPTH {
            applied.insert(RedactionRule::Truncated);
            return Value::String(TRUNCATED_MARKER.to_owned());
        }
        match value {
            Value::String(s) => {
                let out = self.redact_text(s);
                applied.extend(out.applied);
                Value::String(out.value)
            }
            Value::Array(items) => Value::Array(
                items
                    .iter()
                    .map(|v| self.walk(v, depth + 1, applied))
                    .collect(),
            ),
            Value::Object(map) => Value::Object(
                map.iter()
                    .map(|(k, v)| {
                        let scalar = matches!(v, Value::Null | Value::Bool(_) | Value::Number(_));
                        if is_auth_header_name(k) && !scalar {
                            // Header-shaped object: the key says the whole value (string, array
                            // or object) is a credential.
                            applied.insert(RedactionRule::AuthHeader);
                            return (
                                k.clone(),
                                Value::String("[REDACTED:auth_header]".to_owned()),
                            );
                        }
                        (k.clone(), self.walk(v, depth + 1, applied))
                    })
                    .collect(),
            ),
            other => other.clone(),
        }
    }

    fn apply_known(&self, text: &mut String, applied: &mut BTreeSet<RedactionRule>) {
        const MARKER: &str = "[REDACTED:known_secret]";
        let Some(ac) = &self.known_ac else {
            // Fail closed: plain substring replacement if the automaton was not built.
            for secret in &self.known_secrets {
                if text.contains(secret.as_str()) {
                    *text = text.replace(secret.as_str(), MARKER);
                    applied.insert(RedactionRule::KnownSecret);
                }
            }
            return;
        };
        // Overlapping matches (secrets that share a prefix or suffix, or a secret that overlaps
        // itself) are merged into one span so that no tail of any of them stays visible.
        let mut spans: Vec<(usize, usize)> = ac
            .find_overlapping_iter(text.as_str())
            .map(|m| (m.start(), m.end()))
            .collect();
        if spans.is_empty() {
            return;
        }
        spans.sort_unstable();
        let mut out = String::with_capacity(text.len());
        let mut pos = 0;
        let mut iter = spans.into_iter();
        let mut cur = iter.next();
        while let Some((start, mut end)) = cur {
            cur = None;
            for (s2, e2) in iter.by_ref() {
                if s2 <= end {
                    end = end.max(e2);
                } else {
                    cur = Some((s2, e2));
                    break;
                }
            }
            out.push_str(text.get(pos..start).unwrap_or_default());
            out.push_str(MARKER);
            pos = end;
        }
        out.push_str(text.get(pos..).unwrap_or_default());
        *text = out;
        applied.insert(RedactionRule::KnownSecret);
    }
}

fn apply(
    re: &Regex,
    text: &mut String,
    replacement: &str,
    rule: RedactionRule,
    applied: &mut BTreeSet<RedactionRule>,
) {
    let replaced = match re.replace_all(text.as_str(), replacement) {
        Cow::Owned(s) => Some(s),
        Cow::Borrowed(_) => None,
    };
    if let Some(s) = replaced {
        if s != *text {
            *text = s;
            applied.insert(rule);
        }
    }
}

fn is_auth_header_name(key: &str) -> bool {
    let norm = key.trim().to_ascii_lowercase().replace('_', "-");
    let name = norm.strip_prefix("http-").unwrap_or(&norm);
    matches!(
        name,
        "authorization" | "proxy-authorization" | "cookie" | "set-cookie"
    )
}

/// Builds the (Windows-form, Unix-form) home directory regexes. A match must end at a path
/// separator, end of text or any other non-name character, so `/home/alice2` is not treated as
/// `/home/alice`. Unix paths also need a left boundary so `/mnt/home/alice` is left alone.
/// Windows separators match one or more `\` or `/`, which covers JSON-escaped `C:\\Users\\alice`.
/// From a Windows home `C:\Users\alice` the Git Bash form `/c/Users/alice` and the WSL form
/// `/mnt/c/Users/alice` are derived as well (case-insensitive). A `file://` prefix counts as a left
/// boundary, so `file:///home/alice/x` is generalized too.
fn build_home_regexes(home_dirs: &[PathBuf]) -> (Option<Regex>, Option<Regex>) {
    let mut win: Vec<String> = Vec::new();
    let mut unix: Vec<String> = Vec::new();
    for dir in home_dirs {
        let raw = dir.to_string_lossy();
        let trimmed = raw.trim_end_matches(['\\', '/']);
        if trimmed.is_empty() {
            continue;
        }
        let windows_form = trimmed.contains('\\') || trimmed.chars().nth(1) == Some(':');
        if windows_form {
            let body = trimmed
                .split(['\\', '/'])
                .map(regex::escape)
                .collect::<Vec<_>>()
                .join(r"[\\/]+");
            win.push(format!("(?i:{body})"));
            // Derived Unix-style forms of a drive-letter path.
            let mut chars = trimmed.chars();
            if let (Some(drive), Some(':')) = (chars.next(), chars.next()) {
                if drive.is_ascii_alphabetic() {
                    let rest = trimmed
                        .get(2..)
                        .unwrap_or_default()
                        .split(['\\', '/'])
                        .filter(|seg| !seg.is_empty())
                        .map(regex::escape)
                        .collect::<Vec<_>>()
                        .join("/+");
                    if !rest.is_empty() {
                        unix.push(format!("(?i:/mnt/{drive}/+{rest})"));
                        unix.push(format!("(?i:/{drive}/+{rest})"));
                    }
                }
            }
        } else {
            unix.push(regex::escape(trimmed));
        }
    }
    let build = |alts: &mut Vec<String>, head: &str| {
        if alts.is_empty() {
            return None;
        }
        alts.sort();
        alts.dedup();
        let pattern = format!("{head}(?:{})(?P<tail>$|[^A-Za-z0-9_-])", alts.join("|"));
        RegexBuilder::new(&pattern)
            .size_limit(64 << 20)
            .build()
            .ok()
    };
    (
        build(&mut win, ""),
        build(&mut unix, r"(?P<head>^|file://|[^A-Za-z0-9_./~-])"),
    )
}

/// Like [`bound_text`], but the whole result including the marker stays within `max_chars`
/// (the contract's `RedactedText.maxLength` covers the marker too).
fn bound_text_within(input: &str, max_chars: usize) -> (String, bool) {
    let total = input.chars().count();
    if total <= max_chars {
        return (input.to_owned(), false);
    }
    // `digits(total)` is an upper bound for the digits of the removed count.
    let marker_len = "…[truncated  chars]".chars().count() + total.to_string().len();
    bound_text(input, max_chars.saturating_sub(marker_len))
}

/// Truncates to `max_chars` characters (not bytes) and appends `…[truncated N chars]`, where N is
/// the number of characters removed. Returns the text and whether it was cut.
pub fn bound_text(input: &str, max_chars: usize) -> (String, bool) {
    match input.char_indices().nth(max_chars) {
        None => (input.to_owned(), false),
        Some((byte, _)) => {
            let kept = input.get(..byte).unwrap_or_default();
            let removed = input.get(byte..).unwrap_or_default().chars().count();
            (format!("{kept}…[truncated {removed} chars]"), true)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn static_patterns_compile() {
        let _ = Redactor::new(&[], &[]).redact_text("");
    }

    #[test]
    fn rule_names_are_stable() {
        assert_eq!(RedactionRule::ApiKey.as_str(), "api_key");
        assert_eq!(RedactionRule::GithubToken.as_str(), "github_token");
        assert_eq!(RedactionRule::AuthHeader.as_str(), "auth_header");
        assert_eq!(RedactionRule::PrivateKey.as_str(), "private_key");
        assert_eq!(RedactionRule::KnownSecret.as_str(), "known_secret");
        assert_eq!(RedactionRule::HomePath.as_str(), "home_path");
        assert_eq!(RedactionRule::Truncated.as_str(), "truncated");
    }

    #[test]
    fn bound_text_keeps_short_text_and_splits_on_char_boundary() {
        assert_eq!(bound_text("abc", 3), ("abc".to_owned(), false));
        let (s, cut) = bound_text("測試abc", 1);
        assert!(cut);
        assert_eq!(s, "測…[truncated 4 chars]");
    }

    #[test]
    fn debug_does_not_leak_secrets() {
        let r = Redactor::new(&["sk-test-FAKE-0123456789".into()], &[]);
        assert!(!format!("{r:?}").contains("FAKE"));
    }
}
