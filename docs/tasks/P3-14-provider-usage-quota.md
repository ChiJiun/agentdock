# P3-14: Provider usage and quota display — context and cost from `usage.reported`; subscription quota only as reported by the agent over ACP

> **繁中摘要**：擁有者 2026-12-18 要求「都能看到額度」。本包分兩段。**P3-14a（B0、B1，不需 ADR，排進 `v0.1.0-alpha.2`）**：B0 先用實際 adapter 跑 ACP `initialize`，確認今天的 `session.capabilities_detected` 不會因為 `agentCapabilities` 內有 `quota` 鍵而被 runtime 的 quota 黑名單拒收，`acp_map.rs` 無條件丟掉被禁的鍵（只刪資料、不新增 quota 值；spike 只記錄證據）；B1 把已經記錄的 `usage.reported`（context window `{used, size}` 與 `cost`）顯示成每個 session 的 context 計量與每個 adapter 的用量浮窗，每個數值都標來源（`provider_reported`／`locally_estimated`／`unknown`），Claude Code 的 cost 一律標「由 agent 估算」、不寫「帳單」。**P3-14b（B2–B4，ADR-0009，擁有者已核可）**：只經 ACP 處理 agent 自己回報的訂閱額度（`quota/status`、`quota/status_update`、錯誤 `-32003`），只存與顯示 `usedPercent`、`window`、`resetsAt`、`status` 加上 `observed_at` 與來源 session；**只顯示已用 %，不算 remaining（擁有者定案 OQ-4 = A）**；沒回報就顯示「此 agent 未回報」，不是 0；超過 15 分鐘標「最後回報時間」。runtime 與 `validate_fixtures.py` 的 quota 黑名單改成有範圍的例外（封閉 schema 加精確鍵名允許清單：只限 `quota.reported` 的 payload 與一個 capability 旗標），`remaining`／`balance`／`allowance` 到處都仍禁止。**Claude 的額度先隱藏，等 Anthropic 條款釐清（擁有者定案 OQ-5）**。V1 只有 claude-agent-acp（≥ v0.117.0）與 codex-acp（≥ v2.14.0）可能回報（未用真實帳號觀察）；Antigravity、Grok Build、opencode、Gemini CLI 顯示「此 agent 未回報」（擁有者定案 OQ-6 = A）。不讀 credential、cookie、keychain，不呼叫非公開端點。

Issues: #51, new issue to open: "Provider usage and quota display" | Gate (#51): none for alpha.2 (P3-14a); ADR-0009 amends ADR-0003 §7 and CONVENTIONS §6 item 7 (P3-14b) | Model tier: **P3-14a: S/R; P3-14b: B2, B3 St; B4 S/R**

Status: Accepted for implementation 2026-12-18 (docs only so far; nothing here is implemented). Split from the same draft as P2-11 and P8-8; the owner answered the open questions with "全部照建議" (Owner decision 2026-12-18) and approved ADR-0009. Line numbers refer to `origin/main` `ec321a4`. Re-run the CONVENTIONS §0 rule 6 searches before implementing.

| Sub-packet | Content | Release | Needs |
| --- | --- | --- | --- |
| P3-14a | B0 (unconditional strip of deny-listed capability keys; the spike records evidence) and B1 (context and cost display), no ADR | `v0.1.0-alpha.2` (Owner decision 2026-12-18, OQ-8) | P3-5b, P3-7 |
| P3-14b | B2 (ADR-0009 contract and deny-list scope), B3 (ACP quota transport), B4 (quota in the UI) | V1 | P3-14a, P3-4 |

## 1. Goal and non-goals

Requirement (owner, 2026-12-18, verbatim, zh-TW): 「所以哪些是可以直接同時使用claude codex gemini grok 等多provider，甚至在一個專案讓它們協作，還要都能看到額度，…」. Interpretation (3), confirmed by the owner (OQ-11): "can see the quota of all of them" means only agents that report quota over ACP in V1; the others show "Not reported by this agent". This is a limitation, not a bug.

### Owner decision 2026-12-18

