//! Git CLI wrapper (P5-1, issue #9). Every `git` command AgentDock itself runs goes through
//! [`Git`].
//!
//! # Guarantee levels (round 12: G reduced to one statement)
//!
//! * **G (guaranteed)** has exactly one statement and one premise: **provided that no process
//!   modifies the repository's files (`.git`: config, layout files, module directories, state
//!   files) while the call runs, git does not execute a program the agent chose** (hooks,
//!   filters, fsmonitor, `core.sshCommand`, a repository-level credential helper, git-lfs, ...).
//!   The premise is part of the guarantee, and it is what excludes the window described next. The
//!   wrapper compares the watched files once more right before it starts the process (1 to 8 ms;
//!   a change reruns the preflight, at most three times), but that does not close the window: it
//!   runs from the last comparison until the **last child git has read its config**. `status` and
//!   `diff` start another git for every populated submodule, so the window grows with the number
//!   of submodules and an agent can stretch it with submodule content, with no exact timing
//!   needed. The checkout of `worktree add` and the remote helper of `push` start more processes
//!   of the same kind (inference, not tested). Starting one process took 170 to 390 ms on a
//!   Windows 11 development machine (`CreateProcess` with the Job Object, git's own start-up not
//!   included): that is a lower bound for one process, not the window. A change inside the window
//!   is only reported afterwards ([`GitError::ConfigChangedDuringRun`]), possibly after a filter
//!   ran. Round 9 wrongly said only a tight loop could trigger it, and round 10 wrongly called
//!   the window independent of the repository; a reviewer ran a planted filter through windows of
//!   about 10 s (32 module directories) and through submodule content.
//! * **B (best effort)**: a path or setting the agent planted that makes git connect to a UNC
//!   path (an NTLM authentication attempt) is blocked on every route known to us (layout files,
//!   typed config values, alternates, legacy remotes, nested `.git` of untracked directories),
//!   but this list is not claimed to be complete. Known residual risk: a `.git` (a gitfile, or a
//!   `commondir`) deeper than the bounded scan of the untracked directories (see
//!   `scan_nested_git`), which `status` and `add -A` read while they list untracked files.
//!   Also not covered: an HTTPS remote (an allowed `remote.<n>.url`) whose server answers
//!   `401 Negotiate` can make libcurl authenticate with the Windows credentials (SSPI); that is
//!   the network boundary of **P7-2**, not of this wrapper. A scan that reaches its bound stops
//!   quietly, and a big untracked directory such as `node_modules` can use the bound up (ignored
//!   directories are not skipped, because ignore rules would need git), so the nested `.git`
//!   check is best effort. The same scan runs in the work tree of every populated submodule.
//!   Also **B**: *not writing outside the repository*. A symlink, junction or other reparse point
//!   directly inside a git dir is refused (`UnsafeRepoLayout`), but this is best effort. Not
//!   covered: links deeper in a git dir (for example `refs/heads/<x>`); **hard links** (an agent
//!   creates them in the work tree without privileges, and the link check cannot see them) that
//!   make git write a file in place (`COMMIT_EDITMSG`, `logs/HEAD`, the index) into another file;
//!   `worktree add <path>` writes wherever the caller says. On Linux a `.GIT` entry is not a
//!   repository (and git does not treat it as one), so the nested `.git` scan does not enter it.
//!   Inference, not verified: the agent runtime itself also runs git in the workspace (Claude
//!   Code collects `git status`, for example), so such a connection cannot be prevented by
//!   AgentDock alone; the real control is at the OS level (Windows "Restrict NTLM: Outgoing NTLM
//!   traffic" policy). Whether to enable it is the owner's decision; AgentDock never changes
//!   system settings.
//!
//! # Supported surface (round 8)
//!
//! The wrapper runs **only the subcommands P5 to P7 use**, each with an allowlist of flags
//! (`COMMANDS`): `rev-parse`, `symbolic-ref`, `status`, `diff`, `show-ref`, `for-each-ref`,
//! `cat-file`, `check-ref-format`, `ls-remote`, `log` (one fixed range read), `branch --no-track`, `update-ref -d`,
//! `update-index --add --cacheinfo`, `add -A`, `reset -q [-- <paths>]`, `commit -m`, `push --porcelain`,
//! `worktree add|list`, `remote [get-url [--push] [--all]|set-url]`. Everything else, `rebase`, `am`,
//! `cherry-pick`, `revert`, `merge`, `bisect`, `submodule`, `checkout`, `fetch`, `clone`, `init`,
//! `config`, `worktree remove|prune`, `branch -D`, ... is [`GitError::UnsupportedSubcommand`]
//! before any process starts (a flag that is not listed for its subcommand is
//! [`GitError::BadArgument`]). The one exception is the wrapper's own fixed read
//! `config --type=bool --get remote.<name>.mirror` ([`Git::remote_is_mirror`], P7-2a), which
//! runs after the same preflight; callers can never run `config`. **Every guarantee below covers these subcommands only.** Why: the
//! earlier rounds kept finding another state of the repository (sequencer files, module
//! directories, `.lfsconfig`) that makes some git subcommand run a program or open a network
//! path; the sequencer and submodule machinery is where most of them lived, and P5 to P7 need
//! none of it. A writing subcommand is also refused while a rebase, merge, cherry-pick, revert or
//! bisect is in progress (state files in the git dir), because those files can hold programs;
//! read-only subcommands still run. The flags are the ones the task packets use (round 9
//! removed the ones that only tests used: `commit --no-gpg-sign|--allow-empty|-q`, bare
//! `status --porcelain`, `rev-parse --is-inside-work-tree`, ...; tests commit with plain git).
//!
//! # git-lfs is off (round 9)
//!
//! Every command gets `-c filter.lfs.process= -c filter.lfs.smudge= -c filter.lfs.clean=
//! -c filter.lfs.required=false` and `GIT_LFS_SKIP_SMUDGE=1`, so a globally installed LFS filter
//! never starts git-lfs: no LFS server is contacted and no `.lfsconfig` URL (a `negotiate`/NTLM
//! server, a UNC path) is ever used. Why not keep screening `.lfsconfig`: with git-lfs off it is
//! never read, and the screen cost three more git processes per call (the round-8 check was
//! removed; its tests too). Accepted costs: a task worktree of an LFS repository holds pointer
//! files, not the content; a push does not upload LFS objects (`pre-push` was already disabled by
//! `core.hooksPath`); `git lfs ...` itself is not a supported command.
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
//!   `XDG_CONFIG_HOME`, `GIT_TERMINAL_PROMPT=0`, `GCM_INTERACTIVE=never`, `GIT_EDITOR=false`,
//!   `GIT_SEQUENCE_EDITOR=false`, `GIT_NO_REPLACE_OBJECTS=1` and `GIT_GRAFT_FILE=<exe>/grafts`
//!   (a path that never exists: every call sees the history `push` sends). Inherited `GIT_DIR`, `GIT_WORK_TREE`, `GIT_INDEX_FILE` and every
//!   other `GIT_*` name are never passed; the only repository variables are the ones AgentDock
//!   sets itself (see "Repository selection").
//! * **Repository selection (no git discovery)**: before any git process is started for a
//!   directory, Rust finds the work tree (nearest ancestor with a `.git`), resolves the git dir and
//!   common dir, validates the shape (positive list below) and then starts git with `GIT_DIR`,
//!   `GIT_COMMON_DIR`, `GIT_WORK_TREE`, `GIT_CEILING_DIRECTORIES` (the work tree's parent) and
//!   `-c safe.bareRepository=explicit`. git therefore never walks up from the cwd, never takes a
//!   bare-shaped directory inside the work tree for the repository, never reads a `commondir`
//!   or a `core.worktree` of its own accord. The process cwd stays the caller's directory, so
//!   git computes the same prefix for relative pathspecs as with discovery (tested). Accepted
//!   shapes, compared after `canonicalize` (junctions and symlinks resolved; a network path is
//!   never accepted): a regular repository (`<wt>/.git` is a real directory without
//!   `commondir`), a linked worktree (gitfile naming `<common>/worktrees/<id>` whose `commondir`
//!   names `<common>` and whose `gitdir` file points back at this `<wt>/.git`), a submodule
//!   (gitfile naming `<enclosing gitdir>/modules/<path>` of the nearest enclosing repository,
//!   which itself resolves). `--separate-git-dir` repositories, bare repositories and every other
//!   gitfile target are refused ([`GitError::UnsafeRepoLayout`]; the path is not printed).
//!   Always refused, in every repository and submodule: `objects/info/alternates` and
//!   `http-alternates` (reference clones), any file in `<common>/remotes` or `<common>/branches`
//!   (legacy remote definitions git still reads, which can name `<helper>::x`), a UNC value in
//!   any layout file, and (B) a nested `.git` of an untracked directory that fails the same
//!   shape rules (`scan_nested_git`, bounded). A directory outside any repository is not given to git's discovery either: git is told
//!   `GIT_DIR=<cwd>/.git`, and a cwd that itself has a `HEAD`, `commondir` or `gitdir` is refused.
//!   A submodule's gitdir must sit below `<modules>/` of the enclosing repository's gitdir or
//!   common dir (a `modules` component in the submodule's own path is fine). Known costs: reference clones, legacy remotes, `--separate-git-dir`
//!   repositories and bare repositories are not supported.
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
//!   `core.fsmonitor` and `pager.<cmd>` are accepted only as booleans (`safe_config` / `--no-pager`
//!   neutralize them anyway); `core.hooksPath` and `core.pager` are not accepted from the
//!   repository (arbitrary path or command; husky writes `core.hooksPath`, so such a repository is
//!   refused with the key named). `core.worktree` is allowed only when it resolves to the
//!   repository's own work tree (git writes it into `.git/modules/<name>/config` for every
//!   submodule); `GIT_WORK_TREE` is set explicitly, so git does not follow it anyway.
//! * **Nested repositories and submodules**: a populated gitlink (an index entry whose mode has the
//!   type bits 160000, whatever its other bits are: git masks them, and the agent can write the
//!   index; found with `git ls-files --stage` from the work tree root, recursively, at most 32 in
//!   total and depth 4, otherwise [`GitError::SubmoduleLimit`]; a listing that fails or cannot be
//!   parsed refuses the call; a gitlink path that is absolute, has `..`, a drive or is UNC is
//!   refused) has its own config, which `git status` consults (clean filters run there).
//!   The preflight applies the same allowlist to each of them and reports a hit with the
//!   submodule path. It also checks **every** directory below `<common>/modules` (populated or not,
//!   nested ones included, at most 32); there `core.worktree` may name any directory below the work
//!   tree.
//! * The whole process tree is supervised (Windows Job Object, Unix process group). A timeout or
//!   an exceeded output cap kills the tree, not only the launcher (`Git\cmd\git.exe` starts
//!   `mingw64\bin\git.exe`, which starts `sh`, editors, `git-daemon`, ...). Dropping the future
//!   (caller cancelled) kills the tree too.
//! * Time: each preflight (all its git runs together) gets `min(timeout, 30 s)` plus 2 s per
//!   populated submodule (at most 32); up to four preflights run before the command (the first
//!   and up to three reruns because a watched file changed) and one after it, so the worst case
//!   before the command starts is about 4 x (30 s + 2 s x submodules), and the command gets
//!   `timeout`. Cost: two git processes per call (config listing and gitlink listing), more with
//!   submodules.
//! * stdout and stderr are drained concurrently with caps; stderr is lossy-decoded, redacted
//!   (P2-7), whitespace-collapsed and cut to 240 characters before it reaches [`GitOutput`] or
//!   [`GitError`].
//!
//! # Threat model
//!
//! Defended: an agent that can **write files inside the workspace, including `.git`**, but has
//! **not been approved to run commands**, and AgentDock then runs one of the **supported
//! subcommands** (above) on that repository. G: no agent-chosen program starts. B: no UNC
//! connection through the routes listed under "Guarantee levels". Not defended: any other
//! subcommand (rejected, not made safe); an agent that has been approved to run arbitrary
//! commands (it can do anything the user can; this wrapper is not a sandbox against it); the
//! user's own global/system git config (trusted); the git binary itself; the agent runtime's own
//! git calls (inference); and the residual risks below.
//!
//! Follow-up for P4 (policy): a write by the agent into **any path that has a segment named
//! `.git`** (a git dir, a gitfile, a nested one anywhere in the tree) should be denied by the
//! policy layer or classified as high risk; this wrapper only makes the *use* of such files safe.
//!
//! # Residual risk (defense in depth, not a proof)
//!
//! * [`ALLOWED_REPO_KEYS`] is an allowlist, but an allowed key can still be wrong if git adds
//!   behavior to it; `.gitattributes` / `.gitmodules` themselves are not inspected. git-lfs is
//!   switched off; another globally installed filter or tool with repo-level keys would need the
//!   same treatment (a filter other than `lfs` named in `.gitattributes` needs a `filter.<n>.*`
//!   key, which the repository cannot supply).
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
//!   silence proves nothing. Since round 10 the files are also compared right before the process
//!   starts, which removes the window that the length of the preflight used to open, but not
//!   the one that remains: from the last comparison until the last child git has read its config
//!   (see "Guarantee levels"; submodules start more git processes, so an agent can stretch it).
//!   That is what the premise of G excludes. Alpha agents run with the user's own privileges
//!   anyway. The owner signs this off.
//! * Repository discovery is no longer done by git (see "Repository selection"), so the
//!   round-6 window (git reading a UNC `core.worktree` or a bare-shaped `commondir` during the
//!   preflight) is closed; measured with a local named pipe: plain git opens it, the wrapper's git
//!   does not. What is left: git still reads the files of the **validated** repository (config
//!   values are checked after the listing), and a file can change between the check and the use
//!   (TOCTOU, above). Owner sign-off.
//! * Outside any repository (no `.git` up the tree) the cwd is also checked once, before git
//!   starts; a `<cwd>/.git` that appears afterwards is used by git (TOCTOU, B).
//! * Known false refusals (accepted costs): a `HEAD`, `commondir` or `gitdir` entry in a directory
//!   outside any repository; a rebase, merge or bisect left in progress blocks writing commands;
//!   a leftover module directory with a refused key blocks every command; repositories on UNC,
//!   WSL or network drives (a UNC path is never accepted); a gitlink path with `:` in it; a
//!   repository whose **local** config has signing settings, `core.sshCommand`, `credential.*`,
//!   `http.proxy` or `index.version` (they belong in the global config); a nested repository with
//!   a `.git` file that is not a plain git dir or a valid gitfile (`--separate-git-dir`); more
//!   than 256 entries in `.git/worktrees`, `.git/modules` (or one of its directories), which
//!   fails closed instead of skipping the rest.
//! * The walk of the untracked directories (`scan_nested_git`) stops at 3000 directories or
//!   250 ms (whichever comes first) and then says nothing: refusing a large repository (a big
//!   `node_modules`) would be the other choice; the cost is a `.git` deeper than that going
//!   unchecked (B).
//! * Time: the preflight gets `min(timeout, 30 s)` plus 2 s for every populated submodule, so
//!   many submodules do not run into the budget of one. Per call: config listing + gitlink listing
//!   for the repository (and each populated submodule), one config read per leftover module
//!   directory, the command.
//! * Signing settings (`commit.gpgsign`, `tag.gpgsign`, `gpg.format`, `user.signingkey`) are not
//!   accepted from the repository at all; they are trusted from the global / system config only.
//! * Every allowed key declares a value type (bool, int, enum, simple name, remote URL, ...); a
//!   value of another type is refused. `core.hooksPath` and `core.pager` are not accepted (their
//!   value is an arbitrary path or command): a repository that sets them, such as one using
//!   husky, is refused with the key named.
//! * `http://` remotes are refused on purpose (cleartext); remote URL schemes are matched
//!   case-sensitively in lower case. All reference clones (`alternates`) are refused.
//! * `branch.<n>.remote = .` (written by `git branch --track` for a local upstream) is accepted;
//!   fetching or pulling from it fails with "transport 'file' not allowed" because the local
//!   transport is off (tested), so `git pull` from a local branch does not work through the
//!   wrapper.
//! * `core.sharedRepository` accepts only `false`/`umask`/`true`/`group` (and `0`/`1`), never
//!   `all`/`world`/`everybody` or an octal mode; `lfs.<url>.access` only `basic`/`none`.
//! * Known false refusal: a linked worktree of a submodule (its `core.worktree` points outside
//!   the directory AgentDock was given) is refused.
//! * A repo-level `include.path` is refused (not on the allowlist) and includes are not followed
//!   by the preflight (`--no-includes`); the global config's includes are trusted.
//! * Trust in the user's global config is by scope, not by file location: if it `include`s a file
//!   inside a workspace the agent can write, that file is trusted as `global`.
//! * Unix: a descendant that leaves the process group (`setsid`) is not reached by the kill.
//!   On Windows a Job Object has no such escape.
//! * A preflight that cannot be completed (non-zero exit, timeout, cap) fails closed.
//! * Flags of the supported subcommands are checked against the table; positional arguments
//!   (revisions, paths, remotes, refspecs) are not: callers pass ref names through
//!   [`check_ref_arg`]. A remote given as a positional is checked by the transport settings
//!   (`protocol.ext.allow`, `protocol.file.allow`), not here.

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

