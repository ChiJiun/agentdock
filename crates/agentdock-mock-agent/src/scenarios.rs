//! Scenario behavior. Each scenario lists only what differs from `echo`.

use std::process::{exit, Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::wire;
use crate::{send, sleep_bounded, write_raw, Ctx, Msg};

const CANCEL_METHOD: &str = "session/cancel";
const PERM_1: &str = "mock-perm-1";
const PERM_2: &str = "mock-perm-2";
/// Written by the `scripted` edit flow so tests can prove an edit did (not) happen.
const EDIT_MARKER: &str = "edited-by-mock";
const FAKE_TOKEN_ZEROS: usize = 36;
const MAX_EDIT_REPEAT: u32 = 50;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scenario {
    Echo,
    Permission,
    Slow,
    HangInit,
    WrongVersion,
    ExitEarly,
    ExitMidTurn,
    EarlyUpdate,
    BadBytes,
    Oversize,
    UnknownNotification,
    PromptError,
    PromptErrorData,
    PromptAuthRequired,
    Stubborn,
    OrphanStdio,
    SleepForever,
    Flood,
    SecretEcho,
    AuthRequired,
    PermissionTwo,
    PermissionFault,
    Scripted,
    Modes,
    ModesLocked,
    ModesAuthRequired,
    ConfigOptions,
    ConfigOptionsLocked,
    NoModes,
    FsClient,
    HangSession,
    StderrEnv,
    AgyLike,
    ChildInCwd,
}

impl Scenario {
    pub fn parse(name: &str) -> Option<Self> {
        Some(match name {
            "echo" => Self::Echo,
            "permission" => Self::Permission,
            "slow" => Self::Slow,
            "hang-init" => Self::HangInit,
            "wrong-version" => Self::WrongVersion,
            "exit-early" => Self::ExitEarly,
            "exit-mid-turn" => Self::ExitMidTurn,
            "early-update" => Self::EarlyUpdate,
            "bad-bytes" => Self::BadBytes,
            "oversize" => Self::Oversize,
            "unknown-notification" => Self::UnknownNotification,
            "prompt-error" => Self::PromptError,
            "prompt-error-data" => Self::PromptErrorData,
            "prompt-auth-required" => Self::PromptAuthRequired,
            "stubborn" => Self::Stubborn,
            "orphan-stdio" => Self::OrphanStdio,
            "sleep-forever" => Self::SleepForever,
            "flood" => Self::Flood,
            "secret-echo" => Self::SecretEcho,
            "auth-required" => Self::AuthRequired,
            "permission-two" => Self::PermissionTwo,
            "permission-fault" => Self::PermissionFault,
            "scripted" => Self::Scripted,
            "modes" => Self::Modes,
            "modes-locked" => Self::ModesLocked,
            "modes-auth-required" => Self::ModesAuthRequired,
            "config-options" => Self::ConfigOptions,
            "config-options-locked" => Self::ConfigOptionsLocked,
            "no-modes" => Self::NoModes,
            "fs-client" => Self::FsClient,
            "hang-session" => Self::HangSession,
            "stderr-env" => Self::StderrEnv,
            "agy-like" => Self::AgyLike,
            "child-in-cwd" => Self::ChildInCwd,
            _ => return None,
        })
    }
}

/// Handles one message from the main loop. Requests (`id` + `method`) are always answered
/// unless the scenario says otherwise; notifications and stray responses are ignored.
pub fn dispatch(ctx: &Ctx, msg: &Value) {
    if is_cancel(msg) && matches!(ctx.scenario, Scenario::Scripted | Scenario::EarlyUpdate) {
        // No prompt is running (a running prompt reads its own messages).
        ctx.stray_cancel.set(true);
        return;
    }
    let (Some(method), Some(id)) = (msg.get("method").and_then(Value::as_str), msg.get("id"))
    else {
        return;
    };
    let params = msg.get("params");
    // Recorded in every scenario before anything is answered, so `set-calls` also lists the
    // set requests a scenario refuses with -32601.
    if let Some(call) = describe_set_call(method, params) {
        announce_set_call(ctx, &call);
        record_set_call(call);
    }
    match method {
        "initialize" => match ctx.scenario {
            Scenario::HangInit => {}
            Scenario::WrongVersion => send(&wire::result(id, wire::initialize_result(2))),
            Scenario::AuthRequired => send(&wire::result(id, wire::initialize_result_with_auth())),
            Scenario::AgyLike => {
                let options = AgyOptions::parse(ctx.arg.as_deref());
                send(&wire::result(id, agy_initialize_result(options.version)));
            }
            _ => send(&wire::result(id, wire::initialize_result(1))),
        },
        "session/new" => match ctx.scenario {
            Scenario::AuthRequired => {
                send(&wire::error_data(
                    id,
                    -32000,
                    "Authentication required",
                    failure_data(),
                ));
            }
            Scenario::EarlyUpdate => {
                send(&wire::result(id, new_session_result(ctx)));
                // Right after the response: the client may not have stored the session id yet.
                send(&wire::text_chunk("early update"));
            }
            Scenario::Modes | Scenario::ModesLocked | Scenario::ModesAuthRequired => {
                send(&wire::result(id, modes_session_result()));
            }
            Scenario::AgyLike => {
                let options = AgyOptions::parse(ctx.arg.as_deref());
                send(&wire::result(id, agy_session_result(options.start)));
            }
            Scenario::ConfigOptions | Scenario::ConfigOptionsLocked => {
                send(&wire::result(id, config_session_result(None)));
            }
            // Never answered; the grandchild lets a test prove the client ends the whole tree.
            Scenario::HangSession => {
                let pid = spawn_grandchild(false, None);
                eprintln!("mock hang-session: grandchild {pid}");
                eprintln!("mock hang-session: not answering session/new");
            }
            Scenario::ChildInCwd => {
                let cwd = params.and_then(|p| p.get("cwd")).and_then(Value::as_str);
                if cwd.is_none() || spawn_grandchild(false, cwd) == 0 {
                    send(&wire::error(id, -32603, "child did not start"));
                } else {
                    send(&wire::result(id, new_session_result(ctx)));
                }
            }
            // `no-modes` answers exactly like `echo`: neither `modes` nor `configOptions`.
            _ => send(&wire::result(id, new_session_result(ctx))),
        },
        "session/prompt" => run_prompt(ctx, id, &prompt_text(params)),
        "session/set_mode" if ctx.scenario == Scenario::Modes => set_mode(id, params),
        "session/set_mode" if ctx.scenario == Scenario::AgyLike => agy_set_mode(ctx, id),
        // `modes-locked`: the modes are offered, but no switch is allowed.
        "session/set_mode" if ctx.scenario == Scenario::ModesLocked => {
            send(&wire::error(id, -32603, "Mode change refused"));
        }
        "session/set_mode" if ctx.scenario == Scenario::ModesAuthRequired => {
            send(&wire::error_data(
                id,
                -32000,
                "Authentication required",
                failure_data(),
            ));
        }
        "session/set_mode" if offered_modes(ctx).is_some() => answer_offered_mode(ctx, id, params),
        "session/set_config_option" if ctx.scenario == Scenario::ConfigOptions => {
            set_config_option(id, params);
        }
        // `config-options-locked`: the options are offered, but no option can be changed.
        "session/set_config_option" if ctx.scenario == Scenario::ConfigOptionsLocked => {
            send(&wire::error(id, -32603, "Config change refused"));
        }
        _ => send(&wire::error(id, -32601, "Method not found")),
    }
}

/// Called when stdin reached EOF and the main loop ended.
pub fn after_eof(ctx: &Ctx) {
    if ctx.scenario == Scenario::Stubborn {
        // Ignores stdin EOF on purpose; bounded so a failing test cannot leak it forever.
        sleep_bounded();
    }
}

/// `error.data` as the ACP TypeScript SDK sends it for an unexpected exception: the reason is only
/// in `details`. The token and the `Bearer` value are fakes.
fn failure_data() -> Value {
    let token = format!("ghp_{}", "0".repeat(FAKE_TOKEN_ZEROS));
    json!({"details": format!(
        "connect ECONNREFUSED api.example.test:443; token {token}; Bearer abcdefgh!tail-of-the-secret"
    )})
}

fn run_prompt(ctx: &Ctx, id: &Value, text: &str) {
    if let Some(modes) = offered_modes(ctx) {
        let back = modes.report(&modes.start);
        drift(ctx, modes.drift, &back, |m| {
            answer_offered_mode(ctx, &m["id"], m.get("params"));
        });
    }
    match ctx.scenario {
        Scenario::Permission => permission(ctx, id),
        Scenario::Slow => slow(ctx, id),
        Scenario::ExitMidTurn => {
            send(&wire::text_chunk("partial reply"));
            exit(4);
        }
        Scenario::BadBytes => {
            write_raw(&[0xFF, 0xFE, 0xC3, 0x28, b'\n']);
            write_raw(b"this is not json\n");
            send(&wire::text_chunk("still connected after bad bytes"));
            end_turn(id);
        }
        Scenario::Oversize => {
            oversize();
        }
        Scenario::UnknownNotification => {
            send(&wire::vendor_ping());
            send(&wire::text_chunk_with_meta("update with _meta"));
            echo(id, text);
        }
        Scenario::PromptError => send(&wire::error(id, -32603, "boom")),
        Scenario::PromptErrorData => {
            send(&wire::error_data(
                id,
                -32603,
                "Internal error",
                failure_data(),
            ));
        }
        Scenario::PromptAuthRequired => {
            send(&wire::text_chunk("Failed to authenticate"));
            let token = format!("ghp_{}", "0".repeat(FAKE_TOKEN_ZEROS));
            send(&wire::error(
                id,
                -32000,
                &format!("Authentication required: token {token}"),
            ));
        }
        Scenario::Stubborn => {
            let pid = spawn_grandchild(false, None);
            send(&wire::text_chunk(&format!("grandchild pid {pid}")));
            end_turn(id);
        }
        Scenario::OrphanStdio => {
            // The grandchild inherits stdout, so the pipe stays open after this process exits.
            // The pid text is an addition to the spec so tests can clean the grandchild up.
            let pid = spawn_grandchild(true, None);
            send(&wire::text_chunk(&format!("grandchild pid {pid}")));
            end_turn(id);
            std::thread::sleep(Duration::from_millis(100));
            exit(0);
        }
        Scenario::Flood => {
            for _ in 0..10_000 {
                send(&wire::text_chunk("0123456789"));
            }
            end_turn(id);
        }
        Scenario::SecretEcho => {
            let token = format!("ghp_{}", "0".repeat(FAKE_TOKEN_ZEROS));
            send(&wire::text_chunk(&format!("token {token} end")));
            end_turn(id);
        }
        Scenario::PermissionTwo => permission_two(ctx, id),
        Scenario::PermissionFault => permission_fault(ctx),
        // `early-update` prompts follow the `scripted` directives (no directive → `echo`).
        Scenario::Scripted | Scenario::EarlyUpdate => scripted(ctx, id, text),
        Scenario::Modes => {
            if !FIRST_PROMPT_SEEN.replace(true) {
                send(&mode_update("code"));
            }
            report_set_calls(id);
        }
        Scenario::ConfigOptions | Scenario::ModesLocked | Scenario::ConfigOptionsLocked => {
            report_set_calls(id);
        }
        Scenario::FsClient => fs_client(ctx, id, text),
        Scenario::AgyLike => agy_prompt(ctx, id, text),
        // The remaining scenarios fail earlier (initialize/session/new) or never read stdin.
        Scenario::Echo
        | Scenario::HangInit
        | Scenario::WrongVersion
        | Scenario::ExitEarly
        | Scenario::SleepForever
        | Scenario::AuthRequired
        | Scenario::ModesAuthRequired
        | Scenario::NoModes
        | Scenario::HangSession
        | Scenario::StderrEnv
        | Scenario::ChildInCwd => echo(id, text),
    }
}

// ---- modes / config-options (P3-10) ------------------------------------------------------

thread_local! {
    /// Every `session/set_mode` / `session/set_config_option` request received, in order, as
    /// `set_mode <modeId>` / `set_config_option <configId>=<value>` (also the refused ones).
    static SET_CALLS: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
    /// `modes`: the first prompt has run (it sends the mode change once).
    static FIRST_PROMPT_SEEN: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

const MODE_IDS: [(&str, &str); 2] = [("ask", "Ask"), ("code", "Code")];

fn modes_session_result() -> Value {
    let modes: Vec<Value> = MODE_IDS
        .iter()
        .map(|(id, name)| json!({"id": id, "name": name}))
        .collect();
    json!({"sessionId": wire::SESSION_ID,
           "modes": {"currentModeId": "ask", "availableModes": modes}})
}

// ---- --modes -----------------------------------------------------------------------------

/// `--modes <id>,<id>...[;start=<id>][;set=refuse|auth][;drift=<n>][;report=option]`: the modes of
/// a scenario that offers none itself.
pub struct OfferedModes {
    /// Empty: `session/new` answers without `modes`, as without the flag.
    ids: Vec<String>,
    /// `currentModeId` of the `session/new` answer (default: the first one), and the mode a drift
    /// goes back to.
    start: String,
    /// How every `session/set_mode` of an offered mode is refused.
    set: Option<String>,
    /// Before each turn the agent goes back to `start` this many times.
    drift: usize,
    /// A drift is reported by a `config_option_update` instead of a `current_mode_update`, and
    /// so is every accepted `session/set_mode`.
    by_option: bool,
}

impl OfferedModes {
    pub fn parse(text: &str) -> Self {
        let mut parts = text.split(';');
        let ids: Vec<String> = parts
            .next()
            .unwrap_or_default()
            .split(',')
            .filter(|id| !id.is_empty())
            .map(str::to_owned)
            .collect();
        let mut modes = Self {
            start: ids.first().cloned().unwrap_or_default(),
            ids,
            set: None,
            drift: 0,
            by_option: false,
        };
        for part in parts {
            match part.split_once('=') {
                Some(("start", id)) => modes.start = id.to_owned(),
                Some(("set", how @ ("refuse" | "auth"))) => modes.set = Some(how.to_owned()),
                Some(("drift", n)) => modes.drift = n.parse().unwrap_or_else(|_| exit(2)),
                Some(("report", "option")) => modes.by_option = true,
                _ => {
                    eprintln!("mock-agent: unknown --modes option {part}");
                    exit(2);
                }
            }
        }
        modes
    }

    fn report(&self, mode: &str) -> Value {
        if !self.by_option {
            return mode_update(mode);
        }
        let values: Vec<Value> = self
            .ids
            .iter()
            .map(|id| json!({"value": id, "name": id}))
            .collect();
        config_option_update(json!([{"id": "mode", "name": "Mode", "category": "mode",
            "type": "select", "currentValue": mode, "options": values}]))
    }
}

/// `--modes`, unless the scenario offers modes itself.
fn offered_modes(ctx: &Ctx) -> Option<&OfferedModes> {
    let own = matches!(
        ctx.scenario,
        Scenario::Modes
            | Scenario::ModesLocked
            | Scenario::ModesAuthRequired
            | Scenario::ConfigOptions
            | Scenario::ConfigOptionsLocked
            | Scenario::AgyLike
    );
    ctx.modes.as_ref().filter(|m| !own && !m.ids.is_empty())
}

fn new_session_result(ctx: &Ctx) -> Value {
    let mut result = wire::new_session_result();
    if let Some(modes) = offered_modes(ctx) {
        let available: Vec<Value> = modes
            .ids
            .iter()
            .map(|id| json!({"id": id, "name": id}))
            .collect();
        result["modes"] = json!({"currentModeId": modes.start, "availableModes": available});
    }
    result
}

fn answer_offered_mode(ctx: &Ctx, id: &Value, params: Option<&Value>) {
    let Some(modes) = offered_modes(ctx) else {
        return;
    };
    let wanted = param_str(params, "modeId");
    let offered = modes.ids.iter().any(|m| m == wanted);
    if modes.by_option && offered && modes.set.is_none() {
        send(&modes.report(wanted));
    }
    send(&match modes.set.as_deref() {
        _ if !offered => wire::error(id, -32602, "Invalid params"),
        Some("auth") => wire::error_data(id, -32000, "Authentication required", failure_data()),
        Some(_) => wire::error(id, -32603, "Mode change refused"),
        None => wire::result(id, json!({})),
    });
}

/// `n` times: sends `report`, then hands the client's `session/set_mode` to `answer`.
fn drift(ctx: &Ctx, n: usize, report: &Value, answer: impl Fn(&Value)) {
    for _ in 0..n {
        send(report);
        let deadline = Instant::now() + DRIFT_WAIT;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match ctx.recv_timeout(left) {
                None => break,
                Some(Msg::Eof) => exit(0),
                Some(Msg::Json(m)) if m["method"] == "session/set_mode" => {
                    if let Some(call) = describe_set_call("session/set_mode", m.get("params")) {
                        record_set_call(call);
                    }
                    answer(&m);
                    break;
                }
                Some(Msg::Json(m)) => answer_stray(&m),
            }
        }
    }
}

/// How long a drift waits for the client's `session/set_mode` before it goes on without one.
const DRIFT_WAIT: Duration = Duration::from_secs(3);

// ---- agy-like (P3-12) --------------------------------------------------------------------

/// `--arg <version>` is reported verbatim; without it there is no `agentInfo` at all.
fn agy_initialize_result(version: Option<&str>) -> Value {
    let mut result = wire::initialize_result(1);
    if let Some(version) = version {
        result["agentInfo"] = json!({"name": "Antigravity ACP Server", "version": version});
    }
    result
}

fn agy_session_result(start: &str) -> Value {
    let modes = ["default", "accept-edits", "auto", "plan"].map(|id| json!({"id": id, "name": id}));
    json!({"sessionId": wire::SESSION_ID,
           "modes": {"currentModeId": start, "availableModes": modes}})
}

/// `--arg <version>[;start=<mode>][;reset=refuse|slow][;hold=<file>][;mirror=option][;drift=<n>]
/// [;verdict=<json>]` (no `;` in the JSON).
struct AgyOptions<'a> {
    version: Option<&'a str>,
    /// `currentModeId` of the `session/new` answer (default `auto`, as the real CLI).
    start: &'a str,
    /// How every `session/set_mode` after the first one is answered.
    reset: Option<&'a str>,
    /// They are answered only once this file exists.
    hold: Option<&'a str>,
    /// A drift is reported by the `mode` config option too, right before its reset is answered.
    mirror: bool,
    /// Drifts of every turn that has no `DRIFT` line.
    drift: usize,
    /// The verdict block of a prompt with a `Verdict nonce`, as `--arg` of `scripted`.
    verdict: Option<&'a str>,
}

