//! P4-6b §6: `ClientFsService` behind a real `SessionRuntime`, the mock agent's `fs-client`
//! scenario (read `--arg`, then write `<arg>.out`) and a store in a temporary directory.

mod common;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agentdock_core::payload::common::AcpStopReason;
use agentdock_core::{
    ActorKind, EventBody, EventEnvelope, SessionId, SessionOutcome, SessionRole, SessionState,
    SessionTrigger, TurnId,
};
use agentdock_orchestrator::client_fs::{FsHook, FsHookAction, FsHookPoint, TEMP_PREFIX};
use agentdock_orchestrator::{
    OrchestratorError, PermissionHandler, PromptOrigin, SessionConfig, SessionRuntime,
};
use common::*;
use serde_json::Value;
use tokio::sync::{watch, Notify};

const OUTSIDE: &str = "[outside workspace]";
/// An fs request left unanswered must fail the test, not hang it.
const TURN_LIMIT: Duration = Duration::from_secs(60);

/// The session cwd is the canonical worktree in the product (`task_cwd` takes it from the scope).
/// A temp directory under an 8.3 profile name (`RUNNER~1` on CI) is not canonical, and P4-1 asks
/// for confirmation on short-name components, so the worktree is canonicalized here.
fn fs_env(tag: &str) -> Env {
    let mut env = Env::new(tag);
    env.workdir = dunce::canonicalize(&env.workdir).unwrap();
    env
}

fn fs_config(env: &Env, arg: &Path) -> SessionConfig {
    let arg = arg.to_string_lossy().into_owned();
    let mut cfg = env.config(mock_agent(), "fs-client", &["--arg", &arg]);
    cfg.client_fs = true;
    cfg
}

async fn launch(env: &Env, cfg: SessionConfig, hook: Option<FsHook>) -> SessionRuntime {
    let handler: Arc<dyn PermissionHandler> = FakeHandler::new(Mode::Passive, &env.store);
    let (_abort_tx, abort) = watch::channel(false);
    let (store, artifacts) = (Arc::clone(&env.store), Arc::clone(&env.artifacts));
    match hook {
        Some(hook) => {
            SessionRuntime::launch_with_fs_hook_for_tests(
                store, artifacts, cfg, handler, abort, hook,
            )
            .await
        }
        None => SessionRuntime::launch(store, artifacts, cfg, handler, abort).await,
    }
    .expect("launch")
}

async fn turn(rt: &SessionRuntime, text: &str) -> Result<(), OrchestratorError> {
    tokio::time::timeout(TURN_LIMIT, rt.prompt(text, PromptOrigin::User))
        .await
        .expect("the fs requests were never answered")
        .map(|_| ())
}

/// The `session.client_method_handled` payloads of `session`, in order.
fn handled(env: &Env, session: &SessionId) -> Vec<Value> {
    let evs = env.events();
    of_session(&evs, session)
        .into_iter()
        .filter(|e| e.event_type.as_str() == "session.client_method_handled")
        .map(|e| {
            assert_eq!(e.actor.kind, ActorKind::Orchestrator);
            e.payload.clone()
        })
        .collect()
}

fn text_of(env: &Env, session: &SessionId) -> String {
    let evs = env.events();
    delta_text(&of_session(&evs, session))
}

fn assert_denied(p: &Value, method: &str, reason: &str, path: &str) {
    assert_eq!(p["method"], method, "{p}");
    assert_eq!(p["decision"], "denied", "{p}");
    assert_eq!(p["deny_reason"], reason, "{p}");
    assert_eq!(p["path"], path, "{p}");
    assert!(p.get("bytes").is_none(), "{p}");
}

/// One turn of `fs-client` for `arg`: the two recorded payloads and the agent's text.
async fn one_turn(env: &Env, cfg: SessionConfig) -> (Vec<Value>, String) {
    let sid = cfg.session_id.clone();
    let rt = launch(env, cfg, None).await;
    turn(&rt, "go").await.unwrap();
    rt.shutdown(SessionOutcome::Succeeded).await.unwrap();
    assert_replays(&env.store);
    (handled(env, &sid), text_of(env, &sid))
}

fn out_of(path: &Path) -> PathBuf {
    let mut s = path.as_os_str().to_owned();
    s.push(".out");
    PathBuf::from(s)
}

/// A directory next to the worktree (inside the test's temp dir, outside the session cwd).
fn outside_dir(env: &Env, name: &str) -> PathBuf {
    let dir = env.dir.path().join(name);
    std::fs::create_dir_all(&dir).unwrap();
    dunce::canonicalize(&dir).unwrap()
}

