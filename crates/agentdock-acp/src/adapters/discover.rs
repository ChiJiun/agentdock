//! Adapter discovery (P3-6). Produces **candidates only**: nothing here writes a file, runs a
//! program or reads anything except `package.json` files under the npm global roots and the
//! existence of `node` in absolute `PATH` entries. The user confirms a candidate in the UI and
//! only then does `save_adapter_file` store it.
//!
//! Package names for Claude and Codex come from `docs/sources.md`
//! (`agentclientprotocol/claude-agent-acp` and `agentclientprotocol/codex-acp`).
//! `@zed-industries/codex-acp` is a different repository and is deliberately not looked up.
//!
//! P3-8 adds two agents that speak ACP from their own official CLI (AgentDock does not call a
//! model API itself): Gemini CLI (`@google/gemini-cli`, started as `gemini --acp`, an npm
//! package so it uses `node_script`) and Grok Build (`grok agent stdio`, a standalone `grok`
//! binary so it uses `executable`). Sources and check dates: `docs/compatibility/acp-agents.md`.

use std::collections::HashSet;
use std::ffi::OsString;
use std::path::{Component, Path, PathBuf};

use serde::Serialize;
use serde_json::Value;

use super::{AdapterConfig, Launch};

/// Largest `package.json` read.
const MAX_PACKAGE_JSON_BYTES: u64 = 256 * 1024;

/// Where an agent comes from and how it is started.
enum Source {
    /// An npm package inside a global `node_modules`; started as `node <bin> args...`.
    Npm {
        /// Full package name, for example `@google/gemini-cli` (also the directory below the
        /// root and the `name` that `package.json` must carry).
        package: &'static str,
        /// Key of the `bin` entry that names the script.
        bin: &'static str,
    },
    /// A standalone binary found on an absolute `PATH` entry or a vendor install directory.
    Binary { name: &'static str },
}

struct Known {
    id: &'static str,
    label: &'static str,
    source: Source,
    /// Arguments that switch the program into ACP mode.
    args: &'static [&'static str],
    auth_env_names: &'static [&'static str],
    note: &'static str,
}