impl<'a> AgyOptions<'a> {
    fn parse(arg: Option<&'a str>) -> Self {
        let mut parts = arg.unwrap_or_default().split(';');
        let mut options = Self {
            version: parts.next().filter(|v| !v.is_empty()),
            start: "auto",
            reset: None,
            hold: None,
            mirror: false,
            drift: 0,
            verdict: None,
        };
        for part in parts {
            match part.split_once('=') {
                Some(("start", mode)) => options.start = mode,
                Some(("reset", how)) => options.reset = Some(how),
                Some(("hold", file)) => options.hold = Some(file),
                Some(("mirror", "option")) => options.mirror = true,
                Some(("drift", n)) => options.drift = n.parse().unwrap_or_else(|_| exit(2)),
                Some(("verdict", json)) => options.verdict = Some(json),
                _ => {
                    eprintln!("mock-agent: unknown agy-like option {part}");
                    exit(2);
                }
            }
        }
        options
    }
}

/// Accepts every mode; `reset=refuse` answers all but the first request with an error,
/// `reset=slow` answers them after [`AGY_SLOW_RESET`]. Recorded by `dispatch` / `agy_drift`.
fn agy_set_mode(ctx: &Ctx, id: &Value) {
    let first = SET_CALLS.with(|calls| calls.borrow().len() <= 1);
    let options = AgyOptions::parse(ctx.arg.as_deref());
    if let Some(file) = options.hold.filter(|_| !first) {
        wait_for_file(file);
    }
    match options.reset {
        Some("refuse") if !first => {
            send(&wire::error(id, -32603, "Mode change refused"));
            return;
        }
        Some("slow") if !first => std::thread::sleep(AGY_SLOW_RESET),
        _ => {}
    }
    send(&wire::result(id, json!({})));
}

