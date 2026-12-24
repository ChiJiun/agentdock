//! Agent versions as reported in `agentInfo.version` (P3-12). Pure.

/// `MAJOR.MINOR.PATCH`; a build suffix (`+…`) is dropped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AgentVersion {
    pub major: u32,
    pub minor: u32,
    pub patch: u32,
    /// Has a pre-release suffix (`-…`).
    pub pre: bool,
}

/// `1.5.30`, `v1.5.30`, `1.5.31-beta.1`, `1.5.30+build`; anything else is `None`, so a caller
/// can refuse a version it cannot read.
pub fn parse_agent_version(raw: &str) -> Option<AgentVersion> {
    let text = raw.trim();
    let text = text.strip_prefix('v').unwrap_or(text);
    let (text, build) = split_suffix(text, '+')?;
    let (text, pre) = split_suffix(text, '-')?;
    if [build, pre].into_iter().flatten().any(|s| !is_suffix(s)) {
        return None;
    }
    let mut parts = text.split('.').map(number);
    let version = AgentVersion {
        major: parts.next()??,
        minor: parts.next()??,
        patch: parts.next()??,
        pre: pre.is_some(),
    };
    parts.next().is_none().then_some(version)
}

/// `text` split at the first `mark`; `None` when the mark is there with nothing after it.
fn split_suffix(text: &str, mark: char) -> Option<(&str, Option<&str>)> {
    match text.split_once(mark) {
        None => Some((text, None)),
        Some((_, "")) => None,
        Some((head, suffix)) => Some((head, Some(suffix))),
    }
}

fn is_suffix(suffix: &str) -> bool {
    suffix
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
}

/// Decimal digits only (`u32::from_str` alone would accept `+5`), no leading zero.
fn number(part: &str) -> Option<u32> {
    let digits = part.bytes().all(|b| b.is_ascii_digit());
    let leading_zero = part.len() > 1 && part.starts_with('0');
    (digits && !leading_zero).then(|| part.parse().ok())?
}

/// A pre-release of exactly `min` is below it. No `Ord` derive on [`AgentVersion`]: it would
/// rank a pre-release above its release.
pub fn meets_minimum(v: &AgentVersion, min: &AgentVersion) -> bool {
    let key = |v: &AgentVersion| (v.major, v.minor, v.patch);
    key(v) > key(min) || (key(v) == key(min) && !v.pre)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::super::antigravity::ANTIGRAVITY_MIN_VERSION;
    use super::*;

    #[test]
    fn version_parse_table() {
        let v = |major, minor, patch, pre| {
            Some(AgentVersion {
                major,
                minor,
                patch,
                pre,
            })
        };
        for (raw, want) in [
            ("1.5.30", v(1, 5, 30, false)),
            ("v1.5.30", v(1, 5, 30, false)),
            (" 1.6.2\n", v(1, 6, 2, false)),
            ("0.10.0", v(0, 10, 0, false)),
            ("1.5.30+build.7-x", v(1, 5, 30, false)),
            ("1.5.31-beta.1", v(1, 5, 31, true)),
            ("1.5.31-beta.1+7", v(1, 5, 31, true)),
            ("1.5", None),
            ("1.5.30.1", None),
            ("abc", None),
            ("", None),
            ("v", None),
            ("vv1.5.30", None),
            ("1..30", None),
            ("+1.5.30", None),
            ("1.5.+30", None),
            ("-1.5.30", None),
            ("1.05.30", None),
            ("1.5.30-", None),
            ("1.5.30+", None),
            ("1.5.30 (build 7)", None),
            ("1.5.30-rc 1", None),
            ("1.5.99999999999", None),
            ("１.５.３０", None),
        ] {
            assert_eq!(parse_agent_version(raw), want, "{raw:?}");
        }
    }

    #[test]
    fn minimum_is_1_5_30_and_excludes_its_pre_releases() {
        for (raw, want) in [
            ("1.5.24", false),
            ("1.5.29", false),
            ("1.5.30-rc.1", false),
            ("1.4.99", false),
            ("0.9.99", false),
            ("1.5.30", true),
            ("1.5.31-beta.1", true),
            ("1.6.0", true),
            ("2.0.0", true),
        ] {
            let version = parse_agent_version(raw).unwrap();
            assert_eq!(
                meets_minimum(&version, &ANTIGRAVITY_MIN_VERSION),
                want,
                "{raw}"
            );
        }
    }
}
