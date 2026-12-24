//! Adapter configuration (P3-6, ADR-0002 APR-9).
//!
//! The adapter file lives in the app data directory and is **never read from a repository**: an
//! agent can edit repo files, so repo configuration must not choose which program AgentDock
//! launches or loosen its rules. Everything here is checked in Rust; a frontend can only submit
//! a whole [`AdapterFile`] that [`save_adapter_file`] validates again.
//!
//! Two launch methods exist: [`Launch::Executable`] (a real binary) and [`Launch::NodeScript`]
//! (an absolute `node` plus a `.js` file inside a `node_modules` package). The second replaces
//! npm's `.cmd` shim, which AgentDock never starts (P3-2 rejects it, CONVENTIONS §7).

pub mod antigravity;
pub mod discover;
pub mod probe;
pub mod version;

pub use antigravity::{
    check_agent_info, is_antigravity_agent_name, is_antigravity_id, AgentRefusal,
    ANTIGRAVITY_MIN_VERSION, ANTIGRAVITY_TERMS_VERSION,
};
pub use probe::{
    connection_test, AdapterReport, AuthMethodView, ModeStatus, ProbeFailure, ProbeStage,
    PROBE_TIMEOUT, STDERR_TAIL_MAX_BYTES,
};

use std::path::{Component, Path, PathBuf};

use agentdock_process::AgentCommand;
use antigravity::is_antigravity_program;
use serde::{Deserialize, Deserializer, Serialize};

/// Highest adapter file `version` this build understands.
pub const ADAPTER_FILE_VERSION: u32 = 1;
pub const MAX_ADAPTERS: usize = 12;
pub const MAX_ARGS: usize = 32;
pub const MAX_ARG_CHARS: usize = 400;
pub const MAX_LABEL_CHARS: usize = 80;
/// Largest adapter file `load_adapter_file` reads.
pub const MAX_FILE_BYTES: u64 = 256 * 1024;

const MAX_ID_CHARS: usize = 40;
const MAX_AUTH_NAMES: usize = 16;
const MAX_EXTRA_ENV: usize = 32;
const MAX_ENV_VALUE_CHARS: usize = 1024;
/// Ids a user file may not use. `mock` belongs to the built-in test adapter.
const RESERVED_IDS: &[&str] = &["mock"];

/// The only names `extra_env` accepts (fail closed, exact upper-case spelling). They are
/// harmless presentation or logging switches. Names the child already receives from the host
/// (`agentdock_process::env::ENV_ALLOWLIST`: `TERM`, `LANG`, `LC_ALL`, ...) are refused too, so
/// the file cannot override a host value. Anything else, however innocent it looks, is refused:
/// agents read many variables that replace a shell, wrap commands or redirect keyed requests
/// (`CLAUDE_CODE_SHELL`, `CLAUDE_ENV_FILE`, `ANTHROPIC_BASE_URL`, ...), and a denylist cannot
/// keep up with that.
pub const EXTRA_ENV_ALLOWLIST: &[&str] = &[
    "NO_COLOR",
    "FORCE_COLOR",
    "CLICOLOR",
    "CLICOLOR_FORCE",
    "LOG_LEVEL",
    "RUST_LOG",
    "RUST_BACKTRACE",
];

/// Names (upper-cased before comparing) that change which program runs, widen what an agent
/// may do, or redirect configuration, credentials or network traffic. Secrets are covered
/// separately by [`SECRET_SUFFIXES`]: they go in `auth_env_names`.
const FORBIDDEN_NAMES: &[&str] = &[
    // Program lookup and the shell.
    "PATH",
    "PATHEXT",
    "COMSPEC",
    "SYSTEMROOT",
    "WINDIR",
    "SHELL",
    "BASH_ENV",
    "ENV",
    // The agent's notion of "home": config, credentials and trust settings live there.
    "HOME",
    "USERPROFILE",
    "HOMEDRIVE",
    "HOMEPATH",
    "APPDATA",
    "LOCALAPPDATA",
    "PROGRAMDATA",
    "TEMP",
    "TMP",
    "TMPDIR",
    // Make an adapter run another binary, read another config, or skip permission prompts.
    "CODEX_PATH",
    "CODEX_HOME",
    "CLAUDE_CODE_EXECUTABLE",
    "CLAUDE_CONFIG_DIR",
    "CLAUDE_CODE_SHELL",
    "CLAUDE_CODE_SHELL_PREFIX",
    "CLAUDE_ENV_FILE",
    "CLAUDE_CODE_GIT_BASH_PATH",
    "ANTHROPIC_BASE_URL",
    "OPENAI_BASE_URL",
    "GOOGLE_GEMINI_BASE_URL",
    "PSMODULEPATH",
    "INITIAL_AGENT_MODE",
    // Trust store and traffic redirection.
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "ALL_PROXY",
    "NO_PROXY",
    // Same Git / GitHub retargeting set as agentdock-process (CONVENTIONS §6 invariant 5).
    "GH_HOST",
    "GH_REPO",
    "GH_CONFIG_DIR",
    "GH_ENTERPRISE_HOST",
];

