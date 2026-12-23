//! P7-3 integration tests: the GitHub CLI wrapper against a fake `gh`
//! (`agentdock-test-fake-gh`). No network, no real `gh`, no real account: the child environment
//! is built only from the list each test passes, with HOME, USERPROFILE, GH_CONFIG_DIR and
//! XDG_CONFIG_HOME pointing into the test's temp directory (space and CJK in the name, WT-4).

#[path = "support/exe.rs"]
mod exe;
#[path = "support/fake_gh.rs"]
mod fake_gh;

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use agentdock_integrations::github::shapes::GhRequest;

use agentdock_integrations::github::read::{
    check_repo_name, ci_for_pr, default_branch, open_issues, parse_created_pr_url, pr_head,
    pr_lookup_by_head, CiBucket, CiVerdict, PrState,
};
use agentdock_integrations::github::{Gh, GhError, GitHubRepo, GH_TIMEOUT, MAX_STDOUT};
use agentdock_policy::path_scope::{PathIntent, ScopeDecision, ScopedPath, WorkspaceScope};
use serde_json::{json, Value};

const SHA_A: &str = "0123456789abcdef0123456789abcdef01234567";
const SHA_B: &str = "fedcba9876543210fedcba9876543210fedcba98";
const API_PREFIX: &[&str] = &["api", "--method", "GET", "--hostname", "github.com"];

struct Fx {
    _tmp: tempfile::TempDir,
    bin: PathBuf,
    gh: Gh,
    cwd: ScopedPath,
    env: Vec<(String, String)>,
}

fn repo() -> GitHubRepo {
    GitHubRepo {
        owner: "acme".into(),
        name: "widget".into(),
    }
}

fn pair(n: &str, v: &str) -> (String, String) {
    (n.to_string(), v.to_string())
}

async fn fx(script: Value) -> Fx {
    let tmp = tempfile::Builder::new()
        .prefix("agent dock 測試-")
        .tempdir_in(env!("CARGO_TARGET_TMPDIR"))
        .unwrap();
    let root = tmp.path().to_path_buf();
    let bin = root.join("bin 工具");
    let home = root.join("home 家");
    let work = root.join("work 工作");
    for d in [&bin, &home, &work] {
        std::fs::create_dir(d).unwrap();
    }
    fake_gh::install(&bin, &script);
    let gh = Gh::discover(None, std::slice::from_ref(&bin))
        .await
        .unwrap();
    let scope = WorkspaceScope::new(std::slice::from_ref(&root)).unwrap();
    let cwd = match scope.check(work.to_str().unwrap(), None, PathIntent::Cwd) {
        ScopeDecision::Allow(p) => p,
        other => panic!("scope: {other:?}"),
    };
    let h = home.to_str().unwrap();
    let mut env = vec![
        pair("HOME", h),
        pair("USERPROFILE", h),
        pair("GH_CONFIG_DIR", home.join("gh").to_str().unwrap()),
        pair("XDG_CONFIG_HOME", h),
    ];
    // A Windows process without SystemRoot cannot load some system DLLs; not a secret.
    if cfg!(windows) {
        if let Ok(v) = std::env::var("SystemRoot") {
            env.push(pair("SystemRoot", &v));
        }
    }
    Fx {
        _tmp: tmp,
        bin,
        gh,
        cwd,
        env,
    }
}

fn rule(prefix: &[&str], contains: Option<&str>, exit: i64, stdout: &str, stderr: &str) -> Value {
    let mut r = json!({ "argv_prefix": prefix, "exit": exit, "stdout": stdout, "stderr": stderr });
    if let Some(c) = contains {
        r["contains"] = json!(c);
    }
    r
}

fn api(contains: &str, body: &Value) -> Value {
    rule(API_PREFIX, Some(contains), 0, &body.to_string(), "")
}

/// `GET repos/acme/widget` answered by a repository that is called `full_name` now. Matches every
/// path below it too: list it last.
fn repo_named(full_name: &str) -> Value {
    api(
        "repos/acme/widget",
        &json!({ "full_name": full_name, "default_branch": "main" }),
    )
}

fn issues_path(page: u32) -> String {
    format!("repos/acme/widget/issues?state=open&per_page=100&page={page}")
}

fn issue(n: u64) -> Value {
    json!({
        "number": n,
        "title": format!("Issue {n}"),
        "html_url": format!("https://github.com/acme/widget/issues/{n}"),
    })
}

fn pr_row(n: u64) -> Value {
    let mut v = issue(n);
    v["pull_request"] =
        json!({ "url": format!("https://api.github.com/repos/acme/widget/pulls/{n}") });
    v
}

