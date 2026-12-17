//! Per-command rules (P4-2 section 5 step 4). Anything incomplete errs toward the stricter
//! class; an option a wrapper or shell does not know makes the command `unclassified`, because
//! the command it would run cannot be located. Programs whose options decide a severe class
//! (git, gh, delete, copy / move, sed, find) are parsed against positive option lists
//! ([`Spec`], [`parse_ps`]); anything outside a list is `unclassified` (round 3). Round 4:
//! every program is a positive list ([`program_rule`]); a program, subcommand or option that
//! is not listed is `unclassified`.

use base64::Engine as _;

use super::tokenize::Dialect;
use super::{analyze_text, join, Ctx, Out, PolicyClass, MAX_UNWRAP_DEPTH};
use crate::path_scope::PathIntent;
use PolicyClass::*;

type Rule = (PolicyClass, &'static str);

fn max(a: Rule, b: Rule) -> Rule {
    if b.0 > a.0 {
        b
    } else {
        a
    }
}

/// Classifies one argument vector (already split; never re-tokenized) and records its reason.
pub(super) fn classify_argv(argv: &[String], ctx: &mut Ctx, out: &mut Out) -> PolicyClass {
    if ctx.depth > MAX_UNWRAP_DEPTH {
        out.raise(ctx, Unclassified, "unwrap depth over 4");
        return Unclassified;
    }
    let (paths_before, dirs_before) = (out.paths.len(), out.dir_checks.len());
    let (mut class, mut why) = strip_and_classify(argv, ctx, out);
    // Round 7: a shell command never gets `workspace_edit` (or any class below
    // `destructive_command`) once it writes, moves, links, creates or deletes a path.
    let writes = out.paths[paths_before.min(out.paths.len())..]
        .iter()
        .any(|(_, intent)| matches!(intent, PathIntent::Write | PathIntent::Delete))
        || out.dir_checks.len() > dirs_before;
    if writes && class < DestructiveCommand {
        class = Unclassified;
        why = "shell command writes files";
    }
    out.raise(ctx, class, why);
    class
}

/// `argv[0]` without directories, `.exe`/`.cmd`/`.bat`/`.com`, lower case.
pub(super) fn program_name(arg: &str) -> String {
    let base = arg.rsplit(['/', '\\']).next().unwrap_or(arg);
    let lower = base.to_lowercase();
    for ext in [".exe", ".cmd", ".bat", ".com"] {
        if let Some(stem) = lower.strip_suffix(ext) {
            return stem.to_owned();
        }
    }
    lower
}

/// Options of a wrapper: `value` take a separate value (or an attached one, `-uroot`), `flags`
/// take none. `--name=value` is one argument.
struct Opts<'a> {
    value: &'a [&'a str],
    flags: &'a [&'a str],
}

/// How many arguments the option `a` takes up (1 or 2), or `None` when it is unknown.
fn opt_width(a: &str, opts: &Opts) -> Option<usize> {
    let key = a.split('=').next().unwrap_or(a);
    if opts.value.contains(&a) {
        Some(2)
    } else if opts.flags.contains(&a)
        || (a.contains('=') && (opts.value.contains(&key) || opts.flags.contains(&key)))
        || (!a.starts_with("--")
            && a.len() > 2
            && a.get(..2).is_some_and(|p| opts.value.contains(&p)))
    {
        Some(1)
    } else {
        None
    }
}

/// Number of leading option arguments, or `Err` for an unknown option.
fn skip_opts(args: &[String], opts: &Opts) -> Result<usize, ()> {
    let mut k = 0;
    while let Some(a) = args.get(k) {
        if a == "--" {
            return Ok(k + 1);
        }
        if !a.starts_with('-') || a == "-" {
            break;
        }
        k += opt_width(a, opts).ok_or(())?;
    }
    Ok(k.min(args.len()))
}

const SUDO: Opts = Opts {
    value: &[
        "-u",
        "-g",
        "-p",
        "-C",
        "-h",
        "-r",
        "-t",
        "-T",
        "-U",
        "--user",
        "--group",
        "--prompt",
        "--close-from",
        "--host",
        // `-D` / `--chdir` move the working directory without the paths following it: not
        // listed (round 4).
        "--role",
        "--type",
        "--command-timeout",
        "--other-user",
    ],
    flags: &[
        "-E",
        "-H",
        "-n",
        "-S",
        "-k",
        "-b",
        "-P",
        "-A",
        "-B",
        "-N",
        "--preserve-env",
        "--set-home",
        "--non-interactive",
        "--stdin",
        "--reset-timestamp",
        "--background",
        "--preserve-groups",
        "--askpass",
        "--bell",
        "--no-update",
    ],
};
const DOAS: Opts = Opts {
    value: &["-u"],
    flags: &["-n", "-s", "-L"],
};
const ENV: Opts = Opts {
    value: &["-u", "--unset"],
    flags: &[
        "-i",
        "--ignore-environment",
        "-0",
        "--null",
        "-v",
        "--debug",
        "-",
    ],
};
// `-o FILE` / `--output FILE` write a file that is not checked: not listed (round 4).
const TIME: Opts = Opts {
    value: &["-f", "--format"],
    flags: &[
        "-p",
        "-v",
        "--verbose",
        "-a",
        "--append",
        "-q",
        "--quiet",
        "--portability",
    ],
};
const COMMAND: Opts = Opts {
    value: &[],
    flags: &["-p"],
};
const EXEC: Opts = Opts {
    value: &["-a"],
    flags: &["-c", "-l"],
};
const NOHUP: Opts = Opts {
    value: &[],
    flags: &[],
};
const SETSID: Opts = Opts {
    value: &[],
    flags: &["-c", "-f", "-w", "--ctty", "--fork", "--wait"],
};
const STDBUF: Opts = Opts {
    value: &["-i", "-o", "-e", "--input", "--output", "--error"],
    flags: &[],
};
const TIMEOUT: Opts = Opts {
    value: &["-s", "--signal", "-k", "--kill-after"],
    flags: &["--foreground", "--preserve-status", "-v", "--verbose"],
};
/// Round 10: the option values (`-s`, `--signal`, `-k`, `--kill-after`, separate or attached)
/// and the duration of `timeout` are identifiers.
fn timeout_typed(opts: &[String], duration: Option<&String>) -> bool {
    let mut k = 0;
    while let Some(a) = opts.get(k) {
        k += 1;
        let value = if TIMEOUT.value.contains(&a.as_str()) {
            k += 1;
            opts.get(k - 1).map(String::as_str)
        } else if let Some((_, v)) = a.split_once('=') {
            Some(v)
        } else if a.starts_with("-s") || a.starts_with("-k") {
            Some(&a[2..])
        } else {
            None
        };
        if value.is_some_and(|v| !is_ident(v)) {
            return false;
        }
    }
    duration.is_some_and(|d| is_ident(d))
}

/// The command after `-c` / `-S` style options, joined with the arguments after it.
fn text_after(attached: Option<&str>, rest: &[String]) -> Option<String> {
    let mut parts: Vec<&str> = Vec::new();
    if let Some(a) = attached.filter(|a| !a.is_empty()) {
        parts.push(a);
    }
    parts.extend(rest.iter().map(String::as_str));
    if parts.is_empty() {
        None
    } else {
        Some(parts.join(" "))
    }
}

fn unwrap_text(
    text: &str,
    ctx: &Ctx,
    dialects: &[Dialect],
    out: &mut Out,
    why: &'static str,
) -> Rule {
    if text.trim().is_empty() {
        return (Unclassified, "empty command");
    }
    let class = analyze_text(text, &ctx.child(), dialects, out);
    (class, why)
}

/// `NAME=value` with a valid shell variable name.
fn is_assignment(word: &str) -> bool {
    word.split_once('=').is_some_and(|(name, _)| {
        name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
            && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
    })
}

/// Environment variables a command may be given (`NAME=value cmd`, `env`, `export`).
/// Each changes only logging, colors, a mode string or the locale; none picks a program, loads
/// code or moves where configuration is read (round 4: every other assignment is `unclassified`).
///
/// * `RUST_LOG`, `RUST_BACKTRACE`, `RUST_LIB_BACKTRACE`: Rust logging and backtraces.
/// * `CARGO_TERM_COLOR`, `FORCE_COLOR`, `NO_COLOR`: output colors.
/// * `CI`: non-interactive mode of test runners.
/// * `NODE_ENV`: a mode string read by JavaScript code (it loads nothing by itself).
/// * `PYTHONUNBUFFERED`, `PYTHONDONTWRITEBYTECODE`: output buffering, no `.pyc` files.
/// * `TZ`, `LANG`, `LC_ALL`: time zone and locale.
///
/// Round 10: each value has a type; `TZ`, `LANG` and `LC_ALL` are identifiers (no `/`, `\` or
/// `:`, which would name a zone or locale file).
const ALLOWED_ENV: &[(&str, Val)] = &[
    ("RUST_LOG", Val::Ident),
    ("RUST_BACKTRACE", Val::Enum(&["0", "1", "full"])),
    ("RUST_LIB_BACKTRACE", Val::Enum(&["0", "1", "full"])),
    ("CARGO_TERM_COLOR", Val::Enum(COLOR_WHEN)),
    ("FORCE_COLOR", Val::Ident),
    ("NO_COLOR", Val::Ident),
    ("CI", Val::Ident),
    ("NODE_ENV", Val::Ident),
    ("PYTHONUNBUFFERED", Val::Ident),
    ("PYTHONDONTWRITEBYTECODE", Val::Ident),
    ("TZ", Val::Ident),
    ("LANG", Val::Ident),
    ("LC_ALL", Val::Ident),
];

/// Case-insensitive (Windows environment names are).
fn allowed_env(name: &str) -> bool {
    ALLOWED_ENV
        .iter()
        .any(|(a, _)| a.eq_ignore_ascii_case(name))
}

/// The class an environment assignment adds: `None` for an allowed variable, `unclassified`
/// for any other (it may change what the command runs or loads).
fn assignment_rule(word: &str) -> Option<Rule> {
    if !is_assignment(word) {
        return None;
    }
    let (name, value) = word.split_once('=').unwrap_or_default();
    match ALLOWED_ENV
        .iter()
        .find(|(a, _)| a.eq_ignore_ascii_case(name))
    {
        Some((_, ty)) if ty.accepts(value) => None,
        Some(_) => Some((Unclassified, "environment variable value outside its type")),
        None => Some((Unclassified, "environment variable not in the allowed list")),
    }
}

/// Wrappers whose options or command syntax are not modelled: what they run is not recovered.
const OPAQUE_WRAPPERS: &[&str] = &[
    "watch",
    "ionice",
    "flock",
    "taskset",
    "script",
    "ssh",
    "chroot",
    "nsenter",
    "unshare",
    "runuser",
    "chrt",
    "prlimit",
    "sg",
    "gsudo",
    "strace",
    "ltrace",
    "parallel",
    "dotenv",
    "env-cmd",
    "concurrently",
    "nodemon",
    "op",
    "doppler",
    "aws-vault",
    "firejail",
    "bwrap",
    "systemd-run",
    "pkexec",
    "psexec",
    "schtasks",
    "at",
    "batch",
    "crontab",
    "sshpass",
    "expect",
    "tmux",
    "screen",
    "entr",
    "cross-env-shell",
    "open",
    "xdg-open",
    "explorer",
    "invoke-item",
    "ii",
    "unbuffer",
    "faketime",
    "proxychains",
    "proxychains4",
    "torsocks",
    "valgrind",
    "gdb",
    "lldb",
    "hyperfine",
    "chronic",
    "caffeinate",
    "fakeroot",
    "sudoedit",
];

/// `winpty` options (Git Bash on Windows).
const WINPTY: Opts = Opts {
    value: &[],
    flags: &["--mouse", "-Xallow-non-tty", "-Xplain", "-Xcolor"],
};

const PACKAGE_RUNNER: Rule = (
    Unclassified,
    "package runner runs a program that is not visible",
);

/// Round 5 (1): `argv[0]` with a directory separator or a drive letter.
fn names_path(word: &str) -> bool {
    let b = word.as_bytes();
    word.contains(['/', '\\']) || (b.len() >= 2 && b[1] == b':' && b[0].is_ascii_alphabetic())
}

/// Round 5 (8): a batch file (`x.bat`, `x.cmd`), which Windows runs through cmd.
fn is_batch(word: &str) -> bool {
    let lower = word.to_ascii_lowercase();
    lower.ends_with(".bat") || lower.ends_with(".cmd")
}

/// Round 9 (audit): a wrapper outside the audited forms (`NAME=value`, `env NAME=value`,
/// `time`, `timeout [options] DURATION`) keeps the classes from `config_write` up of the
/// command it runs (so `sudo git push --force` is still `force_push`), but a lower class
/// becomes `unclassified`: what the wrapper itself reads or runs is not audited.
fn strip_and_classify(argv: &[String], ctx: &mut Ctx, out: &mut Out) -> Rule {
    let mut floor: Rule = (ReadOnly, "no command");
    let mut gate: Option<&'static str> = None;
    let rule = max(strip_inner(argv, ctx, out, &mut floor, &mut gate), floor);
    match gate {
        Some(why) if rule.0 < ConfigWrite => (Unclassified, why),
        _ => rule,
    }
}

const UNAUDITED_WRAPPER: &str = "wrapper or option outside the audited forms";

fn strip_inner(
    argv: &[String],
    ctx: &mut Ctx,
    out: &mut Out,
    floor: &mut Rule,
    gate: &mut Option<&'static str>,
) -> Rule {
    let mut i = 0;
    let cmd = ctx.dialect == Dialect::Cmd;
    loop {
        let Some(first) = argv.get(i) else {
            return (ReadOnly, "no command");
        };
        let rest = &argv[i + 1..];
        let skip = |opts: &Opts, what: &'static str| -> Result<usize, Rule> {
            skip_opts(rest, opts)
                .map(|k| i + 1 + k)
                .map_err(|()| (Unclassified, what))
        };
        // `NAME=value cmd`: the assignment applies to `cmd` only, which is what runs. (cmd has
        // no such syntax; there `=` separates arguments.)
        if !cmd && is_assignment(first) {
            if let Some(rule) = assignment_rule(first) {
                *floor = max(*floor, rule);
            }
            i += 1;
            continue;
        }
        // Round 5 (1): a program named by a path (`./x`, `/usr/bin/x`, `C:\x\git.exe`) is
        // whatever file is there, not the program this reader models.
        if names_path(first) {
            return (Unclassified, "program named by a path");
        }
        // Round 5 (8): `.bat` and `.cmd` files run through cmd, which is not modelled.
        if is_batch(first) {
            return (Unclassified, "batch file runs through cmd");
        }
        // Round 6 (B5): Windows may find `first` in the working directory first.
        out.program_check(ctx, first);
        // B3 (round 4): `rd/s/q`, `cmd/c`, `del.` are split differently by cmd.
        if cmd && cmd_glued(first) {
            return (Unclassified, "cmd command word not split as cmd splits it");
        }
        // cmd: `@` only hides the echo of the command.
        let name = if cmd {
            program_name(first.trim_start_matches('@'))
        } else {
            program_name(first)
        };
        // Round 9 (audit): every wrapper below except `env`, `time` and `timeout` is outside
        // the audited forms.
        let gate_before = *gate;
        if !matches!(name.as_str(), "env" | "time" | "timeout") {
            *gate = Some(UNAUDITED_WRAPPER);
        }
        let next = match name.as_str() {
            "call" if cmd => Ok(i + 1),
            "if" | "for" if cmd => return (Unclassified, "cmd if or for"),
            "if" | "then" | "else" | "elif" | "do" | "while" | "until" | "!" | "fi" | "done"
            | "esac" | "try" | "finally" | "coproc" | "builtin" => Ok(i + 1),
            "for" | "select" | "case" | "function" | "in" => {
                return (Unclassified, "shell keyword")
            }
            "sudo" => match skip(&SUDO, "unknown sudo option") {
                Ok(n) if n >= argv.len() => return (Unclassified, "sudo without a command"),
                other => other,
            },
            "doas" => skip(&DOAS, "unknown doas option"),
            "env" => match env_wrapper(rest, floor, gate) {
                EnvResult::Next(k) => Ok(i + 1 + k),
                EnvResult::Done(rule) => return rule,
            },
            "nice" => {
                let mut k = 0;
                while let Some(a) = rest.get(k) {
                    if a == "-n" || a == "--adjustment" {
                        k += 2;
                    } else if a.starts_with("--adjustment=")
                        || (a.len() > 1
                            && a.starts_with('-')
                            && a[1..].trim_start_matches('n').parse::<i32>().is_ok())
                    {
                        k += 1;
                    } else if a.starts_with('-') && a != "-" {
                        return (Unclassified, "unknown nice option");
                    } else {
                        break;
                    }
                }
                Ok(i + 1 + k.min(rest.len()))
            }
            // Round 9 (audit): `time` without options only.
            "time" => match skip(&TIME, "unknown time option") {
                Ok(n) if n > i + 1 => {
                    *gate = Some(UNAUDITED_WRAPPER);
                    Ok(n)
                }
                other => other,
            },
            // Round 9 (audit): `command -v` searches `PATH` directories (outside the workspace).
            "command" => {
                if rest.first().is_some_and(|a| a == "-v" || a == "-V") {
                    return (Unclassified, "command lookup reads PATH directories");
                }
                skip(&COMMAND, "unknown command option")
            }
            "exec" => skip(&EXEC, "unknown exec option"),
            "winpty" => skip(&WINPTY, "unknown winpty option"),
            "nohup" => skip(&NOHUP, "unknown nohup option"),
            "setsid" => skip(&SETSID, "unknown setsid option"),
            "stdbuf" => skip(&STDBUF, "unknown stdbuf option"),
            "timeout" => match skip(&TIMEOUT, "unknown timeout option") {
                // The duration comes first. Round 10: the signal, the kill delay and the
                // duration are identifiers.
                Ok(n) if timeout_typed(&argv[i + 1..n], argv.get(n)) => Ok((n + 1).min(argv.len())),
                Ok(_) => return (Unclassified, "timeout value outside its type"),
                err => err,
            },
            // Round 8 (N1): the arguments come from standard input at run time.
            "xargs" => return (Unclassified, "xargs adds arguments read at run time"),
            // Round 5 (2): package runners pick, download or build the program they run from
            // a registry, a lock file or a project configuration: not visible here.
            "npx" | "pnpx" | "bunx" | "uvx" | "uv" | "pipx" | "poetry" | "pdm" | "hatch"
            | "rye" | "cross-env" | "cross-env-shell" => return PACKAGE_RUNNER,
            "npm" if rest.first().is_some_and(|a| a == "exec" || a == "x") => {
                return PACKAGE_RUNNER
            }
            "pnpm" | "yarn" if rest.first().is_some_and(|a| a == "dlx" || a == "exec") => {
                return PACKAGE_RUNNER
            }
            "bun" if rest.first().is_some_and(|a| a == "x" || a == "exec") => {
                return PACKAGE_RUNNER
            }
            "busybox" | "toybox" => {
                if rest.first().is_some_and(|a| a.starts_with('-')) {
                    return (Unclassified, "busybox option");
                }
                Ok(i + 1)
            }
            n if OPAQUE_WRAPPERS.contains(&n) => {
                return (Unclassified, "wrapper whose command is not recovered")
            }
            _ => {
                // The program itself, not a wrapper: the gate set above does not apply.
                *gate = gate_before;
                break;
            }
        };
        match next {
            Ok(n) => i = n,
            Err(rule) => return rule,
        }
    }
    let argv = &argv[i..];
    let name = if cmd {
        program_name(argv[0].trim_start_matches('@'))
    } else {
        program_name(&argv[0])
    };
    program_rule(&name, argv, ctx, out)
}

enum EnvResult {
    Next(usize),
    Done(Rule),
}

/// `env [options] [NAME=VALUE]... command`. Round 5: `-S` (env's own string splitting) and
/// `-C` / `--chdir` (another working directory) are `unclassified`. Round 9 (audit): any
/// option (`-i` and `-u` change where the program is looked up) is outside the audited form.
fn env_wrapper(rest: &[String], floor: &mut Rule, gate: &mut Option<&'static str>) -> EnvResult {
    let mut k = 0;
    while let Some(a) = rest.get(k) {
        if a.starts_with("-S") || a.starts_with("--split-string") {
            return EnvResult::Done((Unclassified, "env -S splits a string its own way"));
        }
        if a == "-C" || a.starts_with("--chdir") || (a.starts_with("-C") && a.len() > 2) {
            return EnvResult::Done((Unclassified, "env changes the working directory"));
        }
        if a == "--" {
            *gate = Some(UNAUDITED_WRAPPER);
            k += 1;
            break;
        }
        if a.starts_with('-') {
            *gate = Some(UNAUDITED_WRAPPER);
            match opt_width(a, &ENV) {
                Some(w) => k += w,
                None => return EnvResult::Done((Unclassified, "unknown env option")),
            }
            continue;
        }
        if a.contains('=') {
            if let Some(rule) = assignment_rule(a) {
                *floor = max(*floor, rule);
            }
            k += 1;
            continue;
        }
        break;
    }
    // Round 7: without a program, `env` prints the environment (tokens included).
    if k >= rest.len() {
        return EnvResult::Done((Unclassified, "env without a program prints the environment"));
    }
    EnvResult::Next(k)
}

/// `export` / `declare` / `typeset` / `local` / `readonly`: the assignments apply to the
/// commands that follow, so they follow [`ALLOWED_ENV`]; a bare name exports what an earlier,
/// unseen assignment set. Only the attribute options `-x`, `-r`, `-g` and `-p` (print) are
/// known (`-n` makes a name reference, `-i` evaluates arithmetic, `-f` exports functions).
fn declare_rule(args: &[String]) -> Rule {
    let unknown = (Unclassified, "variable declaration not understood");
    for a in args {
        if let Some(flags) = a.strip_prefix('-').or_else(|| a.strip_prefix('+')) {
            if flags.is_empty() || !flags.chars().all(|c| "xrgp".contains(c)) {
                return unknown;
            }
        } else if is_assignment(a) {
            if let Some(rule) = assignment_rule(a) {
                return rule;
            }
        } else if !a.is_empty() && a.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
            if !allowed_env(a) {
                return (Unclassified, "environment variable not in the allowed list");
            }
        } else {
            return unknown;
        }
    }
    (ReadOnly, "variable assignment")
}

/// PowerShell provider drives that define commands or environment (`alias:`, `function:`,
/// `env:`, `variable:`), plain or provider-qualified, as an argument or a `-Param:` value.
fn names_command_drive(a: &str) -> bool {
    let lower = a.to_ascii_lowercase();
    ["alias:", "function:", "env:", "variable:"]
        .iter()
        .any(|d| lower.starts_with(d) || lower.contains(&format!(":{d}")))
        || ["alias::", "function::", "variable::", "environment::"]
            .iter()
            .any(|d| lower.contains(d))
}

/// A PowerShell path on a provider other than the file system (`HKCU:\x`, `Cert:\`,
/// `Registry::HKEY_...`): a drive name longer than one letter, or a provider-qualified path.
fn ps_provider_path(a: &str) -> bool {
    a.contains("::")
        || a.split_once(':').is_some_and(|(drive, _)| {
            drive.len() > 1 && drive.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        })
}

/// `/dev/stdin`, `/dev/fd/N`, `/proc/self/fd/N` and the like.
fn is_descriptor_path(a: &str) -> bool {
    a.starts_with("/dev/") || a.starts_with("/proc/")
}

/// cmd builtins. cmd ends a builtin name at characters other than a space (`rd/s/q x`, `del.`,
/// `cd..`), which this reader does not split.
const CMD_BUILTINS: &[&str] = &[
    "assoc", "break", "call", "cd", "chdir", "cls", "color", "copy", "date", "del", "dir", "echo",
    "endlocal", "erase", "exit", "for", "ftype", "goto", "if", "md", "mkdir", "mklink", "move",
    "path", "pause", "popd", "prompt", "pushd", "rd", "rem", "ren", "rename", "rmdir", "set",
    "setlocal", "shift", "start", "time", "title", "type", "ver", "verify", "vol",
];

/// A cmd command word with `/` (`rd/s/q`, `cmd/c`), or a builtin name glued to more
/// characters (`del.`, `rd\x`): not split the way cmd splits it.
fn cmd_glued(word: &str) -> bool {
    let w = word.trim_start_matches('@');
    if w.contains('/') {
        return true;
    }
    let lead: String = w
        .chars()
        .take_while(|c| c.is_ascii_alphabetic())
        .collect::<String>()
        .to_ascii_lowercase();
    lead.len() < w.len() && CMD_BUILTINS.contains(&lead.as_str())
}

/// Round 7: programs whose `read_only` result is kept (each with its own option list; paths
/// go to P4-1 as reads). `env`, `printenv`, `set` and `Get-ChildItem env:` print tokens and
/// are not here; git keeps its own table ([`git_rule`]). Shells and `powershell` pass their
/// inner commands' class through (those are checked here too).
const READ_TABLE: &[&str] = &[
    "ls",
    "cat",
    "head",
    "tail",
    "wc",
    "rg",
    "grep",
    "find",
    "pwd",
    "echo",
    "sed",
    "get-content",
    "gc",
    "get-childitem",
    "gci",
    "select-string",
    "sls",
    "cd",
    "chdir",
    "pushd",
    "set-location",
    "sl",
    "true",
    "false",
];

/// Round 7: programs whose `command` result is kept: build and test tools, each with its own
/// exact shapes (`cargo build|check|test|clippy`, `cargo fmt --check`, `npm|pnpm|yarn test`,
/// `npm|pnpm|yarn run <script>`, `pytest`, `python -m pytest`, `go test`, `make`,
/// `dotnet build|test`). `node` and `bun` are not in the table; `go` only for `go test`.
const COMMAND_TABLE: &[&str] = &[
    "cargo", "npm", "pnpm", "yarn", "pytest", "py.test", "go", "make", "dotnet",
];

/// `find` primaries that run a program or write a file.
const FIND_ACTIONS: &[&str] = &[
    "-exec", "-execdir", "-ok", "-okdir", "-delete", "-fprint", "-fprint0", "-fprintf", "-fls",
];

/// Round 7 (exact tables): `read_only` and `command` are kept only for the programs of
/// [`READ_TABLE`] and [`COMMAND_TABLE`] (git, shells and `powershell` check their own);
/// `workspace_edit` never comes from a shell command. Classes from `config_write` up are kept.
fn program_rule(name: &str, argv: &[String], ctx: &mut Ctx, out: &mut Out) -> Rule {
    let rule = program_rule_inner(name, argv, ctx, out);
    let passes = matches!(
        name,
        "git" | "bash" | "sh" | "zsh" | "dash" | "ksh" | "fish" | "powershell" | "pwsh"
    );
    let kept = match rule.0 {
        ReadOnly if name == "find" => !argv[1..].iter().any(|a| FIND_ACTIONS.contains(&a.as_str())),
        ReadOnly => passes || READ_TABLE.contains(&name),
        Command if name == "go" => argv.get(1).is_some_and(|a| a == "test"),
        Command => passes || COMMAND_TABLE.contains(&name) || is_python(name),
        WorkspaceEdit => false,
        _ => true,
    };
    if !kept {
        return (Unclassified, "not in the exact table of low classes");
    }
    // Round 10 (B4): an argument file (`@x`) or a home directory (`~`), option values included.
    if rule.0 <= Command && argv[1..].iter().any(|a| at_or_tilde(a)) {
        return (Unclassified, "argument starting with @ or ~");
    }
    rule
}

fn program_rule_inner(name: &str, argv: &[String], ctx: &mut Ctx, out: &mut Out) -> Rule {
    let args = &argv[1..];
    if ctx.dialect == Dialect::PowerShell && argv.iter().any(|a| names_command_drive(a)) {
        return (
            Unclassified,
            "PowerShell alias, function or environment drive",
        );
    }
    let cmd = ctx.dialect == Dialect::Cmd;
    match name {
        "export" | "declare" | "typeset" | "local" | "readonly" if !cmd => declare_rule(args),
        // cmd `set` changes variables that later `%NAME%` and program lookups use.
        "set" if cmd && !args.is_empty() => (Unclassified, "cmd set changes the environment"),
        "set" if cmd => (ReadOnly, "cmd set lists variables"),
        "true" | "false" if !cmd && args.is_empty() => (ReadOnly, "no-op"),
        "bash" | "sh" | "zsh" | "dash" | "ksh" | "fish" => shell_rule(name, args, ctx, out),
        // Round 5 (8): the cmd dialect is not supported (`cmd /c`, `/k`, a string read by cmd).
        "cmd" | "forfiles" | "start" => (Unclassified, "cmd is not supported"),
        "powershell" | "pwsh" => powershell_rule(args, ctx, out),
        "git" => git_rule(args, ctx, out),
        "gh" => gh_rule(args, ctx, out),
        // Round 6 (B3): URL globbing (`[1-9]`, `{a,b}`), output templates (`-o "#1"`),
        // configuration files (`-K`, `.curlrc`, `.wgetrc`) and dozens of options that write
        // files are not modelled. (Windows PowerShell aliases both to `Invoke-WebRequest`.)
        "curl" | "wget" => (Unclassified, "curl and wget are not modelled"),
        "invoke-restmethod" | "irm" | "invoke-webrequest" | "iwr" => ps_web_rule(args, ctx, out),
        "rm" | "unlink" | "rmdir" | "rd" | "del" | "erase" | "remove-item" | "ri" | "rimraf" => {
            delete_rule(name, args, ctx, out)
        }
        "format" | "format-volume" | "clear-disk" | "diskpart" | "shred" | "truncate" | "dd"
        | "wipefs" => (DestructiveCommand, "destructive disk or file command"),
        n if n.starts_with("mkfs") => (DestructiveCommand, "destructive disk or file command"),
        "sqlite3" | "psql" | "mysql" | "mariadb" | "sqlcmd" => sql_rule(name, args, ctx),
        "find" => find_rule(args, ctx, out),
        "mv" | "move" | "move-item" | "mi" | "ren" | "rename" | "rename-item" | "rni" => {
            copy_move_rule(name, args, ctx, out, PathIntent::Delete)
        }
        "cp" | "copy" | "copy-item" | "cpi" => {
            copy_move_rule(name, args, ctx, out, PathIntent::Read)
        }
        "touch" | "mkdir" | "md" | "tee" | "chmod" | "ln" => write_tool_rule(name, args, ctx, out),
        "new-item" | "ni" => new_item_rule(args, ctx, out),
        n if PS_WRITERS.contains(&n) => ps_write_rule(n, args, ctx, out),
        "sed" => sed_rule(args, ctx, out),
        n if READERS.contains(&n) => read_rule(n, args, ctx, out),
        "cd" | "chdir" | "pushd" | "popd" | "set-location" | "sl" => cd_rule(name, args, ctx, out),
        "cargo" => cargo_rule(args, ctx, out),
        "npm" | "pnpm" | "yarn" | "bun" => js_runner_rule(name, args, ctx, out),
        "pytest" | "py.test" => pytest_rule(args, ctx, out),
        n if is_python(n) => python_rule(args, ctx, out),
        "node" => node_rule(args, ctx, out),
        "go" => go_rule(args, ctx, out),
        "make" => make_rule(args, ctx, out),
        "dotnet" => dotnet_rule(args, ctx, out),
        _ => (Unclassified, "program not in the known list"),
    }
}

// ---- shells ---------------------------------------------------------------------------------

/// Round 9 (audit): shells whose `-c` form is audited. zsh (`.zshenv`), fish (`config.fish`)
/// and ksh read startup files even for `-c`.
const AUDITED_SHELLS: &[&str] = &["bash", "sh", "dash"];
/// Round 9 (audit): short options of an audited shell (`-c` plus `-e`, `-u`, `-x`, combined).
const SHELL_SHORT: &str = "ceux";
/// Round 9 (audit): long options of an audited shell.
const SHELL_LONG: &[&str] = &["--norc", "--noprofile", "--posix"];

