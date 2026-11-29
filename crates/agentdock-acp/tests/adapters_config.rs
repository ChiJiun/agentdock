//! P3-6 §6: adapter file validation, `to_command`, discovery and the file round trip. Every
//! test works inside a temporary directory whose name has a space and CJK characters and uses
//! fake `node`, `package.json` and `index.js` files; nothing reads the real npm directory,
//! home directory or `PATH`.

mod common;

use std::path::{Path, PathBuf};

use agentdock_acp::adapters::discover::{discover, DiscoverEnv};
use agentdock_acp::{
    load_adapter_file, save_adapter_file, AdapterConfig, AdapterError, AdapterFile, Launch,
};
use common::TempDir;

fn touch(path: &Path) -> PathBuf {
    std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    std::fs::write(path, "").expect("write");
    path.to_path_buf()
}

fn node_in(dir: &Path) -> PathBuf {
    touch(
        &dir.join("bin")
            .join(if cfg!(windows) { "node.exe" } else { "node" }),
    )
}

fn exe_in(dir: &Path) -> PathBuf {
    touch(&dir.join(if cfg!(windows) { "agent.exe" } else { "agent" }))
}

fn script_in(dir: &Path) -> PathBuf {
    touch(
        &dir.join("node_modules")
            .join("@agentclientprotocol")
            .join("claude-agent-acp")
            .join("dist")
            .join("index.js"),
    )
}

fn adapter(id: &str, launch: Launch) -> AdapterConfig {
    AdapterConfig {
        id: id.into(),
        label: format!("Adapter {id}"),
        launch,
        args: vec![],
        auth_env_names: vec![],
        extra_env: vec![],
    }
}

fn exe_adapter(id: &str, program: PathBuf) -> AdapterConfig {
    adapter(id, Launch::Executable { program })
}

#[test]
fn valid_executable_adapter_passes() {
    let dir = TempDir::new("adapter-valid");
    let mut config = exe_adapter("claude", exe_in(dir.path()));
    config.args = vec!["--flag".into()];
    config.auth_env_names = vec!["ANTHROPIC_API_KEY".into()];
    config.extra_env = vec![("NO_COLOR".into(), "1".into())];
    assert_eq!(config.validate(), Ok(()));
}

#[test]
fn relative_program_rejected() {
    let config = exe_adapter("claude", PathBuf::from("agent.exe"));
    assert_eq!(
        config.validate(),
        Err(AdapterError::BadPath { field: "program" })
    );
    let node = adapter(
        "claude",
        Launch::NodeScript {
            node: PathBuf::from("node"),
            script: PathBuf::from("/x/node_modules/p/i.js"),
        },
    );
    assert_eq!(
        node.validate(),
        Err(AdapterError::BadPath { field: "node" })
    );
}

#[cfg(windows)]
#[test]
fn cmd_shim_rejected_case_insensitive() {
    let dir = TempDir::new("adapter-shim");
    for name in [
        "claude-agent-acp.CMD",
        "claude-agent-acp.cmd",
        "a.Bat",
        "a.PS1",
    ] {
        let config = exe_adapter("claude", touch(&dir.path().join(name)));
        assert_eq!(
            config.validate(),
            Err(AdapterError::Shim { field: "program" }),
            "{name}"
        );
    }
}

#[test]
fn script_outside_node_modules_rejected() {
    let dir = TempDir::new("adapter-evil");
    let config = adapter(
        "claude",
        Launch::NodeScript {
            node: node_in(dir.path()),
            script: touch(&dir.path().join("evil.js")),
        },
    );
    assert_eq!(config.validate(), Err(AdapterError::BadScript));
}

#[test]
fn script_wrong_extension_rejected() {
    let dir = TempDir::new("adapter-ext");
    let config = adapter(
        "claude",
        Launch::NodeScript {
            node: node_in(dir.path()),
            script: touch(&dir.path().join("node_modules").join("x").join("run.exe")),
        },
    );
    assert_eq!(config.validate(), Err(AdapterError::BadScript));
}

