# ADR-0006: Per-session tool toggles and knowledge sources go through ACP only

Date: 2026-12-03
Status: Proposed (becomes Accepted when the owner approves the PR that adds it). Planned for V1; nothing here is implemented, and the per-agent behaviour in [Unverified](#unverified-v1-spike-before-implementation) must be measured before V1 work starts.
Related: [ADR-0002](0002-source-reuse.md) (APR-11), [ADR-0003](0003-task-session-event-contracts.md) (§5 capability detection), [ADR-0004](0004-rust-primary-backend.md), [ADR-0005](0005-model-tiers.md), [capability plan](../research/agentdock-capability-map.md), [Language Policy](../architecture/language-policy.md), [`acp-capabilities.md`](../contracts/acp-capabilities.md), [`checkpoint-and-replay.md`](../contracts/checkpoint-and-replay.md), task packets [P4-1](../tasks/P4-1-workspace-path-scope.md), [P4-2](../tasks/P4-2-operation-classification.md), [P4-3](../tasks/P4-3-approval-engine.md), [P3-5](../tasks/P3-5-session-runtime.md), [P6-1](../tasks/P6-1-check-runner.md) and [P2-7](../tasks/P2-7-redaction-bounds.md); planned alpha packets P3-9 workspace trust gate, P3-10 session config snapshot, P4-5 permission options and P4-6 ACP client fs (PR #113, not merged)

> **繁中摘要**：V1 的 AgentDock 只透過 ACP 協定提供的管道調整「當次 session」，自己的程式不改外部 agent 的設定檔、不做隱藏攔截（V2 例外見第 2 層）。第 1 層（MCP 子集、system prompt `append`、config options、`additionalDirectories`）做成 Task profile 的快速開關。Task profile 存在 AgentDock 本機設定；repo 內的 profile 不會自動生效。知識來源以資料夾為單位（Obsidian vault、`graphify-out/`）。「Guarantees and limits」一節的保證（G）只收「完全在 AgentDock 自己的程式路徑內強制」的項目：AgentDock 自己的檔案寫入（含代 agent 執行的 `fs/write_text_file`）不寫進唯讀 root；對 permission request 的回應依 P4-2 對「收到的內容」的分類而定；設定送出的條件、事件先寫入、設定事件的遮蔽。依賴 agent 自報欄位是否屬實、或 ACP 沒有提供綁定的部分（例如 `terminal/create` 的寫入保護、agent 不經 AgentDock 的寫入、遮蔽 agent 讀到的內容）一律列為「盡力而為」或「做不到」。第 2 層（skills、記憶檔、自訂 agent、帳號層 connector）不做背後切換：Alpha 由 P3-9 與 P3-10 記錄，V1 補齊唯讀顯示。各 agent 的 capability、`mcpServers` 合併語意與 `toolCall.locations` 使用情形，要等 P3-7 之後、真實 agent 可在 app 內啟動時實測。

## Context

- Users want a quick way to turn tools on and off per session (which MCP servers, extra instructions, mode/model, extra folders) and to point an agent at knowledge such as an Obsidian vault or a code graph.
- AgentDock drives external agents (Claude Code, Codex, Gemini CLI, Grok) over ACP. Those agents own their prompt loop, their configuration files and their account-level integrations. [AGENTS.md](../../AGENTS.md) requires respecting that ownership: no hidden model or tool interception.
- ACP already defines per-session channels for some of these settings, each gated by a capability the agent advertises ([`acp-capabilities.md`](../contracts/acp-capabilities.md) lines 20–25 and 51–54). Other settings (skills, memory files, subagents, account connectors) have no ACP channel at all.
- An agent in its own bypass or full-access mode sends no permission request; AgentDock's approval guarantees cover only what reaches AgentDock, and the hard guarantee applies only to operations AgentDock itself performs ([`acp-capabilities.md`](../contracts/acp-capabilities.md) line 100; ADR-0002 APR-11). Every statement below inherits that limit.
- Loading every MCP server is expensive: Uber measured roughly 50K–70K extra tokens per session when all MCP servers were loaded ([Uber, Efficient software factory](https://www.uber.com/gb/en/blog/efficient-software-factory/)).
- A **Task profile** is a versionable data record that describes how to start a session for a kind of task: the agent, an MCP subset, a system prompt addition, config option values, knowledge sources, a verifier and a definition of done. It is planned for V1. This ADR adds two of its parts (tool toggles and knowledge sources); the rest of the record is out of scope here.

## Decision

### Principle

In V1, AgentDock's own code changes only the **current session**, and only through channels the ACP protocol provides. It does not edit an external agent's own configuration files, does not inject settings through side channels, and does not intercept tools or models behind the agent's back. The only planned exception is the V2 candidate in [Layer 2](#layer-2-files-the-agent-owns-outside-the-protocol-no-background-switching). This is a design rule for what AgentDock does; it does not control what the agent does. What can be enforced and tested is listed in [Guarantees and limits](#guarantees-and-limits).

### Task profile storage and trust

- Task profiles are stored in AgentDock's local settings (app data), not in a repository.
- A profile found in a repository is not applied automatically. As with other repo-sourced settings ([ADR-0005](0005-model-tiers.md) §1: repo sources are suggestions until the user confirms them in the UI), it goes through the P3-9 workspace trust gate and an explicit user confirmation before it is imported. P3-9's built-in rules do not detect Task profile files yet; V1 adds a trust rule for them.
- A stdio MCP entry's `command` and `args` run a program on the user's machine (started by the agent). The trust gate and the confirmation treat them as program-executing settings, not as display data.

### Layer 1: settings ACP lets the client control (V1, Task profile quick toggles)

Each toggle is shown as available or unavailable from the agent's `initialize` and session responses, using the gates in this table (G2). When a gate is not met, the UI shows the toggle as unavailable and AgentDock does not send the setting another way. A met gate is not proof that the agent applies the setting (B4, L5).

| Toggle | ACP channel | Gate and rules |
| --- | --- | --- |
| MCP subset | `mcpServers` on `session/new`, `session/load` and `session/resume` | stdio needs no capability (ACP requires every agent to support it). http needs `mcpCapabilities.http`. sse is deprecated by the MCP spec and is not offered. The default is not "all on" (token cost above). The agent's own user-level MCP servers may still load, and AgentDock cannot remove them; whether client-supplied servers are added to or replace the agent's own configuration is not specified by ACP and must be measured per agent (L4). The servers run under the agent, not under AgentDock (L3). |
| System prompt addition | `systemPrompt: { mode, content }` on `session/new`, `session/load` and `session/resume` | Needs `sessionCapabilities.systemPrompt`. V1 offers `append` only; `override` is not offered (see [Alternatives](#alternatives-considered)). On load and resume, AgentDock sends the same `systemPrompt` again (ACP: SHOULD). |
| Mode, model, thinking level | `session/set_config_option` (categories `mode`, `model`, `model_config`, `speed`, `thought_level`); fallback `session/set_mode` | Only option ids and values present in the `configOptions` the agent returned, and only for values the user explicitly set in the Task profile or in the adapter settings (P3-10 `AdapterConfig.permission_mode`); agent defaults, including the default effort, are left alone (G6). Config options are the primary path, including for the permission mode; ACP says session modes will be removed in a future protocol version, so `session/set_mode` is a compatibility fallback, limited to mode ids in the agent's `availableModes`, for agents that expose modes without config options. Boolean options are used only when AgentDock advertises `clientCapabilities.session.configOptions.boolean`. V1 lifts the alpha limit of P3-10, which never calls `session/set_config_option` for `model`, `thought_level`, `model_config` or `speed`, and keeps P3-10's `ForbiddenMode` rule: AgentDock does not itself select the bypass mode ids it lists. Tier resolution follows [ADR-0005](0005-model-tiers.md). |
| Extra folders | `additionalDirectories` on `session/new`, `session/load` and `session/resume` | Needs `sessionCapabilities.additionalDirectories`. Each entry is an absolute path from the user-approved roots and passes the P4-1 workspace path scope when it is sent (G3). ACP only widens the agent's set of file roots; it has no read-only semantics. On load and resume, AgentDock sends the full intended list again (ACP: MUST; an omitted or empty list does not restore earlier roots). |
| Slash commands | `available_commands_update` in `session/update` | Display only. ACP does not define a way to disable a command, so there is no toggle. |

Restoring a session (`session/load` / `session/resume`) resends `mcpServers`, `systemPrompt` and `additionalDirectories` from the Task profile **version recorded when the session was created**. This is a design choice so the restored session matches how it started; ACP does not require the same list on restore. The resent `additionalDirectories` are checked again against the P4-1 scope as it is at restore time; an entry that no longer passes is not sent, and whether the restore then continues or stops for the user is left to the V1 task packet.

### Knowledge sources (V1, part of the Task profile)

- The unit is a **knowledge root**: a folder (an Obsidian vault, `graphify-out/`) that the user attaches, that passes the P4-1 workspace path scope and, when the agent advertises it, is passed as an `additionalDirectories` entry. AgentDock treats it as a **read-only root** for its own decisions.
- V1 prerequisite: P4-1 has no per-root access mode today (`WorkspaceScope::new(roots)` takes roots only, `ScopedPath` carries one `root_index`, and access is decided per call through `PathIntent`). P4-1 also returns `Ask` for 8.3 short names and for a chain of more than one missing parent before it compares roots. The V1 extension must therefore:
  - give each root an access mode, and when a path lies in several roots (for example `graphify-out/` inside the repo root), apply the most restrictive mode of all of them, not the mode of `root_index`;
  - decide "inside a read-only root" before returning `Ask`, and treat a path whose relation to a read-only root cannot be decided (8.3 short name, chain of missing parents, an existing file with more than one hard link) as **undeterminable**, which is never handled by the ordinary `Ask` or `Allow` rules.

  This gets its own task packet; G1, G4 and G5 depend on it.
- What AgentDock does while a knowledge root is attached:
  - **Files AgentDock writes with its own file I/O** (including writes it performs for the agent through ACP `fs/write_text_file`, P4-6) are refused when the target is inside a read-only root or undeterminable (G1).
  - **Permission requests** (`session/request_permission`) are answered from P4-2's classification of the request **as the agent sent it**:
    - a class other than `ReadOnly` with a write target inside a read-only root → rejected with a `reject_*` option, or with the ACP `cancelled` outcome when the agent offered none, as P4-3 already does; an event records why (G4);
    - a class other than `ReadOnly` whose write targets are not completely listed, or with a target that is undeterminable → only the user can approve it, it is labelled "may write to a knowledge source", and `allow_always` is not offered (G5). "Completely listed" needs a V1 extension of P4-2 that outputs write targets and a completeness flag; `Command` classes and any redirection always count as incomplete. With this rule, ordinary commands such as a test run need the user's approval while a knowledge root is attached; that cost is accepted.
  - These answers depend on what the agent reported. A write the agent labels `read`, `search` or `think`, or reports with wrong `locations`, is classified `ReadOnly` or as determined and does not reach G4 or G5 (B3).
  - **`terminal/create`** (V1; P4-6 leaves `terminal/*` to V1) is not protected. ACP's `terminal/create` carries no `toolCallId` and nothing that binds it to an earlier permission request, so the agent can call it without asking; a command class only needs ACP permission and the scope check to run ([`checkpoint-and-replay.md`](../contracts/checkpoint-and-replay.md) line 96); and `cwd` and `env` can change where a command writes. AgentDock refuses a `terminal/create` whose `cwd` is inside a read-only root (B7), but makes no further promise (L8). The same holds for commands AgentDock runs as checks (P6-1).
  - The folder can still change: see L1, L7, L8 and L9. Content the agent reads is not redacted (L2).
- **Permission mode while a knowledge root is attached.** When the Task profile selects, or P3-10 reports, a mode that does not send permission requests, the UI states next to the knowledge root that G4 and G5 are not in effect (APR-11). AgentDock can recognise only the mode ids it knows (B6).
- **Knowledge MCP servers** (for example an Obsidian MCP server or `graphify-mcp`) are a different thing: the user chooses them, the agent starts and runs them through the MCP subset above, and they may expose write tools. They are outside the AgentDock-side read-only scope (L3). A tool call that the agent sends as a permission request with `kind: other` and no command is classified `Unclassified` and falls under G5; one the agent labels `read`, `search` or `think` does not (B3).
- **Obsidian**: a vault is a folder of Markdown files, so it is used directly as a knowledge root. The Obsidian app is not required. Search or backlinks need an Obsidian MCP server the user picks.
- **graphify** (PyPI `graphifyy`, repo <https://github.com/Graphify-Labs/graphify>, dual-licensed Apache-2.0 and MIT; the PyPI metadata lists only Apache-2.0; latest version when checked: 0.9.125; supports Windows): AgentDock does not bundle or vendor it and treats it as an external tool. Two ways to connect it:
  - use its output folder `graphify-out/` as a knowledge root, or
  - add `graphify-mcp` (stdio; tools such as `query_graph`, `affected`, `shortest_path`, `get_node`, `get_neighbors`) to the MCP subset.

  When graphify builds a graph, code is parsed locally with tree-sitter, but semantic extraction of documents, PDFs and images is sent to the configured LLM provider. `--code-only`, or `GRAPHIFY_BACKEND=none` / `ollama`, keeps it offline. Building the graph is the user's own action; in V1 AgentDock only reads existing output and does not start a build.
- Not built: a knowledge-source indexer, embeddings or a repo map. This matches the earlier research decision H37 in [coding-harness-comparison.md](../research/coding-harness-comparison.md) (external runtimes own these). The LSP-based `SymbolIndex` in the capability plan's "Codebase understanding and source reuse" row is a separate item; the existing tension between that row and H37 is not addressed here.
- Knowledge-source content is **untrusted data**: it can carry prompt injection and may contain secrets. AgentDock does not push a whole vault into the context on its own. A short index in AGENTS.md that tells the agent where to read remains the preferred approach.

### Layer 2: files the agent owns, outside the protocol (no background switching)

Skills, memory files (CLAUDE.md, AGENTS.md, GEMINI.md and similar), custom agents and subagents (for example `.claude/agents`) and Claude account-level connectors have no ACP configuration channel. AgentDock does not switch them behind the agent's back.

| Phase | What AgentDock does |
| --- | --- |
| Alpha | Planned packets in PR #113 (not merged). The P3-9 workspace trust gate scans, read-only, project-level agent settings and instruction files: `AGENTS.md`, `CLAUDE.md`, `GEMINI.md`, parts of `.claude/`, `.mcp.json`, `.codex/` and `.gemini/settings.json`. For every detected file it records the relative path, size and sha256; JSON/TOML files also get their top-level key names; Markdown files get nothing beyond that. P3-10 records the permission mode, model, effort and version the agent reports. The skills list, user-level files and the settings AgentDock sends (such as `mcpServers`) have no alpha packet. |
| V1 | Adds what alpha lacks: the Task profile and the session page show, read-only, what AgentDock detected and sent for this session (including the skills list, user-level files and the settings AgentDock sent) and the source path of each item. Detection uses rules that can fall behind agent versions (B5). |
| V2 (candidate) | A management page limited to **workspace-level** files: show a diff before writing and require explicit user confirmation. AgentDock does not change global or user-level settings and does not rewrite the original text for localization ([Language Policy](../architecture/language-policy.md)). |
| Not planned | Account-level connectors on claude.ai. |

### Observability and security

- Session creation, each `session/load` / `session/resume`, and each later `session/set_config_option` or `session/set_mode` write a settings event with what AgentDock is about to send: MCP server names, command paths, `args` and http `url`, the system prompt's hash and length, config option or mode values, and knowledge roots. The event is committed before the request is sent (G7).
- Redaction applies only to what AgentDock stores or displays (events, UI, exports). It does not apply to file content AgentDock returns to the agent for an ACP `fs/read_text_file` request (L2).
  - In the settings event, `env` values and http `headers` values are replaced and only their names are kept; values resolved from a Task profile's secret references are masked where they appear verbatim (G8). P2-7's `known_secret` rule ignores values shorter than 8 characters, so each time AgentDock resolves a reference (for new, load and resume) it rejects a value shorter than 8 characters with an explicit error. The Task profile itself stores only the references.
  - V1 also adds those resolved values to the session's `known_secrets` (P3-5), so other stored agent output is masked by the same rule. That output masking is best effort (B1).
  - Everything else is best effort with the P2-7 pattern rules: tokens in unusual formats inside `args`, query strings in an http MCP `url`, and secrets the user typed directly into a field (B1).
- Local events keep paths as they are. Exports, handoffs and summaries given to an LLM normalize the user's home directory to `%USERPROFILE%` or `~` (B2).
- MCP stdio servers are started by the agent; AgentDock only passes the configuration. The ACP schema describes the stdio `command` as the absolute path to the server executable, so AgentDock sends absolute paths.
- The checks AgentDock enforces live in the Rust backend ([ADR-0004](0004-rust-primary-backend.md)), not only in the frontend or in a prompt. The ADR-0003 v1 contract does not yet have these event types (`config_option_update` and `available_commands_update` are outside v1, [`acp-capabilities.md`](../contracts/acp-capabilities.md) line 95); adding them is a separate, additive contract change.

## Guarantees and limits

This is the single list of what this design promises. Other sections cite these IDs.

A **G** item is enforced entirely inside AgentDock's own code path. It must not depend on whether a field the agent reports is true, nor on a binding ACP does not provide, and it must name its mechanism and the V1 test that would fail if it were bypassed. The test names are requirements for V1 task packets; none exists yet. Everything else is a **B** (best effort) or **L** (cannot guarantee) item. G4 and G5 describe AgentDock's answer to a permission request **as received**; whether the agent's report is true is B3.

**Guaranteed**

| ID | Guarantee | Enforced by | V1 test that proves it |
| --- | --- | --- | --- |
| G1 | Files AgentDock writes with its own file I/O, including writes it performs for `fs/write_text_file`, are refused when, at the final check before the write, the target is inside a read-only root or undeterminable. | P4-1 V1 extension: per-root access mode, most restrictive mode among all containing roots (not `root_index`), read-only decision before `Ask`, undeterminable → `Deny` for `Write` and `Delete`. P4-6's re-check before rename uses the same rule. | `own_write_into_readonly_root_refused`: refused for a target inside the root, inside a nested read-only root under a writable root (`repo/graphify-out/x`), under a chain of missing parents in the root (`<vault>\new1\new2\note.md`), named with an 8.3 short name, through a junction or symlink, and for an existing file with more than one hard link; nothing is written in any case. |
| G2 | A Layer 1 setting is sent only through its ACP channel and only when its gate in the Layer 1 table is met: http MCP needs `mcpCapabilities.http`; stdio MCP needs none; `systemPrompt` and `additionalDirectories` need their `sessionCapabilities` entry; config options must be in the returned `configOptions`; `session/set_mode` must use an id in `availableModes`. | Session request builder in the ACP facade (P3-4, V1 extension), checked against the recorded capabilities and session response. | `gated_fields_absent_without_capability`: mock agent scenarios with and without each capability; the recorded requests contain each field only when its gate is met, and no unknown config option id or mode id is sent. |
| G3 | Every `additionalDirectories` entry AgentDock sends comes from the user-approved roots list and is an absolute path that passed the P4-1 scope check at the time it was sent, including on load and resume. | The same builder takes entries only from the approved roots list and calls `WorkspaceScope::check(…, PathIntent::Read)` right before each send. | `resume_rechecks_additional_directories`: a root removed from the approved list between create and resume is not in the `session/resume` request; a path not in the list is never sent. |
| G4 | A permission request whose P4-2 class is not `ReadOnly` and whose write target, as received, is inside a read-only root is answered with a `reject_*` option, or with the ACP `cancelled` outcome when the agent offered none, and an event records the reason. No user Allow rule overrides this. | P4-3 V1 extension: a read-only-root check placed with the built-in path denies, before user rules and before `AskUser`, using the P4-1 extension (G1 rules). | `permission_into_readonly_root_rejected`: an edit with `locations` inside the root, inside a nested read-only root and under missing parents in the root is rejected even with a matching user Allow rule; with no `reject_*` option the answer is `cancelled`; the event names the root. |
| G5 | While a read-only root is attached, a permission request whose class is not `ReadOnly` and whose write targets, as received, are incomplete or undeterminable is never approved by a rule; it waits for the user, is labelled "may write to a knowledge source", and the user can choose only `allow_once` or a reject option. | P4-3 V1 extension (`AskUser` regardless of user Allow rules); P4-2 V1 extension (write targets plus completeness flag; `Command` and redirection always incomplete); the backend stores the offered options without `allow_always`, `resolve_option_by_user` returns `OptionNotOffered` for a filtered option, and the fallbacks P4-3 §5 step 4 ("only `allow_always` → use it") and P4-5 `resolve_by_user(Approve)` deny instead when no `allow_once` exists. | `incomplete_target_needs_user_once`: `kind: execute` running a script, an edit without `locations`, a `kind: other` request without a command, and a command with redirection each stay pending despite a matching user Allow rule; the stored options exclude `allow_always`; selecting the filtered option id returns `OptionNotOffered`; a request with only `allow_always` cannot be approved through `resolve_by_user(Approve)` and resolves as denied. |
| G6 | `session/set_config_option` and `session/set_mode` are called only for values the user explicitly set in the Task profile or in the adapter settings (`AdapterConfig.permission_mode`); agent defaults are left as they are. | Task profile resolver and the P3-10 launch path: a call is emitted only for a field the user set. | `no_config_calls_without_user_choice`: with no value set in the profile or the adapter settings, the mock agent records zero `set_config_option` and `set_mode` calls; with only the adapter `permission_mode` set, it records exactly that one call. |
| G7 | The settings event is committed before AgentDock sends `session/new`, `session/load`, `session/resume`, `session/set_config_option` or `session/set_mode`. If the write fails, the request is not sent; a session does not start, and a mid-session setting is not changed. | Persist-first ordering, the same rule P4-3 uses for approvals and P4-6 uses for fs answers. | `settings_event_persisted_before_send`: with the store write blocked, the mock agent receives no `session/new`, and the start-failure message shown to the user comes from in-memory state (the store cannot be read). |
| G8 | In the settings event, `env` and http `headers` values are replaced by their names, and values resolved from secret references are masked where they appear verbatim. A resolved value shorter than 8 characters is rejected each time it is resolved. | Settings event builder (copies names only for `env` / `headers`); the P2-7 `known_secret` rule (values of 8 or more characters); a length check at every resolution (new, load, resume). | `settings_event_redaction`: the stored event's `env` and `headers` fields contain names only; an 8-character referenced value inside `args` is masked in the event; a 7-character referenced value fails with an explicit error on new and again on resume after the secret store changed. |

**Best effort (can miss cases)**

| ID | Limit |
| --- | --- |
| B1 | Pattern-based redaction (P2-7) of secrets in MCP `args`, http MCP `url` query strings, secrets typed directly by the user, and agent output that AgentDock stores (including masking resolved secrets through the session's `known_secrets`). Unusual formats or transformed values can slip through. |
| B2 | Home-directory normalization in exports, handoffs and LLM summaries. Other identifying path parts are not rewritten. |
| B3 | G4 and G5 rely on the request as the agent reported it: `kind`, `locations` and the command. A write labelled `read`, `search` or `think`, wrong `locations`, or a command whose real targets differ from the parsed ones, skips G4 and G5. |
| B4 | The available/unavailable display reflects what the agent advertises, which AgentDock cannot check. |
| B5 | The V1 "in effect" view and the alpha P3-9 scan use detection rules that can fall behind agent versions. |
| B6 | The "G4 and G5 not in effect" label for a non-asking permission mode recognises only mode ids AgentDock knows; an unknown bypass mode, or one the agent switches to by itself, can go unlabelled. |
| B7 | A `terminal/create` whose `cwd` is inside a read-only root (P4-1 extension, G1 rules) is refused. The command itself, its `env` and paths built at run time can still write into the root (L8). |

**Cannot guarantee**

| ID | Limit |
| --- | --- |
| L1 | Writes the agent makes without a permission request cannot be blocked: its built-in tools, its shell, its hooks, a bypass or auto mode, background processes started earlier (approved before and still running), paths the user earlier allowed with `allow_always` in the agent's own rules, and hard links the agent creates or uses. A knowledge root can still change. |
| L2 | Content the agent reads is not redacted by AgentDock: files it reads directly, results from MCP servers, and file content AgentDock returns for an ACP `fs/read_text_file` request. That content goes to the agent's model provider. |
| L3 | MCP servers, including knowledge MCP servers, are chosen by the user and run by the agent. Their tools, including write tools, are outside AgentDock's read-only scope; G5 adds a user decision only for calls the agent sends as non-`ReadOnly` permission requests. |
| L4 | AgentDock cannot stop user-level MCP servers or agent-owned files from loading, and until the spike it does not know whether `mcpServers` adds to or replaces the agent's configuration. |
| L5 | AgentDock cannot confirm that an agent applied an accepted setting beyond what the agent reports. |
| L6 | Secret values AgentDock passes to the agent in `env` or `headers` are held in plaintext by the agent and the MCP server process once sent. |
| L7 | A user approval is not a block; an approved action can write into a knowledge root. |
| L8 | Processes AgentDock starts are not write-protected for knowledge roots: commands it runs for the agent through `terminal/create`, check commands (P6-1) and other child processes write wherever the process can reach; only the paths AgentDock passes to them go through the scope check. ACP gives `terminal/create` no `toolCallId` or other binding to a permission request, so the agent can call it without asking; a command class needs only ACP permission and the scope check to run (`checkpoint-and-replay.md` line 96); and `cwd`, `env` and the command can direct writes anywhere the process can reach. Only the `cwd` check of B7 applies. |
| L9 | G1 holds at the final check before the write. A directory swapped for a junction or symlink between that check and the write is not prevented (P4-1 known gap: no handle-level protection). |

## Unverified (V1 spike before implementation)

Not checked yet for the Claude Code, Codex, Gemini CLI and Grok ACP adapters:

1. Which capabilities each adapter actually advertises: `sessionCapabilities.systemPrompt` (and `mode.override`), `sessionCapabilities.additionalDirectories`, `mcpCapabilities.http`, and which config options it returns.
2. How each adapter combines client-supplied `mcpServers` with its own MCP configuration (added or replaced).
3. Whether each adapter fills `toolCall.locations` and `kind` accurately for edits and writes, which B3 depends on.

These are measured one adapter at a time after P3-7, once real agents can be started in the app, and the results go to the compatibility records ([`acp-capabilities.md`](../contracts/acp-capabilities.md) or the #6/#42 matrix). This spike, together with the P4-1 extension above, is a precondition for starting V1 work on the toggles. Until the spike is done, every per-agent statement about these toggles is an assumption.

## Alternatives considered

1. **Offer system prompt `override`.** Rejected for V1. It replaces the agent's built-in instructions, including its safety instructions, and the ACP docs state that `override` does not change tool availability, MCP servers or permissions. A user could read "override" as a stronger safety control than it is.
2. **Edit the agent's own configuration files (MCP config, skills, memory files) to switch tools.** Rejected. It changes state the external runtime owns, persists beyond the session, and is invisible in the agent's own UI. A narrow, confirmed, workspace-only version is kept as a V2 candidate (Layer 2).
3. **Emulate unsupported toggles another way** (for example, put a system prompt addition into the first user message when `systemPrompt` is not advertised, or filter MCP tools by intercepting calls). Rejected: it is hidden interception and misreports what the agent received.
4. **Load all MCP servers by default.** Rejected because of the measured token cost.
5. **Build an AgentDock indexer, embeddings or repo map for knowledge sources.** Rejected, consistent with H37; graphify and Obsidian MCP stay external tools the user chooses.
6. **Trigger graphify builds from AgentDock.** Rejected for V1: building can send document content to an LLM provider, so it stays the user's own action.
7. **Call knowledge roots "read-only" without qualification.** Rejected: ACP has no read-only root, and AgentDock sees only the writes that reach it (L1).
8. **Deny every incomplete-target permission request while a knowledge root is attached** instead of asking the user (G5). Rejected for V1: the agent could hardly run any script or test. It is safer, so it may come back as an opt-in per knowledge root.
9. **Protect `terminal/create` by matching it to an earlier permission request.** Rejected: ACP provides no field to bind the two, so any match would be a guess (L8).

## Consequences

- Toggles behave differently per agent, and some will show "unavailable". That is honest degradation, not a bug.
- AgentDock cannot guarantee a minimal tool set (L4). The V1 read-only "in effect" view makes what it detected visible.
- Attaching a knowledge root makes most commands ask the user (G5), and the folder can still change (L1, L7, L8, L9).
- V1 task packets are needed, each containing the tests named in the G table:
  - P4-1 extension: per-root access mode, most restrictive containing root wins, read-only decision before `Ask`, undeterminable paths (8.3 names, missing parent chains, multiply linked files).
  - P4-2 extension: output write targets and a completeness flag; `Command` classes and redirection always incomplete.
  - P4-3 and P4-5 changes for G4 and G5 (read-only-root deny before user rules, `AskUser` for incomplete targets, `allow_always` filtering and the fallback changes).
  - Session request builder, Task profile resolver and settings event (G2, G3, G6, G7, G8), the P3-9 trust rule for Task profiles, the `terminal/*` service with the B7 `cwd` check, and new event types.
- Nothing in this ADR changes code, contracts or task packets.

## Sources

Checked on 2026-12-03:

- ACP: [Session setup](https://agentclientprotocol.com/protocol/session-setup), [Session config options](https://agentclientprotocol.com/protocol/session-config-options), [Session modes](https://agentclientprotocol.com/protocol/session-modes), [Slash commands](https://agentclientprotocol.com/protocol/slash-commands).
- MCP token cost: [Uber, Efficient software factory](https://www.uber.com/gb/en/blog/efficient-software-factory/).
- graphify: <https://github.com/Graphify-Labs/graphify> and the PyPI package `graphifyy`.
