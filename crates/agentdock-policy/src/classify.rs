//! Operation classification (P4-2, issue #8, ADR-0002 APR-1..APR-11, TR-3).
//!
//! [`classify_permission`] turns an ACP `session/request_permission` `toolCall` into the
//! contract's [`PolicyClass`] and checks every path it names with the P4-1 workspace scope.
//! It looks only at `kind`, `rawInput` (the command) and `locations`; the agent-written `title` is
//! used for the approval fingerprint and never for the class. `content` is read only for its
//! diffs, and never for the class: each diff's string path is checked by P4-1 into
//! [`Classification::paths`] and [`AutoExclusions::diff_not_allowed`], and a diff of a location
//! is an auto-approval fact.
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
//!   only from ACP edit / delete / move tools with `locations` (and no command; only
//!   Antigravity's new file, `is_antigravity_create`, needs no `locations`): every location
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
//! * `workspace_edit` comes only from `kind` edit, delete or move with `locations` (or from
//!   `is_antigravity_create`, whose `Path` is checked in their place). `changes`
//!   or another write field (`content`, `new_string`, `edits`, `new_source`, `new_path`, a move
//!   destination or source) under any other kind is `unclassified`. Edit and delete `rawInput`
//!   fields are a list (`EDIT_FIELDS`); `new_path` is checked by P4-1 as a write.
//! * An ACP edit, delete or move of protected configuration ([`is_policy_file`]: `.git`,
//!   `.github`, and from round 8 `.claude/settings.json`, `.claude/settings.local.json`,
//!   `.mcp.json`, `.vscode/tasks.json`, `.vscode/settings.json`, `.envrc`,
//!   `.cargo/config.toml`, `.cargo/config`, `.npmrc`, `rust-toolchain.toml`, `rust-toolchain`,
//!   and from round 9 `.yarnrc.yml`, `.yarnrc`, `NuGet.Config`, `global.json`; the list is not
//!   complete) is `unclassified`, as a shell write already was.
//! * `xargs`, `grep -R`, `rg --follow` / `-L`, `find -L` / `-follow`, `git log|show|diff
//!   --format|--pretty` with `%G` (signature checks run gpg) or a pretty name that is not
//!   built in (it comes from configuration), `git diff` with two positionals and no `--` (git
//!   may compare them with an implied `--no-index`), a `git push` remote that is not a plain
//!   remote name (a URL or a path), and every `gh` usage that reads a local file
//!   (`--body-file`, `--input`, `--notes-file`, `--template`, `--recover`, `-F`, `-T`, `@file`
//!   values, release assets, `ssh-key|gpg-key add`) or is `gist`, `codespace` or
//!   `attestation` are `unclassified`. The positionals of `git status|diff|log|show`
//!   (revisions included, since they cannot be told from paths) go to P4-1 as reads; their
//!   file options (`-O`, `--orderfile`) are `unclassified` from round 9.
//! * A relative `PATH` entry, or an empty one on a host other than Windows (both mean the
//!   working directory), is `unclassified` when a program is looked up.
//! * Nothing here ever turns a failure into `read_only` (APR-2, APR-7). The tokenizer is one
//!   linear pass with no regex (APR-3); recursion happens only per unwrap level (`bash -c`,
//!   `powershell -Command`), at most [`MAX_UNWRAP_DEPTH`] levels.
//! * On [`Platform::Windows`] a command string is also read as PowerShell and the stricter
//!   class wins; this deviates from the packet's nesting row, which becomes `unclassified` on
//!   Windows (owner-approved, fail closed).
//! * `del` on a directory and `Remove-Item` on a non-empty directory are destructive; that
//!   needs the file system, so [`classify_command`] makes them `unclassified` and
//!   [`classify_permission`] checks the target.
//!
//! **Round 9 principle (audited options only).** This supersedes the earlier rounds where they
//! differ:
//!
//! * Every rule that can give `read_only` or `command` lists its options by exact name (no
//!   abbreviations, no prefixes, no `--no-` forms). The audit table (`rules::audit::AUDIT`,
//!   also in PR #112's description) says for each allowed option whether it reads a path
//!   (checked by P4-1); options that read a list of paths or an argument file, follow
//!   symbolic links or junctions, or run a program, use the network or download are not
//!   allowed. A test compares the table with the option sets the rules use.
//! * Wrappers and shells that were not audited (`sudo`, `nice`, `nohup`, `command`, `exec`,
//!   `zsh`, options of `env` and `time`, `powershell` without `-NoProfile`, `git -p`) keep
//!   classes from `config_write` up; anything lower becomes `unclassified`.
//! * Device paths are exact (`/dev/null`, `/dev/stdin`, `/dev/stdout`, `/dev/stderr`,
//!   `/dev/fd/N`); any other `/dev` path is `unclassified`. (Round 13: in the POSIX dialect
//!   only. Round 15: there are no exact devices any more; every `/dev` path is
//!   `unclassified` in the POSIX dialect, see [`classify_word`].)
//! * `kind` read, search and think accept a short list of `rawInput` fields; read and search
//!   need a checked path or a location; `switch_mode` is `unclassified`.
//!
//! **Round 10 principle (typed values).** This supersedes the earlier rounds where they differ:
//!
//! * Every option value and positional of a rule that can give `read_only` or `command` is a
//!   path (checked by P4-1), a typed value (an integer, a listed name, or an identifier
//!   `[A-Za-z0-9_.-]+` that does not start with `-` or `.` and has no `..`), or a search
//!   pattern (only the pattern of `grep`, `rg` and `Select-String`); the command string of
//!   `bash -c` and `powershell -Command` is classified itself. Each option's type is in the
//!   audit table (`rules::audit::AUDIT`); a value outside its type is `unclassified`.
//! * Any word of such a command that starts with `@` or `~`, or holds `=@` or `=~` (an
//!   argument file, a home directory), is `unclassified`.
//! * Glob and path fields of read and search tools with `{`, `}` or a leading `~` are
//!   `unclassified`; another glob sends its directory prefix to P4-1, and the prefix may not
//!   hold `..`, be absolute or name a drive.
//! * git finds its repository by walking up from the working directory: a `read_only` git
//!   command is kept only when a workspace root holding the working directory has `.git`
//!   itself ([`classify_permission`]; [`classify_command`] has no file system and does not
//!   check).
//! * `kind` fetch is `command` (the packet's mapping); P4-3 should not auto-approve it (the
//!   URL is not checked here). Round 12: its `rawInput` must be `url` (one, `http` or
//!   `https`) and `prompt` only, or the call is `unclassified`.
//!
//! **Round 11: guarantee levels (round 12: B by category).** Rounds 8 to 10 were each sent back
//! for a new way in which a `read_only` command could still read outside the workspace (a shell
//! splitting quirk, a glob inside a tool, a link). A classifier of command text cannot promise
//! that; only OS-level isolation can (as for P5-1, #111). The promises are therefore in two
//! levels:
//!
//! * **G (guaranteed; tested; a bypass is a blocking bug):**
//!   * G1: a dangerous command of the six user-only classes ([`PolicyClass::user_only`]) is
//!     never classified lower.
//!   * G2: every path and path prefix written out in a command or in `rawInput` goes to P4-1;
//!     an `Ask` or `Deny` from P4-1 makes the call `unclassified`. Round 12: a PowerShell value
//!     after `-Name:` and a space is such a path, an empty path word is `unclassified`, and on
//!     Unix a word like `c:x` with a working directory is `unclassified` (it is relative there).
//!     Round 13: a path word has exactly two outcomes, P4-1 or `unclassified`;
//!     [`classify_word`] is the one decision. Round 15 (direction change): there is no
//!     exception for any word (rounds 13 and 14 skipped standard input `-`, POSIX devices and
//!     Windows `nul` under program, dialect and platform rules; each round found a program
//!     that reads such a word as a file). `-` goes to P4-1 as `<dir>/-`, `nul` and `NUL:` go
//!     to P4-1 (a reserved name there on Windows), and a `/dev` path is `unclassified` in the
//!     POSIX dialect and goes to P4-1 in PowerShell and cmd.
//!   * G3: the character allowlist, the value types and the audited option table apply at
//!     every entry point; what cannot be parsed is `unclassified`. Round 12: `kind: fetch` has
//!     a `rawInput` field list too (`url`, `prompt`; one `http` or `https` URL).
//!   * G4: G2 and G3 hold under the argument splitting each shell dialect really does
//!     (PowerShell's quirks included: a word that starts with one `-` and holds a `.` is split
//!     by PowerShell and is `unclassified`, see [`tokenize`]; `-Name: value` binds `value`).
//! * **B (best effort): a `read_only` or `command` call does not read outside the workspace.**
//!   The known limits are grouped in categories (round 12). Each lists examples and who closes
//!   it; **no category's examples are guaranteed to be complete** (this applies to every
//!   category). A read outside the workspace that falls in one of these categories is a
//!   non-blocking finding; only a G1 to G4 violation is blocking.
//!   * **B-a: links below a directory or glob that this module does not see.** Detected (a read
//!     or search tool's directory, path field or glob directory is scanned breadth-first; one
//!     budget of 3000 directories and 250 ms per call, over it `unclassified`): Unix symbolic
//!     links; on Windows symbolic links, junctions and every other reparse point
//!     (`FILE_ATTRIBUTE_REPARSE_POINT`: volume mount points, AppExecLinks, cloud-file
//!     placeholders, deduplicated files), whatever Rust's `is_symlink` says. Not detected
//!     (examples): hard links (a second name of a file outside the workspace looks like a
//!     regular file), Unix bind mounts and FUSE mounts (a directory, not a link), links made
//!     after the scan, and links below directories a shell command walks (`ls -R`, `rg`,
//!     `grep -r`, `find` without the removed link options do not follow them by default, which
//!     is trusted). Closes it: OS-level isolation (later; an owner decision).
//!   * **B-b: a tool reads outside the workspace through its own configuration or metadata.**
//!     git examples: repository discovery walking up from the working directory (`HEAD`, `.git`
//!     above the workspace), `objects/info/alternates`, `commondir`, a gitfile (`gitdir:`) of a
//!     linked worktree or submodule, `include.path` / `includeIf`, a bare repository. This
//!     module only checks, best effort, that the workspace root holds a repository (a gitfile,
//!     or a `.git` directory whose `HEAD` holds `ref: refs/...` or an object id, with `objects/`
//!     and `refs/` directories) and that no `.git` or bare-looking directory lies between the
//!     working directory and the root ([`classify_permission`] only). **Closes it for git:
//!     P4-3**, which before it auto-approves a git `read_only` calls P5-1's layout check in
//!     `crates/agentdock-integrations/src/git.rs` (on `main`). That check (main at `b739480`):
//!     no git discovery (Rust finds the work tree, resolves the git dir and common dir and runs
//!     git with `GIT_DIR`, `GIT_COMMON_DIR`, `GIT_WORK_TREE`, `GIT_CEILING_DIRECTORIES` and
//!     `-c safe.bareRepository=explicit`); accepted shapes only, compared after canonicalize
//!     with network paths refused (a regular repository whose `.git` is a real directory
//!     without `commondir`; a linked worktree whose gitfile, `commondir` and `gitdir` agree; a
//!     submodule below the enclosing repository's `modules/`); refused: `--separate-git-dir`,
//!     bare repositories, other gitfile targets, `objects/info/alternates` and
//!     `http-alternates`, files in `<common>/remotes` or `<common>/branches`, UNC values in
//!     layout files, links directly inside the git dir or common dir, a working directory
//!     outside any repository that has `HEAD`, `commondir` or `gitdir`, more than 256
//!     worktrees or modules; a nested `.git` of untracked directories is scanned (3000
//!     directories or 250 ms, then it stops without refusing: B there too); the repository
//!     config is an allowlist (`ALLOWED_REPO_KEYS`, preflight `git config --list
//!     --show-origin --show-scope`, `include.path` refused, `--no-includes`); every call gets
//!     `safe_config` and `--no-pager`. `resolve_layout` is private on `main`, and the agent
//!     runs git itself (not through `Git::run`): P5-1 has to expose the layout check, and P4-3
//!     has to run it on the command's working directory before it auto-approves (round 13
//!     correction).
//!     Other tools (examples): cargo (`.cargo/config.toml` in parent directories,
//!     `CARGO_HOME`), npm (`.npmrc`, a parent `package.json` workspace), pytest (rootdir,
//!     `pytest.ini` / `pyproject.toml` / `conftest.py` above), go (`go.work` above, `GOFLAGS`),
//!     dotnet (`Directory.Build.*`, `NuGet.Config`, `global.json` above). Closes it: P5 sets
//!     the environment for the tools it starts; P4-3 decides whether to auto-approve them.
//!   * **B-c: an agent adapter's own tools.** How the adapter's read, search, glob or fetch
//!     tool resolves a path, follows links, expands a glob, reads ignore files or follows
//!     redirects is the adapter's code. A fetch URL is checked for its form only (round 13:
//!     `http(s)://`, a host without user information, no spaces); which host it reaches
//!     (`localhost`, `[::1]`, a private address: server-side request forgery) is not, so P4-3
//!     should not auto-approve `kind: fetch`. Closes it: OS-level isolation (later); P4-3 shows
//!     the raw input.
//!   * **B-d: `command` runs workspace code** (build scripts, tests, hooks, npm scripts, a
//!     `Makefile`), which can read anywhere the process can; see "Limits" below. Closes it:
//!     OS-level isolation (later), and the owner decision on auto-approving `command`.
//!
//! Whether "`read_only` never reads outside the workspace" must become a G is an owner
//! decision; it needs OS-level isolation, not this classifier.
//!
//! # Limits (APR-11: defense in depth, not a guarantee)
//!
//! Classification is a heuristic over the text an agent shows before it acts. It cannot see
//! shell aliases and functions, Git aliases that shadow nothing (an unknown Git subcommand is
//! `unclassified` for that reason), repository configuration that changes what a command does
//! (for example a configured `+` push refspec or diff drivers), what workspace code does when a
//! listed tool runs it (`npm test`, `make`, `cargo build` scripts are `command`). (Round 8:
//! `xargs`, whose arguments are read at run time, is `unclassified`.) When an agent runs in
//! its own bypass mode it asks nothing, and nothing is classified. (Round 12: this is category
//! B-d of the guarantee levels above; `command` is not a confinement class.)
//!
//! # Paths
//!
//! Path arguments of file commands (round 8: including the positionals of
//! `git status|diff|log|show`, and `new_path` of an edit), `cd` targets,
//! `git -C`, `rawInput.cwd`
//! / `workdir`, `rawInput.file_path` / `path` / `notebook_path` / `Path` (exact case) /
//! `paths[]`, the keys (and
//! every move destination, nested ones included) of `rawInput.changes`, every
//! `locations[].path` and the `path` of every `content` diff are checked
//! with [`WorkspaceScope::check`]. A malformed field is `unclassified`, except a diff: a diff
//! whose `path` is not a string does not count (it is no diff of a location) and is not
//! checked, and a diff path never changes the class (review of #254: a user Deny rule of the
//! class must still match); what P4-1 does not `Allow` is in `paths` and sets
//! [`AutoExclusions::diff_not_allowed`]. Under a kind other than `edit`, any `content` diff
//! sets `diff_not_allowed` (review of #256), a diff whose `path` is not a string included. On
//! Windows the paths are the union of the POSIX and PowerShell readings. Relative paths
//! follow `cd` / `pushd` / `Set-Location` within the same command line (APR-4); an unknown
//! target (`cd`, `cd -`, `popd`, `~`) is `unclassified`. (Round 8: a command line is one
//! command, and redirections and globs are outside the allowlist.) Every path P4-1 does not
//! `Allow`, a diff path excepted, makes the call `unclassified` (round 8). Writes to protected
//! configuration (anything under or named
//! `.git`, any file named `config`, `HEAD` or `commondir` (a directory with `objects` and `refs`
//! is a repository git may be pointed at), `.github/workflows/`, any `policy.json`, and link
//! targets among them) are at least [`PolicyClass::ConfigWrite`] (APR-9, APR-10); round 8:
//! from an ACP tool or with a path P4-1 resolves, `unclassified`. The decisions are returned
//! in [`Classification::paths`]; refusing on a `Deny` is P4-3's job. A `Delete` decision is P4-1's: see `path_scope` for links, `\\?\` prefixes and
//! TOCTOU.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use agentdock_core::ids::Sha256Hex;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::fs_guard::is_secret_read;
use crate::path_scope::lexical::{lexical_check, lexical_relative, LexicalResult};
use crate::path_scope::{PathIntent, ScopeDecision, ScopedPath, WorkspaceScope};

