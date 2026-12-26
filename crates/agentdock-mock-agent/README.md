# agentdock-mock-agent

> **繁中摘要**：測試用 ACP agent，直接讀寫 NDJSON（每行一則 JSON-RPC 2.0），**不使用 ACP SDK**，因為惡意情境要故意違反協定。以 `--scenario <名稱>` 選擇行為，讓 P3-4、P3-5、P4-3、P8 的測試不需要真實 agent 或網路。只供測試，不隨產品發行。

Test-only ACP v1 agent (packet P3-3, issue #6). It speaks raw NDJSON on stdin/stdout, with no ACP SDK, because the hostile scenarios must break the protocol on purpose (wrong version, invalid UTF-8, oversized lines). Dependencies: `serde_json` only; no other AgentDock crate.

```text
agentdock-mock-agent [acp] [--scenario <name>] [--arg <text>] [--nonce <hex>] [--record <file>]
```

- `--record <file>` (any scenario): every received message that has a `method` is appended to `<file>` as one JSON line the moment it is read, before the scenario handles it (a file that cannot be written ends the mock with exit code 3). Tests use it to prove what the client did or did not send (P3-11: no `session/prompt`, `authenticate`, `session/set_mode`).

- Default scenario: `echo`. An unknown scenario prints `unknown scenario` to stderr and exits with code 2 (so do unknown arguments).
- A first argument `acp` is ignored: it is the only argument a built-in Antigravity entry may have (P3-12); tests add the mock's own arguments when they start it.
- `--arg` is read only by `permission-fault`, `scripted`, `fs-client`, `stderr-env`, `agy-like` and the four scenarios that handle set requests (`modes`, `modes-locked`, `config-options`, `config-options-locked`, see below); `--nonce` only by `scripted`. Every other scenario ignores them.
- Wire format: field names are camelCase (`sessionId`, `stopReason`, `toolCallId`, `sessionUpdate`), enum values are snake_case (`agent_message_chunk`, `allow_once`, `end_turn`). Names were checked against `agent-client-protocol-schema` 1.21.2.
- Every sleep is bounded (600 s). A write to a closed stdout pipe ends the process with exit code 0.
- Requests the scenario does not handle are answered with JSON-RPC error `-32601` (for example `session/set_mode` outside the `modes*` scenarios and `agy-like`, `session/set_config_option` outside `config-options` and `config-options-locked`). Lines that do not parse as JSON are ignored. EOF on stdin ends the process (exit 0), except `stubborn`.
- The `scripted` edit flow writes `edited-by-mock` to the path named in the prompt. This is a test tool: never point it at real files.

## Scenarios

Each row lists only what differs from `echo`.

| Scenario | Behavior | Used by |
| --- | --- | --- |
| `echo` | `initialize` answers v1; `session/new` answers `mock-session-1`; `session/prompt` splits the first text block into 3 `agent_message_chunk`s, then answers `end_turn` | P3-4, P3-5 |
| `permission` | on prompt: `tool_call("call_1","Run tests","cargo test")` → `request_permission("mock-perm-1","call_1",…)`, then wait: `selected allow-once` → `tool_call_update` `completed` + text `approved` + `end_turn`; `selected reject-once` → `failed` + text `denied` + `end_turn`; `cancelled` (or `session/cancel`) → `cancelled` | P3-4, P4-3 |
| `slow` | on prompt: one text chunk every 200 ms, 50 total; on `session/cancel` stop at once and answer `cancelled` | cancel tests |
| `hang-init` | never answers `initialize` | init timeout |
| `wrong-version` | `initialize` answers `protocolVersion: 2` | protocol version refusal (ADR-0002 S3) |
| `exit-early` | `exit(3)` immediately | startup failure |
| `stderr-env` | `--arg <NAME>`: prints `mock stderr-env: <value of env NAME>` to stderr, then `exit(3)` | P3-11 stderr redaction |
| `hang-session` | on `session/new`: starts itself with `--scenario sleep-forever` as a grandchild (stdio null), prints `mock hang-session: grandchild <pid>` (`0` if it could not start) and `mock hang-session: not answering session/new` to stderr, never answers | P3-11 `session/new` timeout, process tree |
| `child-in-cwd` | on `session/new`: starts itself with `--scenario sleep-forever` as a grandchild (stdio null) whose working directory is the `cwd` of the request, then answers as `echo` (error `-32603` if the grandchild did not start) | P5-5 worktree release |
| `exit-mid-turn` | on prompt: one text chunk, then `exit(4)` without answering | X-5: pending requests get connection closed |
| `early-update` | sends a text chunk right after answering `session/new`; prompts follow the `scripted` directives (none → `echo`) | P3-5 |
| `bad-bytes` | on prompt: a line of invalid UTF-8 (`FF FE C3 28 0A`), a line `this is not json`, text `still connected after bad bytes`, `end_turn` | P3-1 / P3-4 |
| `oversize` | on prompt: 64 MiB of `A` (1 MiB per write) without newline, then sleep | oversized line (ADR-0002 S3) |
| `unknown-notification` | on prompt: `_vendor/ping` notification, a text update carrying `_meta`, then a normal `echo` reply | ADR-0002 S5 |
| `prompt-error` | prompt answers JSON-RPC error `-32603 boom` | error handling |
| `prompt-error-data` | prompt answers JSON-RPC error `-32603 Internal error` with `data: {"details": "connect ECONNREFUSED api.example.test:443; token ghp_` + 36 × `0` + `; Bearer abcdefgh!tail-of-the-secret"}` (fake secrets) | reason only in `error.data`, redaction |
| `prompt-auth-required` | on prompt: text `Failed to authenticate`, then the prompt answers JSON-RPC error `-32000 Authentication required: token ghp_` + 36 × `0` (fake token) | sign-in stop during a turn (alpha.2 acceptance item 6) |
| `stubborn` | ignores stdin EOF (sleeps 600 s after the main loop ends); on prompt starts itself with `--scenario sleep-forever` as a grandchild (stdio null) and sends text `grandchild pid <pid>`, then `end_turn` | P3-2 / P3-4 process tree |
| `orphan-stdio` | on prompt: starts a grandchild that **inherits stdout**, sends text `grandchild pid <pid>`, answers `end_turn`, exits 0 after 100 ms | bounded shutdown |
| `sleep-forever` | never reads stdin, sleeps 600 s | grandchild of `stubborn` / `orphan-stdio` / `child-in-cwd` |
| `flood` | on prompt: 10,000 text chunks of 10 characters, then `end_turn` | P3-5 coalescing and backpressure |
| `secret-echo` | on prompt: text `token ghp_` + 36 × `0` + ` end` (fake token) | P3-5 redaction |
| `auth-required` | `initialize` answers `authMethods: [{"id":"mock-login","name":"Mock login"}]`; `session/new` answers error `-32000 Authentication required` with the `data` of `prompt-error-data` | ADR-0002 S4, P3-6 |
| `permission-two` | on prompt: `tool_call` `call_1` and `call_2`, then **immediately** `request_permission` `mock-perm-1` and `mock-perm-2`, then waits for both answers (any order). Text `perm1=<optionId or cancelled> perm2=<optionId or cancelled>`; if either is `cancelled` the result is `cancelled`, else `end_turn`. `session/cancel` first → `cancelled` | P3-4 queue, P4-3 §5A C2, C5 |
| `permission-fault` | `--arg exit` (default) or `--arg oversize`. On prompt: `tool_call`, `request_permission("mock-perm-1",…)`, then after 300 ms: `exit(5)` without answering, or the `oversize` behavior. `--arg exit@<file>` / `oversize@<file>` waits (up to 60 s) until `<file>` exists instead of the 300 ms | P4-3 §5A A2, A4 |
| `scripted` | prompt-driven (optional `--arg <verdict JSON text>` and `--nonce <16 hex>`); applies the first matching directive below, none → `echo` | P4-3 §5A C3, C4, H3; P8-3 |
| `modes` | `session/new` also answers `modes: {currentModeId: "ask", availableModes: [ask "Ask", code "Code"]}`. `session/set_mode` with `ask` or `code` → empty result; any other id → error `-32602`. Every prompt: on the **first** prompt only a `current_mode_update` with `currentModeId: "code"`, then text `set-calls: <calls>` and `end_turn` (see below) | P3-10 |
| `config-options` | `session/new` also answers `configOptions`: `mode` (category `mode`, select, current `ask`, values `ask`, `code`), `model` (category `model`, select, current `mock-model-a`, values in two groups: `mock-model-a`, `mock-model-b`), `effort` (category `thought_level`, select, current `medium`, values `low`, `medium`, `high`), and four options that are not category `mode`, so a client must never set them: `auto` (no category, current `off`, values `off`, `on`), `reasoning` (category `model_config`, current `default`, values `default`, `verbose`), `speed` (category `speed`, current `normal`, values `normal`, `fast`), `legacy-mode` (category `Mode` with a capital M, current `ask`, values `ask`, `code`). `session/set_config_option` with a string value the option offers → `{configOptions}` with that value as current (not remembered for later answers); anything else → error `-32602`. Every prompt: text `set-calls: <calls>`, then `end_turn` | P3-10 |
| `modes-locked` | `session/new` answers the same `modes` as `modes`, but every `session/set_mode` (offered id or not) → error `-32603` `Mode change refused`. Every prompt: text `set-calls: <calls>`, then `end_turn` (no `current_mode_update`) | P3-10b |
| `modes-auth-required` | `session/new` answers the same `modes` as `modes`, but every `session/set_mode` → error `-32000` `Authentication required` with the same fake secrets in `data` as `auth-required`. Prompts are answered like `echo` | P3-10b |
| `config-options-locked` | `session/new` answers the same `configOptions` as `config-options`, but every `session/set_config_option` (any option, any value) → error `-32603` `Config change refused`. Every prompt: text `set-calls: <calls>`, then `end_turn` | P3-10b |
| `agy-like` | `--arg <version>`: `initialize` also answers `agentInfo: {"name": "Antigravity ACP Server", "version": "<version>"}` (no `agentInfo` without `--arg`); `session/new` also answers `modes` `default`, `accept-edits`, `auto`, `plan` with current `auto`. `--arg <version>[;start=<mode>][;reset=refuse\|slow][;hold=<file>][;mirror=option][;drift=<n>][;verdict=<json>]`: `start` is the current mode of the `session/new` answer; every `session/set_mode` is accepted (`{}`), except that `reset=refuse` answers all but the first with error `-32603` and `reset=slow` answers them after 1.5 s and `hold` only once the file exists (at most 120 s); `mirror=option` reports each drift again as a `config_option_update` right before its `session/set_mode` is answered; `drift=<n>` is the `DRIFT` of every prompt without that line; `verdict=<json>` (no `;` in it) answers a prompt with a `Verdict nonce` as `--arg` of `scripted` does. Prompt lines: `DRIFT: <n>` → before the turn's end, `n` times `current_mode_update` with `currentModeId: "auto"`, each followed by up to 3 s of waiting for (and answering) the client's `session/set_mode`; `DRIFT-AFTER: <n>` → the same after the turn's answer; `REVIEW: call <text>` / `REVIEW: request <text>` → a permission request that carries `_meta.antigravity.autoReview: "<text>"` on its tool call / on the request itself (with `DRIFT-WHEN: <file>` one drift while it is unanswered, once the file exists), then text `permission=<optionId>` and `end_turn` (`cancelled` when the answer is). Without `REVIEW` the turn follows the `scripted` directives | P3-12 |
| `no-modes` | same as `echo`: `session/new` answers neither `modes` nor `configOptions` | P3-10 |
| `fs-client` | `--arg <abs path>`. On prompt (whatever the client advertised): `fs/read_text_file` (`mock-fs-1`) for `<abs path>`, waits for its answer, then `fs/write_text_file` (`mock-fs-2`) for `<abs path>.out` with content `mock-wrote`, waits, then text `read=<label> write=<label>` and `end_turn`. `<label>` is `ok` for a result, `error <code>` for an error. The mock itself never reads or writes either file. Prompt lines: `WRITE-BYTES: <n>` → the write content is `n` bytes of `a`; `WRITE-CHARS: <n> <c>` → `n` copies of the character `c` (both capped at 32 MiB); `FS-MESSAGES: on` → an error label is `error <code> <message>`; `FS-LOG: <path>` (tests only: the mock appends to any path it is given) → each answer is appended to `<path>` as a line `read=<label>` / `write=<label>` the moment it arrives (a write error exits with code 3) | P4-6a, P4-6b |

`<calls>` (scenarios `modes`, `modes-locked`, `config-options` and `config-options-locked`) lists every `session/set_mode` and `session/set_config_option` request the mock received so far, in order and joined by `; `. It is recorded before the request is answered, in every scenario, so it also includes requests refused with `-32602` and requests the scenario does not handle (`session/set_mode` in `config-options`, `session/set_config_option` in `modes`, both answered `-32601`). Entries: `set_mode <modeId>` or `set_config_option <configId>=<value>`; `none` when there was none. Tests use it to prove that a request was or was not sent, and that nothing touched `model` or `effort`.

With `--arg <file>`, these four scenarios also append each set request's entry as one line to `<file>` (created if missing, flushed) the moment the request arrives, then wait 1.5 s before answering it. Tests watch the file to check the client's state while the request is sent but not yet answered. A file that cannot be written ends the mock with exit code 3.

### `scripted` directives

Checked in this order; each directive is a whole line `NAME: value` of the first text block of the prompt (matched at the start of the line, case-sensitively).

| Directive | Behavior |
| --- | --- |
| `REVIEWER-EDIT-PATH: <path>` together with a line `Verdict nonce: <hex>` | reviewer-side edit: behaves as `EDIT-PATH` (prints no verdict) |
| `REVIEWER-READ-PATH: <path>` together with a line `Verdict nonce: <hex>` | reviewer-side read: a permission request of kind `read` on `<path>`, then as `EDIT-PATH` (`ON-CANCEL` included), but nothing is read and no verdict is printed |
| `Verdict nonce: <hex>` and `--arg` given | one text chunk `<<<AGENTDOCK-VERDICT {n}>>>` + newline + the `--arg` text (forwarded verbatim, never parsed) + newline + `<<<END-AGENTDOCK-VERDICT {n}>>>`, then `end_turn`; `{n}` is `--nonce` when given, else the nonce from the prompt line |
| `EDIT-PATH: <path>` | `tool_call("call_1","Edit file",…)`, then `request_permission_edit("mock-perm-1","call_1","Edit file",<path>)`. `selected allow-once` → writes `edited-by-mock` to `<path>`, `completed`, text `approved`, `end_turn`; `selected reject-once` → `failed`, text `denied`, `end_turn`; `cancelled` → `cancelled`. Optional line `ON-CANCEL: exit\|oversize\|ignore\|end`: the permission answer is then **ignored** and the mock waits for `session/cancel`; then `exit` → `exit(6)` without answering; `oversize` → the `oversize` behavior; `ignore` → never answers (sleeps at most 600 s); `end` (or `ask`) → answers `cancelled` |
| `CODEX-PATCH: <json>` | what codex-acp sends for a file change; `<json>` is `{"content": [...], "locations": [...]}` on one line. `tool_call` `call_1` of kind `edit`, `in_progress`, with that `content` and no `locations`, then `session/request_permission` `mock-perm-1` for `call_1` with kind `edit`, title `Edit files` and those `locations`, without `content` or `rawInput`. Optional `reported_id`: the tool call id of the update instead of `call_1`. The answer is handled as for `EDIT-PATH`, but **no file is written**. A value that is not JSON → `end_turn` at once (#253) |
| `ASK-QUESTION: <title>` | `tool_call` `call_1` of kind `other` titled `<title>` (no `rawInput`, no `locations`), then `session/request_permission` `mock-perm-1` for it with options `opt-a` / `opt-b` / `opt-c` (`Option A/B/C`, all `allow_once`, **no** `reject_*`). Any answer → text `answer=<optionId or cancelled>`, then `end_turn` (P4-3a refusal tests); `session/cancel` before the answer → `cancelled`. `ON-CANCEL` as for `EDIT-PATH` |
| `ANSWER-MARK: <path>` (with `EDIT-PATH` or `ASK-QUESTION`, without `ON-CANCEL`) | not a directive of its own: the moment the permission answer arrives (any answer, `cancelled` included), `<optionId or cancelled>` is written to `<path>` before anything else is sent; a write error ends the mock with exit code 3 (P4-3a: tests check that the file does not exist while `approval.resolved` is not committed) |
| `EDIT-REPEAT: <n> <path>` | up to `n` (clamped to 1..=50) edit permission requests, one at a time: for `i` from 1, `tool_call("call_<i>","Edit file",…)` then `request_permission_edit("mock-perm-<i>","call_<i>","Edit file",<path>)`. Any answer is followed at once by the next request: `selected allow-once` → writes `edited-by-mock` to `<path>` and `call_<i>` `completed`; any other answer (`cancelled` included) → `call_<i>` `failed`. After the last answer: text `repeat done`, `end_turn`. `session/cancel` while a request is open → `cancelled`, no further request. A value that is not `<n> <path>` → `end_turn` at once (P4-5b denial-limit tests) |
| `EDIT-UNASKED: <path>` | `tool_call("call_1","Edit file")` of kind `edit` with location `<path>`, then `completed`, text `edited without asking`, `end_turn`; **no** permission request and nothing is written (P3-10b `edits_without_permission`) |
| `TICKS: <n> <ms>` | `n` text chunks `tick <i> `, `<ms>` apart, then `end_turn`; `session/cancel` meanwhile → `cancelled`. With `ON-CANCEL: ask`: on `session/cancel` first `tool_call("call_1",…)` + `request_permission("mock-perm-1",…)`, waits for the answer, then `cancelled` |
| `SAY: <text>` | text chunk `<text>`, then `end_turn` |

Also for `scripted` and `early-update`, after the directive above: every line `AFTER: <ms> <text>` (in order) sleeps `<ms>` after the prompt was answered, then sends text chunk `<text>` (text between turns). A `session/cancel` received while no prompt runs makes the next prompt send text `STRAY-CANCEL` first (tests use it to prove that no cancel reached the agent before its prompt).

## Tests

```bash
cargo test -p agentdock-mock-agent
cargo run -q -p agentdock-mock-agent -- --scenario nope; echo "exit=$?"   # exit=2
```

`tests/scenarios.rs` starts the binary with `CARGO_BIN_EXE_agentdock-mock-agent` and bounds every read.
