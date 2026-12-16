//! Pure guards for ACP client fs requests (P4-6b): which workspace files AgentDock never reads
//! for an agent, and which paths it never writes for one. They run after [`WorkspaceScope`]
//! allowed the path.
//!
//! # Input
//!
//! `rel` is a path relative to the scope root, `/` separated (`\` too on Windows), as
//! `ClientFsService` derives it. Anything else fails closed (both guards return `true`): an empty
//! path, a path starting with a separator, or a `..` component (never resolved here). Empty and
//! `.` components are skipped.
//!
//! # Comparison
//!
//! Two layers, the same on every platform:
//!
//! 1. **Suspicious names are refused.** A component that contains `\` (only possible outside
//!    Windows, where it is a name character), contains `:`, ends with `.` or a space, contains an
//!    ASCII control character, or has the shape of a Windows 8.3 short name (`CLAUDE~1`,
//!    `ENV~1.LOC`) makes both guards return `true`. Such names mean a different file on another
//!    platform (an NTFS stream, a trimmed name, a short name, a separator), and are rare in an
//!    agent's file work: refusing them is a false refusal at worst, never a miss. An ordinary
//!    name of that shape (`notes/ab~1.txt`) is a known false refusal.
//! 2. **One normal form.** Every other component is compared after full case folding
//!    (`to_uppercase().to_lowercase()`, so `ſ`, `K` (Kelvin) and `ı` fold like `s`, `k`, `i`).
//!
//! **Folding only ever makes a rule match more.** A name that matches a rule after folding is
//! refused, because on a case-insensitive file system it is the same file. An exemption from a
//! rule (`.env.example` and `.env.sample` from `.env.*`, the only one) is the opposite direction:
//! it holds for the component exactly as written, never for a folded spelling, because on a
//! case-sensitive file system `.env.EXAMPLE` is another file that matches `.env.*`. On Windows,
//! `.ENV.Example` naming the exempt file is a known false refusal. Any new exemption must compare
//! as written too.
//!
//! Protected configuration itself is P4-2's [`is_policy_file`], never re-listed here, so a shell
//! write and an ACP write are refused for the same paths.
//!
//! # What callers must add (P4-6b-2)
//!
//! A path cannot show every way a file is reached. A caller of these guards must also:
//!
//! 1. **Judge both relative forms.** Call each guard with the canonical relative form of the
//!    [`ScopedPath`] and with the lexical relative form of the agent's input: the components of
//!    P4-1's [`lexical_check`] minus the components of the root the input names as written (the
//!    session cwd as configured, or its canonical form). Refuse when either returns `true`, and
//!    refuse when either form cannot be derived (no root prefix, not UTF-8).
//! 2. **Read through the handle.** After opening the [`ScopedPath`] for a read: refuse when the
//!    handle's link count is above one (another hard link may name the file as a secret); check
//!    the agent's input again, which must still resolve to the same [`ScopedPath`]; open that
//!    path a second time and refuse unless both handles are the same file (volume serial and file
//!    index on Windows, device and inode on Unix); read from the first handle. A link swapped in
//!    before the first open and left in place is seen by the second check; one undone before the
//!    second open is seen by the identity comparison. Known gap: a swap undone before the second
//!    check and made again before the second open passes. Judging the handle's own final path
//!    (`GetFinalPathNameByHandleW`, `/proc/self/fd`, `F_GETPATH`) closes it, and is not done.
//! 3. **Write by replacing.** Write an existing file through a temp file and a rename, never by
//!    opening it in place (in place, a hard link would carry the change to another name); refuse
//!    when the existing target has more than one link.
//! 4. **Protect the targets of linked protected locations.** A write through a protected name
//!    (`.claude/x`) is refused by the name; a write to where that name leads (`.claude ->
//!    tools/cfg`, then `tools/cfg/x`) is not, so: for each protected location at the workspace
//!    root (`.claude`, `.gemini`, `.codex`, `.grok`, `.git`, `.github`, `.gitmodules`) and each
//!    trust-rule path, when it exists, resolve it through the scope; when the result differs from
//!    the location as named (the location is, or goes through, a symlink or junction), refuse a
//!    write whose canonical target is at or below the result. Known gaps: links deeper in the tree
//!    (`pkg/.claude -> x`), and the other root-level names of [`is_policy_file`] (`.vscode`,
//!    `.cargo`).
//!
//! [`WorkspaceScope`]: crate::path_scope::WorkspaceScope
//! [`ScopedPath`]: crate::path_scope::ScopedPath
//! [`lexical_check`]: crate::path_scope::lexical::lexical_check

use crate::classify::is_policy_file;

