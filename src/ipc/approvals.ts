import { invoke } from '@tauri-apps/api/core';
import { isTauri } from './commands';
import {
  APPROVAL_SOURCES, POLICY_CLASSES,
  type ApprovalSource, type PolicyClass,
} from './contract';
import { ipcErrorCode } from './trust';

export type { PolicyClass };

// Approval card data (P4-4) over P4-3a's `approvals_pending` / `approval_resolve`. The shapes mirror
// `ApprovalView` in src-tauri/src/commands/approvals.rs; the shared fixtures
// src-tauri/tests/fixtures/ipc/approval_view.json and approval_values.json check them on both sides.
// Schema enums (POLICY_CLASSES, APPROVAL_SOURCES, APPROVAL_STATES) come from ./contract.

/** IPC-only: authority = Rust `PolicyHint`; mirrored by approval_values.json `policy_hints`. */
export const POLICY_HINTS = ['ask_user', 'policy_denied', 'policy_approved'] as const;
export type PolicyHint = typeof POLICY_HINTS[number];
/** IPC-only: authority = `approval_error_code` in commands/approvals.rs; approval_values.json `resolve_errors`. */
export const RESOLVE_ERRORS = ['not_found', 'not_pending', 'expired', 'wrong_task', 'fingerprint_mismatch', 'rejected'] as const;
export type ResolveError = typeof RESOLVE_ERRORS[number];
/** IPC-only: authority = Rust `Decision` (the `decision` parameter); approval_values.json `decisions`. */
export const DECISIONS = ['approve', 'deny'] as const;
export type Decision = typeof DECISIONS[number];

/** P4-4 §5: poll while a task is shown (P8-2 replaces this with the event subscription). */
export const APPROVALS_POLL_MS = 1000;

export interface ApprovalView {
  approval_id: string;          // apr_ + 26 Crockford chars
  task_id: string;
  source: ApprovalSource;
  classified_kind?: PolicyClass;     // acp_permission only
  operation_kind: string;            // "tool_call" or an OperationKind
  /** Already redacted. ACP: written by the agent, unverified, shown on one line in its own box, never as the command. Host policy: AgentDock's description. */
  title: string;
  /** ACP: the input the backend classified (`rawInput`); host policy: the operation's target. Redacted for display; absent when the backend has none (never filled from `title`). */
  command?: string;
  /** `command` was cut at the backend's bound. */
  command_truncated: boolean;
  /** A redaction rule replaced part of `command`; the card warns. */
  command_redacted: boolean;
  /** `toolCall.locations[].path`, redacted. */
  locations: string[];
  /** Sent back with the decision. For ACP requests NOT the event's `operation_fingerprint`: a per-process keyed hash that also binds the raw input. */
  operation_fingerprint: string;     // 64 lowercase hex
  expires_at?: string;               // RFC 3339
  user_only: boolean;
  policy_hint: PolicyHint;
}

type Obj = Record<string, unknown>;
const isObj = (v: unknown): v is Obj => typeof v === 'object' && v !== null;
const isString = (v: unknown): v is string => typeof v === 'string';
const optional = (v: unknown, check: (x: unknown) => boolean) => v === undefined || check(v);
const ID = /^apr_[0-9A-HJKMNP-TV-Z]{26}$/;
const TASK_ID = /^tsk_[0-9A-HJKMNP-TV-Z]{26}$/;
const FINGERPRINT = /^[0-9a-f]{64}$/;
const oneOf = (list: readonly unknown[]) => (v: unknown) => list.includes(v);

export function isApprovalView(v: unknown): v is ApprovalView {
  return isObj(v) &&
    isString(v.approval_id) && ID.test(v.approval_id) &&
    isString(v.task_id) && TASK_ID.test(v.task_id) &&
    oneOf(APPROVAL_SOURCES)(v.source) &&
    optional(v.classified_kind, oneOf(POLICY_CLASSES)) &&
    isString(v.operation_kind) && isString(v.title) &&
    optional(v.command, isString) &&
    typeof v.command_truncated === 'boolean' &&
    typeof v.command_redacted === 'boolean' &&
    Array.isArray(v.locations) && v.locations.every(isString) &&
    isString(v.operation_fingerprint) && FINGERPRINT.test(v.operation_fingerprint) &&
    optional(v.expires_at, isString) &&
    typeof v.user_only === 'boolean' &&
    oneOf(POLICY_HINTS)(v.policy_hint);
}

const REPLACEMENT = String.fromCodePoint(0xfffd);

/**
 * Agent text on one line (ADR-0002 PRL-8): every line break becomes ⏎, a tab a space, and any
 * other control or bidi-control character U+FFFD, so it cannot draw lines of its own on a card.
 */
export function singleLine(text: string): string {
  return text
    .replace(/\r\n|[\n\r\v\f\p{Zl}\p{Zp}]/gu, '⏎')
    .replace(/\t/g, ' ')
    .replace(/[\p{Cc}\p{Bidi_Control}]/gu, REPLACEMENT);
}

/** Control, format (bidi controls included) and line/paragraph separator characters; `\r\n` first so a Windows line end stays one. */
const INVISIBLE = /\r\n|[\p{Cc}\p{Cf}\p{Zl}\p{Zp}]/gu;

/**
 * The command box text (#149 review B2, Trojan Source): line breaks (`\n`, `\r\n`) and tabs stay;
 * every other control, format or separator character becomes a visible `⟨U+XXXX⟩`, so nothing can
 * reorder or hide what the box shows. `hidden` says whether any was replaced (the card warns).
 */
export function visibleCommand(text: string): { text: string; hidden: boolean } {
  let hidden = false;
  const out = text.replace(INVISIBLE, c => {
    if (c === '\n' || c === '\t' || c === '\r\n') return c;
    hidden = true;
    return `⟨U+${(c.codePointAt(0) ?? 0).toString(16).toUpperCase().padStart(4, '0')}⟩`;
  });
  return { text: out, hidden };
}

function requireTauri(command: string) {
  if (!isTauri()) throw new Error(`${command} unavailable: not running inside Tauri`);
}

/** Invalid items are dropped with a warning; bad data is never rendered. */
export async function approvalsPending(taskId: string): Promise<ApprovalView[]> {
  requireTauri('approvals_pending');
  const result: unknown = await invoke('approvals_pending', { taskId });
  if (!Array.isArray(result)) throw new Error('approvals_pending returned an unexpected shape');
  return result.filter((item): item is ApprovalView => {
    if (isApprovalView(item)) return true;
    console.warn('approvals_pending: dropped an item that does not match ApprovalView');
    return false;
  });
}

/** The fingerprint is the `operation_fingerprint` the card showed; the backend refuses a mismatch. */
export async function approvalResolve(
  taskId: string, approvalId: string, decision: Decision, fingerprint: string,
): Promise<{ ok: true } | { ok: false; error: ResolveError }> {
  requireTauri('approval_resolve');
  try {
    await invoke('approval_resolve', { taskId, approvalId, decision, fingerprint });
    return { ok: true };
  } catch (err) {
    const code = ipcErrorCode(err);
    if ((RESOLVE_ERRORS as readonly unknown[]).includes(code)) return { ok: false, error: code as ResolveError };
    throw err;
  }
}
