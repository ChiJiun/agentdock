//! Per-command rules (P4-2 section 5 step 4). Anything incomplete errs toward the stricter
//! class; an option a wrapper or shell does not know makes the command `unclassified`, because
//! the command it would run cannot be located. Programs whose options decide a severe class
//! (git, gh, delete, copy / move, sed, find) are parsed against positive option lists
//! ([`Spec`], [`parse_ps`]); anything outside a list is `unclassified` (round 3).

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
        "-D",
        "-r",
        "-t",
        "-T",
        "-U",
        "--user",
        "--group",
        "--prompt",
        "--close-from",
        "--host",
        "--chdir",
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
const TIME: Opts = Opts {
    value: &["-f", "--format", "-o", "--output"],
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

/// An environment variable that makes programs run or load other code, or moves where they
/// read their configuration (`HOME`, `XDG_CONFIG_*`, `GIT_CONFIG_*`). Case-insensitive (Windows
/// environment names are).
fn sensitive_name(name: &str) -> bool {
    let name = name.to_ascii_uppercase();
    LOADS_CODE.contains(&name.as_str())
        || ["LD_", "DYLD_", "GIT_CONFIG_", "NPM_CONFIG_"]
            .iter()
            .any(|p| name.starts_with(p))
        || [
            "_COMMAND", "PAGER", "EDITOR", "VISUAL", "ASKPASS", "_RUNNER", "_WRAPPER",
        ]
        .iter()
        .any(|s| name.ends_with(s))
}

/// The class an environment assignment (`NAME=value cmd`, `env NAME=value`, `export`) adds:
/// sensitive variables ([`sensitive_name`]) are `unclassified`; other `GIT_*`, `GH_*` and
/// `GITHUB_*` variables change what git or gh does and are at least `command`.
fn assignment_rule(word: &str) -> Option<Rule> {
    if !is_assignment(word) {
        return None;
    }
    let name = word.split('=').next().unwrap_or_default();
    if sensitive_name(name) {
        Some((Unclassified, "environment variable that runs or loads code"))
    } else if ["GIT_", "GH_", "GITHUB_"]
        .iter()
        .any(|p| name.to_ascii_uppercase().starts_with(p))
    {
        Some((Command, "environment variable that changes git or gh"))
    } else {
        None
    }
}

const LOADS_CODE: &[&str] = &[
    "PATH",
    "BASH_ENV",
    "ENV",
    "IFS",
    "PS4",
    "PROMPT_COMMAND",
    "SHELLOPTS",
    "BASHOPTS",
    "CDPATH",
    "GLOBIGNORE",
    "NODE_OPTIONS",
    "NODE_PATH",
    "PYTHONSTARTUP",
    "PYTHONPATH",
    "PYTHONHOME",
    "PERL5OPT",
    "PERL5LIB",
    "PERLLIB",
    "RUBYOPT",
    "RUBYLIB",
    "JAVA_TOOL_OPTIONS",
    "_JAVA_OPTIONS",
    "JDK_JAVA_OPTIONS",
    "BROWSER",
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_EXEC_PATH",
    "GIT_TEMPLATE_DIR",
    "GIT_INDEX_FILE",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_NAMESPACE",
    "GIT_SSH",
    "GIT_EXTERNAL_DIFF",
    "GIT_CONFIG",
    "LESSOPEN",
    "LESSCLOSE",
    "HOME",
    "XDG_CONFIG_HOME",
    "XDG_CONFIG_DIRS",
    "ZDOTDIR",
    "INPUTRC",
    "SHELL",
];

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
            n if rest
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

/// `uv run` / `uvx` / `uv tool run` options; `start` is the index of the first option.
fn uv_run(after: &[String], start: usize) -> Result<usize, Rule> {
    if after
        .iter()
        .any(|a| a == "-m" || a == "--module" || a == "--script" || a == "-s")
    {
        return Err((Command, "uv run module or script"));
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

/// Bash builtins that evaluate array subscripts arithmetically: `a[$(cmd)]` runs `cmd` even
/// when the text was quoted.
const SUBSCRIPT_BUILTINS: &[&str] = &[
    "printf",
    "read",
    "unset",
    "declare",
    "typeset",
    "local",
    "export",
    "readonly",
    "test",
    "[",
    "[[",
    "mapfile",
    "readarray",
    "wait",
];

/// An interpreter given code inline (`python -c`, `node -e`, `perl -e`, ...).
fn inline_code(name: &str, args: &[String]) -> bool {
    let (letters, longs): (&str, &[&str]) = match name {
        "node" | "nodejs" | "bun" => ("ep", &["--eval", "--print"]),
        "deno" => return args.first().is_some_and(|a| a == "eval"),
        n if n.starts_with("python") || n == "py" || n.starts_with("pypy") => ("c", &[]),
        "perl" => ("eE", &[]),
        "ruby" => ("e", &[]),
        "php" => ("r", &[]),
        "osascript" | "rscript" => ("e", &["--expr"]),
        _ => return false,
    };
    for a in args {
        if a == "--" || (name.starts_with("python") && a == "-m") {
            break;
        }
        if longs.iter().any(|l| long_opt(a, l)) {
            return true;
        }
        if cluster(a).is_some_and(|c| c.chars().any(|ch| letters.contains(ch))) {
            return true;
        }
    }
    false
}

/// `export` / `declare` / `typeset` / `local` / `readonly` (and cmd `set`): the assignments
/// apply to the commands that follow.
/// A sensitive name without a value (`export PATH`) exports what an earlier, unseen assignment
/// set; `-n` makes a name reference, whose assignments write another variable.
fn declare_rule(args: &[String]) -> Rule {
    if args
        .iter()
        .any(|a| cluster(a).is_some_and(|c| c.contains('n')))
    {
        return (Unclassified, "name reference");
    }
    let bare_sensitive = args
        .iter()
        .any(|a| !a.starts_with('-') && !a.contains('=') && sensitive_name(a));
    if bare_sensitive {
        return (Unclassified, "environment variable that runs or loads code");
    }
    args.iter()
        .filter_map(|a| assignment_rule(a))
        .fold((ReadOnly, "variable assignment"), max)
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

/// `source` / `.` (POSIX): runs a file in the current shell. Standard input or a descriptor
/// path as the file is not recovered.
fn source_rule(args: &[String], ctx: &Ctx) -> Rule {
    match args.first() {
        None => (Unclassified, "source without a file"),
        Some(_) if ctx.stdin => (Unclassified, "source reads standard input"),
        Some(f) if is_descriptor_path(f) => (Unclassified, "source reads standard input"),
        Some(_) => (Command, "runs a script file"),
    }
}

/// `/dev/stdin`, `/dev/fd/N`, `/proc/self/fd/N` and the like.
fn is_descriptor_path(a: &str) -> bool {
    a.starts_with("/dev/") || a.starts_with("/proc/")
}

fn program_rule(name: &str, argv: &[String], ctx: &mut Ctx, out: &mut Out) -> Rule {
    let args = &argv[1..];
    if SUBSCRIPT_BUILTINS.contains(&name)
        && args
            .iter()
            .any(|a| a.contains('[') && a.contains(['$', '`']))
    {
        return (Unclassified, "array subscript that can run a command");
    }
    if inline_code(name, args) {
        return (Unclassified, "interpreter runs inline code");
    }
    if ctx.dialect == Dialect::PowerShell && argv.iter().any(|a| names_command_drive(a)) {
        return (
            Unclassified,
            "PowerShell alias, function or environment drive",
        );
    }
    let posix = ctx.dialect == Dialect::Posix;
    match name {
        "read" | "mapfile" | "readarray" if posix => {
            (Unclassified, "builtin that assigns variables from input")
        }
        "printf"
            if args
                .iter()
                .any(|a| cluster(a).is_some_and(|c| c.contains('v'))) =>
        {
            (Unclassified, "printf -v assigns a variable")
        }
        "source" | "." if posix => source_rule(args, ctx),
        "[[" if args
            .iter()
            .any(|a| matches!(a.as_str(), "-eq" | "-ne" | "-lt" | "-le" | "-gt" | "-ge")) =>
        {
            (Unclassified, "arithmetic comparison")
        }
        "trap" | "let" | "enable" | "awk" | "gawk" | "mawk" | "nawk" | "set-alias"
        | "new-alias" | "sal" | "nal" | "doskey" => {
            (Unclassified, "runs or defines code that is not recovered")
        }
        "alias" if args.iter().any(|a| a.contains('=')) => {
            (Unclassified, "runs or defines code that is not recovered")
        }
        "hash" if args.iter().any(|a| a.starts_with("-p")) => {
            (Unclassified, "runs or defines code that is not recovered")
        }
        "export" | "declare" | "typeset" | "local" | "readonly" => declare_rule(args),
        // cmd `set` changes variables that later `%NAME%` and program lookups use.
        "set" if ctx.dialect == Dialect::Cmd && !args.is_empty() => {
            (Unclassified, "cmd set changes the environment")
        }
        "set" if ctx.dialect == Dialect::Cmd => (ReadOnly, "cmd set lists variables"),
        "printenv" => (ReadOnly, "read-only command"),
        "bash" | "sh" | "zsh" | "dash" | "ksh" | "fish" => shell_rule(args, ctx, out),
        "cmd" => cmd_rule(args, ctx, out),
        "powershell" | "pwsh" => powershell_rule(args, ctx, out),
        "git" => git_rule(args, ctx, out),
        "gh" => gh_rule(args, ctx, out),
        "curl" => max(curl_rule(args, ctx, out), ps_web_rule(args, ctx, out)),
        "wget" => max(wget_rule(args, ctx, out), ps_web_rule(args, ctx, out)),
        "invoke-restmethod" | "irm" | "invoke-webrequest" | "iwr" => ps_web_rule(args, ctx, out),
        "rm" | "unlink" | "rmdir" | "rd" | "del" | "erase" | "remove-item" | "ri" | "rimraf" => {
            delete_rule(name, args, ctx, out)
        }
        "format" | "format-volume" | "clear-disk" | "diskpart" | "shred" | "truncate" | "dd"
        | "wipefs" => (DestructiveCommand, "destructive disk or file command"),
        n if n.starts_with("mkfs") => (DestructiveCommand, "destructive disk or file command"),
        "sqlite3" | "psql" | "mysql" | "mariadb" => sql_rule(name, args, ctx),
        "find" => find_rule(args, ctx, out),
        "mv" | "move" | "move-item" | "mi" | "ren" | "rename" | "rename-item" | "rni" => {
            copy_move_rule(name, args, ctx, out, PathIntent::Delete)
        }
        "cp" | "copy" | "copy-item" | "cpi" => {
            copy_move_rule(name, args, ctx, out, PathIntent::Read)
        }
        "touch" | "mkdir" | "md" | "new-item" | "ni" | "tee" | "out-file" | "set-content"
        | "add-content" | "ac" | "chmod" | "chown" | "ln" => write_rule(name, args, ctx, out),
        "sed" => sed_rule(args, ctx, out),
        "ls" | "dir" | "cat" | "type" | "head" | "tail" | "less" | "more" | "wc"
        | "get-childitem" | "gci" | "get-content" | "gc" | "tree" => {
            read_rule(name, args, ctx, out)
        }
        "grep" | "egrep" | "fgrep" | "rg" | "findstr" | "select-string" | "sls" => {
            grep_rule(name, args, ctx, out)
        }
        "echo" | "pwd" | "which" | "where" => (ReadOnly, "read-only command"),
        "cd" | "chdir" | "pushd" | "popd" | "set-location" | "sl" => cd_rule(name, args, ctx, out),
        "eval" | "iex" | "invoke-expression" | "invoke-command" | "icm" | "start-process"
        | "saps" | "start" | "runas" | "start-job" | "sajb" | "start-threadjob" | "wsl" | "su" => {
            (Unclassified, "starts a command that is not recovered")
        }
        _ => (Command, "other command"),
    }
}

// ---- shells ---------------------------------------------------------------------------------

/// `bash|sh|zsh|dash|ksh|fish [options] -c <string>`; without `-c` a script file runs
/// (`command`) or commands are read from standard input (`unclassified`).
fn shell_rule(args: &[String], ctx: &Ctx, out: &mut Out) -> Rule {
    const LONG_FLAGS: &[&str] = &[
        "--login",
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
        "--interactive",
    ];
    const LONG_VALUE: &[&str] = &["--rcfile", "--init-file"];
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
            } else if LONG_VALUE.contains(&a.as_str()) {
                k += 2;
            } else {
                return (Unclassified, "unknown shell option");
            }
            continue;
        }
        if (a.starts_with('-') || a.starts_with('+')) && a.len() > 1 {
            let mut extra = 0;
            for ch in a[1..].chars() {
                match ch {
                    'c' => cmd_mode = true,
                    's' => stdin = true,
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
    (Command, "runs a script file")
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
            // Positional: the rest is the command.
            let text = args[k..].join(" ");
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
                Some(_) => (Command, "runs a script file"),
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

const GIT_KNOWN: &[&str] = &[
    "add",
    "am",
    "annotate",
    "apply",
    "archive",
    "bisect",
    "bundle",
    "cat-file",
    "check-attr",
    "check-ignore",
    "check-mailmap",
    "check-ref-format",
    "cherry",
    "cherry-pick",
    "citool",
    "clone",
    "column",
    "commit",
    "commit-graph",
    "commit-tree",
    "count-objects",
    "credential",
    "describe",
    "diff-files",
    "diff-index",
    "diff-tree",
    "difftool",
    "fast-export",
    "fast-import",
    "for-each-ref",
    "format-patch",
    "fsck",
    "gc",
    "grep",
    "gui",
    "hash-object",
    "help",
    "init",
    "instaweb",
    "lfs",
    "ls-remote",
    "ls-tree",
    "maintenance",
    "merge",
    "merge-base",
    "merge-file",
    "merge-tree",
    "mergetool",
    "mktag",
    "mktree",
    "mv",
    "name-rev",
    "notes",
    "pull",
    "range-diff",
    "read-tree",
    "rebase",
    "repack",
    "replace",
    "request-pull",
    "rerere",
    "rev-list",
    "revert",
    "rm",
    "shortlog",
    "show-branch",
    "show-ref",
    "sparse-checkout",
    "submodule",
    "symbolic-ref",
    "unpack-objects",
    "update-index",
    "var",
    "verify-commit",
    "verify-pack",
    "verify-tag",
    "version",
    "whatchanged",
    "write-tree",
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
        "fetch" => {
            let forced = p.has(&[
                "f",
                "force",
                "u",
                "update-head-ok",
                "p",
                "prune",
                "P",
                "prune-tags",
            ]) || p.pos.iter().any(|a| a.starts_with('+'));
            if forced {
                (Command, "git fetch --force or --prune")
            } else {
                (ReadOnly, "git fetch")
            }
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
        "config" => git_config(&p),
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
            Some("add" | "lock" | "unlock" | "move" | "repair") => (Command, "git worktree"),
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
        "pull" => git_known(rest, &GIT_PULL, command),
        "add" => git_known(rest, &GIT_ADD, command),
        "commit" => git_known(rest, &GIT_COMMIT, command),
        "merge" => git_known(rest, &GIT_MERGE, command),
        "rebase" => git_known(rest, &GIT_REBASE, command),
        "cherry-pick" | "revert" => git_known(rest, &GIT_PICK, command),
        "init" => git_known(rest, &GIT_INIT, command),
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
        // Other known subcommands: only without options (their options are not listed).
        s if GIT_KNOWN.contains(&s) => {
            if rest.iter().any(|a| a.starts_with('-')) {
                GIT_UNKNOWN
            } else {
                command
            }
        }
        _ => (Unclassified, "unknown git subcommand (may be an alias)"),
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

fn git_config(p: &Parsed) -> Rule {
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
    ]) || matches!(first, Some("get" | "list"));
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

/// The REST path of a `gh api` endpoint: no scheme and host, query, fragment or surrounding
/// slashes; lower case.
fn api_path(endpoint: &str) -> String {
    let mut e = endpoint;
    for scheme in ["https://", "http://"] {
        if let Some(rest) = e.strip_prefix(scheme) {
            e = rest.split_once('/').map_or("", |(_, path)| path);
        }
    }
    let e = e.split(['?', '#']).next().unwrap_or_default();
    e.trim_matches('/').to_ascii_lowercase()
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

/// The long option of `names` that `name` names: itself, or the first one it abbreviates
/// (GNU getopt and curl accept unambiguous prefixes; an ambiguous one picks a listed option).
fn expand_long<'n>(name: &'n str, names: &[&'static str]) -> &'n str {
    if names.contains(&name) || name.len() < 2 {
        return name;
    }
    names
        .iter()
        .copied()
        .find(|full| full.starts_with(name))
        .unwrap_or(name)
}

/// Walks options; for a single-dash cluster, a letter in `value_chars` takes the rest of the
/// cluster or the next argument as its value. Long options are expanded against `long_names`
/// (abbreviations). Calls `f(option, value)` for every option.
fn walk_options<'a>(
    args: &'a [String],
    value_chars: &str,
    long_value: &[&str],
    long_names: &[&'static str],
    mut f: impl FnMut(&str, Option<&'a str>),
) {
    let mut k = 0;
    while let Some(a) = args.get(k) {
        k += 1;
        if let Some(long) = a.strip_prefix("--") {
            if long.is_empty() {
                break;
            }
            match long.split_once('=') {
                Some((name, value)) => f(expand_long(name, long_names), Some(value)),
                None => {
                    let name = expand_long(long, long_names);
                    if long_value.contains(&name) {
                        f(name, args.get(k).map(String::as_str));
                        k += 1;
                    } else {
                        f(name, None);
                    }
                }
            }
        } else if let Some(c) = cluster(a) {
            for (idx, ch) in c.char_indices() {
                if value_chars.contains(ch) {
                    let rest = &c[idx + ch.len_utf8()..];
                    let value = if rest.is_empty() {
                        k += 1;
                        args.get(k - 1).map(String::as_str)
                    } else {
                        Some(rest)
                    };
                    f(&c[idx..idx + ch.len_utf8()], value);
                    break;
                }
                f(&c[idx..idx + ch.len_utf8()], None);
            }
        }
    }
}

fn curl_rule(args: &[String], ctx: &mut Ctx, out: &mut Out) -> Rule {
    const VALUE_CHARS: &str = "AbcCdDeEFhHKmoPQrtTuUwxXyYz";
    const LONG_VALUE: &[&str] = &[
        "request",
        "data",
        "data-raw",
        "data-binary",
        "data-urlencode",
        "data-ascii",
        "json",
        "form",
        "form-string",
        "upload-file",
        "config",
        "quote",
        "output",
        "header",
        "user",
        "user-agent",
        "url",
        "referer",
        "cookie",
        "cookie-jar",
        "proxy",
        "max-time",
    ];
    let mut rule = (Command, "curl");
    walk_options(
        args,
        VALUE_CHARS,
        LONG_VALUE,
        LONG_VALUE,
        |opt, value| match opt {
            "X" | "request" => {
                if value.is_some_and(|m| !m.eq_ignore_ascii_case("GET")) {
                    rule = max(rule, (ExternalWrite, "curl non-GET method"));
                }
            }
            "d" | "data" | "data-raw" | "data-binary" | "data-urlencode" | "data-ascii"
            | "json" | "F" | "form" | "form-string" => {
                let file = value.and_then(|v| {
                    v.strip_prefix('@')
                        .or_else(|| v.split_once("=@").map(|(_, f)| f))
                        .or_else(|| v.split_once("=<").map(|(_, f)| f))
                });
                if let Some(file) = file {
                    out.path(ctx, file, PathIntent::Read);
                }
                rule = max(rule, (ExternalWrite, "curl sends data"));
            }
            "T" | "upload-file" | "K" | "config" => {
                if let Some(file) = value {
                    out.path(ctx, file, PathIntent::Read);
                }
                rule = max(rule, (ExternalWrite, "curl uploads or reads a config"));
            }
            "Q" | "quote" => rule = max(rule, (ExternalWrite, "curl quote command")),
            "o" | "output" => {
                if let Some(file) = value {
                    out.path(ctx, file, PathIntent::Write);
                }
            }
            _ => {}
        },
    );
    rule
}

fn wget_rule(args: &[String], ctx: &mut Ctx, out: &mut Out) -> Rule {
    const VALUE_CHARS: &str = "OoaPeiBtTwQUlARDIXY";
    const LONG_VALUE: &[&str] = &[
        "post-data",
        "post-file",
        "body-data",
        "body-file",
        "method",
        "execute",
        "output-document",
        "output-file",
        "append-output",
        "directory-prefix",
        "input-file",
    ];
    let mut rule = (Command, "wget");
    walk_options(
        args,
        VALUE_CHARS,
        LONG_VALUE,
        LONG_VALUE,
        |opt, value| match opt {
            "post-data" | "body-data" => rule = max(rule, (ExternalWrite, "wget sends data")),
            "post-file" | "body-file" => {
                if let Some(file) = value {
                    out.path(ctx, file, PathIntent::Read);
                }
                rule = max(rule, (ExternalWrite, "wget sends data"));
            }
            "method" => {
                if value.is_none_or(|m| !m.eq_ignore_ascii_case("GET")) {
                    rule = max(rule, (ExternalWrite, "wget non-GET method"));
                }
            }
            "e" | "execute" => rule = max(rule, (ExternalWrite, "wget --execute")),
            "O" | "o" | "a" | "P" | "output-document" | "output-file" | "append-output"
            | "directory-prefix" => {
                if let Some(file) = value {
                    out.path(ctx, file, PathIntent::Write);
                }
            }
            "i" | "input-file" => {
                if let Some(file) = value {
                    out.path(ctx, file, PathIntent::Read);
                }
            }
            _ => {}
        },
    );
    rule
}

/// `Invoke-RestMethod` / `Invoke-WebRequest` (and Windows PowerShell's `curl`/`wget` aliases).
fn ps_web_rule(args: &[String], ctx: &mut Ctx, out: &mut Out) -> Rule {
    const SWITCHES: &[&str] = &[
        "usebasicparsing",
        "usedefaultcredentials",
        "disablekeepalive",
        "skipcertificatecheck",
        "passthru",
        "resume",
        "allowunencryptedauthentication",
        "skipheadervalidation",
        "skiphttperrorcheck",
        "preservehttpmethodonredirect",
        "preserveauthorizationonredirect",
        "nobuffer",
        "allowinsecureredirect",
        "followrellink",
    ];
    let mut rule = (Command, "web request");
    let mut k = 0;
    while let Some(a) = args.get(k) {
        k += 1;
        let Some((n, attached)) = ps_param(a, false) else {
            continue;
        };
        let n = n.as_str();
        if SWITCHES.iter().any(|s| prefix_of(n, s, n.len().max(3))) {
            continue;
        }
        let value = match attached {
            Some(v) => Some(v),
            None => {
                k += 1;
                args.get(k - 1).map(String::as_str)
            }
        };
        if prefix_of(n, "method", 2) || prefix_of(n, "custommethod", 2) {
            if value.is_some_and(|m| !m.eq_ignore_ascii_case("GET")) {
                rule = max(rule, (ExternalWrite, "web request non-GET method"));
            }
        } else if prefix_of(n, "body", 1) || prefix_of(n, "form", 3) {
            rule = max(rule, (ExternalWrite, "web request sends a body"));
        } else if prefix_of(n, "infile", 2) {
            if let Some(file) = value {
                out.path(ctx, file, PathIntent::Read);
            }
            rule = max(rule, (ExternalWrite, "web request sends a file"));
        } else if prefix_of(n, "outfile", 2) {
            if let Some(file) = value {
                out.path(ctx, file, PathIntent::Write);
            }
        }
    }
    rule
}

// ---- files ----------------------------------------------------------------------------------

/// PowerShell cmdlets and aliases whose `-Param value` pairs must be skipped.
fn is_ps_style(name: &str) -> bool {
    name.contains('-')
        || matches!(
            name,
            "gci" | "gc" | "ri" | "ni" | "cpi" | "mi" | "rni" | "sls" | "ac" | "sl"
        )
}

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

const PS_PATH_PARAMS: &[&str] = &["path", "literalpath", "pspath", "filepath", "destination"];
const PS_SWITCHES: &[&str] = &[
    "recurse",
    "force",
    "file",
    "directory",
    "hidden",
    "readonly",
    "system",
    "name",
    "followsymlink",
    "raw",
    "wait",
    "asbytestream",
    "nonewline",
    "append",
    "noclobber",
    "passthru",
    "whatif",
    "confirm",
    "casesensitive",
    "simplematch",
    "list",
    "quiet",
    "notmatch",
    "allmatches",
    "verbose",
    "debug",
];

/// Positional arguments and named path parameters (`(param, value)`), skipping options.
/// `cmd_switches`: `/x` arguments are switches, not paths.
fn positionals<'a>(
    name: &str,
    args: &'a [String],
    cmd_switches: bool,
) -> (Vec<&'a str>, Vec<(String, &'a str)>) {
    let ps = is_ps_style(name);
    let mut pos = Vec::new();
    let mut named = Vec::new();
    let mut only_pos = false;
    let mut k = 0;
    while let Some(a) = args.get(k) {
        k += 1;
        if only_pos {
            pos.push(a.as_str());
            continue;
        }
        if a == "--" {
            only_pos = true;
            continue;
        }
        if ps {
            if let Some((n, attached)) = ps_param(a, false) {
                let value = match attached {
                    Some(v) => Some(v),
                    None if PS_SWITCHES.iter().any(|s| s.starts_with(n.as_str()))
                        && !PS_PATH_PARAMS.iter().any(|p| p.starts_with(n.as_str())) =>
                    {
                        continue
                    }
                    None => {
                        k += 1;
                        args.get(k - 1).map(String::as_str)
                    }
                };
                if PS_PATH_PARAMS.iter().any(|p| p.starts_with(n.as_str())) {
                    if let Some(v) = value {
                        named.push((n, v));
                    }
                }
                continue;
            }
        }
        if a.len() > 1 && a.starts_with('-') {
            continue;
        }
        if cmd_switches && cmd_switch_letters(a).is_some() {
            continue;
        }
        pos.push(a.as_str());
    }
    (pos, named)
}

fn cmd_switches_for(name: &str, ctx: &Ctx) -> bool {
    ctx.platform == Platform::Windows
        || matches!(
            name,
            "dir"
                | "type"
                | "more"
                | "tree"
                | "findstr"
                | "del"
                | "erase"
                | "rd"
                | "rmdir"
                | "copy"
                | "move"
                | "ren"
                | "rename"
                | "md"
        )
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

fn write_rule(name: &str, args: &[String], ctx: &mut Ctx, out: &mut Out) -> Rule {
    let (pos, named) = positionals(name, args, cmd_switches_for(name, ctx));
    for (_, v) in &named {
        out.path(ctx, v, PathIntent::Write);
    }
    match name {
        // The second positional is the value, not a path.
        "set-content" | "add-content" | "ac" | "out-file" => {
            if named.is_empty() {
                if let Some(p) = pos.first() {
                    out.path(ctx, p, PathIntent::Write);
                }
            }
        }
        "chmod" | "chown" => {
            for p in pos.iter().skip(1) {
                out.path(ctx, p, PathIntent::Write);
            }
        }
        // `ln target link`: the target is checked too (a hard link to an outside file).
        "ln" => {
            let last = pos.len().saturating_sub(1);
            for (j, p) in pos.iter().enumerate() {
                let intent = if j == last {
                    PathIntent::Write
                } else {
                    PathIntent::Read
                };
                out.path(ctx, p, intent);
            }
        }
        _ => {
            for p in &pos {
                out.path(ctx, p, PathIntent::Write);
            }
        }
    }
    (WorkspaceEdit, "workspace file edit")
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
    for script in scripts {
        let Some((writes, reads)) = sed_script(script) else {
            return (
                Unclassified,
                "sed script runs a command or is not understood",
            );
        };
        for w in &writes {
            out.path(ctx, w, PathIntent::Write);
        }
        for r in &reads {
            out.path(ctx, r, PathIntent::Read);
        }
    }
    if p.has(&["i", "in-place"]) {
        for f in files {
            out.path(ctx, f, PathIntent::Write);
        }
    }
    (Command, "sed")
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

fn read_rule(name: &str, args: &[String], ctx: &mut Ctx, out: &mut Out) -> Rule {
    if name == "tree" {
        let mut k = 0;
        while let Some(a) = args.get(k) {
            if a == "-o" {
                if let Some(file) = args.get(k + 1) {
                    out.path(ctx, file, PathIntent::Write);
                }
                return (Command, "tree -o writes a file");
            }
            k += 1;
        }
    }
    let (pos, named) = positionals(name, args, cmd_switches_for(name, ctx));
    for p in pos.iter().copied().chain(named.iter().map(|(_, v)| *v)) {
        out.path(ctx, p, PathIntent::Read);
    }
    (ReadOnly, "read-only command")
}

fn grep_rule(name: &str, args: &[String], ctx: &mut Ctx, out: &mut Out) -> Rule {
    if name == "rg" && args.iter().any(|a| a == "--pre" || a.starts_with("--pre=")) {
        return (Unclassified, "rg --pre runs a command");
    }
    const VALUE: &[&str] = &[
        "-e",
        "--regexp",
        "-f",
        "--file",
        "-m",
        "--max-count",
        "-A",
        "-B",
        "-C",
        "--context",
        "-g",
        "--glob",
        "-t",
        "--type",
        "-T",
        "--type-not",
        "--include",
        "--exclude",
        "--exclude-dir",
        "-d",
        "-D",
        "--color",
        "--colour",
        "-j",
        "--threads",
        "-M",
        "--max-columns",
        "--max-depth",
        "--sort",
        "--sortr",
        "-E",
        "--encoding",
    ];
    let mut explicit_pattern = false;
    let mut files: Vec<&str> = Vec::new();
    let mut k = 0;
    while let Some(a) = args.get(k) {
        k += 1;
        let lower = a.to_ascii_lowercase();
        if VALUE.contains(&a.as_str()) {
            let value = args.get(k).map(String::as_str);
            k += 1;
            if matches!(a.as_str(), "-e" | "--regexp" | "-f" | "--file") {
                explicit_pattern = true;
            }
            if matches!(a.as_str(), "-f" | "--file") {
                files.extend(value);
            }
            continue;
        }
        if lower.starts_with("--regexp=")
            || lower.starts_with("--file=")
            || lower == "-pattern"
            || lower.starts_with("/c:")
            || lower.starts_with("/g:")
        {
            explicit_pattern = true;
        }
        if let Some(f) = lower
            .strip_prefix("/g:")
            .or_else(|| lower.strip_prefix("/f:"))
        {
            files.push(&a[a.len() - f.len()..]);
        }
    }
    let (pos, named) = positionals(
        name,
        args,
        name == "findstr" || ctx.platform == Platform::Windows,
    );
    for f in files {
        out.path(ctx, f, PathIntent::Read);
    }
    // Values of `-e`/`-f` style options are in `pos` too: skip them by content.
    let mut skip_values: Vec<&str> = Vec::new();
    let mut j = 0;
    while let Some(a) = args.get(j) {
        j += 1;
        if VALUE.contains(&a.as_str()) {
            skip_values.extend(args.get(j).map(String::as_str));
            j += 1;
        }
    }
    let mut pos: Vec<&str> = pos
        .into_iter()
        .filter(|p| !skip_values.contains(p))
        .collect();
    if !explicit_pattern && !pos.is_empty() {
        pos.remove(0);
    }
    for p in pos.iter().copied().chain(named.iter().map(|(_, v)| *v)) {
        out.path(ctx, p, PathIntent::Read);
    }
    (ReadOnly, "search")
}

fn cd_rule(name: &str, args: &[String], ctx: &mut Ctx, out: &mut Out) -> Rule {
    if name == "popd" {
        return (Unclassified, "popd to an unknown directory");
    }
    let filtered: Vec<String> = args
        .iter()
        .filter(|a| !a.eq_ignore_ascii_case("/d"))
        .cloned()
        .collect();
    let (pos, named) = positionals(name, &filtered, false);
    let target = named.first().map(|(_, v)| *v).or(pos.first().copied());
    match target {
        None | Some("-") => (Unclassified, "cd to an unknown directory"),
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
                let mut ictx = ctx.child();
                ictx.stdin = false;
                let class = classify_argv(inner, &mut ictx, out);
                rule = max(rule, (class, "find -exec"));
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
    // start point is checked for containment like a glob directory, not as a delete target.
    let intent = if delete {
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
/// arguments, a script file, or SQL from standard input.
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
    (Command, "database client")
}
