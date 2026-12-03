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
//! * `command` means **arbitrary program execution** (a build script, a test, a Git hook, a
//!   cargo alias can run anything). `config_write` writes configuration that later runs
//!   programs; P4-3 must not give either an allow rule that turns it into silent execution
//!   (`config_write` gets no allow rules at all).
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
//! listed tool runs it (`npm test`, `make`, `cargo build` scripts are `command`), or the
//! arguments `xargs` reads at run time. When an agent runs in its own bypass mode it asks nothing, and nothing is classified.
//!
//! # Paths
//!
//! Path arguments of file commands, redirection targets, `cd` targets, `git -C`, `rawInput.cwd`
//! / `workdir`, `rawInput.file_path` / `path` / `notebook_path` / `paths[]`, the keys (and
//! `move_path`) of `rawInput.changes`, and every `locations[].path` are checked
//! with [`WorkspaceScope::check`]. A malformed field is `unclassified`. On Windows the paths are
//! the union of the POSIX and PowerShell readings. Relative paths
//! follow `cd` / `pushd` / `Set-Location` within the same command line (APR-4); an unknown
//! target (`cd`, `cd -`, `popd`, `~`) is `unclassified`. A glob argument checks the directory
//! before its first wildcard. Writes to protected configuration (anything under or named
//! `.git`, any file named `config`, `HEAD` or `commondir` (a directory with `objects` and `refs`
//! is a repository git may be pointed at), `.github/workflows/`, any `policy.json`, and link
//! targets among them) are at least [`PolicyClass::ConfigWrite`] (APR-9, APR-10). The decisions are returned in [`Classification::paths`]; refusing on a `Deny` is
//! P4-3's job. A `Delete` decision is P4-1's: see `path_scope` for links, `\\?\` prefixes and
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
    /// Words of the current segment whose POSIX form differs from the backslash form:
    /// `(posix, literal)`.
    pub aliases: Vec<(String, String)>,
    pub platform: Platform,
    /// The dialect the current segment was parsed in (cmd keywords differ).
    pub dialect: Dialect,
    /// Words of the current segment with an unquoted glob character: `(word, the glob comes
    /// first)` (the shell may expand them into other words, options included).
    pub globs: Vec<(String, bool)>,
    /// The command runs from `find -exec` / `-execdir` / `-ok` / `-okdir` (once per file found).
    pub find_exec: bool,
}

impl Ctx {
    /// `word` has an unquoted glob character in this segment.
    pub(crate) fn globbed(&self, word: &str) -> bool {
        self.globs.iter().any(|(w, _)| w == word)
    }

    /// `word` starts with an unquoted glob character, so its expansion may start with `-`.
    pub(crate) fn glob_first(&self, word: &str) -> bool {
        self.globs.iter().any(|(w, first)| *first && w == word)
    }