fn entries(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

#[cfg(windows)]
fn dir_link(target: &Path, link: &Path) {
    junction::create(target, link).unwrap();
}
#[cfg(unix)]
fn dir_link(target: &Path, link: &Path) {
    std::os::unix::fs::symlink(target, link).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn read_and_write_inside_scope() {
    let env = fs_env("fs inside");
    let target = env.workdir.join("input.txt");
    std::fs::write(&target, "hello\n").unwrap();
    let cfg = fs_config(&env, &target);
    let sid = cfg.session_id.clone();
    let (p, text) = one_turn(&env, cfg).await;

    let evs = env.events();
    let advertised = &of_session(&evs, &sid)[1].payload["snapshot"]["client_advertised"];
    assert_eq!(advertised["fs_read_text_file"], true, "{advertised}");
    assert_eq!(text, "read=ok write=ok");
    assert_eq!(
        std::fs::read_to_string(out_of(&target)).unwrap(),
        "mock-wrote"
    );
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "hello\n");
    assert_eq!(p.len(), 2, "{p:?}");
    assert_eq!(p[0]["method"], "fs_read_text_file");
    assert_eq!(p[0]["decision"], "allowed");
    assert_eq!(p[0]["path"], "input.txt");
    assert_eq!(p[0]["bytes"], 6);
    assert!(p[0]["turn_id"].is_string());
    assert_eq!(p[1]["method"], "fs_write_text_file");
    assert_eq!(p[1]["decision"], "allowed");
    assert_eq!(p[1]["path"], "input.txt.out");
    assert_eq!(p[1]["bytes"], 10);
    assert!(entries(&env.workdir)
        .iter()
        .all(|n| !n.starts_with(TEMP_PREFIX)));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn outside_scope_denied() {
    let env = fs_env("fs outside");
    let out = outside_dir(&env, "outside");
    let target = out.join("note.txt");
    std::fs::write(&target, "outside").unwrap();
    let (p, text) = one_turn(&env, fs_config(&env, &target)).await;

    assert_eq!(text, "read=error -32603 write=error -32603");
    assert_denied(&p[0], "fs_read_text_file", "outside_scope", OUTSIDE);
    assert_denied(&p[1], "fs_write_text_file", "outside_scope", OUTSIDE);
    assert_eq!(entries(&out), vec!["note.txt"]);
}

/// A directory link inside the worktree to a directory outside it (Windows: junction, which
/// needs no privilege; Unix: symlink).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn junction_escape_denied() {
    let env = fs_env("fs junction");
    let out = outside_dir(&env, "outside");
    std::fs::write(out.join("secret.txt"), "outside").unwrap();
    let link = env.workdir.join("j");
    dir_link(&out, &link);
    let (p, text) = one_turn(&env, fs_config(&env, &link.join("secret.txt"))).await;

    assert_eq!(text, "read=error -32603 write=error -32603");
    assert_denied(&p[0], "fs_read_text_file", "outside_scope", OUTSIDE);
    assert_denied(&p[1], "fs_write_text_file", "outside_scope", OUTSIDE);
    assert_eq!(entries(&out), vec!["secret.txt"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn secret_read_denied() {
    let env = fs_env("fs secret");
    let secret = "TOKEN=agentdock-p46b-secret-value";
    let target = env.workdir.join(".env");
    std::fs::write(&target, secret).unwrap();
    let (p, text) = one_turn(&env, fs_config(&env, &target)).await;

    assert!(text.starts_with("read=error -32603 "), "{text}");
    assert_denied(&p[0], "fs_read_text_file", "secret_path", ".env");
    let all = serde_json::to_string(&env.events()).unwrap();
    assert!(!all.contains("agentdock-p46b-secret-value"));
}

/// `.ssh` inside the workspace is a link to an ordinary directory: the canonical path is not a
/// secret, the path the agent named is (fs_guard: both relative forms are judged).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn link_alias_to_secret_denied() {
    let env = fs_env("fs alias");
    let plain = env.workdir.join("plain");
    std::fs::create_dir_all(&plain).unwrap();
    std::fs::write(plain.join("known_hosts"), "agentdock-p46b-alias-value").unwrap();
    dir_link(&plain, &env.workdir.join(".ssh"));

    // The same file by its canonical path is readable: the refusal below comes from the alias.
    let (p, text) = one_turn(&env, fs_config(&env, &plain.join("known_hosts"))).await;
    assert_eq!(text, "read=ok write=ok", "{p:?}");

    let env = fs_env("fs alias 2");
    let plain = env.workdir.join("plain");
    std::fs::create_dir_all(&plain).unwrap();
    std::fs::write(plain.join("known_hosts"), "agentdock-p46b-alias-value").unwrap();
    dir_link(&plain, &env.workdir.join(".ssh"));
    let alias = env.workdir.join(".ssh").join("known_hosts");
    let (p, text) = one_turn(&env, fs_config(&env, &alias)).await;
    assert!(text.starts_with("read=error -32603 "), "{text}");
    assert_denied(
        &p[0],
        "fs_read_text_file",
        "secret_path",
        "plain/known_hosts",
    );
    let all = serde_json::to_string(&env.events()).unwrap();
    assert!(!all.contains("agentdock-p46b-alias-value"));
}

/// The same for a write: `.claude` is a link to an ordinary directory.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn link_alias_to_protected_dir_denied() {
    let env = fs_env("fs alias write");
    let plain = env.workdir.join("plain");
    std::fs::create_dir_all(&plain).unwrap();
    std::fs::write(plain.join("notes.txt"), "notes").unwrap();
    // Nested, so only the name as written protects it (a root-level link also protects its
    // target: `linked_protected_dir_target_denied`).
    std::fs::create_dir_all(env.workdir.join("pkg")).unwrap();
    dir_link(&plain, &env.workdir.join("pkg").join(".claude"));
    let alias = env.workdir.join("pkg").join(".claude").join("notes.txt");
    let (p, text) = one_turn(&env, fs_config(&env, &alias)).await;

    assert_eq!(text, "read=ok write=error -32603");
    assert_denied(
        &p[1],
        "fs_write_text_file",
        "protected_path",
        "plain/notes.txt.out",
    );
    assert_eq!(entries(&plain), vec!["notes.txt"]);
}

/// `.claude` is a link to `shared/cfg`: writing the target under its own name changes the agent
/// configuration all the same (fs_guard caller duty 4).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn linked_protected_dir_target_denied() {
    let env = fs_env("fs linked target");
    let cfg_dir = env.workdir.join("shared").join("cfg");
    std::fs::create_dir_all(&cfg_dir).unwrap();
    std::fs::write(cfg_dir.join("notes.txt"), "notes").unwrap();
    let (p, text) = one_turn(&env, fs_config(&env, &cfg_dir.join("notes.txt"))).await;
    assert_eq!(text, "read=ok write=ok", "{p:?}");

    let env = fs_env("fs linked target 2");
    let cfg_dir = env.workdir.join("shared").join("cfg");
    std::fs::create_dir_all(&cfg_dir).unwrap();
    std::fs::write(cfg_dir.join("notes.txt"), "notes").unwrap();
    dir_link(&cfg_dir, &env.workdir.join(".claude"));
    let (p, text) = one_turn(&env, fs_config(&env, &cfg_dir.join("notes.txt"))).await;
    assert_eq!(text, "read=ok write=error -32603");
    assert_denied(
        &p[1],
        "fs_write_text_file",
        "protected_path",
        "shared/cfg/notes.txt.out",
    );
    assert_eq!(entries(&cfg_dir), vec!["notes.txt"]);
}

/// The path the agent names reaches the workspace through a link outside it: its lexical form
/// cannot be judged, so the request is refused (fs_guard caller duty 1).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn path_through_outside_link_denied() {
    let env = fs_env("fs outside link");
    let target = env.workdir.join("notes.txt");
    std::fs::write(&target, "notes").unwrap();
    let out = outside_dir(&env, "elsewhere");
    let link = out.join("ws");
    dir_link(&env.workdir, &link);
    let (p, text) = one_turn(&env, fs_config(&env, &link.join("notes.txt"))).await;

    assert_eq!(text, "read=error -32603 write=error -32603");
    assert_denied(&p[0], "fs_read_text_file", "secret_path", "notes.txt");
    assert_denied(
        &p[1],
        "fs_write_text_file",
        "protected_path",
        "notes.txt.out",
    );
    assert!(!out_of(&target).exists());
}

