//! P3-12 PR 1: launch rules, terms confirmation and connection test of the Antigravity CLI
//! (`agy acp`). The real `agy` is never started; the connection tests run the mock agent.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::path::{Path, PathBuf};
use std::time::Duration;

use agentdock_acp::adapters::{
    connection_test, launch_preview, AdapterReport, ProbeFailure, ProbeStage,
    ANTIGRAVITY_TERMS_VERSION,
};
use agentdock_acp::{
    load_adapter_file, save_adapter_file, AdapterConfig, AdapterError, AdapterFile, Launch,
};
use agentdock_core::redact::Redactor;
use common::{mock_agent, TempDir};
use serde_json::json;

fn config(id: &str, program: impl Into<PathBuf>, mode: Option<&str>) -> AdapterConfig {
    AdapterConfig {
        id: id.into(),
        label: "Antigravity CLI".into(),
        launch: Launch::Executable {
            program: program.into(),
        },
        args: vec!["acp".into()],
        auth_env_names: vec![],
        extra_env: vec![],
        permission_mode: mode.map(str::to_owned),
        client_fs: false,
        terms_ack_version: None,
    }
}

/// An empty file `name` in `dir` (with the platform's executable suffix).
fn program(dir: &Path, name: &str) -> PathBuf {
    let path = dir.join(format!("{name}{}", std::env::consts::EXE_SUFFIX));
    std::fs::write(&path, "").unwrap();
    path
}

fn file(adapters: Vec<AdapterConfig>) -> AdapterFile {
    AdapterFile {
        version: 1,
        adapters,
    }
}

const FIRST_ARG_FIXED: AdapterError = AdapterError::FirstArgFixed { required: "acp" };

const MODE_FIXED: AdapterError = AdapterError::ModeFixed {
    required: "default",
};

#[test]
fn mode_other_than_default_rejected() {
    let dir = TempDir::new("agy-mode");
    let agy = program(dir.path(), "agy");
    let target = dir.path().join("adapters.json");
    for id in ["antigravity", "antigravity-2"] {
        for mode in [None, Some("auto"), Some("Default"), Some("plan")] {
            let bad = config(id, &agy, mode);
            assert_eq!(bad.validate(), Err(MODE_FIXED), "{id} {mode:?}");
            assert_eq!(launch_preview(&bad), Err(MODE_FIXED), "{id} {mode:?}");
            assert_eq!(
                save_adapter_file(&target, &file(vec![bad])),
                Err(MODE_FIXED)
            );
            assert!(!target.exists());
        }
        let good = config(id, &agy, Some("default"));
        assert_eq!(good.validate(), Ok(()), "{id}");
    }
    // Two installs can be saved side by side (PR #265 numbers the second one).
    let other = dir.path().join("other");
    std::fs::create_dir(&other).unwrap();
    let both = file(vec![
        config("antigravity", &agy, Some("default")),
        config("antigravity-2", program(&other, "agy"), Some("default")),
    ]);
    save_adapter_file(&target, &both).unwrap();
    assert_eq!(load_adapter_file(&target).unwrap(), both);
    // Other adapters keep a free choice of mode.
    let claude = config("claude", program(dir.path(), "agent"), Some("plan"));
    assert_eq!(claude.validate(), Ok(()));
}

