//! P7-1a integration tests: `git::status::status_counts`, `git::diff::change_set` and
//! `git::diff::file_diff` against temp repositories under `agent dock 測試-*/repo 倉庫/`. Git
//! never reads the user's configuration (see `isolate_git_env`); fixtures are made with plain git,
//! the functions under test go through the P5-1 wrapper.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::{Arc, OnceLock};

use agentdock_core::redact::Redactor;
use agentdock_integrations::git::diff::{
    change_set, file_diff, is_sensitive_path, ChangeKind, ChangeSet, ChangedFile, DiffError,
    MAX_DIFF_BYTES,
};
use agentdock_integrations::git::status::{status_counts, UpstreamState, IGNORED_CAP};
use agentdock_integrations::git::{Git, TIMEOUT_DEFAULT};
use agentdock_policy::path_scope::{PathIntent, ScopeDecision, ScopedPath, WorkspaceScope};

const MARKER_BIN: &str = env!("CARGO_BIN_EXE_agentdock-test-marker");

const IDENT: &[&str] = &[
    "-c",
    "user.name=t",
    "-c",
    "user.email=t@example.invalid",
    "-c",
    "commit.gpgsign=false",
    "-c",
    "core.autocrlf=false",
];

static GIT_HOME: OnceLock<PathBuf> = OnceLock::new();
/// Tests with global git settings of their own ([`fixture_with_config`]).
const OWN_CONFIG: [&str; 4] = [
    "quote-path",
    "external-diff",
    "diff-prefix",
    "submodule-diff",
];

/// Points every variable git uses to find the user's configuration at a private directory, once
/// per test process, before the first git runs.
fn isolate_git_env() -> &'static Path {
    GIT_HOME.get_or_init(|| {
        let home = tempfile::Builder::new()
            .prefix("agent dock 測試-home-")
            .tempdir_in(env!("CARGO_TARGET_TMPDIR"))
            .unwrap()
            .keep();
        let global = home.join(".gitconfig");
        let includes = OWN_CONFIG
            .map(|name| format!("[includeIf \"gitdir:*{name}*/\"]\n\tpath = {name}.gitconfig\n"));
        std::fs::write(&global, includes.concat()).unwrap();
        for key in ["HOME", "USERPROFILE", "XDG_CONFIG_HOME", "GNUPGHOME"] {
            std::env::set_var(key, &home);
        }
        std::env::set_var("GIT_CONFIG_GLOBAL", &global);
        home
    })
}

fn path_dirs() -> Vec<PathBuf> {
    std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()).collect()
}

fn git_exe() -> PathBuf {
    for d in path_dirs() {
        let c = d.join(if cfg!(windows) { "git.exe" } else { "git" });
        if d.is_absolute() && c.is_file() {
            return c;
        }
    }
    panic!("no git on PATH");
}

/// Plain git for fixtures and observations (not the wrapper under test).
fn run(dir: &Path, args: &[&str]) -> Output {
    Command::new(git_exe())
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .env_remove("GIT_COMMON_DIR")
        .arg("-C")
        .arg(dir)
        .args(IDENT)
        .args(args)
        .output()
        .unwrap()
}

fn ok(dir: &Path, args: &[&str]) -> String {
    let out = run(dir, args);
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}

fn s(p: &Path) -> &str {
    p.to_str().unwrap()
}

fn fwd(p: &Path) -> String {
    s(p).replace('\\', "/")
}

struct Fx {
    _tmp: tempfile::TempDir,
    base: PathBuf,
    repo: PathBuf,
    git: Git,
}

impl Fx {
    fn wt(&self) -> ScopedPath {
        scoped(&self.repo)
    }

    fn write(&self, rel: &str, content: impl AsRef<[u8]>) {
        let p = self.repo.join(rel);
        if let Some(parent) = p.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(p, content).unwrap();
    }

    fn git(&self, args: &[&str]) -> String {
        ok(&self.repo, args)
    }

    fn commit_all(&self, msg: &str) {
        self.git(&["add", "-A"]);
        self.git(&["commit", "-q", "-m", msg]);
    }

    fn head(&self) -> String {
        self.git(&["rev-parse", "HEAD"])
    }

    async fn set(&self, base: Option<&str>) -> ChangeSet {
        change_set(&self.git, &self.wt(), base).await.unwrap()
    }

    async fn diff(&self, base: Option<&str>, path: &str) -> Result<String, DiffError> {
        file_diff(&self.git, &self.wt(), base, path)
            .await
            .map(|d| d.hunks_text)
    }
}

fn scoped(dir: &Path) -> ScopedPath {
    match WorkspaceScope::new(&[dir.to_path_buf()])
        .unwrap()
        .check(s(dir), None, PathIntent::Cwd)
    {
        ScopeDecision::Allow(p) => p,
        other => panic!("{other:?}"),
    }
}

async fn discover(base: &Path) -> Git {
    Git::discover(
        None,
        &path_dirs(),
        base.join("empty hooks"),
        Arc::new(Redactor::new(&[], &[])),
    )
    .await
    .unwrap()
}

