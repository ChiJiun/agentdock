# ADR-0009: Show subscription quota only as the agent itself reports it over ACP

Date: 2026-12-18
Status: Accepted by the owner on 2026-12-18 ("全部照建議", Owner decision 2026-12-18; answers OQ-4, OQ-5, OQ-6); takes effect when the PR that adds it is merged. Nothing here is implemented: the work is P3-14b (B2 to B4) of [P3-14](../tasks/P3-14-provider-usage-quota.md), planned for V1. P3-14a (B0 capability check, B1 context and cost display) does not need this ADR.
Related: [ADR-0003](0003-task-session-event-contracts.md) (§7), [P3-14](../tasks/P3-14-provider-usage-quota.md), [P2-2](../tasks/P2-2-core-payloads.md) (quota-name deny-list), [`acp-capabilities.md`](../contracts/acp-capabilities.md), `docs/ux/states-and-indicators.md` §8

> This ADR records a decision and the rules it adds. It changes no code, schema or contract file; those changes are in P3-14 B2 to B4.

## Context

- On 2026-12-18 the owner asked to see the quota of every provider (Claude, Codex, Gemini, Grok and others), verbatim in P2-11 §0 and P3-14 §1.
- Today the contract has **no field for remaining subscription quota**; the validator and the runtime reject any key that matches the deny-list (`remaining`, `_left`, `balance`, `allowance`, `percent`, `pct`, `quota`), and the UI says subscription quota is unknown (ADR-0003 §7, rejected alternative 8, CONVENTIONS §6 item 7, PRD lines 30, 80, 110). The reason was "no fake quota": AgentDock must not compute or guess a number the provider did not give.
- Since then the ACP project has an unstable quota surface (`quota/status`, `quota/status_update`, error `-32003` with `resetsAt`), and, per the owner's research notes, claude-agent-acp (>= v0.117.0) and codex-acp (>= v2.14.0) implement it; no real account has been used to observe it. The other agents (Antigravity, Grok Build, opencode, Gemini CLI) do not report quota over ACP.

## Decision

### 1. What may be shown

AgentDock may store and show subscription quota **exactly as the agent reports it over ACP**, per pool and meter: `usedPercent`, `window`, `resetsAt`, `status`, plus the time it was observed and the session it came from. Every value is optional; a missing value is shown as Unknown, never as 0. A value older than 15 minutes shows "Last reported at HH:MM" and is greyed.

Owner decision 2026-12-18, OQ-4 = A: **only the used percentage is shown**. `remaining = 100 - used` is a derived claim the provider did not make; no field or label named `remaining`, `balance`, `allowance` or `_left` exists anywhere, including inside the quota payload. Credits are shown as credits: the closed schema has no currency field (test `quota_payload_with_currency_field_rejected`, P3-14 B2). No prediction of exhaustion.

### 2. Where the value comes from

