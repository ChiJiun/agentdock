//! P6-4: suggested checks. Programs are looked up read-only on `PATH`; nothing is run or
//! installed.

use std::path::{Path, PathBuf};

use super::config::CheckDef;

/// IPC-only: `src-tauri/tests/fixtures/ipc/check_settings_view.json` `templates`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TemplateId {
    RustCargoTest,
    NodeNpmTest,
    PythonPytest,
    Custom,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct CheckTemplate {
    pub id: TemplateId,
    /// `program` is empty when it was not found, so the check cannot be saved as it is.
    pub def: CheckDef,
    /// `false` when a program or script the template needs was not found. `custom` needs none.
    pub program_found: bool,
}

/// Read-only: searches `path_dirs` for the program; never runs it.
pub fn resolve_template(id: TemplateId, path_dirs: &[PathBuf]) -> CheckTemplate {
    let strings = |args: &[&str]| args.iter().map(|a| a.to_string()).collect::<Vec<_>>();
    let (name, program, args) = match id {
        TemplateId::RustCargoTest => (
            "cargo test",
            find_on_path("cargo", path_dirs),
            strings(&["test", "--workspace"]),
        ),
        TemplateId::NodeNpmTest => {
            // Without the script's absolute path no argument is suggested: a relative one would
            // be resolved inside the worktree, which the agent can write.
            let found = find_on_path("node", path_dirs).and_then(|node| {
                let cli = npm_cli_beside(&node)?;
                Some((node, cli))
            });
            match found {
                Some((node, cli)) => ("npm test", Some(node), vec![cli, "test".to_string()]),
                None => ("npm test", None, vec![]),
            }
        }
        TemplateId::PythonPytest => (
            "pytest",
            find_on_path("python", path_dirs),
            strings(&["-m", "pytest"]),
        ),
        TemplateId::Custom => ("check", None, vec![]),
    };
    CheckTemplate {
        id,
        program_found: program.is_some() || id == TemplateId::Custom,
        def: CheckDef {
            name: name.to_string(),
            program: program.unwrap_or_default(),
            args,
            cwd: None,
            timeout_secs: None,
            extra_env: vec![],
            platforms: None,
        },
    }
}

/// `<node dir>/node_modules/npm/bin/npm-cli.js`, when it is a file (Windows' npm layout; `npm.cmd`
/// itself is a shim the runner refuses).
fn npm_cli_beside(node: &Path) -> Option<String> {
    let cli = node
        .parent()?
        .join("node_modules")
        .join("npm")
        .join("bin")
        .join("npm-cli.js");
    usable_file(&cli).then(|| cli.to_str().map(str::to_string))?
}

/// The first `name` (Windows: `name.exe` only) in the absolute, local entries of `path_dirs`.
/// The result is canonical, except that a link whose target has another name keeps its own name:
/// rustup's `cargo` and a venv's `python` pick their behaviour from it.
pub fn find_on_path(name: &str, path_dirs: &[PathBuf]) -> Option<PathBuf> {
    if name.is_empty() || name.contains(['/', '\\', ':']) {
        return None;
    }
    let file = if cfg!(windows) {
        format!("{name}.exe")
    } else {
        name.to_string()
    };
    path_dirs
        .iter()
        .filter(|d| d.is_absolute() && !is_network_path(d))
        .find_map(|dir| {
            let candidate = dir.join(&file);
            if !is_program(&candidate) {
                return None;
            }
            let target = dunce::canonicalize(&candidate).ok()?;
            let found = if same_name(&target, &file) {
                target
            } else {
                dunce::canonicalize(dir).ok()?.join(&file)
            };
            // A link may lead to a share; a path that is not UTF-8 cannot go into the file.
            (!is_network_path(&found) && found.to_str().is_some()).then_some(found)
        })
}

fn same_name(path: &Path, file: &str) -> bool {
    path.file_name().is_some_and(|n| {
        if cfg!(windows) {
            n.to_string_lossy().eq_ignore_ascii_case(file)
        } else {
            n == file
        }
    })
}

fn usable_file(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|m| m.is_file())
}

fn is_program(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    }
    #[cfg(not(unix))]
    usable_file(path)
}

/// Windows: a path that starts with two separators (`\\server\share`, `//server/share`,
/// `\\?\UNC\...`, `\\.\...`), except a local drive in verbatim form. Merely looking at such a
/// path can authenticate to another machine.
fn is_network_path(path: &Path) -> bool {
    if !cfg!(windows) {
        return false;
    }
    let text = path.to_string_lossy();
    let mut chars = text.chars();
    let sep = |c: Option<char>| matches!(c, Some('\\' | '/'));
    let drive = text
        .strip_prefix("\\\\?\\")
        .is_some_and(|rest| rest.as_bytes().get(1) == Some(&b':'));
    sep(chars.next()) && sep(chars.next()) && !drive
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn network_and_device_paths_are_not_searched() {
        for remote in [
            r"\\server\share",
            "//server/share",
            r"\/server\share",
            r"\\?\UNC\server\share",
            r"\\.\pipe",
        ] {
            assert!(is_network_path(Path::new(remote)), "{remote}");
        }
        for local in [r"C:\tools", r"\\?\C:\tools", "/tools"] {
            assert!(!is_network_path(Path::new(local)), "{local}");
        }
    }
}