pub const MAX_PERMISSION_MODE_CHARS: usize = 128;

/// Mode ids (compared ASCII-case-insensitively) that make an agent stop asking for permission.
/// AgentDock never puts an agent into one of them itself (ADR-0002 APR-11). Only the ids P3-6
/// §11 verified are listed; other adapters' bypass ids are not verified, so this list is not
/// complete (P3-10 §11).
pub const FORBIDDEN_PERMISSION_MODES: &[&str] = &["bypassPermissions", "agent-full-access"];

/// True when `mode` is one of [`FORBIDDEN_PERMISSION_MODES`] (ASCII case-insensitive). Used by
/// adapter validation and by the facade's `set_mode` / `set_mode_config_option`.
pub(crate) fn is_forbidden_permission_mode(mode: &str) -> bool {
    FORBIDDEN_PERMISSION_MODES
        .iter()
        .any(|forbidden| forbidden.eq_ignore_ascii_case(mode))
}

/// The only session mode of the built-in Antigravity entry (owner decision 2026-12-08, P3-12).
pub const ANTIGRAVITY_PERMISSION_MODE: &str = "default";

/// The only argument of the built-in Antigravity entry (owner decision 2026-12-23, P3-12):
/// `agy acp` is its ACP server, and its options can skip permissions or move its settings.
pub const ANTIGRAVITY_ONLY_ARG: &str = "acp";

/// The name of an option that skips permission requests: `--dangerously-skip-permissions`,
/// `--dangerously-bypass-approvals-and-sandbox`, `--allow-dangerously-...`. One leading dash
/// counts too, because Go programs accept it.
fn forbidden_option(arg: &str) -> Option<&str> {
    let name = arg.split('=').next().unwrap_or(arg);
    (name.starts_with('-') && name.to_ascii_lowercase().contains("dangerously")).then_some(name)
}

/// `NODE_OPTIONS`, `NODE_PATH`, `NODE_EXTRA_CA_CERTS`, ... ; loader variables; every `GIT_*`;
/// every `XDG_*` (`XDG_CONFIG_HOME` lets git, gh and other tools read different settings);
/// exported shell functions.
const FORBIDDEN_PREFIXES: &[&str] = &["NODE_", "LD_", "DYLD_", "GIT_", "XDG_", "BASH_FUNC_"];

/// Names that look like secrets. The file is plain text; values come from the host
/// environment through `auth_env_names`, never from this file.
const SECRET_SUFFIXES: &[&str] = &[
    "_KEY",
    "_TOKEN",
    "_SECRET",
    "_PASSWORD",
    "_PASSWD",
    "_CREDENTIALS",
];

/// A value that starts like a well-known credential is refused even under an innocent name.
const SECRET_VALUE_PREFIXES: &[&str] = &[
    "sk-",
    "ghp_",
    "gho_",
    "ghu_",
    "ghs_",
    "ghr_",
    "github_pat_",
    "xoxb-",
    "xoxp-",
    "AKIA",
    "AIza",
    "Bearer ",
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Launch {
    Executable { program: PathBuf },
    NodeScript { node: PathBuf, script: PathBuf },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdapterConfig {
    /// `^[a-z][a-z0-9_-]{0,39}$`; `mock` is reserved.
    pub id: String,
    /// At most 80 characters.
    pub label: String,
    pub launch: Launch,
    /// At most 32 items of at most 400 characters each.
    #[serde(default)]
    pub args: Vec<String>,
    /// Names only; values are copied from the host environment at launch.
    #[serde(default)]
    pub auth_env_names: Vec<String>,
    /// Non-secret pairs, validated against a denylist.
    #[serde(default)]
    pub extra_env: Vec<(String, String)>,
    /// P3-10: the session mode id AgentDock asks the agent for after `session/new` (unset: none
    /// is requested). 1..=128 characters, no control characters, and not one of
    /// [`FORBIDDEN_PERMISSION_MODES`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission_mode: Option<String>,
    /// P4-6a: advertise ACP `fs.readTextFile` / `fs.writeTextFile` for this agent
    /// (`ClientOptions::client_fs`). Default `false`; turn it on only for an agent a spike
    /// showed to use ACP fs for its file tools (P4-6 §11).
    #[serde(default)]
    pub client_fs: bool,
    /// P3-12: the [`ANTIGRAVITY_TERMS_VERSION`] the user confirmed; only
    /// [`terms_acknowledged`](Self::terms_acknowledged) decides whether it counts. A value that
    /// is not a `u32` reads as unset, so one entry never makes the whole file unreadable.
    #[serde(
        default,
        deserialize_with = "u32_or_none",
        skip_serializing_if = "Option::is_none"
    )]
    pub terms_ack_version: Option<u32>,
}

