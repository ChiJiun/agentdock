import { invoke } from '@tauri-apps/api/core';
import { isTauri } from './commands';
import { CHECK_STATES, OPERATION_KINDS, TASK_STATES, type CheckState, type OperationKind, type TaskState } from './contract';
import { isPullRequestUrl } from './publish';

// PR and CI phase status and commands (P8-4). `PrCiStatusView` in the orchestrator and `src-tauri/src/commands/ci.rs` are
// the authority; `ci.test.ts` compares the arrays here with `src-tauri/tests/fixtures/ipc/pr_status_view.json`.

/** IPC-only: `PublishBlocker`, why the task has not entered `ci`. `git_hub_unavailable` is what serde makes of `GitHubUnavailable`. */
export const PUBLISH_BLOCKER_KINDS = [
  'not_pushed_this_round', 'no_pr', 'unreconciled_operation', 'pr_not_open', 'pr_is_draft', 'pr_head_mismatch',
  'pr_other_repository', 'git_hub_unavailable',
] as const;
type PlainBlockerKind = Exclude<typeof PUBLISH_BLOCKER_KINDS[number], 'unreconciled_operation' | 'pr_head_mismatch'>;
export type PublishBlocker =
  | { kind: PlainBlockerKind }
  | { kind: 'unreconciled_operation'; operation_id: string }
  | { kind: 'pr_head_mismatch'; expected: string; found: string };

/** IPC-only: `CiStatus`. */
export const CI_STATUS_KINDS = ['pending', 'success', 'failure', 'no_checks', 'head_changed', 'unavailable'] as const;
export type CiStatus =
  | { kind: 'pending' | 'success' | 'no_checks' }
  /** Names of the checks that ended without passing; the workflow file decides them (untrusted text). */
  | { kind: 'failure'; failed: string[] }
  /** `found` is empty when the new head could not be read. */
  | { kind: 'head_changed'; expected: string; found: string }
  | { kind: 'unavailable'; consecutive_failures: number };

/** IPC-only: `CiWatchState`. Before `polling`, `CiStatus` is not an answer of GitHub: `no_checks` then means "not read yet". */
export const CI_WATCH_STATES = ['none', 'starting', 'polling', 'stopped'] as const;
export type CiWatchState = typeof CI_WATCH_STATES[number];

/** IPC-only: `ActionActor`. */
export const ACTION_ACTORS = ['user', 'integration', 'orchestrator'] as const;
/** IPC-only: `ActionReason`. */
export const ACTION_REASONS = [
  'wrong_state', 'publish_blocked', 'not_evaluated', 'ci_pending', 'ci_failed', 'no_checks', 'head_changed', 'ci_unavailable',
  'earlier_failure',
] as const;
export type ActionReason = typeof ACTION_REASONS[number];

/** How the commands here reject. The codes are `TASK_ERROR_CODES`; `reason` comes with `ci_not_accepted` only. */
export interface CiIpcError { code: string; message: string; reason?: ActionReason; }

export interface ActionView { actor: typeof ACTION_ACTORS[number]; available: boolean; reason: ActionReason | null; }

/** `name` and `url` come from GitHub: plain text. `url` may have any scheme; only an `https:` one may ever become a link. */
export interface CiCheckView { name: string; state: CheckState; exit_code: number | null; url: string | null; }

export type PrCiPhase =
  | { kind: 'outside' | 'completed' }
  /** `blockers: null`: not checked yet, which is not a pass. */
  | { kind: 'pr'; blockers: PublishBlocker[] | null }
  | { kind: 'ci'; status: CiStatus; checks: CiCheckView[] };

/** IPC-only: the `OperationState`s of an operation that has no certain result yet. */
export const OPEN_OPERATION_STATES = ['recorded', 'started', 'outcome_unknown'] as const;
export interface OpenOperation { operation_id: string; kind: OperationKind; state: typeof OPEN_OPERATION_STATES[number]; }

export interface PrCiStatusView {
  /** The task's own state: `awaiting_approval` while `phase` is still `pr` or `ci`. */
  task_state: TaskState;
  phase: PrCiPhase;
  actions: { publish: ActionView; repair: ActionView; accept: ActionView };
  /** The pull request recorded in any round. */
  pull_request: { number: number; url: string } | null;
  /** The commit pushed in this round. */
  pushed_sha: string | null;
  open_operations: OpenOperation[];
  /** Whether `taskFailPr` would be accepted now. */
  can_give_up: boolean;
  ci_watch: CiWatchState;
}

type Fields = Record<string, unknown>;

function isObj(v: unknown): v is Fields {
  return typeof v === 'object' && v !== null && !Array.isArray(v);
}

