//! Workspace trust gate (P3-9 §5 step 5): every code path that starts an agent process calls
//! [`TrustGate::check_before_launch`] first (P8-3 is the only one in alpha), and launches only on
//! `Ok`.
//!
//! * Nothing is cached: every call loads the rules, re-scans the worktree and the main checkout,
//!   and reads the trust file, because an agent can edit `.claude/settings.json` in its worktree
//!   during a run and the next launch (repair, reviewer) must see it.
//! * Fail closed: a trust file or a user rules file that cannot be read or parsed, and a root that
//!   does not exist, are `Err(Store)` (the message names the file or the root, never contents);
//!   P8-3 pauses on every `Err`.
//! * One record per project (P3-9 §5 step 5): parallel tasks whose worktree configuration differs
//!   make each other ask again. That only asks more often; it never launches on a mismatch.
//! * Known limit (P3-9 §11): the agent runs as the same OS user and can rewrite the trust file or
//!   the user rules file through its own shell. The gate stops a repository's configuration from
//!   running before the user saw it; it does not defend against an agent already running.

use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};

use agentdock_core::time::Timestamp;
use agentdock_policy::trust::rules::load_rules;
use agentdock_policy::trust::scan::{scan, DetectedConfig, ScanRoot};
use agentdock_policy::trust::{
    detected_digest, evaluate, record_entries, NeedReason, TrustRecord, TrustStatus,
};
use agentdock_policy::WorkspaceScope;

/// Trust file format version.
const TRUST_FILE_VERSION: u32 = 1;
/// Most records kept; confirming one more drops the oldest (that project simply asks again).
pub const MAX_RECORDS: usize = 256;

#[derive(Debug, thiserror::Error)]
pub enum TrustError {
    #[error("workspace trust required")]
    Required {
        reason: NeedReason,
        shown_digest: String,
    },
    #[error("what you confirmed is no longer what is on disk; review it again")]
    DigestMismatch,
    #[error("trust store unavailable: {0}")]
    Store(String),
}

/// `<app data>/workspace-trust.json`.
#[derive(Debug, serde::Serialize, serde::Deserialize)]
struct TrustFile {
    version: u32,
    records: Vec<TrustRecord>,
}

/// What [`TrustGate::inspect`] returns.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrustReport {
    pub status: TrustStatus,
    /// As scanned now; empty when nothing was found.
    pub detected: Vec<DetectedConfig>,
    /// The effective rules version (`load_rules`).
    pub rules_version: String,
}

/// One scan of a project: the canonical main checkout, what was found, the rules version.
struct Scanned {
    project_root: String,
    detected: Vec<DetectedConfig>,
    rules_version: String,
}

pub struct TrustGate {
    trust_file: PathBuf,
    rules_file: PathBuf,
    /// Serializes read-modify-write of the trust file within this process.
    lock: Mutex<()>,
}

impl TrustGate {
    /// `trust_file` = `<app data>/workspace-trust.json`, `rules_file` = `<app data>/trust-rules.json`.
    pub fn new(trust_file: PathBuf, rules_file: PathBuf) -> Self {
        Self {
            trust_file,
            rules_file,
            lock: Mutex::new(()),
        }
    }

    /// Scans `project_root` (and `worktree` when given) and compares with the project's record.
    pub fn status(
        &self,
        project_root: &Path,
        worktree: Option<&Path>,
    ) -> Result<TrustStatus, TrustError> {
        Ok(self.inspect(project_root, worktree)?.status)
    }

    /// [`TrustGate::status`] plus what the dialog shows in every state: the entries as scanned
    /// now (also when trusted) and the effective rules version.
    pub fn inspect(
        &self,
        project_root: &Path,
        worktree: Option<&Path>,
    ) -> Result<TrustReport, TrustError> {
        let _guard = self.guard();
        let file = self.read_file()?;
        let scanned = self.scan(project_root, worktree)?;
        let record = file
            .records
            .iter()
            .find(|r| same_root(&r.project_root, &scanned.project_root));
        let detected = scanned.detected.clone();
        Ok(TrustReport {
            status: evaluate(record, scanned.detected, &scanned.rules_version),
            detected,
            rules_version: scanned.rules_version,
        })
    }