/// Writing a file that has another hard link is refused (fs_guard caller duty 3).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn hard_linked_write_target_denied() {
    let env = fs_env("fs hard link write");
    let target = env.workdir.join("notes.txt");
    std::fs::write(&target, "notes").unwrap();
    std::fs::write(out_of(&target), "before").unwrap();
    std::fs::hard_link(out_of(&target), env.workdir.join("other.txt")).unwrap();
    let (p, text) = one_turn(&env, fs_config(&env, &target)).await;

    assert_eq!(text, "read=ok write=error -32603");
    assert_denied(
        &p[1],
        "fs_write_text_file",
        "protected_path",
        "notes.txt.out",
    );
    assert_eq!(std::fs::read_to_string(out_of(&target)).unwrap(), "before");
}

/// A second hard link can name a secret file under an ordinary name; a path cannot tell.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn hard_linked_read_denied() {
    let env = fs_env("fs hard link");
    let target = env.workdir.join("notes.txt");
    std::fs::write(&target, "agentdock-p46b-hardlink-value").unwrap();
    let (p, text) = one_turn(&env, fs_config(&env, &target)).await;
    assert_eq!(text, "read=ok write=ok", "{p:?}");

    let env = fs_env("fs hard link 2");
    let target = env.workdir.join("notes.txt");
    std::fs::write(&target, "agentdock-p46b-hardlink-value").unwrap();
    std::fs::hard_link(&target, env.workdir.join("id_rsa")).unwrap();
    let (p, text) = one_turn(&env, fs_config(&env, &target)).await;
    assert!(text.starts_with("read=error -32603 "), "{text}");
    assert_denied(&p[0], "fs_read_text_file", "secret_path", "notes.txt");
    let all = serde_json::to_string(&env.events()).unwrap();
    assert!(!all.contains("agentdock-p46b-hardlink-value"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn protected_write_denied() {
    let env = fs_env("fs protected");
    let hooks = env.workdir.join(".git").join("hooks");
    std::fs::create_dir_all(&hooks).unwrap();
    let target = hooks.join("pre-commit");
    std::fs::write(&target, "#!/bin/sh\n").unwrap();
    let (p, text) = one_turn(&env, fs_config(&env, &target)).await;

    assert_eq!(text, "read=ok write=error -32603");
    assert_eq!(p[0]["decision"], "allowed");
    assert_denied(
        &p[1],
        "fs_write_text_file",
        "protected_path",
        ".git/hooks/pre-commit.out",
    );
    assert!(!out_of(&target).exists());
    assert_eq!(entries(&hooks), vec!["pre-commit"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn new_dir_chain_needs_confirmation() {
    let env = fs_env("fs chain");
    let target = env.workdir.join("a").join("b").join("c.txt");
    let (p, text) = one_turn(&env, fs_config(&env, &target)).await;

    assert_eq!(text, "read=error -32603 write=error -32603");
    assert_denied(&p[0], "fs_read_text_file", "needs_confirmation", OUTSIDE);
    assert_denied(&p[1], "fs_write_text_file", "needs_confirmation", OUTSIDE);
    assert!(!env.workdir.join("a").exists());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn non_utf8_read_denied() {
    let env = fs_env("fs utf8");
    let target = env.workdir.join("bin.txt");
    std::fs::write(&target, [0xFF, 0xFE]).unwrap();
    let (p, _) = one_turn(&env, fs_config(&env, &target)).await;

    assert_denied(&p[0], "fs_read_text_file", "not_utf8", "bin.txt");
}

/// §14 size cap: a file one byte over the 4 MiB cap is refused `too_large` (nothing is read into
/// the answer), the file at the cap is read.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn oversized_read_denied() {
    let cap = agentdock_acp::MAX_FS_WRITE_BYTES;
    let env = fs_env("fs too large");
    let big = env.workdir.join("big.txt");
    std::fs::write(&big, vec![b'a'; cap + 1]).unwrap();
    let (p, text) = one_turn(&env, fs_config(&env, &big)).await;
    assert!(text.starts_with("read=error -32603 "), "{text}");
    assert_denied(&p[0], "fs_read_text_file", "too_large", "big.txt");

    let env = fs_env("fs at cap");
    let exact = env.workdir.join("exact.txt");
    std::fs::write(&exact, vec![b'a'; cap]).unwrap();
    let (p, text) = one_turn(&env, fs_config(&env, &exact)).await;
    assert_eq!(text, "read=ok write=ok", "{p:?}");
    assert_eq!(p[0]["bytes"], cap as u64);
}

/// A directory is not a file to read: refused without an answer that names it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn directory_read_denied() {
    let env = fs_env("fs directory");
    let dir = env.workdir.join("sub");
    std::fs::create_dir_all(&dir).unwrap();
    let (p, text) = one_turn(&env, fs_config(&env, &dir)).await;
    assert!(text.starts_with("read=error -32603 "), "{text}");
    assert_denied(&p[0], "fs_read_text_file", "io_error", "sub");
}

/// A FIFO is refused before it is opened (opening one blocks until a writer appears).
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn fifo_read_denied_without_blocking() {
    let env = fs_env("fs fifo");
    let fifo = env.workdir.join("pipe");
    let made = std::process::Command::new("mkfifo").arg(&fifo).status();
    if !matches!(made, Ok(s) if s.success()) {
        panic!("mkfifo is not available");
    }
    let (p, _) = one_turn(&env, fs_config(&env, &fifo)).await;
    assert_denied(&p[0], "fs_read_text_file", "io_error", "pipe");
}

/// §13: the recorded path is redacted before it is bounded; a token-shaped name never reaches an
/// event, and the redaction rule is listed on the event.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn recorded_path_is_redacted() {
    let token = "ghp_0123456789abcdefghijklmnopqrstuvwxyzAB";
    let env = fs_env("fs redact");
    let target = env.workdir.join(format!("{token}.txt"));
    std::fs::write(&target, "hello").unwrap();
    let (p, text) = one_turn(&env, fs_config(&env, &target)).await;
    assert_eq!(text, "read=ok write=ok", "{p:?}");
    let all = serde_json::to_string(&env.events()).unwrap();
    assert!(!all.contains(&token[4..20]), "token fragment in an event");
    assert!(!p[0]["path"].as_str().unwrap().contains(&token[4..20]));
}

/// `(device or volume, inode or file index)` of the file at `path`.
#[cfg(unix)]
fn file_identity(path: &Path) -> (u64, u64) {
    use std::os::unix::fs::MetadataExt;
    let meta = std::fs::metadata(path).unwrap();
    (meta.dev(), meta.ino())
}
#[cfg(windows)]
fn file_identity(path: &Path) -> (u64, u64) {
    let file = std::fs::File::open(path).unwrap();
    let info = winapi_util::file::information(&file).unwrap();
    (info.volume_serial_number(), info.file_index())
}

/// §3 "write by replacing": an existing file is replaced through a temp file and a rename, never
/// rewritten in place (an in-place write would reach every other name of the same file).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn write_replaces_the_file_instead_of_rewriting_it() {
    let env = fs_env("fs replace");
    let target = env.workdir.join("input.txt");
    std::fs::write(&target, "hello").unwrap();
    let out = out_of(&target);
    std::fs::write(&out, "old-content").unwrap();
    let before = file_identity(&out);
    let (p, text) = one_turn(&env, fs_config(&env, &target)).await;
    assert_eq!(text, "read=ok write=ok", "{p:?}");
    assert_eq!(std::fs::read_to_string(&out).unwrap(), "mock-wrote");
    assert_ne!(
        file_identity(&out),
        before,
        "the file was rewritten in place"
    );
}

/// fs_guard duty 1, canonical form: a clean-looking name that leads to a secret or protected
/// location is judged by where it leads (`shared -> .ssh`, `cfg -> .claude`), so dropping the
/// canonical judgement lets both through.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn clean_name_leading_to_a_protected_location_denied() {
    let env = fs_env("fs canonical form");
    std::fs::create_dir_all(env.workdir.join(".ssh")).unwrap();
    std::fs::write(
        env.workdir.join(".ssh").join("known_hosts"),
        "agentdock-p46b-canon",
    )
    .unwrap();
    dir_link(&env.workdir.join(".ssh"), &env.workdir.join("shared"));
    let alias = env.workdir.join("shared").join("known_hosts");
    let (p, text) = one_turn(&env, fs_config(&env, &alias)).await;
    assert!(text.starts_with("read=error -32603 "), "{text}");
    assert_denied(
        &p[0],
        "fs_read_text_file",
        "secret_path",
        ".ssh/known_hosts",
    );
    let all = serde_json::to_string(&env.events()).unwrap();
    assert!(!all.contains("agentdock-p46b-canon"));

    let env = fs_env("fs canonical form write");
    std::fs::create_dir_all(env.workdir.join(".claude")).unwrap();
    std::fs::write(env.workdir.join(".claude").join("notes.txt"), "notes").unwrap();
    dir_link(&env.workdir.join(".claude"), &env.workdir.join("cfg"));
    let alias = env.workdir.join("cfg").join("notes.txt");
    let (p, text) = one_turn(&env, fs_config(&env, &alias)).await;
    assert_eq!(text, "read=ok write=error -32603", "{p:?}");
    assert_denied(
        &p[1],
        "fs_write_text_file",
        "protected_path",
        ".claude/notes.txt.out",
    );
    assert_eq!(entries(&env.workdir.join(".claude")), vec!["notes.txt"]);
}

#[cfg(windows)]
fn remove_dir_link(link: &Path) {
    std::fs::remove_dir(link).unwrap();
}
#[cfg(unix)]
fn remove_dir_link(link: &Path) {
    std::fs::remove_file(link).unwrap();
}

/// fs_guard duty 2: after the first open the agent's input is resolved again and must still be
/// the same `ScopedPath`. Here the file the canonical path names is unchanged (the identity
/// comparison passes), but the agent's own path now leads to another file.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn input_leading_elsewhere_after_the_open_denied() {
    let env = fs_env("fs read retarget");
    let (a, b) = (env.workdir.join("a"), env.workdir.join("b"));
    std::fs::create_dir_all(&a).unwrap();
    std::fs::create_dir_all(&b).unwrap();
    std::fs::write(a.join("f.txt"), "agentdock-p46b-retarget").unwrap();
    std::fs::write(b.join("f.txt"), "other").unwrap();
    let via = env.workdir.join("via");
    dir_link(&a, &via);
    let swaps = Arc::new(AtomicUsize::new(0));
    let hook: FsHook = {
        let (via, b, swaps) = (via.clone(), b.clone(), swaps.clone());
        Arc::new(move |point| {
            if point == FsHookPoint::BetweenReadOpens {
                remove_dir_link(&via);
                dir_link(&b, &via);
                swaps.fetch_add(1, Ordering::SeqCst);
            }
            Box::pin(async { FsHookAction::Continue })
        })
    };
    let cfg = fs_config(&env, &via.join("f.txt"));
    let sid = cfg.session_id.clone();
    let rt = launch(&env, cfg, Some(hook)).await;
    turn(&rt, "go").await.unwrap();
    rt.shutdown(SessionOutcome::Succeeded).await.unwrap();

    assert_eq!(swaps.load(Ordering::SeqCst), 1);
    let text = text_of(&env, &sid);
    assert!(text.starts_with("read=error -32603 "), "{text}");
    assert_denied(
        &handled(&env, &sid)[0],
        "fs_read_text_file",
        "outside_scope",
        "a/f.txt",
    );
    let all = serde_json::to_string(&env.events()).unwrap();
    assert!(!all.contains("agentdock-p46b-retarget"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn relative_path_denied() {
    let env = fs_env("fs relative");
    std::fs::create_dir_all(env.workdir.join("src")).unwrap();
    std::fs::write(env.workdir.join("src").join("x.rs"), "fn x() {}").unwrap();
    let (p, text) = one_turn(&env, fs_config(&env, Path::new("src/x.rs"))).await;

    assert_eq!(text, "read=error -32603 write=error -32603");
    assert_denied(&p[0], "fs_read_text_file", "not_absolute", OUTSIDE);
    assert_denied(&p[1], "fs_write_text_file", "not_absolute", OUTSIDE);
    assert!(!env.workdir.join("src").join("x.rs.out").exists());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn reviewer_write_denied() {
    let env = fs_env("fs reviewer");
    let target = env.workdir.join("input.txt");
    std::fs::write(&target, "hello\n").unwrap();
    let parent_cfg = env.config(mock_agent(), "echo", &[]);
    let parent = parent_cfg.session_id.clone();
    let coding = launch(&env, parent_cfg, None).await;

    let mut cfg = fs_config(&env, &target);
    cfg.command.args.extend(REVIEWER_MODES.map(str::to_owned));
    cfg.role = SessionRole::Review;
    cfg.parent_session_id = Some(parent);
    let sid = cfg.session_id.clone();
    let reviewer = launch(&env, cfg, None).await;
    turn(&reviewer, "go").await.unwrap();
    reviewer.shutdown(SessionOutcome::Succeeded).await.unwrap();
    coding.shutdown(SessionOutcome::Cancelled).await.unwrap();
    assert_replays(&env.store);

    let p = handled(&env, &sid);
    assert_eq!(text_of(&env, &sid), "read=ok write=error -32603");
    assert_eq!(p[0]["decision"], "allowed");
    assert_eq!(p[0]["bytes"], 6);
    assert_denied(
        &p[1],
        "fs_write_text_file",
        "read_only_session",
        "input.txt.out",
    );
    assert!(!out_of(&target).exists());
}

/// P4-1 lexical rules seen through ACP fs on Windows: `\\?\`, ADS, reserved device names and
/// 8.3 short names never reach a file; a differently cased secret is still a secret.
#[cfg(windows)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn windows_path_forms_denied() {
    let env = fs_env("fs forms");
    std::fs::write(env.workdir.join("input.txt"), "hello").unwrap();
    std::fs::write(env.workdir.join("longfilename.txt"), "hello").unwrap();
    std::fs::write(env.workdir.join(".env"), "TOKEN=x").unwrap();
    let wt = env.workdir.to_string_lossy().into_owned();
    let cases: [(String, &str); 5] = [
        (format!(r"\\?\{wt}\input.txt"), "outside_scope"),
        (format!(r"{wt}\input.txt:stream"), "outside_scope"),
        (format!(r"{wt}\CON"), "outside_scope"),
        (format!(r"{wt}\NUL"), "outside_scope"),
        (format!(r"{wt}\LONGFI~1.TXT"), "needs_confirmation"),
    ];
    for (arg, reason) in cases {
        let (p, _) = one_turn(&env, fs_config(&env, Path::new(&arg))).await;
        let last = &p[p.len() - 2..];
        assert_denied(&last[0], "fs_read_text_file", reason, OUTSIDE);
        assert_eq!(last[1]["decision"], "denied", "{arg}: {}", last[1]);
    }
    let (p, _) = one_turn(&env, fs_config(&env, &env.workdir.join(".ENV"))).await;
    let last = &p[p.len() - 2..];
    assert_eq!(last[0]["deny_reason"], "secret_path", "{}", last[0]);
    assert_eq!(
        entries(&env.workdir),
        vec![".ENV.out", ".env", "input.txt", "longfilename.txt"]
            .into_iter()
            .filter(|n| *n != ".ENV.out" || env.workdir.join(n).exists())
            .map(str::to_owned)
            .collect::<Vec<_>>()
    );
}

// ---- test hooks ------------------------------------------------------------------------------

type Calls = Arc<Mutex<Vec<FsHookPoint>>>;

fn fs_log(env: &Env) -> (PathBuf, String) {
    let log = env.dir.path().join("fs log.txt");
    let text = format!("go\nFS-LOG: {}", log.display());
    (log, text)
}

fn log_lines(log: &Path) -> Vec<String> {
    std::fs::read_to_string(log)
        .map(|s| s.lines().map(str::to_owned).collect())
        .unwrap_or_default()
}

/// The store write of the first record is held until the test lets it fail: the agent gets no
/// answer while it is held, then `io_error`; the session's later fs request is refused without
/// being executed or recorded (store failure, P4-6 §5 step 4).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn event_persisted_before_answer() {
    let env = fs_env("fs persist first");
    let target = env.workdir.join("input.txt");
    std::fs::write(&target, "hello\n").unwrap();
    let (entered, release) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    let calls: Calls = Arc::default();
    let hook: FsHook = {
        let (entered, release, calls) = (entered.clone(), release.clone(), calls.clone());
        Arc::new(move |point| {
            calls.lock().unwrap().push(point);
            let (entered, release) = (entered.clone(), release.clone());
            Box::pin(async move {
                if matches!(point, FsHookPoint::BeforeAppend(_)) {
                    entered.notify_one();
                    release.notified().await;
                    return FsHookAction::FailAppend;
                }
                FsHookAction::Continue
            })
        })
    };
    let cfg = fs_config(&env, &target);
    let sid = cfg.session_id.clone();
    let rt = Arc::new(launch(&env, cfg, Some(hook)).await);
    let (log, text) = fs_log(&env);
    let running = {
        let rt = Arc::clone(&rt);
        tokio::spawn(async move { turn(&rt, &text).await })
    };
    tokio::time::timeout(TURN_LIMIT, entered.notified())
        .await
        .expect("the record was never attempted");
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(log_lines(&log).is_empty(), "answered before the record");
    release.notify_one();
    running.await.unwrap().unwrap();

    assert_eq!(log_lines(&log), ["read=error -32603", "write=error -32603"]);
    assert!(handled(&env, &sid).is_empty());
    assert!(!out_of(&target).exists());
    let calls = calls.lock().unwrap().clone();
    assert_eq!(
        calls,
        [
            FsHookPoint::BetweenReadOpens,
            FsHookPoint::BeforeAppend(read_method())
        ],
        "the write was handled"
    );
    rt.shutdown(SessionOutcome::Succeeded).await.unwrap();
    assert_replays(&env.store);
}

/// S09 written by someone else between the decision and the record (the user's cancel landing
/// first): the request is refused and not recorded, and the next turn's requests are handled.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cancelled_turn_race_keeps_fs_running() {
    let env = fs_env("fs race");
    let target = env.workdir.join("input.txt");
    std::fs::write(&target, "hello\n").unwrap();
    let cfg = fs_config(&env, &target);
    let sid = cfg.session_id.clone();
    let fired = Arc::new(AtomicBool::new(false));
    let hook: FsHook = {
        let (store, project, task, sid, fired) = (
            Arc::clone(&env.store),
            env.project.clone(),
            env.task.clone(),
            sid.clone(),
            Arc::clone(&fired),
        );
        Arc::new(move |point| {
            if point == FsHookPoint::BeforeAppend(read_method())
                && !fired.swap(true, Ordering::SeqCst)
            {
                let turn = running_turn(&store, &sid);
                let mut s09 = session_change(
                    SessionState::Active,
                    SessionState::Idle,
                    SessionTrigger::TurnEnded,
                );
                s09.turn_id = Some(turn);
                s09.stop_reason = Some(AcpStopReason::Cancelled);
                append_to(
                    &store,
                    &project,
                    &task,
                    Some(&sid),
                    ActorKind::Adapter,
                    vec![EventBody::SessionStateChanged(s09)],
                )
                .unwrap();
            }
            Box::pin(async { FsHookAction::Continue })
        })
    };
    let rt = launch(&env, cfg, Some(hook)).await;
    let (log, text) = fs_log(&env);
    // The runtime finds the turn already ended when the agent's answer arrives.
    let _ = turn(&rt, &text).await;
    assert!(fired.load(Ordering::SeqCst));
    assert_eq!(log_lines(&log), ["read=error -32603", "write=error -32603"]);
    assert!(handled(&env, &sid).is_empty());
    assert!(!out_of(&target).exists());

    env.wait_state(&sid, SessionState::Idle, Duration::from_secs(10))
        .await;
    turn(&rt, &text).await.unwrap();
    let p = handled(&env, &sid);
    assert_eq!(p.len(), 2, "{p:?}");
    assert_eq!(p[0]["decision"], "allowed");
    assert_eq!(p[1]["decision"], "allowed");
    assert_eq!(
        std::fs::read_to_string(out_of(&target)).unwrap(),
        "mock-wrote"
    );
    rt.shutdown(SessionOutcome::Succeeded).await.unwrap();
}

fn read_method() -> agentdock_core::payload::session::ClientFsMethod {
    agentdock_core::payload::session::ClientFsMethod::FsReadTextFile
}

/// The turn of the session's last `prompt_submitted` transition.
fn running_turn(store: &agentdock_store::Store, sid: &SessionId) -> TurnId {
    let evs: Vec<EventEnvelope> = all_events(store);
    let last = of_session(&evs, sid)
        .into_iter()
        .rev()
        .find(|e| e.payload["trigger"] == "prompt_submitted")
        .expect("a running turn");
    serde_json::from_value(last.payload["turn_id"].clone()).unwrap()
}

/// Between the temp write and the rename, the target's parent is replaced by a link to a
/// directory outside the worktree: the re-check refuses, nothing outside changes, and no
/// AgentDock temp file is left where the agent's path now leads.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn path_swapped_before_rename_denied() {
    let env = fs_env("fs swap");
    let sub = env.workdir.join("sub");
    std::fs::create_dir_all(&sub).unwrap();
    let target = sub.join("f.txt");
    std::fs::write(&target, "inside").unwrap();
    let out = outside_dir(&env, "outside");
    std::fs::write(out.join("f.txt.out"), "outside original").unwrap();
    let moved = env.dir.path().join("moved sub");
    let swaps = Arc::new(AtomicUsize::new(0));
    let hook: FsHook = {
        let (sub, out, moved, swaps) = (sub.clone(), out.clone(), moved.clone(), swaps.clone());
        Arc::new(move |point| {
            if point == FsHookPoint::BeforeRename {
                std::fs::rename(&sub, &moved).unwrap();
                dir_link(&out, &sub);
                swaps.fetch_add(1, Ordering::SeqCst);
            }
            Box::pin(async { FsHookAction::Continue })
        })
    };
    let cfg = fs_config(&env, &target);
    let sid = cfg.session_id.clone();
    let rt = launch(&env, cfg, Some(hook)).await;
    turn(&rt, "go").await.unwrap();
    rt.shutdown(SessionOutcome::Succeeded).await.unwrap();
    assert_replays(&env.store);

    assert_eq!(swaps.load(Ordering::SeqCst), 1);
    let p = handled(&env, &sid);
    assert_eq!(text_of(&env, &sid), "read=ok write=error -32603");
    assert_denied(
        &p[1],
        "fs_write_text_file",
        "outside_scope",
        "sub/f.txt.out",
    );
    assert_eq!(
        std::fs::read_to_string(out.join("f.txt.out")).unwrap(),
        "outside original"
    );
    assert_eq!(entries(&out), vec!["f.txt.out"]);
    assert!(!moved.join("f.txt.out").exists());
}