/// The built-in entry starts `<program> acp` and nothing else: agy has options that skip
/// permissions or move its settings, and a shell skips the `acp` before its `/c`.
#[test]
fn builtin_entry_takes_only_the_argument_acp() {
    let dir = TempDir::new("agy-args");
    let shell = program(dir.path(), "cmd");
    let target = dir.path().join("adapters.json");
    let with = |id: &str, args: &[&str]| {
        let mut c = config(id, &shell, Some("default"));
        c.args = args.iter().map(|&a| a.to_owned()).collect();
        c
    };
    for id in ["antigravity", "antigravity-2"] {
        for args in [
            &[][..],
            &[""],
            &["ACP"],
            &["Acp"],
            &["acp "],
            &[" acp"],
            &["acp\n"],
            &["acp --debug"],
            &["acp", ""],
            &["", "acp"],
            &["acp", " "],
            &["acp", "acp"],
            &["acp", "ACP"],
            &["acp", "--debug"],
            &["--debug", "acp"],
            &["acp", "--gemini-dir", "x"],
            &["acp", "--app-data-dir=x"],
            &["acp", "--cli_dir_name=x"],
            &["acp", "--agent", "x"],
            &["acp", "--add-dir", "x"],
            &["/c", "agy --dangerously-skip-permissions acp"],
            &["acp", "/c", "agy --dangerously-skip-permissions acp"],
        ] {
            let bad = with(id, args);
            assert_eq!(
                bad.check_launch_rules(),
                Err(FIRST_ARG_FIXED),
                "{id} {args:?}"
            );
            assert_eq!(bad.validate(), Err(FIRST_ARG_FIXED), "{id} {args:?}");
            assert_eq!(launch_preview(&bad), Err(FIRST_ARG_FIXED), "{id} {args:?}");
            assert_eq!(
                save_adapter_file(&target, &file(vec![bad])),
                Err(FIRST_ARG_FIXED)
            );
            assert!(!target.exists());
        }
        assert_eq!(with(id, &["acp"]).validate(), Ok(()), "{id}");
        let forbidden = with(id, &["acp", "--dangerously-skip-permissions"]);
        let refused = forbidden.check_launch_rules();
        assert!(
            matches!(refused, Err(AdapterError::ForbiddenArg(_))),
            "{refused:?}"
        );
    }
}

/// The path of a Node script is an argument in front of `args`, so a built-in entry has none, not
/// even a real one (the last row passes every other check). A script written by hand need not be
/// a path at all.
#[test]
fn builtin_entry_is_never_a_node_script() {
    let dir = TempDir::new("agy-script");
    let package = dir.path().join("node_modules").join("agy");
    std::fs::create_dir_all(&package).unwrap();
    let real = package.join("index.js");
    std::fs::write(&real, "").unwrap();
    let real = real.to_string_lossy().into_owned();
    let target = dir.path().join("adapters.json");
    let dangerous: fn() -> AdapterError =
        || AdapterError::ForbiddenArg("--dangerously-skip-permissions".into());
    let fixed: fn() -> AdapterError = || FIRST_ARG_FIXED;
    let entry = |id: &str, node: &Path, script: &str, args: &[&str]| {
        let mut c = config(id, "", Some("default"));
        c.terms_ack_version = Some(ANTIGRAVITY_TERMS_VERSION);
        c.args = args.iter().map(|&a| a.to_owned()).collect();
        c.launch = Launch::NodeScript {
            node: node.into(),
            script: script.into(),
        };
        c
    };
    let agy = program(dir.path(), "agy");
    let shell = program(dir.path(), "cmd");
    for id in ["antigravity", "antigravity-2"] {
        for (node, script, args, want) in [
            (
                &agy,
                "--dangerously-skip-permissions",
                &["acp"][..],
                dangerous,
            ),
            (&agy, "--gemini-dir=x", &["acp"], fixed),
            (&agy, "acp", &[], fixed),
            (&agy, "acp", &["acp"], fixed),
            (&agy, "", &["acp"], fixed),
            (
                &shell,
                "/c agy --dangerously-skip-permissions",
                &["acp"],
                fixed,
            ),
            (&agy, &real, &["acp"], fixed),
        ] {
            let c = entry(id, node, script, args);
            let text = serde_json::to_string(&file(vec![c.clone()])).unwrap();
            std::fs::write(&target, &text).unwrap();
            let loaded = load_adapter_file(&target).unwrap().adapters.remove(0);
            assert_eq!(loaded, c, "the file stays readable");
            for got in [loaded.check_launch_rules(), loaded.validate()] {
                assert_eq!(got, Err(want()), "{id} {script:?} {args:?}");
            }
            assert_eq!(launch_preview(&loaded), Err(want()), "{id} {script}");
            std::fs::remove_file(&target).unwrap();
            assert_eq!(save_adapter_file(&target, &file(vec![c])), Err(want()));
            assert!(!target.exists());
        }
    }
    // Every other adapter keeps its Node script, but not an option in its place.
    let node = program(dir.path(), "node");
    assert_eq!(entry("claude", &node, &real, &[]).validate(), Ok(()));
    let option = entry("claude", &node, "--dangerously-skip-permissions", &[]);
    assert_eq!(option.check_launch_rules(), Err(dangerous()));
}