fn pull(n: u64, sha: &str, state: &str, draft: bool, merged: bool, full_name: &str) -> Value {
    json!({
        "number": n,
        "html_url": format!("https://github.com/{full_name}/pull/{n}"),
        "state": state,
        "draft": draft,
        "merged_at": if merged { json!("2026-12-01T00:00:00Z") } else { Value::Null },
        "head": { "sha": sha, "ref": "agentdock/task-1", "repo": { "full_name": full_name } },
        "base": { "ref": "main", "repo": { "full_name": "acme/widget" } },
        "user": { "login": "octocat" },
    })
}

fn checks_rule(exit: i64, stdout: &str, stderr: &str) -> Value {
    rule(&["pr", "checks", "7"], None, exit, stdout, stderr)
}

fn check(name: &str, bucket: &str) -> Value {
    json!({
        "name": name,
        "state": "WHATEVER",
        "bucket": bucket,
        "link": "https://github.com/acme/widget/actions/runs/1",
        "workflow": "CI",
    })
}

fn head_rule(sha: &str) -> Value {
    api(
        "repos/acme/widget/pulls/7",
        &pull(7, sha, "open", false, false, "acme/widget"),
    )
}

#[tokio::test]
async fn issues_exclude_prs_and_page_past_them() {
    let page1: Vec<Value> = (1..=100).map(pr_row).collect();
    let page2: Vec<Value> = (101..=103).map(issue).collect();
    let f = fx(json!({ "rules": [
        api(&issues_path(1), &json!(page1)),
        api(&issues_path(2), &json!(page2)),
    ]}))
    .await;
    let list = open_issues(&f.gh, &f.cwd, &repo(), &f.env).await.unwrap();
    assert_eq!(
        list.items.iter().map(|i| i.number).collect::<Vec<_>>(),
        vec![101, 102, 103]
    );
    assert!(!list.truncated);
    assert_eq!(fake_gh::log(&f.bin).len(), 2);
}

#[tokio::test]
async fn issues_full_pages_report_truncated() {
    let rules: Vec<Value> = (1..=5u32)
        .map(|p| {
            let rows: Vec<Value> = (1..=100u64)
                .map(|i| issue(u64::from(p - 1) * 100 + i))
                .collect();
            api(&issues_path(p), &json!(rows))
        })
        .collect();
    let f = fx(json!({ "rules": rules })).await;
    let list = open_issues(&f.gh, &f.cwd, &repo(), &f.env).await.unwrap();
    assert_eq!(list.items.len(), 30);
    assert!(list.truncated);
}

#[tokio::test]
async fn issue_titles_single_line_and_bounded() {
    let title = format!("first\r\nsecond\tthird\n{}", "x".repeat(500));
    let row = json!({
        "number": 1,
        "title": title,
        "html_url": "https://github.com/acme/widget/issues/1",
    });
    let f = fx(json!({ "rules": [api(&issues_path(1), &json!([row]))] })).await;
    let list = open_issues(&f.gh, &f.cwd, &repo(), &f.env).await.unwrap();
    let t = &list.items[0].title;
    assert!(t.starts_with("first second third x"), "{t}");
    assert!(!t.chars().any(char::is_control));
    assert_eq!(t.chars().count(), 200);
}

/// Documented choice: the row is kept and its URL is emptied.
#[tokio::test]
async fn non_github_issue_url_dropped() {
    let row = json!({ "number": 4, "title": "x", "html_url": "javascript:alert(1)" });
    let f = fx(json!({ "rules": [api(&issues_path(1), &json!([row, issue(5)]))] })).await;
    let list = open_issues(&f.gh, &f.cwd, &repo(), &f.env).await.unwrap();
    assert_eq!(list.items.len(), 2);
    assert_eq!(list.items[0].number, 4);
    assert_eq!(list.items[0].url, "");
    assert_eq!(list.items[1].url, "https://github.com/acme/widget/issues/5");
}

#[tokio::test]
async fn lookup_by_head_ignores_fork_with_same_branch() {
    let rows = json!([
        pull(9, SHA_B, "open", false, false, "fork/widget"),
        pull(7, SHA_A, "open", true, false, "acme/widget"),
    ]);
    let f = fx(json!({ "rules": [api(
        "repos/acme/widget/pulls?state=all&head=acme:agentdock/task-1&per_page=10",
        &rows,
    )]}))
    .await;
    let pr = pr_lookup_by_head(&f.gh, &f.cwd, &repo(), "agentdock/task-1", &f.env)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(pr.number, 7);
    assert_eq!(pr.state, PrState::Draft);
    assert_eq!(pr.head_sha, SHA_A);
    assert_eq!(pr.head_ref, "agentdock/task-1");
    assert_eq!(pr.base_ref, "main");
    assert_eq!(pr.author, "octocat");
    assert_eq!(pr.url, "https://github.com/acme/widget/pull/7");
}