| ID | Decision |
| --- | --- |
| OQ-4 | ADR-0009 approved (reverses ADR-0003 §7, rejected alternative 8 and CONVENTIONS §6 item 7 for what the agent itself reports). **A: show used % only**; `remaining = 100 - used` is a derived claim the provider did not make, so the runtime deny-list keeps `remaining` forbidden. |
| OQ-5 | **Hide Claude's quota until the terms are clarified.** Anthropic's Agent SDK documentation says third parties may not offer claude.ai login or rate limits without prior approval. AgentDock only displays what the user's own claude-agent-acp sends, but the owner chose to hide it for Claude until the reading is settled; other agents are unaffected. Owner's words: "hide Claude's quota first, wait for the terms to be clarified". How it is implemented is coordinator design (D19 below). |
| OQ-6 | **A**: agents that do not report quota over ACP (Antigravity, Grok, opencode, Gemini) show "Not reported by this agent" in V1; no provider-specific readers (`agy usage --json`, Codex App Server, OpenCode Go endpoint) before V2, and none of them may read credentials. Revisit when ACP quota leaves Draft. |
| OQ-8 | Schedule as drafted: P3-14a (B0, B1) in `v0.1.0-alpha.2`; P3-14b in V1. |
| OQ-11 | Interpretation (3) above confirmed. |

### Goals

- **B0 (no ADR, before B1): make sure today's capability event is accepted.** The runtime applies the quota-name deny-list to every key at every depth of every payload (`crates/agentdock-core/src/payload/common.rs` 387–414; `decode_body`, `payload/mod.rs` 207). `acp_map.rs` 216–259 stores `agentCapabilities` as received minus `_meta`. If an adapter declares `quota: {}` there, today's `session.capabilities_detected` is rejected. B0: run ACP `initialize` with the adapter versions the owner actually uses (at least claude-agent-acp and codex-acp at their current versions) and record whether the event is written. `acp_map.rs` drops deny-listed keys from `acp_agent_capabilities` before storing **unconditionally** (removes data, adds no quota value; no ADR needed), with a regression test using a mock agent (P3-3) that declares `quota: {}`; the spike only records evidence, and the test is red on main (`decode_body` rejects a `quota` key at any depth), so the strip is always needed. Evidence: adapter versions, the raw `agentCapabilities` keys (no values), the event row or the rejection.
- **B1 (no ADR, alpha.2): show what is already recorded.** `usage.reported` (`session_runtime.rs` 549; `UsageReportedPayload`, `payload/system.rs` 10) holds ACP `usage_update` values: context window `{used, size}` and `cost {amount, unit}`, each with `source` (`provider_reported` | `locally_estimated` | `unknown`). The frontend has no usage UI today. Add a per-session context meter and a per-adapter usage popover (`docs/ux/information-architecture.md` 16, 33; `docs/ux/README.md` 79) with a source tag on every value. `cost` is labelled with the adapter's own meaning: for Claude Code it is a local list-price estimate, not a bill, so the tag is "Estimated by the agent", never "Billed".
- **B2–B4 (ADR-0009, approved): provider-reported subscription quota through ACP only.** Handle the ACP unstable quota surface: `quota/status` request, `quota/status_update` notification, error `-32003` with `resetsAt`. Per the research notes, only claude-agent-acp (≥ v0.117.0) and codex-acp (≥ v2.14.0) implement it (not observed with a real account). Store and show exactly the reported fields per pool/meter: `usedPercent`, `window`, `resetsAt`, `status`, plus `observed_at` and the session it came from.
- **Coverage limit (stated in the UI and ADR-0009).** Antigravity, Grok Build, opencode and Gemini CLI do not report quota over ACP; they show "Not reported by this agent". "Quota for every provider" is not delivered in V1.
- **Capability, detected not configured.** Whether the adapter's `initialize` declares quota is recorded as one boolean on `session.capabilities_detected.features` (`provider_quota_status`; the only deny-list exception outside the quota payload). No capability → "Not reported by this agent", never 0 and never a guess.
- **Unknown is a value.** Before the first report, after the adapter restarts, when a meter field is missing, or when older than 15 minutes (D16), the UI shows "Unknown" or "Last reported at HH:MM", never a number that looks current.
- **Limits as interruptions (existing).** `-32003` → `interrupted{quota_exhausted}` with `retry_hint{source: provider_reported, not_before: resetsAt}` (ADR-0003 §7, line 78 already allows this).
- **Claude is hidden in the UI until the terms are clarified (OQ-5).** (Coordinator design, D19.) The gate sits in the Rust view model: for a hidden adapter the IPC returns only a "hidden for this adapter" marker and no value; events are still written. It is not a frontend-only switch.