/// Other adapters keep their arguments. Named in `docs/compatibility/acp-agents.md` as a limit:
/// a custom entry may start agy through a shell, which only [`check_agent_info`] notices, after
/// the program ran.
///
/// [`check_agent_info`]: agentdock_acp::adapters::check_agent_info
#[test]
fn arguments_of_a_custom_entry_are_not_fixed() {
    let dir = TempDir::new("agy-custom-args");
    let shell = program(dir.path(), "cmd");
    for (id, args) in [
        ("claude", &[][..]),
        ("codex", &["--acp"]),
        ("my-agent", &["acp", "--debug"]),
        (
            "my-agent",
            &["/c", "agy --dangerously-skip-permissions acp"],
        ),
    ] {
        let mut c = config(id, &shell, None);
        c.args = args.iter().map(|&a| a.to_owned()).collect();
        assert_eq!(c.validate(), Ok(()), "{id} {args:?}");
    }
}

/// An entry written by hand, or saved before the rule: the file loads and is not rewritten, the
/// entry is refused where it would run, and the other entries can still be changed.
#[test]
fn hand_edited_extra_argument_is_refused_and_left_alone() {
    let dir = TempDir::new("agy-hand");
    let agy = program(dir.path(), "agy");
    let target = dir.path().join("adapters.json");
    let mut old = config("antigravity", &agy, Some("default"));
    old.args.push("--debug".into());
    old.terms_ack_version = Some(ANTIGRAVITY_TERMS_VERSION);
    let other = config("claude", program(dir.path(), "agent"), None);
    let text = serde_json::to_string(&file(vec![old.clone(), other])).unwrap();
    std::fs::write(&target, &text).unwrap();

    let mut loaded = load_adapter_file(&target).unwrap();
    assert_eq!(loaded.adapters[0], old);
    assert_eq!(
        loaded.adapters[0].check_launch_rules(),
        Err(FIRST_ARG_FIXED)
    );
    assert_eq!(std::fs::read_to_string(&target).unwrap(), text);

    loaded.adapters[1].label = "Claude Code".into();
    save_adapter_file(&target, &loaded).unwrap();
    assert_eq!(load_adapter_file(&target).unwrap().adapters[0], old);
    loaded.adapters[0].label = "changed".into();
    assert_eq!(save_adapter_file(&target, &loaded), Err(FIRST_ARG_FIXED));
    loaded.adapters[0].args.truncate(1);
    save_adapter_file(&target, &loaded).unwrap();
}

#[test]
fn dangerous_flag_refused_for_every_adapter() {
    for id in ["antigravity", "claude"] {
        let with = |arg: &str| {
            let mut c = config(id, "/opt/agent", Some("default"));
            c.args = vec!["acp".into(), arg.into()];
            c.check_launch_rules()
        };
        for (arg, name) in [
            (
                "--dangerously-skip-permissions",
                "--dangerously-skip-permissions",
            ),
            (
                "--dangerously-skip-permissions=true",
                "--dangerously-skip-permissions",
            ),
            (
                "-dangerously-skip-permissions",
                "-dangerously-skip-permissions",
            ),
            (
                "--DANGEROUSLY-Skip-Permissions",
                "--DANGEROUSLY-Skip-Permissions",
            ),
            (
                "--dangerously-bypass-approvals-and-sandbox",
                "--dangerously-bypass-approvals-and-sandbox",
            ),
            (
                "--allow-dangerously-skip-permissions",
                "--allow-dangerously-skip-permissions",
            ),
        ] {
            assert_eq!(
                with(arg),
                Err(AdapterError::ForbiddenArg(name.into())),
                "{id} {arg}"
            );
        }
        // Refused for the built-in entry all the same, but as a second argument.
        let want = if id == "claude" {
            Ok(())
        } else {
            Err(FIRST_ARG_FIXED)
        };
        for arg in ["acp", "dangerously", "--label=dangerously", "--debug"] {
            assert_eq!(with(arg), want, "{id} {arg}");
        }
    }
}