/// Directories whose whole tree changes what an agent runs (skills, plugins, hooks, MCP).
const AGENT_CONFIG_DIRS: &[&str] = &[".claude", ".gemini", ".codex", ".grok"];

/// Directories whose whole tree holds credentials.
const SECRET_DIRS: &[&str] = &[".ssh", ".aws", ".azure"];

/// Files that hold credentials wherever they are.
const SECRET_FILES: &[&str] = &[".npmrc", ".pypirc", ".netrc", ".git-credentials"];

/// `(directory, file)` pairs that hold credentials.
const SECRET_PAIRS: &[(&str, &str)] = &[(".docker", "config.json"), (".kube", "config")];

/// Files anywhere below a Git directory (`.git`, or a bare repository `name.git`) that may embed a
/// token in a remote URL (`.git/config`, `.git/modules/<sub>/config`, `.git/worktrees/<w>/config`,
/// and their lock files while Git rewrites them).
const GIT_CONFIG_FILES: &[&str] = &[
    "config",
    "config.worktree",
    "config.lock",
    "config.worktree.lock",
];

/// True when AgentDock must not read `rel` for an agent: `.env` and `.env.*` except
/// `.env.example` / `.env.sample`, `*.pem`, `*.key`, `*.p12`, `*.pfx`, `id_rsa*`,
/// `id_ed25519*`, `id_ecdsa*`, anything under `.ssh`, `.aws`, `.azure` or `.config/gh`,
/// `.npmrc`, `.pypirc`, `.netrc`, `.git-credentials`, the [`GIT_CONFIG_FILES`] below a Git
/// directory, `.docker/config.json` and `.kube/config`, at any depth. Also every input the module
/// docs list as refused.
pub fn is_secret_read(rel: &str) -> bool {
    secret_read(rel, cfg!(windows))
}

/// True when AgentDock must not write `rel` for an agent: [`is_policy_file`] (P4-2's protected
/// configuration), anything under `.claude`, `.gemini`, `.codex` or `.grok` (at any depth),
/// `.gitmodules`, or a path equal to or under an entry of `agent_config` (workspace-relative
/// paths of the effective P3-9 trust rules, built-in instruction rules excluded by the caller).
/// An empty `agent_config` still protects all of the above. Also every input the module docs
/// list as refused.
pub fn is_protected_write(rel: &str, agent_config: &[String]) -> bool {
    protected_write(rel, agent_config, cfg!(windows))
}

/// `windows` selects whether `\` separates (a parameter, so every platform tests both rules).
fn secret_read(rel: &str, windows: bool) -> bool {
    let Some(parts) = parts(rel, windows) else {
        return true;
    };
    let Some((name, dirs)) = parts.split_last() else {
        return true;
    };
    let name = name.as_str();
    let in_dir = dirs.iter().any(|c| SECRET_DIRS.contains(&c.as_str()));
    let gh = parts.windows(2).any(|w| w[0] == ".config" && w[1] == "gh");
    let pair = parts
        .windows(2)
        .any(|w| SECRET_PAIRS.contains(&(w[0].as_str(), w[1].as_str())));
    let git = dirs.iter().any(|c| c.ends_with(".git")) && GIT_CONFIG_FILES.contains(&name);
    in_dir || gh || pair || git || is_secret_name(name, last_as_written(rel, windows))
}

/// Names exempt from `.env.*`, compared as written (see the module docs).
const EXEMPT_ENV_NAMES: &[&str] = &[".env.example", ".env.sample"];

/// `name` is folded; `written` is the same component as written, for the exemptions.
fn is_secret_name(name: &str, written: &str) -> bool {
    let env = name == ".env" || (name.starts_with(".env.") && !EXEMPT_ENV_NAMES.contains(&written));
    let key = [".pem", ".key", ".p12", ".pfx"]
        .iter()
        .any(|ext| name.ends_with(ext));
    let ssh = ["id_rsa", "id_ed25519", "id_ecdsa"]
        .iter()
        .any(|p| name.starts_with(p));
    env || key || ssh || SECRET_FILES.contains(&name)
}

fn protected_write(rel: &str, agent_config: &[String], windows: bool) -> bool {
    let Some(parts) = parts(rel, windows) else {
        return true;
    };
    if is_policy_file(rel) || is_policy_file(&parts.join("/")) {
        return true;
    }
    let config_dir = parts
        .iter()
        .any(|c| AGENT_CONFIG_DIRS.contains(&c.as_str()));
    let modules = parts.last().is_some_and(|c| c == ".gitmodules");
    let rule = agent_config.iter().any(|entry| {
        let entry = rule_parts(entry, windows);
        !entry.is_empty() && parts.starts_with(&entry)
    });
    config_dir || modules || rule
}