/// Until `file` exists, at most [`AGY_FILE_WAIT`].
fn wait_for_file(file: &str) {
    let deadline = Instant::now() + AGY_FILE_WAIT;
    while !std::path::Path::new(file).exists() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
}

const AGY_FILE_WAIT: Duration = Duration::from_secs(120);
const AGY_SLOW_RESET: Duration = Duration::from_millis(1500);

/// `n` times: reports mode `auto`, then answers the client's `session/set_mode`.
fn agy_drift(ctx: &Ctx, n: usize) {
    drift(ctx, n, &mode_update("auto"), |m| {
        if AgyOptions::parse(ctx.arg.as_deref()).mirror {
            let auto = config_options(Some(("mode", "auto")));
            send(&config_option_update(auto));
        }
        agy_set_mode(ctx, &m["id"]);
    });
}

/// `DRIFT: <n>` before the turn's end and `DRIFT-AFTER: <n>` after it ([`agy_drift`]);
/// `REVIEW: call|request <value>`: a permission request that carries
/// `_meta.antigravity.autoReview` on its tool call or on the request itself; with
/// `DRIFT-WHEN: <file>` the mode drifts once while that request is unanswered, when the file
/// exists. Without `REVIEW` the turn follows the `scripted` directives.
fn agy_prompt(ctx: &Ctx, id: &Value, text: &str) {
    let count = |name| directive(text, name).and_then(|n| n.parse::<usize>().ok());
    let drift = AgyOptions::parse(ctx.arg.as_deref()).drift;
    agy_drift(ctx, count("DRIFT").unwrap_or(drift));
    match directive(text, "REVIEW").and_then(|r| r.split_once(' ')) {
        Some((place, value)) => {
            let mut request = wire::request_permission(PERM_1, "call_1", "Run tests");
            let meta = json!({"antigravity": {"autoReview": value}});
            match place {
                "call" => request["params"]["toolCall"]["_meta"] = meta,
                _ => request["params"]["_meta"] = meta,
            }
            send(&wire::tool_call("call_1", "Run tests", "cargo test"));
            send(&request);
            if let Some(file) = directive(text, "DRIFT-WHEN") {
                wait_for_file(file);
                agy_drift(ctx, 1);
            }
            match wait_answers(ctx, &[PERM_1]).as_deref() {
                Some([answer]) if *answer != Answer::Cancelled => {
                    send(&wire::text_chunk(&format!("permission={}", answer.label())));
                    end_turn(id);
                }
                _ => cancelled(id),
            }
        }
        None => scripted(ctx, id, text),
    }
    agy_drift(ctx, count("DRIFT-AFTER").unwrap_or(0));
}

