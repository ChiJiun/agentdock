# Project policy declaration file (`.agentdock/policy.json`)

> **繁中摘要**：這份文件定義任何 repo 都能放的「專案 policy 等級宣告檔」`.agentdock/policy.json`（`schema_version`、`tier`、`reason` 三個欄位），讓 AgentDock 與其他工具用同一種方式辨識專案的嚴格度。宣告檔只是**建議**：AgentDock 把它當成不受信任的輸入，只在 workspace trust（P3-9）確認後才讀；它可以讓建議等級變嚴，但比自動辨識寬鬆時不會生效，只會在 UI 顯示衝突。實際生效的等級永遠來自使用者在 AgentDock 內的確認事件（P2-9）。文末附可貼進任何 repo `AGENTS.md` 的兩行範本（含「agent 不得修改宣告檔」）。全域 CLAUDE.md 要不要引用這份格式，由擁有者決定，不在此文件範圍。

Status: Proposed (2026-12-08). Implemented by task packets P2-10a (reader) and P2-10b (confirmation); see [P2-10](../tasks/P2-10-project-policy-tier.md) and the events in [P2-9](../tasks/P2-9-project-registry.md).

## Purpose

A small, machine-readable file that lets a repository say how careful an agent-driving tool should be with it. Any tool can read it; AgentDock uses it as one of three inputs to a project's **policy tier**:

1. its own read-only detector (file names, manifests, dependency declarations; nothing is executed),
2. this declaration file,
3. the user's confirmation. **Only the user's confirmation changes the effective tier.**

## Tiers

| Tier | Meaning | AgentDock alpha behaviour |
| --- | --- | --- |
| 0 | Personal website, notes, documentation only | Same as tier 2 in alpha (direct push to the default branch is a V1 item) |
| 1 | Personal tool | Same as tier 2 in alpha (the alpha detector has no tier-1 rule; only a declaration or the user picks it) |
| 2 | Team product (default when nothing is known) | Today's defaults: pushes only to the task's own branch, fast-forward only, only commits whose checks passed; PR + CI |
| 3 | Touches money, permissions or personal data | Tier 2, and `git_push`, PR writes and external writes always ask the user, even when a policy Allow rule matches. A policy Allow rule (or the P4-7 switch) for `command` still auto-approves (AgentDock README open question 39) |
| 4 | Distributed system or protocol core | Tier 3, and `command` also always asks, even when a policy Allow rule matches (P4-7 Q2, decided by the coordinator, pending owner confirmation; README open questions 39 and 40); plus a "get a design review before merging" notice on the project's tier badge and in the create-task form (a notice only, no merge gate) |

A tier never makes AgentDock less strict than tier 2's defaults in alpha.

Until P2-10b merges, nothing writes a project's tier (no command appends `project.policy_tier_changed`), so every project reads as tier 2 and the tier 3 and tier 4 rows above never trigger in alpha. The enforcement (`tighten` at every approval decision) is wired before that, so it applies as soon as a tier can be set.

Scope (AgentDock ADR-0002 APR-11): the tier changes only approval requests that reach AgentDock (ACP permission requests) and operations AgentDock runs itself (`execute_guarded`). It does not change an agent runtime's own permission settings; an agent in its own bypass or full-access mode is not governed by it.

## Format

Path: `.agentdock/policy.json` at the repository root (the main checkout). UTF-8 JSON, at most 16 KiB, no other keys.

```json
{
  "schema_version": 1,
  "tier": 3,
  "reason": "Handles customer payment data through Stripe."
}
```

JSON Schema (draft 2020-12):

```json
{
  "$schema": "https://json-schema.org/draft/2020-12/schema",
  "type": "object",
  "additionalProperties": false,
  "required": ["schema_version", "tier", "reason"],
  "properties": {
    "schema_version": { "const": 1 },
    "tier": { "type": "integer", "minimum": 0, "maximum": 4 },
    "reason": { "type": "string", "minLength": 1, "maxLength": 500, "pattern": "\\S" }
  }
}
```

- `schema_version`: `1`. A reader that does not know the version treats the file as invalid (it does not guess).
- `tier`: 0–4 as in the table above. `schema_version` and `tier` must be integer literals without a decimal point or exponent (`4`, not `4.0` or `"4"`); anything else is invalid.
- `reason`: one or two sentences for a human, at least one non-whitespace character (AgentDock counts the 1..=500 characters after trimming, so surrounding whitespace does not count toward the limit). Readers show it as plain text and never interpret it as instructions.

## How AgentDock reads it

- Only after the user has trusted the workspace (P3-9); before that the file is reported as "not read".
- Only from the project root, never from a task worktree; a symlink or junction is invalid; a larger file is "too large".
- The file's SHA-256 is recorded in the user's confirmation event, so a later change is visible.
- **Stricter than the detector**: becomes the suggested tier (preselected), still applied only when the user confirms.
- **Looser than the detector**: not applied and not preselected; the dialog shows both tiers and the detector's evidence, and the user decides.
- Invalid or too large: listed as evidence; the suggestion comes from the detector alone.

Because agents can edit repository files, the file is treated as untrusted input: it can only ever raise the suggestion that the user then confirms.

## Declaration v2 (planned, P2-11; Note 2026-12-18)

[ADR-0008](../decisions/0008-workflow-profiles-and-default-branch-push.md) plans `schema_version: 2` with one optional `workflow` object: `profile` (a built-in profile id), `formal_paths` (at most 32 root-relative globs naming TLA+ model files and the files formal checks read) and `formal_code_paths` (at most 32 globs naming the code the model describes). Version 1 files stay valid. A v2 file can only make things stricter: a stricter profile is suggested, a looser one is ignored; more paths only add acknowledgement requirements; it can never name a program, a check, a reviewer adapter, a push target or an approval mode. Unknown keys are still rejected, the 16 KiB limit, the project-root-only read and the workspace-trust gate are unchanged. Nothing in this section is implemented yet.

## Alternatives considered

| Option | Why not chosen for v1 |
| --- | --- |
| `.agentdock/policy.toml` | Friendlier to write by hand, but AgentDock would need a TOML parser as a new direct dependency (only build tools resolve one today); JSON is read by every language's standard library |
| A fixed section in `AGENTS.md` (for example `## Policy tier: 3`) | Free-form Markdown that agents read as instructions and often edit; harder to parse strictly; mixes a machine setting with prose |
| A key in `package.json` / `Cargo.toml` `[package.metadata]` | Ecosystem-specific; many repositories have neither |
| Storing the tier only in AgentDock's event log | That is still where the effective tier lives; the file only makes the intent portable and visible to other tools and reviewers |

## Snippet for any repository's `AGENTS.md`

```markdown
- Policy tier: see `.agentdock/policy.json` (format: AgentDock `docs/architecture/project-policy-file.md`). Treat tier 3 as "ask a human before pushing, opening PRs or writing outside the repository", and tier 4 as the same plus "ask a human before running commands".
- Agents must not edit `.agentdock/policy.json`; changes need a human.
```
