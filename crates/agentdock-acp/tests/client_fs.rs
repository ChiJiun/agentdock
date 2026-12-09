//! P4-6a §6: ACP client `fs/*` forwarding against the mock agent's `fs-client` scenario
//! (`crates/agentdock-mock-agent/README.md`). The facade only queues and forwards the requests;
//! nothing here reads or writes the files the agent names.

mod common;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use agentdock_acp::{
    AcpConnection, AcpError, AcpEvent, AcpSessionId, AcpTimeouts, ClientOptions, FsRequest,
    FsResponse, FsTicket, InitializeInfo, StopReason, MAX_FS_WRITE_BYTES,
};
use common::*;
use tokio::sync::mpsc::Receiver;
use tokio::task::JoinHandle;

/// One byte over the facade's 4 MiB write cap.
const OVERSIZED_WRITE: usize = 4 * 1024 * 1024 + 1;
/// `あ` is 3 bytes in UTF-8: this many are over the cap in bytes, far under it in characters.
const OVERSIZED_CHARS: usize = 4 * 1024 * 1024 / 3 + 1;
const _: () =
    assert!(OVERSIZED_CHARS * 3 > MAX_FS_WRITE_BYTES && OVERSIZED_CHARS < MAX_FS_WRITE_BYTES);

struct Harness {
    conn: Arc<AcpConnection>,
    info: InitializeInfo,
    rx: Receiver<AcpEvent>,
    session: AcpSessionId,
    target: PathBuf,
    dir: TempDir,
}

/// Starts `fs-client` with `--arg <dir>/input.txt`. The file is never created: the facade
/// must not touch it.
async fn start(opts: ClientOptions) -> Harness {
    let dir = TempDir::new("fs-client");
    let target = dir.path().join("input.txt");
    let mut cmd = command(mock_agent(), "fs-client", dir.path());
    cmd.args.push("--arg".into());
    cmd.args.push(target.to_string_lossy().into_owned());
    let (conn, info, rx) = AcpConnection::start(&cmd, AcpTimeouts::default(), opts)
        .await
        .expect("start");
    let session = conn.new_session(dir.path()).await.expect("session/new");
    Harness {
        conn: Arc::new(conn),
        info,
        rx,
        session,
        target,
        dir,
    }
}

fn enabled() -> ClientOptions {
    ClientOptions { client_fs: true }
}

impl Harness {
    fn prompt(&self, text: &str) -> JoinHandle<Result<StopReason, AcpError>> {
        let conn = Arc::clone(&self.conn);
        let session = self.session.clone();
        let text = text.to_owned();
        tokio::spawn(async move { conn.prompt(&session, &text).await })
    }

    fn out_path(&self) -> String {
        format!("{}.out", self.target.to_string_lossy())
    }
}

async fn finished(handle: JoinHandle<Result<StopReason, AcpError>>) -> StopReason {
    tokio::time::timeout(Duration::from_secs(20), handle)
        .await
        .expect("prompt timed out")
        .expect("prompt task panicked")
        .expect("prompt failed")
}

/// Waits for the next `FsRequested`, appending the text of skipped updates to `text`.
async fn wait_fs(rx: &mut Receiver<AcpEvent>, text: &mut String) -> (FsTicket, FsRequest) {
    loop {
        match next_event(rx, Duration::from_secs(20)).await {
            Some(AcpEvent::FsRequested {
                ticket, request, ..
            }) => return (ticket, request),
            Some(AcpEvent::SessionUpdate { update, .. }) => {
                text.push_str(chunk_text(&update).unwrap_or_default());
            }
            other => panic!("expected an fs request, got {other:?}"),
        }
    }
}

