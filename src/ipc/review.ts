import { invoke } from '@tauri-apps/api/core';
import { isTauri } from './commands';
import { REVIEW_VERDICTS, REVIEW_VERDICT_ERRORS, type ReviewVerdict, type ReviewVerdictError } from './contract';

// Review phase commands (P8-3c, P8-3b). `src-tauri/src/commands/review.rs` and `FindingsView` in
// `crates/agentdock-orchestrator/src/tasks/review_view.rs` are the authority; the types and codes
// here are checked against `src-tauri/tests/fixtures/ipc/findings_view.json` by `review.test.ts`
// (and `REVIEW_ERROR_CODES` by `TaskActions.test.tsx` too).

/** IPC-only: the codes of `review.rs` that the task commands do not already list (`unverified_items` carries `ids`, `reviewer_running` carries `close_failed`). */
export const REVIEW_ERROR_CODES = ['commit_already_pushed', 'no_mergeable_verdict', 'reviewer_running', 'unverified_items'] as const;

/** IPC-only: `ReviewFailureCode`, why a round ended without a usable verdict (findings_view.json `failure_codes`). */
export const REVIEW_FAILURE_CODES = [
  'no_tested_commit', 'prepare_failed', 'launch_failed', 'auth_required', 'turn_timeout', 'not_recorded', 'not_sent_back',
] as const;
export type ReviewFailureCode = typeof REVIEW_FAILURE_CODES[number];

/** One finding, already free of control characters. `file` is a label the reviewer wrote: never open it as a path. */
export interface Finding {
  title: string;
  category: string;
  file: string | null;
  line: number | null;
  detail: string;
}

/** An AI verdict; never an approval (only the user's "Proceed to PR" is one). */
export interface VerdictView {
  verdict: ReviewVerdict;
  /** Non-null exactly when `verdict` is `unparseable`. */
  error: ReviewVerdictError | null;
  head_sha: string;
  /** Of this stay in review, the latest round, and about the tested commit. "Proceed to PR" needs this and `mergeable`. */
  current: boolean;
  blocking: Finding[];
  suggestions: Finding[];
}

/**
 * A reviewer is open: every review command is refused. `close_failed`: only pause or cancel closes it. `closing`: its
 * round is over and it is being closed, so `failure`, and `verdict` if the round recorded one, are that round's own.
 */
export interface ReviewerStatus {
  close_failed: boolean;
  denial_limit: boolean;
  closing: boolean;
}

export interface FindingsView {
  verdict: VerdictView | null;
  reviewer: ReviewerStatus | null;
  /**
   * Why the last round ended without a usable verdict; `detail` is redacted text to show as is, `agent` the label of
   * the agent to sign in to (only with `auth_required`).
   */
  failure: { code: ReviewFailureCode; detail: string | null; agent?: string } | null;
}

function oneOf<T extends string>(list: readonly T[], v: unknown): v is T {
  return typeof v === 'string' && (list as readonly string[]).includes(v);
}

function isObj(v: unknown): v is Record<string, unknown> {
  return typeof v === 'object' && v !== null;
}

function isFinding(v: unknown): v is Finding {
  return isObj(v) && typeof v.title === 'string' && typeof v.category === 'string' &&
    (v.file === null || typeof v.file === 'string') &&
    (v.line === null || (typeof v.line === 'number' && Number.isInteger(v.line) && v.line >= 0)) &&
    typeof v.detail === 'string';
}

function isVerdictView(v: unknown): v is VerdictView {
  if (!isObj(v) || !Array.isArray(v.blocking) || !Array.isArray(v.suggestions)) return false;
  const errorOk = v.verdict === 'unparseable' ? oneOf(REVIEW_VERDICT_ERRORS, v.error) : v.error === null;
  return oneOf(REVIEW_VERDICTS, v.verdict) && errorOk &&
    // A `mergeable` view with blocking findings (or `blocking` without) must never render.
    (v.verdict === 'blocking') === (v.blocking.length > 0) &&
    typeof v.head_sha === 'string' && typeof v.current === 'boolean' &&
    v.blocking.every(isFinding) && v.suggestions.every(isFinding);
}

export function isFindingsView(v: unknown): v is FindingsView {
  if (!isObj(v)) return false;
  const { reviewer: r, failure: f } = v;
  return (v.verdict === null || isVerdictView(v.verdict)) &&
    (r === null || (isObj(r) && typeof r.close_failed === 'boolean' && typeof r.denial_limit === 'boolean' &&
      typeof r.closing === 'boolean')) &&
    (f === null || (isObj(f) && oneOf(REVIEW_FAILURE_CODES, f.code) && (f.detail === null || typeof f.detail === 'string') &&
      (f.agent === undefined || typeof f.agent === 'string')));
}

function requireTauri(command: string): void {
  if (!isTauri()) throw new Error(`${command} unavailable: not running inside Tauri`);
}

/**
 * T29 "Complete without PR". `acknowledgedIds` are the unverified acceptance items the user was shown and ticked
 * (empty when none were shown). Rejects with `{ code: 'unverified_items', ids }` when they differ from the current ones.
 */
export async function reviewAcceptWithoutPr(taskId: string, acknowledgedIds: string[]): Promise<void> {
  requireTauri('review_accept_without_pr');
  await invoke('review_accept_without_pr', { taskId, acknowledgedIds });
}

/** Read it again while `reviewer` is not null: a round that failed announces nothing by itself. */
export async function reviewFindings(taskId: string): Promise<FindingsView> {
  requireTauri('review_findings');
  const result: unknown = await invoke('review_findings', { taskId });
  if (!isFindingsView(result)) throw new Error('review_findings returned an unexpected shape');
  return result;
}

/**
 * T28 "Proceed to PR" (the user's approval). `acknowledgedIds` as for `reviewAcceptWithoutPr`. Rejects with
 * `no_mergeable_verdict`, or `worktree_changed_after_checks` when the worktree is not the tested commit any more.
 */
export async function reviewProceedToPr(taskId: string, acknowledgedIds: string[]): Promise<void> {
  requireTauri('review_proceed_to_pr');
  await invoke('review_proceed_to_pr', { taskId, acknowledgedIds });
}

/** T27 "Send back": `note` (1..=20000 characters, not blank) and the findings go to the implementation agent. */
export async function reviewSendBack(taskId: string, note: string): Promise<void> {
  requireTauri('review_send_back');
  await invoke('review_send_back', { taskId, note });
}

/** "Rerun review": a fresh reviewer. Rejects with `worktree_changed_after_checks` like `reviewProceedToPr`. */
export async function reviewRerun(taskId: string): Promise<void> {
  requireTauri('review_rerun');
  await invoke('review_rerun', { taskId });
}

/** The current unverified ids of an `unverified_items` rejection; `undefined` for any other error. */
export function unverifiedIdsOf(err: unknown): string[] | undefined {
  if (typeof err !== 'object' || err === null) return undefined;
  const { code, ids } = err as { code?: unknown; ids?: unknown };
  if (code !== 'unverified_items' || !Array.isArray(ids) || !ids.every(i => typeof i === 'string')) return undefined;
  return ids as string[];
}