fn u32_or_none<'de, D: Deserializer<'de>>(d: D) -> Result<Option<u32>, D::Error> {
    let value = serde_json::Value::deserialize(d)?;
    Ok(value.as_u64().and_then(|v| u32::try_from(v).ok()))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdapterFile {
    /// Must be [`ADAPTER_FILE_VERSION`].
    pub version: u32,
    /// At most [`MAX_ADAPTERS`].
    pub adapters: Vec<AdapterConfig>,
}

impl AdapterFile {
    pub fn empty() -> Self {
        Self {
            version: ADAPTER_FILE_VERSION,
            adapters: Vec::new(),
        }
    }

    /// Checks everything that does not touch the file system: version, count, ids,
    /// duplicates, arguments and environment. Used when loading, so an agent that was
    /// uninstalled does not make the whole file unreadable. The rules of
    /// [`AdapterConfig::check_launch_rules`] are left out for the same reason.
    pub fn validate_static(&self) -> Result<(), AdapterError> {
        if self.version != ADAPTER_FILE_VERSION {
            return Err(AdapterError::BadVersion);
        }
        if self.adapters.len() > MAX_ADAPTERS {
            return Err(AdapterError::TooMany);
        }
        for (i, adapter) in self.adapters.iter().enumerate() {
            adapter.validate_static()?;
            if self.adapters[..i].iter().any(|a| a.id == adapter.id) {
                return Err(AdapterError::Duplicate(adapter.id.clone()));
            }
        }
        Ok(())
    }

    /// [`validate_static`](Self::validate_static) plus [`AdapterConfig::validate`] for every
    /// adapter (paths must exist).
    pub fn validate(&self) -> Result<(), AdapterError> {
        self.validate_over(&Self::empty())
    }

    /// The check before writing over `on_disk`: like [`validate`](Self::validate), but an entry
    /// that is on disk unchanged may break the launch rules. It is refused when it would run;
    /// refusing it here would stop the user from saving anything else, even one fix at a time.
    fn validate_over(&self, on_disk: &Self) -> Result<(), AdapterError> {
        self.validate_static()?;
        self.adapters.iter().try_for_each(|adapter| {
            if on_disk.adapters.contains(adapter) {
                adapter.check_paths()
            } else {
                adapter.validate()
            }
        })
    }
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum AdapterError {
    #[error("invalid adapter id")]
    BadId,
    #[error("duplicate adapter id {0}")]
    Duplicate(String),
    #[error("too many adapters")]
    TooMany,
    #[error("unsupported adapter file version")]
    BadVersion,
    #[error("{field} must be an absolute path to an existing file")]
    BadPath { field: &'static str },
    #[error("{field} cannot be a .cmd/.bat/.ps1 shim; use node_script or the real executable")]
    Shim { field: &'static str },
    #[error("script must be a .js, .mjs or .cjs file inside a node_modules package")]
    BadScript,
    #[error("invalid argument")]
    BadArg,
    #[error("environment variable {0} is not allowed in extra_env")]
    ForbiddenEnv(String),
    /// `permission_mode` names a mode in which the agent stops asking for permission.
    #[error("this permission mode is not allowed: AgentDock never starts an agent in a mode that skips permission requests")]
    ForbiddenMode,
    /// A custom adapter runs the Antigravity CLI (P3-12).
    #[error("the Antigravity CLI (agy) can only be used with the adapter id antigravity or antigravity-<number>")]
    RequiresBuiltin,
    /// Carries the option name, never its value.
    #[error("argument {0} is not allowed: AgentDock never starts an agent that skips permission requests")]
    ForbiddenArg(String),
    /// The built-in entry of an agent whose arguments AgentDock fixes: anything but exactly
    /// `[required]`, so also every [`Launch::NodeScript`], whose script is an argument too. Named
    /// after the older rule, like its IPC code `adapter_first_arg_fixed`.
    #[error("this agent must be an executable whose only argument is {required}")]
    FirstArgFixed { required: &'static str },
    /// The built-in entry of an agent whose session mode AgentDock fixes.
    #[error("permission_mode of this agent must be {required}")]
    ModeFixed { required: &'static str },
    /// Carries a short reason (an error kind or "invalid JSON"); never a path or file content.
    #[error("could not read adapter file: {0}")]
    Io(String),
}

impl AdapterConfig {
    /// File-system-free checks (see [`AdapterFile::validate_static`]).
    pub fn validate_static(&self) -> Result<(), AdapterError> {
        if !is_valid_id(&self.id) {
            return Err(AdapterError::BadId);
        }
        let label_chars = self.label.chars().count();
        if label_chars == 0
            || label_chars > MAX_LABEL_CHARS
            || self.label.chars().any(char::is_control)
        {
            return Err(AdapterError::BadArg);
        }
        if self.args.len() > MAX_ARGS
            || self
                .args
                .iter()
                .any(|a| a.contains('\0') || a.chars().count() > MAX_ARG_CHARS)
        {
            return Err(AdapterError::BadArg);
        }
        if self.auth_env_names.len() > MAX_AUTH_NAMES || self.extra_env.len() > MAX_EXTRA_ENV {
            return Err(AdapterError::BadArg);
        }
        for name in &self.auth_env_names {
            if !is_plain_env_name(name) || is_forbidden_name(&name.to_ascii_uppercase()) {
                return Err(AdapterError::ForbiddenEnv(name.clone()));
            }
        }
        for (i, (name, value)) in self.extra_env.iter().enumerate() {
            let upper = name.to_ascii_uppercase();
            if !EXTRA_ENV_ALLOWLIST.contains(&name.as_str())
                || agentdock_process::env::ENV_ALLOWLIST
                    .iter()
                    .any(|host| host.eq_ignore_ascii_case(name))
                || is_forbidden_name(&upper)
                || has_secret_suffix(&upper)
                || SECRET_VALUE_PREFIXES.iter().any(|p| value.starts_with(p))
            {
                return Err(AdapterError::ForbiddenEnv(name.clone()));
            }
            if value.contains('\0')
                || value.chars().count() > MAX_ENV_VALUE_CHARS
                || self.extra_env[..i]
                    .iter()
                    .any(|(other, _)| other.eq_ignore_ascii_case(name))
            {
                return Err(AdapterError::BadArg);
            }
        }
        if let Some(mode) = &self.permission_mode {
            let chars = mode.chars().count();
            if chars == 0 || chars > MAX_PERMISSION_MODE_CHARS || mode.chars().any(char::is_control)
            {
                return Err(AdapterError::BadArg);
            }
            if is_forbidden_permission_mode(mode) {
                return Err(AdapterError::ForbiddenMode);
            }
        }
        Ok(())
    }

    /// The P3-12 rules an adapter must keep to be started. Not part of
    /// [`validate_static`](Self::validate_static): an entry written before the rules existed must
    /// not make the other adapters unreadable, so every launch path checks them.
    ///
    /// Only the names of the launch paths touch the file system: a local path is also looked up,
    /// so a link or an 8.3 short name does not hide the Antigravity CLI. A path that cannot be
    /// resolved is judged by its text; [`check_agent_info`] is the check behind it.
    pub fn check_launch_rules(&self) -> Result<(), AdapterError> {
        let builtin = is_antigravity_id(&self.id);
        if !builtin {
            let paths: &[&PathBuf] = match &self.launch {
                Launch::Executable { program } => &[program],
                Launch::NodeScript { node, script } => &[node, script],
            };
            let runs_antigravity = |path: &Path| {
                is_antigravity_program(path)
                    || (!discover::is_remote_path(path)
                        && dunce::canonicalize(path).is_ok_and(|p| is_antigravity_program(&p)))
            };
            if paths.iter().any(|path| runs_antigravity(path)) {
                return Err(AdapterError::RequiresBuiltin);
            }
        }
        // `to_command` puts the script in front of `args`, and only `check_paths` (not run before a
        // launch) makes sure that it is a path: here it is one more argument.
        let script = match &self.launch {
            Launch::Executable { .. } => None,
            Launch::NodeScript { script, .. } => Some(script.to_string_lossy()),
        };
        let mut arguments = script
            .as_deref()
            .into_iter()
            .chain(self.args.iter().map(String::as_str));
        if let Some(name) = arguments.find_map(forbidden_option) {
            return Err(AdapterError::ForbiddenArg(name.to_owned()));
        }
        if builtin {
            if script.is_some() || self.args != [ANTIGRAVITY_ONLY_ARG] {
                return Err(AdapterError::FirstArgFixed {
                    required: ANTIGRAVITY_ONLY_ARG,
                });
            }
            if self.permission_mode.as_deref() != Some(ANTIGRAVITY_PERMISSION_MODE) {
                return Err(AdapterError::ModeFixed {
                    required: ANTIGRAVITY_PERMISSION_MODE,
                });
            }
        }
        Ok(())
    }

    /// Whether the user confirmed the current terms and risks of this agent (P3-12). Fails
    /// closed: unset or any other version is not a confirmation. Agents without terms: `true`.
    pub fn terms_acknowledged(&self) -> bool {
        !is_antigravity_id(&self.id) || self.terms_ack_version == Some(ANTIGRAVITY_TERMS_VERSION)
    }

    /// Full check: [`validate_static`](Self::validate_static),
    /// [`check_launch_rules`](Self::check_launch_rules) and the launch paths, which must
    /// be absolute, existing files (compared after `dunce::canonicalize`), not Windows shims
    /// and not UNC paths.
    pub fn validate(&self) -> Result<(), AdapterError> {
        self.validate_static()?;
        self.check_launch_rules()?;
        self.check_paths()
    }

    fn check_paths(&self) -> Result<(), AdapterError> {
        match &self.launch {
            Launch::Executable { program } => check_file(program, "program").map(drop),
            Launch::NodeScript { node, script } => {
                check_file(node, "node")?;
                check_script(&check_file(script, "script")?)
            }
        }
    }

    /// Builds the P3-2 command. `cwd` must already be checked by `agentdock-policy` (P4-1).
    /// `Executable` runs `program args...`; `NodeScript` runs `node script args...`, so `args`
    /// are always script arguments and can never become `node` options.
    /// `auth_env_names` and `extra_env` pass through; P3-2 validates the names again.
    pub fn to_command(&self, cwd: PathBuf) -> AgentCommand {
        let (program, args) = match &self.launch {
            Launch::Executable { program } => (plain(program), self.args.clone()),
            Launch::NodeScript { node, script } => {
                let mut args = Vec::with_capacity(self.args.len() + 1);
                args.push(plain(script).to_string_lossy().into_owned());
                args.extend(self.args.iter().cloned());
                (plain(node), args)
            }
        };
        AgentCommand {
            program,
            args,
            cwd,
            auth_env_names: self.auth_env_names.clone(),
            extra_env: self.extra_env.clone(),
        }
    }
}

/// What a task launch of a config runs, shown to the user before `adapters_save` (P3-11).
/// Environment variable names only, never values.
// IPC-only: tests/fixtures/ipc/launch_preview.json.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LaunchPreview {
    pub program: String,
    pub args: Vec<String>,
    pub cwd_rule: String,
    /// `auth_env_names` (values from the host) then the `extra_env` names. The host allow-list
    /// of `agentdock_process::env` is passed to every adapter and not listed.
    pub env_names: Vec<String>,
    /// `agentdock_core::canonical_sha256` of the other four fields.
    pub digest: String,
}

/// The working directory rule shown in [`LaunchPreview::cwd_rule`].
pub const LAUNCH_CWD_RULE: &str = "task worktree";

/// Starts and writes nothing: the program and arguments [`AdapterConfig::to_command`] builds for
/// `cfg` (after [`AdapterConfig::validate_static`] and [`AdapterConfig::check_launch_rules`]) and
/// the digest `adapters_save` compares.
pub fn launch_preview(cfg: &AdapterConfig) -> Result<LaunchPreview, AdapterError> {
    cfg.validate_static()?;
    cfg.check_launch_rules()?;
    // By name only: a shim `validate` refuses at save is never shown to confirm.
    if cfg!(windows) {
        let paths: Vec<(&Path, &'static str)> = match &cfg.launch {
            Launch::Executable { program } => vec![(program, "program")],
            Launch::NodeScript { node, script } => vec![(node, "node"), (script, "script")],
        };
        if let Some((_, field)) = paths.iter().find(|(path, _)| is_shim(path)) {
            return Err(AdapterError::Shim { field });
        }
    }
    let cmd = cfg.to_command(PathBuf::new());
    let program = cmd.program.to_string_lossy().into_owned();
    let env_names: Vec<String> = cfg
        .auth_env_names
        .iter()
        .cloned()
        .chain(cfg.extra_env.iter().map(|(name, _)| name.clone()))
        .collect();
    let shown = serde_json::json!({
        "program": program,
        "args": cmd.args,
        "cwd_rule": LAUNCH_CWD_RULE,
        "env_names": env_names,
    });
    let digest = agentdock_core::canonical_sha256(&shown)
        .map_err(|_| AdapterError::Io("launch preview digest".into()))?;
    Ok(LaunchPreview {
        program,
        args: cmd.args,
        cwd_rule: LAUNCH_CWD_RULE.to_string(),
        env_names,
        digest: digest.as_str().to_string(),
    })
}

/// The built-in mock adapter (P3-3 binary). Debug builds and tests only; it is never written
/// to the adapter file, and its id is reserved so a user file cannot claim it.
#[cfg(any(debug_assertions, test))]
pub fn builtin_mock(program: PathBuf) -> AdapterConfig {
    AdapterConfig {
        id: RESERVED_IDS[0].to_string(),
        label: "Mock ACP agent (debug builds only)".to_string(),
        launch: Launch::Executable { program },
        args: Vec::new(),
        auth_env_names: Vec::new(),
        extra_env: Vec::new(),
        permission_mode: None,
        client_fs: false,
        terms_ack_version: None,
    }
}

/// Reads `<app data>/adapters.json`. A missing file is an empty adapter list. Only
/// file-system-free checks run (see [`AdapterFile::validate_static`]); call
/// [`AdapterConfig::check_launch_rules`] before launching. Never call this with a path inside a repository.
pub fn load_adapter_file(path: &Path) -> Result<AdapterFile, AdapterError> {
    // A link could point at a file elsewhere (or be swapped later): refuse it, do not follow it.
    let meta = match std::fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(AdapterFile::empty()),
        Err(e) => return Err(AdapterError::Io(format!("{:?}", e.kind()))),
    };
    if meta.file_type().is_symlink() {
        return Err(AdapterError::Io("symbolic link".into()));
    }
    if !meta.is_file() {
        return Err(AdapterError::Io("not a regular file".into()));
    }
    if meta.len() > MAX_FILE_BYTES {
        return Err(AdapterError::Io("file too large".into()));
    }
    let bytes = std::fs::read(path).map_err(|e| AdapterError::Io(format!("{:?}", e.kind())))?;
    // serde_json error text can quote file content; keep only its category.
    let value: serde_json::Value = serde_json::from_slice(&bytes)
        .map_err(|e| AdapterError::Io(format!("invalid JSON ({:?})", e.classify())))?;
    if value.get("version").and_then(serde_json::Value::as_u64)
        != Some(u64::from(ADAPTER_FILE_VERSION))
    {
        return Err(AdapterError::BadVersion);
    }
    let file: AdapterFile = serde_json::from_value(value)
        .map_err(|e| AdapterError::Io(format!("invalid structure ({:?})", e.classify())))?;
    file.validate_static()?;
    Ok(file)
}

/// Validates `file` completely, then writes it atomically (temp file in the same directory,
/// then rename). The parent directory is created when missing. An entry that is in the file at
/// `path` unchanged may break the launch rules (see [`AdapterConfig::check_launch_rules`]).
pub fn save_adapter_file(path: &Path, file: &AdapterFile) -> Result<(), AdapterError> {
    file.validate_over(&load_adapter_file(path).unwrap_or_else(|_| AdapterFile::empty()))?;
    let io = |e: std::io::Error| AdapterError::Io(format!("{:?}", e.kind()));
    let mut json = serde_json::to_vec_pretty(file)
        .map_err(|e| AdapterError::Io(format!("serialize ({:?})", e.classify())))?;
    json.push(b'\n');
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent).map_err(io)?;
    }
    let mut tmp_name = path.file_name().unwrap_or_default().to_os_string();
    // Unique per call, so two saves in one process never share (and overwrite) a temp file.
    static SAVE_COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or_default();
    tmp_name.push(format!(
        ".tmp-{}-{}-{nanos}",
        std::process::id(),
        SAVE_COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    let tmp = path.with_file_name(tmp_name);
    let written = (|| {
        use std::io::Write;
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(&json)?;
        f.sync_all()?;
        drop(f);
        std::fs::rename(&tmp, path)
    })();
    if let Err(e) = written {
        let _ = std::fs::remove_file(&tmp);
        return Err(io(e));
    }
    Ok(())
}

/// `^[a-z][a-z0-9_-]{0,39}$` and not reserved.
fn is_valid_id(id: &str) -> bool {
    let bytes = id.as_bytes();
    bytes.first().is_some_and(u8::is_ascii_lowercase)
        && bytes.len() <= MAX_ID_CHARS
        && bytes
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'_' || *b == b'-')
        && !RESERVED_IDS.contains(&id)
}

/// `^[A-Z_][A-Z0-9_]{0,63}$`, the only spelling agentdock-process accepts.
fn is_plain_env_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    bytes
        .first()
        .is_some_and(|b| b.is_ascii_uppercase() || *b == b'_')
        && bytes.len() <= 64
        && bytes
            .iter()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || *b == b'_')
}

/// `upper` is already upper-cased.
fn is_forbidden_name(upper: &str) -> bool {
    FORBIDDEN_NAMES.contains(&upper) || FORBIDDEN_PREFIXES.iter().any(|p| upper.starts_with(p))
}

fn has_secret_suffix(upper: &str) -> bool {
    SECRET_SUFFIXES
        .iter()
        .any(|s| upper.ends_with(s) || upper == &s[1..])
}

/// Windows shell-shim extension of `file_name` (`cmd`, `bat`, `ps1`), ASCII-lowercased. Same
/// rule as agentdock-process: Win32 drops an NTFS stream suffix (`:...`) and trailing dots and
/// spaces, so `x.cmd.` and `x.CMD ` still start `x.cmd`. Pure, so every platform tests it.
pub(crate) fn shell_shim_ext(file_name: &str) -> Option<String> {
    let base = file_name.split(':').next().unwrap_or(file_name);
    let base = base.trim_end_matches(['.', ' ']);
    let ext = base.rsplit_once('.')?.1.to_ascii_lowercase();
    matches!(ext.as_str(), "cmd" | "bat" | "ps1").then_some(ext)
}

fn is_shim(path: &Path) -> bool {
    path.file_name()
        .is_some_and(|n| shell_shim_ext(&n.to_string_lossy()).is_some())
}

/// Absolute, not a Windows shim, an existing regular file. Returns the canonical path (no
/// verbatim prefix) that later checks compare.
fn check_file(path: &Path, field: &'static str) -> Result<PathBuf, AdapterError> {
    if !path.is_absolute() {
        return Err(AdapterError::BadPath { field });
    }
    if cfg!(windows) && is_shim(path) {
        return Err(AdapterError::Shim { field });
    }
    let canonical = dunce::canonicalize(path).map_err(|_| AdapterError::BadPath { field })?;
    if !canonical.is_file() {
        return Err(AdapterError::BadPath { field });
    }
    if cfg!(windows) {
        // A link may point at a shim; a network path would run code from another machine.
        if is_shim(&canonical) {
            return Err(AdapterError::Shim { field });
        }
        if canonical.to_string_lossy().starts_with("\\\\") {
            return Err(AdapterError::BadPath { field });
        }
    }
    Ok(canonical)
}

/// `script` is canonical: a link that leaves `node_modules` is judged by where it ends up.
fn check_script(script: &Path) -> Result<(), AdapterError> {
    let ext_ok = script
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| matches!(e.to_ascii_lowercase().as_str(), "js" | "mjs" | "cjs"));
    // A package directory and the file below it must follow `node_modules`.
    let names: Vec<_> = script
        .components()
        .filter_map(|c| match c {
            Component::Normal(n) => Some(n),
            _ => None,
        })
        .collect();
    let inside_package = names
        .iter()
        .rposition(|n| n.eq_ignore_ascii_case("node_modules"))
        .is_some_and(|i| {
            // `@scope/pkg/file` needs one more component than `pkg/file`.
            let scoped = names
                .get(i + 1)
                .is_some_and(|n| n.to_string_lossy().starts_with('@'));
            names.len() >= i + if scoped { 4 } else { 3 }
        });
    if ext_ok && inside_package {
        Ok(())
    } else {
        Err(AdapterError::BadScript)
    }
}

