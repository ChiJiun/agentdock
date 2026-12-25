//! Adapter discovery (P3-6). Produces **candidates only**: nothing here writes a file or runs a
//! program (`npm prefix -g` is deliberately not called: P3-6 and P3-8 require discovery to run
//! no program). The only files read are `package.json` files under the npm global roots, the
//! existence of `node` in absolute `PATH` entries, and two kinds of files that locate those
//! roots: the `prefix` line of the user npmrc and of `<node prefix>/etc/npmrc` (every other line
//! is dropped as it is read: not returned, not kept, not logged, so an `_authToken` never
//! leaves the read buffer), and the version directory names below `%NVM_HOME%\installs`
//! (nvm-windows). On Windows a path *written* as a network share or device path (`\\server\share`,
//! `\/server\share`, `\\?\UNC\`, `\\.\`: see `is_remote_path`) is never read, whichever setting
//! it comes from: `from_vars` drops it from the settings it reads and `discover` skips it in
//! every list it is given. A local-looking path that a junction, symlink, `subst` or mapped
//! drive leads to a share is not detected and is read (`is_file` probes, `package.json`, npmrc). The user confirms a candidate in the UI and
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
//! Antigravity CLI (`agy acp`, experimental) is a standalone `agy` binary. Its vendor directory
//! is below `~/.gemini`, but only the existence of `bin/agy` there is checked: no file under
//! `~/.gemini` is opened or listed.

use std::collections::HashSet;
use std::ffi::OsString;
use std::io::{BufRead, BufReader, Read};
use std::path::{Component, Path, PathBuf};

use serde::Serialize;
use serde_json::Value;

use super::{AdapterConfig, Launch};

/// Largest `package.json` read.
const MAX_PACKAGE_JSON_BYTES: u64 = 256 * 1024;
/// Largest npmrc read.
const MAX_NPMRC_BYTES: u64 = 64 * 1024;
/// Most nvm version directories turned into roots (newest first).
const MAX_NVM_VERSIONS: usize = 32;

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
    permission_mode: Option<&'static str>,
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
        permission_mode: None,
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
        permission_mode: None,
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
        permission_mode: None,
        note: "needs Node >= 20 (not checked)",
    },
    Known {
        id: "grok",
        label: "Grok Build",
        source: Source::Binary { name: "grok" },
        args: &["agent", "stdio"],
        auth_env_names: &["XAI_API_KEY"],
        permission_mode: None,
        note: "version not checked",
    },
    Known {
        id: "antigravity",
        label: "Antigravity CLI (experimental)",
        source: Source::Binary { name: "agy" },
        args: &["acp"],
        auth_env_names: &["GEMINI_API_KEY"],
        // agy >= 1.5.7 can default to Auto (docs/compatibility/acp-agents.md).
        permission_mode: Some("default"),
        // Discovery runs nothing; a test keeps the number equal to `ANTIGRAVITY_MIN_VERSION`.
        note: "experimental; needs agy >= 1.5.30; detection runs nothing, so the version \
               is unknown until it is checked by the connection test and at every task launch, which refuse an older one",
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
    /// npm global `node_modules` roots, in priority order (earlier roots get the plain id, later
    /// ones `claude-2`, ...). Relative entries and (Windows) network-share paths are ignored.
    ///   Both: `$NPM_CONFIG_PREFIX`, then `prefix=` of the user npmrc (`$NPM_CONFIG_USERCONFIG`
    ///         when absolute, else `%USERPROFILE%\.npmrc` / `$HOME/.npmrc`), then of
    ///         `<node prefix>/etc/npmrc`, then the prefix of the first `node` on `PATH`
    ///         (`<dir>\node_modules` on Windows, `<dir>/../lib/node_modules` on Unix)
    ///   Windows, then: `%NVM_SYMLINK%\node_modules`, `%NVM_HOME%\installs\<version>\node_modules`
    ///         (newest version first, at most 32; without `NVM_HOME`, the parent of the directory of
    ///         the `node` on `PATH` when that directory is `.shim`, also reached through the
    ///         `.nodejs` junction, and only when the parent holds `nvm.exe` or `settings.txt`),
    ///         `%APPDATA%\npm\node_modules`
    ///   Unix, then: `$HOME/.npm-global/lib/node_modules`,
    ///         `/usr/local/lib/node_modules`, `/usr/lib/node_modules`
    pub npm_global_roots: Vec<PathBuf>,
    /// Split from `PATH`. Relative and empty entries are ignored (they resolve against the
    /// current directory, which an agent can influence).
    pub path_dirs: Vec<PathBuf>,
    /// Vendor install directories searched for standalone agent binaries in addition to
    /// `path_dirs` (relative entries ignored). Production fills, in order, `.grok/bin` (Grok
    /// Build) and `.gemini/bin` (Antigravity CLI) below `%USERPROFILE%` / `$HOME`, then on
    /// Windows `%LOCALAPPDATA%\agy\bin` (the Antigravity `install.ps1` target). Those locations
    /// are installer conventions, not a promise.
    pub agent_bin_dirs: Vec<PathBuf>,
}

impl DiscoverEnv {
    pub fn from_host() -> Self {
        Self::from_vars(cfg!(windows), |name| std::env::var_os(name))
    }

