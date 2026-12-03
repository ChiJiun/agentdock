//! Per-command rules (P4-2 section 5 step 4). Anything incomplete errs toward the stricter
//! class; an option a wrapper or shell does not know makes the command `unclassified`, because
//! the command it would run cannot be located.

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

/// The class an environment assignment (`NAME=value cmd`, `env NAME=value`, `export`) adds:
/// variables that make programs run or load other code are `unclassified`; other `GIT_*`,
/// `GH_*` and `GITHUB_*` variables change what git or gh does and are at least `command`.
/// Names are compared case-insensitively (Windows environment names are).
fn assignment_rule(word: &str) -> Option<Rule> {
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
    ];
    if !is_assignment(word) {
        return None;
    }
    let name = word
        .split('=')
        .next()
        .unwrap_or_default()
        .to_ascii_uppercase();
    let runs = LOADS_CODE.contains(&name.as_str())
        || name.starts_with("LD_")
        || name.starts_with("DYLD_")
        || name.starts_with("GIT_CONFIG_")
        || ["_COMMAND", "PAGER", "EDITOR", "VISUAL", "ASKPASS"]
            .iter()
            .any(|s| name.ends_with(s));
    if runs {
        Some((Unclassified, "environment variable that runs or loads code"))
    } else if ["GIT_", "GH_", "GITHUB_"]
        .iter()
        .any(|p| name.starts_with(p))
    {
        Some((Command, "environment variable that changes git or gh"))
    } else {
        None
    }
}

