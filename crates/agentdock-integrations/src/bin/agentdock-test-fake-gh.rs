//! Test helper (P7-3): a fake `gh` driven by a JSON script. Never shipped.
//!
//! It reads `fake-gh.json` next to its own executable and appends one JSON line per call to
//! `fake-gh.log` in the same directory:
//! `{"argv": [...], "env": {"GH_HOST": "..." | null, ...}, "env_names": [...], "rule": i | null}`.
//! Only the values of [`LOGGED_ENV`] are logged; every other variable is logged by name only.
//!
//! Script: `{"rules": [{"argv_prefix": [...], "contains": "...", "max_uses": n, "exit": 0,
//! "stdout": "...", "stderr": "...", "pid_tree": false, "sleep_ms": 0,
//! "touch_after_sleep": "file-name"}]}`. A rule matches when
//! the arguments start with `argv_prefix`, the arguments joined with spaces contain `contains`
//! (optional) and the rule was used fewer than `max_uses` times before (optional; counted from
//! the log). The first matching rule wins; no match exits with 99.
//!
//! `write_files` (P9-4): `{"file name": "content"}` is written into the directory that follows
//! `--dir` in the arguments (a stand-in for `gh release download`).
//!
//! `copy_self` (P9-4): a file name; the fake copies its own executable under that name into the
//! `--dir` directory (a stand-in installer that logs how it was started, see `write_files`).
//!
//! `copy_body_file` (P7-2b): a file name; the file named by `--body-file` is copied under that
//! name next to the fake's executable (what `gh pr create` would have sent).
//!
//! `crash: true` (P7-2b): the process ends like a crashed one (Unix: `SIGABRT`; Windows: the
//! status of an access violation) instead of with `exit`.
//!
//! `remove_self: true` (P7-2b): the executable is renamed away, so the next `gh` cannot start.
//! (Renamed, not deleted: Windows refuses to delete a running executable.)
//!
//! `wait_for_file` (P7-2b): a file name; after logging the call, the process answers only once
//! that file exists next to its executable (a slow answer the test ends itself).
//!
//! `pid_tree: true` (P7-3 review round 3: the kill is proved by observable state, not by a
//! time window): as soon as the rule is chosen, before logging or anything else, the process
//! writes `started.pid`, then starts a grandchild (itself with [`GRANDCHILD_ARG`]) that writes
//! `grandchild.pid` and sleeps [`GRANDCHILD_SLEEP`]. A pid file holds `<pid> <start token>`
//! (Linux: the start time from `/proc/self/stat`, so a reused pid is recognised; elsewhere `0`)
//! and is written to a temporary name and renamed, so it is never read half-written.

use std::io::Write;
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

/// First argument that makes this binary act as the grandchild of a `pid_tree` rule.
const GRANDCHILD_ARG: &str = "__agentdock_fake_gh_grandchild";
const GRANDCHILD_SLEEP: Duration = Duration::from_secs(120);
/// Bound of `wait_for_file`: a failed test leaves no process behind for good.
const WAIT_FOR_FILE: Duration = Duration::from_secs(300);

use serde_json::{json, Map, Value};

/// Variables whose values the log records (test values only; never real secrets).
const LOGGED_ENV: &[&str] = &[
    "GH_HOST",
    "GH_REPO",
    "GH_TOKEN",
    "GITHUB_TOKEN",
    "GH_ENTERPRISE_TOKEN",
    "GITHUB_ENTERPRISE_TOKEN",
    "GH_CONFIG_DIR",
    "GH_PROMPT_DISABLED",
    "GH_NO_UPDATE_NOTIFIER",
    "GH_PAGER",
    "NO_COLOR",
    "GIT_TERMINAL_PROMPT",
    "GIT_WORK_TREE",
    "HOME",
    "USERPROFILE",
];

fn main() {
    std::process::exit(run());
}

