//! P6-4: `checks.json` editing (`checks::edit`) and the templates (`checks::templates`).

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::{Path, PathBuf};

use agentdock_integrations::checks::edit::{
    load_project_checks, save_project_checks, CheckEditError, FileDigest,
};
use agentdock_integrations::checks::templates::{find_on_path, resolve_template, TemplateId};
use agentdock_integrations::checks::{CheckDef, CheckFile};

const PRJ_A: &str = "prj_01JD0000000000000000000000";
const PRJ_B: &str = "prj_01JD0000000000000000000001";
const BOM: &[u8] = b"\xef\xbb\xbf";

fn temp_dir() -> tempfile::TempDir {
    tempfile::Builder::new()
        .prefix("agent dock 測試-")
        .tempdir()
        .unwrap()
}

fn abs_program() -> &'static str {
    if cfg!(windows) {
        "C:\\tools\\cargo.exe"
    } else {
        "/usr/bin/cargo"
    }
}

fn def(name: &str) -> CheckDef {
    CheckDef {
        name: name.to_string(),
        program: PathBuf::from(abs_program()),
        args: vec!["test".into()],
        cwd: None,
        timeout_secs: None,
        extra_env: vec![],
        platforms: None,
    }
}

/// A valid file with one check `unit` for each of the two projects.
fn two_projects() -> Vec<u8> {
    let program = serde_json::to_string(abs_program()).unwrap();
    let check = format!(r#"{{"name":"unit","program":{program},"args":["test"]}}"#);
    format!(r#"{{"version":1,"projects":{{"{PRJ_A}":[{check}],"{PRJ_B}":[{check}]}}}}"#)
        .into_bytes()
}

fn write(dir: &tempfile::TempDir, bytes: &[u8]) -> PathBuf {
    let path = dir.path().join("checks.json");
    std::fs::write(&path, bytes).unwrap();
    path
}

fn names(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

#[test]
fn bom_file_loads() {
    let dir = temp_dir();
    let bytes = [BOM, &two_projects()].concat();
    let path = write(&dir, &bytes);
    assert_eq!(CheckFile::load(&path).unwrap().for_project(PRJ_A).len(), 1);
    let (checks, digest) = load_project_checks(&path, PRJ_A).unwrap();
    assert_eq!(checks, vec![def("unit")]);
    // The digest is of the file's bytes (BOM included), so the save below is accepted.
    save_project_checks(&path, PRJ_A, vec![def("lint")], &digest).unwrap();
    assert_eq!(load_project_checks(&path, PRJ_A).unwrap().0, [def("lint")]);

    // Only one leading BOM is stripped; nothing else is loosened.
    for bytes in [
        [BOM, BOM, &two_projects()].concat(),
        [b" ".as_slice(), BOM, &two_projects()].concat(),
    ] {
        let path = write(&dir, &bytes);
        assert!(CheckFile::load(&path).is_err());
    }
}

#[test]
fn save_keeps_other_projects() {
    let dir = temp_dir();
    let path = write(&dir, &two_projects());
    let (_, digest) = load_project_checks(&path, PRJ_A).unwrap();
    let new = save_project_checks(&path, PRJ_A, vec![def("lint"), def("unit")], &digest).unwrap();
    let file = CheckFile::load(&path).unwrap();
    assert_eq!(file.for_project(PRJ_A), [def("lint"), def("unit")]);
    assert_eq!(file.for_project(PRJ_B), [def("unit")]);
    assert_ne!(new, digest);
    assert_eq!(load_project_checks(&path, PRJ_A).unwrap().1, new);
    assert_eq!(names(dir.path()), ["checks.json"]);

    // An empty list removes the project's key, and only it.
    save_project_checks(&path, PRJ_A, vec![], &new).unwrap();
    let file = CheckFile::load(&path).unwrap();
    assert!(!file.projects.contains_key(PRJ_A));
    assert_eq!(file.for_project(PRJ_B), [def("unit")]);
}

#[test]
fn stale_digest_refused() {
    let dir = temp_dir();
    let path = write(&dir, &two_projects());
    let (_, digest) = load_project_checks(&path, PRJ_A).unwrap();
    let edited = [two_projects(), b"\n".to_vec()].concat();
    std::fs::write(&path, &edited).unwrap();
    let err = save_project_checks(&path, PRJ_A, vec![def("lint")], &digest).unwrap_err();
    assert!(matches!(err, CheckEditError::ChangedOnDisk), "{err:?}");
    assert_eq!(std::fs::read(&path).unwrap(), edited);

    // "absent" is stale once a file exists, and a digest is stale once the file is gone.
    let absent = FileDigest("absent".into());
    let err = save_project_checks(&path, PRJ_A, vec![], &absent).unwrap_err();
    assert!(matches!(err, CheckEditError::ChangedOnDisk), "{err:?}");
    assert_eq!(std::fs::read(&path).unwrap(), edited);
    std::fs::remove_file(&path).unwrap();
    let err = save_project_checks(&path, PRJ_A, vec![def("lint")], &digest).unwrap_err();
    assert!(matches!(err, CheckEditError::ChangedOnDisk), "{err:?}");
    assert!(!path.exists());
}

#[test]
fn concurrent_saves_with_one_digest_write_once() {
    let dir = temp_dir();
    let path = write(&dir, &two_projects());
    for round in 0..20 {
        let (_, digest) = load_project_checks(&path, PRJ_A).unwrap();
        let barrier = std::sync::Barrier::new(4);
        let results: Vec<_> = std::thread::scope(|s| {
            let handles: Vec<_> = (0..4)
                .map(|i| {
                    let (path, digest, barrier) = (&path, &digest, &barrier);
                    s.spawn(move || {
                        barrier.wait();
                        let checks = vec![def(&format!("c{round}-{i}"))];
                        save_project_checks(path, PRJ_A, checks, digest)
                    })
                })
                .collect();
            handles.into_iter().map(|h| h.join().unwrap()).collect()
        });
        assert_eq!(
            results.iter().filter(|r| r.is_ok()).count(),
            1,
            "{results:?}"
        );
        assert!(results
            .iter()
            .filter_map(|r| r.as_ref().err())
            .all(|e| matches!(e, CheckEditError::ChangedOnDisk)));
    }
}

#[test]
fn invalid_rejected_nothing_written() {
    let dir = temp_dir();
    let path = write(&dir, &two_projects());
    let (_, digest) = load_project_checks(&path, PRJ_A).unwrap();
    let many: Vec<CheckDef> = (0..17).map(|i| def(&format!("c{i}"))).collect();
    let mut relative = def("relative");
    relative.program = PathBuf::from("cargo");
    let mut empty = def("empty");
    empty.program = PathBuf::new();
    let mut env = def("env");
    env.extra_env = vec![("PATH".into(), "x".into())];
    let mut cases = vec![
        (many, 16),
        (vec![def("ok"), relative], 1),
        (vec![empty], 0),
        (vec![env], 0),
        (vec![def("a"), def("b"), def("a")], 2),
    ];
    if cfg!(windows) {
        let mut shim = def("shim");
        shim.program = PathBuf::from("C:\\nodejs\\npm.cmd");
        cases.push((vec![shim], 0));
    }
    for (checks, at) in cases {
        let err = save_project_checks(&path, PRJ_A, checks, &digest).unwrap_err();
        assert!(
            matches!(err, CheckEditError::Invalid { index, .. } if index == at),
            "{at}: {err:?}"
        );
        assert_eq!(std::fs::read(&path).unwrap(), two_projects());
        assert_eq!(names(dir.path()), ["checks.json"]);
    }
}

#[test]
fn unloadable_file_is_never_rewritten() {
    let dir = temp_dir();
    for bytes in [
        b"{ not json".to_vec(),
        br#"{"version":2,"projects":{}}"#.to_vec(),
    ] {
        let path = write(&dir, &bytes);
        assert!(matches!(
            load_project_checks(&path, PRJ_A),
            Err(CheckEditError::Config(_))
        ));
        // The digest is current, so the refusal is about the content.
        let digest = digest_of(&bytes);
        let err = save_project_checks(&path, PRJ_A, vec![def("unit")], &digest).unwrap_err();
        assert!(matches!(err, CheckEditError::Config(_)), "{err:?}");
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
    }
}

fn digest_of(bytes: &[u8]) -> FileDigest {
    use sha2::{Digest, Sha256};
    FileDigest(
        Sha256::digest(bytes)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect(),
    )
}

#[test]
fn write_failure_keeps_the_file() {
    let dir = temp_dir();
    let path = write(&dir, &two_projects());
    let (_, digest) = load_project_checks(&path, PRJ_A).unwrap();
    assert_eq!(digest, digest_of(&two_projects()));
    // A folder where the temp file goes: the write cannot start.
    std::fs::create_dir(dir.path().join("checks.json.tmp")).unwrap();
    let err = save_project_checks(&path, PRJ_A, vec![def("lint")], &digest).unwrap_err();
    assert!(matches!(err, CheckEditError::Io), "{err:?}");
    assert_eq!(std::fs::read(&path).unwrap(), two_projects());

    // A leftover temp file of an earlier crash does not block a save.
    std::fs::remove_dir(dir.path().join("checks.json.tmp")).unwrap();
    std::fs::write(dir.path().join("checks.json.tmp"), "half").unwrap();
    save_project_checks(&path, PRJ_A, vec![def("lint")], &digest).unwrap();
    assert_eq!(names(dir.path()), ["checks.json"]);
}

#[test]
fn absent_file_created() {
    let dir = temp_dir();
    let path = dir.path().join("checks.json");
    let (checks, digest) = load_project_checks(&path, PRJ_A).unwrap();
    assert!(checks.is_empty());
    assert_eq!(digest, FileDigest("absent".into()));
    save_project_checks(&path, PRJ_A, vec![def("unit")], &digest).unwrap();
    let json: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(json["version"], 1);
    assert_eq!(json["projects"][PRJ_A][0]["name"], "unit");
}

#[test]
fn unknown_field_refused() {
    let dir = temp_dir();
    let program = serde_json::to_string(abs_program()).unwrap();
    let top = r#"{"version":1,"projects":{},"note":"ghp_secret"}"#.to_string();
    let inner = format!(
        r#"{{"version":1,"projects":{{"{PRJ_B}":[{{"name":"u","program":{program},"args":[],"retries":2}}]}}}}"#
    );
    for (text, at) in [
        (top, "note".to_string()),
        (inner, format!("projects.{PRJ_B}[0].retries")),
    ] {
        let path = write(&dir, text.as_bytes());
        // Loading (and the runner) still accepts such a file; only saving over it is refused.
        let (_, digest) = load_project_checks(&path, PRJ_A).unwrap();
        let err = save_project_checks(&path, PRJ_A, vec![def("unit")], &digest).unwrap_err();
        assert!(
            matches!(&err, CheckEditError::UnknownFields(key) if *key == at),
            "{err:?}"
        );
        assert!(!err.to_string().contains("ghp_secret"), "{err}");
        assert_eq!(std::fs::read(&path).unwrap(), text.as_bytes());
        assert_eq!(names(dir.path()), ["checks.json"]);
    }
}

/// A fake program that would leave `marker` behind if anything ran it (on Unix).
fn fake_program(dir: &Path, name: &str, marker: &Path) -> PathBuf {
    std::fs::create_dir_all(dir).unwrap();
    let path = dir.join(name);
    std::fs::write(&path, format!("#!/bin/sh\ntouch '{}'\n", marker.display())).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    path
}

fn exe(name: &str) -> String {
    if cfg!(windows) {
        format!("{name}.exe")
    } else {
        name.to_string()
    }
}

fn canonical(p: &Path) -> PathBuf {
    dunce::canonicalize(p).unwrap()
}

#[test]
fn templates_resolve_read_only() {
    let dir = temp_dir();
    let marker = dir.path().join("ran");
    let bin = dir.path().join("bin");
    let cargo = fake_program(&bin, &exe("cargo"), &marker);
    let python = fake_program(&bin, &exe("python"), &marker);
    fake_program(&bin, "npm.cmd", &marker);
    let dirs = [bin.clone()];

    let t = resolve_template(TemplateId::RustCargoTest, &dirs);
    assert!(t.program_found);
    assert_eq!(t.def.program, canonical(&cargo));
    assert_eq!(t.def.args, ["test", "--workspace"]);
    t.def.validate().unwrap();

    let t = resolve_template(TemplateId::PythonPytest, &dirs);
    assert!(t.program_found);
    assert_eq!(t.def.program, canonical(&python));
    assert_eq!(t.def.args, ["-m", "pytest"]);

    let t = resolve_template(TemplateId::Custom, &dirs);
    assert!(t.program_found);
    assert!(t.def.program.as_os_str().is_empty() && t.def.args.is_empty());

    // `npm.cmd` alone is not node.
    let t = resolve_template(TemplateId::NodeNpmTest, &dirs);
    assert!(!t.program_found);
    assert!(t.def.program.as_os_str().is_empty() && t.def.args.is_empty());

    // node without npm-cli.js next to it: still not found, and no script path is guessed.
    let node = fake_program(&bin, &exe("node"), &marker);
    let t = resolve_template(TemplateId::NodeNpmTest, &dirs);
    assert!(!t.program_found);
    assert!(t.def.program.as_os_str().is_empty() && t.def.args.is_empty());

    let cli = fake_program(
        &bin.join("node_modules").join("npm").join("bin"),
        "npm-cli.js",
        &marker,
    );
    let t = resolve_template(TemplateId::NodeNpmTest, &dirs);
    assert!(t.program_found);
    assert_eq!(t.def.program, canonical(&node));
    assert_eq!(
        t.def.args,
        [canonical(&cli).to_str().unwrap().to_string(), "test".into()]
    );
    t.def.validate().unwrap();

    assert!(!marker.exists(), "a template ran a program");
}

#[test]
fn find_on_path_skips_relative_entries_and_shims() {
    let marker = PathBuf::from("unused");
    // A folder under the current directory, named relatively.
    let here = tempfile::Builder::new()
        .prefix("p64 rel ")
        .tempdir_in(std::env::current_dir().unwrap())
        .unwrap();
    fake_program(here.path(), &exe("cargo"), &marker);
    let relative = PathBuf::from(here.path().file_name().unwrap());
    assert!(relative.join(exe("cargo")).is_file(), "precondition");
    assert_eq!(find_on_path("cargo", &[relative]), None);
    assert!(find_on_path("cargo", &[here.path().to_path_buf()]).is_some());

    let dir = temp_dir();
    for name in ["tool.cmd", "tool.bat", "tool.ps1"] {
        fake_program(dir.path(), name, &marker);
    }
    assert_eq!(find_on_path("tool", &[dir.path().to_path_buf()]), None);
    // A name with a path in it is not a PATH search.
    let sub = dir.path().join("sub");
    fake_program(&sub, &exe("cargo"), &marker);
    assert_eq!(find_on_path("sub/cargo", &[dir.path().to_path_buf()]), None);
}

/// rustup's `cargo` and a venv's `python` are links whose own name matters.
#[cfg(unix)]
#[test]
fn find_on_path_keeps_the_name_of_a_multi_call_link() {
    let dir = temp_dir();
    let marker = dir.path().join("ran");
    let real = dir.path().join("real");
    let rustup = fake_program(&real, "rustup", &marker);
    let tool = fake_program(&real, "tool", &marker);
    let bin = dir.path().join("bin");
    std::fs::create_dir(&bin).unwrap();
    std::os::unix::fs::symlink(&rustup, bin.join("cargo")).unwrap();
    std::os::unix::fs::symlink(&tool, bin.join("tool")).unwrap();
    let dirs = [bin.clone()];
    assert_eq!(
        find_on_path("cargo", &dirs),
        Some(canonical(&bin).join("cargo"))
    );
    assert_eq!(find_on_path("tool", &dirs), Some(canonical(&tool)));
}