/// `repo 倉庫` with `README.md` committed on `main` (no remote), unless `commit` is false.
async fn fixture_with(commit: bool) -> Fx {
    fixture_in("", commit).await
}

/// The fixture and a file its repository, and no other, reads as part of the global git config:
/// git of a parallel test never opens the file while its test writes it.
async fn fixture_with_config(name: &str) -> (Fx, PathBuf) {
    assert!(OWN_CONFIG.contains(&name), "{name}");
    let config = isolate_git_env().join(format!("{name}.gitconfig"));
    (fixture_in(name, true).await, config)
}

async fn fixture_in(tag: &str, commit: bool) -> Fx {
    isolate_git_env();
    // Canonical temp base: the Windows runner's TEMP is an 8.3 short name.
    let tmp_base = dunce::canonicalize(std::env::temp_dir()).unwrap();
    let tmp = tempfile::Builder::new()
        .prefix(&format!("agent dock 測試-{tag}-"))
        .tempdir_in(tmp_base)
        .unwrap();
    let base = tmp.path().to_path_buf();
    let repo = base.join("repo 倉庫");
    std::fs::create_dir_all(&repo).unwrap();
    ok(&repo, &["init", "-q", "-b", "main"]);
    let git = discover(&base).await;
    let fx = Fx {
        _tmp: tmp,
        base,
        repo,
        git,
    };
    if commit {
        fx.write("README.md", "readme\n");
        fx.commit_all("init");
    }
    fx
}

async fn fixture() -> Fx {
    fixture_with(true).await
}

fn file<'a>(set: &'a ChangeSet, path: &str) -> &'a ChangedFile {
    set.files
        .iter()
        .find(|f| f.path == path)
        .unwrap_or_else(|| panic!("{path} not in {:?}", set.files))
}

fn paths(set: &ChangeSet) -> Vec<&str> {
    set.files.iter().map(|f| f.path.as_str()).collect()
}

#[tokio::test]
async fn clean_repo_counts_zero() {
    let fx = fixture().await;
    let c = status_counts(&fx.git, &fx.wt()).await.unwrap();
    assert_eq!(c.head_sha.as_deref(), Some(fx.head().as_str()));
    assert_eq!(c.branch.as_deref(), Some("main"));
    assert_eq!(c.upstream, UpstreamState::NoRemote);
    assert_eq!(
        (c.staged, c.unstaged, c.untracked, c.conflicted, c.ignored),
        (0, 0, 0, 0, 0)
    );
    assert!(!c.ignored_capped);
    let set = fx.set(None).await;
    assert!(set.files.is_empty(), "{:?}", set.files);
    assert_eq!((set.added, set.removed), (0, 0));
}

#[tokio::test]
async fn staged_unstaged_untracked_counted() {
    let fx = fixture().await;
    fx.write("staged.txt", "a\n");
    fx.write("unstaged.txt", "b\n");
    fx.commit_all("two");
    fx.write("staged.txt", "a2\n");
    fx.git(&["add", "staged.txt"]);
    fx.write("unstaged.txt", "b2\n");
    fx.write("new.txt", "c\n");
    let c = status_counts(&fx.git, &fx.wt()).await.unwrap();
    assert_eq!((c.staged, c.unstaged, c.untracked), (1, 1, 1));
    assert_eq!(c.conflicted, 0);
}

#[tokio::test]
async fn conflict_counted() {
    let fx = fixture().await;
    fx.write("c.txt", "base\n");
    fx.commit_all("base");
    fx.git(&["checkout", "-q", "-b", "other"]);
    fx.write("c.txt", "other\n");
    fx.commit_all("other");
    fx.git(&["checkout", "-q", "main"]);
    fx.write("c.txt", "main\n");
    fx.commit_all("main");
    let merge = run(&fx.repo, &["merge", "-q", "other"]);
    assert!(!merge.status.success(), "the merge must conflict");
    let c = status_counts(&fx.git, &fx.wt()).await.unwrap();
    assert_eq!(c.conflicted, 1);
    assert_eq!((c.staged, c.unstaged), (0, 0));
    let set = fx.set(None).await;
    assert_eq!(file(&set, "c.txt").kind, ChangeKind::Conflicted);
}

#[tokio::test]
async fn ignored_counted_and_capped() {
    let fx = fixture().await;
    fx.write(".gitignore", "build/\n*.ign\n");
    fx.commit_all("ignore");
    fx.write("build/a", "x\n");
    let c = status_counts(&fx.git, &fx.wt()).await.unwrap();
    assert!(c.ignored >= 1, "{c:?}");
    assert!(!c.ignored_capped);
    assert_eq!(c.untracked, 0, "ignored files are not untracked");
    for i in 0..=IGNORED_CAP {
        std::fs::write(fx.repo.join(format!("f{i}.ign")), "").unwrap();
    }
    let c = status_counts(&fx.git, &fx.wt()).await.unwrap();
    assert!(c.ignored_capped, "{c:?}");
    assert_eq!(c.ignored, IGNORED_CAP);
}