mod rules;
pub mod tokenize;

use tokenize::Dialect;
pub use tokenize::{split_segments, Segment};

/// Backend classification of an operation (schema `$defs.PolicyClass`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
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
    /// P4-7 PR 3b: facts for `rules::exclude_from_auto` only; they never change `class`.
    pub exclusions: AutoExclusions,
}

/// The ACP `kind` as the auto-approval path lists it (P4-7). `Other` = absent, `other`, `fetch`,
/// `delete`, `move`, `switch_mode` and every string not listed here (fail closed for kinds added
/// to ACP later), and a `think` whose `rawInput` names no `THINK_FIELDS` value.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum AutoKind {
    Read,
    Search,
    Think,
    Edit,
    Execute,
    #[default]
    Other,
}

impl AutoKind {
    fn of(kind: Option<&str>) -> Self {
        match kind {
            Some("read") => Self::Read,
            Some("search") => Self::Search,
            Some("think") => Self::Think,
            Some("edit") => Self::Edit,
            Some("execute") => Self::Execute,
            _ => Self::Other,
        }
    }
}

/// What a request does that an auto-approval of its class must not cover (P4-7 Q6, Q10–Q12).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AutoExclusions {
    pub kind: AutoKind,
    /// Some segment entered `git_rule` (any git invocation, whatever its class).
    pub runs_git: bool,
    /// A checked path with `PathIntent::Delete`, or a non-null move field (`move_path` or a
    /// `MOVE_DESTINATIONS` key of a `changes` entry or of its `add`, `update` or `delete`
    /// object, a `rawInput` key in `MOVE_DESTINATIONS`), or a `kind: edit` with neither a
    /// non-null `rawInput` value nor a `content` diff of one of its locations (`has_diff`);
    /// never the kind alone.
    pub delete_or_move: bool,
    /// `is_secret_read` on a root-relative form (canonical or lexical) of a checked path that is
    /// not `PathIntent::Cwd`; a path with no lexical form counts as secret.
    pub secret_read: bool,
    /// A string `path` of a `content` diff that P4-1 does not `Allow`, that is protected
    /// configuration, that starts with `~` or has braces, or that P4-1 is not asked about (too
    /// long, too deep, over [`MAX_CHECKED_PATHS`]); or any `content` diff under a `kind` other
    /// than `edit` (review of #256). Review of #254: these never change the class, so a user
    /// Deny rule of the class still matches; a `review` session denies (`decide_reviewer`).
    pub diff_not_allowed: bool,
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
    /// Round 10 (B2): working directories of `read_only` git commands; a workspace root that
    /// holds the directory must have `.git` itself (git would otherwise search above it).
    pub git_checks: Vec<String>,
    /// P4-7 Q6, Q10: set on entry of `git_rule`, for every git invocation.
    pub runs_git: bool,
    /// P4-7 Q11 (#246 review): a `pattern`, `glob` or `include` value with no wildcard, joined
    /// to its root: a file it names is judged like a checked path for `secret_read` only.
    pub glob_names: Vec<String>,
}

