//! In-app update (P9-4, owner decision 2026-12-16): check the latest alpha release of the fixed
//! repository, download its NSIS installer and verify it, all through the user's own `gh`.
//!
//! * The repository is the constant [`RELEASE_OWNER`] / [`RELEASE_NAME`]; no caller passes one.
//! * Only tags of the form `v<major>.<minor>.<patch>-alpha.<n>` count ([`release_tag_version`],
//!   the rule of `release.yml` and `scripts/check-version.mjs`). Draft releases are included: the
//!   owner sees them, and `gh release list` returns them only to someone who may.
//! * `gh` runs through [`Gh`] (no shell, allowlisted environment, stderr never returned). Its
//!   exit status 4 means "authentication required" (`gh help exit-codes`).
//! * The installer is started only after its SHA-256 equals the entry for its file name in
//!   `SHA256SUMS.txt` of the same release ([`download_installer`]).

use std::ffi::OsString;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::Duration;

use agentdock_policy::path_scope::{PathIntent, ScopeDecision, ScopedPath, WorkspaceScope};
use serde::Deserialize;
use sha2::{Digest, Sha256};

use crate::github::shapes::GhRequest;
use crate::github::{Gh, GhError, GitHubRepo, MAX_STDOUT};

pub const RELEASE_OWNER: &str = "ChiJiun";
pub const RELEASE_NAME: &str = "agentdock";
/// `gh release list --limit`.
pub const RELEASE_LIST_LIMIT: u32 = 30;
/// Asset names of `release.yml`.
pub const INSTALLER_PATTERN: &str = "AgentDock_*_x64-setup.exe";
pub const SUMS_NAME: &str = "SHA256SUMS.txt";
/// The check is bounded by 30 s (owner decision); a download by 5 minutes.
pub const CHECK_TIMEOUT: Duration = Duration::from_secs(30);
pub const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(300);
/// `SHA256SUMS.txt` is one line per asset; anything larger is not ours.
const MAX_SUMS_BYTES: u64 = 64 * 1024;
const MAX_TAG_CHARS: usize = 64;
/// Folder of the downloaded installers inside the app data directory.
pub const UPDATES_DIR: &str = "updates";

/// Arguments of the NSIS installer: passive UI (`/P`), update mode (`/UPDATE`), restart the app
/// afterwards (`/R`) with no arguments (`/ARGS`). Same set `tauri-plugin-updater` builds for
/// `WindowsUpdateInstallMode::Passive` with `restart_after_install`
/// (plugins/updater/src/updater.rs `updater_parameters`, config.rs `nsis_args` and
/// `nsis_restart_after_install_args`); `installer.nsi` of tauri-cli 2.12.6 honours `/R` only
/// together with `/P` or `/S` (`.onInstSuccess`, lines 788-800).
pub const INSTALLER_ARGS: [&str; 4] = ["/P", "/UPDATE", "/R", "/ARGS"];

/// Declares [`UpdateError`] and everything that has to list every variant, from one list: the
/// enum, its message, its stable IPC code, and `ALL`. A variant can only be added here, and an
/// entry without a code and a message does not parse, so a variant cannot be missing from
/// `ALL`, `code()` or `Display` (the same one-list approach as `contract_enum!` in
/// `agentdock-core`). The tests compare `ALL` with a hand-written list, so adding a variant is
/// a visible change in two places on purpose.
macro_rules! update_errors {
    ($($variant:ident => ($code:literal, $text:literal)),+ $(,)?) => {
        /// Why an update step failed. Never carries `gh` output.
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        pub enum UpdateError { $($variant),+ }

        impl UpdateError {
            /// Every variant, in declaration order.
            pub const ALL: &'static [UpdateError] = &[$(UpdateError::$variant),+];

            /// Stable IPC code (`update.json` `error_codes`).
            pub fn code(self) -> &'static str {
                match self { $(UpdateError::$variant => $code),+ }
            }
        }

        impl std::fmt::Display for UpdateError {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str(match self { $(UpdateError::$variant => $text),+ })
            }
        }

        impl std::error::Error for UpdateError {}
    };
}

update_errors! {
    GhNotFound => ("gh_not_found", "GitHub CLI (gh) not found"),
    NotAuthenticated => ("gh_not_authenticated", "GitHub CLI is not signed in"),
    CheckFailed => ("update_check_failed", "the update check failed"),
    DownloadFailed => ("update_download_failed", "the installer could not be downloaded"),
    VerifyFailed => ("update_verify_failed", "the installer did not match its checksum"),
    LaunchFailed => ("update_launch_failed", "the installer could not be started"),
}

pub fn release_repo() -> GitHubRepo {
    GitHubRepo {
        owner: RELEASE_OWNER.to_string(),
        name: RELEASE_NAME.to_string(),
    }
}

/// A semantic version (semver.org 2.0.0 section 11 ordering; build metadata is dropped).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Semver {
    major: u64,
    minor: u64,
    patch: u64,
    pre: Vec<PreId>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum PreId {
    // Numeric identifiers sort before alphanumeric ones, and by value (derive order = variants).
    Num(u64),
    Text(String),
}

