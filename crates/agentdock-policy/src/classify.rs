//! Operation classification (P4-2, issue #8, ADR-0002 APR-1..APR-11, TR-3).
//!
//! [`classify_permission`] turns an ACP `session/request_permission` `toolCall` into the
//! contract's [`PolicyClass`] and checks every path it names with the P4-1 workspace scope.
//! It looks only at `kind`, `rawInput` (the command) and `locations`; the agent-written `title` is
//! used for the approval fingerprint and never for the class.
//!
//! # How a command is classified
//!
//! **Round 5 principle (supported surface reduced).** A command gets `read_only`, `command` or
//! `workspace_edit` only when the program name lookup, the argument splitting, the working
//! directory and the program that runs are all certain from the text. Anything static analysis
//! cannot settle is [`PolicyClass::Unclassified`], for a user to approve; usability regressions
//! are accepted for that. In particular:
//!
//! * `command` means **running workspace code** (a build script, a test, a Git hook, a cargo
//!   alias can run anything). `command` may have allow rules, but the UI must say that it
//!   equals running workspace code; auto-approving `workspace_edit` and `command` together
//!   equals arbitrary program execution (an owner decision, round 7). `config_write` writes
//!   configuration that later runs programs. This classifier does not decide who may approve
//!   it: P4-3 (#113) is to make `config_write` user-only (no allow rules), and nothing here
//!   prevents an allow rule before that. Round 8: an ACP edit, delete or move of protected
//!   configuration is `unclassified`, so `config_write` comes only from shell commands (`git
//!   config` and `git remote` changes, `gh auth|config|alias|extension`, `cd` into protected
//!   configuration).
//! * A program named by a path (`./x`, `/usr/bin/git`, `C:\x\git.exe`), a batch file, a
//!   package runner (`npx`, `npm exec`, `pnpm dlx`, `yarn dlx`, `bunx`, `uvx`, `uv run`,
//!   `poetry run`, `pipx run`, `cross-env`, ...) and anything handed to cmd (`cmd /c`, `/k`) is
//!   `unclassified`: the cmd dialect is no longer read.
//! * On Windows a top-level command string with a cmd special character (`& | < > ^ %`) or an
//!   unpaired `"` is `unclassified` (it is not known which agents hand the string to cmd).
//! * git options that pick another repository or configuration (`-C`, `--git-dir`,
//!   `--work-tree`, `--bare`, `-c`, `--config-env`, `--exec-path`) are `unclassified`; history
//!   rewrites (`rebase`, `reset`, `commit --amend`, `pull --rebase`, `replace`, `update-ref`,
//!   `filter-branch`) are `destructive_command` (owner-changeable conservative default).
//! * PowerShell syntax that is not fully modelled (commas, arrays, subexpressions, arguments
//!   that Windows PowerShell 5.1 and pwsh 7 pass to a native program differently) and every
//!   `powershell` / `pwsh` parameter outside a short list are `unclassified`.
//!
//! **Round 6 principle (exact shapes).** A low class is given only to the exact shapes listed
//! for a program. Whatever would need another language or interpreter to be simulated (a sed
//! script, shell glob expansion, curl URL templates, git refspec wildcards) is `unclassified`;
//! it is no longer simulated. In particular:
//!
//! * A segment that is not `read_only` and has a word with an unquoted wildcard (POSIX), any
//!   wildcard character (PowerShell, whose cmdlets expand `-Path` wildcards even when
//!   quoted), or a redirection target with a wildcard is `unclassified`
//!   (`cp x .gi[t]/confi[g]`).
//! * `sed` is `read_only` for `sed -n Np` / `N,Mp` / `N,$p` and `sed Nq` only; everything else
//!   (`-i` included) is `unclassified`. `curl`, `wget`, `gh run|release download` are
//!   `unclassified`. `git fetch` is `command` only as `git fetch [remote]`; `git switch`
//!   (other than `-c NAME`) and `git clone` are `unclassified`.
//! * On Windows, [`classify_permission`] checks the working directory (after `cd`) for a file
//!   named like each program (`git.bat`, `git.exe`, ... for every `PATHEXT` extension): cmd
//!   and `CreateProcess` find it before `PATH`. One is `unclassified`. ([`classify_command`]
//!   has no file system and does not check.)
//! * `cd` into protected configuration (`.git`, `.github`, ...) is `config_write`: a persistent
//!   shell keeps that directory for later calls (P4-3 must track the cwd across calls).
//! * A command `rawInput` with a field outside a short list (`args`, `argv`, `env`, ...) is
//!   `unclassified`. More than [`MAX_CHECKED_PATHS`] paths is `unclassified` at once, before
//!   any file system check.
//!
//! **Round 7 principle (shell commands never edit; tiny exact tables).** This supersedes the
//! earlier rounds where they differ:
//!
//! * A shell command (`kind: execute`, `rawInput.command`) is **never** `workspace_edit`. One that
//!   writes, moves, copies, links, creates or deletes a path (or redirects into a file) is
//!   `unclassified`, unless its class is already `destructive_command`. `workspace_edit` comes
//!   only from ACP edit / delete / move tools with `locations` (and no command): every location
//!   and every move destination (`destination`, `newPath`, `new_path`, `target`; sources are
//!   deletes; any other move field is `unclassified`) must be allowed by P4-1 and pass the
//!   protected-path check, which covers `.git` and `.github` themselves.
//! * `read_only` is kept only for the programs of `READ_TABLE` (`ls`, `cat`, `head`, `tail`,
//!   `wc`, `rg`, `grep`, `find` without actions, `pwd`, `echo`, the listed `sed` shapes,
//!   `Get-Content`, `Get-ChildItem`, `Select-String`, `cd`) and `git status|diff|log|show`
//!   (no `--no-index`). `env`, `printenv`, `set`, `gh`, `git ls-remote`, `git help` are
//!   `unclassified`.
//! * `command` is kept only for build and test tools (`COMMAND_TABLE`: `cargo
//!   build|check|test|clippy`, `cargo fmt --check`, `npm|pnpm|yarn test`, `npm|pnpm|yarn run
//!   <script>`, `pytest`, `python -m pytest`, `go test`, `make`, `dotnet build|test`, each with
//!   its exact shapes). Any other change to git state below `git_push` (`add`, `rm`, `mv`,
//!   `commit`, `branch`, `worktree`, `remote`, `pull`, `fetch`, `submodule`, `checkout`,
//!   `switch`, `stash`, `restore`, `tag`, `init`) is `unclassified`; `git config` writes stay
//!   `config_write`; history rewrites and ref deletions (`git worktree add -B`, `git remote
//!   prune`, `--prune`, `git submodule update --force|--rebase`) are `destructive_command`.
//! * An unquoted word starting with `=` (zsh `=cmd`) or a `~` after `=` / `:` is `unclassified`.
//! * `rawInput` working directories (`cwd`, `workdir`, Gemini's `dir_path`) that disagree, and
//!   `dangerouslyDisableSandbox: true` (Claude Code), are `unclassified`. A path over
//!   [`MAX_PATH_BYTES`] bytes or [`MAX_PATH_COMPONENTS`] components is `unclassified` before
//!   P4-1 sees it. A program of the same name in a `PATH` directory inside the workspace
//!   (`.venv/bin`, `node_modules/.bin`) is `unclassified`; `PATHEXT` comes from the environment.
//! * Known limitation: when the agent can write `.git/config` (or another git configuration),
//!   a `read_only` git command can still run a program through `core.fsmonitor`,
//!   `diff.external`, a textconv driver or `uploadpack`. This classifier relies on P5 not
//!   using `acceptEdits` or bypass modes, on P4-3 comparing a configuration hash before it
//!   auto-approves a git command, and on P5 passing `core.fsmonitor=false` and
//!   `safe.bareRepository=explicit` to git.
//!
//! **Round 8 principle (character allowlist).** This supersedes the earlier rounds where they
//! differ:
//!
//! * A command string reaches the exact tables only when the whole string is words of ASCII
//!   letters, digits and `. _ / - = : @ + , %`, separated by single spaces ([`tokenize`]).
//!   Anything else (`$`, backticks, `< > | ; &`, quotes, `\`, brackets and braces,
//!   `* ? ~ ! #`, `^`, newlines, tabs, non-ASCII) is `unclassified`. Pipelines, `&&` chains,
//!   redirections, heredocs, quoting and globs are therefore all `unclassified`; nothing
//!   interprets them. Each element of the argv form (`rawInput.command` as an array) passes
//!   the same allowlist (no spaces, not empty).
//! * Every path that P4-1 does not `Allow` (an `Ask` as well as a `Deny`), from a command, a
//!   location or a `rawInput` field, makes the call `unclassified`, for every kind. P4-3 (#113)
//!   also treats `Ask` as needing approval.
//! * `workspace_edit` comes only from `kind` edit, delete or move with `locations`. `changes`
//!   or another write field (`content`, `new_string`, `edits`, `new_source`, `new_path`, a move
//!   destination or source) under any other kind is `unclassified`. Edit and delete `rawInput`
//!   fields are a list (`EDIT_FIELDS`); `new_path` is checked by P4-1 as a write.
//! * An ACP edit, delete or move of protected configuration ([`is_policy_file`]: `.git`,
//!   `.github`, and from round 8 `.claude/settings.json`, `.claude/settings.local.json`,
//!   `.mcp.json`, `.vscode/tasks.json`, `.vscode/settings.json`, `.envrc`,
//!   `.cargo/config.toml`, `.cargo/config`, `.npmrc`, `rust-toolchain.toml`, `rust-toolchain`)
//!   is `unclassified`, as a shell write already was.
//! * `xargs`, `grep -R`, `rg --follow` / `-L`, `find -L` / `-follow`, `git log|show|diff
//!   --format|--pretty` with `%G` (signature checks run gpg) or a pretty name that is not
//!   built in (it comes from configuration), `git diff` with two positionals and no `--` (git
//!   may compare them with an implied `--no-index`), a `git push` remote that is not a plain
//!   remote name (a URL or a path), and every `gh` usage that reads a local file
//!   (`--body-file`, `--input`, `--notes-file`, `--template`, `--recover`, `-F`, `-T`, `@file`
//!   values, release assets, `ssh-key|gpg-key add`) or is `gist`, `codespace` or
//!   `attestation` are `unclassified`. The positionals of `git status|diff|log|show`
//!   (revisions included, since they cannot be told from paths) and their file options (`-O`,
//!   `--orderfile`) go to P4-1 as reads.
//! * A relative `PATH` entry, or an empty one on a host other than Windows (both mean the
//!   working directory), is `unclassified` when a program is looked up.
//! * The bullets below that describe quoting, escapes, redirections, heredocs, globs, several
//!   segments per command line or the backslash form of a word describe earlier rounds; such
//!   input is now `unclassified` before any of it is read.
//!
//! * The command is split into segments ([`tokenize`]) and the class is the **maximum** over all
//!   segments, in the order of [`PolicyClass`] (least to most severe).
//! * A command string is parsed with POSIX quoting (the packet's rule). On
//!   [`Platform::Windows`] it is also parsed as PowerShell (agents there run commands through
//!   PowerShell) and the stricter class wins; this deviates from the packet's nesting row,
//!   which becomes `unclassified` on Windows (owner-approved, fail closed). Each POSIX word is
//!   also kept with its backslashes (how PowerShell and cmd would pass `C:\x\git.exe`), and the
//!   stricter class of the two forms wins. `powershell -Command` bodies are parsed as
//!   PowerShell.
//! * Wrappers are stripped (`sudo`, `env`, `nice`, `time`, `command`, `exec`, `nohup`,
//!   `timeout`, `xargs`, shell keywords such as `if` and `then`) and shells are unwrapped
//!   (`bash -c`, `powershell -Command` / `-EncodedCommand`, `find -exec`), at most
//!   [`MAX_UNWRAP_DEPTH`] levels.
//! * Anything that cannot be recovered (substitutions, expansions, unterminated quotes, input
//!   over [`MAX_INPUT_BYTES`], deeper nesting, unknown options of a wrapper or shell, a command
//!   that reads commands from standard input) is [`PolicyClass::Unclassified`], which only a user
//!   may approve. Nothing here ever turns a failure into `read_only` (APR-2, APR-7).
//! * Only a fully recognized command gets a low class (round 3). Before tokenizing, control
//!   characters, lone carriage returns, mixed line endings and non-ASCII outside quotes are
//!   `unclassified`; so is syntax a dialect does not model (PowerShell here-strings, a quote
//!   followed by more text, `&` / `.` before anything but a plain command, provider drives such
//!   as `alias:`; POSIX `read`, `printf -v`, `declare -n`, descriptor paths or standard input
//!   as a script). git, gh, rm / rmdir / del / rd / `Remove-Item`, cp / mv / copy / move /
//!   `Copy-Item` / `Move-Item`, sed and find are checked against positive option lists: an
//!   option outside the list, an ambiguous abbreviation or an argument form not understood is
//!   `unclassified`. Unlisted wrappers that run another command (`gsudo`, `strace`,
//!   `parallel`, `fd -x`, ...) are `unclassified`.
//! * Round 4 (stricter than the packet's "any other argv[0] → command", a conservative default
//!   the owner can change): **every** program is a positive list. Only listed programs whose
//!   subcommands and options pass their own lists get `read_only`, `workspace_edit` or
//!   `command`: read-only tools (`ls`, `cat`, `grep`, `rg`, `sed -n`, `jq`, `Get-Content`, ...),
//!   file writers whose output paths are all checked, and build / test tools (`cargo`,
//!   `npm|pnpm|yarn|bun test|run`, `pytest`, `python -m pytest`, `node --test`,
//!   `go build|test|vet`, `make`, `dotnet build|test`). Any other program, a command word with
//!   an unquoted wildcard, an unquoted glob that may expand to an option, an environment
//!   assignment outside a short list, a database client without a visible write, or more than
//!   `MAX_WORDS` words is `unclassified`.
//! * `del` on a directory and `Remove-Item` on a non-empty directory are destructive; that
//!   needs the file system, so [`classify_command`] makes them `unclassified` and
//!   [`classify_permission`] checks the target (a target that cannot be resolved is
//!   `unclassified`).
//! * The parser is one linear pass with an explicit state; no regex, no recursion on input
//!   content (APR-3). Recursion happens only per unwrap level and is bounded by the depth limit.
//!
//! # Limits (APR-11: defense in depth, not a guarantee)
//!
//! Classification is a heuristic over the text an agent shows before it acts. It cannot see
//! shell aliases and functions, Git aliases that shadow nothing (an unknown Git subcommand is
//! `unclassified` for that reason), repository configuration that changes what a command does
//! (for example a configured `+` push refspec or diff drivers), what workspace code does when a
//! listed tool runs it (`npm test`, `make`, `cargo build` scripts are `command`). (Round 8:
//! `xargs`, whose arguments are read at run time, is `unclassified`.) When an agent runs in
//! its own bypass mode it asks nothing, and nothing is classified.
//!
//! # Paths
//!
//! Path arguments of file commands (round 8: including the positionals and `-O` /
//! `--orderfile` of `git status|diff|log|show`, and `new_path` of an edit), `cd` targets,
//! `git -C`, `rawInput.cwd`
//! / `workdir`, `rawInput.file_path` / `path` / `notebook_path` / `paths[]`, the keys (and
//! `move_path`) of `rawInput.changes`, and every `locations[].path` are checked
//! with [`WorkspaceScope::check`]. A malformed field is `unclassified`. On Windows the paths are
//! the union of the POSIX and PowerShell readings. Relative paths
//! follow `cd` / `pushd` / `Set-Location` within the same command line (APR-4); an unknown
//! target (`cd`, `cd -`, `popd`, `~`) is `unclassified`. (Round 8: a command line is one
//! command, and redirections and globs are outside the allowlist.) Every path P4-1 does not
//! `Allow` makes the call `unclassified` (round 8). Writes to protected configuration
//! (anything under or named
//! `.git`, any file named `config`, `HEAD` or `commondir` (a directory with `objects` and `refs`
//! is a repository git may be pointed at), `.github/workflows/`, any `policy.json`, and link
//! targets among them) are at least [`PolicyClass::ConfigWrite`] (APR-9, APR-10); round 8:
//! from an ACP tool or with a path P4-1 resolves, `unclassified`. The decisions are returned
//! in [`Classification::paths`]; refusing on a `Deny` is P4-3's job. A `Delete` decision is P4-1's: see `path_scope` for links, `\\?\` prefixes and
//! TOCTOU.

