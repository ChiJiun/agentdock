//! Git CLI wrapper (P5-1, issue #9). Every `git` command AgentDock itself runs goes through
//! [`Git`].
//!
//! # What is guaranteed
//!
//! * The executable is resolved once ([`Git::discover`]) to an absolute path; a relative PATH
//!   entry is never used, so a repository's own `git.exe` is never started (Windows searches the
//!   current directory first).
//! * No shell: the command is the absolute path plus an argument vector. Leading (global)
//!   options in `args` are limited to [`SAFE_GLOBAL_FLAGS`], so a caller cannot override
//!   [`safe_config`] with `-c`, `--git-dir`, `--exec-path` and the like.
//! * The child starts from an empty environment: [`agentdock_process::env::ENV_ALLOWLIST`] plus
//!   `XDG_CONFIG_HOME`, `GIT_TERMINAL_PROMPT=0`, `GCM_INTERACTIVE=never`, `GIT_EDITOR=false` and
//!   `GIT_SEQUENCE_EDITOR=false`. Inherited `GIT_DIR`, `GIT_WORK_TREE`, `GIT_INDEX_FILE` and every
//!   other `GIT_*` name are never passed.
//! * Every call is prefixed with [`safe_config`] (`-c` pairs; command-line config beats every
//!   config file): `core.fsmonitor` off, `core.hooksPath` at an empty directory, no `ext::`
//!   transport, no signature checks in `log`, no submodule recursion. `core.sshCommand` is
//!   deliberately not overridden. Every call also gets `--no-pager` and `GIT_PAGER=cat`.
//! * **Trust boundary for configuration (allowlist)**: the user's global and system git config
//!   is trusted (identity, credential helper, git-lfs filters installed with `git lfs install`).
//!   The repository's own config (scope `local`, `worktree`, anything included from it) is
//!   **not**: the agent can edit it. Before every command a preflight
//!   (`git config --list --show-origin --show-scope`, with the same safe config, timeout and
//!   caps) lists the entries of the untrusted scopes, and the command is refused with
//!   [`GitError::UntrustedRepoConfig`] (key and file, never the value) unless **every** key is on
//!   [`ALLOWED_REPO_KEYS`]. An allowlist instead of a blocklist because three review rounds each
//!   found another key that makes git run a program (filters, `gpg.program`, nested repos,
//!   `lfs.extension.*.clean` read by a globally installed git-lfs, ...). The price: an unusual
//!   but harmless key in a user's repository is refused too; the message says which key and file.
//!   [`BLOCKED_REPO_KEYS`] only labels a refusal "can run a program". Consequence: filters
//!   installed with `git lfs install --local` are refused; install git-lfs globally.
//!   `core.hooksPath`, `core.fsmonitor` and the pager keys are allowed because `safe_config` /
//!   `--no-pager` neutralize them (husky writes `core.hooksPath` into the local config).
//!   `core.worktree` is allowed only when it resolves to the repository's own work tree (git
//!   writes it into `.git/modules/<name>/config` for every submodule).
//! * **Nested repositories and submodules**: a populated gitlink (index mode 160000, found with
//!   `git ls-files --stage`, recursively, at most 32 in total and depth 4, otherwise
//!   [`GitError::SubmoduleLimit`]) has its own config, which `git status` consults (clean filters
//!   run there). The preflight applies the same allowlist to each of them and reports a hit with
//!   the submodule path.
//! * The whole process tree is supervised (Windows Job Object, Unix process group). A timeout or
//!   an exceeded output cap kills the tree, not only the launcher (`Git\cmd\git.exe` starts
//!   `mingw64\bin\git.exe`, which starts `sh`, editors, `git-daemon`, ...). Dropping the future
//!   (caller cancelled) kills the tree too.
//! * Time: the preflight (all its git runs together) gets `min(timeout, 30 s)`, the command gets
//!   `timeout`; one call can take up to the caller's timeout plus 30 s. Cost: at least two git
//!   processes per call (config listing and gitlink listing), more with submodules.
//! * stdout and stderr are drained concurrently with caps; stderr is lossy-decoded, redacted
//!   (P2-7), whitespace-collapsed and cut to 240 characters before it reaches [`GitOutput`] or
//!   [`GitError`].
//!
//! # Residual risk (defense in depth, not a proof)
//!
//! * [`ALLOWED_REPO_KEYS`] is an allowlist, but an allowed key can still be wrong if git adds
//!   behavior to it; `.gitattributes` / `.gitmodules` themselves are not inspected. A global
//!   filter (git-lfs) reads its own repo-level keys: those are refused (`lfs.*`), but another
//!   global tool with repo-level keys would need the same treatment.
//! * `extensions.partialclone` is allowed; `GIT_NO_LAZY_FETCH=1` is set, which only exists in git
//!   2.44+ (older git can fetch missing objects on demand from the configured promisor remote).
//! * Allowed `remote.<n>.url` / `branch.*` keys choose where fetch/push go; the network boundary
//!   belongs to P7-2.
//! * A timeout or cap kills the whole tree and can leave `.git/index.lock` behind; the caller
//!   deals with it. On Unix the final `start_kill` after a normal exit signals the whole process
//!   group, which can include a daemon git started (for example a credential cache); P7-2 must
//!   handle that before it relies on one.
//! * The preflight and the real command are separate git runs (TOCTOU). A config edited in
//!   between is **not prevented**: keys that `safe_config` does not override (`filter.*.clean`,
//!   `gpg.program`, `diff.*.textconv`, ...) can run in that window. The wrapper snapshots the
//!   repository config files at preflight and compares them after the run; a change that
//!   introduces a refused key is reported as [`GitError::ConfigChangedDuringRun`]. That is
//!   detection after the fact only, and it cannot be closed with the git CLI (no way to hand git
//!   a verified config). The snapshot is taken before the git process of each directory starts
//!   and also covers files that do not exist yet (`config.worktree`, linked-worktree and
//!   submodule configs). A program that ran in the window can restore the file afterwards, so
//!   silence proves nothing. It needs an agent that writes the config in a tight loop around the
//!   call; alpha agents run with the user's own privileges anyway. The owner signs this off.
//! * Repository discovery by git itself (the `git config --list` of the preflight) may read a
//!   UNC `core.worktree` or include before the values can be checked, which would leak NTLM
//!   credentials on Windows. Rust checks the `.git` gitfile, `commondir` and `alternates` first
//!   and refuses UNC / foreign absolute paths without starting git; the remaining window (config
//!   values read during discovery) cannot be closed with the git CLI. Owner sign-off.
//! * Signing settings (`commit.gpgsign`, `tag.gpgsign`, `gpg.format`, `user.signingkey`) are not
//!   accepted from the repository at all; they are trusted from the global / system config only.
//! * Every allowed key declares a value type (bool, int, enum, simple name, remote URL, ...); a
//!   value of another type is refused. `core.hooksPath` and `core.pager` are not accepted (their
//!   value is an arbitrary path or command): a repository that sets them, such as one using
//!   husky, is refused with the key named.
//! * `http://` remotes are refused on purpose (cleartext); so are reference clones whose
//!   `objects/info/alternates` point outside the repository.
//! * Known false refusal: a linked worktree of a submodule (its `core.worktree` points outside
//!   the directory AgentDock was given) is refused.
//! * A repo-level `include.path` is refused (not on the allowlist) and includes are not followed
//!   by the preflight (`--no-includes`); the global config's includes are trusted.
//! * Trust in the user's global config is by scope, not by file location: if it `include`s a file
//!   inside a workspace the agent can write, that file is trusted as `global`.
//! * Unix: a descendant that leaves the process group (`setsid`) is not reached by the kill.
//!   On Windows a Job Object has no such escape.
//! * A preflight that cannot be completed (non-zero exit, timeout, cap) fails closed.
//! * Subcommand-level options (`--upload-pack=...`, `--config=...`) are not validated here;
//!   callers pass ref names through [`check_ref_arg`].

use std::any::Any;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use agentdock_core::redact::Redactor;
use agentdock_policy::path_scope::ScopedPath;
use process_wrap::tokio::{ChildWrapper, CommandWrap, KillOnDrop};
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::Command;

/// Minimum Git: `git worktree list --porcelain -z` needs 2.36.
pub const MIN_GIT: (u32, u32) = (2, 36);
pub const TIMEOUT_DEFAULT: Duration = Duration::from_secs(30);
pub const TIMEOUT_CHECKOUT: Duration = Duration::from_secs(120);
pub const MAX_STDOUT: usize = 1_000_000;
pub const MAX_STDERR: usize = 64 * 1024;
/// Characters of (redacted) stderr kept in a [`GitOutput`] and in [`GitError::Failed`].
const STDERR_CHARS: usize = 240;
/// How long to wait for the killed direct child to be reaped.
const REAP_GRACE: Duration = Duration::from_secs(5);

/// Extra host variables git may need beyond `ENV_ALLOWLIST` (`ProgramData` is already there).
const EXTRA_ENV: &[&str] = &["XDG_CONFIG_HOME"];

/// Options allowed before the subcommand. Anything else that starts with `-` there (`-c`,
/// `--config-env`, `--exec-path`, `--git-dir`, `--work-tree`, `--namespace`, `--super-prefix`,
/// `-C`, `--bare`, `--attr-source`, ...) changes how git itself is configured or which
/// repository it works on, and is refused. None of these takes a value.
pub const SAFE_GLOBAL_FLAGS: &[&str] = &[
    "--no-optional-locks",
    "--no-pager",
    "--literal-pathspecs",
    "--glob-pathspecs",
    "--noglob-pathspecs",
    "--icase-pathspecs",
    "--no-replace-objects",
    "--no-lazy-fetch",
];

/// Always prepended as `-c key=value` pairs, before the subcommand.
pub fn safe_config(empty_hooks_dir: &Path) -> Vec<String> {
    let hooks = empty_hooks_dir.to_string_lossy().replace('\\', "/");
    let mut out = Vec::new();
    for pair in [
        // The repo config can name any program to run during `git status`.
        "core.fsmonitor=false".to_string(),
        // The agent can write `.git/hooks/*`; AgentDock's commits must not run them.
        format!("core.hooksPath={hooks}"),
        // `ext::` runs arbitrary commands.
        "protocol.ext.allow=never".to_string(),
        // A local-path remote makes `push` / `fetch` run the *other* repository's hooks (git drops
        // the command-line config for the local transport). No local transport at all.
        "protocol.file.allow=never".to_string(),
        // No password dialog, no GCM prompt.
        "core.askPass=".to_string(),
        "credential.interactive=never".to_string(),
        // `log` would run `gpg.program` on a forged `gpgsig` header.
        "log.showSignature=false".to_string(),
        // `commit` / `fetch` would start `gc --auto` / `maintenance run --auto` (and their hooks).
        "gc.auto=0".to_string(),
        "maintenance.auto=false".to_string(),
        // A submodule's own config (filters, ...) must not be pulled in by recursion.
        "submodule.recurse=false".to_string(),
        "fetch.recurseSubmodules=false".to_string(),
    ] {
        out.push("-c".to_string());
        out.push(pair);
    }
    out
}

/// How the subsection of a config key (`section.subsection.variable`) must look to match.
#[derive(Clone, Copy)]
enum Sub {
    /// `section.variable`
    None,
    /// `section.<anything>.variable`
    Some,
    /// Either of the two.
    Any,
}

