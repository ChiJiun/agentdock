import type { ActionView, CiCheckView, CiStatus, OpenOperation, PrCiStatusView, PublishBlocker } from '../ipc/ci';

// Stand-in for `src-tauri/tests/fixtures/ipc/pr_status_view.json`: the P8-4 PR that adds the commands replaces it.

export const PUSHED_SHA = 'a'.repeat(40);
export const PULL_REQUEST = { number: 12, url: 'https://github.com/o/r/pull/12' };

export const BLOCKERS: PublishBlocker[] = [
  { kind: 'not_pushed_this_round' },
  { kind: 'no_pr' },
  { kind: 'unreconciled_operation', operation_id: 'op_1' },
  { kind: 'pr_not_open' },
  { kind: 'pr_is_draft' },
  { kind: 'pr_head_mismatch', expected: PUSHED_SHA, found: 'b'.repeat(40) },
  { kind: 'pr_other_repository' },
  { kind: 'git_hub_unavailable' },
];

export const CI_STATUSES: CiStatus[] = [
  { kind: 'pending' },
  { kind: 'success' },
  { kind: 'failure', failed: ['CI / build', 'lint'] },
  { kind: 'no_checks' },
  { kind: 'head_changed', expected: PUSHED_SHA, found: 'c'.repeat(40) },
  { kind: 'unavailable', consecutive_failures: 3 },
];

export const CI_CHECK: CiCheckView = {
  name: 'CI / build', state: 'passed', exit_code: null, url: 'https://github.com/o/r/actions/runs/1/job/2',
};

const refused = (actor: ActionView['actor'], reason: ActionView['reason'] = 'wrong_state'): ActionView => ({ actor, available: false, reason });

/** A task that has just entered `pr`. */
export const PR_VIEW: PrCiStatusView = {
  task_state: 'pr',
  phase: { kind: 'pr', blockers: null },
  actions: { publish: refused('integration', 'not_evaluated'), repair: refused('orchestrator'), accept: refused('user') },
  pull_request: null,
  pushed_sha: null,
  open_operations: [],
  can_give_up: false,
  ci_watch: 'none',
};

export function ciView(status: CiStatus, extra: Partial<PrCiStatusView> = {}): PrCiStatusView {
  const accept: ActionView = status.kind === 'success' ? { actor: 'user', available: true, reason: null } : refused('user', 'ci_pending');
  return {
    ...PR_VIEW,
    task_state: 'ci',
    phase: { kind: 'ci', status, checks: [CI_CHECK] },
    actions: { ...PR_VIEW.actions, publish: refused('integration'), accept },
    pull_request: PULL_REQUEST,
    pushed_sha: PUSHED_SHA,
    ci_watch: 'polling',
    ...extra,
  };
}

export const operation = (kind: OpenOperation['kind'], state: OpenOperation['state'], id = 'op_1'): OpenOperation =>
  ({ operation_id: id, kind, state });