/// `bash|sh|zsh|dash|ksh|fish [options] -c <string>`: the string is classified. A script file,
/// standard input, or startup files (`-i`, `-l`, `--login`, `--rcfile`) run code that is not
/// visible (`unclassified`, round 4). Round 9 (audit): outside [`AUDITED_SHELLS`],
/// [`SHELL_SHORT`] and [`SHELL_LONG`] the string keeps a class from `config_write` up, and a
/// lower one becomes `unclassified`.
fn shell_rule(name: &str, args: &[String], ctx: &Ctx, out: &mut Out) -> Rule {
    // Known options that are not audited (`--debugger` runs the debugger profile).
    const OTHER_LONG: &[&str] = &[
        "--restricted",
        "--verbose",
        "--noediting",
        "--debugger",
        "--protected",
        "--no-config",
        "--private",
    ];
    let mut audited = AUDITED_SHELLS.contains(&name);
    let mut k = 0;
    let mut cmd_mode = false;
    let mut stdin = false;
    let mut text: Option<&str> = None;
    while let Some(a) = args.get(k) {
        if a == "--" || a == "-" {
            k += 1;
            break;
        }
        if let Some(t) = a.strip_prefix("--command=") {
            audited = false;
            text = Some(t);
            break;
        }
        if a == "--command" {
            audited = false;
            cmd_mode = true;
            k += 1;
            break;
        }
        if a.starts_with("--") {
            if OTHER_LONG.contains(&a.as_str()) {
                audited = false;
            } else if !SHELL_LONG.contains(&a.as_str()) {
                return (Unclassified, "unknown shell option or startup file");
            }
            k += 1;
            continue;
        }
        if (a.starts_with('-') || a.starts_with('+')) && a.len() > 1 {
            if a.starts_with('+') {
                audited = false;
            }
            let mut extra = 0;
            for ch in a[1..].chars() {
                match ch {
                    'c' => cmd_mode = true,
                    's' => stdin = true,
                    'i' | 'l' => return (Unclassified, "shell reads startup files"),
                    'o' | 'O' => {
                        audited = false;
                        extra += 1;
                    }
                    c if SHELL_SHORT.contains(c) => {}
                    c if c.is_ascii_alphabetic() => audited = false,
                    _ => return (Unclassified, "unknown shell option"),
                }
            }
            k += 1 + extra;
            continue;
        }
        break;
    }
    if text.is_none() && cmd_mode {
        text = args.get(k).map(String::as_str);
        if text.is_none() {
            return (Unclassified, "shell -c without a command");
        }
    }
    if let Some(text) = text {
        let rule = unwrap_text(text, ctx, &[Dialect::Posix], out, "shell -c");
        return if !audited && rule.0 < ConfigWrite {
            (
                Unclassified,
                "shell or shell option outside the audited forms",
            )
        } else {
            rule
        };
    }
    if stdin || k >= args.len() || is_descriptor_path(&args[k]) {
        return (Unclassified, "shell reads commands from standard input");
    }
    // A script fed a pipe, a heredoc or a here-string can read commands from it
    // (`source /dev/stdin`).
    if ctx.stdin {
        return (Unclassified, "shell script given standard input");
    }
    (Unclassified, "runs a script file that is not visible")
}

/// PowerShell parameter name of `arg` (`-Name`, `-Name:value`, `/Name` for the executable),
/// lower case, and the attached value.
fn ps_param(arg: &str, allow_slash: bool) -> Option<(String, Option<&str>)> {
    let body = arg.strip_prefix('-').or_else(|| {
        if allow_slash {
            arg.strip_prefix('/')
        } else {
            None
        }
    })?;
    if !body.starts_with(|c: char| c.is_ascii_alphabetic() || c == '?') {
        return None;
    }
    let (name, value) = match body.split_once(':') {
        Some((n, v)) => (n, Some(v)),
        None => (body, None),
    };
    Some((name.to_ascii_lowercase(), value))
}

fn decode_encoded_command(b64: &str) -> Option<String> {
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(b64.trim())
        .ok()?;
    if bytes.len() % 2 != 0 {
        return None;
    }
    let units: Vec<u16> = bytes
        .chunks_exact(2)
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .collect();
    let text = String::from_utf16(&units).ok()?;
    Some(text.strip_prefix('\u{feff}').unwrap_or(&text).to_owned())
}

/// Round 9 (audit): switches of `powershell` / `pwsh` that do not change what runs.
const PS_EXE_SWITCHES: &[&str] = &[
    "noprofile",
    "nop",
    "nologo",
    "nol",
    "noninteractive",
    "noni",
];
/// Round 9 (audit): `-Command` and its alias (the rest of the arguments is the command).
const PS_EXE_COMMAND: &[&str] = &["command", "c"];
/// Round 9 (audit): `-EncodedCommand` and its aliases (one base64 value).
const PS_EXE_ENCODED: &[&str] = &["encodedcommand", "e", "enc"];

/// `powershell|pwsh [options] -Command <text>` or `-EncodedCommand <base64 UTF-16LE>`, the only
/// forms read (round 5, item 6). A parameter is taken only by its full name or an alias that
/// both pwsh 7 and Windows PowerShell 5.1 read the same way:
///
/// * `-Command` / `-c`: the rest of the arguments is the command, classified as PowerShell;
///   `-` (standard input) is `unclassified`.
/// * `-EncodedCommand` / `-e` / `-enc`: decoded (UTF-16LE) and classified.
/// * `-NoProfile` / `-nop`, `-NoLogo` / `-nol`, `-NonInteractive` / `-noni`: switches that do
///   not change what runs.
///
/// Round 9 (audit): without `-NoProfile` the profile scripts (outside the workspace) run, and
/// `-Sta`, `-Mta` and `-ExecutionPolicy` are not audited: the command keeps a class from
/// `config_write` up, and a lower one becomes `unclassified`.
///
/// Every other parameter of the two executables is `unclassified`: `-File` / `-f` and
/// `-CommandWithArgs` / `-cwa` (run a file or take arguments), `-WorkingDirectory` / `-wd`
/// (another working directory), `-ConfigurationName` / `-config`, `-ConfigurationFile`,
/// `-SettingsFile` / `-settings`, `-PSConsoleFile`, `-CustomPipeName`, `-SSHServerMode` /
/// `-sshs` (load configuration or files, or serve requests), `-Login` / `-l` (login profile),
/// `-Interactive` / `-i`, `-NoExit` / `-noe`, `-InputFormat` / `-inp` / `-if` (read standard
/// input), `-OutputFormat` / `-o` / `-of`, `-WindowStyle` / `-w`, `-Version` / `-v`,
/// `-NoProfileLoadTime`, `-Help` / `-h` / `-?`, `-EncodedArguments` / `-ea`, `-ep`, `-ec`,
/// any other abbreviation, the `/Name` form and an attached value (`-Name:value`). A first
/// positional argument is
/// `unclassified` too: pwsh 7 runs it as a file, Windows PowerShell 5.1 as a command.
fn powershell_rule(args: &[String], ctx: &Ctx, out: &mut Out) -> Rule {
    let mut k = 0;
    let mut no_profile = false;
    let mut other = false;
    let gate = |rule: Rule, no_profile: bool, other: bool| -> Rule {
        if (!no_profile || other) && rule.0 < ConfigWrite {
            (
                Unclassified,
                "powershell without -NoProfile or with a parameter outside the audited forms",
            )
        } else {
            rule
        }
    };
    while let Some(a) = args.get(k) {
        let Some(body) = a.strip_prefix('-') else {
            return (
                Unclassified,
                "powershell positional argument (pwsh 7 runs it as a file)",
            );
        };
        // `-Name:value` is not read the same way by every version: not modelled.
        if body.contains(':') {
            return (Unclassified, "powershell parameter with an attached value");
        }
        let lower = body.to_ascii_lowercase();
        if PS_EXE_COMMAND.contains(&lower.as_str()) {
            let rule = match text_after(None, &args[k + 1..]) {
                Some(text) if text.trim() == "-" => (
                    Unclassified,
                    "powershell reads commands from standard input",
                ),
                Some(text) => unwrap_text(
                    &text,
                    ctx,
                    &[Dialect::PowerShell],
                    out,
                    "powershell -Command",
                ),
                None => (Unclassified, "powershell -Command without a command"),
            };
            return gate(rule, no_profile, other);
        }
        if PS_EXE_ENCODED.contains(&lower.as_str()) {
            // Exactly one value and nothing after it.
            let value = args
                .get(k + 1)
                .filter(|_| args.len() == k + 2)
                .map(String::as_str);
            let rule = match value.and_then(decode_encoded_command) {
                Some(text) => unwrap_text(
                    &text,
                    ctx,
                    &[Dialect::PowerShell],
                    out,
                    "powershell -EncodedCommand",
                ),
                None => (Unclassified, "powershell -EncodedCommand not decodable"),
            };
            return gate(rule, no_profile, other);
        }
        if PS_EXE_SWITCHES.contains(&lower.as_str()) {
            no_profile |= matches!(lower.as_str(), "noprofile" | "nop");
            k += 1;
            continue;
        }
        match lower.as_str() {
            "sta" | "mta" => {
                other = true;
                k += 1
            }
            "executionpolicy" | "ex" => {
                if !args
                    .get(k + 1)
                    .is_some_and(|v| v.chars().all(|c| c.is_ascii_alphabetic()) && !v.is_empty())
                {
                    return (Unclassified, "powershell -ExecutionPolicy value");
                }
                other = true;
                k += 2
            }
            _ => return (Unclassified, "powershell parameter not in the known list"),
        }
    }
    (
        Unclassified,
        "powershell reads commands from standard input",
    )
}

// ---- git ------------------------------------------------------------------------------------

/// Read-only subcommands recognized without options (round 4: other subcommands without an
/// option list are `unclassified`).
const GIT_PLAIN_READ: &[&str] = &[
    "check-attr",
    "check-ignore",
    "check-mailmap",
    "check-ref-format",
    "cherry",
    "count-objects",
    "diff-files",
    "diff-index",
    "diff-tree",
    "ls-remote",
    "merge-tree",
    "name-rev",
    "range-diff",
    "show-branch",
    "var",
];

/// `a` is the long option `full` or an abbreviation of it (`--forc`, `--del=x`). Git and GNU
/// getopt accept any unambiguous prefix; an ambiguous one is read as `full` (stricter).
fn long_opt(a: &str, full: &str) -> bool {
    let name = a.split_once('=').map_or(a, |(n, _)| n);
    name.len() >= 3 && name.starts_with("--") && full.starts_with(name)
}

fn has_long(args: &[String], fulls: &[&str]) -> bool {
    args.iter().any(|a| fulls.iter().any(|f| long_opt(a, f)))
}

// ---- positive option lists ------------------------------------------------------------------

/// The options a program is known to accept (round 3: only a fully recognized command gets a
/// low class; an option outside the list, or one that cannot be resolved, is `unclassified`).
/// Names are space-separated, without dashes. `deny` lists options that exist but are not
/// allowed (they run other programs); they still take part in abbreviation matching, so that a
/// prefix they share is ambiguous rather than silently resolved to an allowed option.
#[derive(Clone, Copy)]
struct Spec<'s> {
    short: &'s str,
    short_val: &'s str,
    /// Letters whose value can only be attached (`-U5`, `-i.bak`).
    short_opt: &'s str,
    long: &'s str,
    long_val: &'s str,
    /// Long options whose value can only be attached (`--stat=80`).
    long_opt: &'s str,
    deny: &'s str,
    /// `--no-NAME` for every listed NAME.
    negate: bool,
    /// `-<digits>` (`git log -5`), recorded as `#`.
    numeric: bool,
    /// Unambiguous prefixes of long options (git, GNU getopt). gh (pflag) accepts none.
    abbrev: bool,
    /// Round 10: the type of every option value (canonical name: the letter or the full long
    /// name). `Some` for the audited specs: [`parse_spec`] refuses a value outside its type or
    /// an option value without one.
    types: Option<&'s [(&'s str, Val)]>,
}

/// Round 10: the type of an option value or a positional of an audited rule.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Val {
    /// A path: the rule sends it to P4-1.
    Path,
    /// An integer, optionally signed (`find -mtime -3`).
    Int,
    /// One of the listed names (ASCII case-insensitive, as PowerShell compares them).
    Enum(&'static [&'static str]),
    /// [`is_ident`].
    Ident,
    /// A search pattern (`grep`, `rg`, `Select-String` only).
    Pattern,
}

impl Val {
    fn accepts(self, v: &str) -> bool {
        match self {
            // Round 12 (B1): a path is never empty.
            Val::Path => !v.is_empty(),
            Val::Pattern => true,
            Val::Int => is_int(v),
            Val::Enum(names) => names.iter().any(|n| n.eq_ignore_ascii_case(v)),
            Val::Ident => is_ident(v),
        }
    }
}

/// Round 10: a value type table: option name and type.
type ValTypes = [(&'static str, Val)];

/// Round 10: an integer with an optional sign.
fn is_int(v: &str) -> bool {
    let digits = v.strip_prefix(['+', '-']).unwrap_or(v);
    !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit())
}

/// Round 10: an identifier: `[A-Za-z0-9_.-]+`, not starting with `-` or `.`, without `..`
/// (never a path outside the working directory, an option, a drive or a URL).
fn is_ident(v: &str) -> bool {
    !v.is_empty()
        && v.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
        && !v.starts_with(['-', '.'])
        && !v.contains("..")
}

/// Round 10 (B4): a word that starts with `@` (an argument file) or `~` (a home directory), or
/// holds `=@` or `=~` (the same as an option value).
fn at_or_tilde(word: &str) -> bool {
    word.starts_with(['@', '~']) || word.contains("=@") || word.contains("=~")
}

/// Round 10: `v` fits the type of option `name` in `types` (`#` is a `-<digits>` option, digits
/// already).
fn typed_value(types: &[(&str, Val)], name: &str, v: &str) -> bool {
    name == "#"
        || types
            .iter()
            .find(|(n, _)| *n == name)
            .is_some_and(|(_, ty)| ty.accepts(v))
}

const SPEC: Spec<'static> = Spec {
    short: "",
    short_val: "",
    short_opt: "",
    long: "",
    long_val: "",
    long_opt: "",
    deny: "",
    negate: false,
    numeric: false,
    abbrev: true,
    types: None,
};

/// Parsed options (canonical name: the letter or the full long name) and positionals.
struct Parsed<'a> {
    opts: Vec<(String, Option<&'a str>)>,
    pos: Vec<&'a str>,
    dashdash: bool,
}

impl<'a> Parsed<'a> {
    fn has(&self, names: &[&str]) -> bool {
        self.opts.iter().any(|(n, _)| names.contains(&n.as_str()))
    }

    fn value(&self, names: &[&str]) -> Option<&'a str> {
        self.opts
            .iter()
            .rev()
            .find(|(n, _)| names.contains(&n.as_str()))
            .and_then(|(_, v)| *v)
    }

    fn values(&self, names: &[&str]) -> Vec<&'a str> {
        self.opts
            .iter()
            .filter(|(n, _)| names.contains(&n.as_str()))
            .filter_map(|(_, v)| *v)
            .collect()
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Arity {
    Flag,
    Value,
    Optional,
    Deny,
}

/// The long options of a spec (plain and `no-` forms) sorted by name, built once per parse
/// (round 5, item 12: a lookup is a binary search, not a scan of every list). The sort is
/// stable, so a name listed twice keeps its list order (`long`, `long_val`, `long_opt`, `deny`).
struct LongTable(Vec<(String, Arity)>);

impl LongTable {
    fn new(spec: &Spec) -> Self {
        let lists = [
            (spec.long, Arity::Flag),
            (spec.long_val, Arity::Value),
            (spec.long_opt, Arity::Optional),
            (spec.deny, Arity::Deny),
        ];
        let mut names = Vec::new();
        for (list, arity) in lists {
            for n in list.split_whitespace() {
                names.push((n.to_owned(), arity));
                if spec.negate && arity != Arity::Deny && !n.starts_with("no-") {
                    names.push((format!("no-{n}"), Arity::Flag));
                }
            }
        }
        names.sort_by(|a, b| a.0.cmp(&b.0));
        LongTable(names)
    }

    /// Resolves a long option name: an exact name wins; otherwise (with `abbrev`) a unique
    /// prefix. `None` for an unknown, ambiguous or denied option.
    fn resolve(&self, abbrev: bool, name: &str) -> Option<(String, Arity)> {
        let t = &self.0;
        let lo = t.partition_point(|(n, _)| n.as_str() < name);
        if let Some((n, ar)) = t.get(lo).filter(|(n, _)| n == name) {
            return (*ar != Arity::Deny).then(|| (n.clone(), *ar));
        }
        let hi = lo + t[lo..].partition_point(|(n, _)| n.starts_with(name));
        if !abbrev || hi - lo != 1 {
            return None;
        }
        let (n, ar) = &t[lo];
        (*ar != Arity::Deny).then(|| (n.clone(), *ar))
    }
}

/// Parses `args` against `spec` (options may come anywhere before `--`, as GNU getopt and git
/// permute them). `None` when any option is not known.
fn parse_spec<'a>(args: &'a [String], spec: &Spec) -> Option<Parsed<'a>> {
    let mut p = Parsed {
        opts: Vec::new(),
        pos: Vec::new(),
        dashdash: false,
    };
    let mut table: Option<LongTable> = None;
    let mut k = 0;
    while let Some(a) = args.get(k) {
        k += 1;
        if p.dashdash || a == "-" || !a.starts_with('-') {
            p.pos.push(a);
            continue;
        }
        if a == "--" {
            p.dashdash = true;
            continue;
        }
        if let Some(long) = a.strip_prefix("--") {
            let (name, attached) = match long.split_once('=') {
                Some((n, v)) => (n, Some(v)),
                None => (long, None),
            };
            let (full, arity) = table
                .get_or_insert_with(|| LongTable::new(spec))
                .resolve(spec.abbrev, name)?;
            let value = match (arity, attached) {
                (Arity::Flag, Some(_)) => return None,
                (Arity::Flag | Arity::Optional, None) => None,
                (_, Some(v)) => Some(v),
                (_, None) => {
                    k += 1;
                    Some(args.get(k - 1)?.as_str())
                }
            };
            p.opts.push((full, value));
            continue;
        }
        let c = &a[1..];
        if spec.numeric && c.chars().all(|ch| ch.is_ascii_digit()) {
            p.opts.push(("#".to_owned(), Some(c)));
            continue;
        }
        for (idx, ch) in c.char_indices() {
            let rest = &c[idx + ch.len_utf8()..];
            if spec.short.contains(ch) {
                p.opts.push((ch.to_string(), None));
            } else if spec.short_val.contains(ch) {
                let value = if rest.is_empty() {
                    k += 1;
                    args.get(k - 1)?.as_str()
                } else {
                    rest
                };
                p.opts.push((ch.to_string(), Some(value)));
                break;
            } else if spec.short_opt.contains(ch) {
                p.opts
                    .push((ch.to_string(), (!rest.is_empty()).then_some(rest)));
                break;
            } else {
                return None;
            }
        }
    }
    // Round 10: every value of an audited spec has its type.
    if let Some(types) = spec.types {
        let typed = p.opts.iter().all(|(n, v)| match v {
            None => true,
            Some(v) => typed_value(types, n, v),
        });
        if !typed {
            return None;
        }
    }
    Some(p)
}

/// PowerShell common parameters (and their aliases).
const PS_COMMON: &str = "verbose debug whatif confirm vb db wi cf";
const PS_COMMON_VAL: &str = "erroraction warningaction informationaction progressaction \
     errorvariable warningvariable informationvariable outvariable outbuffer pipelinevariable \
     ea wa infa proga ev wv iv ov ob pv";
/// Round 10: `-ErrorAction` and the like take an action name.
const PS_ACTIONS: &[&str] = &[
    "break",
    "continue",
    "ignore",
    "inquire",
    "silentlycontinue",
    "stop",
    "suspend",
];
/// Round 10: the types of the common parameters' values (variable names are identifiers).
const PS_COMMON_TYPES: &[(&str, Val)] = &[
    ("erroraction", Val::Enum(PS_ACTIONS)),
    ("warningaction", Val::Enum(PS_ACTIONS)),
    ("informationaction", Val::Enum(PS_ACTIONS)),
    ("progressaction", Val::Enum(PS_ACTIONS)),
    ("ea", Val::Enum(PS_ACTIONS)),
    ("wa", Val::Enum(PS_ACTIONS)),
    ("infa", Val::Enum(PS_ACTIONS)),
    ("proga", Val::Enum(PS_ACTIONS)),
    ("errorvariable", Val::Ident),
    ("warningvariable", Val::Ident),
    ("informationvariable", Val::Ident),
    ("outvariable", Val::Ident),
    ("pipelinevariable", Val::Ident),
    ("ev", Val::Ident),
    ("wv", Val::Ident),
    ("iv", Val::Ident),
    ("ov", Val::Ident),
    ("pv", Val::Ident),
    ("outbuffer", Val::Int),
    ("ob", Val::Int),
];

/// PowerShell parameters of a cmdlet: `-Name`, `-Name:value`, `-Name value`, case-insensitive,
/// by exact name or unique prefix. `--` ends parameters. An argument with a comma (an array)
/// is not modelled. `None` when a parameter is not known.
fn parse_ps<'a>(args: &'a [String], switches: &str, values: &str) -> Option<Parsed<'a>> {
    parse_ps_with(args, switches, values, true, None)
}

/// Round 9 (audit): [`parse_ps`] by exact name or listed alias only (no unique prefix), for
/// the audited `read_only` cmdlets.
/// Round 10: every value has its type in `types` (or [`PS_COMMON_TYPES`]).
fn parse_ps_exact<'a>(
    args: &'a [String],
    switches: &str,
    values: &str,
    types: &[(&str, Val)],
) -> Option<Parsed<'a>> {
    parse_ps_with(args, switches, values, false, Some(types))
}

fn parse_ps_with<'a>(
    args: &'a [String],
    switches: &str,
    values: &str,
    prefixes_allowed: bool,
    types: Option<&[(&str, Val)]>,
) -> Option<Parsed<'a>> {
    let mut p = Parsed {
        opts: Vec::new(),
        pos: Vec::new(),
        dashdash: false,
    };
    let lists = [
        (switches, false),
        (PS_COMMON, false),
        (values, true),
        (PS_COMMON_VAL, true),
    ];
    let mut k = 0;
    while let Some(a) = args.get(k) {
        k += 1;
        if a.contains(',') {
            return None;
        }
        if p.dashdash {
            p.pos.push(a);
            continue;
        }
        if a == "--" {
            p.dashdash = true;
            continue;
        }
        let Some((name, attached)) = ps_param(a, false) else {
            p.pos.push(a);
            continue;
        };
        let mut exact = None;
        let mut prefix = None;
        let mut prefixes = 0;
        for (list, takes) in lists {
            for n in list.split_whitespace() {
                if n == name {
                    exact = Some((n, takes));
                } else if n.starts_with(name.as_str()) {
                    prefixes += 1;
                    prefix = Some((n, takes));
                }
            }
        }
        let (full, takes) = match exact {
            Some(e) => e,
            None if prefixes == 1 && prefixes_allowed => prefix?,
            None => return None,
        };
        // Round 12 (B1): after `-Name:` and a space PowerShell binds the next word to
        // `-Name` (a switch included): a value parameter takes it; a switch is `unclassified`.
        let value = match (takes, attached) {
            (false, Some("")) => return None,
            (_, Some(v)) if !v.is_empty() => Some(v),
            (false, _) => None,
            (true, _) => {
                k += 1;
                let v = args.get(k - 1)?;
                if v.contains(',') {
                    return None;
                }
                Some(v.as_str())
            }
        };
        if let (Some(types), Some(v)) = (types, value) {
            if !typed_value(types, full, v) && !typed_value(PS_COMMON_TYPES, full, v) {
                return None;
            }
        }
        p.opts.push((full.to_owned(), value));
    }
    Some(p)
}

/// Options shared by `git log`, `show`, `diff`, `rev-list`, `whatchanged` and `reflog show`.
/// `--ext-diff`, `--textconv` and `--show-signature` run configured programs: denied.
const GIT_LOG: Spec = Spec {
    short: "pusRzwbWamcgtiEFPDr",
    short_val: "nSGOL",
    short_opt: "UMCBXl",
    long: "oneline graph all abbrev-commit name-only name-status numstat shortstat summary \
           patch raw patch-with-stat patch-with-raw reverse first-parent merges follow \
           full-history simplify-by-decoration date-order author-date-order topo-order cherry \
           cherry-pick cherry-mark left-right left-only right-only boundary walk-reflogs \
           children parents source use-mailmap mailmap full-diff log-size relative-date cached \
           staged merge-base index quiet exit-code check text binary ignore-all-space \
           ignore-space-change ignore-space-at-eol ignore-blank-lines ignore-cr-at-eol minimal \
           patience histogram function-context renames no-ext-diff no-textconv full-index \
           prefix default-prefix ita-invisible-in-index ita-visible-in-index pickaxe-all \
           pickaxe-regex regexp-ignore-case extended-regexp fixed-strings perl-regexp \
           basic-regexp all-match invert-grep count do-walk reflog single-worktree not \
           ignore-missing bisect stdin objects objects-edge unpacked header clear-decorations \
           show-pulls simplify-merges dense sparse cumulative compact-summary \
           find-copies-harder irreversible-delete rename-empty indent-heuristic standard-notes \
           remove-empty in-commit-order timestamp combined-all-paths dd cc root commit-id \
           always remerge-diff ours theirs base",
    long_val: "format date since after until before author committer grep max-count skip \
               min-parents max-parents encoding word-diff-regex stat-width stat-name-width \
               stat-graph-width stat-count src-prefix dst-prefix line-prefix diff-filter \
               diff-algorithm anchored inter-hunk-context output output-indicator-new \
               output-indicator-old output-indicator-context exclude glob decorate-refs \
               decorate-refs-exclude color-moved-ws ws-error-highlight since-as-filter skip-to \
               rotate-to diff-merges exclude-hidden grep-reflog orderfile",
    long_opt: "stat dirstat decorate pretty branches tags remotes ancestry-path no-walk \
               expand-tabs notes show-notes color color-words color-moved word-diff relative \
               find-renames find-copies break-rewrites unified submodule ignore-submodules \
               abbrev show-linear-break",
    deny: "ext-diff textconv show-signature",
    negate: true,
    numeric: true,
    abbrev: true,
    types: None,
};
const GIT_SHORTLOG: Spec = Spec {
    short: "nsec",
    short_opt: "w",
    long: "numbered summary email committer all reverse merges no-merges first-parent",
    long_val: "group format since after until before author max-count skip",
    numeric: true,
    ..SPEC
};
/// Round 9 (audit): exact names (no abbreviations); `-v` / `--verbose` (prints a diff, which
/// runs the diff machinery) are not listed. Round 10 (B3): `-u` / `--untracked-files` and
/// `--ignored` (list untracked or ignored files, walking directories and, on Windows,
/// junctions) are not listed either.
const GIT_STATUS: Spec = Spec {
    short: "sbz",
    long: "short branch show-stash long null ahead-behind no-ahead-behind renames no-renames \
           no-column",
    long_opt: "porcelain ignore-submodules column find-renames",
    types: Some(GIT_STATUS_TYPES),
    abbrev: false,
    ..SPEC
};
/// Round 9 (audit): the options of `git log`, `git show` and `git diff` (the `read_only` git
/// subcommands), exact names only. Not listed: `--ext-diff`, `--textconv`, `--show-signature`
/// and `--submodule` (run programs or git in another repository), `--stdin` (reads a list),
/// `-O` / `--orderfile` and `--output` (files), `--mailmap` / `--use-mailmap` (a file named by
/// configuration), `-L` (reads a file's history ranges), `--no-index` (paths outside the
/// repository). Round 10: `--relative=<path>` is not listed (`--relative` alone is not either).
const GIT_READ: Spec = Spec {
    short: "pusRwb",
    short_val: "nSG",
    short_opt: "UM",
    long: "oneline graph all abbrev-commit no-abbrev-commit name-only name-status numstat \
           shortstat summary compact-summary patch no-patch raw reverse first-parent merges \
           no-merges follow date-order topo-order left-right boundary parents children \
           relative-date cached staged quiet exit-code check text ignore-all-space \
           ignore-space-change ignore-blank-lines minimal patience histogram no-color \
           no-ext-diff no-textconv no-renames full-index",
    long_val: "format date since after until before author committer grep max-count skip \
               diff-filter",
    long_opt: "pretty stat decorate color word-diff unified abbrev find-renames",
    numeric: true,
    types: Some(GIT_READ_TYPES),
    abbrev: false,
    ..SPEC
};
/// Round 10: value types of `git status`.
const GIT_STATUS_TYPES: &[(&str, Val)] = &[
    ("porcelain", Val::Enum(&["v1", "v2"])),
    (
        "ignore-submodules",
        Val::Enum(&["none", "untracked", "dirty", "all"]),
    ),
    (
        "column",
        Val::Enum(&[
            "always", "never", "auto", "column", "row", "plain", "dense", "nodense",
        ]),
    ),
    ("find-renames", Val::Int),
];
/// Round 10: `--date` names (`format:` is not one).
const GIT_DATES: &[&str] = &[
    "relative",
    "local",
    "iso",
    "iso8601",
    "iso-strict",
    "iso8601-strict",
    "rfc",
    "rfc2822",
    "short",
    "raw",
    "human",
    "unix",
    "default",
];
/// Round 10: value types of `git log|show|diff`. `-S` and `-G` search history for a string:
/// identifiers only (they are not `grep`'s pattern position).
const GIT_READ_TYPES: &[(&str, Val)] = &[
    ("n", Val::Int),
    ("S", Val::Ident),
    ("G", Val::Ident),
    ("U", Val::Int),
    ("M", Val::Int),
    ("format", Val::Enum(GIT_PRETTY_NAMES)),
    ("pretty", Val::Enum(GIT_PRETTY_NAMES)),
    ("date", Val::Enum(GIT_DATES)),
    ("since", Val::Ident),
    ("after", Val::Ident),
    ("until", Val::Ident),
    ("before", Val::Ident),
    ("author", Val::Ident),
    ("committer", Val::Ident),
    ("grep", Val::Ident),
    ("max-count", Val::Int),
    ("skip", Val::Int),
    ("diff-filter", Val::Ident),
    ("stat", Val::Int),
    ("decorate", Val::Enum(&["short", "full", "auto", "no"])),
    ("color", Val::Enum(COLOR_WHEN)),
    (
        "word-diff",
        Val::Enum(&["color", "plain", "porcelain", "none"]),
    ),
    ("unified", Val::Int),
    ("abbrev", Val::Int),
    ("find-renames", Val::Int),
];
/// Round 10: `--color` of git, grep and cargo.
const COLOR_WHEN: &[&str] = &["always", "never", "auto"];