#[test]
fn custom_adapter_running_agy_refused_at_save() {
    for path in [
        "C:\\x\\AGY.EXE",
        "/opt/agy",
        "/opt/antigravity",
        "C:\\x\\Antigravity.exe",
        "C:\\x\\agy.exe.",
        "C:\\x\\agy.exe:s",
        "C:\\x\\agy:s",
        "C:\\x\\agy ",
        "/opt/agy.1.5.30.exe",
    ] {
        for id in ["my-agy", "agy", "antigravity-x", "claude"] {
            let c = config(id, path, Some("default"));
            assert_eq!(
                c.check_launch_rules(),
                Err(AdapterError::RequiresBuiltin),
                "{id} {path}"
            );
        }
        for id in ["antigravity", "antigravity-7"] {
            let c = config(id, path, Some("default"));
            assert_eq!(c.check_launch_rules(), Ok(()), "{id} {path}");
        }
    }
    for path in ["/opt/agyle", "/opt/my-agy", "/opt/agy/claude"] {
        let c = config("claude", path, None);
        assert_eq!(c.check_launch_rules(), Ok(()), "{path}");
    }
    for (node, script) in [("/opt/agy", "/x/index.js"), ("/bin/node", "/x/agy.js")] {
        let mut c = config("custom", "/x", None);
        c.launch = Launch::NodeScript {
            node: node.into(),
            script: script.into(),
        };
        assert_eq!(c.check_launch_rules(), Err(AdapterError::RequiresBuiltin));
    }

    let dir = TempDir::new("agy-custom");
    let custom = config("my-agy", program(dir.path(), "agy"), Some("default"));
    let target = dir.path().join("adapters.json");
    assert_eq!(
        save_adapter_file(&target, &file(vec![custom.clone()])),
        Err(AdapterError::RequiresBuiltin)
    );
    assert_eq!(launch_preview(&custom), Err(AdapterError::RequiresBuiltin));
    assert!(!target.exists());
}

/// A link with another name does not hide the program it leads to, also not at launch.
#[cfg(unix)]
#[test]
fn custom_adapter_linking_to_agy_refused() {
    let dir = TempDir::new("agy-link");
    let agy = program(dir.path(), "agy");
    let link = dir.path().join("helper");
    std::os::unix::fs::symlink(&agy, &link).unwrap();
    let c = config("helper", &link, None);
    assert_eq!(c.validate(), Err(AdapterError::RequiresBuiltin));
    assert_eq!(c.check_launch_rules(), Err(AdapterError::RequiresBuiltin));
    let builtin = config("antigravity", &link, Some("default"));
    assert_eq!(builtin.validate(), Ok(()));
}

/// `ANTIGR~1.EXE` starts `antigravity.exe`: refused when it is saved, and when an entry written
/// by hand is launched.
#[cfg(windows)]
#[test]
fn custom_adapter_with_the_short_name_of_antigravity_refused() {
    let dir = TempDir::new("agy-short");
    program(dir.path(), "antigravity");
    let short = dir.path().join("ANTIGR~1.EXE");
    assert!(short.is_file(), "the temp volume makes no 8.3 names");
    let c = config("helper", &short, None);
    assert_eq!(c.validate(), Err(AdapterError::RequiresBuiltin));
    assert_eq!(launch_preview(&c), Err(AdapterError::RequiresBuiltin));
    assert_eq!(c.check_launch_rules(), Err(AdapterError::RequiresBuiltin));
    let builtin = config("antigravity", &short, Some("default"));
    assert_eq!(builtin.validate(), Ok(()));
}