    /// Called by the Tauri command after the user clicked "Trust". Re-scans; `Err(DigestMismatch)`
    /// if the result differs from `shown_digest`; `Err(Required{Unfingerprintable})` while an
    /// entry has a problem (confirming cannot help). Replaces the project's record with the set it
    /// just scanned, worktree entries included. Never called by orchestrator code.
    pub fn confirm(
        &self,
        project_root: &Path,
        worktree: Option<&Path>,
        shown_digest: &str,
    ) -> Result<(), TrustError> {
        let _guard = self.guard();
        let mut file = self.read_file()?;
        let scanned = self.scan(project_root, worktree)?;
        let digest = detected_digest(&scanned.detected);
        if digest.is_empty() || digest != shown_digest {
            return Err(TrustError::DigestMismatch);
        }
        if scanned.detected.iter().any(|d| d.problem.is_some()) {
            return Err(TrustError::Required {
                reason: NeedReason::Unfingerprintable,
                shown_digest: digest,
            });
        }
        file.records
            .retain(|r| !same_root(&r.project_root, &scanned.project_root));
        file.records.push(TrustRecord {
            project_root: scanned.project_root,
            confirmed_at: Timestamp::now(),
            rules_version: scanned.rules_version,
            detected: record_entries(&scanned.detected),
        });
        while file.records.len() > MAX_RECORDS {
            let oldest = file
                .records
                .iter()
                .enumerate()
                .min_by_key(|(_, r)| r.confirmed_at)
                .map(|(i, _)| i);
            match oldest {
                Some(i) => drop(file.records.remove(i)),
                None => break,
            }
        }
        self.write_file(&file)
    }

    /// Removes the project's record; the next launch asks again.
    pub fn revoke(&self, project_root: &Path) -> Result<(), TrustError> {
        let _guard = self.guard();
        let mut file = self.read_file()?;
        // A project folder that no longer exists is matched by its path as given.
        let key = WorkspaceScope::new(&[project_root.to_path_buf()])
            .ok()
            .and_then(|scope| scope.roots().first().map(|r| r.display().to_string()))
            .unwrap_or_else(|| project_root.display().to_string());
        let before = file.records.len();
        file.records.retain(|r| !same_root(&r.project_root, &key));
        if file.records.len() == before {
            return Ok(());
        }
        self.write_file(&file)
    }

    /// The only call the launch path makes. Re-scans every time (no cache); `Ok` only for
    /// [`TrustStatus::Trusted`]. Every `Err` means: do not launch.
    pub fn check_before_launch(
        &self,
        project_root: &Path,
        worktree: &Path,
    ) -> Result<(), TrustError> {
        match self.status(project_root, Some(worktree))? {
            TrustStatus::Trusted => Ok(()),
            TrustStatus::NeedsConfirmation {
                reason,
                shown_digest,
                ..
            } => Err(TrustError::Required {
                reason,
                shown_digest,
            }),
        }
    }

    /// Whether the main checkout alone is what the user confirmed, for the tier declaration
    /// (P2-10b): the record exists, has the current rules version, and its main-checkout entries
    /// equal a scan of the main checkout without problems. The record's worktree entries are
    /// ignored: a launch confirms the main checkout together with a worktree, so
    /// [`TrustGate::status`] without that worktree would never be `Trusted`.
    pub fn main_checkout_trusted(&self, project_root: &Path) -> Result<bool, TrustError> {
        let _guard = self.guard();
        let file = self.read_file()?;
        let scanned = self.scan(project_root, None)?;
        let record = file
            .records
            .into_iter()
            .find(|r| same_root(&r.project_root, &scanned.project_root))
            .map(|mut r| {
                r.detected
                    .retain(|(root, _, _)| *root == ScanRoot::MainCheckout);
                r
            });
        let status = evaluate(record.as_ref(), scanned.detected, &scanned.rules_version);
        Ok(status == TrustStatus::Trusted)
    }

    /// The workspace-relative paths of the effective rules, for `ClientFsService` (P4-6b): an
    /// ACP fs write never changes them. An unreadable user rules file is `Err` (the launch is
    /// refused, as in [`TrustGate::check_before_launch`]).
    pub fn agent_config_paths(&self) -> Result<Vec<String>, TrustError> {
        let (rules, _, error) = load_rules(&self.rules_file);
        match error {
            Some(error) => Err(TrustError::Store(format!(
                "{}: {error}; fix or remove the file",
                self.rules_file.display()
            ))),
            None => Ok(crate::client_fs::agent_config_paths(&rules)),
        }
    }

