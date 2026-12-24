//! `checks.json` (P6-1a): the user's own check commands, kept in AgentDock's app data
//! directory. Never read from a repository or worktree: the agent can change any file there,
//! and agent-editable config may only add restrictions (ADR-0002 APR-9).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use agentdock_core::ProjectId;
use agentdock_policy::path_scope::lexical::{lexical_check, LexicalResult};
use agentdock_process::MAX_ARG_CHARS;

pub const MAX_CHECKS_PER_PROJECT: usize = 16;
pub const MAX_TIMEOUT_SECS: u64 = 3600;
pub const DEFAULT_TIMEOUT_SECS: u64 = 900;

/// `<app data>/checks.json`. Never read from a repository or worktree.
#[derive(Debug, Clone, serde::Deserialize, serde::Serialize)]
pub struct CheckFile {
    /// Must be 1.
    pub version: u32,
    /// Key: ProjectId string ("prj_" + 26 Crockford chars).
    pub projects: BTreeMap<String, Vec<CheckDef>>,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
pub struct CheckDef {
    /// 1..=256 chars, unique within the project, no control chars.
    pub name: String,
    /// Absolute; on Windows must not end in .cmd/.bat/.ps1 (case-insensitive).
    pub program: PathBuf,
    /// <= 64 items, each <= 4096 chars, no NUL.
    pub args: Vec<String>,
    /// Relative to the task worktree root, '/' separators, no "..", default ".".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    /// 1..=3600, default 900.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_secs: Option<u64>,
    /// Non-secret variables only, e.g. ("CI","1"). See [`FORBIDDEN_ENV`] for rejected names.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extra_env: Vec<(String, String)>,
    /// Where this check can run (e.g. a verifier that needs Linux). None = every platform.
    /// 1..=3 unique values. On another platform the check is not run and writes no events.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub platforms: Option<Vec<CheckPlatform>>,
}

/// Named `CheckPlatform`, not `Platform`: `agentdock_policy::classify::Platform` (P4-2) is a
/// different enum. Not IPC: `checks.json` file format only.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckPlatform {
    Linux,
    Windows,
    Macos,
}

impl CheckPlatform {
    /// The platform this binary was built for. Targets other than Windows and macOS count as
    /// `Linux` (AgentDock supports only these three).
    pub fn current() -> CheckPlatform {
        if cfg!(windows) {
            CheckPlatform::Windows
        } else if cfg!(target_os = "macos") {
            CheckPlatform::Macos
        } else {
            CheckPlatform::Linux
        }
    }
}

/// Rejected in `extra_env` (ASCII case-insensitive). Anything that changes Git/GitHub targets,
/// carries credentials, or overrides the executable search path.
pub const FORBIDDEN_ENV: &[&str] = &[
    "PATH",
    "PATHEXT",
    "COMSPEC",
    "NODE_OPTIONS",
    "LD_PRELOAD",
    "LD_LIBRARY_PATH",
    "DYLD_INSERT_LIBRARIES",
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_CONFIG",
    "GIT_CONFIG_GLOBAL",
    "GIT_CONFIG_SYSTEM",
    "GH_HOST",
    "GH_REPO",
    "GH_TOKEN",
    "GITHUB_TOKEN",
];

/// Also rejected: any name containing one of these (ASCII case-insensitive).
const FORBIDDEN_ENV_PARTS: &[&str] = &["TOKEN", "SECRET", "PASSWORD", "API_KEY"];

