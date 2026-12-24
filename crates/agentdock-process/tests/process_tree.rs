//! P3-2 §6 process-tree tests. Run with `-- --test-threads=1` for clean timing.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use agentdock_process::{
    AgentCommand, AgentProcess, ExitKind, ProcessError, ShutdownTimeouts, STDERR_DRAIN,
    STDERR_TAIL_CAP,
};
use tokio::io::{AsyncBufReadExt, BufReader, Lines};
use tokio::process::ChildStdout;

const SPAWN_TREE: &str = env!("CARGO_BIN_EXE_agentdock-test-spawn-tree");
#[cfg(windows)]
const SUPERVISOR_HOST: &str = env!("CARGO_BIN_EXE_agentdock-test-supervisor-host");

const FAST: ShutdownTimeouts = ShutdownTimeouts {
    stdin_grace: Duration::from_millis(300),
    term_grace: Duration::from_secs(3),
};

/// For tests that expect a graceful exit: a fresh helper exe can take well over 1.5 s to start
/// on Windows (Defender scans it on first launch), so the grace is generous here.
const PATIENT: ShutdownTimeouts = ShutdownTimeouts {
    stdin_grace: Duration::from_secs(10),
    term_grace: Duration::from_secs(3),
};

fn tree_cmd(args: &[&str]) -> AgentCommand {
    AgentCommand {
        program: PathBuf::from(SPAWN_TREE),
        args: args.iter().map(|s| s.to_string()).collect(),
        cwd: std::env::temp_dir(),
        auth_env_names: vec![],
        extra_env: vec![],
    }
}

/// Reads `CHILD_PID=` and `SELF_PID=` from the helper's stdout.
async fn read_pids(lines: &mut Lines<BufReader<ChildStdout>>) -> (u32, u32) {
    let mut child = None;
    let mut me = None;
    let read = async {
        while child.is_none() || me.is_none() {
            let line = lines
                .next_line()
                .await
                .unwrap()
                .expect("helper stdout closed");
            if let Some(v) = line.strip_prefix("CHILD_PID=") {
                child = Some(v.trim().parse().unwrap());
            } else if let Some(v) = line.strip_prefix("SELF_PID=") {
                me = Some(v.trim().parse().unwrap());
            }
        }
    };
    tokio::time::timeout(Duration::from_secs(10), read)
        .await
        .expect("helper did not print its PIDs");
    (child.unwrap(), me.unwrap())
}

#[cfg(windows)]
fn process_alive(pid: u32) -> bool {
    let root = std::env::var_os("SystemRoot").expect("SystemRoot");
    let tasklist = Path::new(&root).join("System32").join("tasklist.exe");
    let out = std::process::Command::new(tasklist)
        .args(["/FI", &format!("PID eq {pid}"), "/NH", "/FO", "CSV"])
        .output()
        .expect("run tasklist");
    assert!(out.status.success(), "tasklist failed: {:?}", out.status);
    let text = String::from_utf8_lossy(&out.stdout);
    let want = format!("\"{pid}\"");
    // CSV row: "image","pid",...; check the image too so a reused PID is not mistaken for ours.
    text.lines().any(|l| {
        let mut fields = l.split(',');
        let image = fields.next().unwrap_or_default();
        fields.next() == Some(want.as_str()) && image.contains("agentdock-test-")
    })
}

#[cfg(unix)]
fn process_alive(pid: u32) -> bool {
    let status = std::process::Command::new("/bin/kill")
        .args(["-0", &pid.to_string()])
        .stderr(std::process::Stdio::null())
        .status()
        .expect("run /bin/kill");
    if !status.success() {
        return false;
    }
    let proc_dir = Path::new("/proc").join(pid.to_string());
    if let Ok(stat) = std::fs::read_to_string(proc_dir.join("stat")) {
        // A zombie counts as gone. Field 3 follows the ")" that closes the command name.
        let state = stat.rsplit_once(')').map(|(_, rest)| rest.trim_start());
        if state.is_some_and(|s| s.starts_with('Z')) {
            return false;
        }
        // A reused PID is not ours. A process in the middle of exiting has already released its
        // memory, so its cmdline also reads empty: it counts as gone here before `try_wait` can
        // see the exit (see `exited_unreaped_within_5s`).
        let cmdline = std::fs::read(proc_dir.join("cmdline")).unwrap_or_default();
        return String::from_utf8_lossy(&cmdline).contains("agentdock-test-");
    }
    true
}