/// Repo-level config keys known to make git (or a program git starts) run a program or move the
/// work tree `(section, subsection, variable)`, all compared case-insensitively; variable `*` is
/// any. **This list no longer decides anything**: what is let through is decided by
/// [`ALLOWED_REPO_KEYS`] alone. It only classifies a refusal ("runs a program" instead of "not on
/// the allowlist") for the error message.
const BLOCKED_REPO_KEYS: &[(&str, Sub, &str)] = &[
    // Content filters (`.gitattributes`): status, add, diff, checkout, worktree add.
    ("filter", Sub::Some, "clean"),
    ("filter", Sub::Some, "smudge"),
    ("filter", Sub::Some, "process"),
    // git-lfs reads these from the repo config even when its filter itself is installed globally.
    ("lfs", Sub::Some, "clean"),
    ("lfs", Sub::Some, "smudge"),
    ("lfs", Sub::Some, "path"),
    ("lfs", Sub::Some, "args"),
    ("lfs", Sub::None, "standalonetransferagent"),
    // Signing programs (commit.gpgsign, log.showSignature, tag -s ...).
    ("gpg", Sub::Any, "program"),
    ("gpg", Sub::Some, "defaultkeycommand"),
    // Editors and hooks.
    ("core", Sub::None, "editor"),
    ("core", Sub::None, "hookspath"),
    ("core", Sub::None, "pager"),
    ("sequence", Sub::None, "editor"),
    ("hook", Sub::Any, "*"),
    ("trailer", Sub::Some, "cmd"),
    ("trailer", Sub::Some, "command"),
    ("interactive", Sub::None, "difffilter"),
    // `commit` can trigger `gc --auto`, which runs this hook (also neutralized by `gc.auto=0`).
    ("gc", Sub::None, "recentobjectshook"),
    // Moves the work tree (allowed only for a submodule's own worktree path, see below).
    ("core", Sub::None, "worktree"),
    ("core", Sub::None, "alternaterefscommand"),
    // Diff / merge drivers and tools.
    ("diff", Sub::None, "external"),
    ("diff", Sub::Some, "command"),
    ("diff", Sub::Some, "textconv"),
    ("merge", Sub::Some, "driver"),
    ("difftool", Sub::Some, "cmd"),
    ("difftool", Sub::Some, "path"),
    ("mergetool", Sub::Some, "cmd"),
    ("mergetool", Sub::Some, "path"),
    // Network helpers.
    ("credential", Sub::Any, "helper"),
    ("core", Sub::None, "sshcommand"),
    ("core", Sub::None, "gitproxy"),
    ("remote", Sub::Some, "uploadpack"),
    ("remote", Sub::Some, "receivepack"),
    ("remote", Sub::Some, "vcs"),
    // Includes may pull in any file, also from outside the repository.
    ("include", Sub::None, "path"),
    ("includeif", Sub::Some, "path"),
];

/// The type a repo-level config value must have. A key is allowed only together with the type
/// of its value: a value that can be an arbitrary **name, path, URL or command** is where the
/// reviews of rounds 4 and 5 kept finding ways to make git start a program (`rvhelper::x` as a
/// `branch.<n>.remote`) or to touch a network share (`\\host\share`). Keys whose value may be any
/// path or command are therefore not on the list at all.
#[derive(Clone, Copy)]
enum V {
    /// `true`/`false`/`yes`/`no`/`on`/`off`/digits, or no value at all (= true).
    Bool,
    /// `[+-]digits[kKmMgG]`.
    Int,
    /// One of the listed words (case-insensitive).
    Enum(&'static [&'static str]),
    /// A simple name: `[A-Za-z0-9][A-Za-z0-9._-]*`, no `:`, `/`, `\`.
    Name,
    /// A ref or refspec: `[A-Za-z0-9/._+@*:^!=#-]`, not starting with `/` or `-`, no `//`, `::`.
    Ref,
    /// Free text without control characters (user name, e-mail, description), not UNC-like.
    Text,
    /// A color / attribute list (`green bold`).
    Color,
    /// A single character or `auto` (`core.commentChar`).
    Char,
    /// A remote URL accepted by [`url_is_remote`].
    Url,
    /// Any of the listed types.
    Any(&'static [V]),
}

impl V {
    fn mentions_url(self) -> bool {
        match self {
            V::Url => true,
            V::Any(vs) => vs.iter().any(|v| v.mentions_url()),
            _ => false,
        }
    }
}

const BOOL: V = V::Bool;
const BOOL_OR_REBASE: V = V::Any(&[V::Bool, V::Enum(&["merges", "interactive", "i", "m"])]);

fn is_int(s: &str) -> bool {
    let t = s.strip_prefix(['+', '-']).unwrap_or(s);
    let t = t.strip_suffix(['k', 'K', 'm', 'M', 'g', 'G']).unwrap_or(t);
    !t.is_empty() && t.len() <= 20 && t.chars().all(|c| c.is_ascii_digit())
}

fn is_name(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 128
        && s.chars().next().is_some_and(|c| c.is_ascii_alphanumeric())
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

fn is_ref(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 512
        && !s.starts_with(['/', '-'])
        && !s.contains("//")
        && !s.contains("::")
        && s.chars().all(|c| {
            c.is_ascii_alphanumeric()
                || matches!(
                    c,
                    '/' | '.' | '_' | '+' | '@' | '*' | ':' | '^' | '!' | '=' | '#' | '-'
                )
        })
}

fn is_text(s: &str) -> bool {
    !s.is_empty()
        && s.chars().count() <= 256
        && !s.chars().any(|c| c.is_control())
        && !is_unc_like(s)
}

fn is_color(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 128
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, ' ' | '#' | '-' | '_' | ','))
}

fn value_ok(v: V, val: Option<&str>) -> bool {
    match v {
        V::Any(vs) => vs.iter().any(|x| value_ok(*x, val)),
        V::Bool => match val {
            None => true,
            Some(s) => {
                matches!(
                    s.to_ascii_lowercase().as_str(),
                    "" | "true" | "false" | "yes" | "no" | "on" | "off"
                ) || (!s.is_empty() && s.len() <= 9 && s.chars().all(|c| c.is_ascii_digit()))
            }
        },
        _ => {
            let Some(s) = val else { return false };
            match v {
                V::Int => is_int(s),
                V::Enum(list) => list.iter().any(|e| e.eq_ignore_ascii_case(s)),
                V::Name => is_name(s),
                V::Ref => is_ref(s),
                V::Text => is_text(s),
                V::Color => is_color(s),
                V::Char => {
                    s == "auto"
                        || (s.chars().count() == 1
                            && !s.chars().any(|c| c.is_control() || c.is_whitespace()))
                }
                V::Url => url_is_remote(s),
                V::Bool | V::Any(_) => false,
            }
        }
    }
}

/// `(section, subsection kind, [(variable, value type)])`.
type AllowedSection = (&'static str, Sub, &'static [(&'static str, V)]);

/// The **only** repo-level (untrusted scope) keys AgentDock lets through
/// `(section, subsection, [(variable, value type)])`, compared case-insensitively (variable names
/// in lower case; subsection: any); variable `*` is any. A key is here only when neither git nor
/// a program git starts for the commands AgentDock runs executes a command because of it, it does
/// not change the trust or network boundary, **and its value has one of the types of [`V`]**. A
/// value of another type is refused like an unknown key. When unsure, a key is **not** here: it
/// makes the call fail with [`GitError::UntrustedRepoConfig`] (which names the key and the file),
/// so an unusual but harmless setting can be refused by mistake. Deliberately absent (their value
/// can be an arbitrary path, command or URL): `alias.*`, `filter.*`, `lfs.*` except the two below,
/// `credential.*`, `url.*`, `submodule.<n>.update`, `core.editor`, `core.sshCommand`,
/// `core.hooksPath`, `core.pager`, `guitool.*`, `include*`, every `*.program`, `*.command`,
/// `*.cmd`, `*.path` of a tool, and `http.*` except `http.postBuffer`.
///
/// Notes on entries that look risky:
/// * `core.fsmonitor` (bool only; a hook path is refused), `pager.<cmd>` (bool only): also
///   neutralized by `safe_config` / `--no-pager`. `core.hooksPath` is **not** accepted any more
///   (husky and similar tools write it): the value is an arbitrary path; the hooks directory is
///   forced by `safe_config`, but the key itself is refused. Move it to the global config.
/// * `extensions.partialclone`, `remote.<n>.promisor`: a partial clone can fetch missing objects
///   on demand. `GIT_NO_LAZY_FETCH=1` is set on every call (git 2.44+; older git has no such
///   switch, a documented residual risk). The remote it names must be a simple name.
/// * `remote.<n>.url|pushurl`, `submodule.<n>.url`: a URL ([`url_is_remote`]) only. A **local**
///   path is dangerous: git's local transport starts `receive-pack` / `upload-pack` in the other
///   repository, which runs *that* repository's hooks. `branch.<n>.remote|pushremote` are a simple
///   name or such a URL: `rvhelper::x` / `rvhelper://x` make git start `git-remote-rvhelper` from
///   `PATH`. `protocol.file.allow=never` in `safe_config` is a second layer for the local
///   transport only (it does not stop `<helper>::` URLs; the value check does). `url.*` rewrites
///   are not on this list, so an untrusted rewrite is refused.
/// * `core.protectNTFS|protectHFS` are accepted only with the value `true`.
/// * Tool-written keys that run nothing: `lfs.<url>.access` (git-lfs auth mode),
///   `gui.wmstate` (git-gui window state), `branch.<n>.github-pr-owner-number` (GitHub tooling),
///   `maintenance.strategy`, `maintenance.auto`, `gc.auto` (the runs themselves are off through
///   `maintenance.auto=false` / `gc.auto=0` in `safe_config`; these keys only have to be
///   accepted).
/// * Signing (`commit.gpgsign`, `tag.gpgsign`, `gpg.format`, `user.signingkey`) is **not**
///   accepted from the repository: the key may name a UNC path and the setting makes git start a
///   signing program with the user's key. It is trusted only from the global / system config.
const ALLOWED_REPO_KEYS: &[AllowedSection] = &[
    (
        "core",
        Sub::None,
        &[
            ("repositoryformatversion", V::Int),
            ("filemode", BOOL),
            ("bare", BOOL),
            ("logallrefupdates", V::Any(&[V::Bool, V::Enum(&["always"])])),
            ("ignorecase", BOOL),
            ("symlinks", BOOL),
            ("precomposeunicode", BOOL),
            ("autocrlf", V::Any(&[V::Bool, V::Enum(&["input"])])),
            ("eol", V::Enum(&["lf", "crlf", "native"])),
            ("safecrlf", V::Any(&[V::Bool, V::Enum(&["warn"])])),
            ("longpaths", BOOL),
            ("quotepath", BOOL),
            ("checkstat", V::Enum(&["default", "minimal"])),
            ("trustctime", BOOL),
            ("untrackedcache", V::Any(&[V::Bool, V::Enum(&["keep"])])),
            ("hidedotfiles", V::Any(&[V::Bool, V::Enum(&["dotgitonly"])])),
            (
                "sharedrepository",
                V::Any(&[
                    V::Bool,
                    V::Int,
                    V::Enum(&["group", "all", "world", "everybody"]),
                ]),
            ),
            ("sparsecheckout", BOOL),
            ("sparsecheckoutcone", BOOL),
            ("fsmonitor", BOOL),
            ("fscache", BOOL),
            ("preloadindex", BOOL),
            ("commentchar", V::Char),
            ("protectntfs", V::Enum(&["true"])),
            ("protecthfs", V::Enum(&["true"])),
            // `core.worktree` is special-cased (equal to the repository's own work tree only).
        ],
    ),
    (
        "extensions",
        Sub::None,
        &[
            ("objectformat", V::Enum(&["sha1", "sha256"])),
            ("worktreeconfig", BOOL),
            ("partialclone", V::Name),
            ("refstorage", V::Enum(&["files", "reftable"])),
            ("preciousobjects", BOOL),
            ("noop", V::Name),
            ("relativeworktrees", BOOL),
        ],
    ),
    ("index", Sub::None, &[("sparse", BOOL)]),
    // `pager.<cmd>`: a bool (a command is refused); also neutralized by `--no-pager`.
    ("pager", Sub::None, &[("*", BOOL)]),
    (
        "remote",
        Sub::Some,
        &[
            ("url", V::Url),
            ("pushurl", V::Url),
            ("fetch", V::Ref),
            ("push", V::Ref),
            ("tagopt", V::Enum(&["--tags", "--no-tags"])),
            ("prune", BOOL),
            ("prunetags", BOOL),
            ("promisor", BOOL),
            ("partialclonefilter", V::Ref),
            // Written by the GitHub CLI.
            ("gh-resolved", V::Ref),
        ],
    ),
    (
        "branch",
        Sub::Some,
        &[
            ("remote", V::Any(&[V::Name, V::Url])),
            ("merge", V::Ref),
            ("rebase", BOOL_OR_REBASE),
            ("pushremote", V::Any(&[V::Name, V::Url])),
            ("description", V::Text),
            // Written by VS Code / the GitHub CLI.
            ("vscode-merge-base", V::Ref),
            ("gh-merge-base", V::Ref),
            ("github-pr-owner-number", V::Ref),
        ],
    ),
    ("user", Sub::None, &[("name", V::Text), ("email", V::Text)]),
    ("init", Sub::None, &[("defaultbranch", V::Ref)]),
    (
        "pull",
        Sub::None,
        &[
            ("rebase", BOOL_OR_REBASE),
            ("ff", V::Any(&[V::Bool, V::Enum(&["only"])])),
        ],
    ),
    (
        "push",
        Sub::None,
        &[
            (
                "default",
                V::Enum(&[
                    "nothing", "current", "upstream", "tracking", "simple", "matching",
                ]),
            ),
            (
                "autosetupremote",
                V::Any(&[V::Bool, V::Enum(&["simple", "current"])]),
            ),
            ("followtags", BOOL),
        ],
    ),
    (
        "fetch",
        Sub::None,
        &[
            ("prune", BOOL),
            ("prunetags", BOOL),
            ("writecommitgraph", BOOL),
        ],
    ),
    ("lfs", Sub::None, &[("repositoryformatversion", V::Int)]),
    ("lfs", Sub::Some, &[("access", V::Name)]),
    (
        "gui",
        Sub::None,
        &[("wmstate", V::Enum(&["normal", "zoomed", "iconic"]))],
    ),
    (
        "maintenance",
        Sub::None,
        &[("strategy", V::Name), ("auto", BOOL)],
    ),
    ("gc", Sub::None, &[("auto", V::Int)]),
    ("http", Sub::None, &[("postbuffer", V::Int)]),
    ("rerere", Sub::None, &[("enabled", BOOL)]),
    ("feature", Sub::None, &[("manyfiles", BOOL)]),
    (
        "submodule",
        Sub::Some,
        &[("url", V::Url), ("active", BOOL), ("branch", V::Ref)],
    ),
    (
        "submodule",
        Sub::None,
        &[
            ("active", V::Any(&[V::Bool, V::Enum(&["."])])),
            ("recurse", BOOL),
        ],
    ),
    (
        "diff",
        Sub::None,
        &[
            (
                "algorithm",
                V::Enum(&["default", "myers", "minimal", "patience", "histogram"]),
            ),
            ("renames", V::Any(&[V::Bool, V::Enum(&["copies", "copy"])])),
        ],
    ),
    (
        "merge",
        Sub::None,
        &[
            ("ff", V::Any(&[V::Bool, V::Enum(&["only"])])),
            ("conflictstyle", V::Enum(&["merge", "diff3", "zdiff3"])),
        ],
    ),
    (
        "status",
        Sub::None,
        &[("showuntrackedfiles", V::Enum(&["no", "normal", "all"]))],
    ),
    ("rebase", Sub::None, &[("autostash", BOOL)]),
    (
        "color",
        Sub::Any,
        &[(
            "*",
            V::Any(&[V::Bool, V::Enum(&["always", "auto", "never"]), V::Color]),
        )],
    ),
    ("advice", Sub::None, &[("*", BOOL)]),
    (
        "i18n",
        Sub::None,
        &[("commitencoding", V::Name), ("logoutputencoding", V::Name)],
    ),
];

/// Scopes whose entries are trusted: the user's own configuration (and our `-c` pairs). Every
/// other scope (`local`, `worktree`, ...) is repository-controlled. (`.gitmodules` is not a
/// source of `git config --list`.)
const TRUSTED_SCOPES: &[&str] = &["system", "global", "command"];

/// `(section, subsection, variable)` of a key, section and variable lower-cased (git ignores
/// their case), subsection as is.
fn split_key(key: &str) -> Option<(String, Option<String>, String)> {
    let (section, rest) = key.split_once('.')?;
    let (sub, var) = match rest.rsplit_once('.') {
        Some((sub, var)) => (Some(sub.to_string()), var),
        None => (None, rest),
    };
    Some((section.to_ascii_lowercase(), sub, var.to_ascii_lowercase()))
}

fn sub_matches(kind: &Sub, sub: &Option<String>) -> bool {
    match kind {
        Sub::None => sub.is_none(),
        Sub::Some => sub.is_some(),
        Sub::Any => true,
    }
}

fn is_blocked_key(key: &str) -> bool {
    let Some((section, sub, var)) = split_key(key) else {
        return false;
    };
    BLOCKED_REPO_KEYS
        .iter()
        .any(|(s, kind, v)| *s == section && (*v == "*" || *v == var) && sub_matches(kind, &sub))
}

/// The value type of an allowed key, `None` when the key is not on [`ALLOWED_REPO_KEYS`].
fn find_allowed(key: &str) -> Option<V> {
    let (section, sub, var) = split_key(key)?;
    ALLOWED_REPO_KEYS.iter().find_map(|(s, kind, vars)| {
        if *s != section || !sub_matches(kind, &sub) {
            return None;
        }
        vars.iter()
            .find(|(v, _)| *v == "*" || v.eq_ignore_ascii_case(&var))
            .map(|(_, t)| *t)
    })
}

#[cfg(test)]
fn is_allowed_key(key: &str) -> bool {
    find_allowed(key).is_some()
}

/// Signing settings: accepted from the global / system config only.
fn is_global_only_key(key: &str) -> bool {
    [
        "user.signingkey",
        "commit.gpgsign",
        "tag.gpgsign",
        "gpg.format",
    ]
    .iter()
    .any(|k| key.eq_ignore_ascii_case(k))
}

/// Why a repository-level key was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UntrustedReason {
    /// Known to make git or a helper run a program.
    RunsProgram,
    /// `core.worktree` that is not the repository's own work tree.
    WorktreeMismatch,
    /// A remote / branch-remote / submodule value that is not a simple name or a remote URL.
    UnsafeUrl,
    /// A key that is allowed, but the value is not of the type declared for it.
    UnsafeValue,
    /// A value that is a UNC / network path (`\\host\share`, `//host/x`, `\\.\pipe\x`).
    UncPath,
    /// A setting that is trusted from the global / system config only (signing).
    GlobalOnly,
    /// Not on [`ALLOWED_REPO_KEYS`] (not known to be dangerous, but not known to be safe).
    NotAllowed,
}

impl UntrustedReason {
    fn text(self) -> &'static str {
        match self {
            Self::RunsProgram => "can run a program",
            Self::WorktreeMismatch => "moves the work tree",
            Self::UnsafeUrl => "points at a local, helper or unsupported location",
            Self::UnsafeValue => "has a value of a type AgentDock does not allow for this key",
            Self::UncPath => "has a network (UNC) path as its value",
            Self::GlobalOnly => "is only accepted from the global or system git config",
            Self::NotAllowed => "not on the allowlist",
        }
    }
}

/// One repository-level setting that was refused. The value is never kept.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UntrustedConfig {
    /// Path of the submodule / nested repository (relative to the repository AgentDock was
    /// asked to use, redacted) whose own config holds the key; `None` for the repository itself.
    pub submodule: Option<String>,
    pub key: String,
    /// `file:<path>` as printed by `git config --show-origin` (redacted).
    pub origin: String,
    pub reason: UntrustedReason,
}