// P7-1a: read-only status counts and the task's change set / per-file diff, built on `Git`.
pub mod diff;
pub mod status;
// P7-2a: commit (sensitive files refused), task-branch-only push, read-only remote ref probe.
pub mod write;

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
        // Second layer behind the explicit `GIT_DIR`: a bare-shaped directory is never taken for
        // a repository by discovery (git 2.38+; older git ignores the unknown key).
        "safe.bareRepository=explicit".to_string(),
        // No password dialog, no GCM prompt.
        "core.askPass=".to_string(),
        "credential.interactive=never".to_string(),
        // `log` would run `gpg.program` on a forged `gpgsig` header.
        "log.showSignature=false".to_string(),
        // `diff` as the user's global config asks for (inline submodule diffs) starts a git inside
        // the submodule, also for a gitlink only the compared commit has: the preflight checks
        // the gitlinks of the index, so that one's config is unchecked.
        "diff.submodule=short".to_string(),
        // `commit` / `fetch` would start `gc --auto` / `maintenance run --auto` (and their hooks).
        "gc.auto=0".to_string(),
        "maintenance.auto=false".to_string(),
        // A submodule's own config (filters, ...) must not be pulled in by recursion.
        "submodule.recurse=false".to_string(),
        "fetch.recurseSubmodules=false".to_string(),
        // git-lfs never starts: its filter is switched off for every command (a globally
        // installed `git lfs install` filter included). The `.lfsconfig` of the repository is read
        // by git-lfs only, so it is never read either; a repository with LFS pointers gets the
        // pointer files and nothing contacts an LFS server (G, not best effort).
        "filter.lfs.process=".to_string(),
        "filter.lfs.smudge=".to_string(),
        "filter.lfs.clean=".to_string(),
        "filter.lfs.required=false".to_string(),
        // `log` (the P7-2b push range check) and `push` (pack-objects) must see the same history.
        // A forged `objects/info/commit-graph` or reachability bitmap can make them differ, so
        // neither is read. Protects against an agent that pushes a file by mistake; it does not
        // stop one that forges git internals on purpose (P7-2 §11).
        "core.commitGraph=false".to_string(),
        "pack.useBitmaps=false".to_string(),
        "push.useBitmaps=false".to_string(),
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
#[derive(Clone, Copy, Debug)]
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
            // Conservative values only: not `all`/`world`/`everybody`/`2` and no octal mode (which
            // could give other users write access).
            (
                "sharedrepository",
                V::Enum(&[
                    "false", "no", "off", "umask", "0", "true", "yes", "on", "1", "group",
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
            ("mirror", BOOL),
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
            // `.` (the current repository) is what `git branch --track` writes for a local
            // upstream; with `protocol.file.allow=never` fetching from it fails (tested).
            ("remote", V::Any(&[V::Name, V::Url, V::Enum(&["."])])),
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
    ("lfs", Sub::Some, &[("access", V::Enum(&["basic", "none"]))]),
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
/// `ssh+git://` (lower case only, git compares schemes case-sensitively in places and a mixed-case
/// scheme is never what a tool writes) or scp-style (`[user@]host:path`, `[::1]:path`). Local paths, `file://`,
/// `<helper>::...`, UNC, Windows drive paths and `http://` are not accepted (a local remote would
/// run the other repository's hooks on `push`; plain `http://` sends the content and any
/// credentials in the clear and is almost always a misconfiguration worth a human look).
fn url_is_remote(url: &str) -> bool {
    if url.is_empty() || url.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return false;
    }
    // `<helper>::<address>`: git's own rule, a leading run of scheme characters followed by `::`
    // (so `https://host/a::b` and `[::1]:path` are not helper forms).
    let run = url
        .find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '+' | '.' | '-')))
        .unwrap_or(url.len());
    let helper_form = url[run..].starts_with("::");
    if url.starts_with('-') || helper_form || url.contains('\\') || is_unc_like(url) {
        return false;
    }
    for scheme in ["https", "ssh", "git", "git+ssh", "ssh+git"] {
        let n = scheme.len() + 3;
        if url.len() > n
            && url.is_char_boundary(n)
            && &url[..n - 3] == scheme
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

/// A key for messages: userinfo masked (any section); a subsection that contains `://` is
/// replaced as a whole (`http.<masked>.extraheader`), and so is a remote name that is not a simple
/// name; then P2-7 redaction.
fn display_key(key: &str, redactor: &Redactor) -> String {
    let masked = mask_userinfo(key);
    let shown = match masked
        .split_once('.')
        .and_then(|(section, rest)| rest.rsplit_once('.').map(|(sub, var)| (section, sub, var)))
    {
        Some((section, sub, var))
            if sub.contains("://") || (section.eq_ignore_ascii_case("remote") && !is_name(sub)) =>
        {
            format!("{section}.<masked>.{var}")
        }
        _ => masked,
    };
    redactor.redact_text(&shown).value
}

/// `core.worktree` is fine only when it names the repository's own work tree: `value` (relative
/// to the directory of the config file that holds it, i.e. the git dir) must resolve to
/// `expected`.
#[cfg(test)]
fn worktree_matches(
    origin: &str,
    value: Option<&str>,
    expected: Option<&Path>,
    base: &Path,
) -> bool {
    worktree_matches_with(origin, value, expected, base, false)
}

/// [`worktree_matches`]; with `within` the value may also name any directory **below** `expected`
/// (compared lexically, the directory may not exist any more): used for the leftover module
/// directories of the superproject, whose submodule work tree is somewhere inside it.
fn worktree_matches_with(
    origin: &str,
    value: Option<&str>,
    expected: Option<&Path>,
    base: &Path,
    within: bool,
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
    if within {
        let t = comps(&target.to_string_lossy());
        let e = comps(&expected.to_string_lossy());
        return t.len() > e.len() && t.starts_with(&e);
    }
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
    let content = if meta.as_ref().is_some_and(|m| m.is_dir()) {
        // a directory (`remotes`, `branches`): its entry names
        let mut names: Vec<String> = std::fs::read_dir(f)
            .map(|rd| {
                rd.flatten()
                    .take(1024)
                    .map(|e| e.file_name().to_string_lossy().into_owned())
                    .collect()
            })
            .unwrap_or_default();
        names.sort();
        Some(names.join("\n").into_bytes())
    } else {
        match len {
            Some(l) if l <= MAX_CONTENT => std::fs::read(f).ok(),
            _ => None,
        }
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

fn same_path(a: &Path, b: &Path) -> bool {
    comps(&a.to_string_lossy()) == comps(&b.to_string_lossy())
}

/// Reads at most 64 KiB of a small repository file; `None` when it does not exist.
fn read_small(path: &Path) -> Option<String> {
    use std::io::Read;
    let f = std::fs::File::open(path).ok()?;
    let mut buf = Vec::new();
    f.take(64 * 1024).read_to_end(&mut buf).ok()?;
    Some(String::from_utf8_lossy(&buf).into_owned())
}

fn first_line(path: &Path) -> Option<String> {
    let text = read_small(path)?;
    Some(text.lines().next().unwrap_or("").trim().to_string())
}

/// A canonical path in plain form: `\\?\C:\x` becomes `C:\x`; a network path (`\\?\UNC\...`,
/// `\\host\share`, which a mapped drive or junction can resolve to) is `None`.
fn plain_path(p: PathBuf) -> Option<PathBuf> {
    let s = p.to_string_lossy().into_owned();
    if let Some(rest) = s.strip_prefix("\\\\?\\") {
        return if rest.as_bytes().get(1) == Some(&b':') {
            Some(PathBuf::from(rest))
        } else {
            None
        };
    }
    if s.starts_with("\\\\") {
        None
    } else {
        Some(p)
    }
}

/// `canonicalize` (junctions and symlinks resolved) without ever returning a network path.
fn canon(p: &Path) -> Option<PathBuf> {
    plain_path(std::fs::canonicalize(p).ok()?)
}

fn exists_at_all(p: &Path) -> bool {
    std::fs::symlink_metadata(p).is_ok()
}

/// The repository AgentDock resolved **itself**, without git's discovery: every git it starts is
/// told `GIT_DIR`, `GIT_COMMON_DIR` and `GIT_WORK_TREE` explicitly (plus a ceiling and
/// `safe.bareRepository=explicit`), so git never walks up from the cwd and never reads a
/// `commondir`, `alternates` or legacy remote file from a place the agent made up.
#[derive(Debug, Clone)]
struct Layout {
    worktree: PathBuf,
    gitdir: PathBuf,
    common: PathBuf,
}

/// Resolves and validates the layout of the repository `dir` belongs to, **before any git
/// process is started for it**. Accepted shapes (positive list), compared after `canonicalize`:
/// * a regular repository: `<wt>/.git` is a real directory (not a link) without `commondir`;
/// * a linked worktree: `<wt>/.git` is a gitfile naming `<common>/worktrees/<id>`, whose
///   `commondir` names `<common>` and whose `gitdir` file points back at this `<wt>/.git`;
/// * a submodule: a gitfile naming `<enclosing gitdir>/modules/<path>` (no `commondir`), where the
///   enclosing gitdir belongs to the nearest enclosing repository that itself resolves.
///
/// Everything else is refused, including `--separate-git-dir` repositories (no back check is
/// possible without trusting the config) and a gitdir "somewhere that has a `.git` in its path".
/// Repo-level refusals: any `objects/info/alternates` or `http-alternates`, any file in
/// `<common>/remotes` or `<common>/branches` (legacy remote definitions git still reads), a UNC
/// value anywhere. (`.lfsconfig` is not read: git-lfs is switched off.)
/// A link (symlink, junction or any other reparse point) directly inside a git dir could send a
/// write (`objects`, `refs`, `hooks`, `modules`, ...) outside the repository.
/// A symlink or, on Windows, any reparse point (junction, mount point, cloud placeholder).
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

fn reject_links_in(gitdir: &Path) -> Result<(), GitError> {
    for e in bounded_entries(gitdir)? {
        let Ok(meta) = std::fs::symlink_metadata(e.path()) else {
            continue;
        };
        if is_link(&meta) {
            return Err(GitError::UnsafeRepoLayout("link inside the git dir"));
        }
    }
    Ok(())
}

fn resolve_layout(dir: &Path, depth: usize) -> Result<Option<Layout>, GitError> {
    let Some(w0) = own_worktree(dir) else {
        return Ok(None);
    };
    let bad = GitError::UnsafeRepoLayout;
    let w = canon(&w0).ok_or(bad(".git"))?;
    let dot_git = w.join(".git");
    let (gitdir, common) = if dot_git.is_dir() {
        let g = canon(&dot_git).ok_or(bad(".git"))?;
        if !same_path(&g, &dot_git) {
            return Err(bad(".git"));
        }
        if exists_at_all(&g.join("commondir")) {
            return Err(bad("commondir"));
        }
        (g.clone(), g)
    } else {
        let text = read_small(&dot_git).ok_or(bad(".git file"))?;
        let value = text
            .lines()
            .next()
            .and_then(|l| l.strip_prefix("gitdir:"))
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .ok_or(bad(".git file"))?;
        if is_unc_like(value) {
            return Err(bad(".git file"));
        }
        let target = if is_abs_str(value) {
            PathBuf::from(value)
        } else {
            w.join(value)
        };
        let g = canon(&target).ok_or(bad(".git file"))?;
        if !g.is_dir() {
            return Err(bad(".git file"));
        }
        if let Some(cd) = first_line(&g.join("commondir")) {
            // linked worktree
            if cd.is_empty() || is_unc_like(&cd) {
                return Err(bad("commondir"));
            }
            let c = canon(&g.join(&cd)).ok_or(bad("commondir"))?;
            let parent = g.parent().ok_or(bad("commondir"))?;
            let shape = parent.file_name().is_some_and(|n| n == "worktrees")
                && parent.parent().is_some_and(|p| same_path(p, &c));
            if !shape {
                return Err(bad("commondir"));
            }
            let back = first_line(&g.join("gitdir")).ok_or(bad("gitdir link"))?;
            if back.is_empty() || is_unc_like(&back) {
                return Err(bad("gitdir link"));
            }
            let b = canon(&g.join(&back)).ok_or(bad("gitdir link"))?;
            if !same_path(&b, &dot_git) {
                return Err(bad("gitdir link"));
            }
            (g, c)
        } else {
            // submodule: the gitdir sits under `<modules>/` of the gitdir (or common dir) of the
            // nearest enclosing repository, which itself has to resolve. `modules` in the
            // submodule's own path (`modules/vpc`) is just part of the name.
            let mut accepted = false;
            if depth < 6 {
                if let Some(enc) = w
                    .ancestors()
                    .skip(1)
                    .find(|a| exists_at_all(&a.join(".git")))
                {
                    if let Some(l) = resolve_layout(enc, depth + 1)? {
                        let gc = comps(&g.to_string_lossy());
                        accepted = [&l.gitdir, &l.common].iter().any(|owner| {
                            let mut base = comps(&owner.to_string_lossy());
                            base.push("modules".to_string());
                            gc.len() > base.len() && gc.starts_with(&base)
                        });
                    }
                }
            }
            if !accepted {
                return Err(bad(".git file"));
            }
            (g.clone(), g)
        }
    };
    for name in ["alternates", "http-alternates"] {
        if exists_at_all(&common.join("objects").join("info").join(name)) {
            return Err(bad("objects/info/alternates"));
        }
    }
    for (name, what) in [("remotes", "remotes"), ("branches", "branches")] {
        let p = common.join(name);
        let used = match std::fs::symlink_metadata(&p) {
            Err(_) => false,
            Ok(m) if m.is_dir() => std::fs::read_dir(&p).map_or(true, |mut r| r.next().is_some()),
            Ok(_) => true,
        };
        if used {
            return Err(bad(what));
        }
    }
    reject_links_in(&gitdir)?;
    if !same_path(&gitdir, &common) {
        reject_links_in(&common)?;
    }
    Ok(Some(Layout {
        worktree: w,
        gitdir,
        common,
    }))
}

/// Directory entries read per directory by the walks of the preflight; more than this fails
/// closed ([`GitError::SubmoduleLimit`]) instead of silently skipping the rest.
const MAX_DIR_ENTRIES: usize = 256;

/// At most [`MAX_DIR_ENTRIES`] entries of a directory; `Err` when there are more. A directory
/// that cannot be read is empty (it does not exist, or git could not read it either).
fn bounded_entries(dir: &Path) -> Result<Vec<std::fs::DirEntry>, GitError> {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return Ok(Vec::new());
    };
    let entries: Vec<_> = rd.flatten().take(MAX_DIR_ENTRIES + 1).collect();
    if entries.len() > MAX_DIR_ENTRIES {
        return Err(GitError::SubmoduleLimit);
    }
    Ok(entries)
}

/// The directories below which module git dirs live: `<common>/modules` and, for a linked
/// worktree, `<gitdir>/modules`.
fn module_roots(l: &Layout) -> Vec<PathBuf> {
    let mut roots = vec![l.common.join("modules")];
    if !same_path(&l.gitdir, &l.common) {
        roots.push(l.gitdir.join("modules"));
    }
    roots
}

/// Files to watch for the change detection: configs that exist or may appear, plus the layout
/// files (gitfile, commondir, alternates, remotes, branches).
fn layout_watch(l: &Layout) -> Result<Vec<PathBuf>, GitError> {
    let mut watch: Vec<PathBuf> = Vec::new();
    let mut add = |p: PathBuf| {
        if !watch.contains(&p) {
            watch.push(p);
        }
    };
    for base in [&l.gitdir, &l.common] {
        for name in ["config", "config.worktree"] {
            add(base.join(name));
        }
    }
    add(l.gitdir.join("commondir"));
    // the state files `refuse_in_progress_state` looks at: one appearing between the checks is a
    // change too (the comparison before the spawn then refuses a writing command)
    for name in IN_PROGRESS_STATE {
        add(l.gitdir.join(name));
    }
    for name in ["alternates", "http-alternates"] {
        add(l.common.join("objects").join("info").join(name));
    }
    add(l.common.join("remotes"));
    add(l.common.join("branches"));
    let dot_git = l.worktree.join(".git");
    if dot_git.is_file() {
        add(dot_git);
    }
    for e in bounded_entries(&l.common.join("worktrees"))? {
        add(e.path().join("config.worktree"));
    }
    let mut pending: Vec<(PathBuf, usize)> = module_roots(l).into_iter().map(|r| (r, 0)).collect();
    while let Some((d, depth)) = pending.pop() {
        for e in bounded_entries(&d)? {
            let p = e.path();
            if p.is_dir() {
                for name in ["config", "config.worktree"] {
                    add(p.join(name));
                }
                for name in ["alternates", "http-alternates"] {
                    add(p.join("objects").join("info").join(name));
                }
                if depth < 4 {
                    pending.push((p.join("modules"), depth + 1));
                }
            }
        }
    }
    Ok(watch)
}

/// What the preflight hands to the command: the state of the watched files from before the git
/// process of their directory started, and the resolved layout of the repository itself.
struct Prepared {
    watch: Vec<(PathBuf, FileState)>,
    layout: Option<Layout>,
}

/// The directory of the repository's own work tree for a directory AgentDock is about to use:
/// the nearest ancestor with a `.git` (directory or file), found like git does but without
/// consulting any config.
fn own_worktree(dir: &Path) -> Option<PathBuf> {
    dir.ancestors()
        .find(|a| a.join(".git").exists())
        .map(Path::to_path_buf)
}

/// Best effort (B, not a guarantee): git lists untracked directories for `status` and `add -A`,
/// and for a directory that has a `.git` it reads that file. A nested `.git` (a gitfile or a
/// `commondir` naming a network path) in an untracked directory is therefore validated here with
/// the same rules as the repository itself ([`resolve_layout`]). The walk is breadth-first and
/// bounded (directories and time); symlinks and junctions are not followed, and it stops quietly
/// at the bound (a huge `node_modules` is not a reason to refuse), so a `.git` deeper than the
/// bound is a known residual risk.
fn scan_nested_git(top: &Path) -> Result<(), GitError> {
    scan_nested_git_bounded(top, SCAN_MAX_DIRS, SCAN_MAX_TIME)
}

/// Bounds of [`scan_nested_git`].
const SCAN_MAX_DIRS: usize = 3000;
const SCAN_MAX_TIME: Duration = Duration::from_millis(250);

fn scan_nested_git_bounded(
    top: &Path,
    max_dirs: usize,
    max_time: Duration,
) -> Result<(), GitError> {
    let start = Instant::now();
    let mut queue: std::collections::VecDeque<PathBuf> = std::collections::VecDeque::new();
    queue.push_back(top.to_path_buf());
    let mut visited = 0usize;
    while let Some(dir) = queue.pop_front() {
        if visited >= max_dirs || start.elapsed() > max_time {
            break;
        }
        visited += 1;
        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };
        let entries: Vec<std::fs::DirEntry> = rd.flatten().collect();
        let has_git = entries
            .iter()
            .any(|e| e.file_name().eq_ignore_ascii_case(".git"));
        if has_git && dir != top {
            // a nested repository: git does not look inside it either
            resolve_layout(&dir, 0)?;
            continue;
        }
        for e in entries {
            let Ok(ft) = e.file_type() else { continue };
            if !e.file_name().eq_ignore_ascii_case(".git") && ft.is_dir() && !ft.is_symlink() {
                queue.push_back(e.path());
            }
        }
    }
    Ok(())
}

const IN_PROGRESS_STATE: [&str; 8] = [
    "rebase-merge",
    "rebase-apply",
    "sequencer",
    "MERGE_HEAD",
    "CHERRY_PICK_HEAD",
    "REVERT_HEAD",
    "BISECT_LOG",
    "BISECT_START",
];

/// State files of an operation that is in progress (`rebase`, `am`, `merge`, `cherry-pick`,
/// `revert`, `bisect`). Some of them hold programs (`rebase-merge/git-rebase-todo` `exec` lines)
/// that the next sequencer step would run, so a command that writes is refused while one exists.
/// The wrapper never starts such an operation itself (those subcommands are unsupported); the
/// state can only have been planted or left by the user.
fn refuse_in_progress_state(l: &Layout) -> Result<(), GitError> {
    for name in IN_PROGRESS_STATE {
        if exists_at_all(&l.gitdir.join(name)) {
            return Err(GitError::UnsafeRepoLayout(
                "rebase, merge or sequencer state in progress",
            ));
        }
    }
    Ok(())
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
    untrusted_entries_with(stdout, redactor, submodule, expected_worktree, base, false)
}

/// [`untrusted_entries`]; `within` is the module-directory mode: every entry counts (no trusted
/// scope) and `core.worktree` may name any directory below the expected one
/// ([`worktree_matches_with`]).
fn untrusted_entries_with(
    stdout: &[u8],
    redactor: &Redactor,
    submodule: Option<&str>,
    expected_worktree: Option<&Path>,
    base: &Path,
    within: bool,
) -> Vec<UntrustedConfig> {
    let text = String::from_utf8_lossy(stdout);
    let fields: Vec<&str> = text.split('\0').collect();
    let label = submodule.map(|l| redactor.redact_text(l).value);
    let mut out: Vec<UntrustedConfig> = Vec::new();
    for chunk in fields.chunks(3) {
        let [scope, origin, kv] = chunk else { continue };
        // `within` is the module-directory mode: the file was read with `-f` (so its scope says
        // `command`), and every entry in it is repository-controlled.
        if !within && TRUSTED_SCOPES.contains(scope) {
            continue;
        }
        let (key, value) = match kv.split_once('\n') {
            Some((k, v)) => (k, Some(v)),
            None => (*kv, None),
        };
        let reason = if value.is_some_and(is_unc_like) {
            UntrustedReason::UncPath
        } else if key.eq_ignore_ascii_case("core.worktree") {
            if worktree_matches_with(origin, value, expected_worktree, base, within) {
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
    /// The subcommand is not one of the few the wrapper supports (see `COMMANDS`). Nothing was
    /// started. The name is shown cut to 32 characters, control characters removed.
    #[error("git subcommand `{0}` is not supported by AgentDock")]
    UnsupportedSubcommand(String),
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
        "repository `{0}` has a shape AgentDock does not accept (network path, unexpected \
         location, alternates, legacy remotes/branches); refused without running git"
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

    /// [`Git::run`] with explicit output caps (tests use a small cap; the P7-1a listings a larger
    /// one). The preflight uses the default caps and `min(timeout, TIMEOUT_DEFAULT)`.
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

    /// Like [`Git::run`], but stdout beyond `keep` bytes is read and dropped instead of failing
    /// with [`GitError::OutputTooLarge`] (P7-1a: the per-file diff shows its first 512 KiB, the
    /// ignored count stops early). The returned flag is `true` when anything was dropped. git
    /// still runs to its end, bounded by `timeout`; at most `keep` bytes are held in memory.
    pub async fn run_truncated(
        &self,
        cwd: &ScopedPath,
        args: &[&str],
        timeout: Duration,
        keep: usize,
    ) -> Result<(GitOutput, bool), GitError> {
        let read_only = validate_args(args)?;
        let mut out = self
            .run_mode(
                cwd,
                args,
                read_only,
                timeout,
                keep,
                MAX_STDERR,
                StdoutMode::Truncate,
                &mut || {},
            )
            .await?;
        let dropped = out.stdout.len() > keep;
        out.stdout.truncate(keep);
        Ok((out, dropped))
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
        after_preflight: &mut (dyn FnMut() + Send),
    ) -> Result<GitOutput, GitError> {
        let read_only = validate_args(args)?;
        self.run_mode(
            cwd,
            args,
            read_only,
            timeout,
            max_stdout,
            max_stderr,
            StdoutMode::Keep,
            after_preflight,
        )
        .await
    }

    /// `true` when `remote.<remote>.mirror` is true in any scope (P7-2a: git refuses a refspec
    /// push to a mirror remote, `fatal: --mirror can't be combined with refspecs`). A fixed,
    /// read-only internal command after the same preflight: `config` stays outside the caller
    /// allowlist ([`COMMANDS`]). `remote` must be a plain remote name.
    pub async fn remote_is_mirror(&self, cwd: &ScopedPath, remote: &str) -> Result<bool, GitError> {
        let plain_name = !remote.is_empty()
            && remote.len() <= 128
            && remote.starts_with(|c: char| c.is_ascii_alphanumeric())
            && remote
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'));
        if !plain_name {
            return Err(GitError::BadArgument);
        }
        let key = format!("remote.{remote}.mirror");
        let out = self
            .run_mode(
                cwd,
                &["config", "--type=bool", "--get", &key],
                true,
                TIMEOUT_DEFAULT,
                MAX_STDOUT,
                MAX_STDERR,
                StdoutMode::Keep,
                &mut || {},
            )
            .await?;
        mirror_value(out)
    }

    /// `read_only` is what [`validate_args`] returned for `args` (callers validate first; the
    /// wrapper's own fixed reads skip the allowlist).
    #[allow(clippy::too_many_arguments)]
    async fn run_mode(
        &self,
        cwd: &ScopedPath,
        args: &[&str],
        read_only: bool,
        timeout: Duration,
        max_stdout: usize,
        max_stderr: usize,
        mode: StdoutMode,
        after_preflight: &mut (dyn FnMut() + Send),
    ) -> Result<GitOutput, GitError> {
        let budget = timeout.min(TIMEOUT_DEFAULT);
        let mut prepared = self.preflight(cwd.as_path(), budget).await?;
        // The preflight can take seconds (an agent can add module directories to stretch it), so
        // the watched files are compared again right before the process is started; a change
        // runs the preflight again (and the comparison again). What is left is the time between
        // the last comparison and the start of the process, which does not depend on the
        // repository. Three rounds at most, then the call is refused.
        let mut hook = Some(after_preflight);
        let mut rounds = 0;
        loop {
            if !read_only {
                if let Some(l) = &prepared.layout {
                    refuse_in_progress_state(l)?;
                }
            }
            if let Some(h) = hook.take() {
                h();
            }
            let changed = prepared
                .watch
                .iter()
                .any(|(path, state)| snapshot_one(path) != *state);
            if !changed {
                break;
            }
            rounds += 1;
            match self.preflight(cwd.as_path(), budget).await {
                Ok(p) if rounds < 3 => prepared = p,
                Ok(_) => return Err(GitError::ConfigChangedDuringRun(Vec::new())),
                Err(GitError::UntrustedRepoConfig(entries)) => {
                    return Err(GitError::ConfigChangedDuringRun(entries))
                }
                Err(_) => return Err(GitError::ConfigChangedDuringRun(Vec::new())),
            }
        }
        let captured = self
            .exec_mode(
                cwd.as_path(),
                args,
                timeout,
                max_stdout,
                max_stderr,
                mode,
                prepared.layout.as_ref(),
            )
            .await?;
        // Detection only (a pre-check cannot be made atomic with the command): if a repository
        // config or layout file changed (or appeared) while git ran, check the new content again.
        // Benign changes (git itself writing `branch.<n>.*`) pass. A program that ran in the
        // window can restore the file afterwards, so silence proves nothing (documented residual
        // risk, signed off by the owner).
        let changed = prepared
            .watch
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

    /// Resolves the repository layout in Rust (no git), lists the repository-level config of the
    /// repository and of every populated submodule / nested repository (gitlinks of the index,
    /// recursively) and refuses when one holds a key that is not allowed. Every git run
    /// here gets the explicit `GIT_DIR` / `GIT_WORK_TREE` of the directory it is about. `budget`
    /// is the time for the whole preflight.
    async fn preflight(&self, cwd: &Path, budget: Duration) -> Result<Prepared, GitError> {
        let mut deadline = Instant::now() + budget;
        let mut watch: Vec<(PathBuf, FileState)> = Vec::new();
        let mut top: Option<Layout> = None;
        let mut checked = 0usize;
        // git dirs already checked (a populated submodule is not checked again as a module dir)
        let mut checked_gitdirs: Vec<PathBuf> = Vec::new();
        // (directory, label for messages, depth)
        let mut stack: Vec<(PathBuf, Option<String>, usize)> = vec![(cwd.to_path_buf(), None, 0)];
        while let Some((dir, label, depth)) = stack.pop() {
            // Rust decides which repository this is, and refuses odd layouts, before any git
            // process is started for the directory.
            let layout = resolve_layout(&dir, 0)?;
            if let Some(l) = &layout {
                for f in layout_watch(l)? {
                    if !watch.iter().any(|(p, _)| *p == f) {
                        let state = snapshot_one(&f);
                        watch.push((f, state));
                    }
                }
            }
            if depth == 0 {
                top = layout.clone();
            }
            if let Some(l) = &layout {
                // the work tree of a populated submodule can hold untracked directories with a
                // `.git` of their own just as well
                scan_nested_git(&l.worktree)?;
            }
            let Some(l) = layout.as_ref() else {
                // Not inside any repository: there is no repository config to check, and
                // `exec_mode` points git at `<cwd>/.git` (which does not exist), so git does not
                // discover anything. A directory shaped like a git dir (`HEAD`, `commondir`,
                // `gitdir`) is refused: it is what an agent plants for a discovery attack.
                for name in ["HEAD", "commondir", "gitdir"] {
                    if exists_at_all(&dir.join(name)) {
                        return Err(GitError::UnsafeRepoLayout("git-dir-shaped directory"));
                    }
                }
                continue;
            };
            let mut hits: Vec<UntrustedConfig> = Vec::new();
            self.check_config(&dir, label.as_deref(), deadline, budget, &mut hits, Some(l))
                .await?;
            if !hits.is_empty() {
                // A hit ends the preflight: no further git (`ls-files`, submodule walk) runs in a
                // repository whose config is already refused.
                return Err(GitError::UntrustedRepoConfig(hits));
            }
            checked_gitdirs.push(l.gitdir.clone());
            // From the work tree root, so the index paths are root-relative (`..` never appears).
            let (populated, unpopulated) = self
                .populated_gitlinks(&l.worktree, l, deadline, budget)
                .await?;
            // A gitlink directory that is empty now may get a repository while git runs.
            for rel in unpopulated {
                let f = l.worktree.join(rel).join(".git");
                if !watch.iter().any(|(p, _)| *p == f) {
                    let state = snapshot_one(&f);
                    watch.push((f, state));
                }
            }
            for rel in populated {
                if depth + 1 > MAX_SUBMODULE_DEPTH || checked >= MAX_SUBMODULES {
                    return Err(GitError::SubmoduleLimit);
                }
                checked += 1;
                // Every repository of the walk gets its own share of time, so many submodules do
                // not run into the budget of a single one.
                deadline += PER_REPOSITORY_TIME.min(budget);
                let shown = match &label {
                    Some(parent) => format!("{parent}/{rel}"),
                    None => rel.clone(),
                };
                stack.push((l.worktree.join(&rel), Some(shown), depth + 1));
            }
        }
        // Last, so a populated submodule is reported under its own path first.
        if let Some(l) = &top {
            self.check_module_dirs(l, &checked_gitdirs, deadline, budget)
                .await?;
        }
        Ok(Prepared { watch, layout: top })
    }

    async fn check_config(
        &self,
        dir: &Path,
        label: Option<&str>,
        deadline: Instant,
        budget: Duration,
        hits: &mut Vec<UntrustedConfig>,
        layout: Option<&Layout>,
    ) -> Result<(), GitError> {
        let captured = self
            .exec_until(
                dir,
                &[
                    "config",
                    "--list",
                    // Includes are not followed (a repo-level `include.path` is refused anyway).
                    "--no-includes",
                    "--show-origin",
                    "--show-scope",
                    "-z",
                ],
                deadline,
                budget,
                StdoutMode::Keep,
                layout,
            )
            .await?;
        if captured.status != 0 {
            return Err(GitError::Failed {
                status: captured.status,
                stderr: sanitize_stderr(&self.redactor, &captured.stderr),
            });
        }
        let expected = layout.map(|l| l.worktree.clone());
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

    /// Checks the config of **every** module directory below `<common>/modules` (nested ones
    /// included), not only the ones of populated gitlinks: a leftover or planted module git dir
    /// is read by `git submodule update` and by a checkout that creates the gitlink directory.
    /// The `core.worktree` of such a directory may name any directory below the work tree.
    async fn check_module_dirs(
        &self,
        top: &Layout,
        already: &[PathBuf],
        deadline: Instant,
        budget: Duration,
    ) -> Result<(), GitError> {
        let mut found: Vec<PathBuf> = Vec::new();
        let mut pending: Vec<(PathBuf, usize)> =
            module_roots(top).into_iter().map(|r| (r, 0)).collect();
        while let Some((d, level)) = pending.pop() {
            for e in bounded_entries(&d)? {
                let p = e.path();
                if !p.is_dir() {
                    continue;
                }
                if exists_at_all(&p.join("config")) {
                    // a populated submodule was checked through its gitlink already
                    if !already.iter().any(|a| same_path(a, &p)) {
                        found.push(p.clone());
                    }
                    if found.len() > MAX_SUBMODULES {
                        return Err(GitError::SubmoduleLimit);
                    }
                    if level < 8 {
                        pending.push((p.join("modules"), level + 1));
                    }
                } else if level < 8 {
                    // a submodule name with slashes (`a/b`)
                    pending.push((p, level + 1));
                }
            }
        }
        for m in found {
            let l = Layout {
                worktree: top.worktree.clone(),
                gitdir: m.clone(),
                common: m.clone(),
            };
            // `-f`: a module directory without `HEAD`, `objects` or `refs` is not a repository for
            // git yet (so `config --list` would not read it), but it can become one before the
            // command runs; its config is checked as a file either way.
            let cfg = m.join("config").to_string_lossy().into_owned();
            let out = self
                .exec_until(
                    &m,
                    &[
                        "config",
                        "-f",
                        &cfg,
                        "--list",
                        "--no-includes",
                        "--show-origin",
                        "--show-scope",
                        "-z",
                    ],
                    deadline,
                    budget,
                    StdoutMode::Keep,
                    Some(&l),
                )
                .await?;
            if out.status != 0 {
                return Err(GitError::UnsafeRepoLayout("module directory"));
            }
            let label = module_roots(top)
                .iter()
                .find_map(|root| m.strip_prefix(root).ok())
                .map(|r| format!("modules/{}", r.to_string_lossy().replace('\\', "/")))
                .unwrap_or_else(|| "modules".to_string());
            let hits = untrusted_entries_with(
                &out.stdout,
                &self.redactor,
                Some(&label),
                Some(&top.worktree),
                &m,
                true,
            );
            if !hits.is_empty() {
                return Err(GitError::UntrustedRepoConfig(hits));
            }
        }
        Ok(())
    }

    /// Paths (relative to `dir`) of the gitlinks in the index: those whose directory holds a
    /// repository, and those that are still empty. A listing that fails refuses the call: git can
    /// run a submodule's filter with an index `ls-files` cannot list (a sparse directory entry
    /// that names a malformed tree).
    async fn populated_gitlinks(
        &self,
        dir: &Path,
        layout: &Layout,
        deadline: Instant,
        budget: Duration,
    ) -> Result<(Vec<String>, Vec<String>), GitError> {
        // `:/` = the whole repository; paths are printed relative to `dir`.
        let captured = self
            .exec_until(
                dir,
                &["ls-files", "--stage", "-z", "--", ":/"],
                deadline,
                budget,
                StdoutMode::Gitlinks,
                Some(layout),
            )
            .await?;
        if captured.status != 0 {
            return Err(GitError::Failed {
                status: captured.status,
                stderr: sanitize_stderr(&self.redactor, &captured.stderr),
            });
        }
        let mut populated = Vec::new();
        let mut unpopulated = Vec::new();
        for entry in captured.stdout.split(|b| *b == 0).filter(|e| !e.is_empty()) {
            // `<mode> <sha> <stage>\t<path>`
            let Some(tab) = entry.iter().position(|b| *b == b'\t') else {
                return Err(GitError::SubmoduleLimit);
            };
            let path = std::str::from_utf8(entry.get(tab + 1..).unwrap_or_default())
                .map_err(|_| GitError::SubmoduleLimit)?;
            // A gitlink path is relative and stays below the work tree: absolute, `..`, drive
            // and UNC spellings would make `dir.join(path)` leave it.
            if !gitlink_path_ok(path) {
                return Err(GitError::UnsafeRepoLayout("gitlink path"));
            }
            if exists_at_all(&dir.join(path).join(".git")) {
                populated.push(path.to_string());
            } else {
                unpopulated.push(path.to_string());
            }
        }
        Ok((populated, unpopulated))
    }

    /// [`Git::exec`] with a shared deadline.
    async fn exec_until(
        &self,
        cwd: &Path,
        args: &[&str],
        deadline: Instant,
        budget: Duration,
        mode: StdoutMode,
        layout: Option<&Layout>,
    ) -> Result<Captured, GitError> {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(GitError::Timeout(budget));
        }
        self.exec_mode(cwd, args, remaining, MAX_STDOUT, MAX_STDERR, mode, layout)
            .await
            .map_err(|e| match e {
                GitError::Timeout(_) => GitError::Timeout(budget),
                other => other,
            })
    }

    /// The only place that starts a git command: safe config, `--no-pager`, `-C`, the arguments,
    /// and the repository chosen by Rust: `GIT_DIR`, `GIT_COMMON_DIR`, `GIT_WORK_TREE` and
    /// `GIT_CEILING_DIRECTORIES` (the work tree's parent) when a layout was resolved; without a
    /// repository (`git init`) the ceiling is the cwd's parent, so only the cwd itself is looked
    /// at. The process cwd stays the caller's directory, so git computes the same prefix for
    /// relative pathspecs as with discovery.
    #[allow(clippy::too_many_arguments)]
    async fn exec_mode(
        &self,
        cwd: &Path,
        args: &[&str],
        timeout: Duration,
        max_stdout: usize,
        max_stderr: usize,
        mode: StdoutMode,
        layout: Option<&Layout>,
    ) -> Result<Captured, GitError> {
        let mut cmd = base_command(&self.exe);
        match layout {
            Some(l) => {
                cmd.env("GIT_DIR", &l.gitdir);
                cmd.env("GIT_COMMON_DIR", &l.common);
                cmd.env("GIT_WORK_TREE", &l.worktree);
                if let Some(parent) = l.worktree.parent() {
                    cmd.env("GIT_CEILING_DIRECTORIES", parent);
                }
            }
            None => {
                // Not in a repository (the preflight found no `.git` up the tree): point git at
                // `<cwd>/.git`, which does not exist, so it never discovers anything from the
                // directory (a planted `HEAD`/`commondir`/`objects` shape included).
                cmd.env("GIT_DIR", cwd.join(".git"));
                cmd.env("GIT_WORK_TREE", cwd);
                if let Some(parent) = cwd.parent() {
                    cmd.env("GIT_CEILING_DIRECTORIES", parent);
                }
            }
        }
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
/// Time added to the preflight budget for each populated submodule found.
const PER_REPOSITORY_TIME: Duration = Duration::from_secs(2);

/// A gitlink path from the index: relative, no `..` component, no `:` (drive letter, alternate
/// data stream), not UNC. Anything else would make `<work tree>/<path>` leave the work tree.
fn gitlink_path_ok(path: &str) -> bool {
    let unix = path.replace('\\', "/");
    !(path.is_empty()
        || is_abs_str(path)
        || is_unc_like(path)
        || unix.split('/').any(|c| c == ".." || c.contains(':')))
}

/// What to keep of stdout.
#[derive(Clone, Copy)]
enum StdoutMode {
    /// All of it, up to the cap.
    Keep,
    /// The gitlinks of `ls-files --stage -z` only (the index can be much larger than the cap;
    /// gitlinks are few).
    Gitlinks,
    /// The first `cap + 1` bytes; the rest is read and dropped (so git is never blocked on a
    /// full pipe). `cap + 1` lets [`Git::run_truncated`] tell "exactly `cap`" from "more".
    Truncate,
}

/// The flags one (sub)command accepts. Anything that starts with `-` before a `--` must be listed
/// here: `flags` as is, `values` as is followed by a value argument (which is never inspected),
/// `prefixes` as `--name=value` forms. Positional arguments (revisions, paths, refspecs) are not
/// restricted by this table, but by the `shape` of each command that writes (round 10).
struct Spec {
    flags: &'static [&'static str],
    values: &'static [&'static str],
    prefixes: &'static [&'static str],
    /// Reads repository state only (no object, ref, index or config is written), so it may run
    /// while a rebase, merge or sequencer operation is in progress.
    read_only: bool,
    /// The exact shape: called with the flags (in order, `--` included when present) and the
    /// positional arguments. A spec without a shape accepts any positionals (read-only commands
    /// only: a positional cannot turn them into a write).
    shape: ShapeFn,
}

/// `(flags, positionals, dashes)`: `dashes` is the number of positionals before a `--` (`None` when
/// there is no `--`).
type ShapeFn = fn(&[&str], &[&str], Option<usize>) -> bool;

fn any_shape(_flags: &[&str], _pos: &[&str], _dashes: Option<usize>) -> bool {
    true
}

const fn shaped(s: Spec, shape: ShapeFn) -> Spec {
    Spec { shape, ..s }
}

const fn spec(
    flags: &'static [&'static str],
    values: &'static [&'static str],
    prefixes: &'static [&'static str],
    read_only: bool,
) -> Spec {
    Spec {
        flags,
        values,
        prefixes,
        read_only,
        shape: any_shape,
    }
}

/// `symbolic-ref` writes HEAD when it gets a second positional (`symbolic-ref HEAD refs/heads/x`)
/// and any other first positional names a different symbolic ref: only the three read shapes
/// `--short HEAD`, `-q HEAD` and `-q --short HEAD` pass.
fn symbolic_ref_shape(flags: &[&str], pos: &[&str], _dashes: Option<usize>) -> bool {
    pos == ["HEAD"] && matches!(flags, ["--short"] | ["-q"] | ["-q", "--short"])
}

/// Every write shape below refuses a `--` unless it says otherwise: after `--` a word such as
/// `-d` is an operand, and the checks on flags and operand counts would be about the wrong thing.
fn no_dashes(dashes: Option<usize>) -> bool {
    dashes.is_none()
}

/// `branch [--no-track] <name> [<start>]`: creates a branch; never lists, renames or deletes.
fn branch_shape(_flags: &[&str], pos: &[&str], dashes: Option<usize>) -> bool {
    no_dashes(dashes) && (1..=2).contains(&pos.len())
}

/// `update-ref -d <ref> [<old>]` or `update-ref <ref> <new> [<old>]`. The ref is a full name
/// below `refs/` (not `HEAD`, which would move the current branch, and nothing that starts with
/// `-`).
fn update_ref_shape(flags: &[&str], pos: &[&str], dashes: Option<usize>) -> bool {
    let n = pos.len();
    let count_ok = if flags.contains(&"-d") {
        (1..=2).contains(&n)
    } else {
        (2..=3).contains(&n)
    };
    no_dashes(dashes)
        && count_ok
        && pos[0].starts_with("refs/")
        && pos.iter().all(|p| !p.starts_with('-'))
}

/// `update-index [--add] --cacheinfo <mode>,<object>,<path>` (the single-argument form).
fn update_index_shape(flags: &[&str], pos: &[&str], dashes: Option<usize>) -> bool {
    no_dashes(dashes) && flags.contains(&"--cacheinfo") && pos.len() == 1
}

/// `add -A` alone, or `add [--] <path>...`.
fn add_shape(flags: &[&str], pos: &[&str], dashes: Option<usize>) -> bool {
    if flags.contains(&"-A") {
        no_dashes(dashes) && pos.is_empty()
    } else {
        // the `--`, when there is one, comes first
        matches!(dashes, None | Some(0)) && !pos.is_empty()
    }
}

/// `reset -q` (the whole index) or `reset -q -- <path>...`; never a revision (`reset -q HEAD~1`
/// moves the branch, and `reset -q HEAD~1 --` is the same thing): with a `--` the flags are
/// exactly `-q --` and no operand comes before it.
fn reset_shape(flags: &[&str], pos: &[&str], dashes: Option<usize>) -> bool {
    (flags == ["-q"] && pos.is_empty() && dashes.is_none())
        || (flags == ["-q", "--"] && dashes == Some(0) && !pos.is_empty())
}

/// `commit -m <message>`: never without a message (no editor), never `--amend` and friends.
fn commit_shape(flags: &[&str], pos: &[&str], dashes: Option<usize>) -> bool {
    flags == ["-m"] && pos.is_empty() && no_dashes(dashes)
}

/// `push [--porcelain] <remote> <refspec>`: both given, no force (`+`) and no delete (`:ref`).
fn push_shape(_flags: &[&str], pos: &[&str], dashes: Option<usize>) -> bool {
    no_dashes(dashes) && pos.len() == 2 && !pos[1].starts_with('+') && !pos[1].starts_with(':')
}

/// `worktree add [-b <branch>] <path> [<commit-ish>]`.
fn worktree_add_shape(_flags: &[&str], pos: &[&str], dashes: Option<usize>) -> bool {
    no_dashes(dashes) && (1..=2).contains(&pos.len())
}

/// `log` runs only as P7-2b's push range read. All of these, always: a fixed format (`%G?` and
/// friends would run gpg), no signature display (`log.showSignature`), no external diff or
/// textconv program, merges diffed against their first parent, root commits diffed too (a user
/// `log.showRoot=false` would hide a sensitive file in a root commit of merged-in history).
const LOG_FLAGS: &[&str] = &[
    "--name-status",
    "-z",
    "-M",
    "--format=%H",
    "--no-ext-diff",
    "--no-textconv",
    "--no-show-signature",
    "--diff-merges=first-parent",
    "--no-color",
    "--root",
];

/// 40 (SHA-1) or 64 (SHA-256) lower-case hex characters.
fn full_hex_id(s: &str) -> bool {
    matches!(s.len(), 40 | 64) && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// `log <LOG_FLAGS> <sha>..<sha>`: every fixed flag and exactly one two-dot range of full ids.
fn log_shape(flags: &[&str], pos: &[&str], dashes: Option<usize>) -> bool {
    no_dashes(dashes)
        && LOG_FLAGS.iter().all(|f| flags.contains(f))
        && matches!(pos, [range] if range
            .split_once("..")
            .is_some_and(|(a, b)| full_hex_id(a) && full_hex_id(b)))
}

fn one_positional(_flags: &[&str], pos: &[&str], dashes: Option<usize>) -> bool {
    no_dashes(dashes) && pos.len() == 1
}

fn two_positionals(_flags: &[&str], pos: &[&str], dashes: Option<usize>) -> bool {
    no_dashes(dashes) && pos.len() == 2
}

struct Cmd {
    name: &'static str,
    /// For commands with verbs: the command alone (no verb, no flags) is allowed too.
    bare_ok: bool,
    spec: Spec,
    /// For commands with a second-level verb (`worktree add`): the first argument after the
    /// command must be one of these; `spec` is then unused.
    subs: &'static [(&'static str, Spec)],
}

