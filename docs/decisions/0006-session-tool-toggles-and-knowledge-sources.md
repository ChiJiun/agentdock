# ADR-0006: Per-session tool toggles and knowledge sources go through ACP only

Date: 2026-12-03
Status: Proposed (becomes Accepted when the owner approves the PR that adds it). Planned for V1; nothing here is implemented, and the per-agent behaviour in [Unverified](#unverified-v1-spike-before-implementation) must be measured before V1 work starts.
Related: [ADR-0003](0003-task-session-event-contracts.md) (§5 capability detection), [ADR-0004](0004-rust-primary-backend.md), [ADR-0005](0005-model-tiers.md), [capability plan](../research/agentdock-capability-map.md), [Language Policy](../architecture/language-policy.md), [`acp-capabilities.md`](../contracts/acp-capabilities.md), task packets [P4-1](../tasks/P4-1-workspace-path-scope.md) and [P2-7](../tasks/P2-7-redaction-bounds.md); planned alpha packets P3-9 workspace trust gate and P3-10 session config snapshot (PR #113, not merged)

> **繁中摘要**：AgentDock 在 V1 只透過 ACP 協定提供的管道調整「當次 session」，不改外部 agent 自己的設定檔、不做隱藏攔截（V2 例外見第 2 層）。第 1 層（ACP 內可控：MCP 子集、system prompt `append`、config options、`additionalDirectories`）在 V1 做成 Task profile 的快速開關，依 agent 宣告的 capability 顯示可用或不可用；slash commands 只顯示；`session/load`／`session/resume` 用建立時那一版 Task profile 重送。知識來源同屬 Task profile，以知識 root 為單位：AgentDock 自己不寫入，Rust 後端拒絕落在知識 root 內、經 permission 或 ACP `fs/write_text_file` 的寫入與刪除；但 ACP 的 `additionalDirectories` 沒有唯讀語意，agent 不經 permission 的寫入與 agent 直接讀到的內容 AgentDock 都管不到，UI 要照實標示。V1 前置工作：擴充 P4-1 的 per-root 存取模式（另立任務包）。Obsidian vault 直接當知識 root；graphify 只當外部工具；不做知識來源索引器。第 2 層（skills、CLAUDE.md／AGENTS.md 等記憶檔、自訂 agent、帳號層 connector）不做背後切換：Alpha 由 P3-9 唯讀列出專案層設定與指示檔、P3-10 記錄 agent 回報的 permission mode／model／effort／版本；skills 清單、使用者層檔案與 AgentDock 送出的設定在 V1 補上。session 建立、load／resume 與每次 `set_config_option` 都記事件（秘密一律 redact）。各 agent 實際宣告哪些 capability、`mcpServers` 是附加還是取代，都要等 P3-7 後的 harness 實測。

## Context

- Users want a quick way to turn tools on and off per session (which MCP servers, extra instructions, mode/model, extra folders) and to point an agent at knowledge such as an Obsidian vault or a code graph.
- AgentDock drives external agents (Claude Code, Codex, Gemini CLI, Grok) over ACP. Those agents own their prompt loop, their configuration files and their account-level integrations. [AGENTS.md](../../AGENTS.md) requires respecting that ownership: no hidden model or tool interception.
- ACP already defines per-session channels for some of these settings, each gated by a capability the agent advertises ([`acp-capabilities.md`](../contracts/acp-capabilities.md) lines 20–25 and 51–54). Other settings (skills, memory files, subagents, account connectors) have no ACP channel at all.
- Loading every MCP server is expensive: Uber measured roughly 50K–70K extra tokens per session when all MCP servers were loaded ([Uber, Efficient software factory](https://www.uber.com/gb/en/blog/efficient-software-factory/)).
- A **Task profile** is a versionable data record that describes how to start a session for a kind of task: the agent, an MCP subset, a system prompt addition, config option values, knowledge sources, a verifier and a definition of done. It is planned for V1. This ADR adds two of its parts (tool toggles and knowledge sources); the rest of the record is out of scope here.

## Decision

### Principle

In V1, AgentDock changes only the **current session**, and only through channels the ACP protocol provides. It does not edit an external agent's own configuration files, does not inject settings through side channels, and does not intercept tools or models behind the agent's back. The only planned exception is the V2 candidate in [Layer 2](#layer-2-files-the-agent-owns-outside-the-protocol-no-background-switching).

### Layer 1: settings ACP lets the client control (V1, Task profile quick toggles)

Each toggle is shown as available or unavailable based on what the agent advertises in its `initialize` response or its session responses. When the agent does not support a toggle, the UI says so plainly; AgentDock does not fall back to another way of sneaking the setting in.

| Toggle | ACP channel | Gate and rules |
| --- | --- | --- |
| MCP subset | `mcpServers` on `session/new` (and on `session/load` / `session/resume`) | stdio must be supported by every agent. http only when the agent advertises `mcpCapabilities.http`. sse is deprecated by the MCP spec and is not supported. Default is **not** "all on" (token cost above). The agent's own user-level MCP servers may still load and AgentDock cannot remove them; whether client-supplied servers are added to or replace the agent's own configuration is not specified by ACP and must be measured per agent. |
| System prompt addition | `systemPrompt: { mode, content }` on `session/new` | Only sent when the agent advertises `sessionCapabilities.systemPrompt`. V1 offers `append` only. `override` is not offered (see [Alternatives](#alternatives-considered)). On `session/load` / `session/resume`, AgentDock sends the same `systemPrompt` again (ACP: SHOULD). |
| Mode, model, thinking level | `session/set_config_option` (categories `mode`, `model`, `model_config`, `speed`, `thought_level`; the agent decides the options) | Config options are the primary path, including for the permission mode; ACP says session modes will be removed in a future protocol version, so `session/set_mode` is only a compatibility fallback for agents that expose modes without config options. Boolean options are used only when AgentDock advertises `clientCapabilities.session.configOptions.boolean`. V1 lifts the alpha limit of P3-10, which never calls `session/set_config_option` for `model`, `thought_level`, `model_config` or `speed`; tier resolution follows [ADR-0005](0005-model-tiers.md). |
| Extra folders | `additionalDirectories` on `session/new` (and on `session/load` / `session/resume`) | Only sent when the agent advertises `sessionCapabilities.additionalDirectories`. Every entry is an absolute path and must first pass the P4-1 workspace path scope. ACP only widens the agent's set of file roots; it has **no read-only semantics**. On `session/load` / `session/resume`, AgentDock must send the full intended list again (ACP: MUST; an omitted or empty list does not restore earlier roots). |
| Slash commands | `available_commands_update` in `session/update` | Display only. ACP has no way to disable a command, so there is no toggle. |

Restoring a session (`session/load` / `session/resume`) uses the Task profile **version recorded when the session was created**, not the current version, so the resent `mcpServers`, `systemPrompt` and `additionalDirectories` match what the session started with.

### Knowledge sources (V1, part of the Task profile)

- The unit is a **knowledge root**: a folder that passes the P4-1 workspace path scope and, when the agent supports it, is passed as an `additionalDirectories` entry.
- What "AgentDock-side read-only" means, precisely:
  - AgentDock itself never writes to a knowledge root.
  - The Rust backend always denies a `session/request_permission` write or delete whose location falls inside a knowledge root, and always denies an ACP `fs/write_text_file` call (planned packet P4-6, PR #113) inside a knowledge root.
  - AgentDock **cannot** stop writes the agent makes without asking for permission (its built-in tools, its shell, or a bypass/auto mode), and it **cannot** redact content the agent reads directly from the folder. The UI states both limits next to each knowledge root.
- V1 prerequisite: P4-1 has no per-root access mode today (`WorkspaceScope::new(roots)` takes roots only, and access is decided per call through `PathIntent`). V1 needs P4-1 extended with a per-root access mode (for example read-only roots) before knowledge roots are built. This gets its own task packet.
- **Obsidian**: a vault is a folder of Markdown files, so it is used directly as a knowledge root. The Obsidian app is not required. If the user wants search or backlinks, they pick an Obsidian MCP server themselves through the MCP subset above.
- **graphify** (PyPI `graphifyy`, repo <https://github.com/Graphify-Labs/graphify>, dual-licensed Apache-2.0 and MIT; the PyPI metadata lists only Apache-2.0; latest version when checked: 0.9.125; supports Windows): AgentDock does not bundle or vendor it and treats it as an external tool. Two ways to connect it:
  - use its output folder `graphify-out/` as a knowledge root, or
  - add `graphify-mcp` (stdio; tools such as `query_graph`, `affected`, `shortest_path`, `get_node`, `get_neighbors`) to the MCP subset.

  When graphify builds a graph, code is parsed locally with tree-sitter, but semantic extraction of documents, PDFs and images is sent to the configured LLM provider. `--code-only`, or `GRAPHIFY_BACKEND=none` / `ollama`, keeps it offline. Building the graph is the user's own action; in V1 AgentDock only reads existing output and never triggers a build.
- Not built: a knowledge-source indexer, embeddings or a repo map. This matches the earlier research decision H37 in [coding-harness-comparison.md](../research/coding-harness-comparison.md) (external runtimes own these). The LSP-based `SymbolIndex` in the capability plan's "Codebase understanding and source reuse" row is a separate item; the existing tension between that row and H37 is not addressed here.
- Knowledge-source content is **untrusted data**: it can carry prompt injection and may contain secrets. Whatever AgentDock itself reads from a knowledge root goes through the Rust backend's path scope and redaction, and AgentDock never pushes a whole vault into the context automatically. A short index in AGENTS.md that tells the agent where to read remains the preferred approach.

### Layer 2: files the agent owns, outside the protocol (no background switching)

Skills, memory files (CLAUDE.md, AGENTS.md, GEMINI.md and similar), custom agents and subagents (for example `.claude/agents`) and Claude account-level connectors have no ACP configuration channel. AgentDock does not switch them behind the agent's back.

| Phase | What AgentDock does |
| --- | --- |
| Alpha | Planned packets in PR #113 (not merged): the P3-9 workspace trust gate lists, read-only, project-level agent settings and instruction files (AGENTS.md, CLAUDE.md, GEMINI.md, parts of `.claude/`), recording only file names and top-level keys; P3-10 records the permission mode, model, effort and version the agent reports. The skills list, user-level files and the settings AgentDock sends (such as `mcpServers`) have no alpha packet. |
| V1 | Adds what alpha lacks: the Task profile and the session page show, read-only, what is in effect for this session (including the skills list, user-level files and the settings AgentDock sent) and the source path of each item. |
| V2 (candidate) | A management page limited to **workspace-level** files: show a diff before writing and require explicit user confirmation. Never change global or user-level settings. Never rewrite the original text for localization ([Language Policy](../architecture/language-policy.md)). |
| Not planned | Account-level connectors on claude.ai. |

### Observability and security

- Each session creation, each `session/load` / `session/resume`, and each later `session/set_config_option` records the settings actually sent as an event: MCP server names, command paths and `args` (after [P2-7](../tasks/P2-7-redaction-bounds.md) redaction), the system prompt's hash and length, config option values, and knowledge roots. Env values and HTTP headers are always redacted; no plaintext secret is stored. A Task profile stores only references to secrets, never their values. The ADR-0003 v1 contract does not yet have these event types (`config_option_update` and `available_commands_update` are outside v1, [`acp-capabilities.md`](../contracts/acp-capabilities.md) line 95); adding them is a separate, additive contract change.
- Local events keep paths as they are. Exports, handoffs and summaries given to an LLM normalize the user's home directory to `%USERPROFILE%` or `~`.
- MCP stdio servers are started by the agent. AgentDock only passes the configuration. The ACP schema describes the stdio `command` as the absolute path to the server executable, so AgentDock sends absolute paths only.
- Permissions and scope limits are enforced in the Rust backend ([ADR-0004](0004-rust-primary-backend.md)), not only in the frontend or in a prompt.

## Unverified (V1 spike before implementation)

Not checked yet for the Claude Code, Codex, Gemini CLI and Grok ACP adapters:

1. Which capabilities each adapter actually advertises: `sessionCapabilities.systemPrompt` (and `mode.override`), `sessionCapabilities.additionalDirectories`, `mcpCapabilities.http`, and which config options it returns.
2. How each adapter combines client-supplied `mcpServers` with its own MCP configuration (added or replaced).

These are measured one adapter at a time after the P3-7 harness is usable, and the results go to the compatibility records ([`acp-capabilities.md`](../contracts/acp-capabilities.md) or the #6/#42 matrix). This spike, together with the P4-1 per-root access mode above, is a precondition for starting V1 work on the toggles. Until the spike is done, every per-agent statement about these toggles is an assumption.

## Alternatives considered

1. **Offer system prompt `override`.** Rejected for V1. It replaces the agent's built-in instructions, including its safety instructions, and the ACP docs state that `override` does not change tool availability, MCP servers or permissions. A user could read "override" as a stronger safety control than it is.
2. **Edit the agent's own configuration files (MCP config, skills, memory files) to switch tools.** Rejected. It changes state the external runtime owns, persists beyond the session, and is invisible in the agent's own UI. A narrow, confirmed, workspace-only version is kept as a V2 candidate (Layer 2).
3. **Emulate unsupported toggles another way** (for example, put a system prompt addition into the first user message when `systemPrompt` is not advertised, or filter MCP tools by intercepting calls). Rejected: it is hidden interception and misreports what the agent received.
4. **Load all MCP servers by default.** Rejected because of the measured token cost.
5. **Build an AgentDock indexer, embeddings or repo map for knowledge sources.** Rejected, consistent with H37; graphify and Obsidian MCP stay external tools the user chooses.
6. **Trigger graphify builds from AgentDock.** Rejected for V1: building can send document content to an LLM provider, so it stays the user's own action.

## Consequences

- Toggles behave differently per agent, and some will show "unavailable". That is honest degradation, not a bug.
- AgentDock cannot guarantee a minimal tool set: user-level MCP servers may still load and agent-owned files still apply. The V1 read-only "in effect" view makes that visible.
- Knowledge roots are read-only only on the AgentDock side; an agent that writes without asking for permission can still change them.
- New event types, the P4-1 per-root access mode and Task profile schema work are needed; none is part of this ADR.
- Nothing in this ADR changes code, contracts or task packets.

## Sources

Checked on 2026-12-03:

- ACP: [Session setup](https://agentclientprotocol.com/protocol/session-setup), [Session config options](https://agentclientprotocol.com/protocol/session-config-options), [Session modes](https://agentclientprotocol.com/protocol/session-modes), [Slash commands](https://agentclientprotocol.com/protocol/slash-commands).
- MCP token cost: [Uber, Efficient software factory](https://www.uber.com/gb/en/blog/efficient-software-factory/).
- graphify: <https://github.com/Graphify-Labs/graphify> and the PyPI package `graphifyy`.
