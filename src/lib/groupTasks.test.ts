import { describe, expect, it } from 'vitest';
import { ATTENTION_REASONS, TASK_STATES, type AttentionReason, type TaskState } from '../ipc/contract';
import type { TaskView } from '../ipc/tasks';
import { TASK_GROUPS, groupTasks } from './groupTasks';

function view(state: TaskState, attention: AttentionReason | null = null, id = `${state}-${attention ?? 'none'}`): TaskView {
  return { task_id: id, project_id: 'p1', title: id, state, interruption: null, acceptance: null, attention_reason: attention };
}

const NONE: ReadonlySet<string> = new Set();
const BACKGROUND: AttentionReason[] = ['queued', 'workflow_step', 'agent_working', 'paused', 'waiting_for_reset'];

function groupNames(v: TaskView, opened: ReadonlySet<string> = NONE) {
  const g = groupTasks([v], opened);
  return TASK_GROUPS.filter(name => g[name].length > 0);
}

describe('groupTasks', () => {
  it('puts every task state, with every attention reason, in exactly one group', () => {
    for (const state of TASK_STATES) {
      for (const reason of [null, ...ATTENTION_REASONS]) {
        expect(groupNames(view(state, reason)), `${state}/${reason}`).toHaveLength(1);
      }
    }
  });

  it('keeps every task and the input order', () => {
    const all = TASK_STATES.map(state => view(state));
    const grouped = groupTasks(all, NONE);
    expect(TASK_GROUPS.flatMap(name => grouped[name]).map(v => v.task_id).sort()).toEqual(all.map(v => v.task_id).sort());
    const two = groupTasks([view('running', null, 'b'), view('running', null, 'a')], NONE);
    expect(two.running.map(v => v.task_id)).toEqual(['b', 'a']);
  });

  it('awaiting_approval and every interrupted task need the user', () => {
    expect(groupNames(view('awaiting_approval'))).toEqual(['needs_you']);
    for (const reason of [null, ...ATTENTION_REASONS]) expect(groupNames(view('interrupted', reason))).toEqual(['needs_you']);
  });

  it('a running task needs the user only for a non-background attention reason', () => {
    expect(groupNames(view('running'))).toEqual(['running']);
    expect(groupNames(view('running', 'phase_decision_pending'))).toEqual(['needs_you']);
    for (const reason of BACKGROUND) expect(groupNames(view('running', reason)), reason).toEqual(['running']);
    for (const reason of ATTENTION_REASONS.filter(r => !BACKGROUND.includes(r))) {
      expect(groupNames(view('running', reason)), reason).toEqual(['needs_you']);
    }
  });

  it('queued, preparing, verifying, pr and ci follow their state', () => {
    expect(groupNames(view('queued', 'queued'))).toEqual(['queued']);
    for (const state of ['preparing', 'verifying', 'pr', 'ci'] as const) expect(groupNames(view(state, 'workflow_step'))).toEqual(['running']);
  });

  it('failed needs the user until it was opened, then it is done', () => {
    const failed = view('failed', 'failure_needs_decision', 'f1');
    expect(groupNames(failed)).toEqual(['needs_you']);
    expect(groupNames(failed, new Set(['f1']))).toEqual(['done']);
    expect(groupNames(failed, new Set(['other']))).toEqual(['needs_you']);
  });

  it('completed and cancelled are done', () => {
    expect(groupNames(view('completed', 'task_outcome_unviewed'))).toEqual(['done']);
    expect(groupNames(view('cancelled'))).toEqual(['done']);
  });

  it('review needs the user only when the backend says so, not while a reviewer works', () => {
    expect(groupNames(view('review', 'phase_decision_pending'))).toEqual(['needs_you']);
    for (const reason of ATTENTION_REASONS) {
      expect(groupNames(view('review', reason)), reason).toEqual([BACKGROUND.includes(reason) ? 'running' : 'needs_you']);
    }
  });
});