fn describe_untrusted(entries: &[UntrustedConfig]) -> String {
    entries
        .iter()
        .map(|e| match &e.submodule {
            Some(sub) => format!(
                "{} ({}) in submodule {sub}: {}",
                e.key,
                e.origin,
                e.reason.text()
            ),
            None => format!("{} ({}): {}", e.key, e.origin, e.reason.text()),
        })
        .collect::<Vec<_>>()
        .join("; ")
}

/// `true` for a value that starts like a UNC path: two leading separators in any mix (`\\host`,
/// `//host`, `/\host`, `\/host`), which includes `\\?\UNC\...` and `\\.\pipe\...`. Windows would
/// contact the host when such a path is opened (NTLM credentials leak).
fn is_unc_like(value: &str) -> bool {
    let mut it = value.chars();
    matches!((it.next(), it.next()), (Some('/' | '\\'), Some('/' | '\\')))
}

/// `[user@]host[:port]`; `host` may be a bracketed IPv6 literal. A user or host starting with `-`
/// would be read as an option by `ssh`; the port must be numeric.
fn authority_ok(auth: &str) -> bool {
    let (user, hostport) = match auth.rfind('@') {
        Some(i) => (&auth[..i], &auth[i + 1..]),
        None => ("", auth),
    };
    if user.starts_with('-') {
        return false;
    }
    let (host, port, bracketed) = if let Some(rest) = hostport.strip_prefix('[') {
        let Some(end) = rest.find(']') else {
            return false;
        };
        let after = &rest[end + 1..];
        let port = match after {
            "" => None,
            _ => match after.strip_prefix(':') {
                Some(p) => Some(p),
                None => return false,
            },
        };
        (&rest[..end], port, true)
    } else {
        match hostport.rsplit_once(':') {
            Some((h, p)) => (h, Some(p), false),
            None => (hostport, None, false),
        }
    };
    if host.is_empty() || host.starts_with('-') {
        return false;
    }
    let host_chars_ok = if bracketed {
        host.chars()
            .all(|c| c.is_ascii_hexdigit() || c == ':' || c == '.')
    } else {
        host.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
    };
    host_chars_ok
        && port
            .is_none_or(|p| !p.is_empty() && p.len() <= 5 && p.chars().all(|c| c.is_ascii_digit()))
}

/// A remote URL AgentDock lets through: `https://`, `ssh://`, `git://`, `git+ssh://`,
/// `ssh+git://` or scp-style (`[user@]host:path`, `[::1]:path`). Local paths, `file://`,
/// `<helper>::...`, UNC, Windows drive paths and `http://` are not accepted (a local remote would
/// run the other repository's hooks on `push`; plain `http://` sends the content and any
/// credentials in the clear and is almost always a misconfiguration worth a human look).
fn url_is_remote(url: &str) -> bool {
    if url.is_empty() || url.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return false;
    }
    // `<helper>::<address>`: a `::` that is not inside an IPv6 literal.
    let helper_form = url.find("::").is_some_and(|i| !url[..i].contains('['));
    if url.starts_with('-') || helper_form || url.contains('\\') || is_unc_like(url) {
        return false;
    }
    for scheme in ["https", "ssh", "git", "git+ssh", "ssh+git"] {
        let n = scheme.len() + 3;
        if url.len() > n
            && url.is_char_boundary(n)
            && url[..n - 3].eq_ignore_ascii_case(scheme)
            && &url[n - 3..n] == "://"
        {
            let authority = url[n..].split('/').next().unwrap_or("");
            return authority_ok(authority);
        }
    }
    // scp-style: `host:path`; the path is not `//...` (an unknown scheme) and the host is not a
    // single drive letter.
    let (host_part, path) = if url.contains('[') {
        match url.find("]:") {
            Some(i) => (&url[..=i], &url[i + 2..]),
            None => return false,
        }
    } else {
        match url.split_once(':') {
            Some(x) => x,
            None => return false,
        }
    };
    let host = host_part.rsplit('@').next().unwrap_or("");
    !host_part.contains('/')
        && host.chars().count() > 1
        && !path.starts_with("//")
        && !path.is_empty()
        && authority_ok(host_part)
}

/// Masks userinfo in a key, in any section: everything between `://` and the **last** `@` after
/// it (a password may contain `/`; masking too much is the safe direction), and, for a key
/// without `://`, everything between the first `.` and the last `@` (`user@host` forms).
fn mask_userinfo(key: &str) -> String {
    if let Some(i) = key.find("://") {
        let start = i + 3;
        if let Some(at) = key[start..].rfind('@') {
            return format!("{}***{}", &key[..start], &key[start + at..]);
        }
        return key.to_string();
    }
    if let (Some(dot), Some(at)) = (key.find('.'), key.rfind('@')) {
        if dot < at {
            return format!("{}***{}", &key[..=dot], &key[at..]);
        }
    }
    key.to_string()
}

/// A key for messages: userinfo masked (any section), then P2-7 redaction.
fn display_key(key: &str, redactor: &Redactor) -> String {
    redactor.redact_text(&mask_userinfo(key)).value
}

/// `core.worktree` is fine only when it names the repository's own work tree: `value` (relative
/// to the directory of the config file that holds it, i.e. the git dir) must resolve to
/// `expected`.
fn worktree_matches(
    origin: &str,
    value: Option<&str>,
    expected: Option<&Path>,
    base: &Path,
) -> bool {
    let (Some(origin_file), Some(value), Some(expected)) =
        (origin.strip_prefix("file:"), value, expected)
    else {
        return false;
    };
    // `git config --show-origin` prints a path relative to where it ran (`.git/config`).
    let origin_path = base.join(origin_file);
    let Some(git_dir) = origin_path.parent() else {
        return false;
    };
    if is_unc_like(value) {
        return false;
    }
    let value = Path::new(value);
    let target = if value.is_absolute() {
        value.to_path_buf()
    } else {
        git_dir.join(value)
    };
    match (
        std::fs::canonicalize(target),
        std::fs::canonicalize(expected),
    ) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

/// State of one config file: existence, size, mtime and (up to 1 MiB) the content. A file that
/// does not exist is a state too (`len == None`): it appearing later is a change.
#[derive(Debug, PartialEq, Eq)]
struct FileState {
    len: Option<u64>,
    modified: Option<std::time::SystemTime>,
    content: Option<Vec<u8>>,
}

fn snapshot_one(f: &Path) -> FileState {
    const MAX_CONTENT: u64 = 1 << 20;
    let meta = std::fs::metadata(f).ok();
    let len = meta.as_ref().map(|m| m.len());
    let modified = meta.as_ref().and_then(|m| m.modified().ok());
    let content = match len {
        Some(l) if l <= MAX_CONTENT => std::fs::read(f).ok(),
        _ => None,
    };
    FileState {
        len,
        modified,
        content,
    }
}

/// Path components compared lexically: both separators, `.`/`..` resolved, a `\\?\` prefix in
/// front of a drive dropped, lower-cased on Windows (case-insensitive file system).
fn comps(s: &str) -> Vec<String> {
    let t = s.replace('\\', "/");
    let t = match t.strip_prefix("//?/") {
        Some(rest) if rest.as_bytes().get(1) == Some(&b':') => rest.to_string(),
        _ => t,
    };
    let mut out: Vec<String> = Vec::new();
    for part in t.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                out.pop();
            }
            p => out.push(if cfg!(windows) {
                p.to_lowercase()
            } else {
                p.to_string()
            }),
        }
    }
    out
}