impl Default for Out {
    fn default() -> Self {
        Self {
            class: PolicyClass::ReadOnly,
            reasons: Vec::new(),
            paths: Vec::new(),
            dir_checks: Vec::new(),
            program_checks: Vec::new(),
            git_checks: Vec::new(),
            runs_git: false,
            glob_names: Vec::new(),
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
        match word_error(ctx, name) {
            Some(reason) => self.raise(ctx, PolicyClass::Unclassified, reason),
            None => self.program_checks.push(join(ctx.prefix.as_deref(), name)),
        }
    }

    /// Round 10 (B2): records the working directory of a `read_only` git command.
    pub(crate) fn git_check(&mut self, ctx: &Ctx) {
        self.git_checks
            .push(ctx.prefix.clone().unwrap_or_else(|| ".".to_owned()));
    }

    /// Records a delete target whose class depends on whether it is a directory.
    pub(crate) fn dir_check(&mut self, ctx: &Ctx, raw: &str, nonempty_only: bool) {
        match word_error(ctx, raw) {
            Some(reason) => self.raise(ctx, PolicyClass::Unclassified, reason),
            None => self
                .dir_checks
                .push((join(ctx.prefix.as_deref(), raw), nonempty_only)),
        }
    }

    /// Records a path operand (a positional argument). Writes to protected configuration raise
    /// the class to at least `config_write`. (Round 8: a command word has no wildcard.) Round
    /// 13: what the word is comes from [`classify_word`] only.
    pub(crate) fn path(&mut self, ctx: &Ctx, raw: &str, intent: PathIntent) {
        self.path_at(ctx, raw, intent);
    }

    /// Round 13: records a path given as an option's value (`grep -f`, `rg --ignore-file`).
    /// Round 15: the same as [`Out::path`]; kept so rules say which kind of word it is.
    pub(crate) fn option_path(&mut self, ctx: &Ctx, raw: &str, intent: PathIntent) {
        self.path_at(ctx, raw, intent);
    }

    /// Round 13: the one place a path word is recorded. Round 15: it goes to P4-1 (recorded)
    /// or makes the call `unclassified`; there is no third outcome.
    fn path_at(&mut self, ctx: &Ctx, raw: &str, intent: PathIntent) {
        match classify_word(ctx, raw) {
            Word::Unclassified(reason) => self.raise(ctx, PolicyClass::Unclassified, reason),
            Word::Path => {
                self.policy_check(ctx, raw, intent);
                self.paths.push((join(ctx.prefix.as_deref(), raw), intent));
            }
        }
    }
}

/// Round 13: what a path word is, from [`classify_word`]. Round 15: only these two (the
/// `NotAPath` outcome and the `NOT_PATH_RULES` table of rounds 13 and 14 were removed).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Word {
    /// It goes to P4-1.
    Path,
    /// The call is `unclassified` for this reason.
    Unclassified(&'static str),
}

/// Round 13: why a word cannot be a path at all (the call is then `unclassified`): an empty
/// word (round 12, B1), or on Unix with a working directory a word like `c:x` (round 12, B2:
/// relative there, while [`join`] reads it as a drive).
fn word_error(ctx: &Ctx, raw: &str) -> Option<&'static str> {
    let b = raw.as_bytes();
    let drive_like = b.len() >= 2 && b[1] == b':' && b[0].is_ascii_alphabetic();
    if raw.is_empty() {
        Some("empty path")
    } else if drive_like && ctx.platform != Platform::Windows && ctx.prefix.is_some() {
        Some("a word like c:x on Unix with a working directory")
    } else {
        None
    }
}

