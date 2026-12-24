//! The closed set of `gh` argument shapes (ADR-0002 PRL-10). [`GhRequest::argv`] is the only
//! place an argument vector for `gh` is built; every field is validated and becomes exactly one
//! argv element (no string is ever split).
//!
//! Deviation from the P7-3 packet (ADR-0002 PRL-10 wins, CONVENTIONS section 0 rule 4):
//! `gh pr` commands get `--repo github.com/<owner>/<name>` instead of `--repo <owner>/<name>`.
//! Without the host, gh picks its default host, which is not `github.com` when the user is
//! logged in only to another host; the API shape pins the host with `--hostname` already.

use std::path::PathBuf;

use super::{GhError, GitHubRepo};

const HOST: &str = "github.com";
const ACCEPT: &str = "Accept: application/vnd.github+json";
const CHECKS_FIELDS: &str = "name,state,bucket,link,workflow";
const RELEASE_FIELDS: &str = "tagName,isDraft,isPrerelease,createdAt";
const MAX_BRANCH: usize = 200;
const MAX_TITLE_CHARS: usize = 256;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GhRequest {
    /// `gh api --method GET --hostname github.com -H "Accept: application/vnd.github+json"
    /// repos/{o}/{r}/{tail}` (`repos/{o}/{r}` for [`ApiPath::Repo`]).
    ApiGet { repo: GitHubRepo, tail: ApiPath },
    /// `gh pr checks <n> --repo github.com/o/r --json name,state,bucket,link,workflow`
    PrChecks { repo: GitHubRepo, number: u64 },
    /// `gh pr create --repo github.com/o/r --head <branch> --base <base> --title <t>
    /// --body-file <path> [--draft]`. The only write shape; used only by P7-2b.
    PrCreate {
        repo: GitHubRepo,
        head: String,
        base: String,
        title: String,
        body_file: PathBuf,
        draft: bool,
    },
    /// `gh release list --repo github.com/o/r --limit 30 --json tagName,isDraft,isPrerelease,createdAt`
    /// (P9-4, read-only).
    ReleaseList { repo: GitHubRepo },
    /// `gh release download <tag> --repo github.com/o/r --pattern <installer> --pattern <sums>
    /// --dir <dir>` (P9-4). `tag` must be an alpha release tag; the two patterns are fixed.
    ReleaseDownload {
        repo: GitHubRepo,
        tag: String,
        dir: PathBuf,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApiPath {
    /// `` (the repository itself)
    Repo,
    /// `issues?state=open&per_page=100&page=N`, N >= 1
    OpenIssues { page: u32 },
    /// `pulls?state=all&head={o}:{branch}&per_page=10`
    PullsByHead { head_branch: String },
    /// `pulls/{n}`, n >= 1
    Pull { number: u64 },
}

/// `^[A-Za-z0-9._/-]{1,200}$`, not starting with `-`. Every character is also safe inside a
/// URL query value, so no encoding is needed.
pub(crate) fn valid_branch(s: &str) -> bool {
    (1..=MAX_BRANCH).contains(&s.len())
        && !s.starts_with('-')
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'/' | b'-'))
}

/// The Unicode `Bidi_Control` characters: they reorder the text around them, so a title could read
/// differently on the approval card than on GitHub.
fn is_bidi_control(c: char) -> bool {
    matches!(
        c,
        '\u{061C}' | '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}'
    )
}

/// 1..=256 characters, no control characters (NUL, CR, LF, ...) and no [`is_bidi_control`] ones.
fn valid_title(s: &str) -> bool {
    (1..=MAX_TITLE_CHARS).contains(&s.chars().count())
        && !s.chars().any(|c| c.is_control() || is_bidi_control(c))
}

fn checked_repo(repo: &GitHubRepo) -> Result<&GitHubRepo, GhError> {
    if repo.is_valid() {
        Ok(repo)
    } else {
        Err(GhError::BadArgument)
    }
}

fn checked_number(n: u64) -> Result<u64, GhError> {
    if n >= 1 {
        Ok(n)
    } else {
        Err(GhError::BadArgument)
    }
}