/// Entries written by hand before these rules: the file still loads, the other adapters can be
/// changed and saved, and the broken entries are refused wherever they would run.
#[test]
fn broken_entry_does_not_block_the_others() {
    let dir = TempDir::new("agy-legacy");
    let (agy, agent) = (program(dir.path(), "agy"), program(dir.path(), "agent"));
    let target = dir.path().join("adapters.json");
    let entry = |id: &str, program: &Path, args: &[&str]| {
        json!({"id": id, "label": id, "args": args,
               "launch": {"type": "executable", "program": program}})
    };
    let mut old = entry("antigravity", &agy, &["acp"]);
    old["account_kind"] = json!("personal");
    let text = json!({"version": 1, "adapters": [
        entry("my-agy", &agy, &["acp"]),
        old,
        entry("codex", &agent, &["--dangerously-bypass-approvals-and-sandbox"]),
        entry("claude", &agent, &[]),
    ]});
    std::fs::write(&target, text.to_string()).unwrap();

    let loaded = load_adapter_file(&target).unwrap();
    let rules: Vec<_> = loaded
        .adapters
        .iter()
        .map(AdapterConfig::check_launch_rules)
        .collect();
    assert_eq!(
        rules,
        [
            Err(AdapterError::RequiresBuiltin),
            Err(MODE_FIXED),
            Err(AdapterError::ForbiddenArg(
                "--dangerously-bypass-approvals-and-sandbox".into()
            )),
            Ok(()),
        ]
    );
    assert_eq!(
        loaded.adapters[0].validate(),
        Err(AdapterError::RequiresBuiltin)
    );

    // Another adapter can be changed while the broken entries stay as they are.
    let mut next = loaded.clone();
    next.adapters[3].label = "Claude Code".into();
    save_adapter_file(&target, &next).unwrap();
    assert_eq!(load_adapter_file(&target).unwrap(), next);

    // A broken entry that is changed must be fixed; one fix at a time can be saved.
    let mut relabelled = next.clone();
    relabelled.adapters[0].label = "x".into();
    assert_eq!(
        save_adapter_file(&target, &relabelled),
        Err(AdapterError::RequiresBuiltin)
    );
    assert_eq!(load_adapter_file(&target).unwrap(), next, "unchanged");
    let mut fixed = next.clone();
    fixed.adapters[0].id = "antigravity-2".into();
    fixed.adapters[0].permission_mode = Some("default".into());
    save_adapter_file(&target, &fixed).unwrap();
    let text = std::fs::read_to_string(&target).unwrap();
    assert!(!text.contains("account_kind"), "{text}");
}

#[test]
fn terms_ack_version_rules() {
    let read = |ack: Option<serde_json::Value>, id: &str| {
        let mut entry = json!({"id": id, "label": "x", "permission_mode": "default",
            "args": ["acp"],
            "launch": {"type": "executable", "program": "/opt/agent"}});
        if let Some(ack) = ack {
            entry["terms_ack_version"] = ack;
        }
        let dir = TempDir::new("agy-terms");
        let target = dir.path().join("adapters.json");
        let text = json!({"version": 1, "adapters": [entry]}).to_string();
        std::fs::write(&target, text).unwrap();
        load_adapter_file(&target).unwrap().adapters.remove(0)
    };
    for id in ["antigravity", "antigravity-3"] {
        for ack in [
            None,
            Some(json!(null)),
            Some(json!("1")),
            Some(json!(true)),
            Some(json!(-1)),
            Some(json!(1.5)),
            Some(json!(u64::MAX)),
            Some(json!(ANTIGRAVITY_TERMS_VERSION - 1)),
            Some(json!(ANTIGRAVITY_TERMS_VERSION + 1)),
        ] {
            let c = read(ack.clone(), id);
            assert!(!c.terms_acknowledged(), "{id} {ack:?}");
            // Saving and testing an entry does not need the confirmation; running a task does.
            assert_eq!(c.check_launch_rules(), Ok(()));
        }
        assert!(read(Some(json!(ANTIGRAVITY_TERMS_VERSION)), id).terms_acknowledged());
    }
    assert!(read(None, "claude").terms_acknowledged());

    let mut c = config("antigravity", "/opt/agy", Some("default"));
    let text = serde_json::to_string(&c).unwrap();
    assert!(!text.contains("terms_ack_version"), "{text}");
    c.terms_ack_version = Some(ANTIGRAVITY_TERMS_VERSION);
    let back: AdapterConfig = serde_json::from_str(&serde_json::to_string(&c).unwrap()).unwrap();
    assert_eq!(back, c);
}

