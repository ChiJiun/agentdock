//! Adapter discovery (P3-6). Produces **candidates only**: nothing here writes a file, runs a
//! program or reads anything except `package.json` files under the npm global roots and the
//! existence of `node` in absolute `PATH` entries. The user confirms a candidate in the UI and
//! only then does `save_adapter_file` store it.
//!
//! Package names come from `docs/sources.md` (`agentclientprotocol/claude-agent-acp` and
//! `agentclientprotocol/codex-acp`). `@zed-industries/codex-acp` is a different repository and
//! is deliberately not looked up.

use std::collections::HashSet;
use std::ffi::OsString;
use std::path::{Component, Path, PathBuf};

use serde::Serialize;
use serde_json::Value;

use super::{AdapterConfig, Launch};

/// Largest `package.json` read.
const MAX_PACKAGE_JSON_BYTES: u64 = 256 * 1024;

const SCOPE: &str = "@agentclientprotocol";

struct Known {
    id: &'static str,
    package: &'static str,
    label: &'static str,
    auth_env_names: &'static [&'static str],
    node_note: &'static str,
}

/// codex-acp README `e3a679f` lines 65 and 72-73 (auth variables); claude-agent-acp can also
/// use Claude Code's own login state, which needs no variable.
const KNOWN: &[Known] = &[
    Known {
        id: "claude",
        package: "claude-agent-acp",
        label: "Claude Code",
        auth_env_names: &["ANTHROPIC_API_KEY"],
        node_note: "needs Node >= 22 (not checked)",
    },
    Known {
        id: "codex",
        package: "codex-acp",
        label: "Codex",
        auth_env_names: &["CODEX_API_KEY", "OPENAI_API_KEY"],
        node_note: "Node version not checked",
    },
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Candidate {
    pub suggested: AdapterConfig,
    /// Human-readable description of where it was found (untrusted `package.json` text is
    /// reduced to a short version string).
    pub source: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoverEnv {
    /// npm global `node_modules` roots. Relative entries are ignored.
    ///   Windows: `%APPDATA%\npm\node_modules`, `%NPM_CONFIG_PREFIX%\node_modules`
    ///   Unix: `$NPM_CONFIG_PREFIX/lib/node_modules` (if set), `$HOME/.npm-global/lib/node_modules`,
    ///         `/usr/local/lib/node_modules`, `/usr/lib/node_modules`
    pub npm_global_roots: Vec<PathBuf>,
    /// Split from `PATH`. Relative and empty entries are ignored (they resolve against the
    /// current directory, which an agent can influence).
    pub path_dirs: Vec<PathBuf>,
}

impl DiscoverEnv {
    pub fn from_host() -> Self {
        Self::from_vars(cfg!(windows), |name| std::env::var_os(name))
    }

    /// `windows` selects the layout; `get` reads one environment variable. Reads no files.
    pub(crate) fn from_vars(windows: bool, get: impl Fn(&str) -> Option<OsString>) -> Self {
        let var = |name: &str| get(name).filter(|v| !v.is_empty()).map(PathBuf::from);
        let mut roots: Vec<PathBuf> = Vec::new();
        if windows {
            roots.extend(var("APPDATA").map(|d| d.join("npm").join("node_modules")));
            roots.extend(var("NPM_CONFIG_PREFIX").map(|d| d.join("node_modules")));
        } else {
            roots.extend(var("NPM_CONFIG_PREFIX").map(|d| d.join("lib").join("node_modules")));
            roots.extend(
                var("HOME").map(|d| d.join(".npm-global").join("lib").join("node_modules")),
            );
            roots.push(PathBuf::from("/usr/local/lib/node_modules"));
            roots.push(PathBuf::from("/usr/lib/node_modules"));
        }
        let path_dirs = get("PATH")
            .map(|p| std::env::split_paths(&p).collect())
            .unwrap_or_default();
        Self {
            npm_global_roots: roots,
            path_dirs,
        }
    }
}

/// Looks for `<root>/@agentclientprotocol/{claude-agent-acp,codex-acp}/package.json` and for
/// `node` in absolute `PATH` entries. Reads files only; runs no programs. Returns nothing when
/// no `node` is found, because a `node_script` adapter needs one. Several installs of the same
/// package (different roots) become several candidates with ids `claude`, `claude-2`, ...;
/// the user picks. Candidates that would fail [`AdapterConfig::validate`] are dropped.
pub fn discover(env: &DiscoverEnv) -> Vec<Candidate> {
    let Some(node) = find_node(&env.path_dirs) else {
        return Vec::new();
    };
    let mut seen_scripts: HashSet<PathBuf> = HashSet::new();
    let mut out = Vec::new();
    for known in KNOWN {
        let mut found = 0usize;
        for root in env.npm_global_roots.iter().filter(|r| r.is_absolute()) {
            let Some((script, version)) = read_package(root, known.package) else {
                continue;
            };
            if !seen_scripts.insert(script.clone()) {
                continue;
            }
            found += 1;
            let id = if found == 1 {
                known.id.to_string()
            } else {
                format!("{}-{found}", known.id)
            };
            let suggested = AdapterConfig {
                id,
                label: format!("{} ({} {version})", known.label, known.package),
                launch: Launch::NodeScript {
                    node: node.clone(),
                    script,
                },
                args: Vec::new(),
                auth_env_names: known
                    .auth_env_names
                    .iter()
                    .map(|s| (*s).to_string())
                    .collect(),
                extra_env: Vec::new(),
            };
            if suggested.validate().is_err() {
                found -= 1;
                continue;
            }
            out.push(Candidate {
                suggested,
                source: format!(
                    "npm global install under {} (version {version}; first node on PATH: {}; {})",
                    root.display(),
                    node.display(),
                    known.node_note
                ),
            });
        }
    }
    out
}

/// First `node` / `node.exe` regular file in an absolute `PATH` entry, canonicalized.
fn find_node(path_dirs: &[PathBuf]) -> Option<PathBuf> {
    let name = if cfg!(windows) { "node.exe" } else { "node" };
    path_dirs
        .iter()
        .filter(|d| d.is_absolute())
        .map(|d| d.join(name))
        .filter(|p| p.is_file())
        .find_map(|p| dunce::canonicalize(p).ok())
}

/// Canonical script path and a sanitized version for one package, or `None` when the package
/// is absent or its `package.json` does not describe the expected package.
fn read_package(root: &Path, package: &str) -> Option<(PathBuf, String)> {
    let dir = root.join(SCOPE).join(package);
    let manifest = dir.join("package.json");
    let meta = std::fs::metadata(&manifest).ok()?;
    if !meta.is_file() || meta.len() > MAX_PACKAGE_JSON_BYTES {
        return None;
    }
    let json: Value = serde_json::from_slice(&std::fs::read(&manifest).ok()?).ok()?;
    if json.get("name").and_then(Value::as_str) != Some(&format!("{SCOPE}/{package}")) {
        return None;
    }
    // `bin` is either `{ "<package>": "dist/index.js" }` or a plain string.
    let bin = match json.get("bin")? {
        Value::String(s) => s.as_str(),
        Value::Object(map) => map.get(package)?.as_str()?,
        _ => return None,
    };
    let relative = Path::new(bin);
    let stays_inside = relative.components().enumerate().all(|(i, c)| match c {
        Component::Normal(_) => true,
        Component::CurDir => i == 0,
        _ => false,
    });
    if !stays_inside || relative.as_os_str().is_empty() {
        return None;
    }
    let script = dunce::canonicalize(dir.join(relative)).ok()?;
    let dir = dunce::canonicalize(&dir).ok()?;
    if !script.starts_with(&dir) || !script.is_file() {
        return None;
    }
    let version = json
        .get("version")
        .and_then(Value::as_str)
        .map(sanitize_version)
        .unwrap_or_else(|| "unknown".to_string());
    Some((script, version))
}

/// `package.json` is untrusted text: keep a short, printable version string.
fn sanitize_version(raw: &str) -> String {
    let v: String = raw
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '+'))
        .take(32)
        .collect();
    if v.is_empty() {
        "unknown".to_string()
    } else {
        v
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    /// Temp directory with a space and CJK characters; removed on drop. These tests only
    /// ever look inside it.
    struct Tmp(PathBuf);

    impl Tmp {
        fn new() -> Self {
            static N: AtomicU32 = AtomicU32::new(0);
            let dir = std::env::temp_dir().join(format!(
                "agent dock 偵測-{}-{}",
                std::process::id(),
                N.fetch_add(1, Ordering::Relaxed)
            ));
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
        fn write(&self, rel: &str, content: &str) -> PathBuf {
            let p = self.0.join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(&p, content).unwrap();
            p
        }
    }

    impl Drop for Tmp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn node_name() -> &'static str {
        if cfg!(windows) {
            "node.exe"
        } else {
            "node"
        }
    }

    fn install(tmp: &Tmp, root: &str, package: &str, manifest: &str) {
        tmp.write(&format!("{root}/{SCOPE}/{package}/package.json"), manifest);
        tmp.write(&format!("{root}/{SCOPE}/{package}/dist/index.js"), "");
    }

    fn manifest(package: &str, version: &str, bin: &str) -> String {
        format!(
            r#"{{"name":"{SCOPE}/{package}","version":"{version}","bin":{{"{package}":"{bin}"}}}}"#
        )
    }

    fn env_for(tmp: &Tmp, roots: &[&str]) -> DiscoverEnv {
        tmp.write(&format!("bin/{}", node_name()), "");
        DiscoverEnv {
            npm_global_roots: roots.iter().map(|r| tmp.0.join(r)).collect(),
            path_dirs: vec![tmp.0.join("bin")],
        }
    }

    #[test]
    fn finds_both_known_packages_and_suggests_auth_names() {
        let tmp = Tmp::new();
        install(
            &tmp,
            "g/node_modules",
            "claude-agent-acp",
            &manifest("claude-agent-acp", "0.109.1", "dist/index.js"),
        );
        install(
            &tmp,
            "g/node_modules",
            "codex-acp",
            &manifest("codex-acp", "2.9.0", "./dist/index.js"),
        );
        let found = discover(&env_for(&tmp, &["g/node_modules"]));
        let ids: Vec<_> = found.iter().map(|c| c.suggested.id.as_str()).collect();
        assert_eq!(ids, ["claude", "codex"]);
        assert_eq!(found[0].suggested.auth_env_names, ["ANTHROPIC_API_KEY"]);
        assert_eq!(
            found[1].suggested.auth_env_names,
            ["CODEX_API_KEY", "OPENAI_API_KEY"]
        );
        assert!(found[0].suggested.label.contains("0.109.1"));
    }

    #[test]
    fn a_second_root_gets_a_numbered_id() {
        let tmp = Tmp::new();
        for root in ["a/node_modules", "b/node_modules"] {
            install(
                &tmp,
                root,
                "codex-acp",
                &manifest("codex-acp", "2.9.0", "dist/index.js"),
            );
        }
        let found = discover(&env_for(&tmp, &["a/node_modules", "b/node_modules"]));
        let ids: Vec<_> = found.iter().map(|c| c.suggested.id.as_str()).collect();
        assert_eq!(ids, ["codex", "codex-2"]);
    }

    #[test]
    fn manifest_for_another_package_or_escaping_bin_is_ignored() {
        let tmp = Tmp::new();
        install(
            &tmp,
            "g/node_modules",
            "claude-agent-acp",
            &manifest("codex-acp", "1", "dist/index.js"),
        );
        install(
            &tmp,
            "g/node_modules",
            "codex-acp",
            &manifest("codex-acp", "1", "../../evil.js"),
        );
        tmp.write("g/evil.js", "");
        assert!(discover(&env_for(&tmp, &["g/node_modules"])).is_empty());
    }

    #[test]
    fn absolute_bin_is_ignored() {
        let tmp = Tmp::new();
        let evil = tmp.write("evil.js", "");
        let bin = evil.to_string_lossy().replace('\\', "\\\\");
        install(
            &tmp,
            "g/node_modules",
            "codex-acp",
            &manifest("codex-acp", "1", &bin),
        );
        assert!(discover(&env_for(&tmp, &["g/node_modules"])).is_empty());
    }

    #[test]
    fn without_node_nothing_is_suggested() {
        let tmp = Tmp::new();
        install(
            &tmp,
            "g/node_modules",
            "codex-acp",
            &manifest("codex-acp", "1", "dist/index.js"),
        );
        let env = DiscoverEnv {
            npm_global_roots: vec![tmp.0.join("g/node_modules")],
            path_dirs: vec![tmp.0.join("empty")],
        };
        assert!(discover(&env).is_empty());
    }

    #[test]
    fn only_the_first_node_on_path_is_used() {
        let tmp = Tmp::new();
        tmp.write(&format!("one/{}", node_name()), "");
        tmp.write(&format!("two/{}", node_name()), "");
        let found = find_node(&[tmp.0.join("one"), tmp.0.join("two")]).unwrap();
        assert!(found.starts_with(dunce::canonicalize(tmp.0.join("one")).unwrap()));
    }

    #[test]
    fn version_text_is_sanitized() {
        assert_eq!(sanitize_version("1.2.3-beta+x\n<b>"), "1.2.3-beta+xb");
        assert_eq!(sanitize_version("\n\n"), "unknown");
        assert_eq!(sanitize_version(&"1".repeat(100)).len(), 32);
    }

    #[test]
    fn unix_layout_lists_the_documented_roots() {
        let env = DiscoverEnv::from_vars(false, |name| match name {
            "NPM_CONFIG_PREFIX" => Some("/opt/npm".into()),
            "HOME" => Some("/home/u v".into()),
            "PATH" => Some("/usr/bin:/bin".into()),
            _ => None,
        });
        assert_eq!(
            env.npm_global_roots,
            [
                PathBuf::from("/opt/npm/lib/node_modules"),
                PathBuf::from("/home/u v/.npm-global/lib/node_modules"),
                PathBuf::from("/usr/local/lib/node_modules"),
                PathBuf::from("/usr/lib/node_modules"),
            ]
        );
        assert_eq!(env.path_dirs.len(), if cfg!(windows) { 1 } else { 2 });
    }

    #[test]
    fn windows_layout_uses_appdata_and_prefix() {
        let env = DiscoverEnv::from_vars(true, |name| match name {
            "APPDATA" => Some("C:\\Users\\測試 user\\AppData\\Roaming".into()),
            "NPM_CONFIG_PREFIX" => Some("D:\\npm-global".into()),
            _ => None,
        });
        assert_eq!(
            env.npm_global_roots,
            [
                PathBuf::from("C:\\Users\\測試 user\\AppData\\Roaming")
                    .join("npm")
                    .join("node_modules"),
                PathBuf::from("D:\\npm-global").join("node_modules"),
            ]
        );
        assert!(env.path_dirs.is_empty());
    }

    #[test]
    fn relative_roots_are_ignored() {
        let tmp = Tmp::new();
        install(
            &tmp,
            "g/node_modules",
            "codex-acp",
            &manifest("codex-acp", "1", "dist/index.js"),
        );
        let mut env = env_for(&tmp, &[]);
        env.npm_global_roots = vec![PathBuf::from("g/node_modules")];
        assert!(discover(&env).is_empty());
    }
}
