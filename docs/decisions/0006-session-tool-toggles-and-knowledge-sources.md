# ADR-0006: Per-session tool toggles and knowledge sources go through ACP only

Date: 2026-12-03
Status: Proposed (becomes Accepted when the owner approves the PR that adds it). Planned for V1; nothing here is implemented, and the per-agent behaviour in [Unverified](#unverified-v1-spike-before-implementation) must be measured before V1 work starts.
Related: [ADR-0003](0003-task-session-event-contracts.md) (§5 capability detection), [ADR-0004](0004-rust-primary-backend.md), [ADR-0005](0005-model-tiers.md), [capability plan](../research/agentdock-capability-map.md), [Language Policy](../architecture/language-policy.md), [`acp-capabilities.md`](../contracts/acp-capabilities.md), task packets [P4-1](../tasks/P4-1-workspace-path-scope.md), [P4-2](../tasks/P4-2-operation-classification.md) and [P2-7](../tasks/P2-7-redaction-bounds.md); planned alpha packets P3-9 workspace trust gate, P3-10 session config snapshot and P4-6 ACP client fs (PR #113, not merged)

> **繁中摘要**：V1 的 AgentDock 只透過 ACP 協定提供的管道調整「當次 session」，自己的程式不改外部 agent 的設定檔、不做隱藏攔截（V2 例外見第 2 層）。第 1 層（MCP 子集、system prompt `append`、config options、`additionalDirectories`）做成 Task profile 的快速開關，依 agent 宣告的 capability 顯示可用或不可用；config option 只在使用者明確選值時才送。知識來源以資料夾為單位（Obsidian vault、`graphify-out/`），只在 AgentDock 端唯讀：AgentDock 自己不寫入；能判定寫入目標落在知識 root 內的 permission request 一律拒絕；判定不出寫入目標的 permission request 不自動核准、交給使用者並標示「可能寫入知識來源」；但 agent 不經 permission 的寫入、MCP server 自己的寫入工具、agent 直接讀到的內容，AgentDock 都擋不住也遮蔽不了。使用者選的 MCP server 由 agent 啟動，不在唯讀範圍內。所有保證與限制集中在「Guarantees and limits」一節（能保證／盡力而為／做不到），其他段落只引用它。第 2 層（skills、記憶檔、自訂 agent、帳號層 connector）不做背後切換：Alpha 由 P3-9 與 P3-10 記錄，V1 補齊唯讀顯示。各 agent 的 capability 與 `mcpServers` 合併語意待 P3-7 後實測。

## Context

- Users want a quick way to turn tools on and off per session (which MCP servers, extra instructions, mode/model, extra folders) and to point an agent at knowledge such as an Obsidian vault or a code graph.
- AgentDock drives external agents (Claude Code, Codex, Gemini CLI, Grok) over ACP. Those agents own their prompt loop, their configuration files and their account-level integrations. [AGENTS.md](../../AGENTS.md) requires respecting that ownership: no hidden model or tool interception.
- ACP already defines per-session channels for some of these settings, each gated by a capability the agent advertises ([`acp-capabilities.md`](../contracts/acp-capabilities.md) lines 20–25 and 51–54). Other settings (skills, memory files, subagents, account connectors) have no ACP channel at all.
- An agent in its own bypass or full-access mode sends no permission request, and AgentDock's approval guarantees cover only what reaches AgentDock ([`acp-capabilities.md`](../contracts/acp-capabilities.md) line 100). Every statement below inherits that limit.
- Loading every MCP server is expensive: Uber measured roughly 50K–70K extra tokens per session when all MCP servers were loaded ([Uber, Efficient software factory](https://www.uber.com/gb/en/blog/efficient-software-factory/)).
- A **Task profile** is a versionable data record that describes how to start a session for a kind of task: the agent, an MCP subset, a system prompt addition, config option values, knowledge sources, a verifier and a definition of done. It is planned for V1. This ADR adds two of its parts (tool toggles and knowledge sources); the rest of the record is out of scope here.

## Decision

### Principle

In V1, AgentDock's own code changes only the **current session**, and only through channels the ACP protocol provides. It does not edit an external agent's own configuration files, does not inject settings through side channels, and does not intercept tools or models behind the agent's back. The only planned exception is the V2 candidate in [Layer 2](#layer-2-files-the-agent-owns-outside-the-protocol-no-background-switching). This constrains what AgentDock does; it does not control what the agent does ([Guarantees and limits](#guarantees-and-limits)).

### Layer 1: settings ACP lets the client control (V1, Task profile quick toggles)

Each toggle is shown as available or unavailable based on what the agent advertises in its `initialize` response or its session responses. When the agent does not advertise a toggle, the UI shows it as unavailable and AgentDock does not send the setting another way (G2). An advertised toggle is not proof that the agent applies it (L5).

| Toggle | ACP channel | Gate and rules |
| --- | --- | --- |
| MCP subset | `mcpServers` on `session/new`, `session/load` and `session/resume` | ACP requires every agent to support stdio. http only when the agent advertises `mcpCapabilities.http`. sse is deprecated by the MCP spec and is not offered. The default is not "all on" (token cost above). The agent's own user-level MCP servers may still load, and AgentDock cannot remove them; whether client-supplied servers are added to or replace the agent's own configuration is not specified by ACP and must be measured per agent (L4). The servers run under the agent, not under AgentDock (L3). |
| System prompt addition | `systemPrompt: { mode, content }` on `session/new`, `session/load` and `session/resume` | Sent only when the agent advertises `sessionCapabilities.systemPrompt`. V1 offers `append` only; `override` is not offered (see [Alternatives](#alternatives-considered)). On load and resume, AgentDock sends the same `systemPrompt` again (ACP: SHOULD). |
| Mode, model, thinking level | `session/set_config_option` (categories `mode`, `model`, `model_config`, `speed`, `thought_level`; the agent decides the options) | V1 calls `session/set_config_option` only for a value the user explicitly chose in the Task profile; it never normalizes the agent's default effort or any other default (G6). Config options are the primary path, including for the permission mode; ACP says session modes will be removed in a future protocol version, so `session/set_mode` is a compatibility fallback for agents that expose modes without config options. Boolean options are used only when AgentDock advertises `clientCapabilities.session.configOptions.boolean`. V1 lifts the alpha limit of P3-10, which never calls `session/set_config_option` for `model`, `thought_level`, `model_config` or `speed`; tier resolution follows [ADR-0005](0005-model-tiers.md). |
| Extra folders | `additionalDirectories` on `session/new`, `session/load` and `session/resume` | Sent only when the agent advertises `sessionCapabilities.additionalDirectories`. Each entry is an absolute path that passes the P4-1 workspace path scope when it is sent (G3). ACP only widens the agent's set of file roots; it has no read-only semantics. On load and resume, AgentDock sends the full intended list again (ACP: MUST; an omitted or empty list does not restore earlier roots). |
| Slash commands | `available_commands_update` in `session/update` | Display only. ACP does not define a way to disable a command, so there is no toggle. |

Restoring a session (`session/load` / `session/resume`) resends `mcpServers`, `systemPrompt` and `additionalDirectories` from the Task profile **version recorded when the session was created**. This is a design choice so the restored session matches how it started; ACP itself allows a different list on restore. The resent `additionalDirectories` are checked again against the P4-1 scope as it is at restore time; an entry that no longer passes is not sent, and whether the restore then continues or stops for the user is left to the V1 task packet.

### Knowledge sources (V1, part of the Task profile)

- The unit is a **knowledge root**: a folder (an Obsidian vault, `graphify-out/`) that passes the P4-1 workspace path scope and, when the agent advertises it, is passed as an `additionalDirectories` entry.
- Knowledge roots are read-only **on the AgentDock side only**. The policy:
  - AgentDock's own code does not write to a knowledge root (G1).
  - A `session/request_permission` whose write or delete target AgentDock can determine, from `toolCall.locations` or from the command as parsed by P4-2, and which falls inside a knowledge root, is denied. An ACP `fs/write_text_file` call inside a knowledge root (planned packet P4-6) is denied (G4).
  - While a knowledge root is attached, a permission request whose write target AgentDock cannot determine (`kind: execute` running a script, an edit without `locations`, or a P4-2 `Unclassified` result) is never auto-approved: only the user can approve it, and the UI labels it "may write to a knowledge source" (G5).
  - This still does not guarantee the folder stays unchanged: target detection can be wrong (B3), a user approval is not a block (L7), and writes that never reach AgentDock cannot be stopped (L1). Content the agent reads directly is not redacted (L2).
- V1 prerequisite: P4-1 has no per-root access mode today (`WorkspaceScope::new(roots)` takes roots only, and access is decided per call through `PathIntent`). V1 needs P4-1 extended with a per-root access mode before knowledge roots are built. This gets its own task packet.
- **Knowledge MCP servers** (for example an Obsidian MCP server or `graphify-mcp`) are a different thing: the user chooses them, the agent starts and runs them through the MCP subset above, and they may expose write tools. They are outside the AgentDock-side read-only scope (L3).
- **Obsidian**: a vault is a folder of Markdown files, so it is used directly as a knowledge root. The Obsidian app is not required. Search or backlinks need an Obsidian MCP server the user picks.
- **graphify** (PyPI `graphifyy`, repo <https://github.com/Graphify-Labs/graphify>, dual-licensed Apache-2.0 and MIT; the PyPI metadata lists only Apache-2.0; latest version when checked: 0.9.125; supports Windows): AgentDock does not bundle or vendor it and treats it as an external tool. Two ways to connect it:
  - use its output folder `graphify-out/` as a knowledge root, or
  - add `graphify-mcp` (stdio; tools such as `query_graph`, `affected`, `shortest_path`, `get_node`, `get_neighbors`) to the MCP subset.

  When graphify builds a graph, code is parsed locally with tree-sitter, but semantic extraction of documents, PDFs and images is sent to the configured LLM provider. `--code-only`, or `GRAPHIFY_BACKEND=none` / `ollama`, keeps it offline. Building the graph is the user's own action; in V1 AgentDock only reads existing output and does not start a build.
- Not built: a knowledge-source indexer, embeddings or a repo map. This matches the earlier research decision H37 in [coding-harness-comparison.md](../research/coding-harness-comparison.md) (external runtimes own these). The LSP-based `SymbolIndex` in the capability plan's "Codebase understanding and source reuse" row is a separate item; the existing tension between that row and H37 is not addressed here.
- Knowledge-source content is **untrusted data**: it can carry prompt injection and may contain secrets. What AgentDock itself reads from a knowledge root goes through the Rust backend's path scope and P2-7 redaction (B1), and AgentDock does not push a whole vault into the context on its own. A short index in AGENTS.md that tells the agent where to read remains the preferred approach.

### Layer 2: files the agent owns, outside the protocol (no background switching)

Skills, memory files (CLAUDE.md, AGENTS.md, GEMINI.md and similar), custom agents and subagents (for example `.claude/agents`) and Claude account-level connectors have no ACP configuration channel. AgentDock does not switch them behind the agent's back.

| Phase | What AgentDock does |
| --- | --- |
| Alpha | Planned packets in PR #113 (not merged). The P3-9 workspace trust gate scans, read-only, project-level agent settings and instruction files: `AGENTS.md`, `CLAUDE.md`, `GEMINI.md`, parts of `.claude/`, `.mcp.json`, `.codex/` and `.gemini/settings.json`. It records file name, size and sha256; for JSON/TOML files also the top-level key names; for Markdown files only the name and hash. P3-10 records the permission mode, model, effort and version the agent reports. The skills list, user-level files and the settings AgentDock sends (such as `mcpServers`) have no alpha packet. |
| V1 | Adds what alpha lacks: the Task profile and the session page show, read-only, what AgentDock detected and sent for this session (including the skills list, user-level files and the settings AgentDock sent) and the source path of each item. Detection uses rules that can fall behind agent versions (B5). |
| V2 (candidate) | A management page limited to **workspace-level** files: show a diff before writing and require explicit user confirmation. AgentDock does not change global or user-level settings and does not rewrite the original text for localization ([Language Policy](../architecture/language-policy.md)). |
| Not planned | Account-level connectors on claude.ai. |

### Observability and security

- Session creation, each `session/load` / `session/resume`, and each later `session/set_config_option` write an event with the settings AgentDock sent (G7): MCP server names, command paths, `args` and http `url`, the system prompt's hash and length, config option values, and knowledge roots.
- Redaction in those events is split by how certain it is (G8, B1, L6):
  - `env` values and http `headers` values are replaced; only their names are kept.
  - Values resolved from a Task profile's secret references are masked with the P2-7 `KnownSecret` rule wherever they appear verbatim. The Task profile itself stores only the references.
  - Everything else is best effort with the P2-7 pattern rules: tokens in unusual formats inside `args`, query strings in an http MCP `url`, and secrets the user typed directly into a field.
- Local events keep paths as they are. Exports, handoffs and summaries given to an LLM normalize the user's home directory to `%USERPROFILE%` or `~` (B2).
- MCP stdio servers are started by the agent; AgentDock only passes the configuration. The ACP schema describes the stdio `command` as the absolute path to the server executable, so AgentDock sends absolute paths.
- The checks above that AgentDock does enforce live in the Rust backend ([ADR-0004](0004-rust-primary-backend.md)), not only in the frontend or in a prompt. The ADR-0003 v1 contract does not yet have these event types (`config_option_update` and `available_commands_update` are outside v1, [`acp-capabilities.md`](../contracts/acp-capabilities.md) line 95); adding them is a separate, additive contract change.

## Guarantees and limits

This is the single list of what this design promises. Other sections cite these IDs. "Guaranteed" means AgentDock's own code is designed to behave this way and it can be tested; it says nothing about what the agent does.

**Guaranteed (AgentDock's own behaviour, testable)**

| ID | Guarantee |
| --- | --- |
| G1 | In V1, AgentDock's own code does not write to knowledge roots and does not edit agent configuration files. |
| G2 | Layer 1 settings are sent only through their ACP channel and only when the agent advertised the matching capability; an unadvertised toggle is shown as unavailable and not sent another way. |
| G3 | Every `additionalDirectories` entry AgentDock sends is an absolute path that passed the P4-1 scope check at the time it was sent, including on load and resume. |
| G4 | A permission request whose write or delete target AgentDock determined to be inside a knowledge root is denied; an ACP `fs/write_text_file` inside a knowledge root is denied. Applies only to requests that reach AgentDock. |
| G5 | While a knowledge root is attached, a permission request with an undetermined write target is not auto-approved; it waits for the user and is labelled "may write to a knowledge source". |
| G6 | `session/set_config_option` is called only for values the user explicitly chose; agent defaults are left as they are. |
| G7 | Session creation, load, resume and each `session/set_config_option` produce an event with the settings sent, subject to the event store's own failure handling. |
| G8 | In those events, `env` and http `headers` values are replaced by their names, and values resolved from secret references are masked where they appear verbatim. |

**Best effort (can miss cases)**

| ID | Limit |
| --- | --- |
| B1 | Pattern-based redaction (P2-7) of secrets in MCP `args`, http MCP `url` query strings, secrets typed directly by the user, and content AgentDock itself reads from knowledge roots. Unusual formats can slip through. |
| B2 | Home-directory normalization in exports, handoffs and LLM summaries. Other identifying path parts are not rewritten. |
| B3 | Determining a permission request's write target from `toolCall.locations` and P4-2 parsing. It depends on what the agent fills in; a script, a relative path or a link created later can write somewhere the check did not see. |
| B4 | The available/unavailable display reflects what the agent advertises, which AgentDock cannot check. |
| B5 | The V1 "in effect" view and the alpha P3-9 scan use detection rules that can fall behind agent versions. |

**Cannot guarantee**

| ID | Limit |
| --- | --- |
| L1 | Writes the agent makes without a permission request (its built-in tools, its shell, a bypass or auto mode) cannot be blocked, so a knowledge root can still change. |
| L2 | Content the agent reads directly from a knowledge root, or receives from an MCP server, is not redacted by AgentDock and goes to the agent's model provider. |
| L3 | MCP servers, including knowledge MCP servers, are chosen by the user and run by the agent. Their tools, including write tools, are outside AgentDock's read-only scope. |
| L4 | AgentDock cannot stop user-level MCP servers or agent-owned files from loading, and until the spike it does not know whether `mcpServers` adds to or replaces the agent's configuration. |
| L5 | AgentDock cannot confirm that an agent applied an accepted setting beyond what the agent reports. |
| L6 | Secret values AgentDock passes to the agent in `env` or `headers` are held in plaintext by the agent and the MCP server process once sent. |
| L7 | A user approval of an undetermined-target request is not a block; the approved action can write into a knowledge root. |

## Unverified (V1 spike before implementation)

Not checked yet for the Claude Code, Codex, Gemini CLI and Grok ACP adapters:

1. Which capabilities each adapter actually advertises: `sessionCapabilities.systemPrompt` (and `mode.override`), `sessionCapabilities.additionalDirectories`, `mcpCapabilities.http`, and which config options it returns.
2. How each adapter combines client-supplied `mcpServers` with its own MCP configuration (added or replaced).
3. Whether each adapter fills `toolCall.locations` for edits and writes, which B3 depends on.

These are measured one adapter at a time after the P3-7 harness is usable, and the results go to the compatibility records ([`acp-capabilities.md`](../contracts/acp-capabilities.md) or the #6/#42 matrix). This spike, together with the P4-1 per-root access mode above, is a precondition for starting V1 work on the toggles. Until the spike is done, every per-agent statement about these toggles is an assumption.

## Alternatives considered

1. **Offer system prompt `override`.** Rejected for V1. It replaces the agent's built-in instructions, including its safety instructions, and the ACP docs state that `override` does not change tool availability, MCP servers or permissions. A user could read "override" as a stronger safety control than it is.
2. **Edit the agent's own configuration files (MCP config, skills, memory files) to switch tools.** Rejected. It changes state the external runtime owns, persists beyond the session, and is invisible in the agent's own UI. A narrow, confirmed, workspace-only version is kept as a V2 candidate (Layer 2).
3. **Emulate unsupported toggles another way** (for example, put a system prompt addition into the first user message when `systemPrompt` is not advertised, or filter MCP tools by intercepting calls). Rejected: it is hidden interception and misreports what the agent received.
4. **Load all MCP servers by default.** Rejected because of the measured token cost.
5. **Build an AgentDock indexer, embeddings or repo map for knowledge sources.** Rejected, consistent with H37; graphify and Obsidian MCP stay external tools the user chooses.
6. **Trigger graphify builds from AgentDock.** Rejected for V1: building can send document content to an LLM provider, so it stays the user's own action.
7. **Call knowledge roots "read-only" without qualification.** Rejected: ACP has no read-only root, and AgentDock sees only the writes that reach it (L1).

## Consequences

- Toggles behave differently per agent, and some will show "unavailable". That is honest degradation, not a bug.
- AgentDock cannot guarantee a minimal tool set (L4). The V1 read-only "in effect" view makes what it detected visible.
- Knowledge roots can still change through writes that do not reach AgentDock (L1) or that the user approved (L7).
- New event types, the P4-1 per-root access mode and Task profile schema work are needed; none is part of this ADR.
- Nothing in this ADR changes code, contracts or task packets.

## Sources

Checked on 2026-12-03:

- ACP: [Session setup](https://agentclientprotocol.com/protocol/session-setup), [Session config options](https://agentclientprotocol.com/protocol/session-config-options), [Session modes](https://agentclientprotocol.com/protocol/session-modes), [Slash commands](https://agentclientprotocol.com/protocol/slash-commands).
- MCP token cost: [Uber, Efficient software factory](https://www.uber.com/gb/en/blog/efficient-software-factory/).
- graphify: <https://github.com/Graphify-Labs/graphify> and the PyPI package `graphifyy`.
