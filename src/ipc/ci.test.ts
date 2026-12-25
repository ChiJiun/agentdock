import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const tauri = vi.hoisted(() => ({ invoke: vi.fn() }));
vi.mock('@tauri-apps/api/core', () => ({ invoke: tauri.invoke }));

import {
  ACTION_ACTORS, ACTION_REASONS, CI_STATUS_KINDS, CI_WATCH_STATES, OPEN_OPERATION_STATES, PUBLISH_BLOCKER_KINDS,
  isPrCiStatusView, taskAcceptCi, taskCiSendBack, taskFailPr, taskPrCheck, taskPrStatus, type PrCiStatusView,
} from './ci';
import { CHECK_STATES, OPERATION_KINDS } from './contract';
import { TASK_ERROR_CODES } from './tasks';
import fixture from '../../src-tauri/tests/fixtures/ipc/pr_status_view.json';
import { BLOCKERS, CI_CHECK, CI_STATUSES, PR_VIEW, PULL_REQUEST, ciView, operation } from '../testing/prStatus';

const internals = window as unknown as Record<string, unknown>;
const pr = (blockers: unknown) => ({ ...PR_VIEW, phase: { kind: 'pr', blockers } });
const ci = (phase: Record<string, unknown>) => ({ ...ciView({ kind: 'pending' }), phase: { kind: 'ci', status: { kind: 'pending' }, checks: [], ...phase } });
const withActions = (accept: unknown) => ({ ...PR_VIEW, actions: { ...PR_VIEW.actions, accept } });