### Non-goals

- Computing remaining quota (`100 - usedPercent`), predicting exhaustion, or converting credits to money (D16).
- Reading credential files, OAuth tokens, browser cookies, keychains; calling non-public endpoints (`api.anthropic.com/api/oauth/usage`, `chatgpt.com/backend-api/wham/usage`, `retrieveUserQuota`), as third-party tools such as Orca and CodexBar do.
- Provider-specific channels outside ACP: Codex App Server `account/rateLimits/read`, `agy usage --json`, Claude statusline `rate_limits`, OpenCode Go `/v1/usage`, xAI `x.ai/billing` (OQ-6; V2 at the earliest). Never call `account/rateLimitResetCredit/consume`.
- The unstable `token_usage` / `cumulativeUsage` (`unstable_token_usage`): later, after the RFD leaves Draft.

## 2. Prerequisites and parallel work

- P3-14a: P3-5b, P3-7. The owner's machine with the adapters installed is needed for B0 (the spike needs real adapters). B1 may proceed in parallel with B0.
- P3-14b: P3-14a, P3-4. B2 (contract) needs ADR-0009 (approved with this docs PR). B3 (ACP transport) needs B2. B4 (UI) needs B1 and B3.
- Independent of P2-11 (workflow profiles) and P8-8 (multi-project navigation); P8-8 C5 shows the quota row only after P3-14b.

## 3. Files

The files known on `ec321a4` are listed below; each PR re-runs the CONVENTIONS rule 6 searches on the current main before it starts and stops under rule 2 if a hit falls outside this list.

Crate deps used: agentdock-core: serde, serde_json; agentdock-store: agentdock-core; agentdock-acp: agent-client-protocol; agentdock-orchestrator: agentdock-core, agentdock-acp; src-tauri: agentdock-orchestrator, agentdock-core, serde, tauri

- B0 (modified): `crates/agentdock-orchestrator/src/acp_map.rs` (the strip of deny-listed keys from `acp_agent_capabilities` is **unconditional**, so that no adapter that ever adds such a key can make the capabilities event fail; the spike only records evidence), a capability test under `crates/agentdock-orchestrator/tests/`, a `crates/agentdock-mock-agent` scenario that declares `quota: {}`.
- B1: new `src/ipc/usage.ts`, `src/components/UsagePopover.tsx` (+ test), `src/components/ContextMeter.tsx` (+ test), `src-tauri/src/commands/usage.rs` (`usage_latest_by_session` for `ContextMeter` and `usage_latest_by_adapter` for `UsagePopover`, both read-only) + one IPC fixture each + the four rule-8 registration places (`src-tauri/src/commands.rs`, `src-tauri/src/lib.rs`, `src-tauri/build.rs`, `src-tauri/capabilities/default.json`) + the `COMMANDS` test in `src-tauri/tests/command_registration.rs`; new `crates/agentdock-store/src/usage.rs` (latest `usage.reported` per session and per adapter); modified: `src/DesktopApp.tsx` (the mount point, status area), `docs/tasks/ui-mount-map.md` (mount row), `src/i18n/messages.ts`, `docs/release/known-limitations.md` line 31 ("No subscription quota or usage display" stops being true when B1 ships; B1 changes it to say that context and cost are shown and quota is not). B1 shows no quota row, so the `Remaining quota: unknown` line of `docs/ux/states-and-indicators.md` is not shown in alpha.2 (B4 rewords it).
- B2: new `docs/decisions/0009-provider-reported-quota.md` (added by this docs PR); the scope exception is a **positive allow-list**: `ProviderQuotaObservation` is a closed schema (`additionalProperties: false`) and the runtime decodes it into a fixed struct with `deny_unknown_fields`; the only names allowed through the deny-list in that payload are the exact keys `used_percent` and the schema's own field names, so `available_percent`, `free_pct` and `unused_percent` are rejected; schema `$defs/ProviderQuotaObservation` and event `quota.reported` (actor adapter); `session.capabilities_detected.features.provider_quota_status: bool`. Deny-list changes, in **both** places with the same rule:
  - `docs/contracts/validate_fixtures.py` `FORBIDDEN_NAME` (line 44);
  - runtime `crates/agentdock-core/src/payload/common.rs` (`is_forbidden_quota_name`, `forbidden_quota_key`) and `crates/agentdock-core/src/payload/mod.rs` (`decode_body` 207: pass the event type so the exception is scoped);
  - rule: `remaining|_left|left_|balance|allowance` stay forbidden everywhere, including inside the quota payload; `quota|percent|pct` are allowed only (a) inside the payload of `quota.reported` (keys of `ProviderQuotaObservation`), (b) the single key `features.provider_quota_status` of `session.capabilities_detected`, (c) `on_quota_reset` as today;
  - tests in `crates/agentdock-core/tests/payload_rules.rs`: `quota_key_outside_quota_event_still_rejected`, `remaining_percent_inside_quota_event_rejected`, `provider_quota_status_only_on_capabilities_features`, plus a validator mutation adding `remaining_percent` that must still fail;
  - ADR-0003 §7 (lines 73–78) and rejected alternative 8 (line 125) get a superseded note (added by this docs PR); CONVENTIONS §6 item 7 and `docs/PRD.md` 30, 80, 110 likewise; B2 changes the validator and runtime to match.
