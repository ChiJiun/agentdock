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
export const RESOLVE_ERRORS = ['not_found', 'not_pending', 'expired', 'wrong_task', 'fingerprint_mismatch', 'reveal_required', 'incomplete', 'rejected'] as const;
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
  /** A redaction rule replaced part of `command`: the backend refuses to approve (`reveal_required`) until `approval_reveal` ran. */
  command_redacted: boolean;
  /** `toolCall.locations[].path`, redacted for display. */
  locations: string[];
  /** Like `command_redacted`, for a location. */
  locations_redacted: boolean;
  /** The card cannot show all of what runs (the command, its original or a location was cut, or the request carries content, a location or a number the card cannot show): the backend refuses to approve (`incomplete`); only Deny. */
  incomplete: boolean;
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
    typeof v.locations_redacted === 'boolean' &&
    typeof v.incomplete === 'boolean' &&
    isString(v.operation_fingerprint) && FINGERPRINT.test(v.operation_fingerprint) &&
    optional(v.expires_at, isString) &&
    typeof v.user_only === 'boolean' &&
    oneOf(POLICY_HINTS)(v.policy_hint);
}

/** The original input of a card (`approval_reveal`), unredacted: keep it in component state only. Mirrors `ApprovalRevealView`; fixture approval_reveal.json. */
export interface ApprovalReveal {
  command?: string;
  locations: string[];
}

export function isApprovalReveal(v: unknown): v is ApprovalReveal {
  return isObj(v) && optional(v.command, isString) &&
    Array.isArray(v.locations) && v.locations.every(isString);
}

/**
 * Characters the command box and agent text show as a visible `⟨U+XXXX⟩` (#149 reviews): control,
 * format (bidi controls included), line/paragraph separators, default-ignorable characters
 * (variation selectors, Hangul fillers, …), private use (the redactor's reserved placeholders),
 * U+FFFD (what the backend shows for them), the blank braille pattern and every space but U+0020.
 * `\r\n` first so a Windows line end stays one.
 */
const INVISIBLE = /\r\n|[\p{Cc}\p{Cf}\p{Zl}\p{Zp}\p{Default_Ignorable_Code_Point}\p{Co}�⠀ᅟᅠㅤﾠ]|(?! )\p{Zs}/gu;
/** Right-to-left scripts (Hebrew, Arabic, Syriac, Thaana, NKo, … and their presentation forms): they reorder text without any control character, so the card warns. */
const RTL = /[֐-ࣿיִ-﷿ﹰ-﻾\u{10800}-\u{10FFF}\u{1E800}-\u{1EFFF}]/u;

const mark = (c: string) => `⟨U+${(c.codePointAt(0) ?? 0).toString(16).toUpperCase().padStart(4, '0')}⟩`;

/** The backend's own truncation marker: its `…` is not a look-alike the user must be warned about. */
const CUT_MARKER = /…\[truncated [0-9]+ chars\]/g;

/**
 * Text that runs looks like other text (#149 round 3 review): a full-width or compatibility
 * character (`＃`, `；`, `｜`, …) reads as the ASCII one it normalizes to under NFKC.
 */
const looksAlike = (text: string) => {
  const rest = text.replace(CUT_MARKER, '');
  return rest.normalize('NFKC') !== rest;
};

/**
 * The command box text (#149 review B2, Trojan Source): line breaks (`\n`, `\r\n`) and tabs stay;
 * every other {@link INVISIBLE} character becomes a visible `⟨U+XXXX⟩`, so nothing can hide in
 * what the box shows. `hidden` says whether any was replaced, the text holds right-to-left
 * characters or (unless `lookAlike` is false: an agent title in Chinese has full-width
 * punctuation) characters that NFKC changes. The card warns then.
 */
export function visibleCommand(text: string, lookAlike = true): { text: string; hidden: boolean } {
  let hidden = RTL.test(text) || (lookAlike && looksAlike(text));
  const out = text.replace(INVISIBLE, c => {
    if (c === '\n' || c === '\t' || c === '\r\n') return c;
    hidden = true;
    return mark(c);
  });
  return { text: out, hidden };
}

/**
 * Agent text on one line (ADR-0002 PRL-8): every line break becomes ⏎, a tab a space, and every
 * other {@link INVISIBLE} character the same visible mark as in the command box, so it cannot
 * draw lines of its own on a card or hide anything. `hidden` as {@link visibleCommand}; line
 * breaks and tabs do not count.
 */
export function singleLine(text: string, lookAlike = true): { text: string; hidden: boolean } {
  return visibleCommand(text.replace(/\r\n|[\n\r\v\f\p{Zl}\p{Zp}]/gu, '⏎').replace(/\t/g, ' '), lookAlike);
}