/// Wrappers whose options or command syntax are not modelled: what they run is not recovered.
const OPAQUE_WRAPPERS: &[&str] = &[
    "watch", "ionice", "flock", "taskset", "script", "ssh", "chroot", "nsenter", "unshare",
    "runuser", "chrt", "prlimit", "sg",
];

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
        // `NAME=value cmd`: the assignment applies to `cmd` only, which is what runs.
        if is_assignment(first) {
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
fn declare_rule(args: &[String]) -> Rule {
    args.iter()
        .filter_map(|a| assignment_rule(a))
        .fold((ReadOnly, "variable assignment"), max)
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
    match name {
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
        "set" if ctx.dialect == Dialect::Cmd => declare_rule(args),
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
    if stdin || k >= args.len() {
        return (Unclassified, "shell reads commands from standard input");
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

/// A short option letter in any cluster (`-fd` has `f` and `d`).
fn has_short(args: &[String], letters: &[char]) -> bool {
    args.iter()
        .filter_map(|a| cluster(a))
        .any(|c| c.contains(letters))
}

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
    let first_pos = || {
        rest.iter()
            .find(|a| !a.starts_with('-'))
            .map(String::as_str)
    };
    // Options that make git run another program.
    if has_long(
        rest,
        &["--upload-pack", "--receive-pack", "--exec", "--extcmd"],
    ) {
        return (Unclassified, "git option that runs a program");
    }
    match sub.as_str() {
        "push" => git_push(rest),
        "branch" => git_branch(rest),
        "clone" if has_short(rest, &['u', 'c']) || has_long(rest, &["--config", "--template"]) => {
            (Unclassified, "git clone option that runs a program")
        }
        "rebase" if has_short(rest, &['x']) => (Unclassified, "git rebase --exec"),
        "difftool" | "mergetool" if has_short(rest, &['x']) => {
            (Unclassified, "git difftool --extcmd")
        }
        "bisect" if first_pos() == Some("run") => (Unclassified, "git bisect run"),
        "submodule" if rest.iter().any(|a| a == "foreach") => {
            (Unclassified, "git submodule foreach")
        }
        "grep" if has_short(rest, &['O']) || has_long(rest, &["--open-files-in-pager"]) => {
            (Unclassified, "git grep runs a pager program")
        }
        "tag" => {
            if has_long(rest, &["--delete"]) || has_short(rest, &['d']) {
                (BranchDelete, "git tag -d")
            } else if has_long(rest, &["--force"]) || has_short(rest, &['f']) {
                (DestructiveCommand, "git tag --force")
            } else if first_pos().is_none() || has(rest, &["-l", "--list"]) {
                (ReadOnly, "git tag list")
            } else {
                (Command, "git tag create")
            }
        }
        "update-ref" => {
            if has(rest, &["-d"]) {
                (BranchDelete, "git update-ref -d")
            } else {
                (DestructiveCommand, "git update-ref")
            }
        }
        "worktree" => match first_pos() {
            Some("remove" | "prune") => (WorktreeRemove, "git worktree remove"),
            Some("list") => (ReadOnly, "git worktree list"),
            _ => (Command, "git worktree"),
        },
        "reset" if has_long(rest, &["--hard"]) => (DestructiveCommand, "git reset --hard"),
        "clean" => {
            if has_long(rest, &["--force"]) || has_short(rest, &['f']) {
                (DestructiveCommand, "git clean -f")
            } else {
                (Command, "git clean")
            }
        }
        "checkout" => {
            if has(rest, &["--", "."])
                || has_short(rest, &['f', 'B'])
                || has_long(rest, &["--force"])
            {
                (DestructiveCommand, "git checkout discards changes")
            } else {
                (Command, "git checkout")
            }
        }
        "switch" => {
            if has_short(rest, &['f', 'C'])
                || has_long(rest, &["--discard-changes", "--force", "--force-create"])
            {
                (DestructiveCommand, "git switch discards changes")
            } else {
                (Command, "git switch")
            }
        }
        "restore" => {
            let staged = has_short(rest, &['S']) || has_long(rest, &["--staged"]);
            let worktree = has_short(rest, &['W']) || has_long(rest, &["--worktree"]);
            if staged && !worktree {
                (Command, "git restore --staged")
            } else {
                (DestructiveCommand, "git restore discards changes")
            }
        }
        "stash" => match first_pos() {
            Some("drop" | "clear") => (DestructiveCommand, "git stash drop"),
            Some("list" | "show") => (ReadOnly, "git stash list"),
            _ => (Command, "git stash"),
        },
        "filter-branch" | "filter-repo" => (DestructiveCommand, "git history rewrite"),
        "reflog" => match first_pos() {
            Some("expire" | "delete") => (DestructiveCommand, "git reflog expire"),
            _ => (ReadOnly, "git reflog"),
        },
        "prune" => (DestructiveCommand, "git prune"),
        "config" => git_config(rest),
        "remote" => match first_pos() {
            None | Some("show" | "get-url") => (ReadOnly, "git remote read"),
            Some("prune" | "update") => (Command, "git remote prune"),
            Some(_) => (ConfigWrite, "git remote change"),
        },
        "fetch" => {
            if has(rest, &["-f", "--force"]) || rest.iter().any(|a| a.starts_with('+')) {
                (Command, "git fetch --force")
            } else {
                (ReadOnly, "git fetch")
            }
        }
        "status" | "log" | "diff" | "show" | "rev-parse" | "ls-files" | "blame" | "grep"
        | "describe" | "ls-tree" | "cat-file" | "rev-list" | "merge-base" | "show-ref"
        | "for-each-ref" | "shortlog" => {
            let mut rule = (ReadOnly, "git read");
            for (j, a) in rest.iter().enumerate() {
                // `--ou` and longer: `--o` alone is ambiguous with `--oneline` and the like.
                let name_len = a.split_once('=').map_or(a.len(), |(n, _)| n.len());
                let target = if !long_opt(a, "--output") || name_len < 4 {
                    None
                } else {
                    match a.split_once('=') {
                        Some((_, v)) => Some(v),
                        None => rest.get(j + 1).map(String::as_str),
                    }
                };
                if let Some(t) = target {
                    out.path(ctx, t, PathIntent::Write);
                    rule = (Command, "git --output writes a file");
                }
            }
            rule
        }
        "reset" => (Command, "git reset"),
        s if GIT_KNOWN.contains(&s) => (Command, "git command"),
        _ => (Unclassified, "unknown git subcommand (may be an alias)"),
    }
}

fn git_push(args: &[String]) -> Rule {
    let mut rule = (GitPush, "git push");
    let mut k = 0;
    let mut positional_only = false;
    while let Some(a) = args.get(k) {
        k += 1;
        if !positional_only && a.starts_with('-') && a.len() > 1 {
            match a.as_str() {
                "--" => positional_only = true,
                "-o" => k += 1,
                s if s.starts_with("--") => {
                    let forces = [
                        "--force",
                        "--force-with-lease",
                        "--force-if-includes",
                        "--mirror",
                    ];
                    if forces.iter().any(|f| long_opt(s, f)) {
                        rule = max(rule, (ForcePush, "git push --force"));
                    }
                    if long_opt(s, "--delete") || long_opt(s, "--prune") {
                        rule = max(rule, (BranchDelete, "git push --delete"));
                    }
                    if long_opt(s, "--receive-pack") || long_opt(s, "--exec") {
                        return (Unclassified, "git push with a custom receive-pack");
                    }
                    // `--repo x`, `--push-option x` (abbreviated too) take the next argument.
                    if !s.contains('=') && (long_opt(s, "--repo") || long_opt(s, "--push-option")) {
                        k += 1;
                    }
                }
                s => {
                    for ch in s[1..].chars() {
                        match ch {
                            'f' => rule = max(rule, (ForcePush, "git push --force")),
                            'd' => rule = max(rule, (BranchDelete, "git push --delete")),
                            'o' => {
                                if s.ends_with('o') {
                                    k += 1;
                                }
                                break;
                            }
                            _ => {}
                        }
                    }
                }
            }
            continue;
        }
        if a.starts_with('+') {
            rule = max(rule, (ForcePush, "git push +refspec"));
        } else if a.starts_with(':') {
            rule = max(rule, (BranchDelete, "git push :refspec"));
        }
    }
    rule
}

fn git_branch(args: &[String]) -> Rule {
    let clusters: Vec<&str> = args.iter().filter_map(|a| cluster(a)).collect();
    let any = |chars: &[char]| clusters.iter().any(|c| c.contains(chars));
    if has_long(args, &["--delete"]) || any(&['d', 'D']) {
        return (BranchDelete, "git branch -d");
    }
    if has_long(args, &["--force"]) || any(&['f', 'M', 'C']) {
        return (DestructiveCommand, "git branch --force");
    }
    let modifies = any(&['m', 'c', 'u', 't'])
        || args.iter().any(|a| {
            [
                "--move",
                "--copy",
                "--set-upstream-to",
                "--unset-upstream",
                "--edit-description",
                "--track",
                "--no-track",
                "--create-reflog",
            ]
            .iter()
            .any(|f| a.starts_with(f) || long_opt(a, f))
        });
    if modifies {
        return (Command, "git branch change");
    }
    let lists = any(&['a', 'r', 'l', 'v'])
        || args.iter().any(|a| {
            [
                "--list",
                "--all",
                "--remotes",
                "--contains",
                "--no-contains",
                "--merged",
                "--no-merged",
                "--points-at",
                "--show-current",
                "--format",
                "--sort",
            ]
            .iter()
            .any(|f| a.starts_with(f))
        });
    let creates = args.iter().any(|a| !a.starts_with('-'));
    if creates && !lists {
        (Command, "git branch create")
    } else {
        (ReadOnly, "git branch list")
    }
}

fn git_config(args: &[String]) -> Rule {
    const WRITES: &[&str] = &[
        "--unset",
        "--unset-all",
        "--add",
        "--replace-all",
        "--rename-section",
        "--remove-section",
        "-e",
        "--edit",
    ];
    const READS: &[&str] = &[
        "--get",
        "--get-all",
        "--get-regexp",
        "--get-urlmatch",
        "--get-color",
        "--get-colorbool",
        "--list",
        "-l",
    ];
    const VALUE: &[&str] = &["-f", "--file", "--blob", "--type", "--default", "--comment"];
    let mut first = None;
    let mut k = 0;
    while let Some(a) = args.get(k) {
        if VALUE.contains(&a.as_str()) {
            k += 2;
            continue;
        }
        if !a.starts_with('-') {
            first = Some(a.as_str());
            break;
        }
        k += 1;
    }
    let writes = has(args, WRITES)
        || matches!(
            first,
            Some("set" | "unset" | "rename-section" | "remove-section" | "edit")
        );
    let reads = has(args, READS) || matches!(first, Some("get" | "list"));
    if !writes && reads {
        (ReadOnly, "git config read")
    } else {
        (ConfigWrite, "git config write")
    }
}

// ---- GitHub CLI -----------------------------------------------------------------------------

fn gh_rule(args: &[String], ctx: &mut Ctx, out: &mut Out) -> Rule {
    let mut pos: Vec<&str> = Vec::new();
    let mut k = 0;
    while let Some(a) = args.get(k) {
        k += 1;
        if pos.len() >= 2 {
            break;
        }
        if a == "-R" || a == "--repo" || a == "--hostname" {
            k += 1;
        } else if !a.starts_with('-') {
            pos.push(a);
        }
    }
    let (group, cmd) = (pos.first().copied(), pos.get(1).copied());
    let read = (ReadOnly, "gh read");
    match (group, cmd) {
        (None, _) => (ReadOnly, "gh help"),
        (Some("pr"), Some("merge")) => (PrMerge, "gh pr merge"),
        (Some("pr"), Some("view" | "list" | "checks" | "diff" | "status")) => read,
        (Some("pr"), Some("checkout")) => (Command, "gh pr checkout"),
        (Some("pr"), _) => (PrWrite, "gh pr write"),
        (Some("issue"), Some("view" | "list" | "status")) => read,
        (Some("issue"), Some("delete")) => (DestructiveCommand, "gh issue delete"),
        (Some("issue"), _) => (PrWrite, "gh issue write"),
        (Some("repo"), Some("delete")) => (DestructiveCommand, "gh repo delete"),
        (Some("repo"), Some("view" | "list")) => read,
        (Some("repo"), Some("clone")) => (Command, "gh repo clone"),
        (Some("release"), Some("delete" | "delete-asset")) => {
            (DestructiveCommand, "gh release delete")
        }
        (Some("release"), Some("view" | "list")) => read,
        (Some("release" | "run"), Some("download")) => (Command, "gh download"),
        (Some("run"), Some("view" | "list" | "watch")) => read,
        (Some("run"), Some("delete")) => (DestructiveCommand, "gh run delete"),
        (Some("workflow"), Some("view" | "list")) => read,
        (Some("api"), _) => gh_api(
            &args[args.iter().position(|a| a == "api").map_or(0, |p| p + 1)..],
            ctx,
            out,
        ),
        (Some("search" | "status" | "help" | "version" | "completion"), _) => read,
        (Some("browse"), _) => (Command, "gh browse"),
        (Some("auth"), Some("status")) => read,
        (Some("auth"), _) => (ConfigWrite, "gh auth"),
        (Some("extension" | "ext"), Some("exec")) => (Unclassified, "gh extension exec"),
        (
            Some("config" | "alias" | "extension" | "ext"),
            Some("get" | "list" | "search" | "browse"),
        ) => read,
        (Some("config" | "alias" | "extension" | "ext"), _) => (ConfigWrite, "gh configuration"),
        (
            Some(
                "label" | "secret" | "variable" | "gist" | "cache" | "ruleset" | "project"
                | "codespace" | "org" | "ssh-key" | "gpg-key" | "attestation",
            ),
            Some("view" | "list"),
        ) => read,
        (
            Some(
                "release" | "run" | "workflow" | "repo" | "label" | "secret" | "variable" | "gist"
                | "cache" | "ruleset" | "project" | "codespace" | "org" | "ssh-key" | "gpg-key"
                | "attestation",
            ),
            _,
        ) => (ExternalWrite, "gh write"),
        _ => (
            Unclassified,
            "unknown gh command (may be an alias or extension)",
        ),
    }
}

/// `gh api` (APR-8): a method other than GET, any field or `--input` writes (gh defaults to POST
/// once a field is given); `graphql` writes when the query contains `mutation` or cannot be seen.
fn gh_api(args: &[String], ctx: &mut Ctx, out: &mut Out) -> Rule {
    let mut method: Option<&str> = None;
    let mut fields: Vec<&str> = Vec::new();
    let mut input = false;
    let mut endpoint: Option<&str> = None;
    let mut k = 0;
    while let Some(a) = args.get(k) {
        k += 1;
        let next = args.get(k).map(String::as_str);
        match a.as_str() {
            "-X" | "--method" => {
                method = next;
                k += 1;
            }
            "-f" | "-F" | "--field" | "--raw-field" => {
                fields.extend(next);
                k += 1;
            }
            "--input" => {
                input = true;
                if let Some(file) = next {
                    out.path(ctx, file, PathIntent::Read);
                }
                k += 1;
            }
            "-H" | "--header" | "-q" | "--jq" | "-t" | "--template" | "--hostname" | "-p"
            | "--preview" | "--cache" | "-R" | "--repo" => k += 1,
            s if s.starts_with("--method=") => method = s.split_once('=').map(|(_, v)| v),
            s if s.starts_with("--field=") || s.starts_with("--raw-field=") => {
                fields.extend(s.split_once('=').map(|(_, v)| v));
            }
            s if s.starts_with("--input=") => input = true,
            s if s.starts_with("-X") => method = Some(&s[2..]),
            s if s.starts_with("-f") || s.starts_with("-F") => fields.push(&s[2..]),
            s if s.starts_with('-') => {}
            s => {
                if endpoint.is_none() {
                    endpoint = Some(s);
                }
            }
        }
    }
    for f in &fields {
        if let Some((_, value)) = f.split_once('=') {
            if let Some(file) = value.strip_prefix('@') {
                out.path(ctx, file, PathIntent::Read);
            }
        }
    }
    if endpoint == Some("graphql") {
        let queries: Vec<&str> = fields
            .iter()
            .filter_map(|f| f.split_once('='))
            .filter(|(key, _)| *key == "query")
            .map(|(_, v)| v)
            .collect();
        if input || queries.is_empty() || queries.iter().any(|q| q.starts_with('@')) {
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
    let writes =
        method.is_some_and(|m| !m.eq_ignore_ascii_case("GET")) || !fields.is_empty() || input;
    if writes {
        let m = method.unwrap_or("POST").to_ascii_uppercase();
        let ep = endpoint.unwrap_or_default().trim_start_matches('/');
        let parts: Vec<&str> = ep.split('/').collect();
        if parts.contains(&"pulls") && parts.last() == Some(&"merge") {
            return (PrMerge, "gh api merges a pull request");
        }
        if ep.contains("git/refs") {
            if m == "DELETE" {
                return (BranchDelete, "gh api deletes a ref");
            }
            if fields.iter().any(|f| f.eq_ignore_ascii_case("force=true")) {
                return (ForcePush, "gh api forces a ref update");
            }
        }
    }
    if method.is_some_and(|m| !m.eq_ignore_ascii_case("GET")) {
        return (ExternalWrite, "gh api non-GET method");
    }
    if !fields.is_empty() || input {
        return (ExternalWrite, "gh api with fields");
    }
    (ReadOnly, "gh api GET")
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

fn delete_rule(name: &str, args: &[String], ctx: &mut Ctx, out: &mut Out) -> Rule {
    let posix = matches!(name, "rm" | "unlink" | "rmdir");
    let ps = matches!(
        name,
        "remove-item" | "ri" | "del" | "erase" | "rd" | "rmdir" | "rm"
    );
    let cmd = matches!(name, "del" | "erase" | "rd" | "rmdir");
    let mut destructive = name == "rimraf";
    for a in args {
        if posix {
            if let Some(c) = cluster(a) {
                if c.chars().all(|ch| ch.is_ascii_alphabetic()) && c.contains(['r', 'R', 'f']) {
                    destructive = true;
                }
            }
            if ["--recursive", "--force", "--no-preserve-root"]
                .iter()
                .any(|f| long_opt(a, f))
            {
                destructive = true;
            }
        }
        if ps {
            if let Some((n, _)) = ps_param(a, false) {
                if prefix_of(&n, "recurse", 1) || prefix_of(&n, "force", 2) {
                    destructive = true;
                }
            }
        }
        if cmd {
            if let Some(letters) = cmd_switch_letters(a) {
                if letters.contains(['s', 'q']) {
                    destructive = true;
                }
            }
        }
    }
    let (pos, named) = positionals(name, args, cmd || ctx.platform == Platform::Windows);
    for p in pos.iter().copied().chain(named.iter().map(|(_, v)| *v)) {
        if has_glob(p) {
            destructive = true;
        }
        out.path(ctx, p, PathIntent::Delete);
    }
    if destructive {
        (DestructiveCommand, "recursive, forced or wildcard delete")
    } else {
        (WorkspaceEdit, "delete file")
    }
}

/// The value of `-t DIR`, `-tDIR`, `-rt DIR` or `--target-directory[=]DIR` (abbreviations too).
fn target_directory(args: &[String]) -> Option<&str> {
    let mut k = 0;
    while let Some(a) = args.get(k) {
        k += 1;
        if a == "--" {
            break;
        }
        if long_opt(a, "--target-directory") {
            return match a.split_once('=') {
                Some((_, v)) => Some(v),
                None => args.get(k).map(String::as_str),
            };
        }
        if let Some(c) = cluster(a) {
            if let Some(idx) = c.find('t') {
                let rest = &c[idx + 1..];
                return if rest.is_empty() {
                    args.get(k).map(String::as_str)
                } else {
                    Some(rest)
                };
            }
        }
    }
    None
}

fn copy_move_rule(
    name: &str,
    args: &[String],
    ctx: &mut Ctx,
    out: &mut Out,
    source: PathIntent,
) -> Rule {
    let (pos, named) = positionals(name, args, cmd_switches_for(name, ctx));
    for (n, v) in &named {
        let intent = if "destination".starts_with(n.as_str()) {
            PathIntent::Write
        } else {
            source
        };
        out.path(ctx, v, intent);
    }
    // GNU `-t DIR` / `--target-directory=DIR`: every positional is a source.
    let target = if matches!(name, "cp" | "mv") {
        target_directory(args)
    } else {
        None
    };
    if let Some(t) = target {
        out.path(ctx, t, PathIntent::Write);
    }
    let pos: Vec<&str> = pos.into_iter().filter(|p| Some(*p) != target).collect();
    let last = pos.len().saturating_sub(1);
    for (j, p) in pos.iter().enumerate() {
        let intent = if target.is_none() && j == last && (pos.len() > 1 || !named.is_empty()) {
            PathIntent::Write
        } else {
            source
        };
        out.path(ctx, p, intent);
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

/// `sed`: `-i` writes the input files; the script is read for the `e` command and `s///e` flag
/// (run a command: `unclassified`), `w` (write a file) and `r` (read a file). A script file or
/// a script this reader does not understand is `unclassified`.
fn sed_rule(args: &[String], ctx: &mut Ctx, out: &mut Out) -> Rule {
    let mut scripts: Vec<&str> = Vec::new();
    let mut script_file = false;
    let mut in_place = false;
    let mut files: Vec<&str> = Vec::new();
    let mut only_files = false;
    let mut k = 0;
    while let Some(a) = args.get(k) {
        k += 1;
        if only_files || !a.starts_with('-') || a == "-" {
            files.push(a);
            continue;
        }
        if a == "--" {
            only_files = true;
            continue;
        }
        if a.starts_with("--") {
            let value_taking = ["--expression", "--file", "--line-length"]
                .iter()
                .any(|f| long_opt(a, f));
            let value = match a.split_once('=') {
                Some((_, v)) => Some(v),
                None if value_taking => {
                    k += 1;
                    args.get(k - 1).map(String::as_str)
                }
                None => None,
            };
            if long_opt(a, "--expression") {
                scripts.extend(value);
            } else if long_opt(a, "--file") {
                script_file = true;
            } else if long_opt(a, "--in-place") {
                in_place = true;
            }
            continue;
        }
        let c = &a[1..];
        for (idx, ch) in c.char_indices() {
            match ch {
                'e' | 'f' | 'l' => {
                    let rest = &c[idx + 1..];
                    let value = if rest.is_empty() {
                        k += 1;
                        args.get(k - 1).map(String::as_str)
                    } else {
                        Some(rest)
                    };
                    match ch {
                        'e' => scripts.extend(value),
                        'f' => script_file = true,
                        _ => {}
                    }
                    break;
                }
                // `-i[SUFFIX]`
                'i' => {
                    in_place = true;
                    break;
                }
                _ => {}
            }
        }
    }
    if script_file {
        return (Unclassified, "sed script from a file");
    }
    if scripts.is_empty() && !files.is_empty() {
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
    if in_place {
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

fn find_rule(args: &[String], ctx: &mut Ctx, out: &mut Out) -> Rule {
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
        if a.starts_with('-') || a == "(" || a == "!" || a == ")" {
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
                let end = args[k..]
                    .iter()
                    .position(|x| x == ";" || x == "+")
                    .map_or(args.len(), |p| k + p);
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
                rule = max(rule, (Command, "find writes a file"));
            }
            _ => {}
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