    fn guard(&self) -> MutexGuard<'_, ()> {
        self.lock.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Loads the rules (an invalid user file is `Err(Store)`), builds the scope from both roots
    /// on every call and scans. Logs every detected entry and problem (names, never contents).
    fn scan(&self, project_root: &Path, worktree: Option<&Path>) -> Result<Scanned, TrustError> {
        let (rules, rules_version, error) = load_rules(&self.rules_file);
        if let Some(error) = error {
            return Err(TrustError::Store(format!(
                "{}: {error}; fix or remove the file",
                self.rules_file.display()
            )));
        }
        let mut roots: Vec<(PathBuf, ScanRoot)> = Vec::with_capacity(2);
        if let Some(worktree) = worktree {
            roots.push((worktree.to_path_buf(), ScanRoot::Worktree));
        }
        roots.push((project_root.to_path_buf(), ScanRoot::MainCheckout));
        let paths: Vec<PathBuf> = roots.iter().map(|(p, _)| p.clone()).collect();
        let labels: Vec<ScanRoot> = roots.iter().map(|(_, l)| *l).collect();
        let scope = WorkspaceScope::new(&paths).map_err(|_| unavailable_root(&roots))?;
        let project_root = match scope.roots().last() {
            Some(root) => root.display().to_string(),
            None => return Err(unavailable_root(&roots)),
        };
        let detected = scan(&scope, &labels, &rules);
        for entry in &detected {
            tracing::warn!(
                rule_id = %entry.rule_id,
                rel_path = %entry.rel_path,
                root = ?entry.root,
                problem = ?entry.problem,
                "workspace trust: project-level agent configuration detected"
            );
        }
        Ok(Scanned {
            project_root,
            detected,
            rules_version,
        })
    }

    fn read_file(&self) -> Result<TrustFile, TrustError> {
        let invalid = || {
            TrustError::Store(format!(
                "{} is not a valid trust file; fix or remove it",
                self.trust_file.display()
            ))
        };
        let bytes = match std::fs::read(&self.trust_file) {
            Ok(bytes) => bytes,
            Err(err) if err.kind() == ErrorKind::NotFound => {
                return Ok(TrustFile {
                    version: TRUST_FILE_VERSION,
                    records: Vec::new(),
                })
            }
            Err(err) => {
                return Err(TrustError::Store(format!(
                    "cannot read {} ({})",
                    self.trust_file.display(),
                    err.kind()
                )))
            }
        };
        let file: TrustFile = serde_json::from_slice(&bytes).map_err(|_| invalid())?;
        if file.version != TRUST_FILE_VERSION || file.records.len() > MAX_RECORDS {
            return Err(invalid());
        }
        Ok(file)
    }

    /// Atomic with `std` only: `<file>.tmp` in the same directory, `sync_all`, then `rename`
    /// (which replaces an existing file on Windows too). The temp file is removed on failure.
    fn write_file(&self, file: &TrustFile) -> Result<(), TrustError> {
        let failed = |err: std::io::Error| {
            TrustError::Store(format!(
                "cannot write {} ({})",
                self.trust_file.display(),
                err.kind()
            ))
        };
        let text = serde_json::to_vec_pretty(file)
            .map_err(|_| failed(std::io::Error::from(ErrorKind::InvalidData)))?;
        let mut name = self
            .trust_file
            .file_name()
            .map(|n| n.to_os_string())
            .unwrap_or_default();
        name.push(".tmp");
        let tmp = self.trust_file.with_file_name(name);
        let write = || -> std::io::Result<()> {
            if let Some(parent) = self.trust_file.parent() {
                std::fs::create_dir_all(parent)?;
            }
            let mut out = std::fs::File::create(&tmp)?;
            out.write_all(&text)?;
            out.sync_all()?;
            drop(out);
            std::fs::rename(&tmp, &self.trust_file)
        };
        write().map_err(|err| {
            let _ = std::fs::remove_file(&tmp);
            failed(err)
        })
    }
}