    fn child(&self) -> Self {
        Self {
            depth: self.depth.saturating_add(1),
            aliases: Vec::new(),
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

    /// Round 6 (B5): on Windows, records a program name to look for in the working directory.
    pub(crate) fn program_check(&mut self, ctx: &Ctx, name: &str) {
        if ctx.platform == Platform::Windows {
            self.program_checks.push(join(ctx.prefix.as_deref(), name));
        }
    }

    /// Records a delete target whose class depends on whether it is a directory.
    pub(crate) fn dir_check(&mut self, ctx: &Ctx, raw: &str, nonempty_only: bool) {
        let raw = match ctx.aliases.iter().find(|(posix, _)| posix == raw) {
            Some((_, literal)) if ctx.platform == Platform::Windows => literal.as_str(),
            _ => raw,
        };
        self.dir_checks
            .push((join(ctx.prefix.as_deref(), raw), nonempty_only));
    }

    /// Records a path argument. Device names are skipped; a glob checks its directory; writes to
    /// protected configuration raise the class to at least `config_write`.
    pub(crate) fn path(&mut self, ctx: &Ctx, raw: &str, intent: PathIntent) {
        // `find -exec ... {}`: the files found, checked through find's start points.
        if ctx.find_exec && raw == "{}" {
            return;
        }
        let alias = ctx
            .aliases
            .iter()
            .find(|(posix, _)| posix == raw)
            .map(|(_, literal)| literal.as_str());
        if let Some(literal) = alias {
            self.policy_check(ctx, literal, intent);
        }
        let raw = match alias {
            Some(literal) if ctx.platform == Platform::Windows => literal,
            _ => raw,
        };
        if raw.is_empty() || raw == "-" || is_device(raw) {
            return;
        }
        self.policy_check(ctx, raw, intent);
        let full = join(ctx.prefix.as_deref(), raw);
        match glob_dir(raw) {
            Some(dir) => {
                // The wildcard acts on entries of `dir`, not on `dir` itself.
                let intent = match intent {
                    PathIntent::Delete => PathIntent::Write,
                    other => other,
                };
                self.paths.push((join(ctx.prefix.as_deref(), dir), intent));
            }
            None => self.paths.push((full, intent)),
        }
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

/// For a glob argument, the directory part before the first wildcard (`"."` when none).
fn glob_dir(raw: &str) -> Option<&str> {
    let first = raw.find(['*', '?', '['])?;
    match raw[..first].rfind(['/', '\\']) {
        Some(0) => Some(&raw[..1]),
        Some(sep) => Some(&raw[..sep]),
        None => Some("."),
    }
}

/// Protected configuration (round 5, item 9): anything under `.git` or named `.git` (a `.git`
/// file points at another repository; `GIT~1` is its Windows short name), any file named
/// `config`, `HEAD` or `commondir` (with `objects` and `refs` beside them a directory is a
/// repository `--git-dir` or discovery can use; whether they exist is not known here),
/// `.github/workflows/...` and any `policy.json` (P4-3's policy file lives in app data as
/// `policy.json`). Case-insensitive, either separator, trailing dots and spaces and an NTFS
/// stream suffix (`config::$DATA`) ignored (Windows strips or resolves them).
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
    parts.windows(2).any(|w| w == [".github", "workflows"])
}

/// A working directory inside protected configuration: [`is_policy_file`] or any `.github`
/// component (round 6: `cd .github` then `mkdir workflows`).
pub(crate) fn is_protected_dir(path: &str) -> bool {
    is_policy_file(path)
        || path
            .to_lowercase()
            .split(['/', '\\'])
            .any(|c| c.trim_end_matches(['.', ' ']) == ".github")
}

/// Round 6 (B1): the segment has a word the shell or a cmdlet may expand as a wildcard.
fn segment_has_wildcard(seg: &tokenize::ParsedSegment, dialect: Dialect) -> bool {
    let wild = |w: &String| w.contains(['*', '?', '[']);
    seg.redirects.iter().any(|r| wild(&r.target))
        || match dialect {
            Dialect::PowerShell => seg.argv.iter().any(wild),
            _ => seg.globs.iter().any(|(any, _)| *any),
        }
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
    let words: usize = segments
        .iter()
        .map(|s| s.argv.len() + s.redirects.len())
        .sum();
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
        let mut sctx = Ctx {
            depth: ctx.depth,
            prefix: prefix.clone(),
            stdin: seg.stdin || ctx.stdin,
            label,
            aliases: Vec::new(),
            platform: ctx.platform,
            dialect,
            globs: seg
                .argv
                .iter()
                .zip(&seg.globs)
                .filter(|(_, (any, _))| *any)
                .map(|(w, (_, first))| (w.clone(), *first))
                .collect(),
            find_exec: ctx.find_exec,
        };
        // POSIX drops a backslash before any character (`C:\x\git.exe` → `C:xgit.exe`), while
        // PowerShell and cmd keep it. Words that differ are remembered so that paths can use the
        // backslash form on Windows and protected-file checks look at both forms.
        sctx.aliases = seg
            .argv
            .iter()
            .zip(&seg.literal)
            .chain(seg.redirects.iter().map(|r| (&r.target, &r.literal)))
            .filter(|(p, l)| p != l)
            .map(|(p, l)| (p.clone(), l.clone()))
            .collect();
        let before = sctx.clone();
        let mut class = if seg.argv.is_empty() {
            PolicyClass::ReadOnly
        } else {
            rules::classify_argv(&seg.argv, &mut sctx, out)
        };
        // A program named with backslashes (`C:\tools\git.exe push --force`): classify the
        // backslash form of `argv[0]` too and keep the stricter class.
        if let (Some(p0), Some(l0)) = (seg.argv.first(), seg.literal.first()) {
            if p0 != l0 {
                let mut argv = seg.argv.clone();
                argv[0] = l0.clone();
                let mut other = Out::default();
                let mut octx = before;
                class = class.max(rules::classify_argv(&argv, &mut octx, &mut other));
                out.class = out.class.max(other.class);
                out.reasons.extend(other.reasons);
                out.dir_checks.extend(other.dir_checks);
                out.program_checks.extend(other.program_checks);
            }
        }
        for r in &seg.redirects {
            let intent = if r.write {
                PathIntent::Write
            } else {
                PathIntent::Read
            };
            if r.write && class == PolicyClass::ReadOnly && !is_device(&r.target) {
                class = PolicyClass::Command;
                out.raise(&sctx, class, "write redirection");
            }
            out.path(&sctx, &r.target, intent);
        }
        // Round 6 (B1): a wildcard in a command that changes something may expand to a
        // protected file (`cp x .gi[t]/confi[g]`).
        if class > PolicyClass::ReadOnly
            && class < PolicyClass::Unclassified
            && segment_has_wildcard(seg, dialect)
        {
            class = PolicyClass::Unclassified;
            out.raise(&sctx, class, "wildcard in a command that is not read-only");
        }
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

/// `PATHEXT` of Windows (round 6, B5): extensions cmd and `CreateProcess` try.
const PATHEXT: &[&str] = &[
    ".com", ".exe", ".bat", ".cmd", ".vbs", ".vbe", ".js", ".jse", ".wsf", ".wsh", ".msc", ".ps1",
];

/// Round 6 (B5): a file named like a program (with any `PATHEXT` extension, or as given when it
/// has one) in the working directory is found before `PATH` on Windows: `unclassified`.
fn check_programs(out: &mut Out, top: &Ctx, base: &ScopedPath) {
    for raw in std::mem::take(&mut out.program_checks) {
        let full = if is_absolute(&raw) {
            std::path::PathBuf::from(&raw)
        } else {
            base.as_path().join(&raw)
        };
        let mut candidates: Vec<std::path::PathBuf> = PATHEXT
            .iter()
            .map(|ext| {
                let mut name = full.clone().into_os_string();
                name.push(ext);
                std::path::PathBuf::from(name)
            })
            .collect();
        if full.extension().is_some() {
            candidates.push(full.clone());
        }
        if candidates
            .iter()
            .any(|c| std::fs::symlink_metadata(c).is_ok())
        {
            out.raise(
                top,
                PolicyClass::Unclassified,
                "a file in the working directory has the program's name",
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
/// (`command`, `cmd`, `commandLine`), its working directory (`cwd`, `workdir`) and fields that do
/// not change what runs (Claude Code's `description`, `timeout`, `run_in_background`; Codex's
/// `timeout_ms`).
const COMMAND_FIELDS: &[&str] = &[
    "command",
    "cmd",
    "commandLine",
    "cwd",
    "workdir",
    "description",
    "timeout",
    "timeout_ms",
    "run_in_background",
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
    // `cwd` (Claude Code and others), `workdir` (Codex). Both are checked; the first one
    // present is where relative command paths start.
    for key in ["cwd", "workdir"] {
        match raw_input.and_then(|r| r.get(key)) {
            None | Some(Value::Null) => {}
            Some(Value::String(dir)) => {
                checks.push((dir.clone(), PathIntent::Cwd, false));
                if cmd_ctx.prefix.is_none() {
                    cmd_ctx.prefix = Some(dir.clone());
                }
            }
            Some(_) => out.raise(&top, PolicyClass::Unclassified, "rawInput cwd malformed"),
        }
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
                    // A Windows program found as a `.cmd` shim reads its arguments through cmd.
                    for a in &argv {
                        windows_cmd_text(a, &actx, &mut out);
                    }
                    rules::classify_argv(&argv, &mut actx, &mut out);
                }
            }
        }
    }

    // The kind is agent-provided too: it can raise the class, never lower the command's.
    let kind = tool_call.get("kind").and_then(Value::as_str);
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
        for key in ["file_path", "path", "notebook_path"] {
            match raw.get(key) {
                None | Some(Value::Null) => {}
                Some(Value::String(p)) => checks.push((p.clone(), location_intent, true)),
                Some(_) => out.raise(&top, PolicyClass::Unclassified, "rawInput path malformed"),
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
                if !changes.is_empty() {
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
    check_dirs(&mut out, &top, scope, base);
    check_programs(&mut out, &top, base);

    let mut paths = Vec::with_capacity(checks.len());
    for (raw, intent, is_location) in checks {
        let decision = scope.check(&raw, Some(base), intent);
        let allowed = match &decision {
            ScopeDecision::Allow(p) => Some(p.as_path().to_owned()),
            _ => None,
        };
        if is_location {
            if matches!(intent, PathIntent::Write | PathIntent::Delete) && is_policy_file(&raw) {
                out.raise(
                    &top,
                    PolicyClass::ConfigWrite,
                    "writes protected configuration",
                );
            }
            match (kind, &allowed) {
                (Some("read" | "search"), None) => {
                    out.raise(&top, PolicyClass::Unclassified, "read location not allowed");
                }
                (Some("delete"), None) => {
                    out.raise(
                        &top,
                        PolicyClass::DestructiveCommand,
                        "delete location not allowed",
                    );
                }
                (Some("delete"), Some(p)) if std::fs::metadata(p).is_ok_and(|m| m.is_dir()) => {
                    out.raise(&top, PolicyClass::DestructiveCommand, "deletes a directory");
                }
                _ => {}
            }
        }
        if let Some(p) = &allowed {
            if matches!(intent, PathIntent::Write | PathIntent::Delete)
                && is_policy_file(&p.to_string_lossy())
            {
                out.raise(
                    &top,
                    PolicyClass::ConfigWrite,
                    "writes protected configuration",
                );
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