/// `configOptions` with categories `mode`, `model` (grouped values) and `thought_level`, plus
/// four options a client must never set because they are not category `mode`: no category,
/// `model_config`, `speed` and `Mode` (different letter case).
/// `changed` replaces one option's `currentValue` (the `session/set_config_option` answer).
fn config_options(changed: Option<(&str, &str)>) -> Value {
    let current = |config_id: &str, default: &str| -> String {
        match changed {
            Some((id, value)) if id == config_id => value.to_owned(),
            _ => default.to_owned(),
        }
    };
    json!([
        {"id": "mode", "name": "Mode", "category": "mode", "type": "select",
         "currentValue": current("mode", "ask"),
         "options": [{"value": "ask", "name": "Ask"}, {"value": "code", "name": "Code"}]},
        {"id": "model", "name": "Model", "category": "model", "type": "select",
         "currentValue": current("model", "mock-model-a"),
         "options": [
            {"group": "fast", "name": "Fast", "options": [{"value": "mock-model-a", "name": "A"}]},
            {"group": "smart", "name": "Smart", "options": [{"value": "mock-model-b", "name": "B"}]}]},
        {"id": "effort", "name": "Thought level", "category": "thought_level", "type": "select",
         "currentValue": current("effort", "medium"),
         "options": [{"value": "low", "name": "Low"}, {"value": "medium", "name": "Medium"},
                     {"value": "high", "name": "High"}]},
        {"id": "auto", "name": "Auto approve", "type": "select",
         "currentValue": current("auto", "off"),
         "options": [{"value": "off", "name": "Off"}, {"value": "on", "name": "On"}]},
        {"id": "reasoning", "name": "Reasoning", "category": "model_config", "type": "select",
         "currentValue": current("reasoning", "default"),
         "options": [{"value": "default", "name": "Default"}, {"value": "verbose", "name": "Verbose"}]},
        {"id": "speed", "name": "Speed", "category": "speed", "type": "select",
         "currentValue": current("speed", "normal"),
         "options": [{"value": "normal", "name": "Normal"}, {"value": "fast", "name": "Fast"}]},
        {"id": "legacy-mode", "name": "Legacy mode", "category": "Mode", "type": "select",
         "currentValue": current("legacy-mode", "ask"),
         "options": [{"value": "ask", "name": "Ask"}, {"value": "code", "name": "Code"}]}
    ])
}

fn config_session_result(changed: Option<(&str, &str)>) -> Value {
    json!({"sessionId": wire::SESSION_ID, "configOptions": config_options(changed)})
}

fn mode_update(mode_id: &str) -> Value {
    json!({"jsonrpc":"2.0","method":"session/update","params":{"sessionId":wire::SESSION_ID,
        "update":{"sessionUpdate":"current_mode_update","currentModeId":mode_id}}})
}

fn config_option_update(options: Value) -> Value {
    json!({"jsonrpc":"2.0","method":"session/update","params":{"sessionId":wire::SESSION_ID,
        "update":{"sessionUpdate":"config_option_update","configOptions":options}}})
}

fn param_str<'a>(params: Option<&'a Value>, name: &str) -> &'a str {
    params
        .and_then(|p| p.get(name))
        .and_then(Value::as_str)
        .unwrap_or_default()
}

/// How long `modes`, `modes-locked`, `config-options` and `config-options-locked` wait before
/// answering a set request when `--arg <file>` is given.
const SET_ANSWER_DELAY: Duration = Duration::from_millis(1500);

/// With `--arg <file>` in the four scenarios that handle set requests: appends the
/// `set-calls` entry as one line to the file (flushed) the moment the request arrives, then
/// waits [`SET_ANSWER_DELAY`] before the request is answered. Tests watch the file to check
/// what the client did between sending the request and getting its answer.
fn announce_set_call(ctx: &Ctx, call: &str) {
    let handles_set = matches!(
        ctx.scenario,
        Scenario::Modes
            | Scenario::ModesLocked
            | Scenario::ConfigOptions
            | Scenario::ConfigOptionsLocked
    );
    let Some(path) = ctx.arg.as_deref().filter(|_| handles_set) else {
        return;
    };
    let written = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .and_then(|mut file| {
            use std::io::Write;
            writeln!(file, "{call}")?;
            file.flush()
        });
    if written.is_err() {
        eprintln!("mock-agent: cannot record the set request");
        exit(3);
    }
    std::thread::sleep(SET_ANSWER_DELAY);
}

fn record_set_call(call: String) {
    SET_CALLS.with(|calls| calls.borrow_mut().push(call));
}

/// `value` of a `session/set_config_option` request as `set-calls` shows it (a string as is,
/// anything else as JSON).
fn shown_value(params: Option<&Value>) -> String {
    match params.and_then(|p| p.get("value")) {
        Some(Value::String(s)) => s.clone(),
        Some(other) => other.to_string(),
        None => String::new(),
    }
}

/// The `set-calls` entry of a `session/set_mode` / `session/set_config_option` request;
/// `None` for every other method.
fn describe_set_call(method: &str, params: Option<&Value>) -> Option<String> {
    match method {
        "session/set_mode" => Some(format!("set_mode {}", param_str(params, "modeId"))),
        "session/set_config_option" => Some(format!(
            "set_config_option {}={}",
            param_str(params, "configId"),
            shown_value(params)
        )),
        _ => None,
    }
}

/// Accepts an offered mode id (empty result); anything else is `-32602`. Recorded by
/// `dispatch`.
fn set_mode(id: &Value, params: Option<&Value>) {
    let mode_id = param_str(params, "modeId");
    if MODE_IDS.iter().any(|(offered, _)| *offered == mode_id) {
        send(&wire::result(id, json!({})));
    } else {
        send(&wire::error(id, -32602, "Invalid params"));
    }
}

/// Accepts a value the option offers and answers the full `configOptions` with it applied
/// (not remembered for later answers); anything else is `-32602`. Recorded by `dispatch`.
fn set_config_option(id: &Value, params: Option<&Value>) {
    let config_id = param_str(params, "configId");
    let value = params.and_then(|p| p.get("value"));
    let shown = shown_value(params);
    let offered = config_options(None).as_array().is_some_and(|options| {
        options
            .iter()
            .find(|o| o["id"] == config_id)
            .is_some_and(|o| config_values(o).contains(&shown))
    });
    if offered && matches!(value, Some(Value::String(_))) {
        send(&wire::result(
            id,
            json!({"configOptions": config_options(Some((config_id, &shown)))}),
        ));
    } else {
        send(&wire::error(id, -32602, "Invalid params"));
    }
}

/// The select values of one option, flattened from groups.
fn config_values(option: &Value) -> Vec<String> {
    let mut out = Vec::new();
    for entry in option["options"].as_array().into_iter().flatten() {
        match entry["options"].as_array() {
            Some(group) => out.extend(
                group
                    .iter()
                    .filter_map(|o| o["value"].as_str().map(str::to_owned)),
            ),
            None => out.extend(entry["value"].as_str().map(str::to_owned)),
        }
    }
    out
}

/// Final message of a `modes` / `config-options` turn: `set-calls: <calls joined by "; ">`
/// or `set-calls: none`, then `end_turn`.
fn report_set_calls(id: &Value) {
    let calls = SET_CALLS.with(|calls| calls.borrow().join("; "));
    let calls = if calls.is_empty() {
        "none".to_owned()
    } else {
        calls
    };
    send(&wire::text_chunk(&format!("set-calls: {calls}")));
    end_turn(id);
}

fn end_turn(id: &Value) {
    send(&wire::result(id, wire::prompt_result("end_turn")));
}

fn cancelled(id: &Value) {
    send(&wire::result(id, wire::prompt_result("cancelled")));
}