    /// `windows` selects the layout; `get` reads one environment variable. Reads the npmrc
    /// `prefix` lines and nvm version directory names described on `npm_global_roots`; runs
    /// no program.
    pub(crate) fn from_vars(windows: bool, get: impl Fn(&str) -> Option<OsString>) -> Self {
        let var = |name: &str| get(name).filter(|v| !v.is_empty()).map(PathBuf::from);
        let path_dirs: Vec<PathBuf> = get("PATH")
            .map(|p| std::env::split_paths(&p).collect())
            .unwrap_or_default();
        let home = if windows { "USERPROFILE" } else { "HOME" };
        let mut roots: Vec<PathBuf> = Vec::new();
        let local = |p: PathBuf| (p.is_absolute() && !(windows && is_remote_path(&p))).then_some(p);
        // Relative entries are dropped later (`discover` ignores them); a network share never.
        let not_remote = |p: PathBuf| (!(windows && is_remote_path(&p))).then_some(p);
        let path_dirs: Vec<PathBuf> = path_dirs
            .into_iter()
            .filter(|d| !(windows && is_remote_path(d)))
            .collect();
        let node = find_node(&path_dirs);
        let node_prefix = node.as_deref().and_then(|node| node_prefix(windows, node));
        // npm's order: the environment variable beats the user config, which beats the global one.
        roots.extend(
            var("NPM_CONFIG_PREFIX")
                .and_then(not_remote)
                .map(|p| root_for_prefix(windows, &p)),
        );
        let user_rc = var("NPM_CONFIG_USERCONFIG")
            .and_then(local)
            .or_else(|| var(home).and_then(local).map(|h| h.join(".npmrc")));
        roots.extend(
            user_rc
                .and_then(|f| npmrc_prefix(&f))
                .and_then(local)
                .map(|p| root_for_prefix(windows, &p)),
        );
        roots.extend(
            node_prefix
                .as_ref()
                .and_then(|p| npmrc_prefix(&p.join("etc").join("npmrc")))
                .and_then(local)
                .map(|p| root_for_prefix(windows, &p)),
        );
        roots.extend(node_prefix.as_ref().map(|p| root_for_prefix(windows, p)));
        if windows {
            roots.extend(
                var("NVM_SYMLINK")
                    .and_then(local)
                    .map(|d| d.join("node_modules")),
            );
            let nvm_home = var("NVM_HOME")
                .and_then(local)
                .or_else(|| nvm_home_from_shim(node.as_deref()));
            roots.extend(
                nvm_home
                    .into_iter()
                    .flat_map(|d| nvm_version_dirs(&d.join("installs")))
                    .map(|d| d.join("node_modules")),
            );
            roots.extend(
                var("APPDATA")
                    .and_then(not_remote)
                    .map(|d| d.join("npm").join("node_modules")),
            );
        } else {
            roots.extend(
                var("HOME").map(|d| d.join(".npm-global").join("lib").join("node_modules")),
            );
            roots.push(PathBuf::from("/usr/local/lib/node_modules"));
            roots.push(PathBuf::from("/usr/lib/node_modules"));
        }
        let mut seen = HashSet::new();
        roots.retain(|r| seen.insert(r.clone()));
        let home_dir = var(home).and_then(not_remote);
        let mut agent_bin_dirs: Vec<PathBuf> = home_dir
            .iter()
            .flat_map(|h| [".grok", ".gemini"].map(|d| h.join(d).join("bin")))
            .collect();
        if windows {
            agent_bin_dirs.extend(
                var("LOCALAPPDATA")
                    .and_then(not_remote)
                    .map(|d| d.join("agy").join("bin")),
            );
        }
        Self {
            npm_global_roots: roots,
            path_dirs,
            agent_bin_dirs,
        }
    }
}

/// The absolute entries of `dirs` that are not network shares (the latter only when `windows`).
fn usable_dirs(dirs: &[PathBuf], windows: bool) -> Vec<PathBuf> {
    dirs.iter()
        .filter(|d| d.is_absolute() && !(windows && is_remote_path(d)))
        .cloned()
        .collect()
}

/// npm's global prefix for a `node` binary: its directory on Windows, the parent of its `bin`
/// directory on Unix.
fn node_prefix(windows: bool, node: &Path) -> Option<PathBuf> {
    let dir = node.parent()?;
    let prefix = if windows {
        dir.to_path_buf()
    } else {
        dir.parent()?.to_path_buf()
    };
    (!(windows && is_remote_path(&prefix))).then_some(prefix)
}

fn root_for_prefix(windows: bool, prefix: &Path) -> PathBuf {
    if windows {
        prefix.join("node_modules")
    } else {
        prefix.join("lib").join("node_modules")
    }
}

/// A Windows path that reaches another machine or a device namespace: any path that starts with
/// two separators of either kind (`\\server\share`, `\/server\share`, `/\server\share`,
/// `//server/share`, `\\?\UNC\...`, `\\.\...`, `\\?\GLOBALROOT\...`), except `\\?\X:` (a local
/// drive in verbatim form). Win32 and Rust treat the mixed forms as UNC. Purely textual (plus the
/// prefix kind on Windows), so a link to a share is not recognized.
pub(super) fn is_remote_path(path: &Path) -> bool {
    let text = path.to_string_lossy();
    let mut chars = text.chars();
    let sep = |c: Option<char>| matches!(c, Some('\\' | '/'));
    if sep(chars.next()) && sep(chars.next()) && !is_verbatim_drive(&text) {
        return true;
    }
    #[cfg(windows)]
    {
        use std::path::Component;
        if let Some(Component::Prefix(p)) = path.components().next() {
            use std::path::Prefix;
            return !matches!(p.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_));
        }
    }
    false
}

/// `\\?\C:\...` is a local path in verbatim form.
fn is_verbatim_drive(text: &str) -> bool {
    let rest = text.strip_prefix("\\\\?\\").unwrap_or("");
    rest.len() >= 2 && rest.as_bytes()[0].is_ascii_alphabetic() && rest.as_bytes()[1] == b':'
}

/// The nvm-windows home when `NVM_HOME` is unset: the parent of the (canonical) directory of
/// the `node` found on `PATH` when that directory is named `.shim` and the parent holds
/// `nvm.exe` or `settings.txt` (any other `.shim` directory is not nvm). A `.nodejs` junction
/// resolves to `.shim` when the node is canonicalized.
fn nvm_home_from_shim(node: Option<&Path>) -> Option<PathBuf> {
    let dir = node?.parent()?;
    let is_shim = dir
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.eq_ignore_ascii_case(".shim"));
    let home = dir.parent()?;
    (is_shim
        && !is_remote_path(dir)
        && (home.join("nvm.exe").is_file() || home.join("settings.txt").is_file()))
    .then(|| home.to_path_buf())
}