fn is_abs_str(s: &str) -> bool {
    let t = s.replace('\\', "/");
    t.starts_with('/') || t.as_bytes().get(1) == Some(&b':')
}

/// Components of `value`, resolved against `base` when it is relative.
fn resolve_comps(base: &str, value: &str) -> Vec<String> {
    if is_abs_str(value) {
        comps(value)
    } else {
        comps(&format!("{base}/{value}"))
    }
}

fn within(path: &[String], root: &[String]) -> bool {
    path.len() >= root.len() && path[..root.len()] == *root
}

/// Reads at most 64 KiB of a small repository file; `None` when it does not exist.
fn read_small(path: &Path) -> Option<String> {
    use std::io::Read;
    let f = std::fs::File::open(path).ok()?;
    let mut buf = Vec::new();
    f.take(64 * 1024).read_to_end(&mut buf).ok()?;
    Some(String::from_utf8_lossy(&buf).into_owned())
}

/// The layout files git reads **during repository discovery**, checked by Rust before any git
/// process is started for `dir`: the `.git` gitfile (`gitdir:`), `<gitdir>/commondir` and
/// `<common>/objects/info/alternates`. A value that is UNC-like, or an absolute path outside the
/// work tree, its git dir and the work trees of enclosing repositories, is refused (a gitdir or
/// commondir may also have the shape of a linked worktree / submodule layout, `.../.git/...`).
/// Alternates are held to the strict rule: a reference clone that borrows objects from another
/// directory is refused too. Returns the config files that exist or may appear for this
/// repository (change detection); empty when `dir` is not inside a repository.
fn precheck_layout(dir: &Path) -> Result<Vec<PathBuf>, GitError> {
    let Some(w) = own_worktree(dir) else {
        return Ok(Vec::new());
    };
    let wstr = w.to_string_lossy().into_owned();
    let mut roots: Vec<Vec<String>> = vec![comps(&wstr)];
    for a in w.ancestors().skip(1) {
        if a.join(".git").is_dir() {
            roots.push(comps(&a.to_string_lossy()));
        }
    }
    let shape_ok = |c: &[String]| c.iter().any(|x| x == ".git");
    let dot_git = w.join(".git");
    let gitdir: PathBuf = if dot_git.is_dir() {
        dot_git
    } else {
        let text = read_small(&dot_git).ok_or(GitError::UnsafeRepoLayout(".git file"))?;
        let value = text
            .lines()
            .next()
            .and_then(|l| l.strip_prefix("gitdir:"))
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .ok_or(GitError::UnsafeRepoLayout(".git file"))?;
        if is_unc_like(value) {
            return Err(GitError::UnsafeRepoLayout(".git file"));
        }
        let rc = resolve_comps(&wstr, value);
        if !(roots.iter().any(|r| within(&rc, r)) || shape_ok(&rc)) {
            return Err(GitError::UnsafeRepoLayout(".git file"));
        }
        if is_abs_str(value) {
            PathBuf::from(value)
        } else {
            w.join(value)
        }
    };
    let gstr = gitdir.to_string_lossy().into_owned();
    roots.push(comps(&gstr));
    let mut common = gitdir.clone();
    if let Some(text) = read_small(&gitdir.join("commondir")) {
        let value = text.lines().next().map(str::trim).unwrap_or("");
        if value.is_empty() || is_unc_like(value) {
            return Err(GitError::UnsafeRepoLayout("commondir"));
        }
        let rc = resolve_comps(&gstr, value);
        if !(roots.iter().any(|r| within(&rc, r)) || shape_ok(&rc)) {
            return Err(GitError::UnsafeRepoLayout("commondir"));
        }
        common = if is_abs_str(value) {
            PathBuf::from(value)
        } else {
            gitdir.join(value)
        };
    }
    let cstr = common.to_string_lossy().into_owned();
    roots.push(comps(&cstr));
    let objects = common.join("objects");
    if let Some(text) = read_small(&objects.join("info").join("alternates")) {
        let ostr = objects.to_string_lossy().into_owned();
        for line in text.lines() {
            let v = line.trim();
            if v.is_empty() || v.starts_with('#') {
                continue;
            }
            let v = v.trim_matches('"');
            if is_unc_like(v) {
                return Err(GitError::UnsafeRepoLayout("objects/info/alternates"));
            }
            let rc = resolve_comps(&ostr, v);
            if !roots.iter().any(|r| within(&rc, r)) {
                return Err(GitError::UnsafeRepoLayout("objects/info/alternates"));
            }
        }
    }
    // Config files that exist, or that git would read if they appeared.
    let mut watch: Vec<PathBuf> = Vec::new();
    for base in [&gitdir, &common] {
        for name in ["config", "config.worktree"] {
            let f = base.join(name);
            if !watch.contains(&f) {
                watch.push(f);
            }
        }
    }
    if let Ok(rd) = std::fs::read_dir(common.join("worktrees")) {
        for e in rd.flatten().take(256) {
            watch.push(e.path().join("config.worktree"));
        }
    }
    let mut pending = vec![(common.join("modules"), 0usize)];
    while let Some((d, depth)) = pending.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else {
            continue;
        };
        for e in rd.flatten().take(256) {
            let p = e.path();
            if p.is_dir() {
                for name in ["config", "config.worktree"] {
                    watch.push(p.join(name));
                }
                if depth < 4 {
                    pending.push((p.join("modules"), depth + 1));
                }
            }
        }
    }
    Ok(watch)
}

/// The directory of the repository's own work tree for a directory AgentDock is about to use:
/// the nearest ancestor with a `.git` (directory or file), found like git does but without
/// consulting any config.
fn own_worktree(dir: &Path) -> Option<PathBuf> {
    dir.ancestors()
        .find(|a| a.join(".git").exists())
        .map(Path::to_path_buf)
}

/// Parses `git config --list --show-origin --show-scope -z` (`scope NUL origin NUL key [LF value]
/// NUL`, repeated) and returns every key of an untrusted scope that is not on the allowlist.
/// `expected_worktree` is the one value `core.worktree` may have; `base` is the directory the
/// listing ran in (relative origins are relative to it).
fn untrusted_entries(
    stdout: &[u8],
    redactor: &Redactor,
    submodule: Option<&str>,
    expected_worktree: Option<&Path>,
    base: &Path,
) -> Vec<UntrustedConfig> {
    let text = String::from_utf8_lossy(stdout);
    let fields: Vec<&str> = text.split('\0').collect();
    let label = submodule.map(|l| redactor.redact_text(l).value);
    let mut out: Vec<UntrustedConfig> = Vec::new();
    for chunk in fields.chunks(3) {
        let [scope, origin, kv] = chunk else { continue };
        if TRUSTED_SCOPES.contains(scope) {
            continue;
        }
        let (key, value) = match kv.split_once('\n') {
            Some((k, v)) => (k, Some(v)),
            None => (*kv, None),
        };
        let reason = if value.is_some_and(is_unc_like) {
            UntrustedReason::UncPath
        } else if key.eq_ignore_ascii_case("core.worktree") {
            if worktree_matches(origin, value, expected_worktree, base) {
                continue;
            }
            UntrustedReason::WorktreeMismatch
        } else if let Some(ty) = find_allowed(key) {
            if value_ok(ty, value) {
                continue;
            }
            if ty.mentions_url() {
                UntrustedReason::UnsafeUrl
            } else {
                UntrustedReason::UnsafeValue
            }
        } else if is_global_only_key(key) {
            UntrustedReason::GlobalOnly
        } else if is_blocked_key(key) {
            UntrustedReason::RunsProgram
        } else {
            UntrustedReason::NotAllowed
        };
        let entry = UntrustedConfig {
            submodule: label.clone(),
            key: display_key(key, redactor),
            origin: redactor.redact_text(origin).value,
            reason,
        };
        if !out.contains(&entry) {
            out.push(entry);
        }
    }
    out
}

#[derive(Debug, Clone)]
pub struct GitOutput {
    pub status: i32,
    pub stdout: Vec<u8>,
    /// Lossy UTF-8, redacted, whitespace-collapsed, at most 240 characters.
    pub stderr: String,
}

#[derive(Debug, thiserror::Error)]
pub enum GitError {
    #[error("git executable not found")]
    NotFound,
    #[error("git {found} is older than the required 2.36")]
    TooOld { found: String },
    #[error("git timed out after {0:?}")]
    Timeout(Duration),
    #[error("git output exceeded the limit")]
    OutputTooLarge,
    /// `stderr` is redacted and at most 240 characters.
    #[error("git failed (exit {status}): {stderr}")]
    Failed { status: i32, stderr: String },
    #[error("invalid git argument")]
    BadArgument,
    /// The repository's own config has a key that is not on the allowlist (or a `core.worktree`
    /// that is not the repository's own work tree). Nothing was executed. The user has to remove
    /// the settings or move them to the global config.
    #[error(
        "repository git config contains settings AgentDock does not allow: {}. Only a short \
         allowlist of repository-level settings is accepted, so a harmless but unusual key can \
         be refused too: remove it, or move it to your global git config (the global config is \
         trusted). git-lfs: use `git lfs install` (global), not `git lfs install --local`",
        describe_untrusted(.0)
    )]
    UntrustedRepoConfig(Vec<UntrustedConfig>),
    /// The repository's config files changed while git ran, and the new content has keys that are
    /// not allowed (`entries` is empty when the re-check itself failed). Detection only: git may
    /// already have used them.
    #[error(
        "repository git config changed while git was running and now contains settings AgentDock \
         does not allow ({}); the command may already have used them (detected after the fact, \
         not prevented)",
        describe_untrusted(.0)
    )]
    ConfigChangedDuringRun(Vec<UntrustedConfig>),
    /// A repository layout file (`.git` gitfile, `commondir`, `objects/info/alternates`) names a
    /// network (UNC) path or an absolute path outside the repository. Refused by Rust before any
    /// git process was started for that directory; the path is not printed.
    #[error(
        "repository file `{0}` points at a network path or outside the repository; refused \
         without running git"
    )]
    UnsafeRepoLayout(&'static str),
    /// More submodules, deeper nesting or an unusual path than the preflight can check; refused
    /// (fail closed) because an unchecked submodule could hold a filter in its own config.
    #[error(
        "repository has more submodules or deeper nesting than the preflight checks \
         (at most 32 submodules, depth 4, UTF-8 paths)"
    )]
    SubmoduleLimit,
    #[error("io error: {0:?}")]
    Io(std::io::ErrorKind),
}

#[derive(Debug, Clone)]
pub struct Git {
    exe: PathBuf,
    version: (u32, u32, u32),
    hooks_dir: PathBuf,
    redactor: Arc<Redactor>,
}

impl Git {
    /// Resolves git: `explicit` (from settings), else the first **absolute** directory of
    /// `path_dirs` that contains `git.exe` (Windows) / `git` (Unix). Runs `git --version`
    /// (with a timeout), enforces [`MIN_GIT`] and creates `hooks_dir` (empty) under the app data
    /// dir.
    pub async fn discover(
        explicit: Option<&Path>,
        path_dirs: &[PathBuf],
        hooks_dir: PathBuf,
        redactor: Arc<Redactor>,
    ) -> Result<Self, GitError> {
        let exe = resolve_exe(explicit, path_dirs).ok_or(GitError::NotFound)?;
        let mut cmd = base_command(&exe);
        cmd.arg("--version");
        let out = spawn_capped(
            cmd,
            TIMEOUT_DEFAULT,
            MAX_STDOUT,
            MAX_STDERR,
            StdoutMode::Keep,
        )
        .await?;
        if out.status != 0 {
            return Err(GitError::NotFound);
        }
        let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
        let version = parse_version(&text).ok_or(GitError::NotFound)?;
        if (version.0, version.1) < MIN_GIT {
            return Err(GitError::TooOld {
                found: format!("{}.{}.{}", version.0, version.1, version.2),
            });
        }
        std::fs::create_dir_all(&hooks_dir).map_err(|e| GitError::Io(e.kind()))?;
        Ok(Self {
            exe,
            version,
            hooks_dir,
            redactor,
        })
    }

