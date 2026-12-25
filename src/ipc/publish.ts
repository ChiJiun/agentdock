import { invoke } from '@tauri-apps/api/core';
import { isTauri } from './commands';
import { RECONCILE_FINDINGS, TASK_STATES, type ReconcileFinding, type TaskState } from './contract';

// PR phase: push, pull request preview and creation, reconcile (P7-2b-3). The Rust views and codes in
// `src-tauri/src/commands/publish.rs` are the authority; the arrays here are checked against
// `src-tauri/tests/fixtures/ipc/publish_view.json` by `publish.test.ts`.

/** Every code these commands reject with. Text: `publish.error.<code>`, what to do: `publish.fix.<code>`. */
export const PUBLISH_ERROR_CODES = [
  'starting', 'startup_failed', 'task_not_found', 'project_unavailable', 'git_unavailable', 'wrong_task_state',
  'operation_not_found', 'worktree_not_ready', 'worktree_dirty', 'untested_commit', 'no_remote',
  'mirror_remote', 'push_url_differs', 'no_base', 'sensitive_files_in_range', 'unsupported_remote',
  'secret_in_text', 'not_pushed', 'pr_preview_changed', 'origin_changed', 'earlier_pr_unreadable',
  'earlier_pr_elsewhere', 'body_file_failed', 'needs_reconcile', 'pr_base_locked', 'operation_in_progress',
  'committed_without_checkpoint', 'already_pushed', 'not_reconcilable', 'push_rejected', 'gh_failed',
  'approval_denied', 'internal', 'nothing_to_commit', 'sensitive_files', 'bad_message', 'not_task_branch',
  'bad_git_argument', 'push_unconfirmed', 'commit_identity_missing', 'git_timeout', 'git_failed', 'untrusted_repo_config',
  'unsafe_repo_layout', 'submodule_limit', 'gh_not_found', 'gh_timeout', 'gh_bad_response', 'gh_incomplete',
  'gh_head_changed', 'repo_moved', 'bad_pr_text', 'denied_by_policy', 'approval_expired', 'approval_cancelled',
  'guard_rejected', 'outcome_unknown', 'operation_failed', 'result_not_recorded', 'uninterruptible',
] as const;
export type PublishErrorCode = typeof PUBLISH_ERROR_CODES[number];

export const PR_STATES = ['open', 'draft', 'closed', 'merged'] as const;
export type PrState = typeof PR_STATES[number];

/** `already_pushed`: the remote had this commit from an earlier push; nothing was sent, no approval was asked. */
export interface PushView { remote_sha: string; already_pushed: boolean; }

/** What the user wrote. No `base`: the repository's default branch. */
export interface PrText { title: string; body: string; base?: string; draft: boolean; }

/**
 * Exactly what `taskCreatePr` would send. Untrusted text (an agent may have drafted it): show the complete `title` and
 * `body` as plain text, never as rendered Markdown, and make bidirectional and zero-width characters visible.
 */
export interface PrPreview {
  repository: string; head: string; base: string; title: string; body: string; draft: boolean; digest: string;
}

/**
 * `state` is what GitHub answered during the call. A PR recorded earlier can be `closed` or `merged` by now and is still
 * returned; absent means it could not be read (do not show it as open).
 */
export interface PublishedPr { number: number; url: string; state?: PrState; reused_existing: boolean; }

/**
 * For `undeterminable` show `evidence` and let the user decide (contract Rule 7). It is the English text of the event
 * log (a sha, a PR URL, a repository name or a fixed sentence): plain text, not a link.
 */
export interface Reconciliation { finding: ReconcileFinding; evidence: string; }

/** `commit` (only for `sensitive_files_in_range`): the commit that brings the file into the push. */
export interface PublishFile { path: string; commit?: string; }

/** A rejection of these commands. The fields after `code` are only there with some codes (see Rust). */
export interface PublishFailure {
  code: PublishErrorCode;
  taskState?: TaskState;
  files?: PublishFile[];
  /** How many more files there are than `files` lists. */
  filesOmitted?: number;
  branch?: string;
  /** `pr_base_locked`: the only base a new attempt can have. */
  base?: string;
  sha?: string;
}

type Fields = Record<string, unknown>;

function isObject(v: unknown): v is Fields {
  return typeof v === 'object' && v !== null && !Array.isArray(v);
}

function oneOf<T extends string>(values: readonly T[], v: unknown): v is T {
  return (values as readonly unknown[]).includes(v);
}