#[test]
fn reserved_and_bad_ids_rejected() {
    let dir = TempDir::new("adapter-ids");
    let program = exe_in(dir.path());
    let too_long = "a".repeat(41);
    for id in ["mock", "Claude", "a b", too_long.as_str(), "", "1a", "-a"] {
        assert_eq!(
            exe_adapter(id, program.clone()).validate(),
            Err(AdapterError::BadId),
            "{id:?}"
        );
    }
    assert_eq!(
        exe_adapter("a".repeat(40).as_str(), program).validate(),
        Ok(())
    );
}

#[test]
fn duplicate_ids_rejected() {
    let dir = TempDir::new("adapter-dup");
    let program = exe_in(dir.path());
    let file = AdapterFile {
        version: 1,
        adapters: vec![
            exe_adapter("claude", program.clone()),
            exe_adapter("claude", program),
        ],
    };
    assert_eq!(
        file.validate(),
        Err(AdapterError::Duplicate("claude".into()))
    );
}

#[test]
fn more_than_12_rejected() {
    let dir = TempDir::new("adapter-many");
    let program = exe_in(dir.path());
    let adapters = |n: usize| -> Vec<AdapterConfig> {
        (0..n)
            .map(|i| exe_adapter(&format!("a{i}"), program.clone()))
            .collect()
    };
    let file = AdapterFile {
        version: 1,
        adapters: adapters(13),
    };
    assert_eq!(file.validate(), Err(AdapterError::TooMany));
    let target = dir.path().join("adapters.json");
    assert_eq!(
        save_adapter_file(&target, &file),
        Err(AdapterError::TooMany)
    );
    assert!(!target.exists(), "a rejected file must not be written");
    let file = AdapterFile {
        version: 1,
        adapters: adapters(12),
    };
    assert_eq!(file.validate(), Ok(()));
}

#[test]
fn secret_like_extra_env_rejected() {
    let dir = TempDir::new("adapter-env");
    let program = exe_in(dir.path());
    for (name, value) in [
        ("MY_API_KEY", "x"),
        ("node_options", "--require x"),
        ("NODE_OPTIONS", "--require x"),
        ("PATH", "/evil"),
        ("XDG_CONFIG_HOME", "/evil"),
        ("INITIAL_AGENT_MODE", "agent-full-access"),
        ("CODEX_PATH", "/evil"),
        ("CLAUDE_CODE_EXECUTABLE", "/evil"),
        ("GIT_DIR", "/evil"),
    ] {
        let mut config = exe_adapter("claude", program.clone());
        config.extra_env = vec![(name.into(), value.into())];
        assert_eq!(
            config.validate(),
            Err(AdapterError::ForbiddenEnv(name.into())),
            "{name}"
        );
    }
}

#[test]
fn node_script_builds_node_command() {
    let dir = TempDir::new("adapter-cmd");
    let node = node_in(dir.path());
    let script = script_in(dir.path());
    let mut config = adapter(
        "claude",
        Launch::NodeScript {
            node: node.clone(),
            script: script.clone(),
        },
    );
    config.args = vec!["--verbose".into()];
    config.auth_env_names = vec!["ANTHROPIC_API_KEY".into()];
    config.extra_env = vec![("NO_COLOR".into(), "1".into())];
    assert_eq!(config.validate(), Ok(()));

    let cwd = dir.path().join("work tree");
    let command = config.to_command(cwd.clone());
    assert_eq!(command.program, node);
    assert_eq!(command.args[0], script.to_string_lossy());
    assert_eq!(command.args[1..], ["--verbose".to_string()]);
    assert_eq!(command.cwd, cwd);
    assert_eq!(command.auth_env_names, ["ANTHROPIC_API_KEY"]);
    assert_eq!(
        command.extra_env,
        [("NO_COLOR".to_string(), "1".to_string())]
    );
}

fn fake_npm_global(root: &Path, version: &str) {
    let package = root.join("@agentclientprotocol").join("claude-agent-acp");
    std::fs::create_dir_all(package.join("dist")).expect("mkdir");
    std::fs::write(
        package.join("package.json"),
        format!(
            r#"{{"name":"@agentclientprotocol/claude-agent-acp","version":"{version}","bin":{{"claude-agent-acp":"dist/index.js"}}}}"#
        ),
    )
    .expect("package.json");
    std::fs::write(package.join("dist").join("index.js"), "").expect("index.js");
}