const GIT_BLAME: Spec = Spec {
    short: "blptfnsewc",
    short_val: "LS",
    short_opt: "MC",
    long: "root show-stats reverse first-parent porcelain line-porcelain incremental progress \
           no-progress color-lines color-by-age minimal score-debug show-name show-number \
           show-email",
    long_val: "encoding contents date ignore-rev ignore-revs-file",
    long_opt: "abbrev",
    deny: "textconv show-signature",
    ..SPEC
};
const GIT_REV_PARSE: Spec = Spec {
    short: "q",
    long: "git-dir show-toplevel verify quiet symbolic symbolic-full-name is-inside-work-tree \
           is-inside-git-dir is-bare-repository is-shallow-repository show-cdup show-prefix \
           git-common-dir absolute-git-dir show-superproject-working-tree shared-index-path \
           show-ref-format local-env-vars all revs-only no-revs flags no-flags sq sq-quote \
           parseopt keep-dashdash stop-at-non-option stuck-long not",
    long_val: "exclude default prefix since after until before resolve-git-dir git-path \
               path-format disambiguate glob exclude-hidden",
    long_opt: "abbrev-ref short show-object-format branches tags remotes",
    ..SPEC
};
const GIT_LS_FILES: Spec = Spec {
    short: "cdmoisukztvf",
    short_val: "xX",
    long: "cached deleted modified others ignored stage unmerged killed directory \
           no-empty-directory eol deduplicate exclude-standard error-unmatch full-name \
           recurse-submodules debug sparse resolve-undo",
    long_val: "exclude exclude-from exclude-per-directory with-tree format",
    long_opt: "abbrev",
    ..SPEC
};
const GIT_GREP: Spec = Spec {
    short: "aiIrwvhHEGPFnlLzocpWq",
    short_val: "CABmfe",
    long: "cached no-index untracked exclude-standard no-exclude-standard recurse-submodules \
           text no-textconv ignore-case recursive no-recursive word-regexp invert-match \
           full-name extended-regexp basic-regexp perl-regexp fixed-strings line-number column \
           files-with-matches name-only files-without-match null only-matching count no-color \
           break heading show-function function-context and or not all-match quiet",
    long_val: "max-depth context after-context before-context max-count threads",
    long_opt: "color",
    deny: "open-files-in-pager textconv",
    numeric: true,
    ..SPEC
};
const GIT_DESCRIBE: Spec = Spec {
    long: "all tags contains exact-match debug long always first-parent",
    long_val: "candidates match exclude",
    long_opt: "abbrev dirty broken",
    ..SPEC
};
const GIT_LS_TREE: Spec = Spec {
    short: "drtlz",
    long: "long name-only name-status object-only full-name full-tree",
    long_val: "format",
    long_opt: "abbrev",
    ..SPEC
};
const GIT_CAT_FILE: Spec = Spec {
    short: "tsepZ",
    long: "batch-all-objects buffer unordered follow-symlinks allow-unknown-type mailmap \
           use-mailmap no-mailmap no-use-mailmap",
    long_val: "path",
    long_opt: "batch batch-check batch-command",
    deny: "textconv filters",
    ..SPEC
};
const GIT_MERGE_BASE: Spec = Spec {
    short: "a",
    long: "all octopus independent is-ancestor fork-point",
    ..SPEC
};
const GIT_SHOW_REF: Spec = Spec {
    short: "dsq",
    long: "head dereference verify quiet tags branches heads exists",
    long_opt: "hash abbrev exclude-existing",
    ..SPEC
};
const GIT_FOR_EACH_REF: Spec = Spec {
    short: "sp",
    long: "shell perl python tcl ignore-case omit-empty include-root-refs stdin",
    long_val: "count sort format points-at exclude",
    long_opt: "merged no-merged contains no-contains",
    ..SPEC
};
const GIT_BRANCH: Spec = Spec {
    short: "dDfmMcClarvqit",
    short_val: "u",
    long: "delete force move copy list all remotes verbose quiet show-current no-track \
           unset-upstream edit-description create-reflog no-color no-column no-abbrev \
           ignore-case omit-empty recurse-submodules",
    long_val: "set-upstream-to points-at sort format",
    long_opt: "track contains no-contains merged no-merged color column abbrev",
    ..SPEC
};
const GIT_TAG: Spec = Spec {
    short: "asfdvlie",
    short_val: "umF",
    short_opt: "n",
    long: "annotate sign no-sign force delete verify list ignore-case omit-empty no-column \
           edit no-edit create-reflog",
    long_val: "local-user sort message file cleanup format trailer",
    long_opt: "color column contains no-contains merged no-merged points-at",
    ..SPEC
};
const GIT_PUSH: Spec = Spec {
    short: "nduqfv46",
    short_val: "o",
    long: "all branches mirror tags follow-tags no-follow-tags atomic no-atomic dry-run \
           porcelain delete prune no-prune force no-force-with-lease force-if-includes \
           no-force-if-includes set-upstream thin no-thin quiet verbose progress no-progress \
           no-recurse-submodules verify no-verify ipv4 ipv6 no-signed",
    long_val: "repo push-option recurse-submodules",
    long_opt: "force-with-lease signed",
    deny: "receive-pack exec",
    ..SPEC
};
const GIT_PULL: Spec = Spec {
    short: "renfkpqtav46",
    short_val: "sXjo",
    short_opt: "S",
    long: "no-rebase ff no-ff ff-only squash no-squash commit no-commit edit no-edit stat \
           no-stat summary no-summary no-log signoff no-signoff verify no-verify autostash \
           no-autostash allow-unrelated-histories all append unshallow update-shallow force \
           keep prune no-tags tags no-recurse-submodules quiet verbose progress \
           no-progress ipv4 ipv6 verify-signatures no-verify-signatures no-gpg-sign",
    long_val: "cleanup strategy strategy-option depth deepen shallow-since shallow-exclude \
               jobs server-option",
    long_opt: "rebase log gpg-sign recurse-submodules",
    deny: "upload-pack",
    ..SPEC
};
const GIT_CHECKOUT: Spec = Spec {
    short: "qftlmp",
    short_val: "bB",
    long: "quiet progress no-progress force ours theirs no-track guess no-guess detach \
           ignore-skip-worktree-bits merge patch ignore-other-worktrees overwrite-ignore \
           no-overwrite-ignore recurse-submodules no-recurse-submodules overlay no-overlay \
           pathspec-file-nul",
    long_val: "orphan conflict pathspec-from-file",
    long_opt: "track",
    ..SPEC
};
const GIT_SWITCH: Spec = Spec {
    short: "dfmqt",
    short_val: "cC",
    long: "detach guess no-guess force discard-changes merge quiet progress no-progress \
           no-track ignore-other-worktrees recurse-submodules no-recurse-submodules",
    long_val: "create force-create conflict orphan",
    long_opt: "track",
    ..SPEC
};
const GIT_RESTORE: Spec = Spec {
    short: "pWSqm",
    short_val: "s",
    long: "patch worktree staged quiet progress no-progress ours theirs merge ignore-unmerged \
           ignore-skip-worktree-bits recurse-submodules no-recurse-submodules overlay \
           no-overlay pathspec-file-nul",
    long_val: "source conflict pathspec-from-file",
    ..SPEC
};
const GIT_RESET: Spec = Spec {
    short: "qpN",
    long: "soft mixed hard merge keep quiet no-quiet refresh no-refresh patch intent-to-add \
           no-recurse-submodules pathspec-file-nul",
    long_val: "pathspec-from-file",
    long_opt: "recurse-submodules",
    ..SPEC
};
const GIT_CLEAN: Spec = Spec {
    short: "dfinqxX",
    short_val: "e",
    long: "force interactive dry-run quiet",
    long_val: "exclude",
    ..SPEC
};
const GIT_STASH: Spec = Spec {
    short: "pkSuaq",
    short_val: "m",
    long: "patch keep-index no-keep-index staged include-untracked all quiet index \
           pathspec-file-nul",
    long_val: "message pathspec-from-file",
    ..SPEC
};
const GIT_WORKTREE: Spec = Spec {
    short: "fdqvz",
    short_val: "bB",
    long: "force detach checkout no-checkout lock orphan track no-track guess-remote \
           no-guess-remote quiet porcelain verbose null relative-paths no-relative-paths",
    long_val: "reason expire",
    ..SPEC
};
const GIT_CONFIG: Spec = Spec {
    short: "lez",
    short_val: "f",
    long: "global system local worktree get get-all get-regexp get-urlmatch replace-all add \
           unset unset-all rename-section remove-section list edit bool int bool-or-int path \
           expiry-date no-type null name-only show-origin show-scope get-color get-colorbool \
           includes no-includes fixed-value all",
    long_val: "file blob type default comment regexp value url",
    ..SPEC
};
const GIT_REMOTE: Spec = Spec {
    short: "vfnp",
    short_val: "tm",
    long: "verbose tags no-tags push add delete all prune dry-run",
    long_opt: "mirror",
    ..SPEC
};
const GIT_ADD: Spec = Spec {
    short: "nvfipeuAN",
    long: "dry-run verbose force interactive patch edit update all no-all ignore-removal \
           no-ignore-removal intent-to-add refresh ignore-errors ignore-missing \
           no-warn-embedded-repo renormalize sparse pathspec-file-nul",
    long_val: "chmod pathspec-from-file",
    ..SPEC
};
const GIT_COMMIT: Spec = Spec {
    short: "apzsneiovq",
    short_val: "CcFmt",
    short_opt: "uS",
    long: "all patch reset-author short branch porcelain long null signoff no-signoff \
           no-verify verify edit no-edit allow-empty allow-empty-message amend \
           no-post-rewrite include only pathspec-file-nul verbose quiet dry-run status \
           no-status no-gpg-sign",
    long_val: "reuse-message reedit-message fixup squash file author date message template \
               trailer cleanup pathspec-from-file",
    long_opt: "untracked-files gpg-sign",
    ..SPEC
};
const GIT_MERGE: Spec = Spec {
    short: "enqv",
    short_val: "sXmF",
    short_opt: "S",
    long: "commit no-commit edit no-edit ff no-ff ff-only no-gpg-sign no-log signoff \
           no-signoff stat no-stat squash no-squash verify no-verify verify-signatures \
           no-verify-signatures quiet verbose progress no-progress autostash no-autostash \
           allow-unrelated-histories rerere-autoupdate no-rerere-autoupdate overwrite-ignore \
           no-overwrite-ignore abort quit continue",
    long_val: "cleanup strategy strategy-option into-name file",
    long_opt: "gpg-sign log",
    ..SPEC
};
const GIT_REBASE: Spec = Spec {
    short: "mqvnirf",
    short_val: "sX",
    short_opt: "SC",
    long: "keep-base apply merge no-keep-empty keep-empty reapply-cherry-picks \
           no-reapply-cherry-picks allow-empty-message skip edit-todo abort quit continue \
           show-current-patch no-gpg-sign quiet verbose stat no-stat no-verify verify \
           ignore-whitespace committer-date-is-author-date ignore-date reset-author-date \
           signoff interactive no-rebase-merges root autosquash no-autosquash autostash \
           no-autostash reschedule-failed-exec no-reschedule-failed-exec update-refs \
           no-update-refs no-fork-point no-ff force-rebase",
    long_val: "onto empty strategy strategy-option whitespace",
    long_opt: "gpg-sign rebase-merges fork-point",
    deny: "exec",
    ..SPEC
};
const GIT_PICK: Spec = Spec {
    short: "ensx",
    short_val: "mX",
    short_opt: "S",
    long: "edit no-edit no-commit signoff no-gpg-sign ff allow-empty allow-empty-message \
           keep-redundant-commits rerere-autoupdate no-rerere-autoupdate continue skip quit \
           abort reference",
    long_val: "cleanup mainline empty strategy strategy-option",
    long_opt: "gpg-sign",
    ..SPEC
};
const GIT_INIT: Spec = Spec {
    short: "q",
    short_val: "b",
    long: "quiet bare",
    long_val: "object-format ref-format separate-git-dir initial-branch",
    long_opt: "shared",
    deny: "template",
    ..SPEC
};
const GIT_CLONE: Spec = Spec {
    short: "lsqvn",
    short_val: "obj",
    long: "local no-hardlinks shared dissociate quiet verbose progress no-progress \
           no-checkout bare mirror single-branch no-single-branch no-tags tags \
           no-recurse-submodules shallow-submodules no-shallow-submodules remote-submodules \
           no-remote-submodules also-filter-submodules sparse reject-shallow \
           no-reject-shallow",
    long_val: "server-option origin branch revision reference reference-if-able depth \
               shallow-since shallow-exclude jobs separate-git-dir filter bundle-uri \
               ref-format",
    long_opt: "recurse-submodules",
    deny: "config upload-pack template",
    ..SPEC
};
const GIT_MV: Spec = Spec {
    short: "fknv",
    long: "force dry-run verbose sparse",
    ..SPEC
};
const GIT_RM: Spec = Spec {
    short: "fnrq",
    long: "force dry-run quiet cached ignore-unmatch sparse pathspec-file-nul",
    long_val: "pathspec-from-file",
    ..SPEC
};
const GIT_SUBMODULE: Spec = Spec {
    short: "qfN",
    short_val: "bnj",
    long: "quiet init remote no-fetch rebase merge checkout force recursive progress \
           recommend-shallow no-recommend-shallow single-branch no-single-branch cached files \
           for-status all default no-recurse-submodules",
    long_val: "depth jobs reference filter branch summary-limit name",
    ..SPEC
};
const GIT_HELP: Spec = Spec {
    short: "agcimw",
    long: "all guides config info man web user-interfaces developer-interfaces verbose \
           no-verbose external-commands no-external-commands aliases no-aliases \
           build-options",
    ..SPEC
};

const GIT_UNKNOWN: Rule = (Unclassified, "git option or argument not in the known list");

/// git global options (round 5, item 9): options that pick another repository, work tree,
/// configuration or program directory (`-C`, `--git-dir`, `--work-tree`, `--bare`, `-c`,
/// `--config-env`, `--exec-path`, `--super-prefix`) are `unclassified`; git then reads that
/// repository's configuration, which may run programs.
fn git_rule(args: &[String], ctx: &mut Ctx, out: &mut Out) -> Rule {
    out.runs_git = true;
    let mut audited = true;
    let rule = git_rule_inner(args, ctx, out, &mut audited);
    if !audited && rule.0 < ConfigWrite {
        (Unclassified, "git global option outside the audited list")
    } else {
        rule
    }
}

/// Round 9 (audit): git global options that change nothing outside the repository
/// (`-p` / `--paginate` run the pager, `--list-cmds` reads `PATH` directories and
/// `--namespace` is not audited).
const GIT_GLOBAL: &[&str] = &[
    "--no-pager",
    "-P",
    "--no-optional-locks",
    "--no-advice",
    "--literal-pathspecs",
    "--glob-pathspecs",
    "--noglob-pathspecs",
    "--icase-pathspecs",
    "--no-replace-objects",
    "--no-lazy-fetch",
];

fn git_rule_inner(args: &[String], ctx: &mut Ctx, out: &mut Out, audited: &mut bool) -> Rule {
    let mut k = 0;
    while let Some(a) = args.get(k) {
        match a.as_str() {
            "-C" | "--bare" => return (Unclassified, "git selects another repository"),
            "-c" => return (Unclassified, "git -c configuration override"),
            s if s.starts_with("--git-dir")
                || s.starts_with("--work-tree")
                || s.starts_with("--super-prefix") =>
            {
                return (Unclassified, "git selects another repository")
            }
            s if s.starts_with("--config-env") => {
                return (Unclassified, "git -c configuration override")
            }
            s if s.starts_with("--exec-path") => {
                return (
                    Unclassified,
                    "git --exec-path changes the programs git runs",
                )
            }
            "--namespace" => {
                *audited = false;
                k += 2
            }
            s if GIT_GLOBAL.contains(&s) => k += 1,
            "-p" | "--paginate" => {
                *audited = false;
                k += 1
            }
            "--version" | "--help" | "-h" | "-v" => {
                return (Unclassified, "git help is not in the exact table")
            }
            s if s.starts_with("--namespace=") || s.starts_with("--list-cmds=") => {
                *audited = false;
                k += 1
            }
            s if s.starts_with('-') => return (Unclassified, "unknown git option"),
            _ => break,
        }
    }
    let Some(sub) = args.get(k) else {
        return (Unclassified, "git help is not in the exact table");
    };
    let rest = &args[k + 1..];
    // Options that make git run another program (any subcommand).
    if has_long(
        rest,
        &["--upload-pack", "--receive-pack", "--exec", "--extcmd"],
    ) {
        return (Unclassified, "git option that runs a program");
    }
    // Round 7 (B3): ref deletions and forced resets that the per-subcommand rules below do
    // not single out.
    if let Some(why) = git_ref_rewrite(sub, rest) {
        return (DestructiveCommand, why);
    }
    let rule = git_sub(sub, rest, ctx, out);
    // Round 7: `read_only` only for `status`, `diff`, `log` and `show` (without `--no-index`,
    // which reads paths outside the repository); every other change to git state below
    // `git_push` (`add`, `rm`, `mv`, `commit`, `branch`, `remote`, `pull`, `fetch`, ...) is
    // `unclassified`. `git config` writes stay `config_write`; pushes, ref deletions and
    // history rewrites keep their class.
    let read = matches!(sub.as_str(), "status" | "diff" | "log" | "show")
        && !rest.iter().any(|a| a.starts_with("--no-index"));
    match rule.0 {
        // Round 10 (B2): kept only when the workspace root is the repository.
        ReadOnly if read => {
            out.git_check(ctx);
            rule
        }
        ConfigWrite if sub == "config" => rule,
        c if c >= GitPush => rule,
        _ => (Unclassified, "git subcommand not in the exact table"),
    }
}

/// Round 7 (B3): `git worktree add -B|-f`, `git remote prune`, `git remote update -p`,
/// `git pull|fetch --prune` (`-p`, `-P`, `--prune-tags`) and `git submodule update
/// --force|--rebase` delete or reset refs (or discard submodule changes).
fn git_ref_rewrite(sub: &str, rest: &[String]) -> Option<&'static str> {
    let first = rest
        .iter()
        .find(|a| !a.starts_with('-'))
        .map(String::as_str);
    let short = |letters: &[char]| {
        rest.iter().any(|a| {
            a.starts_with('-')
                && !a.starts_with("--")
                && a[1..].chars().any(|c| letters.contains(&c))
        })
    };
    let long = |names: &[&str]| {
        rest.iter().any(|a| {
            names
                .iter()
                .any(|n| a == n || a.starts_with(&format!("{n}=")))
        })
    };
    match (sub, first) {
        ("worktree", Some("add")) if short(&['B', 'f']) || long(&["--force"]) => {
            Some("git worktree add -B or --force resets a branch")
        }
        ("remote", Some("prune")) => Some("git remote prune deletes remote-tracking refs"),
        ("remote", Some("update")) if short(&['p']) || long(&["--prune"]) => {
            Some("git remote update --prune deletes remote-tracking refs")
        }
        ("pull" | "fetch", _) if short(&['p', 'P']) || long(&["--prune", "--prune-tags"]) => {
            Some("git pull or fetch --prune deletes refs")
        }
        ("submodule", Some("update")) if short(&['f']) || long(&["--force", "--rebase"]) => {
            Some("git submodule update --force or --rebase discards or rewrites commits")
        }
        _ => None,
    }
}

/// `rule` when `rest` parses with `spec`, otherwise [`GIT_UNKNOWN`].
fn git_known(rest: &[String], spec: &Spec, rule: Rule) -> Rule {
    match parse_spec(rest, spec) {
        Some(_) => rule,
        None => GIT_UNKNOWN,
    }
}

fn git_sub(sub: &str, rest: &[String], ctx: &mut Ctx, out: &mut Out) -> Rule {
    let read = (ReadOnly, "git read");
    let Some(p) = (match sub {
        "log" | "show" | "diff" => parse_spec(rest, &GIT_READ),
        "rev-list" | "whatchanged" => parse_spec(rest, &GIT_LOG),
        "status" => parse_spec(rest, &GIT_STATUS),
        "push" => parse_spec(rest, &GIT_PUSH),
        "branch" => parse_spec(rest, &GIT_BRANCH),
        "tag" => parse_spec(rest, &GIT_TAG),
        // Round 6 (B4): only `git fetch` and `git fetch <remote>`.
        "fetch" => return git_fetch(rest),
        "mv" => parse_spec(rest, &GIT_MV),
        "checkout" => parse_spec(rest, &GIT_CHECKOUT),
        "switch" => parse_spec(rest, &GIT_SWITCH),
        "restore" => parse_spec(rest, &GIT_RESTORE),
        "reset" => parse_spec(rest, &GIT_RESET),
        "clean" => parse_spec(rest, &GIT_CLEAN),
        "config" => parse_spec(rest, &GIT_CONFIG),
        "remote" => parse_spec(rest, &GIT_REMOTE),
        "clone" => parse_spec(rest, &GIT_CLONE),
        "rm" => parse_spec(rest, &GIT_RM),
        "submodule" => parse_spec(rest, &GIT_SUBMODULE),
        "worktree" => parse_spec(rest, &GIT_WORKTREE),
        "init" => parse_spec(rest, &GIT_INIT),
        "pull" => parse_spec(rest, &GIT_PULL),
        _ => {
            return git_simple(sub, rest);
        }
    }) else {
        return GIT_UNKNOWN;
    };
    let first = p.pos.first().copied();
    match sub {
        "log" | "show" | "diff" | "rev-list" | "whatchanged" => {
            // Round 8 (N4): signature placeholders run gpg; a pretty name that is not built in
            // comes from configuration.
            if p.values(&["format", "pretty"])
                .iter()
                .any(|f| !git_pretty_ok(f))
            {
                return (
                    Unclassified,
                    "git format with a signature placeholder or a configured name",
                );
            }
            // Round 8 (B4): without `--`, two positionals may be two paths that git compares
            // with an implied `--no-index` (outside the repository).
            if sub == "diff" && !p.dashdash && p.pos.len() >= 2 {
                return (
                    Unclassified,
                    "git diff with two positionals may compare paths outside the repository",
                );
            }
            // Round 8 (B4): positionals (a revision cannot be told from a path) and file
            // options go to P4-1.
            for a in p.pos.iter().copied().chain(p.values(&["O", "orderfile"])) {
                out.path(ctx, a, PathIntent::Read);
            }
            if let Some(file) = p.value(&["output"]) {
                out.path(ctx, file, PathIntent::Write);
                return (Command, "git --output writes a file");
            }
            read
        }
        "status" => {
            // Round 8 (B4): pathspecs go to P4-1.
            for a in &p.pos {
                out.path(ctx, a, PathIntent::Read);
            }
            read
        }
        "push" => git_push(&p),
        "branch" => git_branch(&p),
        "tag" => {
            if p.has(&["d", "delete"]) {
                (BranchDelete, "git tag -d")
            } else if p.has(&["f", "force"]) {
                (DestructiveCommand, "git tag --force")
            } else if p.pos.is_empty() || p.has(&["l", "list"]) {
                (ReadOnly, "git tag list")
            } else {
                (Command, "git tag create")
            }
        }
        // Round 6: `git mv SRC DST` only. DST may be a directory, so `DST/<name of SRC>` is
        // checked too (`git mv config .git`, `git mv HEAD evil`).
        "mv" => {
            let known = p
                .opts
                .iter()
                .all(|(n, _)| matches!(n.as_str(), "v" | "verbose" | "n" | "dry-run"));
            let [src, dst] = p.pos[..] else {
                return GIT_UNKNOWN;
            };
            if !known || p.dashdash {
                return GIT_UNKNOWN;
            }
            let name = src
                .trim_end_matches(['/', '\\'])
                .rsplit(['/', '\\'])
                .next()
                .unwrap_or(src);
            out.path(ctx, src, PathIntent::Write);
            out.path(ctx, dst, PathIntent::Write);
            out.policy_check(ctx, &join(Some(dst), name), PathIntent::Write);
            (Command, "git mv")
        }
        "pull" => {
            // Round 5 (11): `--rebase` rewrites local commits, and without an explicit
            // `--no-rebase` / `--rebase=false` the `pull.rebase` configuration may choose it.
            let rebase = p
                .opts
                .iter()
                .any(|(n, v)| n == "r" || (n == "rebase" && *v != Some("false")));
            let no_rebase = p
                .opts
                .iter()
                .any(|(n, v)| n == "no-rebase" || (n == "rebase" && *v == Some("false")));
            if p.has(&["f", "force"]) || p.pos.iter().any(|a| a.starts_with('+')) {
                (DestructiveCommand, "git pull --force or +refspec")
            } else if rebase || !no_rebase {
                (DestructiveCommand, "git pull may rebase (rewrites history)")
            } else {
                (Command, "git pull")
            }
        }
        // B9 (round 4): the new repository and a separate git directory are written.
        "init" => {
            if p.pos.len() > 1 {
                return GIT_UNKNOWN;
            }
            for dir in p.pos.iter().copied().chain(p.values(&["separate-git-dir"])) {
                out.path(ctx, dir, PathIntent::Write);
            }
            (Command, "git init")
        }
        "checkout" => git_checkout(&p),
        // Round 6: switching to another commit writes that commit's files (configuration
        // such as `.cargo/config.toml` included). Only `git switch -c NAME` (no start point).
        "switch" => {
            let create_only = p.has(&["c", "create"])
                && p.pos.is_empty()
                && p.opts
                    .iter()
                    .all(|(n, _)| matches!(n.as_str(), "c" | "create" | "q" | "quiet"));
            if create_only {
                (Command, "git switch -c")
            } else {
                (Unclassified, "git switch writes another commit's files")
            }
        }
        "restore" => {
            let staged = p.has(&["S", "staged"]);
            let worktree = p.has(&["W", "worktree"]);
            if staged && !worktree {
                (Command, "git restore --staged")
            } else {
                (DestructiveCommand, "git restore discards changes")
            }
        }
        // Round 5 (11): every reset moves the branch (`--soft`, `--mixed` included).
        "reset" => (DestructiveCommand, "git reset rewrites history"),
        "clean" => {
            if !p.has(&["f", "force"]) && p.has(&["n", "dry-run"]) {
                (Command, "git clean --dry-run")
            } else {
                (DestructiveCommand, "git clean")
            }
        }
        "config" => git_config(&p, ctx, out),
        "remote" => match first {
            None | Some("show" | "get-url") => (ReadOnly, "git remote read"),
            Some("prune" | "update") => (Command, "git remote prune"),
            Some("add" | "rename" | "remove" | "rm" | "set-head" | "set-branches" | "set-url") => {
                (ConfigWrite, "git remote change")
            }
            Some(_) => GIT_UNKNOWN,
        },
        // Round 6: the cloned files (and the repository's configuration) are not visible.
        "clone" => (Unclassified, "git clone writes files that are not visible"),
        "rm" => {
            if p.has(&["r", "f", "force"]) {
                (DestructiveCommand, "git rm -r or --force")
            } else {
                (Command, "git rm")
            }
        }
        "submodule" => match first {
            None | Some("status" | "summary") => (ReadOnly, "git submodule status"),
            Some(
                "init" | "update" | "sync" | "add" | "absorbgitdirs" | "set-branch" | "set-url",
            ) => (Command, "git submodule"),
            Some(_) => (
                Unclassified,
                "git submodule subcommand not in the known list",
            ),
        },
        "worktree" => match first {
            Some("remove" | "prune") => (WorktreeRemove, "git worktree remove"),
            Some("list") | None => (ReadOnly, "git worktree list"),
            // B9 (round 4): `add <path> [<commit-ish>]` and `move <worktree> <new-path>` write
            // the new path.
            Some("add") => match p.pos.get(1) {
                Some(path) if p.pos.len() <= 3 => {
                    out.path(ctx, path, PathIntent::Write);
                    (Command, "git worktree add")
                }
                _ => GIT_UNKNOWN,
            },
            Some("move") => match (p.pos.get(1), p.pos.get(2)) {
                (Some(from), Some(to)) if p.pos.len() == 3 => {
                    out.path(ctx, from, PathIntent::Write);
                    out.path(ctx, to, PathIntent::Write);
                    (Command, "git worktree move")
                }
                _ => GIT_UNKNOWN,
            },
            Some("lock" | "unlock" | "repair") => (Command, "git worktree"),
            Some(_) => GIT_UNKNOWN,
        },
        _ => GIT_UNKNOWN,
    }
}

/// Subcommands without a class that depends on their options.
fn git_simple(sub: &str, rest: &[String]) -> Rule {
    let read = (ReadOnly, "git read");
    let command = (Command, "git command");
    match sub {
        "shortlog" => git_known(rest, &GIT_SHORTLOG, read),
        "blame" | "annotate" => git_known(rest, &GIT_BLAME, read),
        "rev-parse" => git_known(rest, &GIT_REV_PARSE, read),
        "ls-files" => git_known(rest, &GIT_LS_FILES, read),
        "grep" => git_known(rest, &GIT_GREP, read),
        "describe" => git_known(rest, &GIT_DESCRIBE, read),
        "ls-tree" => git_known(rest, &GIT_LS_TREE, read),
        "cat-file" => git_known(rest, &GIT_CAT_FILE, read),
        "merge-base" => git_known(rest, &GIT_MERGE_BASE, read),
        "show-ref" => git_known(rest, &GIT_SHOW_REF, read),
        "for-each-ref" => git_known(rest, &GIT_FOR_EACH_REF, read),
        "help" | "version" => git_known(rest, &GIT_HELP, (ReadOnly, "git help")),
        "add" => git_known(rest, &GIT_ADD, command),
        "commit" => match parse_spec(rest, &GIT_COMMIT) {
            // Round 5 (11): `--amend` replaces the last commit.
            Some(p) if p.has(&["amend"]) => (DestructiveCommand, "git commit --amend"),
            Some(_) => command,
            None => GIT_UNKNOWN,
        },
        "merge" => git_known(rest, &GIT_MERGE, command),
        // Round 5 (11): history rewrites.
        "rebase" => git_known(
            rest,
            &GIT_REBASE,
            (DestructiveCommand, "git rebase rewrites history"),
        ),
        "replace" => (DestructiveCommand, "git replace rewrites history"),
        "cherry-pick" | "revert" => git_known(rest, &GIT_PICK, command),
        "stash" => git_stash(rest),
        "reflog" => match rest.first().map(String::as_str) {
            Some("expire" | "delete" | "drop") => (DestructiveCommand, "git reflog expire"),
            Some("list" | "exists") => read,
            Some("show") => git_known(&rest[1..], &GIT_LOG, read),
            _ => git_known(rest, &GIT_LOG, read),
        },
        "filter-branch" | "filter-repo" => (DestructiveCommand, "git history rewrite"),
        "prune" => (DestructiveCommand, "git prune"),
        "update-ref" => (DestructiveCommand, "git update-ref rewrites refs"),
        "bisect" if rest.first().is_some_and(|a| a == "run") => (Unclassified, "git bisect run"),
        // Read-only subcommands without an option list: only without options.
        s if GIT_PLAIN_READ.contains(&s) => {
            if rest.iter().any(|a| a.starts_with('-')) {
                GIT_UNKNOWN
            } else {
                read
            }
        }
        // Round 4: any other subcommand (an alias, `apply`, `am`, `bundle`, `credential`,
        // `difftool`, `gc`, `notes`, `remote-ext`, ...) is not in the positive list.
        _ => (
            Unclassified,
            "git subcommand not in the known list (may be an alias or run a program)",
        ),
    }
}

fn git_stash(rest: &[String]) -> Rule {
    let (sub, args) = match rest.first() {
        Some(a) if !a.starts_with('-') => (a.as_str(), &rest[1..]),
        _ => ("push", rest),
    };
    match sub {
        "list" | "show" => git_known(args, &GIT_LOG, (ReadOnly, "git stash list")),
        "drop" | "clear" => (DestructiveCommand, "git stash drop"),
        "push" | "save" | "pop" | "apply" | "branch" | "create" | "store" => {
            git_known(args, &GIT_STASH, (Command, "git stash"))
        }
        _ => GIT_UNKNOWN,
    }
}

/// Round 9 (B4): the `--format` / `--pretty` values allowed: built-in names only. A format
/// string (`%`, `format:`, `tformat:`) may hold signature placeholders (`%G`, `%+G`, `%-G`,
/// which run gpg); any other name is read from configuration. `email` and `mboxrd` (patch
/// mail formats) are left out.
const GIT_PRETTY_NAMES: &[&str] = &[
    "oneline",
    "short",
    "medium",
    "full",
    "fuller",
    "reference",
    "raw",
];

fn git_pretty_ok(v: &str) -> bool {
    GIT_PRETTY_NAMES.contains(&v)
}