#[tokio::test]
async fn lookup_by_head_none() {
    // Owner and name are case-insensitive: another spelling is not another name.
    for name in ["acme/widget", "ACME/Widget"] {
        let f = fx(json!({ "rules": [
            api("pulls?state=all", &json!([])),
            repo_named(name),
        ]}))
        .await;
        let pr = pr_lookup_by_head(&f.gh, &f.cwd, &repo(), "agentdock/task-1", &f.env)
            .await
            .unwrap();
        assert_eq!(pr, None, "{name}");
    }
}

/// GitHub answers the old name of a renamed or transferred repository, but its rows carry the new
/// one, and after a transfer `head=<old owner>:` matches nothing: neither is "no pull request".
#[tokio::test]
async fn lookup_by_head_under_an_old_name_is_not_none() {
    for (name, rows) in [
        (
            "acme/gadget",
            json!([pull(7, SHA_A, "open", false, false, "acme/gadget")]),
        ),
        ("umbrella/widget", json!([])),
        (
            "acme/gadget",
            json!([pull(7, SHA_A, "closed", false, false, "acme/widget")]),
        ),
    ] {
        let f = fx(json!({ "rules": [api("pulls?state=all", &rows), repo_named(name)] })).await;
        let err = pr_lookup_by_head(&f.gh, &f.cwd, &repo(), "agentdock/task-1", &f.env)
            .await
            .unwrap_err();
        assert_eq!(err, GhError::RepoMoved, "{name}");
    }
}

/// Without a readable name nothing is confirmed.
#[tokio::test]
async fn lookup_by_head_needs_a_readable_repo_name() {
    let unnamed = |full_name: Value| {
        api(
            "repos/acme/widget",
            &json!({ "full_name": full_name, "default_branch": "main" }),
        )
    };
    for (answer, want) in [
        (unnamed(Value::Null), GhError::BadResponse),
        (unnamed(json!("widget")), GhError::BadResponse),
        (unnamed(json!("acme/widget/x")), GhError::BadResponse),
        (rule(API_PREFIX, None, 1, "", ""), GhError::Failed),
    ] {
        let f = fx(json!({ "rules": [api("pulls?state=all", &json!([])), answer] })).await;
        let lookup = pr_lookup_by_head(&f.gh, &f.cwd, &repo(), "agentdock/task-1", &f.env).await;
        assert_eq!(lookup.unwrap_err(), want);
        let name = check_repo_name(&f.gh, &f.cwd, &repo(), &f.env).await;
        assert_eq!(name.unwrap_err(), want);
    }
}

#[tokio::test]
async fn ci_success_pending_failure_nochecks() {
    let cases = [
        (
            checks_rule(
                0,
                &json!([check("a", "pass"), check("b", "skipping")]).to_string(),
                "",
            ),
            CiVerdict::Success,
        ),
        (
            checks_rule(
                8,
                &json!([check("a", "pass"), check("b", "pending")]).to_string(),
                "",
            ),
            CiVerdict::Pending,
        ),
        (
            checks_rule(
                0,
                &json!([check("a", "pass"), check("b", "fail")]).to_string(),
                "",
            ),
            CiVerdict::Failure,
        ),
        (
            checks_rule(
                1,
                "",
                "no checks reported on the 'agentdock/task-1' branch\n",
            ),
            CiVerdict::NoChecks,
        ),
    ];
    for (checks, verdict) in cases {
        let f = fx(json!({ "rules": [head_rule(SHA_A), checks] })).await;
        let snap = ci_for_pr(&f.gh, &f.cwd, &repo(), 7, SHA_A, &f.env)
            .await
            .unwrap();
        assert_eq!(snap.verdict, verdict);
        assert_eq!(snap.head_sha, SHA_A);
        if verdict == CiVerdict::NoChecks {
            assert!(snap.checks.is_empty());
        } else {
            assert_eq!(snap.checks.len(), 2);
            assert_eq!(snap.checks[0].name, "a");
            assert_eq!(snap.checks[0].workflow.as_deref(), Some("CI"));
            assert_eq!(snap.checks[0].bucket, CiBucket::Pass);
        }
        // Head read, checks, head read again.
        assert_eq!(fake_gh::log(&f.bin).len(), 3);
    }
}

