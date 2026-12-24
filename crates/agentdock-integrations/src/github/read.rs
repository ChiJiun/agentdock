//! Read-only GitHub evidence (P7-3): open issues for the issue picker (issue #10), pull request
//! lookup and head, CI checks of a PR head (ADR-0002 PRL-6), the default branch, and the parser
//! for the URL `gh pr create` prints.
//!
//! Everything read from GitHub is untrusted text (PRL-8): titles and check names are made one
//! line and bounded, URLs are kept only when they point where they should. Evidence is never
//! reported as complete when it is not: an unexpected shape is [`GhError::BadResponse`], a head
//! that moved during the read is [`GhError::HeadChanged`], a lookup that may have missed rows
//! is [`GhError::Incomplete`], and one that asked under a name the repository no longer has is
//! [`GhError::RepoMoved`].

use agentdock_policy::path_scope::ScopedPath;
use serde_json::{Map, Value};

use super::shapes::{valid_branch, ApiPath, GhRequest};
use super::{Gh, GhError, GitHubRepo, MAX_PAGES};

/// Issues returned to the picker.
const MAX_ISSUES: usize = 30;
const ISSUES_PER_PAGE: usize = 100;
/// `per_page` of [`ApiPath::PullsByHead`].
const LOOKUP_PER_PAGE: usize = 10;
const MAX_TITLE_CHARS: usize = 200;
const MAX_NAME_CHARS: usize = 200;
const MAX_REF_CHARS: usize = 255;
const MAX_URL: usize = 2048;

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct IssueRow {
    pub number: u64,
    /// Single line, at most 200 characters.
    pub title: String,
    /// `https://github.com/...`, or empty when GitHub returned anything else.
    pub url: String,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct IssueList {
    /// At most 30.
    pub items: Vec<IssueRow>,
    /// More open issues exist than were returned (or could be read within `MAX_PAGES`).
    pub truncated: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PrState {
    Open,
    Draft,
    Closed,
    Merged,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct PrRef {
    pub number: u64,
    /// `https://github.com/...` only.
    pub url: String,
    pub state: PrState,
    /// 40 lower-case hex characters.
    pub head_sha: String,
    pub head_ref: String,
    pub base_ref: String,
    /// Empty when GitHub returned no user.
    pub author: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CiBucket {
    Pass,
    Fail,
    Pending,
    Skipping,
    Cancel,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct CiCheck {
    /// Single line, at most 200 characters.
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workflow: Option<String>,
    pub bucket: CiBucket,
    /// `https://...` only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CiVerdict {
    Success,
    Failure,
    Pending,
    /// No check ran (or only skipped ones). Never success: absence of evidence (PRL-6).
    NoChecks,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct CiSnapshot {
    pub head_sha: String,
    pub checks: Vec<CiCheck>,
    pub verdict: CiVerdict,
}

/// Open issues (not pull requests), newest first as GitHub returns them. Pages past pull
/// requests, so 100 open PRs do not look like zero issues.
pub async fn open_issues(
    gh: &Gh,
    cwd: &ScopedPath,
    repo: &GitHubRepo,
    env: &[(String, String)],
) -> Result<IssueList, GhError> {
    let mut items = Vec::new();
    for page in 1..=MAX_PAGES {
        let req = GhRequest::ApiGet {
            repo: repo.clone(),
            tail: ApiPath::OpenIssues { page },
        };
        let body = parse_json(&gh.request(cwd, &req, env).await?)?;
        let rows = body.as_array().ok_or(GhError::BadResponse)?;
        for row in rows {
            let obj = row.as_object().ok_or(GhError::BadResponse)?;
            if obj.contains_key("pull_request") {
                continue;
            }
            if items.len() == MAX_ISSUES {
                // At least one more open issue exists.
                return Ok(IssueList {
                    items,
                    truncated: true,
                });
            }
            items.push(issue_row(obj)?);
        }
        if rows.len() < ISSUES_PER_PAGE {
            return Ok(IssueList {
                items,
                truncated: false,
            });
        }
    }
    // Every page was full: more may exist.
    Ok(IssueList {
        items,
        truncated: true,
    })
}

/// The pull request whose head is `branch` of `repo` itself (fork PRs with the same branch name
/// do not count): the newest open one, else the newest closed or merged one, else `None`.
/// [`GhError::Incomplete`] when the page was full and held no open match (an older open PR could
/// be on the next page). "No open one" is reported only after [`check_repo_name`]: under an old
/// name GitHub still answers, but no row matches.
pub async fn pr_lookup_by_head(
    gh: &Gh,
    cwd: &ScopedPath,
    repo: &GitHubRepo,
    branch: &str,
    env: &[(String, String)],
) -> Result<Option<PrRef>, GhError> {
    let req = GhRequest::ApiGet {
        repo: repo.clone(),
        tail: ApiPath::PullsByHead {
            head_branch: branch.to_string(),
        },
    };
    let body = parse_json(&gh.request(cwd, &req, env).await?)?;
    let rows = body.as_array().ok_or(GhError::BadResponse)?;
    let mut matches = Vec::new();
    for row in rows {
        let head = row.get("head");
        let head_ref = head.and_then(|h| h.get("ref")).and_then(Value::as_str);
        let head_repo = head
            .and_then(|h| h.get("repo"))
            .and_then(|r| r.get("full_name"))
            .and_then(Value::as_str);
        let same_repo = head_repo.is_some_and(|n| n.eq_ignore_ascii_case(&repo.slug()));
        if head_ref == Some(branch) && same_repo {
            matches.push(parse_pr(row)?);
        }
    }
    let newest = |open: bool| {
        matches
            .iter()
            .filter(|p| matches!(p.state, PrState::Open | PrState::Draft) == open)
            .max_by_key(|p| p.number)
            .cloned()
    };
    if let Some(open) = newest(true) {
        return Ok(Some(open));
    }
    if rows.len() >= LOOKUP_PER_PAGE {
        return Err(GhError::Incomplete);
    }
    check_repo_name(gh, cwd, repo, env).await?;
    Ok(newest(false))
}

/// The current state and head of pull request `number`.
pub async fn pr_head(
    gh: &Gh,
    cwd: &ScopedPath,
    repo: &GitHubRepo,
    number: u64,
    env: &[(String, String)],
) -> Result<PrRef, GhError> {
    let req = GhRequest::ApiGet {
        repo: repo.clone(),
        tail: ApiPath::Pull { number },
    };
    let pr = parse_pr(&parse_json(&gh.request(cwd, &req, env).await?)?)?;
    if pr.number != number {
        return Err(GhError::BadResponse);
    }
    Ok(pr)
}

/// Reads head (must equal expected_head), then checks, then head again (must still equal).
/// Otherwise HeadChanged.
pub async fn ci_for_pr(
    gh: &Gh,
    cwd: &ScopedPath,
    repo: &GitHubRepo,
    number: u64,
    expected_head: &str,
    env: &[(String, String)],
) -> Result<CiSnapshot, GhError> {
    let expected = normalize_sha(expected_head).ok_or(GhError::BadArgument)?;
    if pr_head(gh, cwd, repo, number, env).await?.head_sha != expected {
        return Err(GhError::HeadChanged);
    }
    let req = GhRequest::PrChecks {
        repo: repo.clone(),
        number,
    };
    let out = gh.run(cwd, &req, env).await?;
    let checks = match out.status {
        // With `--json` gh exits 0 whatever the buckets are; 8 ("pending") is accepted too
        // when stdout is a valid JSON array.
        0 | 8 => parse_checks(&out.stdout)?,
        // PRL-6: "no checks" only with empty stdout and the specific message.
        _ if out.no_checks_marker && out.stdout.iter().all(u8::is_ascii_whitespace) => Vec::new(),
        _ => return Err(GhError::Failed),
    };
    let verdict = verdict(&checks);
    if pr_head(gh, cwd, repo, number, env).await?.head_sha != expected {
        return Err(GhError::HeadChanged);
    }
    Ok(CiSnapshot {
        head_sha: expected,
        checks,
        verdict,
    })
}

async fn get_repo(
    gh: &Gh,
    cwd: &ScopedPath,
    repo: &GitHubRepo,
    env: &[(String, String)],
) -> Result<Value, GhError> {
    let req = GhRequest::ApiGet {
        repo: repo.clone(),
        tail: ApiPath::Repo,
    };
    parse_json(&gh.request(cwd, &req, env).await?)
}

/// `repo` is the repository's name today, not one GitHub only redirects from (compared
/// case-insensitively): otherwise [`GhError::RepoMoved`]. git and gh follow that redirect, so
/// nothing else tells; and a lookup by `<old owner>:<branch>` finds nothing after a transfer.
pub async fn check_repo_name(
    gh: &Gh,
    cwd: &ScopedPath,
    repo: &GitHubRepo,
    env: &[(String, String)],
) -> Result<(), GhError> {
    let body = get_repo(gh, cwd, repo, env).await?;
    let (owner, name) = body
        .get("full_name")
        .and_then(Value::as_str)
        .and_then(|n| n.split_once('/'))
        .ok_or(GhError::BadResponse)?;
    let current = GitHubRepo {
        owner: owner.to_string(),
        name: name.to_string(),
    };
    if !current.is_valid() {
        return Err(GhError::BadResponse);
    }
    if current.eq_ignore_case(repo) {
        Ok(())
    } else {
        Err(GhError::RepoMoved)
    }
}

/// The repository's default branch.
pub async fn default_branch(
    gh: &Gh,
    cwd: &ScopedPath,
    repo: &GitHubRepo,
    env: &[(String, String)],
) -> Result<String, GhError> {
    get_repo(gh, cwd, repo, env)
        .await?
        .get("default_branch")
        .and_then(Value::as_str)
        .filter(|b| valid_branch(b))
        .map(str::to_string)
        .ok_or(GhError::BadResponse)
}

/// Parses the PR URL printed by `gh pr create`; checks it belongs to `repo`. The last line that
/// looks like `https://github.com/<owner>/<name>/pull/<n>` decides; if it names another
/// repository (owner and name compared case-insensitively) or its number does not fit in a
/// `u64`, the result is `None` (no fallback to an earlier line).
pub fn parse_created_pr_url(stdout: &str, repo: &GitHubRepo) -> Option<(u64, String)> {
    let (line, owner, name, digits) = stdout.lines().rev().find_map(|line| {
        let rest = line.strip_prefix("https://github.com/")?;
        let mut parts = rest.split('/');
        let (owner, name, pull, number) =
            (parts.next()?, parts.next()?, parts.next()?, parts.next()?);
        let digits_ok = number.starts_with(|c: char| ('1'..='9').contains(&c))
            && number.bytes().all(|b| b.is_ascii_digit());
        if parts.next().is_some() || pull != "pull" || !digits_ok {
            return None;
        }
        Some((line, owner, name, number))
    })?;
    let number = digits.parse::<u64>().ok()?;
    let found = GitHubRepo {
        owner: owner.to_string(),
        name: name.to_string(),
    };
    (found.is_valid() && found.eq_ignore_case(repo)).then(|| (number, line.to_string()))
}

fn parse_json(bytes: &[u8]) -> Result<Value, GhError> {
    // serde_json limits nesting to 128 levels (no stack overflow on hostile input).
    serde_json::from_slice(bytes).map_err(|_| GhError::BadResponse)
}

/// Control characters and whitespace runs become one space; at most `max` characters.
fn single_line(s: &str, max: usize) -> String {
    let spaced: String = s
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    spaced
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(max)
        .collect()
}

fn is_url_with_prefix(s: &str, prefix: &str) -> bool {
    s.len() <= MAX_URL
        && s.len() > prefix.len()
        && s.starts_with(prefix)
        && !s.chars().any(|c| c.is_whitespace() || c.is_control())
}

fn is_github_url(s: &str) -> bool {
    is_url_with_prefix(s, "https://github.com/")
}

fn issue_row(obj: &Map<String, Value>) -> Result<IssueRow, GhError> {
    let number = obj
        .get("number")
        .and_then(Value::as_u64)
        .filter(|n| *n >= 1)
        .ok_or(GhError::BadResponse)?;
    let title = obj
        .get("title")
        .and_then(Value::as_str)
        .ok_or(GhError::BadResponse)?;
    // Documented choice: a row whose URL is not a github.com URL is kept with an empty URL.
    let url = obj
        .get("html_url")
        .and_then(Value::as_str)
        .filter(|u| is_github_url(u))
        .unwrap_or_default();
    Ok(IssueRow {
        number,
        title: single_line(title, MAX_TITLE_CHARS),
        url: url.to_string(),
    })
}

/// 40 hex characters, returned in lower case.
fn normalize_sha(s: &str) -> Option<String> {
    (s.len() == 40 && s.bytes().all(|b| b.is_ascii_hexdigit())).then(|| s.to_ascii_lowercase())
}

/// A ref name as GitHub reports it: non-empty, no control characters or whitespace, bounded.
fn ref_field(v: Option<&Value>) -> Result<String, GhError> {
    v.and_then(Value::as_str)
        .filter(|s| {
            !s.is_empty()
                && s.chars().count() <= MAX_REF_CHARS
                && !s.chars().any(|c| c.is_control() || c.is_whitespace())
        })
        .map(str::to_string)
        .ok_or(GhError::BadResponse)
}

/// A pull request object of the REST API.
fn parse_pr(v: &Value) -> Result<PrRef, GhError> {
    let number = v
        .get("number")
        .and_then(Value::as_u64)
        .filter(|n| *n >= 1)
        .ok_or(GhError::BadResponse)?;
    let url = v
        .get("html_url")
        .and_then(Value::as_str)
        .filter(|u| is_github_url(u))
        .ok_or(GhError::BadResponse)?;
    let merged = v.get("merged_at").is_some_and(|m| !m.is_null());
    let draft = v.get("draft").and_then(Value::as_bool).unwrap_or(false);
    let state = match v.get("state").and_then(Value::as_str) {
        _ if merged => PrState::Merged,
        Some("closed") => PrState::Closed,
        Some("open") if draft => PrState::Draft,
        Some("open") => PrState::Open,
        _ => return Err(GhError::BadResponse),
    };
    let head = v.get("head");
    let head_sha = head
        .and_then(|h| h.get("sha"))
        .and_then(Value::as_str)
        .and_then(normalize_sha)
        .ok_or(GhError::BadResponse)?;
    let author = v
        .get("user")
        .and_then(|u| u.get("login"))
        .and_then(Value::as_str)
        .map(|s| single_line(s, MAX_NAME_CHARS))
        .unwrap_or_default();
    Ok(PrRef {
        number,
        url: url.to_string(),
        state,
        head_sha,
        head_ref: ref_field(head.and_then(|h| h.get("ref")))?,
        base_ref: ref_field(v.get("base").and_then(|b| b.get("ref")))?,
        author,
    })
}

/// `gh pr checks --json name,state,bucket,link,workflow` output.
fn parse_checks(stdout: &[u8]) -> Result<Vec<CiCheck>, GhError> {
    let body = parse_json(stdout)?;
    let rows = body.as_array().ok_or(GhError::BadResponse)?;
    rows.iter()
        .map(|row| {
            let name = row
                .get("name")
                .and_then(Value::as_str)
                .ok_or(GhError::BadResponse)?;
            let bucket = match row.get("bucket").and_then(Value::as_str) {
                Some("pass") => CiBucket::Pass,
                Some("fail") => CiBucket::Fail,
                Some("skipping") => CiBucket::Skipping,
                Some("cancel") => CiBucket::Cancel,
                // PRL-6: `pending` and every unknown or missing bucket.
                _ => CiBucket::Pending,
            };
            let workflow = row
                .get("workflow")
                .and_then(Value::as_str)
                .map(|w| single_line(w, MAX_NAME_CHARS))
                .filter(|w| !w.is_empty());
            let link = row
                .get("link")
                .and_then(Value::as_str)
                .filter(|l| is_url_with_prefix(l, "https://"))
                .map(str::to_string);
            Ok(CiCheck {
                name: single_line(name, MAX_NAME_CHARS),
                workflow,
                bucket,
                link,
            })
        })
        .collect()
}

/// Any fail/cancel: failure; else any pending: pending; else any pass: success; else (empty or
/// only skipping) no checks.
fn verdict(checks: &[CiCheck]) -> CiVerdict {
    let any = |b: &[CiBucket]| checks.iter().any(|c| b.contains(&c.bucket));
    if any(&[CiBucket::Fail, CiBucket::Cancel]) {
        CiVerdict::Failure
    } else if any(&[CiBucket::Pending]) {
        CiVerdict::Pending
    } else if any(&[CiBucket::Pass]) {
        CiVerdict::Success
    } else {
        CiVerdict::NoChecks
    }
}