    pub fn version(&self) -> (u32, u32, u32) {
        self.version
    }

    /// Runs `git <safe -c ...> -C <cwd> <args...>` after the config preflight. A non-zero exit
    /// is returned as `Ok(GitOutput)`; callers decide. `cwd` is a `ScopedPath`, so an unchecked
    /// path cannot be passed.
    pub async fn run(
        &self,
        cwd: &ScopedPath,
        args: &[&str],
        timeout: Duration,
    ) -> Result<GitOutput, GitError> {
        self.run_with_limits(cwd, args, timeout, MAX_STDOUT, MAX_STDERR)
            .await
    }

    /// Like [`Git::run`], but a non-zero exit is [`GitError::Failed`].
    pub async fn run_ok(
        &self,
        cwd: &ScopedPath,
        args: &[&str],
        timeout: Duration,
    ) -> Result<GitOutput, GitError> {
        let out = self.run(cwd, args, timeout).await?;
        if out.status == 0 {
            Ok(out)
        } else {
            Err(GitError::Failed {
                status: out.status,
                stderr: out.stderr,
            })
        }
    }

    /// [`Git::run`] with explicit output caps. Public only so the tests can use a small cap.
    /// The preflight uses the default caps and `min(timeout, TIMEOUT_DEFAULT)`.
    #[doc(hidden)]
    pub async fn run_with_limits(
        &self,
        cwd: &ScopedPath,
        args: &[&str],
        timeout: Duration,
        max_stdout: usize,
        max_stderr: usize,
    ) -> Result<GitOutput, GitError> {
        self.run_with_hook(cwd, args, timeout, max_stdout, max_stderr, &mut || {})
            .await
    }

    /// [`Git::run_with_limits`] with a callback that runs between the preflight and the command
    /// (tests use it to change the config inside that window).
    #[doc(hidden)]
    pub async fn run_with_hook(
        &self,
        cwd: &ScopedPath,
        args: &[&str],
        timeout: Duration,
        max_stdout: usize,
        max_stderr: usize,
        after_preflight: &mut dyn FnMut(),
    ) -> Result<GitOutput, GitError> {
        validate_args(args)?;
        let budget = timeout.min(TIMEOUT_DEFAULT);
        let before = self.preflight(cwd.as_path(), budget).await?;
        after_preflight();
        let captured = self
            .exec(cwd.as_path(), args, timeout, max_stdout, max_stderr)
            .await?;
        // Detection only (a pre-check cannot be made atomic with the command): if a repository
        // config file changed (or appeared) while git ran, check the new content against the
        // allowlist again. Benign changes (git itself writing `branch.<n>.*`) pass. A program
        // that ran in the window can restore the file afterwards, so this proves nothing when it
        // stays silent (documented residual risk, signed off by the owner).
        let changed = before
            .iter()
            .any(|(path, state)| snapshot_one(path) != *state);
        if changed {
            let entries = match self.preflight(cwd.as_path(), budget).await {
                Ok(_) => None,
                Err(GitError::UntrustedRepoConfig(entries)) => Some(entries),
                Err(_) => Some(Vec::new()),
            };
            if let Some(entries) = entries {
                return Err(GitError::ConfigChangedDuringRun(entries));
            }
        }
        Ok(GitOutput {
            status: captured.status,
            stdout: captured.stdout,
            stderr: sanitize_stderr(&self.redactor, &captured.stderr),
        })
    }

    /// Lists the repository-level config of the repository and of every populated submodule /
    /// nested repository (index entries of mode 160000, recursively) and refuses when one names
    /// a program to run. `budget` is the time for the whole preflight.
    /// Returns the repository config files to watch with their state **from before the git
    /// process for that directory was started** (existing ones and ones that may appear).
    async fn preflight(
        &self,
        cwd: &Path,
        budget: Duration,
    ) -> Result<Vec<(PathBuf, FileState)>, GitError> {
        let deadline = Instant::now() + budget;
        let mut snaps: Vec<(PathBuf, FileState)> = Vec::new();
        let mut checked = 0usize;
        // (directory, label for messages, depth)
        let mut stack: Vec<(PathBuf, Option<String>, usize)> = vec![(cwd.to_path_buf(), None, 0)];
        while let Some((dir, label, depth)) = stack.pop() {
            // Rust reads the layout files first: no git process for this directory before that.
            for f in precheck_layout(&dir)? {
                if !snaps.iter().any(|(p, _)| *p == f) {
                    let state = snapshot_one(&f);
                    snaps.push((f, state));
                }
            }
            let mut hits: Vec<UntrustedConfig> = Vec::new();
            self.check_config(&dir, label.as_deref(), deadline, budget, &mut hits)
                .await?;
            if !hits.is_empty() {
                // A hit ends the preflight: no further git (`ls-files`, submodule walk) runs in a
                // repository whose config is already refused.
                return Err(GitError::UntrustedRepoConfig(hits));
            }
            for rel in self
                .populated_gitlinks(&dir, deadline, budget, depth)
                .await?
            {
                if depth + 1 > MAX_SUBMODULE_DEPTH || checked >= MAX_SUBMODULES {
                    return Err(GitError::SubmoduleLimit);
                }
                checked += 1;
                let shown = match &label {
                    Some(parent) => format!("{parent}/{rel}"),
                    None => rel.clone(),
                };
                stack.push((dir.join(&rel), Some(shown), depth + 1));
            }
        }
        Ok(snaps)
    }

    async fn check_config(
        &self,
        dir: &Path,
        label: Option<&str>,
        deadline: Instant,
        budget: Duration,
        hits: &mut Vec<UntrustedConfig>,
    ) -> Result<(), GitError> {
        let captured = self
            .exec_until(
                dir,
                &[
                    "config",
                    "--list",
                    // Includes are not followed. Honest limit: git itself, while it discovers the
                    // repository for this very command, may still read an include or a
                    // `core.worktree` that names a UNC path; no git CLI switch prevents that.
                    // The layout files are checked by Rust before (`precheck_layout`), the
                    // values after (`UncPath`); this window is the owner-signed residual risk.
                    "--no-includes",
                    "--show-origin",
                    "--show-scope",
                    "-z",
                ],
                deadline,
                budget,
                StdoutMode::Keep,
            )
            .await?;
        if captured.status != 0 {
            return Err(GitError::Failed {
                status: captured.status,
                stderr: sanitize_stderr(&self.redactor, &captured.stderr),
            });
        }
        let expected = own_worktree(dir);
        for entry in untrusted_entries(
            &captured.stdout,
            &self.redactor,
            label,
            expected.as_deref(),
            dir,
        ) {
            if !hits.contains(&entry) {
                hits.push(entry);
            }
        }
        Ok(())
    }

    /// Paths (relative to `dir`) of the gitlinks in the index whose directory holds a repository.
    /// Outside a repository (`depth == 0`, `ls-files` fails) there are none.
    async fn populated_gitlinks(
        &self,
        dir: &Path,
        deadline: Instant,
        budget: Duration,
        depth: usize,
    ) -> Result<Vec<String>, GitError> {
        // `:/` = the whole repository; paths are printed relative to `dir`.
        let captured = self
            .exec_until(
                dir,
                &["ls-files", "--stage", "-z", "--", ":/"],
                deadline,
                budget,
                StdoutMode::Gitlinks,
            )
            .await?;
        if captured.status != 0 {
            if depth == 0 {
                return Ok(Vec::new());
            }
            return Err(GitError::Failed {
                status: captured.status,
                stderr: sanitize_stderr(&self.redactor, &captured.stderr),
            });
        }
        let mut out = Vec::new();
        for entry in captured.stdout.split(|b| *b == 0).filter(|e| !e.is_empty()) {
            // `160000 <sha> <stage>\t<path>`
            let Some(tab) = entry.iter().position(|b| *b == b'\t') else {
                return Err(GitError::SubmoduleLimit);
            };
            let path = std::str::from_utf8(entry.get(tab + 1..).unwrap_or_default())
                .map_err(|_| GitError::SubmoduleLimit)?;
            // Only populated ones: an empty directory has no config of its own.
            if dir.join(path).join(".git").exists() {
                out.push(path.to_string());
            }
        }
        Ok(out)
    }

    /// [`Git::exec`] with a shared deadline.
    async fn exec_until(
        &self,
        cwd: &Path,
        args: &[&str],
        deadline: Instant,
        budget: Duration,
        mode: StdoutMode,
    ) -> Result<Captured, GitError> {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(GitError::Timeout(budget));
        }
        self.exec_mode(cwd, args, remaining, MAX_STDOUT, MAX_STDERR, mode)
            .await
            .map_err(|e| match e {
                GitError::Timeout(_) => GitError::Timeout(budget),
                other => other,
            })
    }

    async fn exec(
        &self,
        cwd: &Path,
        args: &[&str],
        timeout: Duration,
        max_stdout: usize,
        max_stderr: usize,
    ) -> Result<Captured, GitError> {
        self.exec_mode(cwd, args, timeout, max_stdout, max_stderr, StdoutMode::Keep)
            .await
    }

    /// The only place that starts a git command: safe config, `--no-pager`, `-C`, the arguments.
    async fn exec_mode(
        &self,
        cwd: &Path,
        args: &[&str],
        timeout: Duration,
        max_stdout: usize,
        max_stderr: usize,
        mode: StdoutMode,
    ) -> Result<Captured, GitError> {
        let mut cmd = base_command(&self.exe);
        cmd.args(safe_config(&self.hooks_dir));
        cmd.arg("--no-pager");
        cmd.arg("-C").arg(cwd);
        cmd.args(args);
        spawn_capped(cmd, timeout, max_stdout, max_stderr, mode).await
    }
}

/// Limits of the submodule walk in the preflight; beyond them the call is refused.
const MAX_SUBMODULE_DEPTH: usize = 4;
const MAX_SUBMODULES: usize = 32;

/// What to keep of stdout.
#[derive(Clone, Copy)]
enum StdoutMode {
    /// All of it, up to the cap.
    Keep,
    /// `ls-files --stage -z` entries of mode 160000 only (the index can be much larger than the
    /// cap; gitlinks are few).
    Gitlinks,
}

/// NUL bytes and global options other than [`SAFE_GLOBAL_FLAGS`] before the subcommand.
fn validate_args(args: &[&str]) -> Result<(), GitError> {
    if args.iter().any(|a| a.contains('\0')) {
        return Err(GitError::BadArgument);
    }
    for arg in args {
        if !arg.starts_with('-') {
            break; // the subcommand; later options belong to it
        }
        if !SAFE_GLOBAL_FLAGS.contains(arg) {
            return Err(GitError::BadArgument);
        }
    }
    Ok(())
}

struct Captured {
    status: i32,
    stdout: Vec<u8>,
    /// Raw; sanitize before it leaves this module.
    stderr: Vec<u8>,
}

/// Parses "git version 2.45.0.windows.1" -> (2, 45, 0). The patch number is optional.
pub fn parse_version(s: &str) -> Option<(u32, u32, u32)> {
    let rest = s.trim().strip_prefix("git version")?.trim_start();
    let token = rest.split_whitespace().next()?;
    let mut parts = token.split('.');
    let mut next = |required: bool| -> Option<u32> {
        match parts.next() {
            Some(p) => {
                let digits: String = p.chars().take_while(char::is_ascii_digit).collect();
                digits.parse().ok()
            }
            None if required => None,
            None => Some(0),
        }
    };
    let major = next(true)?;
    let minor = next(true)?;
    let patch = next(false)?;
    Some((major, minor, patch))
}

/// Rejects values git would read as options or that are not safe ref names (WT-8). Callers
/// additionally run `git check-ref-format --branch <name>` for full validation.
pub fn check_ref_arg(s: &str) -> Result<(), GitError> {
    let bad = s.is_empty()
        || s.starts_with('-')
        || s.contains("..")
        || s.contains('\\')
        || s.chars().any(|c| c.is_whitespace() || c.is_control());
    if bad {
        Err(GitError::BadArgument)
    } else {
        Ok(())
    }
}

