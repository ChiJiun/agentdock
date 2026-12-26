# P4-4: Approval UI (approval card, sticky banner, no shortcuts, post-restart display)

> **繁中摘要**：前端顯示 P4-3 的 pending approval：`ApprovalCard` 顯示操作類別、**完整指令**（換行不截斷）、範圍與規則、是否只限使用者核准；只有「核准一次」與「拒絕」兩個按鈕；**沒有任何鍵盤快捷鍵**能核准或拒絕，inbox 列也不能核准；有未決定的卡片或錯誤訊息時，整區固定在主欄可視範圍底部（最高 55vh，超過時在區內捲動），卡片一有增減，「核准一次」就停用 500 ms 防誤按（「拒絕」不延遲），只保留最近一次結果；卡片捲出畫面時顯示 sticky banner，「顯示」把焦點移到卡片標題而非按鈕；agent 文字一律用文字節點呈現（不用 `dangerouslySetInnerHTML`）。送出時帶 fingerprint，後端回錯誤時顯示訊息並重新載入。重啟後依契約沒有 pending 卡片（與 UX-62 衝突，已列待擁有者決定）。模型等級：一般模型可。

Issues: #8, #9 | Gate (#51): G5 (user confirmation before PR), G7 | Model tier: **standard model is enough**

## 1. Goal and non-goals

Goal: the frontend shows P4-3's pending approvals and lets the user approve or deny them.

- `ApprovalCard`: shows the operation class, the **full command** (wrapped, never truncated), the effect, the scope (`once`) and the rule (policy rule id or "needs your decision"), and whether only the user may approve. The only buttons are "Approve once" and "Deny" (UX-60). Keep the button row a separate element of the card (one place to swap): P4-5a replaces it for ACP requests with one button per agent option (`ApprovalOptions`) and adds the question variant; host-policy approvals keep these two buttons.
- No keyboard shortcut approves or denies (UX-61); inbox rows cannot approve (F2 Rules). Buttons may be focused with Tab and triggered with Enter/Space (normal button behavior, not a shortcut).
- When the card scrolls off screen, show a sticky banner; "Show" moves focus to the card **heading**, not the approve button (UX-54).
- On the desktop main pane a pending card stays in view without scrolling the page, a misclick cannot approve the card that just moved under the pointer, and only the newest result is kept (§14).
- A new approval is announced with `aria-live="assertive"`; only approvals use assertive (UX-52).
- After a decision, the card collapses to a one-line result: "You denied — the command did not run" / "You approved once" / "Expired — treated as denied" / "Withdrawn because of cancel" / "Invalidated because AgentDock restarted". Choose the line from the resolution, not from `state` alone: `answered` ("You answered — not a permission") is already a schema state when P4-4 starts (P2-8b comes before P4-3a, a prerequisite), so P4-4 has its line too, and P4-5a adds the `refusal` marker on a `cancelled` resolution; `refusal: denied` reads "You denied — the command did not run" (or the policy line when a rule decided) and `refusal: expired` reads "Expired — treated as denied", never "Withdrawn because of cancel". Keep the mapping in one function so P4-5a extends it in one place.
- Send `operation_fingerprint` with the decision; on backend `FingerprintMismatch` / `NotPending` / `Expired`, show the matching message and reload the list.