fn separators(windows: bool) -> &'static [char] {
    if windows {
        &['/', '\\']
    } else {
        &['/']
    }
}

/// Components of `rel` as written, without the skipped ones.
fn written(rel: &str, windows: bool) -> impl Iterator<Item = &str> {
    rel.split(separators(windows))
        .filter(|c| !c.is_empty() && *c != ".")
}

fn last_as_written(rel: &str, windows: bool) -> &str {
    written(rel, windows).last().unwrap_or_default()
}

/// Folded components of `rel`; `None` when the module docs say `rel` is refused.
fn parts(rel: &str, windows: bool) -> Option<Vec<String>> {
    if rel.starts_with(separators(windows)) {
        return None;
    }
    let mut parts = Vec::new();
    for c in written(rel, windows) {
        if c == ".." || is_suspicious(c) {
            return None;
        }
        parts.push(fold(c));
    }
    (!parts.is_empty()).then_some(parts)
}

/// A trust-rule path the guards would refuse still protects: its components as written.
fn rule_parts(entry: &str, windows: bool) -> Vec<String> {
    parts(entry, windows).unwrap_or_else(|| {
        entry
            .split('/')
            .filter(|c| !c.is_empty() && *c != ".")
            .map(fold)
            .collect()
    })
}

fn fold(c: &str) -> String {
    c.to_uppercase().to_lowercase()
}