/// First `text` block of `session/prompt`.
fn prompt_text(params: Option<&Value>) -> String {
    params
        .and_then(|p| p.get("prompt"))
        .and_then(Value::as_array)
        .and_then(|blocks| {
            blocks
                .iter()
                .find(|b| b.get("type").and_then(Value::as_str) == Some("text"))
        })
        .and_then(|b| b.get("text"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned()
}

/// Splits the text into 3 chunks on char boundaries; the chunks concatenate to the input.
fn echo(id: &Value, text: &str) {
    let chars: Vec<char> = text.chars().collect();
    let size = chars.len().div_ceil(3).max(1);
    let mut chunks: Vec<String> = chars.chunks(size).map(|c| c.iter().collect()).collect();
    chunks.resize(3, String::new());
    for chunk in &chunks {
        send(&wire::text_chunk(chunk));
    }
    end_turn(id);
}

fn is_cancel(msg: &Value) -> bool {
    msg.get("method").and_then(Value::as_str) == Some(CANCEL_METHOD)
}

/// Requests that arrive while a scenario waits are still answered.
fn answer_stray(msg: &Value) {
    if let (Some(_), Some(id)) = (msg.get("method"), msg.get("id")) {
        send(&wire::error(id, -32601, "Method not found"));
    }
}

/// Waits up to `dur`; true when `session/cancel` arrived. EOF ends the process.
fn wait_or_cancel(ctx: &Ctx, dur: Duration) -> bool {
    let deadline = Instant::now() + dur;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        match ctx.recv_timeout(left) {
            None => return false,
            Some(Msg::Eof) => exit(0),
            Some(Msg::Json(m)) if is_cancel(&m) => return true,
            Some(Msg::Json(m)) => answer_stray(&m),
        }
    }
}

/// Blocks until `session/cancel` arrives, ignoring everything else. EOF ends the process.
fn wait_for_cancel(ctx: &Ctx) {
    loop {
        match ctx.recv() {
            Msg::Eof => exit(0),
            Msg::Json(m) if is_cancel(&m) => return,
            Msg::Json(m) => answer_stray(&m),
        }
    }
}

fn slow(ctx: &Ctx, id: &Value) {
    for i in 0..50 {
        send(&wire::text_chunk(&format!("chunk {i} ")));
        if wait_or_cancel(ctx, Duration::from_millis(200)) {
            cancelled(id);
            return;
        }
    }
    end_turn(id);
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Answer {
    Selected(String),
    Cancelled,
}

impl Answer {
    /// Parses a client response to `session/request_permission`. An error response or an
    /// unrecognizable shape counts as cancelled.
    fn from_response(msg: &Value) -> Self {
        let outcome = msg.get("result").and_then(|r| r.get("outcome"));
        let kind = outcome
            .and_then(|o| o.get("outcome"))
            .and_then(Value::as_str);
        match (kind, outcome.and_then(|o| o.get("optionId"))) {
            (Some("selected"), Some(Value::String(option))) => Self::Selected(option.clone()),
            _ => Self::Cancelled,
        }
    }

    /// `<optionId or cancelled>`, as used by the `permission-two` text.
    fn label(&self) -> &str {
        match self {
            Self::Selected(option) => option,
            Self::Cancelled => "cancelled",
        }
    }
}

/// Waits for the responses to the given request ids (any order). `None` when
/// `session/cancel` arrives first. EOF ends the process.
fn wait_answers(ctx: &Ctx, ids: &[&str]) -> Option<Vec<Answer>> {
    let mut answers: Vec<Option<Answer>> = vec![None; ids.len()];
    loop {
        match ctx.recv() {
            Msg::Eof => exit(0),
            Msg::Json(m) if is_cancel(&m) => return None,
            Msg::Json(m) => {
                let slot = m
                    .get("id")
                    .and_then(Value::as_str)
                    .filter(|_| m.get("method").is_none())
                    .and_then(|got| ids.iter().position(|want| *want == got));
                match slot {
                    Some(i) => answers[i] = Some(Answer::from_response(&m)),
                    None => answer_stray(&m),
                }
            }
        }
        if answers.iter().all(Option::is_some) {
            return Some(answers.into_iter().flatten().collect());
        }
    }
}

fn permission(ctx: &Ctx, id: &Value) {
    send(&wire::tool_call("call_1", "Run tests", "cargo test"));
    send(&wire::request_permission(PERM_1, "call_1", "Run tests"));
    let answer = wait_answers(ctx, &[PERM_1]).and_then(|a| a.into_iter().next());
    finish_single_permission(id, answer, || Ok(()));
}

/// Shared tail of `permission` and the scripted edit flow. `on_allow` performs the side effect
/// of an allowed tool call; an `Err` marks the tool call failed.
fn finish_single_permission(
    id: &Value,
    answer: Option<Answer>,
    on_allow: impl FnOnce() -> Result<(), String>,
) {
    match answer {
        None | Some(Answer::Cancelled) => cancelled(id),
        Some(Answer::Selected(option)) if option == "allow-once" => match on_allow() {
            Ok(()) => {
                send(&wire::tool_call_done("call_1", "completed"));
                send(&wire::text_chunk("approved"));
                end_turn(id);
            }
            Err(_) => {
                send(&wire::tool_call_done("call_1", "failed"));
                send(&wire::text_chunk("edit failed"));
                end_turn(id);
            }
        },
        // `reject-once` and any option id the mock did not offer.
        Some(Answer::Selected(_)) => {
            send(&wire::tool_call_done("call_1", "failed"));
            send(&wire::text_chunk("denied"));
            end_turn(id);
        }
    }
}

fn permission_two(ctx: &Ctx, id: &Value) {
    send(&wire::tool_call("call_1", "Run tests", "cargo test"));
    send(&wire::tool_call("call_2", "Run lint", "cargo clippy"));
    // Back to back, before any answer: a parallel-permission agent.
    send(&wire::request_permission(PERM_1, "call_1", "Run tests"));
    send(&wire::request_permission(PERM_2, "call_2", "Run lint"));
    let Some(answers) = wait_answers(ctx, &[PERM_1, PERM_2]) else {
        cancelled(id);
        return;
    };
    let label = |i: usize| answers.get(i).map_or("cancelled", Answer::label);
    send(&wire::text_chunk(&format!(
        "perm1={} perm2={}",
        label(0),
        label(1)
    )));
    if answers.contains(&Answer::Cancelled) {
        cancelled(id);
    } else {
        end_turn(id);
    }
}

fn permission_fault(ctx: &Ctx) {
    send(&wire::tool_call("call_1", "Run tests", "cargo test"));
    send(&wire::request_permission(PERM_1, "call_1", "Run tests"));
    // `<mode>@<gate file>`: the fault waits for the gate file instead of a fixed delay, so a
    // test can let it happen only after the client has recorded the request.
    let (mode, gate) = match ctx.arg.as_deref().map(|a| a.split_once('@')) {
        Some(Some((mode, gate))) => (Some(mode), Some(gate)),
        _ => (ctx.arg.as_deref(), None),
    };
    match gate {
        Some(gate) => {
            let deadline = std::time::Instant::now() + Duration::from_secs(60);
            while !std::path::Path::new(gate).exists() && std::time::Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(10));
            }
        }
        None => std::thread::sleep(Duration::from_millis(300)),
    }
    match mode {
        Some("oversize") => oversize(),
        // `exit` and the default.
        _ => exit(5),
    }
}

/// 64 MiB of `A` (1 MiB per write) without a newline, then sleep.
fn oversize() {
    let block = vec![b'A'; 1024 * 1024];
    for _ in 0..64 {
        write_raw(&block);
    }
    sleep_bounded();
    exit(0);
}

/// Starts this binary as `--scenario sleep-forever` and returns its pid (0 if it did not start).
/// stdin and stderr are always null; stdout is inherited only for `orphan-stdio`. `cwd` is its
/// working directory (none: this process's).
// The grandchild is meant to outlive the mock, so the "zombie process" lint does not apply.
#[allow(clippy::zombie_processes)]
fn spawn_grandchild(inherit_stdout: bool, cwd: Option<&str>) -> u32 {
    let Ok(exe) = std::env::current_exe() else {
        return 0;
    };
    let stdout = if inherit_stdout {
        Stdio::inherit()
    } else {
        Stdio::null()
    };
    let mut command = Command::new(exe);
    if let Some(cwd) = cwd {
        command.current_dir(cwd);
    }
    command
        .args(["--scenario", "sleep-forever"])
        .stdin(Stdio::null())
        .stdout(stdout)
        .stderr(Stdio::null())
        .spawn()
        .map_or(0, |child| child.id())
}

// ---- fs-client (P4-6a) -------------------------------------------------------------------

const FS_READ_ID: &str = "mock-fs-1";
const FS_WRITE_ID: &str = "mock-fs-2";