fn run() -> i32 {
    let Ok(exe) = std::env::current_exe() else {
        return 98;
    };
    let Some(dir) = exe.parent() else {
        return 98;
    };
    let argv: Vec<String> = std::env::args_os()
        .skip(1)
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    if argv.first().map(String::as_str) == Some(GRANDCHILD_ARG) {
        write_pid_file(dir, "grandchild.pid");
        std::thread::sleep(GRANDCHILD_SLEEP);
        return 0;
    }
    let Some(script) = std::fs::read_to_string(dir.join("fake-gh.json"))
        .ok()
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
    else {
        return 98;
    };
    let rules = script
        .get("rules")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let log_path = dir.join("fake-gh.log");
    let previous = std::fs::read_to_string(&log_path).unwrap_or_default();
    let joined = argv.join(" ");

    let chosen = rules
        .iter()
        .enumerate()
        .find(|(i, rule)| matches(rule, *i, &argv, &joined, &previous))
        .map(|(i, _)| i);
    let rule = chosen.and_then(|i| rules.get(i));
    if rule
        .and_then(|r| r.get("pid_tree"))
        .and_then(Value::as_bool)
        == Some(true)
    {
        write_pid_file(dir, "started.pid");
        if !spawn_grandchild(&exe) {
            return 97;
        }
    }

    write_log(&log_path, &argv, chosen);

    let Some(rule) = rule else {
        eprintln!("fake gh: no rule matched");
        return 99;
    };
    if let Some(ms) = rule.get("sleep_ms").and_then(Value::as_u64) {
        std::thread::sleep(Duration::from_millis(ms));
    }
    if let Some(name) = rule.get("wait_for_file").and_then(Value::as_str) {
        let deadline = std::time::Instant::now() + WAIT_FOR_FILE;
        while !dir.join(name).exists() {
            if std::time::Instant::now() >= deadline {
                return 95;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    // Proves the process was (not) killed during the sleep: only a survivor creates the file.
    if let Some(name) = rule.get("touch_after_sleep").and_then(Value::as_str) {
        let _ = std::fs::File::create(dir.join(name));
    }
    // P9-4: `gh release download` stand-in: writes `{"name": "content"}` into the `--dir` value.
    if let (Some(files), Some(target)) = (
        rule.get("write_files").and_then(Value::as_object),
        argv.iter()
            .position(|a| a == "--dir")
            .and_then(|i| argv.get(i + 1)),
    ) {
        for (name, content) in files {
            let _ = std::fs::write(
                Path::new(target).join(name),
                content.as_str().unwrap_or_default(),
            );
        }
    }
    if let (Some(name), Some(target)) = (
        rule.get("copy_self").and_then(Value::as_str),
        argv.iter()
            .position(|a| a == "--dir")
            .and_then(|i| argv.get(i + 1)),
    ) {
        let _ = std::fs::copy(&exe, Path::new(target).join(name));
    }
    if let (Some(name), Some(body)) = (
        rule.get("copy_body_file").and_then(Value::as_str),
        argv.iter()
            .position(|a| a == "--body-file")
            .and_then(|i| argv.get(i + 1)),
    ) {
        let _ = std::fs::copy(body, dir.join(name));
    }
    if rule.get("remove_self").and_then(Value::as_bool) == Some(true)
        && std::fs::rename(&exe, dir.join("removed-gh")).is_err()
    {
        return 96;
    }
    let stdout = rule.get("stdout").and_then(Value::as_str).unwrap_or("");
    {
        let mut out = std::io::stdout().lock();
        // The reader may stop early (output cap); a broken pipe is expected then.
        let _ = out.write_all(stdout.as_bytes());
        let _ = out.flush();
    }
    if let Some(err) = rule.get("stderr").and_then(Value::as_str) {
        let _ = std::io::stderr().write_all(err.as_bytes());
    }
    if rule.get("crash").and_then(Value::as_bool) == Some(true) {
        crash();
    }
    rule.get("exit")
        .and_then(Value::as_i64)
        .and_then(|c| i32::try_from(c).ok())
        .unwrap_or(0)
}

#[cfg(windows)]
fn crash() -> ! {
    const STATUS_ACCESS_VIOLATION: u32 = 0xC000_0005;
    std::process::exit(STATUS_ACCESS_VIOLATION as i32)
}

#[cfg(not(windows))]
fn crash() -> ! {
    std::process::abort()
}

fn matches(rule: &Value, index: usize, argv: &[String], joined: &str, previous: &str) -> bool {
    let prefix: Vec<&str> = rule
        .get("argv_prefix")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    if argv.len() < prefix.len() || argv.iter().zip(&prefix).any(|(a, p)| a != p) {
        return false;
    }
    if let Some(c) = rule.get("contains").and_then(Value::as_str) {
        if !joined.contains(c) {
            return false;
        }
    }
    if let Some(max) = rule.get("max_uses").and_then(Value::as_u64) {
        let used = previous
            .lines()
            .filter_map(|l| serde_json::from_str::<Value>(l).ok())
            .filter(|v| v.get("rule").and_then(Value::as_u64) == Some(index as u64))
            .count() as u64;
        if used >= max {
            return false;
        }
    }
    true
}

/// Starts this binary again as a grandchild of the caller's process. No stdio is inherited, so
/// it holds none of the parent's pipes; on Windows without a console window (the parent runs
/// with `CREATE_NO_WINDOW`, so a console child would open a new window).
fn spawn_grandchild(exe: &Path) -> bool {
    let mut cmd = std::process::Command::new(exe);
    cmd.arg(GRANDCHILD_ARG)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    // The handle is dropped without waiting: the grandchild outlives this process unless the
    // whole tree is killed.
    cmd.spawn().is_ok()
}

/// `<pid> <start token>`, written to a temporary file and renamed into place.
fn write_pid_file(dir: &Path, name: &str) {
    let tmp = dir.join(format!("{name}.{}.tmp", std::process::id()));
    let content = format!("{} {}\n", std::process::id(), start_token());
    if std::fs::write(&tmp, content).is_ok() {
        let _ = std::fs::rename(&tmp, dir.join(name));
    }
}

/// Linux: field 22 (start time in clock ticks) of `/proc/self/stat`; `0` elsewhere.
fn start_token() -> String {
    std::fs::read_to_string("/proc/self/stat")
        .ok()
        .and_then(|s| {
            let after = s.rsplit_once(')')?.1;
            // Fields after the command name start at field 3 (state); field 22 is index 19.
            after.split_whitespace().nth(19).map(str::to_string)
        })
        .unwrap_or_else(|| "0".to_string())
}

fn write_log(path: &Path, argv: &[String], rule: Option<usize>) {
    let mut env = Map::new();
    for name in LOGGED_ENV {
        let value = std::env::var(name).ok().map_or(Value::Null, Value::String);
        env.insert((*name).to_string(), value);
    }
    let mut names: Vec<String> = std::env::vars_os()
        .map(|(k, _)| k.to_string_lossy().into_owned())
        .collect();
    names.sort();
    let line = json!({ "argv": argv, "env": env, "env_names": names, "rule": rule });
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        // One write: a test that polls the log never reads half a line.
        let _ = f.write_all(format!("{line}\n").as_bytes());
    }
}