/// The only subcommands the wrapper runs: what P5 to P7 use. Everything else is
/// [`GitError::UnsupportedSubcommand`]: the guarantees of this module cover these commands only.
/// Deliberately **absent**: `rebase`, `am`, `cherry-pick`, `revert`, `merge`, `bisect`, `submodule`,
/// `checkout`, `switch`, `restore`, `stash`, `fetch`, `pull`, `clone`, `init`, `config`, `gc`,
/// `lfs`, `filter-branch`, `worktree remove|prune|move`, `branch -D`, `mv`, `rm`, `clean`, `apply`,
/// aliases and external `git-<name>` programs.
const COMMANDS: &[Cmd] = &[
    Cmd {
        name: "rev-parse",
        bare_ok: false,
        spec: spec(
            &["--show-toplevel", "--verify", "--quiet", "--abbrev-ref"],
            &[],
            &[],
            true,
        ),
        subs: &[],
    },
    Cmd {
        name: "symbolic-ref",
        bare_ok: false,
        spec: shaped(spec(&["--short", "-q"], &[], &[], true), symbolic_ref_shape),
        subs: &[],
    },
    Cmd {
        name: "status",
        bare_ok: false,
        spec: spec(
            &["-z", "--branch"],
            &[],
            &["--porcelain=", "--untracked-files=", "--ignored="],
            true,
        ),
        subs: &[],
    },
    Cmd {
        name: "diff",
        bare_ok: false,
        spec: spec(
            &[
                "--name-status",
                "--numstat",
                "--name-only",
                "-z",
                "-M",
                "--cached",
                "--no-ext-diff",
                "--no-textconv",
                "--no-color",
                // P7-1a: fixed `a/` `b/` names on the `diff --git` line whatever
                // `diff.noprefix` / `diff.mnemonicPrefix` say (the section check reads it).
                "--src-prefix=a/",
                "--dst-prefix=b/",
            ],
            &[],
            &[],
            true,
        ),
        subs: &[],
    },
    Cmd {
        name: "show-ref",
        bare_ok: false,
        spec: spec(&["--verify", "--quiet"], &[], &[], true),
        subs: &[],
    },
    Cmd {
        name: "for-each-ref",
        bare_ok: false,
        spec: spec(&[], &[], &["--format="], true),
        subs: &[],
    },
    Cmd {
        name: "cat-file",
        bare_ok: false,
        spec: spec(&["-e"], &[], &[], true),
        subs: &[],
    },
    Cmd {
        name: "check-ref-format",
        bare_ok: false,
        spec: spec(&["--branch"], &[], &[], true),
        subs: &[],
    },
    Cmd {
        name: "ls-remote",
        bare_ok: false,
        spec: spec(&["--refs"], &[], &[], true),
        subs: &[],
    },
    Cmd {
        name: "log",
        bare_ok: false,
        spec: shaped(spec(LOG_FLAGS, &[], &[], true), log_shape),
        subs: &[],
    },
    Cmd {
        name: "branch",
        bare_ok: false,
        spec: shaped(spec(&["--no-track"], &[], &[], false), branch_shape),
        subs: &[],
    },
    Cmd {
        name: "update-ref",
        bare_ok: false,
        spec: shaped(spec(&["-d"], &[], &[], false), update_ref_shape),
        subs: &[],
    },
    Cmd {
        name: "update-index",
        bare_ok: false,
        spec: shaped(
            spec(&["--add", "--cacheinfo"], &[], &[], false),
            update_index_shape,
        ),
        subs: &[],
    },
    Cmd {
        name: "add",
        bare_ok: false,
        spec: shaped(spec(&["-A"], &[], &[], false), add_shape),
        subs: &[],
    },
    Cmd {
        name: "reset",
        bare_ok: false,
        spec: shaped(spec(&["-q"], &[], &[], false), reset_shape),
        subs: &[],
    },
    Cmd {
        name: "commit",
        bare_ok: false,
        spec: shaped(spec(&[], &["-m"], &[], false), commit_shape),
        subs: &[],
    },
    Cmd {
        name: "push",
        bare_ok: false,
        // P7-2a: `push.followTags` / `push.recurseSubmodules` (global or repo config) would push
        // refs beyond the refspec; the two `no` forms switch them off. No other value is allowed.
        spec: shaped(
            spec(
                &["--porcelain", "--no-follow-tags", "--recurse-submodules=no"],
                &[],
                &[],
                false,
            ),
            push_shape,
        ),
        subs: &[],
    },
    Cmd {
        name: "worktree",
        bare_ok: false,
        spec: spec(&[], &[], &[], false),
        subs: &[
            (
                "add",
                shaped(spec(&[], &["-b"], &[], false), worktree_add_shape),
            ),
            ("list", spec(&["--porcelain", "-z"], &[], &[], true)),
        ],
    },
    Cmd {
        name: "remote",
        bare_ok: true,
        spec: spec(&[], &[], &[], true),
        subs: &[
            (
                "get-url",
                shaped(spec(&["--push", "--all"], &[], &[], true), one_positional),
            ),
            (
                "set-url",
                shaped(spec(&[], &[], &[], false), two_positionals),
            ),
        ],
    },
];