function oneOf<T extends string>(list: readonly T[], v: unknown): v is T {
  return typeof v === 'string' && (list as readonly string[]).includes(v);
}

const isString = (v: unknown): v is string => typeof v === 'string';

function isBlocker(v: unknown): v is PublishBlocker {
  if (!isObj(v) || !oneOf(PUBLISH_BLOCKER_KINDS, v.kind)) return false;
  if (v.kind === 'unreconciled_operation') return isString(v.operation_id);
  return v.kind !== 'pr_head_mismatch' || (isString(v.expected) && isString(v.found));
}

function isCiStatus(v: unknown): v is CiStatus {
  if (!isObj(v) || !oneOf(CI_STATUS_KINDS, v.kind)) return false;
  switch (v.kind) {
    case 'failure': return Array.isArray(v.failed) && v.failed.every(isString);
    case 'head_changed': return isString(v.expected) && isString(v.found);
    case 'unavailable': return Number.isSafeInteger(v.consecutive_failures) && (v.consecutive_failures as number) >= 0;
    default: return true;
  }
}

function isCiCheck(v: unknown): v is CiCheckView {
  return isObj(v) && isString(v.name) && oneOf(CHECK_STATES, v.state) &&
    (v.exit_code === null || Number.isSafeInteger(v.exit_code)) && (v.url === null || isString(v.url));
}

function isPhase(v: unknown): v is PrCiPhase {
  if (!isObj(v)) return false;
  switch (v.kind) {
    case 'outside': case 'completed': return true;
    case 'pr': return v.blockers === null || (Array.isArray(v.blockers) && v.blockers.every(isBlocker));
    case 'ci': return isCiStatus(v.status) && Array.isArray(v.checks) && v.checks.every(isCiCheck);
    default: return false;
  }
}

function isAction(v: unknown): v is ActionView {
  return isObj(v) && oneOf(ACTION_ACTORS, v.actor) &&
    (v.available === true ? v.reason === null : v.available === false && oneOf(ACTION_REASONS, v.reason));
}

function isOpenOperation(v: unknown): v is OpenOperation {
  return isObj(v) && isString(v.operation_id) && oneOf(OPERATION_KINDS, v.kind) && oneOf(OPEN_OPERATION_STATES, v.state);
}

export function isPrCiStatusView(v: unknown): v is PrCiStatusView {
  if (!isObj(v)) return false;
  const { actions: a, pull_request: pr } = v;
  return oneOf(TASK_STATES, v.task_state) && isPhase(v.phase) &&
    isObj(a) && isAction(a.publish) && isAction(a.repair) && isAction(a.accept) &&
    (pr === null || (isObj(pr) && isPullRequestUrl(pr.url, pr.number))) &&
    (v.pushed_sha === null || (isString(v.pushed_sha) && v.pushed_sha !== '')) &&
    Array.isArray(v.open_operations) && v.open_operations.every(isOpenOperation) &&
    typeof v.can_give_up === 'boolean' && oneOf(CI_WATCH_STATES, v.ci_watch);
}

function requireTauri(command: string): void {
  if (!isTauri()) throw new Error(`${command} unavailable: not running inside Tauri`);
}

async function statusOf(command: string, taskId: string): Promise<PrCiStatusView> {
  requireTauri(command);
  const result: unknown = await invoke(command, { taskId });
  if (!isPrCiStatusView(result)) throw new Error(`${command} returned an unexpected shape`);
  return result;
}

/** What the store and the CI watcher know now; never waits for GitHub. */
export function taskPrStatus(taskId: string): Promise<PrCiStatusView> {
  return statusOf('task_pr_status', taskId);
}

/** "Check again": reads GitHub now. In `pr` it moves the task to `ci` when nothing blocks that; in `ci` it polls the checks. */
export function taskPrCheck(taskId: string): Promise<PrCiStatusView> {
  return statusOf('task_pr_check', taskId);
}

/** T39: the user accepts a green CI run and the task completes. Nothing is merged. */
export async function taskAcceptCi(taskId: string): Promise<void> {
  requireTauri('task_accept_ci');
  await invoke('task_accept_ci', { taskId });
}

/** T38 on the user's command. `note`: as for `reviewSendBack`. */
export async function taskCiSendBack(taskId: string, note: string): Promise<void> {
  requireTauri('task_ci_send_back');
  await invoke('task_ci_send_back', { taskId, note });
}

/** T36: gives up after a failed push or pull request creation. Offer it only while `can_give_up`. */
export async function taskFailPr(taskId: string): Promise<void> {
  requireTauri('task_fail_pr');
  await invoke('task_fail_pr', { taskId });
}