- B3: `crates/agentdock-acp` (`client.rs`, `client/events.rs`): either upgrade `agent-client-protocol` (pinned `=5.6.1`, schema crate `1.22.0` in `Cargo.lock`) to a release whose schema crate is ≥ 1.23.0 with feature `unstable_quota` (**needs audit**), or handle the two methods as raw JSON-RPC extension messages; D17 decides by spike. `crates/agentdock-orchestrator/src/session_runtime.rs` (record `quota.reported`, map `-32003`).
- B4: `UsagePopover` gains the quota section; per-adapter latest observation; the Claude hide gate (OQ-5) is applied **in the Rust view model**: for a hidden adapter the IPC returns only a "hidden for this adapter" marker and no value, so no frontend can show it (events are still recorded). Also edit `docs/ux/states-and-indicators.md` lines 149–153 ("Remaining quota: unknown" becomes "Used: unknown" when the agent does not report) and `docs/release/known-limitations.md` line 31 again (quota is now shown for agents that report it).

## 4. Public types and signatures

Contract shapes (the schema `$defs` are the single source, CONVENTIONS rule 10 (a); these are not Rust definitions):

```text
ProviderQuotaObservation = {
  pools: [ { pool_id, label?, meters: [ { meter_id, used_percent?, window?, resets_at?, status? } ] } ],
  source: const "provider_reported",
  observed_at, session_id, task_id
}
every meter value is optional; a missing value is shown as Unknown, never 0
event quota.reported            actor: adapter   payload: ProviderQuotaObservation
session.capabilities_detected.features.provider_quota_status: bool   (the only deny-list exception outside quota.reported)
IPC (B1)  usage_latest_by_session -> per session: latest context {used, size}, cost {amount, unit}, source tag, observed_at
IPC (B1)  usage_latest_by_adapter -> per adapter: latest context {used, size}, cost {amount, unit}, source tag, observed_at
IPC (B4)  the same view gains per-adapter quota pools and a "hidden for this adapter" marker (OQ-5)
```

No field named `remaining`, `balance`, `allowance` or `_left` exists anywhere, including inside the quota payload (OQ-4 = A).

## 5. Implementation steps

