//! Test helper (P7-3): a fake `gh` driven by a JSON script. Never shipped.
//!
//! It reads `fake-gh.json` next to its own executable and appends one JSON line per call to
//! `fake-gh.log` in the same directory:
//! `{"argv": [...], "env": {"GH_HOST": "..." | null, ...}, "env_names": [...], "rule": i | null}`.
//! Only the values of [`LOGGED_ENV`] are logged; every other variable is logged by name only.
//!
//! Script: `{"rules": [{"argv_prefix": [...], "contains": "...", "max_uses": n, "exit": 0,
//! "stdout": "...", "stdout_repeat": n, "stderr": "...", "sleep_ms": 0,
//! "touch_after_sleep": "file-name"}]}`. A rule matches when
//! the arguments start with `argv_prefix`, the arguments joined with spaces contain `contains`
//! (optional) and the rule was used fewer than `max_uses` times before (optional; counted from
//! the log). The first matching rule wins; no match exits with 99.

use std::io::Write;
use std::path::Path;
use std::time::Duration;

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

    write_log(&log_path, &argv, chosen);

    let Some(rule) = chosen.and_then(|i| rules.get(i)) else {
        eprintln!("fake gh: no rule matched");
        return 99;
    };
    if let Some(ms) = rule.get("sleep_ms").and_then(Value::as_u64) {
        std::thread::sleep(Duration::from_millis(ms));
    }
    // Proves the process was (not) killed during the sleep: only a survivor creates the file.
    if let Some(name) = rule.get("touch_after_sleep").and_then(Value::as_str) {
        let _ = std::fs::File::create(dir.join(name));
    }
    let stdout = rule.get("stdout").and_then(Value::as_str).unwrap_or("");
    let repeat = rule
        .get("stdout_repeat")
        .and_then(Value::as_u64)
        .unwrap_or(1);
    {
        let mut out = std::io::stdout().lock();
        for _ in 0..repeat {
            // The reader may stop early (output cap); a broken pipe is expected then.
            if out.write_all(stdout.as_bytes()).is_err() {
                break;
            }
        }
        let _ = out.flush();
    }
    if let Some(err) = rule.get("stderr").and_then(Value::as_str) {
        let _ = std::io::stderr().write_all(err.as_bytes());
    }
    rule.get("exit")
        .and_then(Value::as_i64)
        .and_then(|c| i32::try_from(c).ok())
        .unwrap_or(0)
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
        let _ = writeln!(f, "{line}");
    }
}