/// Claude and Codex: codex-acp README `e3a679f` lines 65 and 72-73 (auth variables);
/// claude-agent-acp can also use Claude Code's own login state, which needs no variable.
///
/// Gemini CLI (checked 2026-12-03): `https://geminicli.com/docs/cli/acp-mode/` (`gemini --acp`),
/// `https://github.com/google-gemini/gemini-cli` (API key `GEMINI_API_KEY`; Google login needs
/// no variable), npm registry `@google/gemini-cli` 0.72.0 (`bin.gemini = bundle/gemini.js`,
/// `engines.node >= 20`). Only `GEMINI_API_KEY` is suggested; `GOOGLE_API_KEY`,
/// `GOOGLE_GENAI_USE_VERTEXAI` and `GOOGLE_CLOUD_PROJECT` (Vertex AI / Code Assist) are the
/// user's explicit choice because `GOOGLE_API_KEY` can change which login the CLI prefers.
///
/// Grok Build (checked 2026-12-03): `https://docs.grok.com/build/cli/headless-scripting`
/// (`grok agent stdio`, `grok login` or `XAI_API_KEY`), `https://docs.grok.com/build/overview`
/// (Windows: PowerShell installer or WSL).
///
/// ACP client fs (P4-6a spike, 2026-12-09, Windows 11): every template suggests
/// `client_fs: false`. With `fs.readTextFile` / `fs.writeTextFile` advertised,
/// claude-agent-acp 0.107.0 read, edited and created files with its own Read / Edit / Write
/// tools and sent no `fs/*` request. codex-acp 2.6.0: not observed, static inspection only
/// (its bundle defines the `fs/*` methods but no call to them was found); both runs
/// (2026-12-09, P4-6a and P4-6b) ended before any tool ran because the locally configured
/// model is not supported with a ChatGPT login. Gemini CLI and Grok Build were not tried.
const KNOWN: &[Known] = &[
    Known {
        id: "claude",
        label: "Claude Code",
        source: Source::Npm {
            package: "@agentclientprotocol/claude-agent-acp",
            bin: "claude-agent-acp",
        },
        args: &[],
        auth_env_names: &["ANTHROPIC_API_KEY"],
        note: "needs Node >= 22 (not checked)",
    },
    Known {
        id: "codex",
        label: "Codex",
        source: Source::Npm {
            package: "@agentclientprotocol/codex-acp",
            bin: "codex-acp",
        },
        args: &[],
        auth_env_names: &["CODEX_API_KEY", "OPENAI_API_KEY"],
        note: "Node version not checked",
    },
    Known {
        id: "gemini",
        label: "Gemini CLI",
        source: Source::Npm {
            package: "@google/gemini-cli",
            bin: "gemini",
        },
        args: &["--acp"],
        auth_env_names: &["GEMINI_API_KEY"],
        note: "needs Node >= 20 (not checked)",
    },
    Known {
        id: "grok",
        label: "Grok Build",
        source: Source::Binary { name: "grok" },
        args: &["agent", "stdio"],
        auth_env_names: &["XAI_API_KEY"],
        note: "version not checked",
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
    /// Vendor install directories searched for standalone agent binaries in addition to
    /// `path_dirs` (relative entries ignored). Production fills the per-user install directory
    /// the Grok Build installer is reported to use: `%USERPROFILE%\.grok\bin` on Windows,
    /// `$HOME/.grok/bin` on Unix. That location is the installer's convention, not a promise.
    pub agent_bin_dirs: Vec<PathBuf>,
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
        let home = if windows { "USERPROFILE" } else { "HOME" };
        let agent_bin_dirs = var(home)
            .map(|d| d.join(".grok").join("bin"))
            .into_iter()
            .collect();
        Self {
            npm_global_roots: roots,
            path_dirs,
            agent_bin_dirs,
        }
    }
}

/// Looks for the known agents (npm packages below the npm global roots, standalone binaries on
/// absolute `PATH` entries and vendor install directories). Reads files only; runs no
/// programs. An npm agent needs a `node`, so it is skipped when none is found on an absolute
/// `PATH` entry. Several installs of the same agent become several candidates with ids
/// `claude`, `claude-2`, ...; the user picks. Candidates that would fail
/// [`AdapterConfig::validate`] are dropped.
pub fn discover(env: &DiscoverEnv) -> Vec<Candidate> {
    let node = find_node(&env.path_dirs);
    let mut out = Vec::new();
    for known in KNOWN {
        let mut seen: HashSet<PathBuf> = HashSet::new();
        let mut found = 0usize;
        let mut add = |launch: Launch, label: String, source: String| {
            let id = if found == 0 {
                known.id.to_string()
            } else {
                format!("{}-{}", known.id, found + 1)
            };
            let suggested = AdapterConfig {
                id,
                label,
                launch,
                args: known.args.iter().map(|s| (*s).to_string()).collect(),
                auth_env_names: known
                    .auth_env_names
                    .iter()
                    .map(|s| (*s).to_string())
                    .collect(),
                extra_env: Vec::new(),
                permission_mode: None,
                client_fs: false,
            };
            if suggested.validate().is_ok() {
                found += 1;
                out.push(Candidate { suggested, source });
            }
        };
        match &known.source {
            Source::Npm { package, bin } => {
                let Some(node) = &node else {
                    continue;
                };
                for root in env.npm_global_roots.iter().filter(|r| r.is_absolute()) {
                    let Some((script, version)) = read_package(root, package, bin) else {
                        continue;
                    };
                    if !seen.insert(script.clone()) {
                        continue;
                    }
                    add(
                        Launch::NodeScript {
                            node: node.clone(),
                            script,
                        },
                        format!("{} ({package} {version})", known.label),
                        format!(
                            "npm global install under {} (version {version}; first node on PATH: {}; {})",
                            root.display(),
                            node.display(),
                            known.note
                        ),
                    );
                }
            }
            Source::Binary { name } => {
                let dirs = env.path_dirs.iter().chain(&env.agent_bin_dirs);
                for dir in dirs.filter(|d| d.is_absolute()) {
                    let Some(program) = find_binary(dir, name) else {
                        continue;
                    };
                    if !seen.insert(program.clone()) {
                        continue;
                    }
                    add(
                        Launch::Executable {
                            program: program.clone(),
                        },
                        format!("{} ({name})", known.label),
                        format!("{name} binary at {} ({})", program.display(), known.note),
                    );
                }
            }
        }
    }
    out
}