Only the ACP quota methods of an agent that declares the capability. Whether the agent declares it is detected and recorded as one boolean on `session.capabilities_detected.features` (`provider_quota_status`); without it the UI says "Not reported by this agent". AgentDock does not read credential files, OAuth tokens, browser cookies or keychains, and does not call non-public endpoints (for example `api.anthropic.com/api/oauth/usage` or `chatgpt.com/backend-api/wham/usage`). `usage_update.cost` (an amount or credits, possibly the agent's own estimate) and `_meta.quota` (token counts) are not quota and are not mapped to it (tests `usage_update_cost_not_mapped_to_quota`, P3-14 B2). Limits still appear as interruptions: `-32003` becomes `interrupted{quota_exhausted}` with a `retry_hint{source: provider_reported, not_before: resetsAt}` (or unknown without `resetsAt`).

### 3. Contract and deny-list change, scoped

A new event `quota.reported` (actor adapter) carries a `ProviderQuotaObservation` with `source` fixed to `provider_reported`. The deny-list is changed in **both** the validator (`validate_fixtures.py` `FORBIDDEN_NAME`) and the runtime (`payload/common.rs`, `payload/mod.rs`) with the same scoped rule: `remaining`, `_left`, `left_`, `balance` and `allowance` stay forbidden everywhere; `quota`, `percent` and `pct` are allowed only as the exact key `used_percent` and the closed schema's own field names inside the payload of `quota.reported` (a closed schema with `additionalProperties: false` and a fixed struct with `deny_unknown_fields`; names such as `available_percent`, `free_pct` or `unused_percent` stay rejected), as the single key `features.provider_quota_status` of `session.capabilities_detected`, and `on_quota_reset` as today.

### 4. Coverage and Claude (OQ-5, OQ-6)

- **V1 coverage is limited and stated in the UI:** only agents that report over ACP show quota (today possibly claude-agent-acp and codex-acp); Antigravity, Grok Build, opencode and Gemini CLI show "Not reported by this agent" (OQ-6 = A). Provider-specific readers (Codex App Server `account/rateLimits/read`, `agy usage --json`, OpenCode Go `/v1/usage`, xAI billing) are not built before V2, and none may read credentials.
- **Claude's quota is hidden in the UI until the terms are clarified** (Owner decision 2026-12-18, OQ-5). Anthropic's Agent SDK documentation says third parties may not offer claude.ai login or rate limits without prior approval. AgentDock only displays what the user's own claude-agent-acp sends and offers no login, but the owner chose to hide it until the reading is settled. The hide is applied in the Rust view model (the IPC returns only a "hidden" marker for that adapter, never the value): the contract and transport still record Claude's events, and lifting the gate is a later owner decision. **The "hide in the view model while still recording and requesting `quota/status`" shape is a coordinator design, not a wording the owner approved**: the owner's OQ-5 answer was "hide Claude's quota until the terms are clarified".
- ACP quota is unstable (spec opened 2026-12-07). This ADR is written against the ACP schema crate `1.22.0` currently locked and the RFD as read on 2026-12-18; the parser must ignore unknown fields and accept a missing pool list.

**Status of the points in this ADR:** the owner decided OQ-4 (used percent only), OQ-5 (hide Claude), OQ-6 (V1 shows "not reported") and approved the reversal of ADR-0003 §7 for what the agent reports; the closed-schema allow-list, the 15-minute staleness rule, the hide-in-view-model mechanism and the choice between a crate upgrade and raw JSON-RPC are coordinator decisions.

## What this ADR supersedes (annotations, nothing is deleted)

- ADR-0003 §7: "There is **no field for remaining subscription quota** anywhere in the contract" now reads "no field for **remaining** quota; a provider-reported used percentage is planned in `quota.reported` (P3-14b, V1; not implemented in alpha)".
- ADR-0003 rejected alternative 8 ("Model quota as remaining % with a disclaimer"): still rejected for `remaining`; superseded for the used percentage that the agent itself reports.
- CONVENTIONS §6 item 7 "no subscription quota display" becomes "no quota value that the provider did not report".
- PRD lines 30, 80 and 110: "unknown unless the provider exposes it" is now "shown when the agent reports it over ACP; otherwise unknown".
- P2-2's deny-list: scoped as in §3, not removed.

## Guarantees and limits

| Claim the UI may make | Mechanism | What it does not cover |
| --- | --- | --- |
| A quota number was reported by this agent over ACP at this time | `quota.reported` with `source: provider_reported`, `observed_at`, session id; P3-14 §6 schema test (other `source` values rejected) | Whether the agent's own number is correct. In skip mode a command AgentDock cannot recognize can rewrite the event database, so this record can be forged (ADR-0007 §4, P4-8 O12). |
| Unknown is never shown as 0 | optional meter values; `not_reported_never_renders_zero` and the P3-14 §6 UI absence test | A stale value shows its time, greyed, not Unknown. In skip mode a command AgentDock cannot recognize can rewrite the event database, so this record can be forged (ADR-0007 §4, P4-8 O12). |
| No remaining or money value is derived | deny-list in validator and runtime; `quota_payload_with_currency_field_rejected`, mutation `remaining_percent` rejected, `usage_update_cost_not_mapped_to_quota` | The deny-list is a name check (ADR-0003 §7); it binds only events written through AgentDock. In skip mode a command AgentDock cannot recognize can rewrite the event database, so this record can be forged (ADR-0007 §4, P4-8 O12). |
| Agents that do not report show "Not reported by this agent" | capability flag `provider_quota_status`; `provider_quota_status_computed_before_strip`, `not_reported_never_renders_zero` | A quota the user can see elsewhere (the agent's own screen). In skip mode a command AgentDock cannot recognize can rewrite the event database, so this record can be forged (ADR-0007 §4, P4-8 O12). |
| AgentDock's own code reads no credential file and calls no non-public usage endpoint | static scan `no_credential_or_private_usage_endpoint_access` (P3-14 §6, B3), which fails when a planted marker string is in a non-test source | A name the scan list does not contain (the list is reviewed with each B3 / B4 PR); anything the agent does itself |

## Alternatives considered

1. **Keep "unknown" for every provider.** Rejected: the agents that already report it make a true number available.
2. **Also show `remaining = 100 - used` (OQ-4 B).** Rejected: a derived claim the provider did not make.
3. **Read each provider's own CLI or API outside ACP (OQ-6 B).** Not in V1: needs per-provider verification and risks credential handling; revisit when ACP quota leaves Draft.
4. **Call non-public usage endpoints with the user's token, as some third-party tools do.** Rejected: credential handling and terms risk.
5. **Show Claude's quota anyway, or ask Anthropic first (OQ-5 alternatives).** Not chosen: the owner chose to hide it until clarified.
6. **Map `usage_update.cost` to quota.** Rejected: `usage_update.cost` is an amount or credits, possibly the agent's own estimate, not a quota percentage of a plan (§2); it is shown as cost, not as quota.

## Consequences

- P3-14b (B2 contract and scoped deny-list, B3 ACP transport, B4 UI) is V1 work; P3-14a (B0 capability check, B1 context and cost display) ships in `v0.1.0-alpha.2` without this ADR.
- The ACP crate may be upgraded (`unstable_quota`, **needs audit**) or the two methods handled as raw JSON-RPC; decided by a spike.
- Release notes must say which agents report quota and that Claude's is hidden.

## Sources

- Owner requests and answers, 2026-12-18 (conversation record).
- [P3-14](../tasks/P3-14-provider-usage-quota.md) §1, §3 and §8 (external URLs from the owner's local research report, not in the repo); ADR-0003 §7 as cited above.