#[tokio::test]
async fn no_remote_vs_no_upstream_vs_tracking() {
    let fx = fixture().await;
    let c = status_counts(&fx.git, &fx.wt()).await.unwrap();
    assert_eq!(c.upstream, UpstreamState::NoRemote);

    let bare = fx.base.join("remote 遠端.git");
    ok(&fx.base, &["init", "-q", "--bare", s(&bare)]);
    fx.git(&["remote", "add", "origin", s(&bare)]);
    // The wrapper refuses local-path remotes (P5-1); the remote-tracking refs stay local, so an
    // https URL gives the same upstream state without any network access.
    fx.git(&[
        "remote",
        "set-url",
        "origin",
        "https://example.invalid/r.git",
    ]);
    let c = status_counts(&fx.git, &fx.wt()).await.unwrap();
    assert_eq!(c.upstream, UpstreamState::NoUpstream);

    fx.git(&["remote", "set-url", "origin", s(&bare)]);
    fx.git(&["push", "-q", "-u", "origin", "main"]);
    fx.write("more.txt", "m\n");
    fx.commit_all("more");
    fx.git(&[
        "remote",
        "set-url",
        "origin",
        "https://example.invalid/r.git",
    ]);
    let c = status_counts(&fx.git, &fx.wt()).await.unwrap();
    assert_eq!(
        c.upstream,
        UpstreamState::Tracking {
            upstream: "origin/main".to_string(),
            ahead: 1,
            behind: 0
        }
    );
}

#[tokio::test]
async fn upstream_gone() {
    let fx = fixture().await;
    let bare = fx.base.join("remote 遠端.git");
    ok(&fx.base, &["init", "-q", "--bare", s(&bare)]);
    fx.git(&["remote", "add", "origin", s(&bare)]);
    fx.git(&["push", "-q", "-u", "origin", "main"]);
    ok(&bare, &["update-ref", "-d", "refs/heads/main"]);
    fx.git(&["fetch", "-q", "--prune", "origin"]);
    fx.git(&[
        "remote",
        "set-url",
        "origin",
        "https://example.invalid/r.git",
    ]);
    let c = status_counts(&fx.git, &fx.wt()).await.unwrap();
    assert_eq!(
        c.upstream,
        UpstreamState::Gone {
            upstream: "origin/main".to_string()
        }
    );
}

#[tokio::test]
async fn detached_and_unborn() {
    let fx = fixture().await;
    fx.git(&["checkout", "-q", "--detach"]);
    let c = status_counts(&fx.git, &fx.wt()).await.unwrap();
    assert_eq!(c.branch, None);
    assert_eq!(c.head_sha.as_deref(), Some(fx.head().as_str()));

    let unborn = fixture_with(false).await;
    unborn.write("a.txt", "1\n2\n");
    unborn.write("staged.txt", "s\n");
    unborn.git(&["add", "staged.txt"]);
    let c = status_counts(&unborn.git, &unborn.wt()).await.unwrap();
    assert_eq!(c.head_sha, None);
    assert_eq!(c.branch.as_deref(), Some("main"));
    let set = unborn.set(None).await;
    assert_eq!(set.base_sha, None);
    assert_eq!(paths(&set), ["a.txt", "staged.txt"]);
    assert_eq!(file(&set, "a.txt").kind, ChangeKind::Untracked);
    assert_eq!(file(&set, "a.txt").added, Some(2));
    assert_eq!(file(&set, "staged.txt").kind, ChangeKind::Added);
    assert!(unborn
        .diff(None, "staged.txt")
        .await
        .unwrap()
        .starts_with("@@ -0,0 +1,1 @@"));
}

#[tokio::test]
async fn change_set_since_base_includes_commits() {
    let fx = fixture().await;
    fx.write("committed.txt", "1\n");
    fx.write("dirty.txt", "1\n");
    fx.commit_all("files");
    let base = fx.head();
    fx.write("committed.txt", "1\n2\n");
    fx.commit_all("agent commit");
    fx.write("dirty.txt", "changed\n");
    let set = fx.set(Some(&base)).await;
    assert_eq!(set.base_sha.as_deref(), Some(base.as_str()));
    assert_eq!(paths(&set), ["committed.txt", "dirty.txt"]);
    let committed = file(&set, "committed.txt");
    assert_eq!(committed.kind, ChangeKind::Modified);
    assert_eq!((committed.added, committed.removed), (Some(1), Some(0)));
    assert_eq!((set.added, set.removed), (2, 1));
    let d = fx.diff(Some(&base), "committed.txt").await.unwrap();
    assert!(d.starts_with("@@"), "{d}");
    assert!(d.contains("\n+2"), "{d}");
}

#[tokio::test]
async fn change_set_without_base_is_uncommitted_only() {
    let fx = fixture().await;
    fx.write("committed.txt", "1\n");
    fx.write("dirty.txt", "1\n");
    fx.commit_all("files");
    fx.write("committed.txt", "1\n2\n");
    fx.commit_all("agent commit");
    fx.write("dirty.txt", "changed\n");
    let set = fx.set(None).await;
    assert_eq!(set.base_sha, None);
    assert_eq!(paths(&set), ["dirty.txt"]);
    assert!(matches!(
        fx.diff(None, "committed.txt").await,
        Err(DiffError::NotChanged)
    ));
}