1. **B0 (P3-14a).** Add the unconditional strip in `acp_map.rs` and the mock-agent regression test. Run `initialize` against each adapter the owner uses and record adapter version and the raw `agentCapabilities` keys (no values), as evidence only. The evidence goes in the PR description. Order for B3: `features.provider_quota_status` is computed from the raw `agentCapabilities` **before** the strip, otherwise it would always be false (test in B3: a mock agent that declares `quota` yields `provider_quota_status == true` and no `quota` key in the stored capabilities).
2. **B1 display (P3-14a).** Backend: the new store module `usage.rs`, read-only `usage_latest_by_session` and `usage_latest_by_adapter` commands (rule-8 registration, `COMMANDS` test, one IPC fixture each). Frontend: `ContextMeter` per session and `UsagePopover` per adapter; every value carries a source tag; `cost` text says "Estimated by the agent". Missing values render "Unknown".
3. **B2 contract (P3-14b).** ADR-0009 is already approved. Add `$defs/ProviderQuotaObservation`, event `quota.reported` and the capability flag; change the deny-list in the validator and the runtime with the same scoped rule (§3); fixtures and mutations; `payload_rules.rs` tests.
4. **B3 transport (P3-14b).** A spike decides the crate upgrade versus raw JSON-RPC (D17). Handle `quota/status` (request, on session start and on demand), `quota/status_update` (notification) and `-32003` (→ `interrupted{quota_exhausted}` with `retry_hint{source: provider_reported, not_before: resetsAt}`, or `unknown` without `resetsAt`). The parser ignores unknown fields and accepts a missing pool list. One event per update.
5. **B4 UI (P3-14b).** The quota section of `UsagePopover` per adapter: pools and meters with `used %`, window, reset time, status, source tag and observed time; "Not reported by this agent" without the capability; stale (> 15 min) shows the time and greys the value; Claude's quota is hidden (OQ-5) until a later owner decision lifts the gate.

## 6. Tests to write first

- Schema / validator and runtime decode: `quota.reported` with `source` other than `provider_reported` rejected; a meter without `used_percent` accepted (schema and runtime agree) and shown as Unknown, not 0; mutation `remaining_percent` rejected; mutation actor `orchestrator` rejected; a `quota` key on any other event rejected.
- B2 (guarantee tests): `quota_payload_with_currency_field_rejected` (the closed schema has no currency or money field; credits stay credits), `usage_update_cost_not_mapped_to_quota` (a `usage_update.cost` never produces `quota.reported`; precondition: a real `quota/status` does), `no_rate_limit_reset_credit_consume_call` (a static scan: the method name `account/rateLimitResetCredit/consume` appears in no non-test source).
- B3: `no_credential_or_private_usage_endpoint_access` (a static scan of non-test sources in `crates/` and `src-tauri/src/`: none of `oauth/usage`, `backend-api/wham/usage`, `retrieveUserQuota`, `.credentials.json`, `keyring`, `security find-generic-password`, `CredRead` occurs, except in files that name secret paths in order to refuse them (allow-listed by path; today `crates/agentdock-integrations/src/git/diff.rs` 111–148, which names `credentials.json` without the leading dot); precondition: the scan fails when one of these strings is put in a temporary non-test file), `provider_quota_status_computed_before_strip` (a mock agent that declares `quota` yields `features.provider_quota_status == true` and no `quota` key in the stored capabilities; precondition: a mock without the key yields `false`).
- B4: `claude_quota_hidden_in_view_model_returns_marker_only` (the IPC value for the Claude adapter has no number; precondition: another adapter returns its percent), `not_reported_never_renders_zero` (no capability renders "Not reported by this agent" and not `0%`).
- B0: `capabilities_with_quota_key_is_recorded` with a mock agent (P3-3) that declares `quota: {}` (precondition: the same mock without the key records the event).
- B1: `cost_label_is_estimate_not_bill` (the cost tag text for Claude Code is "Estimated by the agent"; the string "Billed" does not occur in the i18n files), `context_meter_shows_unknown_when_no_usage`, `usage_latest_by_session_ipc_fixture_round_trip`, `usage_latest_by_adapter_ipc_fixture_round_trip` (precondition: with a recorded `usage.reported` the meter shows the value and its source tag).
- ACP: a mock agent (P3-3) that declares quota and sends `quota/status_update` produces one event per update; a mock without the capability produces no event and the UI says "Not reported"; `-32003` with and without `resetsAt` gives `retry_hint` provider_reported / unknown.
- UI: empty pools show "Unknown"; stale (> 15 min) shows the time with the value greyed; never renders `0%` for a missing field (the test asserts the absence of the string); adapters without the capability show "Not reported by this agent"; the Claude adapter's quota section is hidden (precondition: the same data for another adapter is shown); `cost` of Claude Code is tagged "Estimated by the agent".