/// The report of a connection test against `agy-like` and the methods the agent received.
/// `connection_test` leaves the launch rules to its caller (`adapter_test` validates first), so
/// the mock's own arguments can stand behind `acp`.
async fn probe(id: &str, version: Option<&str>) -> (AdapterReport, Vec<String>) {
    let dir = TempDir::new("agy-probe");
    let record = dir.path().join("received.jsonl");
    let mut c = config(id, mock_agent(), Some("default"));
    c.args = ["acp", "--scenario", "agy-like", "--record"]
        .map(str::to_owned)
        .into();
    c.args.push(record.to_string_lossy().into_owned());
    if let Some(version) = version {
        c.args.extend(["--arg".into(), version.into()]);
    }
    let redactor = Redactor::new(&[], &[]);
    let report = connection_test(&c, dir.path(), Duration::from_secs(20), &redactor).await;
    let methods = std::fs::read_to_string(&record)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str::<serde_json::Value>(l).unwrap())
        .filter_map(|m| m["method"].as_str().map(str::to_owned))
        .collect();
    (report, methods)
}

#[tokio::test(flavor = "multi_thread")]
async fn probe_refuses_old_or_unknown_version() {
    for (id, version) in [
        ("antigravity", Some("1.5.29")),
        ("antigravity", Some("1.5.30-rc.1")),
        ("antigravity", Some("unknown")),
        ("antigravity", None),
        ("antigravity-2", Some("1.5.29")),
    ] {
        let (report, methods) = probe(id, version).await;
        let want = Some(ProbeFailure::AgentVersionUnsupported);
        assert_eq!(report.error_code, want, "{id} {version:?}");
        assert_eq!(report.stage, ProbeStage::Initialize);
        assert_eq!(report.agent_version.as_deref(), version);
        assert_eq!(methods, ["initialize"], "{id} {version:?}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn probe_refuses_custom_adapter_running_agy() {
    let (report, methods) = probe("my-agent", Some("1.6.2")).await;
    let want = Some(ProbeFailure::AgentRequiresBuiltinEntry);
    assert_eq!(report.error_code, want);
    assert_eq!(report.stage, ProbeStage::Initialize);
    assert_eq!(report.agent_name.as_deref(), Some("Antigravity ACP Server"));
    assert_eq!(methods, ["initialize"]);
}

/// The limit of `arguments_of_a_custom_entry_are_not_fixed`: the shell and what it wraps do start,
/// and the agent gets no session because it names itself.
#[cfg(windows)]
#[tokio::test(flavor = "multi_thread")]
async fn probe_refuses_agy_wrapped_in_a_shell_after_it_started() {
    let dir = TempDir::new("agy-shell");
    let root = std::env::var("SystemRoot").unwrap();
    let mut c = config("my-agent", format!("{root}\\System32\\cmd.exe"), None);
    let mock = mock_agent().to_string_lossy().into_owned();
    c.args = ["/c", &mock, "--scenario", "agy-like", "--arg", "1.6.2"]
        .map(str::to_owned)
        .into();
    assert_eq!(c.validate(), Ok(()));
    let redactor = Redactor::new(&[], &[]);
    let report = connection_test(&c, dir.path(), Duration::from_secs(20), &redactor).await;
    let want = Some(ProbeFailure::AgentRequiresBuiltinEntry);
    assert_eq!(report.error_code, want, "{report:?}");
    assert_eq!(report.stage, ProbeStage::Initialize);
    assert_eq!(report.agent_name.as_deref(), Some("Antigravity ACP Server"));
}

#[tokio::test(flavor = "multi_thread")]
async fn probe_accepts_supported_version() {
    for (id, version) in [("antigravity", "1.5.30"), ("antigravity-2", "1.6.2")] {
        let (report, methods) = probe(id, Some(version)).await;
        assert_eq!(report.error_code, None, "{id}");
        assert_eq!(report.stage, ProbeStage::Done);
        assert_eq!(report.modes, ["default", "accept-edits", "auto", "plan"]);
        assert_eq!(report.current_mode.as_deref(), Some("auto"));
        assert_eq!(methods, ["initialize", "session/new"]);
    }
}