impl ApiPath {
    fn render(&self, repo: &GitHubRepo) -> Result<String, GhError> {
        let (o, r) = (&repo.owner, &repo.name);
        Ok(match self {
            Self::Repo => format!("repos/{o}/{r}"),
            Self::OpenIssues { page } => {
                if *page == 0 {
                    return Err(GhError::BadArgument);
                }
                format!("repos/{o}/{r}/issues?state=open&per_page=100&page={page}")
            }
            Self::PullsByHead { head_branch } => {
                if !valid_branch(head_branch) {
                    return Err(GhError::BadArgument);
                }
                format!("repos/{o}/{r}/pulls?state=all&head={o}:{head_branch}&per_page=10")
            }
            Self::Pull { number } => format!("repos/{o}/{r}/pulls/{}", checked_number(*number)?),
        })
    }
}

impl GhRequest {
    /// The argument vector, or [`GhError::BadArgument`] when a field is invalid.
    pub fn argv(&self) -> Result<Vec<String>, GhError> {
        let argv: Vec<String> = match self {
            Self::ApiGet { repo, tail } => {
                let path = tail.render(checked_repo(repo)?)?;
                vec![
                    "api".into(),
                    "--method".into(),
                    "GET".into(),
                    "--hostname".into(),
                    HOST.into(),
                    "-H".into(),
                    ACCEPT.into(),
                    path,
                ]
            }
            Self::PrChecks { repo, number } => {
                let repo = checked_repo(repo)?;
                vec![
                    "pr".into(),
                    "checks".into(),
                    checked_number(*number)?.to_string(),
                    "--repo".into(),
                    format!("{HOST}/{}", repo.slug()),
                    "--json".into(),
                    CHECKS_FIELDS.into(),
                ]
            }
            Self::PrCreate {
                repo,
                head,
                base,
                title,
                body_file,
                draft,
            } => {
                let repo = checked_repo(repo)?;
                if !valid_branch(head) || !valid_branch(base) || !valid_title(title) {
                    return Err(GhError::BadArgument);
                }
                let body = body_file
                    .to_str()
                    .filter(|b| body_file.is_absolute() && !b.contains('\0'))
                    .ok_or(GhError::BadArgument)?;
                let mut v: Vec<String> = vec![
                    "pr".into(),
                    "create".into(),
                    "--repo".into(),
                    format!("{HOST}/{}", repo.slug()),
                    "--head".into(),
                    head.clone(),
                    "--base".into(),
                    base.clone(),
                    "--title".into(),
                    title.clone(),
                    "--body-file".into(),
                    body.to_string(),
                ];
                if *draft {
                    v.push("--draft".into());
                }
                v
            }
            Self::ReleaseList { repo } => {
                let repo = checked_repo(repo)?;
                vec![
                    "release".into(),
                    "list".into(),
                    "--repo".into(),
                    format!("{HOST}/{}", repo.slug()),
                    "--limit".into(),
                    crate::update::RELEASE_LIST_LIMIT.to_string(),
                    "--json".into(),
                    RELEASE_FIELDS.into(),
                ]
            }
            Self::ReleaseDownload { repo, tag, dir } => {
                let repo = checked_repo(repo)?;
                if crate::update::release_tag_version(tag).is_none() {
                    return Err(GhError::BadArgument);
                }
                let dir = dir
                    .to_str()
                    .filter(|d| dir.is_absolute() && !d.contains('\0'))
                    .ok_or(GhError::BadArgument)?;
                vec![
                    "release".into(),
                    "download".into(),
                    tag.clone(),
                    "--repo".into(),
                    format!("{HOST}/{}", repo.slug()),
                    "--pattern".into(),
                    crate::update::INSTALLER_PATTERN.into(),
                    "--pattern".into(),
                    crate::update::SUMS_NAME.into(),
                    "--dir".into(),
                    dir.to_string(),
                ]
            }
        };
        Ok(argv)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn repo() -> GitHubRepo {
        GitHubRepo {
            owner: "acme".into(),
            name: "widget".into(),
        }
    }

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    fn api(tail: ApiPath) -> Result<Vec<String>, GhError> {
        GhRequest::ApiGet { repo: repo(), tail }.argv()
    }

    fn api_argv(path: &str) -> Vec<String> {
        s(&[
            "api",
            "--method",
            "GET",
            "--hostname",
            "github.com",
            "-H",
            "Accept: application/vnd.github+json",
            path,
        ])
    }

    fn body_file() -> PathBuf {
        if cfg!(windows) {
            PathBuf::from(r"C:\tmp\agent dock\body.md")
        } else {
            PathBuf::from("/tmp/agent dock/body.md")
        }
    }

    fn create(head: &str, base: &str, title: &str, body_file: PathBuf) -> GhRequest {
        GhRequest::PrCreate {
            repo: repo(),
            head: head.into(),
            base: base.into(),
            title: title.into(),
            body_file,
            draft: false,
        }
    }

    #[test]
    fn argv_shapes_exact() {
        assert_eq!(
            api(ApiPath::Pull { number: 7 }).unwrap(),
            api_argv("repos/acme/widget/pulls/7")
        );
        assert_eq!(
            GhRequest::PrChecks {
                repo: repo(),
                number: 7
            }
            .argv()
            .unwrap(),
            s(&[
                "pr",
                "checks",
                "7",
                "--repo",
                "github.com/acme/widget",
                "--json",
                "name,state,bucket,link,workflow",
            ])
        );
        let body = body_file();
        let body_str = body.to_str().unwrap();
        let mut req = create("agentdock/task-1", "main", "Fix: a title", body.clone());
        assert_eq!(
            req.argv().unwrap(),
            s(&[
                "pr",
                "create",
                "--repo",
                "github.com/acme/widget",
                "--head",
                "agentdock/task-1",
                "--base",
                "main",
                "--title",
                "Fix: a title",
                "--body-file",
                body_str,
            ])
        );
        if let GhRequest::PrCreate { draft, .. } = &mut req {
            *draft = true;
        }
        assert_eq!(req.argv().unwrap().last().unwrap(), "--draft");
    }

    #[test]
    fn argv_rejects_option_injection() {
        let body = body_file();
        for (head, base, title, body_file) in [
            ("--repo=evil/x", "main", "t", body.clone()),
            ("-x", "main", "t", body.clone()),
            ("ok", "-x", "t", body.clone()),
            ("a b", "main", "t", body.clone()),
            ("a\nb", "main", "t", body.clone()),
            ("ok", "main", "line\nbreak", body.clone()),
            ("ok", "main", "nul\0", body.clone()),
            ("ok", "main", "tab\there", body.clone()),
            ("ok", "main", "esc\x1b[31m", body.clone()),
            ("ok", "main", "cr\rhere", body.clone()),
            ("ok", "main", "", body.clone()),
            ("ok", "main", &"t".repeat(257), body.clone()),
            ("ok", "main", "t", PathBuf::from("relative/body.md")),
        ] {
            assert_eq!(
                create(head, base, title, body_file).argv(),
                Err(GhError::BadArgument),
                "{head:?} {base:?} {title:?}"
            );
        }
        // Every `Bidi_Control` character, and none of their neighbours.
        for (range, ok) in [
            ('\u{061C}'..='\u{061C}', false),
            ('\u{200E}'..='\u{200F}', false),
            ('\u{202A}'..='\u{202E}', false),
            ('\u{2066}'..='\u{2069}', false),
            ('\u{061B}'..='\u{061B}', true),
            ('\u{200D}'..='\u{200D}', true),
            ('\u{2010}'..='\u{2027}', true),
            ('\u{2065}'..='\u{2065}', true),
        ] {
            for c in range {
                let argv = create("ok", "main", &format!("a{c}b"), body.clone()).argv();
                assert_eq!(argv.is_ok(), ok, "{c:?}");
            }
        }
        assert_eq!(
            create(&"a".repeat(201), "main", "t", body.clone()).argv(),
            Err(GhError::BadArgument)
        );
        assert!(create(&"a".repeat(200), "main", &"t".repeat(256), body)
            .argv()
            .is_ok());
        assert_eq!(
            GhRequest::PrChecks {
                repo: repo(),
                number: 0
            }
            .argv(),
            Err(GhError::BadArgument)
        );
        assert_eq!(api(ApiPath::Pull { number: 0 }), Err(GhError::BadArgument));
        assert_eq!(
            api(ApiPath::OpenIssues { page: 0 }),
            Err(GhError::BadArgument)
        );
        assert_eq!(
            api(ApiPath::PullsByHead {
                head_branch: "--method=POST".into()
            }),
            Err(GhError::BadArgument)
        );
        assert_eq!(
            api(ApiPath::PullsByHead {
                head_branch: "a&state=x".into()
            }),
            Err(GhError::BadArgument)
        );
        // Fields of the public struct are validated again when the argv is built. (A leading
        // `-` is allowed by the packet's rule and harmless: the repository is never an argv
        // element of its own, it follows `github.com/` or `repos/`.)
        for (owner, name) in [
            ("o", ".."),
            (".", "r"),
            ("o/x", "r"),
            ("", "r"),
            ("o", "r?x"),
            ("o", "r x"),
        ] {
            let bad = GitHubRepo {
                owner: owner.into(),
                name: name.into(),
            };
            assert_eq!(
                GhRequest::PrChecks {
                    repo: bad,
                    number: 1
                }
                .argv(),
                Err(GhError::BadArgument),
                "{owner}/{name}"
            );
        }
    }

    #[test]
    fn api_paths_fixed() {
        assert_eq!(api(ApiPath::Repo).unwrap(), api_argv("repos/acme/widget"));
        assert_eq!(
            api(ApiPath::OpenIssues { page: 3 }).unwrap(),
            api_argv("repos/acme/widget/issues?state=open&per_page=100&page=3")
        );
        assert_eq!(
            api(ApiPath::PullsByHead {
                head_branch: "agentdock/task-1".into()
            })
            .unwrap(),
            api_argv("repos/acme/widget/pulls?state=all&head=acme:agentdock/task-1&per_page=10")
        );
        assert_eq!(
            api(ApiPath::Pull { number: 42 }).unwrap(),
            api_argv("repos/acme/widget/pulls/42")
        );
        // Every API request is a GET, and nothing else can carry a method or a body.
        for tail in [
            ApiPath::Repo,
            ApiPath::OpenIssues { page: 1 },
            ApiPath::PullsByHead {
                head_branch: "x".into(),
            },
            ApiPath::Pull { number: 1 },
        ] {
            let argv = api(tail).unwrap();
            assert_eq!(argv[1..3], s(&["--method", "GET"]));
            for a in &argv {
                assert!(![
                    "-X",
                    "-f",
                    "-F",
                    "--field",
                    "--raw-field",
                    "--input",
                    "POST"
                ]
                .contains(&a.as_str()));
            }
        }
    }

    #[test]
    fn release_shapes_pin_repository_and_fixed_patterns() {
        assert_eq!(
            GhRequest::ReleaseList { repo: repo() }.argv().unwrap(),
            s(&[
                "release",
                "list",
                "--repo",
                "github.com/acme/widget",
                "--limit",
                "30",
                "--json",
                "tagName,isDraft,isPrerelease,createdAt"
            ])
        );
        let dir = std::env::temp_dir();
        let download = |tag: &str| {
            GhRequest::ReleaseDownload {
                repo: repo(),
                tag: tag.to_string(),
                dir: dir.clone(),
            }
            .argv()
        };
        let argv = download("v0.1.0-alpha.1").unwrap();
        assert_eq!(
            argv[..9],
            s(&[
                "release",
                "download",
                "v0.1.0-alpha.1",
                "--repo",
                "github.com/acme/widget",
                "--pattern",
                "AgentDock_*_x64-setup.exe",
                "--pattern",
                "SHA256SUMS.txt"
            ])[..]
        );
        assert_eq!(argv[9], "--dir");
        for bad in ["", "v0.1.0", "--clobber", "v0.1.0-alpha.1 x", "latest"] {
            assert_eq!(download(bad), Err(GhError::BadArgument), "{bad:?}");
        }
        let relative = GhRequest::ReleaseDownload {
            repo: repo(),
            tag: "v0.1.0-alpha.1".into(),
            dir: "rel".into(),
        };
        assert_eq!(relative.argv(), Err(GhError::BadArgument));
    }
}
