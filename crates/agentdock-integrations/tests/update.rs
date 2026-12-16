//! P9-4 integration tests: the update check and installer download against a fake `gh`
//! (`agentdock-test-fake-gh`). No network, no real `gh`, no real account.

#[path = "support/exe.rs"]
mod exe;
#[allow(dead_code)]
#[path = "support/fake_gh.rs"]
mod fake_gh;

use std::path::PathBuf;

use agentdock_integrations::github::Gh;
use agentdock_integrations::update::{
    check_for_update, check_latest, download_installer, prepare_download_dir, prepare_installer,
    Host, PrepareError, Semver, UpdateError,
};
use agentdock_policy::path_scope::{PathIntent, ScopeDecision, ScopedPath, WorkspaceScope};
use serde_json::{json, Value};

const TAG: &str = "v0.1.0-alpha.1";
const INSTALLER: &str = "AgentDock_0.1.0-alpha.1_x64-setup.exe";
// SHA-256 of the bytes "abc".
const ABC_SHA: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";

struct Fx {
    _tmp: tempfile::TempDir,
    bin: PathBuf,
    data: PathBuf,
    gh: Gh,
    cwd: ScopedPath,
    env: Vec<(String, String)>,
}

async fn fx(script: Value) -> Fx {
    let tmp = tempfile::Builder::new()
        .prefix("agent dock 測試-")
        .tempdir_in(env!("CARGO_TARGET_TMPDIR"))
        .unwrap();
    let root = tmp.path().to_path_buf();
    let (bin, data) = (root.join("bin 工具"), root.join("data 資料"));
    for d in [&bin, &data] {
        std::fs::create_dir(d).unwrap();
    }
    fake_gh::install(&bin, &script);
    let gh = Gh::discover(None, std::slice::from_ref(&bin))
        .await
        .unwrap();
    let scope = WorkspaceScope::new(std::slice::from_ref(&data)).unwrap();
    let cwd = match scope.check(data.to_str().unwrap(), None, PathIntent::Cwd) {
        ScopeDecision::Allow(p) => p,
        other => panic!("scope: {other:?}"),
    };
    let mut env = Vec::new();
    if cfg!(windows) {
        if let Ok(v) = std::env::var("SystemRoot") {
            env.push(("SystemRoot".to_string(), v));
        }
    }
    Fx {
        _tmp: tmp,
        bin,
        data,
        gh,
        cwd,
        env,
    }
}

fn list_rule(exit: i64, tags: &[&str]) -> Value {
    let rows: Vec<Value> = tags
        .iter()
        .map(|t| json!({"tagName": t, "isDraft": true, "isPrerelease": true, "createdAt": "2026-12-16T00:00:00Z"}))
        .collect();
    json!({"argv_prefix": ["release", "list"], "exit": exit, "stdout": Value::Array(rows).to_string(), "stderr": "token ghp_000000000000000000000000000000000000"})
}

fn download_rule(installer_bytes: &str, sums: &str) -> Value {
    json!({
        "argv_prefix": ["release", "download", TAG],
        "exit": 0,
        "write_files": { INSTALLER: installer_bytes, "SHA256SUMS.txt": sums },
    })
}

#[tokio::test]
async fn gh_missing_is_gh_not_found() {
    let f = fx(json!({"rules": []})).await;
    let empty = f.data.join("no gh here");
    std::fs::create_dir(&empty).unwrap();
    // `Gh::discover` itself refuses when there is no gh.
    assert!(Gh::discover(None, &[empty]).await.is_err());
}

#[tokio::test]
async fn not_authenticated_is_exit_status_4_and_stderr_is_not_returned() {
    let f = fx(json!({"rules": [list_rule(4, &[])]})).await;
    let err = check_latest(&f.gh, &f.cwd, &f.env).await.unwrap_err();
    assert_eq!(err, UpdateError::NotAuthenticated);
    assert!(!format!("{err:?} {err}").contains("ghp_"));
}

#[tokio::test]
async fn other_failures_are_check_failed() {
    let f = fx(json!({"rules": [list_rule(1, &[])]})).await;
    assert_eq!(
        check_latest(&f.gh, &f.cwd, &f.env).await.unwrap_err(),
        UpdateError::CheckFailed
    );
    let f = fx(json!({"rules": []})).await; // fake exits 99
    assert_eq!(
        check_latest(&f.gh, &f.cwd, &f.env).await.unwrap_err(),
        UpdateError::CheckFailed
    );
}

#[tokio::test]
async fn list_returns_the_highest_accepted_tag_and_pins_repo_and_flags() {
    let f = fx(
        json!({"rules": [list_rule(0, &["v0.1.0-alpha.2", "v0.1.0-alpha.10", "v1.0.0", "junk"])]}),
    )
    .await;
    let (tag, _) = check_latest(&f.gh, &f.cwd, &f.env).await.unwrap().unwrap();
    assert_eq!(tag, "v0.1.0-alpha.10");
    let argvs = fake_gh::argvs(&f.bin);
    assert_eq!(
        argvs,
        vec![vec![
            "release",
            "list",
            "--repo",
            "github.com/ChiJiun/agentdock",
            "--limit",
            "30",
            "--json",
            "tagName,isDraft,isPrerelease,createdAt"
        ]]
    );
}