fn number(s: &str) -> Option<u64> {
    let ok = !s.is_empty()
        && s.len() <= 18
        && s.bytes().all(|b| b.is_ascii_digit())
        && (s == "0" || !s.starts_with('0'));
    if ok {
        s.parse().ok()
    } else {
        None
    }
}

impl Semver {
    pub fn parse(text: &str) -> Option<Self> {
        let text = text.split_once('+').map_or(text, |(v, _)| v);
        let (core, pre) = match text.split_once('-') {
            Some((c, p)) => (c, Some(p)),
            None => (text, None),
        };
        let mut parts = core.split('.');
        let (major, minor, patch) = (
            number(parts.next()?)?,
            number(parts.next()?)?,
            number(parts.next()?)?,
        );
        if parts.next().is_some() {
            return None;
        }
        let pre = match pre {
            None => Vec::new(),
            Some(p) => p
                .split('.')
                .map(|id| {
                    let valid = !id.is_empty()
                        && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-');
                    if !valid {
                        return None;
                    }
                    if id.bytes().all(|b| b.is_ascii_digit()) {
                        number(id).map(PreId::Num)
                    } else {
                        Some(PreId::Text(id.to_string()))
                    }
                })
                .collect::<Option<Vec<_>>>()?,
        };
        Some(Self {
            major,
            minor,
            patch,
            pre,
        })
    }
}

impl Ord for Semver {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        use std::cmp::Ordering;
        let core =
            (self.major, self.minor, self.patch).cmp(&(other.major, other.minor, other.patch));
        if core != Ordering::Equal {
            return core;
        }
        match (self.pre.is_empty(), other.pre.is_empty()) {
            (true, true) => Ordering::Equal,
            // A release is greater than any of its pre-releases.
            (true, false) => Ordering::Greater,
            (false, true) => Ordering::Less,
            // Vec ordering is element-wise, and a shorter prefix sorts first.
            (false, false) => self.pre.cmp(&other.pre),
        }
    }
}

impl PartialOrd for Semver {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

/// The version of a tag matching `^v\d+\.\d+\.\d+-alpha\.\d+$`, else `None` (also for numbers
/// with leading zeros or beyond 18 digits, which semver does not allow).
pub fn release_tag_version(tag: &str) -> Option<Semver> {
    if tag.len() > MAX_TAG_CHARS {
        return None;
    }
    let rest = tag.strip_prefix('v')?;
    let (core, n) = rest.split_once("-alpha.")?;
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    if !digits(n) || core.split('.').count() != 3 || !core.split('.').all(digits) {
        return None;
    }
    Semver::parse(rest)
}

/// The newest accepted tag of `gh release list --json ...` output. Rows with other tags are
/// ignored; `Err` only when the output is not the expected JSON.
pub fn latest_release(list_json: &[u8]) -> Result<Option<(String, Semver)>, UpdateError> {
    #[derive(Deserialize)]
    struct Row {
        #[serde(rename = "tagName")]
        tag_name: String,
    }
    let rows: Vec<Row> = serde_json::from_slice(list_json).map_err(|_| UpdateError::CheckFailed)?;
    Ok(rows
        .into_iter()
        .filter_map(|r| release_tag_version(&r.tag_name).map(|v| (r.tag_name, v)))
        .max_by(|a, b| a.1.cmp(&b.1)))
}

/// `Some(tag)` when the newest accepted release is newer than `current`.
pub fn newer_than(current: &Semver, latest: &Option<(String, Semver)>) -> Option<String> {
    latest
        .as_ref()
        .filter(|(_, v)| v > current)
        .map(|(tag, _)| tag.clone())
}

fn map_gh(err: GhError) -> UpdateError {
    match err {
        GhError::NotFound => UpdateError::GhNotFound,
        _ => UpdateError::CheckFailed,
    }
}

/// Exit status 4 of `gh` is "authentication required".
fn map_status(status: i32) -> Result<(), UpdateError> {
    match status {
        0 => Ok(()),
        4 => Err(UpdateError::NotAuthenticated),
        _ => Err(UpdateError::CheckFailed),
    }
}

/// Asks `gh` for the newest accepted release of the fixed repository. `cwd` is any scoped
/// directory (the app data directory).
pub async fn check_latest(
    gh: &Gh,
    cwd: &ScopedPath,
    host_env: &[(String, String)],
) -> Result<Option<(String, Semver)>, UpdateError> {
    let gh = gh.clone().with_limits(CHECK_TIMEOUT, MAX_STDOUT);
    let req = GhRequest::ReleaseList {
        repo: release_repo(),
    };
    let (status, out) = gh
        .request_with_status(cwd, &req, host_env)
        .await
        .map_err(map_gh)?;
    map_status(status)?;
    latest_release(&out)
}

/// `updates/<tag>/` under `data_dir`, emptied and created, as a scoped directory. `tag` must be
/// an accepted tag (so it is one safe path segment).
///
/// Order: `updates/` is created and must be a plain directory (neither a symlink nor a reparse
/// point such as a junction). Then the scope check runs again on `updates/` right before it is
/// listed, and on each old tag folder right before it is removed (`PathIntent::Delete` resolves
/// the full path, links included, so a path that now leads outside the data directory is
/// denied); only folders directly inside `updates/` whose name is an accepted tag are removed.
/// `is_plain_dir` looks at the last path segment only, so the scope checks are what stops
/// `updates/` being swapped for a junction after it was checked.
///
/// Accepted residual risk: between a check and the removal that follows it a process of the
/// same user can still swap the path (microseconds). Closing it needs handle-based deletion
/// (open the directory, then delete relative to the handle); see packet P9-4 §11.
pub fn prepare_download_dir(data_dir: &Path, tag: &str) -> Result<ScopedPath, UpdateError> {
    prepare_download_dir_with(data_dir, tag, &|_, _| {})
}

/// Where [`prepare_download_dir_with`] calls its hook (tests swap paths there).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Step {
    /// `updates/` passed [`is_plain_dir`]; nothing has been listed or scope-checked again.
    UpdatesChecked,
    /// `updates/` was listed; no folder has been checked or removed yet.
    Listed,
}