use std::collections::HashSet;

use agentdock_core::ids::Sha256Hex;
use serde::Serialize;
use serde_json::Value;

use crate::path_scope::{PathIntent, ScopeDecision, ScopedPath, WorkspaceScope};

mod rules;
pub mod tokenize;

use tokenize::Dialect;
pub use tokenize::{split_segments, Segment};

/// Backend classification of an operation (schema `$defs.PolicyClass`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PolicyClass {
    // ordered from least to most severe; max() of segments wins
    ReadOnly,
    WorkspaceEdit,
    Command,
    ConfigWrite,
    ExternalWrite,
    PrWrite,
    GitPush,
    WorktreeRemove,
    BranchDelete,
    PrMerge,
    ForcePush,
    DestructiveCommand,
    Unclassified,
}

impl PolicyClass {
    /// pr_merge, force_push, branch_delete, worktree_remove, destructive_command, unclassified
    /// (schema PolicyClass): only a user may approve these.
    pub fn user_only(self) -> bool {
        matches!(
            self,
            Self::PrMerge
                | Self::ForcePush
                | Self::BranchDelete
                | Self::WorktreeRemove
                | Self::DestructiveCommand
                | Self::Unclassified
        )
    }

    /// Mapping to `OperationKind` when AgentDock itself would execute it (schema PolicyClass
    /// description). `PrWrite` → `None` (the caller picks pr_create / pr_update / pr_comment);
    /// `ForcePush` → `"destructive_command"`.
    pub fn operation_kind(self) -> Option<&'static str> {
        match self {
            Self::GitPush => Some("git_push"),
            Self::ExternalWrite => Some("external_write"),
            Self::PrMerge => Some("pr_merge"),
            Self::BranchDelete => Some("branch_delete"),
            Self::WorktreeRemove => Some("worktree_remove"),
            Self::DestructiveCommand | Self::ForcePush => Some("destructive_command"),
            Self::ReadOnly
            | Self::WorkspaceEdit
            | Self::Command
            | Self::ConfigWrite
            | Self::PrWrite
            | Self::Unclassified => None,
        }
    }
}