/// Round 13 (B1): the single decision on a path word. Round 15 (direction change): there is
/// no exception for any word. Whether `-`, `/dev/null` or `nul` is a device or standard input
/// depends on the program that reads it (GNU, BSD, MSYS, Cygwin, a native Windows program, a
/// cmdlet), which cannot be listed; so every path word is a path:
///
/// * [`word_error`] makes the call `unclassified`;
/// * in the POSIX dialect any `/dev` path (any case) is `unclassified` (on Unix it is outside
///   the workspace anyway; on Windows a native program opens `C:\dev\...`);
/// * everything else goes to P4-1: `-` is `<dir>/-`, and `nul`, `NUL:` and other reserved
///   names are refused by P4-1 on Windows.
pub(crate) fn classify_word(ctx: &Ctx, raw: &str) -> Word {
    if let Some(reason) = word_error(ctx, raw) {
        return Word::Unclassified(reason);
    }
    let lower = raw.to_ascii_lowercase();
    let dev = lower == "/dev" || lower.starts_with("/dev/") || lower.starts_with("/dev\\");
    if ctx.dialect == Dialect::Posix && dev {
        return Word::Unclassified("device path");
    }
    Word::Path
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
/// its files). Round 9: also `.yarnrc.yml`, `.yarnrc`, `NuGet.Config` and `global.json`
/// (package sources and SDK or toolchain selection), and round 10 `Directory.Build.rsp`,
/// `Directory.Build.props`, `Directory.Build.targets` and `Directory.Packages.props` (MSBuild
/// reads them for every build below their directory). The list is not complete: other files
/// that later commands read (for example `Directory.Build.props`, `Makefile`, `package.json`
/// scripts) are workspace code, which `command` already covers.
pub fn is_policy_file(path: &str) -> bool {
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
                | ".yarnrc.yml"
                | ".yarnrc"
                | "nuget.config"
                | "global.json"
                | "directory.build.rsp"
                | "directory.build.props"
                | "directory.build.targets"
                | "directory.packages.props"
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
        for p in sub.git_checks {
            if !out.git_checks.contains(&p) {
                out.git_checks.push(p);
            }
        }
        out.runs_git |= sub.runs_git;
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
        if out.paths.len() + out.dir_checks.len() + out.program_checks.len() + out.git_checks.len()
            > MAX_CHECKED_PATHS
        {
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
///
/// It has no workspace scope and no file system: it does not check paths with P4-1, the
/// workspace root's `.git` (round 10, B2), bare repositories or `.git` below it, programs in the
/// working directory, or links below directories (round 11). P4-3 auto-approves only the
/// results of [`classify_permission`], never of this function.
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

/// Round 10 (B2): git finds its repository by walking up from the working directory, past the
/// workspace when no `.git` stops it. A `read_only` git command is kept only when the most
/// specific workspace root that holds its working directory has `.git` itself. P5-1
/// (`agentdock-integrations` `git.rs`) instead selects the repository itself and sets
/// `GIT_CEILING_DIRECTORIES`; an agent's git is not started that way, so the classifier checks
/// the layout. Round 11: the root's `.git` must be a repository marker (a gitfile, or a
/// directory; round 12: whose `HEAD` holds `ref: refs/...` or an object id, with `objects/` and
/// `refs/` directories; a link is not accepted), and no directory from the working directory up
/// to the root (the root excluded) may hold a `.git` or look like a bare repository (`HEAD` and
/// `objects/`), which git would take first. Round 12: this check is **best effort (B-b)**; a
/// gitfile, `commondir` or `alternates` may still point outside the workspace. P4-3 is to call
/// P5-1's layout check before it auto-approves a git `read_only` (module docs, B-b).
fn check_git_roots(out: &mut Out, top: &Ctx, scope: &WorkspaceScope, base: &ScopedPath) {
    for raw in std::mem::take(&mut out.git_checks) {
        let reason = match scope.check(&raw, Some(base), PathIntent::Cwd) {
            ScopeDecision::Allow(dir) => git_layout(dir.as_path(), scope.roots()),
            _ => Some("git: working directory not allowed"),
        };
        if let Some(reason) = reason {
            out.raise(top, PolicyClass::Unclassified, reason);
        }
    }
}

/// Round 11: why git in `dir` might not use the repository at the workspace root, if it might.
fn git_layout(dir: &Path, roots: &[PathBuf]) -> Option<&'static str> {
    let Some(root) = roots
        .iter()
        .filter(|r| dir.starts_with(r))
        .max_by_key(|r| r.as_os_str().len())
    else {
        return Some("git: working directory outside the workspace roots");
    };
    let exists = |p: &Path| std::fs::symlink_metadata(p).is_ok();
    let marker = match std::fs::symlink_metadata(root.join(".git")) {
        Ok(m) if m.is_file() => true,
        Ok(m) if m.is_dir() => git_dir_marker(&root.join(".git")),
        _ => false,
    };
    if !marker {
        return Some(
            "git: no repository (.git with HEAD, objects/ and refs/, or a gitfile) at the workspace root (git would search above the workspace)",
        );
    }
    let mut level = dir;
    while level != root.as_path() {
        let bare = exists(&level.join("HEAD"))
            && std::fs::symlink_metadata(level.join("objects")).is_ok_and(|m| m.is_dir());
        if exists(&level.join(".git")) || bare {
            return Some("git: a .git or a bare repository below the workspace root");
        }
        match level.parent() {
            Some(parent) => level = parent,
            None => break,
        }
    }
    None
}

/// Round 12 (best effort, B-b): a `.git` directory that git takes as a repository: `HEAD` is a
/// regular file (at most 1 KiB) holding `ref: refs/<name>` (no empty or `..` component) or an
/// object id (40 or 64 hex digits), and `objects/` and `refs/` are directories (not links).
fn git_dir_marker(git: &Path) -> bool {
    let is_dir = |p: &Path| std::fs::symlink_metadata(p).is_ok_and(|m| m.is_dir());
    let head = git.join("HEAD");
    let head_ok = std::fs::symlink_metadata(&head).is_ok_and(|m| m.is_file() && m.len() <= 1024)
        && std::fs::read_to_string(&head).is_ok_and(|h| head_content_ok(h.trim_end()));
    head_ok && is_dir(&git.join("objects")) && is_dir(&git.join("refs"))
}

/// Round 12: `ref: refs/<name>` or a SHA-1 or SHA-256 object id.
fn head_content_ok(head: &str) -> bool {
    if let Some(name) = head.strip_prefix("ref: refs/") {
        return !name.is_empty()
            && !name.contains(char::is_whitespace)
            && name.split('/').all(|c| !c.is_empty() && c != "..");
    }
    matches!(head.len(), 40 | 64) && head.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Round 11 (B2): bounds of the link scan below a read or search directory (those of #111's
/// nested `.git` scan). Round 12: one budget per [`classify_permission`] call, shared by every
/// directory it scans (250 ms keeps the permission prompt responsive whatever the number of
/// fields; over the budget the call is `unclassified`, which only asks the user).
const LINK_SCAN_MAX_DIRS: usize = 3000;
const LINK_SCAN_MAX_TIME: std::time::Duration = std::time::Duration::from_millis(250);

/// A symlink or, on Windows, any reparse point (junction, mount point, cloud placeholder), as
/// in `agentdock-integrations` `git.rs`.
#[cfg(windows)]
fn is_link(meta: &std::fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
    meta.file_type().is_symlink() || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

#[cfg(not(windows))]
fn is_link(meta: &std::fs::Metadata) -> bool {
    meta.file_type().is_symlink()
}

/// Round 11 (B2): a read or search tool given a directory or a glob may follow a link below it
/// out of the workspace. Breadth-first below each directory: any link is an error, and so is a
/// directory that cannot be read. Round 12: one scanner per call; the directory count (only
/// directories count, not files) and the time are shared by every directory scanned, and after
/// the first error nothing more is walked (the same error is returned). The result does not
/// depend on the order `read_dir` returns entries in.
#[derive(Debug)]
struct LinkScan {
    /// Set by the first scan (round 13: the budget covers scanning only).
    start: Option<std::time::Instant>,
    max_dirs: usize,
    max_time: std::time::Duration,
    /// Directories walked so far in this call.
    dirs: usize,
    error: Option<&'static str>,
}

impl LinkScan {
    fn new() -> Self {
        Self::bounded(LINK_SCAN_MAX_DIRS, LINK_SCAN_MAX_TIME)
    }

    fn bounded(max_dirs: usize, max_time: std::time::Duration) -> Self {
        Self {
            start: None,
            max_dirs,
            max_time,
            dirs: 0,
            error: None,
        }
    }

    fn scan(&mut self, top: &Path) -> Result<(), &'static str> {
        if let Some(e) = self.error {
            return Err(e);
        }
        let result = self.walk(top);
        if let Err(e) = result {
            self.error = Some(e);
        }
        result
    }

    fn walk(&mut self, top: &Path) -> Result<(), &'static str> {
        const OVER: &str = "the link scan below read or search directories is over its bound";
        const UNREADABLE: &str = "a directory below a read or search path cannot be scanned";
        let start = *self.start.get_or_insert_with(std::time::Instant::now);
        let mut queue = std::collections::VecDeque::from([top.to_path_buf()]);
        while let Some(dir) = queue.pop_front() {
            if self.dirs >= self.max_dirs {
                return Err(OVER);
            }
            self.dirs += 1;
            for entry in std::fs::read_dir(&dir).map_err(|_| UNREADABLE)? {
                if start.elapsed() >= self.max_time {
                    return Err(OVER);
                }
                let path = entry.map_err(|_| UNREADABLE)?.path();
                let meta = std::fs::symlink_metadata(&path).map_err(|_| UNREADABLE)?;
                if is_link(&meta) {
                    return Err(
                        "a symbolic link, junction or reparse point below a read or search path",
                    );
                }
                if meta.is_dir() {
                    queue.push_back(path);
                }
            }
        }
        Ok(())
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
/// (`command`, `cmd`, `commandLine`, Antigravity CLI 1.5.30's `CommandLine`), its working
/// directory (`cwd`, `workdir`, Gemini CLI's `dir_path`, resolved against its target directory)
/// and fields that do not change what runs (Claude Code's `description`, `timeout`,
/// `run_in_background`, `dangerouslyDisableSandbox` when `false`; Codex's `timeout_ms`; Gemini
/// CLI's `is_background`, `delay_ms`; Antigravity's `WaitMsBeforeAsync` when a number and
/// `toolSummary` when a string). Exact case: Antigravity's `SafeToAutoRun` is the agent's own
/// judgement and stays unknown.
const COMMAND_FIELDS: &[&str] = &[
    "command",
    "cmd",
    "commandLine",
    "CommandLine",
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
    "WaitMsBeforeAsync",
    "toolSummary",
];

/// Round 7: `rawInput` fields of an ACP move tool. The destination fields are written paths,
/// the source fields deleted ones; any other field is `unclassified`.
const MOVE_DESTINATIONS: &[&str] = &["destination", "newPath", "new_path", "target"];
const MOVE_SOURCES: &[&str] = &["source", "oldPath", "old_path"];
const MOVE_OTHER: &[&str] = &["path", "file_path"];

/// Round 8 (N6): `rawInput` fields of an ACP edit or delete tool (Claude Code `Edit`,
/// `MultiEdit`, `Write`, `NotebookEdit`; Gemini CLI `replace`, `write_file`; Codex `changes`;
/// Antigravity CLI 1.5.30 [`ANTIGRAVITY_EDIT_FIELDS`]). Compared in exact case: a lower-case
/// `target` is a move destination. Any other field is `unclassified`; `new_path` is a written
/// path.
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
    "Path",
    "Target",
    "Replacement",
];

/// Antigravity CLI 1.5.30's edit: `Path`, `Target` (the old text) and `Replacement`. Known only as
/// a whole: when one is present, all three are strings and there is no other field (or the call is
/// the new file of [`is_antigravity_create`]). `Target` is
/// not checked as a path, so in any other shape, where it might be one, the call is
/// `unclassified`. `Path` goes to P4-1 in every shape.
const ANTIGRAVITY_EDIT_FIELDS: [&str; 3] = ["Path", "Target", "Replacement"];

/// Antigravity CLI 1.5.30's request for a new file: `kind: edit` and exactly the strings `Path`
/// and `Content`, as `session/request_permission` carried it on 2026-12-23. `Content` is known
/// nowhere else, so it is not in [`EDIT_FIELDS`]. Whether the request has `locations` was not
/// recorded, so none are needed: `Path` goes to P4-1 as a write like a location, and any
/// `locations` are checked too.
fn is_antigravity_create(kind: Option<&str>, raw_input: Option<&Value>) -> bool {
    kind == Some("edit")
        && raw_input.and_then(Value::as_object).is_some_and(|raw| {
            raw.len() == 2
                && ["Path", "Content"]
                    .iter()
                    .all(|k| raw.get(*k).is_some_and(Value::is_string))
        })
}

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

/// Round 9 (B6): `rawInput` fields of a read tool (Claude Code `Read`; Gemini CLI `read_file`,
/// `read_many_files`, `list_directory`), compared in lower case. Path fields go to P4-1 as
/// reads; any other field is `unclassified`.
const READ_FIELDS: &[&str] = &[
    "file_path",
    "path",
    "absolute_path",
    "notebook_path",
    "dir_path",
    "paths",
    "offset",
    "limit",
    "pages",
    "include",
    "exclude",
    "ignore",
    "recursive",
    "usedefaultexcludes",
];

/// Round 9 (B6): `rawInput` fields of a search tool (Claude Code `Grep`, `Glob`; Gemini CLI
/// `search_file_content`, `glob`), compared in lower case.
const SEARCH_FIELDS: &[&str] = &[
    "pattern",
    "path",
    "dir_path",
    "glob",
    "include",
    "exclude",
    "ignore",
    "type",
    "output_mode",
    "-a",
    "-b",
    "-c",
    "-n",
    "-i",
    "head_limit",
    "offset",
    "multiline",
    "case_sensitive",
    "respect_git_ignore",
    "respect_gemini_ignore",
];

/// Round 9 (B6): `rawInput` fields of a think tool (Claude Code `TodoWrite`, `Task`), compared
/// in lower case. None names a path.
const THINK_FIELDS: &[&str] = &["todos", "thought", "description", "prompt", "subagent_type"];

/// `rawInput` is an object with a non-null value.
fn shows_raw_input(raw_input: Option<&Value>) -> bool {
    raw_input
        .and_then(Value::as_object)
        .is_some_and(|raw| raw.values().any(|v| !v.is_null()))
}

/// `content` holds an ACP `Diff` (`type: diff` with a string `path` and `newText`) of a location:
/// its path has the [`lexical_form`] of a `locations[].path` (#252 review: a diff of another file
/// shows nothing of the request).
fn has_diff(
    tool_call: &Value,
    scope: &WorkspaceScope,
    base: &ScopedPath,
    platform: Platform,
) -> bool {
    let form = |p: &str| lexical_form(p, scope, base, platform);
    let located: HashSet<String> = tool_call
        .get("locations")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|l| l.get("path").and_then(Value::as_str))
        .filter_map(form)
        .collect();
    tool_call
        .get("content")
        .and_then(Value::as_array)
        .is_some_and(|items| {
            items.iter().any(|item| {
                item.get("type").and_then(Value::as_str) == Some("diff")
                    && item.get("newText").is_some_and(Value::is_string)
                    && item
                        .get("path")
                        .and_then(Value::as_str)
                        .and_then(form)
                        .is_some_and(|d| located.contains(&d))
            })
        })
}

/// The `path` of every `content` item of `type: diff` (written by the tool).
fn diff_paths(tool_call: &Value) -> impl Iterator<Item = &str> {
    tool_call
        .get("content")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|item| item.get("type").and_then(Value::as_str) == Some("diff"))
        .filter_map(|item| item.get("path").and_then(Value::as_str))
}

/// A non-null `rawInput` field of [`THINK_FIELDS`], compared in lower case.
fn names_think_field(raw_input: Option<&Value>) -> bool {
    raw_input.and_then(Value::as_object).is_some_and(|raw| {
        raw.iter()
            .any(|(k, v)| !v.is_null() && THINK_FIELDS.contains(&k.to_ascii_lowercase().as_str()))
    })
}

/// Round 9 (B6): path fields of read and search tools (one path each; `paths` is a list).
const PATH_FIELDS: &[&str] = &[
    "file_path",
    "path",
    "absolute_path",
    "notebook_path",
    "dir_path",
];

/// Round 9 (B6): glob fields of read and search tools (a string or a list of strings),
/// relative to the checked `path` (or the working directory). Grep's regex `pattern` is read
/// as a glob too (stricter).
const GLOB_FIELDS: &[&str] = &["pattern", "glob", "include", "exclude", "ignore"];

/// `*`, `?` or `[`: a path field that is a glob.
fn has_glob_chars(p: &str) -> bool {
    p.contains(['*', '?', '['])
}

/// Round 10 (B1): the directory a glob starts from: the text before the first glob character,
/// up to its last separator (with no glob character: the whole value when `whole`, otherwise
/// up to the last separator). `None` (`unclassified`) for `{` or `}`, a leading `~`, a `..`
/// component, or an absolute or drive prefix: what the glob reads may then lie outside its
/// root. The prefix itself goes to P4-1. Any `..` component (after a wildcard too), and a
/// wildcard component that starts with `.`, `[` or `?` (it may match `..`: `.[.]`, `[.][.]`,
/// `?.`), are `None` as well.
fn glob_prefix(glob: &str, whole: bool) -> Option<&str> {
    if glob.contains(['{', '}']) || glob.starts_with('~') {
        return None;
    }
    let may_climb = |c: &str| c == ".." || (has_glob_chars(c) && c.starts_with(['.', '[', '?']));
    if glob.split(['/', '\\']).any(may_climb) {
        return None;
    }
    let first = glob.find(['*', '?', '[']);
    let literal = &glob[..first.unwrap_or(glob.len())];
    if is_absolute(literal) {
        return None;
    }
    if first.is_none() && whole {
        return Some(glob);
    }
    Some(literal.rfind(['/', '\\']).map_or("", |k| &glob[..k]))
}

/// Round 9 (B6): checks the `rawInput` of a read, search or think tool against its field list.
/// Path fields are pushed to `checks` (reads, as locations); returns how many there are.
/// Round 10 (B1): a path field that is a glob is checked through its prefix, and each glob
/// field sends its prefix (joined to the path field, or the working directory) to P4-1.
fn read_like_fields(
    kind: &str,
    raw: &serde_json::Map<String, Value>,
    checks: &mut Vec<(String, PathIntent, bool)>,
    out: &mut Out,
    top: &Ctx,
) -> usize {
    let list = match kind {
        "read" => READ_FIELDS,
        "search" => SEARCH_FIELDS,
        _ => THINK_FIELDS,
    };
    let bad_glob = |out: &mut Out| {
        out.raise(
            top,
            PolicyClass::Unclassified,
            "rawInput glob or path with braces, a leading ~, .., or an absolute or drive prefix",
        );
    };
    // The directory that glob fields are relative to.
    let root = raw
        .iter()
        .filter(|(k, _)| PATH_FIELDS.contains(&k.to_ascii_lowercase().as_str()))
        .find_map(|(_, v)| v.as_str())
        .map(str::to_owned);
    let mut named = 0;
    let mut path = |p: &str, out: &mut Out, checks: &mut Vec<(String, PathIntent, bool)>| {
        named += 1;
        if !has_glob_chars(p) {
            checks.push((p.to_owned(), PathIntent::Read, true));
            return;
        }
        match glob_prefix(p, true) {
            Some("") => checks.push((".".to_owned(), PathIntent::Read, true)),
            Some(prefix) => checks.push((prefix.to_owned(), PathIntent::Read, true)),
            None => bad_glob(out),
        }
    };
    for (key, value) in raw {
        let k = key.to_ascii_lowercase();
        if !list.contains(&k.as_str()) {
            out.raise(
                top,
                PolicyClass::Unclassified,
                "rawInput field not in the known list for this kind",
            );
            continue;
        }
        if kind == "think" {
            continue;
        }
        let malformed = |out: &mut Out| {
            out.raise(top, PolicyClass::Unclassified, "rawInput field malformed");
        };
        if PATH_FIELDS.contains(&k.as_str()) {
            match value {
                Value::Null => {}
                Value::String(p) => path(p, out, checks),
                _ => malformed(out),
            }
        } else if k == "paths" {
            match value {
                Value::Array(items) => {
                    for item in items {
                        match item.as_str() {
                            Some(p) => path(p, out, checks),
                            None => malformed(out),
                        }
                    }
                }
                Value::Null => {}
                _ => malformed(out),
            }
        } else if GLOB_FIELDS.contains(&k.as_str()) {
            let globs: Vec<&str> = match value {
                Value::Null => Vec::new(),
                Value::String(g) => vec![g.as_str()],
                Value::Array(items) => {
                    let strings: Option<Vec<&str>> = items.iter().map(Value::as_str).collect();
                    match strings {
                        Some(s) => s,
                        None => {
                            malformed(out);
                            continue;
                        }
                    }
                }
                _ => {
                    malformed(out);
                    continue;
                }
            };
            for g in globs {
                if !has_glob_chars(g) && matches!(k.as_str(), "pattern" | "glob" | "include") {
                    out.glob_names.push(join(root.as_deref(), g));
                }
                match glob_prefix(g, false) {
                    None => bad_glob(out),
                    // Round 11 (B2): the glob walks its root (or the working directory).
                    Some("") => checks.push((
                        root.clone().unwrap_or_else(|| ".".to_owned()),
                        PathIntent::Read,
                        true,
                    )),
                    Some(prefix) => {
                        checks.push((join(root.as_deref(), prefix), PathIntent::Read, true))
                    }
                }
            }
        } else if matches!(value, Value::Array(_) | Value::Object(_)) {
            malformed(out);
        }
    }
    named
}

/// Round 9 (extra): keys of one `edits[]` item (Claude Code `MultiEdit`); `file_path` and
/// `path` are written paths.
const EDIT_ITEM_FIELDS: &[&str] = &[
    "old_string",
    "new_string",
    "replace_all",
    "file_path",
    "path",
];

/// Round 9 (extra): keys of one Codex `changes` entry, and of its `add`, `update` or `delete`
/// object.
const CHANGE_FIELDS: &[&str] = &[
    "type",
    "content",
    "unified_diff",
    "move_path",
    "add",
    "update",
    "delete",
];
const CHANGE_INNER_FIELDS: &[&str] = &["content", "unified_diff", "move_path"];

/// Round 9 (extra): a Codex `changes` entry whose keys (and those of its inner object) are all
/// in the lists, with a known `type`.
fn change_entry_known(change: &serde_json::Map<String, Value>) -> bool {
    let keys_ok = change.keys().all(|k| CHANGE_FIELDS.contains(&k.as_str()));
    let type_ok = match change.get("type") {
        None | Some(Value::Null) => true,
        Some(Value::String(t)) => matches!(t.as_str(), "add" | "update" | "delete"),
        Some(_) => false,
    };
    let inner_ok = ["add", "update", "delete"]
        .iter()
        .all(|k| match change.get(*k) {
            None | Some(Value::Null) => true,
            Some(Value::Object(inner)) => inner
                .keys()
                .all(|i| CHANGE_INNER_FIELDS.contains(&i.as_str())),
            Some(_) => false,
        });
    keys_ok && type_ok && inner_ok
}

/// Every non-null move destination of a Codex `changes` entry: `move_path` or a key in
/// `MOVE_DESTINATIONS`, at the top level and inside each of `add`, `update` and `delete`
/// (whichever are objects). Only `move_path` is in the known lists; the others already make
/// the entry `unclassified` and are still checked.
fn change_destinations(change: &serde_json::Map<String, Value>) -> Vec<&Value> {
    let inner = ["add", "update", "delete"]
        .into_iter()
        .filter_map(|k| change.get(k).and_then(Value::as_object));
    std::iter::once(change)
        .chain(inner)
        .flat_map(|obj| {
            std::iter::once("move_path")
                .chain(MOVE_DESTINATIONS.iter().copied())
                .filter_map(|k| obj.get(k))
        })
        .filter(|v| !v.is_null())
        .collect()
}

/// Round 12 (B3): a fetch tool's `rawInput` (Claude Code `WebFetch`): an object whose fields are
/// `url` and `prompt` only (names compared in lower case), with exactly one `url`, a string that
/// starts with `http://` or `https://` (scheme in any case) and a host; `prompt` is a string or
/// null. Anything else (no `rawInput`, `file://`, headers, a body, a method, a second url) is
/// not known.
fn fetch_input_known(raw: Option<&Value>) -> bool {
    let Some(Value::Object(raw)) = raw else {
        return false;
    };
    let mut urls = 0;
    for (key, value) in raw {
        match key.to_ascii_lowercase().as_str() {
            "url" => {
                urls += 1;
                if !value.as_str().is_some_and(is_http_url) {
                    return false;
                }
            }
            "prompt" => {
                if !matches!(value, Value::String(_) | Value::Null) {
                    return false;
                }
            }
            _ => return false,
        }
    }
    urls == 1
}

/// Round 12 (B3): `http://` or `https://` (any case) followed by a host. Round 13: no
/// whitespace, control character or `\\` anywhere, and the authority (up to `/`, `?` or `#`)
/// is not empty, has no user information (`@`; round 14: ASCII letters, digits and `- . _ : [ ]`
/// only) and starts with a letter, a digit or `[`. Which
/// host it is (`localhost`, `[::1]`, a private address) is not checked: B-c.
fn is_http_url(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    if url
        .chars()
        .any(|c| c.is_whitespace() || c.is_control() || c == '\\')
    {
        return false;
    }
    let Some(rest) = lower
        .strip_prefix("https://")
        .or_else(|| lower.strip_prefix("http://"))
    else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    // Round 14: the authority is ASCII letters, digits and `- . _ : [ ]` only (no full-width
    // `＠` or `．`, no zero-width or other look-alike characters).
    authority
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b"-._:[]".contains(&b))
        && authority
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphanumeric() || c == '[')
}