#[tokio::test]
async fn invalid_base_falls_back_to_none() {
    let fx = fixture().await;
    fx.write("README.md", "changed\n");
    for bad in [
        "zzz".to_string(),
        "0".repeat(40),
        fx.head().to_uppercase(),
        format!("{}~1", fx.head()),
    ] {
        let set = fx.set(Some(&bad)).await;
        assert_eq!(set.base_sha, None, "{bad}");
        assert_eq!(paths(&set), ["README.md"]);
    }
    // A blob id is 40 hex characters but not a commit.
    let blob = fx.git(&["rev-parse", "HEAD:README.md"]);
    assert_eq!(fx.set(Some(&blob)).await.base_sha, None);
}

#[tokio::test]
async fn rename_detected() {
    let fx = fixture().await;
    fx.write("a.txt", "one\ntwo\nthree\nfour\n");
    fx.commit_all("a");
    fx.git(&["mv", "a.txt", "b.txt"]);
    let set = fx.set(None).await;
    assert_eq!(paths(&set), ["b.txt"]);
    let b = file(&set, "b.txt");
    assert_eq!(b.kind, ChangeKind::Renamed);
    assert_eq!(b.old_path.as_deref(), Some("a.txt"));
    // Both names reach the same entry.
    assert!(fx.diff(None, "b.txt").await.is_ok());
    assert!(fx.diff(None, "a.txt").await.is_ok());
}

#[tokio::test]
async fn binary_detected() {
    let fx = fixture().await;
    fx.write("tracked.bin", b"a\0b");
    fx.commit_all("bin");
    fx.write("tracked.bin", b"a\0c");
    fx.write("new.bin", b"x\0y\n");
    let set = fx.set(None).await;
    for p in ["tracked.bin", "new.bin"] {
        let f = file(&set, p);
        assert!(f.binary, "{f:?}");
        assert_eq!((f.added, f.removed), (None, None), "{f:?}");
        assert!(matches!(fx.diff(None, p).await, Err(DiffError::Binary)));
    }
}

#[tokio::test]
async fn path_with_spaces_cjk_and_newline_ok() {
    let (fx, config) = fixture_with_config("quote-path").await;
    fx.write("空白 檔案.txt", "1\n");
    // Quotes and tabs, which git quotes without `-z`, are not valid in Windows file names.
    #[cfg(unix)]
    fx.write("dir \"q\"/tab\tname.txt", "1\n");
    fx.commit_all("names");
    fx.write("空白 檔案.txt", "2\n");
    fx.write("新 檔.txt", "x\ny\n");
    #[cfg(unix)]
    fx.write("line\nbreak.txt", "z\n");
    let set = fx.set(None).await;
    assert_eq!(file(&set, "空白 檔案.txt").kind, ChangeKind::Modified);
    assert_eq!(file(&set, "新 檔.txt").added, Some(2));
    #[cfg(unix)]
    assert_eq!(file(&set, "line\nbreak.txt").kind, ChangeKind::Untracked);
    let d = fx.diff(None, "空白 檔案.txt").await.unwrap();
    assert!(d.contains("+2"), "{d}");
    #[cfg(unix)]
    {
        fx.write("dir \"q\"/tab\tname.txt", "2\n");
        let set = fx.set(None).await;
        assert_eq!(
            file(&set, "dir \"q\"/tab\tname.txt").kind,
            ChangeKind::Modified
        );
        let d = fx.diff(None, "dir \"q\"/tab\tname.txt").await.unwrap();
        assert!(d.contains("+2"), "{d}");
    }
    // The section check matches git's quoting of the `diff --git` line both ways.
    std::fs::write(&config, "[core]\n\tquotePath = false\n").unwrap();
    assert_eq!(fx.git(&["config", "core.quotePath"]), "false");
    let d = fx.diff(None, "空白 檔案.txt").await.unwrap();
    assert!(d.contains("+2"), "{d}");
}

#[tokio::test]
async fn sensitive_file_content_refused() {
    let fx = fixture().await;
    fx.write("config/server.PEM", "-----BEGIN FAKE-----\n");
    fx.commit_all("pem");
    fx.write("config/server.PEM", "-----BEGIN FAKE-----\nchanged\n");
    fx.write(".env", "TOKEN=fake-not-a-secret\n");
    fx.write("keys/id_ed25519.pub", "ssh-ed25519 AAAA fake\n");
    let set = fx.set(None).await;
    for p in [".env", "config/server.PEM", "keys/id_ed25519.pub"] {
        assert!(file(&set, p).sensitive, "{p}");
        assert!(
            matches!(fx.diff(None, p).await, Err(DiffError::Sensitive)),
            "{p}"
        );
    }
    // An untracked sensitive file is not even read to count its lines.
    assert_eq!(file(&set, ".env").added, None);
    // Tracked: Git's own numstat is a statistic, not content.
    assert_eq!(file(&set, "config/server.PEM").added, Some(1));
}

