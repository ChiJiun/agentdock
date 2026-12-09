//! Pure guards for ACP client fs requests (P4-6b): which workspace files AgentDock never reads
//! for an agent, and which paths it never writes for one. They run after [`WorkspaceScope`]
//! allowed the path, on its workspace-relative form.
//!
//! Comparison is the same on every platform and fails closed: case-insensitive, `/` or `\`,
//! trailing dots and spaces and an NTFS stream suffix (`name:stream`) ignored, and a component
//! shaped like a Windows 8.3 short name (`CLAUDE~1`, `ENV~1.LOC`) is treated as possibly naming
//! a protected or secret file. Protected configuration itself is P4-2's [`is_policy_file`],
//! never re-listed here, so a shell write and an ACP write are refused for the same paths.
//!
//! [`WorkspaceScope`]: crate::path_scope::WorkspaceScope

use crate::classify::is_policy_file;

/// Directories whose whole tree changes what an agent runs (skills, plugins, hooks, MCP).
const AGENT_CONFIG_DIRS: &[&str] = &[".claude", ".gemini", ".codex", ".grok"];

/// Directories whose whole tree holds credentials.
const SECRET_DIRS: &[&str] = &[".ssh", ".aws", ".azure"];

/// Files that hold credentials wherever they are.
const SECRET_FILES: &[&str] = &[".npmrc", ".pypirc", ".netrc", ".git-credentials"];

/// `(directory, file)` pairs that hold credentials (`.git/config`: remote URLs may embed a
/// token).
const SECRET_PAIRS: &[(&str, &str)] = &[
    (".git", "config"),
    (".docker", "config.json"),
    (".kube", "config"),
];

/// True when AgentDock must not read `rel` (workspace-relative) for an agent: `.env` and
/// `.env.*` except `.env.example` / `.env.sample`, `*.pem`, `*.key`, `*.p12`, `*.pfx`,
/// `id_rsa*`, `id_ed25519*`, `id_ecdsa*`, anything under `.ssh`, `.aws`, `.azure` or
/// `.config/gh`, `.npmrc`, `.pypirc`, `.netrc`, `.git-credentials`, `.git/config`,
/// `.docker/config.json` and `.kube/config`, at any depth.
pub fn is_secret_read(rel: &str) -> bool {
    let parts = parts(rel);
    if parts.iter().any(|c| is_short_name(c)) {
        return true;
    }
    let in_dir = parts[..parts.len().saturating_sub(1)]
        .iter()
        .any(|c| SECRET_DIRS.contains(&c.as_str()));
    let gh = parts.windows(2).any(|w| w[0] == ".config" && w[1] == "gh");
    let pair = parts
        .windows(2)
        .any(|w| SECRET_PAIRS.contains(&(w[0].as_str(), w[1].as_str())));
    in_dir || gh || pair || parts.last().is_some_and(|name| is_secret_name(name))
}

fn is_secret_name(name: &str) -> bool {
    let env = name == ".env"
        || (name.starts_with(".env.") && name != ".env.example" && name != ".env.sample");
    let key = [".pem", ".key", ".p12", ".pfx"]
        .iter()
        .any(|ext| name.ends_with(ext));
    let ssh = ["id_rsa", "id_ed25519", "id_ecdsa"]
        .iter()
        .any(|p| name.starts_with(p));
    env || key || ssh || SECRET_FILES.contains(&name)
}

/// True when AgentDock must not write `rel` (workspace-relative) for an agent:
/// [`is_policy_file`] (P4-2's protected configuration), anything under `.claude`, `.gemini`,
/// `.codex` or `.grok` (at any depth), `.gitmodules`, or a path equal to or under an entry of
/// `agent_config` (workspace-relative paths of the effective P3-9 trust rules, built-in
/// instruction rules excluded by the caller). An empty `agent_config` still protects all of
/// the above.
pub fn is_protected_write(rel: &str, agent_config: &[String]) -> bool {
    let parts = parts(rel);
    if is_policy_file(rel) || parts.iter().any(|c| is_short_name(c)) {
        return true;
    }
    let config_dir = parts
        .iter()
        .any(|c| AGENT_CONFIG_DIRS.contains(&c.as_str()));
    let modules = parts.last().is_some_and(|c| c == ".gitmodules");
    let rule = agent_config.iter().any(|entry| {
        let entry = self::parts(entry);
        !entry.is_empty() && parts.starts_with(&entry)
    });
    config_dir || modules || rule
}

/// Lowercased components; an NTFS stream suffix, trailing dots and spaces and empty or `.`
/// components dropped (Windows resolves `a/./b`, `name.`, `name ` and `name::$DATA` to the
/// same file).
fn parts(rel: &str) -> Vec<String> {
    rel.to_lowercase()
        .split(['/', '\\'])
        .map(|c| c.split(':').next().unwrap_or(c))
        .map(|c| c.trim_end_matches(['.', ' ']))
        .filter(|c| !c.is_empty())
        .map(str::to_owned)
        .collect()
}

/// `BASE~N` or `BASE~N.EXT` with a 1–6 character base: the shape of a Windows 8.3 short name,
/// which can name any long name (`.claude` → `CLAUDE~1`).
fn is_short_name(c: &str) -> bool {
    let stem = c.split('.').next().unwrap_or(c);
    stem.split_once('~').is_some_and(|(base, n)| {
        (1..=6).contains(&base.chars().count())
            && !n.is_empty()
            && n.bytes().all(|b| b.is_ascii_digit())
    })
}