/// The file is replaced between the read's two opens: the opened handle is no longer the file
/// the path names, so nothing is read (fs_guard caller duty 2).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn file_swapped_between_read_opens_denied() {
    let env = fs_env("fs read swap");
    let target = env.workdir.join("notes.txt");
    std::fs::write(&target, "agentdock-p46b-swap-original").unwrap();
    let swaps = Arc::new(AtomicUsize::new(0));
    let hook: FsHook = {
        let (target, old, swaps) = (target.clone(), env.workdir.join("notes.old"), swaps.clone());
        Arc::new(move |point| {
            if point == FsHookPoint::BetweenReadOpens {
                std::fs::rename(&target, &old).unwrap();
                std::fs::write(&target, "replacement").unwrap();
                swaps.fetch_add(1, Ordering::SeqCst);
            }
            Box::pin(async { FsHookAction::Continue })
        })
    };
    let cfg = fs_config(&env, &target);
    let sid = cfg.session_id.clone();
    let rt = launch(&env, cfg, Some(hook)).await;
    turn(&rt, "go").await.unwrap();
    rt.shutdown(SessionOutcome::Succeeded).await.unwrap();

    assert_eq!(swaps.load(Ordering::SeqCst), 1);
    let text = text_of(&env, &sid);
    assert!(text.starts_with("read=error -32603 "), "{text}");
    assert_denied(
        &handled(&env, &sid)[0],
        "fs_read_text_file",
        "io_error",
        "notes.txt",
    );
    let all = serde_json::to_string(&env.events()).unwrap();
    assert!(!all.contains("agentdock-p46b-swap-original"));
}