/// The operating system the command will run on. It decides which shells may run a top-level
/// command string (Windows: POSIX shells and PowerShell) and which path form is checked.
/// A parameter rather than `cfg!` so that every platform's rules are tested everywhere.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Platform {
    Unix,
    Windows,
}

impl Platform {
    /// The platform this binary was built for.
    pub fn host() -> Self {
        if cfg!(windows) {
            Self::Windows
        } else {
            Self::Unix
        }
    }

    fn top_dialects(self) -> &'static [Dialect] {
        match self {
            Self::Unix => &[Dialect::Posix],
            Self::Windows => &[Dialect::Posix, Dialect::PowerShell],
        }
    }
}

impl Default for Platform {
    fn default() -> Self {
        Self::host()
    }
}

/// Larger commands are `unclassified` (APR-2; Acpira's cap).
pub const MAX_INPUT_BYTES: usize = 16 * 1024;
/// More nested shells than this are `unclassified`.
pub const MAX_UNWRAP_DEPTH: u8 = 4;
/// At most this many paths are checked per tool call; more is `unclassified`.
pub const MAX_CHECKED_PATHS: usize = 256;
/// A longer path is `unclassified` before P4-1 or the file system sees it (round 7).
pub const MAX_PATH_BYTES: usize = 4096;
/// A path with more components is `unclassified` before P4-1 or the file system sees it.
pub const MAX_PATH_COMPONENTS: usize = 256;

/// Round 7: a path P4-1 is not asked about (too long or too deep).
fn path_too_large(raw: &str) -> bool {
    raw.len() > MAX_PATH_BYTES || raw.split(['/', '\\']).count() > MAX_PATH_COMPONENTS
}
/// More words than this in one command string are `unclassified` (keeps the rules, which look
/// at every word, within the time budget in debug builds).
const MAX_WORDS: usize = 4096;

/// The result of [`classify_permission`].
#[derive(Debug, Clone, PartialEq)]
pub struct Classification {
    pub class: PolicyClass,
    /// Short machine-made strings such as `"segment 2: git push --force"`. They name rules, never
    /// echo command text (which may contain secrets).
    pub reasons: Vec<String>,
    /// Every location and path argument, as checked (relative paths after `cd` handling), with
    /// the P4-1 decision.
    pub paths: Vec<(String, ScopeDecision)>,
    /// `acp_permission_fingerprint(toolCallId, title)`.
    pub fingerprint: Sha256Hex,
}

/// Per-level state while classifying.
#[derive(Debug, Clone, Default)]
pub(crate) struct Ctx {
    pub depth: u8,
    /// Directory that relative paths are resolved against, from `cd` and friends (relative to
    /// the caller's base when itself relative).
    pub prefix: Option<String>,
    /// The command reads a pipe, a redirection or a heredoc.
    pub stdin: bool,
    pub label: String,
    pub platform: Platform,
    /// The dialect the current segment was parsed in (cmd keywords differ).
    pub dialect: Dialect,
    /// The command runs from `find -exec` / `-execdir` / `-ok` / `-okdir` (once per file found).
    pub find_exec: bool,
}

impl Ctx {
    fn child(&self) -> Self {
        Self {
            depth: self.depth.saturating_add(1),
            ..self.clone()
        }
    }
}

/// Accumulated result.
#[derive(Debug)]
pub(crate) struct Out {
    pub class: PolicyClass,
    pub reasons: Vec<String>,
    pub paths: Vec<(String, PathIntent)>,
    /// Delete targets whose class depends on the file system: `(path, nonempty_only)`. A
    /// directory (a non-empty one when `nonempty_only`) is `destructive_command`; a file adds
    /// nothing; anything that cannot be determined is `unclassified`.
    pub dir_checks: Vec<(String, bool)>,
    /// Round 6 (B5): program names (joined with the working directory) that Windows may find
    /// in that directory before `PATH`.
    pub program_checks: Vec<String>,
}

impl Default for Out {
    fn default() -> Self {
        Self {
            class: PolicyClass::ReadOnly,
            reasons: Vec::new(),
            paths: Vec::new(),
            dir_checks: Vec::new(),
            program_checks: Vec::new(),
        }
    }
}

impl Out {
    pub(crate) fn raise(&mut self, ctx: &Ctx, class: PolicyClass, reason: &str) {
        if class > PolicyClass::ReadOnly {
            self.reasons.push(if ctx.label.is_empty() {
                reason.to_owned()
            } else {
                format!("{}: {reason}", ctx.label)
            });
        }
        self.class = self.class.max(class);
    }