/// Plain (non-verbatim) form of a stored path, for the child's command line.
fn plain(path: &Path) -> PathBuf {
    dunce::simplified(path).to_path_buf()
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    fn cfg(env: Vec<(&str, &str)>) -> AdapterConfig {
        AdapterConfig {
            id: "claude".into(),
            label: "Claude".into(),
            launch: Launch::Executable {
                program: PathBuf::from("/x"),
            },
            args: vec![],
            auth_env_names: vec![],
            extra_env: env
                .into_iter()
                .map(|(a, b)| (a.to_string(), b.to_string()))
                .collect(),
            permission_mode: None,
            client_fs: false,
            terms_ack_version: None,
        }
    }

    fn forbidden(env: Vec<(&str, &str)>) -> bool {
        matches!(
            cfg(env).validate_static(),
            Err(AdapterError::ForbiddenEnv(_))
        )
    }

    #[test]
    fn shim_extension_rules_match_the_process_crate() {
        for name in [
            "a.cmd", "a.CMD", "a.Bat", "a.ps1", "a.cmd.", "a.cmd ", "a.cmd:x",
        ] {
            assert!(shell_shim_ext(name).is_some(), "{name}");
        }
        for name in ["a.exe", "a", "cmd", "a.cmdx", "index.js"] {
            assert!(shell_shim_ext(name).is_none(), "{name}");
        }
    }

    #[test]
    fn xdg_git_gh_and_exec_changing_names_are_forbidden() {
        for name in [
            "XDG_CONFIG_HOME",
            "xdg_data_home",
            "GIT_DIR",
            "GH_HOST",
            "GH_TOKEN",
            "NODE_OPTIONS",
            "NODE_PATH",
            "NODE_EXTRA_CA_CERTS",
            "LD_PRELOAD",
            "DYLD_INSERT_LIBRARIES",
            "Path",
            "SystemRoot",
            "HOME",
            "CODEX_HOME",
            "CODEX_PATH",
            "CLAUDE_CODE_EXECUTABLE",
            "CLAUDE_CONFIG_DIR",
            "INITIAL_AGENT_MODE",
            "HTTPS_PROXY",
            "MY_API_KEY",
            "SERVICE_TOKEN",
            "TOKEN",
            "DB_PASSWORD",
        ] {
            assert!(forbidden(vec![(name, "x")]), "{name}");
        }
        assert!(!forbidden(vec![("NO_COLOR", "1")]));
        assert!(!forbidden(vec![
            ("RUST_LOG", "debug"),
            ("FORCE_COLOR", "0")
        ]));
        assert!(!forbidden(vec![
            ("FORCE_COLOR", "0"),
            ("LOG_LEVEL", "info")
        ]));
    }

    #[test]
    fn extra_env_is_an_allowlist_and_cannot_override_host_variables() {
        for name in [
            "CLAUDE_CODE_SHELL",
            "CLAUDE_CODE_SHELL_PREFIX",
            "CLAUDE_ENV_FILE",
            "CLAUDE_CODE_GIT_BASH_PATH",
            "ANTHROPIC_BASE_URL",
            "OPENAI_BASE_URL",
            "PSMODULEPATH",
            "PSModulePath",
            "PROGRAMFILES",
            "ProgramFiles",
            "SystemDrive",
            "NUMBER_OF_PROCESSORS",
            "TERM",
            "LANG",
            "LC_ALL",
            "no_color",
            "SOMETHING_NEW_AND_INNOCENT",
        ] {
            assert!(forbidden(vec![(name, "x")]), "{name}");
        }
        // Names of the process crate's host allow-list are never accepted from the file.
        for host in agentdock_process::env::ENV_ALLOWLIST {
            assert!(forbidden(vec![(host, "x")]), "{host}");
        }
        // The same names stay forbidden as auth names (second layer).
        let mut c = cfg(vec![]);
        for name in ["CLAUDE_CODE_SHELL", "CLAUDE_ENV_FILE", "ANTHROPIC_BASE_URL"] {
            c.auth_env_names = vec![name.into()];
            assert!(
                matches!(c.validate_static(), Err(AdapterError::ForbiddenEnv(_))),
                "{name}"
            );
        }
    }

    #[test]
    fn script_needs_a_package_directory_below_node_modules() {
        let sep = std::path::MAIN_SEPARATOR.to_string();
        let p = |rel: &str| {
            PathBuf::from(format!(
                "{sep}n{sep}node_modules{sep}{}",
                rel.replace('/', &sep)
            ))
        };
        assert_eq!(check_script(&p("pkg/index.js")), Ok(()));
        assert_eq!(check_script(&p("@scope/pkg/dist/index.js")), Ok(()));
        assert_eq!(check_script(&p("index.js")), Err(AdapterError::BadScript));
        assert_eq!(
            check_script(&p("@scope/x.js")),
            Err(AdapterError::BadScript)
        );
        assert_eq!(
            check_script(&p("pkg/run.exe")),
            Err(AdapterError::BadScript)
        );
    }

    #[test]
    fn credential_looking_values_are_forbidden_under_any_name() {
        for value in ["sk-ant-fake", "ghp_fake", "github_pat_fake", "Bearer abc"] {
            assert!(forbidden(vec![("NO_COLOR", value)]), "{value}");
        }
    }

    #[test]
    fn auth_env_names_follow_the_same_exec_and_retarget_rules() {
        let mut c = cfg(vec![]);
        c.auth_env_names = vec!["ANTHROPIC_API_KEY".into(), "OPENAI_API_KEY".into()];
        assert_eq!(c.validate_static(), Ok(()));
        for bad in [
            "NODE_OPTIONS",
            "XDG_CONFIG_HOME",
            "GIT_DIR",
            "lower",
            "PATH",
        ] {
            c.auth_env_names = vec![bad.into()];
            assert!(
                matches!(c.validate_static(), Err(AdapterError::ForbiddenEnv(_))),
                "{bad}"
            );
        }
    }

    #[test]
    fn duplicate_names_nul_and_long_values_are_bad_args() {
        assert_eq!(
            cfg(vec![("NO_COLOR", "1"), ("NO_COLOR", "2")]).validate_static(),
            Err(AdapterError::BadArg)
        );
        assert_eq!(
            cfg(vec![("LOG_LEVEL", "a\0b")]).validate_static(),
            Err(AdapterError::BadArg)
        );
        let long = "a".repeat(MAX_ENV_VALUE_CHARS + 1);
        assert_eq!(
            cfg(vec![("LOG_LEVEL", &long)]).validate_static(),
            Err(AdapterError::BadArg)
        );
    }

    #[test]
    fn args_label_and_id_limits() {
        let mut c = cfg(vec![]);
        c.args = vec!["a".into(); MAX_ARGS + 1];
        assert_eq!(c.validate_static(), Err(AdapterError::BadArg));
        c.args = vec!["a".repeat(MAX_ARG_CHARS + 1)];
        assert_eq!(c.validate_static(), Err(AdapterError::BadArg));
        c.args = vec!["a\0".into()];
        assert_eq!(c.validate_static(), Err(AdapterError::BadArg));
        c.args = vec!["a".repeat(MAX_ARG_CHARS)];
        assert_eq!(c.validate_static(), Ok(()));
        c.label = "x".repeat(MAX_LABEL_CHARS + 1);
        assert_eq!(c.validate_static(), Err(AdapterError::BadArg));
        c.label = "x".repeat(MAX_LABEL_CHARS);
        assert_eq!(c.validate_static(), Ok(()));
        c.id = "a".repeat(40);
        assert_eq!(c.validate_static(), Ok(()));
        c.id = "a".repeat(41);
        assert_eq!(c.validate_static(), Err(AdapterError::BadId));
    }

    #[test]
    fn mock_id_is_reserved_but_the_builtin_exists() {
        let mock = builtin_mock(PathBuf::from("/x"));
        assert_eq!(mock.validate_static(), Err(AdapterError::BadId));
        assert_eq!(
            mock.to_command(PathBuf::from("/w")).args,
            Vec::<String>::new()
        );
    }

    #[test]
    fn json_file_shape_is_snake_case_and_tagged() {
        let json = serde_json::json!({
            "version": 1,
            "adapters": [{
                "id": "claude", "label": "Claude",
                "launch": {"type": "node_script", "node": "/n", "script": "/s.js"},
                "auth_env_names": ["ANTHROPIC_API_KEY"],
                "extra_env": [["NO_COLOR", "1"]]
            }]
        });
        let file: AdapterFile = serde_json::from_value(json).unwrap();
        assert_eq!(file.adapters[0].args, Vec::<String>::new());
        assert!(matches!(file.adapters[0].launch, Launch::NodeScript { .. }));
        assert_eq!(file.validate_static(), Ok(()));
    }
}