fn prepare_download_dir_with(
    data_dir: &Path,
    tag: &str,
    hook: &dyn Fn(Step, &Path),
) -> Result<ScopedPath, UpdateError> {
    let fail = || UpdateError::DownloadFailed;
    release_tag_version(tag).ok_or_else(fail)?;
    std::fs::create_dir_all(data_dir).map_err(|_| fail())?;
    let (scope, root) = scoped_root(data_dir).ok_or_else(fail)?;
    let updates = root.join(UPDATES_DIR);
    match std::fs::create_dir(&updates) {
        Err(e) if e.kind() != std::io::ErrorKind::AlreadyExists => return Err(fail()),
        _ => {}
    }
    if !is_plain_dir(&updates) {
        return Err(fail());
    }
    hook(Step::UpdatesChecked, &updates);
    if !in_scope(&scope, &updates) {
        return Err(fail());
    }
    let names: Vec<String> = std::fs::read_dir(&updates)
        .map_err(|_| fail())?
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|name| release_tag_version(name).is_some())
        .collect();
    hook(Step::Listed, &updates);
    for name in names {
        let old = updates.join(name);
        if !is_plain_dir(&old) || !in_scope(&scope, &old) {
            return Err(fail());
        }
        std::fs::remove_dir_all(&old).map_err(|_| fail())?;
    }
    let dir = updates.join(tag);
    std::fs::create_dir(&dir).map_err(|_| fail())?;
    let dir = dir.to_str().ok_or_else(fail)?;
    match scope.check(dir, None, PathIntent::Cwd) {
        ScopeDecision::Allow(p) => Ok(p),
        _ => Err(fail()),
    }
}

/// Whether `path`, fully resolved, is still inside the scope for a delete.
fn in_scope(scope: &WorkspaceScope, path: &Path) -> bool {
    path.to_str().is_some_and(|p| {
        matches!(
            scope.check(p, None, PathIntent::Delete),
            ScopeDecision::Allow(_)
        )
    })
}

/// A directory that is not a symlink, junction or other reparse point.
fn is_plain_dir(path: &Path) -> bool {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return false;
    };
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return false;
        }
    }
    meta.is_dir() && !meta.file_type().is_symlink()
}

/// The scope over `data_dir` and its canonical root. Paths are built from the canonical root,
/// because an 8.3 spelling such as `RUNNER~1` would not be recognised as inside the scope.
fn scoped_root(data_dir: &Path) -> Option<(WorkspaceScope, PathBuf)> {
    let scope = WorkspaceScope::new(&[data_dir.to_path_buf()]).ok()?;
    let root = scope.roots().first()?.clone();
    Some((scope, root))
}

/// Entries `(lowercase hex hash, file name)` of a `sha256sum`-style file (`<hash>  <name>`, or
/// `<hash> *<name>`). `None` when any non-blank line is malformed or a name has a path part.
pub fn parse_sha256sums(text: &str) -> Option<Vec<(String, String)>> {
    let mut entries = Vec::new();
    for line in text.lines().map(str::trim).filter(|l| !l.is_empty()) {
        let (hash, rest) = line.split_once(char::is_whitespace)?;
        let name = rest.trim_start().trim_start_matches('*');
        let bad_name = name.is_empty() || name.contains(['/', '\\', '\0']);
        if hash.len() != 64 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) || bad_name {
            return None;
        }
        entries.push((hash.to_ascii_lowercase(), name.to_string()));
    }
    Some(entries)
}

fn file_sha256(path: &Path) -> std::io::Result<String> {
    let mut file = std::fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(buf.get(..n).unwrap_or_default());
    }
    Ok(hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect())
}

/// SHA-256 of `installer` when `sums_text` has **exactly one** entry for its file name and the
/// hash equals it; `None` otherwise (no entry, two entries, malformed file, wrong hash).
fn verified_hash(installer: &Path, sums_text: &str) -> Option<String> {
    let name = installer.file_name().and_then(|n| n.to_str())?;
    let entries = parse_sha256sums(sums_text)?;
    let mut named = entries.iter().filter(|(_, n)| n == name);
    let (expected, _) = named.next()?;
    if named.next().is_some() {
        return None;
    }
    let actual = file_sha256(installer).ok()?;
    (&actual == expected).then_some(actual)
}