describe('PR and CI status IPC (P8-4)', () => {
  beforeEach(() => {
    internals.__TAURI_INTERNALS__ = {};
    tauri.invoke.mockReset();
  });
  afterEach(() => {
    delete internals.__TAURI_INTERNALS__;
  });

  it('fixture_matches_every_view_value_and_error', () => {
    for (const [name, view] of Object.entries(fixture.views)) expect(isPrCiStatusView(view), name).toBe(true);
    expect(fixture.publish_blockers.map(b => b.kind)).toEqual([...PUBLISH_BLOCKER_KINDS]);
    expect(fixture.ci_statuses.map(s => s.kind)).toEqual([...CI_STATUS_KINDS]);
    expect(fixture.ci_watch_states).toEqual([...CI_WATCH_STATES]);
    expect(fixture.action_actors).toEqual([...ACTION_ACTORS]);
    expect(fixture.action_reasons).toEqual([...ACTION_REASONS]);
    expect(fixture.views.open_operations.open_operations.map(o => o.state)).toEqual([...OPEN_OPERATION_STATES]);
    const { plain, not_accepted } = fixture.errors;
    expect(TASK_ERROR_CODES).toEqual(expect.arrayContaining([plain.code, not_accepted.code]));
    expect(plain).not.toHaveProperty('reason');
    expect(ACTION_REASONS).toContain(not_accepted.reason);
  });

  it('accepts_every_phase_blocker_status_and_value', () => {
    const good: unknown[] = [
      PR_VIEW, pr([]), pr(BLOCKERS), ...CI_STATUSES.map(s => ciView(s)),
      { ...PR_VIEW, task_state: 'interrupted', phase: { kind: 'outside' } },
      { ...PR_VIEW, task_state: 'completed', phase: { kind: 'completed' }, pull_request: PULL_REQUEST },
      { ...PR_VIEW, task_state: 'awaiting_approval', open_operations: OPEN_OPERATION_STATES.map(s => operation('git_push', s)) },
      { ...PR_VIEW, open_operations: OPERATION_KINDS.map(k => operation(k, 'recorded')) },
      ci({ status: { kind: 'head_changed', expected: 'a', found: '' } }),
      ci({ checks: CHECK_STATES.map(state => ({ ...CI_CHECK, state, exit_code: 1, url: null })) }),
      ci({ checks: [{ ...CI_CHECK, url: 'http://jenkins.example.invalid/1' }] }),
      ...CI_WATCH_STATES.map(ci_watch => ({ ...PR_VIEW, ci_watch })),
      ...ACTION_ACTORS.flatMap(actor => ACTION_REASONS.map(reason => withActions({ actor, available: false, reason }))),
      { ...PR_VIEW, unexpected_new_field: 1 },
    ];
    for (const view of good) expect(isPrCiStatusView(view), JSON.stringify(view)).toBe(true);
  });

  it('rejects_unknown_kinds_missing_fields_and_foreign_urls', () => {
    const bad: unknown[] = [
      null, [], 'x',
      ...Object.keys(PR_VIEW).map(key => ({ ...PR_VIEW, [key]: undefined })),
      pr([{ kind: 'github_unavailable' }]), pr([{ kind: 'unreconciled_operation' }]), pr([{ kind: 'pr_head_mismatch', expected: 'a' }]), pr({}),
      { ...PR_VIEW, phase: { kind: 'merged' } }, { ...PR_VIEW, phase: null },
      ci({ status: { kind: 'skipped' } }), ci({ status: { kind: 'failure' } }), ci({ status: { kind: 'failure', failed: [1] } }),
      ci({ status: { kind: 'head_changed', expected: 'a' } }), ci({ status: { kind: 'unavailable', consecutive_failures: -1 } }),
      ci({ status: null }), ci({ checks: null }), ci({ checks: [{ ...CI_CHECK, state: 'green' }] }), ci({ checks: [{ ...CI_CHECK, url: 1 }] }),
      { ...PR_VIEW, pull_request: { number: 13, url: PULL_REQUEST.url } },
      { ...PR_VIEW, pull_request: { number: 12, url: 'https://github.com.evil.example/o/r/pull/12' } },
      { ...PR_VIEW, pull_request: { number: 12, url: 'javascript:alert(1)//github.com/o/r/pull/12' } },
      { ...PR_VIEW, open_operations: [{ operation_id: 'op_1', kind: 'git_push', state: 'succeeded' }] },
      { ...PR_VIEW, open_operations: [{ operation_id: 'op_1', kind: 'git_pull', state: 'started' }] },
      { ...PR_VIEW, open_operations: [{ kind: 'git_push', state: 'started' }] },
      { ...PR_VIEW, ci_watch: 'running' }, { ...PR_VIEW, task_state: 'merged' }, { ...PR_VIEW, pushed_sha: '' }, { ...PR_VIEW, can_give_up: 1 },
      withActions({ actor: 'user', available: true, reason: 'ci_failed' }), withActions({ actor: 'user', available: false, reason: null }),
      withActions({ actor: 'agent', available: true, reason: null }), withActions(undefined),
    ];
    for (const view of bad) expect(isPrCiStatusView(view), JSON.stringify(view)).toBe(false);
  });

  it('wrappers_call_the_commands_with_fixed_argument_names', async () => {
    const view: PrCiStatusView = ciView({ kind: 'success' });
    for (const [command, read] of [['task_pr_status', taskPrStatus], ['task_pr_check', taskPrCheck]] as const) {
      tauri.invoke.mockResolvedValueOnce(view);
      expect(await read('task_1')).toBe(view);
      expect(tauri.invoke).toHaveBeenLastCalledWith(command, { taskId: 'task_1' });
      tauri.invoke.mockResolvedValueOnce({ blockers: [] });
      await expect(read('task_1')).rejects.toThrow(`${command} returned an unexpected shape`);
    }
    await taskAcceptCi('task_1');
    expect(tauri.invoke).toHaveBeenLastCalledWith('task_accept_ci', { taskId: 'task_1' });
    await taskCiSendBack('task_1', 'fix it');
    expect(tauri.invoke).toHaveBeenLastCalledWith('task_ci_send_back', { taskId: 'task_1', note: 'fix it' });
    await taskFailPr('task_1');
    expect(tauri.invoke).toHaveBeenLastCalledWith('task_fail_pr', { taskId: 'task_1' });
  });

  it('rejections_pass_through_and_a_missing_backend_throws', async () => {
    const err = { code: 'transition_refused', message: 'x' };
    tauri.invoke.mockRejectedValueOnce(err);
    await expect(taskAcceptCi('t')).rejects.toBe(err);
    delete internals.__TAURI_INTERNALS__;
    for (const call of [() => taskPrStatus('t'), () => taskPrCheck('t'), () => taskAcceptCi('t'), () => taskCiSendBack('t', 'n'), () => taskFailPr('t')]) {
      await expect(call()).rejects.toThrow('not running inside Tauri');
    }
  });
});