const MAX_NAME_CHARS: usize = 256;
const MAX_ARGS: usize = 64;

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum CheckConfigError {
    #[error("unsupported checks.json version {0}")]
    Version(u32),
    /// `index` is the position in the project's array (0-based).
    #[error("check #{index}: {reason}")]
    Invalid { index: usize, reason: &'static str },
    #[error("project {0}: more than 16 checks")]
    TooMany(String),
    #[error("project {0}: duplicate check name")]
    DuplicateName(String),
    #[error("checks.json is not valid JSON")]
    Json,
    /// A `projects` key is not a ProjectId. The key itself is not printed.
    #[error("checks.json has a project key that is not a project id")]
    ProjectKey,
    /// The file exists but could not be read (permissions, a directory, ...).
    #[error("checks.json could not be read: {0:?}")]
    Io(std::io::ErrorKind),
}

impl CheckFile {
    /// Missing file → Ok(empty). Invalid file → Err (never partially loaded).
    pub fn load(path: &Path) -> Result<CheckFile, CheckConfigError> {
        let bytes = match std::fs::read(path) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(CheckFile::empty()),
            Err(e) => return Err(CheckConfigError::Io(e.kind())),
        };
        CheckFile::from_bytes(&bytes)
    }

    /// [`CheckFile::load`] on bytes already read. One leading UTF-8 BOM (Notepad) is skipped.
    pub(crate) fn from_bytes(bytes: &[u8]) -> Result<CheckFile, CheckConfigError> {
        let bytes = strip_bom(bytes);
        // serde's message can quote file content (a pasted token), so it is dropped.
        let file: CheckFile = serde_json::from_slice(bytes).map_err(|_| CheckConfigError::Json)?;
        file.validate()?;
        Ok(file)
    }

    /// Every rule of every entry; the first violation rejects the whole file.
    pub(crate) fn validate(&self) -> Result<(), CheckConfigError> {
        if self.version != 1 {
            return Err(CheckConfigError::Version(self.version));
        }
        for (project, defs) in &self.projects {
            if ProjectId::parse(project).is_err() {
                return Err(CheckConfigError::ProjectKey);
            }
            if defs.len() > MAX_CHECKS_PER_PROJECT {
                return Err(CheckConfigError::TooMany(project.clone()));
            }
            for (index, def) in defs.iter().enumerate() {
                def.validate()
                    .map_err(|reason| CheckConfigError::Invalid { index, reason })?;
                if defs[..index].iter().any(|d| d.name == def.name) {
                    return Err(CheckConfigError::DuplicateName(project.clone()));
                }
            }
        }
        Ok(())
    }

    pub(crate) fn empty() -> CheckFile {
        CheckFile {
            version: 1,
            projects: BTreeMap::new(),
        }
    }

    pub fn for_project(&self, project_id: &str) -> &[CheckDef] {
        self.projects
            .get(project_id)
            .map(Vec::as_slice)
            .unwrap_or_default()
    }

    /// The project's checks that run on `CheckPlatform::current()`; the others are reported by
    /// P5-4, never run.
    pub fn runnable_for_project(&self, project_id: &str) -> Vec<&CheckDef> {
        let here = CheckPlatform::current();
        self.for_project(project_id)
            .iter()
            .filter(|d| d.platforms.as_ref().is_none_or(|p| p.contains(&here)))
            .collect()
    }
}

pub(crate) fn strip_bom(bytes: &[u8]) -> &[u8] {
    bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes)
}

impl CheckDef {
    pub fn validate(&self) -> Result<(), &'static str> {
        let name_chars = self.name.chars().count();
        if name_chars == 0 || name_chars > MAX_NAME_CHARS {
            return Err("name must be 1..=256 characters");
        }
        if self.name.chars().any(char::is_control) {
            return Err("name must not contain control characters");
        }
        validate_program(&self.program)?;
        if self.args.len() > MAX_ARGS {
            return Err("at most 64 args");
        }
        if self
            .args
            .iter()
            .any(|a| a.contains('\0') || a.chars().count() > MAX_ARG_CHARS)
        {
            return Err("each arg must be at most 4096 characters without NUL");
        }
        if let Some(cwd) = &self.cwd {
            validate_cwd(cwd)?;
        }
        if let Some(t) = self.timeout_secs {
            if !(1..=MAX_TIMEOUT_SECS).contains(&t) {
                return Err("timeout_secs must be 1..=3600");
            }
        }
        for (name, value) in &self.extra_env {
            validate_env_name(name)?;
            if value.contains('\0') {
                return Err("extra_env value must not contain NUL");
            }
        }
        if let Some(platforms) = &self.platforms {
            if platforms.is_empty() || platforms.len() > 3 {
                return Err("platforms must list 1..=3 values");
            }
            if platforms
                .iter()
                .enumerate()
                .any(|(i, p)| platforms[..i].contains(p))
            {
                return Err("platforms must not repeat a value");
            }
        }
        Ok(())
    }

    /// `timeout_secs` or [`DEFAULT_TIMEOUT_SECS`], clamped to `1..=MAX_TIMEOUT_SECS` so a
    /// definition that skipped [`CheckDef::validate`] still has a bounded run.
    pub fn timeout(&self) -> Duration {
        let secs = self
            .timeout_secs
            .unwrap_or(DEFAULT_TIMEOUT_SECS)
            .clamp(1, MAX_TIMEOUT_SECS);
        Duration::from_secs(secs)
    }
}