fn shown_name(s: &str) -> String {
    s.chars()
        .filter(|c| !c.is_control())
        .take(32)
        .collect::<String>()
}

/// `git config --type=bool --get`: exit 0 = the value, 1 = the key is not set. Anything else (128
/// for a value git cannot read as a bool) is an error, never "not a mirror".
fn mirror_value(out: GitOutput) -> Result<bool, GitError> {
    match out.status {
        0 => Ok(String::from_utf8_lossy(&out.stdout).trim() == "true"),
        1 => Ok(false),
        status => Err(GitError::Failed {
            status,
            stderr: out.stderr,
        }),
    }
}

/// Checks NUL bytes, the global options (only [`SAFE_GLOBAL_FLAGS`]), the subcommand (only
/// [`COMMANDS`]) and its flags. Returns whether the command is read-only.
fn validate_args(args: &[&str]) -> Result<bool, GitError> {
    if args.iter().any(|a| a.contains('\0')) {
        return Err(GitError::BadArgument);
    }
    let mut i = 0;
    while i < args.len() && args[i].starts_with('-') {
        if !SAFE_GLOBAL_FLAGS.contains(&args[i]) {
            return Err(GitError::BadArgument);
        }
        i += 1;
    }
    let Some(name) = args.get(i) else {
        return Err(GitError::UnsupportedSubcommand(String::new()));
    };
    let Some(cmd) = COMMANDS.iter().find(|c| c.name == *name) else {
        return Err(GitError::UnsupportedSubcommand(shown_name(name)));
    };
    let mut rest = &args[i + 1..];
    if cmd.bare_ok && rest.is_empty() {
        return Ok(cmd.spec.read_only);
    }
    let spec = if cmd.subs.is_empty() {
        &cmd.spec
    } else {
        let sub = rest.first().copied().unwrap_or("");
        let Some((_, s)) = cmd.subs.iter().find(|(n, _)| *n == sub) else {
            return Err(GitError::UnsupportedSubcommand(format!(
                "{name} {}",
                shown_name(sub)
            )));
        };
        rest = &rest[1..];
        s
    };
    let mut j = 0;
    let mut after_dashes = false;
    let mut flags: Vec<&str> = Vec::new();
    let mut pos: Vec<&str> = Vec::new();
    let mut dashes: Option<usize> = None;
    while j < rest.len() {
        let a = rest[j];
        j += 1;
        if after_dashes || !a.starts_with('-') || a == "-" {
            pos.push(a);
            continue;
        }
        if a == "--" {
            after_dashes = true;
            dashes = Some(pos.len());
            flags.push(a);
        } else if spec.flags.contains(&a) || spec.prefixes.iter().any(|p| a.starts_with(p)) {
            flags.push(a);
        } else if spec.values.contains(&a) {
            if j >= rest.len() {
                return Err(GitError::BadArgument); // a value flag without its value
            }
            flags.push(a);
            j += 1; // its value is never read as an option
        } else {
            return Err(GitError::BadArgument);
        }
    }
    if !(spec.shape)(&flags, &pos, dashes) {
        return Err(GitError::BadArgument);
    }
    Ok(spec.read_only)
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
    // Second layer for git-lfs (a hook or a `git-lfs` started some other way must not download).
    cmd.env("GIT_LFS_SKIP_SMUDGE", OsString::from("1"));
    // History as `push` sends it: pack-objects ignores `refs/replace/*`, so a replacement must not
    // hide a commit from `log`; grafts are read from a path below the executable (a file), which
    // never exists.
    cmd.env("GIT_NO_REPLACE_OBJECTS", OsString::from("1"));
    cmd.env("GIT_GRAFT_FILE", exe.join("grafts"));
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
                StdoutMode::Truncate => read_truncated(stdout, max_stdout).await,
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

/// Whether an entry of `ls-files --stage -z` is a gitlink, by the type bits of its mode as git
/// itself decides (`S_ISGITLINK`): the index holds 32 bits of mode the agent can write, git acts
/// on `160644` as on `160000`, and `ls-files` prints them as they are. `None`: no octal mode.
fn is_gitlink_entry(entry: &[u8]) -> Option<bool> {
    let mode = entry.split(|b| *b == b' ').next()?;
    let mode = u32::from_str_radix(std::str::from_utf8(mode).ok()?, 8).ok()?;
    Some(mode & 0o170000 == 0o160000)
}

/// Reads `ls-files --stage -z` output and keeps only the gitlinks (at most `max` bytes kept; a
/// single entry longer than 64 KiB, or one that cannot be parsed, is an error).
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
            return if carry.is_empty() {
                Ok(kept)
            } else {
                Err(GitError::UnsafeRepoLayout("index entry"))
            };
        }
        carry.extend_from_slice(chunk.get(..n).unwrap_or_default());
        while let Some(pos) = carry.iter().position(|b| *b == 0) {
            let entry: Vec<u8> = carry.drain(..=pos).collect();
            if is_gitlink_entry(&entry).ok_or(GitError::UnsafeRepoLayout("index entry"))? {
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

/// Keeps the first `cap + 1` bytes and drains the rest to EOF.
async fn read_truncated<R: AsyncRead + Unpin>(
    mut reader: R,
    cap: usize,
) -> Result<Vec<u8>, GitError> {
    let keep = cap.saturating_add(1);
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
        let room = keep.saturating_sub(buf.len()).min(n);
        buf.extend_from_slice(chunk.get(..room).unwrap_or_default());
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
            "diff.submodule=short",
            "core.commitGraph=false",
            "pack.useBitmaps=false",
            "push.useBitmaps=false",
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
    async fn gitlink_reader_keeps_only_gitlinks_whatever_their_other_mode_bits() {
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
        let entry = |mode: &str| format!("{mode} {:040} 0\tsub\0", 1).into_bytes();
        for gitlink in ["160000", "160644", "160777", "167777", "37777760000"] {
            let e = entry(gitlink);
            assert_eq!(read_gitlinks(&e[..], 4096).await.unwrap(), e, "{gitlink}");
        }
        for other in [
            "100644", "100755", "120000", "120644", "040000", "000000", "060000",
        ] {
            let e = entry(other);
            assert!(
                read_gitlinks(&e[..], 4096).await.unwrap().is_empty(),
                "{other}"
            );
        }
        // An entry that cannot be parsed is an error, never "not a gitlink".
        for bad in [
            entry(""),
            entry("16000x"),
            entry("160008"),
            entry("-160000"),
            entry("777777777777"),
            b"160000\0".to_vec(),
            b"\0".to_vec(),
            b"100644 0 0\ta\x00160000 0 0\tsub".to_vec(),
        ] {
            let r = read_gitlinks(&bad[..], 4096).await;
            let shown = bad.escape_ascii();
            assert!(
                matches!(r, Err(GitError::UnsafeRepoLayout("index entry"))),
                "{shown}: {r:?}"
            );
        }
    }

    #[test]
    fn global_flags_are_allow_listed() {
        for ok in [
            vec!["status"],
            vec!["--no-optional-locks", "status"],
            vec!["--no-pager", "--literal-pathspecs", "diff"],
            vec!["commit", "-m", "-c"], // after the subcommand: the subcommand's own value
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
            "branch.main.remote\n.",
            "remote.origin.mirror\nfalse",
            "core.sharedRepository\ngroup",
            "core.sharedRepository\numask",
            "core.sharedRepository\nfalse",
            "lfs.https://example.com/a.git/info/lfs.access\nbasic",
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
            ("branch.main.remote\n..", UntrustedReason::UnsafeUrl),
            ("core.sharedRepository\nworld", UntrustedReason::UnsafeValue),
            ("core.sharedRepository\nall", UntrustedReason::UnsafeValue),
            (
                "core.sharedRepository\neverybody",
                UntrustedReason::UnsafeValue,
            ),
            ("core.sharedRepository\n0666", UntrustedReason::UnsafeValue),
            ("core.sharedRepository\n2", UntrustedReason::UnsafeValue),
            (
                "lfs.https://example.com/a.git/info/lfs.access\nnegotiate",
                UntrustedReason::UnsafeValue,
            ),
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
            assert!(
                shown.contains("***") || shown.contains("<masked>"),
                "{shown}"
            );
        }
        // without userinfo nothing changes
        assert_eq!(display_key("remote.origin.url", &r), "remote.origin.url");
        // a URL subsection is masked as a whole, and so is an odd remote name
        assert_eq!(
            display_key("http.https://host/.extraHeader", &r),
            "http.<masked>.extraHeader"
        );
        assert_eq!(
            display_key("remote.we ird$name.url", &r),
            "remote.<masked>.url"
        );
        assert_eq!(display_key("remote.origin.url", &r), "remote.origin.url");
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
            "HTTPS://example.com/x",
            "SSH://host/x",
            "Git://host/x",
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

    fn layout_err<T: std::fmt::Debug>(r: Result<T, GitError>) -> &'static str {
        match r {
            Err(GitError::UnsafeRepoLayout(what)) => what,
            other => panic!("expected UnsafeRepoLayout, got {other:?}"),
        }
    }

    fn write(path: &Path, content: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    }

    /// `<t>/main` (regular repo) with a linked worktree `<t>/wt` and a submodule `<t>/main/sub`.
    fn fixture() -> (tempfile::TempDir, PathBuf, PathBuf, PathBuf) {
        let t = tempfile::Builder::new().prefix("lay").tempdir().unwrap();
        // canonical form: a CI temp dir can be an 8.3 short name (`RUNNER~1`), which the code
        // under test resolves to the long one
        let base = canon(t.path()).unwrap();
        let main = base.join("main");
        let wt = base.join("wt");
        let sub = main.join("sub");
        let common = main.join(".git");
        std::fs::create_dir_all(common.join("objects").join("info")).unwrap();
        // linked worktree
        let id = common.join("worktrees").join("wt1");
        std::fs::create_dir_all(&id).unwrap();
        write(&id.join("commondir"), "../..\n");
        write(
            &id.join("gitdir"),
            &format!("{}\n", wt.join(".git").display()),
        );
        write(&wt.join(".git"), &format!("gitdir: {}\n", id.display()));
        // submodule
        let mods = common.join("modules").join("sub");
        std::fs::create_dir_all(&mods).unwrap();
        write(&sub.join(".git"), "gitdir: ../.git/modules/sub\n");
        (t, main, wt, sub)
    }

    #[test]
    fn accepted_layouts_are_resolved_to_explicit_directories() {
        let (_t, main, wt, sub) = fixture();
        let l = resolve_layout(&main, 0).unwrap().unwrap();
        assert!(same_path(&l.gitdir, &main.join(".git")) && same_path(&l.common, &l.gitdir));
        assert!(same_path(&l.worktree, &main));
        // a subdirectory resolves to the same repository
        std::fs::create_dir_all(main.join("d").join("e")).unwrap();
        let l2 = resolve_layout(&main.join("d").join("e"), 0)
            .unwrap()
            .unwrap();
        assert!(same_path(&l2.worktree, &main));

        let lw = resolve_layout(&wt, 0).unwrap().unwrap();
        assert!(same_path(&lw.common, &main.join(".git")), "{lw:?}");
        assert!(same_path(
            &lw.gitdir,
            &main.join(".git").join("worktrees").join("wt1")
        ));
        assert!(same_path(&lw.worktree, &wt));

        let ls = resolve_layout(&sub, 0).unwrap().unwrap();
        assert!(same_path(
            &ls.gitdir,
            &main.join(".git").join("modules").join("sub")
        ));
        assert!(same_path(&ls.worktree, &sub));

        // no repository at all
        let none = tempfile::Builder::new().prefix("none").tempdir().unwrap();
        assert!(resolve_layout(none.path(), 0).unwrap().is_none());

        if cfg!(windows) {
            // the gitfile spelled in another case and with forward slashes
            let id = main.join(".git").join("worktrees").join("wt1");
            let spelled = id.to_string_lossy().to_uppercase().replace('\\', "/");
            write(&wt.join(".git"), &format!("gitdir: {spelled}\n"));
            assert!(resolve_layout(&wt, 0).unwrap().is_some());
        }
    }

    #[test]
    fn other_gitfile_shapes_are_refused() {
        let (t, main, wt, sub) = fixture();
        let id = main.join(".git").join("worktrees").join("wt1");

        // wrong back link
        write(
            &id.join("gitdir"),
            &format!("{}\n", t.path().join("x").join(".git").display()),
        );
        assert_eq!(layout_err(resolve_layout(&wt, 0)), "gitdir link");
        write(
            &id.join("gitdir"),
            &format!("{}\n", wt.join(".git").display()),
        );
        assert!(resolve_layout(&wt, 0).is_ok());
        // commondir pointing elsewhere / UNC
        write(&id.join("commondir"), "../../..\n");
        assert_eq!(layout_err(resolve_layout(&wt, 0)), "commondir");
        for unc in [
            "\\\\host\\share\\.git",
            "//host/share/.git",
            "/\\h/x",
            "\\/h/x",
        ] {
            write(&id.join("commondir"), unc);
            assert_eq!(layout_err(resolve_layout(&wt, 0)), "commondir", "{unc}");
        }
        write(&id.join("commondir"), "../..\n");
        for unc in [
            "\\\\host\\share\\x",
            "//host/share/x",
            "/\\h/x",
            "\\\\.\\pipe\\x",
        ] {
            write(&id.join("gitdir"), unc);
            assert_eq!(layout_err(resolve_layout(&wt, 0)), "gitdir link", "{unc}");
        }
        write(
            &id.join("gitdir"),
            &format!("{}\n", wt.join(".git").display()),
        );

        // a gitdir anywhere else, even with `.git` in its path (round 6 accepted that), a
        // `--separate-git-dir` style directory, UNC spellings, a missing prefix
        let elsewhere = t.path().join("evil").join(".git").join("x");
        std::fs::create_dir_all(&elsewhere).unwrap();
        let sep = t.path().join("separate");
        std::fs::create_dir_all(&sep).unwrap();
        let gf = wt.join(".git");
        for value in [
            elsewhere.display().to_string(),
            sep.display().to_string(),
            "/definitely/not/here".to_string(),
            "\\\\host\\share\\x".to_string(),
            "//host/share/x".to_string(),
            "/\\host/x".to_string(),
            "\\/host/x".to_string(),
            "\\\\?\\UNC\\host\\share\\x".to_string(),
            "\\\\.\\pipe\\x".to_string(),
        ] {
            write(&gf, &format!("gitdir: {value}\n"));
            assert_eq!(layout_err(resolve_layout(&wt, 0)), ".git file", "{value}");
        }
        write(&gf, "no prefix\n");
        assert_eq!(layout_err(resolve_layout(&wt, 0)), ".git file");

        // a submodule gitfile that names a modules dir of no enclosing repository
        let other = t
            .path()
            .join("other")
            .join(".git")
            .join("modules")
            .join("x");
        std::fs::create_dir_all(&other).unwrap();
        write(&sub.join(".git"), &format!("gitdir: {}\n", other.display()));
        assert_eq!(layout_err(resolve_layout(&sub, 0)), ".git file");
    }

    #[test]
    fn repo_level_layout_refusals() {
        let (_t, main, _wt, sub) = fixture();
        let git = main.join(".git");
        let info = git.join("objects").join("info");
        // any alternates / http-alternates, also in a submodule, whatever they contain
        for name in ["alternates", "http-alternates"] {
            for content in ["../pack\n", "", "\\\\host\\share\\objects\n"] {
                write(&info.join(name), content);
                assert_eq!(
                    layout_err(resolve_layout(&main, 0)),
                    "objects/info/alternates",
                    "{name}"
                );
                std::fs::remove_file(info.join(name)).unwrap();
            }
        }
        let sub_info = git.join("modules").join("sub").join("objects").join("info");
        write(&sub_info.join("alternates"), "/elsewhere\n");
        assert_eq!(
            layout_err(resolve_layout(&sub, 0)),
            "objects/info/alternates"
        );
        std::fs::remove_file(sub_info.join("alternates")).unwrap();
        assert!(resolve_layout(&sub, 0).is_ok());

        // legacy remotes / branches: an empty directory is fine, any entry is not
        std::fs::create_dir_all(git.join("remotes")).unwrap();
        assert!(resolve_layout(&main, 0).is_ok());
        write(&git.join("remotes").join("origin"), "URL: rvhelper::x\n");
        assert_eq!(layout_err(resolve_layout(&main, 0)), "remotes");
        std::fs::remove_file(git.join("remotes").join("origin")).unwrap();
        write(&git.join("branches").join("b"), "rvhelper::x\n");
        assert_eq!(layout_err(resolve_layout(&main, 0)), "branches");
        std::fs::remove_file(git.join("branches").join("b")).unwrap();

        // a regular repository has no commondir
        write(&git.join("commondir"), ".\n");
        assert_eq!(layout_err(resolve_layout(&main, 0)), "commondir");
        std::fs::remove_file(git.join("commondir")).unwrap();
        assert!(resolve_layout(&main, 0).is_ok());
    }

    /// The process-tree kill, on a real `git daemon` (a child process listens; on Windows
    /// `cmd\git.exe` starts `mingw64\bin\git.exe`, which starts `git-daemon`). `daemon` is not a
    /// supported subcommand, so this goes below the allowlist (`base_command` + `spawn_capped`).
    #[tokio::test]
    async fn timeout_kills_the_whole_process_tree() {
        let dirs: Vec<PathBuf> =
            std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()).collect();
        let exe = resolve_exe(None, &dirs).expect("git on PATH");
        let tmp = tempfile::tempdir().unwrap();
        let port = {
            let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            l.local_addr().unwrap().port()
        };
        let addr = std::net::SocketAddr::from(([127, 0, 0, 1], port));
        // Proves the daemon really was listening during the call (the final check is not vacuous).
        let poller = tokio::task::spawn_blocking(move || {
            let end = Instant::now() + Duration::from_secs(20);
            while Instant::now() < end {
                if std::net::TcpStream::connect_timeout(&addr, Duration::from_millis(200)).is_ok() {
                    return true;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            false
        });
        let mut cmd = base_command(&exe);
        cmd.arg("daemon")
            .arg("--listen=127.0.0.1")
            .arg(format!("--port={port}"))
            .arg("--reuseaddr")
            .arg(format!(
                "--base-path={}",
                tmp.path().to_string_lossy().replace('\\', "/")
            ))
            .arg("--export-all")
            .current_dir(tmp.path());
        let started = Instant::now();
        let r = spawn_capped(
            cmd,
            Duration::from_secs(8),
            MAX_STDOUT,
            MAX_STDERR,
            StdoutMode::Keep,
        )
        .await;
        assert!(matches!(r, Err(GitError::Timeout(_))), "{:?}", r.is_ok());
        assert!(started.elapsed() < Duration::from_secs(60));
        assert!(poller.await.unwrap(), "git daemon never started listening");
        tokio::time::sleep(Duration::from_millis(1500)).await;
        assert!(
            std::net::TcpStream::connect_timeout(&addr, Duration::from_secs(1)).is_err(),
            "git daemon is still listening on {port}: process tree was not killed"
        );
    }

    #[test]
    fn helper_form_follows_gits_own_rule() {
        assert!(url_is_remote("https://host/a::b"));
        assert!(url_is_remote("ssh://[::1]/x"));
        assert!(url_is_remote("git@[::1]:path"));
        assert!(!url_is_remote("ext::sh -c x"));
        assert!(!url_is_remote("foo::bar"));
        assert!(!url_is_remote("::x"));
    }

    /// Round 10: a positional argument must never turn a read into a write, so every command
    /// has an exact shape. `symbolic-ref` with two positionals writes HEAD.
    #[test]
    fn positional_shapes_never_turn_a_read_into_a_write() {
        for ok in [
            vec!["symbolic-ref", "--short", "HEAD"],
            vec!["symbolic-ref", "-q", "HEAD"],
            vec!["symbolic-ref", "-q", "--short", "HEAD"],
            vec!["remote"],
            vec!["remote", "get-url", "origin"],
            vec![
                "remote",
                "set-url",
                "origin",
                "https://example.invalid/x.git",
            ],
            vec!["branch", "b"],
            vec!["branch", "--no-track", "b", "abc"],
            vec!["update-ref", "refs/heads/b", "abc"],
            vec!["update-ref", "-d", "refs/heads/b"],
            vec!["update-ref", "-d", "refs/heads/b", "abc"],
            vec!["update-index", "--cacheinfo", "100644,abc,a.txt"],
            vec!["add", "a.txt"],
            vec!["add", "--", "a.txt"],
            vec!["commit", "-m", "x"],
            vec!["reset", "-q"],
            vec!["reset", "-q", "--", "a.txt"],
            vec!["push", "origin", "b"],
            vec!["worktree", "add", "../wt"],
        ] {
            assert!(validate_args(&ok).is_ok(), "{ok:?}");
        }
        for bad in [
            // symbolic-ref: two positionals write HEAD, another name is another symbolic ref
            vec!["symbolic-ref", "HEAD", "refs/heads/x"],
            vec!["symbolic-ref", "--short", "HEAD", "refs/heads/x"],
            vec!["symbolic-ref", "-q", "HEAD", "refs/heads/x"],
            vec!["symbolic-ref", "refs/remotes/origin/HEAD", "refs/heads/x"],
            vec!["symbolic-ref", "--short", "refs/remotes/origin/HEAD"],
            vec!["symbolic-ref", "HEAD"],
            vec!["symbolic-ref", "--short"],
            vec!["symbolic-ref", "-q", "--", "HEAD"],
            vec!["symbolic-ref", "--short", "-q", "HEAD"],
            vec!["symbolic-ref", "--quiet", "HEAD"],
            vec!["symbolic-ref"],
            // remote: a verb needs its exact operands
            vec!["remote", "get-url"],
            vec!["remote", "get-url", "a", "b"],
            vec!["remote", "set-url", "origin"],
            vec!["remote", "set-url", "origin", "u", "v"],
            // branch without a name lists, with a dash-name it is an option in disguise
            vec!["branch"],
            vec!["branch", "--no-track"],
            vec!["branch", "--", "-D"],
            vec!["branch", "a", "b", "c"],
            // the other writers
            vec!["update-ref", "refs/heads/b"],
            vec!["update-ref", "-d"],
            vec!["update-index", "--add"],
            vec!["update-index", "--cacheinfo"],
            vec!["add"],
            vec!["add", "-A", "a.txt"],
            vec!["reset", "-q", "HEAD~1"],
            vec!["reset", "-q", "HEAD~1", "--"],
            vec!["reset", "-q", "a.txt", "--", "b.txt"],
            vec!["reset", "--", "-q"],
            vec!["reset", "-q", "--"],
            // `--` makes the next word an operand: none of these shapes is the one checked
            vec!["update-ref", "--", "-d", "refs/heads/main"],
            vec!["update-ref", "-d", "--", "refs/heads/main"],
            vec!["update-ref", "HEAD", "abc"],
            vec!["update-ref", "-d", "HEAD"],
            vec!["update-ref", "heads/b", "abc"],
            vec!["add", "a.txt", "--", "b.txt"],
            vec!["add", "-A", "--"],
            vec!["branch", "a", "--", "b"],
            vec!["push", "origin", "--", "b"],
            vec!["commit", "-m", "x", "--", "f"],
            vec!["remote", "get-url", "--", "origin"],
            vec!["worktree", "add", "--", "../wt"],
            vec!["update-index", "--cacheinfo", "--", "x"],
            vec!["reset", "-q", "a.txt"],
            vec!["reset", "-q", "--"],
            vec!["reset"],
            vec!["commit"],
            vec!["commit", "-m"],
            vec!["commit", "-m", "x", "extra"],
            vec!["push"],
            vec!["push", "origin"],
            vec!["push", "origin", "+main"],
            vec!["push", "origin", ":main"],
            vec!["worktree", "add"],
            vec!["worktree", "add", "a", "b", "c"],
        ] {
            assert!(
                matches!(validate_args(&bad), Err(GitError::BadArgument)),
                "{bad:?}: {:?}",
                validate_args(&bad)
            );
        }
    }

    #[test]
    fn only_the_supported_subcommands_and_flags_pass() {
        for ok in [
            vec![
                "status",
                "--porcelain=v2",
                "-z",
                "--branch",
                "--untracked-files=all",
            ],
            vec![
                "status",
                "--porcelain=v2",
                "-z",
                "--ignored=traditional",
                "--untracked-files=no",
            ],
            vec!["--no-optional-locks", "status", "--porcelain=v2", "-z"],
            vec!["diff", "--name-status", "-z", "-M", "HEAD"],
            vec!["diff", "--numstat", "-z", "-M", "HEAD"],
            vec!["diff", "--cached", "--name-only", "-z"],
            vec![
                "diff",
                "-M",
                "--no-ext-diff",
                "--no-textconv",
                "--no-color",
                "HEAD",
                "--",
                ":(literal)-x",
            ],
            vec![
                "diff",
                "--src-prefix=a/",
                "--dst-prefix=b/",
                "HEAD",
                "--",
                ":(literal)x",
                ":(exclude,literal)x/",
            ],
            vec!["rev-parse", "--verify", "--quiet", "HEAD^{commit}"],
            vec!["rev-parse", "--show-toplevel"],
            vec!["rev-parse", "--abbrev-ref", "b@{u}"],
            vec!["symbolic-ref", "--short", "HEAD"],
            vec!["symbolic-ref", "-q", "HEAD"],
            vec!["for-each-ref", "--format=%(refname)", "refs/heads"],
            vec!["worktree", "add", "-b", "agentdock/task-x", "../wt"],
            vec!["worktree", "add", "../wt", "branch"],
            vec!["worktree", "list", "--porcelain", "-z"],
            vec!["branch", "--no-track", "b", "abc"],
            vec!["update-ref", "-d", "refs/heads/b", "abc"],
            vec!["update-index", "--add", "--cacheinfo", "100644,abc,aux.txt"],
            vec!["add", "-A"],
            vec!["reset", "-q"],
            vec!["commit", "-m", "--not-an-option"],
            vec!["push", "--porcelain", "origin", "abc:refs/heads/b"],
            vec![
                "push",
                "--porcelain",
                "--no-follow-tags",
                "--recurse-submodules=no",
                "origin",
                "abc:refs/heads/b",
            ],
            vec!["ls-remote", "--refs", "origin", "refs/heads/b"],
            vec!["remote"],
            vec!["remote", "get-url", "origin"],
            vec!["cat-file", "-e", "abc^{commit}"],
            vec!["check-ref-format", "--branch", "x"],
            vec!["show-ref", "--verify", "--quiet", "refs/heads/b"],
        ] {
            assert!(validate_args(&ok).is_ok(), "{ok:?}");
        }
        for name in [
            "rebase",
            "am",
            "cherry-pick",
            "revert",
            "submodule",
            "bisect",
            "merge",
            "checkout",
            "switch",
            "restore",
            "stash",
            "fetch",
            "pull",
            "clone",
            "init",
            "config",
            "gc",
            "lfs",
            "clean",
            "rm",
            "mv",
            "apply",
            "filter-branch",
            "show",
            "ls-files",
            "REBASE",
            "",
        ] {
            assert!(
                matches!(
                    validate_args(&[name, "--continue"]),
                    Err(GitError::UnsupportedSubcommand(_))
                ),
                "{name}"
            );
        }
        for bad in [
            vec!["worktree", "remove", "x"],
            vec!["worktree", "prune"],
            vec!["worktree"],
            vec!["remote", "add", "x", "y"],
            vec!["remote", "-v"],
            vec!["rebase", "--continue"],
            vec!["submodule", "update", "--init"],
        ] {
            assert!(
                matches!(validate_args(&bad), Err(GitError::UnsupportedSubcommand(_))),
                "{bad:?}"
            );
        }
        for bad in [
            // P7-2b: `log` runs only as the fixed range read (`log_runs_only_the_fixed_range_read`)
            vec!["log", "--continue"],
            vec!["log", "-p"],
            vec!["diff", "--ext-diff"],
            vec!["diff", "--output=x"],
            vec!["diff", "--no-index"],
            vec!["diff", "--no-renames"],
            vec!["diff", "--src-prefix=x/"],
            vec!["diff", "--dst-prefix=../"],
            vec!["push", "--force"],
            vec!["push", "-f"],
            vec!["push", "--receive-pack=x"],
            vec!["push", "--exec=x"],
            vec!["push", "--force-with-lease"],
            vec!["push", "--follow-tags", "origin", "abc:refs/heads/b"],
            vec!["push", "--tags", "origin", "abc:refs/heads/b"],
            vec![
                "push",
                "--recurse-submodules=on-demand",
                "origin",
                "a:refs/heads/b",
            ],
            vec![
                "push",
                "--recurse-submodules",
                "no",
                "origin",
                "a:refs/heads/b",
            ],
            vec!["commit", "--amend"],
            vec!["commit", "-F", "x"],
            vec!["commit", "-C", "HEAD"],
            vec!["commit", "--no-gpg-sign", "-m", "x"],
            vec!["commit", "--allow-empty", "-m", "x"],
            vec!["commit", "-q", "-m", "x"],
            vec!["branch", "-D", "b"],
            vec!["branch", "--delete", "b"],
            vec!["branch", "--show-current"],
            vec!["status", "--porcelain"],
            vec!["status", "--ignore-submodules"],
            vec!["status", "--recurse-submodules"],
            vec!["status", "-uall"],
            vec!["reset", "--hard"],
            vec!["reset", "--quiet"],
            vec!["add", "--chmod=+x"],
            vec!["add", "--all"],
            vec!["worktree", "add", "--lock", "x"],
            vec!["worktree", "add", "--detach", "x"],
            vec!["for-each-ref", "--shell"],
            vec!["for-each-ref", "--sort=x"],
            vec!["cat-file", "--filters", "x"],
            vec!["cat-file", "--textconv", "x"],
            vec!["cat-file", "-p", "x"],
            vec!["ls-remote", "--upload-pack=x", "origin"],
            vec!["ls-remote", "--exec=x"],
            vec!["rev-parse", "--git-dir"],
            vec!["rev-parse", "--is-inside-work-tree"],
            vec!["rev-parse", "-q", "HEAD"],
            vec!["show-ref", "-q", "x"],
            vec!["symbolic-ref", "-d", "HEAD"],
        ] {
            assert!(
                matches!(validate_args(&bad), Err(GitError::BadArgument)),
                "{bad:?}"
            );
        }
        // read-only commands may run while a sequencer operation is in progress
        assert!(validate_args(&["status", "--porcelain=v2"]).unwrap());
        assert!(validate_args(&["worktree", "list"]).unwrap());
        assert!(validate_args(&["remote"]).unwrap());
        assert!(validate_args(&["symbolic-ref", "--short", "HEAD"]).unwrap());
        assert!(!validate_args(&["commit", "-m", "x"]).unwrap());
        assert!(!validate_args(&["worktree", "add", "x"]).unwrap());
        // the shown name is cut and has no control characters
        let Err(GitError::UnsupportedSubcommand(n)) =
            validate_args(&["x\u{1b}[31m".repeat(40).as_str()])
        else {
            panic!()
        };
        assert!(n.chars().count() <= 32 && !n.contains('\u{1b}'));
    }

    /// `log` runs only as the P7-2b range read: every fixed flag (no other format, signatures
    /// never shown) and exactly one `<sha>..<sha>`.
    #[test]
    fn log_runs_only_the_fixed_range_read() {
        let (a, b) = ("a".repeat(40), "b".repeat(64));
        let range = format!("{a}..{b}");
        let full = |extra: &[&str], pos: &[&str]| -> Vec<String> {
            let mut v = vec!["log".to_owned()];
            v.extend(LOG_FLAGS.iter().map(|s| (*s).to_owned()));
            v.extend(extra.iter().map(|s| (*s).to_owned()));
            v.extend(pos.iter().map(|s| (*s).to_owned()));
            v
        };
        let run = |v: &[String]| validate_args(&v.iter().map(String::as_str).collect::<Vec<_>>());
        assert!(run(&full(&[], &[&range])).unwrap(), "read-only");
        // Dropping any one of the fixed flags is refused (`LOG_FLAGS` is the whole list).
        let missing: Vec<Vec<String>> = LOG_FLAGS
            .iter()
            .map(|dropped| {
                let mut v = full(&[], &[&range]);
                v.retain(|s| s != dropped);
                v
            })
            .collect();
        assert!(LOG_FLAGS.contains(&"--root") && missing.len() == LOG_FLAGS.len());
        let bad = [
            full(&["--format=%G?"], &[&range]),
            full(&["--show-signature"], &[&range]),
            full(&[], &[]),
            full(&[], &[&range, &range]),
            full(&[], &["HEAD..main"]),
            full(&[], &[&format!("{a}...{b}")]),
            full(&[], &[&a]),
            full(&["--"], &[&range]),
        ];
        for v in bad.into_iter().chain(missing) {
            assert!(matches!(run(&v), Err(GitError::BadArgument)), "{v:?}");
        }
        assert!(validate_args(&["remote", "get-url", "--push", "--all", "origin"]).unwrap());
    }

    /// Every call pins these variables; dropping one (for example `GIT_NO_LAZY_FETCH`, which keeps
    /// a partial clone from fetching on demand) fails here.
    #[test]
    fn every_command_gets_the_pinned_environment() {
        let cmd = base_command(Path::new("git"));
        let envs: std::collections::HashMap<_, _> = cmd
            .as_std()
            .get_envs()
            .map(|(k, v)| (k.to_os_string(), v.map(|v| v.to_os_string())))
            .collect();
        for (k, v) in [
            ("GIT_NO_LAZY_FETCH", "1"),
            ("GIT_LFS_SKIP_SMUDGE", "1"),
            ("GIT_TERMINAL_PROMPT", "0"),
            ("GCM_INTERACTIVE", "never"),
            ("GIT_EDITOR", "false"),
            ("GIT_SEQUENCE_EDITOR", "false"),
            ("GIT_NO_REPLACE_OBJECTS", "1"),
        ] {
            assert_eq!(
                envs.get(std::ffi::OsStr::new(k)),
                Some(&Some(std::ffi::OsString::from(v))),
                "{k}"
            );
        }
        assert_eq!(
            envs.get(std::ffi::OsStr::new("GIT_GRAFT_FILE")),
            Some(&Some(Path::new("git").join("grafts").into_os_string()))
        );
    }

    /// The nested `.git` scan has a bound (directories); beyond it the scan stops quietly (a huge
    /// `node_modules` is not a reason to refuse) and a `.git` there is not looked at. A planted
    /// one inside the bound is refused.
    #[test]
    fn the_nested_git_scan_stops_quietly_at_its_bound() {
        let t = tempfile::Builder::new().prefix("scan").tempdir().unwrap();
        let top = t.path();
        std::fs::create_dir(top.join(".git")).unwrap();
        let bad = |d: &Path| {
            std::fs::create_dir_all(d).unwrap();
            std::fs::write(d.join(".git"), "gitdir: //host/share/x\n").unwrap();
        };
        // 20 plain directories at depth 1 and the planted one at depth 2: the walk is breadth-first,
        // so every depth-1 directory is visited before it, whatever order `read_dir` returns
        for i in 0..20 {
            std::fs::create_dir(top.join(format!("d{i:02}"))).unwrap();
        }
        bad(&top.join("d07").join("deep"));
        // bound of 10 directories: the top and 9 of the 20 depth-1 directories are visited, the
        // depth-2 one is not
        assert!(scan_nested_git_bounded(top, 10, Duration::from_secs(60)).is_ok());
        // bound large enough: refused
        assert!(matches!(
            scan_nested_git_bounded(top, 100, Duration::from_secs(60)),
            Err(GitError::UnsafeRepoLayout(_))
        ));
        // the time bound stops the scan as well
        assert!(scan_nested_git_bounded(top, 100, Duration::ZERO).is_ok());
        assert_eq!(
            (SCAN_MAX_DIRS, SCAN_MAX_TIME),
            (3000, Duration::from_millis(250))
        );
    }

    #[test]
    fn git_lfs_is_switched_off_for_every_command() {
        let pairs = safe_config(Path::new("/x/hooks"));
        for want in [
            "filter.lfs.process=",
            "filter.lfs.smudge=",
            "filter.lfs.clean=",
            "filter.lfs.required=false",
        ] {
            assert!(pairs.iter().any(|p| p == want), "{want}");
        }
    }

    #[test]
    fn lexical_components_handle_prefixes_and_dots() {
        assert_eq!(comps("a/b/../c"), comps("a\\c"));
        assert_eq!(comps("//?/C:/x/y"), comps("C:\\x\\y"));
        assert_eq!(comps("./a//b/"), vec!["a".to_string(), "b".to_string()]);
        assert!(is_abs_str("C:\\x") && is_abs_str("/x") && !is_abs_str("x/y"));
    }

    /// Every variable the code allows, as `key: type` (subsection written `<n>`).
    fn type_label(v: V) -> String {
        match v {
            V::Bool => "Bool".into(),
            V::Int => "Int".into(),
            V::Name => "Name".into(),
            V::Ref => "Ref".into(),
            V::Text => "Text".into(),
            V::Color => "Color".into(),
            V::Char => "Char".into(),
            V::Url => "Url".into(),
            V::Enum(words) => format!("enum {words:?}"),
            V::Any(vs) => format!(
                "any of [{}]",
                vs.iter()
                    .map(|v| type_label(*v))
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        }
    }

    /// `(key, type)` of every allowed repository variable, in the form of the task document.
    fn allowed_lines() -> Vec<(String, String)> {
        let mut out = Vec::new();
        for (section, sub, vars) in ALLOWED_REPO_KEYS {
            for (var, ty) in *vars {
                let key = match sub {
                    Sub::None => format!("{section}.{var}"),
                    Sub::Some => format!("{section}.<n>.{var}"),
                    Sub::Any => format!("{section}.[<n>.]{var}"),
                };
                out.push((key, type_label(*ty)));
            }
        }
        out
    }

    fn flag_list(s: &Spec) -> String {
        let mut parts: Vec<String> = Vec::new();
        parts.extend(s.flags.iter().map(|f| format!("`{f}`")));
        parts.extend(s.values.iter().map(|f| format!("`{f} <value>`")));
        parts.extend(s.prefixes.iter().map(|f| format!("`{f}<value>`")));
        if parts.is_empty() {
            parts.push("(no flags)".into());
        }
        format!(
            "{}; {}",
            parts.join(", "),
            if s.read_only { "read-only" } else { "writes" }
        )
    }

    /// The subcommand lines of the task document, generated from `COMMANDS`.
    fn command_lines() -> Vec<String> {
        let mut out = Vec::new();
        for c in COMMANDS {
            if c.subs.is_empty() || c.bare_ok {
                let shown = if c.bare_ok {
                    format!("{} (no verb)", c.name)
                } else {
                    c.name.to_string()
                };
                let spec = &c.spec;
                out.push(format!("- subcommand `{shown}`: {}", flag_list(spec)));
            }
            for (n, sp) in c.subs {
                out.push(format!("- subcommand `{} {n}`: {}", c.name, flag_list(sp)));
            }
        }
        out
    }

    /// Prints the lists for section 4 of the task document:
    /// `cargo test -p agentdock-integrations --lib print_allowed_keys -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn print_allowed_keys_for_the_task_doc() {
        for (key, ty) in allowed_lines() {
            println!("- `{key}`: {ty}");
        }
        for l in command_lines() {
            println!("{l}");
        }
    }

    fn task_doc() -> String {
        std::fs::read_to_string(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("..")
                .join("..")
                .join("docs")
                .join("tasks")
                .join("P5-1-git-cli-wrapper.md"),
        )
        .unwrap()
    }

    /// Both directions, with the types: a variable (or a type) changed in the code but not in the
    /// document fails, and so does a variable in the document that the code does not have.
    #[test]
    fn the_task_doc_and_the_allowlist_agree_both_ways() {
        const TYPES: [&str; 10] = [
            "Bool", "Int", "enum", "any of", "Name", "Ref", "Text", "Color", "Char", "Url",
        ];
        let doc = task_doc();
        let mut in_doc: Vec<(String, String)> = Vec::new();
        for line in doc.lines() {
            let Some(rest) = line.strip_prefix("- `") else {
                continue;
            };
            let Some((key, label)) = rest.split_once("`: ") else {
                continue;
            };
            if key.contains('.') && !key.contains(' ') && TYPES.iter().any(|t| label.starts_with(t))
            {
                in_doc.push((key.to_string(), label.trim().to_string()));
            }
        }
        let mut in_code = allowed_lines();
        in_doc.sort();
        in_code.sort();
        let only_code: Vec<_> = in_code.iter().filter(|e| !in_doc.contains(e)).collect();
        let only_doc: Vec<_> = in_doc.iter().filter(|e| !in_code.contains(e)).collect();
        assert!(
            only_code.is_empty() && only_doc.is_empty(),
            "only in code: {only_code:?}; only in the document: {only_doc:?}"
        );
        assert!(!in_code.is_empty());
    }

    #[test]
    fn the_task_doc_and_the_subcommand_allowlist_agree_both_ways() {
        let doc = task_doc();
        let in_doc: Vec<&str> = doc
            .lines()
            .filter(|l| l.starts_with("- subcommand `"))
            .map(str::trim_end)
            .collect();
        let in_code = command_lines();
        let only_code: Vec<_> = in_code
            .iter()
            .filter(|l| !in_doc.contains(&l.as_str()))
            .collect();
        let only_doc: Vec<_> = in_doc
            .iter()
            .filter(|l| !in_code.contains(&l.to_string()))
            .collect();
        assert!(
            only_code.is_empty() && only_doc.is_empty(),
            "only in code: {only_code:?}; only in the document: {only_doc:?}"
        );
        assert!(!in_code.is_empty());
    }

    #[test]
    fn mirror_value_trusts_only_exit_0_and_1() {
        let out = |status: i32, stdout: &str| GitOutput {
            status,
            stdout: stdout.as_bytes().to_vec(),
            stderr: "fatal: bad boolean config value".into(),
        };
        assert!(mirror_value(out(0, "true\n")).unwrap());
        assert!(!mirror_value(out(0, "false\n")).unwrap());
        assert!(!mirror_value(out(1, "")).unwrap());
        for status in [128, 2, -1] {
            assert!(
                matches!(mirror_value(out(status, "true\n")), Err(GitError::Failed { status: s, .. }) if s == status),
                "{status}"
            );
        }
    }

    #[test]
    fn gitlink_paths_must_stay_below_the_work_tree() {
        for ok in ["sub", "a/b", "modules/vpc", "a b/c"] {
            assert!(gitlink_path_ok(ok), "{ok}");
        }
        for bad in [
            "",
            "/abs",
            "\\abs",
            "C:/x",
            "C:x",
            "../x",
            "a/../x",
            "a\\..\\x",
            "//host/share",
            "\\\\host\\share",
            "a/b:stream",
        ] {
            assert!(!gitlink_path_ok(bad), "{bad}");
        }
    }
}