#[tokio::test]
async fn unknown_bucket_is_pending() {
    let checks = json!([check("a", "pass"), check("b", "weird")]).to_string();
    let f = fx(json!({ "rules": [head_rule(SHA_A), checks_rule(0, &checks, "")] })).await;
    let snap = ci_for_pr(&f.gh, &f.cwd, &repo(), 7, SHA_A, &f.env)
        .await
        .unwrap();
    assert_eq!(snap.checks[1].bucket, CiBucket::Pending);
    assert_eq!(snap.verdict, CiVerdict::Pending);
}

#[tokio::test]
async fn only_skipping_is_nochecks() {
    let checks = json!([check("a", "skipping"), check("b", "skipping")]).to_string();
    let f = fx(json!({ "rules": [head_rule(SHA_A), checks_rule(0, &checks, "")] })).await;
    let snap = ci_for_pr(&f.gh, &f.cwd, &repo(), 7, SHA_A, &f.env)
        .await
        .unwrap();
    assert_eq!(snap.verdict, CiVerdict::NoChecks);
}

#[tokio::test]
async fn ci_head_changed_before() {
    let checks = json!([check("a", "pass")]).to_string();
    let f = fx(json!({ "rules": [head_rule(SHA_B), checks_rule(0, &checks, "")] })).await;
    let err = ci_for_pr(&f.gh, &f.cwd, &repo(), 7, SHA_A, &f.env)
        .await
        .unwrap_err();
    assert_eq!(err, GhError::HeadChanged);
    assert!(fake_gh::argvs(&f.bin)
        .iter()
        .all(|a| a.first().map(String::as_str) != Some("pr")));
}

#[tokio::test]
async fn ci_head_changed_after() {
    let checks = json!([check("a", "pass")]).to_string();
    let mut first = head_rule(SHA_A);
    first["max_uses"] = json!(1);
    let f = fx(json!({ "rules": [first, head_rule(SHA_B), checks_rule(0, &checks, "")] })).await;
    let err = ci_for_pr(&f.gh, &f.cwd, &repo(), 7, SHA_A, &f.env)
        .await
        .unwrap_err();
    assert_eq!(err, GhError::HeadChanged);
    assert_eq!(fake_gh::log(&f.bin).len(), 3);
}

#[tokio::test]
async fn ci_nonzero_without_marker_is_failed() {
    let f = fx(json!({ "rules": [
        head_rule(SHA_A),
        checks_rule(1, "", "GraphQL: Could not resolve to a PullRequest\n"),
    ]}))
    .await;
    let err = ci_for_pr(&f.gh, &f.cwd, &repo(), 7, SHA_A, &f.env)
        .await
        .unwrap_err();
    assert_eq!(err, GhError::Failed);
}

#[tokio::test]
async fn env_cannot_redirect_host_or_repo() {
    let mut f =
        fx(json!({ "rules": [api("repos/acme/widget", &json!({ "default_branch": "main" }))] }))
            .await;
    f.env.extend([
        pair("GH_HOST", "evil.example"),
        pair("GH_REPO", "someone/else"),
        pair("GH_ENTERPRISE_TOKEN", "enterprise-test-token"),
        pair("GITHUB_ENTERPRISE_TOKEN", "enterprise-test-token"),
        pair("GH_TOKEN", "test-token-not-real"),
        pair("GIT_WORK_TREE", "/elsewhere"),
        pair("GH_PAGER", "less"),
        pair("SOME_SECRET", "nope"),
    ]);
    let branch = default_branch(&f.gh, &f.cwd, &repo(), &f.env)
        .await
        .unwrap();
    assert_eq!(branch, "main");
    let log = fake_gh::log(&f.bin);
    let env = &log[0]["env"];
    assert_eq!(env["GH_HOST"], Value::Null);
    assert_eq!(env["GH_REPO"], Value::Null);
    assert_eq!(env["GH_ENTERPRISE_TOKEN"], Value::Null);
    assert_eq!(env["GITHUB_ENTERPRISE_TOKEN"], Value::Null);
    assert_eq!(env["GIT_WORK_TREE"], Value::Null);
    assert_eq!(env["GH_TOKEN"], "test-token-not-real");
    assert_eq!(env["GH_PROMPT_DISABLED"], "1");
    assert_eq!(env["GH_NO_UPDATE_NOTIFIER"], "1");
    assert_eq!(env["NO_COLOR"], "1");
    assert_eq!(env["GH_PAGER"], "");
    assert_eq!(env["GIT_TERMINAL_PROMPT"], "0");
    assert!(env["GH_CONFIG_DIR"].as_str().unwrap().contains("home 家"));
    let names: Vec<&str> = log[0]["env_names"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| n.as_str().unwrap())
        .collect();
    assert!(!names.iter().any(|n| n.eq_ignore_ascii_case("SOME_SECRET")));
}