/// Names the first root that is missing, not absolute or not a directory.
fn unavailable_root(roots: &[(PathBuf, ScanRoot)]) -> TrustError {
    let Some((path, label)) = roots
        .iter()
        .find(|(path, _)| WorkspaceScope::new(std::slice::from_ref(path)).is_err())
        .or_else(|| roots.first())
    else {
        return TrustError::Store("no folder to scan".to_string());
    };
    let which = match label {
        ScanRoot::Worktree => "worktree",
        ScanRoot::MainCheckout => "main checkout",
    };
    TrustError::Store(format!(
        "the {which} {} is not an existing folder",
        path.display()
    ))
}

/// Record keys are dunce-canonical; Windows compares them case-insensitively.
fn same_root(a: &str, b: &str) -> bool {
    if cfg!(windows) {
        a.to_lowercase() == b.to_lowercase()
    } else {
        a == b
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// A temp directory with a space and CJK characters (CONVENTIONS §5), removed on drop.
    struct Temp(PathBuf);

    impl Temp {
        fn new(tag: &str) -> Self {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let dir = std::env::temp_dir().join(format!(
                "agent dock 測試-trust-{tag}-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::SeqCst)
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Temp(dir)
        }
        fn path(&self) -> &Path {
            &self.0
        }
        fn write(&self, rel: &str, content: &str) {
            let path = rel.split('/').fold(self.0.clone(), |p, c| p.join(c));
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, content).unwrap();
        }
    }

    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    struct Fixture {
        data: Temp,
        main: Temp,
        gate: TrustGate,
    }

    fn fixture() -> Fixture {
        let data = Temp::new("data");
        let main = Temp::new("main");
        main.write(".claude/settings.json", r#"{"hooks":{}}"#);
        let gate = TrustGate::new(
            data.path().join("workspace-trust.json"),
            data.path().join("trust-rules.json"),
        );
        Fixture { data, main, gate }
    }

    fn needs(status: TrustStatus) -> (NeedReason, String) {
        match status {
            TrustStatus::NeedsConfirmation {
                reason,
                shown_digest,
                ..
            } => (reason, shown_digest),
            TrustStatus::Trusted => panic!("expected NeedsConfirmation"),
        }
    }

    fn confirm_now(f: &Fixture, worktree: Option<&Path>) {
        let (_, shown) = needs(f.gate.status(f.main.path(), worktree).unwrap());
        f.gate.confirm(f.main.path(), worktree, &shown).unwrap();
    }

    fn required_reason(r: Result<(), TrustError>) -> NeedReason {
        match r {
            Err(TrustError::Required { reason, .. }) => reason,
            other => panic!("expected Err(Required), got {other:?}"),
        }
    }

    /// P4-6b: the paths an ACP fs write may never change are the effective rules without the
    /// instruction rules; a user rules file that does not parse is an error, not an empty list.
    #[test]
    fn agent_config_paths_are_the_effective_rules_and_fail_closed() {
        let f = fixture();
        let paths = f.gate.agent_config_paths().unwrap();
        assert!(
            paths.contains(&".claude/settings.json".to_owned()),
            "{paths:?}"
        );
        assert!(!paths.contains(&"AGENTS.md".to_owned()), "{paths:?}");
        f.data.write("trust-rules.json", "{ not json");
        assert!(matches!(
            f.gate.agent_config_paths(),
            Err(TrustError::Store(_))
        ));
    }

    #[test]
    fn confirm_with_stale_digest_rejected() {
        let f = fixture();
        let wt = Temp::new("wt");
        let (reason, shown) = needs(f.gate.status(f.main.path(), Some(wt.path())).unwrap());
        assert_eq!(reason, NeedReason::FirstUse);
        // The agent (or anyone) changes a hook after the dialog showed the list.
        wt.write(".claude/settings.json", r#"{"hooks":{"PreToolUse":[]}}"#);
        let err = f
            .gate
            .confirm(f.main.path(), Some(wt.path()), &shown)
            .unwrap_err();
        assert!(matches!(err, TrustError::DigestMismatch), "{err:?}");
        assert_eq!(
            required_reason(f.gate.check_before_launch(f.main.path(), wt.path())),
            NeedReason::FirstUse
        );
        assert!(!f.data.path().join("workspace-trust.json").exists());
    }

    /// Packet §5 step 4: an entry with a problem cannot be confirmed, even with the digest the
    /// dialog showed; nothing is written and an earlier record stays as it was (M9).
    #[test]
    fn confirm_with_problem_is_refused_and_writes_nothing() {
        let f = fixture();
        let trust_file = f.data.path().join("workspace-trust.json");
        f.main.write(".mcp.json", "{ not json");
        let (reason, shown) = needs(f.gate.status(f.main.path(), None).unwrap());
        assert_eq!(reason, NeedReason::Unfingerprintable);
        assert_eq!(
            required_reason(f.gate.confirm(f.main.path(), None, &shown)),
            NeedReason::Unfingerprintable
        );
        assert!(!trust_file.exists());

        f.main.write(".mcp.json", "{}");
        confirm_now(&f, None);
        let before = std::fs::read(&trust_file).unwrap();
        f.main.write(".mcp.json", "{ not json");
        let (_, shown) = needs(f.gate.status(f.main.path(), None).unwrap());
        assert_eq!(
            required_reason(f.gate.confirm(f.main.path(), None, &shown)),
            NeedReason::Unfingerprintable
        );
        assert_eq!(std::fs::read(&trust_file).unwrap(), before);
        assert_eq!(
            required_reason(f.gate.check_before_launch(f.main.path(), f.main.path())),
            NeedReason::Unfingerprintable
        );
    }

    #[test]
    fn check_before_launch_rescans_every_time() {
        let f = fixture();
        let wt = Temp::new("wt");
        confirm_now(&f, Some(wt.path()));
        f.gate
            .check_before_launch(f.main.path(), wt.path())
            .unwrap();
        f.gate
            .check_before_launch(f.main.path(), wt.path())
            .unwrap();
        wt.write(".claude/settings.json", r#"{"hooks":{"Stop":[]}}"#);
        assert_eq!(
            required_reason(f.gate.check_before_launch(f.main.path(), wt.path())),
            NeedReason::ConfigChanged
        );
    }

    #[test]
    fn trust_file_written_atomically() {
        let f = fixture();
        confirm_now(&f, None);
        let names: Vec<_> = std::fs::read_dir(f.data.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        assert_eq!(names, ["workspace-trust.json"], "no temp file left behind");
        let file: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(f.data.path().join("workspace-trust.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(file["version"], 1);
        assert_eq!(file["records"].as_array().unwrap().len(), 1);
        // Names and digests only: the hook text is not in the trust file.
        assert!(!file.to_string().contains("hooks\":{"));
        // A second confirm replaces the record.
        f.main.write(".mcp.json", "{}");
        confirm_now(&f, None);
        let text = std::fs::read_to_string(f.data.path().join("workspace-trust.json")).unwrap();
        let file: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(file["records"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn revoke_requires_confirmation_again() {
        let f = fixture();
        confirm_now(&f, None);
        assert_eq!(
            f.gate.status(f.main.path(), None).unwrap(),
            TrustStatus::Trusted
        );
        f.gate.revoke(f.main.path()).unwrap();
        let (reason, _) = needs(f.gate.status(f.main.path(), None).unwrap());
        assert_eq!(reason, NeedReason::FirstUse);
    }

    #[test]
    fn invalid_state_files_fail_closed() {
        let f = fixture();
        let wt = Temp::new("wt");
        confirm_now(&f, Some(wt.path()));
        f.gate
            .check_before_launch(f.main.path(), wt.path())
            .unwrap();

        let rules = f.data.path().join("trust-rules.json");
        std::fs::write(
            &rules,
            r#"{"version":1,"rules":[{"id":"builtin.x","agent":"a","path":"x.json","kind":"file","effects":[],"source":"s"}]}"#,
        )
        .unwrap();
        for result in [
            f.gate.check_before_launch(f.main.path(), wt.path()),
            f.gate.status(f.main.path(), Some(wt.path())).map(|_| ()),
            f.gate.confirm(f.main.path(), Some(wt.path()), "x"),
        ] {
            match result {
                Err(TrustError::Store(msg)) => assert!(msg.contains("trust-rules.json"), "{msg}"),
                other => panic!("expected Err(Store), got {other:?}"),
            }
        }

        std::fs::remove_file(&rules).unwrap();
        f.gate
            .check_before_launch(f.main.path(), wt.path())
            .unwrap();
        let trust = f.data.path().join("workspace-trust.json");
        let text = std::fs::read_to_string(&trust).unwrap();
        std::fs::write(&trust, &text[..text.len() / 2]).unwrap();
        match f.gate.check_before_launch(f.main.path(), wt.path()) {
            Err(TrustError::Store(msg)) => {
                assert!(msg.contains("workspace-trust.json"), "{msg}");
                assert!(!msg.contains("rules_version"), "no contents: {msg}");
            }
            other => panic!("expected Err(Store), got {other:?}"),
        }
        assert!(matches!(
            f.gate.revoke(f.main.path()),
            Err(TrustError::Store(_))
        ));
    }

    /// P2-10 review round 4 B2: only the main checkout counts, whatever the launch confirmed for
    /// the worktree, and everything `evaluate` refuses is untrusted here too.
    #[test]
    fn main_checkout_trusted_ignores_worktree_entries() {
        let f = fixture();
        let trusted = || f.gate.main_checkout_trusted(f.main.path());
        assert!(!trusted().unwrap(), "no record");
        let wt = Temp::new("wt");
        wt.write(".mcp.json", "{}");
        confirm_now(&f, Some(wt.path()));
        assert!(trusted().unwrap());
        assert_eq!(
            needs(f.gate.status(f.main.path(), None).unwrap()).0,
            NeedReason::ConfigChanged
        );
        wt.write(".mcp.json", r#"{"mcpServers":{}}"#);
        assert!(trusted().unwrap(), "a worktree change does not matter");

        f.main
            .write(".claude/settings.json", r#"{"hooks":{"a":1}}"#);
        assert!(!trusted().unwrap(), "the main checkout changed");
        confirm_now(&f, Some(wt.path()));
        assert!(trusted().unwrap());
        f.main.write(".mcp.json", "{ not json");
        assert!(!trusted().unwrap(), "unfingerprintable");
        std::fs::remove_file(f.main.path().join(".mcp.json")).unwrap();
        assert!(trusted().unwrap());
        f.data.write(
            "trust-rules.json",
            r#"{"version":1,"rules":[{"id":"user.x","agent":"a","path":"x.json","kind":"file","effects":[],"source":"s"}]}"#,
        );
        assert!(!trusted().unwrap(), "other rules");
        f.data.write("workspace-trust.json", "{");
        assert!(matches!(trusted(), Err(TrustError::Store(_))));
    }

    #[test]
    fn one_record_per_project_fails_closed() {
        let f = fixture();
        let a = Temp::new("wt-a");
        let b = Temp::new("wt-b");
        a.write(".claude/settings.json", r#"{"hooks":{"a":1}}"#);
        b.write(".claude/settings.json", r#"{"hooks":{"a":1}}"#);
        confirm_now(&f, Some(a.path()));
        f.gate.check_before_launch(f.main.path(), a.path()).unwrap();
        f.gate.check_before_launch(f.main.path(), b.path()).unwrap();

        b.write(".claude/settings.json", r#"{"hooks":{"a":2}}"#);
        assert_eq!(
            required_reason(f.gate.check_before_launch(f.main.path(), b.path())),
            NeedReason::ConfigChanged
        );
        confirm_now(&f, Some(b.path()));
        f.gate.check_before_launch(f.main.path(), b.path()).unwrap();
        assert_eq!(
            required_reason(f.gate.check_before_launch(f.main.path(), a.path())),
            NeedReason::ConfigChanged
        );
    }

    #[test]
    fn missing_root_is_store_error() {
        let f = fixture();
        let gone = f.data.path().join("no such worktree");
        for result in [
            f.gate.status(f.main.path(), Some(&gone)).map(|_| ()),
            f.gate.check_before_launch(f.main.path(), &gone),
        ] {
            match result {
                Err(TrustError::Store(msg)) => assert!(msg.contains("worktree"), "{msg}"),
                other => panic!("expected Err(Store), got {other:?}"),
            }
        }
        let missing_main = f.data.path().join("no such project");
        match f.gate.status(&missing_main, None) {
            Err(TrustError::Store(msg)) => assert!(msg.contains("main checkout"), "{msg}"),
            other => panic!("expected Err(Store), got {other:?}"),
        }
    }
}