/// Polls `done` every 100 ms for up to 5 s.
async fn within_5s(mut done: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if done() {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

async fn gone_within_5s(pid: u32) -> bool {
    within_5s(|| !process_alive(pid)).await
}

/// Waits up to 5 s until `pid`, a direct child of this test process that nobody has reaped yet,
/// has exited in a way `try_wait` can already see.
///
/// `gone_within_5s` is too early for that on Linux: the kernel releases an exiting process's
/// memory (its cmdline then reads empty, so `process_alive` says gone) well before it turns the
/// process into a waitable zombie (`Z`). In between, `try_wait` still returns `None`.
#[cfg(target_os = "linux")]
async fn exited_unreaped_within_5s(pid: u32) -> bool {
    let stat = Path::new("/proc").join(pid.to_string()).join("stat");
    within_5s(|| {
        let stat = std::fs::read_to_string(&stat).unwrap_or_default();
        // Field 3 (state) follows the ")" that closes the command name.
        stat.rsplit_once(')')
            .is_some_and(|(_, rest)| rest.trim_start().starts_with('Z'))
    })
    .await
}

/// No waitable-exit check without unsafe code here; `rust-windows` has not shown the race.
#[cfg(not(target_os = "linux"))]
async fn exited_unreaped_within_5s(pid: u32) -> bool {
    gone_within_5s(pid).await
}

/// Last-resort cleanup for a failed assertion, so a failing test does not leave orphans.
/// Only ever called with PIDs this test started.
fn force_kill(pid: u32) {
    #[cfg(windows)]
    {
        let root = std::env::var_os("SystemRoot").expect("SystemRoot");
        let taskkill = Path::new(&root).join("System32").join("taskkill.exe");
        let _ = std::process::Command::new(taskkill)
            .args(["/PID", &pid.to_string(), "/F"])
            .output();
    }
    #[cfg(unix)]
    {
        let _ = std::process::Command::new("/bin/kill")
            .args(["-9", &pid.to_string()])
            .output();
    }
}

async fn assert_gone(pids: &[u32]) {
    let mut alive = vec![];
    for &pid in pids {
        if !gone_within_5s(pid).await {
            alive.push(pid);
        }
    }
    for &pid in &alive {
        force_kill(pid);
    }
    assert!(alive.is_empty(), "still running after 5 s: {alive:?}");
}

/// Kills only `pid` (one process this test started), not its descendants: `taskkill /F` without
/// `/T` on Windows (exit code 1), `kill -9` on Unix (killed by a signal, no exit code).
fn kill_direct_child_only(pid: u32) {
    #[cfg(windows)]
    let status = {
        let root = std::env::var_os("SystemRoot").unwrap();
        let taskkill = Path::new(&root).join("System32").join("taskkill.exe");
        std::process::Command::new(taskkill)
            .args(["/PID", &pid.to_string(), "/F"])
            .output()
            .unwrap()
            .status
    };
    #[cfg(unix)]
    let status = std::process::Command::new("/bin/kill")
        .args(["-9", &pid.to_string()])
        .status()
        .unwrap();
    assert!(status.success());
}

#[tokio::test]
async fn rejects_relative_program() {
    let mut cmd = tree_cmd(&[]);
    cmd.program = PathBuf::from("node");
    assert!(matches!(
        AgentProcess::spawn(&cmd),
        Err(ProcessError::RelativeProgram)
    ));
}

#[cfg(windows)]
#[tokio::test]
async fn rejects_cmd_shim_case_insensitive() {
    let mut cmd = tree_cmd(&[]);
    cmd.program = PathBuf::from(r"C:\x\claude-agent-acp.CMD");
    match AgentProcess::spawn(&cmd) {
        Err(ProcessError::ShellShim { ext }) => assert_eq!(ext, "cmd"),
        other => panic!("expected ShellShim, got {other:?}"),
    }
}

#[tokio::test]
async fn shutdown_kills_grandchild() {
    let mut agent = AgentProcess::spawn(&tree_cmd(&[])).unwrap();
    let (stdin, stdout) = agent.take_stdio().unwrap();
    let (child, me) = read_pids(&mut BufReader::new(stdout).lines()).await;
    assert!(process_alive(child), "grandchild should be running");
    drop(stdin);
    assert_eq!(agent.shutdown(FAST).await, ExitKind::Terminated);
    assert_gone(&[child, me]).await;
}

#[tokio::test]
async fn agent_crash_still_reaps_grandchild() {
    let mut agent = AgentProcess::spawn(&tree_cmd(&[])).unwrap();
    let (stdin, stdout) = agent.take_stdio().unwrap();
    let (child, me) = read_pids(&mut BufReader::new(stdout).lines()).await;

    kill_direct_child_only(me);

    tokio::time::timeout(Duration::from_secs(5), agent.wait())
        .await
        .expect("direct child did not exit")
        .unwrap();
    assert!(
        process_alive(child),
        "grandchild must outlive its parent here"
    );

    drop(stdin);
    let kind = agent.shutdown(FAST).await;
    assert!(matches!(kind, ExitKind::Exited { .. }), "{kind:?}");
    assert_gone(&[child]).await;
}

#[tokio::test]
async fn drop_without_shutdown_reaps_tree() {
    let mut agent = AgentProcess::spawn(&tree_cmd(&[])).unwrap();
    let (stdin, stdout) = agent.take_stdio().unwrap();
    let (child, me) = read_pids(&mut BufReader::new(stdout).lines()).await;
    drop(stdin);
    drop(agent);
    assert_gone(&[child, me]).await;
}

/// The most important test: AgentDock itself is killed (TerminateProcess, same as `taskkill /F`)
/// and KILL_ON_JOB_CLOSE must take the agent tree down.
#[cfg(windows)]
#[tokio::test]
async fn host_killed_reaps_tree() {
    use std::io::BufRead;
    use std::process::{Child, Command, Stdio};

    /// Kills the supervisor host if an assertion fails before the test kills it, so a failure
    /// does not leave the host (and, through it, the agent tree) running.
    struct HostGuard(Child);
    impl Drop for HostGuard {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    let mut host = HostGuard(
        Command::new(SUPERVISOR_HOST)
            .arg(SPAWN_TREE)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let host_pid = host.0.id();
    let stdout = host.0.stdout.take().unwrap();
    let pids = std::thread::spawn(move || {
        let (mut child, mut me) = (None, None);
        for line in std::io::BufReader::new(stdout).lines() {
            let line = line.unwrap();
            if let Some(v) = line.strip_prefix("CHILD_PID=") {
                child = Some(v.trim().parse::<u32>().unwrap());
            } else if let Some(v) = line.strip_prefix("SELF_PID=") {
                me = Some(v.trim().parse::<u32>().unwrap());
            }
            if child.is_some() && me.is_some() {
                break;
            }
        }
        (child, me)
    });
    let deadline = Instant::now() + Duration::from_secs(10);
    while !pids.is_finished() && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    if !pids.is_finished() {
        panic!("supervisor host did not print the PIDs");
    }
    let (child, me) = pids.join().unwrap();
    let (child, me) = (child.unwrap(), me.unwrap());
    assert!(process_alive(child) && process_alive(me));

    host.0.kill().unwrap();
    host.0.wait().unwrap();
    assert!(gone_within_5s(host_pid).await);
    assert_gone(&[me, child]).await;
}

#[tokio::test]
async fn stderr_flood_does_not_stall() {
    let mut agent = AgentProcess::spawn(&tree_cmd(&["--stderr-flood"])).unwrap();
    let (stdin, stdout) = agent.take_stdio().unwrap();
    let mut lines = BufReader::new(stdout).lines();
    let line = tokio::time::timeout(Duration::from_secs(10), lines.next_line())
        .await
        .expect("DONE not printed within 10 s: stderr drain stalled the child")
        .unwrap();
    assert_eq!(line.as_deref(), Some("DONE"));
    drop(stdin);
    agent.shutdown(FAST).await;
    let tail = agent.stderr_tail();
    assert!(tail.len() <= STDERR_TAIL_CAP);
    assert!(tail.len() > STDERR_TAIL_CAP / 2, "tail len {}", tail.len());
    assert!(tail.trim_end().ends_with('x'));
}

/// The agent has already exited when `shutdown` starts, and the stderr reader has not run once:
/// the test thread is the whole runtime and never yields before `shutdown`.
#[tokio::test]
async fn stderr_of_an_exited_agent_is_complete_after_shutdown() {
    let mut agent = AgentProcess::spawn(&tree_cmd(&["--stderr-exit"])).unwrap();
    let me = agent.pid().unwrap();
    let exited = std::thread::spawn(move || {
        tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap()
            .block_on(exited_unreaped_within_5s(me))
    })
    .join()
    .unwrap();
    assert!(exited, "--stderr-exit did not exit");
    assert_eq!(agent.stderr_tail(), "", "the stderr reader already ran");

    assert_eq!(
        agent.shutdown(FAST).await,
        ExitKind::Exited { code: Some(1) }
    );
    let tail = agent.stderr_tail();
    assert_eq!(tail.len(), 32 * 1024 + "LAST-LINE\n".len());
    assert!(tail.ends_with("LAST-LINE\n"));
}

/// Starts `mode`, lets the direct child exit and proves that the grandchild holds the stderr
/// pipe: its output still arrives.
async fn exited_agent_with_stderr_holder(mode: &str) -> (AgentProcess, u32) {
    let mut agent = AgentProcess::spawn(&tree_cmd(&[mode])).unwrap();
    let (stdin, stdout) = agent.take_stdio().unwrap();
    let (child, me) = read_pids(&mut BufReader::new(stdout).lines()).await;
    drop(stdin);
    assert!(
        gone_within_5s(me).await,
        "direct child did not exit on stdin EOF"
    );
    assert!(
        stderr_grows_within_5s(&agent).await,
        "grandchild does not hold the stderr pipe"
    );
    (agent, child)
}

async fn stderr_grows_within_5s(agent: &AgentProcess) -> bool {
    let before = agent.stderr_tail().len();
    within_5s(|| agent.stderr_tail().len() > before).await
}

/// A grandchild inside the Job / process group dies with the tree, so its copy of the pipe
/// closes and `shutdown` does not use up `STDERR_DRAIN`.
#[tokio::test]
async fn stderr_held_by_grandchild_in_the_tree_does_not_delay_shutdown() {
    let (mut agent, child) = exited_agent_with_stderr_holder("--stderr-holder").await;
    let started = Instant::now();
    assert_eq!(agent.shutdown(PATIENT).await, ExitKind::ClosedGracefully);
    let took = started.elapsed();
    assert_gone(&[child]).await;
    assert!(took < STDERR_DRAIN, "shutdown took {took:?}");
}

/// A grandchild that left the process group survives `shutdown` and keeps the pipe open.
#[cfg(unix)]
#[tokio::test]
async fn stderr_held_by_escaped_grandchild_is_waited_for_only_briefly() {
    struct KillGuard(u32);
    impl Drop for KillGuard {
        fn drop(&mut self) {
            force_kill(self.0);
        }
    }

    let (mut agent, child) = exited_agent_with_stderr_holder("--stderr-holder-escaped").await;
    let _guard = KillGuard(child);
    let started = Instant::now();
    let kind = tokio::time::timeout(Duration::from_secs(10), agent.shutdown(PATIENT))
        .await
        .expect("shutdown waits for a pipe that stays open");
    let took = started.elapsed();
    assert_eq!(kind, ExitKind::ClosedGracefully);
    assert!(
        stderr_grows_within_5s(&agent).await,
        "the pipe did not stay open past shutdown"
    );
    assert!(
        (STDERR_DRAIN..STDERR_DRAIN + Duration::from_secs(3)).contains(&took),
        "shutdown took {took:?}"
    );
}

#[tokio::test]
async fn cwd_with_space_and_cjk() {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("agent dock 測試-{}-{nanos}", std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    /// Removes the temp dir even when an assertion below fails.
    struct DirGuard(PathBuf);
    impl Drop for DirGuard {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let guard = DirGuard(dir.clone());

    let mut cmd = tree_cmd(&["--print-cwd"]);
    cmd.cwd = dir.clone();
    let mut agent = AgentProcess::spawn(&cmd).unwrap();
    let (stdin, stdout) = agent.take_stdio().unwrap();
    let line = tokio::time::timeout(
        Duration::from_secs(10),
        BufReader::new(stdout).lines().next_line(),
    )
    .await
    .unwrap()
    .unwrap()
    .unwrap();
    drop(stdin);
    agent.shutdown(FAST).await;
    drop(agent);

    let printed = std::fs::canonicalize(PathBuf::from(line.trim_end())).unwrap();
    let expected = std::fs::canonicalize(&dir).unwrap();
    drop(guard);
    assert!(!dir.exists(), "temp dir not removed");
    assert_eq!(printed, expected);
}

#[tokio::test]
async fn graceful_close_when_agent_exits_on_stdin_eof() {
    let mut agent = AgentProcess::spawn(&tree_cmd(&["--exit-on-eof"])).unwrap();
    let kind = agent.shutdown(PATIENT).await;
    assert_eq!(kind, ExitKind::ClosedGracefully);
    assert_eq!(agent.wait().await.unwrap(), Some(0));
}

/// The direct child exits on stdin EOF but leaves a grandchild behind: shutdown must still kill
/// the whole Job / group (PR #25 `runtime.test.mjs` line 328 scenario).
#[tokio::test]
async fn graceful_close_still_reaps_leftover_grandchild() {
    let mut agent = AgentProcess::spawn(&tree_cmd(&["--tree-exit-on-eof"])).unwrap();
    let (stdin, stdout) = agent.take_stdio().unwrap();
    let (child, me) = read_pids(&mut BufReader::new(stdout).lines()).await;
    // The caller closes stdin itself (the `take_stdio` contract) and the agent may finish
    // before `shutdown` even starts. Wait for that on purpose so this test always takes that
    // path (a timing race on any platform): a clean exit on EOF must still count as graceful.
    drop(stdin);
    assert!(
        gone_within_5s(me).await,
        "direct child did not exit on stdin EOF"
    );
    assert!(
        process_alive(child),
        "grandchild must outlive its parent here"
    );
    assert_eq!(agent.shutdown(PATIENT).await, ExitKind::ClosedGracefully);
    assert_gone(&[child, me]).await;
}

/// Nobody took or closed stdin and the agent ended on its own before `shutdown`: `Exited`.
#[tokio::test]
async fn exit_before_shutdown_with_stdin_held_is_exited() {
    let mut agent = AgentProcess::spawn(&tree_cmd(&["--print-cwd"])).unwrap();
    let me = agent.pid().unwrap();
    // `shutdown` classifies by what its `try_wait` sees (P3-2 step 6), so wait until the exit is
    // visible to it, not just until the process looks gone.
    assert!(
        exited_unreaped_within_5s(me).await,
        "--print-cwd did not exit"
    );
    assert_eq!(
        agent.shutdown(FAST).await,
        ExitKind::Exited { code: Some(0) }
    );
}

/// The caller took stdin and still holds it; the direct child is killed from outside and
/// nobody called `wait()`. It did not close on EOF, so it is `Exited`, not a graceful close.
#[tokio::test]
async fn killed_while_caller_holds_stdin_is_exited() {
    let mut agent = AgentProcess::spawn(&tree_cmd(&["--exit-on-eof"])).unwrap();
    let (stdin, stdout) = agent.take_stdio().unwrap();
    let me = agent.pid().unwrap();
    kill_direct_child_only(me);
    assert!(gone_within_5s(me).await, "direct child was not killed");
    let kind = agent.shutdown(FAST).await;
    #[cfg(windows)]
    assert_eq!(kind, ExitKind::Exited { code: Some(1) });
    #[cfg(unix)]
    assert_eq!(kind, ExitKind::Exited { code: None });
    drop((stdin, stdout));
}

/// The caller closes stdin and the agent exits non-zero on that EOF: `Exited` with the code,
/// whether the exit is seen before `shutdown` starts or during its grace wait.
#[tokio::test]
async fn nonzero_exit_on_eof_is_exited() {
    // Exit seen during the grace wait (most of the time; either order must give the same).
    let mut agent = AgentProcess::spawn(&tree_cmd(&["--fail-on-eof"])).unwrap();
    let (stdin, _stdout) = agent.take_stdio().unwrap();
    drop(stdin);
    assert_eq!(
        agent.shutdown(PATIENT).await,
        ExitKind::Exited { code: Some(3) }
    );

    // Exit already happened before `shutdown` starts.
    let mut agent = AgentProcess::spawn(&tree_cmd(&["--fail-on-eof"])).unwrap();
    let (stdin, _stdout) = agent.take_stdio().unwrap();
    let me = agent.pid().unwrap();
    drop(stdin);
    assert!(gone_within_5s(me).await, "--fail-on-eof did not exit");
    assert_eq!(
        agent.shutdown(FAST).await,
        ExitKind::Exited { code: Some(3) }
    );
}

#[tokio::test]
async fn shutdown_is_idempotent() {
    let mut agent = AgentProcess::spawn(&tree_cmd(&[])).unwrap();
    let (stdin, stdout) = agent.take_stdio().unwrap();
    let (child, me) = read_pids(&mut BufReader::new(stdout).lines()).await;
    drop(stdin);
    let first = agent.shutdown(FAST).await;
    let started = Instant::now();
    let second = agent.shutdown(FAST).await;
    assert!(started.elapsed() < Duration::from_millis(100));
    assert_eq!(first, second);
    assert_eq!(first, ExitKind::Terminated);
    assert!(agent.take_stdio().is_none());
    assert_gone(&[child, me]).await;
}
