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

/** IPC-only: authority = Rust `ReportedEffect` (crates/agentdock-orchestrator/src/reported_changes.rs); approval_values.json `reported_effects`. */
export const REPORTED_EFFECTS = ['new_file', 'emptied', 'edited', 'no_text', 'not_reported'] as const;
export type ReportedEffect = typeof REPORTED_EFFECTS[number];

/** P4-4 §5: poll while a task is shown (P8-2 replaces this with the event subscription). */
export const APPROVALS_POLL_MS = 1000;

/**
 * IPC-only: authority = Rust `Segment` (crates/agentdock-orchestrator/src/card_text.rs); approval_values.json
 * `segments` holds one of each. Text is the input's own and is always shown as text; `redacted` and `truncated`
 * are markers AgentDock wrote and are shown as elements no text can imitate (#176 round 2 review).
 */
export type Segment =
  | { kind: 'text'; text: string }
  | { kind: 'redacted'; rule: string }
  | { kind: 'truncated'; omitted: number };

/** Rules of the backend's redactor (`RedactionRule::as_str`, agentdock-core redact.rs) a marker names; `truncated` is the JSON depth bound, not a rule that hides. Others are drawn with a generic label. */
export const KNOWN_RULES = ['api_key', 'github_token', 'auth_header', 'private_key', 'known_secret', 'home_path'] as const;
export type KnownRule = typeof KNOWN_RULES[number];
export const isKnownRule = (rule: string): rule is KnownRule => (KNOWN_RULES as readonly string[]).includes(rule);
/** The depth bound's rule name: a cut, not a redaction. */
export const DEPTH_RULE = 'truncated';

/** A rule hid input here. Fails closed: a rule this build does not know hides too (only the depth bound does not). */
export const segmentHides = (s: Segment): boolean => s.kind === 'redacted' && s.rule !== DEPTH_RULE;
/** The card does not show all of the input here: a length cut or the depth bound. */
export const segmentCuts = (s: Segment): boolean => s.kind === 'truncated' || (s.kind === 'redacted' && s.rule === DEPTH_RULE);

/** One change the agent reported before it asked: its own claim, never verified (#253). */
export interface ReportedChange {
  /** Redacted for display, like a location. */
  path: Segment[];
  effect: ReportedEffect;
  /** The path is one of the request's `locations`, character for character. */
  listed: boolean;
}

