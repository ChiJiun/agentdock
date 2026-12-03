# ADR-0006: Per-session tool toggles and knowledge sources go through ACP only

Date: 2026-12-03
Status: Proposed (becomes Accepted when the owner approves the PR that adds it). Planned for V1; nothing here is implemented, and the per-agent behaviour in [Unverified](#unverified-v1-spike-before-implementation) must be measured before V1 work starts.
Related: [ADR-0002](0002-source-reuse.md) (APR-11), [ADR-0003](0003-task-session-event-contracts.md) (§5 capability detection), [ADR-0004](0004-rust-primary-backend.md), [ADR-0005](0005-model-tiers.md), [capability plan](../research/agentdock-capability-map.md), [Language Policy](../architecture/language-policy.md), [`acp-capabilities.md`](../contracts/acp-capabilities.md), [`checkpoint-and-replay.md`](../contracts/checkpoint-and-replay.md), task packets [P4-1](../tasks/P4-1-workspace-path-scope.md), [P4-2](../tasks/P4-2-operation-classification.md), [P4-3](../tasks/P4-3-approval-engine.md), [P3-5](../tasks/P3-5-session-runtime.md), [P6-1](../tasks/P6-1-check-runner.md) and [P2-7](../tasks/P2-7-redaction-bounds.md); planned alpha packets P3-9 workspace trust gate, P3-10 session config snapshot, P4-5 permission options and P4-6 ACP client fs (PR #113, not merged)

> **繁中摘要**：V1 的 AgentDock 只透過 ACP 協定提供的管道調整「當次 session」，自己的程式不改外部 agent 的設定檔、不做隱藏攔截。第 1 層（MCP 子集、system prompt `append`、config options、`additionalDirectories`）做成 Task profile 的快速開關；Task profile 存在 AgentDock 本機設定，repo 內的 profile 不會自動生效。知識來源以資料夾為單位（Obsidian vault、`graphify-out/`）。session 建立時掛了任何唯讀知識 root，就進入**嚴格模式**，固定到 session 結束：AgentDock 自己的檔案 I/O 不寫進唯讀 root；agent 送來的**每一筆** permission request（不論 P4-2 分類）與**每一個** `terminal/create` 都要使用者逐次核准、只給 allow once，policy Allow 規則、host-policy Allow、`allow_always`、Question 判定都不能自動核准；唯一例外是沒有 command、kind 為 `read`／`search` 且所有 locations 都在 scope 內的請求（agent 可能謊報 kind，列為盡力而為）。有任何值被遮蔽時不能直接核准，要先在本機展開；嚴格模式下不送任何非預設的 permission mode。代價是這種 session 幾乎每個操作都要點一次核准。AgentDock 啟動的 git 子程序、check 命令、先前已在執行的程序、agent 自身的自動核准模式不在保護內。「Guarantees and limits」一節的保證都有強制機制與 V1 測試。第 2 層（skills、記憶檔、自訂 agent、帳號層 connector）不做背後切換：Alpha 由 P3-9 與 P3-10 記錄，V1 補齊唯讀顯示；修改 workspace 層 agent 檔案只列為未來候選，需擁有者決定。各 agent 的 capability、`mcpServers` 合併語意、回報的 kind 與預設 mode 是否會送 permission request，要等 P3-7 之後、真實 agent 可在 app 內啟動時實測。

## Context

- Users want a quick way to turn tools on and off per session (which MCP servers, extra instructions, mode/model, extra folders) and to point an agent at knowledge such as an Obsidian vault or a code graph.
- AgentDock drives external agents (Claude Code, Codex, Gemini CLI, Grok) over ACP. Those agents own their prompt loop, their configuration files and their account-level integrations. [AGENTS.md](../../AGENTS.md) requires respecting that ownership: no hidden model or tool interception.
- ACP already defines per-session channels for some of these settings, each gated by a capability the agent advertises ([`acp-capabilities.md`](../contracts/acp-capabilities.md) lines 20–25 and 51–54). Other settings (skills, memory files, subagents, account connectors) have no ACP channel at all.
- An agent in its own bypass or full-access mode sends no permission request; AgentDock's approval guarantees cover only what reaches AgentDock, and the hard guarantee applies only to operations AgentDock itself performs ([`acp-capabilities.md`](../contracts/acp-capabilities.md) line 100; ADR-0002 APR-11). Every statement below inherits that limit.
- Loading every MCP tool schema up front is expensive: Uber reports that with over 100 tools installed, pre-loading added roughly 50K–70K tokens of schema overhead to the initial prompt ([Uber, Efficient software factory](https://www.uber.com/gb/en/blog/efficient-software-factory/)).
- ACP's `terminal/create` carries no `toolCallId` or other field that binds it to a permission request. The client runs the command itself and should apply its own permission policy to the full `command`, `args` and `env`; "A permission request from the Agent does not replace the Client's own checks" ([ACP Terminals](https://agentclientprotocol.com/protocol/terminals), Security section).
- A **Task profile** is a versionable data record that describes how to start a session for a kind of task: the agent, an MCP subset, a system prompt addition, config option values, knowledge sources, a verifier and a definition of done. It is planned for V1. This ADR adds two of its parts (tool toggles and knowledge sources); the rest of the record is out of scope here.

## Decision

### Principle

In V1, AgentDock's own code changes only the **current session**, and only through channels the ACP protocol provides. It does not edit an external agent's own configuration files, does not inject settings through side channels, and does not intercept tools or models behind the agent's back. This is a design rule for what AgentDock does; it does not control what the agent does. What can be enforced and tested is listed in [Guarantees and limits](#guarantees-and-limits).

### Task profile storage and trust

- Task profiles are stored in AgentDock's local settings (app data), not in a repository.
- A profile found in a repository is not applied automatically. As with other repo-sourced settings ([ADR-0005](0005-model-tiers.md) §1: repo sources are suggestions until the user confirms them in the UI), it goes through the P3-9 workspace trust gate and an explicit user confirmation before it is imported. P3-9's built-in rules do not detect Task profile files yet; V1 adds a trust rule for them.
- A stdio MCP entry's `command` and `args` run a program on the user's machine (started by the agent). The trust gate and the confirmation treat them as program-executing settings, not as display data.

### Layer 1: settings ACP lets the client control (V1, Task profile quick toggles)

Each toggle is shown as available or unavailable from the agent's `initialize` and session responses, using the gates in this table (G2). When a gate is not met, the UI shows the toggle as unavailable and AgentDock does not send the setting another way. A met gate is not proof that the agent applies the setting (B4, L5).

| Toggle | ACP channel | Gate and rules |
| --- | --- | --- |
| MCP subset | `mcpServers` on `session/new`, `session/load` and `session/resume` | stdio needs no capability (ACP requires every agent to support it). http needs `mcpCapabilities.http`. sse is deprecated by the MCP spec and is never sent. The default is not "all on" (token cost above). The agent's own user-level MCP servers may still load, and AgentDock cannot remove them; whether client-supplied servers are added to or replace the agent's own configuration is not specified by ACP and must be measured per agent (L4). The servers run under the agent, not under AgentDock (L3). |
| System prompt addition | `systemPrompt: { mode, content }` on `session/new`, `session/load` and `session/resume` | Needs `sessionCapabilities.systemPrompt`. V1 sends `append` only; `override` is never sent (see [Alternatives](#alternatives-considered)). On load and resume, AgentDock sends the same `systemPrompt` again (ACP: SHOULD). |
| Mode, model, thinking level | `session/set_config_option` (categories `mode`, `model`, `model_config`, `speed`, `thought_level`); fallback `session/set_mode` | Only option ids present in the `configOptions` the agent returned, and for select options only values the agent listed; boolean options only when AgentDock advertises `clientCapabilities.session.configOptions.boolean`. Only values the user set count (G6): a value set in the Task profile or in the adapter settings (P3-10 `AdapterConfig.permission_mode`), or resolved from a tier the user selected, including an [ADR-0005](0005-model-tiers.md) downgrade, which is recorded in the settings event and shown in the UI. Agent defaults, including the default effort, are left alone. **Change from P3-10:** config options are the primary path, including for the permission mode; `session/set_mode` is a compatibility fallback, limited to mode ids in `availableModes`, for agents that expose modes without config options (ACP says session modes will be removed in a future protocol version); and the settings event is written before either call (G7), whereas P3-10 §5 sends `set_mode` first. V1 lifts P3-10's alpha limit on `model`, `thought_level`, `model_config` and `speed`, and keeps P3-10's `ForbiddenMode` rule: AgentDock does not itself select the bypass mode ids it lists. **In strict mode** AgentDock sends no permission mode at all (no `set_mode`, no config option of category `mode`, and the adapter `permission_mode` is not applied); the UI says why. |
| Extra folders | `additionalDirectories` on `session/new`, `session/load` and `session/resume` | Needs `sessionCapabilities.additionalDirectories`. Entries come only from the user-approved roots (G3). ACP only widens the agent's set of file roots; it has no read-only semantics. On load and resume, AgentDock sends the full intended list again (ACP: MUST; an omitted or empty list does not restore earlier roots). |
| Slash commands | `available_commands_update` in `session/update` | Display only. ACP does not define a way to disable a command, so there is no toggle. |

`session/load` is sent only when the agent advertises `loadSession`, and `session/resume` only with `sessionCapabilities.resume` (G2).

**Restore.** Restoring a session resends `mcpServers`, `systemPrompt` and `additionalDirectories` from the Task profile **version recorded when the session was created**. This is a design choice so the restored session matches how it started; ACP does not require the same list on restore. Before sending, AgentDock checks again: each `additionalDirectories` entry (G3), each MCP server entry (its command path and trust status) and each secret reference (resolution and length, G8). An entry that fails is not sent, and the settings event and the UI list every removed entry with its reason. A knowledge root removed this way keeps its read-only status for the rest of the session, and strict mode stays on (see below). Whether the restore then continues or stops for the user is left to the V1 task packet.

### Knowledge sources (V1, part of the Task profile)

- The unit is a **knowledge root**: a folder (an Obsidian vault, `graphify-out/`) that the user attaches, that passes the P4-1 workspace path scope and, when the agent advertises it, is passed as an `additionalDirectories` entry. AgentDock treats it as a **read-only root**.
- V1 prerequisite: P4-1 has no per-root access mode today (`WorkspaceScope::new(roots)` takes roots only, `ScopedPath` carries one `root_index`, and access is decided per call through `PathIntent`). P4-1 also returns `Ask` for 8.3 short names and for a chain of more than one missing parent before it compares roots. The V1 extension must:
  - give each root an access mode, and when a path lies in several roots (for example `graphify-out/` inside the repo root), apply the most restrictive mode of all of them, not the mode of `root_index`;
  - decide "inside a read-only root" before returning `Ask`, and treat a path whose relation to a read-only root cannot be decided (8.3 short name, chain of missing parents, an existing file with more than one hard link) as inside it.

  This gets its own task packet.

#### Strict mode

**When it applies.** Strict mode is decided when the session is created and is fixed until the session ends: if any read-only root is attached at creation, the session is in strict mode. Roots cannot be added or removed during the session, and strict mode cannot be turned off; changing either needs a new session. If a restore removes a knowledge root (G3), that root's recorded path is still treated as read-only and strict mode stays on.

**What it does.** It does not depend on the P4-2 parser, on policy rules or on what the agent reports, except for one read exception that is listed as best effort:

1. **AgentDock's own file I/O** (including writes it performs for the agent through ACP `fs/write_text_file`, P4-6) is refused when the target is inside any read-only root, using the P4-1 rules above: most restrictive root wins, the read-only decision comes before `Ask`, and an undecidable path is refused (G1). `fs/write_text_file` outside read-only roots follows the normal P4-6 rules.
2. **Every `session/request_permission` and every `terminal/create`** the agent sends, apart from items 3 and 4 below, needs the user, once at a time (G4), whatever P4-2 classifies it as (including `ReadOnly`, `switch_mode` and `think`) and whatever operation kind it maps to (including `git push` or `curl -X POST`). In a strict-mode session:
   - user policy Allow rules do not apply;
   - a host-policy `decide` result of Allow becomes `AskUser`;
   - P4-5 question detection is off, so every request is handled as a permission;
   - `allow_always` is hidden (see "Options shown to the user");
   - built-in Deny rules still apply (they only make it stricter);
   - the only way to reach `approved` is the user's choice on the card; every other resolver (policy, recovery, orchestrator, timeout) can only deny, expire or cancel.
3. **The one exception.** A permission request with no command source (no command in `rawInput`), `kind` `read` or `search`, at least one location, and every location inside the scope according to P4-1 (read-only roots count as in scope for reading) is allowed without asking, so the knowledge sources stay usable. The agent can report a false `kind`, so this exception is best effort (B3).
4. **Locations in a read-only root.** A permission request whose `kind` is not `read` or `search` and whose reported `locations` include a read-only root (every location of an `edit`, `move` or `delete` counts) is rejected before the user is asked (G5). These rejections count toward the P4-5b denial limit, so three in a row pause the task; that is expected.
5. **No blind approval.** If any part of a `terminal/create` (`command`, `args`, `env`) or of a permission request's `rawInput` is masked on the card, the backend refuses an approval until the user has clicked "Reveal" and seen the full values locally; the approve button is disabled until then. Revealed values are only displayed; they are not written to the store or to logs. Environment variables that change how programs behave (`PATH`, `*_OPTIONS`, `GIT_*`, `LD_*`, `DYLD_*`, `BASH_ENV`, `ENV`, `*EDITOR`, `PAGER`, `NODE_OPTIONS` and similar) are highlighted (G4).
6. **Permission mode.** AgentDock sends no non-default permission mode (Layer 1 table). Whether each adapter's default mode actually sends permission requests for writes is not verified (Unverified item 4).

The session page shows a fixed note while strict mode is on: "Knowledge-source protection only covers requests AgentDock can see. Operations the agent reports as read or search, processes that were already running, git and check commands AgentDock starts, and an agent configured by its own settings to approve automatically are not covered."

**Known cost:** in a strict-mode session, every permission request and every `terminal/create` from the agent, apart from the read/search exception, needs a click, including test runs the agent starts. Check commands configured in the Task profile still run without asking (L8).

Other rules in a strict-mode session:

- **Options shown to the user.** The approval event keeps the full option list the agent sent and also records the selectable subset. The UI states which option was hidden (for example "Always allow is hidden in strict mode"); the filtering is never invisible. The backend rejects a hidden option id with `OptionNotOffered`, and the P4-3 §5 step 4 and P4-5 `resolve_by_user(Approve)` fallbacks, which use `allow_always` when it is the only allow option, deny instead.
- **Check commands** (P6-1) are not covered by strict mode (L8). The user configures them in the Task profile; the agent does not send them. The UI marks them as not covered.
- **Knowledge MCP servers** (for example an Obsidian MCP server or `graphify-mcp`) are chosen by the user and run by the agent, and they may expose write tools (L3). Their calls are covered by strict mode only when the agent sends them as a permission request.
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
| Not planned | Account-level connectors on claude.ai. |

**Future candidate (needs an owner decision, not planned):** a page that edits **workspace-level** agent files, with a diff before each write and explicit user confirmation, never touching global or user-level settings and never rewriting the original text for localization ([Language Policy](../architecture/language-policy.md)). It would be an exception to the Principle above, so it needs its own decision.

### Observability and security

- Session creation, each `session/load` / `session/resume`, and each `session/set_config_option` or `session/set_mode` write a settings event with what AgentDock is about to send: MCP server names, command paths, `args` and http `url`, the system prompt's hash and length, config option or mode values (with the requested and effective tier when a tier was used), knowledge roots, and on restore the removed entries with their reasons. The event is committed before the request is sent (G7).
- Redaction applies to what AgentDock stores, displays and exports. It does not apply to file content AgentDock returns to the agent for an ACP `fs/read_text_file` request (L2).
  - In the settings event, `env` values and http `headers` values are replaced and only their names are kept; values resolved from a Task profile's secret references are masked where they appear verbatim (G8). P2-7's `known_secret` rule ignores values shorter than 8 characters, so each time AgentDock resolves a reference (for new, load and resume) it rejects a value shorter than 8 characters with an explicit error. The Task profile itself stores only the references.
  - V1 also adds those resolved values to the session's `known_secrets` (P3-5), so other stored agent output is masked by the same rule. That output masking is best effort (B1).
  - Everything else is best effort with the P2-7 pattern rules: tokens in unusual formats inside `args`, query strings in an http MCP `url`, and secrets the user typed directly into a field (B1).
- Local events keep paths as they are. Exports, handoffs and summaries given to an LLM normalize the user's home directory to `%USERPROFILE%` or `~` (B2).
- MCP stdio servers are started by the agent; AgentDock only passes the configuration. The ACP schema describes the stdio `command` as the absolute path to the server executable, so AgentDock sends absolute paths.
- The checks AgentDock enforces live in the Rust backend ([ADR-0004](0004-rust-primary-backend.md)), not only in the frontend or in a prompt. The ADR-0003 v1 contract does not yet have these event types (`config_option_update` and `available_commands_update` are outside v1, [`acp-capabilities.md`](../contracts/acp-capabilities.md) line 95); adding them is a separate, additive contract change.

## Guarantees and limits

This is the single list of what this design promises. Other sections cite these IDs.

A **G** item is enforced entirely inside AgentDock's own code path. It must not depend on whether a field the agent reports is true, nor on a binding ACP does not provide, and it must name its mechanism and the V1 test that would fail if it were bypassed. The test names are requirements for V1 task packets; none exists yet. Everything else is a **B** (best effort) or **L** (cannot guarantee) item.

**Guaranteed**

| ID | Guarantee | Enforced by | V1 test that proves it |
| --- | --- | --- | --- |
| G1 | Files AgentDock writes with its own file I/O, including writes it performs for `fs/write_text_file`, are refused when, at the final check before the write, the target is inside a read-only root or its relation to one cannot be decided. | P4-1 V1 extension: per-root access mode, most restrictive mode among all containing roots (not `root_index`), read-only decision before `Ask`, undecidable → `Deny` for `Write` and `Delete`. P4-6's re-check before rename uses the same rule. | `own_write_into_readonly_root_refused`: refused for a target inside the root, inside a nested read-only root under a writable root (`repo/graphify-out/x`), under a chain of missing parents in the root (`<vault>\new1\new2\note.md`), named with an 8.3 short name, through a junction or symlink, and for an existing file with more than one hard link; nothing is written in any case. |
| G2 | A setting or method is sent only when its gate is met: http MCP needs `mcpCapabilities.http`; stdio MCP needs none; sse and `systemPrompt` `override` are never sent; `systemPrompt` and `additionalDirectories` need their `sessionCapabilities` entry; a config option must be in the returned `configOptions`, a select value must be one the agent listed, and a boolean option needs `clientCapabilities.session.configOptions.boolean`; `session/set_mode` must use an id in `availableModes`; `session/load` needs `loadSession` and `session/resume` needs `sessionCapabilities.resume`. | Session request builder in the ACP facade (P3-4, V1 extension), checked against the recorded capabilities and session response. | `gated_fields_absent_without_capability`: mock agent scenarios with and without each capability; each field and method appears only when its gate is met; a profile asking for sse, `override`, an unlisted select value or a boolean without the capability produces no such request; no `session/load` or `session/resume` is sent without its capability. |
| G3 | Every `additionalDirectories` entry AgentDock sends comes from the user-approved roots list, and its canonical path still matches the canonical path recorded when the user approved it. | At approval, the canonical path is stored; right before each send (new, load, resume) the builder canonicalizes again, compares, and runs `WorkspaceScope::check(…, PathIntent::Read)`; a mismatch or failure means the entry is not sent and is listed as removed. | `additional_directories_recheck`: a root removed from the approved list before resume is not sent; a path not in the list is never sent; a root directory replaced by a junction to another folder after approval is not sent (Windows-only). |
| G4 | In a strict-mode session, every `session/request_permission` (whatever its P4-2 class or operation kind, except the read/search exception of strict mode item 3) and every `terminal/create` waits for the user each time. The only path to `approved` is the user's choice of `allow_once` on the card; user Allow rules, host-policy Allow, `allow_always`, question detection and every other resolver cannot approve. The approve button stays disabled while any value is masked and not revealed. Strict mode is fixed at session creation and survives a restore that removes a root. | ACP Terminals: "A permission request from the Agent does not replace the Client's own checks". P4-3 V1 extension: in strict mode, user Allow rules are skipped and a host-policy Allow becomes `AskUser`; only a user action can resolve `approved`. P4-5 V1 change: question detection off; selectable subset without `allow_always`; `resolve_option_by_user` returns `OptionNotOffered` for a hidden option; the `allow_always`-only fallbacks of P4-3 §5 step 4 and `resolve_by_user(Approve)` deny. A V1 `terminal/*` service routes every `terminal/create` through the same approval. The backend keeps, in memory only, whether the masked values of each pending approval were revealed, and rejects an approve before that; the card disables the button to match. The strict-mode flag is stored with the session at creation and is not changed by restore. | `strict_mode_requires_user_once`: with a vault attached, each of these stays pending, is never approved automatically and offers no `allow_always`: `curl -X POST -o $VAULT/x` with an `external_write` Allow rule; `git push` with a `created_by_user` rule; `git diff --output=$VAULT/x` (class `ReadOnly`); `find -fprint`; a `switch_mode` request; a `terminal/create` sent with no permission request before it; a question-shaped request; a card with a masked `env` value, whose approve call fails until the value is revealed; and a session resumed after its vault root was removed by G3. Every `approved` resolution in these sessions has actor `user`. |
| G5 | In a strict-mode session, a permission request whose `kind` is not `read` or `search` and whose `locations` as received include a path in a read-only root (every location of an `edit`, `move` or `delete` counts) is rejected before the user is asked, with a `reject_*` option or, when the agent offered none, the ACP `cancelled` outcome; an event records the reason, and the rejection counts toward the P4-5b denial limit. | P4-3 V1 extension: a read-only-root check placed with the built-in path denies, using the P4-1 extension. | `permission_locations_in_readonly_root_rejected`: an edit, a move (source in the vault) and a delete with a location in the vault are rejected without a user prompt; a `read` with a location in the vault is not rejected by this rule; with no `reject_*` option the answer is `cancelled`; three such rejections in a row trigger the P4-5b limit. |
| G6 | `session/set_config_option` and `session/set_mode` are called only for values the user set: in the Task profile, in the adapter settings (`AdapterConfig.permission_mode`), or resolved from a tier the user selected, including an ADR-0005 downgrade. Agent defaults are left as they are. In a strict-mode session no permission mode is sent at all. | Task profile resolver and the launch path: a call is emitted only for a field the user set or a tier the user selected; a downgrade is written to the settings event and shown in the UI. | `no_config_calls_without_user_choice`: with nothing set, zero `set_config_option` and `set_mode` calls; with only the adapter `permission_mode` set, exactly that call; with a tier that is unavailable and downgraded, the call uses the downgraded value and the event and UI show requested and effective tier; in a strict-mode session with a profile mode and an adapter `permission_mode` set, no `set_mode` and no `mode`-category config option is sent and the UI shows why. |
| G7 | The settings event is committed before AgentDock sends `session/new`, `session/load`, `session/resume`, `session/set_config_option` or `session/set_mode`. If the write fails, the request is not sent; a session does not start, and a mid-session setting is not changed. This changes P3-10 §5, which sends `set_mode` before writing its event. | Persist-first ordering, the same rule P4-3 uses for approvals and P4-6 uses for fs answers. | `settings_event_persisted_before_send`: for each of the five methods, with the store write blocked, the mock agent receives no such request; for `session/new` the start-failure message shown to the user comes from in-memory state (the store cannot be read). |
| G8 | In the settings event, `env` and http `headers` values are replaced by their names, and values resolved from secret references are masked where they appear verbatim. A resolved value shorter than 8 characters is rejected each time it is resolved. | Settings event builder (copies names only for `env` / `headers`); the P2-7 `known_secret` rule (values of 8 or more characters); a length check at every resolution (new, load, resume). | `settings_event_redaction`: the stored event's `env` and `headers` fields contain names only; an 8-character referenced value inside `args` is masked in the event; a 7-character referenced value fails with an explicit error on new and again on resume after the secret store changed. |

**Best effort (can miss cases)**

| ID | Limit |
| --- | --- |
| B1 | Pattern-based redaction (P2-7) of secrets in MCP `args`, http MCP `url` query strings, values on approval cards (which in strict mode must be revealed before approval, G4), secrets typed directly by the user, and agent output that AgentDock stores (including masking resolved secrets through the session's `known_secrets`). Unusual formats or transformed values can slip through. |
| B2 | Home-directory normalization in exports, handoffs and LLM summaries. Other identifying path parts are not rewritten. |
| B3 | Strict mode's read exception relies on the `kind` the agent reports (`read`, `search`) and on the absence of a command in `rawInput`; a write reported that way is allowed without asking. G5 relies on the reported `locations`; when they are wrong, G4 still asks the user. |
| B4 | The available/unavailable display reflects what the agent advertises, which AgentDock cannot check. |
| B5 | The V1 "in effect" view and the alpha P3-9 scan use detection rules that can fall behind agent versions. |
| B6 | Recognising non-asking permission modes, for the UI note, uses only mode ids AgentDock knows; an unknown bypass mode, or one the agent switches to by itself, can go unlabelled. |

**Cannot guarantee**

| ID | Limit |
| --- | --- |
| L1 | Writes the agent makes without a permission request or a `terminal/create` cannot be blocked: its built-in tools, its shell, its hooks, a bypass or auto mode the agent is configured with in its own settings (strict mode cannot take effect then), background processes started earlier (approved before and still running), paths the user earlier allowed with `allow_always` in the agent's own rules, and hard links the agent creates or uses. A knowledge root can still change. |
| L2 | Content the agent reads is not redacted by AgentDock: files it reads directly, results from MCP servers, and file content AgentDock returns for an ACP `fs/read_text_file` request. That content goes to the agent's model provider. |
| L3 | MCP servers, including knowledge MCP servers, are chosen by the user and run by the agent. Their tools, including write tools, are covered by strict mode only when the agent sends a permission request for them that does not fall under the read/search exception (B3). |
| L4 | AgentDock cannot stop user-level MCP servers or agent-owned files from loading, and until the spike it does not know whether `mcpServers` adds to or replaces the agent's configuration. |
| L5 | AgentDock cannot confirm that an agent applied an accepted setting beyond what the agent reports. |
| L6 | Secret values AgentDock passes to the agent in `env` or `headers` are held in plaintext by the agent and the MCP server process once sent. |
| L7 | A user approval is not a block; an approved permission request or `terminal/create` can write into a knowledge root, including through `env` values the user revealed and approved. |
| L8 | Check commands AgentDock runs (P6-1) are not covered by strict mode, because the user configures them in the Task profile and the agent does not send them; the UI marks them as not covered. Other child processes AgentDock starts (for example git for worktrees) write wherever the process can reach; only the paths AgentDock passes to them go through the scope check. |
| L9 | G1 holds at the final check before the write. A directory swapped for a junction or symlink between that check and the write is not prevented (P4-1 known gap: no handle-level protection). |

## Unverified (V1 spike before implementation)

Not checked yet for the Claude Code, Codex, Gemini CLI and Grok ACP adapters:

1. Which capabilities each adapter actually advertises: `loadSession`, `sessionCapabilities.resume`, `sessionCapabilities.systemPrompt` (and `mode.override`), `sessionCapabilities.additionalDirectories`, `mcpCapabilities.http`, and which config options it returns.
2. How each adapter combines client-supplied `mcpServers` with its own MCP configuration (added or replaced).
3. Which `kind` and `locations` each adapter reports for edits, writes and commands (B3 depends on it), whether it sends `switch_mode` permission requests, which option kinds it offers, which of its mode ids approve some operations automatically, and whether it uses `terminal/create` when AgentDock advertises the terminal capability.
4. Whether each adapter's default permission mode sends a permission request for every write; strict mode relies on it because it sends no permission mode of its own.

These are measured one adapter at a time after P3-7, once real agents can be started in the app, and the results go to the compatibility records ([`acp-capabilities.md`](../contracts/acp-capabilities.md) or the #6/#42 matrix). This spike, together with the P4-1 extension above, is a precondition for starting V1 work on the toggles. Until the spike is done, every per-agent statement about these toggles is an assumption.

## Alternatives considered

1. **Offer system prompt `override`.** Rejected for V1. It replaces the agent's built-in instructions, including its safety instructions, and the ACP docs state that `override` does not change tool availability, MCP servers or permissions. A user could read "override" as a stronger safety control than it is.
2. **Edit the agent's own configuration files (MCP config, skills, memory files) to switch tools.** Rejected for V1. It changes state the external runtime owns, persists beyond the session, and is invisible in the agent's own UI. A narrow, confirmed, workspace-only version is listed as a future candidate that needs an owner decision (Layer 2).
3. **Emulate unsupported toggles another way** (for example, put a system prompt addition into the first user message when `systemPrompt` is not advertised, or filter MCP tools by intercepting calls). Rejected: it is hidden interception and misreports what the agent received.
4. **Load all MCP servers by default.** Rejected because of the measured token cost.
5. **Build an AgentDock indexer, embeddings or repo map for knowledge sources.** Rejected, consistent with H37; graphify and Obsidian MCP stay external tools the user chooses.
6. **Trigger graphify builds from AgentDock.** Rejected for V1: building can send document content to an LLM provider, so it stays the user's own action.
7. **Call knowledge roots "read-only" without qualification.** Rejected: ACP has no read-only root, and AgentDock sees only the writes that reach it (L1).
8. **Decide per request whether the write targets are complete, and ask the user only when they are not.** Rejected after several review rounds: the decision rests on the P4-2 parser, agent-reported fields and the P4-5 question path, and each round found a way around it.
9. **Strict mode with exemptions** (normal handling for P4-2 `ReadOnly`, host-policy Allow for operation kinds, agent-chosen permission modes, approval of masked values). Rejected: each exemption was a way around it. Only the read/search exception remains, listed as B3.
10. **Deny every request in strict mode** instead of asking. Rejected for V1: the agent could not work at all. It may come back as an opt-in per knowledge root.
11. **Put check commands (P6-1) under strict mode too.** Rejected for V1 to keep it simple: the user configures checks in the Task profile, and the agent does not send them (L8).

## Consequences

- Toggles behave differently per agent, and some will show "unavailable". That is honest degradation, not a bug.
- AgentDock cannot guarantee a minimal tool set (L4). The V1 read-only "in effect" view makes what it detected visible.
- A strict-mode session asks the user for almost every request, and its denials count toward the P4-5b limit; the folder can still change (B3, L1, L7, L8, L9).
- Contract follow-up: [`checkpoint-and-replay.md`](../contracts/checkpoint-and-replay.md) line 96 lets a command-class client request such as `terminal/create` run once ACP permission and the scope check pass. Strict mode needs a new approval shape for client requests that carry no `toolCallId`; that is a separate, additive contract change.
- V1 task packets are needed, each containing the tests named in the G table:
  - P4-1 extension: per-root access mode, most restrictive containing root wins, read-only decision before `Ask`, undecidable paths (8.3 names, missing parent chains, multiply linked files) treated as inside.
  - P4-3 and P4-5 changes for strict mode (G4, G5): user Allow rules skipped, host-policy Allow turned into `AskUser`, only a user action resolves `approved`, question detection off, selectable option subset recorded next to the full list, `OptionNotOffered`, the `allow_always`-only fallbacks changed to deny, and the approval card's reveal step for masked values.
  - Session record: the strict-mode flag and the read-only root paths fixed at creation.
  - A `terminal/*` service that routes every `terminal/create` through the approval engine.
  - P3-10 changes: config options as the primary path, settings event before `set_mode`, no permission mode in strict mode.
  - Session request builder, Task profile resolver and settings event (G2, G3, G6, G7, G8), the P3-9 trust rule for Task profiles, and new event types.
- Nothing in this ADR changes code, contracts or task packets.

## Sources

Checked on 2026-12-03:

- ACP: [Session setup](https://agentclientprotocol.com/protocol/session-setup), [Session config options](https://agentclientprotocol.com/protocol/session-config-options), [Session modes](https://agentclientprotocol.com/protocol/session-modes), [Slash commands](https://agentclientprotocol.com/protocol/slash-commands), [Terminals](https://agentclientprotocol.com/protocol/terminals).
- MCP token cost: [Uber, Efficient software factory](https://www.uber.com/gb/en/blog/efficient-software-factory/).
- graphify: <https://github.com/Graphify-Labs/graphify> and the PyPI package `graphifyy`.