const isSha = (v: unknown): v is string => typeof v === 'string' && /^[0-9a-f]{40}([0-9a-f]{24})?$/.test(v);

export function isPushView(v: unknown): v is PushView {
  return isObject(v) && isSha(v.remote_sha) && typeof v.already_pushed === 'boolean';
}

export function isPrPreview(v: unknown): v is PrPreview {
  return isObject(v) &&
    ['repository', 'head', 'base', 'title', 'body'].every(key => typeof v[key] === 'string') &&
    typeof v.draft === 'boolean' && typeof v.digest === 'string' && /^[0-9a-f]{64}$/.test(v.digest);
}

/** The URL becomes a link: only `https://github.com/<owner>/<repo>/pull/<number>` of this very number. */
export function isPullRequestUrl(url: unknown, number: unknown): url is string {
  if (!Number.isSafeInteger(number) || typeof url !== 'string') return false;
  const match = /^https:\/\/github\.com\/[A-Za-z0-9_.-]+\/[A-Za-z0-9_.-]+\/pull\/([1-9][0-9]*)$/.exec(url);
  return match !== null && Number(match[1]) === number;
}

export function isPublishedPr(v: unknown): v is PublishedPr {
  return isObject(v) && isPullRequestUrl(v.url, v.number) && typeof v.reused_existing === 'boolean' &&
    (v.state === undefined || oneOf(PR_STATES, v.state));
}

export function isReconciliation(v: unknown): v is Reconciliation {
  return isObject(v) && oneOf(RECONCILE_FINDINGS, v.finding) && typeof v.evidence === 'string';
}

function isPublishFile(v: unknown): v is PublishFile {
  return isObject(v) && typeof v.path === 'string' && (v.commit === undefined || isSha(v.commit));
}

/**
 * The typed form of a rejection, or `undefined` when it is not one of these commands' (then show `publish.error.unknown`).
 * A field with an unexpected value is left out; the code alone is enough to explain the failure.
 */
export function publishFailureOf(err: unknown): PublishFailure | undefined {
  if (!isObject(err) || !oneOf(PUBLISH_ERROR_CODES, err.code)) return undefined;
  const failure: PublishFailure = { code: err.code };
  const data = isObject(err.data) ? err.data : {};
  if (oneOf(TASK_STATES, data.task_state)) failure.taskState = data.task_state;
  if (Array.isArray(data.files) && data.files.every(isPublishFile)) failure.files = data.files;
  if (Number.isSafeInteger(data.files_omitted)) failure.filesOmitted = data.files_omitted as number;
  if (typeof data.branch === 'string') failure.branch = data.branch;
  if (typeof data.base === 'string') failure.base = data.base;
  if (isSha(data.sha)) failure.sha = data.sha;
  return failure;
}

async function call<T>(command: string, args: Fields, valid: (v: unknown) => v is T): Promise<T> {
  if (!isTauri()) throw new Error(`${command} unavailable: not running inside Tauri`);
  const result: unknown = await invoke(command, args);
  if (!valid(result)) throw new Error(`${command} returned an unexpected shape`);
  return result;
}

/** Pushes the task branch. Settles after the user decided the approval card and the push ended: keep the card reachable. */
export function taskPush(taskId: string): Promise<PushView> {
  return call('task_push', { taskId }, isPushView);
}

/** Read-only. Call it, and show its complete title and body, before every `taskCreatePr`. */
export function taskPrPreview(taskId: string, text: PrText): Promise<PrPreview> {
  return call('task_pr_preview', { taskId, ...text }, isPrPreview);
}

/**
 * Creates the pull request the user was shown, after the approval card. `text` is the request `shown` was made from; Rust
 * rejects with `pr_preview_changed` when it (or the repository or default branch) is not what `shown` says, and with
 * `pr_base_locked` (as `taskPrPreview` does) when an earlier attempt into another base has no certain result.
 */
export function taskCreatePr(taskId: string, text: PrText, shown: PrPreview): Promise<PublishedPr> {
  return call('task_create_pr', { taskId, ...text, shownDigest: shown.digest }, isPublishedPr);
}

/** Read-only lookup on GitHub of an operation of the task in `outcome_unknown`. */
export function operationReconcile(taskId: string, operationId: string): Promise<Reconciliation> {
  return call('operation_reconcile', { taskId, operationId }, isReconciliation);
}
