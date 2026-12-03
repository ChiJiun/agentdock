//! Per-command rules (P4-2 section 5 step 4). Anything incomplete errs toward the stricter
//! class; an option a wrapper or shell does not know makes the command `unclassified`, because
//! the command it would run cannot be located. Programs whose options decide a severe class
//! (git, gh, delete, copy / move, sed, find) are parsed against positive option lists
//! ([`Spec`], [`parse_ps`]); anything outside a list is `unclassified` (round 3). Round 4:
//! every program is a positive list ([`program_rule`]); a program, subcommand or option that
//! is not listed is `unclassified`.

use base64::Engine as _;

use super::tokenize::Dialect;
use super::{analyze_text, join, Ctx, Out, Platform, PolicyClass, MAX_UNWRAP_DEPTH};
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
    let (class, why) = strip_and_classify(argv, ctx, out);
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
        "-i",
        "-s",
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
        "--login",
        "--shell",
    ],
};
const DOAS: Opts = Opts {
    value: &["-u", "-C"],
    flags: &["-n", "-s", "-L"],
};
const ENV: Opts = Opts {
    value: &["-u", "--unset", "-C", "--chdir"],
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
const XARGS: Opts = Opts {
    value: &[
        "-I",
        "-L",
        "-n",
        "-P",
        "-s",
        "-E",
        "-d",
        "-a",
        "--arg-file",
        "--delimiter",
        "--max-args",
        "--max-procs",
        "--max-chars",
        "--eof",
        "--max-lines",
        "--replace",
        "--process-slot-var",
    ],
    flags: &[
        "-0",
        "-r",
        "-t",
        "-p",
        "-x",
        "-o",
        "-i",
        "-l",
        "-e",
        "--null",
        "--no-run-if-empty",
        "--verbose",
        "--interactive",
        "--exit",
        "--open-tty",
    ],
};
const UV_RUN: Opts = Opts {
    value: &[
        "--from",
        "--with",
        "--with-editable",
        "--with-requirements",
        "--python",
        "-p",
        "--package",
        "--directory",
        "--project",
        "--env-file",
        "--extra",
        "--group",
        "--only-group",
        "--no-group",
        "--index",
        "--default-index",
        "--index-url",
        "--extra-index-url",
        "--find-links",
        "-f",
        "--config-file",
        "--cache-dir",
        "--python-platform",
        "--color",
        "--refresh-package",
        "--upgrade-package",
        "--reinstall-package",
        "--no-binary-package",
        "--no-build-package",
        "--exclude-newer",
        "--index-strategy",
        "--keyring-provider",
        "--link-mode",
        "--resolution",
        "--prerelease",
        "--fork-strategy",
        "--no-extra",
        "--config-setting",
        "-C",
    ],
    flags: &[
        "--frozen",
        "--locked",
        "--no-sync",
        "--isolated",
        "--active",
        "--no-active",
        "--no-project",
        "--all-extras",
        "--no-dev",
        "--dev",
        "--all-groups",
        "--no-default-groups",
        "-q",
        "-v",
        "--quiet",
        "--verbose",
        "--offline",
        "--no-cache",
        "-n",
        "--exact",
        "--no-env-file",
        "--all-packages",
        "--no-editable",
        "--compile-bytecode",
        "--refresh",
        "--upgrade",
        "-U",
        "--reinstall",
        "--no-build",
        "--no-binary",
        "--native-tls",
        "--no-progress",
        "--no-config",
        "--preview",
    ],
};
const NPX: Opts = Opts {
    value: &["-p", "--package", "--shell"],
    flags: &[
        "-y",
        "--yes",
        "--no",
        "--no-install",
        "--ignore-existing",
        "-q",
        "--quiet",
        "--prefer-offline",
        "--prefer-online",
        "--offline",
    ],
};
const PNPM_DLX: Opts = Opts {
    value: &["--package"],
    flags: &["-s", "--silent"],
};
const YARN_DLX: Opts = Opts {
    value: &["-p", "--package"],
    flags: &["-q", "--quiet"],
};
const PIPX_RUN: Opts = Opts {
    value: &["--spec", "--python", "--pip-args", "--index-url", "--path"],
    flags: &[
        "--no-cache",
        "--pypackages",
        "--system-site-packages",
        "--editable",
        "-e",
        "-q",
        "-v",
        "--quiet",
        "--verbose",
    ],
};
const BUNX: Opts = Opts {
    value: &["-p", "--package"],
    flags: &["--bun", "--silent", "--no-install", "--verbose"],
};

/// Read-only commands whose class does not depend on their arguments: `xargs` may run them.
const XARGS_SAFE: &[&str] = &[
    "ls",
    "dir",
    "cat",
    "type",
    "head",
    "tail",
    "wc",
    "grep",
    "egrep",
    "fgrep",
    "findstr",
    "echo",
    "pwd",
    "which",
    "where",
    "get-content",
    "gc",
    "get-childitem",
    "gci",
    "select-string",
    "sls",
];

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

/// Environment variables a command may be given (`NAME=value cmd`, `env`, `export`, `cross-env`).
/// Each changes only logging, colors, a mode string or the locale; none picks a program, loads
/// code or moves where configuration is read (round 4: every other assignment is `unclassified`).
///
/// * `RUST_LOG`, `RUST_BACKTRACE`, `RUST_LIB_BACKTRACE`: Rust logging and backtraces.
/// * `CARGO_TERM_COLOR`, `FORCE_COLOR`, `NO_COLOR`: output colors.
/// * `CI`: non-interactive mode of test runners.
/// * `NODE_ENV`: a mode string read by JavaScript code (it loads nothing by itself).
/// * `PYTHONUNBUFFERED`, `PYTHONDONTWRITEBYTECODE`: output buffering, no `.pyc` files.
/// * `TZ`, `LANG`, `LC_ALL`: time zone and locale.
const ALLOWED_ENV: &[&str] = &[
    "RUST_LOG",
    "RUST_BACKTRACE",
    "RUST_LIB_BACKTRACE",
    "CARGO_TERM_COLOR",
    "FORCE_COLOR",
    "NO_COLOR",
    "CI",
    "NODE_ENV",
    "PYTHONUNBUFFERED",
    "PYTHONDONTWRITEBYTECODE",
    "TZ",
    "LANG",
    "LC_ALL",
];

/// Case-insensitive (Windows environment names are).
fn allowed_env(name: &str) -> bool {
    ALLOWED_ENV.iter().any(|a| a.eq_ignore_ascii_case(name))
}

/// The class an environment assignment adds: `None` for an allowed variable, `unclassified`
/// for any other (it may change what the command runs or loads).
fn assignment_rule(word: &str) -> Option<Rule> {
    if !is_assignment(word) {
        return None;
    }
    let name = word.split('=').next().unwrap_or_default();
    if allowed_env(name) {
        None
    } else {
        Some((Unclassified, "environment variable not in the allowed list"))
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

/// Package managers whose `run` / `exec` style subcommand runs an arbitrary program.
fn runner_subcommands(name: &str) -> &'static [&'static str] {
    match name {
        "uv" => &["run"],
        "poetry" | "pipx" => &["run"],
        "npm" => &["exec", "x"],
        "pnpm" | "yarn" => &["exec", "dlx"],
        "bun" => &["x", "exec"],
        _ => &[],
    }
}

fn strip_and_classify(argv: &[String], ctx: &mut Ctx, out: &mut Out) -> Rule {
    let mut floor: Rule = (ReadOnly, "no command");
    let rule = strip_inner(argv, ctx, out, &mut floor);
    max(rule, floor)
}

fn strip_inner(argv: &[String], ctx: &mut Ctx, out: &mut Out, floor: &mut Rule) -> Rule {
    let mut i = 0;
    let mut checked = 0;
    let mut via_xargs = false;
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
        // B1 (round 4): a command word with an unquoted wildcard names whatever file matches.
        if ctx.globbed(first) {
            return (Unclassified, "command name with a wildcard");
        }
        // B3 (round 4): `rd/s/q`, `cmd/c`, `del.` are split differently by cmd.
        if cmd && cmd_glued(first) {
            return (Unclassified, "cmd command word not split as cmd splits it");
        }
        // Wrapper arguments with an unquoted wildcard can expand into more words and shift
        // which word is the command (`sudo -u * cmd`).
        // (Each word is looked at once: `checked` words were seen in earlier rounds.)
        if argv[checked..i]
            .iter()
            .any(|a| ctx.globbed(a) && !is_assignment(a))
        {
            return (Unclassified, "wrapper argument with a wildcard");
        }
        checked = i;
        // cmd: `@` only hides the echo of the command.
        let name = if cmd {
            program_name(first.trim_start_matches('@'))
        } else {
            program_name(first)
        };
        let next = match name.as_str() {
            "call" if cmd => Ok(i + 1),
            "if" | "for" if cmd => return (Unclassified, "cmd if or for"),
            "if" | "then" | "else" | "elif" | "do" | "while" | "until" | "!" | "fi" | "done"
            | "esac" | "try" | "finally" | "coproc" | "builtin" => Ok(i + 1),
            "for" | "select" | "case" | "function" | "in" => return (ReadOnly, "shell keyword"),
            "sudo" => match skip(&SUDO, "unknown sudo option") {
                Ok(n) if n >= argv.len() => return (Unclassified, "sudo without a command"),
                other => other,
            },
            "doas" => skip(&DOAS, "unknown doas option"),
            "env" => match env_wrapper(rest, ctx, out, floor) {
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
            "time" => skip(&TIME, "unknown time option"),
            "command" => {
                if rest.first().is_some_and(|a| a == "-v" || a == "-V") {
                    return (ReadOnly, "command lookup");
                }
                skip(&COMMAND, "unknown command option")
            }
            "exec" => skip(&EXEC, "unknown exec option"),
            // `cross-env NAME=value ... cmd`: the assignments are read by the loop.
            "cross-env" => Ok(i + 1),
            "winpty" => skip(&WINPTY, "unknown winpty option"),
            "fd" | "fdfind"
                if rest.iter().any(|a| {
                    matches!(a.as_str(), "-x" | "-X" | "--exec" | "--exec-batch")
                        || a.starts_with("--exec=")
                        || a.starts_with("--exec-batch=")
                        || cluster(a).is_some_and(|c| c.contains(['x', 'X']))
                }) =>
            {
                return (Unclassified, "fd --exec runs a command")
            }
            "nohup" => skip(&NOHUP, "unknown nohup option"),
            "setsid" => skip(&SETSID, "unknown setsid option"),
            "stdbuf" => skip(&STDBUF, "unknown stdbuf option"),
            "timeout" => match skip(&TIMEOUT, "unknown timeout option") {
                // The duration comes first.
                Ok(n) => Ok((n + 1).min(argv.len())),
                err => err,
            },
            "xargs" => {
                via_xargs = true;
                skip(&XARGS, "unknown xargs option")
            }
            "uv" if rest.first().is_some_and(|a| a == "run") => uv_run(&rest[1..], i + 2),
            "uv" if rest.first().is_some_and(|a| a == "tool")
                && rest.get(1).is_some_and(|a| a == "run") =>
            {
                uv_run(&rest[2..], i + 3)
            }
            "uvx" => uv_run(rest, i + 1),
            "npx" => match npx(rest, i + 1, ctx, out) {
                Ok(n) => Ok(n),
                Err(rule) => return rule,
            },
            "npm" if rest.first().is_some_and(|a| a == "exec" || a == "x") => {
                match npx(&rest[1..], i + 2, ctx, out) {
                    Ok(n) => Ok(n),
                    Err(rule) => return rule,
                }
            }
            "pnpm" if rest.first().is_some_and(|a| a == "dlx" || a == "exec") => {
                let after = &rest[1..];
                if after
                    .first()
                    .is_some_and(|a| a == "-c" || a == "--shell-mode")
                {
                    let text = after[1..].join(" ");
                    return unwrap_text(
                        &text,
                        ctx,
                        &[Dialect::Posix, Dialect::Cmd],
                        out,
                        "pnpm -c",
                    );
                }
                skip_opts(after, &PNPM_DLX)
                    .map(|k| i + 2 + k)
                    .map_err(|()| (Unclassified, "unknown pnpm dlx or exec option"))
            }
            "yarn" if rest.first().is_some_and(|a| a == "dlx" || a == "exec") => {
                skip_opts(&rest[1..], &YARN_DLX)
                    .map(|k| i + 2 + k)
                    .map_err(|()| (Unclassified, "unknown yarn dlx or exec option"))
            }
            "bunx" => skip(&BUNX, "unknown bunx option"),
            // `bun exec "<script>"` runs the string with Bun Shell.
            "bun" if rest.first().is_some_and(|a| a == "exec") => {
                let text = rest[1..].join(" ");
                return unwrap_text(&text, ctx, &[Dialect::Posix], out, "bun exec");
            }
            "bun" if rest.first().is_some_and(|a| a == "x") => skip_opts(&rest[1..], &BUNX)
                .map(|k| i + 2 + k)
                .map_err(|()| (Unclassified, "unknown bun x option")),
            "poetry" if rest.first().is_some_and(|a| a == "run") => Ok(i + 2),
            "pipx" if rest.first().is_some_and(|a| a == "run") => skip_opts(&rest[1..], &PIPX_RUN)
                .map(|k| i + 2 + k)
                .map_err(|()| (Unclassified, "unknown pipx run option")),
            "busybox" | "toybox" => {
                if rest.first().is_some_and(|a| a.starts_with('-')) {
                    return (Unclassified, "busybox option");
                }
                Ok(i + 1)
            }
            n if OPAQUE_WRAPPERS.contains(&n) => {
                return (Unclassified, "wrapper whose command is not recovered")
            }
            // `npm --prefix x exec ...`: options before the runner subcommand are not modelled.
            // Without leading options the first argument is the subcommand, so a script named
            // `x` (`npm run x`) is not one.
            n if rest.first().is_some_and(|a| a.starts_with('-'))
                && rest
                    .iter()
                    .any(|a| runner_subcommands(n).contains(&a.as_str())) =>
            {
                return (
                    Unclassified,
                    "package runner with options before its subcommand",
                )
            }
            _ => break,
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
    let rule = program_rule(&name, argv, ctx, out);
    if via_xargs && !(rule.0 == ReadOnly && XARGS_SAFE.contains(&name.as_str())) {
        return max(
            rule,
            (Unclassified, "xargs adds arguments read at run time"),
        );
    }
    rule
}

/// `uv run` / `uvx` / `uv tool run` options; `start` is the index of the first option. A module
/// or script (`-m`, `--script`) runs code that is not visible.
fn uv_run(after: &[String], start: usize) -> Result<usize, Rule> {
    if after
        .iter()
        .any(|a| a == "-m" || a == "--module" || a == "--script" || a == "-s")
    {
        return Err((Unclassified, "uv run module or script"));
    }
    skip_opts(after, &UV_RUN)
        .map(|k| start + k)
        .map_err(|()| (Unclassified, "unknown uv run option"))
}

/// `npx` / `npm exec` options; `-c` runs a string.
fn npx(after: &[String], start: usize, ctx: &Ctx, out: &mut Out) -> Result<usize, Rule> {
    if let Some(pos) = after.iter().position(|a| a == "-c" || a == "--call") {
        if skip_opts(&after[..pos], &NPX).is_err() {
            return Err((Unclassified, "unknown npx option"));
        }
        let text = after.get(pos + 1).map(String::as_str).unwrap_or_default();
        return Err(unwrap_text(
            text,
            ctx,
            &[Dialect::Posix, Dialect::Cmd],
            out,
            "npx -c",
        ));
    }
    skip_opts(after, &NPX)
        .map(|k| start + k)
        .map_err(|()| (Unclassified, "unknown npx option"))
}

enum EnvResult {
    Next(usize),
    Done(Rule),
}

/// `env [options] [NAME=VALUE]... command`; `-S string` is split like a shell would.
fn env_wrapper(rest: &[String], ctx: &mut Ctx, out: &mut Out, floor: &mut Rule) -> EnvResult {
    let mut k = 0;
    while let Some(a) = rest.get(k) {
        let split = if a == "-S" || a == "--split-string" {
            Some((rest.get(k + 1).map(String::as_str), k + 2))
        } else if let Some(v) = a.strip_prefix("--split-string=") {
            Some((Some(v), k + 1))
        } else if a.starts_with("-S") && a.len() > 2 {
            Some((Some(&a[2..]), k + 1))
        } else {
            None
        };
        if let Some((text, after)) = split {
            let Some(text) = text_after(text, rest.get(after..).unwrap_or_default()) else {
                return EnvResult::Done((Unclassified, "env -S without a command"));
            };
            return EnvResult::Done(unwrap_text(&text, ctx, &[Dialect::Posix], out, "env -S"));
        }
        if a == "-C" || a == "--chdir" || a.starts_with("--chdir=") {
            let dir = a
                .strip_prefix("--chdir=")
                .or_else(|| rest.get(k + 1).map(String::as_str));
            if let Some(dir) = dir {
                out.path(ctx, dir, PathIntent::Cwd);
                ctx.prefix = Some(join(ctx.prefix.as_deref(), dir));
            }
            k += if a.contains('=') { 1 } else { 2 };
            continue;
        }
        if a == "--" {
            k += 1;
            break;
        }
        if a.starts_with('-') {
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
    EnvResult::Next(k.min(rest.len()))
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

/// B2 (round 4): a shell expands an unquoted glob before the program sees it, so a word that
/// starts with a glob character can become an option (`*` matching a file named `-rf` or
/// `--output=x`). Such a word before the end of options (`--`, unless it may be an option's
/// value) is `unclassified`. POSIX shells expand globs; PowerShell does so for native programs
/// on Unix only.
fn glob_may_be_option(args: &[String], ctx: &Ctx) -> bool {
    let expands = ctx.dialect == Dialect::Posix
        || (ctx.dialect == Dialect::PowerShell && ctx.platform == Platform::Unix);
    if !expands {
        return false;
    }
    for (k, a) in args.iter().enumerate() {
        if a == "--" && (k == 0 || !args[k - 1].starts_with('-')) {
            return false;
        }
        if ctx.glob_first(a) {
            return true;
        }
    }
    false
}

/// Round 4: only programs in this positive list, with options and subcommands that pass their
/// own positive lists, get `read_only`, `workspace_edit` or `command`; any other program is
/// `unclassified` (stricter than the packet's "any other argv[0] → Command").
fn program_rule(name: &str, argv: &[String], ctx: &mut Ctx, out: &mut Out) -> Rule {
    let args = &argv[1..];
    if ctx.dialect == Dialect::PowerShell && argv.iter().any(|a| names_command_drive(a)) {
        return (
            Unclassified,
            "PowerShell alias, function or environment drive",
        );
    }
    if name != "echo" && glob_may_be_option(args, ctx) {
        return (Unclassified, "unquoted wildcard may expand to an option");
    }
    let ps = ctx.dialect == Dialect::PowerShell;
    let cmd = ctx.dialect == Dialect::Cmd;
    match name {
        "export" | "declare" | "typeset" | "local" | "readonly" if !cmd => declare_rule(args),
        // cmd `set` changes variables that later `%NAME%` and program lookups use.
        "set" if cmd && !args.is_empty() => (Unclassified, "cmd set changes the environment"),
        "set" if cmd => (ReadOnly, "cmd set lists variables"),
        "true" | "false" if !cmd && args.is_empty() => (ReadOnly, "no-op"),
        "bash" | "sh" | "zsh" | "dash" | "ksh" | "fish" => shell_rule(args, ctx, out),
        "cmd" => cmd_rule(args, ctx, out),
        "powershell" | "pwsh" => powershell_rule(args, ctx, out),
        "git" => git_rule(args, ctx, out),
        "gh" => gh_rule(args, ctx, out),
        // Windows PowerShell aliases `curl` and `wget` to `Invoke-WebRequest`.
        "curl" if ps => max(curl_rule(args, ctx, out), ps_web_rule(args, ctx, out)),
        "wget" if ps => max(wget_rule(args, ctx, out), ps_web_rule(args, ctx, out)),
        "curl" => curl_rule(args, ctx, out),
        "wget" => wget_rule(args, ctx, out),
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

/// `bash|sh|zsh|dash|ksh|fish [options] -c <string>`: the string is classified. A script file,
/// standard input, or startup files (`-i`, `-l`, `--login`, `--rcfile`) run code that is not
/// visible (`unclassified`, round 4).
fn shell_rule(args: &[String], ctx: &Ctx, out: &mut Out) -> Rule {
    const LONG_FLAGS: &[&str] = &[
        "--norc",
        "--noprofile",
        "--posix",
        "--restricted",
        "--verbose",
        "--noediting",
        "--debugger",
        "--protected",
        "--no-config",
        "--private",
    ];
    let mut k = 0;
    let mut cmd_mode = false;
    let mut stdin = false;
    while let Some(a) = args.get(k) {
        if a == "--" || a == "-" {
            k += 1;
            break;
        }
        if let Some(text) = a.strip_prefix("--command=") {
            return unwrap_text(text, ctx, &[Dialect::Posix], out, "shell -c");
        }
        if a == "--command" {
            cmd_mode = true;
            k += 1;
            break;
        }
        if a.starts_with("--") {
            if LONG_FLAGS.contains(&a.as_str()) {
                k += 1;
            } else {
                return (Unclassified, "unknown shell option or startup file");
            }
            continue;
        }
        if (a.starts_with('-') || a.starts_with('+')) && a.len() > 1 {
            let mut extra = 0;
            for ch in a[1..].chars() {
                match ch {
                    'c' => cmd_mode = true,
                    's' => stdin = true,
                    'i' | 'l' => return (Unclassified, "shell reads startup files"),
                    'o' | 'O' => extra += 1,
                    c if c.is_ascii_alphabetic() => {}
                    _ => return (Unclassified, "unknown shell option"),
                }
            }
            k += 1 + extra;
            continue;
        }
        break;
    }
    if cmd_mode {
        return match args.get(k) {
            Some(text) => unwrap_text(text, ctx, &[Dialect::Posix], out, "shell -c"),
            None => (Unclassified, "shell -c without a command"),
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

/// `cmd [/d] [/s] [/q] ... /c|/k <command>` (also `//c` from Git Bash).
fn cmd_rule(args: &[String], ctx: &Ctx, out: &mut Out) -> Rule {
    for (k, a) in args.iter().enumerate() {
        let Some(sw) = a.strip_prefix("//").or_else(|| a.strip_prefix('/')) else {
            return (Unclassified, "cmd without /c or /k");
        };
        let lower = sw.to_ascii_lowercase();
        if lower.starts_with('c') || lower.starts_with('k') {
            let Some(text) = text_after(Some(&sw[1..]), &args[k + 1..]) else {
                return (Unclassified, "cmd /c without a command");
            };
            let mut rule = unwrap_text(&text, ctx, &[Dialect::Cmd], out, "cmd /c");
            // cmd strips one pair of outer quotes in most cases; classify both readings.
            if text.len() >= 2 && text.starts_with('"') && text.ends_with('"') {
                let inner = &text[1..text.len() - 1];
                rule = max(
                    rule,
                    unwrap_text(inner, ctx, &[Dialect::Cmd], out, "cmd /c"),
                );
            }
            return rule;
        }
        match lower.as_str() {
            "a" | "u" | "q" | "d" | "s" | "v:off" => {}
            "?" => return (ReadOnly, "cmd help"),
            l if l.starts_with("e:") || l.starts_with("f:") || l.starts_with("t:") => {}
            l if l.starts_with("v:") => return (Unclassified, "cmd delayed expansion"),
            _ => return (Unclassified, "unknown cmd option"),
        }
    }
    (Unclassified, "cmd reads commands from standard input")
}

fn prefix_of(name: &str, full: &str, min: usize) -> bool {
    name.len() >= min && full.starts_with(name)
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

/// `powershell|pwsh [options] -Command <text> | -EncodedCommand <base64 UTF-16LE> | -File x`.
/// A first positional argument is the command (Windows PowerShell's default).
fn powershell_rule(args: &[String], ctx: &Ctx, out: &mut Out) -> Rule {
    const NO_VALUE: &[(&str, usize)] = &[
        ("noprofile", 3),
        ("noninteractive", 4),
        ("nologo", 3),
        ("noexit", 3),
        ("sta", 3),
        ("mta", 3),
        ("login", 1),
        ("interactive", 1),
        ("noprofileloadtime", 10),
        ("help", 1),
        ("?", 1),
    ];
    const VALUE: &[(&str, usize)] = &[
        ("executionpolicy", 2),
        ("ep", 2),
        ("windowstyle", 1),
        ("outputformat", 1),
        ("of", 2),
        ("inputformat", 2),
        ("if", 2),
        ("version", 1),
        ("workingdirectory", 2),
        ("wd", 2),
        ("configurationname", 4),
        ("settingsfile", 2),
        ("custompipename", 2),
        ("psconsolefile", 3),
        ("encodedarguments", 3),
        ("ea", 2),
    ];
    let mut k = 0;
    while let Some(a) = args.get(k) {
        let Some((name, attached)) = ps_param(a, true) else {
            // Positional: the rest is the command (`-` reads standard input).
            let text = args[k..].join(" ");
            if text.trim() == "-" {
                return (
                    Unclassified,
                    "powershell reads commands from standard input",
                );
            }
            return unwrap_text(
                &text,
                ctx,
                &[Dialect::PowerShell],
                out,
                "powershell command",
            );
        };
        let n = name.as_str();
        if n == "c" || prefix_of(n, "command", 3) {
            return match text_after(attached, &args[k + 1..]) {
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
        }
        if n == "e" || n == "ec" || prefix_of(n, "encodedcommand", 2) {
            let value = attached.or_else(|| args.get(k + 1).map(String::as_str));
            return match value.and_then(decode_encoded_command) {
                Some(text) => unwrap_text(
                    &text,
                    ctx,
                    &[Dialect::PowerShell],
                    out,
                    "powershell -EncodedCommand",
                ),
                None => (Unclassified, "powershell -EncodedCommand not decodable"),
            };
        }
        if n == "f" || prefix_of(n, "file", 2) {
            let value = attached.or_else(|| args.get(k + 1).map(String::as_str));
            return match value {
                Some("-") | None => (
                    Unclassified,
                    "powershell reads commands from standard input",
                ),
                Some(_) => (Unclassified, "runs a script file that is not visible"),
            };
        }
        if NO_VALUE.iter().any(|&(full, min)| prefix_of(n, full, min)) {
            k += 1;
        } else if VALUE.iter().any(|&(full, min)| prefix_of(n, full, min)) {
            k += if attached.is_some() { 1 } else { 2 };
        } else {
            return (Unclassified, "unknown powershell option");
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

/// Letters of a single-dash option cluster (`-fu` → `fu`); `None` for `--long` or non-options.
fn cluster(a: &str) -> Option<&str> {
    if a.len() > 1 && a.starts_with('-') && !a.starts_with("--") {
        Some(&a[1..])
    } else {
        None
    }
}

fn has(args: &[String], names: &[&str]) -> bool {
    args.iter().any(|a| names.contains(&a.as_str()))
}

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

/// Resolves a long option name: an exact name wins; otherwise (with `abbrev`) a unique prefix.
/// `None` for an unknown, ambiguous or denied option.
fn resolve_long(spec: &Spec, name: &str) -> Option<(String, Arity)> {
    let lists = [
        (spec.long, Arity::Flag),
        (spec.long_val, Arity::Value),
        (spec.long_opt, Arity::Optional),
        (spec.deny, Arity::Deny),
    ];
    let mut prefix: Option<(String, Arity)> = None;
    let mut prefixes = 0;
    for (list, arity) in lists {
        for n in list.split_whitespace() {
            let negatable = spec.negate && arity != Arity::Deny && !n.starts_with("no-");
            for neg in [false, true] {
                if neg && !negatable {
                    continue;
                }
                let (exact, is_prefix) = if neg {
                    match name.strip_prefix("no-") {
                        Some(rest) => (rest == n, n.starts_with(rest)),
                        None => (false, "no-".starts_with(name)),
                    }
                } else {
                    (name == n, n.starts_with(name))
                };
                let ar = if neg { Arity::Flag } else { arity };
                let full = || {
                    if neg {
                        format!("no-{n}")
                    } else {
                        n.to_owned()
                    }
                };
                if exact {
                    return (ar != Arity::Deny).then(|| (full(), ar));
                }
                if is_prefix {
                    prefixes += 1;
                    prefix = Some((full(), ar));
                }
            }
        }
    }
    if !spec.abbrev || prefixes != 1 {
        return None;
    }
    prefix.filter(|(_, ar)| *ar != Arity::Deny)
}

/// Parses `args` against `spec` (options may come anywhere before `--`, as GNU getopt and git
/// permute them). `None` when any option is not known.
fn parse_spec<'a>(args: &'a [String], spec: &Spec) -> Option<Parsed<'a>> {
    let mut p = Parsed {
        opts: Vec::new(),
        pos: Vec::new(),
        dashdash: false,
    };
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
            let (full, arity) = resolve_long(spec, name)?;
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
    Some(p)
}

/// PowerShell common parameters (and their aliases).
const PS_COMMON: &str = "verbose debug whatif confirm vb db wi cf";
const PS_COMMON_VAL: &str = "erroraction warningaction informationaction progressaction \
     errorvariable warningvariable informationvariable outvariable outbuffer pipelinevariable \
     ea wa infa proga ev wv iv ov ob pv";

/// PowerShell parameters of a cmdlet: `-Name`, `-Name:value`, `-Name value`, case-insensitive,
/// by exact name or unique prefix. `--` ends parameters. An argument with a comma (an array)
/// is not modelled. `None` when a parameter is not known.
fn parse_ps<'a>(args: &'a [String], switches: &str, values: &str) -> Option<Parsed<'a>> {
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
            None if prefixes == 1 => prefix?,
            None => return None,
        };
        let value = match (takes, attached) {
            (_, Some(v)) => Some(v),
            (false, None) => None,
            (true, None) => {
                k += 1;
                let v = args.get(k - 1)?;
                if v.contains(',') {
                    return None;
                }
                Some(v.as_str())
            }
        };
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
               rotate-to diff-merges exclude-hidden grep-reflog",
    long_opt: "stat dirstat decorate pretty branches tags remotes ancestry-path no-walk \
               expand-tabs notes show-notes color color-words color-moved word-diff relative \
               find-renames find-copies break-rewrites unified submodule ignore-submodules \
               abbrev show-linear-break",
    deny: "ext-diff textconv show-signature",
    negate: true,
    numeric: true,
    abbrev: true,
};
const GIT_SHORTLOG: Spec = Spec {
    short: "nsec",
    short_opt: "w",
    long: "numbered summary email committer all reverse merges no-merges first-parent",
    long_val: "group format since after until before author max-count skip",
    numeric: true,
    ..SPEC
};
const GIT_STATUS: Spec = Spec {
    short: "sbvz",
    short_opt: "u",
    long: "short branch show-stash long verbose null ahead-behind no-ahead-behind renames \
           no-renames no-column",
    long_opt: "porcelain untracked-files ignore-submodules ignored column find-renames",
    ..SPEC
};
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
const GIT_FETCH: Spec = Spec {
    short: "afkpPntuqv46",
    short_val: "jo",
    long: "all append atomic unshallow update-shallow negotiate-only dry-run porcelain \
           write-fetch-head no-write-fetch-head force keep multiple auto-maintenance \
           no-auto-maintenance auto-gc no-auto-gc write-commit-graph no-write-commit-graph \
           prefetch prune no-prune prune-tags no-tags refetch tags no-recurse-submodules \
           set-upstream update-head-ok quiet verbose progress no-progress show-forced-updates \
           no-show-forced-updates ipv4 ipv6 stdin",
    long_val: "depth deepen shallow-since shallow-exclude negotiation-tip refmap jobs \
               submodule-prefix recurse-submodules-default server-option filter",
    long_opt: "recurse-submodules",
    deny: "upload-pack",
    ..SPEC
};
const GIT_PULL: Spec = Spec {
    short: "renfkpqtav46",
    short_val: "sXjo",
    short_opt: "S",
    long: "no-rebase ff no-ff ff-only squash no-squash commit no-commit edit no-edit stat \
           no-stat summary no-summary no-log signoff no-signoff verify no-verify autostash \
           no-autostash allow-unrelated-histories all append unshallow update-shallow force \
           keep prune no-tags tags no-recurse-submodules set-upstream quiet verbose progress \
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

fn git_rule(args: &[String], ctx: &mut Ctx, out: &mut Out) -> Rule {
    let mut k = 0;
    while let Some(a) = args.get(k) {
        match a.as_str() {
            "-C" => {
                if let Some(dir) = args.get(k + 1) {
                    out.path(ctx, dir, PathIntent::Cwd);
                }
                k += 2;
            }
            "-c" => return (Unclassified, "git -c configuration override"),
            "--git-dir" | "--work-tree" => {
                if let Some(dir) = args.get(k + 1) {
                    out.path(ctx, dir, PathIntent::Cwd);
                }
                k += 2;
            }
            "--namespace" | "--super-prefix" => k += 2,
            "--no-pager"
            | "-p"
            | "-P"
            | "--paginate"
            | "--bare"
            | "--no-replace-objects"
            | "--literal-pathspecs"
            | "--glob-pathspecs"
            | "--noglob-pathspecs"
            | "--icase-pathspecs"
            | "--no-optional-locks"
            | "--no-advice"
            | "--no-lazy-fetch" => k += 1,
            "--version" | "--help" | "-h" | "-v" => return (ReadOnly, "git help"),
            s if s.starts_with("--config-env") => {
                return (Unclassified, "git -c configuration override")
            }
            s if s.starts_with("--git-dir=") || s.starts_with("--work-tree=") => {
                if let Some((_, dir)) = s.split_once('=') {
                    out.path(ctx, dir, PathIntent::Cwd);
                }
                k += 1;
            }
            // `--exec-path=<dir>` picks where git finds its subcommands.
            s if s.starts_with("--exec-path=") => {
                return (
                    Unclassified,
                    "git --exec-path changes the programs git runs",
                )
            }
            s if s.starts_with("--namespace=")
                || s == "--exec-path"
                || s.starts_with("--list-cmds=") =>
            {
                k += 1
            }
            s if s.starts_with('-') => return (Unclassified, "unknown git option"),
            _ => break,
        }
    }
    let Some(sub) = args.get(k) else {
        return (ReadOnly, "git help");
    };
    let rest = &args[k + 1..];
    // Options that make git run another program (any subcommand).
    if has_long(
        rest,
        &["--upload-pack", "--receive-pack", "--exec", "--extcmd"],
    ) {
        return (Unclassified, "git option that runs a program");
    }
    git_sub(sub, rest, ctx, out)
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
        "log" | "show" | "diff" | "rev-list" | "whatchanged" => parse_spec(rest, &GIT_LOG),
        "push" => parse_spec(rest, &GIT_PUSH),
        "branch" => parse_spec(rest, &GIT_BRANCH),
        "tag" => parse_spec(rest, &GIT_TAG),
        "fetch" => parse_spec(rest, &GIT_FETCH),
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
            if let Some(file) = p.value(&["output"]) {
                out.path(ctx, file, PathIntent::Write);
                return (Command, "git --output writes a file");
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
        // A forced update (`--force`, `+src:dst`, `--update-head-ok`) can drop local commits
        // from a branch; `src:dst` and pruning change local refs.
        "fetch" => {
            let forced = p.has(&["f", "force", "u", "update-head-ok"])
                || p.pos
                    .iter()
                    .copied()
                    .chain(p.values(&["refmap"]))
                    .any(|a| a.starts_with('+'));
            if forced {
                (DestructiveCommand, "git fetch --force or +refspec")
            } else if p.has(&["p", "prune", "P", "prune-tags", "refmap"])
                || p.pos.iter().any(|a| a.contains(':'))
            {
                (Command, "git fetch updates local refs")
            } else {
                (ReadOnly, "git fetch")
            }
        }
        "pull" => {
            if p.has(&["f", "force"]) || p.pos.iter().any(|a| a.starts_with('+')) {
                (DestructiveCommand, "git pull --force or +refspec")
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
        "switch" => {
            if p.has(&["f", "force", "discard-changes", "C", "force-create"]) {
                (DestructiveCommand, "git switch discards changes")
            } else {
                (Command, "git switch")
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
        "reset" => {
            if p.has(&["hard"]) {
                (DestructiveCommand, "git reset --hard")
            } else {
                (Command, "git reset")
            }
        }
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
        "clone" => {
            if p.pos.len() > 2 {
                return GIT_UNKNOWN;
            }
            // `ext::` runs a command as the transport.
            if first.is_some_and(|u| u.to_ascii_lowercase().starts_with("ext::")) {
                return (Unclassified, "git clone through the ext transport");
            }
            if let Some(dir) = p.pos.get(1) {
                out.path(ctx, dir, PathIntent::Write);
            }
            for dir in p.values(&["separate-git-dir"]) {
                out.path(ctx, dir, PathIntent::Write);
            }
            for dir in p.values(&["reference", "reference-if-able"]) {
                out.path(ctx, dir, PathIntent::Read);
            }
            (Command, "git clone")
        }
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
        "status" => git_known(rest, &GIT_STATUS, read),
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
        "commit" => git_known(rest, &GIT_COMMIT, command),
        "merge" => git_known(rest, &GIT_MERGE, command),
        "rebase" => git_known(rest, &GIT_REBASE, command),
        "cherry-pick" | "revert" => git_known(rest, &GIT_PICK, command),
        "mv" => git_known(rest, &GIT_MV, command),
        "stash" => git_stash(rest),
        "reflog" => match rest.first().map(String::as_str) {
            Some("expire" | "delete" | "drop") => (DestructiveCommand, "git reflog expire"),
            Some("list" | "exists") => read,
            Some("show") => git_known(&rest[1..], &GIT_LOG, read),
            _ => git_known(rest, &GIT_LOG, read),
        },
        "filter-branch" | "filter-repo" => (DestructiveCommand, "git history rewrite"),
        "prune" => (DestructiveCommand, "git prune"),
        "update-ref" => {
            if has(rest, &["-d"]) {
                (BranchDelete, "git update-ref -d")
            } else {
                (DestructiveCommand, "git update-ref")
            }
        }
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

/// Characters of a push repository or refspec argument this reader understands.
fn plain_refspec(a: &str) -> bool {
    a.chars()
        .all(|c| c.is_ascii_alphanumeric() || "._/-@{}~^:+*".contains(c))
}

fn git_push(p: &Parsed) -> Rule {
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
    if p.has(&["b", "orphan", "detach", "t", "track"]) && p.pos.len() <= 1 {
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
        ("run" | "release", "download") => {
            for dir in p.values(&["D", "dir", "O", "output"]) {
                out.path(ctx, dir, PathIntent::Write);
            }
            (Command, "gh download")
        }
        ("release", "upload") => {
            for file in p.pos.iter().skip(1) {
                out.path(ctx, file, PathIntent::Read);
            }
            (ExternalWrite, "gh release upload")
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
/// which curl and wget read as HTTP). `file://`, `ftp://`, `dict://`, ... are not modelled.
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

/// The file a curl data or form value reads (`@file`, `name=@file`, `name=<file`, and for
/// `--data-urlencode` also `name@file`).
fn data_file<'v>(opt: &str, value: &'v str) -> Option<&'v str> {
    value
        .strip_prefix('@')
        .or_else(|| value.split_once("=@").map(|(_, f)| f))
        .or_else(|| value.split_once("=<").map(|(_, f)| f))
        .or_else(|| {
            (opt == "data-urlencode")
                .then(|| value.split_once('@').map(|(_, f)| f))
                .flatten()
        })
}

/// curl options (B10, round 4). `--config`, `--expand-*`, `--variable`, `--write-out`,
/// `--quote`, `--stderr`, `--trace*`, `--libcurl`, `--next` and every other option are not
/// listed (`unclassified`).
const CURL: Spec = Spec {
    short: "sSLfiIvkgN46#jOJGR0Zq",
    short_val: "XdFTHAemuxbcrzoDCYyUE",
    long: "silent show-error location fail fail-with-body include head verbose insecure globoff \
           no-buffer ipv4 ipv6 progress-bar junk-session-cookies remote-name remote-name-all \
           remote-header-name get remote-time http1.0 http1.1 http2 http2-prior-knowledge \
           compressed create-dirs no-progress-meter parallel retry-all-errors \
           retry-connrefused help version",
    long_val: "request data data-raw data-binary data-ascii data-urlencode json form form-string \
               upload-file header user-agent referer max-time connect-timeout retry retry-delay \
               retry-max-time user proxy cookie cookie-jar range time-cond output output-dir \
               dump-header continue-at speed-limit speed-time proxy-user cert key cacert capath \
               max-filesize limit-rate resolve connect-to url max-redirs oauth2-bearer",
    abbrev: false,
    ..SPEC
};

fn curl_rule(args: &[String], ctx: &mut Ctx, out: &mut Out) -> Rule {
    let unknown = (Unclassified, "curl option or URL not in the known list");
    let Some(p) = parse_spec(args, &CURL) else {
        return unknown;
    };
    let mut rule = (Command, "curl");
    for (name, value) in &p.opts {
        let v = value.unwrap_or_default();
        match name.as_str() {
            "X" | "request" => {
                if !matches!(v.to_ascii_uppercase().as_str(), "GET" | "HEAD") {
                    rule = max(rule, (ExternalWrite, "curl non-GET method"));
                }
            }
            "d" | "data" | "data-binary" | "data-ascii" | "data-urlencode" | "json" | "F"
            | "form" => {
                if let Some(file) = data_file(name, v) {
                    out.path(ctx, file, PathIntent::Read);
                }
                rule = max(rule, (ExternalWrite, "curl sends data"));
            }
            "data-raw" | "form-string" => rule = max(rule, (ExternalWrite, "curl sends data")),
            "T" | "upload-file" => {
                out.path(ctx, v, PathIntent::Read);
                rule = max(rule, (ExternalWrite, "curl uploads a file"));
            }
            "o" | "output" | "output-dir" | "D" | "dump-header" | "c" | "cookie-jar" => {
                out.path(ctx, v, PathIntent::Write);
            }
            // The file name comes from the URL or the server, in the working directory.
            "O" | "remote-name" | "remote-name-all" | "J" | "remote-header-name" => {
                out.path(ctx, ".", PathIntent::Write);
            }
            "b" | "cookie" if !v.contains('=') => out.path(ctx, v, PathIntent::Read),
            "E" | "cert" | "key" | "cacert" | "capath" => out.path(ctx, v, PathIntent::Read),
            "url" if !web_url_ok(v) => return unknown,
            _ => {}
        }
    }
    if p.pos.iter().any(|u| !web_url_ok(u)) {
        return unknown;
    }
    rule
}

/// wget options (B10, round 4). `-e` / `--execute` (wgetrc commands), `--config`, recursive
/// download and every other option are not listed.
const WGET: Spec = Spec {
    short: "qvcNS",
    short_val: "OoaPtTUi",
    // `-nv`, `-nc`, `-nd`, `-nH`, `-np`.
    short_opt: "n",
    long: "quiet verbose no-verbose continue timestamping server-response spider \
           no-check-certificate no-clobber no-directories no-host-directories no-parent \
           content-disposition https-only show-progress no-cookies inet4-only inet6-only help \
           version",
    long_val: "output-document output-file append-output directory-prefix tries timeout \
               user-agent header input-file post-data post-file body-data body-file method \
               max-redirect wait user password http-user http-password referer load-cookies \
               save-cookies ca-certificate",
    abbrev: false,
    ..SPEC
};

fn wget_rule(args: &[String], ctx: &mut Ctx, out: &mut Out) -> Rule {
    let unknown = (Unclassified, "wget option or URL not in the known list");
    let Some(p) = parse_spec(args, &WGET) else {
        return unknown;
    };
    let mut rule = (Command, "wget");
    for (name, value) in &p.opts {
        let v = value.unwrap_or_default();
        match name.as_str() {
            "post-data" | "body-data" => rule = max(rule, (ExternalWrite, "wget sends data")),
            "post-file" | "body-file" => {
                out.path(ctx, v, PathIntent::Read);
                rule = max(rule, (ExternalWrite, "wget sends data"));
            }
            "method" => {
                if !matches!(v.to_ascii_uppercase().as_str(), "GET" | "HEAD") {
                    rule = max(rule, (ExternalWrite, "wget non-GET method"));
                }
            }
            "O" | "output-document" | "o" | "output-file" | "a" | "append-output" | "P"
            | "directory-prefix" | "save-cookies" => out.path(ctx, v, PathIntent::Write),
            "i" | "input-file" | "load-cookies" | "ca-certificate" => {
                out.path(ctx, v, PathIntent::Read)
            }
            _ => {}
        }
    }
    // Without `-O` the download is written in the working directory (or `-P`).
    if !p.has(&["O", "output-document", "spider", "P", "directory-prefix"]) {
        out.path(ctx, ".", PathIntent::Write);
    }
    if p.pos.iter().any(|u| !web_url_ok(u)) {
        return unknown;
    }
    rule
}

/// `Invoke-RestMethod` / `Invoke-WebRequest` (and Windows PowerShell's `curl` / `wget`
/// aliases), B10 round 4: parameters from a positive list. Any `-Method` / `-CustomMethod`
/// (`-CM`) is `external_write` (an enum value such as `3` also names a method), as are `-Body`,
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
        for a in args.iter().filter(|a| !a.starts_with('-')) {
            out.path(ctx, a, PathIntent::Delete);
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
    let archive = matches!(name, "expand-archive" | "compress-archive");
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
            // Into the current directory.
            "expand-archive" => out.path(ctx, ".", PathIntent::Write),
            // Only into a variable.
            "tee-object" if p.has(&["variable"]) => {}
            _ => return unknown,
        }
    }
    (WorkspaceEdit, "writes a file")
}

const SED: Spec = Spec {
    short: "nsuzErb",
    short_val: "efl",
    short_opt: "i",
    long: "quiet silent posix regexp-extended separate unbuffered null-data zero-terminated \
           debug sandbox follow-symlinks binary help version",
    long_val: "expression file line-length",
    long_opt: "in-place",
    ..SPEC
};

/// `sed`: `-i` writes the input files; the script is read for the `e` command and `s///e` flag
/// (run a command: `unclassified`), `w` (write a file) and `r` (read a file). A script file, an
/// option outside the list or a script this reader does not understand is `unclassified`.
fn sed_rule(args: &[String], ctx: &mut Ctx, out: &mut Out) -> Rule {
    let Some(p) = parse_spec(args, &SED) else {
        return (Unclassified, "sed option not in the known list");
    };
    if p.has(&["f", "file"]) {
        return (Unclassified, "sed script from a file");
    }
    let mut scripts = p.values(&["e", "expression"]);
    let mut files = p.pos.clone();
    if scripts.is_empty() {
        if files.is_empty() {
            return (Unclassified, "sed without a script");
        }
        scripts.push(files.remove(0));
    }
    let mut writes_file = false;
    for script in scripts {
        let Some((writes, reads)) = sed_script(script) else {
            return (
                Unclassified,
                "sed script runs a command or is not understood",
            );
        };
        for w in &writes {
            writes_file = true;
            out.path(ctx, w, PathIntent::Write);
        }
        for r in &reads {
            out.path(ctx, r, PathIntent::Read);
        }
    }
    // Round 4: without `-i` and `w` sed only prints (`read_only`).
    let in_place = p.has(&["i", "in-place"]);
    let intent = if in_place {
        PathIntent::Write
    } else {
        PathIntent::Read
    };
    for f in files {
        out.path(ctx, f, intent);
    }
    if in_place {
        (WorkspaceEdit, "sed -i edits files")
    } else if writes_file {
        (Command, "sed writes a file")
    } else {
        (ReadOnly, "sed prints")
    }
}

/// Reads a sed script: `None` when it runs a command (`e`, `s///e`) or is not understood,
/// otherwise the files it writes (`w`, `W`, `s///w`) and reads (`r`, `R`). Linear.
fn sed_script(script: &str) -> Option<(Vec<String>, Vec<String>)> {
    let c: Vec<char> = script.chars().collect();
    let mut i = 0;
    let mut writes = Vec::new();
    let mut reads = Vec::new();
    let line = |i: &mut usize| -> String {
        let start = *i;
        while *i < c.len() && c[*i] != '\n' {
            *i += 1;
        }
        c[start..*i].iter().collect::<String>().trim().to_owned()
    };
    // Skips a delimited part (`/re/`), `i` just after the opening delimiter.
    let part = |i: &mut usize, delim: char| -> Option<()> {
        while *i < c.len() {
            match c[*i] {
                '\\' => *i += 2,
                ch if ch == delim => {
                    *i += 1;
                    return Some(());
                }
                _ => *i += 1,
            }
        }
        None
    };
    while i < c.len() {
        match c[i] {
            ' ' | '\t' | '\n' | ';' | '{' | '}' => {
                i += 1;
                continue;
            }
            '#' => {
                line(&mut i);
                continue;
            }
            _ => {}
        }
        // Address: `3`, `$`, `/re/I`, `\%re%`, `first~step`, `a,b`, `+N`, `!`.
        while i < c.len() {
            match c[i] {
                '0'..='9' | '$' | ',' | '~' | '+' | ' ' | '\t' | '!' => i += 1,
                '/' => {
                    i += 1;
                    part(&mut i, '/')?;
                    while i < c.len() && matches!(c[i], 'I' | 'M') {
                        i += 1;
                    }
                }
                '\\' => {
                    let delim = *c.get(i + 1)?;
                    i += 2;
                    part(&mut i, delim)?;
                    while i < c.len() && matches!(c[i], 'I' | 'M') {
                        i += 1;
                    }
                }
                _ => break,
            }
        }
        let Some(&cmd) = c.get(i) else { break };
        i += 1;
        match cmd {
            's' | 'y' => {
                let delim = *c.get(i)?;
                if delim == '\n' || delim == '\\' {
                    return None;
                }
                i += 1;
                part(&mut i, delim)?;
                part(&mut i, delim)?;
                if cmd == 's' {
                    while i < c.len() && !matches!(c[i], ';' | '\n' | '}') {
                        match c[i] {
                            'e' => return None,
                            'w' => {
                                i += 1;
                                writes.push(line(&mut i));
                            }
                            _ => i += 1,
                        }
                    }
                }
            }
            'e' => return None,
            'w' | 'W' => writes.push(line(&mut i)),
            'r' | 'R' => reads.push(line(&mut i)),
            'a' | 'i' | 'c' => {
                // Text to the end of the line; `\` + newline continues it.
                while i < c.len() && c[i] != '\n' {
                    i += if c[i] == '\\' { 2 } else { 1 };
                }
            }
            ':' | 'b' | 't' | 'T' | 'q' | 'Q' | 'l' | 'L' | 'v' => {
                while i < c.len() && !matches!(c[i], ';' | '\n' | '}') {
                    i += 1;
                }
            }
            'd' | 'D' | 'g' | 'G' | 'h' | 'H' | 'n' | 'N' | 'p' | 'P' | 'x' | 'z' | '=' | 'F' => {}
            _ => return None,
        }
    }
    Some((writes, reads))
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

const LS: Spec = Spec {
    short: "aAbBcCdDfFgGhHiklLmnNopqQrRsStuUvxXZ1",
    short_val: "ITw",
    long: "all almost-all author escape ignore-backups directory dired file-type full-time \
           group-directories-first no-group human-readable si dereference-command-line \
           dereference-command-line-symlink-to-dir dereference inode kibibytes literal \
           numeric-uid-gid hide-control-chars show-control-chars quote-name recursive reverse \
           size context zero help version",
    long_val: "block-size format hide ignore indicator-style quoting-style sort time \
               time-style tabsize width",
    long_opt: "color classify hyperlink",
    abbrev: false,
    ..SPEC
};
const CAT: Spec = Spec {
    short: "AbeEnstTuv",
    long: "show-all number-nonblank show-ends number squeeze-blank show-tabs show-nonprinting \
           help version",
    abbrev: false,
    ..SPEC
};
const HEAD: Spec = Spec {
    short: "qvz",
    short_val: "nc",
    long: "quiet silent verbose zero-terminated help version",
    long_val: "bytes lines",
    numeric: true,
    abbrev: false,
    ..SPEC
};
const TAIL: Spec = Spec {
    short: "fFqvz",
    short_val: "ncs",
    long: "retry quiet silent verbose zero-terminated help version",
    long_val: "bytes lines pid sleep-interval max-unchanged-stats",
    long_opt: "follow",
    numeric: true,
    abbrev: false,
    ..SPEC
};
const WC: Spec = Spec {
    short: "cmlLw",
    long: "bytes chars lines words max-line-length help version",
    long_val: "files0-from",
    long_opt: "total",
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
/// `sort`: `-o` and `-T` write; `--compress-program` (runs a program) is not listed.
const SORT: Spec = Spec {
    short: "bdfgiMhnRrVcCmsuz",
    short_val: "kotST",
    long: "ignore-leading-blanks dictionary-order ignore-case general-numeric-sort \
           ignore-nonprinting month-sort human-numeric-sort numeric-sort random-sort reverse \
           version-sort merge stable unique zero-terminated debug help version",
    long_val: "sort key output field-separator buffer-size temporary-directory parallel \
               batch-size files0-from random-source",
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
const GREP: Spec = Spec {
    short: "EFGPiywxzsvVcLlHhnobqrRaIUTZ",
    short_val: "efmABCdD",
    long: "extended-regexp fixed-strings basic-regexp perl-regexp ignore-case no-ignore-case \
           word-regexp line-regexp null-data no-messages invert-match version help count \
           files-with-matches files-without-match only-matching quiet silent byte-offset \
           with-filename no-filename line-number initial-tab null text recursive \
           dereference-recursive line-buffered binary",
    long_val: "regexp file max-count label context after-context before-context binary-files \
               devices directories include exclude exclude-from exclude-dir",
    long_opt: "color colour",
    numeric: true,
    abbrev: false,
    ..SPEC
};
/// ripgrep: `--pre`, `--pre-glob`, `-z` / `--search-zip` and `--hostname-bin` run programs and
/// are not listed.
const RG: Spec = Spec {
    short: "iSsFwxvclLnNHIoqUuaP.0hVbp",
    short_val: "eEfgtTmABCjMr",
    long: "ignore-case smart-case case-sensitive fixed-strings word-regexp line-regexp \
           invert-match count count-matches files files-with-matches files-without-match \
           line-number no-line-number with-filename no-filename only-matching quiet multiline \
           multiline-dotall hidden no-hidden no-ignore no-ignore-vcs no-ignore-dot \
           no-ignore-parent no-ignore-global no-ignore-files no-ignore-exclude follow \
           no-follow pcre2 json vimgrep heading no-heading column no-column trim stats \
           sort-files no-messages null null-data text unrestricted byte-offset pretty crlf \
           passthru max-columns-preview type-list no-config help version",
    long_val: "regexp file glob iglob type type-not max-count after-context before-context \
               context threads max-columns max-depth max-filesize replace sort sortr encoding \
               color colors type-add type-clear engine context-separator \
               field-match-separator field-context-separator path-separator ignore-file",
    abbrev: false,
    ..SPEC
};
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
        "echo" => read,
        "pwd" => {
            if args.iter().all(|a| a == "-L" || a == "-P") {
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
        "wc" => gnu_read(&WC, args, 0, &["files0-from"], ctx, out),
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
            for f in p
                .pos
                .iter()
                .copied()
                .chain(p.values(&["files0-from", "random-source"]))
            {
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
            for f in p
                .pos
                .iter()
                .skip(usize::from(!explicit))
                .copied()
                .chain(p.values(&["f", "file", "exclude-from"]))
            {
                out.path(ctx, f, PathIntent::Read);
            }
            read
        }
        "rg" => {
            let Some(p) = parse_spec(args, &RG) else {
                return unknown;
            };
            let no_pattern = p.has(&["e", "f", "regexp", "file", "files", "type-list"]);
            for f in p
                .pos
                .iter()
                .skip(usize::from(!no_pattern))
                .copied()
                .chain(p.values(&["f", "file", "ignore-file"]))
            {
                out.path(ctx, f, PathIntent::Read);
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

/// Read-only cmdlets: parameters from a positive list, path parameters (named or positional)
/// are read paths.
fn ps_read(cmdlet: &str, args: &[String], ctx: &Ctx, out: &mut Out) -> Rule {
    let unknown = (Unclassified, "cmdlet parameter not in the known list");
    let (switches, values, roles): (&str, &str, &[&'static str]) = match cmdlet {
        "get-childitem" => (
            "recurse force name directory file hidden readonly system followsymlink ad af ah as",
            "path literalpath pspath lp filter include exclude depth attributes",
            &["path", "filter"],
        ),
        "get-content" => (
            "raw asbytestream wait force",
            "path literalpath pspath lp totalcount head first tail last readcount delimiter \
             encoding filter include exclude stream credential",
            &["path"],
        ),
        "select-string" => (
            "simplematch casesensitive quiet list notmatch allmatches raw noemphasis",
            "pattern path literalpath pspath lp include exclude context encoding culture \
             inputobject",
            &["pattern", "path"],
        ),
        "test-path" => (
            "isvalid",
            "path literalpath pspath lp filter include exclude pathtype olderthan newerthan \
             credential",
            &["path"],
        ),
        "get-item" => (
            "force",
            "path literalpath pspath lp filter include exclude stream credential",
            &["path"],
        ),
        "get-location" => ("stack", "psprovider psdrive stackname", &[]),
        _ => ("noenumerate", "inputobject", &["*"]),
    };
    let Some(p) = parse_ps(args, switches, values) else {
        return unknown;
    };
    let Some(bound) = bind_ps(&p, roles) else {
        return unknown;
    };
    for (role, v) in bound {
        if role == "path" {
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

/// `cd` / `chdir` / `pushd` / `Set-Location` (APR-4: later relative paths start there). An
/// unknown target (`cd`, `cd -`, `popd`, `~`, `pushd +1`, another provider) is `unclassified`.
fn cd_rule(name: &str, args: &[String], ctx: &mut Ctx, out: &mut Out) -> Rule {
    let unknown = (Unclassified, "cd to an unknown directory");
    if name == "popd" {
        return (Unclassified, "popd to an unknown directory");
    }
    let target: Option<&str> =
        if ctx.dialect == Dialect::PowerShell || matches!(name, "set-location" | "sl") {
            let Some(p) = parse_ps(args, "passthru", "path literalpath pspath lp stackname") else {
                return unknown;
            };
            if p.has(&["stackname"]) {
                return unknown;
            }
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
                .filter(|a| !a.eq_ignore_ascii_case("/d"))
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
                    "-L" | "-P" | "-e" | "-@" => {}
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
            (ReadOnly, "change directory")
        }
    }
}

/// GNU find primaries without an argument.
const FIND_NULLARY: &[&str] = &[
    "-empty",
    "-executable",
    "-false",
    "-nogroup",
    "-nouser",
    "-readable",
    "-true",
    "-writable",
    "-depth",
    "-d",
    "-follow",
    "-ignore_readdir_race",
    "-mount",
    "-noignore_readdir_race",
    "-noleaf",
    "-warn",
    "-nowarn",
    "-xdev",
    "-delete",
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
/// GNU find primaries with one argument (`-fprint` and friends are handled separately).
const FIND_UNARY: &[&str] = &[
    "-amin",
    "-anewer",
    "-atime",
    "-cmin",
    "-cnewer",
    "-ctime",
    "-fstype",
    "-gid",
    "-group",
    "-ilname",
    "-iname",
    "-inum",
    "-ipath",
    "-iregex",
    "-iwholename",
    "-links",
    "-lname",
    "-mmin",
    "-mtime",
    "-name",
    "-newer",
    "-path",
    "-perm",
    "-regex",
    "-samefile",
    "-size",
    "-type",
    "-uid",
    "-used",
    "-user",
    "-wholename",
    "-xtype",
    "-context",
    "-maxdepth",
    "-mindepth",
    "-regextype",
    "-files0-from",
    "-printf",
];

/// `-newerXY` (X, Y in `aBcmt`).
fn find_newer_xy(a: &str) -> bool {
    a.strip_prefix("-newer")
        .is_some_and(|xy| xy.len() == 2 && xy.chars().all(|c| "aBcmt".contains(c)))
}

fn find_rule(args: &[String], ctx: &mut Ctx, out: &mut Out) -> Rule {
    let unknown = (Unclassified, "find primary not in the known list");
    let mut k = 0;
    // Leading -H/-L/-P/-D x/-O<n>, then start points.
    while let Some(a) = args.get(k) {
        match a.as_str() {
            "-H" | "-L" | "-P" => k += 1,
            "-D" => k += 2,
            s if s.starts_with("-O") => k += 1,
            _ => break,
        }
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
            s if FIND_UNARY.contains(&s) || find_newer_xy(s) => {
                if s == "-files0-from" {
                    if let Some(file) = args.get(k) {
                        out.path(ctx, file, PathIntent::Read);
                    }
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

/// A script, target or toolchain name: letters, digits and `:._-`, not starting with `-`.
fn plain_name(s: &str) -> bool {
    !s.is_empty()
        && !s.starts_with('-')
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, ':' | '.' | '_' | '-'))
}

const CARGO_BUILD: Spec = Spec {
    short: "qvr",
    short_val: "pjF",
    long: "quiet verbose release workspace all exclude-all all-features no-default-features \
           all-targets lib bins tests examples benches locked frozen offline keep-going no-run \
           no-fail-fast doc no-deps",
    long_val: "package jobs features exclude target target-dir manifest-path profile bin example \
               test bench color message-format",
    long_opt: "timings",
    abbrev: false,
    ..SPEC
};
/// libtest options after `cargo test --` (`--logfile` writes a file: not listed).
const TEST_HARNESS: Spec = Spec {
    short: "q",
    long: "nocapture show-output ignored include-ignored exact quiet list",
    long_val: "test-threads skip color format",
    abbrev: false,
    ..SPEC
};
/// Lint levels after `cargo clippy --`.
const CLIPPY_LINTS: Spec = Spec {
    short_val: "DWAF",
    long_val: "deny warn allow forbid cap-lints",
    abbrev: false,
    ..SPEC
};
const CARGO_FMT: Spec = Spec {
    short: "qv",
    short_val: "p",
    long: "all check quiet verbose",
    long_val: "package manifest-path message-format",
    abbrev: false,
    ..SPEC
};
/// rustfmt options after `cargo fmt --`.
const RUSTFMT: Spec = Spec {
    long: "check",
    long_val: "edition",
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
    let mut rest = args;
    if let Some(tc) = rest.first().and_then(|a| a.strip_prefix('+')) {
        if !plain_name(tc) {
            return unknown;
        }
        rest = &rest[1..];
    }
    let Some((sub, rest)) = rest.split_first() else {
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
            if check {
                (ReadOnly, "cargo fmt --check")
            } else {
                (WorkspaceEdit, "cargo fmt rewrites sources")
            }
        }
        "build" | "b" | "check" | "c" | "test" | "t" | "clippy" => {
            let Some(p) = parse_spec(before, &CARGO_BUILD) else {
                return unknown;
            };
            let test = matches!(sub.as_str(), "test" | "t");
            if p.pos.len() > usize::from(test) {
                return unknown;
            }
            let after = after.unwrap_or_default();
            let tail = match sub.as_str() {
                "test" | "t" => parse_spec(after, &TEST_HARNESS).map(|_| ()),
                "clippy" => parse_spec(after, &CLIPPY_LINTS)
                    .filter(|q| q.pos.is_empty())
                    .map(|_| ()),
                _ => after.is_empty().then_some(()),
            };
            if tail.is_none() {
                return unknown;
            }
            for dir in p.values(&["target-dir"]) {
                out.path(ctx, dir, PathIntent::Write);
            }
            for f in p.values(&["manifest-path"]) {
                out.path(ctx, f, PathIntent::Read);
            }
            // `--target <spec>.json` is a target description file.
            for t in p.values(&["target"]) {
                if t.ends_with(".json") {
                    out.path(ctx, t, PathIntent::Read);
                }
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
    abbrev: false,
    ..SPEC
};
const PNPM_RUN: Spec = Spec {
    short: "rs",
    short_val: "CF",
    long: "recursive silent if-present parallel",
    long_val: "dir filter",
    abbrev: false,
    ..SPEC
};
const YARN_RUN: Spec = Spec {
    long: "silent",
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
        // bun runs a file when the name has a dot (`bun run x.ts`).
        (false, [script]) if plain_name(script) && !(name == "bun" && script.contains('.')) => {}
        _ => return unknown,
    }
    for dir in p.values(&["C", "dir"]) {
        out.path(ctx, dir, PathIntent::Cwd);
    }
    (Command, "package script")
}

/// pytest options (`-p` plugins, `-c` / `-o` configuration, `-W` warning filters that import
/// modules, `--rootdir`, `--basetemp` and report files are not listed).
const PYTEST: Spec = Spec {
    short: "qvxsl",
    short_val: "kmnr",
    long: "verbose quiet exitfirst showlocals lf last-failed ff failed-first nf new-first sw \
           stepwise collect-only co strict-markers disable-warnings cache-clear no-header \
           no-summary",
    long_val: "maxfail tb durations deselect ignore capture",
    abbrev: false,
    ..SPEC
};

fn pytest_rule(args: &[String], ctx: &Ctx, out: &mut Out) -> Rule {
    let Some(p) = parse_spec(args, &PYTEST) else {
        return (Unclassified, "pytest option not in the known list");
    };
    for f in p.pos.iter().copied().chain(p.values(&["ignore"])) {
        let file = f.split("::").next().unwrap_or_default();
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

/// A Python interpreter only as `python [-B] [-u] -m pytest ...` (round 4: code from `-c`,
/// standard input, a script or any other module is `unclassified`).
fn python_rule(args: &[String], ctx: &Ctx, out: &mut Out) -> Rule {
    let mut k = 0;
    while args
        .get(k)
        .is_some_and(|a| matches!(a.as_str(), "-B" | "-u"))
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
    for dest in p.values(&["test-reporter-destination"]) {
        if !matches!(dest, "stdout" | "stderr") {
            out.path(ctx, dest, PathIntent::Write);
        }
    }
    for f in &p.pos {
        out.path(ctx, f, PathIntent::Read);
    }
    (Command, "node --test")
}

/// `go build|test|vet` (round 4). Flags take one or two dashes and `=value` or a separate
/// value. `-toolexec`, `-exec`, `-vettool`, `-ldflags`, `-gcflags`, `-asmflags`, `-overlay`,
/// `-pgo` and `-args` run or load other programs or files: not listed.
fn go_rule(args: &[String], ctx: &Ctx, out: &mut Out) -> Rule {
    const BOOL: &[&str] = &[
        "v", "race", "short", "failfast", "x", "n", "a", "trimpath", "cover", "json", "benchmem",
        "c", "msan", "asan",
    ];
    const VALUE: &[&str] = &[
        "run",
        "skip",
        "count",
        "timeout",
        "bench",
        "benchtime",
        "cpu",
        "parallel",
        "tags",
        "coverprofile",
        "o",
        "p",
        "mod",
        "covermode",
        "coverpkg",
        "shuffle",
    ];
    let unknown = (Unclassified, "go subcommand or flag not in the known list");
    let Some((sub, rest)) = args.split_first() else {
        return unknown;
    };
    if !matches!(sub.as_str(), "build" | "test" | "vet") {
        return unknown;
    }
    let mut k = 0;
    let mut writes: Vec<&str> = Vec::new();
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
        let value = if BOOL.contains(&name) {
            if attached.is_some_and(|v| !matches!(v, "true" | "false")) {
                return unknown;
            }
            None
        } else if VALUE.contains(&name) {
            match attached {
                Some(v) => Some(v),
                None => {
                    k += 1;
                    match rest.get(k - 1) {
                        Some(v) => Some(v.as_str()),
                        None => return unknown,
                    }
                }
            }
        } else {
            return unknown;
        };
        if matches!(name, "o" | "coverprofile") {
            writes.extend(value);
        }
    }
    for f in writes {
        out.path(ctx, f, PathIntent::Write);
    }
    // Package patterns: relative and absolute ones (and `.go` files) are directories here.
    for pkg in pos {
        let fs = pkg.starts_with('.') || super::is_absolute(pkg) || pkg.contains('\\');
        if fs || pkg.ends_with(".go") {
            let dir = pkg.strip_suffix("...").unwrap_or(pkg);
            let dir = if dir.is_empty() { "." } else { dir };
            out.path(ctx, dir, PathIntent::Read);
        }
    }
    (Command, "go build or test")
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
    abbrev: false,
    ..SPEC
};

fn make_rule(args: &[String], ctx: &Ctx, out: &mut Out) -> Rule {
    let unknown = (
        Unclassified,
        "make option or argument not in the known list",
    );
    let Some(p) = parse_spec(args, &MAKE) else {
        return unknown;
    };
    if p.dashdash || !p.pos.iter().all(|t| plain_name(t)) {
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
const DOTNET: Spec = Spec {
    long: "no-restore no-build nologo no-incremental no-dependencies",
    short_val: "cfvoar",
    long_val: "configuration framework verbosity output arch runtime filter",
    abbrev: false,
    ..SPEC
};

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
    if sub == "build" && p.has(&["filter"]) {
        return unknown;
    }
    let outputs = p.values(&["o", "output"]);
    if outputs.iter().any(|o| o.starts_with(':')) {
        return unknown;
    }
    for dir in outputs {
        out.path(ctx, dir, PathIntent::Write);
    }
    for f in &p.pos {
        out.path(ctx, f, PathIntent::Read);
    }
    (Command, "dotnet build or test")
}