/// `ok`, or `error <code>` for an error response (or an unrecognizable shape: `error none`);
/// with `messages`, `error <code> <message>`.
fn fs_answer_label(msg: &Value, messages: bool) -> String {
    if msg.get("result").is_some() {
        return "ok".to_owned();
    }
    let error = msg.get("error");
    let code = error.and_then(|e| e.get("code")).and_then(Value::as_i64);
    let message = error.and_then(|e| e.get("message")).and_then(Value::as_str);
    match (code, messages) {
        (Some(code), true) => format!("error {code} {}", message.unwrap_or("none")),
        (Some(code), false) => format!("error {code}"),
        (None, _) => "error none".to_owned(),
    }
}

/// Sends one client request and waits for its answer; other requests are answered `-32601`.
/// With `FS-LOG: <path>` the line `<name>=<label>` is appended to the file the moment the
/// answer arrives. EOF ends the process; `session/cancel` is ignored.
fn fs_call(
    ctx: &Ctx,
    request: &Value,
    req_id: &str,
    name: &str,
    log: Option<&str>,
    messages: bool,
) -> String {
    send(request);
    loop {
        match ctx.recv() {
            Msg::Eof => exit(0),
            Msg::Json(m) if m.get("method").is_none() && m["id"] == req_id => {
                let label = fs_answer_label(&m, messages);
                if let Some(path) = log {
                    let line = format!("{name}={label}");
                    let written = std::fs::OpenOptions::new()
                        .create(true)
                        .append(true)
                        .open(path)
                        .and_then(|mut file| {
                            use std::io::Write;
                            writeln!(file, "{line}")?;
                            file.flush()
                        });
                    if written.is_err() {
                        exit(3);
                    }
                }
                return label;
            }
            Msg::Json(m) => answer_stray(&m),
        }
    }
}

/// `fs/read_text_file` for `--arg`, then `fs/write_text_file` for `<arg>.out` with content
/// `mock-wrote` (`WRITE-BYTES: <n>`: `n` bytes of `a` instead; `WRITE-CHARS: <n> <c>`: `n`
/// copies of the character `c`; both capped at [`MAX_MOCK_WRITE`] bytes), then the text
/// `read=<label> write=<label>` and `end_turn` (`FS-MESSAGES: on`: the labels carry the error
/// message). The mock itself never touches either file.
fn fs_client(ctx: &Ctx, id: &Value, text: &str) {
    let path = ctx.arg.clone().unwrap_or_default();
    let log = directive(text, "FS-LOG");
    let messages = directive(text, "FS-MESSAGES") == Some("on");
    let content = write_content(text);
    let read = json!({"jsonrpc":"2.0","id":FS_READ_ID,"method":"fs/read_text_file",
        "params":{"sessionId":wire::SESSION_ID,"path":path}});
    let read = fs_call(ctx, &read, FS_READ_ID, "read", log, messages);
    let write = json!({"jsonrpc":"2.0","id":FS_WRITE_ID,"method":"fs/write_text_file",
        "params":{"sessionId":wire::SESSION_ID,"path":format!("{path}.out"),"content":content}});
    let write = fs_call(ctx, &write, FS_WRITE_ID, "write", log, messages);
    send(&wire::text_chunk(&format!("read={read} write={write}")));
    end_turn(id);
}

/// Upper bound of a `fs-client` write, so a typo in a test cannot make the mock allocate
/// gigabytes. Eight times the facade's 4 MiB cap.
const MAX_MOCK_WRITE: usize = 32 * 1024 * 1024;

fn write_content(text: &str) -> String {
    if let Some(n) = directive(text, "WRITE-BYTES").and_then(|n| n.parse::<usize>().ok()) {
        return "a".repeat(n.min(MAX_MOCK_WRITE));
    }
    let chars = directive(text, "WRITE-CHARS").and_then(|v| {
        let (n, c) = v.split_once(' ')?;
        let mut c = c.chars();
        Some((n.parse::<usize>().ok()?, c.next()?))
    });
    match chars {
        Some((n, c)) => c.to_string().repeat(n.min(MAX_MOCK_WRITE / c.len_utf8())),
        None => "mock-wrote".to_owned(),
    }
}

// ---- scripted ----------------------------------------------------------------------------

/// Value of the first line that is exactly `NAME: value` (matched at the start of the line,
/// case-sensitively; a trailing `\r` is ignored).
fn directive<'a>(text: &'a str, name: &str) -> Option<&'a str> {
    text.lines().find_map(|line| {
        line.strip_prefix(name)
            .and_then(|rest| rest.strip_prefix(':'))
            .map(str::trim)
    })
}

#[derive(Clone, Copy)]
enum OnCancel {
    Exit,
    Oversize,
    Ignore,
    End,
    /// `TICKS` only: on `session/cancel`, request a permission, wait for its answer, then
    /// answer the prompt `cancelled` (an edit flow treats it like `end`).
    Ask,
}

impl OnCancel {
    fn parse(value: &str) -> Option<Self> {
        match value {
            "exit" => Some(Self::Exit),
            "oversize" => Some(Self::Oversize),
            "ignore" => Some(Self::Ignore),
            "end" => Some(Self::End),
            "ask" => Some(Self::Ask),
            _ => None,
        }
    }
}

/// Every `AFTER: <ms> <text>` line, in order (a line without a valid `<ms>` is skipped).
fn after_lines(text: &str) -> Vec<(u64, String)> {
    text.lines()
        .filter_map(|line| line.trim_end_matches('\r').strip_prefix("AFTER:"))
        .filter_map(|rest| {
            let rest = rest.trim_start();
            let (ms, said) = rest.split_once(' ').unwrap_or((rest, ""));
            ms.parse().ok().map(|ms| (ms, said.to_owned()))
        })
        .collect()
}

/// `TICKS: <n> <ms>`: `n` chunks `tick <i> `, `<ms>` apart, then `end_turn`. `session/cancel`
/// meanwhile → `cancelled` (with `ON-CANCEL: ask`: a permission request first).
fn ticks(ctx: &Ctx, id: &Value, value: &str, on_cancel: Option<OnCancel>) {
    let mut parts = value.split_whitespace().map(str::parse::<u64>);
    let (Some(Ok(n)), Some(Ok(ms))) = (parts.next(), parts.next()) else {
        end_turn(id);
        return;
    };
    for i in 0..n {
        send(&wire::text_chunk(&format!("tick {i} ")));
        if wait_or_cancel(ctx, Duration::from_millis(ms)) {
            if matches!(on_cancel, Some(OnCancel::Ask)) {
                send(&wire::tool_call("call_1", "Run tests", "cargo test"));
                send(&wire::request_permission(PERM_1, "call_1", "Run tests"));
                let _ = wait_answers(ctx, &[PERM_1]);
            }
            cancelled(id);
            return;
        }
    }
    end_turn(id);
}

fn scripted(ctx: &Ctx, id: &Value, text: &str) {
    if ctx.stray_cancel.replace(false) {
        send(&wire::text_chunk("STRAY-CANCEL"));
    }
    scripted_turn(ctx, id, text);
    // After the turn's answer: text between turns.
    for (ms, said) in after_lines(text) {
        std::thread::sleep(Duration::from_millis(ms).min(crate::MAX_SLEEP));
        send(&wire::text_chunk(&said));
    }
}