/// `<dir>/<name>` (`<name>.exe` on Windows) when it is a regular file, canonicalized. A `.cmd`
/// shim is never looked for: [`AdapterConfig::validate`] would reject it anyway.
fn find_binary(dir: &Path, name: &str) -> Option<PathBuf> {
    let file = if cfg!(windows) {
        format!("{name}.exe")
    } else {
        name.to_string()
    };
    let path = dir.join(file);
    if !path.is_file() {
        return None;
    }
    dunce::canonicalize(path).ok()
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

/// Canonical script path and a sanitized version for one package (`@scope/name`), or `None`
/// when the package is absent or its `package.json` does not describe the expected package.
/// `bin_name` selects the `bin` entry when `bin` is an object.
fn read_package(root: &Path, package: &str, bin_name: &str) -> Option<(PathBuf, String)> {
    // `package` is a constant of this module (`@scope/name`), never text from a file.
    let dir = package
        .split('/')
        .fold(root.to_path_buf(), |d, part| d.join(part));
    let manifest = dir.join("package.json");
    let meta = std::fs::metadata(&manifest).ok()?;
    if !meta.is_file() || meta.len() > MAX_PACKAGE_JSON_BYTES {
        return None;
    }
    let json: Value = serde_json::from_slice(&std::fs::read(&manifest).ok()?).ok()?;
    if json.get("name").and_then(Value::as_str) != Some(package) {
        return None;
    }
    // `bin` is either `{ "<bin name>": "dist/index.js" }` or a plain string.
    let bin = match json.get("bin")? {
        Value::String(s) => s.as_str(),
        Value::Object(map) => map.get(bin_name)?.as_str()?,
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

    const SCOPE: &str = "@agentclientprotocol";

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
            agent_bin_dirs: vec![],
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
            agent_bin_dirs: vec![],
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
        assert_eq!(env.agent_bin_dirs, [PathBuf::from("/home/u v/.grok/bin")]);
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
        assert!(
            env.agent_bin_dirs.is_empty(),
            "no USERPROFILE, no vendor dir"
        );
        let env = DiscoverEnv::from_vars(true, |name| {
            (name == "USERPROFILE").then(|| "C:\\Users\\測試 user".into())
        });
        assert_eq!(
            env.agent_bin_dirs,
            [PathBuf::from("C:\\Users\\測試 user")
                .join(".grok")
                .join("bin")]
        );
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

    fn install_gemini(tmp: &Tmp, root: &str, bin: &str) {
        tmp.write(
            &format!("{root}/@google/gemini-cli/package.json"),
            &format!(
                r#"{{"name":"@google/gemini-cli","version":"0.72.0","bin":{{"gemini":"{bin}"}}}}"#
            ),
        );
        tmp.write(&format!("{root}/@google/gemini-cli/bundle/gemini.js"), "");
    }

    #[test]
    fn gemini_is_a_node_script_with_the_acp_flag() {
        let tmp = Tmp::new();
        install_gemini(&tmp, "g/node_modules", "bundle/gemini.js");
        let found = discover(&env_for(&tmp, &["g/node_modules"]));
        assert_eq!(found.len(), 1, "{found:?}");
        let c = &found[0].suggested;
        assert_eq!(c.id, "gemini");
        assert_eq!(c.args, ["--acp"]);
        assert_eq!(c.auth_env_names, ["GEMINI_API_KEY"]);
        assert!(c.extra_env.is_empty());
        assert!(c.label.contains("@google/gemini-cli 0.72.0"));
        assert!(matches!(c.launch, Launch::NodeScript { .. }));
        // `args` stay script arguments: the command line is `node <script> --acp`.
        let command = c.to_command(tmp.0.clone());
        assert_eq!(command.args.len(), 2);
        assert_eq!(command.args[1], "--acp");
    }

    #[test]
    fn gemini_bin_that_escapes_the_package_is_ignored() {
        let tmp = Tmp::new();
        install_gemini(&tmp, "g/node_modules", "../../evil.js");
        tmp.write("g/node_modules/evil.js", "");
        assert!(discover(&env_for(&tmp, &["g/node_modules"])).is_empty());
    }

    fn grok_name() -> &'static str {
        if cfg!(windows) {
            "grok.exe"
        } else {
            "grok"
        }
    }

    #[test]
    fn grok_is_an_executable_with_agent_stdio_and_works_without_node() {
        let tmp = Tmp::new();
        tmp.write(&format!("vendor/{}", grok_name()), "");
        let env = DiscoverEnv {
            npm_global_roots: vec![],
            path_dirs: vec![tmp.0.join("empty")],
            agent_bin_dirs: vec![tmp.0.join("vendor")],
        };
        let found = discover(&env);
        assert_eq!(found.len(), 1, "{found:?}");
        let c = &found[0].suggested;
        assert_eq!(c.id, "grok");
        assert_eq!(c.args, ["agent", "stdio"]);
        assert_eq!(c.auth_env_names, ["XAI_API_KEY"]);
        assert!(matches!(c.launch, Launch::Executable { .. }));
        let command = c.to_command(tmp.0.clone());
        assert_eq!(command.args, ["agent", "stdio"]);
    }

    /// P3-9 §11: `--trust` turns Grok's own project-hook trust check off, so the suggested
    /// template never carries it, in any position.
    #[test]
    fn grok_template_has_no_trust_flag() {
        let tmp = Tmp::new();
        tmp.write(&format!("vendor/{}", grok_name()), "");
        let env = DiscoverEnv {
            npm_global_roots: vec![],
            path_dirs: vec![tmp.0.join("empty")],
            agent_bin_dirs: vec![tmp.0.join("vendor")],
        };
        let found = discover(&env);
        assert_eq!(found.len(), 1, "{found:?}");
        let c = &found[0].suggested;
        assert_eq!(c.id, "grok");
        let command = c.to_command(tmp.0.clone());
        for arg in c.args.iter().chain(command.args.iter()) {
            assert!(
                arg != "--trust" && !arg.starts_with("--trust="),
                "{arg:?} in {:?}",
                c.args
            );
        }
    }

    #[test]
    fn grok_on_path_and_in_the_vendor_dir_is_listed_once_per_file() {
        let tmp = Tmp::new();
        tmp.write(&format!("a/{}", grok_name()), "");
        tmp.write(&format!("b/{}", grok_name()), "");
        let env = DiscoverEnv {
            npm_global_roots: vec![],
            path_dirs: vec![tmp.0.join("a"), tmp.0.join("a")],
            agent_bin_dirs: vec![tmp.0.join("b")],
        };
        let ids: Vec<_> = discover(&env).into_iter().map(|c| c.suggested.id).collect();
        assert_eq!(ids, ["grok", "grok-2"]);
    }

    #[test]
    fn relative_binary_dirs_are_ignored() {
        let env = DiscoverEnv {
            npm_global_roots: vec![],
            path_dirs: vec![PathBuf::from("."), PathBuf::new()],
            agent_bin_dirs: vec![PathBuf::from("vendor")],
        };
        assert!(discover(&env).is_empty());
    }
}
