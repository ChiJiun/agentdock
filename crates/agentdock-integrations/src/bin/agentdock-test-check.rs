//! Test helper (P6-1a §6): a stand-in for a user's test command. std only, never shipped.
//! The first argument selects the behaviour; see `docs/tasks/P6-1-check-runner.md` §6.

use std::io::{Read, Write};
use std::path::Path;
use std::process::{Command, ExitCode};
use std::time::Duration;

fn sleep_secs(secs: u64) {
    std::thread::sleep(Duration::from_secs(secs));
}

/// Starts this program again with `sleep 600` and writes the child's PID to `pidfile`
/// (written to a temporary name first, then renamed, so a reader never sees a partial file).
/// The child is deliberately never waited for: it is the leftover descendant the runner must kill.
#[allow(clippy::zombie_processes)]
fn spawn_child(pidfile: &str) {
    let me = std::env::current_exe().expect("current_exe");
    let child = Command::new(me)
        .args(["sleep", "600"])
        .spawn()
        .expect("spawn child");
    let tmp = format!("{pidfile}.tmp");
    std::fs::write(&tmp, child.id().to_string()).expect("write pidfile");
    std::fs::rename(&tmp, pidfile).expect("rename pidfile");
}

/// P5-4 fake program: a copy of this helper renamed to `git`, `node`, `bash`, ... that has a file
/// `<its own file name>.out` next to it prints that file, leaves `<file name>.ran` (proof that it
/// was run) and exits 0, whatever the arguments. Optional siblings: `<file name>.exit` holds the
/// exit code; with `<file name>.hang` it never exits (sleeps 600 s after printing).
fn fake_program() -> Option<ExitCode> {
    let me = std::env::current_exe().ok()?;
    let sibling = |ext: &str| {
        let mut p = me.clone().into_os_string();
        p.push(ext);
        std::path::PathBuf::from(p)
    };
    let text = std::fs::read(sibling(".out")).ok()?;
    let _ = std::fs::write(sibling(".ran"), b"");
    let mut stdout = std::io::stdout().lock();
    let _ = stdout.write_all(&text);
    let _ = stdout.flush();
    drop(stdout);
    if sibling(".hang").exists() {
        sleep_secs(600);
    }
    let code = std::fs::read_to_string(sibling(".exit"))
        .ok()
        .and_then(|s| s.trim().parse::<u8>().ok())
        .unwrap_or(0);
    Some(ExitCode::from(code))
}

fn main() -> ExitCode {
    if let Some(code) = fake_program() {
        return code;
    }
    let args: Vec<String> = std::env::args().skip(1).collect();
    let arg = |i: usize| args.get(i).map(String::as_str).unwrap_or_default();
    match arg(0) {
        "exit" => return ExitCode::from(arg(1).parse::<u8>().unwrap_or(1)),
        "print" => {
            let n: usize = arg(1).parse().unwrap_or(0);
            let chunk = vec![b'x'; 64 * 1024];
            let mut out = std::io::stdout().lock();
            let mut left = n;
            while left > 0 {
                let k = left.min(chunk.len());
                if out.write_all(&chunk[..k]).is_err() {
                    return ExitCode::from(2);
                }
                left -= k;
            }
            let _ = out.flush();
        }
        "bad-utf8" => {
            let mut out = std::io::stdout().lock();
            let _ = out.write_all(&[0xff, 0xfe]);
            let _ = out.write_all(b" normal text\n");
            let _ = out.flush();
        }
        "sleep" => sleep_secs(arg(1).parse().unwrap_or(0)),
        "spawn-child" => {
            spawn_child(arg(1));
            sleep_secs(600);
        }
        "spawn-child-exit" => spawn_child(arg(1)),
        "read-stdin" => {
            let mut sink = Vec::new();
            let _ = std::io::stdin().read_to_end(&mut sink);
        }
        "print-env" => {
            let value = std::env::var(arg(1)).unwrap_or_else(|_| "<unset>".to_string());
            print!("{value}");
        }
        "print-secret" => print!("token=ghp_{}", "0".repeat(36)),
        "exec" => {
            let program = Path::new(arg(1));
            return match Command::new(program)
                .args(args.get(2..).unwrap_or_default())
                .status()
            {
                Ok(s) => ExitCode::from(s.code().unwrap_or(1).clamp(0, 255) as u8),
                Err(_) => ExitCode::from(127),
            };
        }
        _ => return ExitCode::from(64),
    }
    ExitCode::SUCCESS
}
