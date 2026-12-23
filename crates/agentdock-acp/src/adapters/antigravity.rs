//! Rules of the experimental Antigravity CLI adapter (`agy acp`, P3-12): which ids belong to
//! the built-in entry, how a program that is Antigravity is recognized, and the version limit.
//!
//! The rules cannot be avoided by another adapter id: a custom adapter that runs the program is
//! refused by file name when it is saved or started and by `agentInfo` after `initialize`.

use std::path::Path;

use serde_json::Value;

use super::version::{meets_minimum, parse_agent_version, AgentVersion};

const ID: &str = "antigravity";

/// 1.5.30 is the first release in which `agy acp` follows the allow / deny / ask rules of its
/// settings.json (docs/compatibility/acp-agents.md).
pub const ANTIGRAVITY_MIN_VERSION: AgentVersion = AgentVersion {
    major: 1,
    minor: 5,
    patch: 30,
    pre: false,
};

/// Version of the terms and risks the user confirms before the first use (P3-12 §1). Raise it
/// when their meaning changes: every earlier confirmation then stops counting.
// IPC: adapter_report.json `antigravity`.
pub const ANTIGRAVITY_TERMS_VERSION: u32 = 1;

/// `antigravity` or `antigravity-<digits>`: discovery and the settings screen number further
/// installs of one agent, so the whole family is the built-in entry and follows every rule.
pub fn is_antigravity_id(id: &str) -> bool {
    match id.strip_prefix(ID) {
        Some("") => true,
        Some(rest) => rest
            .strip_prefix('-')
            .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())),
        None => false,
    }
}

/// `agentInfo.name` (or `title`) of the Antigravity CLI; the real one is "Antigravity ACP
/// Server".
pub fn is_antigravity_agent_name(name: &str) -> bool {
    let name = name.trim().to_lowercase();
    name.contains("antigravity") || name == "agy"
}

/// The file name up to its first dot is `agy` or `antigravity` (the macOS / Linux binary of the
/// ACP Registry). Win32 ignores an NTFS stream (`:...`) and trailing dots and spaces, so they
/// are ignored here, and `\` separates on every platform so each of them tests the rule. The
/// registry's Windows binaries (`cli_windows_*.exe`) have no telling name: only
/// [`check_agent_info`] finds them.
pub(super) fn is_antigravity_program(path: &Path) -> bool {
    let Some(name) = path.file_name() else {
        return false;
    };
    let name = name.to_string_lossy();
    let name = name.rsplit('\\').next().unwrap_or_default();
    let stem = name.split([':', '.']).next().unwrap_or_default().trim();
    stem.eq_ignore_ascii_case("agy") || stem.eq_ignore_ascii_case(ID)
}

/// Why an agent that answered `initialize` must not get a session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentRefusal {
    /// The built-in entry runs a version below [`ANTIGRAVITY_MIN_VERSION`], or reported none
    /// that can be read.
    VersionUnsupported,
    /// The agent is Antigravity but the adapter id is not a built-in one.
    RequiresBuiltinEntry,
}

impl AgentRefusal {
    pub fn code(self) -> &'static str {
        match self {
            Self::VersionUnsupported => "agent_version_unsupported",
            Self::RequiresBuiltinEntry => "agent_requires_builtin_entry",
        }
    }

    /// For the failed session; holds agent text (the reported version), so redact it first.
    pub fn message(self, agent_info: Option<&Value>) -> String {
        match self {
            Self::VersionUnsupported => {
                let v = ANTIGRAVITY_MIN_VERSION;
                let reported = agent_info
                    .and_then(|i| i.get("version"))
                    .and_then(Value::as_str)
                    .unwrap_or("no version");
                format!(
                    "Antigravity CLI {}.{}.{} or later is needed; the agent reported {reported}",
                    v.major, v.minor, v.patch
                )
            }
            Self::RequiresBuiltinEntry => {
                "this program is the Antigravity CLI; it only runs as the adapter `antigravity`"
                    .to_owned()
            }
        }
    }
}

/// Call after `initialize` and before `session/new` with `InitializeInfo::agent_info`.
pub fn check_agent_info(adapter_id: &str, agent_info: Option<&Value>) -> Result<(), AgentRefusal> {
    let field = |name: &str| agent_info?.get(name)?.as_str();
    if !is_antigravity_id(adapter_id) {
        let named = [field("name"), field("title")];
        return if named.into_iter().flatten().any(is_antigravity_agent_name) {
            Err(AgentRefusal::RequiresBuiltinEntry)
        } else {
            Ok(())
        };
    }
    field("version")
        .and_then(parse_agent_version)
        .filter(|v| meets_minimum(v, &ANTIGRAVITY_MIN_VERSION))
        .map(|_| ())
        .ok_or(AgentRefusal::VersionUnsupported)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn antigravity_id_family() {
        for id in ["antigravity", "antigravity-2", "antigravity-10"] {
            assert!(is_antigravity_id(id), "{id}");
        }
        for id in [
            "antigravity-",
            "antigravity-x",
            "antigravity-2-3",
            "antigravity2",
            "my-antigravity",
            "my-agy",
            "agy",
            "",
        ] {
            assert!(!is_antigravity_id(id), "{id}");
        }
    }

    #[test]
    fn antigravity_agent_names() {
        for name in [
            "Antigravity ACP Server",
            "ANTIGRAVITY",
            " agy ",
            "Google Antigravity CLI",
        ] {
            assert!(is_antigravity_agent_name(name), "{name}");
        }
        for name in ["agyle", "gemini", "claude-agent-acp", ""] {
            assert!(!is_antigravity_agent_name(name), "{name}");
        }
    }

    #[test]
    fn agent_info_decides_by_id() {
        use AgentRefusal::{RequiresBuiltinEntry as Builtin, VersionUnsupported as Version};
        let info = |name: &str, version: &str| json!({"name": name, "version": version});
        let agy = "Antigravity ACP Server";
        for (id, value, want) in [
            ("antigravity", Some(info(agy, "1.5.30")), Ok(())),
            ("antigravity-2", Some(info(agy, "1.5.29")), Err(Version)),
            (
                "antigravity",
                Some(json!({"name": agy, "version": 2})),
                Err(Version),
            ),
            ("antigravity", Some(json!({"name": agy})), Err(Version)),
            ("antigravity", None, Err(Version)),
            ("claude", Some(info(agy, "1.6.2")), Err(Builtin)),
            (
                "claude",
                Some(json!({"name": "x", "title": "Antigravity"})),
                Err(Builtin),
            ),
            ("claude", Some(info("claude-agent-acp", "0.1.0")), Ok(())),
            ("claude", None, Ok(())),
        ] {
            assert_eq!(check_agent_info(id, value.as_ref()), want, "{id} {value:?}");
        }
    }
}
