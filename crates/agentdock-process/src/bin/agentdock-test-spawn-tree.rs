//! Test helper for `tests/process_tree.rs` (never shipped).
//!
//! - no arguments: start a grandchild (`--child`), print `CHILD_PID=<pid>` and `SELF_PID=<pid>`,
//!   then sleep 600 s;
//! - `--child`: sleep 600 s;
//! - `--stderr-flood`: write 10 MiB to stderr, then print `DONE` on stdout and exit;
//! - `--print-cwd`: print the current directory and exit;
//! - `--exit-on-eof`: read stdin to EOF, then exit 0;
//! - `--fail-on-eof`: read stdin to EOF, then exit 3;
//! - `--tree-exit-on-eof`: like no arguments, but exit 0 at stdin EOF and leave the grandchild
//!   running (a launcher such as `npx` that exits while the real agent lives on);
//! - `--stderr-exit`: write 32 KiB and a final `LAST-LINE` to stderr, then exit 1;
//! - `--stderr-holder`: like `--tree-exit-on-eof`, but the grandchild inherits stderr
//!   (`--stderr-ticker`);
//! - `--stderr-holder-escaped` (Unix): the same with the grandchild in its own process group;
//! - `--stderr-ticker`: write `tick` to stderr every 50 ms until the pipe closes.
#![forbid(unsafe_code)]

use std::io::{Read, Write};
use std::process::{Command, Stdio};
use std::time::Duration;

const SLEEP: Duration = Duration::from_secs(600);

fn main() -> std::io::Result<()> {
    let mode = std::env::args().nth(1);
    let mut out = std::io::stdout().lock();
    match mode.as_deref() {
        None
        | Some("--tree-exit-on-eof")
        | Some("--stderr-holder")
        | Some("--stderr-holder-escaped") => {
            let holder = mode.as_deref().is_some_and(|m| m.contains("holder"));
            let mut command = Command::new(std::env::current_exe()?);
            command
                .arg(if holder { "--stderr-ticker" } else { "--child" })
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(if holder {
                    Stdio::inherit()
                } else {
                    Stdio::null()
                });
            #[cfg(unix)]
            if mode.as_deref() == Some("--stderr-holder-escaped") {
                std::os::unix::process::CommandExt::process_group(&mut command, 0);
            }
            let child = command.spawn()?;
            writeln!(out, "CHILD_PID={}", child.id())?;
            writeln!(out, "SELF_PID={}", std::process::id())?;
            out.flush()?;
            if mode.is_some() {
                let mut sink = Vec::new();
                std::io::stdin().read_to_end(&mut sink)?;
            } else {
                std::thread::sleep(SLEEP);
            }
        }
        Some("--child") => std::thread::sleep(SLEEP),
        Some("--stderr-flood") => {
            let line = [b'x'; 1023];
            let mut err = std::io::stderr().lock();
            for _ in 0..(10 * 1024) {
                err.write_all(&line)?;
                err.write_all(b"\n")?;
            }
            err.flush()?;
            writeln!(out, "DONE")?;
            out.flush()?;
        }
        Some("--stderr-exit") => {
            let mut err = std::io::stderr().lock();
            for _ in 0..32 {
                err.write_all(&[b'x'; 1023])?;
                err.write_all(b"\n")?;
            }
            err.write_all(b"LAST-LINE\n")?;
            err.flush()?;
            std::process::exit(1);
        }
        Some("--stderr-ticker") => loop {
            std::io::stderr().write_all(b"tick\n")?;
            std::thread::sleep(Duration::from_millis(50));
        },
        Some("--print-cwd") => {
            writeln!(out, "{}", std::env::current_dir()?.display())?;
            out.flush()?;
        }
        Some("--exit-on-eof") => {
            let mut sink = Vec::new();
            std::io::stdin().read_to_end(&mut sink)?;
        }
        Some("--fail-on-eof") => {
            let mut sink = Vec::new();
            std::io::stdin().read_to_end(&mut sink)?;
            std::process::exit(3);
        }
        Some(_) => std::process::exit(2),
    }
    Ok(())
}