/// Checks `installer` against the entry of its own file name in `sums_text`.
pub fn verify_installer(installer: &Path, sums_text: &str) -> bool {
    verified_hash(installer, sums_text).is_some()
}

/// An installer whose SHA-256 matched its `SHA256SUMS.txt` entry. [`launch_installer`] computes
/// the hash again right before it starts the file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedInstaller {
    pub path: PathBuf,
    sha256: String,
}

/// The one file of `dir` named like [`INSTALLER_PATTERN`].
fn find_installer(dir: &Path) -> Option<PathBuf> {
    let mut found = None;
    for entry in std::fs::read_dir(dir).ok()?.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let matches = name.starts_with("AgentDock_") && name.ends_with("_x64-setup.exe");
        if matches && entry.path().is_file() {
            if found.is_some() {
                return None;
            }
            found = Some(entry.path());
        }
    }
    found
}

/// Downloads the installer and checksum file of `tag` into `dir` (from
/// [`prepare_download_dir`]) and verifies the installer. On a mismatch the installer is deleted.
/// Returns its absolute path.
pub async fn download_installer(
    gh: &Gh,
    dir: &ScopedPath,
    tag: &str,
    host_env: &[(String, String)],
) -> Result<VerifiedInstaller, UpdateError> {
    let gh = gh.clone().with_limits(DOWNLOAD_TIMEOUT, MAX_STDOUT);
    let req = GhRequest::ReleaseDownload {
        repo: release_repo(),
        tag: tag.to_string(),
        dir: dir.as_path().to_path_buf(),
    };
    let (status, _) =
        gh.request_with_status(dir, &req, host_env)
            .await
            .map_err(|e| match map_gh(e) {
                UpdateError::CheckFailed => UpdateError::DownloadFailed,
                other => other,
            })?;
    map_status(status).map_err(|e| match e {
        UpdateError::CheckFailed => UpdateError::DownloadFailed,
        other => other,
    })?;
    let installer = find_installer(dir.as_path()).ok_or(UpdateError::DownloadFailed)?;
    let sums_path = dir.as_path().join(SUMS_NAME);
    let sums = std::fs::File::open(&sums_path).ok().and_then(|f| {
        let mut text = String::new();
        f.take(MAX_SUMS_BYTES).read_to_string(&mut text).ok()?;
        Some(text)
    });
    match sums.and_then(|text| verified_hash(&installer, &text)) {
        Some(sha256) => Ok(VerifiedInstaller {
            path: installer,
            sha256,
        }),
        None => {
            let _ = std::fs::remove_file(&installer);
            Err(UpdateError::VerifyFailed)
        }
    }
}

/// What the host contributes: the PATH directories `gh` is looked up in and the process
/// environment (`gh` filters it to its own allowlist).
#[derive(Debug, Clone, Copy)]
pub struct Host<'a> {
    pub path_dirs: &'a [PathBuf],
    pub env: &'a [(String, String)],
}

/// Why [`prepare_installer`] refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PrepareError {
    /// The tag is not the newest accepted release, or that release is not newer than the
    /// running version.
    NotLatest,
    Update(UpdateError),
}

async fn locate(data_dir: &Path, host: &Host<'_>) -> Result<(Gh, ScopedPath), UpdateError> {
    let gh = Gh::discover(None, host.path_dirs)
        .await
        .map_err(|_| UpdateError::GhNotFound)?;
    let (scope, root) = scoped_root(data_dir).ok_or(UpdateError::CheckFailed)?;
    match scope.check(&root.to_string_lossy(), None, PathIntent::Cwd) {
        ScopeDecision::Allow(cwd) => Ok((gh, cwd)),
        _ => Err(UpdateError::CheckFailed),
    }
}

/// The tag of a release newer than `current`, if there is one.
pub async fn check_for_update(
    data_dir: &Path,
    host: &Host<'_>,
    current: &Semver,
) -> Result<Option<String>, UpdateError> {
    let (gh, cwd) = locate(data_dir, host).await?;
    let latest = check_latest(&gh, &cwd, host.env).await?;
    Ok(newer_than(current, &latest))
}

/// Everything up to a verified installer: `tag` must be the newest accepted release **now**
/// (checked again here, not trusted from an earlier check) and newer than `current`; then it is
/// downloaded into `<data_dir>/updates/<tag>/` and its hash verified.
pub async fn prepare_installer(
    data_dir: &Path,
    host: &Host<'_>,
    current: &Semver,
    tag: &str,
) -> Result<VerifiedInstaller, PrepareError> {
    release_tag_version(tag).ok_or(PrepareError::NotLatest)?;
    let (gh, cwd) = locate(data_dir, host).await.map_err(PrepareError::Update)?;
    let latest = check_latest(&gh, &cwd, host.env)
        .await
        .map_err(PrepareError::Update)?;
    if newer_than(current, &latest).as_deref() != Some(tag) {
        return Err(PrepareError::NotLatest);
    }
    let dir = prepare_download_dir(data_dir, tag).map_err(PrepareError::Update)?;
    download_installer(&gh, &dir, tag, host.env)
        .await
        .map_err(PrepareError::Update)
}