/// Value of the last `prefix=` line of an npmrc, when it is an absolute path. The file is read
/// line by line and every line whose key is not `prefix` (registry credentials such as
/// `//host/:_authToken=...` included) is dropped as soon as its key is seen: not returned, not
/// kept, not logged. `${VAR}` references and `~` are not expanded: such a value is refused.
/// Quotes (`"` or `'`), a leading UTF-8 BOM and an inline `;` / `#` comment after an unquoted
/// value are understood. Nothing after a `[section]` line counts (npm keeps those keys apart from the top-level ones). A file over [`MAX_NPMRC_BYTES`] is ignored.
fn npmrc_prefix(file: &Path) -> Option<PathBuf> {
    // A FIFO or device would block `open`: look at the type first.
    if !std::fs::metadata(file).ok()?.is_file() {
        return None;
    }
    let file = std::fs::File::open(file).ok()?;
    let mut reader = BufReader::new(file.take(MAX_NPMRC_BYTES + 1));
    let mut buf = Vec::new();
    let mut total = 0u64;
    let mut prefix: Option<String> = None;
    let mut in_section = false;
    loop {
        buf.clear();
        let n = reader.read_until(b'\n', &mut buf).ok()?;
        if n == 0 {
            break;
        }
        total += n as u64;
        if total > MAX_NPMRC_BYTES {
            return None;
        }
        let line = String::from_utf8_lossy(&buf);
        let line = line.trim_start_matches('\u{feff}').trim();
        if line.starts_with('[') {
            in_section = true;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        if in_section || key.trim() != "prefix" {
            continue;
        }
        prefix = Some(unquote_npmrc_value(value.trim()));
    }
    let prefix = PathBuf::from(prefix?);
    (prefix.is_absolute() && !prefix.to_string_lossy().contains("${")).then_some(prefix)
}

/// `"x"` or `'x'` gives `x` (text after the closing quote is a comment); an unquoted value ends
/// at the first `;` or `#`.
fn unquote_npmrc_value(value: &str) -> String {
    for quote in ['"', '\''] {
        if let Some(rest) = value.strip_prefix(quote) {
            return rest.split(quote).next().unwrap_or("").to_string();
        }
    }
    value
        .split([';', '#'])
        .next()
        .unwrap_or("")
        .trim()
        .to_string()
}

/// `vX.Y.Z` / `X.Y.Z` as a sortable triple; anything else is not a node version directory.
fn parse_node_version(name: &str) -> Option<[u64; 3]> {
    let name = name.strip_prefix('v').unwrap_or(name);
    let mut parts = name.split('.');
    let mut out = [0u64; 3];
    for slot in &mut out {
        let part = parts.next()?;
        if part.is_empty() || part.len() > 9 || !part.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        *slot = part.parse().ok()?;
    }
    parts.next().is_none().then_some(out)
}

/// Real (not symlink / junction) version directories directly below `installs`, newest
/// first, at most [`MAX_NVM_VERSIONS`]. Only directory names are read.
fn nvm_version_dirs(installs: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(installs) else {
        return Vec::new();
    };
    let mut found: Vec<([u64; 3], PathBuf)> = entries
        .filter_map(Result::ok)
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .filter_map(|e| {
            let version = parse_node_version(e.file_name().to_str()?)?;
            Some((version, e.path()))
        })
        .collect();
    found.sort_by(|a, b| b.0.cmp(&a.0));
    found.truncate(MAX_NVM_VERSIONS);
    found.into_iter().map(|(_, p)| p).collect()
}

/// Looks for the known agents (npm packages below the npm global roots, standalone binaries on
/// absolute `PATH` entries and vendor install directories). Reads files only; runs no
/// programs. An npm agent needs a `node`, so it is skipped when none is found on an absolute
/// `PATH` entry. Several installs of the same agent become several candidates with ids
/// `claude`, `claude-2`, ...; the user picks. Candidates that would fail
/// [`AdapterConfig::validate`] are dropped.
pub fn discover(env: &DiscoverEnv) -> Vec<Candidate> {
    discover_for(env, cfg!(windows))
}

/// `env` without the relative entries and, when `windows`, without the network-share entries.
fn usable_env(env: &DiscoverEnv, windows: bool) -> DiscoverEnv {
    DiscoverEnv {
        npm_global_roots: usable_dirs(&env.npm_global_roots, windows),
        path_dirs: usable_dirs(&env.path_dirs, windows),
        agent_bin_dirs: usable_dirs(&env.agent_bin_dirs, windows),
    }
}

fn discover_for(env: &DiscoverEnv, windows: bool) -> Vec<Candidate> {
    let DiscoverEnv {
        npm_global_roots: roots,
        path_dirs,
        agent_bin_dirs: bin_dirs,
    } = usable_env(env, windows);
    let node = find_node(&path_dirs);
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
                permission_mode: known.permission_mode.map(str::to_string),
                client_fs: false,
                terms_ack_version: None,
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
                for root in &roots {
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
                let dirs = path_dirs.iter().chain(&bin_dirs);
                for dir in dirs {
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
    use crate::adapters::{
        is_antigravity_id, AdapterFile, ADAPTER_FILE_VERSION, ANTIGRAVITY_MIN_VERSION,
    };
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
            "LOCALAPPDATA" => Some("/home/u v/local".into()),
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
        assert_eq!(
            env.agent_bin_dirs,
            [
                PathBuf::from("/home/u v/.grok/bin"),
                PathBuf::from("/home/u v/.gemini/bin"),
            ]
        );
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
                PathBuf::from("D:\\npm-global").join("node_modules"),
                PathBuf::from("C:\\Users\\測試 user\\AppData\\Roaming")
                    .join("npm")
                    .join("node_modules"),
            ]
        );
        assert!(env.path_dirs.is_empty());
        assert!(
            env.agent_bin_dirs.is_empty(),
            "no USERPROFILE, no vendor dir"
        );
        let home = PathBuf::from("C:\\Users\\測試 user");
        let env = DiscoverEnv::from_vars(true, |name| {
            (name == "USERPROFILE").then(|| home.clone().into())
        });
        let mut dirs = vec![
            home.join(".grok").join("bin"),
            home.join(".gemini").join("bin"),
        ];
        assert_eq!(env.agent_bin_dirs, dirs);
        let local = home.join("AppData").join("Local");
        let env = DiscoverEnv::from_vars(true, |name| match name {
            "USERPROFILE" => Some(home.clone().into()),
            "LOCALAPPDATA" => Some(local.clone().into()),
            _ => None,
        });
        dirs.push(local.join("agy").join("bin"));
        assert_eq!(env.agent_bin_dirs, dirs);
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

    fn agy_name() -> &'static str {
        if cfg!(windows) {
            "agy.exe"
        } else {
            "agy"
        }
    }

    #[test]
    fn antigravity_is_an_executable_in_default_mode_and_works_without_node() {
        let tmp = Tmp::new();
        let program = tmp.write(&format!("vendor/{}", agy_name()), "");
        let env = DiscoverEnv {
            npm_global_roots: vec![],
            path_dirs: vec![tmp.0.join("empty")],
            agent_bin_dirs: vec![tmp.0.join("vendor")],
        };
        let found = discover(&env);
        assert_eq!(found.len(), 1, "{found:?}");
        let c = &found[0].suggested;
        assert_eq!(c.id, "antigravity");
        assert!(c.label.contains("agy"), "{}", c.label);
        assert_eq!(c.args, ["acp"]);
        assert_eq!(c.auth_env_names, ["GEMINI_API_KEY"]);
        assert_eq!(c.permission_mode.as_deref(), Some("default"));
        assert!(!c.client_fs);
        assert_eq!(c.validate(), Ok(()));
        assert_eq!(
            c.launch,
            Launch::Executable {
                program: dunce::canonicalize(program).unwrap()
            }
        );
        assert_eq!(c.to_command(tmp.0.clone()).args, ["acp"]);
    }

    #[test]
    fn agy_on_path_and_in_a_vendor_dir_is_listed_once_per_file() {
        let tmp = Tmp::new();
        tmp.write(&format!("a/{}", agy_name()), "");
        tmp.write(&format!("b/{}", agy_name()), "");
        let mut env = DiscoverEnv {
            npm_global_roots: vec![],
            path_dirs: vec![tmp.0.join("a")],
            agent_bin_dirs: vec![],
        };
        let ids = |env: &DiscoverEnv| -> Vec<String> {
            discover(env).into_iter().map(|c| c.suggested.id).collect()
        };
        assert_eq!(ids(&env), ["antigravity"]);
        env.agent_bin_dirs = vec![tmp.0.join("a"), tmp.0.join("b")];
        assert_eq!(ids(&env), ["antigravity", "antigravity-2"]);
    }

    /// P3-12: a suggestion must be an entry the launch rules accept, under a built-in id, and
    /// must not count as the user's confirmation of the terms.
    #[test]
    fn every_agy_suggestion_keeps_the_launch_rules_and_is_unconfirmed() {
        let tmp = Tmp::new();
        tmp.write(&format!("a/{}", agy_name()), "");
        tmp.write(&format!("b/{}", agy_name()), "");
        let env = DiscoverEnv {
            npm_global_roots: vec![],
            path_dirs: vec![tmp.0.join("a")],
            agent_bin_dirs: vec![tmp.0.join("b")],
        };
        let configs: Vec<_> = discover(&env).into_iter().map(|c| c.suggested).collect();
        assert_eq!(configs.len(), 2, "{configs:?}");
        for (config, id) in configs.iter().zip(["antigravity", "antigravity-2"]) {
            assert_eq!(config.id, id);
            assert!(is_antigravity_id(&config.id));
            assert_eq!(config.args.first().map(String::as_str), Some("acp"));
            assert_eq!(config.permission_mode.as_deref(), Some("default"));
            assert_eq!(config.validate(), Ok(()));
            assert_eq!(config.check_launch_rules(), Ok(()));
            assert_eq!(config.terms_ack_version, None);
            assert!(!config.terms_acknowledged());
            let json = serde_json::to_value(config).unwrap();
            assert!(json.get("terms_ack_version").is_none(), "{json}");
        }
        let file = AdapterFile {
            version: ADAPTER_FILE_VERSION,
            adapters: configs,
        };
        assert_eq!(file.validate(), Ok(()));
    }

    /// The note is the only version text of discovery; it follows the enforced minimum.
    #[test]
    fn the_agy_note_names_the_enforced_minimum_version() {
        let tmp = Tmp::new();
        tmp.write(&format!("a/{}", agy_name()), "");
        let env = DiscoverEnv {
            npm_global_roots: vec![],
            path_dirs: vec![tmp.0.join("a")],
            agent_bin_dirs: vec![],
        };
        let source = discover(&env).remove(0).source;
        let v = ANTIGRAVITY_MIN_VERSION;
        let needs = format!("needs agy >= {}.{}.{};", v.major, v.minor, v.patch);
        assert!(source.contains(&needs), "{source}");
        assert!(
            source.contains("checked by the connection test and at every task launch"),
            "{source}"
        );
        assert!(!source.contains("not checked"), "{source}");
    }

    #[test]
    fn agy_is_never_offered_as_gemini() {
        let tmp = Tmp::new();
        let gemini_exe = if cfg!(windows) {
            "gemini.exe"
        } else {
            "gemini"
        };
        tmp.write(&format!(".gemini/bin/{}", agy_name()), "");
        tmp.write(&format!(".gemini/bin/{gemini_exe}"), "");
        tmp.write("g/node_modules/x", "");
        let mut env = env_for(&tmp, &["g/node_modules"]);
        env.agent_bin_dirs = vec![tmp.0.join(".gemini").join("bin")];
        let ids: Vec<_> = discover(&env).into_iter().map(|c| c.suggested.id).collect();
        assert_eq!(ids, ["antigravity"]);

        install_gemini(&tmp, "g/node_modules", "bundle/gemini.js");
        let found = discover(&env);
        let ids: Vec<_> = found.iter().map(|c| c.suggested.id.as_str()).collect();
        assert_eq!(ids, ["gemini", "antigravity"]);
        assert!(matches!(
            &found[0].suggested.launch,
            Launch::NodeScript { script, .. } if script.ends_with("gemini.js")
        ));
        assert!(matches!(
            &found[1].suggested.launch,
            Launch::Executable { program } if program.ends_with(agy_name())
        ));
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
    fn install_pkg(tmp: &Tmp, root: &str, package: &str, bin: &str, version: &str) {
        let bin_name = match package {
            "@google/gemini-cli" => "gemini",
            other => other.rsplit('/').next().unwrap(),
        };
        tmp.write(
            &format!("{root}/{package}/package.json"),
            &format!(
                r#"{{"name":"{package}","version":"{version}","bin":{{"{bin_name}":"{bin}"}}}}"#
            ),
        );
        tmp.write(&format!("{root}/{package}/{bin}"), "");
    }

    fn owner_pkgs(tmp: &Tmp, root: &str, gemini: &str) {
        install_pkg(
            tmp,
            root,
            "@agentclientprotocol/claude-agent-acp",
            "dist/index.js",
            "0.107.0",
        );
        install_pkg(
            tmp,
            root,
            "@agentclientprotocol/codex-acp",
            "dist/index.js",
            "2.6.0",
        );
        install_pkg(tmp, root, "@google/gemini-cli", "bundle/gemini.js", gemini);
    }

    /// `from_vars` with a fake environment; `home` fills the host's home variable.
    fn vars(
        windows: bool,
        tmp: &Tmp,
        pairs: &[(&str, &str)],
        home: Option<&str>,
        path: &[&str],
    ) -> DiscoverEnv {
        let home_name = if windows { "USERPROFILE" } else { "HOME" };
        let path_value = std::env::join_paths(path.iter().map(|d| tmp.0.join(d))).unwrap();
        let pairs: Vec<(String, OsString)> = pairs
            .iter()
            .map(|(k, v)| ((*k).to_string(), tmp.0.join(v).into_os_string()))
            .chain(home.map(|h| (home_name.to_string(), tmp.0.join(h).into_os_string())))
            .chain([("PATH".to_string(), path_value)])
            .collect();
        DiscoverEnv::from_vars(windows, move |name| {
            pairs
                .iter()
                .find(|(k, _)| k == name)
                .map(|(_, v)| v.clone())
        })
    }

    fn summary(found: &[Candidate]) -> Vec<(String, String)> {
        found
            .iter()
            .map(|c| (c.suggested.id.clone(), c.suggested.label.clone()))
            .collect()
    }

    /// The owner's machine: Node from nvm-windows (global prefix `nvm\installs\v24.21.0`, the
    /// PATH node is a shim in `nvm\.shim`), an old Gemini CLI under `%APPDATA%\npm`.
    #[test]
    fn nvm_installs_and_appdata_are_both_listed() {
        let tmp = Tmp::new();
        tmp.write(&format!("nvm/.shim/{}", node_name()), "");
        owner_pkgs(&tmp, "nvm/installs/v24.21.0/node_modules", "0.60.0");
        install_pkg(
            &tmp,
            "roaming/npm/node_modules",
            "@google/gemini-cli",
            "bundle/gemini.js",
            "0.44.0",
        );
        let env = vars(
            true,
            &tmp,
            &[("NVM_HOME", "nvm"), ("APPDATA", "roaming")],
            None,
            &["nvm/.shim"],
        );
        let found = discover(&env);
        let got = summary(&found);
        let ids: Vec<_> = got.iter().map(|(i, _)| i.as_str()).collect();
        assert_eq!(ids, ["claude", "codex", "gemini", "gemini-2"], "{got:?}");
        assert!(got[2].1.contains("0.60.0"), "{got:?}");
        assert!(got[3].1.contains("0.44.0"), "{got:?}");
        assert!(
            found[2].source.contains("v24.21.0"),
            "{:?}",
            found[2].source
        );
        assert!(found[3].source.contains("roaming"), "{:?}", found[3].source);
    }

    #[test]
    fn nvm_versions_are_newest_first_and_only_real_version_dirs() {
        let tmp = Tmp::new();
        tmp.write(&format!("bin/{}", node_name()), "");
        for (dir, version) in [
            ("v22.9.0", "1.0.0"),
            ("v24.21.0", "2.0.0"),
            ("v9.1.0", "3.0.0"),
        ] {
            install_pkg(
                &tmp,
                &format!("nvm/installs/{dir}/node_modules"),
                "@agentclientprotocol/codex-acp",
                "dist/index.js",
                version,
            );
        }
        // Not version directories, or not directories at all.
        for dir in ["latest", "v24.21", "v24.21.0.1", "v1.x.0", "v-1.0.0"] {
            install_pkg(
                &tmp,
                &format!("nvm/installs/{dir}/node_modules"),
                "@agentclientprotocol/codex-acp",
                "dist/index.js",
                "9.9.9",
            );
        }
        tmp.write("nvm/installs/v30.0.0", "a file, not a directory");
        let listed = nvm_version_dirs(&tmp.0.join("nvm").join("installs"));
        assert!(
            listed.iter().all(|d| !d.ends_with("v30.0.0")),
            "a file named like a version is not a version directory: {listed:?}"
        );
        let env = vars(true, &tmp, &[("NVM_HOME", "nvm")], None, &["bin"]);
        let got = summary(&discover(&env));
        let versions: Vec<_> = got.iter().map(|(_, l)| l.as_str()).collect();
        assert_eq!(got.len(), 3, "{got:?}");
        assert!(versions[0].contains("2.0.0"), "{got:?}");
        assert!(versions[1].contains("1.0.0"), "{got:?}");
        assert!(versions[2].contains("3.0.0"), "{got:?}");
    }

    #[test]
    fn at_most_32_nvm_versions_are_searched() {
        let tmp = Tmp::new();
        for minor in 0..40 {
            tmp.write(&format!("nvm/installs/v20.{minor}.0/x"), "");
        }
        let dirs = nvm_version_dirs(&tmp.0.join("nvm").join("installs"));
        assert_eq!(dirs.len(), MAX_NVM_VERSIONS);
        assert!(dirs[0].ends_with("v20.39.0"), "{dirs:?}");
    }

    #[test]
    fn nvm_symlink_node_modules_is_a_root() {
        let tmp = Tmp::new();
        tmp.write(&format!("bin/{}", node_name()), "");
        owner_pkgs(&tmp, "nodejs/node_modules", "0.60.0");
        let env = vars(true, &tmp, &[("NVM_SYMLINK", "nodejs")], None, &["bin"]);
        assert_eq!(discover(&env).len(), 3);
    }

    /// A directory created under the current directory and removed on drop; the test only
    /// reads the current directory and never changes it.
    struct RelDir(PathBuf);

    impl Drop for RelDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn relative_nvm_variables_are_ignored() {
        let name = format!("agentdock-rel-nvm-{}", std::process::id());
        let rel = RelDir(std::env::current_dir().unwrap().join(&name));
        std::fs::create_dir_all(rel.0.join("installs").join("v1.0.0")).unwrap();
        let env = DiscoverEnv::from_vars(true, |var| match var {
            "NVM_HOME" | "NVM_SYMLINK" => Some(name.clone().into()),
            _ => None,
        });
        assert!(env.npm_global_roots.is_empty(), "{env:?}");
    }

    #[test]
    fn nvm_variables_do_nothing_off_windows() {
        let env = DiscoverEnv::from_vars(false, |name| match name {
            "NVM_HOME" | "NVM_SYMLINK" => Some("/nvm".into()),
            _ => None,
        });
        assert!(
            env.npm_global_roots.iter().all(|r| !r.starts_with("/nvm")),
            "{env:?}"
        );
    }

    #[test]
    fn user_npmrc_prefix_is_a_root() {
        let tmp = Tmp::new();
        tmp.write(&format!("bin/{}", node_name()), "");
        owner_pkgs(&tmp, &root_name(&tmp, "custom prefix"), "0.60.0");
        let prefix = tmp.0.join("custom prefix");
        tmp.write("home/.npmrc", &format!("prefix={}\n", prefix.display()));
        let windows = cfg!(windows);
        let env = vars(windows, &tmp, &[], Some("home"), &["bin"]);
        assert_eq!(env.npm_global_roots[0], root_for_prefix(windows, &prefix));
        assert_eq!(discover(&env).len(), 3);
    }

    /// `<tmp>/<prefix>/node_modules` on Windows, `<tmp>/<prefix>/lib/node_modules` elsewhere,
    /// relative to `tmp` (the form `install_pkg` wants).
    fn root_name(_tmp: &Tmp, prefix: &str) -> String {
        if cfg!(windows) {
            format!("{prefix}/node_modules")
        } else {
            format!("{prefix}/lib/node_modules")
        }
    }

    #[test]
    fn node_prefix_etc_npmrc_prefix_and_node_prefix_are_roots() {
        let tmp = Tmp::new();
        tmp.write(&format!("bin/{}", node_name()), "");
        let windows = cfg!(windows);
        // The node prefix is `bin` on Windows and the parent of `bin` elsewhere.
        let node_prefix = if windows { "bin" } else { "." };
        let own = if windows {
            "bin/node_modules".to_string()
        } else {
            "lib/node_modules".to_string()
        };
        install_pkg(
            &tmp,
            &own,
            "@agentclientprotocol/claude-agent-acp",
            "dist/index.js",
            "1.0.0",
        );
        owner_pkgs(&tmp, &root_name(&tmp, "elsewhere"), "0.60.0");
        let elsewhere = tmp.0.join("elsewhere");
        tmp.write(
            &format!("{node_prefix}/etc/npmrc"),
            &format!("prefix={}\n", elsewhere.display()),
        );
        let env = vars(windows, &tmp, &[], None, &["bin"]);
        let roots = &env.npm_global_roots;
        assert_eq!(roots[0], root_for_prefix(windows, &elsewhere), "{roots:?}");
        assert!(
            roots[1].ends_with(own.replace('/', std::path::MAIN_SEPARATOR_STR)),
            "{roots:?}"
        );
        let ids: Vec<_> = discover(&env).into_iter().map(|c| c.suggested.id).collect();
        assert_eq!(ids, ["claude", "claude-2", "codex", "gemini"]);
    }

    #[test]
    fn npmrc_prefix_reads_only_the_prefix_line() {
        let tmp = Tmp::new();
        let abs = tmp.0.join("p");
        // The accepted line comes first; every later line must leave it alone.
        let file = tmp.write(
            ".npmrc",
            &format!(
                "  prefix  =  \"{good}\"  \n; prefix={bad}\n# prefix={bad}\n//host/:prefix={bad}\nprefix_x={bad}\nPREFIX={bad}\n",
                bad = tmp.0.join("bad").display(),
                good = abs.display()
            ),
        );
        assert_eq!(npmrc_prefix(&file), Some(abs.clone()));
        // The last of several `prefix` lines wins (npm's own precedence inside one file).
        let file = tmp.write(
            "two/.npmrc",
            &format!(
                "prefix={}\nprefix={}\n",
                tmp.0.join("a").display(),
                abs.display()
            ),
        );
        assert_eq!(npmrc_prefix(&file), Some(abs));
    }

    #[test]
    fn npmrc_prefix_refuses_relative_expanding_or_oversized_values() {
        let tmp = Tmp::new();
        for (name, content) in [
            ("rel", "prefix=npm-global\n".to_string()),
            ("tilde", "prefix=~/npm\n".to_string()),
            ("env", format!("prefix={}/${{X}}\n", tmp.0.display())),
            ("empty", "prefix=\n".to_string()),
            ("none", "cache=C:\\x\n".to_string()),
            (
                "big",
                format!("{}prefix={}\n", " ".repeat(70 * 1024), tmp.0.display()),
            ),
            (
                "big tail",
                format!("prefix={}\n{}", tmp.0.display(), "# x\n".repeat(20 * 1024)),
            ),
        ] {
            let file = tmp.write(name, &content);
            assert_eq!(npmrc_prefix(&file), None, "{name}");
        }
        assert_eq!(npmrc_prefix(&tmp.0.join("missing")), None);
    }

    /// A registry token in the same file is never read into a value, a root, a candidate or
    /// a `Debug` rendering.
    #[test]
    fn npmrc_auth_token_is_never_kept() {
        let tmp = Tmp::new();
        tmp.write(&format!("bin/{}", node_name()), "");
        owner_pkgs(&tmp, &root_name(&tmp, "custom"), "0.60.0");
        let prefix = tmp.0.join("custom");
        let secret = "npm_SECRETTOKENVALUE0123456789";
        tmp.write(
            "home/.npmrc",
            &format!(
                "//registry.npmjs.org/:_authToken={secret}\n_auth={secret}\nprefix={}\n//other/:_authToken={secret}\n",
                prefix.display()
            ),
        );
        let windows = cfg!(windows);
        let env = vars(windows, &tmp, &[], Some("home"), &["bin"]);
        let found = discover(&env);
        assert_eq!(found.len(), 3);
        let rendered = format!("{env:?}{found:?}");
        assert!(!rendered.contains(secret), "{rendered}");
        // Only a token: no root at all.
        let only = tmp.write("only/.npmrc", &format!("//r/:_authToken={secret}\n"));
        assert_eq!(npmrc_prefix(&only), None);
    }

    #[test]
    fn relative_home_does_not_read_a_relative_npmrc() {
        let name = format!("agentdock-rel-home-{}", std::process::id());
        let rel = RelDir(std::env::current_dir().unwrap().join(&name));
        let abs = std::env::temp_dir().join("agentdock-never-a-root");
        std::fs::create_dir_all(&rel.0).unwrap();
        std::fs::write(rel.0.join(".npmrc"), format!("prefix={}\n", abs.display())).unwrap();
        let env = DiscoverEnv::from_vars(cfg!(windows), |var| {
            (var == "USERPROFILE" || var == "HOME").then(|| name.clone().into())
        });
        assert!(
            !env.npm_global_roots.iter().any(|r| r.starts_with(&abs)),
            "{env:?}"
        );
    }
    #[test]
    fn npmrc_prefix_understands_bom_quotes_and_inline_comments() {
        let tmp = Tmp::new();
        let abs = tmp.0.join("p q");
        let shown = abs.display();
        for (name, content) in [
            ("bom", format!("\u{feff}prefix={shown}\n")),
            ("double", format!("prefix=\"{shown}\"\n")),
            ("single", format!("prefix='{shown}'\n")),
            ("quoted comment", format!("prefix='{shown}' ; why\n")),
            ("semicolon", format!("prefix={shown} ; why\n")),
            ("hash", format!("prefix={shown} # why\n")),
            ("crlf", format!("cache=x\r\nprefix={shown}\r\n")),
        ] {
            let file = tmp.write(name, &content);
            assert_eq!(npmrc_prefix(&file), Some(abs.clone()), "{name}");
        }
    }

    #[test]
    fn npm_config_prefix_comes_before_the_npmrc_and_userconfig_replaces_the_home_file() {
        let tmp = Tmp::new();
        let windows = cfg!(windows);
        let (home_prefix, rc_prefix) = (tmp.0.join("from home"), tmp.0.join("from rc"));
        tmp.write(
            "home/.npmrc",
            &format!("prefix={}\n", home_prefix.display()),
        );
        tmp.write("custom.rc", &format!("prefix={}\n", rc_prefix.display()));
        let env = vars(
            windows,
            &tmp,
            &[("NPM_CONFIG_PREFIX", "env prefix")],
            Some("home"),
            &[],
        );
        assert_eq!(
            env.npm_global_roots[0],
            root_for_prefix(windows, &tmp.0.join("env prefix"))
        );
        assert_eq!(
            env.npm_global_roots[1],
            root_for_prefix(windows, &home_prefix)
        );
        let env = vars(
            windows,
            &tmp,
            &[("NPM_CONFIG_USERCONFIG", "custom.rc")],
            Some("home"),
            &[],
        );
        assert_eq!(
            env.npm_global_roots[0],
            root_for_prefix(windows, &rc_prefix)
        );
        assert!(!env
            .npm_global_roots
            .contains(&root_for_prefix(windows, &home_prefix)));
    }

    #[test]
    fn network_share_paths_are_recognized() {
        for remote in [
            "\\\\server\\share\\npm",
            "\\\\?\\UNC\\server\\share",
            "//server/share",
        ] {
            assert!(is_remote_path(Path::new(remote)), "{remote}");
        }
        for local in ["C:\\npm", "\\\\?\\C:\\npm", "D:/npm"] {
            assert!(!is_remote_path(Path::new(local)), "{local}");
        }
    }

    /// `\\server\share` is only an absolute path on Windows, so the end-to-end checks run there
    /// (the CI `rust-windows` job); the recognizer above is tested everywhere.
    #[cfg(windows)]
    #[test]
    fn network_share_prefix_nvm_home_and_symlink_are_never_read() {
        let tmp = Tmp::new();
        tmp.write("home/.npmrc", "prefix=\\\\server\\share\\npm\n");
        let env = DiscoverEnv::from_vars(true, |name| match name {
            "USERPROFILE" => Some(tmp.0.join("home").into_os_string()),
            "NVM_HOME" => Some("\\\\server\\share\\nvm".into()),
            "NVM_SYMLINK" => Some("\\\\?\\UNC\\server\\share\\nodejs".into()),
            _ => None,
        });
        assert!(env.npm_global_roots.is_empty(), "{env:?}");
    }

    /// A user config on a network share is skipped and the home `.npmrc` is used instead.
    #[cfg(windows)]
    #[test]
    fn network_share_userconfig_falls_back_to_the_home_npmrc() {
        let tmp = Tmp::new();
        let ok = tmp.0.join("ok");
        tmp.write("home/.npmrc", &format!("prefix={}\n", ok.display()));
        let env = DiscoverEnv::from_vars(true, |name| match name {
            "USERPROFILE" => Some(tmp.0.join("home").into_os_string()),
            "NPM_CONFIG_USERCONFIG" => Some("\\\\server\\share\\.npmrc".into()),
            _ => None,
        });
        assert_eq!(env.npm_global_roots, [ok.join("node_modules")], "{env:?}");
    }

    /// Directory link: a junction on Windows (no privilege needed), a symlink elsewhere.
    /// Returns false when it cannot be made and `AGENTDOCK_ALLOW_SYMLINK_SKIP=1` asks to skip.
    fn link_dir(target: &Path, link: &Path) -> bool {
        #[cfg(windows)]
        let made = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(link)
            .arg(target)
            .output()
            .map(|o| o.status.success())
            .map_err(|e| e.to_string());
        #[cfg(not(windows))]
        let made = std::os::unix::fs::symlink(target, link)
            .map(|()| true)
            .map_err(|e| e.to_string());
        match made {
            Ok(true) => true,
            other if std::env::var("AGENTDOCK_ALLOW_SYMLINK_SKIP").as_deref() == Ok("1") => {
                eprintln!("SKIPPED (directory link): {other:?} (AGENTDOCK_ALLOW_SYMLINK_SKIP=1)");
                false
            }
            other => panic!("cannot create a directory link ({other:?}); set AGENTDOCK_ALLOW_SYMLINK_SKIP=1 to skip"),
        }
    }

    #[test]
    fn linked_nvm_version_dirs_are_not_followed() {
        let tmp = Tmp::new();
        tmp.write("real/v1.0.0/node_modules/x", "");
        tmp.write("nvm/installs/v2.0.0/x", "");
        std::fs::create_dir_all(tmp.0.join("nvm/installs")).unwrap();
        if !link_dir(
            &tmp.0.join("real/v1.0.0"),
            &tmp.0.join("nvm/installs/v99.0.0"),
        ) {
            return;
        }
        let dirs = nvm_version_dirs(&tmp.0.join("nvm").join("installs"));
        assert_eq!(dirs.len(), 1, "{dirs:?}");
        assert!(dirs[0].ends_with("v2.0.0"), "{dirs:?}");
    }

    #[test]
    fn nvm_home_is_found_from_the_shim_directory_without_nvm_home() {
        let tmp = Tmp::new();
        tmp.write("nvm/nvm.exe", "");
        tmp.write(&format!("nvm/.shim/{}", node_name()), "");
        owner_pkgs(&tmp, "nvm/installs/v24.21.0/node_modules", "0.60.0");
        let env = vars(true, &tmp, &[], None, &["nvm/.shim"]);
        assert_eq!(discover(&env).len(), 3, "{env:?}");
        // Not named like the nvm shim directory, or no `installs` next to it: nothing.
        tmp.write(&format!("other/bin/{}", node_name()), "");
        owner_pkgs(&tmp, "other/installs/v1.0.0/node_modules", "1.0.0");
        let env = vars(true, &tmp, &[], None, &["other/bin"]);
        assert!(discover(&env).is_empty(), "{env:?}");
        tmp.write(&format!("bare/.shim/{}", node_name()), "");
        let env = vars(true, &tmp, &[], None, &["bare/.shim"]);
        assert!(
            env.npm_global_roots
                .iter()
                .all(|r| !r.to_string_lossy().contains("installs")),
            "{env:?}"
        );
    }

    #[test]
    fn nvm_home_is_found_through_a_nodejs_junction() {
        let tmp = Tmp::new();
        tmp.write("nvm/nvm.exe", "");
        tmp.write(&format!("nvm/.shim/{}", node_name()), "");
        owner_pkgs(&tmp, "nvm/installs/v24.21.0/node_modules", "0.60.0");
        if !link_dir(&tmp.0.join("nvm/.shim"), &tmp.0.join("nvm/.nodejs")) {
            return;
        }
        let env = vars(true, &tmp, &[], None, &["nvm/.nodejs"]);
        assert_eq!(discover(&env).len(), 3, "{env:?}");
    }

    #[test]
    fn an_explicit_nvm_home_is_not_overridden_by_the_shim_fallback() {
        let tmp = Tmp::new();
        tmp.write(&format!("nvm/.shim/{}", node_name()), "");
        tmp.write("nvm/installs/v1.0.0/x", "");
        std::fs::create_dir_all(tmp.0.join("empty/installs/v2.0.0")).unwrap();
        let env = vars(true, &tmp, &[("NVM_HOME", "empty")], None, &["nvm/.shim"]);
        let nvm_roots: Vec<_> = env
            .npm_global_roots
            .iter()
            .filter(|r| r.to_string_lossy().contains("installs"))
            .collect();
        assert_eq!(nvm_roots.len(), 1, "{env:?}");
        assert!(nvm_roots[0].to_string_lossy().contains("v2.0.0"), "{env:?}");
    }
    #[test]
    fn usable_dirs_drops_relative_and_network_entries_only_where_asked() {
        let local = std::env::temp_dir().join("agentdock-usable");
        let dirs = [
            local.clone(),
            PathBuf::from("rel"),
            PathBuf::from("\\\\server\\share\\npm"),
            PathBuf::from("\\\\?\\UNC\\server\\share"),
        ];
        assert_eq!(usable_dirs(&dirs, true), std::slice::from_ref(&local));
        // Without the Windows flag only relative entries go.
        assert!(!usable_dirs(&dirs, false).contains(&PathBuf::from("rel")));
        assert!(usable_dirs(&dirs, false).contains(&local));
    }

    #[test]
    fn from_vars_never_keeps_a_network_share_from_any_setting() {
        let env = DiscoverEnv::from_vars(true, |name| match name {
            "NPM_CONFIG_PREFIX" | "USERPROFILE" => Some("\\\\server\\share\\x".into()),
            "APPDATA" | "LOCALAPPDATA" => Some("\\/server\\share\\x".into()),
            "PATH" => Some("/\\server\\share\\bin".into()),
            _ => None,
        });
        assert!(env.npm_global_roots.is_empty(), "{env:?}");
        assert!(env.path_dirs.is_empty(), "{env:?}");
        assert!(env.agent_bin_dirs.is_empty(), "{env:?}");
    }

    #[test]
    fn an_arbitrary_shim_directory_is_not_an_nvm_home() {
        let tmp = Tmp::new();
        tmp.write(&format!("other/.shim/{}", node_name()), "");
        owner_pkgs(&tmp, "other/installs/v24.21.0/node_modules", "0.60.0");
        let env = vars(true, &tmp, &[], None, &["other/.shim"]);
        assert!(
            env.npm_global_roots
                .iter()
                .all(|r| !r.to_string_lossy().contains("installs")),
            "{env:?}"
        );
        // With `settings.txt` instead of `nvm.exe` it is nvm.
        tmp.write("other/settings.txt", "");
        let env = vars(true, &tmp, &[], None, &["other/.shim"]);
        assert_eq!(discover(&env).len(), 3, "{env:?}");
    }

    #[test]
    fn npmrc_prefix_ignores_everything_after_a_section_header() {
        let tmp = Tmp::new();
        let abs = tmp.0.join("p");
        let bad = tmp.0.join("bad");
        let before = tmp.write(
            "before",
            &format!(
                "prefix={}\n[section]\nprefix={}\n",
                abs.display(),
                bad.display()
            ),
        );
        assert_eq!(npmrc_prefix(&before), Some(abs));
        let after = tmp.write("after", &format!("[section]\nprefix={}\n", bad.display()));
        assert_eq!(npmrc_prefix(&after), None);
    }

    /// A FIFO named like an npmrc must not block discovery.
    #[cfg(unix)]
    #[test]
    fn a_fifo_npmrc_does_not_hang_discovery() {
        let tmp = Tmp::new();
        let fifo = tmp.0.join("fifo.npmrc");
        let made = std::process::Command::new("mkfifo").arg(&fifo).status();
        if !made.is_ok_and(|s| s.success()) {
            assert_eq!(
                std::env::var("AGENTDOCK_ALLOW_SYMLINK_SKIP").as_deref(),
                Ok("1"),
                "mkfifo unavailable"
            );
            eprintln!("SKIPPED (mkfifo unavailable) (AGENTDOCK_ALLOW_SYMLINK_SKIP=1)");
            return;
        }
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(npmrc_prefix(&fifo));
        });
        let got = rx
            .recv_timeout(std::time::Duration::from_secs(10))
            .expect("npmrc_prefix hung on a FIFO");
        assert_eq!(got, None);
    }
    #[test]
    fn is_remote_path_table() {
        for remote in [
            "\\\\server\\share\\x",
            "\\/server\\share\\x",
            "/\\server\\share\\x",
            "//server/share/x",
            "\\\\?\\UNC\\server\\share",
            "\\\\.\\pipe\\x",
            "\\\\?\\GLOBALROOT\\Device\\x",
            "\\\\?\\Volume{1234}\\x",
        ] {
            assert!(is_remote_path(Path::new(remote)), "{remote}");
        }
        for local in [
            "\\\\?\\C:\\x",
            "C:\\x",
            "C:/x",
            "rel\\x",
            "rel/x",
            "/usr/lib",
            "\\x",
            "",
        ] {
            assert!(!is_remote_path(Path::new(local)), "{local}");
        }
    }

    #[test]
    fn node_prefix_refuses_a_network_share_node() {
        assert_eq!(
            node_prefix(true, Path::new("//server/share/node.exe")),
            None
        );
        assert_eq!(
            node_prefix(true, Path::new("C:/nodejs/node.exe")),
            Some(PathBuf::from("C:/nodejs"))
        );
    }

    #[cfg(windows)]
    #[test]
    fn node_prefix_refuses_every_unc_spelling_of_a_node() {
        for node in [
            "\\\\server\\share\\node.exe",
            "\\/server\\share\\node.exe",
            "/\\server\\share\\node.exe",
        ] {
            assert_eq!(node_prefix(true, Path::new(node)), None, "{node}");
        }
        assert_eq!(
            node_prefix(true, Path::new("\\\\?\\C:\\nodejs\\node.exe")),
            Some(PathBuf::from("\\\\?\\C:\\nodejs"))
        );
    }

    #[test]
    fn discover_skips_network_entries_in_every_list_it_is_given() {
        let tmp = Tmp::new();
        install_pkg(
            &tmp,
            "net/node_modules",
            "@agentclientprotocol/claude-agent-acp",
            "dist/index.js",
            "1.0.0",
        );
        let shared = tmp.0.join("net");
        let env = DiscoverEnv {
            npm_global_roots: vec![
                PathBuf::from("\\/server\\share\\node_modules"),
                shared.join("node_modules"),
            ],
            path_dirs: vec![PathBuf::from("/\\server\\share\\bin")],
            agent_bin_dirs: vec![PathBuf::from("\\\\server\\share\\grok")],
        };
        let remote_only = DiscoverEnv {
            npm_global_roots: vec![PathBuf::from("\\/server\\share\\node_modules")],
            ..env.clone()
        };
        // `usable_dirs` removes exactly the network entries when the Windows flag is set.
        assert_eq!(
            usable_dirs(&env.npm_global_roots, true),
            [shared.join("node_modules")].as_slice()
        );
        assert!(usable_dirs(&env.path_dirs, true).is_empty());
        assert!(usable_dirs(&env.agent_bin_dirs, true).is_empty());
        assert!(discover_for(&remote_only, true).is_empty());
        let kept = usable_env(&env, true);
        assert_eq!(kept.npm_global_roots, [shared.join("node_modules")]);
        assert!(
            kept.path_dirs.is_empty() && kept.agent_bin_dirs.is_empty(),
            "{kept:?}"
        );
    }
}