/// Layer 1 of the module docs.
fn is_suspicious(c: &str) -> bool {
    c.contains(['\\', ':'])
        || c.ends_with(['.', ' '])
        || c.chars().any(|ch| ch.is_ascii_control())
        || is_short_name(c)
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

#[cfg(test)]
mod tests {
    use super::*;

    /// Paths the guards refuse; each is expanded into many spellings below.
    const SECRETS: &[&str] = &[
        ".env",
        ".env.local",
        "id_rsa",
        "id_ed25519.pub",
        "id_ecdsa_ci",
        "server.pem",
        "server.key",
        "client.p12",
        "client.pfx",
        ".ssh/known_hosts",
        ".aws/credentials",
        ".azure/token.json",
        ".config/gh/hosts.yml",
        ".npmrc",
        ".pypirc",
        ".netrc",
        ".git-credentials",
        ".git/config",
        ".git/config.worktree",
        ".git/config.lock",
        "repo.git/config",
        ".docker/config.json",
        ".kube/config",
    ];

    /// Protected at any depth.
    const PROTECTED: &[&str] = &[
        ".claude/settings.json",
        ".gemini/settings.json",
        ".codex/config.toml",
        ".grok/config.toml",
        ".gitmodules",
        ".git/hooks/pre-commit",
        ".github/workflows/ci.yml",
    ];

    /// Protected below the workspace root only (trust rules, [`agent_config`]).
    const RULE_PATHS: &[&str] = &["custom/agent-rules/review.md", "agent_setup.md"];

    fn agent_config() -> Vec<String> {
        vec!["custom/agent-rules".to_owned(), "AGENT_SETUP.md".to_owned()]
    }

    /// Characters that fold like an ASCII letter of the names above.
    fn fold_twins(c: char) -> &'static [char] {
        match c {
            's' => &['S', '\u{17f}'],
            'k' => &['K', '\u{212a}'],
            'i' => &['I', '\u{131}'],
            _ => &[],
        }
    }

    /// Spellings of `path` the guards must refuse like `path` itself, on both separator rules.
    fn variants(path: &str, windows: bool, nest: bool) -> Vec<String> {
        let mut out = vec![path.to_owned(), path.to_uppercase()];
        // Mixed case, and every full-fold twin of each letter.
        let mixed: String = path
            .chars()
            .enumerate()
            .map(|(i, c)| {
                if i % 2 == 0 {
                    c.to_ascii_uppercase()
                } else {
                    c
                }
            })
            .collect();
        out.push(mixed);
        for (i, c) in path.char_indices() {
            for twin in fold_twins(c) {
                let mut s = path.to_owned();
                s.replace_range(i..i + c.len_utf8(), &twin.to_string());
                out.push(s);
            }
        }
        // Skipped components, deeper in the tree, and Windows separators where they separate.
        out.push(format!(".//{}", path.replace('/', "/./")));
        if nest {
            out.push(format!("a/b/{path}"));
        }
        if windows {
            let back = path.replace('/', "\\");
            out.push(if nest { format!("a\\b\\{back}") } else { back });
        }
        // Suspicious decorations on the first and on the last component.
        let decorations: &[(&str, &str)] = &[
            ("", "\\"),
            ("", ":"),
            ("", ":x"),
            ("", "::$DATA"),
            ("", "."),
            ("", " "),
            ("", ". ."),
            ("", "\u{0}"),
            ("", "\u{1f}"),
            ("", "\u{7f}"),
            ("x:", ""),
            ("\u{1}", ""),
            ("x\\", ""),
        ];
        let (first, rest) = path.split_once('/').unwrap_or((path, ""));
        let (dir, last) = path.rsplit_once('/').map_or(("", path), |(d, l)| (d, l));
        for (pre, post) in decorations {
            if windows && pre.ends_with('\\') {
                // On Windows `x\` is one more directory, a different path (nesting is above).
                continue;
            }
            let tail = if rest.is_empty() {
                String::new()
            } else {
                format!("/{rest}")
            };
            out.push(format!("{pre}{first}{post}{tail}"));
            let head = if dir.is_empty() {
                String::new()
            } else {
                format!("{dir}/")
            };
            out.push(format!("{head}{pre}{last}{post}"));
        }
        if !windows {
            // Outside Windows `\` is a name character: a secret name with more after it.
            out.push(format!("{path}\\backup"));
        }
        out
    }

    #[test]
    fn every_spelling_of_a_secret_is_refused() {
        for windows in [false, true] {
            for path in SECRETS {
                for v in variants(path, windows, true) {
                    assert!(secret_read(&v, windows), "{v:?} (windows={windows})");
                }
            }
        }
    }

    #[test]
    fn every_spelling_of_a_protected_path_is_refused() {
        for windows in [false, true] {
            let cases = PROTECTED.iter().map(|p| (p, true));
            for (path, nest) in cases.chain(RULE_PATHS.iter().map(|p| (p, false))) {
                for v in variants(path, windows, nest) {
                    assert!(
                        protected_write(&v, &agent_config(), windows),
                        "{v:?} (windows={windows})"
                    );
                }
            }
        }
    }

    #[test]
    fn plain_names_stay_allowed_on_both_rules() {
        for windows in [false, true] {
            for rel in [
                "src/main.rs",
                ".env.example",
                "notes/a~b.txt",
                "notes/env.md",
            ] {
                assert!(!secret_read(rel, windows), "{rel:?} (windows={windows})");
                assert!(
                    !protected_write(rel, &agent_config(), windows),
                    "{rel:?} (windows={windows})"
                );
            }
        }
    }

    /// An exemption is never widened by folding: every spelling of an exempt name other than the
    /// exact one is judged by the rule it is exempt from.
    #[test]
    fn exemptions_hold_for_the_exact_name_only() {
        for windows in [false, true] {
            for exempt in EXEMPT_ENV_NAMES {
                for path in [exempt.to_string(), format!("a/b/{exempt}")] {
                    assert!(!secret_read(&path, windows), "{path:?} (windows={windows})");
                    for v in variants(&path, windows, false) {
                        // Exact: the same components as written (skipped ones aside).
                        let exact = written(&v, windows).eq(written(&path, windows));
                        assert_eq!(
                            secret_read(&v, windows),
                            !exact,
                            "{v:?} (windows={windows})"
                        );
                    }
                }
            }
            for v in [".env.EXAMPLE", ".env.\u{17f}ample", "a/.ENV.Example"] {
                assert!(secret_read(v, windows), "{v:?} (windows={windows})");
            }
            for v in [
                ".env.example.local",
                ".env.examples",
                ".env.sample2",
                ".env.example_bak",
                "a/.env.sample.old",
                ".env.local.env.example",
                "a/.env.prod.env.sample",
            ] {
                assert!(secret_read(v, windows), "{v:?} (windows={windows})");
            }
            // Not `.env` or `.env.*` (no leading `.env.`), and no other secret rule matches it.
            assert!(!secret_read("x.env.example", windows), "windows={windows}");
        }
    }

    #[test]
    fn backslash_separates_only_on_windows() {
        // `docs\x.txt` is two components on Windows (allowed) and one suspicious name elsewhere.
        assert!(!secret_read("docs\\x.txt", true));
        assert!(secret_read("docs\\x.txt", false));
        assert!(!protected_write("docs\\x.txt", &[], true));
        assert!(protected_write("docs\\x.txt", &[], false));
    }

    #[test]
    fn unjudgeable_trust_rules_still_protect_as_written() {
        let rules = vec!["/custom/rules".to_owned()];
        for windows in [false, true] {
            assert!(protected_write("custom/rules/y.md", &rules, windows));
            assert!(protected_write("Custom/Rules", &rules, windows));
            assert!(!protected_write("custom/rules-notes.md", &rules, windows));
        }
    }
}