#[tokio::test]
async fn download_verifies_the_hash_and_returns_the_installer() {
    let sums = format!("{ABC_SHA}  {INSTALLER}\n");
    let f = fx(json!({"rules": [download_rule("abc", &sums)]})).await;
    let dir = prepare_download_dir(&f.data, TAG).unwrap();
    let path = download_installer(&f.gh, &dir, TAG, &f.env).await.unwrap();
    assert_eq!(path, dir.as_path().join(INSTALLER));
    let argv = &fake_gh::argvs(&f.bin)[0];
    assert_eq!(
        &argv[..6],
        [
            "release",
            "download",
            TAG,
            "--repo",
            "github.com/ChiJiun/agentdock",
            "--pattern"
        ]
    );
    assert!(argv.contains(&"AgentDock_*_x64-setup.exe".to_string()));
    assert!(argv.contains(&"SHA256SUMS.txt".to_string()));
}

#[tokio::test]
async fn hash_mismatch_deletes_the_installer_and_fails() {
    let wrong = format!("{}  {INSTALLER}\n", "0".repeat(64));
    let f = fx(json!({"rules": [download_rule("abc", &wrong)]})).await;
    let dir = prepare_download_dir(&f.data, TAG).unwrap();
    let err = download_installer(&f.gh, &dir, TAG, &f.env)
        .await
        .unwrap_err();
    assert_eq!(err, UpdateError::VerifyFailed);
    assert!(!dir.as_path().join(INSTALLER).exists());
}

#[tokio::test]
async fn missing_or_malformed_sums_fail_verification() {
    for sums in ["", "garbage\n", &format!("{ABC_SHA}  other.exe\n")] {
        let f = fx(json!({"rules": [download_rule("abc", sums)]})).await;
        let dir = prepare_download_dir(&f.data, TAG).unwrap();
        assert_eq!(
            download_installer(&f.gh, &dir, TAG, &f.env)
                .await
                .unwrap_err(),
            UpdateError::VerifyFailed,
            "{sums:?}"
        );
        assert!(!dir.as_path().join(INSTALLER).exists());
    }
}

#[tokio::test]
async fn download_failures_and_a_bad_tag() {
    let f = fx(json!({"rules": [{"argv_prefix": ["release", "download"], "exit": 1}]})).await;
    let dir = prepare_download_dir(&f.data, TAG).unwrap();
    assert_eq!(
        download_installer(&f.gh, &dir, TAG, &f.env)
            .await
            .unwrap_err(),
        UpdateError::DownloadFailed
    );
    // Nothing was written: no installer in the folder.
    let f = fx(json!({"rules": [{"argv_prefix": ["release", "download"], "exit": 0}]})).await;
    let dir = prepare_download_dir(&f.data, TAG).unwrap();
    assert_eq!(
        download_installer(&f.gh, &dir, TAG, &f.env)
            .await
            .unwrap_err(),
        UpdateError::DownloadFailed
    );
    // A tag outside the accepted form never reaches gh.
    let f = fx(json!({"rules": []})).await;
    let dir = prepare_download_dir(&f.data, TAG).unwrap();
    assert!(download_installer(&f.gh, &dir, "v1.0.0", &f.env)
        .await
        .is_err());
    assert!(fake_gh::argvs(&f.bin).is_empty());
}

fn cur(s: &str) -> Semver {
    Semver::parse(s).unwrap()
}

#[tokio::test]
async fn check_for_update_compares_with_the_running_version() {
    let f = fx(json!({"rules": [list_rule(0, &[TAG, "v0.1.0-alpha.0"])]})).await;
    let dirs = [f.bin.clone()];
    let host = Host {
        path_dirs: &dirs,
        env: &f.env,
    };
    let got = check_for_update(&f.data, &host, &cur("0.1.0-alpha.0"))
        .await
        .unwrap();
    assert_eq!(got.as_deref(), Some(TAG));
    for same_or_newer in ["0.1.0-alpha.1", "0.1.0-alpha.2", "0.1.0"] {
        let got = check_for_update(&f.data, &host, &cur(same_or_newer))
            .await
            .unwrap();
        assert_eq!(got, None, "{same_or_newer}");
    }
    // No gh on PATH at all.
    let none: [PathBuf; 0] = [];
    let host = Host {
        path_dirs: &none,
        env: &f.env,
    };
    assert_eq!(
        check_for_update(&f.data, &host, &cur("0.1.0-alpha.0"))
            .await
            .unwrap_err(),
        UpdateError::GhNotFound
    );
}

#[tokio::test]
async fn prepare_installer_accepts_only_the_current_latest_tag() {
    let sums = format!("{ABC_SHA}  {INSTALLER}\n");
    let script =
        json!({"rules": [list_rule(0, &[TAG, "v0.1.0-alpha.0"]), download_rule("abc", &sums)]});
    let f = fx(script).await;
    let dirs = [f.bin.clone()];
    let host = Host {
        path_dirs: &dirs,
        env: &f.env,
    };
    let now = cur("0.1.0-alpha.0");
    for other in [
        "v0.1.0-alpha.0",
        "v0.1.0-alpha.2",
        "v0.1.0",
        "../x",
        "v0.1.0-alpha.1 ",
    ] {
        let err = prepare_installer(&f.data, &host, &now, other)
            .await
            .unwrap_err();
        assert_eq!(err, PrepareError::NotLatest, "{other:?}");
    }
    // Latest is not newer than the running version.
    let err = prepare_installer(&f.data, &host, &cur("0.1.0-alpha.1"), TAG)
        .await
        .unwrap_err();
    assert_eq!(err, PrepareError::NotLatest);
    assert!(
        !f.data.join("updates").exists(),
        "nothing downloaded so far"
    );
    let path = prepare_installer(&f.data, &host, &now, TAG).await.unwrap();
    assert!(path.ends_with(std::path::Path::new("updates").join(TAG).join(INSTALLER)));
    assert!(path.is_file());
}