    /// Raises the class to at least `config_write` when `raw` (after `cd` handling) is written
    /// and names protected configuration. Does not record the path.
    pub(crate) fn policy_check(&mut self, ctx: &Ctx, raw: &str, intent: PathIntent) {
        let full = join(ctx.prefix.as_deref(), raw);
        if matches!(intent, PathIntent::Write | PathIntent::Delete) && is_policy_file(&full) {
            self.raise(
                ctx,
                PolicyClass::ConfigWrite,
                "writes protected configuration",
            );
        }
    }

    /// Round 6 (B5): records a program name to look for in the working directory (Windows) and,
    /// round 7, in the `PATH` directories inside the workspace (every platform).
    pub(crate) fn program_check(&mut self, ctx: &Ctx, name: &str) {
        self.program_checks.push(join(ctx.prefix.as_deref(), name));
    }

    /// Records a delete target whose class depends on whether it is a directory.
    pub(crate) fn dir_check(&mut self, ctx: &Ctx, raw: &str, nonempty_only: bool) {
        self.dir_checks
            .push((join(ctx.prefix.as_deref(), raw), nonempty_only));
    }

    /// Records a path argument. Device names are skipped; writes to protected configuration
    /// raise the class to at least `config_write`. (Round 8: a command word has no wildcard.)
    pub(crate) fn path(&mut self, ctx: &Ctx, raw: &str, intent: PathIntent) {
        // `find -exec ... {}`: the files found, checked through find's start points.
        if ctx.find_exec && raw == "{}" {
            return;
        }
        if raw.is_empty() || raw == "-" || is_device(raw) {
            return;
        }
        self.policy_check(ctx, raw, intent);
        self.paths.push((join(ctx.prefix.as_deref(), raw), intent));
    }
}

fn is_device(raw: &str) -> bool {
    let l = raw.to_ascii_lowercase();
    matches!(
        l.as_str(),
        "/dev/null"
            | "/dev/stdout"
            | "/dev/stderr"
            | "/dev/stdin"
            | "/dev/tty"
            | "nul"
            | "nul:"
            | "$null"
    ) || l.starts_with("/dev/fd/")
}

pub(crate) fn is_absolute(raw: &str) -> bool {
    let b = raw.as_bytes();
    raw.starts_with('/')
        || raw.starts_with('\\')
        || (b.len() >= 2 && b[1] == b':' && b[0].is_ascii_alphabetic())
}

pub(crate) fn join(prefix: Option<&str>, raw: &str) -> String {
    match prefix {
        Some(p) if !is_absolute(raw) => format!("{}/{raw}", p.trim_end_matches(['/', '\\'])),
        _ => raw.to_owned(),
    }
}

/// Protected configuration (round 5, item 9; round 7 adds `.github` and anything in it):
/// anything under `.git` or named `.git` (a `.git`
/// file points at another repository; `GIT~1` is its Windows short name), any file named
/// `config`, `HEAD` or `commondir` (with `objects` and `refs` beside them a directory is a
/// repository `--git-dir` or discovery can use; whether they exist is not known here),
/// `.github` and anything under it, and any `policy.json` (P4-3's policy file lives in app data as
/// `policy.json`). Case-insensitive, either separator, trailing dots and spaces and an NTFS
/// stream suffix (`config::$DATA`) ignored (Windows strips or resolves them).
///
/// Round 8 (N5): also agent and tool configuration that runs programs or changes what a later
/// command runs: `.claude/settings.json`, `.claude/settings.local.json`, `.mcp.json`,
/// `.vscode/tasks.json`, `.vscode/settings.json`, `.envrc`, `.cargo/config.toml` (and
/// `.cargo/config`, already a `config`), `.npmrc`, `rust-toolchain.toml`, `rust-toolchain`,
/// and the directories `.claude`, `.vscode` and `.cargo` themselves (a moved directory brings
/// its files).
pub(crate) fn is_policy_file(path: &str) -> bool {
    let lower = path.to_lowercase();
    let parts: Vec<&str> = lower
        .split(['/', '\\'])
        .map(|c| c.split(':').next().unwrap_or(c))
        .map(|c| c.trim_end_matches(['.', ' ']))
        .filter(|c| !c.is_empty())
        .collect();
    if parts.iter().any(|c| *c == ".git" || c.starts_with("git~")) {
        return true;
    }
    if matches!(
        parts.last(),
        Some(&("policy.json" | "config" | "head" | "commondir"))
    ) {
        return true;
    }
    if matches!(
        parts.last(),
        Some(
            &(".mcp.json"
                | ".envrc"
                | ".npmrc"
                | "rust-toolchain.toml"
                | "rust-toolchain"
                | ".claude"
                | ".vscode"
                | ".cargo")
        )
    ) {
        return true;
    }
    let protected_pair = |dir: &str, file: &str| {
        matches!(
            (dir, file),
            (".claude", "settings.json" | "settings.local.json")
                | (".vscode", "tasks.json" | "settings.json")
                | (".cargo", "config.toml")
        )
    };
    if parts.windows(2).any(|w| protected_pair(w[0], w[1])) {
        return true;
    }
    // Round 7 (B6): `.github` itself too (`mv workflows .github`).
    parts.contains(&".github")
}

/// A working directory inside protected configuration ([`is_policy_file`]; round 6: `cd .github`
/// then `mkdir workflows`).
pub(crate) fn is_protected_dir(path: &str) -> bool {
    is_policy_file(path)
}

/// Round 5 (10): on Windows a command string may be handed to cmd (which agents do so is not
/// verified), where `& | < > ^ %` and an unpaired `"` change what runs. Such a string is
/// `unclassified`; its paths are still checked.
fn windows_cmd_text(text: &str, ctx: &Ctx, out: &mut Out) {
    if ctx.platform != Platform::Windows {
        return;
    }
    let special = text.contains(['&', '|', '<', '>', '^', '%']);
    if special || !text.matches('"').count().is_multiple_of(2) {
        out.raise(
            ctx,
            PolicyClass::Unclassified,
            "Windows command string with cmd special characters",
        );
    }
}

/// Classifies `text` in each of `dialects` and merges the results: the class is the maximum,
/// reasons are combined, and paths and directory checks are the union of every dialect's
/// (duplicates dropped). Returns the class of `text`.
pub(crate) fn analyze_text(
    text: &str,
    ctx: &Ctx,
    dialects: &[Dialect],
    out: &mut Out,
) -> PolicyClass {
    let mut class = PolicyClass::ReadOnly;
    let mut seen_paths = HashSet::new();
    let mut seen_dirs = HashSet::new();
    let mut seen_programs = HashSet::new();
    for &dialect in dialects {
        let mut sub = Out::default();
        classify_text(text, ctx, dialect, &mut sub);
        class = class.max(sub.class);
        out.class = out.class.max(sub.class);
        out.reasons.extend(sub.reasons);
        for (p, intent) in sub.paths {
            if seen_paths.insert(format!("{intent:?}\0{p}")) {
                out.paths.push((p, intent));
            }
        }
        for (p, nonempty_only) in sub.dir_checks {
            if seen_dirs.insert(format!("{nonempty_only}\0{p}")) {
                out.dir_checks.push((p, nonempty_only));
            }
        }
        for p in sub.program_checks {
            if seen_programs.insert(p.clone()) {
                out.program_checks.push(p);
            }
        }
    }
    class
}