/// Round 8 (N10): a plain remote name (not a URL, a path or `user@host:path`).
fn plain_remote(r: &str) -> bool {
    !r.is_empty()
        && !r.starts_with(['-', '.'])
        && r.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

/// Characters of a push repository or refspec argument this reader understands (round 6: no
/// `*` refspec wildcard).
fn plain_refspec(a: &str) -> bool {
    a.chars()
        .all(|c| c.is_ascii_alphanumeric() || "._/-@{}~^:+".contains(c))
}

/// `git fetch` or `git fetch <remote>` (round 6, B4): no options (`--prune`, `--prune-tags`,
/// `--refmap`, `--force`, ...) and no refspec. It writes objects, `FETCH_HEAD` and
/// remote-tracking refs (`command`).
fn git_fetch(rest: &[String]) -> Rule {
    let remote = |r: &str| {
        !r.is_empty()
            && !r.starts_with('-')
            && r.chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
    };
    match rest {
        [] => (Command, "git fetch"),
        [r] if remote(r) => (Command, "git fetch"),
        _ => (Unclassified, "git fetch other than `git fetch [remote]`"),
    }
}

fn git_push(p: &Parsed) -> Rule {
    // Round 8 (N10): the repository is a plain remote name (`--repo` and the first positional).
    if p.dashdash {
        return (Unclassified, "git push with --");
    }
    if !p
        .values(&["repo"])
        .into_iter()
        .chain(p.pos.first().copied())
        .all(plain_remote)
    {
        return (Unclassified, "git push to a URL or a path");
    }
    let mut rule = (GitPush, "git push");
    if p.has(&[
        "f",
        "force",
        "force-with-lease",
        "force-if-includes",
        "mirror",
    ]) {
        rule = max(rule, (ForcePush, "git push --force"));
    }
    if p.has(&["d", "delete", "prune"]) {
        rule = max(rule, (BranchDelete, "git push --delete"));
    }
    for a in p.pos.iter().copied().chain(p.values(&["repo"])) {
        if !plain_refspec(a) {
            return (Unclassified, "git push argument not understood");
        }
        if a.starts_with('+') {
            rule = max(rule, (ForcePush, "git push +refspec"));
        } else if a.starts_with(':') {
            rule = max(rule, (BranchDelete, "git push :refspec"));
        }
    }
    rule
}

fn git_branch(p: &Parsed) -> Rule {
    if p.has(&["d", "D", "delete"]) {
        return (BranchDelete, "git branch -d");
    }
    if p.has(&["f", "force", "M", "C"]) {
        return (DestructiveCommand, "git branch --force");
    }
    if p.has(&[
        "m",
        "c",
        "u",
        "t",
        "move",
        "copy",
        "set-upstream-to",
        "unset-upstream",
        "edit-description",
        "track",
        "no-track",
        "create-reflog",
    ]) {
        return (Command, "git branch change");
    }
    let lists = p.has(&[
        "a",
        "r",
        "l",
        "v",
        "list",
        "all",
        "remotes",
        "contains",
        "no-contains",
        "merged",
        "no-merged",
        "points-at",
        "show-current",
        "format",
        "sort",
    ]);
    if !p.pos.is_empty() && !lists {
        (Command, "git branch create")
    } else {
        (ReadOnly, "git branch list")
    }
}

/// `git checkout`: switching to a new branch (`-b`, `--orphan`, `--detach`, `--track`, at most
/// one start point) is `command`; anything that names a tree-ish or pathspec may overwrite
/// files (`git checkout main` cannot be told apart from `git checkout <file>`), so it is
/// `destructive_command`.
fn git_checkout(p: &Parsed) -> Rule {
    let overwrites = p.dashdash
        || p.has(&[
            "f",
            "force",
            "B",
            "ours",
            "theirs",
            "m",
            "merge",
            "p",
            "patch",
            "conflict",
            "pathspec-from-file",
        ]);
    if overwrites {
        return (DestructiveCommand, "git checkout discards changes");
    }
    // Round 6: a new branch at the current commit only (a start point writes its files).
    if p.has(&["b"]) && p.pos.is_empty() && !p.has(&["orphan", "detach", "t", "track"]) {
        return (Command, "git checkout new branch");
    }
    if p.pos.is_empty() {
        (Command, "git checkout")
    } else {
        (DestructiveCommand, "git checkout of a tree-ish or pathspec")
    }
}

fn git_config(p: &Parsed, ctx: &Ctx, out: &mut Out) -> Rule {
    let first = p.pos.first().copied();
    let writes = p.has(&[
        "unset",
        "unset-all",
        "add",
        "replace-all",
        "rename-section",
        "remove-section",
        "e",
        "edit",
    ]) || matches!(
        first,
        Some("set" | "unset" | "rename-section" | "remove-section" | "edit")
    );
    let reads = p.has(&[
        "get",
        "get-all",
        "get-regexp",
        "get-urlmatch",
        "get-color",
        "get-colorbool",
        "list",
        "l",
    ]) || matches!(first, Some("get" | "list"))
        // `git config <key>`: one name with a dot and no value reads it.
        || (p.pos.len() == 1 && first.is_some_and(|k| k.contains('.')));
    let intent = if !writes && reads {
        PathIntent::Read
    } else {
        PathIntent::Write
    };
    for file in p.values(&["f", "file"]) {
        out.path(ctx, file, intent);
    }
    if !writes && reads {
        (ReadOnly, "git config read")
    } else {
        (ConfigWrite, "git config write")
    }
}

// ---- GitHub CLI -----------------------------------------------------------------------------

const GH_UNKNOWN: Rule = (Unclassified, "gh option or command not in the known list");

/// gh (pflag) options of one command plus `-R/--repo` and `-h/--help`; no abbreviations.
fn gh_opts<'a>(
    args: &'a [String],
    short: &str,
    short_val: &str,
    long: &str,
    long_val: &str,
) -> Option<Parsed<'a>> {
    let short = format!("{short}h");
    let short_val = format!("{short_val}R");
    let long = format!("{long} help");
    let long_val = format!("{long_val} repo");
    parse_spec(
        args,
        &Spec {
            short: &short,
            short_val: &short_val,
            long: &long,
            long_val: &long_val,
            abbrev: false,
            ..SPEC
        },
    )
}

/// Round 8 (B6): gh usages that read or upload local files (`--body-file`, `--input`,
/// `--notes-file`, `--template`, `--recover`, `-F`, `-T`, `@file` values, release assets,
/// `ssh-key|gpg-key add`) and the `gist`, `codespace` and `attestation` groups are
/// `unclassified`. (pflag has no abbreviations.)
fn gh_reads_local_files(args: &[String]) -> Option<&'static str> {
    let group = args.first().map(String::as_str)?;
    let cmd = args.get(1).map(String::as_str);
    if matches!(group, "gist" | "codespace" | "cs" | "attestation") {
        return Some("gh gist, codespace and attestation are not in the exact table");
    }
    if matches!(
        (group, cmd),
        ("ssh-key" | "gpg-key", Some("add")) | ("release", Some("upload"))
    ) {
        return Some("gh uploads a local file");
    }
    for a in args {
        if let Some(long) = a.strip_prefix("--") {
            let name = long.split('=').next().unwrap_or(long);
            if matches!(
                name,
                "body-file" | "input" | "notes-file" | "template" | "recover"
            ) {
                return Some("gh reads a local file");
            }
        } else if a.starts_with('-') && a[1..].contains(['F', 'T']) {
            return Some("gh reads a local file");
        }
        if a.starts_with('@') || a.contains("=@") {
            return Some("gh value read from a local file");
        }
    }
    None
}

fn gh_rule(args: &[String], ctx: &mut Ctx, out: &mut Out) -> Rule {
    let Some(group) = args.first().map(String::as_str) else {
        return (ReadOnly, "gh help");
    };
    if group.starts_with('-') {
        return if args.len() == 1 && matches!(group, "--help" | "-h" | "--version") {
            (ReadOnly, "gh help")
        } else {
            GH_UNKNOWN
        };
    }
    if let Some(why) = gh_reads_local_files(args) {
        return (Unclassified, why);
    }
    let read = (ReadOnly, "gh read");
    match group {
        "api" => return gh_api(&args[1..], ctx, out),
        "search" | "status" | "help" | "version" | "completion" => return read,
        "browse" => return (Command, "gh browse"),
        _ => {}
    }
    let cmd = args
        .get(1)
        .map(String::as_str)
        .filter(|c| !c.starts_with('-'));
    let after = if cmd.is_some() {
        &args[2..]
    } else {
        &args[1..]
    };
    let opts = |short: &str, short_val: &str, long: &str, long_val: &str| {
        gh_opts(after, short, short_val, long, long_val)
    };
    const OUT: &str = "json jq template";
    let parsed = match (group, cmd) {
        ("pr", Some("view")) => opts("cw", "qt", "comments web", OUT),
        ("pr", Some("list")) => opts(
            "dw",
            "AaBHlLSsqt",
            "draft web",
            "author app assignee base head label limit search state json jq template",
        ),
        ("pr", Some("checks")) => opts(
            "w",
            "iqt",
            "fail-fast required watch web",
            "interval json jq template",
        ),
        ("pr", Some("diff")) => opts("w", "", "name-only patch web", "color"),
        ("pr", Some("status")) => opts("c", "qt", "conflict-status", OUT),
        ("pr", Some("create")) => opts(
            "dfew",
            "aBbFHlmprTt",
            "draft dry-run editor fill fill-first fill-verbose no-maintainer-edit web",
            "assignee base body body-file head label milestone project recover reviewer \
             template title",
        ),
        ("pr", Some("edit")) => opts(
            "",
            "BbFmt",
            "remove-milestone",
            "add-assignee add-label add-project add-reviewer base body body-file milestone \
             remove-assignee remove-label remove-project remove-reviewer title",
        ),
        ("pr" | "issue", Some("comment")) => opts(
            "ew",
            "bF",
            "create-if-none delete-last edit-last editor yes web",
            "body body-file",
        ),
        ("pr", Some("close")) => opts("d", "c", "delete-branch", "comment"),
        ("pr" | "issue", Some("reopen")) => opts("", "c", "", "comment"),
        ("pr", Some("ready")) => opts("", "", "undo", ""),
        ("pr", Some("review")) => opts(
            "acr",
            "bF",
            "approve comment request-changes",
            "body body-file",
        ),
        ("pr", Some("merge")) => opts(
            "dmrs",
            "AbFt",
            "admin auto delete-branch disable-auto merge rebase squash",
            "author-email body body-file match-head-commit subject",
        ),
        ("pr", Some("checkout")) => opts("f", "b", "detach force recurse-submodules", "branch"),
        ("issue", Some("view")) => opts("cw", "qt", "comments web", OUT),
        ("issue", Some("list")) => opts(
            "w",
            "aAlLmSsqt",
            "web",
            "app assignee author label limit mention milestone search state json jq template",
        ),
        ("issue", Some("status")) => opts("", "qt", "", OUT),
        ("issue", Some("create")) => opts(
            "ew",
            "abFlmpTt",
            "editor web",
            "assignee body body-file label milestone project recover template title",
        ),
        ("issue", Some("close")) => opts("", "cr", "", "comment reason duplicate-of"),
        ("issue", Some("edit")) => opts(
            "",
            "bFmt",
            "remove-milestone",
            "add-assignee add-label add-project body body-file milestone remove-assignee \
             remove-label remove-project title",
        ),
        ("issue" | "repo", Some("delete")) => opts("", "", "yes", ""),
        ("repo", Some("view")) => opts("w", "bqt", "web", "branch json jq template"),
        ("repo", Some("list")) => opts(
            "",
            "lLqt",
            "archived fork no-archived source",
            "language limit topic visibility json jq template",
        ),
        ("repo", Some("clone")) => opts("", "u", "no-upstream", "upstream-remote-name"),
        ("repo", Some("sync")) => opts("", "bs", "force", "branch source"),
        ("run", Some("view")) => opts(
            "vw",
            "ajqt",
            "exit-status log log-failed verbose web",
            "attempt job json jq template",
        ),
        ("run", Some("list")) => opts(
            "a",
            "bcesuwLqt",
            "all",
            "branch commit created event limit status user workflow json jq template",
        ),
        ("run", Some("watch")) => opts("", "i", "compact exit-status", "interval"),
        ("run", Some("rerun")) => opts("f", "j", "debug failed", "job"),
        ("run", Some("download")) => opts("", "Dnp", "", "dir name pattern"),
        ("run", Some("cancel")) => opts("", "", "force", ""),
        ("run", Some("delete")) => opts("", "", "", ""),
        ("workflow", Some("view")) => opts("wy", "r", "web yaml", "ref"),
        ("workflow", Some("list")) => opts("a", "Lqt", "all", "limit json jq template"),
        ("workflow", Some("run")) => opts("", "Ffr", "json", "field raw-field ref"),
        ("workflow", Some("enable" | "disable")) => opts("", "", "", ""),
        ("release", Some("view")) => opts("w", "qt", "web", OUT),
        ("release", Some("list")) => opts(
            "",
            "LOqt",
            "exclude-drafts exclude-pre-releases",
            "limit order json jq template",
        ),
        ("release", Some("create")) => opts(
            "dp",
            "nFt",
            "draft fail-on-no-commits generate-notes notes-from-tag prerelease verify-tag \
             latest",
            "discussion-category notes notes-file notes-start-tag target title",
        ),
        ("release", Some("upload")) => opts("", "", "clobber", ""),
        ("release", Some("download")) => opts(
            "",
            "ADOp",
            "clobber skip-existing",
            "archive dir output pattern",
        ),
        ("release", Some("delete")) => opts("y", "", "cleanup-tag yes", ""),
        ("release", Some("delete-asset")) => opts("y", "", "yes", ""),
        ("auth", Some("status")) => opts("at", "h", "active show-token", "hostname"),
        _ => return gh_coarse(group, cmd, after),
    };
    let Some(p) = parsed else {
        return GH_UNKNOWN;
    };
    match (group, cmd.unwrap_or_default()) {
        ("pr", "merge") => (PrMerge, "gh pr merge"),
        ("pr", "close") if p.has(&["d", "delete-branch"]) => {
            (BranchDelete, "gh pr close --delete-branch")
        }
        ("pr", "checkout") if p.has(&["f", "force"]) => {
            (DestructiveCommand, "gh pr checkout --force")
        }
        ("pr", "checkout") => (Command, "gh pr checkout"),
        ("issue" | "repo" | "run", "delete") => (DestructiveCommand, "gh delete"),
        ("pr" | "issue", "view" | "list" | "checks" | "diff" | "status") => read,
        ("pr" | "issue", _) => (PrWrite, "gh pr or issue write"),
        ("release", "delete" | "delete-asset") => (DestructiveCommand, "gh release delete"),
        ("repo", "clone") => {
            if p.dashdash {
                return (Unclassified, "gh repo clone with git clone options");
            }
            if let Some(dir) = p.pos.get(1) {
                out.path(ctx, dir, PathIntent::Write);
            }
            (Command, "gh repo clone")
        }
        ("repo", "sync") if p.has(&["force"]) => (ForcePush, "gh repo sync --force"),
        // Round 6 (B3): the downloaded files are named by the server (archive contents).
        ("run" | "release", "download") => {
            (Unclassified, "gh download writes files named by the server")
        }
        // Round 8 (B6): assets after the tag are local files.
        ("release", "create") if p.pos.len() > 1 => {
            (Unclassified, "gh release create uploads local files")
        }
        ("auth", "status") if p.has(&["t", "show-token"]) => {
            (Unclassified, "gh auth status --show-token")
        }
        (_, "view" | "list" | "watch" | "status") => read,
        _ => (ExternalWrite, "gh write"),
    }
}

/// gh commands without an option list: recognized only without options.
fn gh_coarse(group: &str, cmd: Option<&str>, after: &[String]) -> Rule {
    let read = (ReadOnly, "gh read");
    let rule = match (group, cmd) {
        ("extension" | "ext", Some("exec")) => return (Unclassified, "gh extension exec"),
        ("pr" | "issue", Some(_)) => (PrWrite, "gh pr or issue write"),
        // Round 9: `gh auth token` prints the token (stricter than a configuration write).
        ("auth", Some("token")) => return (Unclassified, "gh auth token prints the token"),
        ("auth", Some(_)) => (ConfigWrite, "gh auth"),
        ("config" | "alias" | "extension" | "ext", Some("get" | "list" | "search" | "browse")) => {
            read
        }
        ("config" | "alias" | "extension" | "ext", Some(_)) => (ConfigWrite, "gh configuration"),
        (
            "label" | "secret" | "variable" | "gist" | "cache" | "ruleset" | "project"
            | "codespace" | "org" | "ssh-key" | "gpg-key" | "attestation",
            Some("view" | "list"),
        ) => read,
        (
            "release" | "run" | "workflow" | "repo" | "label" | "secret" | "variable" | "gist"
            | "cache" | "ruleset" | "project" | "codespace" | "org" | "ssh-key" | "gpg-key"
            | "attestation",
            Some(_),
        ) => (ExternalWrite, "gh write"),
        _ => {
            return (
                Unclassified,
                "unknown gh command (may be an alias or extension)",
            )
        }
    };
    if after.iter().any(|a| a.starts_with('-')) {
        GH_UNKNOWN
    } else {
        rule
    }
}

/// The REST path of a `gh api` endpoint as the server reads it: no scheme and host, query or
/// fragment; percent-escapes decoded; empty and `.` segments dropped, `..` applied; lower case.
fn api_path(endpoint: &str) -> String {
    let lower = endpoint.to_ascii_lowercase();
    let mut e = lower.as_str();
    for scheme in ["https://", "http://"] {
        if let Some(rest) = e.strip_prefix(scheme) {
            e = rest.split_once('/').map_or("", |(_, path)| path);
        }
    }
    let e = e.split(['?', '#']).next().unwrap_or_default();
    let decoded = percent_decode(e).to_ascii_lowercase();
    let mut parts: Vec<&str> = Vec::new();
    for seg in decoded.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            s => parts.push(s),
        }
    }
    parts.join("/")
}

/// Decodes `%XX` escapes once (invalid escapes are kept as typed).
fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let hex = |c: Option<&u8>| c.and_then(|c| (*c as char).to_digit(16));
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' {
            if let (Some(h), Some(l)) = (hex(b.get(i + 1)), hex(b.get(i + 2))) {
                out.push((h * 16 + l) as u8);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// `gh api` (APR-8): a method other than GET, any field or `--input` writes (gh defaults to POST
/// once a field is given); `graphql` writes when the query contains `mutation` or cannot be seen.
fn gh_api(args: &[String], ctx: &mut Ctx, out: &mut Out) -> Rule {
    let Some(p) = gh_opts(
        args,
        "i",
        "XfFHpqt",
        "include paginate slurp silent verbose",
        "method raw-field field header input jq template preview cache hostname",
    ) else {
        return GH_UNKNOWN;
    };
    if p.pos.len() != 1 {
        return (Unclassified, "gh api needs one endpoint");
    }
    let method = p.value(&["X", "method"]);
    let fields = p.values(&["f", "F", "raw-field", "field"]);
    let input = p.value(&["input"]);
    if let Some(file) = input {
        out.path(ctx, file, PathIntent::Read);
    }
    for f in &fields {
        if let Some((_, value)) = f.split_once('=') {
            if let Some(file) = value.strip_prefix('@') {
                out.path(ctx, file, PathIntent::Read);
            }
        }
    }
    let path = api_path(p.pos[0]);
    if path == "graphql" {
        let queries: Vec<&str> = fields
            .iter()
            .filter_map(|f| f.split_once('='))
            .filter(|(key, _)| *key == "query")
            .map(|(_, v)| v)
            .collect();
        if input.is_some() || queries.is_empty() || queries.iter().any(|q| q.starts_with('@')) {
            return (ExternalWrite, "gh api graphql query not visible");
        }
        let named = |m: &str| queries.iter().any(|q| q.contains(m));
        if named("mergePullRequest") || named("enablePullRequestAutoMerge") {
            return (PrMerge, "gh api graphql merges a pull request");
        }
        if named("deleteRepository") {
            return (DestructiveCommand, "gh api graphql deletes a repository");
        }
        if named("deleteRef") {
            return (BranchDelete, "gh api graphql deletes a ref");
        }
        if named("updateRef") || named("updateRefs") {
            return (ForcePush, "gh api graphql updates a ref");
        }
        if queries.iter().any(|q| q.contains("mutation")) {
            return (ExternalWrite, "gh api graphql mutation");
        }
        return (ReadOnly, "gh api graphql query");
    }
    let writes = method.is_some_and(|m| !m.eq_ignore_ascii_case("GET"))
        || !fields.is_empty()
        || input.is_some();
    if !writes {
        return (ReadOnly, "gh api GET");
    }
    let m = method.unwrap_or("POST").to_ascii_uppercase();
    let parts: Vec<&str> = path.split('/').collect();
    if parts.contains(&"pulls") && parts.last() == Some(&"merge") {
        return (PrMerge, "gh api merges a pull request");
    }
    if parts.windows(2).any(|w| w == ["git", "refs"]) {
        if m == "DELETE" {
            return (BranchDelete, "gh api deletes a ref");
        }
        // The body of `--input` is not visible; a `force` field forces the update.
        let forced = input.is_some()
            || fields.iter().any(|f| {
                f.split_once('=')
                    .map_or(*f, |(k, _)| k)
                    .eq_ignore_ascii_case("force")
            });
        if forced {
            return (ForcePush, "gh api forces a ref update");
        }
    }
    if method.is_some_and(|m| !m.eq_ignore_ascii_case("GET")) {
        return (ExternalWrite, "gh api non-GET method");
    }
    (ExternalWrite, "gh api with fields")
}

// ---- network --------------------------------------------------------------------------------

/// A URL this reader understands: `http://` or `https://`, or no scheme (`host[:port]/path`,
/// read as HTTP). `file://`, `ftp://`, `dict://`, ... are not modelled.
fn web_url_ok(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    if let Some((scheme, _)) = lower.split_once("://") {
        return matches!(scheme, "http" | "https");
    }
    match lower.split_once(':') {
        None => true,
        // `host:port/...`
        Some((host, rest)) => !host.contains('/') && rest.starts_with(|c: char| c.is_ascii_digit()),
    }
}

/// `Invoke-RestMethod` / `Invoke-WebRequest`, B10 round 4: parameters from a positive list.
/// Any `-Method` / `-CustomMethod` (`-CM`) is `external_write` (an enum value such as `3` also names a method), as are `-Body`,
/// `-Form` and `-InFile`; `-OutFile` is a written path.
fn ps_web_rule(args: &[String], ctx: &mut Ctx, out: &mut Out) -> Rule {
    const SWITCHES: &str = "usebasicparsing usedefaultcredentials proxyusedefaultcredentials \
         disablekeepalive \
         skipcertificatecheck passthru resume allowunencryptedauthentication skipheadervalidation \
         skiphttperrorcheck preservehttpmethodonredirect preserveauthorizationonredirect nobuffer \
         allowinsecureredirect followrellink";
    const VALUES: &str = "uri method custommethod cm body form infile outfile contenttype \
         headers useragent timeoutsec connectiontimeoutseconds operationtimeoutseconds \
         maximumredirection maximumretrycount retryintervalsec websession sessionvariable sv \
         authentication credential token proxy proxycredential certificate certificatethumbprint \
         transferencoding sslprotocol httpversion maximumfollowrellink responseheadersvariable \
         rhv statuscodevariable scv";
    let unknown = (
        Unclassified,
        "web request parameter or URI not in the known list",
    );
    let Some(p) = parse_ps(args, SWITCHES, VALUES) else {
        return unknown;
    };
    let Some(bound) = bind_ps(&p, &["uri"]) else {
        return unknown;
    };
    let mut rule = (Command, "web request");
    for (name, v) in &bound {
        match *name {
            "uri" if !web_url_ok(v) => return unknown,
            "method" | "custommethod" | "cm" => {
                rule = max(rule, (ExternalWrite, "web request with a method"))
            }
            "body" | "form" => rule = max(rule, (ExternalWrite, "web request sends a body")),
            "infile" => {
                out.path(ctx, v, PathIntent::Read);
                rule = max(rule, (ExternalWrite, "web request sends a file"));
            }
            "outfile" => out.path(ctx, v, PathIntent::Write),
            _ => {}
        }
    }
    rule
}

/// Binds the parsed parameters of a cmdlet: named values as given, and positional arguments to
/// `roles` (in order) that were not named. The path parameters `path`, `literalpath`, `pspath`,
/// `lp` and `filepath` are one role, reported as `path`. `None` when more positional arguments
/// remain than roles (`roles` ending in `"*"` takes any number).
fn bind_ps<'a>(p: &Parsed<'a>, roles: &[&'static str]) -> Option<Vec<(&'static str, &'a str)>> {
    const PATH: &[&str] = &["path", "literalpath", "pspath", "lp", "filepath"];
    let canonical = |n: &str| -> Option<&'static str> {
        if PATH.contains(&n) {
            return Some("path");
        }
        roles
            .iter()
            .copied()
            .chain([
                "method",
                "custommethod",
                "cm",
                "body",
                "form",
                "infile",
                "outfile",
                "destinationpath",
                "outputdirectory",
                "name",
                "value",
                "target",
                "itemtype",
                "type",
                "variable",
            ])
            .find(|r| *r == n)
    };
    let mut bound: Vec<(&'static str, &'a str)> = Vec::new();
    for (n, v) in &p.opts {
        if let (Some(role), Some(v)) = (canonical(n), v) {
            bound.push((role, v));
        }
    }
    let rest_role = roles.last() == Some(&"*");
    let free: Vec<&'static str> = roles
        .iter()
        .copied()
        .filter(|r| *r != "*" && !bound.iter().any(|(b, _)| b == r))
        .collect();
    let mut free = free.into_iter();
    for v in &p.pos {
        match free.next() {
            Some(role) => bound.push((role, v)),
            None if rest_role => bound.push(("*", v)),
            None => return None,
        }
    }
    Some(bound)
}

// ---- files ----------------------------------------------------------------------------------

/// Letters of a cmd switch argument (`/s` → `s`, `/s/q` → `sq`, `/a:-d` → `a`).
fn cmd_switch_letters(a: &str) -> Option<String> {
    let body = a.strip_prefix('/')?;
    let mut letters = String::new();
    for part in body.split('/') {
        let mut chars = part.chars();
        let first = chars.next()?;
        let rest = chars.as_str();
        if !(first.is_ascii_alphabetic() || first == '?')
            || !(rest.is_empty() || rest.starts_with(':'))
        {
            return None;
        }
        letters.push(first.to_ascii_lowercase());
    }
    Some(letters)
}

fn has_glob(a: &str) -> bool {
    a.contains(['*', '?', '['])
}

/// How a file command is read: GNU coreutils, a PowerShell cmdlet, or a cmd builtin.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Reading {
    Gnu,
    Ps,
    Cmd,
}

/// The readings of a file command name in the current dialect. PowerShell aliases (`rm`,
/// `del`, `cp`, `mv`, `ren`, ...) are cmdlets there; `del`, `rd`, `copy`, `move` and `ren`
/// are cmd builtins elsewhere (POSIX shells on Windows hand them to nothing else); `rmdir` in a
/// POSIX shell is read both ways (`rmdir /S build`).
fn readings(name: &str, ctx: &Ctx) -> &'static [Reading] {
    use Reading::*;
    let ps_only = matches!(
        name,
        "remove-item" | "ri" | "copy-item" | "cpi" | "move-item" | "mi" | "rename-item" | "rni"
    );
    if ps_only {
        return &[Ps];
    }
    match (ctx.dialect, name) {
        (_, "unlink" | "rimraf") => &[Gnu],
        (Dialect::PowerShell, _) => &[Ps],
        (Dialect::Posix, "rmdir") => &[Gnu, Cmd],
        (Dialect::Cmd, "rmdir") => &[Cmd],
        (_, "rm" | "cp" | "mv") => &[Gnu],
        _ => &[Cmd],
    }
}

const RM: Spec = Spec {
    short: "fiIrRdv",
    long: "force one-file-system no-preserve-root recursive dir verbose help version",
    long_opt: "interactive preserve-root",
    ..SPEC
};
const RMDIR: Spec = Spec {
    short: "pv",
    long: "parents verbose ignore-fail-on-non-empty help version",
    ..SPEC
};
const UNLINK: Spec = Spec {
    long: "help version",
    ..SPEC
};
const REMOVE_ITEM_SWITCHES: &str = "recurse force";
const REMOVE_ITEM_VALUES: &str = "path literalpath pspath lp filter include exclude credential \
     stream";

fn delete_rule(name: &str, args: &[String], ctx: &mut Ctx, out: &mut Out) -> Rule {
    let rule = delete_once(name, args, ctx, out);
    // B6 (round 4): from `find -exec`, a delete runs once for every file found.
    if ctx.find_exec {
        return max(
            rule,
            (DestructiveCommand, "find -exec deletes every file found"),
        );
    }
    rule
}

fn delete_once(name: &str, args: &[String], ctx: &mut Ctx, out: &mut Out) -> Rule {
    if name == "rimraf" {
        // Round 15: after `--` every word is a path (`rimraf -- -x`), and so is `-`.
        let mut operands = false;
        for a in args {
            if operands || a == "-" || !a.starts_with('-') {
                out.path(ctx, a, PathIntent::Delete);
            } else if a == "--" {
                operands = true;
            }
        }
        return (DestructiveCommand, "rimraf");
    }
    readings(name, ctx)
        .iter()
        .map(|r| match r {
            Reading::Gnu => gnu_delete(name, args, ctx, out),
            Reading::Ps => ps_delete(args, ctx, out),
            Reading::Cmd => cmd_delete(name, args, ctx, out),
        })
        .fold((ReadOnly, "no command"), max)
}

fn gnu_delete(name: &str, args: &[String], ctx: &mut Ctx, out: &mut Out) -> Rule {
    let spec = match name {
        "rm" => &RM,
        "rmdir" => &RMDIR,
        _ => &UNLINK,
    };
    let Some(p) = parse_spec(args, spec) else {
        return (Unclassified, "delete option not in the known list");
    };
    let mut destructive = p.has(&["f", "r", "R", "force", "recursive", "no-preserve-root"]);
    for path in &p.pos {
        destructive |= has_glob(path);
        out.path(ctx, path, PathIntent::Delete);
    }
    if destructive {
        (DestructiveCommand, "recursive, forced or wildcard delete")
    } else {
        (WorkspaceEdit, "delete file")
    }
}

/// `Remove-Item` (and its aliases in PowerShell). Without `-Recurse`, `-Force` or a wildcard,
/// a non-empty directory makes it `destructive_command`; that needs the file system, so the
/// targets are recorded as directory checks.
fn ps_delete(args: &[String], ctx: &mut Ctx, out: &mut Out) -> Rule {
    let Some(p) = parse_ps(args, REMOVE_ITEM_SWITCHES, REMOVE_ITEM_VALUES) else {
        return (Unclassified, "Remove-Item parameter not in the known list");
    };
    let paths: Vec<&str> = p
        .pos
        .iter()
        .copied()
        .chain(p.values(&["path", "literalpath", "pspath", "lp"]))
        .collect();
    if paths.is_empty() {
        return (Unclassified, "Remove-Item prompts for a path");
    }
    let mut destructive = p.has(&["recurse", "force", "filter", "include", "exclude"]);
    for path in &paths {
        destructive |= has_glob(path);
        out.path(ctx, path, PathIntent::Delete);
    }
    if destructive {
        return (DestructiveCommand, "recursive, forced or wildcard delete");
    }
    for path in &paths {
        out.dir_check(ctx, path, true);
    }
    (WorkspaceEdit, "delete file")
}

/// cmd `del` / `erase` (switches `/p /f /s /q /a[:attrs]`) and `rd` / `rmdir` (`/s /q`).
/// `del` on a directory deletes the files in it: every target is a directory check.
fn cmd_delete(name: &str, args: &[String], ctx: &mut Ctx, out: &mut Out) -> Rule {
    let rd = matches!(name, "rd" | "rmdir");
    let allowed = if rd { "sq" } else { "pfsqa" };
    let mut destructive = false;
    let mut paths = Vec::new();
    for a in args {
        if a.starts_with('/') {
            match cmd_switch_letters(a) {
                Some(letters) if letters.chars().all(|c| allowed.contains(c)) => {
                    destructive |= letters.contains('s') || (!rd && letters.contains('q'));
                }
                _ => return (Unclassified, "delete switch not in the known list"),
            }
            continue;
        }
        destructive |= has_glob(a);
        paths.push(a.as_str());
    }
    for path in &paths {
        out.path(ctx, path, PathIntent::Delete);
    }
    if destructive {
        return (DestructiveCommand, "recursive, quiet or wildcard delete");
    }
    if !rd {
        for path in &paths {
            out.dir_check(ctx, path, false);
        }
    }
    (WorkspaceEdit, "delete file")
}

const CP: Spec = Spec {
    short: "abdfiHlLnPpRrsTuvxZ",
    short_val: "St",
    long: "archive attributes-only copy-contents debug force interactive link dereference \
           no-clobber no-dereference parents recursive remove-destination \
           strip-trailing-slashes symbolic-link no-target-directory verbose one-file-system \
           keep-directory-symlink help version",
    long_val: "no-preserve sparse suffix target-directory",
    long_opt: "backup preserve reflink update context",
    ..SPEC
};
const MV: Spec = Spec {
    short: "bfinTuvZ",
    short_val: "St",
    long: "debug exchange force interactive no-clobber no-copy strip-trailing-slashes \
           no-target-directory verbose help version",
    long_val: "suffix target-directory",
    long_opt: "backup update context",
    ..SPEC
};
const COPY_ITEM_SWITCHES: &str = "container force recurse passthru";
const COPY_ITEM_VALUES: &str = "path literalpath pspath lp destination filter include exclude \
     credential fromsession tosession newname";

fn copy_move_rule(
    name: &str,
    args: &[String],
    ctx: &mut Ctx,
    out: &mut Out,
    source: PathIntent,
) -> Rule {
    // perl / util-linux `rename` takes an expression (perl's runs code).
    if name == "rename" && ctx.dialect == Dialect::Posix {
        return (Unclassified, "rename expression");
    }
    readings(name, ctx)
        .iter()
        .map(|r| copy_move_reading(*r, name, args, ctx, out, source))
        .fold((ReadOnly, "no command"), max)
}