#[tokio::test]
async fn failure_never_surfaces_stderr() {
    let secret = format!(
        "HTTP 401: Bad credentials ghp_SECRETSECRET{}",
        "0".repeat(22)
    );
    let f = fx(json!({ "rules": [rule(API_PREFIX, None, 1, "", &secret)] })).await;
    let err = default_branch(&f.gh, &f.cwd, &repo(), &f.env)
        .await
        .unwrap_err();
    assert_eq!(err, GhError::Failed);
    for text in [err.to_string(), format!("{err:?}")] {
        assert!(!text.contains("ghp_"), "{text}");
        assert!(!text.contains("401"), "{text}");
    }
}

/// Deviation from P7-3 section 6 ("`Timeout` within 3 s"): no wall-clock window (review rounds 1
/// and 2: under load every window was too short or proved nothing). The kill is proved by
/// observable state instead: the slow rule writes `started.pid`, starts a grandchild that
/// writes `grandchild.pid`, and both sleep far longer than the test. A timed-out call whose pid
/// files are missing killed the process before it started its tree, which proves nothing, so
/// the attempt is repeated (at most `ATTEMPTS` times). For an attempt where both started, the
/// call must be `Timeout` and both processes must be gone within `GONE_WITHIN` (the whole tree
/// is killed, not only the direct child). PID reuse: see `fake_gh::process_alive`.
#[tokio::test]
async fn timeout_kills_whole_tree() {
    const ATTEMPTS: usize = 5;
    const GONE_WITHIN: Duration = Duration::from_secs(10);
    let mut warm_up = api("repos/acme/widget", &json!({ "default_branch": "main" }));
    warm_up["max_uses"] = json!(1);
    warm_up["sleep_ms"] = json!(100);
    warm_up["touch_after_sleep"] = json!("control.marker");
    let mut slow = api("repos/acme/widget", &json!({ "default_branch": "main" }));
    slow["pid_tree"] = json!(true);
    slow["sleep_ms"] = json!(120_000);
    let script = json!({ "rules": [warm_up, slow] });
    let f = fx(script.clone()).await;
    // A file name unique to this test process, so a reused pid of anything else never matches.
    let stem = format!("gh-timeout-{}", std::process::id());
    let exe = fake_gh::install_as(&f.bin, &stem, &script);
    let image = exe.file_name().unwrap().to_string_lossy().into_owned();
    let gh = Gh::discover(Some(&exe), &[]).await.unwrap();
    // Positive control, and the first start of the freshly installed executable (on Windows a
    // copy; an antivirus scan can take seconds there): a call that is not timed out runs to the
    // end and writes its marker.
    assert_eq!(
        default_branch(&gh, &f.cwd, &repo(), &f.env).await.unwrap(),
        "main"
    );
    assert!(f.bin.join("control.marker").exists());

    let gh = gh.with_limits(Duration::from_secs(5), MAX_STDOUT);
    let mut indeterminate = Vec::new();
    for attempt in 1..=ATTEMPTS {
        for name in ["started.pid", "grandchild.pid"] {
            let _ = std::fs::remove_file(f.bin.join(name));
        }
        let err = default_branch(&gh, &f.cwd, &repo(), &f.env)
            .await
            .unwrap_err();
        assert_eq!(err, GhError::Timeout);
        let started = fake_gh::read_pid_file(&f.bin, "started.pid");
        let grandchild = fake_gh::read_pid_file(&f.bin, "grandchild.pid");
        let (Some(child), Some(grandchild)) = (started.clone(), grandchild.clone()) else {
            indeterminate.push(format!(
                "attempt {attempt}: started.pid {:?}, grandchild.pid {:?}",
                started.is_some(),
                grandchild.is_some()
            ));
            continue;
        };
        let deadline = Instant::now() + GONE_WITHIN;
        loop {
            let alive: Vec<u32> = [&child, &grandchild]
                .into_iter()
                .filter(|(pid, token)| fake_gh::process_alive(*pid, token, &image))
                .map(|(pid, _)| *pid)
                .collect();
            if alive.is_empty() {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "still running {GONE_WITHIN:?} after the timeout: {alive:?} (child {}, grandchild {})",
                child.0,
                grandchild.0
            );
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    }
    panic!("the process tree never started before the timeout: {indeterminate:?}");
}

/// The default cap (`MAX_STDOUT`, 8 MiB) of a discovered `Gh`: valid JSON just over it is
/// rejected, and the same JSON is accepted with a larger cap.
#[tokio::test]
async fn default_cap_rejects_over_8_mib() {
    let body = json!({ "default_branch": "main", "pad": "x".repeat(MAX_STDOUT) });
    let f = fx(json!({ "rules": [api("repos/acme/widget", &body)] })).await;
    let err = default_branch(&f.gh, &f.cwd, &repo(), &f.env)
        .await
        .unwrap_err();
    assert_eq!(err, GhError::BadResponse);
    let larger = f.gh.clone().with_limits(GH_TIMEOUT, 2 * MAX_STDOUT);
    assert_eq!(
        default_branch(&larger, &f.cwd, &repo(), &f.env)
            .await
            .unwrap(),
        "main"
    );
}

/// PRL-6: the "no checks" message only counts with empty stdout.
#[tokio::test]
async fn ci_marker_with_output_is_failed() {
    let f = fx(json!({ "rules": [
        head_rule(SHA_A),
        checks_rule(1, "[]", "no checks reported on the 'agentdock/task-1' branch\n"),
    ]}))
    .await;
    let err = ci_for_pr(&f.gh, &f.cwd, &repo(), 7, SHA_A, &f.env)
        .await
        .unwrap_err();
    assert_eq!(err, GhError::Failed);
}

/// The cap is what rejects the output: the same valid JSON is accepted without a small cap.
#[tokio::test]
async fn oversized_stdout_rejected() {
    let body = json!({ "default_branch": "main", "pad": "x".repeat(2048) });
    let f = fx(json!({ "rules": [api("repos/acme/widget", &body)] })).await;
    assert_eq!(
        default_branch(&f.gh, &f.cwd, &repo(), &f.env)
            .await
            .unwrap(),
        "main"
    );
    let capped = f.gh.clone().with_limits(GH_TIMEOUT, 1024);
    let err = default_branch(&capped, &f.cwd, &repo(), &f.env)
        .await
        .unwrap_err();
    assert_eq!(err, GhError::BadResponse);
}

#[tokio::test]
async fn issues_max_pages_of_prs_report_truncated() {
    let rules: Vec<Value> = (1..=5u32)
        .map(|p| {
            let rows: Vec<Value> = (1..=100u64)
                .map(|i| pr_row(u64::from(p - 1) * 100 + i))
                .collect();
            api(&issues_path(p), &json!(rows))
        })
        .collect();
    let f = fx(json!({ "rules": rules })).await;
    let list = open_issues(&f.gh, &f.cwd, &repo(), &f.env).await.unwrap();
    assert!(list.items.is_empty());
    assert!(list.truncated);
    assert_eq!(fake_gh::log(&f.bin).len(), 5);
}

#[tokio::test]
async fn lookup_full_page_without_open_is_incomplete() {
    let rows: Vec<Value> = (1..=10u64)
        .map(|n| pull(n, SHA_A, "closed", false, n % 2 == 0, "acme/widget"))
        .collect();
    let f = fx(json!({ "rules": [api("pulls?state=all", &json!(rows))] })).await;
    let err = pr_lookup_by_head(&f.gh, &f.cwd, &repo(), "agentdock/task-1", &f.env)
        .await
        .unwrap_err();
    assert_eq!(err, GhError::Incomplete);
}

/// `pr create` through the fake gh: every field reaches gh as exactly one argument, unchanged
/// (on Windows this goes through the command-line quoting of std and back).
#[tokio::test]
async fn pr_create_round_trip_exact_argv() {
    let url = "https://github.com/acme/widget/pull/12";
    let f =
        fx(json!({ "rules": [rule(&["pr", "create"], None, 0, &format!("{url}\n"), "")] })).await;
    let body_file = f.bin.parent().unwrap().join("PR 內文 body's.md");
    std::fs::write(&body_file, "body").unwrap();
    let titles = [
        "-x --repo=evil/x",
        "--",
        "say \"hi\" \\ trailing\\",
        "back\\\\\"slash\\\"",
        "中文標題：修正 'quotes' & spaces  ",
    ];
    for (i, title) in titles.iter().enumerate() {
        let req = GhRequest::PrCreate {
            repo: repo(),
            head: "agentdock/task-1".into(),
            base: "main".into(),
            title: (*title).to_string(),
            body_file: body_file.clone(),
            draft: i % 2 == 0,
        };
        let out = f.gh.request(&f.cwd, &req, &f.env).await.unwrap();
        let out = String::from_utf8(out).unwrap();
        assert_eq!(
            parse_created_pr_url(&out, &repo()),
            Some((12, url.to_string()))
        );
        let logged = fake_gh::argvs(&f.bin).pop().unwrap();
        assert_eq!(logged, req.argv().unwrap(), "{title}");
    }
    // A failing `pr create` is `Failed`, whatever gh printed.
    fake_gh::write_script(
        &f.bin,
        &json!({ "rules": [rule(&["pr", "create"], None, 1, url, "pull request create failed")] }),
    );
    let req = GhRequest::PrCreate {
        repo: repo(),
        head: "agentdock/task-1".into(),
        base: "main".into(),
        title: "t".into(),
        body_file,
        draft: false,
    };
    assert_eq!(
        f.gh.request(&f.cwd, &req, &f.env).await.unwrap_err(),
        GhError::Failed
    );
}

#[tokio::test]
async fn discover_rejects_relative_paths_and_shims() {
    let f = fx(json!({ "rules": [] })).await;
    let exe = f.bin.join(if cfg!(windows) { "gh.exe" } else { "gh" });
    assert!(Gh::discover(Some(&exe), &[]).await.is_ok());
    // Relative paths are never used, neither explicit nor as PATH entries.
    assert_eq!(
        Gh::discover(Some(Path::new("gh")), &[]).await.unwrap_err(),
        GhError::NotFound
    );
    assert_eq!(
        Gh::discover(None, &[PathBuf::from("."), PathBuf::from("")])
            .await
            .unwrap_err(),
        GhError::NotFound
    );
    // A missing explicit file is not replaced by a PATH search.
    assert_eq!(
        Gh::discover(Some(&f.bin.join("missing")), std::slice::from_ref(&f.bin))
            .await
            .unwrap_err(),
        GhError::NotFound
    );
    // Windows: a `.cmd` / `.bat` / `.ps1` shim would need cmd.exe; never accepted.
    if cfg!(windows) {
        let shims = f.bin.parent().unwrap().join("shims 墊片");
        std::fs::create_dir(&shims).unwrap();
        for name in ["gh.cmd", "gh.bat", "gh.ps1", "gh.CMD"] {
            let shim = shims.join(name);
            std::fs::write(&shim, "@echo off\r\n").unwrap();
            assert_eq!(
                Gh::discover(Some(&shim), &[]).await.unwrap_err(),
                GhError::NotFound,
                "{name}"
            );
        }
        assert_eq!(
            Gh::discover(None, std::slice::from_ref(&shims))
                .await
                .unwrap_err(),
            GhError::NotFound
        );
    }
}

#[test]
fn created_pr_url_parsed_and_repo_checked() {
    let out = "Creating pull request for agentdock/task-1 into main in acme/widget\n\nhttps://github.com/acme/widget/pull/12\n";
    assert_eq!(
        parse_created_pr_url(out, &repo()),
        Some((12, "https://github.com/acme/widget/pull/12".to_string()))
    );
    assert_eq!(
        parse_created_pr_url("https://github.com/ACME/Widget/pull/3\r\n", &repo()).map(|p| p.0),
        Some(3)
    );
    for bad in [
        "https://github.com/x/y/pull/12",
        "https://github.com/acme/widget/pull/0",
        "https://github.com/acme/widget/pull/12/files",
        "http://github.com/acme/widget/pull/12",
        "https://github.com/acme/widget/issues/12",
        "",
        // The last PR URL decides, even when its number does not fit: no fallback to an earlier
        // line.
        "https://github.com/acme/widget/pull/5\nhttps://github.com/acme/widget/pull/99999999999999999999999\n",
        // Same when the last one names another repository.
        "https://github.com/acme/widget/pull/5\nhttps://github.com/x/y/pull/6\n",
    ] {
        assert_eq!(parse_created_pr_url(bad, &repo()), None, "{bad}");
    }
}

#[tokio::test]
async fn read_queries_never_write() {
    let checks = json!([check("a", "pass")]).to_string();
    let f = fx(json!({ "rules": [
        api(&issues_path(1), &json!([issue(1)])),
        api("pulls?state=all", &json!([pull(7, SHA_A, "closed", false, true, "acme/widget")])),
        head_rule(SHA_A),
        repo_named("acme/widget"),
        checks_rule(0, &checks, ""),
    ]}))
    .await;
    let r = repo();
    open_issues(&f.gh, &f.cwd, &r, &f.env).await.unwrap();
    let merged = pr_lookup_by_head(&f.gh, &f.cwd, &r, "agentdock/task-1", &f.env)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(merged.state, PrState::Merged);
    pr_head(&f.gh, &f.cwd, &r, 7, &f.env).await.unwrap();
    ci_for_pr(&f.gh, &f.cwd, &r, 7, SHA_A, &f.env)
        .await
        .unwrap();
    default_branch(&f.gh, &f.cwd, &r, &f.env).await.unwrap();

    let argvs = fake_gh::argvs(&f.bin);
    assert_eq!(argvs.len(), 8);
    let forbidden = [
        "create",
        "merge",
        "edit",
        "comment",
        "close",
        "post",
        "patch",
        "put",
        "delete",
        "-f",
        "-F",
        "--field",
        "--raw-field",
        "--input",
        "-X",
    ];
    for argv in &argvs {
        for a in argv {
            assert!(
                !forbidden.iter().any(|w| a.eq_ignore_ascii_case(w)),
                "{argv:?}"
            );
        }
        if let Some(i) = argv.iter().position(|a| a == "--method") {
            assert_eq!(argv[i + 1], "GET");
        }
    }
}

/// Manual, opt-in: needs network, a real `gh` on PATH and `gh auth login` done.
#[tokio::test]
#[ignore = "needs network and gh auth; set AGENTDOCK_GH_E2E=1"]
async fn real_gh_lists_issues_of_this_repo() {
    if std::env::var("AGENTDOCK_GH_E2E").as_deref() != Ok("1") {
        return;
    }
    let dirs: Vec<PathBuf> =
        std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()).collect();
    let gh = Gh::discover(None, &dirs).await.unwrap();
    let here = std::env::current_dir().unwrap();
    let scope = WorkspaceScope::new(std::slice::from_ref(&here)).unwrap();
    let ScopeDecision::Allow(cwd) = scope.check(here.to_str().unwrap(), None, PathIntent::Cwd)
    else {
        panic!("scope");
    };
    let host: Vec<(String, String)> = std::env::vars().collect();
    let r = GitHubRepo {
        owner: "ChiJiun".into(),
        name: "agentdock".into(),
    };
    let list = open_issues(&gh, &cwd, &r, &host).await.unwrap();
    assert!(!list.items.is_empty());
}