/// Classifies `text` in one dialect. Returns the maximum class of its segments.
fn classify_text(text: &str, ctx: &Ctx, dialect: Dialect, out: &mut Out) -> PolicyClass {
    if text.len() > MAX_INPUT_BYTES {
        out.raise(ctx, PolicyClass::Unclassified, "input over 16 KiB");
        return PolicyClass::Unclassified;
    }
    if ctx.depth > MAX_UNWRAP_DEPTH {
        out.raise(ctx, PolicyClass::Unclassified, "unwrap depth over 4");
        return PolicyClass::Unclassified;
    }
    let segments = match tokenize::parse(text, dialect) {
        Ok(s) => s,
        Err(reason) => {
            let why = format!("not recoverable: {reason}");
            out.raise(ctx, PolicyClass::Unclassified, &why);
            return PolicyClass::Unclassified;
        }
    };
    if segments.is_empty() {
        out.raise(ctx, PolicyClass::Unclassified, "empty command");
        return PolicyClass::Unclassified;
    }
    let words: usize = segments.iter().map(|s| s.argv.len()).sum();
    if words > MAX_WORDS {
        out.raise(ctx, PolicyClass::Unclassified, "too many words");
        return PolicyClass::Unclassified;
    }
    let mut prefix = ctx.prefix.clone();
    let mut max = PolicyClass::ReadOnly;
    for (n, seg) in segments.iter().enumerate() {
        // Round 6: over the path cap the call is `unclassified` and its paths are dropped
        // (`classify_permission`); stop before the paths (and `cd` prefixes) grow further.
        if out.paths.len() + out.dir_checks.len() + out.program_checks.len() > MAX_CHECKED_PATHS {
            out.raise(ctx, PolicyClass::Unclassified, "too many paths");
            return PolicyClass::Unclassified;
        }
        let label = if ctx.label.is_empty() {
            format!("segment {}", n + 1)
        } else {
            format!("{} > segment {}", ctx.label, n + 1)
        };
        // Round 8: the words are plain (no quotes, escapes, redirections or globs).
        let mut sctx = Ctx {
            depth: ctx.depth,
            prefix: prefix.clone(),
            stdin: ctx.stdin,
            label,
            platform: ctx.platform,
            dialect,
            find_exec: ctx.find_exec,
        };
        let class = if seg.argv.is_empty() {
            PolicyClass::ReadOnly
        } else {
            rules::classify_argv(&seg.argv, &mut sctx, out)
        };
        prefix = sctx.prefix;
        max = max.max(class);
    }
    max
}

fn dedup(reasons: Vec<String>) -> Vec<String> {
    let mut seen = HashSet::new();
    reasons
        .into_iter()
        .filter(|r| seen.insert(r.clone()))
        .collect()
}

/// Classifies a command string for the host platform ([`Platform::host`]). `depth` is the
/// number of shells already unwrapped (0 for a top-level command). Exposed for tests and for
/// P6/P7 when AgentDock classifies its own commands. Returns the class and the reasons.
pub fn classify_command(command: &str, depth: u8) -> (PolicyClass, Vec<String>) {
    classify_command_on(command, depth, Platform::host())
}

/// [`classify_command`] for an explicit platform.
pub fn classify_command_on(
    command: &str,
    depth: u8,
    platform: Platform,
) -> (PolicyClass, Vec<String>) {
    let ctx = Ctx {
        depth,
        platform,
        ..Ctx::default()
    };
    let mut out = Out::default();
    analyze_text(command, &ctx, platform.top_dialects(), &mut out);
    windows_cmd_text(command, &ctx, &mut out);
    if !out.dir_checks.is_empty() {
        // Without a workspace scope the file system is not consulted.
        out.raise(
            &ctx,
            PolicyClass::Unclassified,
            "delete target needs a directory check",
        );
    }
    (out.class, dedup(out.reasons))
}

/// Default `PATHEXT` of Windows (round 6, B5): extensions cmd and `CreateProcess` try.
const PATHEXT: &[&str] = &[
    ".com", ".exe", ".bat", ".cmd", ".vbs", ".vbe", ".js", ".jse", ".wsf", ".wsh", ".msc", ".ps1",
];

/// The `PATHEXT` extensions (lower case, with the dot) of this process's environment, or the
/// Windows default when it is not set (round 7).
fn pathext() -> Vec<String> {
    let from_env: Vec<String> = std::env::var("PATHEXT")
        .unwrap_or_default()
        .split(';')
        .map(|e| e.trim().to_ascii_lowercase())
        .filter(|e| e.len() > 1 && e.starts_with('.'))
        .collect();
    if from_env.is_empty() {
        PATHEXT.iter().map(|e| (*e).to_owned()).collect()
    } else {
        from_env
    }
}

/// Round 6 (B5): a file named like a program (with any `PATHEXT` extension, or as given when it
/// has one) in the working directory is found before `PATH` on Windows: `unclassified`. Round
/// 7: so is one in a `PATH` directory of this process that lies inside the workspace
/// (`.venv/bin`, `node_modules/.bin`).
fn check_programs(
    out: &mut Out,
    top: &Ctx,
    scope: &WorkspaceScope,
    base: &ScopedPath,
    path_var: Option<&std::ffi::OsStr>,
) {
    let checks = std::mem::take(&mut out.program_checks);
    if checks.is_empty() {
        return;
    }
    // Round 8 (N2): a relative `PATH` entry is looked up from the working directory, and so is
    // an empty one outside Windows (POSIX `execvp`). The variable is this host's, so the empty
    // entry rule follows the host. (Windows looks in the working directory first anyway; that
    // is checked below.)
    if let Some(v) = path_var {
        let unsafe_entry = std::env::split_paths(v).any(|d| {
            let d = d.to_string_lossy();
            if d.is_empty() {
                !cfg!(windows)
            } else {
                !is_absolute(&d)
            }
        });
        if unsafe_entry {
            out.raise(
                top,
                PolicyClass::Unclassified,
                "PATH has a relative or empty entry (the working directory)",
            );
        }
    }
    let exts = pathext();
    let path_dirs: Vec<std::path::PathBuf> = path_var
        .map(|v| std::env::split_paths(v).collect::<Vec<_>>())
        .unwrap_or_default()
        .into_iter()
        .filter(|d| {
            d.to_str().is_some_and(|d| {
                !path_too_large(d)
                    && matches!(
                        scope.check(d, Some(base), PathIntent::Read),
                        ScopeDecision::Allow(_)
                    )
            })
        })
        .collect();
    let candidates = |full: &std::path::Path| -> Vec<std::path::PathBuf> {
        let mut c: Vec<std::path::PathBuf> = exts
            .iter()
            .map(|ext| {
                let mut name = full.as_os_str().to_owned();
                name.push(ext);
                std::path::PathBuf::from(name)
            })
            .collect();
        if full.extension().is_some() {
            c.push(full.to_path_buf());
        }
        c
    };
    for raw in checks {
        let full = if is_absolute(&raw) {
            std::path::PathBuf::from(&raw)
        } else {
            base.as_path().join(&raw)
        };
        let name = raw.rsplit(['/', '\\']).next().unwrap_or(&raw);
        // Only Windows looks in the working directory before `PATH`.
        let here = if top.platform == Platform::Windows {
            candidates(&full)
        } else {
            Vec::new()
        };
        let found = here
            .iter()
            .chain(
                path_dirs
                    .iter()
                    // A `PATH` directory also runs the name as given (POSIX has no `PATHEXT`).
                    .flat_map(|d| {
                        let mut c = candidates(&d.join(name));
                        c.push(d.join(name));
                        c
                    })
                    .collect::<Vec<_>>()
                    .iter(),
            )
            .any(|c| std::fs::symlink_metadata(c).is_ok());
        if found {
            out.raise(
                top,
                PolicyClass::Unclassified,
                "a file in the working directory or a workspace PATH directory has the program's name",
            );
        }
    }
}

