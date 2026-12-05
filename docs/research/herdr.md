# Herdr research note

Status: research only, checked 2026-12-05. This note records Herdr as a
market-harness reference for AgentDock planning. It does not approve copying
Herdr source, adding a Herdr dependency, forking Herdr, or treating Herdr as an
AgentDock runtime. Any later adoption must follow the source migration PR
template in [sources.md](../sources.md) and needs its own decision record.

## Sources checked

- `herdrdev/herdr` at `e1f538ce656c5fe11f8f5f42ff526d696692273a`
  (2026-12-05), Apache-2.0. `Cargo.toml` describes the package as a terminal
  workspace manager for AI coding agents.
- `herdrdev/herdr-core` at `b34f718bc528605ebcca9d51015f116cba99694b`
  (2026-12-05), Apache-2.0 workspace license in `Cargo.toml`.
- `herdrdev/herdr-app` at `a5b0c75000d0c23e2afbc55d096daf085b7a4982`
  (2026-12-04), Apache-2.0 in its README.
- Herdr documentation for concepts, agents, integrations, session state,
  socket API, plugins, persistence/remote access, connecting machines, and
  adding Herdr support to an agent.

Not checked in this note: dependency closures, `cargo audit`, `cargo deny`,
Windows runtime behavior, or a live Herdr install. Those are required before
any dependency or integration decision.

## What Herdr does

Herdr is a terminal workspace manager and runtime layer for coding agents. A
background server owns workspaces, tabs, panes, terminal processes, scrollback,
and agent state; clients attach to that server locally or over SSH. Detaching
the client leaves pane processes running. A full server restart restores the
saved session shape, but it does not keep the old processes alive; native
agent conversation restore depends on the agent's own resume support and the
installed Herdr integration.

The core user workflow is attention management across many agents. Herdr
tracks panes that contain supported agents and rolls state up to tabs and
workspaces. Its agent states include `blocked`, `working`, `done`, `idle`, and
`unknown`. A blocked agent makes its workspace look blocked; a working agent
makes it active; a done agent stays visible until viewed. Users can jump to
the pane that needs a decision instead of polling every terminal.

Agent state comes from three sources: Herdr's own process/screen detection,
Herdr integrations, or agents that report their own state. For screen-detected
agents, Herdr reads the live bottom of the pane and applies detection-manifest
rules. Blocked detection is intentionally strict: Herdr marks `blocked` only
when the visible screen matches known approval, question, or permission UI.
If no rule matches for a known agent, Herdr may fall back to `idle`; its docs
warn that idle status is not authorization to approve an action.

Integrations mainly report native session identity so Herdr can resume the
same agent session after a server restart. Some integrations also report
lifecycle state directly. The Claude Code integration installs a hook that
reports Claude Code session identity to the local Herdr socket on session
start; Claude Code state still comes from Herdr's screen manifest detection.

Herdr also exposes a local CLI and socket API for automation. The API can
control workspaces, tabs, panes, agents, events, integrations, plugins, and
worktrees, including worktree list/create/open/remove operations. Agents can
self-report state and a resume command through environment variables such as
`HERDR_ENV`, `HERDR_PANE_ID`, `HERDR_BIN_PATH`, and `HERDR_SOCKET_PATH`.

Remote use is built around SSH. Herdr can attach to a remote server, keep
saved SSH machines in one client, and show local and remote workspaces in one
sidebar. Each machine keeps its own server, sessions, and processes. A lost
connection leaves cached workspace and agent state visible but dimmed; input
into cached panes stays disabled until a fresh connection arrives. Herdr does
not copy local plugins, configuration, executables, or secrets to SSH hosts,
and saved machine profiles do not store passwords or private keys.

Plugins are executable workflow packages declared by `herdr-plugin.toml`.
They can provide actions, event hooks, panes, startup hooks, and link
handlers. The plugin API is effectively the full Herdr CLI/socket surface.
Herdr validates manifests and manages plugin config/state directories, but it
does not sandbox plugin code; plugins run as the user and inherit the user's
environment.

## Relevance to AgentDock

Herdr is useful as a reference for the runtime and attention layer:

- session persistence semantics: detach/reattach, named sessions, saved
  session shape, and the distinction between process survival and native
  agent-session resume;
- attention rollups: pane state to tab/workspace state, blocked-first
  navigation, done-until-viewed visibility, and notifications;
- remote machine handling: per-machine servers, cached-but-dimmed state on
  disconnect, reconnect behavior, and explicit setup before installing or
  replacing a remote server;
- automation surfaces: CLI/socket control for panes, agents, events, and
  worktrees;
- integration design: session identity reporting, resume commands, sequence
  numbers for state reports, and release-on-exit behavior.

Herdr does not replace AgentDock's planned authority layer. It does not define
AgentDock task contracts, policy classification, approval IDs, evidence-bound
checks, independent review, GitHub rules, or PR/CI completion. AgentDock
should keep ACP as the typed agent boundary and keep privileged operations in
the Rust host policy layer.

## Boundaries and risks

- Screen detection is heuristic. A mistaken `idle` can be dangerous if
  automation types into an approval dialog. AgentDock must not treat terminal
  screen state as approval authority.
- Resume is not replay safety. Restoring a pane or running an agent resume
  command must not duplicate side effects. AgentDock's operation IDs, event
  store, and no-auto-replay rule remain authoritative.
- The local socket is a same-user control surface. AgentDock needs its own
  capability and approval model before exposing equivalent control to agents,
  plugins, or remote clients.
- Herdr plugins are trusted code, not sandboxed extensions. That model
  conflicts with AgentDock's policy goals unless redesigned with explicit
  capabilities, provenance, and negative tests.
- Remote setup can install or replace Herdr on another machine after user
  confirmation. AgentDock's remote worker design should keep installation,
  identity, worktree scope, and credential forwarding explicit and auditable.

## Subscription and authentication model

Herdr does not log in to a Claude subscription and does not provide model
access. It hosts the user's Claude Code process in a terminal pane. Claude
Code owns its authentication, subscription, API billing, and session behavior.
The Herdr Claude integration only reports session identity for restore and
installs hook/settings entries; it does not capture Claude credentials or
convert a subscription into an API.

AgentDock should use the same boundary. Claude Code through
`claude-agent-acp` is an external ACP runtime launched as the user's installed
copy. If that runtime is authenticated with the user's Claude subscription,
AgentDock can launch and supervise it. If authentication is missing or
expired, login must happen through the runtime's official flow. AgentDock
must not fake subscription quota metrics, hide model/tool interception, or
store provider tokens outside the runtime's own credential handling.

## Evaluation spikes before any adoption

- S-H1: Compare Herdr-style screen state with ACP lifecycle events for Claude
  Code and Codex. Acceptance: no blocked approval is reported as safe to
  auto-continue; unknown states fail closed.
- S-H2: Restart and resume test. Acceptance: detach/reattach, server restart,
  and native resume do not duplicate file writes, shell commands, approvals,
  PR creation, or merge attempts.
- S-H3: Windows process and terminal test. Acceptance: ConPTY panes, `.cmd`
  agent launchers, CJK paths, cancellation, and AgentDock process kill leave
  no orphan agent descendants.
- S-H4: Socket/API authority test. Acceptance: a pane process cannot approve
  its own privileged action, widen workspace scope, or control another task
  without an AgentDock approval ID.
- S-H5: Remote disconnect test. Acceptance: cached remote state is visibly
  stale, input is disabled until reconnect, and reconnect does not retarget
  commands to the wrong machine or session.
- S-H6: Plugin trust review. Acceptance: either plugins remain out of scope,
  or a capability-scoped plugin model passes provenance, install-preview,
  update, and negative permission tests.

## Recommendation

Add Herdr to AgentDock's market-harness coverage as a research-only reference
for terminal runtime persistence, agent attention state, SSH machine
handling, and CLI/socket automation. Do not add Herdr as a dependency, fork,
or runtime authority in Alpha. Revisit only if AgentDock needs a terminal
persistence layer separate from ACP sessions and the spikes above prove that
policy, evidence, and no-replay invariants still hold.