## 7. Acceptance commands and expected results

Baseline (CONVENTIONS §8): `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, `npm run typecheck`, `npm test`, `npm run build`, `python -B -I docs/contracts/validate_fixtures.py`, `python -B -I docs/tasks/lint_packets.py`. Plus:

- `cargo test -p agentdock-core --test payload_rules` (P3-14b) all pass, including the three scope tests.
- `cargo test -p agentdock-orchestrator` capability test (P3-14a B0) passes; the PR description attaches the B0 evidence (adapter versions, `agentCapabilities` key names, the event row or the rejection).
- Manual (owner machine, P3-14b): with a real claude-agent-acp / codex-acp account, one `quota/status_update` produces one `quota.reported` event whose values match the agent's own display; Claude's section stays hidden in the UI. Not observable before then; no real account has been used yet.

## 8. Spec references and porting sources

- ADR-0003 §7 (lines 73–78) and rejected alternative 8 (line 125); ADR-0009 (`docs/decisions/0009-provider-reported-quota.md`); CONVENTIONS §6 item 7 (line 143); `docs/PRD.md` 30, 80, 110; `docs/ux/information-architecture.md` 16, 33; `docs/ux/README.md` 79.
- Code: `crates/agentdock-core/src/payload/common.rs` 387–414, `payload/mod.rs` 207, `payload/system.rs` 10; `crates/agentdock-orchestrator/src/acp_map.rs` 216–259, `session_runtime.rs` 549; `docs/contracts/validate_fixtures.py` 44.
- External sources (collected 2026-12-17/18 in the owner's local research report "各家 agent 額度取得方式", not in the repo; the URLs below were not re-fetched for this packet, so re-check them before implementing B2):
  - ACP quota RFD and changelog: `https://agentclientprotocol.com/rfds/quotas-and-limits`, `https://github.com/agentclientprotocol/agent-client-protocol/blob/main/CHANGELOG.md`; ACP session usage: `https://agentclientprotocol.com/announcements/session-usage-stabilized`, `https://github.com/agentclientprotocol/agent-client-protocol/blob/main/docs/rfds/session-usage.mdx`; unstable token usage: `https://github.com/agentclientprotocol/agent-client-protocol/blob/main/docs/rfds/token-usage.mdx`.
  - Agents that implement it: `https://github.com/agentclientprotocol/claude-agent-acp/blob/37be4f3713172c663ab048485f34e683e117bdc7/src/quota-status.ts`, `https://github.com/agentclientprotocol/codex-acp/blob/v2.16.1/docs/account-quota.md`.
  - Agents that do not: Antigravity `https://antigravity.google/docs/cli/commands/usage/`, Grok Build `https://docs.grok.com/x-subscription/usage-limits`, opencode `https://github.com/anomalyco/opencode/blob/43d79d539849d89b93a23ed70f0d7e59e33e29e6/services/site/src/docs/content/console/go.mdx`, Gemini CLI `https://github.com/google-gemini/gemini-cli/blob/d2cc59adf56107c77deb2bf633a1d4e4886e954a/docs/resources/quota-and-pricing.md`.
  - Claude cost and terms: `https://code.claude.com/docs/en/costs` (cost is a local estimate), `https://code.claude.com/docs/en/agent-sdk/overview` (third parties and claude.ai login or rate limits; the basis of OQ-5).
  - Out of scope channels (named so nobody adds them): Codex App Server `https://github.com/openai/codex/blob/rust-v0.179.0/codex-rs/app-server/README.md`; third-party readers of non-public endpoints `https://github.com/stablyai/orca`, `https://github.com/steipete/CodexBar`.
- No third-party source is ported.

## 9. Dependencies

B3 may upgrade `agent-client-protocol` (currently `=5.6.1`, schema crate `1.22.0`) to a release whose schema crate is ≥ 1.23.0 with feature `unstable_quota`: **needs audit** (version, license, `cargo deny`). The alternative, raw JSON-RPC extension messages, adds no dependency; D17 decides by spike. P3-14a adds no dependency.