#[test]
fn sensitive_names() {
    for yes in [
        ".env",
        ".ENV",
        ".env.local",
        "a/b/.env.production",
        "x.pem",
        "dir/X.Key",
        "c.pfx",
        "c.P12",
        "id_rsa",
        "home/id_rsa.pub",
        "id_ed25519",
        "id_ecdsa_sk",
        ".env.",
        ".env ",
        ".env. .",
        ".env::$DATA",
        ".env.local:x",
        "d/key.p12.",
        "d\\X.PEM ",
        "id_rsa:s",
        "credentials.json",
        "cfg/Credentials.JSON",
        ".aws/credentials",
        "home\\.AWS\\Credentials",
        "x/.aws./credentials.",
        ".npmrc",
        "web/.NPMRC",
        ".pypirc",
        ".netrc",
        "_netrc",
        "~/_NETRC",
        "id_dsa",
        "d/ID_DSA",
        "id_dsa:s",
        "home/id_dsa.pub",
        "id_dsa_backup",
        "a.keystore",
        "app/Release.KeyStore",
        "a.jks",
        "d\\X.JKS ",
        ".git-credentials",
        ".dockercfg",
        ".docker/config.json",
        "u\\.Docker\\Config.json",
        "service-account.json",
        "service-account-prod-123.json",
        "service-accounts.json",
        "k/Service-Account-x.JSON",
    ] {
        assert!(is_sensitive_path(yes), "{yes}");
    }
    for no in [
        "env",
        ".envrc",
        "my.env",
        "pem.txt",
        "keys/readme.md",
        "rsa_id",
        "a.env/b.txt",
        "env.",
        "a.env:b/c.txt",
        ":.env",
        "notes/credentials.md",
        "credentials.json.md",
        "credentials",
        "aws/credentials",
        ".aws/credentials/x.txt",
        ".aws/config",
        "npmrc.md",
        "npmrc",
        "my.npmrc",
        ".npmrc.md",
        "pypirc",
        "netrc",
        ".netrc.bak",
        "x_netrc",
        "keystore",
        "a.keystore.md",
        "jks",
        "a.jks.txt",
        "git-credentials",
        ".git-credentials.md",
        "dockercfg",
        ".dockercfg.md",
        "docker/config.json",
        ".docker/config.yaml",
        ".docker/sub/config.json",
        "config.json",
        "service-account.yaml",
        "my-service-account.json",
        "service-account",
        "service_account.json",
    ] {
        assert!(!is_sensitive_path(no), "{no}");
    }
}

#[tokio::test]
async fn diff_rejects_unlisted_path() {
    let fx = fixture().await;
    fx.write("changed.txt", "x\n");
    std::fs::write(fx.base.join("outside.txt"), "outside\n").unwrap();
    for p in [
        "../outside.txt",
        "README.md",
        "",
        "*",
        ":(top)",
        "changed.txt/",
        "./changed.txt",
        "CHANGED.TXT",
    ] {
        assert!(
            matches!(fx.diff(None, p).await, Err(DiffError::NotChanged)),
            "{p:?} accepted"
        );
    }
    assert!(fx.diff(None, "changed.txt").await.is_ok());
}

#[tokio::test]
async fn pathspec_magic_not_interpreted() {
    let fx = fixture().await;
    // `[a].txt` is also a glob that matches `a.txt`; `:(glob)*` (Unix only: `:` and `*` are not
    // allowed in Windows file names) would match everything.
    let magic: &[&str] = if cfg!(unix) {
        &["[a].txt", ":(glob)*"]
    } else {
        &["[a].txt"]
    };
    for m in magic {
        fx.write(m, "magic\n");
    }
    fx.write("a.txt", "plain\n");
    fx.write("other.txt", "other\n");
    fx.commit_all("files");
    for m in magic {
        fx.write(m, "magic changed\n");
    }
    fx.write("a.txt", "plain changed\n");
    fx.write("other.txt", "other changed\n");
    for m in magic {
        let d = fx.diff(None, m).await.unwrap();
        assert!(d.contains("+magic changed"), "{m}: {d}");
        assert!(!d.contains("plain"), "{m} widened to a.txt: {d}");
        assert!(!d.contains("other"), "{m} widened to other.txt: {d}");
    }
}

const SECRET: &str = "SECRET_VALUE=do-not-show";

/// A literal pathspec `x` also matches everything below a directory `x/`: the diff of `x` must
/// not bring in the files of a directory that replaced it, or that it replaced.
fn assert_only_own(d: &str, own: &str) {
    assert!(d.contains(own), "{d}");
    assert!(!d.contains("SECRET_VALUE"), "secret leaked: {d}");
    assert!(!d.contains("notes"), "sibling leaked: {d}");
}