fn resolve_exe(explicit: Option<&Path>, path_dirs: &[PathBuf]) -> Option<PathBuf> {
    if let Some(p) = explicit {
        return (p.is_absolute() && p.is_file()).then(|| p.to_path_buf());
    }
    let name = if cfg!(windows) { "git.exe" } else { "git" };
    path_dirs
        .iter()
        // Relative and empty entries would resolve against the current directory.
        .filter(|d| d.is_absolute())
        .map(|d| d.join(name))
        .find(|c| c.is_file())
}

/// `env_clear()` + allow-list; no stdin.
fn base_command(exe: &Path) -> Command {
    let mut cmd = Command::new(exe);
    cmd.env_clear();
    for name in agentdock_process::env::ENV_ALLOWLIST
        .iter()
        .chain(EXTRA_ENV.iter())
    {
        if let Some(value) = std::env::var_os(name) {
            cmd.env(name, value);
        }
    }
    cmd.env("GIT_TERMINAL_PROMPT", OsString::from("0"));
    cmd.env("GCM_INTERACTIVE", OsString::from("never"));
    // No editor can start (`commit` without -m, `rebase -i`); `false` fails at once.
    cmd.env("GIT_EDITOR", OsString::from("false"));
    cmd.env("GIT_SEQUENCE_EDITOR", OsString::from("false"));
    // Never a pager (git does not page into a pipe anyway; `--no-pager` is also passed).
    cmd.env("GIT_PAGER", OsString::from("cat"));
    // No on-demand fetch of missing objects of a partial clone (git 2.44+).
    cmd.env("GIT_NO_LAZY_FETCH", OsString::from("1"));
    cmd.env("PAGER", OsString::from("cat"));
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    cmd
}

/// Puts the command in a Job Object (Windows) / its own process group (Unix) so that the whole
/// tree can be killed. Same wrapper order as `agentdock-process`.
fn wrap(cmd: Command) -> CommandWrap {
    let mut wrap = CommandWrap::from(cmd);
    #[cfg(windows)]
    {
        use process_wrap::tokio::{CreationFlags, JobObject};
        use windows::Win32::System::Threading::CREATE_NO_WINDOW;
        wrap.wrap(CreationFlags(CREATE_NO_WINDOW));
        wrap.wrap(JobObject);
    }
    #[cfg(unix)]
    {
        use process_wrap::tokio::ProcessGroup;
        wrap.wrap(ProcessGroup::leader());
    }
    // Required with JobObject: without it process-wrap does not set KILL_ON_JOB_CLOSE.
    wrap.wrap(KillOnDrop);
    wrap
}

/// The native Tokio child under the Job / process-group wrapper. The wrappers' own `wait()` also
/// waits for the rest of the tree, which is not what "git exited" means here.
async fn wait_direct(child: &mut Box<dyn ChildWrapper>) -> std::io::Result<ExitStatus> {
    {
        let inner: &mut dyn Any = child.inner_mut();
        if let Some(native) = inner.downcast_mut::<tokio::process::Child>() {
            return native.wait().await;
        }
    }
    child.wait().await
}

/// Kills the whole process tree when dropped. `kill_on_drop` alone only kills the direct child
/// (and on Unix not its group), so a cancelled call would leave git's children running.
struct TreeGuard(Box<dyn ChildWrapper>);

impl Drop for TreeGuard {
    fn drop(&mut self) {
        let _ = self.0.start_kill();
    }
}

/// Kills the whole tree, then reaps the direct child (bounded).
async fn kill_tree(child: &mut Box<dyn ChildWrapper>) {
    let _ = child.start_kill();
    let _ = tokio::time::timeout(REAP_GRACE, wait_direct(child)).await;
}

/// Runs the command with both pipes drained concurrently under caps and an overall timeout. On a
/// timeout or an exceeded cap the **whole process tree** is killed before returning.
async fn spawn_capped(
    cmd: Command,
    timeout: Duration,
    max_stdout: usize,
    max_stderr: usize,
    mode: StdoutMode,
) -> Result<Captured, GitError> {
    // Also kills the tree when this future is dropped (caller cancelled, runtime shutdown).
    let mut guard = TreeGuard(wrap(cmd).spawn().map_err(|e| GitError::Io(e.kind()))?);
    let child = &mut guard.0;
    let Some(stdout) = child.stdout().take() else {
        kill_tree(child).await;
        return Err(GitError::Io(std::io::ErrorKind::Other));
    };
    let Some(stderr) = child.stderr().take() else {
        kill_tree(child).await;
        return Err(GitError::Io(std::io::ErrorKind::Other));
    };

    let sleep = tokio::time::sleep(timeout);
    tokio::pin!(sleep);
    // `try_join!` stops at the first error: a cap being exceeded or an I/O failure.
    let io = async {
        let out = async {
            match mode {
                StdoutMode::Keep => read_capped(stdout, max_stdout).await,
                StdoutMode::Gitlinks => read_gitlinks(stdout, max_stdout).await,
            }
        };
        tokio::try_join!(out, read_capped(stderr, max_stderr))
    };
    tokio::pin!(io);

    let (out, err) = tokio::select! {
        r = &mut io => match r {
            Ok(v) => v,
            Err(e) => {
                kill_tree(child).await;
                return Err(e);
            }
        },
        _ = &mut sleep => {
            kill_tree(child).await;
            return Err(GitError::Timeout(timeout));
        }
    };
    // Both pipes are at EOF; wait for the exit code.
    let status = tokio::select! {
        r = wait_direct(child) => match r {
            Ok(s) => s,
            Err(e) => {
                kill_tree(child).await;
                return Err(GitError::Io(e.kind()));
            }
        },
        _ = &mut sleep => {
            kill_tree(child).await;
            return Err(GitError::Timeout(timeout));
        }
    };
    // Descendants that outlived git must not leak.
    let _ = child.start_kill();
    Ok(Captured {
        status: status.code().unwrap_or(-1),
        stdout: out,
        stderr: err,
    })
}

/// Reads `ls-files --stage -z` output and keeps only the NUL-terminated entries of mode 160000
/// (at most `max` bytes kept; a single entry longer than 64 KiB is an error).
async fn read_gitlinks<R: AsyncRead + Unpin>(
    mut reader: R,
    max: usize,
) -> Result<Vec<u8>, GitError> {
    const MAX_ENTRY: usize = 64 * 1024;
    let mut kept = Vec::new();
    let mut carry: Vec<u8> = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        let n = reader
            .read(&mut chunk)
            .await
            .map_err(|e| GitError::Io(e.kind()))?;
        if n == 0 {
            return Ok(kept);
        }
        carry.extend_from_slice(chunk.get(..n).unwrap_or_default());
        while let Some(pos) = carry.iter().position(|b| *b == 0) {
            let entry: Vec<u8> = carry.drain(..=pos).collect();
            if entry.starts_with(b"160000 ") {
                if kept.len() + entry.len() > max {
                    return Err(GitError::OutputTooLarge);
                }
                kept.extend_from_slice(&entry);
            }
        }
        if carry.len() > MAX_ENTRY {
            return Err(GitError::OutputTooLarge);
        }
    }
}

async fn read_capped<R: AsyncRead + Unpin>(mut reader: R, max: usize) -> Result<Vec<u8>, GitError> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        let n = reader
            .read(&mut chunk)
            .await
            .map_err(|e| GitError::Io(e.kind()))?;
        if n == 0 {
            return Ok(buf);
        }
        if buf.len() + n > max {
            return Err(GitError::OutputTooLarge);
        }
        buf.extend_from_slice(chunk.get(..n).unwrap_or_default());
    }
}

