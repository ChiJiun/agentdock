import fixture from '../../src-tauri/tests/fixtures/ipc/pr_status_view.json';
import type { ActionView, CiCheckView, CiStatus, OpenOperation, PrCiStatusView, PublishBlocker } from '../ipc/ci';

// Samples as Rust serializes them (`pr_status_view.json`).

const GREEN = fixture.views.ci as PrCiStatusView;
export const PUSHED_SHA = fixture.views.ci.pushed_sha;
export const PULL_REQUEST = fixture.views.ci.pull_request;
export const BLOCKERS = fixture.publish_blockers as PublishBlocker[];
/** GitHub says green, but the recorded results do not allow an "Accept". */
export const GREEN_NOT_ACCEPTABLE = [fixture.views.ci_green_not_recorded, fixture.views.ci_green_after_a_failure] as PrCiStatusView[];
export const CI_STATUSES = fixture.ci_statuses as CiStatus[];
export const CI_CHECK = fixture.views.ci.phase.checks[0] as CiCheckView;

/** A task that has just entered `pr`. */
export const PR_VIEW = fixture.views.pr as PrCiStatusView;

export function ciView(status: CiStatus, extra: Partial<PrCiStatusView> = {}): PrCiStatusView {
  const accept: ActionView = status.kind === 'success' ? { actor: 'user', available: true, reason: null } : { actor: 'user', available: false, reason: 'ci_pending' };
  return { ...GREEN, phase: { kind: 'ci', status, checks: [CI_CHECK] }, actions: { ...GREEN.actions, accept }, ...extra };
}

export const operation = (kind: OpenOperation['kind'], state: OpenOperation['state'], id = 'op_1'): OpenOperation =>
  ({ operation_id: id, kind, state });