fn no_fs_event(events: &[AcpEvent]) {
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, AcpEvent::FsRequested { .. })),
        "{events:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fs_not_advertised_by_default() {
    let mut h = start(ClientOptions::default()).await;
    assert_eq!(h.info.client_advertised["fs"]["readTextFile"], false);
    assert_eq!(h.info.client_advertised["fs"]["writeTextFile"], false);
    assert_eq!(h.info.client_advertised["terminal"], false);
    let stop = finished(h.prompt("go")).await;
    assert_eq!(stop, StopReason::EndTurn);
    let (text, others) = drain_now(&mut h.rx);
    assert_eq!(text, "read=error -32601 write=error -32601");
    no_fs_event(&others);
    h.conn.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fs_advertised_when_enabled() {
    let mut h = start(enabled()).await;
    assert_eq!(h.info.client_advertised["fs"]["readTextFile"], true);
    assert_eq!(h.info.client_advertised["fs"]["writeTextFile"], true);
    assert_eq!(h.info.client_advertised["terminal"], false);
    let prompt = h.prompt("go");
    let mut text = String::new();
    let (read, request) = wait_fs(&mut h.rx, &mut text).await;
    assert_eq!(
        request,
        FsRequest::Read {
            path: h.target.to_string_lossy().into_owned(),
            line: None,
            limit: None,
        }
    );
    h.conn
        .respond_fs(
            read,
            FsResponse::ReadOk {
                content: "x".into(),
            },
        )
        .unwrap();
    let (write, request) = wait_fs(&mut h.rx, &mut text).await;
    assert!(write > read, "tickets grow: {read:?} {write:?}");
    assert_eq!(
        request,
        FsRequest::Write {
            path: h.out_path(),
            content: "mock-wrote".into(),
        }
    );
    h.conn.respond_fs(write, FsResponse::WriteOk).unwrap();
    assert_eq!(finished(prompt).await, StopReason::EndTurn);
    assert!(!h.target.exists() && !PathBuf::from(h.out_path()).exists());
    h.conn.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn respond_fs_answers_agent() {
    let mut h = start(enabled()).await;
    let prompt = h.prompt("go");
    let mut text = String::new();
    let (read, _) = wait_fs(&mut h.rx, &mut text).await;
    h.conn
        .respond_fs(
            read,
            FsResponse::ReadOk {
                content: "x".into(),
            },
        )
        .unwrap();
    // Answered once: a second answer is refused and sends nothing.
    assert!(matches!(
        h.conn.respond_fs(
            read,
            FsResponse::ReadOk {
                content: "y".into()
            }
        ),
        Err(AcpError::UnknownTicket)
    ));
    let (write, _) = wait_fs(&mut h.rx, &mut text).await;
    h.conn.respond_fs(write, FsResponse::WriteOk).unwrap();
    assert_eq!(finished(prompt).await, StopReason::EndTurn);
    let (rest, others) = drain_now(&mut h.rx);
    text.push_str(&rest);
    assert_eq!(text, "read=ok write=ok");
    no_fs_event(&others);

    // A refusal reaches the agent with AgentDock's code and fixed message.
    let prompt = h.prompt("go");
    let mut text = String::new();
    let (read, _) = wait_fs(&mut h.rx, &mut text).await;
    let refused = FsResponse::Refused {
        code: -32603,
        message: "path is outside the workspace",
    };
    h.conn.respond_fs(read, refused).unwrap();
    let (write, _) = wait_fs(&mut h.rx, &mut text).await;
    h.conn.respond_fs(write, FsResponse::WriteOk).unwrap();
    assert_eq!(finished(prompt).await, StopReason::EndTurn);
    text.push_str(&drain_now(&mut h.rx).0);
    assert_eq!(text, "read=error -32603 write=ok");
    h.conn.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn oversized_write_rejected_by_facade() {
    let mut h = start(enabled()).await;
    let prompt = h.prompt(&format!("WRITE-BYTES: {OVERSIZED_WRITE}"));
    let mut text = String::new();
    let (read, _) = wait_fs(&mut h.rx, &mut text).await;
    h.conn
        .respond_fs(
            read,
            FsResponse::ReadOk {
                content: "x".into(),
            },
        )
        .unwrap();
    assert_eq!(finished(prompt).await, StopReason::EndTurn);
    let (rest, others) = drain_now(&mut h.rx);
    text.push_str(&rest);
    assert_eq!(text, "read=ok write=error -32602");
    no_fs_event(&others);
    h.conn.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn close_drains_fs_queue() {
    let mut h = start(enabled()).await;
    let log = h.dir.path().join("fs answers.log");
    let _prompt = h.prompt(&format!("FS-LOG: {}", log.to_string_lossy()));
    let mut text = String::new();
    let (read, _) = wait_fs(&mut h.rx, &mut text).await;
    h.conn.shutdown().await;
    // The mock appends each answer the moment it arrives, before it sends anything else.
    let logged = std::fs::read_to_string(&log).unwrap_or_default();
    assert_eq!(
        logged.lines().next(),
        Some("read=error -32603"),
        "{logged:?}"
    );
    assert!(matches!(
        h.conn.respond_fs(
            read,
            FsResponse::ReadOk {
                content: "x".into()
            }
        ),
        Err(AcpError::UnknownTicket)
    ));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn write_of_exactly_the_cap_is_forwarded() {
    let mut h = start(enabled()).await;
    let prompt = h.prompt(&format!("WRITE-BYTES: {MAX_FS_WRITE_BYTES}"));
    let mut text = String::new();
    let (read, _) = wait_fs(&mut h.rx, &mut text).await;
    let ok = FsResponse::ReadOk {
        content: "x".into(),
    };
    h.conn.respond_fs(read, ok).unwrap();
    let (write, request) = wait_fs(&mut h.rx, &mut text).await;
    match request {
        FsRequest::Write { content, .. } => assert_eq!(content.len(), MAX_FS_WRITE_BYTES),
        other => panic!("expected the write, got {other:?}"),
    }
    h.conn.respond_fs(write, FsResponse::WriteOk).unwrap();
    assert_eq!(finished(prompt).await, StopReason::EndTurn);
    text.push_str(&drain_now(&mut h.rx).0);
    assert_eq!(text, "read=ok write=ok");
    h.conn.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn write_cap_counts_bytes_not_characters() {
    let mut h = start(enabled()).await;
    let prompt = h.prompt(&format!("WRITE-CHARS: {OVERSIZED_CHARS} あ"));
    let mut text = String::new();
    let (read, _) = wait_fs(&mut h.rx, &mut text).await;
    let ok = FsResponse::ReadOk {
        content: "x".into(),
    };
    h.conn.respond_fs(read, ok).unwrap();
    assert_eq!(finished(prompt).await, StopReason::EndTurn);
    let (rest, others) = drain_now(&mut h.rx);
    text.push_str(&rest);
    assert_eq!(text, "read=ok write=error -32602");
    no_fs_event(&others);
    h.conn.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn response_of_the_wrong_kind_is_refused_and_reported() {
    let mut h = start(enabled()).await;
    let prompt = h.prompt("FS-MESSAGES: on");
    let mut text = String::new();
    let (read, _) = wait_fs(&mut h.rx, &mut text).await;
    assert!(matches!(
        h.conn.respond_fs(read, FsResponse::WriteOk),
        Err(AcpError::FsResponseMismatch)
    ));
    // The ticket is used up all the same.
    assert!(matches!(
        h.conn.respond_fs(read, FsResponse::WriteOk),
        Err(AcpError::UnknownTicket)
    ));
    let (write, _) = wait_fs(&mut h.rx, &mut text).await;
    let wrong = FsResponse::ReadOk {
        content: "x".into(),
    };
    assert!(matches!(
        h.conn.respond_fs(write, wrong),
        Err(AcpError::FsResponseMismatch)
    ));
    assert_eq!(finished(prompt).await, StopReason::EndTurn);
    text.push_str(&drain_now(&mut h.rx).0);
    assert_eq!(
        text,
        "read=error -32603 file operation failed write=error -32603 file operation failed"
    );
    h.conn.shutdown().await;
}