fn validate_program(program: &Path) -> Result<(), &'static str> {
    if program.as_os_str().to_string_lossy().contains('\0') {
        return Err("program must not contain NUL");
    }
    if !program.is_absolute() {
        return Err("program must be an absolute path");
    }
    if cfg!(windows) {
        let name = program
            .file_name()
            .map(|n| n.to_string_lossy())
            .unwrap_or_default();
        if is_shell_shim(&name) {
            return Err("program must not be a .cmd, .bat or .ps1 shim");
        }
    }
    Ok(())
}

/// Same rule as P3-2's `shell_shim_ext` in `agentdock-process`, which `AgentProcess::spawn`
/// applies again at every run. That function is private, so the rule is repeated here only to
/// reject a shim when the file is loaded. Win32 drops an NTFS stream suffix and trailing dots and
/// spaces, so `x.cmd.` would still start `x.cmd`.
fn is_shell_shim(file_name: &str) -> bool {
    let base = file_name.split(':').next().unwrap_or(file_name);
    let base = base.trim_end_matches(['.', ' ']);
    base.rsplit_once('.').is_some_and(|(_, ext)| {
        let ext = ext.to_ascii_lowercase();
        matches!(ext.as_str(), "cmd" | "bat" | "ps1")
    })
}

/// Relative to the worktree root, '/' separators, no "..", not empty. Symlinks and junctions are
/// resolved later by the runner's scope check (P4-1), which is what keeps the cwd inside the
/// worktree.
fn validate_cwd(cwd: &str) -> Result<(), &'static str> {
    const MSG: &str = "cwd must be a relative path inside the worktree ('/' separators, no '..')";
    if cwd.is_empty() || cwd.contains('\\') || cwd.starts_with('/') {
        return Err(MSG);
    }
    if cfg!(windows) && cwd.contains(':') {
        return Err(MSG);
    }
    let path = Path::new(cwd);
    if path.is_absolute() || path.has_root() || cwd.split('/').any(|c| c == "..") {
        return Err(MSG);
    }
    match lexical_check(cwd, cfg!(windows)) {
        LexicalResult::Ok(_) => Ok(()),
        LexicalResult::Ask(_) | LexicalResult::Deny(_) => Err(MSG),
    }
}