/// Resolves the delete targets of [`Out::dir_checks`] with P4-1 and the file system.
fn check_dirs(out: &mut Out, top: &Ctx, scope: &WorkspaceScope, base: &ScopedPath) {
    for (raw, nonempty_only) in std::mem::take(&mut out.dir_checks) {
        let ScopeDecision::Allow(p) = scope.check(&raw, Some(base), PathIntent::Delete) else {
            out.raise(top, PolicyClass::Unclassified, "delete target not resolved");
            continue;
        };
        // Follows links: `del` on a link to a directory deletes the files in the directory.
        match std::fs::metadata(p.as_path()) {
            Ok(m) if m.is_dir() => {
                let destructive = !nonempty_only
                    || match std::fs::read_dir(p.as_path()) {
                        Ok(mut entries) => entries.next().is_some(),
                        Err(_) => {
                            out.raise(top, PolicyClass::Unclassified, "delete target not readable");
                            false
                        }
                    };
                if destructive {
                    out.raise(top, PolicyClass::DestructiveCommand, "deletes a directory");
                }
            }
            Ok(_) => {}
            Err(_) => out.raise(top, PolicyClass::Unclassified, "delete target not found"),
        }
    }
}

/// `rawInput` fields of a command tool call that are understood (round 6): the command
/// (`command`, `cmd`, `commandLine`), its working directory (`cwd`, `workdir`, Gemini CLI's
/// `dir_path`, resolved against its target directory) and fields that do not change what runs
/// (Claude Code's `description`, `timeout`, `run_in_background`, `dangerouslyDisableSandbox`
/// when `false`; Codex's `timeout_ms`; Gemini CLI's `is_background`, `delay_ms`).
const COMMAND_FIELDS: &[&str] = &[
    "command",
    "cmd",
    "commandLine",
    "cwd",
    "workdir",
    "dir_path",
    "description",
    "timeout",
    "timeout_ms",
    "run_in_background",
    "dangerouslyDisableSandbox",
    "is_background",
    "delay_ms",
];

/// Round 7: `rawInput` fields of an ACP move tool. The destination fields are written paths,
/// the source fields deleted ones; any other field is `unclassified`.
const MOVE_DESTINATIONS: &[&str] = &["destination", "newPath", "new_path", "target"];
const MOVE_SOURCES: &[&str] = &["source", "oldPath", "old_path"];
const MOVE_OTHER: &[&str] = &["path", "file_path"];

/// Round 8 (N6): `rawInput` fields of an ACP edit or delete tool (Claude Code `Edit`,
/// `MultiEdit`, `Write`, `NotebookEdit`; Gemini CLI `replace`, `write_file`; Codex `changes`).
/// Any other field is `unclassified`; `new_path` is a written path.
const EDIT_FIELDS: &[&str] = &[
    "file_path",
    "path",
    "notebook_path",
    "new_path",
    "paths",
    "old_string",
    "new_string",
    "replace_all",
    "expected_replacements",
    "content",
    "edits",
    "changes",
    "cell_id",
    "new_source",
    "cell_type",
    "edit_mode",
];

/// Round 8 (B3): `rawInput` fields that write. Under a kind other than edit, delete or move
/// they are `unclassified`.
const WRITE_FIELDS: &[&str] = &[
    "changes",
    "content",
    "new_string",
    "edits",
    "new_source",
    "new_path",
    "move_path",
    "destination",
    "newPath",
    "target",
    "source",
    "oldPath",
    "old_path",
];

/// Where the command of a `toolCall` is.
enum CommandSource<'a> {
    Text(&'a str),
    Argv(Vec<String>),
    Invalid,
}

/// Every command field of `rawInput` (`command`, `cmd`, `commandLine`). An agent that sends
/// more than one may run any of them, so each is classified and the strictest class wins.
fn command_sources(raw: Option<&Value>) -> Vec<CommandSource<'_>> {
    let Some(raw) = raw.and_then(Value::as_object) else {
        return Vec::new();
    };
    let mut sources = Vec::new();
    if let Some(command) = raw.get("command") {
        sources.push(match command {
            Value::String(s) => CommandSource::Text(s),
            Value::Array(items) => {
                let argv: Option<Vec<String>> = items
                    .iter()
                    .map(|v| v.as_str().map(str::to_owned))
                    .collect();
                match argv {
                    Some(argv) if !argv.is_empty() => CommandSource::Argv(argv),
                    _ => CommandSource::Invalid,
                }
            }
            _ => CommandSource::Invalid,
        });
    }
    for key in ["cmd", "commandLine"] {
        if let Some(command) = raw.get(key) {
            sources.push(match command.as_str() {
                Some(s) => CommandSource::Text(s),
                None => CommandSource::Invalid,
            });
        }
    }
    sources
}

/// Classifies an ACP `toolCall` (untrusted JSON: `toolCallId`, `title`, `kind`, `rawInput`,
/// `locations`). `scope` and `base` (the session cwd) are used for every path (P4-1).
pub fn classify_permission(
    tool_call: &Value,
    scope: &WorkspaceScope,
    base: &ScopedPath,
) -> Classification {
    classify_permission_on(tool_call, scope, base, Platform::host())
}

/// [`classify_permission`] for an explicit platform.
pub fn classify_permission_on(
    tool_call: &Value,
    scope: &WorkspaceScope,
    base: &ScopedPath,
    platform: Platform,
) -> Classification {
    let path_var = std::env::var_os("PATH");
    classify_permission_with_path(tool_call, scope, base, platform, path_var.as_deref())
}