/// Removed from the installer environment: the variables that point Git or `gh` at another
/// repository or host (`GIT_*`, `GH_HOST`, `GH_REPO`, `GH_ENTERPRISE_HOST`,
/// `GH_ENTERPRISE_TOKEN`, `GITHUB_ENTERPRISE_TOKEN`; any case). This is the base list of
/// `agentdock_process::env::is_retargeting_env_name` (what `child_env` refuses) minus
/// `GH_CONFIG_DIR`, plus the two enterprise tokens (the same names `gh_env` blocks). Not
/// "one shared list": the installer differs in those two ways on purpose.
fn installer_drops(name: &str) -> bool {
    (agentdock_process::env::is_retargeting_env_name(name)
        && !name.eq_ignore_ascii_case("GH_CONFIG_DIR"))
        || ["GH_ENTERPRISE_TOKEN", "GITHUB_ENTERPRISE_TOKEN"]
            .iter()
            .any(|t| name.eq_ignore_ascii_case(t))
}

/// The environment of the installer process (owner decision 2026-12-16, P9-4 §11): AgentDock's
/// own, complete, so that the NSIS `/R` relaunch starts the app as a normal start would
/// (API keys, proxy settings, `GH_TOKEN` and `GH_CONFIG_DIR`, which AgentDock itself hands to
/// `gh`, survive an update). Only the names in [`installer_drops`] are removed. This exception
/// covers the hash-verified installer only; agents, checks, git and `gh` keep the allowlist.
pub fn installer_env(host_env: &[(String, String)]) -> Vec<(OsString, OsString)> {
    host_env
        .iter()
        .filter(|(name, _)| !installer_drops(name))
        .map(|(n, v)| (OsString::from(n), OsString::from(v)))
        .collect()
}