/// P3-2's syntax (`^[A-Z_][A-Z0-9_]{0,63}$`, which `AgentProcess::spawn` enforces too), plus the
/// names this packet forbids. Every `GIT_` name is rejected (P3-2 refuses them at spawn anyway),
/// and so are the two GitHub CLI retargeting names P3-2 refuses that [`FORBIDDEN_ENV`] omits.
fn validate_env_name(name: &str) -> Result<(), &'static str> {
    let bytes = name.as_bytes();
    let syntax_ok = (1..=64).contains(&bytes.len())
        && (bytes[0].is_ascii_uppercase() || bytes[0] == b'_')
        && bytes
            .iter()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || *b == b'_');
    if !syntax_ok {
        return Err("extra_env name must match ^[A-Z_][A-Z0-9_]{0,63}$");
    }
    let upper = name.to_ascii_uppercase();
    if FORBIDDEN_ENV.iter().any(|f| f.eq_ignore_ascii_case(name))
        || FORBIDDEN_ENV_PARTS.iter().any(|p| upper.contains(p))
        || upper.starts_with("GIT_")
        || matches!(upper.as_str(), "GH_CONFIG_DIR" | "GH_ENTERPRISE_HOST")
    {
        return Err("extra_env name is not allowed (search path, Git/GitHub target or secret)");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const PRJ_A: &str = "prj_01JD0000000000000000000000";
    const PRJ_B: &str = "prj_01JD0000000000000000000001";

    fn abs_program() -> &'static str {
        if cfg!(windows) {
            "C:\\tools\\cargo.exe"
        } else {
            "/usr/bin/cargo"
        }
    }

    fn def(name: &str) -> CheckDef {
        CheckDef {
            name: name.to_string(),
            program: PathBuf::from(abs_program()),
            args: vec!["test".into()],
            cwd: None,
            timeout_secs: None,
            extra_env: vec![],
            platforms: None,
        }
    }

    fn temp_dir() -> tempfile::TempDir {
        tempfile::Builder::new()
            .prefix("agent dock 測試-")
            .tempdir()
            .unwrap()
    }

    fn write_file(dir: &tempfile::TempDir, file: &CheckFile) -> PathBuf {
        let path = dir.path().join("checks.json");
        std::fs::write(&path, serde_json::to_vec(file).unwrap()).unwrap();
        path
    }

    fn file_with(project: &str, defs: Vec<CheckDef>) -> CheckFile {
        let mut projects = BTreeMap::new();
        projects.insert(project.to_string(), defs);
        CheckFile {
            version: 1,
            projects,
        }
    }

    #[test]
    fn missing_file_is_empty() {
        let dir = temp_dir();
        let loaded = CheckFile::load(&dir.path().join("nope.json")).unwrap();
        assert!(loaded.projects.is_empty());
        assert!(loaded.for_project(PRJ_A).is_empty());
        assert!(loaded.runnable_for_project(PRJ_A).is_empty());
    }

    #[test]
    fn bom_is_skipped_once() {
        let dir = temp_dir();
        let path = dir.path().join("checks.json");
        let json = br#"{"version":1,"projects":{}}"#;
        std::fs::write(&path, [b"\xef\xbb\xbf".as_slice(), json].concat()).unwrap();
        assert!(CheckFile::load(&path).unwrap().projects.is_empty());
        std::fs::write(
            &path,
            [b"\xef\xbb\xbf\xef\xbb\xbf".as_slice(), json].concat(),
        )
        .unwrap();
        assert_eq!(CheckFile::load(&path).unwrap_err(), CheckConfigError::Json);
    }

    #[test]
    fn valid_file_loads() {
        let dir = temp_dir();
        let mut file = file_with(PRJ_A, vec![def("unit"), def("lint")]);
        let mut b2 = def("e2e");
        b2.cwd = Some("web/app".into());
        b2.timeout_secs = Some(60);
        b2.extra_env = vec![("CI".into(), "1".into())];
        b2.platforms = Some(vec![CheckPlatform::current()]);
        file.projects
            .insert(PRJ_B.into(), vec![def("unit"), b2.clone()]);
        let path = write_file(&dir, &file);

        let loaded = CheckFile::load(&path).unwrap();
        assert_eq!(loaded.version, 1);
        assert_eq!(loaded.for_project(PRJ_A), &[def("unit"), def("lint")]);
        assert_eq!(loaded.for_project(PRJ_B), &[def("unit"), b2.clone()]);
        assert_eq!(loaded.runnable_for_project(PRJ_B), vec![&def("unit"), &b2]);
        assert_eq!(b2.timeout(), Duration::from_secs(60));
        assert_eq!(
            def("x").timeout(),
            Duration::from_secs(DEFAULT_TIMEOUT_SECS)
        );
    }

    #[test]
    fn rejects_relative_program() {
        let mut d = def("unit");
        d.program = PathBuf::from("cargo");
        assert!(d.validate().is_err());
        let dir = temp_dir();
        let path = write_file(&dir, &file_with(PRJ_A, vec![d]));
        assert!(matches!(
            CheckFile::load(&path),
            Err(CheckConfigError::Invalid { index: 0, .. })
        ));
    }

    #[cfg(windows)]
    #[test]
    fn rejects_shell_shim() {
        for program in [
            "C:\\x\\npm.cmd",
            "C:\\x\\A.BAT",
            "C:\\x\\a.ps1",
            "C:\\x\\b.cmd.",
        ] {
            let mut d = def("unit");
            d.program = PathBuf::from(program);
            assert!(d.validate().is_err(), "{program}");
        }
        let mut d = def("unit");
        d.program = PathBuf::from("C:\\x\\node.exe");
        assert!(d.validate().is_ok());
    }

    #[test]
    fn rejects_bad_cwd() {
        let mut bad = vec!["../x", "/x", "a/../../b", "a/..", "a\\b", ""];
        if cfg!(windows) {
            bad.extend(["C:\\x", "\\\\server\\share", "C:x", "C:/x"]);
        }
        for cwd in bad {
            let mut d = def("unit");
            d.cwd = Some(cwd.into());
            assert!(d.validate().is_err(), "{cwd:?}");
        }
        for cwd in [".", "web", "web/app", "./web"] {
            let mut d = def("unit");
            d.cwd = Some(cwd.into());
            assert!(d.validate().is_ok(), "{cwd:?}");
        }
    }

    #[test]
    fn rejects_timeout_out_of_range() {
        for t in [0, MAX_TIMEOUT_SECS + 1] {
            let mut d = def("unit");
            d.timeout_secs = Some(t);
            assert!(d.validate().is_err(), "{t}");
        }
        for t in [1, MAX_TIMEOUT_SECS] {
            let mut d = def("unit");
            d.timeout_secs = Some(t);
            assert!(d.validate().is_ok(), "{t}");
        }
    }

    #[test]
    fn rejects_forbidden_env() {
        for name in [
            "PATH",
            "path",
            "GIT_DIR",
            "MY_API_KEY",
            "GIT_CONFIG_COUNT",
            "NODE_OPTIONS",
            "LD_PRELOAD",
            "GH_TOKEN",
            "NPM_TOKEN",
            "DB_PASSWORD",
            "MY_SECRET_X",
            "GIT_AUTHOR_NAME",
            "bad-name",
        ] {
            let mut d = def("unit");
            d.extra_env = vec![(name.into(), "x".into())];
            assert!(d.validate().is_err(), "{name}");
        }
        let mut d = def("unit");
        d.extra_env = vec![
            ("CI".into(), "1".into()),
            ("RUST_BACKTRACE".into(), "1".into()),
        ];
        assert!(d.validate().is_ok());
        d.extra_env = vec![("CI".into(), "a\0b".into())];
        assert!(d.validate().is_err());
    }

    #[test]
    fn rejects_bad_name_and_args() {
        for name in ["", "a\nb", "tab\there", &"n".repeat(MAX_NAME_CHARS + 1)] {
            assert!(def(name).validate().is_err(), "{name:?}");
        }
        assert!(def(&"é".repeat(MAX_NAME_CHARS)).validate().is_ok());
        let mut d = def("unit");
        d.args = vec!["a".into(); MAX_ARGS + 1];
        assert!(d.validate().is_err());
        d.args = vec!["a\0b".into()];
        assert!(d.validate().is_err());
        d.args = vec!["a".repeat(4097)];
        assert!(d.validate().is_err());
        d.args = vec!["a".repeat(4096)];
        assert!(d.validate().is_ok());
    }

    #[test]
    fn rejects_too_many_and_duplicates() {
        let dir = temp_dir();
        let many: Vec<CheckDef> = (0..=MAX_CHECKS_PER_PROJECT)
            .map(|i| def(&format!("c{i}")))
            .collect();
        let path = write_file(&dir, &file_with(PRJ_A, many));
        assert_eq!(
            CheckFile::load(&path).unwrap_err(),
            CheckConfigError::TooMany(PRJ_A.into())
        );
        let path = write_file(&dir, &file_with(PRJ_A, vec![def("unit"), def("unit")]));
        assert_eq!(
            CheckFile::load(&path).unwrap_err(),
            CheckConfigError::DuplicateName(PRJ_A.into())
        );
        let sixteen: Vec<CheckDef> = (0..MAX_CHECKS_PER_PROJECT)
            .map(|i| def(&format!("c{i}")))
            .collect();
        let path = write_file(&dir, &file_with(PRJ_A, sixteen));
        assert!(CheckFile::load(&path).is_ok());
    }

    #[test]
    fn one_bad_entry_rejects_whole_file() {
        let dir = temp_dir();
        let mut third = def("third");
        third.timeout_secs = Some(0);
        let path = write_file(
            &dir,
            &file_with(PRJ_A, vec![def("first"), def("second"), third]),
        );
        assert_eq!(
            CheckFile::load(&path).unwrap_err(),
            CheckConfigError::Invalid {
                index: 2,
                reason: "timeout_secs must be 1..=3600"
            }
        );
    }

    #[test]
    fn rejects_version_and_project_key() {
        let dir = temp_dir();
        let mut file = file_with(PRJ_A, vec![def("unit")]);
        file.version = 2;
        let path = write_file(&dir, &file);
        assert_eq!(
            CheckFile::load(&path).unwrap_err(),
            CheckConfigError::Version(2)
        );
        let path = write_file(&dir, &file_with("not-a-project", vec![def("unit")]));
        assert_eq!(
            CheckFile::load(&path).unwrap_err(),
            CheckConfigError::ProjectKey
        );
    }

    #[test]
    fn json_error_hides_content() {
        let dir = temp_dir();
        let secret = format!("ghp_{}", "0".repeat(36));
        let path = dir.path().join("checks.json");
        std::fs::write(
            &path,
            format!("{{\"version\": 1, \"projects\": {{\"{secret}\": [ broken"),
        )
        .unwrap();
        let err = CheckFile::load(&path).unwrap_err();
        assert_eq!(err, CheckConfigError::Json);
        let shown = format!("{err} {err:?}");
        assert!(!shown.contains(&secret), "{shown}");
        assert!(!shown.contains("ghp_"), "{shown}");
    }

    #[test]
    fn platforms_validated_and_filtered() {
        let mut d = def("unit");
        d.platforms = Some(vec![]);
        assert!(d.validate().is_err());
        d.platforms = Some(vec![CheckPlatform::Linux, CheckPlatform::Linux]);
        assert!(d.validate().is_err());
        d.platforms = Some(vec![
            CheckPlatform::Linux,
            CheckPlatform::Windows,
            CheckPlatform::Macos,
        ]);
        assert!(d.validate().is_ok());

        let other = [
            CheckPlatform::Linux,
            CheckPlatform::Windows,
            CheckPlatform::Macos,
        ]
        .into_iter()
        .find(|p| *p != CheckPlatform::current())
        .unwrap();
        let mut elsewhere = def("elsewhere");
        elsewhere.platforms = Some(vec![other]);
        let mut here = def("here");
        here.platforms = Some(vec![other, CheckPlatform::current()]);
        let dir = temp_dir();
        let path = write_file(
            &dir,
            &file_with(PRJ_A, vec![elsewhere.clone(), here.clone(), def("all")]),
        );
        let loaded = CheckFile::load(&path).unwrap();
        assert_eq!(loaded.for_project(PRJ_A).len(), 3);
        assert_eq!(loaded.runnable_for_project(PRJ_A), vec![&here, &def("all")]);
        // The file format spells platforms in snake_case.
        let json = serde_json::to_string(&elsewhere).unwrap();
        assert!(json.contains("\"platforms\":[\""), "{json}");
    }
}
