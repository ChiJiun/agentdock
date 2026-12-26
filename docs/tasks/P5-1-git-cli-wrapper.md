# P5-1: Git CLI wrapper (no shell, env allowlist, timeouts, output caps, repo-controlled executables disabled)

> **繁中摘要**：建立 `agentdock-integrations` crate 與 `Git` 型別，AgentDock 自己執行的所有 Git 指令都經過它：啟動時解析一次 git 的絕對路徑、參數陣列不經 shell、最低 Git 2.36、`env_clear()` 加白名單（不繼承 `GIT_DIR` 等）、每次呼叫固定加上安全 `-c` 設定（停用 `core.fsmonitor`、hooks 指向空目錄、禁止 `ext::`），逾時與輸出上限、錯誤訊息只帶經 redaction 的 stderr 前 240 字元。附「repo 設定的 fsmonitor／hooks 不會被執行」等對抗測試（含對照組）。模型等級：一般模型可。

Issue: #9 | Gate (#51): G4, G5 (foundation for every Git operation) | Model tier: **standard model is enough**

## 1. Goal and non-goals

Goal: create the `agentdock-integrations` crate and the `Git` type; every Git command AgentDock itself runs goes through it.

- Absolute path to git (resolved once at startup), argument arrays, **never a shell** (CONVENTIONS §2).
- Minimum Git 2.36 (needed for `git worktree list --porcelain -z`; PR #28 `worktrees.mjs` lines 7–8); clear error if older.
- Environment: `env_clear()` + allowlist (P3-2's `ENV_ALLOWLIST`, plus `ProgramData`, `XDG_CONFIG_HOME`) + `GIT_TERMINAL_PROMPT=0`, `GCM_INTERACTIVE=never`. Inherited `GIT_DIR`, `GIT_WORK_TREE`, `GIT_INDEX_FILE` etc. are **never passed** (PR #28 lines 38–44).
- Every call prepends fixed safety settings (`-c` pairs, §4 `safe_config`): disable `core.fsmonitor`, point `core.hooksPath` at AgentDock's own empty directory, forbid dangerous transports such as `ext::`. Reason: the agent can edit the repo's `.git/config` and hooks; AgentDock's `git status` / `git commit` must never run programs the agent planted.
- Trust boundary for git configuration (**owner-approved deviation from the original packet**, PR #111 review rounds 1-9): the user's global and system config is **trusted** (identity, credential helper, git-lfs filters from `git lfs install`); the repository's own files are **not**, because the agent can write them. Threat model: an agent that can write files in the workspace (including `.git`) but has **not** been approved to run commands; an agent approved to run arbitrary commands is outside this wrapper's protection. **Repository selection (round 7):** git does not discover the repository. Rust finds the work tree, resolves and validates the git dir and common dir, then starts every git with `GIT_DIR`, `GIT_COMMON_DIR`, `GIT_WORK_TREE`, `GIT_CEILING_DIRECTORIES` (work tree parent) and `-c safe.bareRepository=explicit`; the process cwd stays the caller's directory so relative pathspecs behave as before. Accepted shapes (after `canonicalize`): a regular `.git` directory; a linked worktree (gitfile to `<common>/worktrees/<id>`, `commondir` to `<common>`, `gitdir` back link to this work tree); a submodule (gitfile to `<enclosing gitdir>/modules/<path>`). Everything else, including `--separate-git-dir` and bare repositories, is refused with `GitError::UnsafeRepoLayout` (path never printed). Always refused: `objects/info/alternates` and `http-alternates` (reference clones), any file in `<common>/remotes` or `<common>/branches` (legacy remote files), UNC values in layout files, and (best effort) a nested `.git` of an untracked directory that fails the same shape rules (bounded breadth-first scan, 3000 directories or 250 ms, then silent). A directory outside any repository is not given to git discovery: git gets `GIT_DIR=<cwd>/.git`, and a cwd with its own `HEAD`, `commondir` or `gitdir` is refused. A submodule gitdir must lie below `<modules>/` of the enclosing repository (a `modules` component in the submodule path is fine). **Config preflight:** before every call `git config --list --no-includes --show-origin --show-scope -z` (with `safe_config`, a timeout and the output caps) lists the untrusted-scope entries, and the call is refused with `GitError::UntrustedRepoConfig` (key, origin file and a reason, never values; keys are redacted, URL subsections are masked as a whole) unless **every** key is on the **allowlist** (§4) **and its value has the declared type**. Why: a blocklist failed for three rounds, and an allowlist of keys alone failed for two more because a value can be a name, path or URL (`rvhelper::x`, `\\host\share`). The price: unusual but harmless settings are refused too (the error names key and file): `git lfs install --local`, `core.hooksPath` (husky), `core.pager`, signing settings (global/system only), `http://` remotes, reference clones, legacy remotes, `--separate-git-dir`. The same checks run for every populated gitlink (an index entry with the type bits 160000, whatever its other mode bits are, listed from the work tree root; a listing that fails or cannot be parsed refuses the call; at most 32 in total and depth 4, otherwise `GitError::SubmoduleLimit`; an absolute, `..`, drive or UNC gitlink path is refused) and for **every** directory below `<common>/modules` (populated or not, at most 32; its `core.worktree` may name any directory below the work tree); a hit ends the preflight at once. `core.worktree` is accepted only when it resolves to the repository's own work tree. **Change detection (not prevention):** the config and layout files (and `.git` of still-empty gitlink directories) are snapshotted before the git of their directory starts and compared after the run; a change that introduces something refused is `GitError::ConfigChangedDuringRun`. A program that ran in the window can restore the files, so silence proves nothing; owner sign-off. **Residual risk:** git-lfs applies its own key whitelist to `.lfsconfig` and only the keys above are typed here; files of the validated repository can change between check and use. Follow-up for P4: writes by the agent into a git dir, gitfile or `.lfsconfig` should be denied or high risk in the policy layer.
- Guarantee levels (**round 9, owner direction; reduced in round 12 by the coordinator**): **G (guaranteed)** has exactly one statement and one premise: **provided that no process modifies the repository's files (`.git`: config, layout files, module directories, state files) while the call runs, git does not execute a program the agent chose** (hooks, filters, fsmonitor, `core.sshCommand`, a repository-level credential helper, git-lfs, ...). The premise is part of the guarantee, and it is what excludes the window described next. The wrapper compares the watched files once more right before it starts the process (1 to 8 ms; a change reruns the preflight, at most three times), but that does not close the window: it runs from the last comparison until the **last child git has read its config**. `status` and `diff` start another git for every populated submodule, so the window grows with the number of submodules and an agent can stretch it with submodule content, with no exact timing needed. The checkout of `worktree add` and the remote helper of `push` start more processes of the same kind (inference, not tested). Starting one process took 170 to 390 ms on a Windows 11 development machine (`CreateProcess` with the Job Object, git's own start-up not included): that is a lower bound for one process, not the window. A change inside the window is only reported afterwards (`GitError::ConfigChangedDuringRun`), possibly after a filter ran. Round 9 wrongly said only a tight loop could trigger it, and round 10 wrongly called the window independent of the repository; a reviewer ran a planted filter through windows of about 10 s (32 module directories) and through submodule content. **B (best effort)**: a planted path or setting that makes git connect to a UNC path (NTLM) is blocked on every known route (layout files, typed config values, alternates, legacy remotes, nested `.git` of untracked directories), without a claim of completeness. Known residual risk: a `.git` (gitfile or `commondir` naming a UNC path) deeper than the bounded scan, which `status` and `add -A` read while listing untracked files; the scan (3000 directories or 250 ms, `.git` matched case-insensitively, also run in the work tree of every populated submodule) stops quietly at its bound and a big untracked directory such as `node_modules` can use the bound up (ignored directories are not skipped, because that would need git). Also not covered: an HTTPS remote whose server answers `401 Negotiate` can make libcurl authenticate with the Windows credentials (SSPI); that is the network boundary of **P7-2**. **Inference (not verified):** the agent runtime also runs git in the workspace (Claude Code collects `git status`, for example), so AgentDock alone cannot prevent such a connection; the real control is at the OS level (Windows policy "Restrict NTLM: Outgoing NTLM traffic"). Whether to enable it is the owner's decision; AgentDock never changes system settings. P4 follow-up: the policy layer should deny (or rate high) any agent write to a path with a segment named `.git`. Also **B**: *not writing outside the repository*. A symlink, junction or other reparse point directly inside a git dir is refused (`UnsafeRepoLayout`), but this is best effort. Not covered: links deeper in a git dir (for example `refs/heads/<x>`); **hard links** (an agent creates them in the work tree without privileges, and the link check cannot see them) that make git write a file in place (`COMMIT_EDITMSG`, `logs/HEAD`, the index) into another file; `worktree add <path>` writes wherever the caller says. On Linux a `.GIT` entry is not a repository (and git does not treat it as one), so the nested `.git` scan does not enter it.
- git-lfs is off (**round 9**): every command gets `-c filter.lfs.process= -c filter.lfs.smudge= -c filter.lfs.clean= -c filter.lfs.required=false` and `GIT_LFS_SKIP_SMUDGE=1`, so a globally installed LFS filter never starts git-lfs and `.lfsconfig` is never read (the round-8 `.lfsconfig` screening was removed with its tests: it cost three git processes per call and protected nothing once git-lfs cannot start). Accepted costs: a task worktree of an LFS repository holds pointer files only; a push does not upload LFS objects (`pre-push` was already neutralized by `core.hooksPath`).
- Supported surface (**round 8, owner direction**): the wrapper runs only the subcommands P5 to P7 use, each with an allowlist of flags (list in §4, generated from `COMMANDS`, checked by `the_task_doc_and_the_subcommand_allowlist_agree_both_ways`). The flags are the ones the task packets use (`commit` takes only `-m`; `status` only `--porcelain=<v>`, `-z`, `--branch`, `--untracked-files=`, `--ignored=`; tests commit with plain git). Everything else (`rebase`, `am`, `cherry-pick`, `revert`, `merge`, `bisect`, `submodule`, `checkout`, `fetch`, `clone`, `init`, `config`, `worktree remove|prune`, `branch -D`, aliases, `git-<x>` programs) returns `GitError::UnsupportedSubcommand` before any process starts; an unlisted flag of a supported subcommand is `BadArgument`. `merge` is **not** needed (P7 never merges; the PR merge is the user's, on GitHub), `init`/`clone` are not needed in production (tests create repositories with plain git), `worktree remove|prune` and `branch -D` are explicitly forbidden by P5-2 §11. A writing subcommand is refused (`UnsafeRepoLayout`) while `rebase-merge`, `rebase-apply`, `sequencer`, `MERGE_HEAD`, `CHERRY_PICK_HEAD`, `REVERT_HEAD` or a bisect is in progress in the git dir; read-only subcommands still run. **The guarantees of this packet cover the allowlisted subcommands only.** Why: seven rounds found a new repository state that made some subcommand run a program or open a network path, mostly in the sequencer and submodule machinery that P5 to P7 do not use. Accepted costs: see the PR description ("第 8 輪").
- Environment also sets `GIT_EDITOR=false`, `GIT_SEQUENCE_EDITOR=false`, `GIT_PAGER=cat` and `PAGER=cat`; every call also gets `--no-pager`. `args` may only start with the harmless global flags of §4 (`SAFE_GLOBAL_FLAGS`); `-c`, `--git-dir`, `--exec-path` and the like are `BadArgument`.
- Timeouts: 30 s default, 120 s for checkout-like operations (PR #28 lines 13–15). Output caps: 1 MB stdout / 64 KiB stderr; exceeding either kills the **whole process tree** (Windows Job Object, Unix process group, like `agentdock-process`) and returns an error. `Git/cmd/git.exe` is only a launcher: killing it alone leaves `mingw64/bin/git.exe`, `sh`, editors and `git-daemon` running.
- Error messages carry only the first 240 characters of stderr (after P2-7 redaction), never URL credentials from the command line.

Non-goals: worktree logic (P5-2, P5-3), status/diff parsing (P7-1), commit/push (P7-2).

## 2. Prerequisites and parallel work

- Prerequisites: P1-1, P2-7 (redaction), P4-1 (`ScopedPath`).
- Parallel: P2-*, P3-*, other P4-*.

## 3. Files

New:

- `crates/agentdock-integrations/Cargo.toml`, `src/lib.rs`
- `crates/agentdock-integrations/src/git.rs`
- `crates/agentdock-integrations/tests/git_wrapper.rs`
- `crates/agentdock-integrations/src/bin/agentdock-test-marker.rs` (test helper: creates an empty file at the path given as its first argument; `[[bin]]` with `test = false`, `doc = false`; integration tests get its path from `env!("CARGO_BIN_EXE_agentdock-test-marker")`)

Modified: root `Cargo.toml` (members).

## 4. Public types and signatures

```rust
// crates/agentdock-integrations/src/git.rs
use std::{path::{Path, PathBuf}, time::Duration};

pub const MIN_GIT: (u32, u32) = (2, 36);
pub const TIMEOUT_DEFAULT: Duration = Duration::from_secs(30);
pub const TIMEOUT_CHECKOUT: Duration = Duration::from_secs(120);
pub const MAX_STDOUT: usize = 1_000_000;
pub const MAX_STDERR: usize = 64 * 1024;

/// Always prepended as `-c key=value` pairs, before the subcommand.
pub fn safe_config(empty_hooks_dir: &Path) -> Vec<String>; // see table below

#[derive(Debug, Clone)]
pub struct GitOutput { pub status: i32, pub stdout: Vec<u8>, pub stderr: String /* lossy, truncated */ }

#[derive(Debug, thiserror::Error)]
pub enum GitError {
    #[error("git executable not found")] NotFound,
    #[error("git {found} is older than the required 2.36")] TooOld { found: String },
    #[error("git timed out after {0:?}")] Timeout(Duration),
    #[error("git output exceeded the limit")] OutputTooLarge,
    #[error("git failed (exit {status}): {stderr}")] Failed { status: i32, stderr: String }, // stderr redacted, <= 240 chars
    #[error("invalid git argument")] BadArgument,
    #[error("git subcommand `{0}` is not supported by AgentDock")] UnsupportedSubcommand(String), // round 8
    #[error("io error: {0:?}")] Io(std::io::ErrorKind),
}

#[derive(Debug, Clone)]
pub struct Git { exe: PathBuf, version: (u32, u32, u32), hooks_dir: PathBuf, redactor: std::sync::Arc<agentdock_core::redact::Redactor> }

impl Git {
    /// Resolves git: explicit path from settings, else the first absolute PATH entry containing git.exe (Windows) / git (Unix).
    /// Runs `git --version`, enforces MIN_GIT, creates `hooks_dir` (empty) under the app data dir.
    pub async fn discover(explicit: Option<&Path>, path_dirs: &[PathBuf], hooks_dir: PathBuf,
                          redactor: std::sync::Arc<agentdock_core::redact::Redactor>) -> Result<Self, GitError>;
    pub fn version(&self) -> (u32, u32, u32);
    /// Runs `git <safe -c ...> -C <cwd> <args...>`. Non-zero exit is returned as Ok(GitOutput) — callers decide.
    /// `cwd` must be a P4-1 ScopedPath (the type makes unchecked paths impossible).
    pub async fn run(&self, cwd: &agentdock_policy::path_scope::ScopedPath, args: &[&str], timeout: Duration)
        -> Result<GitOutput, GitError>;
    /// Same as run, but non-zero exit → GitError::Failed.
    pub async fn run_ok(&self, cwd: &agentdock_policy::path_scope::ScopedPath, args: &[&str], timeout: Duration)
        -> Result<GitOutput, GitError>;
}

/// Parses "git version 2.45.0.windows.1" → (2, 45, 0). Pure.
pub fn parse_version(s: &str) -> Option<(u32, u32, u32)>;
/// Rejects values git would read as options or that are not safe ref names (WT-8). Pure.
pub fn check_ref_arg(s: &str) -> Result<(), GitError>; // non-empty, must not start with '-', no whitespace/control, no "..", no '\\'
```

For the output-cap test, expose a crate-private `run_with_limits(&self, cwd, args, timeout, max_stdout, max_stderr)` used by `run`; tests reach it via a `#[doc(hidden)] pub fn` or a `cfg(any(test, feature = "test-util"))` hook.

`safe_config` contents (fixed order; each entry is `-c` followed by one string):

| Setting | Value | Reason |
| --- | --- | --- |
| `core.fsmonitor` | `false` | repo config can name any program to run during `git status` |
| `core.hooksPath` | `<app data>/git-empty-hooks` (`hooks_dir`, forward slashes) | the agent can write `.git/hooks/*`; AgentDock's commits must not run them (the trade-off of disabling hooks is listed in the README for discussion) |
| `protocol.ext.allow` | `never` | the `ext::` transport runs arbitrary commands |
| `safe.bareRepository` | `explicit` | second layer behind the explicit `GIT_DIR` (round 7); a bare-shaped directory is never taken for a repository |
| `protocol.file.allow` | `never` | a local-path remote would run the other repository's hooks on `push` (round 5) |
| `core.askPass` | empty string | no password dialog |
| `credential.interactive` | `never` | GCM does not prompt |
| `log.showSignature` | `false` | `log` would run `gpg.program` on a forged `gpgsig` header |
| `diff.submodule` | `short` | the inline format (from the global config) starts a git inside a submodule, also for a gitlink only the compared commit has, whose config the preflight does not check (alpha.2 security fix) |
| `submodule.recurse` | `false` | no recursion into a submodule's own config |
| `gc.auto` | `0` | `commit` / `fetch` would start `gc --auto` (and its hooks) |
| `maintenance.auto` | `false` | same, for `maintenance run --auto` |
| `fetch.recurseSubmodules` | `false` | same, for fetch |
| `filter.lfs.process`, `filter.lfs.smudge`, `filter.lfs.clean` | empty | git-lfs never starts (round 9) |
| `filter.lfs.required` | `false` | a missing filter is not an error |
| `core.commitGraph` | `false` | `log` and `push` (pack-objects) must see the same history; a forged `objects/info/commit-graph` can hide a parent from `log` (P7-2b) |
| `pack.useBitmaps`, `push.useBitmaps` | `false` | same, for reachability bitmaps (P7-2b) |
| `core.sshCommand` | **not overridden** | the user's own SSH setup must keep working (push) |

Global flags allowed before the subcommand (`SAFE_GLOBAL_FLAGS`): `--no-optional-locks`, `--no-pager`, `--literal-pathspecs`, `--glob-pathspecs`, `--noglob-pathspecs`, `--icase-pathspecs`, `--no-replace-objects`, `--no-lazy-fetch`.

Subcommands the wrapper accepts (`COMMANDS`; a flag not listed is `BadArgument`, positional arguments are not restricted; "writes" subcommands are refused while a rebase, merge, cherry-pick, revert or bisect is in progress; the unit test `the_task_doc_and_the_subcommand_allowlist_agree_both_ways` compares these lines with the code in both directions):

- subcommand `rev-parse`: `--show-toplevel`, `--verify`, `--quiet`, `--abbrev-ref`; read-only
- subcommand `symbolic-ref`: `--short`, `-q`; read-only
- subcommand `status`: `-z`, `--branch`, `--porcelain=<value>`, `--untracked-files=<value>`, `--ignored=<value>`; read-only
- subcommand `diff`: `--name-status`, `--numstat`, `--name-only`, `-z`, `-M`, `--cached`, `--no-ext-diff`, `--no-textconv`, `--no-color`, `--src-prefix=a/`, `--dst-prefix=b/`; read-only
- subcommand `show-ref`: `--verify`, `--quiet`; read-only
- subcommand `for-each-ref`: `--format=<value>`; read-only
- subcommand `cat-file`: `-e`; read-only
- subcommand `check-ref-format`: `--branch`; read-only
- subcommand `ls-remote`: `--refs`; read-only
- subcommand `log`: `--name-status`, `-z`, `-M`, `--format=%H`, `--no-ext-diff`, `--no-textconv`, `--no-show-signature`, `--diff-merges=first-parent`, `--no-color`, `--root`; read-only
- subcommand `branch`: `--no-track`; writes
- subcommand `update-ref`: `-d`; writes
- subcommand `update-index`: `--add`, `--cacheinfo`; writes
- subcommand `add`: `-A`; writes
- subcommand `reset`: `-q`; writes
- subcommand `commit`: `-m <value>`; writes
- subcommand `push`: `--porcelain`, `--no-follow-tags`, `--recurse-submodules=no`; writes
- subcommand `worktree add`: `-b <value>`; writes
- subcommand `worktree list`: `--porcelain`, `-z`; read-only
- subcommand `remote (no verb)`: (no flags); read-only
- subcommand `remote get-url`: `--push`, `--all`; read-only
- subcommand `remote set-url`: (no flags); writes

Positional shapes (round 10): a positional argument must never turn a read into a write. `symbolic-ref` is exactly `--short HEAD`, `-q HEAD` or `-q --short HEAD`. `remote get-url` takes 1 operand and `set-url` 2. `branch [--no-track] <name> [<start>]` (1 to 2, no leading `-`), `update-ref [-d] ...` (2 to 3, or 1 to 2 with `-d`), `update-index --cacheinfo <spec>` (exactly 1), `add -A` or `add [--] <path>...`, `reset -q` or `reset -q -- <path>...`, `commit -m <message>` only, `push <remote> <refspec>` (exactly 2, refspec not starting with `+` or `:`), `worktree add` (1 to 2), `log` (P7-2b: all nine listed flags and exactly one `<sha>..<sha>` of full hex ids). Any other shape is `BadArgument`. Read-only commands without a shape (`rev-parse`, `status`, `diff`, ...) cannot write whatever their positionals are.

Repo-level keys **allowed** in untrusted scopes (`ALLOWED_REPO_KEYS`), each with the type its value must have (section and variable case-insensitive, subsection `<n>` any; the unit test `the_task_doc_and_the_allowlist_agree_both_ways` fails if this list and the code diverge in either direction, types included). Value types: `Bool`, `Int`, `Enum`, `Name` (`[A-Za-z0-9][A-Za-z0-9._-]*`), `Ref` (ref/refspec characters, no leading `/` or `-`, no `//` or `::`), `Text` (no control characters, not UNC-like), `Color`, `Char` (one character or `auto`), `Url` (`https`, `ssh`, `git`, `git+ssh`, `ssh+git` in lower case, or scp form; user, host and numeric port checked part by part; `http://`, local paths, `file://`, `<helper>::...` and UNC refused). `[<n>.]` marks the only wildcard families (`color.*`, `advice.*`, `pager.<cmd>`), whose values still have a fixed type. `core.worktree` is special-cased (own work tree only). Every value that starts like a UNC path is refused whatever the key. Not accepted from the repository: `alias.*`, `filter.*`, `lfs.*` except the two listed, `credential.*`, `url.*`, `http.*` except `postBuffer`, `core.editor`, `core.sshCommand`, `core.hooksPath`, `core.pager`, `include*`, every tool `*.program|command|cmd|path`, and `user.signingkey`, `commit.gpgsign`, `tag.gpgsign`, `gpg.format`. `BLOCKED_REPO_KEYS` only labels a refusal.

- `core.repositoryformatversion`: Int
- `core.filemode`: Bool
- `core.bare`: Bool
- `core.logallrefupdates`: any of [Bool, enum ["always"]]
- `core.ignorecase`: Bool
- `core.symlinks`: Bool
- `core.precomposeunicode`: Bool
- `core.autocrlf`: any of [Bool, enum ["input"]]
- `core.eol`: enum ["lf", "crlf", "native"]
- `core.safecrlf`: any of [Bool, enum ["warn"]]
- `core.longpaths`: Bool
- `core.quotepath`: Bool
- `core.checkstat`: enum ["default", "minimal"]
- `core.trustctime`: Bool
- `core.untrackedcache`: any of [Bool, enum ["keep"]]
- `core.hidedotfiles`: any of [Bool, enum ["dotgitonly"]]
- `core.sharedrepository`: enum ["false", "no", "off", "umask", "0", "true", "yes", "on", "1", "group"]
- `core.sparsecheckout`: Bool
- `core.sparsecheckoutcone`: Bool
- `core.fsmonitor`: Bool
- `core.fscache`: Bool
- `core.preloadindex`: Bool
- `core.commentchar`: Char
- `core.protectntfs`: enum ["true"]
- `core.protecthfs`: enum ["true"]
- `extensions.objectformat`: enum ["sha1", "sha256"]
- `extensions.worktreeconfig`: Bool
- `extensions.partialclone`: Name
- `extensions.refstorage`: enum ["files", "reftable"]
- `extensions.preciousobjects`: Bool
- `extensions.noop`: Name
- `extensions.relativeworktrees`: Bool
- `index.sparse`: Bool
- `pager.*`: Bool
- `remote.<n>.url`: Url
- `remote.<n>.pushurl`: Url
- `remote.<n>.fetch`: Ref
- `remote.<n>.push`: Ref
- `remote.<n>.tagopt`: enum ["--tags", "--no-tags"]
- `remote.<n>.prune`: Bool
- `remote.<n>.prunetags`: Bool
- `remote.<n>.mirror`: Bool
- `remote.<n>.promisor`: Bool
- `remote.<n>.partialclonefilter`: Ref
- `remote.<n>.gh-resolved`: Ref
- `branch.<n>.remote`: any of [Name, Url, enum ["."]]
- `branch.<n>.merge`: Ref
- `branch.<n>.rebase`: any of [Bool, enum ["merges", "interactive", "i", "m"]]
- `branch.<n>.pushremote`: any of [Name, Url]
- `branch.<n>.description`: Text
- `branch.<n>.vscode-merge-base`: Ref
- `branch.<n>.gh-merge-base`: Ref
- `branch.<n>.github-pr-owner-number`: Ref
- `user.name`: Text
- `user.email`: Text
- `init.defaultbranch`: Ref
- `pull.rebase`: any of [Bool, enum ["merges", "interactive", "i", "m"]]
- `pull.ff`: any of [Bool, enum ["only"]]
- `push.default`: enum ["nothing", "current", "upstream", "tracking", "simple", "matching"]
- `push.autosetupremote`: any of [Bool, enum ["simple", "current"]]
- `push.followtags`: Bool
- `fetch.prune`: Bool
- `fetch.prunetags`: Bool
- `fetch.writecommitgraph`: Bool
- `lfs.repositoryformatversion`: Int
- `lfs.<n>.access`: enum ["basic", "none"]
- `gui.wmstate`: enum ["normal", "zoomed", "iconic"]
- `maintenance.strategy`: Name
- `maintenance.auto`: Bool
- `gc.auto`: Int
- `http.postbuffer`: Int
- `rerere.enabled`: Bool
- `feature.manyfiles`: Bool
- `submodule.<n>.url`: Url
- `submodule.<n>.active`: Bool
- `submodule.<n>.branch`: Ref
- `submodule.active`: any of [Bool, enum ["."]]
- `submodule.recurse`: Bool
- `diff.algorithm`: enum ["default", "myers", "minimal", "patience", "histogram"]
- `diff.renames`: any of [Bool, enum ["copies", "copy"]]
- `merge.ff`: any of [Bool, enum ["only"]]
- `merge.conflictstyle`: enum ["merge", "diff3", "zdiff3"]
- `status.showuntrackedfiles`: enum ["no", "normal", "all"]
- `rebase.autostash`: Bool
- `color.[<n>.]*`: any of [Bool, enum ["always", "auto", "never"], Color]
- `advice.*`: Bool
- `i18n.commitencoding`: Name
- `i18n.logoutputencoding`: Name

Residual risks (also in the `git.rs` module documentation): an allowed key can still become dangerous when git changes its behavior; the preflight and the command are separate git runs, so a config edited in between can still run keys that `safe_config` does not override (`filter.*.clean`, ...); a global config that `include`s a file inside a workspace is trusted as `global`; on Unix a descendant that leaves the process group (`setsid`) is not killed, and the final `start_kill` after a normal exit signals the whole group (it can hit a credential-cache daemon git started; P7-2 must handle this); a timeout kills the whole tree and can leave `.git/index.lock` (the caller deals with it); allowed `remote.<n>.url` / `branch.*` keys choose where fetch/push go (P7-2's boundary); `.gitattributes` / `.gitmodules` are not inspected. Time and cost: each preflight gets `min(timeout, 30 s)` plus 2 s per populated submodule (at most 32); up to four preflights run before the command (the first and up to three reruns because a watched file changed) and one after it, so the worst case before the command starts is about 4 x (30 s + 2 s x submodules) and the command gets its own `timeout`; every call starts at least two extra git processes (config listing, gitlink listing), more with submodules.

## 5. Implementation steps

1. Write the §6 tests.
2. `discover`: try `explicit`, then each **absolute** directory in `path_dirs` (skip relative and empty entries so the current directory is never used). Look for `git.exe` under `cfg(windows)` and `git` under `cfg(unix)`. Run `--version` with `tokio::process::Command` (also `env_clear` + allowlist), `parse_version`, compare with `MIN_GIT`.
3. `run`:
   - Any `args` element containing `\0`, or a leading option that is not in `SAFE_GLOBAL_FLAGS` → `BadArgument`; a subcommand that is not in `COMMANDS` → `UnsupportedSubcommand`; a flag that is not listed for its subcommand → `BadArgument`.
   - Preflight (see §1): refuse with `UntrustedRepoConfig` before the real command.
   - Command line: `[safe_config..., "-C", cwd, args...]`, `cwd` from `ScopedPath::as_path()`.
   - `Command`: `env_clear()`, allowlist, `GIT_TERMINAL_PROMPT=0`, `GCM_INTERACTIVE=never`, `GIT_EDITOR=false`, `GIT_SEQUENCE_EDITOR=false`, `stdin(Stdio::null())`, `kill_on_drop(true)`; wrap it with `process-wrap` exactly like `agentdock-process` (Windows: `CreationFlags(CREATE_NO_WINDOW)` + `JobObject`, Unix: `ProcessGroup::leader()`, then `KillOnDrop`).
   - Read stdout and stderr concurrently; if either exceeds its cap → kill the whole tree (`start_kill()` on the wrapper), return `OutputTooLarge`.
   - Overall timeout; on timeout → kill the whole tree, reap the direct child (bounded), return `Timeout`. `discover`'s `--version` call has the same timeout.
   - stderr: lossy UTF-8 → redaction → collapse newlines and repeated whitespace → first 240 characters.
4. `check_ref_arg`: pure string rules; callers additionally run `git check-ref-format --branch <name>` for full validation (WT-8, used by P5-2).

## 6. Tests to write first

Unit tests (`git.rs`):

```rust
#[test] fn parses_windows_version() { assert_eq!(parse_version("git version 2.45.0.windows.1"), Some((2, 45, 0))); }
#[test] fn parses_plain_version() { assert_eq!(parse_version("git version 2.36.6"), Some((2, 36, 6))); }
#[test] fn rejects_garbage_version() { assert_eq!(parse_version("hello"), None); }
#[test] fn ref_arg_rules() {
    assert!(check_ref_arg("agentdock/task-0123456789ab").is_ok());
    for bad in ["-x", "--upload-pack=evil", "a b", "a..b", "a\\b", "a\nb", ""] { assert!(check_ref_arg(bad).is_err(), "{bad:?}"); }
}
#[test] fn safe_config_contains_required_pairs() {
    let c = safe_config(std::path::Path::new("/x/hooks"));
    for needle in ["core.fsmonitor=false", "core.hooksPath=/x/hooks", "protocol.ext.allow=never"] {
        assert!(c.windows(2).any(|w| w[0] == "-c" && w[1] == needle), "{needle}");
    }
}
```

`tests/git_wrapper.rs` (a temp directory whose name contains a space and CJK characters, e.g. `agent dock 測試-*`; `Git` itself runs `init` and `commit`; author via `-c user.name=t -c user.email=t@example.invalid`):

| Test | Expected |
| --- | --- |
| `discover_finds_git_and_checks_version` | `version() >= (2, 36, 0)` |
| `discover_skips_relative_path_dirs` | `path_dirs = ["."]` with a fake `git` / `git.exe` (empty file) in the current directory → `NotFound` (the fake is never run) |
| `inherited_git_dir_is_ignored` | set `GIT_DIR=<another repo>/.git` in the test process, call `run(["rev-parse","--show-toplevel"])` → returns `cwd`'s repo |
| `fsmonitor_in_repo_config_is_not_executed` | set repo `.git/config` `core.fsmonitor = "<abs path of agentdock-test-marker>" "<marker path>"` → `run(["status"])` succeeds (the `-c` override wins; not refused) and the marker does not exist. **Control:** plain git `status` creates the marker |
| `repo_hooks_are_not_executed` | `.git/hooks/pre-commit` containing `#!/bin/sh`, newline, `"<agentdock-test-marker path>" "<marker path>"`; under `cfg(unix)` `chmod 0o755` (Git for Windows runs hooks with its bundled sh) → after `run(["commit","-m","x"])` the marker does not exist. **Control:** the same command run without `safe_config` (plain `std::process::Command`) creates the marker, proving the test is effective |
| `ext_protocol_is_blocked` | `run(["ls-remote","ext::sh -c true"])` (Windows: `ext::cmd /c echo x`) → non-zero status; do not assert on localized message text |
| `timeout_kills_git` | `TIMEOUT = 1ms` running `status` → `Timeout` |
| `output_cap_enforced` | create 2,000 branches, run `for-each-ref --format=...` via `run_with_limits` with a small cap → `OutputTooLarge` |
| `nonzero_exit_returned_by_run_and_error_by_run_ok` | `rev-parse --verify nope` → `run` is Ok with status ≠ 0; `run_ok` is `Failed` |
| `stderr_is_redacted_and_bounded` | make git print a URL containing `ghp_` + 36 `0`s to stderr (`ls-remote https://ghp_000...@127.0.0.1:1/x`) → `Failed.stderr` contains no `ghp_0` and is ≤ 240 chars |
| `nul_in_argument_rejected` | `BadArgument` |
| `repo_level_program_settings_are_refused_before_running` | many blocklisted keys set in the repo config → `UntrustedRepoConfig` listing all of them, no value in the message |
| `clean_filter_from_repo_config_is_not_executed` | `filter.x.clean` + `.gitattributes` → `add -A` / `status` refused, marker absent. **Control:** plain git `add -A` creates the marker |
| `config_hooks_are_refused_on_new_git` | git ≥ 2.54: `hook.x.command` + `hook.x.event=pre-commit` → `commit` refused, marker absent (the refusal does not depend on the git version; no skip) |
| `global_options_in_args_are_rejected` | `-c core.fsmonitor=...`, `--exec-path`, `--git-dir`, `--work-tree` → `BadArgument`; `--no-optional-locks` works |
| `nested_repo_filter_is_refused_and_not_executed` | nested repo `sub` registered as gitlink, `filter.x.clean` in `sub`'s own config + same-size modified file → `status` (also from a subdirectory) refused with the submodule path, marker absent. **Control:** plain git `status` creates the marker |
| `a_gitlink_with_other_mode_bits_is_checked_too` (alpha.2 security fix) | the same nested repo, its index entry's mode rewritten to `160644`, `160777` and `37777760000`: `status`, `add -A` and `diff` are refused with the submodule path, marker absent. **Control:** `ls-files` prints the rewritten mode and plain git `status` creates the marker |
| `an_index_git_cannot_list_refuses_the_call` (alpha.2 security fix) | a sparse index whose directory entry names a malformed tree: `ls-files` fails, so every call is refused (`Failed`), marker absent. **Control:** plain git `add -A` creates the marker with the same index |
| `inline_submodule_diff_config_starts_no_git_in_the_submodule` (in `git_status_diff.rs`, alpha.2 security fix) | global `diff.submodule = diff`, a gitlink only HEAD has, `diff.external` in the nested repo's config: `diff HEAD` through the wrapper shows the `Subproject commit` line, marker absent. **Control:** plain git `diff` creates the marker |
| `local_hooks_path_and_pager_are_refused_and_nothing_runs` | local `core.hooksPath` / `core.pager` / `pager.log` (path or command values) → refused, hook does not run. **Control:** plain git runs the hook |
| `real_submodule_works_and_a_foreign_core_worktree_is_refused` | `git submodule add` (git writes `core.worktree` into `.git/modules/sub/config`) → `status` works from the superproject and from inside `sub`; `core.worktree` pointing elsewhere → refused with the submodule path |
| `common_harmless_repo_settings_are_accepted` | `remote.*`, `branch.*`, `color.ui`, ... with values of the right type → accepted |
| `unknown_alias_and_lfs_extension_keys_are_refused` | `alias.x`, an unknown key → refused as "not on the allowlist" |
| `lfs_extension_in_repo_config_is_not_executed` (in `git_process_globals.rs`) | git-lfs installed locally + `lfs.extension.x.clean` → wrapper refuses, marker absent. **Control:** plain git `add` runs it. Skipped (prints why) without git-lfs |
| `a_filter_planted_in_the_config_after_the_preflight_never_runs` (round 10, renamed in round 12) | `.gitattributes` `* filter=x`; the hook plants `filter.x.clean` in `.git/config` after the preflight and before the spawn; `add -A` returns `ConfigChangedDuringRun` naming `filter.x.clean`, the marker does not exist. **Control:** plain git `add -A` creates it |
| `a_filter_planted_in_a_module_config_after_the_preflight_is_refused` (round 12) | `.git/modules/m/config` rewritten with `filter.x.clean` by the hook: `ConfigChangedDuringRun` naming the key, marker absent |
| `a_state_file_planted_after_the_preflight_refuses_a_writing_command` (round 12) | `MERGE_HEAD` created by the hook (state files are watched since round 12): `add -A` is `UnsafeRepoLayout` |
| `a_link_inside_the_git_dir_is_refused` (round 10) | junction (Windows, `mklink /J`) or symlink in `.git`: `UnsafeRepoLayout` |
| `a_nested_dot_git_in_another_case_is_scanned_too` (round 10, Windows) | `.GIT` gitfile naming a UNC path in an untracked directory: `UnsafeRepoLayout` |
| `a_nested_git_in_a_populated_submodule_is_refused` (round 10) | untracked directory with a UNC gitfile inside a populated submodule: `UnsafeRepoLayout` |
| unit: `every_command_gets_the_pinned_environment` (round 10) | `GIT_NO_LAZY_FETCH=1`, `GIT_LFS_SKIP_SMUDGE=1`, `GIT_TERMINAL_PROMPT=0`, `GCM_INTERACTIVE=never`, `GIT_EDITOR`, `GIT_SEQUENCE_EDITOR`, `GIT_NO_REPLACE_OBJECTS=1`, `GIT_GRAFT_FILE=<git exe>/grafts` (P7-2b: history as `push` sends it); removing one fails |
| unit: `the_nested_git_scan_stops_quietly_at_its_bound` (round 10) | beyond the directory bound or the time bound the scan is quiet; a planted `.git` inside the bound is refused |
| `commit_without_message_is_refused_so_no_editor_opens` | `commit` without `-m` is `BadArgument` before git starts (round 10; it used to be a non-zero exit) |
| `timeout_kills_the_whole_process_tree` (unit test in `git.rs`, below the allowlist: `daemon` is not a supported subcommand) | `git daemon` (spawns a grandchild) with a timeout → `Timeout`, the call returns, the listening port is closed afterwards |

Round 7 tests (all with a control run where the behavior can be shown with plain git; Windows-only ones count connections to a local named pipe):

| Test | What it proves |
|---|---|
| `a_bare_shaped_directory_inside_the_work_tree_does_not_become_the_repository` | plain git takes `<repo>/evil` (HEAD, objects, refs) for a bare repository; the wrapper resolves the real repository, same prefix semantics |
| `a_bare_shaped_commondir_never_reaches_the_network_probe` (Windows) | `evil/commondir` names a pipe: plain git opens it (control > 0), the wrapper does not |
| `core_worktree_unc_is_refused_and_git_never_opens_it` (Windows) | `core.worktree` = pipe: plain git opens it, the wrapper's git does not (round 6: 1 connection) |
| `legacy_remotes_and_branches_files_are_refused_and_the_helper_does_not_run` (globals binary) | `.git/remotes/origin`, `.git/branches/origin` naming `rvhelper::x`: plain `fetch origin` starts the helper, the wrapper refuses first |
| `any_alternates_file_is_refused_and_plain_git_would_have_used_it` | alternates / http-alternates refused; plain git is fine with them |
| `unc_style_values_never_reach_the_network_probe` (Windows) | signing key, alternates, gitfile, commondir naming a pipe: refused, 0 connections |
| `subdirectory_cwd_workspace_semantics_and_linked_worktrees_still_work` | prefix, pathspec, `worktree add`, linked worktree and `worktree list` through the explicit layout |
| `branch_remote_dot_is_accepted_and_cannot_use_the_file_transport` | `branch.<n>.remote = .` accepted; `ls-remote` fails with "transport 'file' not allowed" (plain git can read from `.`) |
| `layout_files_that_appear_while_git_runs_are_detected`, `a_submodule_repository_that_appears_while_git_runs_is_detected` | change detection covers layout files and gitlink directories that were empty at preflight |
| unit: `accepted_layouts_are_resolved_to_explicit_directories`, `other_gitfile_shapes_are_refused`, `repo_level_layout_refusals`, `values_must_have_the_declared_type`, `url_forms_are_checked_part_by_part`, `userinfo_is_masked_in_keys_of_any_section` | shapes, refusals, value types, case-sensitive schemes, `sharedRepository`, `lfs access`, key masking |

Round 8 tests (subcommand allowlist and the four blocking findings; controls wherever plain git can show the behavior):

| Test | What it proves |
|---|---|
| unit: `only_the_supported_subcommands_and_flags_pass` | every supported shape passes; `rebase`, `am`, `cherry-pick`, `revert`, `submodule`, `bisect`, `merge`, `checkout`, `init`, `clone`, ... are `UnsupportedSubcommand`; `--ext-diff`, `--force`, `--receive-pack`, `--amend`, `branch -D`, `reset --hard`, ... are `BadArgument`; read-only classification |
| `unsupported_subcommands_are_rejected_before_any_git_starts` | through `Git::run`, on a real repository: nothing changes |
| B3 `planted_rebase_state_is_never_continued_and_blocks_writing_commands` | planted `rebase-merge/git-rebase-todo` with an `exec` line: `rebase --continue` and `submodule update --init` are `UnsupportedSubcommand`, `commit`/`add`/`reset`/`branch` are refused while the state exists, `status` still works, marker absent. **Control:** plain `rebase --continue` runs the line |
| B3 `planted_module_directory_config_is_checked_without_a_populated_gitlink` | gitlink without a directory + `.git/modules/x` with `core.fsmonitor`: `status` is refused naming `modules/x`, `submodule update --init` is unsupported, marker absent. **Control:** a plain `status` with that git dir runs the program |
| B4 `a_submodule_whose_path_contains_modules_works_from_both_sides` | `git submodule add <src> modules/vpc`: `status` from the superproject and from inside the submodule succeed |
| B1 `a_directory_outside_any_repository_never_lets_git_discover_a_planted_one` | a git-dir-shaped directory (with a `commondir` naming a real repository) in the system temp dir: the directory itself is refused, `evil/sub` gets "not a repository". **Control:** plain git in `evil/sub` finds the repository |
| B1 `a_planted_git_dir_shape_outside_any_repository_never_reaches_the_network_probe` (Windows) | the same with `commondir` = a named pipe: `rev-parse` and `status` from `evil` and `evil/sub`, connection count unchanged (plain git: > 0) |
| unit: `helper_form_follows_gits_own_rule`, `gitlink_paths_must_stay_below_the_work_tree` | git's own `<helper>::` rule, gitlink path shapes |
| unit: `the_task_doc_and_the_allowlist_agree_both_ways`, `the_task_doc_and_the_subcommand_allowlist_agree_both_ways` | the document and the code agree in both directions, types and flags included |

Round 9 tests (git-lfs off, bounded nested-`.git` scan, P7 read commands, fail-closed walks; controls wherever plain git can show the behavior):

| Test | What it proves |
|---|---|
| `git_lfs_is_never_started_and_never_contacts_the_server` (globals binary; skipped with a printed reason without git-lfs, fails on CI without it) | private HOME with `git lfs install` (global filter), an LFS pointer committed, `.lfsconfig` naming a local server that answers `401 Negotiate` and counts connections: **control** plain `worktree add` makes 2 requests; the wrapper's `worktree add`, `status`, `add -A`, `commit` make 0; the task worktree holds the pointer file |
| unit: `git_lfs_is_switched_off_for_every_command` | the four `filter.lfs.*` pairs are in `safe_config` |
| `a_nested_git_file_or_commondir_in_an_untracked_directory_is_refused` | `u/v/.git` gitfile naming `//host/share` and a `.git` dir with a `commondir`: `status` and `add -A` refused (`UnsafeRepoLayout`); a real nested repository is accepted. No named-pipe probe: git appends `/objects` to a gitfile path, so a pipe never sees the connection a UNC host would (experiment: 0 connections from plain git) |
| `p7_read_commands_work` | `remote` (empty and with `origin`), `symbolic-ref --short HEAD`, `-q HEAD` (exit 1 when detached) |
| `directory_walks_fail_closed_beyond_their_bound` | 257 directories under `.git/modules` -> `SubmoduleLimit` |
| `module_directories_of_a_linked_worktree_are_checked` | `<gitdir>/worktrees/<id>/modules/x/config` with `core.fsmonitor` (the module has no `HEAD`, so `config --list` would not read it; it is read with `-f`): refused, marker absent |
| unit: `only_the_supported_subcommands_and_flags_pass` (round 9: narrowed flags, `remote`, `symbolic-ref`) | every flag that no P5 to P7 packet uses is `BadArgument` |
| unit: `positional_shapes_never_turn_a_read_into_a_write` (round 10; round 12: a `--` is refused by every write shape except `add` and `reset -q -- <paths>`, which need it first; `reset -q HEAD~1 --`, `update-ref -- -d ...`, `update-ref HEAD ...` are `BadArgument`; `update-ref` takes a `refs/...` name only) | `symbolic-ref` passes only as `--short HEAD`, `-q HEAD`, `-q --short HEAD`; two positionals (writes HEAD), another first positional, `--quiet`, `--` and other flag orders are `BadArgument`. The same for `remote get-url|set-url` operands, `branch` (needs a name, no dash-name), `update-ref`, `update-index` (needs `--cacheinfo`), `add`, `commit` (needs `-m`), `push` (remote and refspec, no `+` force and no `:` delete), `worktree add` |

Tests that change process-global state (`inherited_git_dir_is_ignored`, `discover_skips_relative_path_dirs`) live in their own test binary `tests/git_process_globals.rs` (extra file, owner-approved) and serialize with a mutex.

## 7. Acceptance commands and expected results

```bash
git --version                                   # must be >= 2.36
cargo test -p agentdock-integrations            # 41 unit (+1 ignored generator) + 56 integration tests pass (50 in git_wrapper, 5 of them Windows-only; 6 in git_process_globals)
```

If the VM's Git is older than 2.36, stop and ask the owner before installing anything (`sudo apt-get install git` needs approval).

Windows-only (CI `rust-windows`): the same suite passes on `windows-latest`, including the `git.exe` discovery and `CREATE_NO_WINDOW` code paths. Check the job log for `test result: ok` on the `agentdock-integrations` test binaries.

## 8. Spec references and porting sources

- ADR-0002 line 142 WT-8 (no shell, branch/start point must not start with `-`, `check-ref-format`, declared minimum version), line 138 WT-4 (spaces and CJK paths).
- Behavior references (do not copy code): PR #28, SHA `489ba3d`, `apps/runtime/worktrees.mjs` lines 7–15 (minimum version, output caps, timeouts), lines 38–44 (Git env allowlist, no inherited `GIT_DIR` etc., `GIT_TERMINAL_PROMPT=0`, `GCM_INTERACTIVE=never`), lines 48–53 (error message uses only the first 240 chars of stderr); PR #25, SHA `7d41c9f`, `apps/runtime/server.mjs` lines 98–101 (timeouts and output caps for `git` calls).
- Local check (2026-11-22, owner's Windows machine): `git version 2.45.0.windows.1`.

## 9. Dependencies

| crate | Version | Status |
| --- | --- | --- |
| `tokio` (`process`, `io-util`, `time`) | 1.54.1 | needs audit (reuse if already added by another packet) |
| `thiserror` | workspace | — |
| `agentdock-policy`, `agentdock-core` | workspace | — |

## 10. Model tier

Standard model is enough.

## 11. Common mistakes and pitfalls

- `Command::new("git")`: on Windows the current directory is searched first, and a repo can contain a fake `git.exe`. Use the absolute path from `discover`.
- Inheriting the environment: a `GIT_DIR` set by the user or agent makes Git operate on another repo.
- Forgetting `core.fsmonitor` / hooks: editing `.git/config` or hooks would let the agent make AgentDock run arbitrary programs.
- Reading only stdout: when the stderr pipe fills, git blocks and it looks like a timeout.
- Passing a branch name as an argument without checks: `--upload-pack=...` is read as an option. Block it with `check_ref_arg` first (a `--` separator does not work for every subcommand).
- Tokens from remote URLs in error messages: always redact.
- stderr locale: Git translates messages based on `LANG`; tests compare exit codes or stable keywords, not full English messages.
- Hook control test on Linux: without the executable bit Git silently skips the hook, so the control group would falsely "pass"; set `0o755`.

## 12. Reviewer checklist

- [ ] Is git always run by absolute path with `env_clear()` and the allowlist, never through a shell?
- [ ] Are `safe_config` pairs prepended to **every** call, including `--version`-independent paths like `run_ok`?
- [ ] Do the fsmonitor and hook tests include a control proving they would fail without the safety config?
- [ ] Are both stdout and stderr drained concurrently, with caps and timeouts that kill the process?
- [ ] Is stderr redacted and truncated before reaching `GitError`?
- [ ] Do `cfg(windows)` / `cfg(unix)` branches both compile (CI on both OSes)?