/// [`classify_permission_on`] with an explicit `PATH` value (the process's in production; a test
/// passes its own instead of changing the environment of every test thread).
fn classify_permission_with_path(
    tool_call: &Value,
    scope: &WorkspaceScope,
    base: &ScopedPath,
    platform: Platform,
    path_var: Option<&std::ffi::OsStr>,
) -> Classification {
    let tool_call_id = tool_call.get("toolCallId").and_then(Value::as_str);
    // `title` is agent text: it feeds the fingerprint only, never the class.
    let title = tool_call
        .get("title")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let fingerprint =
        agentdock_core::acp_permission_fingerprint(tool_call_id.unwrap_or_default(), title);

    let top = Ctx {
        label: "tool call".to_owned(),
        platform,
        ..Ctx::default()
    };
    let mut out = Out::default();
    if tool_call_id.is_none() {
        out.raise(&top, PolicyClass::Unclassified, "toolCallId missing");
    }
    let raw_input = tool_call.get("rawInput");

    // (path, intent, is a location). Checked in this order: `rawInput.cwd`, locations, command
    // paths.
    let mut checks: Vec<(String, PathIntent, bool)> = Vec::new();
    // Working directory of the command, if the agent states one.
    let mut cmd_ctx = Ctx {
        platform,
        ..Ctx::default()
    };
    // `cwd` (Claude Code and others), `workdir` (Codex), `dir_path` (Gemini CLI). All are
    // checked; the first one present is where relative command paths start. Round 7 (B5):
    // two that differ are `unclassified` (which one the agent uses is not known).
    for key in ["cwd", "workdir", "dir_path"] {
        match raw_input.and_then(|r| r.get(key)) {
            None | Some(Value::Null) => {}
            Some(Value::String(dir)) => {
                checks.push((dir.clone(), PathIntent::Cwd, false));
                match &cmd_ctx.prefix {
                    None => cmd_ctx.prefix = Some(dir.clone()),
                    Some(first) if first != dir => out.raise(
                        &top,
                        PolicyClass::Unclassified,
                        "rawInput working directories disagree",
                    ),
                    Some(_) => {}
                }
            }
            Some(_) => out.raise(&top, PolicyClass::Unclassified, "rawInput cwd malformed"),
        }
    }
    // Claude Code runs the command outside its sandbox.
    match raw_input.and_then(|r| r.get("dangerouslyDisableSandbox")) {
        None | Some(Value::Null) | Some(Value::Bool(false)) => {}
        Some(_) => out.raise(
            &top,
            PolicyClass::Unclassified,
            "command runs outside the agent's sandbox",
        ),
    }

    let sources = command_sources(raw_input);
    let has_command = !sources.is_empty();
    // Round 6: a command with a field this reader does not know (`args`, `argv`, `env`, ...)
    // may run something else or elsewhere.
    if has_command {
        if let Some(raw) = raw_input.and_then(Value::as_object) {
            if raw.keys().any(|k| !COMMAND_FIELDS.contains(&k.as_str())) {
                out.raise(
                    &top,
                    PolicyClass::Unclassified,
                    "rawInput field not in the known list",
                );
            }
        }
    }
    for source in sources {
        match source {
            CommandSource::Invalid => {
                out.raise(
                    &top,
                    PolicyClass::Unclassified,
                    "rawInput command malformed",
                );
            }
            CommandSource::Text(text) => {
                analyze_text(text, &cmd_ctx, platform.top_dialects(), &mut out);
                windows_cmd_text(text, &cmd_ctx, &mut out);
            }
            CommandSource::Argv(argv) => {
                let len: usize = argv.iter().map(|a| a.len() + 1).sum();
                if len > MAX_INPUT_BYTES {
                    out.raise(&top, PolicyClass::Unclassified, "input over 16 KiB");
                } else {
                    let mut actx = Ctx {
                        label: "argv".to_owned(),
                        ..cmd_ctx.clone()
                    };
                    // Round 8: every element passes the command-string allowlist.
                    if argv
                        .iter()
                        .any(|a| tokenize::check_argv_word(a, Dialect::Posix).is_err())
                    {
                        out.raise(
                            &actx,
                            PolicyClass::Unclassified,
                            "argv element outside the character allowlist",
                        );
                    } else {
                        // A Windows program found as a `.cmd` shim reads its arguments through
                        // cmd.
                        for a in &argv {
                            windows_cmd_text(a, &actx, &mut out);
                        }
                        rules::classify_argv(&argv, &mut actx, &mut out);
                    }
                }
            }
        }
    }

    // The kind is agent-provided too: it can raise the class, never lower the command's.
    let kind = tool_call.get("kind").and_then(Value::as_str);
    // Round 7: `workspace_edit` comes only from edit / delete / move tools that name their
    // paths in `locations`; a command under such a kind is not one.
    if matches!(kind, Some("edit" | "delete" | "move")) {
        if has_command {
            out.raise(
                &top,
                PolicyClass::Unclassified,
                "edit, delete or move with a command",
            );
        }
        let has_locations = tool_call
            .get("locations")
            .and_then(Value::as_array)
            .is_some_and(|l| !l.is_empty());
        if !has_locations {
            out.raise(
                &top,
                PolicyClass::Unclassified,
                "edit, delete or move without locations",
            );
        }
    }
    let location_intent = match kind {
        Some("read" | "search") => Some(PathIntent::Read),
        Some("edit" | "move") => {
            out.raise(&top, PolicyClass::WorkspaceEdit, "edit");
            Some(PathIntent::Write)
        }
        Some("delete") => {
            out.raise(&top, PolicyClass::WorkspaceEdit, "delete");
            Some(PathIntent::Delete)
        }
        Some("fetch") => {
            out.raise(&top, PolicyClass::Command, "fetch");
            Some(PathIntent::Read)
        }
        Some("think" | "switch_mode") => Some(PathIntent::Read),
        _ => {
            if !has_command {
                out.raise(
                    &top,
                    PolicyClass::Unclassified,
                    "execute or unknown kind without a command",
                );
            }
            None
        }
    };
    // Locations of a command follow the command's class.
    let location_intent = location_intent.unwrap_or(match out.class {
        PolicyClass::ReadOnly => PathIntent::Read,
        PolicyClass::DestructiveCommand | PolicyClass::Unclassified => PathIntent::Delete,
        _ => PathIntent::Write,
    });

    let command_paths = std::mem::take(&mut out.paths);
    match tool_call.get("locations") {
        None | Some(Value::Null) => {}
        Some(Value::Array(items)) => {
            for item in items {
                match item.get("path").and_then(Value::as_str) {
                    Some(p) => checks.push((p.to_owned(), location_intent, true)),
                    None => out.raise(&top, PolicyClass::Unclassified, "location without a path"),
                }
            }
        }
        Some(_) => out.raise(&top, PolicyClass::Unclassified, "locations malformed"),
    }
    // File tools name their target in rawInput too (Claude Code: `file_path`, `notebook_path`,
    // search `path`); check it like a location.
    if let Some(raw) = raw_input.and_then(Value::as_object) {
        let edit_kind = matches!(kind, Some("edit" | "delete" | "move"));
        // Round 8 (B3): write fields only under edit, delete and move.
        if !edit_kind && raw.keys().any(|k| WRITE_FIELDS.contains(&k.as_str())) {
            out.raise(
                &top,
                PolicyClass::Unclassified,
                "write field outside edit, delete or move",
            );
        }
        // Round 8 (N6): edit and delete fields are a list; `new_path` is written.
        if matches!(kind, Some("edit" | "delete")) {
            if raw.keys().any(|k| !EDIT_FIELDS.contains(&k.as_str())) {
                out.raise(
                    &top,
                    PolicyClass::Unclassified,
                    "edit rawInput field not in the known list",
                );
            }
            match raw.get("new_path") {
                None | Some(Value::Null) => {}
                Some(Value::String(p)) => checks.push((p.clone(), PathIntent::Write, true)),
                Some(_) => out.raise(&top, PolicyClass::Unclassified, "rawInput path malformed"),
            }
        }
        for key in ["file_path", "path", "notebook_path"] {
            match raw.get(key) {
                None | Some(Value::Null) => {}
                Some(Value::String(p)) => checks.push((p.clone(), location_intent, true)),
                Some(_) => out.raise(&top, PolicyClass::Unclassified, "rawInput path malformed"),
            }
        }
        // Round 7: a move tool's destination and source fields; nothing else.
        if kind == Some("move") {
            for (key, value) in raw {
                let intent = if MOVE_DESTINATIONS.contains(&key.as_str()) {
                    PathIntent::Write
                } else if MOVE_SOURCES.contains(&key.as_str()) {
                    PathIntent::Delete
                } else if MOVE_OTHER.contains(&key.as_str()) {
                    continue;
                } else {
                    out.raise(
                        &top,
                        PolicyClass::Unclassified,
                        "move rawInput field not in the known list",
                    );
                    continue;
                };
                match value {
                    Value::String(p) => checks.push((p.clone(), intent, true)),
                    Value::Null => {}
                    _ => out.raise(&top, PolicyClass::Unclassified, "rawInput path malformed"),
                }
            }
        }
        // A list of paths (`paths`).
        match raw.get("paths") {
            None | Some(Value::Null) => {}
            Some(Value::Array(items)) => {
                for item in items {
                    match item.as_str() {
                        Some(p) => checks.push((p.to_owned(), location_intent, true)),
                        None => {
                            out.raise(&top, PolicyClass::Unclassified, "rawInput paths malformed")
                        }
                    }
                }
            }
            Some(_) => out.raise(&top, PolicyClass::Unclassified, "rawInput paths malformed"),
        }
        // Codex patches: `changes` maps each path to its change (`add`, `update` with an
        // optional `move_path`, or `delete`), tagged by `type` or as the single key.
        match raw.get("changes") {
            None | Some(Value::Null) => {}
            Some(Value::Object(changes)) => {
                if !changes.is_empty() && edit_kind {
                    out.raise(&top, PolicyClass::WorkspaceEdit, "patch");
                }
                for (p, change) in changes {
                    let Some(change) = change.as_object() else {
                        out.raise(
                            &top,
                            PolicyClass::Unclassified,
                            "rawInput changes malformed",
                        );
                        continue;
                    };
                    let delete = change.get("type").and_then(Value::as_str) == Some("delete")
                        || change.contains_key("delete");
                    let intent = if delete {
                        PathIntent::Delete
                    } else {
                        PathIntent::Write
                    };
                    checks.push((p.clone(), intent, true));
                    let nested = change.get("update").and_then(Value::as_object);
                    let moved = change
                        .get("move_path")
                        .or_else(|| nested.and_then(|u| u.get("move_path")));
                    match moved {
                        None | Some(Value::Null) => {}
                        Some(Value::String(to)) => {
                            checks.push((to.clone(), PathIntent::Write, true))
                        }
                        Some(_) => out.raise(
                            &top,
                            PolicyClass::Unclassified,
                            "rawInput changes malformed",
                        ),
                    }
                }
            }
            Some(_) => out.raise(
                &top,
                PolicyClass::Unclassified,
                "rawInput changes malformed",
            ),
        }
    }
    let named_paths = checks.iter().filter(|(_, _, loc)| *loc).count();
    if matches!(kind, Some("edit" | "move" | "delete")) && named_paths == 0 && !has_command {
        out.raise(
            &top,
            PolicyClass::Unclassified,
            "edit or delete without a path",
        );
    }
    checks.extend(command_paths.into_iter().map(|(p, i)| (p, i, false)));
    // Round 6: over the cap, nothing is handed to P4-1 or the file system.
    if checks.len() + out.dir_checks.len() + out.program_checks.len() > MAX_CHECKED_PATHS {
        out.raise(&top, PolicyClass::Unclassified, "too many paths");
        return Classification {
            class: out.class,
            reasons: dedup(out.reasons),
            paths: Vec::new(),
            fingerprint,
        };
    }
    // Round 7: a path too long or too deep is not handed to P4-1 or the file system.
    let too_large = checks.iter().any(|(p, _, _)| path_too_large(p))
        || out.dir_checks.iter().any(|(p, _)| path_too_large(p))
        || out.program_checks.iter().any(|p| path_too_large(p));
    if too_large {
        out.raise(&top, PolicyClass::Unclassified, "path too long or too deep");
        return Classification {
            class: out.class,
            reasons: dedup(out.reasons),
            paths: Vec::new(),
            fingerprint,
        };
    }
    check_dirs(&mut out, &top, scope, base);
    check_programs(&mut out, &top, scope, base, path_var);

    let mut paths = Vec::with_capacity(checks.len());
    for (raw, intent, is_location) in checks {
        let decision = scope.check(&raw, Some(base), intent);
        let allowed = match &decision {
            ScopeDecision::Allow(p) => Some(p.as_path().to_owned()),
            _ => None,
        };
        // Round 8 (B5): any path P4-1 does not allow (`Ask` as well as `Deny`), for every kind.
        if allowed.is_none() {
            out.raise(
                &top,
                PolicyClass::Unclassified,
                "path not allowed by the workspace scope",
            );
        }
        let writes = matches!(intent, PathIntent::Write | PathIntent::Delete);
        // Round 8 (B7): protected configuration written by an ACP tool (or a resolved path that
        // is one) is `unclassified`, as a shell write is.
        let protected = is_policy_file(&raw)
            || allowed
                .as_ref()
                .is_some_and(|p| is_policy_file(&p.to_string_lossy()));
        if writes && (is_location || allowed.is_some()) && protected {
            out.raise(
                &top,
                PolicyClass::Unclassified,
                "writes protected configuration",
            );
        }
        if let (true, Some("delete"), Some(p)) = (is_location, kind, &allowed) {
            if std::fs::metadata(p).is_ok_and(|m| m.is_dir()) {
                out.raise(&top, PolicyClass::DestructiveCommand, "deletes a directory");
            }
        }
        paths.push((raw, decision));
    }

    Classification {
        class: out.class,
        reasons: dedup(out.reasons),
        paths,
        fingerprint,
    }
}