fn scripted_turn(ctx: &Ctx, id: &Value, text: &str) {
    let prompt_nonce = directive(text, "Verdict nonce");
    let on_cancel = directive(text, "ON-CANCEL").and_then(OnCancel::parse);
    let mark = directive(text, "ANSWER-MARK");
    let verdict = match ctx.scenario {
        Scenario::AgyLike => AgyOptions::parse(ctx.arg.as_deref()).verdict,
        _ => ctx.arg.as_deref(),
    };
    if let (Some(path), Some(_)) = (directive(text, "REVIEWER-EDIT-PATH"), prompt_nonce) {
        scripted_edit(ctx, id, path, on_cancel, mark);
    } else if let (Some(path), Some(_)) = (directive(text, "REVIEWER-READ-PATH"), prompt_nonce) {
        scripted_read(ctx, id, path, on_cancel);
    } else if let (Some(nonce), Some(verdict)) = (prompt_nonce, verdict) {
        // `--nonce` overrides the nonce found in the prompt.
        let n = ctx.nonce.as_deref().unwrap_or(nonce);
        send(&wire::text_chunk(&format!(
            "<<<AGENTDOCK-VERDICT {n}>>>\n{verdict}\n<<<END-AGENTDOCK-VERDICT {n}>>>"
        )));
        end_turn(id);
    } else if let Some(path) = directive(text, "EDIT-PATH") {
        scripted_edit(ctx, id, path, on_cancel, mark);
    } else if let Some(patch) = directive(text, "CODEX-PATCH") {
        codex_patch(ctx, id, patch);
    } else if let Some(title) = directive(text, "ASK-QUESTION") {
        ask_question(ctx, id, title, on_cancel, mark);
    } else if let Some(value) = directive(text, "EDIT-REPEAT") {
        edit_repeat(ctx, id, value);
    } else if let Some(path) = directive(text, "EDIT-UNASKED") {
        // P3-10b: an edit the agent reports without asking for permission (nothing is written).
        send(&wire::tool_call_edit("call_1", "Edit file", path));
        send(&wire::tool_call_done("call_1", "completed"));
        send(&wire::text_chunk("edited without asking"));
        end_turn(id);
    } else if let Some(value) = directive(text, "TICKS") {
        ticks(ctx, id, value, on_cancel);
    } else if let Some(say) = directive(text, "SAY") {
        send(&wire::text_chunk(say));
        end_turn(id);
    } else {
        echo(id, text);
    }
}

/// `ANSWER-MARK: <path>`: the moment the permission answer arrives (any answer, `cancelled`
/// included), its `<optionId or cancelled>` is written to `<path>`, before anything else is
/// sent. Tests check that the file does not exist while `approval.resolved` is not committed.
fn mark_answer(mark: Option<&str>, answer: Option<&Answer>) {
    if let (Some(path), Some(answer)) = (mark, answer) {
        if std::fs::write(path, answer.label()).is_err() {
            exit(3);
        }
    }
}

fn scripted_edit(
    ctx: &Ctx,
    id: &Value,
    path: &str,
    on_cancel: Option<OnCancel>,
    mark: Option<&str>,
) {
    send(&wire::tool_call(
        "call_1",
        "Edit file",
        &format!("edit {path}"),
    ));
    send(&wire::request_permission_edit(
        PERM_1,
        "call_1",
        "Edit file",
        path,
    ));
    if let Some(mode) = on_cancel {
        wait_then_on_cancel(ctx, id, mode);
        return;
    }
    let answer = wait_answers(ctx, &[PERM_1]).and_then(|a| a.into_iter().next());
    mark_answer(mark, answer.as_ref());
    finish_single_permission(id, answer, || {
        std::fs::write(path, EDIT_MARKER).map_err(|e| e.to_string())
    });
}

/// `CODEX-PATCH: <json>`: what codex-acp sends for a file change. `<json>` is an object with the
/// `content` of the `tool_call` update, the `locations` of the permission request for `call_1`,
/// and optionally `reported_id`, the tool call id of the update. Nothing is ever written.
fn codex_patch(ctx: &Ctx, id: &Value, patch: &str) {
    let Ok(patch) = serde_json::from_str::<Value>(patch) else {
        end_turn(id);
        return;
    };
    let reported = patch["reported_id"].as_str().unwrap_or("call_1");
    send(&wire::tool_call_patch(reported, &patch["content"]));
    send(&wire::request_permission_patch(
        PERM_1,
        "call_1",
        &patch["locations"],
    ));
    let answer = wait_answers(ctx, &[PERM_1]).and_then(|a| a.into_iter().next());
    finish_single_permission(id, answer, || Ok(()));
}

/// `<n> <path>` of `EDIT-REPEAT`: `n` is clamped to 1..=50; the path is the rest of the line.
fn repeat_args(value: &str) -> Option<(u32, &str)> {
    let (n, path) = value.split_once(char::is_whitespace)?;
    let path = path.trim();
    if path.is_empty() {
        return None;
    }
    Some((n.parse::<u32>().ok()?.clamp(1, MAX_EDIT_REPEAT), path))
}

/// `EDIT-REPEAT: <n> <path>`: up to `n` edit permission requests `mock-perm-<i>` for tool calls
/// `call_<i>`, one at a time; any answer is followed at once by the next request (an allowed one
/// writes the file first, as `EDIT-PATH`). After the last answer: text `repeat done`, `end_turn`.
/// `session/cancel` while a request is open → `cancelled`.
fn edit_repeat(ctx: &Ctx, id: &Value, value: &str) {
    let Some((n, path)) = repeat_args(value) else {
        end_turn(id);
        return;
    };
    for i in 1..=n {
        let (call, perm) = (format!("call_{i}"), format!("mock-perm-{i}"));
        send(&wire::tool_call(
            &call,
            "Edit file",
            &format!("edit {path}"),
        ));
        send(&wire::request_permission_edit(
            &perm,
            &call,
            "Edit file",
            path,
        ));
        let answer = wait_answers(ctx, &[perm.as_str()]).and_then(|a| a.into_iter().next());
        let Some(answer) = answer else {
            cancelled(id);
            return;
        };
        let allowed = answer == Answer::Selected("allow-once".to_owned());
        let status = if allowed && std::fs::write(path, EDIT_MARKER).is_ok() {
            "completed"
        } else {
            "failed"
        };
        send(&wire::tool_call_done(&call, status));
    }
    send(&wire::text_chunk("repeat done"));
    end_turn(id);
}

/// `REVIEWER-READ-PATH: <path>`: a permission request of kind `read` (class `read_only`, which a
/// reviewer's policy leaves to the user), then as `EDIT-PATH`, without reading anything.
fn scripted_read(ctx: &Ctx, id: &Value, path: &str, on_cancel: Option<OnCancel>) {
    send(&wire::tool_call_read("call_1", "Read file", path));
    send(&wire::request_permission_read(
        PERM_1,
        "call_1",
        "Read file",
        path,
    ));
    if let Some(mode) = on_cancel {
        wait_then_on_cancel(ctx, id, mode);
        return;
    }
    let answer = wait_answers(ctx, &[PERM_1]).and_then(|a| a.into_iter().next());
    finish_single_permission(id, answer, || Ok(()));
}

/// `ON-CANCEL` of an edit, read or question flow: the permission answer is ignored; only
/// `session/cancel` moves the mock on.
fn wait_then_on_cancel(ctx: &Ctx, id: &Value, mode: OnCancel) {
    wait_for_cancel(ctx);
    match mode {
        OnCancel::Exit => exit(6),
        OnCancel::Oversize => oversize(),
        OnCancel::Ignore => {
            sleep_bounded();
            exit(0);
        }
        OnCancel::End | OnCancel::Ask => cancelled(id),
    }
}