/**
 * Look-alike → the ASCII character it passes for. Mirror of `CONFUSABLES` in
 * crates/agentdock-orchestrator/src/lookalike.rs; both equal marker_lookalikes.json `confusables` as sets.
 */
export const MARKER_CONFUSABLES: Readonly<Record<string, string>> = Object.fromEntries([
  ['\u{0131}', 'i'], ['\u{0251}', 'a'], ['\u{0261}', 'g'], ['\u{0274}', 'n'], ['\u{0280}', 'r'], ['\u{1D00}', 'a'], ['\u{1D04}', 'c'], ['\u{1D05}', 'd'], ['\u{1D07}', 'e'], ['\u{1D1B}', 't'], ['\u{1D1C}', 'u'],
  ['\u{1D2C}', 'a'], ['\u{1D30}', 'd'], ['\u{1D31}', 'e'], ['\u{1D3A}', 'n'], ['\u{1D3F}', 'r'], ['\u{1D40}', 't'], ['\u{1D41}', 'u'], ['\u{1D43}', 'a'], ['\u{1D48}', 'd'], ['\u{1D49}', 'e'], ['\u{1D57}', 't'], ['\u{1D58}', 'u'], ['\u{207F}', 'n'], ['\u{02B3}', 'r'], ['\u{1D9C}', 'c'], ['\u{2090}', 'a'], ['\u{2091}', 'e'], ['\u{209C}', 't'], ['\u{2099}', 'n'], ['\u{1D63}', 'r'], ['\u{1D64}', 'u'],
  ['\u{2102}', 'c'], ['\u{212D}', 'c'], ['\u{2145}', 'd'], ['\u{2146}', 'd'], ['\u{2147}', 'e'], ['\u{212F}', 'e'], ['\u{2130}', 'e'], ['\u{211B}', 'r'], ['\u{211C}', 'r'], ['\u{211D}', 'r'], ['\u{2115}', 'n'], ['\u{2148}', 'i'], ['\u{2110}', 'i'], ['\u{2111}', 'i'], ['\u{2160}', 'i'], ['\u{2170}', 'i'], ['\u{216D}', 'c'], ['\u{217D}', 'c'], ['\u{216E}', 'd'], ['\u{217E}', 'd'], ['\u{216F}', 'm'], ['\u{217F}', 'm'],
  ['\u{0410}', 'a'], ['\u{0430}', 'a'], ['\u{0412}', 'b'], ['\u{0432}', 'b'], ['\u{0415}', 'e'], ['\u{0435}', 'e'], ['\u{0401}', 'e'], ['\u{0451}', 'e'], ['\u{041A}', 'k'], ['\u{043A}', 'k'], ['\u{041C}', 'm'], ['\u{043C}', 'm'], ['\u{041D}', 'h'], ['\u{043D}', 'h'], ['\u{041E}', 'o'], ['\u{043E}', 'o'], ['\u{0420}', 'p'], ['\u{0440}', 'p'], ['\u{0421}', 'c'], ['\u{0441}', 'c'], ['\u{0422}', 't'], ['\u{0442}', 't'], ['\u{0423}', 'y'], ['\u{0443}', 'y'], ['\u{0425}', 'x'], ['\u{0445}', 'x'], ['\u{0405}', 's'], ['\u{0455}', 's'], ['\u{0406}', 'i'], ['\u{0456}', 'i'], ['\u{0408}', 'j'], ['\u{0458}', 'j'], ['\u{0500}', 'd'], ['\u{0501}', 'd'], ['\u{043F}', 'n'], ['\u{04BA}', 'h'], ['\u{04BB}', 'h'], ['\u{0433}', 'r'], ['\u{051B}', 'q'], ['\u{051D}', 'w'],
  ['\u{0391}', 'a'], ['\u{03B1}', 'a'], ['\u{0392}', 'b'], ['\u{0395}', 'e'], ['\u{03B5}', 'e'], ['\u{0396}', 'z'], ['\u{0397}', 'h'], ['\u{0399}', 'i'], ['\u{03B9}', 'i'], ['\u{039A}', 'k'], ['\u{03BA}', 'k'], ['\u{039C}', 'm'], ['\u{039D}', 'n'], ['\u{03BD}', 'v'], ['\u{039F}', 'o'], ['\u{03BF}', 'o'], ['\u{03A1}', 'p'], ['\u{03C1}', 'p'], ['\u{03A4}', 't'], ['\u{03C4}', 't'], ['\u{03A5}', 'y'], ['\u{03C5}', 'u'], ['\u{03A7}', 'x'], ['\u{03C7}', 'x'], ['\u{03F2}', 'c'], ['\u{03F9}', 'c'], ['\u{03F3}', 'j'],
  ['\u{0555}', 'o'], ['\u{0585}', 'o'], ['\u{0578}', 'n'], ['\u{054D}', 'u'], ['\u{057D}', 'u'], ['\u{0570}', 'h'],
  ['\u{13AA}', 'a'], ['\u{13DF}', 'c'], ['\u{13A0}', 'd'], ['\u{13AC}', 'e'], ['\u{13A1}', 'r'], ['\u{13A2}', 't'], ['\u{13BB}', 'h'], ['\u{13E6}', 'k'], ['\u{13B7}', 'm'], ['\u{13E2}', 'p'], ['\u{13DA}', 's'], ['\u{13D9}', 'v'], ['\u{13B3}', 'w'], ['\u{13C3}', 'z'],
  ['\u{A4EE}', 'a'], ['\u{A4DA}', 'c'], ['\u{A4D3}', 'd'], ['\u{A4F0}', 'e'], ['\u{A4E3}', 'r'], ['\u{A4D4}', 't'], ['\u{A4F4}', 'u'], ['\u{A4E0}', 'n'],
  ['\u{2045}', '['], ['\u{2772}', '['], ['\u{27E6}', '['], ['\u{3010}', '['], ['\u{3014}', '['], ['\u{3016}', '['], ['\u{3018}', '['], ['\u{301A}', '['], ['\u{FE47}', '['], ['\u{FE5D}', '['], ['\u{298B}', '['],
  ['\u{2236}', ':'], ['\u{02D0}', ':'], ['\u{A789}', ':'], ['\u{02F8}', ':'], ['\u{05C3}', ':'], ['\u{0589}', ':'], ['\u{16EC}', ':'], ['\u{FE30}', ':'], ['\u{FE55}', ':'], ['\u{FE13}', ':'], ['\u{0703}', ':'], ['\u{0704}', ':'],
]);