#[tokio::test]
async fn file_replaced_by_directory_not_widened() {
    let fx = fixture().await;
    fx.write("x", "file x\n");
    fx.commit_all("x");
    let base = fx.head();
    fx.git(&["rm", "-q", "x"]);
    fx.write("x/.env", format!("{SECRET}\n"));
    fx.write("x/notes.txt", "notes\n");
    fx.commit_all("x is a directory");
    let set = fx.set(Some(&base)).await;
    assert_eq!(paths(&set), ["x", "x/.env", "x/notes.txt"]);
    assert_only_own(&fx.diff(Some(&base), "x").await.unwrap(), "-file x");
    assert!(matches!(
        fx.diff(Some(&base), "x/.env").await,
        Err(DiffError::Sensitive)
    ));
}

#[tokio::test]
async fn directory_replaced_by_file_not_widened() {
    let fx = fixture().await;
    fx.write("y/.env", format!("{SECRET}\n"));
    fx.write("y/notes.txt", "notes\n");
    fx.commit_all("y is a directory");
    let base = fx.head();
    fx.git(&["rm", "-q", "-r", "y"]);
    fx.write("y", "file y\n");
    fx.commit_all("y is a file");
    let set = fx.set(Some(&base)).await;
    assert_eq!(paths(&set), ["y", "y/.env", "y/notes.txt"]);
    assert_only_own(&fx.diff(Some(&base), "y").await.unwrap(), "+file y");
}

#[tokio::test]
async fn staged_directory_over_deleted_file_not_widened() {
    let fx = fixture().await;
    fx.write("z", "file z\n");
    fx.commit_all("z");
    fx.git(&["rm", "-q", "z"]);
    fx.write("z/.env", format!("{SECRET}\n"));
    fx.write("z/notes.txt", "notes\n");
    fx.git(&["add", "z/.env", "z/notes.txt"]);
    let set = fx.set(None).await;
    assert_eq!(paths(&set), ["z", "z/.env", "z/notes.txt"]);
    assert_only_own(&fx.diff(None, "z").await.unwrap(), "-file z");
}

/// A rename keeps the sensitivity of its old name: `.env` renamed to `notes.txt` (with a small
/// edit, so it is a rename with a similarity below 100%) is not shown under either name.
#[tokio::test]
async fn renamed_sensitive_file_stays_sensitive() {
    let fx = fixture().await;
    let lines: String = (0..8)
        .map(|i| format!("KEY_{i}=value-{i}-xxxxxxxx\n"))
        .collect();
    fx.write(".env", &lines);
    fx.commit_all("env");
    fx.git(&["mv", ".env", "notes.txt"]);
    fx.write("notes.txt", lines.replace("KEY_0=value-0", "KEY_0=changed"));
    let set = fx.set(None).await;
    assert_eq!(paths(&set), ["notes.txt"]);
    let f = file(&set, "notes.txt");
    assert_eq!(f.kind, ChangeKind::Renamed, "{f:?}");
    assert_eq!(f.old_path.as_deref(), Some(".env"));
    assert!(f.sensitive, "{f:?}");
    for p in ["notes.txt", ".env"] {
        assert!(
            matches!(fx.diff(None, p).await, Err(DiffError::Sensitive)),
            "{p}"
        );
    }
}

/// The change-list pathspecs are literal too: `[a].txt` as a glob would also match `a.txt`, whose
/// stale stat data `git diff` would then refresh by rewriting the index.
#[tokio::test]
async fn listing_pathspec_is_literal() {
    let fx = fixture().await;
    fx.write("[a].txt", "magic\n");
    fx.write("a.txt", "plain\n");
    fx.commit_all("files");
    fx.write("[a].txt", "magic changed\n");
    let f = std::fs::File::options()
        .write(true)
        .open(fx.repo.join("a.txt"))
        .unwrap();
    f.set_modified(std::time::SystemTime::now() + std::time::Duration::from_secs(30))
        .unwrap();
    let index = fx.repo.join(".git").join("index");
    let before = std::fs::read(&index).unwrap();
    let set = fx.set(None).await;
    assert_eq!(paths(&set), ["[a].txt"]);
    assert_eq!(
        std::fs::read(&index).unwrap(),
        before,
        "`[a].txt` was a glob: the diff refreshed a.txt in the index"
    );
}

/// Untracked links inside the worktree: a symlink to an ignored `.env` is sensitive by its target
/// name, and a hard link (to `.env` or to a file outside the worktree) is not read at all.
/// Unix only: Windows symlinks need a privilege, and Windows hard links are not detected (no
/// link count without `unsafe` code; documented in `git::diff`).
#[cfg(unix)]
#[tokio::test]
async fn untracked_links_to_sensitive_or_outside_not_read() {
    let fx = fixture().await;
    fx.write(".gitignore", ".env\n");
    fx.commit_all("ignore");
    fx.write(".env", format!("{SECRET}\n"));
    std::fs::write(fx.base.join("outside.txt"), "OUTSIDE-HL\n").unwrap();
    std::os::unix::fs::symlink(".env", fx.repo.join("sym.txt")).unwrap();
    std::fs::hard_link(fx.repo.join(".env"), fx.repo.join("hl-env.txt")).unwrap();
    std::fs::hard_link(fx.base.join("outside.txt"), fx.repo.join("hl.txt")).unwrap();
    let set = fx.set(None).await;
    assert_eq!(paths(&set), ["hl-env.txt", "hl.txt", "sym.txt"]);
    assert!(file(&set, "sym.txt").sensitive);
    for p in ["hl-env.txt", "hl.txt", "sym.txt"] {
        assert_eq!(file(&set, p).added, None, "{p} was read");
        let r = fx.diff(None, p).await;
        assert!(
            matches!(r, Err(DiffError::Sensitive | DiffError::NotReadable)),
            "{p}: {r:?}"
        );
    }
}