/// Lossy UTF-8 -> redaction -> collapse whitespace -> first 240 characters.
fn sanitize_stderr(redactor: &Redactor, bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    let redacted = redactor.redact_text(&text).value;
    let collapsed = redacted.split_whitespace().collect::<Vec<_>>().join(" ");
    collapsed.chars().take(STDERR_CHARS).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_windows_version() {
        assert_eq!(
            parse_version("git version 2.45.0.windows.1"),
            Some((2, 45, 0))
        );
    }

    #[test]
    fn parses_plain_version() {
        assert_eq!(parse_version("git version 2.36.6"), Some((2, 36, 6)));
    }

    #[test]
    fn rejects_garbage_version() {
        assert_eq!(parse_version("hello"), None);
    }

    #[test]
    fn ref_arg_rules() {
        assert!(check_ref_arg("agentdock/task-0123456789ab").is_ok());
        for bad in [
            "-x",
            "--upload-pack=evil",
            "a b",
            "a..b",
            "a\\b",
            "a\nb",
            "",
        ] {
            assert!(check_ref_arg(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn safe_config_contains_required_pairs() {
        let c = safe_config(std::path::Path::new("/x/hooks"));
        for needle in [
            "core.fsmonitor=false",
            "core.hooksPath=/x/hooks",
            "protocol.ext.allow=never",
            "log.showSignature=false",
        ] {
            assert!(
                c.windows(2).any(|w| w[0] == "-c" && w[1] == needle),
                "{needle}"
            );
        }
    }

    #[test]
    fn safe_config_does_not_override_ssh_command() {
        let c = safe_config(std::path::Path::new("/x/hooks"));
        assert!(!c.iter().any(|s| s.contains("sshCommand")));
        assert_eq!(c.len() % 2, 0);
    }

    #[test]
    fn parse_version_without_patch() {
        assert_eq!(parse_version("git version 2.36"), Some((2, 36, 0)));
    }

    #[test]
    fn stderr_is_redacted_collapsed_and_cut() {
        let r = Redactor::new(&[], &[]);
        let raw = format!(
            "fatal: unable to access 'https://ghp_{}@h/x':\n\n   {}",
            "0".repeat(36),
            "z".repeat(500)
        );
        let s = sanitize_stderr(&r, raw.as_bytes());
        assert!(!s.contains("ghp_0"), "{s}");
        assert!(!s.contains('\n'));
        assert!(s.chars().count() <= 240);
    }

    #[test]
    fn blocked_keys_match_case_insensitively() {
        for key in [
            "filter.lfs.clean",
            "Filter.LFS.Smudge",
            "filter.x.process",
            "gpg.program",
            "gpg.ssh.program",
            "core.hooksPath",
            "core.pager",
            "gpg.openpgp.program",
            "gpg.ssh.defaultKeyCommand",
            "core.editor",
            "core.Editor",
            "sequence.editor",
            "hook.x.command",
            "hook.x.event",
            "core.worktree",
            "diff.external",
            "diff.word.textconv",
            "diff.x.command",
            "merge.x.driver",
            "credential.helper",
            "credential.https://h.example.helper",
            "core.sshCommand",
            "core.gitProxy",
            "remote.origin.uploadpack",
            "remote.origin.receivepack",
            "include.path",
            "includeIf.gitdir:/x/.path",
            "trailer.x.cmd",
            "trailer.x.command",
            "interactive.diffFilter",
            "difftool.x.path",
            "mergetool.x.path",
            "gc.recentObjectsHook",
            "difftool.x.cmd",
            "lfs.extension.x.clean",
            "lfs.extension.x.smudge",
            "lfs.customtransfer.x.path",
            "lfs.standalonetransferagent",
        ] {
            assert!(is_blocked_key(key), "{key}");
        }
    }

    #[test]
    fn allowlist_accepts_common_safe_keys_case_insensitively() {
        for key in [
            "core.repositoryformatversion",
            "core.fileMode",
            "core.AutoCRLF",
            "core.bare",
            "core.fsmonitor",
            "extensions.worktreeConfig",
            "extensions.partialClone",
            "remote.origin.url",
            "remote.my.fork.pushurl",
            "remote.origin.pruneTags",
            "branch.main.remote",
            "branch.feature.x.merge",
            "branch.main.vscode-merge-base",
            "user.name",
            "user.email",
            "init.defaultBranch",
            "push.autoSetupRemote",
            "lfs.repositoryformatversion",
            "submodule.sub.url",
            "submodule.sub.active",
            "color.ui",
            "color.diff.new",
            "advice.detachedHead",
        ] {
            assert!(is_allowed_key(key), "{key}");
        }
    }

    #[test]
    fn allowlist_rejects_everything_else() {
        for key in [
            // known dangerous
            "filter.lfs.clean",
            "filter.lfs.required",
            "lfs.extension.x.clean",
            "lfs.extension.x.priority",
            "lfs.customtransfer.x.path",
            "lfs.standalonetransferagent",
            "lfs.url",
            "gpg.program",
            "gpg.ssh.program",
            "core.hooksPath",
            "core.pager",
            "commit.gpgsign",
            "tag.gpgsign",
            "gpg.format",
            "user.signingkey",
            "core.editor",
            "core.sshCommand",
            "core.worktree",
            "hook.x.command",
            "include.path",
            "alias.st",
            "alias.x",
            "submodule.sub.update",
            "submodule.sub.ignore",
            "credential.helper",
            "http.proxy",
            "url.x.insteadof",
            "gui.editor",
            "guitool.x.cmd",
            "diff.external",
            "remote.origin.uploadpack",
            "remote.origin.proxy",
            // unknown or malformed
            "totally.unknown",
            "noperiod",
            "core.",
            ".bare",
            // right variable, wrong shape of the key
            "core.sub.bare",
            "remote.url",
            "user.sub.name",
        ] {
            assert!(!is_allowed_key(key), "{key}");
        }
    }

    fn listing(entries: &[(&str, &str, &str)]) -> Vec<u8> {
        let mut out = Vec::new();
        for (scope, origin, kv) in entries {
            for part in [scope, origin, kv] {
                out.extend_from_slice(part.as_bytes());
                out.push(0);
            }
        }
        out
    }

    #[test]
    fn only_repository_scopes_are_checked_and_only_allowlisted_keys_pass() {
        let r = Redactor::new(&[], &[]);
        let bytes = listing(&[
            (
                "system",
                "file:/etc/gitconfig",
                "filter.lfs.clean\ngit-lfs clean",
            ),
            (
                "global",
                "file:/home/u/.gitconfig",
                "filter.lfs.smudge\ngit-lfs smudge",
            ),
            ("command", "command line:", "core.hooksPath\n/x"),
            (
                "local",
                "file:/r/.git/config",
                "filter.x.clean\nprog --a\nb",
            ),
            (
                "worktree",
                "file:/r/.git/config.worktree",
                "core.editor\nvim",
            ),
            (
                "local",
                "file:/r/.git/modules/sub/config",
                "hook.y.command\nz",
            ),
            ("local", "file:/r/.git/config", "user.name\nt"),
            ("local", "file:/r/.git/config", "core.bare"),
            (
                "local",
                "file:/r/.git/config",
                "remote.origin.url\nhttps://h/x",
            ),
            ("local", "file:/r/.git/config", "some.unknown\nv"),
            ("local", "file:/r/.git/config", "alias.x\n!sh -c y"),
        ]);
        let hits = untrusted_entries(&bytes, &r, None, None, Path::new("/"));
        let got: Vec<(&str, UntrustedReason)> =
            hits.iter().map(|h| (h.key.as_str(), h.reason)).collect();
        assert_eq!(
            got,
            [
                ("filter.x.clean", UntrustedReason::RunsProgram),
                ("core.editor", UntrustedReason::RunsProgram),
                ("hook.y.command", UntrustedReason::RunsProgram),
                ("some.unknown", UntrustedReason::NotAllowed),
                ("alias.x", UntrustedReason::NotAllowed),
            ]
        );
        // values never appear in the entries
        assert!(hits.iter().all(|h| !h.origin.contains("prog")));
        let msg = GitError::UntrustedRepoConfig(hits).to_string();
        assert!(
            msg.contains("some.unknown") && msg.contains("allowlist"),
            "{msg}"
        );
        assert!(!msg.contains("!sh"), "{msg}");
    }

    #[test]
    fn submodule_label_is_redacted() {
        let r = Redactor::new(&[], &[]);
        let token = format!("ghp_{}", "0".repeat(36));
        let bytes = listing(&[("local", "file:/r/config", "hook.y.command\nz")]);
        let hits = untrusted_entries(
            &bytes,
            &r,
            Some(&format!("mods/{token}")),
            None,
            Path::new("/"),
        );
        assert_eq!(hits.len(), 1);
        assert!(
            !hits[0]
                .submodule
                .clone()
                .unwrap_or_default()
                .contains("ghp_0"),
            "{hits:?}"
        );
    }

    #[test]
    fn core_worktree_must_resolve_to_the_expected_directory() {
        let r = Redactor::new(&[], &[]);
        let tmp = std::env::temp_dir().join(format!("agentdock-wt-test-{}", std::process::id()));
        let work = tmp.join("super").join("sub");
        let gitdir = tmp.join("super").join(".git").join("modules").join("sub");
        std::fs::create_dir_all(&work).unwrap();
        std::fs::create_dir_all(&gitdir).unwrap();
        let origin = format!("file:{}", gitdir.join("config").display());
        let rel = "../../../sub"; // what git writes: relative to the git dir
        let entries = |value: &str| {
            let kv = format!("core.worktree\n{value}");
            listing(&[("local", origin.as_str(), kv.as_str())])
        };
        assert!(untrusted_entries(&entries(rel), &r, None, Some(&work), &tmp).is_empty());
        let abs = work.display().to_string();
        assert!(untrusted_entries(&entries(&abs), &r, None, Some(&work), &tmp).is_empty());
        // elsewhere, the parent, or no expected directory: refused
        let other = tmp.join("super").display().to_string();
        for (value, expected) in [
            (other.as_str(), Some(&work)),
            ("../../..", Some(&work)),
            (rel, None),
        ] {
            let hits = untrusted_entries(
                &entries(value),
                &r,
                None,
                expected.map(|p| p.as_path()),
                &tmp,
            );
            assert_eq!(hits.len(), 1, "{value}");
            assert_eq!(hits[0].reason, UntrustedReason::WorktreeMismatch);
        }
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn gitlink_reader_keeps_only_mode_160000() {
        let mut input = Vec::new();
        for i in 0..5000 {
            input.extend_from_slice(format!("100644 {i:040} 0\tdir/file{i}.txt\0").as_bytes());
            if i % 1000 == 0 {
                input.extend_from_slice(format!("160000 {i:040} 0\tmods/sub{i}\0").as_bytes());
            }
        }
        // far more than the cap overall, but only the 5 gitlinks are kept
        let kept = read_gitlinks(&input[..], 4096).await.unwrap();
        let text = String::from_utf8(kept).unwrap();
        assert_eq!(text.matches("160000 ").count(), 5, "{text}");
        assert!(!text.contains("100644"));
        // too many gitlinks for the cap -> error, not silent truncation
        let many: Vec<u8> = (0..100)
            .flat_map(|i| format!("160000 {i:040} 0\tm/s{i}\0").into_bytes())
            .collect();
        assert!(matches!(
            read_gitlinks(&many[..], 512).await,
            Err(GitError::OutputTooLarge)
        ));
    }

    #[test]
    fn global_flags_are_allow_listed() {
        for ok in [
            vec!["status"],
            vec!["--no-optional-locks", "status"],
            vec!["--no-pager", "--literal-pathspecs", "log"],
            vec!["log", "-c", "x"], // after the subcommand: the subcommand's own option
        ] {
            assert!(validate_args(&ok).is_ok(), "{ok:?}");
        }
        for bad in [
            vec!["-c", "core.fsmonitor=x", "status"],
            vec!["--config-env=a=B", "status"],
            vec!["--exec-path=/x", "status"],
            vec!["--git-dir=/x", "status"],
            vec!["--work-tree=/x", "status"],
            vec!["--namespace=x", "status"],
            vec!["--super-prefix=x", "status"],
            vec!["-C", "/x", "status"],
            vec!["--no-pager", "-c", "a=b", "status"],
            vec!["status", "a\0b"],
        ] {
            assert!(
                matches!(validate_args(&bad), Err(GitError::BadArgument)),
                "{bad:?}"
            );
        }
    }

    #[test]
    fn remote_urls_are_limited_to_network_forms() {
        for ok in [
            "https://github.com/a/b.git",
            "HTTPS://example.com/x",
            "ssh://git@host/x",
            "git://host/x",
            "git@github.com:a/b.git",
            "host:path/x",
        ] {
            assert!(url_is_remote(ok), "{ok}");
        }
        for bad in [
            "",
            "/tmp/bare.git",
            "../bare.git",
            "C:/bare.git",
            "C:\\bare.git",
            "file:///tmp/x",
            "ext::sh -c x",
            "fd::3",
            "\\\\host\\share\\x",
            "//host/share/x",
            "-oProxyCommand=x",
            "ssh://-oProxyCommand=x/x",
            "https://",
            "https://host/a b",
            "unknown://host/x",
        ] {
            assert!(!url_is_remote(bad), "{bad}");
        }
    }

    #[test]
    fn local_remote_url_is_refused_without_printing_the_value() {
        let r = Redactor::new(&[], &[]);
        for (kv, value) in [
            ("remote.origin.url", "/secret/path-xyz/bare.git"),
            ("remote.origin.pushurl", "file:///secret/path-xyz/bare.git"),
            ("submodule.m.url", "../secret-path-xyz"),
        ] {
            let (key, v) = (kv, value);
            let bytes = listing(&[("local", "file:/r/config", &format!("{key}\n{v}"))]);
            let hits = untrusted_entries(&bytes, &r, None, None, Path::new("/"));
            assert_eq!(hits.len(), 1, "{kv}");
            assert_eq!(hits[0].reason, UntrustedReason::UnsafeUrl);
            assert!(!format!("{hits:?}").contains("secret"), "{hits:?}");
        }
        let ok = listing(&[(
            "local",
            "file:/r/config",
            "remote.origin.url\nhttps://github.com/a/b.git",
        )]);
        assert!(untrusted_entries(&ok, &r, None, None, Path::new("/")).is_empty());
        // `url.*` rewrites are not on the allowlist: refused.
        let rewrite = listing(&[(
            "local",
            "file:/r/config",
            "url./tmp/x/.insteadof\nhttps://github.com/",
        )]);
        assert_eq!(
            untrusted_entries(&rewrite, &r, None, None, Path::new("/")).len(),
            1
        );
    }

    #[test]
    fn keys_are_redacted_in_errors_and_debug() {
        let r = Redactor::new(&[], &[]);
        let token = format!("ghp_{}", "a1".repeat(18));
        let keys = [
            format!("url.https://{token}@github.com/.insteadOf"),
            "http.https://alice:hunter2pw@host/.extraheader".to_string(),
            "credential.https://bob:s3cretpw@host.helper".to_string(),
            "remote.https://carol:p4sswd@host.pushurl".to_string(),
            "lfs.https://dave:t0kenpw@host/.locksverify".to_string(),
        ];
        for key in &keys {
            let bytes = listing(&[("local", "file:/r/config", &format!("{key}\nv"))]);
            let hits = untrusted_entries(&bytes, &r, None, None, Path::new("/"));
            assert_eq!(hits.len(), 1, "{key}");
            let both = format!("{hits:?} {}", GitError::UntrustedRepoConfig(hits.clone()));
            for secret in [
                &token[..],
                "hunter2pw",
                "s3cretpw",
                "p4sswd",
                "t0kenpw",
                "alice:",
            ] {
                assert!(!both.contains(secret), "{secret} in {both}");
            }
        }
    }

    #[test]
    fn unc_core_worktree_value_is_refused_by_the_value_check() {
        // Unit level only: `worktree_matches` returns before `canonicalize`, so this code never
        // asks Windows to resolve the share. It says nothing about what git itself reads while
        // it discovers the repository (see the module docs, residual risk).
        assert!(is_unc_like("\\\\host\\share"));
        assert!(is_unc_like("//host/share"));
        assert!(!is_unc_like("/tmp/x"));
        assert!(!is_unc_like("C:\\x"));
        let start = std::time::Instant::now();
        for v in [
            "\\\\10.255.255.1\\share\\x",
            "//10.255.255.1/share/x",
            "/\\10.255.255.1/x",
        ] {
            assert!(!worktree_matches(
                "file:/r/config",
                Some(v),
                Some(Path::new("/r")),
                Path::new("/")
            ));
        }
        assert!(start.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn protect_keys_only_accept_true_and_new_tool_keys_pass() {
        let r = Redactor::new(&[], &[]);
        let one = |kv: &str| {
            untrusted_entries(
                &listing(&[("local", "file:/r/config", kv)]),
                &r,
                None,
                None,
                Path::new("/"),
            )
        };
        for ok in [
            "core.protectNTFS\ntrue",
            "core.protectHFS\nTrue",
            "lfs.https://example.com/a.git/info/lfs.access\nbasic",
            "gui.wmstate\nzoomed",
            "branch.main.github-pr-owner-number\na#b#1",
            "maintenance.strategy\nincremental",
        ] {
            assert!(one(ok).is_empty(), "{ok}");
        }
        for bad in [
            "core.protectNTFS\nfalse",
            "core.protectHFS\n0",
            "core.protectNTFS",
        ] {
            let hits = one(bad);
            assert_eq!(hits.len(), 1, "{bad}");
            assert_eq!(hits[0].reason, UntrustedReason::UnsafeValue);
        }
    }

    #[test]
    fn safe_config_disables_local_and_ext_transports() {
        let c = safe_config(Path::new("/h"));
        assert!(c.iter().any(|x| x == "protocol.file.allow=never"), "{c:?}");
        assert!(c.iter().any(|x| x == "protocol.ext.allow=never"), "{c:?}");
    }

    fn one(kv: &str) -> Vec<UntrustedConfig> {
        let r = Redactor::new(&[], &[]);
        untrusted_entries(
            &listing(&[("local", "file:/r/config", kv)]),
            &r,
            None,
            None,
            Path::new("/"),
        )
    }

    #[test]
    fn values_must_have_the_declared_type() {
        // accepted
        for ok in [
            "branch.main.remote\norigin",
            "branch.main.remote\nmy-fork.2",
            "branch.main.remote\nhttps://example.com/x.git",
            "branch.main.pushremote\ngit@github.com:a/b.git",
            "core.autocrlf\ninput",
            "core.filemode\nfalse",
            "core.filemode",
            "core.repositoryformatversion\n0",
            "http.postBuffer\n524288000",
            "http.postBuffer\n500m",
            "core.commentChar\n;",
            "core.commentChar\nauto",
            "core.fscache\ntrue",
            "core.preloadindex\ntrue",
            "rerere.enabled\ntrue",
            "fetch.writeCommitGraph\ntrue",
            "feature.manyFiles\ntrue",
            "maintenance.auto\nfalse",
            "gc.auto\n0",
            "user.name\nÄrger Müller",
            "remote.origin.fetch\n+refs/heads/*:refs/remotes/origin/*",
            "extensions.partialClone\norigin",
            "color.diff.new\ngreen bold",
            "submodule.active\n.",
            "pager.log\nfalse",
            "core.fsmonitor\nfalse",
        ] {
            assert!(one(ok).is_empty(), "{ok}: {:?}", one(ok));
        }
        // refused: a name that is really a helper, a path or a URL of another kind
        for (bad, reason) in [
            (
                "branch.main.remote\nrvhelper::x",
                UntrustedReason::UnsafeUrl,
            ),
            (
                "branch.main.remote\nrvhelper://host/x",
                UntrustedReason::UnsafeUrl,
            ),
            (
                "branch.main.pushremote\nrvhelper::x",
                UntrustedReason::UnsafeUrl,
            ),
            (
                "branch.main.remote\n/tmp/bare.git",
                UntrustedReason::UnsafeUrl,
            ),
            ("branch.main.remote\n../bare", UntrustedReason::UnsafeUrl),
            ("branch.main.remote\n.", UntrustedReason::UnsafeUrl),
            (
                "branch.main.remote\nfile:///tmp/x",
                UntrustedReason::UnsafeUrl,
            ),
            ("branch.main.remote", UntrustedReason::UnsafeUrl),
            ("core.autocrlf\nmaybe", UntrustedReason::UnsafeValue),
            ("core.filemode\nmaybe", UntrustedReason::UnsafeValue),
            ("http.postBuffer\nbig", UntrustedReason::UnsafeValue),
            ("core.commentChar\nab", UntrustedReason::UnsafeValue),
            (
                "core.fsmonitor\n/usr/bin/evil",
                UntrustedReason::UnsafeValue,
            ),
            ("pager.log\nless -F", UntrustedReason::UnsafeValue),
            ("remote.origin.fetch\n//host/x", UntrustedReason::UncPath),
            (
                "extensions.partialClone\nrvhelper::x",
                UntrustedReason::UnsafeValue,
            ),
            ("branch.main.merge\n-x", UntrustedReason::UnsafeValue),
            ("color.ui\nsh -c x;", UntrustedReason::UnsafeValue),
        ] {
            let hits = one(bad);
            assert_eq!(hits.len(), 1, "{bad}");
            assert_eq!(hits[0].reason, reason, "{bad}");
            assert!(!format!("{hits:?}").contains("rvhelper"), "{hits:?}");
        }
    }

    #[test]
    fn signing_settings_are_global_only() {
        for kv in [
            "user.signingkey\nABCDEF",
            "commit.gpgsign\ntrue",
            "tag.gpgsign\nfalse",
            "gpg.format\nssh",
        ] {
            let hits = one(kv);
            assert_eq!(hits.len(), 1, "{kv}");
            assert_eq!(hits[0].reason, UntrustedReason::GlobalOnly, "{kv}");
        }
        // hooksPath / pager: path or command values
        for kv in ["core.hooksPath\n.husky/_", "core.pager\nless"] {
            assert_eq!(one(kv)[0].reason, UntrustedReason::RunsProgram, "{kv}");
        }
    }

    #[test]
    fn every_unc_spelling_is_refused_whatever_the_key() {
        for v in [
            "\\\\host\\share\\x",
            "//host/share/x",
            "/\\host/share",
            "\\/host/share",
            "\\\\?\\UNC\\host\\share",
            "\\\\.\\pipe\\agentdock",
            "//./pipe/agentdock",
        ] {
            assert!(is_unc_like(v), "{v}");
            for key in ["user.signingkey", "user.name", "core.worktree", "alias.x"] {
                let hits = one(&format!("{key}\n{v}"));
                assert_eq!(hits.len(), 1, "{key} {v}");
                assert_eq!(hits[0].reason, UntrustedReason::UncPath, "{key} {v}");
            }
        }
        for v in ["/tmp/x", "C:\\x", "C:/x", "a//b", "\\x"] {
            assert!(!is_unc_like(v), "{v}");
        }
    }

    #[test]
    fn userinfo_is_masked_in_keys_of_any_section() {
        let r = Redactor::new(&[], &[]);
        let token = format!("ghp_{}", "b2".repeat(18));
        for key in [
            format!("url.https://{token}@github.com/.insteadOf"),
            "url.https://alice:pa/ss/word@host/.insteadOf".to_string(),
            "includeIf.hasconfig:remote.*.url:https://bob:s3cr3t@host/**.path".to_string(),
            "foo.https://carol:p4ss@host/bar.baz".to_string(),
            "alias.dave:t0k3n@host".to_string(),
            "odd.git@host:path.x".to_string(),
        ] {
            let shown = display_key(&key, &r);
            for secret in [
                &token[..],
                "alice",
                "pa/ss",
                "word@",
                "bob",
                "s3cr3t",
                "carol",
                "p4ss",
                "dave",
                "t0k3n",
                "git@",
            ] {
                assert!(!shown.contains(secret), "{secret} in {shown} (from {key})");
            }
            assert!(shown.contains("***"), "{shown}");
        }
        // without userinfo nothing changes
        assert_eq!(display_key("remote.origin.url", &r), "remote.origin.url");
        assert_eq!(
            display_key("http.https://host/.extraheader", &r),
            "http.https://host/.extraheader"
        );
    }

    #[test]
    fn url_forms_are_checked_part_by_part() {
        for ok in [
            "ssh://[::1]/x",
            "ssh://git@[2001:db8::1]:2222/x",
            "git+ssh://host/x",
            "ssh+git://host/x",
            "https://user@host:8443/x",
            "[::1]:path",
            "git@[::1]:path",
        ] {
            assert!(url_is_remote(ok), "{ok}");
        }
        for bad in [
            "http://host/x",
            "ssh://host:abc/x",
            "ssh://host:/x",
            "ssh://-oProxyCommand=x@host/x",
            "ssh://user@-host/x",
            "-oProxyCommand=x@host:path",
            "-host:path",
            "ssh://[::1/x",
            "ssh://ho$t/x",
            "ssh://host:99999999/x",
            "ftp://host/x",
        ] {
            assert!(!url_is_remote(bad), "{bad}");
        }
    }

    fn tmp_repo() -> (tempfile::TempDir, PathBuf) {
        let t = tempfile::Builder::new().prefix("pc").tempdir().unwrap();
        let w = t.path().join("w");
        std::fs::create_dir_all(w.join(".git").join("objects").join("info")).unwrap();
        (t, w)
    }

    fn layout_err(r: Result<Vec<PathBuf>, GitError>) -> &'static str {
        match r {
            Err(GitError::UnsafeRepoLayout(what)) => what,
            other => panic!("expected UnsafeRepoLayout, got {other:?}"),
        }
    }

    #[test]
    fn layout_files_with_unc_or_foreign_paths_are_refused_before_git() {
        // plain repository: fine, and the watch list covers files that do not exist yet
        let (_t, w) = tmp_repo();
        let watch = precheck_layout(&w).unwrap();
        assert!(
            watch.contains(&w.join(".git").join("config.worktree")),
            "{watch:?}"
        );
        assert!(!w.join(".git").join("config.worktree").exists());

        let alt = w
            .join(".git")
            .join("objects")
            .join("info")
            .join("alternates");
        for (value, ok) in [
            ("\\\\host\\share\\objects", false),
            ("//host/share/objects", false),
            ("\\\\.\\pipe\\x\\objects", false),
            ("/\\host/x", false),
            ("/somewhere/else/objects", false),
            ("C:\\somewhere\\else\\objects", false),
            ("../../../other/objects", false),
            ("../pack", true),
        ] {
            std::fs::write(&alt, format!("{value}\n")).unwrap();
            let r = precheck_layout(&w);
            if ok {
                assert!(r.is_ok(), "{value}: {r:?}");
            } else {
                assert_eq!(layout_err(r), "objects/info/alternates", "{value}");
            }
        }
        std::fs::remove_file(&alt).unwrap();

        // commondir
        let cd = w.join(".git").join("commondir");
        for value in ["\\\\host\\share\\.git", "//host/share/.git", "/\\h/x"] {
            std::fs::write(&cd, value).unwrap();
            assert_eq!(layout_err(precheck_layout(&w)), "commondir", "{value}");
        }
        std::fs::write(&cd, "/plain/elsewhere").unwrap();
        assert_eq!(layout_err(precheck_layout(&w)), "commondir");
        std::fs::write(&cd, ".").unwrap();
        assert!(precheck_layout(&w).is_ok());
    }

    #[test]
    fn gitfile_values_are_checked_with_both_separators_and_case() {
        let t = tempfile::Builder::new().prefix("gf").tempdir().unwrap();
        let w = t.path().join("w");
        std::fs::create_dir_all(&w).unwrap();
        let store = t.path().join("w").join("store");
        std::fs::create_dir_all(&store).unwrap();
        let gf = w.join(".git");
        for bad in [
            "\\\\host\\share\\x",
            "//host/share/x",
            "/\\host/x",
            "\\\\.\\pipe\\x",
            "\\\\?\\UNC\\host\\share\\x",
            "/definitely/not/here",
            "../../outside",
        ] {
            std::fs::write(&gf, format!("gitdir: {bad}\n")).unwrap();
            assert_eq!(layout_err(precheck_layout(&w)), ".git file", "{bad}");
        }
        std::fs::write(&gf, "no prefix\n").unwrap();
        assert_eq!(layout_err(precheck_layout(&w)), ".git file");
        // inside the work tree: relative, absolute, other separator, other case (Windows)
        std::fs::write(&gf, "gitdir: store\n").unwrap();
        assert!(precheck_layout(&w).is_ok());
        let abs = store.to_string_lossy().into_owned();
        std::fs::write(&gf, format!("gitdir: {abs}\n")).unwrap();
        assert!(precheck_layout(&w).is_ok());
        let flipped = abs.replace('\\', "/");
        std::fs::write(&gf, format!("gitdir: {flipped}\n")).unwrap();
        assert!(precheck_layout(&w).is_ok());
        if cfg!(windows) {
            std::fs::write(&gf, format!("gitdir: {}\n", abs.to_uppercase())).unwrap();
            assert!(precheck_layout(&w).is_ok(), "case-insensitive on Windows");
        }
        // a linked-worktree / submodule shaped location elsewhere is fine
        std::fs::write(&gf, "gitdir: /main/.git/worktrees/x\n").unwrap();
        assert!(precheck_layout(&w).is_ok());
        std::fs::write(&gf, "gitdir: ../.git/modules/sub\n").unwrap();
        assert!(precheck_layout(&w).is_ok());
    }

    #[test]
    fn lexical_components_handle_prefixes_and_dots() {
        assert_eq!(comps("a/b/../c"), comps("a\\c"));
        assert_eq!(comps("//?/C:/x/y"), comps("C:\\x\\y"));
        assert_eq!(comps("./a//b/"), vec!["a".to_string(), "b".to_string()]);
        assert!(is_abs_str("C:\\x") && is_abs_str("/x") && !is_abs_str("x/y"));
    }
}