export interface ApprovalView {
  approval_id: string;          // apr_ + 26 Crockford chars
  task_id: string;
  source: ApprovalSource;
  classified_kind?: PolicyClass;     // acp_permission only
  operation_kind: string;            // "tool_call" or an OperationKind
  /** Already redacted. ACP: written by the agent, unverified, shown on one line in its own box, never as the command. Host policy: AgentDock's description. */
  title: string;
  /** ACP: the input the backend classified (`rawInput`); host policy: the operation's target. Redacted for display, as segments; absent when the backend has none (never filled from `title`). */
  command?: Segment[];
  /** `command` was cut at the backend's bound. */
  command_truncated: boolean;
  /** A redaction rule replaced part of `command`: the backend refuses to approve (`reveal_required`) until `approval_reveal` ran. */
  command_redacted: boolean;
  /** `toolCall.locations[].path`, redacted for display, as segments. */
  locations: Segment[][];
  /** Like `command_redacted`, for a location or a reported path. */
  locations_redacted: boolean;
  /** Only for a request that shows neither input nor content (Codex): what the agent reported earlier, then the locations it reported nothing for. */
  reported_changes: ReportedChange[];
  /** The agent reported more changes than `reported_changes` lists. */
  reported_more: boolean;
  /** A file change that shows neither input nor content, and nothing was reported either. */
  changes_unseen: boolean;
  /** Text of `command`, a location or a reported path looks like a marker (lookalike.rs): the card warns; approving is not refused for it. */
  marker_lookalike: boolean;
  /** The card cannot show all of what runs (the command, its original or a location was cut, or the request carries content, a location or a number the card cannot show): the backend refuses to approve (`incomplete`); only Deny. */
  incomplete: boolean;
  /** The agent's own review (`_meta.antigravity.autoReview`), redacted: shown as text, never a decision (P3-12). */
  agent_review?: string;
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
/** What the backend writes in `[REDACTED:<rule>]`; an id that does not look like one is bad data. */
const RULE_ID = /^[a-z0-9_]+$/;
const oneOf = (list: readonly unknown[]) => (v: unknown) => list.includes(v);

export function isSegment(v: unknown): v is Segment {
  if (!isObj(v)) return false;
  switch (v.kind) {
    case 'text': return isString(v.text);
    case 'redacted': return isString(v.rule) && RULE_ID.test(v.rule);
    case 'truncated': return Number.isSafeInteger(v.omitted) && (v.omitted as number) >= 0;
    default: return false;
  }
}

const isSegments = (v: unknown): v is Segment[] => Array.isArray(v) && v.every(isSegment);

const isReportedChange = (v: unknown): v is ReportedChange =>
  isObj(v) && isSegments(v.path) && oneOf(REPORTED_EFFECTS)(v.effect) && typeof v.listed === 'boolean';

export function isApprovalView(v: unknown): v is ApprovalView {
  return isObj(v) &&
    isString(v.approval_id) && ID.test(v.approval_id) &&
    isString(v.task_id) && TASK_ID.test(v.task_id) &&
    oneOf(APPROVAL_SOURCES)(v.source) &&
    optional(v.classified_kind, oneOf(POLICY_CLASSES)) &&
    isString(v.operation_kind) && isString(v.title) &&
    optional(v.command, isSegments) &&
    typeof v.command_truncated === 'boolean' &&
    typeof v.command_redacted === 'boolean' &&
    Array.isArray(v.locations) && v.locations.every(isSegments) &&
    typeof v.locations_redacted === 'boolean' &&
    Array.isArray(v.reported_changes) && v.reported_changes.every(isReportedChange) &&
    typeof v.reported_more === 'boolean' &&
    typeof v.changes_unseen === 'boolean' &&
    typeof v.marker_lookalike === 'boolean' &&
    typeof v.incomplete === 'boolean' &&
    optional(v.agent_review, isString) &&
    isString(v.operation_fingerprint) && FINGERPRINT.test(v.operation_fingerprint) &&
    optional(v.expires_at, isString) &&
    typeof v.user_only === 'boolean' &&
    oneOf(POLICY_HINTS)(v.policy_hint);
}

/** The original input of a card (`approval_reveal`), unredacted: keep it in component state only. Mirrors `ApprovalRevealView`; fixture approval_reveal.json. */
export interface ApprovalReveal {
  command?: string;
  locations: string[];
  /** The paths of `ApprovalView.reported_changes`, in the same order. */
  reported: string[];
}

export function isApprovalReveal(v: unknown): v is ApprovalReveal {
  return isObj(v) && optional(v.command, isString) &&
    Array.isArray(v.locations) && v.locations.every(isString) &&
    Array.isArray(v.reported) && v.reported.every(isString);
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

/**
 * Text that runs looks like other text (#149 round 3 review): a full-width or compatibility
 * character (`＃`, `；`, `｜`, …) reads as the ASCII one it normalizes to under NFKC.
 */
const looksAlike = (text: string) => text.normalize('NFKC') !== text;

/**
 * Chinese and Japanese punctuation that NFKC changes. Each reads as one of `,;:!?()` or `...`, which never
 * warn, so none can fake a quote, an arrow or a path that ASCII could not. No character that starts a comment, a
 * pipe, a redirection, a variable or a path (`＃｜＆＞＜＄～－／＼＝＠．`) belongs here. A combining character
 * may draw a mark into another one.
 */
const SENTENCE_MARK = /[，；：！？（）…](?!\p{M})/gu;
const CJK = /[\p{Script=Han}\p{Script=Hiragana}\p{Script=Katakana}]/u;
/**
 * The `…` that `Creation::target` (publish_pr.rs, `CARD_TITLE_CHARS`) puts after the first 80 characters of a
 * longer PR title. Counted from the start, so no quote or `…` in the title can pass for it.
 */
const CUT_TITLE = /^(create (?:draft )?PR "[^]{80})…(?=" )/u;

/**
 * {@link looksAlike} for text that never runs: in a sentence with Chinese or Japanese text its
 * punctuation does not count, everything else does. `、` stands in for a mark, so its neighbours
 * cannot compose.
 */
function sentenceLooksAlike(text: string): boolean {
  const sentence = text.replace(CUT_TITLE, '$1');
  return looksAlike(CJK.test(sentence) ? sentence.replace(SENTENCE_MARK, '、') : sentence);
}

/** The `description` member of the canonical JSON of a host-policy target. A quote inside a JSON string is escaped, so no value can contain this. */
const TARGET_DESCRIPTION = /"description":"((?:[^"\\]|\\.)*)"/u;