Non-goals: per-option buttons and question requests (P4-5a), policy rule settings screen (after alpha), bypass-mode indicator (#26, UX F8 / §9), inbox and sentinel integration (P8-2), generic event-stream subscription (P8-2; this packet polls).

## 2. Prerequisites and parallel work

- Prerequisites: P4-3a (`approvals_pending`, `approval_resolve` commands), P1-2 (the `src/ipc/commands.ts` pattern).
- Parallel: P5-*, P6-*.

## 3. Files

New:

- `src/ipc/approvals.ts` (types, type guard, invoke wrappers)
- `src/components/ApprovalCard.tsx`
- `src/components/ApprovalBanner.tsx`
- `src/components/ApprovalCard.test.tsx`
- `src-tauri/tests/fixtures/ipc/approval_view.json` (IPC fixture shared by Rust and TS, same pattern as P1-2)
- `src-tauri/tests/approval_view_fixture.rs`
- `src-tauri/tests/fixtures/ipc/approval_values.json` (`{ "resolve_errors": [..], "policy_hints": [..], "decisions": [..] }`: every value of the three IPC-only value sets of §4; CONVENTIONS §0 rule 10 (a))
- `src/ipc/contract.ts` and `src/ipc/contract.test.ts` (CONVENTIONS §0 rule 10 (a)): new if no earlier packet created them (README "Shared files"), otherwise modified; P4-4 adds `POLICY_CLASSES`, `APPROVAL_SOURCES`, `APPROVAL_STATES` and their types

Modified: `src-tauri/src/commands/approvals.rs` (created by P4-3a; only if its `ApprovalView.policy_hint` is not already an enum: P4-4 makes it `enum PolicyHint { AskUser, PolicyDenied, PolicyApproved }` with `#[serde(rename_all = "snake_case")]`, no change on the wire, so the §6 Rust test can match it exhaustively), `src/i18n/messages.ts` (add the same keys to both `en` and `zh`; `zh` is typed `Record<MessageKey, string>`, so a missing key fails to compile), `src/App.tsx` (real data only when `isTauri()`; demo mode unchanged), `src/styles.css`.

New (added by #149, review rounds 1–4; scope exception approved by the coordinator, see that PR's description): `src-tauri/tests/fixtures/ipc/approval_reveal.json` (the `approval_reveal` result shared by Rust and TS).

Modified (added by #149): the `approval_reveal` command registered in `src-tauri/build.rs`, `src-tauri/capabilities/default.json`, `src-tauri/src/lib.rs` and `src-tauri/tests/command_registration.rs` (CONVENTIONS §0 rule 8); `crates/agentdock-core/src/redact.rs`, `canonical.rs` and `lib.rs` (display mode of the redactor and its exports; store mode unchanged), `crates/agentdock-orchestrator/src/approvals.rs` and `src/lib.rs` (`Shown`, `Revealed`, `ApprovalService::reveal`, `RevealRequired` and `Incomplete`), `crates/agentdock-orchestrator/tests/approvals_adversarial.rs` and `guarded_operations.rs`.

New (added by the #149 round 4 follow-up, branch `fix/p4-4-approval-gaps`): `crates/agentdock-orchestrator/src/lookalike.rs` (look-alike markers, a warning only since #176 round 2: `redacted` / `truncated` searched letter by letter with any non-ASCII character as a wildcard and a credit threshold, so no look-alike list decides it; #176 round 1 review) and `crates/agentdock-orchestrator/tests/fixtures/marker_lookalikes.json` (the CJK table, the CJK ranges and the cases, read by the Rust and the TS test).

Modified (same follow-up): `crates/agentdock-orchestrator/src/approvals.rs` and `src/lib.rs` (content, location format and number checks of `Shown`), `crates/agentdock-orchestrator/tests/guarded_operations.rs`, `src/ipc/approvals.ts` (`looksLikeMarker` replaces `LITERAL_MARKER`), `src/components/ApprovalCard.tsx`, `src/components/ApprovalCard.test.tsx`, `src/i18n/messages.ts` (`approval.incomplete` wording), `docs/tasks/P4-5-permission-options-and-denial-limit.md` (the shared approve gate).

New (added by the #176 round 2 follow-up; owner decision 2026-12-10, after the same kind of finding was returned a third time: markers become structure instead of text): `crates/agentdock-orchestrator/src/card_text.rs` (`Segment`: the card's command and locations as text and marker segments; input that spells a marker is escaped before the redactor runs, so every marker segment is one AgentDock wrote). Modified: `crates/agentdock-orchestrator/src/approvals.rs` (`Shown` keeps segments; the approve gate reads them, `lookalike.rs` only sets the `marker_lookalike` warning), `lookalike.rs` and `marker_lookalikes.json` (warning only; `undecided` cases both sides must agree on), `crates/agentdock-orchestrator/tests/approvals_adversarial.rs`, `src-tauri/src/commands/approvals.rs` (`ApprovalView.command` / `locations` are segments, plus `marker_lookalike`), `src-tauri/tests/approval_view_fixture.rs`, `approval_view.json` and `approval_values.json` (`segments`: one of each kind), `src/ipc/approvals.ts`, `src/components/ApprovalCard.tsx` (a marker segment is an element with a border, an icon and an accessible name; text is never parsed into one), `ApprovalCard.test.tsx`, `src/i18n/messages.ts` and `src/styles.css`. No ADR or contract changes (CONVENTIONS §0 rule 4).

New (added by the #176 round 3 follow-up, PR #204): `redaction_rules` in `src-tauri/tests/fixtures/ipc/approval_values.json` (every `RedactionRule::as_str` value; `approval_view_fixture.rs` walks the enum exhaustively and compares, `ApprovalCard.test.tsx` compares `KNOWN_RULES` plus `DEPTH_RULE`, CONVENTIONS §0 rule 10 (a) and rule 2). Modified: `docs/tasks/lint_packets.py` (`DEFINITION_ALLOW` lets only the name `Segment` be defined in two packets: P4-2's private tokenizer enum and this packet's IPC segment are unrelated types).

Crate deps used: src-tauri: agentdock-orchestrator, serde, serde_json; agentdock-orchestrator: agentdock-core, agentdock-store, serde_json, dev:tokio; agentdock-core: serde_json

## 4. Public types and signatures

```ts
// src/ipc/approvals.ts
// Value sources (CONVENTIONS §0 rule 10 (a)). Schema enums come from src/ipc/contract.ts, never retyped here:
//   POLICY_CLASSES ↔ schema `PolicyClass` (line 316 on main `3584f3a`), APPROVAL_SOURCES ↔ `ApprovalSource` (306),
//   APPROVAL_STATES ↔ `ApprovalState` (302; P2-8b adds `answered`). IPC-only values name their Rust type:
//   POLICY_HINTS ← `PolicyHint` of `ApprovalView` in `src-tauri/src/commands/approvals.rs` (P4-3a), approval_values.json `policy_hints`;
//   RESOLVE_ERRORS ← P4-3's `ApprovalError` (§4) mapped in `commands/approvals.rs`, approval_values.json `resolve_errors`;
//   DECISIONS ← P4-3's `UserDecision`, the `decision` parameter of `approval_resolve` (P4-3 §5 step 8), approval_values.json `decisions`.
import { type PolicyClass, type ApprovalSource, type ApprovalState } from './contract';
export type { PolicyClass };   // kept exported here for callers that import it from approvals.ts

// #176 round 2/3: what AgentDock hid or cut arrives as a marker segment; the input's own text is always `text`.
// Authority: `Segment` in crates/agentdock-orchestrator/src/card_text.rs; approval_values.json `segments` holds one of each.
export type Segment =
  | { kind: 'text'; text: string }
  | { kind: 'redacted'; rule: string }        // rule matches ^[a-z0-9_]+$ (isSegment rejects others); known: api_key, github_token,
                                              // auth_header, private_key, known_secret, home_path (RedactionRule::as_str);
                                              // `truncated` is the JSON depth bound (a cut, not a redaction); any other rule is drawn
                                              // with a generic label and counts as hiding
  | { kind: 'truncated'; omitted: number };   // the length bound cut `omitted` characters

export interface ApprovalView {
  approval_id: string;          // apr_ + 26 Crockford chars
  task_id: string;
  source: ApprovalSource;
  classified_kind?: PolicyClass;     // acp_permission only
  operation_kind: string;            // "tool_call" or an OperationKind
  title: string;                     // already redacted by the backend; render as text, never as HTML
  command?: Segment[];               // full command (redacted) when known; #176 round 2: text and marker segments
  locations: Segment[][];           // the flags (command_truncated, command_redacted, …, marker_lookalike, incomplete) are in approvals.ts
  command_redacted: boolean;        // a rule hid part of `command`, or the input held a reserved character (shown as U+FFFD); the card reads this OR the segments
  locations_redacted: boolean;      // likewise for a location
  marker_lookalike: boolean;        // text of `command` or a location looks like a marker (lookalike.rs): a warning only. The card adds the
                                    // chip labels itself (`looksLikeChipLabel`: `hidden:`, `cut:`, `已遮蔽`, `已截斷`)
  operation_fingerprint: string;     // 64 lowercase hex
  expires_at?: string;               // RFC 3339
  user_only: boolean;
  policy_hint: PolicyHint;
}
export const POLICY_HINTS = ['ask_user', 'policy_denied', 'policy_approved'] as const;   // IPC-only: approval_values.json policy_hints
export type PolicyHint = typeof POLICY_HINTS[number];
export const RESOLVE_ERRORS = ['not_found', 'not_pending', 'expired', 'wrong_task', 'fingerprint_mismatch', 'rejected'] as const; // IPC-only: resolve_errors
export type ResolveError = typeof RESOLVE_ERRORS[number];
export const DECISIONS = ['approve', 'deny'] as const;                                   // IPC-only: approval_values.json decisions
export type Decision = typeof DECISIONS[number];

export function isApprovalView(v: unknown): v is ApprovalView;
export async function approvalsPending(taskId: string): Promise<ApprovalView[]>;
export async function approvalResolve(taskId: string, approvalId: string, decision: Decision,
  fingerprint: string): Promise<{ ok: true } | { ok: false; error: ResolveError }>;
```

```tsx
// src/components/ApprovalCard.tsx
export interface ApprovalCardProps {
  approval: ApprovalView;
  onResolve: (decision: Decision) => Promise<void>;
  resolved?: { outcome: Exclude<ApprovalState, 'pending'> };
}
export function ApprovalCard(props: ApprovalCardProps): JSX.Element;

// src/components/ApprovalBanner.tsx
export function ApprovalBanner(props: { count: number; summary: string; onShow: () => void }): JSX.Element;
```

The Rust side (`src-tauri/src/commands/approvals.rs`, created by P4-3a) must return JSON with the same shape as the `approval_view.json` fixture; this packet adds a Rust test that serializes an `ApprovalView` and compares it with the fixture.

Rules the card follows (#176 round 3 follow-up, `fix/approval-chip-followups`):

- Hiding is read from both sides: `command_redacted` / `locations_redacted` (backend: reserved characters, a marker segment, or an applied rule other than the bound, `applied_hides`) OR any `redacted` segment whose rule is not `truncated`. Either needs a reveal before Approve. Cut is read the same way (`incomplete`, `command_truncated`, a `truncated` segment or the depth rule): only Deny.
- The title is a string, not segments: a real marker in it is only text. The look-alike warning therefore speaks about the command and the locations.
- Look-alike characters (`hasLookAlike` in `src/ipc/approvals.ts`; the hidden-characters warning): text that NFKC changes (full-width, half-width and compatibility characters) warns. Ordinary Chinese and Japanese punctuation is excepted only where nothing runs, so that a PR card with a Chinese title does not warn every time and the warning keeps its meaning:

  | Text | Check |
  | --- | --- |
  | ACP command (bare or JSON), its original, every location and reported path | everything NFKC changes; no exception |
  | host-policy target (`command` of the card) and its original | the value of `description` as a sentence; every other field (`ref`, `base`, `remote`, `path`, …) without exception, so a branch `發布，一` warns |
  | host-policy title (the same description) | as a sentence |
  | ACP title (the agent's own description) | no look-alike check; invisible, bidi and right-to-left characters only |

  In a sentence with at least one Han, Hiragana or Katakana character, `，；：！？（）…` are accepted wherever they stand (`修正（parser）：fix（Refs #51）`). A sentence without one is checked like everything else (`a；b`, `https：//`), except for the `…` that AgentDock puts after the first 80 characters of a longer PR title (`Creation::target` in `publish_pr.rs`): it is found by counting from `create PR "` / `create draft PR "`, so a `…` or a quote the title holds cannot pass for it. A mark followed by a combining character warns, and `＃｜＆＞＜＄～－／＼＝＠．`, full-width quotes, brackets, letters and digits warn everywhere.

  Why this gives a PR title nothing to deceive with: it never runs, and each accepted mark reads as `,;:!?()` or `...`, which never warned. None of them reads as the closing quote, the arrow or the `/` of a repository. The real branch, base and repository in the description are ASCII only, and `ref` and `base` are checked without exception. Not covered, before or after: the quotes in a title are not escaped in the title line, so plain ASCII (`x" a → main in other/repo`) can imitate the rest of the description; the real rest always follows it.

  Why no exception for what runs, not even between two CJK characters: `Remove-Item * -Exclude 重要，資料` excludes one name, not two, and `rm -rf 暫存；說明 /home` deletes `/home`. The cost: an agent command or file edit with Chinese punctuation (a commit message, a document) still warns.
- The card takes over the copy event (a document-level capture listener, because the event is dispatched where the selection starts, which may be outside the card): a selection that touches a box holding a marker is written only when it lies inside that one box, with `[hidden: <rule>]` / `[cut: …]` for each marker (never the chip label); any other selection that touches such a box, from a title, a warning or Ctrl+A, copies nothing (an empty clipboard). The card says a copy is not what runs.

## 5. Implementation steps

1. Write the §6 tests.
2. `isApprovalView`: check every field's type and format (`approval_id` prefix, fingerprint 64 lowercase hex, `classified_kind` within the enum). Drop invalid items and `console.warn` (never render bad data).
3. `ApprovalCard`:
   - Heading: localized name of `classified_kind` (e.g. `force_push` → "Force push" / 「強制推送」).
   - Command block: `<pre>` with CSS `white-space: pre-wrap; overflow-wrap: anywhere;` (UX-60: full, wrapped, untruncated). **Use React text nodes, never `dangerouslySetInnerHTML`** (`title` and `command` come from the agent and are untrusted even after redaction; ADR-0002 PRL-8).
   - When `user_only` is true, show "Only you can approve this operation".
   - If `expires_at` is set, show the remaining time (updated every second); after expiry, disable the buttons and show "Expired".
   - Buttons: `<button type="button">`; while submitting, both are `disabled` to prevent double clicks.
   - **Do not** register any `keydown` handler (card, global or any component) that triggers a decision, and do not give buttons `accessKey`.
4. `ApprovalBanner`: besides `role="status"`, a visually hidden `aria-live="assertive"` region that is written only when a new approval appears ("Approval needed: <task name>"). "Show" calls `onShow`; App scrolls to the card and calls `focus()` on its heading element (`tabIndex={-1}`).
5. `App.tsx`: when `isTauri()` is true, poll `approvalsPending` for the selected task every 1 s (P8-2 replaces this with event subscription); diff against the previous result; new ids trigger the assertive announcement. Demo mode calls no IPC.
6. Error messages: `fingerprint_mismatch` → "Content changed; reloaded"; `not_pending` → "This approval was already handled or is no longer valid"; `expired` → "Expired; treated as denied".
7. Post-restart display follows the **contract**: recovery sets pending approvals to `invalidated`, so after restart there are no pending cards; the timeline shows "Invalidated because AgentDock restarted; the agent must ask again". This differs from UX-62 and F2 Rules ("after restart a pending approval is restored as pending"); it is listed in the README for owner decision. **This packet follows the contract.**

## 6. Tests to write first

`src/components/ApprovalCard.test.tsx` (vitest + jsdom, same `createRoot` + `act` style as `App.accessibility.test.tsx`; inject `approvalResolve` with `vi.fn()`, no real IPC):

| Test | Expected |
| --- | --- |
| `shows_full_command_without_truncation` | a 1,000-character command appears fully in DOM text (`textContent` equal) |
| `renders_agent_text_as_text_not_html` | `title = "<img src=x onerror=alert(1)>"` → no `img` element in the DOM; the text appears verbatim |
| `no_keyboard_shortcut_resolves` | dispatch `keydown` for `y`, `n`, `Enter`, `a`, `Ctrl+Enter` on `document` and on the card (focus not on a button) → `onResolve` not called |
| `button_click_resolves_once` | double click "Approve once" → `onResolve` called exactly once |
| `user_only_notice_shown` | `user_only: true` → "Only you can approve" shown |
| `expired_disables_buttons` | `expires_at` in the past → both buttons `disabled` |
| `banner_show_focuses_card_heading_not_button` | click "Show" → `document.activeElement` is the card heading, not a button |
| `assertive_announcement_only_for_new_approval` | second poll with the same result → assertive region unchanged; one new item → updated |
| `invalid_ipc_item_is_dropped` | `isApprovalView` returns false for an object missing `operation_fingerprint` |
| `resolved_line_texts` | each value of `APPROVAL_STATES` except `pending` — six once P2-8b is merged (a prerequisite through P4-3a): `approved`, `denied`, `expired`, `cancelled`, `invalidated`, `answered` — shows the right text (once in `en`, once in `zh`); the values come from the contract array, so a new schema state fails until it has a line |
| `ipc_fixture_matches_type_guard` | reading `src-tauri/tests/fixtures/ipc/approval_view.json` → `isApprovalView` is true |

Rust: `src-tauri/tests/approval_view_fixture.rs` → an `ApprovalView` built in Rust serializes to exactly the fixture; `approval_values_match_fixture`: the IPC code of every `ApprovalError` variant, the serialized value of every `PolicyHint` variant and the accepted string of every `UserDecision` variant (each list built by an exhaustive `match` in the test, so a new variant fails to compile until it is listed) equal, as sets, `resolve_errors`, `policy_hints` and `decisions` in `approval_values.json`; every `decisions` value parses in `approval_resolve`.

TS (CONVENTIONS §0 rule 10 (a)): `ApprovalCard.test.tsx` `approval_values_match_fixture` (`RESOLVE_ERRORS`, `POLICY_HINTS` and `DECISIONS` each equal the matching `approval_values.json` array as a set); `contract.test.ts`'s table gains `POLICY_CLASSES`, `APPROVAL_SOURCES` and `APPROVAL_STATES` with their schema pointers (`mirrors_equal_schema_enums`, P4-4 writes it if it creates the file). Card test data starts from `approval_view.json` and overrides fields with values taken from the contract arrays (e.g. each of `POLICY_CLASSES`), never with a hand-typed enum string.

## 7. Acceptance commands and expected results

```bash
npm run typecheck                                    # passes
npm test                                             # 12 new tests pass (13 if P4-4 creates contract.test.ts); existing tests still pass
npm run build                                        # passes
cargo test -p agentdock-desktop --test approval_view_fixture   # 2 pass
```

`agentdock-desktop` needs the Tauri Linux system libraries; see CONVENTIONS.md §1 "Linux VM prerequisites" (**ask the owner before installing system packages**).

Windows-only: none. Manual check on the owner's machine (optional): with a screen reader, a new approval is announced once.

## 8. Spec references and porting sources

- `docs/ux/acceptance-criteria.md` line 78 (UX-52), line 80 (UX-54), lines 91–93 (UX-60, UX-61, UX-62).
- `docs/ux/flows.md` lines 27–33 (F2), lines 75–83 (F8: AgentDock's own push/PR/merge/worktree remove still need approval).
- `docs/ux/states-and-indicators.md` §9 from line 158 (policy indicators; not implemented here, but use the same vocabulary for the card's "rule" field).
- `docs/contracts/checkpoint-and-replay.md` Crash recovery step 3 (pending → invalidated; conflicts with UX-62; contract wins).
- ADR-0002 line 157 PRL-8 (untrusted text is shown quoted, single-line or plain, and cannot forge an approval card).
- Behavior reference (scenario only, do not copy code): PR #27, branch per PR, SHA `6dd3ac8`, test scenario "hiding a notification is not approval" (Issue #8 comment).

## 9. Dependencies

No new npm packages (React, vitest, jsdom exist). `@tauri-apps/api` is introduced by P1-2.

## 10. Model tier

Standard model is enough.

## 11. Common mistakes and pitfalls

- Adding "press Y to approve" for convenience: violates UX-61 and lets prompt injection trick the user.
- Truncating the command to 80 characters: the dangerous part is often at the end (`ls; rm -rf ~`).
- Using `dangerouslySetInnerHTML` for agent text (e.g. to keep line breaks): CSS `pre-wrap` is enough.
- Deciding "this can be auto-approved" in the frontend: all decisions are in the backend; the frontend only shows `policy_hint`.
- Adding approve buttons to inbox rows: F2 Rules forbid it.
- Adding message keys only to `en`: `zh` is `Record<MessageKey, string>`, so `npm run typecheck` fails; add both.
- Calling IPC in demo mode: there is no Tauri in the browser and it throws; guard with `isTauri()`.

## 12. Reviewer checklist

- [ ] Is there any `keydown` / `accessKey` path that resolves an approval?
- [ ] Is agent text rendered only as text nodes, with the full command visible?
- [ ] Is a double click guarded, and is the fingerprint sent with every decision?
- [ ] Does "Show" focus the heading, not a button?
- [ ] Are `en` and `zh` keys complete, and does demo mode avoid IPC?
- [ ] Does the Rust fixture test actually compare against the same JSON file the TS test reads?

## 13. Known limits (#176 round 3 follow-up)

- A known secret that holds a reserved character (U+E000..U+E002) is rewritten by `card_text::escape` before the redactor runs, so the redactor does not find it: the card shows it with U+FFFD, not as a marker, and the secret's other characters are visible. The card is told (`command_reserved`: approving needs a reveal, the reserved-characters warning is shown), but nothing hides them. Pinned by `known_secret_with_a_reserved_character_is_not_redacted_but_needs_a_reveal`; a fix needs the redactor to match escaped secrets (a change to `agentdock-core` `Redactor`, not done here).
- The copy of a box with a marker differs from what runs by design (placeholders); text with invisible characters is copied as the box shows it (`⟨U+XXXX⟩`), which also differs from what runs, and the hidden-characters warning says so.
- The title has no segments: a real redaction marker in a title is plain text. Making it segments would change `PendingApproval.title` and the stored fingerprint input.
- Plain text of the original input reaches the frontend over IPC (`approval_reveal`, and a reserved or unredacted part of the command): the redaction is a display rule of the card, not a boundary of the IPC channel. The frontend keeps the original in component state only.

## 14. Where the cards stay and when Approve waits (alpha.2 walkthrough follow-up)

Found with the real app: the cards sit under the transcript and the PR panel, below the visible part of the pane, and `.approval-banner` could not help because its sticky range is the dock itself.

- **Pinned** (`src/styles.css`, `.approval-dock:has(...)`): while the dock holds a card that is not decided or an error message (`.approval-notice`), it is `position: sticky` at the bottom of `.session-content`; scrolled to the end, it is back in its place above the composer and covers nothing of it. `bottom: -25px` cancels the bottom padding of `.session-content` (sticky keeps the padding free, which would leave a gap): change both together. With only a result line, or nothing, it is not pinned.
- **At most 55vh**, then it scrolls inside, so a long command, its warnings and the buttons are all reachable. The buttons are not pinned on their own: approving a long card takes a look at its end. The banner now works for a card scrolled out inside the dock.
- **Nothing moves by itself**: no focus change, no automatic scrolling, no keyboard shortcut. The assertive announcement (UX-52) is unchanged.
- **Approve waits 500 ms** (`APPROVE_DELAY_MS` in `ApprovalDock.tsx`, `approveDelayMs` of `ApprovalsView`) each time the set of pending cards changes: a new card, or the next card after a decision. The dock grows upwards, so a new last card lands exactly where the previous card's buttons were, and the fingerprint does not help because it is the one of the card that was hit. The wait is bound to the list, not to the mounting of one card, and covers every card. Meanwhile the button is `aria-disabled` and ignores the click; it is not `disabled`, which would drop the keyboard focus. **Deny never waits.** This is against a misclick only: whether an approval is allowed stays the backend's decision.
- **One result line**: only the newest decision is shown; the earlier ones are in the event log. `ApprovalsView` still remembers every decided id, so a list read before the decision does not bring a card back.

Tests: `src/components/ApprovalDock.test.tsx`. jsdom has no layout, so they check the rule's condition against the DOM, not the position; the position has to be looked at in a browser engine or the app when this CSS changes.