const IGNORED = /[\p{Default_Ignorable_Code_Point}\p{Mn}\p{Me}]/gu;
const strip = (text: string) => text.replace(IGNORED, '');
const confuse = (text: string) => Array.from(text, c => MARKER_CONFUSABLES[c] ?? c).join('');
const ALPHABETIC = /\p{Alphabetic}/u;

/** A bracket (or a look-alike of one) followed by a word mixing ASCII and other letters: a look-alike the table does not know. */
function mixedWordAfterBracket(text: string): boolean {
  const chars = Array.from(text);
  return chars.some((c, i) => {
    if (c !== '[' && MARKER_CONFUSABLES[c] !== '[') return false;
    let ascii = false;
    let other = false;
    for (let j = i + 1; j < chars.length && ALPHABETIC.test(chars[j]); j++) {
      if (/[A-Za-z]/.test(chars[j])) ascii = true; else other = true;
    }
    return ascii && other;
  });
}

/**
 * Text the agent sent that reads like a redaction or truncation marker of the backend (#149 rounds 3
 * and 4): a reserved placeholder, or `[REDACTED`, `[truncated`, `REDACTED:` or `truncated <digit>`
 * after removing invisible characters and combining marks, NFKC and the look-alike table. Display only:
 * the backend (`lookalike.rs`) decides that approving needs a reveal; the card only explains it.
 */
export function looksLikeMarker(text: string): boolean {
  if (/[]/u.test(text)) return true;
  if (mixedWordAfterBracket(strip(strip(text).normalize('NFKC')))) return true;
  const skeleton = strip(confuse(strip(confuse(strip(text)).normalize('NFKC'))))
    .replace(/[A-Z]/g, c => c.toLowerCase());
  return skeleton.includes('[redacted') || skeleton.includes('[truncated') || skeleton.includes('redacted:') ||
    /truncated *[0-9]/.test(skeleton);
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

/** The original input of a card that hid part of it; the backend records the reveal (approving needs it). */
export async function approvalReveal(
  taskId: string, approvalId: string,
): Promise<{ ok: true; value: ApprovalReveal } | { ok: false; error: ResolveError }> {
  requireTauri('approval_reveal');
  let result: unknown;
  try {
    result = await invoke('approval_reveal', { taskId, approvalId });
  } catch (err) {
    const code = ipcErrorCode(err);
    if ((RESOLVE_ERRORS as readonly unknown[]).includes(code)) return { ok: false, error: code as ResolveError };
    throw err;
  }
  if (!isApprovalReveal(result)) throw new Error('approval_reveal returned an unexpected shape');
  return { ok: true, value: result };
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