fn copy_move_reading(
    reading: Reading,
    name: &str,
    args: &[String],
    ctx: &mut Ctx,
    out: &mut Out,
    source: PathIntent,
) -> Rule {
    let unknown = (Unclassified, "copy or move option not in the known list");
    // (sources, destinations, the last positional is the destination)
    let (mut sources, dests, last_is_dest): (Vec<&str>, Vec<&str>, bool) = match reading {
        Reading::Gnu => {
            let spec = if name == "mv" { &MV } else { &CP };
            let Some(p) = parse_spec(args, spec) else {
                return unknown;
            };
            let target = p.value(&["t", "target-directory"]);
            (
                p.pos.clone(),
                target.into_iter().collect(),
                target.is_none(),
            )
        }
        Reading::Ps => {
            let Some(p) = parse_ps(args, COPY_ITEM_SWITCHES, COPY_ITEM_VALUES) else {
                return unknown;
            };
            let named: Vec<&str> = p.values(&["path", "literalpath", "pspath", "lp"]);
            let dests: Vec<&str> = p.values(&["destination", "newname"]);
            let last_is_dest = dests.is_empty() && (p.pos.len() > 1 || !named.is_empty());
            (
                named.into_iter().chain(p.pos).collect(),
                dests,
                last_is_dest,
            )
        }
        Reading::Cmd => {
            let allowed: &[&str] = match name {
                "copy" => &["/a", "/b", "/d", "/v", "/n", "/y", "/-y", "/z", "/l"],
                "move" => &["/y", "/-y"],
                _ => &[],
            };
            let mut pos = Vec::new();
            for a in args {
                if a.starts_with('/') && a.len() <= 3 {
                    if !allowed.contains(&a.to_ascii_lowercase().as_str()) {
                        return unknown;
                    }
                    continue;
                }
                pos.push(a.as_str());
            }
            (pos, Vec::new(), true)
        }
    };
    let mut dests = dests;
    if last_is_dest && sources.len() > 1 {
        dests.extend(sources.pop());
    }
    for s in sources {
        out.path(ctx, s, source);
    }
    for d in dests {
        out.path(ctx, d, PathIntent::Write);
    }
    (WorkspaceEdit, "copy or move files")
}

const TOUCH: Spec = Spec {
    short: "acmfh",
    short_val: "drt",
    long: "no-create no-dereference help version",
    long_val: "date reference time",
    abbrev: false,
    ..SPEC
};
const MKDIR: Spec = Spec {
    short: "pvZ",
    short_val: "m",
    long: "parents verbose help version",
    long_val: "mode",
    long_opt: "context",
    abbrev: false,
    ..SPEC
};
const TEE: Spec = Spec {
    short: "aip",
    long: "append ignore-interrupts help version",
    long_opt: "output-error",
    abbrev: false,
    ..SPEC
};
const CHMOD: Spec = Spec {
    short: "cfvR",
    long: "changes silent quiet verbose no-preserve-root preserve-root recursive help version",
    long_val: "reference",
    abbrev: false,
    ..SPEC
};
/// `ln`: `-d` / `-F` (hard links to directories) and `-t` are not listed.
const LN: Spec = Spec {
    short: "bfinLPrsTv",
    short_val: "S",
    long: "force interactive logical no-dereference physical relative symbolic \
           no-target-directory verbose help version",
    long_val: "suffix",
    long_opt: "backup",
    abbrev: false,
    ..SPEC
};

/// `touch`, `mkdir` / `md`, `tee`, `chmod` and `ln` (GNU options; PowerShell's `mkdir` / `md`
/// and `tee` are `New-Item -ItemType Directory` and `Tee-Object`, cmd's `md` / `mkdir` take
/// directory names). Every written path goes to P4-1.
fn write_tool_rule(name: &str, args: &[String], ctx: &mut Ctx, out: &mut Out) -> Rule {
    let unknown = (Unclassified, "file command option not in the known list");
    let edit = (WorkspaceEdit, "workspace file edit");
    let ps = ctx.dialect == Dialect::PowerShell;
    let cmd = ctx.dialect == Dialect::Cmd;
    match name {
        "mkdir" | "md" if ps => {
            let Some(p) = parse_ps(args, "force", "path name value credential") else {
                return unknown;
            };
            let Some(bound) = bind_ps(&p, &["path"]) else {
                return unknown;
            };
            let paths: Vec<&str> = bound
                .iter()
                .filter(|(r, _)| *r == "path")
                .map(|(_, v)| *v)
                .collect();
            if paths.is_empty() || paths.iter().any(|d| ps_provider_path(d)) {
                return unknown;
            }
            let name = p.value(&["name"]);
            for dir in paths {
                match name {
                    Some(n) => out.path(ctx, &format!("{dir}/{n}"), PathIntent::Write),
                    None => out.path(ctx, dir, PathIntent::Write),
                }
            }
            edit
        }
        "mkdir" | "md" if cmd => {
            if args.is_empty() || args.iter().any(|a| a.starts_with('/')) {
                return unknown;
            }
            for dir in args {
                out.path(ctx, dir, PathIntent::Write);
            }
            edit
        }
        "md" => unknown,
        "tee" if ps => ps_write_rule("tee-object", args, ctx, out),
        "mkdir" | "tee" | "touch" => {
            let spec = match name {
                "mkdir" => &MKDIR,
                "tee" => &TEE,
                _ => &TOUCH,
            };
            let Some(p) = parse_spec(args, spec) else {
                return unknown;
            };
            if p.pos.is_empty() && name != "tee" {
                return unknown;
            }
            for f in p.values(&["r", "reference"]) {
                out.path(ctx, f, PathIntent::Read);
            }
            for f in &p.pos {
                out.path(ctx, f, PathIntent::Write);
            }
            edit
        }
        "chmod" => {
            let Some(p) = parse_spec(args, &CHMOD) else {
                return unknown;
            };
            let files = if p.has(&["reference"]) {
                &p.pos[..]
            } else {
                p.pos.get(1..).unwrap_or_default()
            };
            if files.is_empty() {
                return unknown;
            }
            for f in p.values(&["reference"]) {
                out.path(ctx, f, PathIntent::Read);
            }
            for f in files {
                out.path(ctx, f, PathIntent::Write);
            }
            edit
        }
        _ => ln_rule(args, ctx, out),
    }
}

/// `ln [options] TARGET LINK` (only this form). The link is written; the target is checked as
/// a read, both from the working directory and from the link's directory (where a relative
/// symbolic link target is resolved), so a link cannot point outside the workspace unseen.
fn ln_rule(args: &[String], ctx: &mut Ctx, out: &mut Out) -> Rule {
    let Some(p) = parse_spec(args, &LN) else {
        return (Unclassified, "ln option not in the known list");
    };
    let [target, link] = p.pos[..] else {
        return (Unclassified, "ln form not modelled");
    };
    out.path(ctx, link, PathIntent::Write);
    link_target(ctx, out, target, link);
    (WorkspaceEdit, "creates a link")
}

/// Checks a link target (B8): as given (from the working directory) and, when relative, from
/// the link's directory and from inside the link (when the link names an existing directory,
/// the link is created in it).
fn link_target(ctx: &Ctx, out: &mut Out, target: &str, link: &str) {
    // Round 5 (9): a link into protected configuration lets later writes reach it.
    out.policy_check(ctx, target, PathIntent::Write);
    out.path(ctx, target, PathIntent::Read);
    if super::is_absolute(target) {
        return;
    }
    if let Some((dir, _)) = link.rsplit_once(['/', '\\']) {
        out.path(ctx, &format!("{dir}/{target}"), PathIntent::Read);
    }
    out.path(ctx, &format!("{link}/{target}"), PathIntent::Read);
}

/// `New-Item` / `ni` (B8, round 4). `-ItemType` (alias `-Type`) may be abbreviated the way the
/// FileSystem provider accepts it; `SymbolicLink`, `Junction` and `HardLink` check `-Value`
/// (alias `-Target`) like `ln`. Other providers (`HKCU:\`, ...) and an unknown item type are
/// `unclassified`.
fn new_item_rule(args: &[String], ctx: &mut Ctx, out: &mut Out) -> Rule {
    let unknown = (
        Unclassified,
        "New-Item parameter or item type not in the known list",
    );
    let Some(p) = parse_ps(
        args,
        "force",
        "path name itemtype type value target credential",
    ) else {
        return unknown;
    };
    let Some(bound) = bind_ps(&p, &["path"]) else {
        return unknown;
    };
    let dirs: Vec<&str> = bound
        .iter()
        .filter(|(r, _)| *r == "path")
        .map(|(_, v)| *v)
        .collect();
    let name = p.value(&["name"]);
    let items: Vec<String> = match (dirs.is_empty(), name) {
        (true, Some(n)) => vec![n.to_owned()],
        (true, None) => return unknown,
        (false, Some(n)) => dirs.iter().map(|d| format!("{d}/{n}")).collect(),
        (false, None) => dirs.iter().map(|d| (*d).to_owned()).collect(),
    };
    if items.iter().any(|i| ps_provider_path(i)) {
        return unknown;
    }
    let kind = p
        .value(&["itemtype", "type"])
        .unwrap_or("file")
        .to_ascii_lowercase();
    let starts = |full: &str| !kind.is_empty() && full.starts_with(kind.as_str());
    let link = if starts("file") || starts("directory") {
        false
    } else if starts("symboliclink") || starts("junction") || starts("hardlink") {
        true
    } else {
        return unknown;
    };
    for item in &items {
        out.path(ctx, item, PathIntent::Write);
    }
    if link {
        let Some(target) = p.value(&["value", "target"]) else {
            return unknown;
        };
        for item in &items {
            link_target(ctx, out, target, item);
        }
        return (WorkspaceEdit, "creates a link");
    }
    (WorkspaceEdit, "workspace file edit")
}

/// PowerShell cmdlets that write files (B9, round 4). `sc` is not here: it is `Set-Content` in
/// Windows PowerShell but `sc.exe` (service control) elsewhere.
const PS_WRITERS: &[&str] = &[
    "set-content",
    "add-content",
    "ac",
    "out-file",
    "tee-object",
    "export-csv",
    "epcsv",
    "export-clixml",
    "start-transcript",
    "expand-archive",
    "compress-archive",
];