#[tokio::test]
async fn untracked_diff_synthesized() {
    let fx = fixture().await;
    fx.write("new.txt", "one\ntwo\nthree\n");
    let set = fx.set(None).await;
    let f = file(&set, "new.txt");
    assert_eq!(f.kind, ChangeKind::Untracked);
    assert_eq!((f.added, f.removed), (Some(3), Some(0)));
    let d = fx.diff(None, "new.txt").await.unwrap();
    assert_eq!(d, "@@ -0,0 +1,3 @@\n+one\n+two\n+three\n");
}

#[tokio::test]
async fn diff_truncated_over_limit() {
    // The packet's limit, written out: a changed constant must fail this test.
    const LIMIT: usize = 512 * 1024;
    assert_eq!(MAX_DIFF_BYTES, LIMIT);
    let fx = fixture().await;
    let line = |i: usize, tag: &str| format!("{tag} {i:08} {}\n", "x".repeat(50));
    let old: String = (0..16_384).map(|i| line(i, "old")).collect();
    assert!(old.len() >= 1024 * 1024);
    fx.write("big.txt", &old);
    fx.commit_all("big");
    let new: String = (0..16_384).map(|i| line(i, "new")).collect();
    fx.write("big.txt", &new);
    let d = file_diff(&fx.git, &fx.wt(), None, "big.txt").await.unwrap();
    assert!(d.truncated);
    assert!(d.hunks_text.len() <= LIMIT, "{}", d.hunks_text.len());
    assert!(d.hunks_text.starts_with("@@"));
    assert!(d.hunks_text.ends_with('\n'), "cut at a line end");
    // Untracked files are capped the same way.
    fx.write("big new.txt", &new);
    let d = file_diff(&fx.git, &fx.wt(), None, "big new.txt")
        .await
        .unwrap();
    assert!(d.truncated);
    assert!(d.hunks_text.len() <= LIMIT);
    // A small diff is not truncated.
    fx.write("small.txt", "s\n");
    let d = file_diff(&fx.git, &fx.wt(), None, "small.txt")
        .await
        .unwrap();
    assert!(!d.truncated);
}

#[tokio::test]
async fn external_diff_and_textconv_not_run() {
    let (fx, global) = fixture_with_config("external-diff").await;
    fx.write(".gitattributes", "*.txt diff=x\n");
    fx.write("t.txt", "1\n");
    fx.commit_all("attrs");
    fx.write("t.txt", "2\n");
    let guarded = fx.base.join("guarded.marker");
    let control = fx.base.join("control.marker");
    let cmd = |m: &Path| format!("\"{}\" \"{}\"", fwd(Path::new(MARKER_BIN)), fwd(m));
    // Repository-level `diff.external` / `diff.x.textconv` are refused by the P5-1 preflight
    // before git runs; the user's global config is trusted, so that is where they would come from.
    let config = format!(
        "[diff]\n\texternal = {}\n[diff \"x\"]\n\ttextconv = {}\n",
        cmd(&guarded).replace('"', "\\\""),
        cmd(&guarded).replace('"', "\\\"")
    );
    {
        std::fs::write(&global, &config).unwrap();
        let set = fx.set(None).await;
        assert_eq!(paths(&set), ["t.txt"]);
        let d = fx.diff(None, "t.txt").await.unwrap();
        assert!(d.contains("+2"), "{d}");
        let c = status_counts(&fx.git, &fx.wt()).await.unwrap();
        assert_eq!(c.unstaged, 1);
        assert!(!guarded.exists(), "external diff or textconv ran");

        // Control: plain git with the same config runs the program.
        let control_config = config.replace(&fwd(&guarded), &fwd(&control));
        std::fs::write(&global, control_config).unwrap();
        let _ = run(&fx.repo, &["diff"]);
        assert!(
            control.exists(),
            "control: plain git did not run the program"
        );
    }
}

