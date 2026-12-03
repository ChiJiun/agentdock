# ADR-0006: Per-session tool toggles and knowledge sources go through ACP only

Date: 2026-12-03
Status: Proposed (becomes Accepted when the owner approves the PR that adds it). Planned for V1; nothing here is implemented, and the per-agent behaviour in [Unverified](#unverified-v1-spike-before-implementation) must be measured before V1 work starts.
Related: [ADR-0003](0003-task-session-event-contracts.md) (§5 capability detection), [ADR-0004](0004-rust-primary-backend.md), [ADR-0005](0005-model-tiers.md), [capability plan](../research/agentdock-capability-map.md), [Language Policy](../architecture/language-policy.md), [`acp-capabilities.md`](../contracts/acp-capabilities.md), task packet [P4-1](../tasks/P4-1-workspace-path-scope.md); planned alpha packet P3-10 session config snapshot (PR #113, not merged)

> **繁中摘要**：AgentDock 只透過 ACP 協定提供的管道調整「當次 session」，不改外部 agent 自己的設定檔、不做隱藏攔截。第 1 層（ACP 內可控：MCP 子集、system prompt `append`、config options、`additionalDirectories`）在 V1 做成 Task profile 的快速開關，依 agent 宣告的 capability 顯示可用或不可用；slash commands 只顯示。知識來源同屬 Task profile，以唯讀 root 為單位（Obsidian vault 直接當唯讀 root；graphify 只當外部工具，讀 `graphify-out/` 或接 `graphify-mcp`），不自建索引。第 2 層（skills、CLAUDE.md／AGENTS.md 等記憶檔、自訂 agent、帳號層 connector）是 agent 擁有的檔案，不做背後切換：Alpha 由 P3-10 唯讀列出，V1 唯讀顯示本次生效內容，V2 候選為只限 workspace 層、寫入前顯示 diff 並經使用者確認的管理頁。每次 session 建立都把實際送出的設定記成事件（秘密一律 redact）。各 agent 實際宣告哪些 capability、`mcpServers` 是附加還是取代，都要等 P3-7 後的 harness 實測，列為 V1 開工前的 spike。

## Context

- Users want a quick way to turn tools on and off per session (which MCP servers, extra instructions, mode/model, extra readable folders) and to point an agent at knowledge such as an Obsidian vault or a code graph.
- AgentDock drives external agents (Claude Code, Codex, Gemini CLI, Grok) over ACP. Those agents own their prompt loop, their configuration files and their account-level integrations. [AGENTS.md](../../AGENTS.md) requires respecting that ownership: no hidden model or tool interception.
- ACP already defines per-session channels for some of these settings, each gated by a capability the agent advertises ([`acp-capabilities.md`](../contracts/acp-capabilities.md) lines 20–25 and 51–54). Other settings (skills, memory files, subagents, account connectors) have no ACP channel at all.
- Loading every MCP server is expensive: Uber measured roughly 50K–70K extra tokens per session when all MCP servers were loaded ([Uber, Efficient software factory](https://www.uber.com/gb/en/blog/efficient-software-factory/)).
- A **Task profile** is a versionable data record that describes how to start a session for a kind of task: the agent, an MCP subset, a system prompt addition, config option values, knowledge sources, a verifier and a definition of done. It is planned for V1. This ADR adds two of its parts (tool toggles and knowledge sources); the rest of the record is out of scope here.

## Decision

### Principle

AgentDock changes only the **current session**, and only through channels the ACP protocol provides. It does not edit an external agent's own configuration files, does not inject settings through side channels, and does not intercept tools or models behind the agent's back.

### Layer 1: settings ACP lets the client control (V1, Task profile quick toggles)

Each toggle is shown as available or unavailable based on what the agent advertises in its `initialize` response or its session responses. When the agent does not support a toggle, the UI says so plainly; AgentDock does not fall back to another way of sneaking the setting in.

| Toggle | ACP channel | Gate and rules |
| --- | --- | --- |
| MCP subset | `mcpServers` on `session/new` (and on `session/load` / `session/resume`) | stdio must be supported by every agent. http only when the agent advertises `mcpCapabilities.http`. sse is deprecated by the MCP spec and is not supported. Default is **not** "all on" (token cost above). The agent's own user-level MCP servers still load and AgentDock cannot remove them. Kimi drops MCP entries of type `acp`. Whether client-supplied servers are added to or replace the agent's own configuration is not specified by ACP and must be measured per agent. |
| System prompt addition | `systemPrompt: { mode, content }` on `session/new` | Only sent when the agent advertises `sessionCapabilities.systemPrompt`. V1 offers `append` only. `override` is not offered (see [Alternatives](#alternatives-considered)). |
| Mode, model, thinking level | `session/set_config_option` (categories `mode`, `model`, `model_config`, `speed`, `thought_level`; the agent decides the options) | Config options are primary. The older `session/set_mode` is marked for future removal in the ACP docs and is kept only as a compatibility fallback for modes. Tier resolution follows [ADR-0005](0005-model-tiers.md). |
| Extra readable folders | `additionalDirectories` on `session/new` | Only sent when the agent advertises `sessionCapabilities.additionalDirectories`. Every entry is an absolute path and must first pass the P4-1 workspace path scope. |
| Slash commands | `available_commands_update` in `session/update` | Display only. ACP has no way to disable a command, so there is no toggle. |

### Knowledge sources (V1, part of the Task profile)

- The unit is a **read-only root**: a folder that passes the P4-1 workspace path scope as read-only and, when the agent supports it, is passed as an `additionalDirectories` entry.
- **Obsidian**: a vault is a folder of Markdown files, so it is used directly as a read-only root. The Obsidian app is not required. If the user wants search or backlinks, they pick an Obsidian MCP server themselves through the MCP subset above.
- **graphify** (PyPI `graphifyy`, repo <https://github.com/Graphify-Labs/graphify>, dual-licensed Apache-2.0 and MIT; the PyPI metadata lists only Apache-2.0; latest version when checked: 0.9.125; supports Windows): AgentDock does not bundle or vendor it and treats it as an external tool. Two ways to connect it:
  - use its output folder `graphify-out/` as a read-only root, or
  - add `graphify-mcp` (stdio; tools such as `query_graph`, `affected`, `shortest_path`, `get_node`, `get_neighbors`) to the MCP subset.

  When graphify builds a graph, code is parsed locally with tree-sitter, but semantic extraction of documents, PDFs and images is sent to the configured LLM provider. `--code-only`, or `GRAPHIFY_BACKEND=none` / `ollama`, keeps it offline. Building the graph is the user's own action; in V1 AgentDock only reads existing output and never triggers a build.
- Not built: an own indexer, embeddings or a repo map. This matches the earlier research decision H37 in [coding-harness-comparison.md](../research/coding-harness-comparison.md) (external runtimes own these).
- Knowledge-source content is **untrusted data**: it can carry prompt injection and may contain secrets. It is read-only, goes through the Rust backend's path scope and redaction, and AgentDock never pushes a whole vault into the context automatically. A short index in AGENTS.md that tells the agent where to read remains the preferred approach.

### Layer 2: files the agent owns, outside the protocol (no background switching)

Skills, memory files (CLAUDE.md, AGENTS.md, GEMINI.md and similar), custom agents and subagents (for example `.claude/agents`) and Claude account-level connectors have no ACP configuration channel. AgentDock does not switch them behind the agent's back.

| Phase | What AgentDock does |
| --- | --- |
| Alpha | The planned P3-10 session config snapshot (PR #113, not merged) lists, read-only, the files it detects and the settings sent for this session. |
| V1 | The Task profile and the session page show, read-only, what is in effect for this session and the source path of each item. |
| V2 (candidate) | A management page limited to **workspace-level** files: show a diff before writing and require explicit user confirmation. Never change global or user-level settings. Never rewrite the original text for localization ([Language Policy](../architecture/language-policy.md)). |
| Not planned | Account-level connectors on claude.ai. |

### Observability and security

- Each session creation records the settings actually sent as an event: MCP server names and command paths, the system prompt's hash and length, config option values, and knowledge-source roots. Env values and HTTP headers are always redacted; no plaintext secret is stored. A Task profile stores only references to secrets, never their values. The ADR-0003 v1 contract does not yet have these event types (`config_option_update` and `available_commands_update` are outside v1, [`acp-capabilities.md`](../contracts/acp-capabilities.md) line 95); adding them is a separate, additive contract change.
- MCP stdio servers are started by the agent. AgentDock only passes the configuration. The ACP schema describes the stdio `command` as the absolute path to the server executable, so AgentDock sends absolute paths only.
- Permissions and scope limits are enforced in the Rust backend ([ADR-0004](0004-rust-primary-backend.md)), not only in the frontend or in a prompt.

## Unverified (V1 spike before implementation)

Not checked yet for the Claude Code, Codex, Gemini CLI and Grok ACP adapters:

1. Which capabilities each adapter actually advertises: `sessionCapabilities.systemPrompt` (and `mode.override`), `sessionCapabilities.additionalDirectories`, `mcpCapabilities.http`, and which config options it returns.
2. How each adapter combines client-supplied `mcpServers` with its own MCP configuration (added or replaced).

These are measured one adapter at a time after the P3-7 harness is usable, and the results go to the compatibility records ([`acp-capabilities.md`](../contracts/acp-capabilities.md) or the #6/#42 matrix). This spike is a precondition for starting V1 work on the toggles. Until it is done, every per-agent statement about these toggles is an assumption.

## Alternatives considered

1. **Offer system prompt `override`.** Rejected for V1. It replaces the agent's built-in instructions, including its safety instructions, and the ACP docs state that `override` does not change tool availability, MCP servers or permissions. A user could read "override" as a stronger safety control than it is.
2. **Edit the agent's own configuration files (MCP config, skills, memory files) to switch tools.** Rejected. It changes state the external runtime owns, persists beyond the session, and is invisible in the agent's own UI. A narrow, confirmed, workspace-only version is kept as a V2 candidate (Layer 2).
3. **Emulate unsupported toggles another way** (for example, put a system prompt addition into the first user message when `systemPrompt` is not advertised, or filter MCP tools by intercepting calls). Rejected: it is hidden interception and misreports what the agent received.
4. **Load all MCP servers by default.** Rejected because of the measured token cost.
5. **Build an AgentDock indexer, embeddings or repo map for knowledge sources.** Rejected, consistent with H37; graphify and Obsidian MCP stay external tools the user chooses.
6. **Trigger graphify builds from AgentDock.** Rejected for V1: building can send document content to an LLM provider, so it stays the user's own action.

## Consequences

- Toggles behave differently per agent, and some will show "unavailable". That is honest degradation, not a bug.
- AgentDock cannot guarantee a minimal tool set: user-level MCP servers and agent-owned files still apply. The V1 read-only "in effect" view makes that visible.
- New event types and Task profile schema work are needed; neither is part of this ADR.
- Nothing in this ADR changes code, contracts or task packets.

## Sources

Checked on 2026-12-03:

- ACP: [Session setup](https://agentclientprotocol.com/protocol/session-setup), [Session config options](https://agentclientprotocol.com/protocol/session-config-options), [Session modes](https://agentclientprotocol.com/protocol/session-modes), [Slash commands](https://agentclientprotocol.com/protocol/slash-commands).
- MCP token cost: [Uber, Efficient software factory](https://www.uber.com/gb/en/blog/efficient-software-factory/).
- graphify: <https://github.com/Graphify-Labs/graphify> and the PyPI package `graphifyy`.