/// The file-writing cmdlets of [`PS_WRITERS`]: parameters from a positive list (by exact name
/// or unique prefix, aliases included), the output path (named or positional) is a written
/// path, an archive's source a read one. No output path, or a path on another provider, is
/// `unclassified`.
fn ps_write_rule(name: &str, args: &[String], ctx: &mut Ctx, out: &mut Out) -> Rule {
    let unknown = (
        Unclassified,
        "cmdlet parameter or output not in the known list",
    );
    let (switches, values, roles): (&str, &str, &[&'static str]) = match name {
        "set-content" | "add-content" | "ac" => (
            "passthru force nonewline asbytestream",
            "path literalpath pspath lp value encoding filter include exclude credential stream",
            &["path", "value"],
        ),
        "out-file" => (
            "append force noclobber nonewline",
            "filepath path literalpath pspath lp encoding width inputobject",
            &["path", "encoding"],
        ),
        "tee-object" => (
            "append",
            "filepath literalpath pspath lp inputobject variable encoding",
            &["path"],
        ),
        "export-csv" | "epcsv" => (
            "append force noclobber notypeinformation includetypeinformation useculture \
             noheader nti ito",
            "path literalpath pspath lp delimiter encoding inputobject quotefields usequotes",
            &["path"],
        ),
        "export-clixml" => (
            "force noclobber",
            "path literalpath pspath lp depth encoding inputobject",
            &["path"],
        ),
        "start-transcript" => (
            "append force noclobber includeinvocationheader useminimalheader",
            "path literalpath pspath lp outputdirectory",
            &["path"],
        ),
        "expand-archive" => (
            "force passthru",
            "path literalpath pspath lp destinationpath",
            &["path", "destinationpath"],
        ),
        _ => (
            "update force passthru",
            "path literalpath pspath lp destinationpath compressionlevel",
            &["path", "destinationpath"],
        ),
    };
    let Some(p) = parse_ps(args, switches, values) else {
        return unknown;
    };
    let Some(bound) = bind_ps(&p, roles) else {
        return unknown;
    };
    // Round 5 (9): the files an archive writes are not visible (`.git/config` among them).
    if name == "expand-archive" {
        return (Unclassified, "archive contents are not visible");
    }
    let archive = name == "compress-archive";
    let mut written = 0;
    for (role, v) in &bound {
        let intent = match *role {
            "path" if archive => PathIntent::Read,
            "path" | "destinationpath" | "outputdirectory" => PathIntent::Write,
            _ => continue,
        };
        if ps_provider_path(v) {
            return unknown;
        }
        if intent == PathIntent::Write {
            written += 1;
        }
        out.path(ctx, v, intent);
    }
    if written == 0 {
        match name {
            // Only into a variable.
            "tee-object" if p.has(&["variable"]) => {}
            _ => return unknown,
        }
    }
    (WorkspaceEdit, "writes a file")
}

/// `sed` (round 6, B2: exact shapes only, no sed script is interpreted):
///
/// * `sed -n N p [FILE]...`, `sed -n N,M p [FILE]...` and `sed -n N,$ p [FILE]...` (one
///   script word: `5p`, `1,20p`, `3,$p`);
/// * `sed Nq [FILE]...` (`10q`).
///
/// Every other script, option (`-i` included: `s///w`, the `e` command and flag, labels and
/// bracket expressions cannot be read safely) or argument form is `unclassified`.
/// Round 9 (audit): the only `sed` option (`-n`, print only what the script prints).
const SED_FLAGS: &[&str] = &["-n"];

fn sed_rule(args: &[String], ctx: &mut Ctx, out: &mut Out) -> Rule {
    let unknown = (Unclassified, "sed script is not one of the listed shapes");
    let (quiet, rest) = match args.first() {
        Some(a) if SED_FLAGS.contains(&a.as_str()) => (true, &args[1..]),
        _ => (false, args),
    };
    let Some((script, files)) = rest.split_first() else {
        return unknown;
    };
    let digits = |t: &str| !t.is_empty() && t.bytes().all(|b| b.is_ascii_digit());
    let shape = if quiet {
        script
            .strip_suffix('p')
            .is_some_and(|range| match range.split_once(',') {
                None => digits(range),
                Some((a, b)) => digits(a) && (digits(b) || b == "$"),
            })
    } else {
        script.strip_suffix('q').is_some_and(digits)
    };
    // GNU sed reads options anywhere (`sed -n 1p -i x`).
    if !shape || files.iter().any(|f| f.starts_with('-')) {
        return unknown;
    }
    for f in files {
        out.path(ctx, f, PathIntent::Read);
    }
    (ReadOnly, "sed prints lines")
}

/// Read-only programs and cmdlets (round 4 positive list; each with its own option list).
const READERS: &[&str] = &[
    "ls",
    "dir",
    "cat",
    "type",
    "echo",
    "pwd",
    "head",
    "tail",
    "wc",
    "cut",
    "uniq",
    "sort",
    "diff",
    "grep",
    "egrep",
    "fgrep",
    "rg",
    "jq",
    "findstr",
    "get-childitem",
    "gci",
    "get-content",
    "gc",
    "select-string",
    "sls",
    "test-path",
    "get-item",
    "gi",
    "get-location",
    "gl",
    "write-output",
];

/// Round 9 (B3): `-L`, `-H`, `--dereference`, `--dereference-command-line` and
/// `--dereference-command-line-symlink-to-dir` follow links: not listed.
const LS: Spec = Spec {
    short: "aAbBcCdDfFgGhiklmnNopqQrRsStuUvxXZ1",
    short_val: "ITw",
    long: "all almost-all author escape ignore-backups directory dired file-type full-time \
           group-directories-first no-group human-readable si inode kibibytes literal \
           numeric-uid-gid hide-control-chars show-control-chars quote-name recursive reverse \
           size context zero help version",
    long_val: "block-size format hide ignore indicator-style quoting-style sort time \
               time-style tabsize width",
    long_opt: "color classify hyperlink",
    types: Some(LS_TYPES),
    abbrev: false,
    ..SPEC
};
const CAT: Spec = Spec {
    short: "AbeEnstTuv",
    long: "show-all number-nonblank show-ends number squeeze-blank show-tabs show-nonprinting \
           help version",
    types: Some(&[]),
    abbrev: false,
    ..SPEC
};
const HEAD: Spec = Spec {
    short: "qvz",
    short_val: "nc",
    long: "quiet silent verbose zero-terminated help version",
    long_val: "bytes lines",
    numeric: true,
    types: Some(HEAD_TYPES),
    abbrev: false,
    ..SPEC
};
/// Round 9 (audit): `-f`, `-F`, `--follow`, `--retry` and their companions (`-s`, `--pid`,
/// `--sleep-interval`, `--max-unchanged-stats`) reopen a path by name and never end: not
/// listed.
const TAIL: Spec = Spec {
    short: "qvz",
    short_val: "nc",
    long: "quiet silent verbose zero-terminated help version",
    long_val: "bytes lines",
    numeric: true,
    types: Some(HEAD_TYPES),
    abbrev: false,
    ..SPEC
};
/// Round 9 (B2): `--files0-from` reads a list of paths: not listed.
const WC: Spec = Spec {
    short: "cmlLw",
    long: "bytes chars lines words max-line-length help version",
    long_opt: "total",
    types: Some(WC_TYPES),
    abbrev: false,
    ..SPEC
};
const CUT: Spec = Spec {
    short: "snz",
    short_val: "bcdf",
    long: "complement only-delimited zero-terminated help version",
    long_val: "bytes characters delimiter fields output-delimiter",
    abbrev: false,
    ..SPEC
};
/// `uniq [INPUT [OUTPUT]]`: the second operand is written.
const UNIQ: Spec = Spec {
    short: "cdDiuz",
    short_val: "fsw",
    long: "count repeated ignore-case unique zero-terminated help version",
    long_val: "skip-fields skip-chars check-chars",
    long_opt: "all-repeated group",
    abbrev: false,
    ..SPEC
};
/// `sort`: `-o` and `-T` write; `--compress-program` (runs a program) is not listed. Round 9
/// (B2): `--files0-from` (a list of paths) is not listed either. (`sort` is not in
/// [`READ_TABLE`]: never `read_only`.)
const SORT: Spec = Spec {
    short: "bdfgiMhnRrVcCmsuz",
    short_val: "kotST",
    long: "ignore-leading-blanks dictionary-order ignore-case general-numeric-sort \
           ignore-nonprinting month-sort human-numeric-sort numeric-sort random-sort reverse \
           version-sort merge stable unique zero-terminated debug help version",
    long_val: "sort key output field-separator buffer-size temporary-directory parallel \
               batch-size random-source",
    long_opt: "check",
    abbrev: false,
    ..SPEC
};
/// `diff`: `--paginate` (runs `pr`) and `--output` are not listed.
const DIFF: Spec = Spec {
    short: "aBbcdEefHiNnpPqrstTuvwyZ",
    short_val: "CDFILSUWxX",
    long: "normal brief report-identical-files ed rcs side-by-side left-column \
           suppress-common-lines show-c-function expand-tabs initial-tab suppress-blank-empty \
           ignore-case ignore-file-name-case no-ignore-file-name-case ignore-tab-expansion \
           ignore-trailing-space ignore-space-change ignore-all-space ignore-blank-lines text \
           strip-trailing-cr recursive no-dereference new-file unidirectional-new-file minimal \
           speed-large-files help version",
    long_val: "ignore-matching-lines label show-function-line width tabsize exclude \
               exclude-from starting-file from-file to-file horizon-lines line-format \
               old-line-format new-line-format unchanged-line-format old-group-format \
               new-group-format changed-group-format unchanged-group-format ifdef palette",
    long_opt: "unified context color",
    abbrev: false,
    ..SPEC
};
/// Round 9 (B3): `-R` / `--dereference-recursive` follow links and `-D` / `--devices` read
/// devices: not listed. `-r` follows only links named on the command line (checked by P4-1).
/// `-f` / `--file` and `--exclude-from` read a file (P4-1).
const GREP: Spec = Spec {
    short: "EFGPiywxzsvVcLlHhnobqraIUTZ",
    short_val: "efmABCd",
    long: "extended-regexp fixed-strings basic-regexp perl-regexp ignore-case no-ignore-case \
           word-regexp line-regexp null-data no-messages invert-match version help count \
           files-with-matches files-without-match only-matching quiet silent byte-offset \
           with-filename no-filename line-number initial-tab null text recursive \
           line-buffered binary",
    long_val: "regexp file max-count label context after-context before-context binary-files \
               directories include exclude exclude-from exclude-dir",
    long_opt: "color colour",
    numeric: true,
    types: Some(GREP_TYPES),
    abbrev: false,
    ..SPEC
};
/// ripgrep: `--pre`, `--pre-glob`, `-z` / `--search-zip` and `--hostname-bin` run programs and
/// are not listed. Round 9 (B3): `-L` / `--follow` follow links: not listed. `-f` / `--file`
/// and `--ignore-file` read a file (P4-1).
const RG: Spec = Spec {
    short: "iSsFwxvclnNHIoqUuaP.0hVbp",
    short_val: "eEfgtTmABCjMr",
    long: "ignore-case smart-case case-sensitive fixed-strings word-regexp line-regexp \
           invert-match count count-matches files files-with-matches files-without-match \
           line-number no-line-number with-filename no-filename only-matching quiet multiline \
           multiline-dotall hidden no-hidden no-ignore no-ignore-vcs no-ignore-dot \
           no-ignore-parent no-ignore-global no-ignore-files no-ignore-exclude no-follow pcre2 json vimgrep heading no-heading column no-column trim stats \
           sort-files no-messages null null-data text unrestricted byte-offset pretty crlf \
           passthru max-columns-preview type-list no-config help version",
    long_val: "regexp file glob iglob type type-not max-count after-context before-context \
               context threads max-columns max-depth max-filesize replace sort sortr encoding \
               color type-clear engine ignore-file",
    types: Some(RG_TYPES),
    abbrev: false,
    ..SPEC
};
/// Round 10: GNU `--color` / `--classify` / `--hyperlink` values.
const GNU_WHEN: &[&str] = &[
    "always", "yes", "force", "never", "no", "none", "auto", "tty", "if-tty",
];
/// Round 10: value types of `ls`.
const LS_TYPES: &[(&str, Val)] = &[
    ("I", Val::Ident),
    ("T", Val::Int),
    ("w", Val::Int),
    ("block-size", Val::Ident),
    (
        "format",
        Val::Enum(&[
            "across",
            "commas",
            "horizontal",
            "long",
            "single-column",
            "verbose",
            "vertical",
        ]),
    ),
    ("hide", Val::Ident),
    ("ignore", Val::Ident),
    (
        "indicator-style",
        Val::Enum(&["none", "slash", "file-type", "classify"]),
    ),
    (
        "quoting-style",
        Val::Enum(&[
            "literal",
            "locale",
            "shell",
            "shell-always",
            "shell-escape",
            "shell-escape-always",
            "c",
            "escape",
        ]),
    ),
    (
        "sort",
        Val::Enum(&[
            "none",
            "size",
            "time",
            "version",
            "extension",
            "width",
            "name",
        ]),
    ),
    (
        "time",
        Val::Enum(&[
            "atime",
            "access",
            "use",
            "ctime",
            "status",
            "mtime",
            "modification",
            "birth",
            "creation",
        ]),
    ),
    (
        "time-style",
        Val::Enum(&["full-iso", "long-iso", "iso", "locale"]),
    ),
    ("tabsize", Val::Int),
    ("width", Val::Int),
    ("color", Val::Enum(GNU_WHEN)),
    ("classify", Val::Enum(GNU_WHEN)),
    ("hyperlink", Val::Enum(GNU_WHEN)),
];
/// Round 10: value types of `head` and `tail` (counts only; no unit suffixes).
const HEAD_TYPES: &[(&str, Val)] = &[
    ("n", Val::Int),
    ("c", Val::Int),
    ("bytes", Val::Int),
    ("lines", Val::Int),
];
/// Round 10: value types of `wc`.
const WC_TYPES: &[(&str, Val)] = &[("total", Val::Enum(&["auto", "always", "only", "never"]))];
/// Round 10: value types of `grep`.
const GREP_TYPES: &[(&str, Val)] = &[
    ("e", Val::Pattern),
    ("regexp", Val::Pattern),
    ("f", Val::Path),
    ("file", Val::Path),
    ("exclude-from", Val::Path),
    ("m", Val::Int),
    ("max-count", Val::Int),
    ("A", Val::Int),
    ("B", Val::Int),
    ("C", Val::Int),
    ("after-context", Val::Int),
    ("before-context", Val::Int),
    ("context", Val::Int),
    ("d", Val::Enum(&["read", "skip", "recurse"])),
    ("directories", Val::Enum(&["read", "skip", "recurse"])),
    ("label", Val::Ident),
    (
        "binary-files",
        Val::Enum(&["binary", "text", "without-match"]),
    ),
    ("include", Val::Ident),
    ("exclude", Val::Ident),
    ("exclude-dir", Val::Ident),
    ("color", Val::Enum(COLOR_WHEN)),
    ("colour", Val::Enum(COLOR_WHEN)),
];
/// Round 10: value types of `rg`. `--colors`, `--type-add` and the separators are not listed
/// (their values are not identifiers).
const RG_TYPES: &[(&str, Val)] = &[
    ("e", Val::Pattern),
    ("regexp", Val::Pattern),
    ("f", Val::Path),
    ("file", Val::Path),
    ("ignore-file", Val::Path),
    ("E", Val::Ident),
    ("encoding", Val::Ident),
    ("g", Val::Ident),
    ("glob", Val::Ident),
    ("iglob", Val::Ident),
    ("t", Val::Ident),
    ("T", Val::Ident),
    ("type", Val::Ident),
    ("type-not", Val::Ident),
    ("type-clear", Val::Ident),
    ("m", Val::Int),
    ("max-count", Val::Int),
    ("A", Val::Int),
    ("B", Val::Int),
    ("C", Val::Int),
    ("after-context", Val::Int),
    ("before-context", Val::Int),
    ("context", Val::Int),
    ("j", Val::Int),
    ("threads", Val::Int),
    ("M", Val::Int),
    ("max-columns", Val::Int),
    ("max-depth", Val::Int),
    ("max-filesize", Val::Ident),
    ("r", Val::Ident),
    ("replace", Val::Ident),
    (
        "sort",
        Val::Enum(&["none", "path", "modified", "accessed", "created"]),
    ),
    (
        "sortr",
        Val::Enum(&["none", "path", "modified", "accessed", "created"]),
    ),
    ("color", Val::Enum(&["never", "auto", "always", "ansi"])),
    ("engine", Val::Enum(&["default", "pcre2", "auto"])),
];

/// bash's `type` builtin (it prints how a name would run).
const TYPE: Spec = Spec {
    short: "afptP",
    abbrev: false,
    ..SPEC
};

/// Parses `args` with `spec`; positionals (after the first `skip`) and the values of the
/// `reads` options are read paths.
fn gnu_read(
    spec: &Spec,
    args: &[String],
    skip: usize,
    reads: &[&str],
    ctx: &Ctx,
    out: &mut Out,
) -> Rule {
    let Some(p) = parse_spec(args, spec) else {
        return (Unclassified, "option not in the known list");
    };
    for f in p.pos.iter().skip(skip).copied().chain(p.values(reads)) {
        out.path(ctx, f, PathIntent::Read);
    }
    (ReadOnly, "read-only command")
}

fn read_rule(name: &str, args: &[String], ctx: &mut Ctx, out: &mut Out) -> Rule {
    let unknown = (Unclassified, "option not in the known list");
    let read = (ReadOnly, "read-only command");
    let ps = ctx.dialect == Dialect::PowerShell;
    let cmd = ctx.dialect == Dialect::Cmd;
    match name {
        // PowerShell aliases.
        "ls" | "dir" | "gci" if ps => ps_read("get-childitem", args, ctx, out),
        "cat" | "type" | "gc" if ps => ps_read("get-content", args, ctx, out),
        "echo" if ps => ps_read("write-output", args, ctx, out),
        "pwd" if ps => ps_read("get-location", args, ctx, out),
        // `Sort-Object` / `Compare-Object` in PowerShell, `sort.exe /o` in cmd: not listed.
        "sort" | "diff" if ps => (Unclassified, "PowerShell alias not in the known list"),
        "sort" if cmd => (Unclassified, "sort.exe not in the known list"),
        "dir" if cmd => {
            for a in args {
                if a.starts_with('/') {
                    if !cmd_dir_switch(a) {
                        return unknown;
                    }
                } else {
                    out.path(ctx, a, PathIntent::Read);
                }
            }
            read
        }
        "type" if cmd => {
            if args.is_empty() || args.iter().any(|a| a.starts_with('/')) {
                return unknown;
            }
            for a in args {
                out.path(ctx, a, PathIntent::Read);
            }
            read
        }
        // Round 10: words are identifiers.
        "echo" if args.iter().all(|a| is_ident(a)) => read,
        "echo" => (Unclassified, "echo word outside its type"),
        "pwd" => {
            if args.iter().all(|a| PWD_FLAGS.contains(&a.as_str())) {
                read
            } else {
                unknown
            }
        }
        "type" => match parse_spec(args, &TYPE) {
            Some(_) => read,
            None => unknown,
        },
        "ls" | "dir" => gnu_read(&LS, args, 0, &[], ctx, out),
        "cat" => gnu_read(&CAT, args, 0, &[], ctx, out),
        "head" => gnu_read(&HEAD, args, 0, &[], ctx, out),
        "tail" => gnu_read(&TAIL, args, 0, &[], ctx, out),
        "wc" => gnu_read(&WC, args, 0, &[], ctx, out),
        "cut" => gnu_read(&CUT, args, 0, &[], ctx, out),
        "diff" => gnu_read(
            &DIFF,
            args,
            0,
            &["X", "exclude-from", "from-file", "to-file"],
            ctx,
            out,
        ),
        "uniq" => {
            let Some(p) = parse_spec(args, &UNIQ) else {
                return unknown;
            };
            match p.pos[..] {
                [] => read,
                [input] => {
                    out.path(ctx, input, PathIntent::Read);
                    read
                }
                [input, output] => {
                    out.path(ctx, input, PathIntent::Read);
                    out.path(ctx, output, PathIntent::Write);
                    (Command, "uniq writes its output file")
                }
                _ => unknown,
            }
        }
        "sort" => {
            let Some(p) = parse_spec(args, &SORT) else {
                return unknown;
            };
            for f in p.pos.iter().copied().chain(p.values(&["random-source"])) {
                out.path(ctx, f, PathIntent::Read);
            }
            let writes = p.values(&["o", "output", "T", "temporary-directory"]);
            for f in &writes {
                out.path(ctx, f, PathIntent::Write);
            }
            if writes.is_empty() {
                read
            } else {
                (Command, "sort writes a file")
            }
        }
        "grep" | "egrep" | "fgrep" => {
            let Some(p) = parse_spec(args, &GREP) else {
                return unknown;
            };
            let explicit = p.has(&["e", "f", "regexp", "file"]);
            for f in p.pos.iter().skip(usize::from(!explicit)) {
                out.path(ctx, f, PathIntent::Read);
            }
            // Round 13: option values are not operands (`-` is not standard input there).
            for f in p.values(&["f", "file", "exclude-from"]) {
                out.option_path(ctx, f, PathIntent::Read);
            }
            read
        }
        "rg" => {
            let Some(p) = parse_spec(args, &RG) else {
                return unknown;
            };
            let no_pattern = p.has(&["e", "f", "regexp", "file", "files", "type-list"]);
            for f in p.pos.iter().skip(usize::from(!no_pattern)) {
                out.path(ctx, f, PathIntent::Read);
            }
            // Round 13: option values are not operands (`-` is not standard input there).
            for f in p.values(&["f", "file", "ignore-file"]) {
                out.option_path(ctx, f, PathIntent::Read);
            }
            read
        }
        "jq" => jq_rule(args, ctx, out),
        "findstr" => findstr_rule(args, ctx, out),
        "gci" | "get-childitem" => ps_read("get-childitem", args, ctx, out),
        "gc" | "get-content" => ps_read("get-content", args, ctx, out),
        "sls" | "select-string" => ps_read("select-string", args, ctx, out),
        "gi" | "get-item" => ps_read("get-item", args, ctx, out),
        "gl" | "get-location" => ps_read("get-location", args, ctx, out),
        "test-path" => ps_read("test-path", args, ctx, out),
        _ => ps_read("write-output", args, ctx, out),
    }
}

/// A cmd `dir` switch (`/s`, `/b`, `/a:-d`, `/o-d`, `/tw`, `/-c`, combined as `/s/b`).
fn cmd_dir_switch(a: &str) -> bool {
    let Some(body) = a.strip_prefix('/') else {
        return false;
    };
    body.split('/').all(|part| {
        let part = part.strip_prefix('-').unwrap_or(part);
        let mut chars = part.chars();
        match chars.next().map(|c| c.to_ascii_lowercase()) {
            Some('a' | 'o' | 't') => chars.all(|c| c.is_ascii_alphabetic() || c == ':' || c == '-'),
            Some('b' | 'c' | 'd' | 'l' | 'n' | 'p' | 'q' | 'r' | 's' | 'w' | 'x' | '4') => {
                chars.as_str().is_empty()
            }
            _ => false,
        }
    })
}

/// Round 9 (audit): `Get-ChildItem` parameters (exact names). `-Recurse` and `-Depth` are not
/// listed: Windows PowerShell 5.1 has no `-FollowSymlink` switch, and which version runs is not
/// known here (`-FollowSymlink` itself follows links).
const GCI_SWITCHES: &str = "force name directory file hidden readonly system ad af ah as";
const GCI_VALUES: &str = "path literalpath pspath lp filter include exclude attributes";
/// Round 9 (audit): `Get-Content` parameters (exact names). `-Wait` never ends; `-Stream` and
/// `-Credential` are not audited.
const GC_SWITCHES: &str = "raw asbytestream force";
const GC_VALUES: &str = "path literalpath pspath lp totalcount head first tail last \
                                    readcount encoding filter include exclude";
/// Round 9 (audit): `Select-String` parameters (exact names).
const SLS_SWITCHES: &str =
    "simplematch casesensitive quiet list notmatch allmatches raw noemphasis";
const SLS_VALUES: &str = "pattern path literalpath pspath lp include exclude context \
                                     encoding culture";
/// Round 9 (audit): `Write-Output` (`echo`) and `Get-Location` (`pwd`) parameters.
const WRITE_OUTPUT_SWITCHES: &str = "noenumerate";
const WRITE_OUTPUT_VALUES: &str = "inputobject";
const GET_LOCATION_SWITCHES: &str = "stack";
const GET_LOCATION_VALUES: &str = "psprovider psdrive stackname";
/// Round 10: `Get-Content -Delimiter` and `Select-String -InputObject` are not listed (text that
/// is not an identifier). The value types of the cmdlets:
const PS_PATHS: [(&str, Val); 4] = [
    ("path", Val::Path),
    ("literalpath", Val::Path),
    ("pspath", Val::Path),
    ("lp", Val::Path),
];
const PS_ENCODINGS: &[&str] = &[
    "ascii",
    "ansi",
    "bigendianunicode",
    "bigendianutf32",
    "byte",
    "default",
    "oem",
    "string",
    "unicode",
    "unknown",
    "utf7",
    "utf8",
    "utf8bom",
    "utf8nobom",
    "utf32",
];
const GCI_TYPES: &[(&str, Val)] = &[
    PS_PATHS[0],
    PS_PATHS[1],
    PS_PATHS[2],
    PS_PATHS[3],
    ("filter", Val::Ident),
    ("include", Val::Ident),
    ("exclude", Val::Ident),
    (
        "attributes",
        Val::Enum(&[
            "archive",
            "compressed",
            "device",
            "directory",
            "encrypted",
            "hidden",
            "integritystream",
            "normal",
            "noscrubdata",
            "notcontentindexed",
            "offline",
            "readonly",
            "reparsepoint",
            "sparsefile",
            "system",
            "temporary",
        ]),
    ),
];
const GC_TYPES: &[(&str, Val)] = &[
    PS_PATHS[0],
    PS_PATHS[1],
    PS_PATHS[2],
    PS_PATHS[3],
    ("totalcount", Val::Int),
    ("head", Val::Int),
    ("first", Val::Int),
    ("tail", Val::Int),
    ("last", Val::Int),
    ("readcount", Val::Int),
    ("encoding", Val::Enum(PS_ENCODINGS)),
    ("filter", Val::Ident),
    ("include", Val::Ident),
    ("exclude", Val::Ident),
];
const SLS_TYPES: &[(&str, Val)] = &[
    ("pattern", Val::Pattern),
    PS_PATHS[0],
    PS_PATHS[1],
    PS_PATHS[2],
    PS_PATHS[3],
    ("include", Val::Ident),
    ("exclude", Val::Ident),
    ("context", Val::Int),
    ("encoding", Val::Enum(PS_ENCODINGS)),
    ("culture", Val::Ident),
];
const WRITE_OUTPUT_TYPES: &[(&str, Val)] = &[("inputobject", Val::Ident)];
const GET_LOCATION_TYPES: &[(&str, Val)] = &[
    ("psprovider", Val::Ident),
    ("psdrive", Val::Ident),
    ("stackname", Val::Ident),
];
const SET_LOCATION_TYPES: &[(&str, Val)] = &PS_PATHS;

/// Read-only cmdlets: parameters from a positive list, path parameters (named or positional)
/// are read paths. Round 9 (audit): exact parameter names only for the `read_only` cmdlets.
fn ps_read(cmdlet: &str, args: &[String], ctx: &Ctx, out: &mut Out) -> Rule {
    let unknown = (Unclassified, "cmdlet parameter not in the known list");
    // `test-path` and `get-item` are not in `READ_TABLE` (never `read_only`); their values
    // are not typed.
    let (switches, values, roles, types): (&str, &str, &[&'static str], Option<&ValTypes>) =
        match cmdlet {
            "get-childitem" => (
                GCI_SWITCHES,
                GCI_VALUES,
                &["path", "filter"],
                Some(GCI_TYPES),
            ),
            "get-content" => (GC_SWITCHES, GC_VALUES, &["path"], Some(GC_TYPES)),
            "select-string" => (
                SLS_SWITCHES,
                SLS_VALUES,
                &["pattern", "path"],
                Some(SLS_TYPES),
            ),
            "test-path" => (
                "isvalid",
                "path literalpath pspath lp filter include exclude pathtype olderthan newerthan \
                 credential",
                &["path"],
                None,
            ),
            "get-item" => (
                "force",
                "path literalpath pspath lp filter include exclude stream credential",
                &["path"],
                None,
            ),
            "get-location" => (
                GET_LOCATION_SWITCHES,
                GET_LOCATION_VALUES,
                &[],
                Some(GET_LOCATION_TYPES),
            ),
            "write-output" => (
                WRITE_OUTPUT_SWITCHES,
                WRITE_OUTPUT_VALUES,
                &["*"],
                Some(WRITE_OUTPUT_TYPES),
            ),
            _ => return unknown,
        };
    let parsed = match types {
        Some(types) => parse_ps_exact(args, switches, values, types),
        None => parse_ps_with(args, switches, values, false, None),
    };
    let Some(p) = parsed else {
        return unknown;
    };
    let Some(bound) = bind_ps(&p, roles) else {
        return unknown;
    };
    for (role, v) in bound {
        // Round 10: a positional `-Filter` and `Write-Output`'s words are identifiers.
        if matches!(role, "filter" | "*") && !is_ident(v) {
            return (Unclassified, "cmdlet value outside its type");
        }
        if role == "path" {
            // Registry and other providers (`HKCU:\x`) are not files.
            if ps_provider_path(v) {
                return (Unclassified, "path on another PowerShell provider");
            }
            out.path(ctx, v, PathIntent::Read);
        }
    }
    (ReadOnly, "read-only cmdlet")
}

/// `findstr` switches (`/b /e /l /r /s /i /x /v /n /m /o /p /offline /a:attr /c:string
/// /g:file /f:file /d:dirs`); the first operand is the pattern unless `/c:` or `/g:` gave it.
fn findstr_rule(args: &[String], ctx: &Ctx, out: &mut Out) -> Rule {
    let mut explicit = false;
    let mut files: Vec<&str> = Vec::new();
    let mut reads: Vec<&str> = Vec::new();
    for a in args {
        let Some(body) = a.strip_prefix('/') else {
            files.push(a);
            continue;
        };
        let lower = body.to_ascii_lowercase();
        let value = body.get(2..).unwrap_or_default();
        if lower.starts_with("c:") {
            explicit = true;
        } else if lower.starts_with("g:") {
            explicit = true;
            reads.push(value);
        } else if lower.starts_with("f:") {
            reads.push(value);
        } else if lower.starts_with("d:") {
            reads.extend(value.split(';').filter(|d| !d.is_empty()));
        } else if lower.starts_with("a:") || lower == "off" || lower == "offline" {
        } else if lower.is_empty() || !lower.chars().all(|c| "belrsixvnmop".contains(c)) {
            return (Unclassified, "findstr switch not in the known list");
        }
    }
    if !explicit && !files.is_empty() {
        files.remove(0);
    }
    for f in files.into_iter().chain(reads) {
        out.path(ctx, f, PathIntent::Read);
    }
    (ReadOnly, "search")
}

/// `jq`: it reads files and writes nothing. `--arg` / `--argjson` take two values,
/// `--slurpfile` / `--rawfile` read the second; after `--args` / `--jsonargs` operands are
/// values, not files.
fn jq_rule(args: &[String], ctx: &Ctx, out: &mut Out) -> Rule {
    const FLAGS: &[&str] = &[
        "--null-input",
        "--raw-output",
        "--join-output",
        "--ascii-output",
        "--compact-output",
        "--slurp",
        "--sort-keys",
        "--color-output",
        "--monochrome-output",
        "--exit-status",
        "--raw-input",
        "--tab",
        "--seq",
        "--stream",
        "--stream-errors",
        "--raw-output0",
        "--help",
        "--version",
    ];
    let unknown = (Unclassified, "jq option not in the known list");
    let mut filter = false;
    let mut values = false;
    let mut only_operands = false;
    let mut reads: Vec<&str> = Vec::new();
    let mut k = 0;
    while let Some(a) = args.get(k) {
        k += 1;
        let operand = only_operands || a == "-" || !a.starts_with('-');
        if operand {
            if !filter {
                filter = true;
            } else if !values {
                reads.push(a);
            }
            continue;
        }
        match a.as_str() {
            "--" => only_operands = true,
            "--args" | "--jsonargs" => values = true,
            "--arg" | "--argjson" => k += 2,
            "--slurpfile" | "--rawfile" => {
                let Some(file) = args.get(k + 1) else {
                    return unknown;
                };
                reads.push(file);
                k += 2;
            }
            "--indent" => k += 1,
            "-f" | "--from-file" | "-L" | "--library-path" => {
                let Some(file) = args.get(k) else {
                    return unknown;
                };
                if matches!(a.as_str(), "-f" | "--from-file") {
                    filter = true;
                }
                reads.push(file);
                k += 1;
            }
            s if FLAGS.contains(&s) => {}
            s if !s.starts_with("--") && s[1..].chars().all(|c| "nrjacsSCMeRh".contains(c)) => {}
            _ => return unknown,
        }
    }
    if k > args.len() {
        return unknown;
    }
    for f in reads {
        out.path(ctx, f, PathIntent::Read);
    }
    (ReadOnly, "jq")
}

/// Round 9 (audit): `cd` / `pushd` options (POSIX; `-e` and `-@` are not audited), cmd `cd`
/// switches and `Set-Location` parameters (exact names; `-StackName` is not listed).
const CD_POSIX_FLAGS: &[&str] = &["-L", "-P"];
const CD_CMD_SWITCHES: &[&str] = &["/d"];
const SET_LOCATION_SWITCHES: &str = "passthru";
const SET_LOCATION_VALUES: &str = "path literalpath pspath lp";
/// Round 9 (audit): `pwd` options.
const PWD_FLAGS: &[&str] = &["-L", "-P"];

/// `cd` / `chdir` / `pushd` / `Set-Location` (APR-4: later relative paths start there). An
/// unknown target (`cd`, `cd -`, `popd`, `~`, `pushd +1`, another provider) is `unclassified`.
fn cd_rule(name: &str, args: &[String], ctx: &mut Ctx, out: &mut Out) -> Rule {
    let unknown = (Unclassified, "cd to an unknown directory");
    if name == "popd" {
        return (Unclassified, "popd to an unknown directory");
    }
    let target: Option<&str> =
        if ctx.dialect == Dialect::PowerShell || matches!(name, "set-location" | "sl") {
            let Some(p) = parse_ps_exact(
                args,
                SET_LOCATION_SWITCHES,
                SET_LOCATION_VALUES,
                SET_LOCATION_TYPES,
            ) else {
                return unknown;
            };
            let Some(bound) = bind_ps(&p, &["path"]) else {
                return unknown;
            };
            let target = bound.iter().find(|(r, _)| *r == "path").map(|(_, v)| *v);
            if target.is_some_and(ps_provider_path) {
                return unknown;
            }
            target
        } else if ctx.dialect == Dialect::Cmd {
            let pos: Vec<&str> = args
                .iter()
                .filter(|a| !CD_CMD_SWITCHES.iter().any(|s| a.eq_ignore_ascii_case(s)))
                .map(String::as_str)
                .collect();
            if pos.len() != 1 || pos[0].starts_with('/') {
                return unknown;
            }
            Some(pos[0])
        } else {
            let mut pos: Vec<&str> = Vec::new();
            for a in args {
                match a.as_str() {
                    s if CD_POSIX_FLAGS.contains(&s) => {}
                    s if s.starts_with('-') || s.starts_with('+') => return unknown,
                    s => pos.push(s),
                }
            }
            if pos.len() != 1 {
                return unknown;
            }
            Some(pos[0])
        };
    match target {
        None | Some("-") => unknown,
        Some(dir) => {
            out.path(ctx, dir, PathIntent::Cwd);
            ctx.prefix = Some(join(ctx.prefix.as_deref(), dir));
            // Round 6: later commands (in this call or, with a persistent shell, in later
            // calls) write relative to a protected directory.
            if ctx.prefix.as_deref().is_some_and(super::is_protected_dir) {
                return (ConfigWrite, "cd into protected configuration");
            }
            (ReadOnly, "change directory")
        }
    }
}

/// GNU find primaries without an argument. Round 9 (B3): `-follow` follows links, and
/// `-readable`, `-writable` and `-executable` test a link's target: not listed.
const FIND_NULLARY: &[&str] = &[
    "-empty",
    "-false",
    "-nogroup",
    "-nouser",
    "-true",
    "-depth",
    "-d",
    "-ignore_readdir_race",
    "-mount",
    "-noignore_readdir_race",
    "-noleaf",
    "-warn",
    "-nowarn",
    "-xdev",
    "-ls",
    "-print",
    "-print0",
    "-prune",
    "-quit",
    "-not",
    "-a",
    "-and",
    "-o",
    "-or",
    "(",
    ")",
    "!",
    ",",
    "-help",
    "--help",
    "-version",
    "--version",
];
/// GNU find primaries with one argument that is not a path (`-fprint` and friends are handled
/// separately), with the argument's type (round 10). Round 9: `-xtype` (tests a link's target)
/// and `-files0-from` (B2, a list of paths) are not listed; `-newerXY` is not either. Round 10:
/// `-printf` (a format) and `-context` (an SELinux context) are not listed.
const FIND_UNARY: &[(&str, Val)] = &[
    ("-amin", Val::Int),
    ("-atime", Val::Int),
    ("-cmin", Val::Int),
    ("-ctime", Val::Int),
    ("-mmin", Val::Int),
    ("-mtime", Val::Int),
    ("-used", Val::Int),
    ("-gid", Val::Int),
    ("-uid", Val::Int),
    ("-inum", Val::Int),
    ("-links", Val::Int),
    ("-perm", Val::Int),
    ("-size", Val::Int),
    ("-maxdepth", Val::Int),
    ("-mindepth", Val::Int),
    ("-fstype", Val::Ident),
    ("-group", Val::Ident),
    ("-user", Val::Ident),
    ("-name", Val::Ident),
    ("-iname", Val::Ident),
    ("-lname", Val::Ident),
    ("-ilname", Val::Ident),
    ("-path", Val::Ident),
    ("-ipath", Val::Ident),
    ("-wholename", Val::Ident),
    ("-iwholename", Val::Ident),
    ("-regex", Val::Ident),
    ("-iregex", Val::Ident),
    (
        "-type",
        Val::Enum(&["b", "c", "d", "p", "f", "l", "s", "D"]),
    ),
    (
        "-regextype",
        Val::Enum(&[
            "findutils-default",
            "ed",
            "emacs",
            "gnu-awk",
            "grep",
            "posix-awk",
            "awk",
            "posix-basic",
            "posix-egrep",
            "egrep",
            "posix-extended",
            "posix-minimal-basic",
            "sed",
        ]),
    ),
];
/// Round 9 (audit): find primaries whose argument is a path find reads (its times or identity):
/// checked by P4-1.
const FIND_PATH_UNARY: &[&str] = &["-anewer", "-cnewer", "-newer", "-samefile"];
/// Round 9 (B3): the only leading option (`-H` and `-L` follow links; `-D` and `-O` are not
/// audited).
const FIND_LEADING: &[&str] = &["-P"];

fn find_rule(args: &[String], ctx: &mut Ctx, out: &mut Out) -> Rule {
    let unknown = (Unclassified, "find primary not in the known list");
    let mut k = 0;
    // Leading -P, then start points.
    while args
        .get(k)
        .is_some_and(|a| FIND_LEADING.contains(&a.as_str()))
    {
        k += 1;
    }
    let mut starts = Vec::new();
    while let Some(a) = args.get(k) {
        if a.starts_with('-') || matches!(a.as_str(), "(" | "!" | ")" | ",") {
            break;
        }
        starts.push(a.as_str());
        k += 1;
    }
    let mut rule = (ReadOnly, "find");
    let mut delete = false;
    let mut inner_writes = false;
    while let Some(a) = args.get(k) {
        k += 1;
        match a.as_str() {
            "-delete" => {
                delete = true;
                rule = max(rule, (DestructiveCommand, "find -delete"));
            }
            "-exec" | "-execdir" | "-ok" | "-okdir" => {
                // `;` ends the command; `+` only right after `{}`. Without an end the rest is
                // the command (stricter than find, which refuses to run).
                let end = (k..args.len())
                    .find(|&j| args[j] == ";" || (args[j] == "+" && j > k && args[j - 1] == "{}"))
                    .unwrap_or(args.len());
                let inner = &args[k..end];
                k = end + 1;
                if inner.is_empty() {
                    rule = max(rule, (Unclassified, "find -exec without a command"));
                    continue;
                }
                // `{}` is replaced by each file found below a start point; inside a longer word
                // (`../{}`, `{}.bak`) it can name a path elsewhere.
                if inner.iter().any(|w| w != "{}" && w.contains("{}")) {
                    rule = max(rule, (Unclassified, "find -exec with {} inside a word"));
                    continue;
                }
                let mut ictx = ctx.child();
                ictx.stdin = false;
                ictx.find_exec = true;
                let before = (out.paths.len(), out.dir_checks.len());
                let class = classify_argv(inner, &mut ictx, out);
                rule = max(rule, (class, "find -exec"));
                inner_writes |= class > ReadOnly;
                // B6 (round 4): `-execdir` / `-okdir` run in each found file's directory, so a
                // relative path in the command is relative to a directory not known here.
                if matches!(a.as_str(), "-execdir" | "-okdir")
                    && (out.paths.len(), out.dir_checks.len()) != before
                {
                    rule = max(rule, (Unclassified, "find -execdir with a path"));
                }
            }
            "-fprint" | "-fprint0" | "-fls" | "-fprintf" => {
                if let Some(file) = args.get(k) {
                    out.path(ctx, file, PathIntent::Write);
                }
                k += if a == "-fprintf" { 2 } else { 1 };
                rule = max(rule, (Command, "find writes a file"));
            }
            s if FIND_NULLARY.contains(&s) => {}
            s if FIND_UNARY.iter().any(|(n, _)| *n == s) => {
                let ty = FIND_UNARY.iter().find(|(n, _)| *n == s).map(|(_, t)| *t);
                match (ty, args.get(k)) {
                    (Some(ty), Some(v)) if ty.accepts(v) => k += 1,
                    _ => return (Unclassified, "find argument outside its type"),
                }
            }
            s if FIND_PATH_UNARY.contains(&s) => {
                if let Some(file) = args.get(k) {
                    out.path(ctx, file, PathIntent::Read);
                }
                k += 1;
            }
            _ => return unknown,
        }
    }
    // `-delete` removes entries below a start point (find never deletes `.` itself), so the
    // start point is checked for containment like a glob directory, not as a delete target;
    // the same for a `-exec` command that changes the files found.
    let intent = if delete || inner_writes {
        PathIntent::Write
    } else {
        PathIntent::Read
    };
    for s in starts {
        out.path(ctx, s, intent);
    }
    rule
}

// ---- databases ------------------------------------------------------------------------------

/// Database clients (contract: DB writes are `destructive_command`): a write keyword in the
/// arguments, a script file, or SQL from standard input. B11 (round 4): anything else is
/// `unclassified` (client options, `ATTACH`, `\connect`, server-side functions and
/// procedures can write without a keyword seen here).
fn sql_rule(name: &str, args: &[String], ctx: &Ctx) -> Rule {
    const WRITES: &[&str] = &[
        "DROP", "DELETE", "TRUNCATE", "UPDATE", "INSERT", "ALTER", "REPLACE",
    ];
    // Client commands that run a program, write or load files, or load code: sqlite3 dot
    // commands, psql / mysql backslash commands, `COPY ... PROGRAM`.
    const DOT: &[&str] = &[
        ".shell", ".system", ".once", ".output", ".import", ".load", ".excel",
    ];
    const BACKSLASH: &[&str] = &[
        "\\!", "\\o", "\\g", "\\copy", "\\w", "\\i", "\\e", "\\setenv", "\\system",
    ];
    let runs: &[&str] = if name == "sqlite3" { DOT } else { BACKSLASH };
    for a in args {
        let lower = a.to_ascii_lowercase();
        if runs.iter().any(|r| lower.contains(r))
            || lower
                .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                .any(|w| w == "program" || w == "system")
        {
            return (Unclassified, "database client command that runs a program");
        }
    }
    for a in args {
        if a == "-f" || a == "--file" || a.starts_with("--file=") || a.starts_with(".read") {
            return (DestructiveCommand, "SQL script from a file");
        }
        let write = a
            .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
            .any(|w| WRITES.iter().any(|k| k.eq_ignore_ascii_case(w)));
        if write {
            return (DestructiveCommand, "SQL write");
        }
    }
    if ctx.stdin {
        return (DestructiveCommand, "SQL from standard input");
    }
    (Unclassified, "database client")
}

// ---- build and test tools (round 4 positive list) -------------------------------------------
//
// These run code from the workspace (build scripts, test files, package scripts, makefiles) by
// design: `command`. Options that load code or programs from elsewhere (`--config`, `-Z`,
// `-toolexec`, `-exec`, `-p` plugins, custom reporters and loggers, `-f` makefiles) are not
// listed, so they are `unclassified`.

/// `args` split at the first `--`.
fn split_dashdash(args: &[String]) -> (&[String], Option<&[String]>) {
    match args.iter().position(|a| a == "--") {
        Some(k) => (&args[..k], Some(&args[k + 1..])),
        None => (args, None),
    }
}

/// Round 9 (audit): `--target` (a target description file may be named), `--target-dir`
/// (writes) and `--timings` (writes a report) are not listed. `--manifest-path` is read
/// (P4-1).
const CARGO_BUILD: Spec = Spec {
    short: "qvr",
    short_val: "pjF",
    long: "quiet verbose release workspace all exclude-all all-features no-default-features \
           all-targets lib bins tests examples benches locked frozen offline keep-going no-run \
           no-fail-fast doc no-deps",
    long_val: "package jobs features exclude manifest-path profile bin example test bench color \
               message-format",
    types: Some(CARGO_BUILD_TYPES),
    abbrev: false,
    ..SPEC
};
/// Round 10: value types of `cargo build|check|test|clippy`.
const CARGO_BUILD_TYPES: &[(&str, Val)] = &[
    ("p", Val::Ident),
    ("package", Val::Ident),
    ("j", Val::Int),
    ("jobs", Val::Int),
    ("F", Val::Ident),
    ("features", Val::Ident),
    ("exclude", Val::Ident),
    ("manifest-path", Val::Path),
    ("profile", Val::Ident),
    ("bin", Val::Ident),
    ("example", Val::Ident),
    ("test", Val::Ident),
    ("bench", Val::Ident),
    ("color", Val::Enum(COLOR_WHEN)),
    (
        "message-format",
        Val::Enum(&[
            "human",
            "short",
            "json",
            "json-diagnostic-short",
            "json-diagnostic-rendered-ansi",
            "json-render-diagnostics",
        ]),
    ),
];
const TEST_HARNESS_TYPES: &[(&str, Val)] = &[
    ("test-threads", Val::Int),
    ("skip", Val::Ident),
    ("color", Val::Enum(COLOR_WHEN)),
    ("format", Val::Enum(&["pretty", "terse", "json", "junit"])),
];
/// Lint names are identifiers (`clippy::all` is not one: `:`).
const CLIPPY_TYPES: &[(&str, Val)] = &[
    ("D", Val::Ident),
    ("W", Val::Ident),
    ("A", Val::Ident),
    ("F", Val::Ident),
    ("deny", Val::Ident),
    ("warn", Val::Ident),
    ("allow", Val::Ident),
    ("forbid", Val::Ident),
    ("cap-lints", Val::Enum(&["allow", "warn", "deny", "forbid"])),
];
const CARGO_FMT_TYPES: &[(&str, Val)] = &[
    ("p", Val::Ident),
    ("package", Val::Ident),
    ("manifest-path", Val::Path),
    (
        "message-format",
        Val::Enum(&["short", "json", "human", "checkstyle"]),
    ),
];
const RUSTFMT_TYPES: &[(&str, Val)] = &[("edition", Val::Enum(&["2015", "2018", "2021", "2024"]))];

/// libtest options after `cargo test --` (`--logfile` writes a file: not listed).
const TEST_HARNESS: Spec = Spec {
    short: "q",
    long: "nocapture show-output ignored include-ignored exact quiet list",
    long_val: "test-threads skip color format",
    types: Some(TEST_HARNESS_TYPES),
    abbrev: false,
    ..SPEC
};
/// Lint levels after `cargo clippy --`.
const CLIPPY_LINTS: Spec = Spec {
    short_val: "DWAF",
    long_val: "deny warn allow forbid cap-lints",
    types: Some(CLIPPY_TYPES),
    abbrev: false,
    ..SPEC
};
const CARGO_FMT: Spec = Spec {
    short: "qv",
    short_val: "p",
    long: "all check quiet verbose",
    long_val: "package manifest-path message-format",
    types: Some(CARGO_FMT_TYPES),
    abbrev: false,
    ..SPEC
};
/// rustfmt options after `cargo fmt --`.
const RUSTFMT: Spec = Spec {
    long: "check",
    long_val: "edition",
    types: Some(RUSTFMT_TYPES),
    abbrev: false,
    ..SPEC
};

/// `cargo [+toolchain] build|check|test|clippy|fmt` (round 4): `fmt` rewrites the sources
/// (`workspace_edit`; `--check` only reads), the others build and run workspace code
/// (`command`).
fn cargo_rule(args: &[String], ctx: &Ctx, out: &mut Out) -> Rule {
    let unknown = (
        Unclassified,
        "cargo subcommand or option not in the known list",
    );
    // Round 9 (audit): `+toolchain` makes rustup pick (and possibly download) a toolchain.
    if args.first().is_some_and(|a| a.starts_with('+')) {
        return (Unclassified, "cargo +toolchain is not audited");
    }
    let Some((sub, rest)) = args.split_first() else {
        return unknown;
    };
    let (before, after) = split_dashdash(rest);
    match sub.as_str() {
        "fmt" => {
            let Some(p) = parse_spec(before, &CARGO_FMT) else {
                return unknown;
            };
            let Some(q) = parse_spec(after.unwrap_or_default(), &RUSTFMT) else {
                return unknown;
            };
            if !p.pos.is_empty() || !q.pos.is_empty() {
                return unknown;
            }
            let check = p.has(&["check"]) || q.has(&["check"]);
            let intent = if check {
                PathIntent::Read
            } else {
                PathIntent::Write
            };
            match p.value(&["manifest-path"]) {
                Some(m) => out.path(ctx, m, intent),
                None => out.path(ctx, ".", intent),
            }
            // Round 5 (4): `fmt` is an external subcommand (`cargo-fmt`) that an alias in
            // `.cargo/config.toml` can replace, so even `--check` may run anything.
            (Command, "cargo fmt (an alias may replace it)")
        }
        "build" | "b" | "check" | "c" | "test" | "t" | "clippy" => {
            let Some(p) = parse_spec(before, &CARGO_BUILD) else {
                return unknown;
            };
            let test = matches!(sub.as_str(), "test" | "t");
            // Round 10: the test name filter is an identifier.
            if p.pos.len() > usize::from(test) || !p.pos.iter().all(|f| is_ident(f)) {
                return unknown;
            }
            let after = after.unwrap_or_default();
            let tail = match sub.as_str() {
                "test" | "t" => parse_spec(after, &TEST_HARNESS)
                    .filter(|q| q.pos.iter().all(|f| is_ident(f)))
                    .map(|_| ()),
                "clippy" => parse_spec(after, &CLIPPY_LINTS)
                    .filter(|q| q.pos.is_empty())
                    .map(|_| ()),
                _ => after.is_empty().then_some(()),
            };
            if tail.is_none() {
                return unknown;
            }
            for f in p.values(&["manifest-path"]) {
                out.path(ctx, f, PathIntent::Read);
            }
            (Command, "cargo build or test")
        }
        _ => unknown,
    }
}

const NPM_RUN: Spec = Spec {
    short: "s",
    short_val: "w",
    long: "silent if-present workspaces include-workspace-root",
    long_val: "workspace",
    types: Some(&[("w", Val::Path), ("workspace", Val::Path)]),
    abbrev: false,
    ..SPEC
};
/// Round 9 (audit): `-F` / `--filter` (selectors that may name paths or graphs) are not listed;
/// `-C` / `--dir` is the working directory (P4-1).
const PNPM_RUN: Spec = Spec {
    short: "rs",
    short_val: "C",
    long: "recursive silent if-present parallel",
    long_val: "dir",
    types: Some(&[("C", Val::Path), ("dir", Val::Path)]),
    abbrev: false,
    ..SPEC
};
const YARN_RUN: Spec = Spec {
    long: "silent",
    types: Some(&[]),
    abbrev: false,
    ..SPEC
};
const BUN_RUN: Spec = Spec {
    long: "silent bun",
    abbrev: false,
    ..SPEC
};
/// `bun test` (`--preload` and coverage output are not listed).
const BUN_TEST: Spec = Spec {
    short_val: "t",
    long: "bail only todo",
    long_val: "timeout test-name-pattern rerun-each",
    abbrev: false,
    ..SPEC
};

/// `npm|pnpm|yarn|bun test` and `... run <script>` (round 4): the script comes from the
/// workspace's `package.json` (`command`). The script name is a name, never a subcommand;
/// extra arguments (handed to the script's program) are not modelled.
fn js_runner_rule(name: &str, args: &[String], ctx: &Ctx, out: &mut Out) -> Rule {
    let unknown = (
        Unclassified,
        "package runner command or option not in the known list",
    );
    let Some((sub, rest)) = args.split_first() else {
        return unknown;
    };
    let test = match (name, sub.as_str()) {
        ("npm", "test" | "t" | "tst") | ("pnpm" | "yarn", "test") => true,
        ("npm", "run" | "run-script" | "rum" | "urn") | ("pnpm" | "yarn" | "bun", "run") => false,
        ("bun", "test") => {
            let Some(p) = parse_spec(rest, &BUN_TEST) else {
                return unknown;
            };
            for f in &p.pos {
                out.path(ctx, f, PathIntent::Read);
            }
            return (Command, "bun test");
        }
        _ => return unknown,
    };
    let spec = match name {
        "npm" => &NPM_RUN,
        "pnpm" => &PNPM_RUN,
        "yarn" => &YARN_RUN,
        _ => &BUN_RUN,
    };
    let Some(p) = parse_spec(rest, spec) else {
        return unknown;
    };
    if p.dashdash {
        return unknown;
    }
    match (test, &p.pos[..]) {
        (true, []) => {}
        // Round 9: `run env` prints the environment (tokens included) in npm and yarn.
        (false, [script]) if script.eq_ignore_ascii_case("env") => {
            return (Unclassified, "run env prints the environment")
        }
        // bun runs a file when the name has a dot (`bun run x.ts`).
        // Round 10: the script name is an identifier.
        (false, [script]) if is_ident(script) && !(name == "bun" && script.contains('.')) => {}
        _ => return unknown,
    }
    for dir in p.values(&["C", "dir"]) {
        out.path(ctx, dir, PathIntent::Cwd);
    }
    // Round 9 (audit): an npm workspace may be named by its path.
    for ws in p.values(&["w", "workspace"]) {
        out.path(ctx, ws, PathIntent::Read);
    }
    (Command, "package script")
}

/// pytest options (`-p` plugins, `-c` / `-o` configuration, `-W` warning filters that import
/// modules, `--rootdir`, `--basetemp` and report files are not listed). Round 10:
/// `--deselect` (a node id, not an identifier) is not listed.
const PYTEST: Spec = Spec {
    short: "qvxsl",
    short_val: "kmnr",
    long: "verbose quiet exitfirst showlocals lf last-failed ff failed-first nf new-first sw \
           stepwise collect-only co strict-markers disable-warnings cache-clear no-header \
           no-summary",
    long_val: "maxfail tb durations ignore capture",
    types: Some(PYTEST_TYPES),
    abbrev: false,
    ..SPEC
};

/// Round 10: value types of pytest.
const PYTEST_TYPES: &[(&str, Val)] = &[
    ("k", Val::Ident),
    ("m", Val::Ident),
    ("n", Val::Ident),
    ("r", Val::Ident),
    ("maxfail", Val::Int),
    (
        "tb",
        Val::Enum(&["auto", "long", "short", "line", "native", "no"]),
    ),
    ("durations", Val::Int),
    ("ignore", Val::Path),
    ("capture", Val::Enum(&["fd", "sys", "no", "tee-sys"])),
];

fn pytest_rule(args: &[String], ctx: &Ctx, out: &mut Out) -> Rule {
    let Some(p) = parse_spec(args, &PYTEST) else {
        return (Unclassified, "pytest option not in the known list");
    };
    // Round 9: `@file` is a file of arguments (pytest 8.2).
    if p.pos.iter().any(|a| a.starts_with('@')) {
        return (Unclassified, "pytest response file");
    }
    for f in p.pos.iter().copied().chain(p.values(&["ignore"])) {
        let mut parts = f.split("::");
        let file = parts.next().unwrap_or_default();
        // Round 10: the test id after `::` is identifiers.
        if !parts.all(is_ident) {
            return (Unclassified, "pytest test id outside its type");
        }
        out.path(ctx, file, PathIntent::Read);
    }
    (Command, "pytest")
}

/// `python`, `python3`, `python3.N`, `py`.
fn is_python(name: &str) -> bool {
    matches!(name, "python" | "python3" | "py")
        || name
            .strip_prefix("python3.")
            .is_some_and(|v| !v.is_empty() && v.chars().all(|c| c.is_ascii_digit()))
}

/// Round 9 (audit): interpreter options before `-m pytest` (no `.pyc` files, unbuffered).
const PYTHON_FLAGS: &[&str] = &["-B", "-u"];

/// A Python interpreter only as `python [-B] [-u] -m pytest ...` (round 4: code from `-c`,
/// standard input, a script or any other module is `unclassified`).
fn python_rule(args: &[String], ctx: &Ctx, out: &mut Out) -> Rule {
    let mut k = 0;
    while args
        .get(k)
        .is_some_and(|a| PYTHON_FLAGS.contains(&a.as_str()))
    {
        k += 1;
    }
    match (
        args.get(k).map(String::as_str),
        args.get(k + 1).map(String::as_str),
    ) {
        (Some("-m"), Some("pytest")) => pytest_rule(&args[k + 2..], ctx, out),
        _ => (Unclassified, "interpreter runs code that is not modelled"),
    }
}

/// `node --test` options; the reporter must be a built-in one (a module name loads code).
const NODE_TEST: Spec = Spec {
    long: "test test-only experimental-test-coverage",
    long_val: "test-name-pattern test-skip-pattern test-reporter test-reporter-destination \
               test-concurrency test-timeout test-shard",
    abbrev: false,
    ..SPEC
};

/// `node --test [files]` only (round 4).
fn node_rule(args: &[String], ctx: &Ctx, out: &mut Out) -> Rule {
    let unknown = (Unclassified, "node runs code that is not modelled");
    let Some(p) = parse_spec(args, &NODE_TEST) else {
        return unknown;
    };
    if !p.has(&["test"]) || p.dashdash {
        return unknown;
    }
    let builtin = ["spec", "tap", "dot", "junit", "lcov"];
    if p.values(&["test-reporter"])
        .iter()
        .any(|r| !builtin.contains(r))
    {
        return unknown;
    }
    // Round 13: no literal skips (`stdout` and `stderr` go to P4-1 like any path; `node` is
    // never a low class anyway).
    for dest in p.values(&["test-reporter-destination"]) {
        out.option_path(ctx, dest, PathIntent::Write);
    }
    for f in &p.pos {
        out.path(ctx, f, PathIntent::Read);
    }
    (Command, "node --test")
}

/// Round 9 (audit): `go test` flags without a value. `-c` (writes a test binary), `-msan` and
/// `-asan` are not listed.
const GO_TEST_BOOL: &[&str] = &[
    "v", "race", "short", "failfast", "x", "n", "a", "trimpath", "cover", "json", "benchmem",
];
/// Round 9 (audit): `go test` flags with a value. `-o` and `-coverprofile` (write files) and
/// `-coverpkg` (package patterns) are not listed; `-mod` takes `readonly` or `vendor` only.
/// Round 10: with the type of each value.
const GO_TEST_VALUE: &[(&str, Val)] = &[
    ("run", Val::Ident),
    ("skip", Val::Ident),
    ("count", Val::Int),
    ("timeout", Val::Ident),
    ("bench", Val::Ident),
    ("benchtime", Val::Ident),
    ("cpu", Val::Int),
    ("parallel", Val::Int),
    ("tags", Val::Ident),
    ("p", Val::Int),
    ("mod", Val::Enum(GO_MOD_VALUES)),
    ("covermode", Val::Enum(&["set", "count", "atomic"])),
    ("shuffle", Val::Ident),
];
/// Round 9 (B5): the `-mod` values allowed (`mod` updates `go.mod` and downloads modules).
const GO_MOD_VALUES: &[&str] = &["readonly", "vendor"];

/// Round 9 (B5): a local package pattern: `.` or a relative path starting with `./` (`./...`
/// included). Anything else may name a module that is downloaded and run.
fn go_local_package(pkg: &str) -> bool {
    pkg == "." || pkg.starts_with("./")
}

/// `go test` only (round 7; round 9 audit). Flags take one or two dashes and `=value` or a
/// separate value. `-toolexec`, `-exec`, `-vettool`, `-ldflags`, `-gcflags`, `-asmflags`,
/// `-overlay`, `-pgo` and `-args` run or load other programs or files: not listed. Packages
/// are local ([`go_local_package`]) and go to P4-1 (the `...` suffix removed).
fn go_rule(args: &[String], ctx: &Ctx, out: &mut Out) -> Rule {
    let unknown = (Unclassified, "go subcommand or flag not in the known list");
    let Some((sub, rest)) = args.split_first() else {
        return unknown;
    };
    if sub != "test" {
        return unknown;
    }
    let mut k = 0;
    let mut pos: Vec<&str> = Vec::new();
    while let Some(a) = rest.get(k) {
        k += 1;
        let Some(flag) = a.strip_prefix("--").or_else(|| a.strip_prefix('-')) else {
            pos.push(a);
            continue;
        };
        let (name, attached) = match flag.split_once('=') {
            Some((n, v)) => (n, Some(v)),
            None => (flag, None),
        };
        if GO_TEST_BOOL.contains(&name) {
            if attached.is_some_and(|v| !matches!(v, "true" | "false")) {
                return unknown;
            }
        } else if let Some((_, ty)) = GO_TEST_VALUE.iter().find(|(n, _)| *n == name) {
            let value = match attached {
                Some(v) => v,
                None => {
                    k += 1;
                    match rest.get(k - 1) {
                        Some(v) => v.as_str(),
                        None => return unknown,
                    }
                }
            };
            if !ty.accepts(value) {
                return (Unclassified, "go flag value outside its type");
            }
        } else {
            return unknown;
        }
    }
    for pkg in pos {
        if !go_local_package(pkg) {
            return (Unclassified, "go package that is not a local path");
        }
        let dir = pkg.strip_suffix("...").unwrap_or(pkg);
        out.path(ctx, dir, PathIntent::Read);
    }
    (Command, "go test")
}

/// GNU make without `-f`, `--eval`, `-I`, `-e` or variable assignments; `-C` changes the
/// directory.
const MAKE: Spec = Spec {
    short: "knsBiq",
    short_val: "C",
    short_opt: "j",
    long: "keep-going dry-run just-print silent quiet always-make ignore-errors question",
    long_val: "directory",
    long_opt: "jobs",
    types: Some(MAKE_TYPES),
    abbrev: false,
    ..SPEC
};

/// Round 10: value types of make.
const MAKE_TYPES: &[(&str, Val)] = &[
    ("C", Val::Path),
    ("directory", Val::Path),
    ("j", Val::Int),
    ("jobs", Val::Int),
];

fn make_rule(args: &[String], ctx: &Ctx, out: &mut Out) -> Rule {
    let unknown = (
        Unclassified,
        "make option or argument not in the known list",
    );
    let Some(p) = parse_spec(args, &MAKE) else {
        return unknown;
    };
    // Round 10: targets are identifiers.
    if p.dashdash || !p.pos.iter().all(|t| is_ident(t)) {
        return unknown;
    }
    let dirs = p.values(&["C", "directory"]);
    if dirs.len() > 1 {
        return unknown;
    }
    for dir in dirs {
        out.path(ctx, dir, PathIntent::Cwd);
    }
    (Command, "make")
}

/// `dotnet build|test` (round 4). MSBuild switches (`-p:`, `/p:`), `--logger` (loads an
/// assembly), `--settings` and other options are not listed.
/// Round 9 (audit): `-o` / `--output` (writes), `-r` / `--runtime` and `-a` / `--arch` (restore
/// runtime packs the project does not declare) are not listed.
const DOTNET: Spec = Spec {
    long: "no-restore no-build nologo no-incremental no-dependencies",
    short_val: "cfv",
    long_val: "configuration framework verbosity filter",
    types: Some(DOTNET_TYPES),
    abbrev: false,
    ..SPEC
};

/// Round 10: value types of `dotnet build|test`.
const DOTNET_TYPES: &[(&str, Val)] = &[
    ("c", Val::Ident),
    ("configuration", Val::Ident),
    ("f", Val::Ident),
    ("framework", Val::Ident),
    (
        "v",
        Val::Enum(&[
            "q",
            "quiet",
            "m",
            "minimal",
            "n",
            "normal",
            "d",
            "detailed",
            "diag",
            "diagnostic",
        ]),
    ),
    (
        "verbosity",
        Val::Enum(&[
            "q",
            "quiet",
            "m",
            "minimal",
            "n",
            "normal",
            "d",
            "detailed",
            "diag",
            "diagnostic",
        ]),
    ),
    ("filter", Val::Ident),
];

fn dotnet_rule(args: &[String], ctx: &Ctx, out: &mut Out) -> Rule {
    let unknown = (
        Unclassified,
        "dotnet command or option not in the known list",
    );
    let Some((sub, rest)) = args.split_first() else {
        return unknown;
    };
    if !matches!(sub.as_str(), "build" | "test") {
        return unknown;
    }
    let Some(p) = parse_spec(rest, &DOTNET) else {
        return unknown;
    };
    if p.dashdash || p.pos.iter().any(|a| a.starts_with('/')) || p.pos.len() > 1 {
        return unknown;
    }
    // Round 9: `@file` is an MSBuild response file.
    if p.pos.iter().any(|a| a.starts_with('@')) {
        return (Unclassified, "dotnet response file");
    }
    if sub == "build" && p.has(&["filter"]) {
        return unknown;
    }
    for f in &p.pos {
        out.path(ctx, f, PathIntent::Read);
    }
    (Command, "dotnet build or test")
}

// ---- round 9 audit table --------------------------------------------------------------------

/// Round 9: the option audit of every rule that can give `read_only` or `command`. The table
/// ([`audit::AUDIT`]) lists each allowed option and positional shape with what it does, and
/// notable options that were removed; `audit::audit_table_matches_the_rules` compares the
/// allowed options with the sets the rules use, and `audit::path_options_reach_p4_1` checks
/// that each path item goes to P4-1. The same table is in PR #112's description (section
/// 「第 9 輪」, generated by `audit::print_audit_table`).
#[cfg(test)]
mod audit {
    use super::*;
    use std::collections::BTreeSet;

    /// What an item does.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(super) enum Fx {
        /// None of (a)-(d): allowed.
        Plain,
        /// (a) reads a path: allowed, checked by P4-1.
        Path,
        /// (b) reads a list of paths or an argument file: removed.
        List,
        /// (c) follows symbolic links or junctions: removed.
        Links,
        /// (d) runs a program, uses the network or downloads: removed.
        Exec,
        /// Removed for another reason (writes a file, never ends, changes where programs are
        /// found, or not needed).
        Other,
    }
    use Fx::*;

    impl Fx {
        fn allowed(self) -> bool {
            matches!(self, Plain | Path)
        }
    }

    /// A value type as the audit table writes it.
    fn label(ty: Option<Val>) -> String {
        match ty {
            None => "UNTYPED".to_owned(),
            Some(Val::Path) => "path".to_owned(),
            Some(Val::Int) => "int".to_owned(),
            Some(Val::Ident) => "ident".to_owned(),
            Some(Val::Pattern) => "pattern".to_owned(),
            Some(Val::Enum(names)) => format!("enum: {}", names.join(", ")),
        }
    }

    fn lookup(types: &[(&str, Val)], name: &str) -> Option<Val> {
        types.iter().find(|(n, _)| *n == name).map(|(_, t)| *t)
    }

    /// Items of a [`Spec`] with their value types (`-` for none): `-x`, `-x <v>`, `-x[v]`,
    /// `--name`, `--name <v>`, `--name[=v]`, `-<n>`. Every typed name is an option with a value.
    fn spec_items(spec: &Spec) -> Vec<(String, String)> {
        assert!(!spec.abbrev && !spec.negate && spec.deny.is_empty());
        let types = spec.types.expect("an audited spec has value types");
        let valued: Vec<String> = spec
            .short_val
            .chars()
            .chain(spec.short_opt.chars())
            .map(String::from)
            .chain(spec.long_val.split_whitespace().map(str::to_owned))
            .chain(spec.long_opt.split_whitespace().map(str::to_owned))
            .collect();
        for (n, _) in types {
            assert!(
                valued.iter().any(|v| v == n),
                "type for {n}, which takes no value"
            );
        }
        let ty = |n: &str| label(lookup(types, n));
        let mut v = Vec::new();
        v.extend(
            spec.short
                .chars()
                .map(|c| (format!("-{c}"), "-".to_owned())),
        );
        v.extend(
            spec.short_val
                .chars()
                .map(|c| (format!("-{c} <v>"), ty(&c.to_string()))),
        );
        v.extend(
            spec.short_opt
                .chars()
                .map(|c| (format!("-{c}[v]"), ty(&c.to_string()))),
        );
        v.extend(
            spec.long
                .split_whitespace()
                .map(|n| (format!("--{n}"), "-".to_owned())),
        );
        v.extend(
            spec.long_val
                .split_whitespace()
                .map(|n| (format!("--{n} <v>"), ty(n))),
        );
        v.extend(
            spec.long_opt
                .split_whitespace()
                .map(|n| (format!("--{n}[=v]"), ty(n))),
        );
        if spec.numeric {
            v.push(("-<n>".to_owned(), "int".to_owned()));
        }
        v
    }

    /// Items of PowerShell parameter lists with their value types: `-name`, `-name <v>`.
    fn ps_items(switches: &str, values: &str, types: &[(&str, Val)]) -> Vec<(String, String)> {
        let mut v: Vec<(String, String)> = switches
            .split_whitespace()
            .map(|n| (format!("-{n}"), "-".to_owned()))
            .collect();
        v.extend(values.split_whitespace().map(|n| {
            let ty = lookup(types, n).or_else(|| lookup(PS_COMMON_TYPES, n));
            (format!("-{n} <v>"), label(ty))
        }));
        v
    }

    fn flags(list: &[&str]) -> Vec<(String, String)> {
        list.iter()
            .map(|f| ((*f).to_owned(), "-".to_owned()))
            .collect()
    }

    fn valued(list: &[(&str, Val)], render: impl Fn(&str) -> String) -> Vec<(String, String)> {
        list.iter()
            .map(|(n, t)| (render(n), label(Some(*t))))
            .collect()
    }

    /// The option sets the rules use, by rule name, with each option's value type (positional
    /// shapes are not options and are not compared here; [`value_types_are_enforced`] runs
    /// them).
    fn surfaces() -> Vec<(&'static str, Vec<(String, String)>)> {
        let mut timeout: Vec<(String, String)> = TIMEOUT
            .value
            .iter()
            .map(|o| (format!("{o} <v>"), "ident".to_owned()))
            .collect();
        timeout.extend(flags(TIMEOUT.flags));
        let mut shell: Vec<(String, String)> = SHELL_SHORT
            .chars()
            .map(|c| (format!("-{c}"), "-".to_owned()))
            .collect();
        shell.extend(flags(SHELL_LONG));
        let mut ps: Vec<(String, String)> = PS_EXE_SWITCHES
            .iter()
            .map(|s| (format!("-{s}"), "-".to_owned()))
            .collect();
        ps.extend(
            PS_EXE_COMMAND
                .iter()
                .map(|s| (format!("-{s} <text>"), "command".to_owned())),
        );
        ps.extend(
            PS_EXE_ENCODED
                .iter()
                .map(|s| (format!("-{s} <v>"), "command".to_owned())),
        );
        let mut go: Vec<(String, String)> = GO_TEST_BOOL
            .iter()
            .map(|f| (format!("-{f}"), "-".to_owned()))
            .collect();
        go.extend(valued(GO_TEST_VALUE, |n| format!("-{n} <v>")));
        let mut find = flags(FIND_LEADING);
        find.extend(flags(FIND_NULLARY));
        find.extend(valued(FIND_UNARY, |n| format!("{n} <v>")));
        find.extend(
            FIND_PATH_UNARY
                .iter()
                .map(|p| (format!("{p} <v>"), "path".to_owned())),
        );
        vec![
            ("NAME=value", valued(ALLOWED_ENV, |n| format!("{n}=<v>"))),
            ("env", Vec::new()),
            ("time", Vec::new()),
            ("timeout", timeout),
            ("bash|sh|dash", shell),
            ("powershell|pwsh", ps),
            ("git (global)", flags(GIT_GLOBAL)),
            ("git status", spec_items(&GIT_STATUS)),
            ("git log|show|diff", spec_items(&GIT_READ)),
            ("ls", spec_items(&LS)),
            ("cat", spec_items(&CAT)),
            ("head", spec_items(&HEAD)),
            ("tail", spec_items(&TAIL)),
            ("wc", spec_items(&WC)),
            ("grep", spec_items(&GREP)),
            ("rg", spec_items(&RG)),
            ("find", find),
            ("sed", flags(SED_FLAGS)),
            ("pwd", flags(PWD_FLAGS)),
            ("echo", Vec::new()),
            ("true|false", Vec::new()),
            ("cd|chdir|pushd", flags(CD_POSIX_FLAGS)),
            (
                "Set-Location",
                ps_items(
                    SET_LOCATION_SWITCHES,
                    SET_LOCATION_VALUES,
                    SET_LOCATION_TYPES,
                ),
            ),
            (
                "Get-ChildItem",
                ps_items(GCI_SWITCHES, GCI_VALUES, GCI_TYPES),
            ),
            ("Get-Content", ps_items(GC_SWITCHES, GC_VALUES, GC_TYPES)),
            (
                "Select-String",
                ps_items(SLS_SWITCHES, SLS_VALUES, SLS_TYPES),
            ),
            (
                "Write-Output",
                ps_items(
                    WRITE_OUTPUT_SWITCHES,
                    WRITE_OUTPUT_VALUES,
                    WRITE_OUTPUT_TYPES,
                ),
            ),
            (
                "Get-Location",
                ps_items(
                    GET_LOCATION_SWITCHES,
                    GET_LOCATION_VALUES,
                    GET_LOCATION_TYPES,
                ),
            ),
            (
                "PowerShell common",
                ps_items(PS_COMMON, PS_COMMON_VAL, PS_COMMON_TYPES),
            ),
            ("cargo build|check|test|clippy", spec_items(&CARGO_BUILD)),
            ("cargo test --", spec_items(&TEST_HARNESS)),
            ("cargo clippy --", spec_items(&CLIPPY_LINTS)),
            ("cargo fmt", spec_items(&CARGO_FMT)),
            ("cargo fmt --", spec_items(&RUSTFMT)),
            ("npm run|test", spec_items(&NPM_RUN)),
            ("pnpm run|test", spec_items(&PNPM_RUN)),
            ("yarn run|test", spec_items(&YARN_RUN)),
            ("pytest", spec_items(&PYTEST)),
            ("python -m pytest", flags(PYTHON_FLAGS)),
            ("go test", go),
            ("make", spec_items(&MAKE)),
            ("dotnet build|test", spec_items(&DOTNET)),
        ]
    }

    /// The audit table: `(rule, effect, value type, items, note)`, items separated by `"; "`.
    /// The value type (round 10) is `-` for an option without a value, `int`, `ident`, `path`,
    /// `pattern`, `command` (classified itself), `enum: <names>`, or a shape for a positional.
    /// Items that start with `<` are positional shapes (not options; [`value_types_are_enforced`]
    /// runs the typed ones). The removed rows (`List`, `Links`, `Exec`, `Other`) name notable
    /// options and are not complete: every option that is not allowed makes the command
    /// unclassified.
    const AUDIT: &[(&str, Fx, &str, &str, &str)] = &[
        ("NAME=value", Plain, "ident", "RUST_LOG=<v>; FORCE_COLOR=<v>; NO_COLOR=<v>; CI=<v>; NODE_ENV=<v>; PYTHONUNBUFFERED=<v>; PYTHONDONTWRITEBYTECODE=<v>; TZ=<v>; LANG=<v>; LC_ALL=<v>", "only these names; any other assignment is unclassified"),
        ("NAME=value", Plain, "enum: 0, 1, full", "RUST_BACKTRACE=<v>; RUST_LIB_BACKTRACE=<v>", ""),
        ("NAME=value", Plain, "enum: always, never, auto", "CARGO_TERM_COLOR=<v>", ""),
        ("env", Plain, "as NAME=value", "<NAME>=<v>", "assignments only, as for NAME=value"),
        ("env", Other, "-", "-i; -u <v>; -0; -v; --debug; --", "change where the program is found or are not needed"),
        ("env", Other, "-", "-S <v>; -C <v>", "split a string or change the working directory (unclassified)"),
        ("time", Other, "-", "-p; -v; -f <v>; -a; -q", "not needed (-o FILE writes)"),
        ("timeout", Plain, "ident", "-s <v>; --signal <v>; -k <v>; --kill-after <v>", ""),
        ("timeout", Plain, "-", "--foreground; --preserve-status; -v; --verbose", ""),
        ("timeout", Plain, "ident", "<duration>", ""),
        ("bash|sh|dash", Plain, "-", "-c; -e; -u; -x; --norc; --noprofile; --posix", "-c takes one word; -e, -u and -x combine (-ec)"),
        ("bash|sh|dash", Plain, "command", "<command string>", "classified as a command"),
        ("bash|sh|dash", Exec, "-", "--debugger", "runs the debugger profile"),
        ("bash|sh|dash", Exec, "-", "-i; -l; --login; --rcfile <v>", "read startup files (unclassified)"),
        ("bash|sh|dash", Other, "-", "-o <v>; -O <v>; +<letters>; other letters", "change how the string runs"),
        ("bash|sh|dash", Exec, "-", "zsh; ksh; fish", "read startup files even with -c"),
        ("powershell|pwsh", Plain, "-", "-noprofile; -nop; -nologo; -nol; -noninteractive; -noni", "-NoProfile is required; -Command takes the rest of the line"),
        ("powershell|pwsh", Plain, "command", "-command <text>; -c <text>; -encodedcommand <v>; -e <v>; -enc <v>", ""),
        ("powershell|pwsh", Exec, "-", "(without -NoProfile)", "profile scripts outside the workspace run"),
        ("powershell|pwsh", Other, "-", "-sta; -mta; -executionpolicy <v>", "not needed"),
        ("powershell|pwsh", Exec, "-", "-file <v>; -commandwithargs <v>; -configurationname <v>; -settingsfile <v>", "run or load files (unclassified)"),
        ("git (global)", Plain, "-", "--no-pager; -P; --no-optional-locks; --no-advice; --literal-pathspecs; --glob-pathspecs; --noglob-pathspecs; --icase-pathspecs; --no-replace-objects; --no-lazy-fetch", ""),
        ("git (global)", Exec, "-", "-p; --paginate", "run the pager"),
        ("git (global)", Other, "-", "--list-cmds=<v>", "reads PATH directories outside the workspace"),
        ("git (global)", Other, "-", "--namespace <v>", "not needed"),
        ("git (global)", Exec, "-", "-C <v>; --git-dir <v>; --work-tree <v>; -c <v>; --config-env <v>; --exec-path <v>; --bare", "another repository or configuration, which may run programs (unclassified)"),
        ("git status", Plain, "-", "-s; -b; -z; --short; --branch; --show-stash; --long; --null; --ahead-behind; --no-ahead-behind; --renames; --no-renames; --no-column", "exact names, no abbreviations"),
        ("git status", Plain, "enum: v1, v2", "--porcelain[=v]", ""),
        ("git status", Plain, "enum: none, untracked, dirty, all", "--ignore-submodules[=v]", ""),
        ("git status", Plain, "enum: always, never, auto, column, row, plain, dense, nodense", "--column[=v]", ""),
        ("git status", Plain, "int", "--find-renames[=v]", ""),
        ("git status", Path, "path", "<pathspec>", ""),
        ("git status", Exec, "-", "-v; --verbose", "prints a diff (diff drivers and textconv)"),
        ("git status", Links, "-", "-u[v]; --untracked-files[=v]; --ignored[=v]", "round 10 (B3): list untracked or ignored files, walking directories (junctions on Windows)"),
        ("git log|show|diff", Plain, "-", "-p; -u; -s; -R; -w; -b; --oneline; --graph; --all; --abbrev-commit; --no-abbrev-commit; --name-only; --name-status; --numstat; --shortstat; --summary; --compact-summary; --patch; --no-patch; --raw; --reverse; --first-parent; --merges; --no-merges; --follow; --date-order; --topo-order; --left-right; --boundary; --parents; --children; --relative-date; --cached; --staged; --quiet; --exit-code; --check; --text; --ignore-all-space; --ignore-space-change; --ignore-blank-lines; --minimal; --patience; --histogram; --no-color; --no-ext-diff; --no-textconv; --no-renames; --full-index", "exact names; --format and --pretty take a built-in name only (GIT_PRETTY_NAMES)"),
        ("git log|show|diff", Plain, "int", "-n <v>; -U[v]; -M[v]; --max-count <v>; --skip <v>; --stat[=v]; --unified[=v]; --abbrev[=v]; --find-renames[=v]; -<n>", ""),
        ("git log|show|diff", Plain, "ident", "-S <v>; -G <v>; --since <v>; --after <v>; --until <v>; --before <v>; --author <v>; --committer <v>; --grep <v>; --diff-filter <v>", ""),
        ("git log|show|diff", Plain, "enum: oneline, short, medium, full, fuller, reference, raw", "--format <v>; --pretty[=v]", ""),
        ("git log|show|diff", Plain, "enum: relative, local, iso, iso8601, iso-strict, iso8601-strict, rfc, rfc2822, short, raw, human, unix, default", "--date <v>", ""),
        ("git log|show|diff", Plain, "enum: short, full, auto, no", "--decorate[=v]", ""),
        ("git log|show|diff", Plain, "enum: always, never, auto", "--color[=v]", ""),
        ("git log|show|diff", Plain, "enum: color, plain, porcelain, none", "--word-diff[=v]", ""),
        ("git log|show|diff", Path, "path", "<revision or path>", "a revision cannot be told from a path, so every positional goes to P4-1"),
        ("git log|show|diff", Exec, "-", "--ext-diff; --textconv; --show-signature; --submodule[=v]; %G placeholders", "run diff programs, gpg or git in another repository"),
        ("git log|show|diff", List, "-", "--stdin", "reads revisions and paths from standard input"),
        ("git log|show|diff", Other, "-", "-O <v>; --orderfile <v>; --output <v>; --mailmap; --use-mailmap; -L <v>; --no-index", "files named by an option or configuration, or paths outside the repository"),
        ("git log|show|diff", Other, "-", "--relative[=v]", "round 10: a path value"),
        ("ls", Plain, "-", "-a; -A; -b; -B; -c; -C; -d; -D; -f; -F; -g; -G; -h; -i; -k; -l; -m; -n; -N; -o; -p; -q; -Q; -r; -R; -s; -S; -t; -u; -U; -v; -x; -X; -Z; -1; --all; --almost-all; --author; --escape; --ignore-backups; --directory; --dired; --file-type; --full-time; --group-directories-first; --no-group; --human-readable; --si; --inode; --kibibytes; --literal; --numeric-uid-gid; --hide-control-chars; --show-control-chars; --quote-name; --recursive; --reverse; --size; --context; --zero; --help; --version", ""),
        ("ls", Plain, "ident", "-I <v>; --block-size <v>; --hide <v>; --ignore <v>", ""),
        ("ls", Plain, "int", "-T <v>; -w <v>; --tabsize <v>; --width <v>", ""),
        ("ls", Plain, "enum: across, commas, horizontal, long, single-column, verbose, vertical", "--format <v>", ""),
        ("ls", Plain, "enum: none, slash, file-type, classify", "--indicator-style <v>", ""),
        ("ls", Plain, "enum: literal, locale, shell, shell-always, shell-escape, shell-escape-always, c, escape", "--quoting-style <v>", ""),
        ("ls", Plain, "enum: none, size, time, version, extension, width, name", "--sort <v>", ""),
        ("ls", Plain, "enum: atime, access, use, ctime, status, mtime, modification, birth, creation", "--time <v>", ""),
        ("ls", Plain, "enum: full-iso, long-iso, iso, locale", "--time-style <v>", ""),
        ("ls", Plain, "enum: always, yes, force, never, no, none, auto, tty, if-tty", "--color[=v]; --classify[=v]; --hyperlink[=v]", ""),
        ("ls", Path, "path", "<path>", ""),
        ("ls", Links, "-", "-L; -H; --dereference; --dereference-command-line; --dereference-command-line-symlink-to-dir", ""),
        ("cat", Plain, "-", "-A; -b; -e; -E; -n; -s; -t; -T; -u; -v; --show-all; --number-nonblank; --show-ends; --number; --squeeze-blank; --show-tabs; --show-nonprinting; --help; --version", ""),
        ("cat", Path, "path", "<path>", ""),
        ("head", Plain, "-", "-q; -v; -z; --quiet; --silent; --verbose; --zero-terminated; --help; --version", ""),
        ("head", Plain, "int", "-n <v>; -c <v>; --bytes <v>; --lines <v>; -<n>", ""),
        ("head", Path, "path", "<path>", ""),
        ("tail", Plain, "-", "-q; -v; -z; --quiet; --silent; --verbose; --zero-terminated; --help; --version", ""),
        ("tail", Plain, "int", "-n <v>; -c <v>; --bytes <v>; --lines <v>; -<n>", ""),
        ("tail", Path, "path", "<path>", ""),
        ("tail", Other, "-", "-f; -F; --follow[=v]; --retry; -s <v>; --sleep-interval <v>; --pid <v>; --max-unchanged-stats <v>", "reopen a path by name and never end"),
        ("wc", Plain, "-", "-c; -m; -l; -L; -w; --bytes; --chars; --lines; --words; --max-line-length; --help; --version", ""),
        ("wc", Plain, "enum: auto, always, only, never", "--total[=v]", ""),
        ("wc", Path, "path", "<path>", ""),
        ("wc", List, "-", "--files0-from <v>", ""),
        ("grep", Plain, "-", "-E; -F; -G; -P; -i; -y; -w; -x; -z; -s; -v; -V; -c; -L; -l; -H; -h; -n; -o; -b; -q; -r; -a; -I; -U; -T; -Z; --extended-regexp; --fixed-strings; --basic-regexp; --perl-regexp; --ignore-case; --no-ignore-case; --word-regexp; --line-regexp; --null-data; --no-messages; --invert-match; --version; --help; --count; --files-with-matches; --files-without-match; --only-matching; --quiet; --silent; --byte-offset; --with-filename; --no-filename; --line-number; --initial-tab; --null; --text; --recursive; --line-buffered; --binary", "-r follows only links named on the command line (P4-1 resolves them)"),
        ("grep", Plain, "pattern", "-e <v>; --regexp <v>", ""),
        ("grep", Plain, "int", "-m <v>; -A <v>; -B <v>; -C <v>; --max-count <v>; --context <v>; --after-context <v>; --before-context <v>; -<n>", ""),
        ("grep", Plain, "enum: read, skip, recurse", "-d <v>; --directories <v>", ""),
        ("grep", Plain, "ident", "--label <v>; --include <v>; --exclude <v>; --exclude-dir <v>", ""),
        ("grep", Plain, "enum: binary, text, without-match", "--binary-files <v>", ""),
        ("grep", Plain, "enum: always, never, auto", "--color[=v]; --colour[=v]", ""),
        ("grep", Path, "path", "-f <v>; --file <v>; --exclude-from <v>", "the pattern or exclude file is read"),
        ("grep", Path, "path", "<path>", "after the pattern"),
        ("grep", Links, "-", "-R; --dereference-recursive", ""),
        ("grep", Other, "-", "-D <v>; --devices <v>", "read devices"),
        ("rg", Plain, "-", "-i; -S; -s; -F; -w; -x; -v; -c; -l; -n; -N; -H; -I; -o; -q; -U; -u; -a; -P; -.; -0; -h; -V; -b; -p; --ignore-case; --smart-case; --case-sensitive; --fixed-strings; --word-regexp; --line-regexp; --invert-match; --count; --count-matches; --files; --files-with-matches; --files-without-match; --line-number; --no-line-number; --with-filename; --no-filename; --only-matching; --quiet; --multiline; --multiline-dotall; --hidden; --no-hidden; --no-ignore; --no-ignore-vcs; --no-ignore-dot; --no-ignore-parent; --no-ignore-global; --no-ignore-files; --no-ignore-exclude; --no-follow; --pcre2; --json; --vimgrep; --heading; --no-heading; --column; --no-column; --trim; --stats; --sort-files; --no-messages; --null; --null-data; --text; --unrestricted; --byte-offset; --pretty; --crlf; --passthru; --max-columns-preview; --type-list; --no-config; --help; --version", ""),
        ("rg", Plain, "pattern", "-e <v>; --regexp <v>", ""),
        ("rg", Plain, "ident", "-E <v>; -g <v>; -t <v>; -T <v>; -r <v>; --glob <v>; --iglob <v>; --type <v>; --type-not <v>; --max-filesize <v>; --replace <v>; --encoding <v>; --type-clear <v>", ""),
        ("rg", Plain, "int", "-m <v>; -A <v>; -B <v>; -C <v>; -j <v>; -M <v>; --max-count <v>; --after-context <v>; --before-context <v>; --context <v>; --threads <v>; --max-columns <v>; --max-depth <v>", ""),
        ("rg", Plain, "enum: none, path, modified, accessed, created", "--sort <v>; --sortr <v>", ""),
        ("rg", Plain, "enum: never, auto, always, ansi", "--color <v>", ""),
        ("rg", Plain, "enum: default, pcre2, auto", "--engine <v>", ""),
        ("rg", Path, "path", "-f <v>; --file <v>; --ignore-file <v>", "the pattern or ignore file is read"),
        ("rg", Path, "path", "<path>", "after the pattern"),
        ("rg", Links, "-", "-L; --follow", ""),
        ("rg", Exec, "-", "--pre <v>; --pre-glob <v>; -z; --search-zip; --hostname-bin <v>", ""),
        ("rg", Other, "-", "--colors <v>; --type-add <v>; --context-separator <v>; --field-match-separator <v>; --field-context-separator <v>; --path-separator <v>", "round 10: values that are not identifiers"),
        ("find", Plain, "-", "-P; -empty; -false; -nogroup; -nouser; -true; -depth; -d; -ignore_readdir_race; -mount; -noignore_readdir_race; -noleaf; -warn; -nowarn; -xdev; -ls; -print; -print0; -prune; -quit; -not; -a; -and; -o; -or; (; ); !; ,; -help; --help; -version; --version", ""),
        ("find", Plain, "int", "-amin <v>; -atime <v>; -cmin <v>; -ctime <v>; -gid <v>; -inum <v>; -links <v>; -mmin <v>; -mtime <v>; -perm <v>; -size <v>; -uid <v>; -used <v>; -maxdepth <v>; -mindepth <v>", ""),
        ("find", Plain, "ident", "-fstype <v>; -group <v>; -ilname <v>; -iname <v>; -ipath <v>; -iregex <v>; -iwholename <v>; -lname <v>; -name <v>; -path <v>; -regex <v>; -user <v>; -wholename <v>", ""),
        ("find", Plain, "enum: b, c, d, p, f, l, s, D", "-type <v>", ""),
        ("find", Plain, "enum: findutils-default, ed, emacs, gnu-awk, grep, posix-awk, awk, posix-basic, posix-egrep, egrep, posix-extended, posix-minimal-basic, sed", "-regextype <v>", ""),
        ("find", Path, "path", "-anewer <v>; -cnewer <v>; -newer <v>; -samefile <v>", "find reads the file's times or identity"),
        ("find", Path, "path", "<start point>", ""),
        ("find", Links, "-", "-H; -L; -follow; -xtype <v>; -readable; -writable; -executable", "follow links or test a link's target"),
        ("find", List, "-", "-files0-from <v>", ""),
        ("find", Other, "-", "-D <v>; -O<n>; -newerXY <v>", "not needed"),
        ("find", Other, "-", "-context <v>; -printf <v>", "round 10: a format or an SELinux context, not an identifier"),
        ("sed", Plain, "-", "-n", ""),
        ("sed", Plain, "shape", "<script>", "Np, N,Mp, N,$p (with -n) or Nq only"),
        ("sed", Path, "path", "<path>", ""),
        ("pwd", Plain, "-", "-L; -P", ""),
        ("echo", Plain, "ident", "<word>", "nothing is read"),
        ("true|false", Plain, "-", "<no arguments>", "any argument is unclassified"),
        ("cd|chdir|pushd", Plain, "-", "-L; -P", ""),
        ("cd|chdir|pushd", Path, "path", "<directory>", ""),
        ("cd|chdir|pushd", Other, "-", "-e; -@", "not needed"),
        ("Set-Location", Plain, "-", "-passthru", ""),
        ("Set-Location", Path, "path", "-path <v>; -literalpath <v>; -pspath <v>; -lp <v>", "the new working directory"),
        ("Set-Location", Path, "path", "<path>", ""),
        ("Set-Location", Other, "-", "-stackname <v>", "not needed"),
        ("Get-ChildItem", Plain, "-", "-force; -name; -directory; -file; -hidden; -readonly; -system; -ad; -af; -ah; -as", "exact names (no prefixes); -Recurse and -Depth are not listed"),
        ("Get-ChildItem", Plain, "ident", "-filter <v>; -include <v>; -exclude <v>", ""),
        ("Get-ChildItem", Plain, "enum: archive, compressed, device, directory, encrypted, hidden, integritystream, normal, noscrubdata, notcontentindexed, offline, readonly, reparsepoint, sparsefile, system, temporary", "-attributes <v>", ""),
        ("Get-ChildItem", Path, "path", "-path <v>; -literalpath <v>; -pspath <v>; -lp <v>", ""),
        ("Get-ChildItem", Path, "path", "<path>", ""),
        ("Get-ChildItem", Links, "-", "-recurse; -depth <v>; -followsymlink", "Windows PowerShell 5.1 has no -FollowSymlink; which version runs is not known"),
        ("Get-Content", Plain, "-", "-raw; -asbytestream; -force", "exact names (no prefixes)"),
        ("Get-Content", Plain, "int", "-totalcount <v>; -head <v>; -first <v>; -tail <v>; -last <v>; -readcount <v>", ""),
        ("Get-Content", Plain, "enum: ascii, ansi, bigendianunicode, bigendianutf32, byte, default, oem, string, unicode, unknown, utf7, utf8, utf8bom, utf8nobom, utf32", "-encoding <v>", ""),
        ("Get-Content", Plain, "ident", "-filter <v>; -include <v>; -exclude <v>", ""),
        ("Get-Content", Path, "path", "-path <v>; -literalpath <v>; -pspath <v>; -lp <v>", ""),
        ("Get-Content", Path, "path", "<path>", ""),
        ("Get-Content", Other, "-", "-wait; -stream <v>; -credential <v>", "never ends, or not needed"),
        ("Get-Content", Other, "-", "-delimiter <v>", "round 10: text that is not an identifier"),
        ("Select-String", Plain, "-", "-simplematch; -casesensitive; -quiet; -list; -notmatch; -allmatches; -raw; -noemphasis", "exact names (no prefixes)"),
        ("Select-String", Plain, "pattern", "-pattern <v>", ""),
        ("Select-String", Plain, "ident", "-include <v>; -exclude <v>; -culture <v>", ""),
        ("Select-String", Plain, "int", "-context <v>", ""),
        ("Select-String", Plain, "enum: ascii, ansi, bigendianunicode, bigendianutf32, byte, default, oem, string, unicode, unknown, utf7, utf8, utf8bom, utf8nobom, utf32", "-encoding <v>", ""),
        ("Select-String", Path, "path", "-path <v>; -literalpath <v>; -pspath <v>; -lp <v>", ""),
        ("Select-String", Path, "path", "<path>", "after -Pattern or the pattern"),
        ("Select-String", Other, "-", "-inputobject <v>", "round 10: text that is not an identifier"),
        ("Write-Output", Plain, "-", "-noenumerate", ""),
        ("Write-Output", Plain, "ident", "-inputobject <v>", ""),
        ("Write-Output", Plain, "ident", "<word>", "nothing is read"),
        ("Get-Location", Plain, "-", "-stack", ""),
        ("Get-Location", Plain, "ident", "-psprovider <v>; -psdrive <v>; -stackname <v>", ""),
        ("PowerShell common", Plain, "-", "-verbose; -debug; -whatif; -confirm; -vb; -db; -wi; -cf", "common parameters of the cmdlets above; *variable set PowerShell variables only"),
        ("PowerShell common", Plain, "enum: break, continue, ignore, inquire, silentlycontinue, stop, suspend", "-erroraction <v>; -warningaction <v>; -informationaction <v>; -progressaction <v>; -ea <v>; -wa <v>; -infa <v>; -proga <v>", ""),
        ("PowerShell common", Plain, "ident", "-errorvariable <v>; -warningvariable <v>; -informationvariable <v>; -outvariable <v>; -pipelinevariable <v>; -ev <v>; -wv <v>; -iv <v>; -ov <v>; -pv <v>", ""),
        ("PowerShell common", Plain, "int", "-outbuffer <v>; -ob <v>", ""),
        ("cargo build|check|test|clippy", Plain, "-", "-q; -v; -r; --quiet; --verbose; --release; --workspace; --all; --exclude-all; --all-features; --no-default-features; --all-targets; --lib; --bins; --tests; --examples; --benches; --locked; --frozen; --offline; --keep-going; --no-run; --no-fail-fast; --doc; --no-deps", "builds and runs workspace code and fetches declared dependencies (command)"),
        ("cargo build|check|test|clippy", Plain, "ident", "-p <v>; -F <v>; --package <v>; --features <v>; --exclude <v>; --profile <v>; --bin <v>; --example <v>; --test <v>; --bench <v>", ""),
        ("cargo build|check|test|clippy", Plain, "int", "-j <v>; --jobs <v>", ""),
        ("cargo build|check|test|clippy", Plain, "enum: always, never, auto", "--color <v>", ""),
        ("cargo build|check|test|clippy", Plain, "enum: human, short, json, json-diagnostic-short, json-diagnostic-rendered-ansi, json-render-diagnostics", "--message-format <v>", ""),
        ("cargo build|check|test|clippy", Path, "path", "--manifest-path <v>", "the manifest is read"),
        ("cargo build|check|test|clippy", Plain, "ident", "<test name filter>", "cargo test only"),
        ("cargo build|check|test|clippy", Exec, "-", "+<toolchain>", "rustup may download a toolchain"),
        ("cargo build|check|test|clippy", Exec, "-", "--config <v>; -Z <v>", "load other configuration or code (unclassified)"),
        ("cargo build|check|test|clippy", Other, "-", "--target <v>; --target-dir <v>; --timings[=v]", "a target file, or writes"),
        ("cargo test --", Plain, "-", "-q; --nocapture; --show-output; --ignored; --include-ignored; --exact; --quiet; --list", ""),
        ("cargo test --", Plain, "int", "--test-threads <v>", ""),
        ("cargo test --", Plain, "ident", "--skip <v>", ""),
        ("cargo test --", Plain, "enum: always, never, auto", "--color <v>", ""),
        ("cargo test --", Plain, "enum: pretty, terse, json, junit", "--format <v>", ""),
        ("cargo test --", Plain, "ident", "<filter>", "test name filters"),
        ("cargo test --", Other, "-", "--logfile <v>", "writes"),
        ("cargo clippy --", Plain, "ident", "-D <v>; -W <v>; -A <v>; -F <v>; --deny <v>; --warn <v>; --allow <v>; --forbid <v>", ""),
        ("cargo clippy --", Plain, "enum: allow, warn, deny, forbid", "--cap-lints <v>", ""),
        ("cargo fmt", Plain, "-", "-q; -v; --all; --check; --quiet; --verbose", ""),
        ("cargo fmt", Plain, "ident", "-p <v>; --package <v>", ""),
        ("cargo fmt", Plain, "enum: short, json, human, checkstyle", "--message-format <v>", ""),
        ("cargo fmt", Path, "path", "--manifest-path <v>", "the manifest is read (written without --check)"),
        ("cargo fmt --", Plain, "-", "--check", ""),
        ("cargo fmt --", Plain, "enum: 2015, 2018, 2021, 2024", "--edition <v>", ""),
        ("npm run|test", Plain, "-", "-s; --silent; --if-present; --workspaces; --include-workspace-root", ""),
        ("npm run|test", Path, "path", "-w <v>; --workspace <v>", "a workspace may be named by its path"),
        ("npm run|test", Plain, "ident", "<script>", "a script of package.json (workspace code)"),
        ("npm run|test", Other, "-", "run env", "prints the environment (tokens)"),
        ("pnpm run|test", Plain, "-", "-r; -s; --recursive; --silent; --if-present; --parallel", ""),
        ("pnpm run|test", Path, "path", "-C <v>; --dir <v>", "the working directory"),
        ("pnpm run|test", Plain, "ident", "<script>", "a script of package.json (workspace code)"),
        ("pnpm run|test", Other, "-", "-F <v>; --filter <v>", "selectors that may name paths"),
        ("pnpm run|test", Other, "-", "run env", "not a built-in in pnpm; unclassified like npm and yarn"),
        ("yarn run|test", Plain, "-", "--silent", ""),
        ("yarn run|test", Plain, "ident", "<script>", "a script of package.json (workspace code)"),
        ("yarn run|test", Other, "-", "run env", "prints the environment (tokens)"),
        ("pytest", Plain, "-", "-q; -v; -x; -s; -l; --verbose; --quiet; --exitfirst; --showlocals; --lf; --last-failed; --ff; --failed-first; --nf; --new-first; --sw; --stepwise; --collect-only; --co; --strict-markers; --disable-warnings; --cache-clear; --no-header; --no-summary", "--cache-clear clears pytest's cache in the workspace, which pytest writes anyway"),
        ("pytest", Plain, "ident", "-k <v>; -m <v>; -n <v>; -r <v>", ""),
        ("pytest", Plain, "int", "--maxfail <v>; --durations <v>", ""),
        ("pytest", Plain, "enum: auto, long, short, line, native, no", "--tb <v>", ""),
        ("pytest", Plain, "enum: fd, sys, no, tee-sys", "--capture <v>", ""),
        ("pytest", Path, "path", "--ignore <v>", "the ignored path"),
        ("pytest", Path, "path (:: ident)", "<path>[::<test>]", ""),
        ("pytest", List, "-", "@<file>", "a file of arguments"),
        ("pytest", Exec, "-", "-p <v>; -c <v>; -o <v>; -W <v>; --rootdir <v>; --basetemp <v>", "load plugins or configuration, or write (unclassified)"),
        ("pytest", Other, "-", "--deselect <v>", "round 10: a node id, not an identifier"),
        ("python -m pytest", Plain, "-", "-B; -u", ""),
        ("python -m pytest", Plain, "-", "<-m pytest>", "the only form; then as pytest"),
        ("go test", Plain, "-", "-v; -race; -short; -failfast; -x; -n; -a; -trimpath; -cover; -json; -benchmem", "-mod takes readonly or vendor only"),
        ("go test", Plain, "ident", "-run <v>; -skip <v>; -timeout <v>; -bench <v>; -benchtime <v>; -tags <v>; -shuffle <v>", ""),
        ("go test", Plain, "int", "-count <v>; -cpu <v>; -parallel <v>; -p <v>", ""),
        ("go test", Plain, "enum: readonly, vendor", "-mod <v>", ""),
        ("go test", Plain, "enum: set, count, atomic", "-covermode <v>", ""),
        ("go test", Path, "path", "<.>; <./dir>; <./dir/...>", "local packages only"),
        ("go test", Exec, "-", "<module path>; -mod=mod; -coverpkg <v>; -toolexec <v>; -exec <v>; -vettool <v>", "download or run programs"),
        ("go test", Other, "-", "-c; -o <v>; -coverprofile <v>; -msan; -asan", "write files or not needed"),
        ("make", Plain, "-", "-k; -n; -s; -B; -i; -q; --keep-going; --dry-run; --just-print; --silent; --quiet; --always-make; --ignore-errors; --question", ""),
        ("make", Plain, "int", "-j[v]; --jobs[=v]", ""),
        ("make", Path, "path", "-C <v>; --directory <v>", "the working directory"),
        ("make", Plain, "ident", "<target>", "targets of the workspace makefile"),
        ("make", Exec, "-", "-f <v>; -I <v>; --eval <v>; NAME=value", "load other makefiles or code (unclassified)"),
        ("dotnet build|test", Plain, "ident", "-c <v>; -f <v>; --configuration <v>; --framework <v>; --filter <v>", ""),
        ("dotnet build|test", Plain, "enum: q, quiet, m, minimal, n, normal, d, detailed, diag, diagnostic", "-v <v>; --verbosity <v>", ""),
        ("dotnet build|test", Plain, "-", "--no-restore; --no-build; --nologo; --no-incremental; --no-dependencies", ""),
        ("dotnet build|test", Path, "path", "<project>", ""),
        ("dotnet build|test", List, "-", "@<file>", "an MSBuild response file"),
        ("dotnet build|test", Exec, "-", "-r <v>; --runtime <v>; -a <v>; --arch <v>; --logger <v>; -p:<v>", "restore packs not declared, load loggers or set properties"),
        ("dotnet build|test", Other, "-", "-o <v>; --output <v>", "writes"),
    ];

    fn items(text: &str) -> impl Iterator<Item = &str> {
        text.split("; ").map(str::trim).filter(|i| !i.is_empty())
    }

    /// An item's option name: `-f <v>` -> `-f`, `--follow[=v]` -> `--follow`.
    fn name(item: &str) -> &str {
        item.split([' ', '[']).next().unwrap_or(item)
    }

    /// Round 10: the allowed items of each rule and their value types are exactly the rule's
    /// (compared as `(item, type)` pairs); removed items are not allowed by the rule.
    #[test]
    fn audit_table_matches_the_rules() {
        let surfaces = surfaces();
        let rules: BTreeSet<&str> = surfaces.iter().map(|(r, _)| *r).collect();
        for (rule, ..) in AUDIT {
            assert!(rules.contains(rule), "audit row for an unknown rule {rule}");
        }
        for (rule, code) in &surfaces {
            let code_set: BTreeSet<(&str, &str)> =
                code.iter().map(|(i, t)| (i.as_str(), t.as_str())).collect();
            assert_eq!(
                code_set.len(),
                code.len(),
                "{rule}: an option is listed twice in the code"
            );
            let code_names: BTreeSet<&str> = code.iter().map(|(i, _)| name(i)).collect();
            let mut allowed = BTreeSet::new();
            for (_, fx, ty, text, _) in AUDIT.iter().filter(|row| row.0 == *rule) {
                for item in items(text) {
                    if item.starts_with('<') {
                        continue;
                    }
                    if fx.allowed() {
                        assert_eq!(
                            *fx == Path,
                            *ty == "path",
                            "{rule}: {item} ({ty}) is in a {fx:?} row"
                        );
                        assert!(
                            allowed.insert((item, *ty)),
                            "{rule}: {item} is in the table twice"
                        );
                    } else {
                        assert!(
                            !code_names.contains(name(item)),
                            "{rule}: removed item {item} is allowed by the rule"
                        );
                    }
                }
            }
            assert_eq!(
                allowed, code_set,
                "{rule}: the audit table (items and value types) and the rule differ"
            );
        }
    }

    /// Every program that can keep `read_only` or `command` ([`READ_TABLE`], [`COMMAND_TABLE`],
    /// git, shells, `powershell`) has a rule in the table (aliases by their cmdlet).
    #[test]
    fn audit_covers_every_low_class_program() {
        const ALIASES: &[(&str, &str)] = &[
            ("gc", "get-content"),
            ("gci", "get-childitem"),
            ("sls", "select-string"),
            ("sl", "set-location"),
            ("py.test", "pytest"),
        ];
        let surfaces = surfaces();
        let programs = READ_TABLE.iter().chain(COMMAND_TABLE).chain(&[
            "git",
            "bash",
            "sh",
            "dash",
            "powershell",
            "pwsh",
            "python",
        ]);
        for name in programs {
            let name = ALIASES
                .iter()
                .find(|(a, _)| a == name)
                .map_or(*name, |(_, c)| *c);
            assert!(
                surfaces
                    .iter()
                    .any(|(rule, _)| rule.split(['|', ' ']).any(|w| w.eq_ignore_ascii_case(name))),
                "{name} has no audit rule"
            );
        }
    }

    /// The PowerShell rules (run on Windows).
    const PS_RULES: &[&str] = &[
        "Set-Location",
        "Get-ChildItem",
        "Get-Content",
        "Select-String",
        "Write-Output",
        "Get-Location",
        "PowerShell common",
    ];

    fn platform_of(rule: &str) -> crate::Platform {
        if PS_RULES.contains(&rule) {
            crate::Platform::Windows
        } else {
            crate::Platform::Unix
        }
    }

    /// Commands for the rules with path items; `{}` is replaced by the rendered item. A rule may
    /// have several templates (round 10: `rg --files`).
    const PATH_TEMPLATES: &[(&str, &str)] = &[
        ("git status", "git status {}"),
        ("git log|show|diff", "git log {}"),
        ("ls", "ls {}"),
        ("cat", "cat {}"),
        ("head", "head {}"),
        ("tail", "tail {}"),
        ("wc", "wc {}"),
        ("grep", "grep -e pat {}"),
        ("rg", "rg -e pat {}"),
        ("rg", "rg --files {}"),
        ("find", "find . {}"),
        ("sed", "sed -n 1p {}"),
        ("cd|chdir|pushd", "cd {}"),
        ("Set-Location", "Set-Location {}"),
        ("Get-ChildItem", "Get-ChildItem {}"),
        ("Get-Content", "Get-Content {}"),
        ("Select-String", "Select-String -Pattern pat {}"),
        ("cargo build|check|test|clippy", "cargo build {}"),
        ("cargo fmt", "cargo fmt --check {}"),
        ("npm run|test", "npm run build {}"),
        ("pnpm run|test", "pnpm run build {}"),
        ("pytest", "pytest {}"),
        ("go test", "go test {}"),
        ("make", "make {}"),
        ("dotnet build|test", "dotnet build {}"),
    ];

    /// Every path item, rendered with `value`, as a command (PowerShell rules on Windows).
    fn path_commands(value: &str) -> Vec<(&'static str, crate::Platform, String)> {
        let mut v = Vec::new();
        for (rule, fx, _, text, _) in AUDIT {
            if *fx != Path {
                continue;
            }
            let templates: Vec<&str> = PATH_TEMPLATES
                .iter()
                .filter(|(r, _)| r == rule)
                .map(|(_, t)| *t)
                .collect();
            assert!(!templates.is_empty(), "no command template for {rule}");
            for item in items(text) {
                let arg = if item.starts_with('<') {
                    value.to_owned()
                } else {
                    item.replace("<v>", value)
                };
                for template in &templates {
                    v.push((*rule, platform_of(rule), template.replace("{}", &arg)));
                }
            }
        }
        v
    }

    /// A workspace `repo` (with `src/a.rs` and `.git`) next to `outside/secret.txt`.
    struct Fixture {
        _tmp: tempfile::TempDir,
        scope: crate::path_scope::WorkspaceScope,
        base: crate::path_scope::ScopedPath,
        path_var: std::ffi::OsString,
    }

    fn fixture() -> Fixture {
        use crate::path_scope::{ScopeDecision, WorkspaceScope};
        let tmp = tempfile::Builder::new()
            .prefix("agentdock-audit-")
            .tempdir()
            .unwrap();
        let root = dunce::canonicalize(tmp.path()).unwrap();
        let repo = root.join("repo");
        let outside = root.join("outside");
        std::fs::create_dir_all(repo.join("src")).unwrap();
        std::fs::create_dir_all(repo.join(".git").join("objects")).unwrap();
        std::fs::create_dir_all(repo.join(".git").join("refs")).unwrap();
        std::fs::write(repo.join(".git").join("HEAD"), "ref: refs/heads/main\n").unwrap();
        std::fs::write(repo.join("src").join("a.rs"), "fn main() {}").unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("secret.txt"), "secret").unwrap();
        let scope = WorkspaceScope::new(std::slice::from_ref(&repo)).unwrap();
        let ScopeDecision::Allow(base) = scope.check(repo.to_str().unwrap(), None, PathIntent::Cwd)
        else {
            panic!("repo root not allowed");
        };
        let path_var = std::env::join_paths([&outside]).unwrap();
        Fixture {
            _tmp: tmp,
            scope,
            base,
            path_var,
        }
    }

    fn run(f: &Fixture, platform: crate::Platform, command: &str) -> crate::Classification {
        let call = serde_json::json!({"toolCallId": "audit", "title": "t", "kind": "execute",
                                      "rawInput": {"command": command}});
        crate::classify::classify_permission_with_path(
            &call,
            &f.scope,
            &f.base,
            platform,
            Some(f.path_var.as_os_str()),
        )
    }

    #[test]
    fn path_options_reach_p4_1() {
        use crate::path_scope::ScopeDecision;
        let f = fixture();
        let mut failures = Vec::new();
        for (rule, platform, command) in path_commands("./../outside/secret.txt") {
            let c = run(&f, platform, &command);
            if c.class != Unclassified
                || !c
                    .paths
                    .iter()
                    .any(|(p, d)| p.contains("outside") && matches!(d, ScopeDecision::Deny(_)))
            {
                failures.push(format!(
                    "{rule}: `{command}` outside -> {:?} {:?}",
                    c.class, c.paths
                ));
            }
        }
        for (rule, platform, command) in path_commands("./src") {
            let c = run(&f, platform, &command);
            if c.class == Unclassified
                || !c
                    .paths
                    .iter()
                    .any(|(p, d)| p.contains("src") && matches!(d, ScopeDecision::Allow(_)))
            {
                failures.push(format!(
                    "{rule}: `{command}` inside -> {:?} {:?} {:?}",
                    c.class, c.reasons, c.paths
                ));
            }
        }
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }

    /// Commands for the typed items: `(rule, option template, positional template)`; `{}` is
    /// replaced by the rendered item.
    const VALUE_TEMPLATES: &[(&str, &str, &str)] = &[
        ("NAME=value", "{} ls", ""),
        ("timeout", "timeout {} 5 ls", "timeout {} ls"),
        ("git status", "git status {}", ""),
        ("git log|show|diff", "git log {}", ""),
        ("ls", "ls {}", ""),
        ("head", "head {} src/a.rs", ""),
        ("tail", "tail {} src/a.rs", ""),
        ("wc", "wc {} src/a.rs", ""),
        ("grep", "grep -e pat {} src", ""),
        ("rg", "rg -e pat {} src", ""),
        ("find", "find . {}", ""),
        ("echo", "", "echo {}"),
        ("Get-ChildItem", "Get-ChildItem {}", ""),
        ("Get-Content", "Get-Content -Path src/a.rs {}", ""),
        (
            "Select-String",
            "Select-String -Pattern pat -Path src/a.rs {}",
            "",
        ),
        ("Write-Output", "Write-Output {}", "Write-Output {}"),
        ("Get-Location", "Get-Location {}", ""),
        ("PowerShell common", "Get-ChildItem {}", ""),
        (
            "cargo build|check|test|clippy",
            "cargo build {}",
            "cargo test {}",
        ),
        ("cargo test --", "cargo test -- {}", "cargo test -- {}"),
        ("cargo clippy --", "cargo clippy -- {}", ""),
        ("cargo fmt", "cargo fmt --check {}", ""),
        ("cargo fmt --", "cargo fmt --check -- {}", ""),
        ("npm run|test", "", "npm run {}"),
        ("pnpm run|test", "", "pnpm run {}"),
        ("yarn run|test", "", "yarn run {}"),
        ("pytest", "pytest {}", ""),
        ("go test", "go test {} ./...", ""),
        ("make", "make {}", "make {}"),
        ("dotnet build|test", "dotnet test {}", ""),
    ];

    /// Rules of the table that are not in [`READ_TABLE`]: always `unclassified`, whatever the
    /// values (their values are still typed).
    const NEVER_LOW: &[&str] = &["Write-Output", "Get-Location"];

    /// A value that fits `ty`, and one that does not (`None` when the type takes anything).
    fn samples(ty: &str) -> Option<(&str, &str)> {
        match ty {
            "int" => Some(("5", "x5")),
            "ident" => Some(("abc", "a/b")),
            _ => ty
                .strip_prefix("enum: ")
                .map(|names| (names.split(", ").next().unwrap_or_default(), "zzz")),
        }
    }

    /// `item` with `value`: `-x <v>` -> `-x value`, `-x[v]` -> `-xvalue`, `--x[=v]` ->
    /// `--x=value`, `NAME=<v>` -> `NAME=value`, a positional -> `value`, `-<n>` -> `-value`.
    fn render(item: &str, value: &str) -> String {
        if item == "-<n>" {
            format!("-{value}")
        } else if item.starts_with('<') {
            value.to_owned()
        } else if item.ends_with("[=v]") {
            item.replace("[=v]", &format!("={value}"))
        } else if item.ends_with("[v]") {
            item.replace("[v]", value)
        } else {
            item.replace("<v>", value)
        }
    }

    /// Round 10: every `int`, `ident` and `enum` item of the table (options and positionals) is
    /// enforced: a value that fits keeps the rule's class, one that does not is unclassified.
    #[test]
    fn value_types_are_enforced() {
        let f = fixture();
        let mut failures = Vec::new();
        let mut tested = 0;
        for (rule, fx, ty, text, _) in AUDIT {
            if !fx.allowed() {
                continue;
            }
            let Some((good, bad)) = samples(ty) else {
                continue;
            };
            for item in items(text) {
                let (_, option, positional) = VALUE_TEMPLATES
                    .iter()
                    .find(|(r, ..)| r == rule)
                    .unwrap_or_else(|| panic!("no value template for {rule}"));
                let template = if item.starts_with('<') {
                    positional
                } else {
                    option
                };
                assert!(!template.is_empty(), "no template for {rule} {item}");
                let platform = platform_of(rule);
                let ok = template.replace("{}", &render(item, good));
                let c = run(&f, platform, &ok);
                if (c.class == Unclassified) != NEVER_LOW.contains(rule) {
                    failures.push(format!("{rule}: `{ok}` -> {:?}", c.reasons));
                }
                // `-<n>` cannot hold a value of another type.
                if item != "-<n>" {
                    let not_ok = template.replace("{}", &render(item, bad));
                    let c = run(&f, platform, &not_ok);
                    if c.class != Unclassified {
                        failures.push(format!("{rule}: `{not_ok}` -> {:?}", c.class));
                    }
                }
                tested += 1;
            }
        }
        assert!(tested > 100, "only {tested} typed items");
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }

    #[test]
    #[ignore = "prints the audit table as markdown for the PR description"]
    fn print_audit_table() {
        println!("| 規則 | 判定 | 值型別 | 選項或位置參數 | 說明 |");
        println!("| --- | --- | --- | --- | --- |");
        for (rule, fx, ty, text, note) in AUDIT {
            let fx = match fx {
                Plain => "允許",
                Path => "允許，(a) 路徑送 P4-1",
                List => "移除：(b) 路徑清單或參數檔",
                Links => "移除：(c) 跟隨連結",
                Exec => "移除：(d) 執行程式、連網或下載",
                Other => "移除：其他原因",
            };
            let text = items(text)
                .map(|i| format!("`{}`", i.replace('|', "\\|")))
                .collect::<Vec<_>>()
                .join(" ");
            let ty = if *ty == "-" {
                "-".to_owned()
            } else {
                format!("`{ty}`")
            };
            println!(
                "| `{}` | {fx} | {ty} | {text} | {note} |",
                rule.replace('|', "\\|")
            );
        }
    }

    #[test]
    #[ignore = "prints the surfaces with their value types"]
    fn print_surfaces() {
        for (rule, items) in surfaces() {
            for (i, t) in items {
                println!("SURF\t{rule}\t{i}\t{t}");
            }
        }
    }
}