#[cfg(test)]
mod round7_path_tests {
    use super::*;
    use serde_json::json;

    /// Round 7: a program of the same name in a `PATH` directory inside the workspace
    /// (`.venv/bin`, `node_modules/.bin`) is `unclassified`; one outside the workspace is not
    /// looked at.
    #[test]
    fn program_in_a_workspace_path_directory_is_unclassified() {
        let tmp = tempfile::tempdir().unwrap();
        let root = dunce::canonicalize(tmp.path()).unwrap();
        let repo = root.join("repo");
        let venv = repo.join(".venv").join("bin");
        let bin = repo.join("node_modules").join(".bin");
        let outside = root.join("outside");
        for d in [&venv, &bin, &outside] {
            std::fs::create_dir_all(d).unwrap();
        }
        std::fs::write(venv.join("rg"), "x").unwrap();
        std::fs::write(bin.join("cargo.cmd"), "x").unwrap();
        std::fs::write(outside.join("ls"), "x").unwrap();
        let scope = WorkspaceScope::new(std::slice::from_ref(&repo)).unwrap();
        let ScopeDecision::Allow(base) = scope.check(repo.to_str().unwrap(), None, PathIntent::Cwd)
        else {
            panic!("repo root not allowed");
        };
        let path = std::env::join_paths([&venv, &bin, &outside]).unwrap();
        for platform in [Platform::Unix, Platform::Windows] {
            let run = |cmd: &str, path: Option<&std::ffi::OsStr>| {
                let call = json!({"toolCallId": "c", "kind": "execute",
                                  "rawInput": {"command": cmd}});
                classify_permission_with_path(&call, &scope, &base, platform, path).class
            };
            assert_eq!(
                run("rg foo", Some(&path)),
                PolicyClass::Unclassified,
                "{platform:?}"
            );
            assert_eq!(
                run("cargo test", Some(&path)),
                PolicyClass::Unclassified,
                "{platform:?}"
            );
            assert_eq!(
                run("ls", Some(&path)),
                PolicyClass::ReadOnly,
                "{platform:?}"
            );
            assert_eq!(run("rg foo", None), PolicyClass::ReadOnly, "{platform:?}");
            assert_eq!(
                run("cargo test", None),
                PolicyClass::Command,
                "{platform:?}"
            );
        }
    }

    /// Round 8 (N2): a relative `PATH` entry (and an empty one outside Windows) is the working
    /// directory: `unclassified`.
    #[test]
    fn round8_n2_relative_or_empty_path_entries_are_unclassified() {
        let tmp = tempfile::tempdir().unwrap();
        let root = dunce::canonicalize(tmp.path()).unwrap();
        let repo = root.join("repo");
        let outside = root.join("outside");
        for d in [&repo, &outside] {
            std::fs::create_dir_all(d).unwrap();
        }
        let scope = WorkspaceScope::new(std::slice::from_ref(&repo)).unwrap();
        let ScopeDecision::Allow(base) = scope.check(repo.to_str().unwrap(), None, PathIntent::Cwd)
        else {
            panic!("repo root not allowed");
        };
        let sep = if cfg!(windows) { ";" } else { ":" };
        let abs = outside.to_str().unwrap().to_owned();
        for platform in [Platform::Unix, Platform::Windows] {
            let run = |path: &str| {
                let call = json!({"toolCallId": "c", "kind": "execute",
                                  "rawInput": {"command": "ls"}});
                let path = std::ffi::OsString::from(path);
                classify_permission_with_path(&call, &scope, &base, platform, Some(&path)).class
            };
            assert_eq!(run(&abs), PolicyClass::ReadOnly, "{platform:?}");
            for rel in ["bin", ".", "node_modules/.bin", "x/../y"] {
                assert_eq!(
                    run(&format!("{abs}{sep}{rel}")),
                    PolicyClass::Unclassified,
                    "{platform:?} {rel}"
                );
            }
            let empty = if cfg!(windows) {
                PolicyClass::ReadOnly
            } else {
                PolicyClass::Unclassified
            };
            assert_eq!(run(&format!("{abs}{sep}")), empty, "{platform:?}");
            assert_eq!(run(&format!("{sep}{abs}")), empty, "{platform:?}");
        }
    }
}