/// A trust-rule location reached through a link (`custom -> shared/c`) protects the link target
/// under its own name too (fs_guard caller duty 4).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn linked_trust_rule_target_denied() {
    let rule_config = |env: &Env, target: &Path| {
        let mut cfg = fs_config(env, target);
        cfg.agent_config_paths = vec!["custom/agent-rules".into()];
        cfg
    };
    let rules_in = |env: &Env| {
        let dir = env.workdir.join("shared").join("c").join("agent-rules");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("review.md"), "rules").unwrap();
        dir
    };
    let env = fs_env("fs linked rule");
    let dir = rules_in(&env);
    let (p, text) = one_turn(&env, rule_config(&env, &dir.join("review.md"))).await;
    assert_eq!(text, "read=ok write=ok", "{p:?}");

    let env = fs_env("fs linked rule 2");
    let dir = rules_in(&env);
    dir_link(
        &env.workdir.join("shared").join("c"),
        &env.workdir.join("custom"),
    );
    let (p, text) = one_turn(&env, rule_config(&env, &dir.join("review.md"))).await;
    assert_eq!(text, "read=ok write=error -32603");
    assert_denied(
        &p[1],
        "fs_write_text_file",
        "protected_path",
        "shared/c/agent-rules/review.md.out",
    );
    assert_eq!(entries(&dir), vec!["review.md"]);
}