/// The user's global `diff.submodule = diff` makes `git diff` start a git inside the submodule,
/// which reads the submodule's own config. The gitlink is only in HEAD here, not in the index, so
/// the wrapper's preflight does not look at that config.
#[tokio::test]
async fn inline_submodule_diff_config_starts_no_git_in_the_submodule() {
    let (fx, config) = fixture_with_config("submodule-diff").await;
    std::fs::write(&config, "[diff]\n\tsubmodule = diff\n").unwrap();
    let marker = fx.base.join("submodule-diff.marker");
    let sub = fx.repo.join("sub");
    fx.write("sub/a.txt", "a\n");
    ok(&sub, &["init", "-q", "-b", "main"]);
    ok(&sub, &["add", "-A"]);
    ok(&sub, &["commit", "-q", "-m", "x"]);
    fx.commit_all("super");
    let program = format!("\"{}\" \"{}\"", fwd(Path::new(MARKER_BIN)), fwd(&marker));
    ok(&sub, &["config", "--local", "diff.external", &program]);
    fx.git(&["rm", "-q", "--cached", "sub"]);

    let args = ["diff", "--no-ext-diff", "--no-textconv", "HEAD"];
    let out = fx.git.run_ok(&fx.wt(), &args, TIMEOUT_DEFAULT).await;
    let d = String::from_utf8(out.unwrap().stdout).unwrap();
    assert!(d.contains("-Subproject commit"), "{d}");
    assert!(!marker.exists(), "the submodule's diff.external ran");

    // Control: plain git, same global config and the same options.
    run(&fx.repo, &args);
    assert!(marker.exists(), "control: no program ran");
}

/// The section check reads the `diff --git a/.. b/..` line: the user's `diff.mnemonicPrefix` /
/// `diff.noprefix` (global config, trusted) must not change it.
#[tokio::test]
async fn mnemonic_prefix_config_does_not_break_diff() {
    let (fx, global) = fixture_with_config("diff-prefix").await;
    fx.write("README.md", "changed\n");
    for config in [
        "[diff]\n\tmnemonicPrefix = true\n",
        "[diff]\n\tnoprefix = true\n",
    ] {
        std::fs::write(&global, config).unwrap();
        let plain = fx.git(&["diff"]);
        assert!(!plain.contains("--- a/"), "control: {config}: {plain}");
        let d = fx.diff(None, "README.md").await.unwrap();
        assert!(d.contains("+changed"), "{config}: {d}");
    }
}

#[tokio::test]
async fn status_does_not_take_index_lock() {
    let fx = fixture().await;
    let base = fx.head();
    fx.write("t.txt", "same\n");
    fx.commit_all("t");
    let index = fx.repo.join(".git").join("index");
    let lock = fx.repo.join(".git").join("index.lock");

    // Another process (the agent's git) holds the lock: still readable.
    std::fs::write(&lock, "").unwrap();
    status_counts(&fx.git, &fx.wt()).await.unwrap();
    fx.set(None).await;
    assert!(lock.exists());
    std::fs::remove_file(&lock).unwrap();

    // Stale stat data: a plain `git status` would refresh and rewrite the index; with
    // `--no-optional-locks` the index stays byte-for-byte the same.
    // `README.md` is unchanged since `base`, `t.txt` was committed after it: both stat-dirty.
    for name in ["t.txt", "README.md"] {
        let f = std::fs::File::options()
            .write(true)
            .open(fx.repo.join(name))
            .unwrap();
        f.set_modified(std::time::SystemTime::now() + std::time::Duration::from_secs(30))
            .unwrap();
    }
    let before = std::fs::read(&index).unwrap();
    status_counts(&fx.git, &fx.wt()).await.unwrap();
    assert_eq!(
        std::fs::read(&index).unwrap(),
        before,
        "status rewrote the index"
    );
    // `git diff` refreshes the index even with `--no-optional-locks`; the change set limits it
    // to the changed paths so there is nothing to refresh.
    let set = fx.set(None).await;
    assert!(set.files.is_empty(), "{:?}", set.files);
    let set = fx.set(Some(&base)).await;
    assert_eq!(paths(&set), ["t.txt"]);
    fx.diff(Some(&base), "t.txt").await.unwrap();
    assert_eq!(
        std::fs::read(&index).unwrap(),
        before,
        "diff rewrote the index"
    );
    // Control: plain git status does rewrite it.
    ok(&fx.repo, &["status", "--porcelain=v2"]);
    assert_ne!(
        std::fs::read(&index).unwrap(),
        before,
        "control did not refresh"
    );
}

#[tokio::test]
async fn untracked_link_outside_not_read() {
    let fx = fixture().await;
    let outside = fx.base.join("outside 外部");
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("secret.txt"), "OUTSIDE-CONTENT\nline2\n").unwrap();
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&outside, fx.repo.join("linkdir")).unwrap();
        std::os::unix::fs::symlink(outside.join("secret.txt"), fx.repo.join("linkfile")).unwrap();
    }
    #[cfg(windows)]
    junction::create(&outside, fx.repo.join("linkdir")).unwrap();
    let set = fx.set(None).await;
    let linked: Vec<&ChangedFile> = set
        .files
        .iter()
        .filter(|f| f.path.starts_with("link"))
        .collect();
    for f in &linked {
        assert_eq!(f.added, None, "{f:?} was read");
        match fx.diff(None, &f.path).await {
            Err(DiffError::NotReadable) => {}
            Ok(d) => assert!(!d.contains("OUTSIDE-CONTENT"), "{d}"),
            Err(e) => panic!("{e:?}"),
        }
    }
    let all: String = set.files.iter().map(|f| format!("{f:?}")).collect();
    assert!(!all.contains("OUTSIDE"), "{all}");
}