/// Where the command of a `toolCall` is.
enum CommandSource<'a> {
    Text(&'a str),
    Argv(Vec<String>),
    Invalid,
}

/// Every command field of `rawInput` (`command`, `cmd`, `commandLine`, `CommandLine`). An agent
/// that sends more than one may run any of them, so each is classified and the strictest class
/// wins.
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
    for key in ["cmd", "commandLine", "CommandLine"] {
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
/// passes its own instead of changing the environment of every test thread). Round 9 (B7):
/// public, so that every test injects its `PATH` and none depends on the host's.
pub fn classify_permission_with_path(
    tool_call: &Value,
    scope: &WorkspaceScope,
    base: &ScopedPath,
    platform: Platform,
    path_var: Option<&std::ffi::OsStr>,
) -> Classification {
    classify_permission_scanned(tool_call, scope, base, platform, path_var, LinkScan::new())
}

/// Round 13 (M4f): [`classify_permission_with_path`] with the call's link scanner, so that a
/// test can check that one budget covers every directory of the call.
fn classify_permission_scanned(
    tool_call: &Value,
    scope: &WorkspaceScope,
    base: &ScopedPath,
    platform: Platform,
    path_var: Option<&std::ffi::OsStr>,
    mut link_scan: LinkScan,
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
            if raw.get("WaitMsBeforeAsync").is_some_and(|v| !v.is_number())
                || raw.get("toolSummary").is_some_and(|v| !v.is_string())
            {
                out.raise(
                    &top,
                    PolicyClass::Unclassified,
                    "rawInput WaitMsBeforeAsync or toolSummary malformed",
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
    let mut exclusions = AutoExclusions {
        kind: AutoKind::of(kind),
        ..AutoExclusions::default()
    };
    let agy_create = is_antigravity_create(kind, raw_input);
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
        if !has_locations && !agy_create {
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
            if !fetch_input_known(raw_input) {
                out.raise(
                    &top,
                    PolicyClass::Unclassified,
                    "fetch rawInput is not one http or https url (and a prompt)",
                );
            }
            Some(PathIntent::Read)
        }
        Some("think") => Some(PathIntent::Read),
        // Round 9 (B6): a mode switch (plan mode off) changes what later calls may do.
        Some("switch_mode") => {
            out.raise(&top, PolicyClass::Unclassified, "switch_mode");
            Some(PathIntent::Read)
        }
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
    // Round 9 (B6): read, search and think tools have their own field lists. A read or a
    // search with neither a location nor a path field reads somewhere not checked.
    let read_like = matches!(kind, Some("read" | "search" | "think"));
    if let Some(k @ ("read" | "search" | "think")) = kind {
        let raw_fields = match raw_input {
            None | Some(Value::Null) => Some(serde_json::Map::new()),
            Some(Value::Object(raw)) => Some(raw.clone()),
            Some(_) => None,
        };
        let named = match raw_fields {
            Some(raw) => read_like_fields(k, &raw, &mut checks, &mut out, &top),
            None => {
                out.raise(&top, PolicyClass::Unclassified, "rawInput malformed");
                0
            }
        };
        let has_locations = tool_call
            .get("locations")
            .and_then(Value::as_array)
            .is_some_and(|l| !l.is_empty());
        if k != "think" && named == 0 && !has_locations {
            out.raise(
                &top,
                PolicyClass::Unclassified,
                "read or search without a path to check",
            );
        }
    }
    // File tools name their target in rawInput too (Claude Code: `file_path`, `notebook_path`,
    // search `path`; Antigravity: `Path`); check it like a location.
    if let Some(raw) = raw_input.and_then(Value::as_object) {
        // P4-7 Q12: a move field under any kind (`new_path` included).
        exclusions.delete_or_move |= raw
            .iter()
            .any(|(k, v)| MOVE_DESTINATIONS.contains(&k.as_str()) && !v.is_null());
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
        if matches!(kind, Some("edit" | "delete")) && !agy_create {
            if raw.keys().any(|k| !EDIT_FIELDS.contains(&k.as_str())) {
                out.raise(
                    &top,
                    PolicyClass::Unclassified,
                    "edit rawInput field not in the known list",
                );
            }
            let agy = ANTIGRAVITY_EDIT_FIELDS;
            if agy.iter().any(|k| raw.contains_key(*k)) {
                if !agy
                    .iter()
                    .all(|k| raw.get(*k).is_some_and(Value::is_string))
                {
                    out.raise(
                        &top,
                        PolicyClass::Unclassified,
                        "rawInput Path, Target and Replacement not all strings",
                    );
                } else if raw.len() != agy.len() {
                    out.raise(
                        &top,
                        PolicyClass::Unclassified,
                        "rawInput Path, Target and Replacement beside another field",
                    );
                }
            }
            match raw.get("new_path") {
                None | Some(Value::Null) => {}
                Some(Value::String(p)) => checks.push((p.clone(), PathIntent::Write, true)),
                Some(_) => out.raise(&top, PolicyClass::Unclassified, "rawInput path malformed"),
            }
            // Round 9 (extra): `edits[]` items are a list of objects with known keys; a path
            // in one is written.
            match raw.get("edits") {
                None | Some(Value::Null) => {}
                Some(Value::Array(items)) => {
                    for item in items {
                        let Some(item) = item.as_object() else {
                            out.raise(&top, PolicyClass::Unclassified, "rawInput edits malformed");
                            continue;
                        };
                        for (key, value) in item {
                            if !EDIT_ITEM_FIELDS.contains(&key.as_str()) {
                                out.raise(
                                    &top,
                                    PolicyClass::Unclassified,
                                    "edits item field not in the known list",
                                );
                            } else if matches!(key.as_str(), "file_path" | "path") {
                                match value {
                                    Value::String(p) => {
                                        checks.push((p.clone(), PathIntent::Write, true))
                                    }
                                    Value::Null => {}
                                    _ => out.raise(
                                        &top,
                                        PolicyClass::Unclassified,
                                        "rawInput edits malformed",
                                    ),
                                }
                            }
                        }
                    }
                }
                Some(_) => out.raise(&top, PolicyClass::Unclassified, "rawInput edits malformed"),
            }
        }
        for key in ["file_path", "path", "notebook_path", "Path"] {
            if read_like {
                break;
            }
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
        // A list of paths (`paths`; read and search tools above).
        match raw.get("paths") {
            _ if read_like => {}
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
                    // Round 9 (extra): known keys only, inner objects included.
                    if !change_entry_known(change) {
                        out.raise(
                            &top,
                            PolicyClass::Unclassified,
                            "changes entry field not in the known list",
                        );
                    }
                    let delete = change.get("type").and_then(Value::as_str) == Some("delete")
                        || change.contains_key("delete");
                    let intent = if delete {
                        PathIntent::Delete
                    } else {
                        PathIntent::Write
                    };
                    checks.push((p.clone(), intent, true));
                    // Every non-null destination, in every position, is written (#246 review:
                    // a null top-level `move_path` once hid `update.move_path` from the scope).
                    let destinations = change_destinations(change);
                    exclusions.delete_or_move |= !destinations.is_empty();
                    let add_or_delete = matches!(
                        change.get("type").and_then(Value::as_str),
                        Some("add" | "delete")
                    ) || change.contains_key("add")
                        || change.contains_key("delete");
                    if !destinations.is_empty() && add_or_delete {
                        out.raise(
                            &top,
                            PolicyClass::Unclassified,
                            "move destination on an add or delete change",
                        );
                    }
                    let mut named: Vec<&str> = Vec::new();
                    for to in destinations {
                        match to {
                            Value::String(to) if !to.is_empty() => {
                                checks.push((to.clone(), PathIntent::Write, true));
                                if !named.contains(&to.as_str()) {
                                    named.push(to);
                                }
                            }
                            _ => out.raise(
                                &top,
                                PolicyClass::Unclassified,
                                "rawInput changes malformed",
                            ),
                        }
                    }
                    if named.len() > 1 {
                        out.raise(
                            &top,
                            PolicyClass::Unclassified,
                            "changes entry with more than one move destination",
                        );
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
    // #252 review: a diff's path is written; P4-1 checks it below, apart from `checks`.
    let diffs: Vec<&str> = diff_paths(tool_call).collect();
    // Gemini CLI 0.72 sends `Kind.Agent` (remote agent calls) as `think` without `rawInput`.
    if kind == Some("think") && !names_think_field(raw_input) {
        exclusions.kind = AutoKind::Other;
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
    let checked =
        checks.len() + out.dir_checks.len() + out.program_checks.len() + out.git_checks.len();
    // Round 6: over the cap, nothing is handed to P4-1 or the file system.
    if checked > MAX_CHECKED_PATHS {
        out.raise(&top, PolicyClass::Unclassified, "too many paths");
        return Classification {
            class: out.class,
            reasons: dedup(out.reasons),
            paths: Vec::new(),
            fingerprint,
            exclusions: AutoExclusions::default(),
        };
    }
    // Round 7: a path too long or too deep is not handed to P4-1 or the file system.
    let too_large = checks.iter().any(|(p, _, _)| path_too_large(p))
        || out.dir_checks.iter().any(|(p, _)| path_too_large(p))
        || out.program_checks.iter().any(|p| path_too_large(p))
        || out.git_checks.iter().any(|p| path_too_large(p));
    if too_large {
        out.raise(&top, PolicyClass::Unclassified, "path too long or too deep");
        return Classification {
            class: out.class,
            reasons: dedup(out.reasons),
            paths: Vec::new(),
            fingerprint,
            exclusions: AutoExclusions::default(),
        };
    }
    // P4-7 (#250 review): what the classifier cannot see is never auto-approved. codex-acp
    // 2.9.0's patch request has neither `rawInput` nor a diff, so an update, a delete and a
    // move look alike; Gemini CLI 0.72 sends a diff of its location instead
    // (`opaque_requests_never_auto`). Below the cap (#254 review: locations × diffs).
    if kind == Some("edit")
        && !shows_raw_input(raw_input)
        && !has_diff(tool_call, scope, base, platform)
    {
        exclusions.delete_or_move = true;
    }
    check_dirs(&mut out, &top, scope, base);
    check_programs(&mut out, &top, scope, base, path_var);
    check_git_roots(&mut out, &top, scope, base);

    let mut paths = Vec::with_capacity(checks.len());
    let mut scanned: HashSet<PathBuf> = HashSet::new();
    for (raw, intent, is_location) in checks {
        // Round 10 (B1, B5): a tool may expand `~` or `{a,b}` in a path it is given.
        if is_location && (raw.starts_with('~') || raw.contains(['{', '}'])) {
            out.raise(
                &top,
                PolicyClass::Unclassified,
                "path with a leading ~ or braces",
            );
        }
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
        // Round 11 (B2): a read or search of a directory (a location, a path field, or the
        // directory of a glob) walks it; a link below it may lead out of the workspace.
        // Round 13: a start whose metadata cannot be read is `unclassified`.
        if let (true, Some("read" | "search"), Some(p)) = (is_location, kind, &allowed) {
            match std::fs::metadata(p) {
                Ok(m) if m.is_dir() => {
                    if scanned.insert(p.clone()) {
                        if let Err(reason) = link_scan.scan(p) {
                            out.raise(&top, PolicyClass::Unclassified, reason);
                        }
                    }
                }
                Ok(_) => {}
                Err(_) => out.raise(
                    &top,
                    PolicyClass::Unclassified,
                    "a read or search path cannot be inspected",
                ),
            }
        }
        if let (true, Some("delete"), Some(p)) = (is_location, kind, &allowed) {
            if std::fs::metadata(p).is_ok_and(|m| m.is_dir()) {
                out.raise(&top, PolicyClass::DestructiveCommand, "deletes a directory");
            }
        }
        // P4-7 Q11, Q12: facts only; the class above is final.
        exclusions.delete_or_move |= intent == PathIntent::Delete;
        if intent != PathIntent::Cwd {
            let canonical = match &decision {
                ScopeDecision::Allow(p) => Some(root_relative(scope, p)),
                _ => None,
            };
            exclusions.secret_read |= names_secret(canonical, &raw, scope, base, platform);
        }
        paths.push((raw, decision));
    }
    // #256 review: no known adapter sends a diff under another kind than `edit`, and the loop
    // below does not scan directories as the location loop does for reads and searches.
    exclusions.diff_not_allowed |= kind != Some("edit")
        && tool_call
            .get("content")
            .and_then(Value::as_array)
            .is_some_and(|items| {
                items
                    .iter()
                    .any(|item| item.get("type").and_then(Value::as_str) == Some("diff"))
            });
    // #254 review: a diff path P4-1 does not allow is an exclusion and a `paths` entry (a `Deny`
    // is `builtin.path_scope`, an `Ask` asks), never a class: the user's Deny rules still match.
    if checked + diffs.len() > MAX_CHECKED_PATHS {
        exclusions.diff_not_allowed = true;
    } else {
        for raw in diffs {
            if path_too_large(raw) {
                exclusions.diff_not_allowed = true;
                continue;
            }
            let decision = scope.check(raw, Some(base), PathIntent::Write);
            let allowed = match &decision {
                ScopeDecision::Allow(p) => Some(p),
                _ => None,
            };
            exclusions.diff_not_allowed |= allowed
                .is_none_or(|p| is_policy_file(&p.as_path().to_string_lossy()))
                || is_policy_file(raw)
                || raw.starts_with('~')
                || raw.contains(['{', '}']);
            let canonical = allowed.map(|p| root_relative(scope, p));
            // A record of the fact, no decision: `secret_read` only matters to `read_only`
            // auto-approval (`auto_stands`), which `kind: edit` never gets, and any other kind
            // with a diff has `diff_not_allowed` set above. A diff that writes a secret file
            // is not held back: Q11 covers reads only, so `workspace_edit` approves `.env`.
            exclusions.secret_read |= names_secret(canonical, raw, scope, base, platform);
            paths.push((raw.to_owned(), decision));
        }
    }
    exclusions.runs_git = out.runs_git;
    // Only a form that can be derived counts here: the glob's root is already a checked path.
    exclusions.secret_read |= out.glob_names.iter().any(|name| {
        lexical_form(name, scope, base, platform).is_some_and(|rel| judge_form(Some(rel)))
    });

    Classification {
        class: out.class,
        reasons: dedup(out.reasons),
        paths,
        fingerprint,
        exclusions,
    }
}

/// `p` relative to the scope root that holds it, `/`-separated (`""` for the root itself);
/// `None` when it cannot be derived (not below the root, not UTF-8).
fn root_relative(scope: &WorkspaceScope, p: &ScopedPath) -> Option<String> {
    let root = scope.roots().get(p.root_index())?;
    let rel = p.as_path().strip_prefix(root).ok()?;
    let parts: Option<Vec<&str>> = rel.components().map(|c| c.as_os_str().to_str()).collect();
    Some(parts?.join("/"))
}

/// P4-7 Q11: `is_secret_read` on both root-relative forms of a checked path (`fs_guard` caller
/// duty 1), never on the raw string (it fails closed on every absolute path). `canonical` is
/// `Some` for an `Allow`ed path. An empty form (the path is a scope root) is not judged (the
/// folder-search gap of the packet); a form that cannot be derived counts as secret. The lexical
/// form strips the root holding the canonical `base`, so both forms are root-relative.
fn names_secret(
    canonical: Option<Option<String>>,
    raw: &str,
    scope: &WorkspaceScope,
    base: &ScopedPath,
    platform: Platform,
) -> bool {
    canonical.is_some_and(judge_form) || judge_form(lexical_form(raw, scope, base, platform))
}

/// `None` (cannot be derived) counts as secret; `""` (a scope root) is not judged.
fn judge_form(form: Option<String>) -> bool {
    match form {
        None => true,
        Some(rel) => !rel.is_empty() && is_secret_read(&rel),
    }
}

/// The lexical root-relative form of `raw` (see [`names_secret`]).
fn lexical_form(
    raw: &str,
    scope: &WorkspaceScope,
    base: &ScopedPath,
    platform: Platform,
) -> Option<String> {
    let windows = platform == Platform::Windows;
    if is_absolute(raw) {
        scope
            .roots()
            .get(base.root_index())
            .and_then(|root| lexical_relative(raw, root, scope.roots(), windows))
    } else {
        root_relative(scope, base).and_then(|prefix| {
            let joined = if prefix.is_empty() {
                raw.to_owned()
            } else {
                format!("{prefix}/{raw}")
            };
            match lexical_check(&joined, windows) {
                LexicalResult::Ok(c) => Some(c.join("/")),
                LexicalResult::Ask(_) | LexicalResult::Deny(_) => None,
            }
        })
    }
}

#[cfg(test)]
mod round11_scan_tests {
    use super::*;

    /// The scan stops at its bound (`Err`), whatever the order of the entries.
    #[test]
    fn link_scan_over_its_bound_is_an_error() {
        let tmp = tempfile::tempdir().unwrap();
        let top = dunce::canonicalize(tmp.path()).unwrap();
        for i in 0..6 {
            std::fs::create_dir_all(top.join(format!("d{i}")).join("e")).unwrap();
        }
        let long = std::time::Duration::from_secs(60);
        // 1 + 6 + 6 directories.
        assert!(LinkScan::bounded(13, long).scan(&top).is_ok());
        assert!(LinkScan::bounded(12, long).scan(&top).is_err());
        assert!(LinkScan::bounded(1, long).scan(&top).is_err());
        assert!(LinkScan::bounded(13, std::time::Duration::ZERO)
            .scan(&top)
            .is_err());
        assert!(LinkScan::new().scan(&top).is_ok());
    }

    /// Round 12 (M4, M5): the production bounds are 3000 directories and 250 ms per call.
    #[test]
    fn link_scan_production_bounds() {
        assert_eq!(LINK_SCAN_MAX_DIRS, 3000);
        assert_eq!(LINK_SCAN_MAX_TIME, std::time::Duration::from_millis(250));
        let scan = LinkScan::new();
        assert_eq!(scan.max_dirs, LINK_SCAN_MAX_DIRS);
        assert_eq!(scan.max_time, LINK_SCAN_MAX_TIME);
    }

    /// Round 12: the bounds are shared by every directory one call scans, and only
    /// directories count (a `target/` with many files and few directories is within bounds).
    #[test]
    fn link_scan_bounds_are_per_call_and_count_directories() {
        let tmp = tempfile::tempdir().unwrap();
        let top = dunce::canonicalize(tmp.path()).unwrap();
        let (a, b) = (top.join("a"), top.join("b"));
        for d in [&a, &b] {
            std::fs::create_dir_all(d.join("x")).unwrap();
            std::fs::create_dir_all(d.join("y")).unwrap();
        }
        let long = std::time::Duration::from_secs(60);
        // 3 directories each: 6 in one call.
        let mut scan = LinkScan::bounded(6, long);
        assert!(scan.scan(&a).is_ok());
        assert!(scan.scan(&b).is_ok());
        let mut scan = LinkScan::bounded(5, long);
        assert!(scan.scan(&a).is_ok());
        assert!(scan.scan(&b).is_err());
        // Many files, two directories.
        let many = top.join("many");
        std::fs::create_dir_all(many.join("sub")).unwrap();
        for i in 0..2000 {
            std::fs::write(many.join(format!("f{i}.o")), "").unwrap();
        }
        assert!(LinkScan::bounded(2, long).scan(&many).is_ok());
        assert!(LinkScan::bounded(1, long).scan(&many).is_err());
    }

    /// Round 12: after the first error the scan stops: later directories are not walked and
    /// the same error is returned.
    #[test]
    fn link_scan_stops_at_the_first_error() {
        let tmp = tempfile::tempdir().unwrap();
        let top = dunce::canonicalize(tmp.path()).unwrap();
        let (a, b) = (top.join("a"), top.join("b"));
        std::fs::create_dir_all(a.join("x")).unwrap();
        std::fs::create_dir_all(b.join("y").join("z")).unwrap();
        let long = std::time::Duration::from_secs(60);
        let mut scan = LinkScan::bounded(2, long);
        let first = scan.scan(&b).unwrap_err();
        let walked = scan.dirs;
        assert_eq!(scan.scan(&a), Err(first));
        assert_eq!(scan.dirs, walked);
    }
}

#[cfg(test)]
mod round12_path_tests {
    use super::*;

    fn ctx(platform: Platform, prefix: Option<&str>) -> Ctx {
        Ctx {
            platform,
            prefix: prefix.map(str::to_owned),
            ..Ctx::default()
        }
    }

    /// Round 12 (B1): an empty path word is `unclassified` (it is not skipped).
    #[test]
    fn empty_path_is_unclassified() {
        let mut out = Out::default();
        out.path(&ctx(Platform::Windows, None), "", PathIntent::Read);
        assert_eq!(out.class, PolicyClass::Unclassified);
        // Round 15: `-` is never skipped; it goes to P4-1.
        let mut out = Out::default();
        out.path(&ctx(Platform::Windows, None), "-", PathIntent::Read);
        assert_eq!(out.class, PolicyClass::ReadOnly);
        assert_eq!(out.paths, vec![("-".to_owned(), PathIntent::Read)]);
    }

    /// Round 12 (B2): on Unix with a working directory, a word starting with a letter and `:`
    /// is `unclassified` (its directory is the working directory there, not a drive).
    #[test]
    fn drive_like_word_on_unix_with_a_prefix_is_unclassified() {
        for raw in ["c:x", "C:/x", "z:", "a:b/c"] {
            let mut out = Out::default();
            out.path(&ctx(Platform::Unix, Some("src")), raw, PathIntent::Read);
            assert_eq!(out.class, PolicyClass::Unclassified, "path {raw}");
            let mut out = Out::default();
            out.dir_check(&ctx(Platform::Unix, Some("src")), raw, false);
            assert_eq!(out.class, PolicyClass::Unclassified, "dir_check {raw}");
            let mut out = Out::default();
            out.program_check(&ctx(Platform::Unix, Some("src")), raw);
            assert_eq!(out.class, PolicyClass::Unclassified, "program_check {raw}");
            // Without a working directory, and on Windows, nothing changes.
            let mut out = Out::default();
            out.path(&ctx(Platform::Unix, None), raw, PathIntent::Read);
            assert_eq!(out.class, PolicyClass::ReadOnly, "no prefix {raw}");
            assert_eq!(out.paths, vec![(raw.to_owned(), PathIntent::Read)]);
            let mut out = Out::default();
            out.path(&ctx(Platform::Windows, Some("src")), raw, PathIntent::Read);
            assert_eq!(out.class, PolicyClass::ReadOnly, "Windows {raw}");
            assert_eq!(out.paths, vec![(raw.to_owned(), PathIntent::Read)]);
        }
        // Other words are joined to the working directory as before.
        let mut out = Out::default();
        out.path(&ctx(Platform::Unix, Some("src")), "a:b", PathIntent::Read);
        assert_eq!(out.class, PolicyClass::Unclassified);
        let mut out = Out::default();
        out.path(&ctx(Platform::Unix, Some("src")), "ab:c", PathIntent::Read);
        assert_eq!(out.class, PolicyClass::ReadOnly);
        assert_eq!(out.paths, vec![("src/ab:c".to_owned(), PathIntent::Read)]);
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

#[cfg(test)]
mod round13_word_tests {
    use super::*;
    use serde_json::json;

    /// Round 15 (direction change; replaces round 13's `not_path_rules_are_exactly_these` and
    /// `classify_word_follows_the_rule_scopes`): [`classify_word`] has no exception. In every
    /// dialect and on both platforms a word is a path, except an empty word and (POSIX
    /// dialect) a `/dev` path, which are `unclassified`.
    #[test]
    fn classify_word_has_no_exception() {
        let words = [
            "-",
            "nul",
            "NUL",
            "Nul:",
            "nul:",
            "/dev/null",
            "/dev/stdin",
            "/dev/stdout",
            "/dev/stderr",
            "/dev/fd/0",
            "/dev/fd/12",
            "/dev/fd/../x",
            "/dev/tty",
            "/DEV/null",
            "/dev",
            "",
            ".",
            "{}",
            "stdout",
            "stderr",
            "$null",
            "nul.txt",
            "a.rs",
            "--",
        ];
        let mut failures = Vec::new();
        for dialect in [Dialect::Posix, Dialect::PowerShell, Dialect::Cmd] {
            for platform in [Platform::Unix, Platform::Windows] {
                let ctx = Ctx {
                    platform,
                    dialect,
                    ..Ctx::default()
                };
                for w in words {
                    let lower = w.to_ascii_lowercase();
                    let want = if w.is_empty() {
                        Word::Unclassified("empty path")
                    } else if dialect == Dialect::Posix
                        && (lower == "/dev" || lower.starts_with("/dev/"))
                    {
                        Word::Unclassified("device path")
                    } else {
                        Word::Path
                    };
                    let got = classify_word(&ctx, w);
                    if got != want {
                        failures.push(format!(
                            "{dialect:?} {platform:?} {w:?}: want {want:?}, got {got:?}"
                        ));
                    }
                }
            }
        }
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }

    /// Lint (round 15, widened): every change to a list of paths in `classify.rs` and
    /// `rules.rs` (outside tests) is one of three known places:
    ///
    /// * `self.paths.push(` in `Out::path_at`, the one place a path word is recorded; it has
    ///   no early exit and handles the two outcomes of [`classify_word`];
    /// * `out.paths.push(` in [`analyze_text`], which merges the paths each dialect recorded
    ///   through `path_at` (dropping only exact duplicates);
    /// * `std::mem::take(&mut out.paths)` in `classify_permission_scanned`, which moves all of
    ///   them to the final P4-1 loop.
    ///
    /// Any other `.paths.` method than `push`, `len` and `iter`, any `&mut ….paths`, and any
    /// assignment to `.paths` fails it. It does not see a rule that never calls `out.path` for
    /// a word, or a word skipped before it reaches `out.path` (a literal `continue` in a rule);
    /// those are covered by the behaviour tests (`no_path_word_is_skipped` and the round 13 to
    /// 15 integration tests) only.
    #[test]
    fn path_recording_has_one_exit() {
        // A Windows checkout may have CRLF line endings.
        let classify = include_str!("classify.rs").replace("\r\n", "\n");
        let classify = &classify[..classify.find("#[cfg(test)]").unwrap()];
        let rules = include_str!("classify/rules.rs").replace("\r\n", "\n");
        let rules = &rules[..rules.find("#[cfg(test)]").unwrap_or(rules.len())];
        let start = classify.find("    fn path_at(").expect("path_at");
        let body = &classify[start..start + classify[start..].find("\n    }\n").unwrap()];
        assert!(!body.contains("return"), "path_at has an early exit");
        assert_eq!(
            body.matches("Word::").count(),
            2,
            "path_at handles two outcomes"
        );
        // Every `.paths.` method call.
        for (file, src) in [("classify.rs", classify), ("rules.rs", rules)] {
            for (i, _) in src.match_indices(".paths.") {
                let method: String = src[i + ".paths.".len()..]
                    .chars()
                    .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                    .collect();
                assert!(
                    matches!(method.as_str(), "push" | "len" | "iter"),
                    "{file}: .paths.{method}"
                );
            }
            assert!(!src.contains(".paths ="), "{file}: assignment to .paths");
        }
        assert_eq!(classify.matches(".paths.push(").count(), 2);
        assert_eq!(classify.matches("self.paths.push(").count(), 1);
        let merge = classify
            .find("pub(crate) fn analyze_text(")
            .expect("analyze_text");
        let merge = &classify[merge..merge + classify[merge..].find("\n}\n").unwrap()];
        assert_eq!(merge.matches("out.paths.push(").count(), 1);
        assert_eq!(classify.matches("&mut out.paths").count(), 1);
        assert_eq!(
            classify.matches("std::mem::take(&mut out.paths)").count(),
            1
        );
        assert_eq!(classify.matches("classify_word(").count(), 2);
        assert!(!classify.contains("fn device("));
        assert!(!classify.contains("const NOT_PATH_RULES"));
        assert!(!classify.contains("NotAPath("));
        assert!(!rules.contains(".paths.push("));
        assert!(!rules.contains("&mut out.paths"));
        assert!(!rules.contains("classify_word("));
        assert!(!rules.contains("\"stdout\" | \"stderr\""));
    }

    /// Round 15 (direction change): no path word has an exception. `-`, `/dev/null`,
    /// `/dev/stdin`, `nul` and `NUL:` as an operand or an option's path value, in every
    /// dialect and on both platforms, are recorded for P4-1 or make the text `unclassified`.
    #[test]
    fn no_path_word_is_skipped() {
        let templates = [
            "cat W",
            "head -n 1 W",
            "tail -n 1 W",
            "wc -l W",
            "sed -n 1p W",
            "grep x W",
            "grep -r x W",
            "rg x W",
            "grep -f W x",
            "rg --ignore-file W x",
            "rg -e x W",
            "ls W",
            "Get-Content W",
            "Get-Content -Path W",
            "Get-ChildItem W",
            "Select-String x W",
            "type W",
            "dir W",
        ];
        let mut failures = Vec::new();
        for w in ["-", "/dev/null", "/dev/stdin", "nul", "NUL:"] {
            for t in templates {
                let text = t.replace('W', w);
                for dialect in [Dialect::Posix, Dialect::PowerShell, Dialect::Cmd] {
                    for platform in [Platform::Unix, Platform::Windows] {
                        let ctx = Ctx {
                            platform,
                            dialect,
                            ..Ctx::default()
                        };
                        let mut out = Out::default();
                        classify_text(&text, &ctx, dialect, &mut out);
                        if out.class != PolicyClass::Unclassified
                            && !out.paths.iter().any(|(p, _)| p == w)
                        {
                            failures.push(format!(
                                "{dialect:?} {platform:?} {text:?}: {:?} {:?}",
                                out.class, out.paths
                            ));
                        }
                    }
                }
            }
        }
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }

    /// Round 13 (M4f): one budget covers every directory a `classify_permission` call scans.
    #[test]
    fn link_budget_is_shared_by_the_call() {
        let tmp = tempfile::tempdir().unwrap();
        let ws = dunce::canonicalize(tmp.path()).unwrap();
        for d in ["a", "b"] {
            std::fs::create_dir_all(ws.join(d).join("x")).unwrap();
            std::fs::create_dir_all(ws.join(d).join("y")).unwrap();
        }
        let scope = WorkspaceScope::new(std::slice::from_ref(&ws)).unwrap();
        let ScopeDecision::Allow(base) = scope.check(ws.to_str().unwrap(), None, PathIntent::Cwd)
        else {
            panic!("workspace root not allowed");
        };
        let long = std::time::Duration::from_secs(60);
        let run = |paths: serde_json::Value, max_dirs: usize| {
            let call = json!({"toolCallId": "c", "kind": "read", "rawInput": {"paths": paths}});
            classify_permission_scanned(
                &call,
                &scope,
                &base,
                Platform::host(),
                None,
                LinkScan::bounded(max_dirs, long),
            )
            .class
        };
        // 3 directories each.
        assert_eq!(run(json!(["a"]), 5), PolicyClass::ReadOnly);
        assert_eq!(run(json!(["b"]), 5), PolicyClass::ReadOnly);
        assert_eq!(run(json!(["a", "b"]), 6), PolicyClass::ReadOnly);
        assert_eq!(run(json!(["a", "b"]), 5), PolicyClass::Unclassified);
    }
}