## 10. Model tier (honest)

P3-14a: standard model to implement, strong model to review (the B0 fix touches what the runtime accepts). B2 and B3: strong model to implement and review (contract deny-list scope, transport tolerance, interruption mapping). B4: standard model to implement, strong model to review (honest wording, "Unknown" rules).

## 11. Common mistakes and pitfalls

- `usage_update.cost` (`{amount, currency}`, `docs/contracts/acp-capabilities.md` 28, ADR-0003 §7) is an amount or credits that may be the agent's own estimate; `_meta.quota` (Claude prompt response, Gemini) holds token counts. Neither is a quota. Never map them to `quota.reported`.
- Changing only `validate_fixtures.py`: the runtime deny-list in `common.rs` rejects the same keys and must change with the same scoped rule.
- Showing `0%` for a missing field, or `100 - usedPercent` as "remaining" (OQ-4 = A forbids it).
- Showing Claude's quota in the UI before the owner lifts OQ-5, or dropping Claude's events to implement the hide (the gate is in the Rust view model, the IPC returns no number for Claude; events are still written).
- Codex App Server sends partial `account/rateLimits/updated`; out of scope, but if ever added it must merge with the last full read.
- ACP quota is unstable; the parser must ignore unknown fields and accept a missing pool list.
- Assuming the B0 result: whether today's event is rejected has not been observed.

## 12. Reviewer checklist

- [ ] B0 evidence (adapter versions, key names, the event row) is in the PR description; the strip is unconditional and only removes data.
- [ ] No value is displayed without a source tag; missing values read "Unknown", never 0; stale values show their time.
- [ ] No `remaining`, `balance`, `allowance` or `_left` name exists in the schema, validator or runtime, including inside the quota payload; the validator and runtime scope the same exception.
- [ ] `cost` is never labelled as a bill; Claude Code's cost reads "Estimated by the agent".
- [ ] Claude's quota is hidden in the UI (OQ-5) while its events are still written.
- [ ] No credential, cookie or keychain read, and no non-public endpoint, anywhere.
- [ ] `-32003` maps to `interrupted{quota_exhausted}` with an honest `retry_hint`.
- [ ] A crate upgrade, if chosen, is marked **needs audit** and passes `cargo deny`.

---

# Decisions taken by the coordinator (協調者代決，待擁有者確認; technical, can be overturned)

| ID | Decision | Reason |
| --- | --- | --- |
| D16 | Quota UI shows only reported fields with source and time; stale after 15 min; never derives remaining | "No fake quota" |
| D17 | ACP quota transport: try the crate upgrade with `unstable_quota` in a spike; otherwise raw JSON-RPC | Technical choice, reversible |
| D19 | **(round 2, coordinator design)** Claude hide gate in the Rust view model, closed-schema allow-list with exact key names, the 15-minute staleness rule, and the choice between a crate upgrade and raw JSON-RPC (D17) are coordinator decisions, as ADR-0009 §4 says; only OQ-4, OQ-5, OQ-6 and the reversal of ADR-0003 §7 are the owner's | Keeps the owner's words and the mechanism apart |
| D18 | Context/cost display (B1) ships before and without ADR-0009, after B0 | Uses existing, already-allowed `usage.reported` |

# Risks

- **ACP quota is unstable/Draft** (spec opened 2026-12-07). Field names may change; B3 must tolerate missing or extra fields, and ADR-0009 names the ACP schema version it was written against.
- **Policy risk for Claude quota** (OQ-5): unresolved; the UI hides Claude's quota until the owner lifts the gate. This is a legal reading the packet cannot settle.
- **Coverage.** Only two of the six agents may report quota in V1; users may read "Not reported" as a bug, so the wording says it is a limit of the agent's reporting.

# Not verified in this draft

- Whether claude-agent-acp ≥ v0.117.0 / codex-acp ≥ v2.14.0 really implement quota, and where in `agentCapabilities` they declare it; B0 measures this, and until then the pre-existing rejection risk is open.
- No subscription account was used to observe a real `quota/status_update`.
- The external URLs of §8 come from the owner's local research report and were not re-fetched.