/**
 * Which look-alikes {@link visibleCommand} reports: `true` all of them (what runs, and paths);
 * `'sentence'` not the punctuation of a Chinese or Japanese sentence (AgentDock's description, which
 * holds a PR title); `'target'` the same for the `description` of a host-policy target only, its
 * identity fields as `true`; `false` none.
 */
export type LookAlikeCheck = boolean | 'sentence' | 'target';

function hasLookAlike(text: string, check: LookAlikeCheck): boolean {
  switch (check) {
    case false: return false;
    case true: return looksAlike(text);
    case 'sentence': return sentenceLooksAlike(text);
    case 'target': {
      const description = TARGET_DESCRIPTION.exec(text)?.[1] ?? '';
      return sentenceLooksAlike(description.replace(/\\(["\\])/g, '$1')) || looksAlike(text.replace(TARGET_DESCRIPTION, ''));
    }
  }
}

/**
 * The command box text (#149 review B2, Trojan Source): line breaks (`\n`, `\r\n`) and tabs stay;
 * every other {@link INVISIBLE} character becomes a visible `⟨U+XXXX⟩`, so nothing can hide in
 * what the box shows. `hidden` says whether any was replaced, the text holds right-to-left
 * characters or look-alikes that `lookAlike` reports. The card warns then.
 */
export function visibleCommand(text: string, lookAlike: LookAlikeCheck = true): { text: string; hidden: boolean } {
  let hidden = RTL.test(text) || hasLookAlike(text, lookAlike);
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
export function singleLine(text: string, lookAlike: LookAlikeCheck = true): { text: string; hidden: boolean } {
  return visibleCommand(text.replace(/\r\n|[\n\r\v\f\p{Zl}\p{Zp}]/gu, '⏎').replace(/\t/g, ' '), lookAlike);
}

// not IPC: look-alike table and CJK ranges shared with lookalike.rs through marker_lookalikes.json
/**
 * CJK characters and symbols → the letter of `redacted` / `truncated` they pass for. Mirror of `CONFUSABLES`
 * in crates/agentdock-orchestrator/src/lookalike.rs; both equal marker_lookalikes.json `confusables` as sets.
 */
export const MARKER_CONFUSABLES: Readonly<Record<string, string>> = Object.fromEntries([
  ['\u{5C3A}', 'r'],
  ['\u{4E47}', 'e'], ['\u{30E8}', 'e'], ['\u{314C}', 'e'], ['\u{22FF}', 'e'], ['\u{2208}', 'e'], ['\u{20AC}', 'e'],
  ['\u{5200}', 'd'],
  ['\u{5342}', 'a'], ['\u{4E39}', 'a'], ['\u{30E0}', 'a'], ['\u{2206}', 'a'], ['\u{237A}', 'a'],
  ['\u{531A}', 'c'], ['\u{3108}', 'c'], ['\u{3137}', 'c'], ['\u{2282}', 'c'], ['\u{2201}', 'c'], ['\u{00A2}', 'c'],
  ['\u{3112}', 't'], ['\u{4E05}', 't'], ['\u{4E03}', 't'], ['\u{22A4}', 't'], ['\u{252C}', 't'], ['\u{2020}', 't'],
  ['\u{51F5}', 'u'], ['\u{3129}', 'u'], ['\u{222A}', 'u'], ['\u{2294}', 'u'],
  ['\u{51E0}', 'n'], ['\u{5182}', 'n'], ['\u{2229}', 'n'], ['\u{2293}', 'n'],
]);

/** Code point ranges whose letters earn credit only through the table. Mirror of `CJK` in lookalike.rs. */
export const MARKER_CJK: ReadonlyArray<readonly [number, number]> = [
  [0x1100, 0x11FF], [0x3000, 0x9FFF], [0xA960, 0xA97F], [0xAC00, 0xD7FF], [0xF900, 0xFAFF],
  [0xFF66, 0xFFDC], [0x1B000, 0x1B2FF], [0x20000, 0x3FFFF],
];

const MARKER_WORDS = ['redacted', 'truncated', 'detcader', 'detacnurt'];
export const MARKER_CREDIT = 4;
const ALPHABETIC = /^\p{Alphabetic}$/u;
const ASCII_LETTER = /^[A-Za-z]$/;
const isAscii = (c: string) => c.codePointAt(0)! < 0x80;

/** How a character may stand for a letter of a marker word: lookalike.rs `Glyph`, same rules. */
type Glyph = { kind: 'letter' | 'marked'; letter: string } | { kind: 'skip' } | { kind: 'other'; letter: boolean; reads?: string };

function glyphOf(chars: string[], i: number): Glyph {
  const c = chars[i];
  if (ASCII_LETTER.test(c)) {
    const next = chars[i + 1];
    return { kind: next !== undefined && !isAscii(next) ? 'marked' : 'letter', letter: c.toLowerCase() };
  }
  if (isAscii(c)) return { kind: 'skip' };
  const cp = c.codePointAt(0)!;
  const cjk = MARKER_CJK.some(([lo, hi]) => cp >= lo && cp <= hi);
  return { kind: 'other', letter: ALPHABETIC.test(c) && !cjk, reads: MARKER_CONFUSABLES[c] };
}

function credit(g: Glyph, letter: string): number | undefined {
  switch (g.kind) {
    case 'letter': return g.letter === letter ? 1 : undefined;
    case 'marked': return g.letter === letter ? 1 : 0;
    case 'skip': return undefined;
    case 'other': return g.letter || g.reads === letter ? 1 : 0;
  }
}

function spells(glyphs: Glyph[], word: string): boolean {
  const n = word.length;
  let best: (number | undefined)[] = new Array(n + 1).fill(undefined);
  for (const g of glyphs) {
    const next: (number | undefined)[] = new Array(n + 1).fill(undefined);
    if (g.kind === 'skip' || g.kind === 'other') for (let j = 1; j < n; j++) next[j] = best[j];
    for (let j = 0; j < n; j++) {
      const have = j === 0 ? 0 : best[j];
      const k = credit(g, word[j]);
      if (have !== undefined && k !== undefined && (next[j + 1] === undefined || next[j + 1]! < have + k)) next[j + 1] = have + k;
    }
    if ((next[n] ?? -1) >= MARKER_CREDIT) return true;
    best = next;
  }
  return false;
}

/**
 * Text the agent sent that reads like a redaction or truncation marker of the backend: a reserved placeholder,
 * or `redacted` / `truncated` (or either reversed) spelt with look-alikes, marks or punctuation between the letters
 * (#149 round 4, #176 round 1; the rules are in lookalike.rs). The same algorithm as the backend, which sends its
 * result as `marker_lookalike`; here it explains the revealed original. A warning only: approving reads the backend's
 * marker segments (#176 round 2), so marker_lookalikes.json keeps both sides equal, not complete.
 */
export function looksLikeMarker(text: string): boolean {
  if (/[\u{E000}\u{E001}]/u.test(text)) return true;
  const chars = Array.from(text);
  const glyphs = chars.map((_, i) => glyphOf(chars, i));
  return MARKER_WORDS.some(word => spells(glyphs, word));
}

/**
 * Agent text that spells what a marker box of the card says (#176 round 3 review): `hidden: …`, `cut: …`,
 * `已遮蔽`, `已截斷` (the label of every {@link Marker} in both languages starts with one of them). Compared
 * after NFKC, without spaces, case or invisible characters, so full-width forms and padding do not hide it.
 * A warning only; plain agent text can match by chance, which is the safe side.
 */
const CHIP_LABEL = /(?:hidden|cut)[:：]|已遮蔽|已截斷/u;
export function looksLikeChipLabel(text: string): boolean {
  return CHIP_LABEL.test(text.normalize('NFKC').replace(/[\s\p{Cf}\p{Mn}]/gu, '').toLowerCase());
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