/// Starts the verified installer detached (it must outlive AgentDock) and returns at once. No
/// shell. The hash is computed again immediately before the start; a changed file is deleted and
/// refused (`VerifyFailed`). The installer is `currentUser` mode (`tauri.conf.json`), so no
/// elevation prompt is needed and plain process creation is enough.
pub fn launch_installer(
    installer: &VerifiedInstaller,
    host_env: &[(String, String)],
) -> Result<(), UpdateError> {
    let path = &installer.path;
    if !path.is_absolute() || !path.is_file() {
        return Err(UpdateError::LaunchFailed);
    }
    if file_sha256(path).ok().as_deref() != Some(installer.sha256.as_str()) {
        let _ = std::fs::remove_file(path);
        return Err(UpdateError::VerifyFailed);
    }
    let mut cmd = std::process::Command::new(path);
    cmd.args(INSTALLER_ARGS)
        .env_clear()
        .envs(installer_env(host_env))
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        cmd.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP);
    }
    // The handle is dropped without waiting: the installer keeps running after AgentDock exits.
    cmd.spawn().map(drop).map_err(|_| UpdateError::LaunchFailed)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(s: &str) -> Semver {
        Semver::parse(s).unwrap()
    }

    fn tag_json(tags: &[&str]) -> Vec<u8> {
        let rows: Vec<_> = tags
            .iter()
            .map(|t| serde_json::json!({"tagName": t, "isDraft": true, "isPrerelease": true, "createdAt": "2026-12-16T06:16:30Z"}))
            .collect();
        serde_json::to_vec(&rows).unwrap()
    }

    #[test]
    fn semver_orders_prereleases_by_the_spec() {
        // semver.org section 11 example chain.
        let chain = [
            "1.0.0-alpha",
            "1.0.0-alpha.1",
            "1.0.0-alpha.beta",
            "1.0.0-beta",
            "1.0.0-beta.2",
            "1.0.0-beta.11",
            "1.0.0-rc.1",
            "1.0.0",
        ];
        for pair in chain.windows(2) {
            assert!(v(pair[0]) < v(pair[1]), "{} < {}", pair[0], pair[1]);
        }
        assert!(v("0.1.0-alpha.2") < v("0.1.0-alpha.10"));
        assert!(v("0.1.0-alpha.10") < v("0.1.0"));
        assert!(v("0.1.0-alpha.9") < v("0.2.0-alpha.0"));
        assert!(v("0.9.0") < v("0.10.0"));
        assert_eq!(v("1.2.3+build.5"), v("1.2.3"));
    }

    #[test]
    fn semver_rejects_malformed_versions() {
        for bad in [
            "",
            "1",
            "1.2",
            "1.2.3.4",
            "01.2.3",
            "1.2.3-",
            "1.2.3-alpha..1",
            "1.2.3-01",
            "a.b.c",
            "1.2.-3",
            "1.2.3-al_pha",
            "99999999999999999999.0.0",
        ] {
            assert!(Semver::parse(bad).is_none(), "{bad:?}");
        }
    }

    #[test]
    fn only_alpha_tags_are_accepted() {
        for ok in ["v0.1.0-alpha.0", "v10.20.30-alpha.123"] {
            assert!(release_tag_version(ok).is_some(), "{ok}");
        }
        for bad in [
            "0.1.0-alpha.0",
            "v0.1.0",
            "v0.1.0-alpha",
            "v0.1.0-alpha.",
            "v0.1.0-beta.1",
            "v0.1.0-alpha.1.2",
            "v0.1-alpha.1",
            "v0.1.0-alpha.1+x",
            "v0.1.0-alpha.-1",
            "v0.1.0-alpha.1 ",
            "V0.1.0-alpha.1",
            "v01.1.0-alpha.1",
            "v0.1.0-alpha.01",
            "-v0.1.0-alpha.1",
            "v0.1.0-alpha.1\n",
            "v0.1.0-ALPHA.1",
            "v\u{0660}.1.0-alpha.1",
            "v0.1.0-alpha.\u{ff11}",
            "v0.\u{0661}.0-alpha.1",
            "",
        ] {
            assert!(release_tag_version(bad).is_none(), "{bad:?}");
        }
        assert!(release_tag_version(&format!("v0.1.0-alpha.{}", "9".repeat(60))).is_none());
    }

    #[test]
    fn latest_release_picks_the_highest_accepted_tag_drafts_included() {
        let json = tag_json(&[
            "v0.1.0-alpha.2",
            "v0.1.0-alpha.10",
            "v0.1.0-alpha.9",
            "v9.9.9",
            "v9.9.9-beta.1",
            "nightly",
        ]);
        let (tag, _) = latest_release(&json).unwrap().unwrap();
        assert_eq!(tag, "v0.1.0-alpha.10");
        assert_eq!(latest_release(&tag_json(&["v1.0.0", "x"])).unwrap(), None);
        assert_eq!(latest_release(b"[]").unwrap(), None);
        assert_eq!(latest_release(b"not json"), Err(UpdateError::CheckFailed));
        assert_eq!(latest_release(b"{}"), Err(UpdateError::CheckFailed));
    }

    #[test]
    fn newer_than_compares_with_the_running_version() {
        let latest = latest_release(&tag_json(&["v0.1.0-alpha.1"])).unwrap();
        assert_eq!(
            newer_than(&v("0.1.0-alpha.0"), &latest).as_deref(),
            Some("v0.1.0-alpha.1")
        );
        assert_eq!(newer_than(&v("0.1.0-alpha.1"), &latest), None);
        assert_eq!(newer_than(&v("0.1.0-alpha.2"), &latest), None);
        assert_eq!(newer_than(&v("0.1.0"), &latest), None);
        assert_eq!(newer_than(&v("0.1.0"), &None), None);
    }

    const H1: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    #[test]
    fn sums_parse_lines_and_reject_malformed_ones() {
        let text = format!(
            "{H1}  AgentDock_0.1.0-alpha.1_x64-setup.exe\r\n\n{} *other.txt\n",
            H1.to_uppercase()
        );
        let entries = parse_sha256sums(&text).unwrap();
        assert_eq!(entries.len(), 2);
        assert_eq!(
            entries[0],
            (
                H1.to_string(),
                "AgentDock_0.1.0-alpha.1_x64-setup.exe".to_string()
            )
        );
        assert_eq!(entries[1], (H1.to_string(), "other.txt".to_string()));
        assert_eq!(parse_sha256sums("").unwrap(), vec![]);
        for bad in [
            "nothex  a.exe".to_string(),
            format!("{} a.exe", &H1[..63]),
            H1.to_string(),
            format!("{H1}  "),
            format!("{H1}  ..\\evil.exe"),
            format!("{H1}  sub/evil.exe"),
            format!("{H1}  ok.exe\nbroken line"),
        ] {
            assert_eq!(parse_sha256sums(&bad), None, "{bad:?}");
        }
    }

    fn temp(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "agent dock 測試-update-{tag}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn verify_requires_a_matching_entry_for_this_file_name() {
        let dir = temp("verify");
        let exe = dir.join("AgentDock_0.1.0-alpha.1_x64-setup.exe");
        std::fs::write(&exe, b"installer bytes").unwrap();
        let good = file_sha256(&exe).unwrap();
        // Known SHA-256 of "installer bytes" is not needed: the check is hash(file) == entry.
        let name = exe.file_name().unwrap().to_str().unwrap();
        assert!(verify_installer(&exe, &format!("{good}  {name}\n")));
        assert!(verify_installer(
            &exe,
            &format!("{}  {name}\n", good.to_uppercase())
        ));
        assert!(
            !verify_installer(&exe, &format!("{H1}  {name}\n")),
            "wrong hash"
        );
        assert!(
            !verify_installer(&exe, &format!("{good}  other.exe\n")),
            "name mismatch"
        );
        assert!(!verify_installer(&exe, "garbage"), "malformed");
        assert!(!verify_installer(&exe, ""), "empty");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn sha256_of_known_input() {
        let dir = temp("known");
        let f = dir.join("a.bin");
        std::fs::write(&f, b"abc").unwrap();
        assert_eq!(
            file_sha256(&f).unwrap(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn installer_args_are_the_updater_plugins_passive_restart_set() {
        assert_eq!(INSTALLER_ARGS, ["/P", "/UPDATE", "/R", "/ARGS"]);
    }

    #[test]
    fn download_dir_is_emptied_and_only_for_accepted_tags() {
        let data = temp("dir");
        let first = prepare_download_dir(&data, "v0.1.0-alpha.1").unwrap();
        std::fs::write(first.as_path().join("stale.txt"), b"x").unwrap();
        let again = prepare_download_dir(&data, "v0.1.0-alpha.1").unwrap();
        assert!(!again.as_path().join("stale.txt").exists());
        assert!(again.as_path().ends_with("v0.1.0-alpha.1"));
        for bad in ["..", "v0.1.0", "../v0.1.0-alpha.1", ""] {
            assert_eq!(
                prepare_download_dir(&data, bad).unwrap_err(),
                UpdateError::DownloadFailed
            );
        }
        let _ = std::fs::remove_dir_all(data);
    }

    #[test]
    fn exit_status_4_is_not_authenticated() {
        assert_eq!(map_status(0), Ok(()));
        assert_eq!(map_status(4), Err(UpdateError::NotAuthenticated));
        assert_eq!(map_status(1), Err(UpdateError::CheckFailed));
        assert_eq!(map_status(-1), Err(UpdateError::CheckFailed));
    }

    fn pair(n: &str, v: &str) -> (String, String) {
        (n.to_string(), v.to_string())
    }

    fn names(env: &[(OsString, OsString)]) -> Vec<String> {
        env.iter()
            .map(|(n, _)| n.to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn installer_env_keeps_the_hosts_own_variables() {
        let host = [
            pair("ANTHROPIC_API_KEY", "k"),
            pair("HTTPS_PROXY", "http://p"),
            pair("GH_TOKEN", "t"),
            pair("GH_CONFIG_DIR", "C:\\gh"),
            pair("MY_CUSTOM", "c"),
            pair("PATH", "x"),
        ];
        let env = installer_env(&host);
        assert_eq!(env.len(), host.len());
        for (name, value) in &host {
            assert!(
                env.iter()
                    .any(|(n, v)| n.to_string_lossy() == *name && v.to_string_lossy() == *value),
                "{name}"
            );
        }
    }

    #[test]
    fn installer_env_drops_git_and_github_retargeting_variables() {
        let retargeting = [
            "GIT_DIR",
            "git_work_tree",
            "GIT_INDEX_FILE",
            "GIT_ANYTHING_ELSE",
            "GH_HOST",
            "gh_repo",
            "GH_ENTERPRISE_HOST",
            "GH_ENTERPRISE_TOKEN",
            "github_enterprise_token",
        ];
        let mut host: Vec<_> = retargeting.iter().map(|n| pair(n, "x")).collect();
        host.push(pair("KEEP", "1"));
        assert_eq!(names(&installer_env(&host)), ["KEEP"]);
    }

    #[test]
    fn two_entries_for_one_file_name_fail_verification() {
        let dir = temp("dup");
        let file = dir.join("AgentDock_0.1.0-alpha.1_x64-setup.exe");
        std::fs::write(&file, b"abc").unwrap();
        let good = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        let one = format!("{good}  AgentDock_0.1.0-alpha.1_x64-setup.exe\n");
        assert!(verify_installer(&file, &one));
        let same_twice = format!("{one}{one}");
        assert!(!verify_installer(&file, &same_twice));
        let other = format!(
            "{}  AgentDock_0.1.0-alpha.1_x64-setup.exe\n",
            "0".repeat(64)
        );
        assert!(!verify_installer(&file, &format!("{one}{other}")));
        assert!(!verify_installer(&file, &format!("{other}{one}")));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn all_lists_exactly_the_known_errors_with_distinct_codes() {
        // A hand-written oracle: adding a variant to `update_errors!` must change this too.
        let codes: Vec<&str> = UpdateError::ALL.iter().map(|e| e.code()).collect();
        assert_eq!(
            codes,
            [
                "gh_not_found",
                "gh_not_authenticated",
                "update_check_failed",
                "update_download_failed",
                "update_verify_failed",
                "update_launch_failed",
            ]
        );
        let mut sorted = codes.clone();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(sorted.len(), codes.len());
    }

    #[test]
    fn older_tag_folders_are_removed_but_other_names_are_left() {
        let data = temp("older");
        let updates = data.join("updates");
        for d in ["v0.1.0-alpha.0", "v0.1.0-alpha.1", "notes"] {
            std::fs::create_dir_all(updates.join(d)).unwrap();
            std::fs::write(updates.join(d).join("f.txt"), b"x").unwrap();
        }
        prepare_download_dir(&data, "v0.1.0-alpha.2").unwrap();
        assert!(!updates.join("v0.1.0-alpha.0").exists());
        assert!(!updates.join("v0.1.0-alpha.1").exists());
        assert!(updates.join("v0.1.0-alpha.2").is_dir());
        assert!(updates.join("notes").join("f.txt").is_file());
        let _ = std::fs::remove_dir_all(data);
    }

    /// `data/elsewhere/v0.1.0-alpha.9/keep.txt`, all inside `data`, so the scope check alone
    /// would allow it: only the reparse-point check can refuse these cases.
    #[cfg(windows)]
    fn data_with_elsewhere(tag: &str) -> (PathBuf, PathBuf) {
        let data = temp(tag);
        let elsewhere = data.join("elsewhere");
        std::fs::create_dir_all(elsewhere.join("v0.1.0-alpha.9")).unwrap();
        std::fs::write(elsewhere.join("v0.1.0-alpha.9").join("keep.txt"), b"x").unwrap();
        (data, elsewhere)
    }

    #[cfg(windows)]
    #[test]
    fn updates_that_is_a_junction_is_refused_and_its_target_kept() {
        let (data, elsewhere) = data_with_elsewhere("junction-updates");
        junction::create(&elsewhere, data.join("updates")).unwrap();
        assert_eq!(
            prepare_download_dir(&data, "v0.1.0-alpha.1").unwrap_err(),
            UpdateError::DownloadFailed
        );
        assert!(elsewhere.join("v0.1.0-alpha.9").join("keep.txt").is_file());
        assert!(!elsewhere.join("v0.1.0-alpha.1").exists());
        let _ = std::fs::remove_dir(data.join("updates"));
        let _ = std::fs::remove_dir_all(data);
    }

    #[cfg(windows)]
    #[test]
    fn a_tag_folder_that_is_a_junction_is_refused_and_its_target_kept() {
        let (data, elsewhere) = data_with_elsewhere("junction-child");
        std::fs::create_dir(data.join("updates")).unwrap();
        let target = elsewhere.join("v0.1.0-alpha.9");
        let link = data.join("updates").join("v0.1.0-alpha.8");
        junction::create(&target, &link).unwrap();
        assert_eq!(
            prepare_download_dir(&data, "v0.1.0-alpha.1").unwrap_err(),
            UpdateError::DownloadFailed
        );
        assert!(target.join("keep.txt").is_file());
        assert!(link.exists(), "the junction itself is left alone");
        let _ = std::fs::remove_dir(&link);
        let _ = std::fs::remove_dir_all(data);
    }

    /// Replaces `updates` (already checked as a plain directory) by a junction to `outside`,
    /// keeping the original under another name.
    #[cfg(windows)]
    fn swap_for_junction(updates: &Path, outside: &Path) {
        let parked = updates.with_file_name("updates-parked");
        std::fs::rename(updates, &parked).unwrap();
        junction::create(outside, updates).unwrap();
    }

    #[cfg(windows)]
    fn outside_with(tag: &str, name: &str) -> PathBuf {
        let outside = temp(name);
        std::fs::create_dir_all(outside.join(tag)).unwrap();
        std::fs::write(outside.join(tag).join("keep.txt"), b"x").unwrap();
        outside
    }

    #[cfg(windows)]
    #[test]
    fn updates_swapped_for_a_junction_after_the_plain_check_is_refused() {
        let data = temp("swap-updates");
        let outside = outside_with("notes", "swap-updates-outside");
        let swapped = std::cell::Cell::new(false);
        let err = prepare_download_dir_with(&data, "v0.1.0-alpha.1", &|step, updates| {
            if step == Step::UpdatesChecked {
                swap_for_junction(updates, &outside);
                swapped.set(true);
            }
        })
        .unwrap_err();
        assert!(swapped.get(), "the hook ran");
        assert_eq!(err, UpdateError::DownloadFailed);
        assert!(outside.join("notes").join("keep.txt").is_file());
        assert!(
            !outside.join("v0.1.0-alpha.1").exists(),
            "nothing was created through the junction"
        );
        let _ = std::fs::remove_dir(data.join("updates"));
        let _ = std::fs::remove_dir_all(data);
        let _ = std::fs::remove_dir_all(outside);
    }

    #[cfg(windows)]
    #[test]
    fn updates_swapped_for_a_junction_after_listing_does_not_delete_outside() {
        let data = temp("swap-listed");
        let outside = outside_with("v0.1.0-alpha.8", "swap-listed-outside");
        // The real `updates/` holds the folder that gets listed.
        std::fs::create_dir_all(data.join("updates").join("v0.1.0-alpha.8")).unwrap();
        let swapped = std::cell::Cell::new(false);
        let err = prepare_download_dir_with(&data, "v0.1.0-alpha.1", &|step, updates| {
            if step == Step::Listed {
                swap_for_junction(updates, &outside);
                swapped.set(true);
            }
        })
        .unwrap_err();
        assert!(swapped.get(), "the hook ran");
        assert_eq!(err, UpdateError::DownloadFailed);
        assert!(outside.join("v0.1.0-alpha.8").join("keep.txt").is_file());
        let _ = std::fs::remove_dir(data.join("updates"));
        let _ = std::fs::remove_dir_all(data);
        let _ = std::fs::remove_dir_all(outside);
    }
}