/// `ASK-QUESTION: <title>`: a question-style permission with three `allow_once` options and no
/// `reject_*` option; text `answer=<optionId or cancelled>`, then `end_turn` (also after a
/// `cancelled` answer: the agent goes on without the answer).
fn ask_question(
    ctx: &Ctx,
    id: &Value,
    title: &str,
    on_cancel: Option<OnCancel>,
    mark: Option<&str>,
) {
    // A tool call of kind `other` with no `rawInput` and no `locations`.
    send(
        &json!({"jsonrpc":"2.0","method":"session/update","params":{"sessionId":wire::SESSION_ID,
        "update":{"sessionUpdate":"tool_call","toolCallId":"call_1","title":title,"kind":"other",
                  "status":"pending"}}}),
    );
    send(
        &json!({"jsonrpc":"2.0","id":PERM_1,"method":"session/request_permission",
        "params":{"sessionId":wire::SESSION_ID,
        "toolCall":{"toolCallId":"call_1","title":title,"kind":"other"},
        "options":[{"optionId":"opt-a","name":"Option A","kind":"allow_once"},
                   {"optionId":"opt-b","name":"Option B","kind":"allow_once"},
                   {"optionId":"opt-c","name":"Option C","kind":"allow_once"}]}}),
    );
    if let Some(mode) = on_cancel {
        wait_then_on_cancel(ctx, id, mode);
        return;
    }
    let answer = wait_answers(ctx, &[PERM_1]).and_then(|a| a.into_iter().next());
    mark_answer(mark, answer.as_ref());
    match answer {
        Some(answer) => {
            send(&wire::text_chunk(&format!("answer={}", answer.label())));
            end_turn(id);
        }
        // `session/cancel` arrived first.
        None => cancelled(id),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wire::SESSION_ID;
    use serde_json::json;

    #[test]
    fn write_content_is_capped() {
        assert_eq!(
            write_content("WRITE-BYTES: 999999999").len(),
            MAX_MOCK_WRITE
        );
        assert_eq!(write_content("WRITE-BYTES: 3"), "aaa");
        let wide = write_content("WRITE-CHARS: 999999999 \u{3042}");
        assert!(wide.len() <= MAX_MOCK_WRITE && wide.len() > MAX_MOCK_WRITE - 3);
        assert_eq!(write_content("go"), "mock-wrote");
    }

    #[test]
    fn fs_labels_carry_messages_on_request() {
        let error = json!({"error": {"code": -32603, "message": "file operation failed"}});
        assert_eq!(fs_answer_label(&error, false), "error -32603");
        assert_eq!(
            fs_answer_label(&error, true),
            "error -32603 file operation failed"
        );
        assert_eq!(fs_answer_label(&json!({"result": {}}), true), "ok");
    }

    #[test]
    fn repeat_args_clamp_the_count_and_keep_the_path() {
        assert_eq!(
            repeat_args("3 a dir/b file.txt"),
            Some((3, "a dir/b file.txt"))
        );
        assert_eq!(repeat_args("1 p"), Some((1, "p")));
        assert_eq!(repeat_args("50 p"), Some((50, "p")));
        assert_eq!(repeat_args("51 p"), Some((50, "p")));
        assert_eq!(repeat_args("0 p"), Some((1, "p")));
        assert_eq!(repeat_args("x p"), None);
        assert_eq!(repeat_args("-1 p"), None);
        assert_eq!(repeat_args("3"), None);
        assert_eq!(repeat_args("3  "), None);
    }

    #[test]
    fn directive_matches_whole_line_prefix_case_sensitively() {
        let text = "intro\nSAY: hello world \r\nsay: lower\n  SAY: indented";
        assert_eq!(directive(text, "SAY"), Some("hello world"));
        assert_eq!(directive("say: x", "SAY"), None);
        assert_eq!(directive("SAYING: x", "SAY"), None);
        assert_eq!(directive("no directive", "SAY"), None);
    }

    #[test]
    fn prompt_text_takes_first_text_block() {
        let params = json!({"sessionId": SESSION_ID, "prompt": [
            {"type": "image", "data": "x"},
            {"type": "text", "text": "first"},
            {"type": "text", "text": "second"}]});
        assert_eq!(prompt_text(Some(&params)), "first");
        assert_eq!(prompt_text(None), "");
    }

    #[test]
    fn answer_parses_outcome_shapes() {
        let selected =
            json!({"result": {"outcome": {"outcome": "selected", "optionId": "allow-once"}}});
        let cancelled = json!({"result": {"outcome": {"outcome": "cancelled"}}});
        let error = json!({"error": {"code": -1, "message": "x"}});
        assert_eq!(
            Answer::from_response(&selected),
            Answer::Selected("allow-once".into())
        );
        assert_eq!(Answer::from_response(&cancelled), Answer::Cancelled);
        assert_eq!(Answer::from_response(&error), Answer::Cancelled);
    }

    fn ctx(scenario: Scenario) -> Ctx {
        let (_tx, rx) = std::sync::mpsc::channel();
        Ctx {
            scenario,
            arg: None,
            nonce: None,
            modes: None,
            stray_cancel: std::cell::Cell::new(false),
            rx,
        }
    }

    fn recorded() -> Vec<String> {
        SET_CALLS.with(|calls| calls.borrow().clone())
    }

    /// Both set methods are recorded in every scenario, also the one that answers them
    /// `-32601`: P3-10b proves "no `session/set_mode` was sent" with `set-calls`.
    /// (`dispatch` writes its answers to the real stdout; only the record is checked here.)
    #[test]
    fn set_calls_record_both_methods_in_every_scenario() {
        SET_CALLS.with(|calls| calls.borrow_mut().clear());
        let set_mode = json!({"jsonrpc": "2.0", "id": 1, "method": "session/set_mode",
            "params": {"sessionId": SESSION_ID, "modeId": "code"}});
        let set_option = |config_id: &str, value: &str| {
            json!({"jsonrpc": "2.0", "id": 2, "method": "session/set_config_option",
                "params": {"sessionId": SESSION_ID, "configId": config_id, "value": value}})
        };
        // Not handled by these scenarios (answered -32601), still recorded.
        dispatch(&ctx(Scenario::ConfigOptions), &set_mode);
        dispatch(&ctx(Scenario::Modes), &set_option("model", "mock-model-b"));
        dispatch(&ctx(Scenario::NoModes), &set_mode);
        // Handled ones, accepted and refused.
        dispatch(&ctx(Scenario::Modes), &set_mode);
        dispatch(&ctx(Scenario::ConfigOptions), &set_option("mode", "yolo"));
        assert_eq!(
            recorded(),
            [
                "set_mode code",
                "set_config_option model=mock-model-b",
                "set_mode code",
                "set_mode code",
                "set_config_option mode=yolo",
            ]
        );
    }

    /// `--arg <file>`: the four set scenarios write each set request to the file before it is
    /// answered (the answer waits `SET_ANSWER_DELAY`); a scenario that does not handle set
    /// requests ignores `--arg` here.
    #[test]
    fn set_requests_are_written_to_the_arg_file() {
        let dir = std::env::temp_dir().join(format!("mock-set-record-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let record = dir.join("set.log");
        let _ = std::fs::remove_file(&record);
        let with_arg = |scenario| Ctx {
            arg: Some(record.to_str().unwrap().to_owned()),
            ..ctx(scenario)
        };
        let set_mode = json!({"jsonrpc": "2.0", "id": 1, "method": "session/set_mode",
            "params": {"sessionId": SESSION_ID, "modeId": "code"}});
        let set_option = json!({"jsonrpc": "2.0", "id": 2, "method": "session/set_config_option",
            "params": {"sessionId": SESSION_ID, "configId": "mode", "value": "code"}});
        dispatch(&with_arg(Scenario::Echo), &set_mode);
        assert!(!record.exists(), "echo must ignore --arg");
        let started = Instant::now();
        dispatch(&with_arg(Scenario::ModesLocked), &set_mode);
        dispatch(&with_arg(Scenario::ConfigOptionsLocked), &set_option);
        assert!(started.elapsed() >= SET_ANSWER_DELAY * 2);
        assert_eq!(
            std::fs::read_to_string(&record)
                .unwrap()
                .lines()
                .collect::<Vec<_>>(),
            ["set_mode code", "set_config_option mode=code"]
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn every_listed_scenario_parses() {
        for name in [
            "echo",
            "permission",
            "slow",
            "hang-init",
            "wrong-version",
            "exit-early",
            "exit-mid-turn",
            "early-update",
            "bad-bytes",
            "oversize",
            "unknown-notification",
            "prompt-error",
            "prompt-error-data",
            "prompt-auth-required",
            "stubborn",
            "orphan-stdio",
            "sleep-forever",
            "flood",
            "secret-echo",
            "auth-required",
            "permission-two",
            "permission-fault",
            "scripted",
            "modes",
            "modes-locked",
            "modes-auth-required",
            "config-options",
            "config-options-locked",
            "no-modes",
            "fs-client",
            "hang-session",
            "stderr-env",
            "agy-like",
            "child-in-cwd",
        ] {
            assert!(Scenario::parse(name).is_some(), "{name}");
        }
        assert!(Scenario::parse("nope").is_none());
    }
}