#[test]
fn discover_finds_npm_global_installs() {
    let dir = TempDir::new("adapter-discover");
    let root = dir.path().join("npm 全域").join("node_modules");
    fake_npm_global(&root, "0.109.1");
    let node = node_in(dir.path());
    let env = DiscoverEnv {
        npm_global_roots: vec![root.clone()],
        path_dirs: vec![dir.path().join("bin")],
    };

    let found = discover(&env);
    assert_eq!(found.len(), 1, "{found:?}");
    let suggested = &found[0].suggested;
    assert_eq!(suggested.id, "claude");
    assert_eq!(suggested.auth_env_names, ["ANTHROPIC_API_KEY"]);
    let expected_script = dunce::canonicalize(
        root.join("@agentclientprotocol")
            .join("claude-agent-acp")
            .join("dist")
            .join("index.js"),
    )
    .expect("canonical script");
    assert_eq!(
        suggested.launch,
        Launch::NodeScript {
            node: dunce::canonicalize(node).expect("canonical node"),
            script: expected_script,
        }
    );
    assert_eq!(suggested.validate(), Ok(()));
    // Discovery only suggests: it must not have written an adapter file anywhere near.
    assert!(!dir.path().join("adapters.json").exists());
}

/// A directory created under the current directory (the package root while tests run) and
/// removed on drop. The test only reads the current directory; it never changes it.
struct RelDir(PathBuf);

impl Drop for RelDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn discover_skips_relative_path_entries() {
    let dir = TempDir::new("adapter-relative");
    let root = dir.path().join("node_modules");
    fake_npm_global(&root, "0.109.1");
    // A node that exists *relative to the current directory*: a lookup that did not skip
    // relative entries would find it.
    let name = format!("agentdock-rel-{}", std::process::id());
    let rel = RelDir(std::env::current_dir().expect("cwd").join(&name));
    touch(&rel.0.join(if cfg!(windows) { "node.exe" } else { "node" }));
    let env = DiscoverEnv {
        npm_global_roots: vec![root],
        path_dirs: vec![PathBuf::from(&name), PathBuf::from("."), PathBuf::new()],
    };
    let found = discover(&env);
    assert!(found.is_empty(), "{found:?}");
}

#[test]
fn missing_file_loads_empty() {
    let dir = TempDir::new("adapter-missing");
    let file = load_adapter_file(&dir.path().join("adapters.json")).expect("load");
    assert_eq!(file.version, 1);
    assert!(file.adapters.is_empty());
}

#[test]
fn file_with_version_2_rejected() {
    let dir = TempDir::new("adapter-v2");
    let path = dir.path().join("adapters.json");
    std::fs::write(&path, r#"{"version":2,"adapters":[]}"#).expect("write");
    assert_eq!(load_adapter_file(&path), Err(AdapterError::BadVersion));
    std::fs::write(&path, r#"{"adapters":[]}"#).expect("write");
    assert_eq!(load_adapter_file(&path), Err(AdapterError::BadVersion));
}

#[test]
fn save_then_load_roundtrip() {
    let dir = TempDir::new("adapter-roundtrip");
    let mut claude = adapter(
        "claude",
        Launch::NodeScript {
            node: node_in(dir.path()),
            script: script_in(dir.path()),
        },
    );
    claude.extra_env = vec![("NO_COLOR".into(), "1".into())];
    claude.auth_env_names = vec!["ANTHROPIC_API_KEY".into()];
    let file = AdapterFile {
        version: 1,
        adapters: vec![claude, exe_adapter("codex", exe_in(dir.path()))],
    };

    // The directory name already has a space and CJK characters; the target is one level
    // deeper and does not exist yet (save creates it).
    let target = dir.path().join("應用 資料").join("adapters.json");
    save_adapter_file(&target, &file).expect("save");
    assert_eq!(load_adapter_file(&target).expect("load"), file);
    let leftovers: Vec<_> = std::fs::read_dir(target.parent().expect("parent"))
        .expect("read_dir")
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(leftovers, ["adapters.json"], "no temp file may remain");

    // Overwriting an existing file works.
    let single = AdapterFile {
        version: 1,
        adapters: vec![file.adapters[1].clone()],
    };
    save_adapter_file(&target, &single).expect("overwrite");
    assert_eq!(load_adapter_file(&target).expect("reload"), single);
}
