//! Pure guards for ACP client fs requests (P4-6b): which workspace files AgentDock never reads
//! for an agent, and which paths it never writes for one. They run after [`WorkspaceScope`]
//! allowed the path.
//!
//! # Input
//!
//! `rel` is a path relative to the scope root, `/` or `\` separated, as `ClientFsService` derives
//! it from a [`ScopedPath`]. Anything else fails closed (both guards return `true`): an empty
//! path, an absolute or drive path, a `..` component (never resolved here), or a component that
//! is only dots and spaces.
//!
//! # Comparison
//!
//! The same on every platform; normalizing only ever refuses more:
//!
//! * Case is ignored.
//! * Each component is judged twice: as it is, and with an NTFS stream suffix (`name:stream`)
//!   and trailing dots and spaces removed (how Windows resolves it). A path is refused when
//!   either form is refused, so `.env.example.` (an ordinary name outside Windows) is not the
//!   `.env.example` exception, and `certs/a:b.pem` is still a key.
//! * A component shaped like a Windows 8.3 short name (`CLAUDE~1`, `ENV~1.LOC`) may name any
//!   protected or secret file and is refused; an ordinary name of that shape (`notes/ab~1.txt`)
//!   is a known false refusal.
//!
//! Protected configuration itself is P4-2's [`is_policy_file`], never re-listed here, so a shell
//! write and an ACP write are refused for the same paths.
//!
//! # What callers must add (P4-6b-2)
//!
//! * A link inside the workspace gives one file two relative forms. Call each guard with the
//!   lexical relative form of the agent's input **and** with the canonical relative form of the
//!   [`ScopedPath`]; refuse when either returns `true`.
//! * A hard link cannot be recognized from a path. Before returning a read, check the link count
//!   of the opened file and refuse more than one.
//!
//! [`WorkspaceScope`]: crate::path_scope::WorkspaceScope
//! [`ScopedPath`]: crate::path_scope::ScopedPath

use crate::classify::is_policy_file;

/// Directories whose whole tree changes what an agent runs (skills, plugins, hooks, MCP).
const AGENT_CONFIG_DIRS: &[&str] = &[".claude", ".gemini", ".codex", ".grok"];

/// Directories whose whole tree holds credentials.
const SECRET_DIRS: &[&str] = &[".ssh", ".aws", ".azure"];

/// Files that hold credentials wherever they are.
const SECRET_FILES: &[&str] = &[".npmrc", ".pypirc", ".netrc", ".git-credentials"];

/// `(directory, file)` pairs that hold credentials.
const SECRET_PAIRS: &[(&str, &str)] = &[(".docker", "config.json"), (".kube", "config")];

/// Files anywhere below a `.git` directory that may embed a token in a remote URL
/// (`.git/config`, `.git/modules/<sub>/config`, `.git/worktrees/<w>/config`).
const GIT_CONFIG_FILES: &[&str] = &["config", "config.worktree"];

/// True when AgentDock must not read `rel` for an agent: `.env` and `.env.*` except
/// `.env.example` / `.env.sample`, `*.pem`, `*.key`, `*.p12`, `*.pfx`, `id_rsa*`,
/// `id_ed25519*`, `id_ecdsa*`, anything under `.ssh`, `.aws`, `.azure` or `.config/gh`,
/// `.npmrc`, `.pypirc`, `.netrc`, `.git-credentials`, `config` / `config.worktree` below a
/// `.git` directory, `.docker/config.json` and `.kube/config`, at any depth.
pub fn is_secret_read(rel: &str) -> bool {
    let Some(forms) = forms(rel) else {
        return true;
    };
    forms.iter().any(|parts| secret_in(parts))
}

fn secret_in(parts: &[String]) -> bool {
    if parts.iter().any(|c| is_short_name(c)) {
        return true;
    }
    let (dirs, name) = match parts.split_last() {
        Some((name, dirs)) => (dirs, name.as_str()),
        None => return true,
    };
    let in_dir = dirs.iter().any(|c| SECRET_DIRS.contains(&c.as_str()));
    let gh = parts.windows(2).any(|w| w[0] == ".config" && w[1] == "gh");
    let pair = parts
        .windows(2)
        .any(|w| SECRET_PAIRS.contains(&(w[0].as_str(), w[1].as_str())));
    let git = dirs.iter().any(|c| c == ".git") && GIT_CONFIG_FILES.contains(&name);
    in_dir || gh || pair || git || is_secret_name(name)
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

/// True when AgentDock must not write `rel` for an agent: [`is_policy_file`] (P4-2's protected
/// configuration), anything under `.claude`, `.gemini`, `.codex` or `.grok` (at any depth),
/// `.gitmodules`, or a path equal to or under an entry of `agent_config` (workspace-relative
/// paths of the effective P3-9 trust rules, built-in instruction rules excluded by the caller).
/// An empty `agent_config` still protects all of the above.
pub fn is_protected_write(rel: &str, agent_config: &[String]) -> bool {
    let Some(own) = forms(rel) else {
        return true;
    };
    if is_policy_file(rel) {
        return true;
    }
    // A trust-rule path the guards cannot judge adds no protection (the fixed lists still apply).
    let rules: Vec<[Vec<String>; 2]> = agent_config.iter().filter_map(|e| forms(e)).collect();
    own.iter().any(|parts| {
        let short = parts.iter().any(|c| is_short_name(c));
        let config_dir = parts
            .iter()
            .any(|c| AGENT_CONFIG_DIRS.contains(&c.as_str()));
        let modules = parts.last().is_some_and(|c| c == ".gitmodules");
        let rule = rules
            .iter()
            .flatten()
            .any(|entry| !entry.is_empty() && parts.starts_with(entry));
        short || config_dir || modules || rule
    })
}

/// `[as it is, Windows-resolved]` components of `rel`, both lowercased; `None` when `rel` is not
/// a relative form the guards can judge (see the module docs). Empty and `.` components are
/// dropped (`a//b`, `./a`).
fn forms(rel: &str) -> Option<[Vec<String>; 2]> {
    let lower = rel.to_lowercase();
    let mut chars = lower.chars();
    let drive = chars.next().is_some_and(|c| c.is_ascii_alphabetic()) && chars.next() == Some(':');
    if lower.starts_with(['/', '\\']) || drive {
        return None;
    }
    let mut raw = Vec::new();
    let mut resolved = Vec::new();
    for c in lower.split(['/', '\\']) {
        if c.is_empty() || c == "." {
            continue;
        }
        let stripped = c
            .split(':')
            .next()
            .unwrap_or(c)
            .trim_end_matches(['.', ' ']);
        // `..`, `...` and ` ` strip to nothing: never resolved, refused.
        if stripped.is_empty() {
            return None;
        }
        raw.push(c.to_owned());
        resolved.push(stripped.to_owned());
    }
    (!raw.is_empty()).then_some([raw, resolved])
}

/// `BASE~N` or `BASE~N.EXT` with a 1–6 character base (which may itself contain `~`): the shape
/// of a Windows 8.3 short name, which can name any long name (`.claude` → `CLAUDE~1`).
fn is_short_name(c: &str) -> bool {
    let stem = c.split('.').next().unwrap_or(c);
    stem.rsplit_once('~').is_some_and(|(base, n)| {
        (1..=6).contains(&base.chars().count())
            && !n.is_empty()
            && n.bytes().all(|b| b.is_ascii_digit())
    })
}