/// Why `exe::install_exe` links instead of copying on Unix (CI flake on Linux: the first gh call of a
/// random test failed with `Failed`). Linux refuses to exec a file that any process has open
/// for writing (ETXTBSY). `std::fs::copy` opens the copy for writing in the test process; a
/// child that another test thread forks in that window inherits the descriptor and keeps it
/// until its own exec, so the copy cannot be started meanwhile. Here a separate `sh` copies the
/// binary and then keeps it open for writing while it sleeps (so this process itself never
/// holds a writable descriptor): `Gh` reports `Failed` (the spawn error is ETXTBSY), and the
/// same file runs once that process is gone.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn fake_gh_copy_held_open_for_writing_cannot_start() {
    let f =
        fx(json!({ "rules": [api("repos/acme/widget", &json!({ "default_branch": "main" }))] }))
            .await;
    /// Kills and reaps the holder however the test ends, a failed assertion included.
    struct Holder(std::process::Child);
    impl Drop for Holder {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let copy = f.bin.join("gh-copy");
    let ready = f.bin.join("holder.ready");
    let holder = Holder(
        std::process::Command::new("sh")
            .args([
                "-c",
                r#"cp "$0" "$1" && exec 3>>"$1" && : > "$2" && exec sleep 60"#,
                fake_gh::FAKE_GH_BIN,
            ])
            .arg(&copy)
            .arg(&ready)
            .spawn()
            .unwrap(),
    );
    let deadline = Instant::now() + Duration::from_secs(30);
    while !ready.exists() {
        assert!(
            Instant::now() < deadline,
            "the holder never opened the copy"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let busy = std::process::Command::new(&copy)
        .spawn()
        .map(|mut c| c.kill());
    let gh = Gh::discover(Some(&copy), &[]).await.unwrap();
    let held = default_branch(&gh, &f.cwd, &repo(), &f.env).await;
    drop(holder);
    assert_eq!(busy.unwrap_err().raw_os_error(), Some(26), "ETXTBSY");
    assert_eq!(held.unwrap_err(), GhError::Failed);
    assert_eq!(
        default_branch(&gh, &f.cwd, &repo(), &f.env).await.unwrap(),
        "main"
    );
}

/// The installed fake gh is the built binary itself (same inode), so the test process never
/// holds a writable descriptor to anything it executes.
#[cfg(unix)]
#[tokio::test]
async fn fake_gh_install_links_the_built_binary() {
    use std::os::unix::fs::MetadataExt;
    let f = fx(json!({ "rules": [] })).await;
    let installed = std::fs::metadata(f.bin.join("gh")).unwrap();
    let built = std::fs::metadata(fake_gh::FAKE_GH_BIN).unwrap();
    assert_eq!(
        (installed.dev(), installed.ino()),
        (built.dev(), built.ino())
    );
}
