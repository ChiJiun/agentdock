import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const tauri = vi.hoisted(() => ({ invoke: vi.fn(), listeners: [] as Array<(e: { payload: unknown }) => void> }));
vi.mock('@tauri-apps/api/core', () => ({ invoke: tauri.invoke }));
vi.mock('@tauri-apps/api/event', () => ({
  listen: (_name: string, handler: (e: { payload: unknown }) => void) => {
    tauri.listeners.push(handler);
    return Promise.resolve(() => { tauri.listeners.splice(tauri.listeners.indexOf(handler), 1); });
  },
}));
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import publishFixture from '../../src-tauri/tests/fixtures/ipc/publish_view.json';
import taskFixture from '../../src-tauri/tests/fixtures/ipc/task_view.json';
import { PrPhasePanel } from './PrPhasePanel';
import { notePrTasks, showsPrPanel, startPrCommand, type PrWorks } from './prWorks';
import { LanguageProvider } from '../i18n/context';
import type { Locale } from '../i18n/language';
import { catalogs, t, type MessageKey } from '../i18n/messages';
import type { PrCiStatusView } from '../ipc/ci';
import { RECONCILE_FINDINGS, TASK_STATES, type TaskState } from '../ipc/contract';
import { TASK_FAILURE_CODES, type TaskView } from '../ipc/tasks';
import { BLOCKERS, CI_STATUSES, PR_VIEW, PULL_REQUEST, PUSHED_SHA, ciView, operation } from '../testing/prStatus';

(globalThis as typeof globalThis & { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const internals = window as unknown as Record<string, unknown>;
const ID = (taskFixture.view as TaskView).task_id;
const PUSHED: PrCiStatusView = { ...PR_VIEW, pushed_sha: PUSHED_SHA };
const WITH_PR: PrCiStatusView = { ...PUSHED, pull_request: PULL_REQUEST };
const WAITING: PrCiStatusView = { ...PR_VIEW, task_state: 'awaiting_approval', open_operations: [operation('git_push', 'recorded')] };
const UNKNOWN: PrCiStatusView = { ...PR_VIEW, open_operations: [operation('git_push', 'outcome_unknown')] };
const outside = (view: PrCiStatusView, task_state: TaskState): PrCiStatusView => ({ ...view, task_state, phase: { kind: 'outside' } });
const refusal = (code: string, data?: Record<string, unknown>) => ({ code, message: 'raw backend text', ...(data && { data }) });

function task(state: TaskState = 'pr', extra: Partial<TaskView> = {}): TaskView {
  const interruption = state === 'interrupted' ? { reason: 'user_paused' as const, phase: 'pr' as const } : null;
  return { ...(taskFixture.view as TaskView), state, interruption, acceptance: null, ...extra };
}

type Handler = (args: Record<string, unknown>) => unknown;
let status: PrCiStatusView | Handler;
let handlers: Record<string, Handler>;
let works: PrWorks;
let root: Root | undefined;
let container: HTMLDivElement;
const onChanged = vi.fn();
const calls = (command: string) => tauri.invoke.mock.calls.filter(c => c[0] === command);

/** As `DesktopWorkspace` does: every list is noted first, then the panel of the selected task is rendered. */
async function show(selected: TaskView, others: TaskView[] = [], locale: Locale = 'en-US') {
  notePrTasks(works, [selected, ...others]);
  await act(async () => {
    root?.render(<LanguageProvider locale={locale}>
      <button type="button">elsewhere</button>
      {showsPrPanel(works, selected) && <PrPhasePanel task={selected} works={works} onChanged={onChanged}/>}
    </LanguageProvider>);
  });
}
const panel = () => container.querySelector<HTMLElement>('.pr-phase-panel');
const text = () => panel()?.textContent ?? '';
const alertText = () => panel()?.querySelector('[role="alert"]')?.textContent ?? '';
const button = (name: string) => [...container.querySelectorAll('button')].find(b => b.textContent === name);
const describedBy = (el: HTMLElement) => document.getElementById(el.getAttribute('aria-describedby')!);
const steps = () => [...container.querySelectorAll('.pr-step-state')].map(s => s.textContent);
async function click(el: HTMLElement | undefined) {
  expect(el).toBeTruthy();
  await act(async () => { el!.click(); });
}
const storeChanged = () => act(async () => { tauri.listeners.forEach(h => h({ payload: { head_seq: 1 } })); });
/** Lets `refocus`'s timeout run. */
const settle = () => act(async () => { await new Promise(r => setTimeout(r, 0)); });
function deferred() {
  let resolve!: (v: unknown) => void;
  let reject!: (e: unknown) => void;
  const promise = new Promise((ok, no) => { resolve = ok; reject = no; });
  return { promise, resolve, reject };
}

beforeEach(() => {
  internals.__TAURI_INTERNALS__ = {};
  tauri.invoke.mockReset();
  tauri.listeners.length = 0;
  onChanged.mockReset();
  status = PR_VIEW;
  handlers = {};
  works = new Map();
  tauri.invoke.mockImplementation(async (command: string, args: Record<string, unknown>) => {
    if (command === 'task_pr_status') return typeof status === 'function' ? status(args) : status;
    return handlers[command]?.(args);
  });
  container = document.createElement('div');
  document.body.appendChild(container);
  root = createRoot(container);
});

afterEach(() => {
  act(() => root?.unmount());
  root = undefined;
  container.remove();
  delete internals.__TAURI_INTERNALS__;
});

describe('which tasks have a panel', () => {
  it('only_a_task_seen_in_pr_or_ci_reads_the_status', async () => {
    for (const state of TASK_STATES.filter(s => s !== 'pr' && s !== 'ci' && s !== 'completed' && s !== 'cancelled')) {
      works = new Map();
      await show(task(state, state === 'interrupted' ? { interruption: { reason: 'user_paused', phase: 'review' } } : {}));
      expect(panel(), state).toBeNull();
    }
    expect(calls('task_pr_status')).toHaveLength(0);
    for (const [state, phase] of [['pr', 'pr'], ['ci', 'ci'], ['interrupted', 'pr'], ['interrupted', 'ci']] as const) {
      works = new Map();
      notePrTasks(works, [task(state, state === 'interrupted' ? { interruption: { reason: 'user_paused', phase } } : {})]);
      expect(showsPrPanel(works, task(state, state === 'interrupted' ? { interruption: { reason: 'user_paused', phase } } : {})), `${state} ${phase}`).toBe(true);
    }
  });

  it('after_a_restart_only_a_failure_of_the_pr_part_is_asked', async () => {
    status = () => { throw refusal('internal'); };
    const asked: string[] = [];
    for (const code of [undefined, 'code_of_another_writer', ...TASK_FAILURE_CODES]) {
      works = new Map();
      tauri.invoke.mockClear();
      await show(task('running'));
      await show(task('failed', code === undefined ? {} : { failure: { code } }));
      // An unreadable status is shown where an unknown outcome may be hidden, and nowhere else.
      expect(button('Read again') !== undefined, code).toBe(calls('task_pr_status').length > 0);
      if (panel() !== null) asked.push(code!);
    }
    expect(asked).toEqual(['abandoned_by_user', 'operation_failed']);
  });

  it('an_approval_or_failure_belongs_to_the_phase_last_seen', async () => {
    for (const state of ['awaiting_approval', 'failed'] as const) {
      works = new Map();
      notePrTasks(works, [task('pr')]);
      notePrTasks(works, [task(state)]);
      expect(showsPrPanel(works, task(state)), state).toBe(true);
      notePrTasks(works, [task('running')]);
      notePrTasks(works, [task(state)]);
      expect(showsPrPanel(works, task(state)), `${state} after running`).toBe(false);
    }
  });

  it('a_running_command_is_remembered_but_shows_no_panel_outside_the_pr_part', async () => {
    const wait = deferred();
    notePrTasks(works, [task('pr')]);
    startPrCommand(works, ID, { kind: 'push', family: 'publish' }, async () => { await wait.promise; return undefined; }, onChanged);
    const { sending } = works.get(ID)!;
    expect(sending).toBeDefined();
    for (const left of [task('running'), task('interrupted', { interruption: { reason: 'user_paused', phase: 'running' } })]) {
      notePrTasks(works, [left]);
      expect(showsPrPanel(works, left), left.state).toBe(false);
      expect(works.get(ID)?.sending, left.state).toBe(sending);
    }
    notePrTasks(works, [task('pr')]);
    expect(works.get(ID)?.sending).toBe(sending);
    const second = vi.fn();
    startPrCommand(works, ID, { kind: 'push', family: 'publish' }, second, onChanged);
    expect(second).not.toHaveBeenCalled();
    wait.resolve(undefined);
    await sending!.done;
    notePrTasks(works, [task('running')]);
    expect(works.has(ID)).toBe(false);
  });

  it('a_status_outside_the_pr_part_shows_nothing', async () => {
    await show(task());
    expect(panel()).not.toBeNull();
    status = outside(PR_VIEW, 'awaiting_approval');
    await show(task('awaiting_approval'));
    expect(panel()).toBeNull();
    status = outside(PR_VIEW, 'running');
    await show(task());
    expect(panel()).toBeNull();
  });
});

describe('push', () => {
  it('push_calls_once_and_disables_while_waiting', async () => {
    const wait = deferred();
    handlers.task_push = () => wait.promise;
    await show(task());
    expect(steps()).toEqual(['Needs you', 'Not started', 'Not started']);
    const push = button('Push branch')!;
    expect(describedBy(push)?.textContent).toContain('You approve it');
    await act(async () => { push.click(); push.click(); });
    expect(calls('task_push')).toEqual([['task_push', { taskId: ID }]]);
    expect(button('Push branch')).toBeUndefined();
    expect(text()).toContain('Pushing…');
    expect(steps()[0]).toBe('In progress');
    status = PUSHED;
    await act(async () => wait.resolve(publishFixture.views.push));
    expect(onChanged).toHaveBeenCalledTimes(1);
    expect(steps()).toEqual(['Done', 'Needs you', 'Not started']);
    expect(text()).toContain('Pushed commit: aaaaaaaaaaaa');
    expect(text()).toContain('The next step is to create the pull request.');
  });

  it('push_does_not_check_by_itself', async () => {
    // The backend evaluates the publish gate after a push.
    status = { ...PR_VIEW, pull_request: PULL_REQUEST };
    handlers.task_push = () => { status = WITH_PR; return publishFixture.views.push; };
    await show(task());
    expect(steps()).toEqual(['Needs you', 'Done', 'Not started']);
    await click(button('Push branch'));
    expect(calls('task_pr_check')).toHaveLength(0);
    expect(steps()).toEqual(['Done', 'Done', 'Needs you']);
  });

  it('panel_keeps_waiting_through_awaiting_approval_and_shows_why_it_ended', async () => {
    const wait = deferred();
    handlers.task_push = () => wait.promise;
    await show(task());
    const element = panel();
    await click(button('Push branch'));
    status = WAITING;
    await show(task('awaiting_approval'));
    expect(panel()).toBe(element);
    expect(text()).toContain('Waiting for your approval below.');
    expect(steps()[0]).toBe('Needs you');
    status = PR_VIEW;
    await act(async () => wait.reject(refusal('approval_denied')));
    await show(task('pr'));
    expect(panel()).toBe(element);
    expect(alertText()).toBe('You denied the approval. Nothing was sent. Start again when you want to send it.');
    expect(button('Push branch')!.disabled).toBe(false);
    handlers.task_push = () => deferred().promise;
    await click(button('Push branch'));
    expect(alertText()).toBe('');
  });

  it('remount_follows_the_running_push', async () => {
    const wait = deferred();
    handlers.task_push = () => wait.promise;
    const other = task('running', { task_id: 'task_other' });
    await show(task());
    await click(button('Push branch'));
    await show(other, [task('awaiting_approval')]);
    expect(panel()).toBeNull();
    status = WAITING;
    await show(task('awaiting_approval'), [other]);
    expect(text()).toContain('Waiting for your approval below.');
    status = PR_VIEW;
    await show(task('pr'), [other]);
    expect(button('Push branch')).toBeUndefined();
    await act(async () => wait.reject(refusal('push_rejected')));
    expect(alertText()).toContain('The remote refused the push');
    expect(button('Push branch')!.disabled).toBe(false);
    expect(calls('task_push')).toHaveLength(1);
  });

  it('a_failure_while_another_task_is_shown_is_kept', async () => {
    const wait = deferred();
    handlers.task_push = () => wait.promise;
    const other = task('running', { task_id: 'task_other' });
    await show(task());
    await click(button('Push branch'));
    await show(other, [task('awaiting_approval')]);
    await act(async () => wait.reject(refusal('sensitive_files_in_range', publishFixture.errors.sensitive_range.data)));
    expect(onChanged).toHaveBeenCalledTimes(1);
    await show(other, [task('pr')]);
    await show(task('pr'), [other]);
    expect(alertText()).toContain('contain sensitive files');
    expect(alertText()).toContain('.env');
    expect(alertText()).not.toContain('raw backend text');
  });

  it('a_fix_that_needs_the_agent_names_the_exit_that_is_there', async () => {
    const cases = [
      ['worktree_dirty', false, 'pr.noWayBack'], ['untested_commit', false, 'pr.noWayBack'], ['sensitive_files_in_range', false, 'pr.noWayBack'],
      ['push_rejected', false, null], ['git_timeout', false, null],
      ['worktree_dirty', true, 'pr.agentByGiveUp'], ['untested_commit', true, 'pr.agentByGiveUp'], ['sensitive_files_in_range', true, 'pr.agentByGiveUp'],
      ['push_rejected', true, 'pr.agentByGiveUp'], ['git_timeout', true, null],
    ] as const;
    for (const locale of ['en-US', 'zh-TW'] as const) {
      const l = (key: MessageKey) => t(locale, key);
      for (const [code, can_give_up, exit] of cases) {
        const name = `${locale} ${code} ${can_give_up}`;
        status = { ...PR_VIEW, can_give_up };
        handlers.task_push = () => { throw refusal(code, code === 'sensitive_files_in_range' ? publishFixture.errors.sensitive_range.data : undefined); };
        works = new Map();
        await show(task('running'), [], locale);
        await show(task(), [], locale);
        await click(button(l('pr.push')));
        const said = (['pr.noWayBack', 'pr.agentByGiveUp'] as const).filter(key => alertText().includes(l(key)));
        expect(said, name).toEqual(exit === null ? [] : [exit]);
        expect(button(l('pr.giveUp')) !== undefined, name).toBe(can_give_up);
        if (can_give_up) expect(alertText(), name).not.toContain(l('tasks.action.cancel'));
      }
      for (const label of ['pr.giveUp', 'tasks.action.retry'] as const) expect(l('pr.agentByGiveUp'), locale).toContain(l(label));
    }
  });

  it('no_fix_sends_a_task_in_pr_back_to_its_agent', () => {
    for (const locale of ['en-US', 'zh-TW'] as const) {
      for (const code of ['worktree_dirty', 'untested_commit', 'sensitive_files_in_range'] as const) expect(t(locale, `publish.fix.${code}`), `${locale} ${code}`).not.toMatch(/agent|run the checks again|重新執行檢查/i);
    }
  });

  it('a_problem_ends_with_the_state_it_was_refused_in', async () => {
    handlers.task_push = () => { throw refusal('worktree_dirty'); };
    await show(task());
    await click(button('Push branch'));
    expect(alertText()).not.toBe('');
    status = ciView({ kind: 'pending' });
    await show(task('ci'));
    expect(alertText()).toBe('');
  });

  it('commands_stay_off_until_the_status_is_read_again', async () => {
    handlers.task_push = () => { throw refusal('worktree_dirty'); };
    await show(task());
    const late = deferred();
    status = () => late.promise;
    await click(button('Push branch'));
    expect(button('Push branch')!.disabled).toBe(true);
    await act(async () => late.resolve(PR_VIEW));
    expect(button('Push branch')!.disabled).toBe(false);
  });

  it('an_answer_asked_for_before_the_command_ended_does_not_turn_them_on', async () => {
    handlers.task_push = () => { throw refusal('worktree_dirty'); };
    await show(task());
    const early = deferred();
    status = () => early.promise;
    await storeChanged();
    await click(button('Push branch'));
    const late = deferred();
    status = () => late.promise;
    await act(async () => early.resolve(PR_VIEW));
    expect(button('Push branch')!.disabled).toBe(true);
    await act(async () => late.resolve(PR_VIEW));
    expect(button('Push branch')!.disabled).toBe(false);
  });

  it('same_commit_push_is_not_shown_as_success', async () => {
    handlers.task_push = () => ({ ...publishFixture.views.push, already_pushed: true });
    await show(task());
    await click(button('Push branch'));
    expect(text()).toContain('already pushed in an earlier round');
    expect(text()).not.toContain('Pushed commit');
    expect(button('Push branch')).toBeUndefined();
    expect(steps()[0]).toBe('Needs you');
  });

  it('an_operation_shows_whom_it_waits_for', async () => {
    status = { ...PR_VIEW, open_operations: [operation('git_push', 'started')] };
    await show(task());
    expect(text()).toContain('Pushing…');
    expect(steps()[0]).toBe('In progress');
    expect(button('Push branch')).toBeUndefined();
    status = { ...PR_VIEW, open_operations: [operation('git_push', 'recorded')] };
    await storeChanged();
    expect(text()).toContain('Waiting for your approval below.');
    expect(button('Push branch')).toBeUndefined();
    status = { ...PUSHED, open_operations: [operation('pr_create', 'recorded')] };
    await storeChanged();
    expect(text()).toContain('Waiting for your approval below.');
    expect(steps()).toEqual(['Done', 'Needs you', 'Not started']);
    status = { ...PUSHED, open_operations: [operation('pr_create', 'started')] };
    await storeChanged();
    expect(text()).toContain('Creating the pull request…');
    expect(steps()[1]).toBe('In progress');
    expect(button('Push branch')).toBeUndefined();
  });

  it('awaiting_approval_without_an_operation_offers_no_command', async () => {
    await show(task());
    await show(task('awaiting_approval'));
    expect(text()).toContain('Waiting for your approval below.');
    expect(panel()!.querySelectorAll('button')).toHaveLength(0);
  });
});

describe('unknown results', () => {
  it('unknown_operation_hides_push_and_offers_check', async () => {
    status = { ...UNKNOWN, open_operations: [operation('git_push', 'outcome_unknown'), operation('pr_create', 'outcome_unknown', 'op_2')] };
    handlers.operation_reconcile = () => publishFixture.views.reconcile;
    await show(task());
    expect(button('Push branch')).toBeUndefined();
    expect(button('Check again')).toBeUndefined();
    const checks = [...panel()!.querySelectorAll('button')];
    expect(checks.map(b => b.textContent)).toEqual(['Check result', 'Check result']);
    expect(checks.map(b => describedBy(b)?.textContent)).toEqual([
      'It is not known whether the push reached GitHub.', 'It is not known whether the pull request was created.',
    ]);
    await click(checks[1]);
    expect(calls('operation_reconcile')).toEqual([['operation_reconcile', { taskId: ID, operationId: 'op_2' }]]);
  });

  it('unknown_operation_shown_in_interrupted_and_failed', async () => {
    notePrTasks(works, [task('pr')]);
    for (const [state, next] of [['interrupted', 'then resume the task'], ['failed', 'cannot be retried until then']] as const) {
      status = outside(UNKNOWN, state);
      await show(task(state));
      expect(button('Check result')!.disabled, state).toBe(false);
      expect(text()).toContain(next);
      expect(steps()).toEqual([]);
      status = outside(PR_VIEW, state);
      await storeChanged();
      expect(panel(), state).toBeNull();
    }
  });

  it('a_cancelled_task_is_only_asked_about_an_unknown_outcome', async () => {
    const evidence = 'only a closed pull request was found';
    for (const locale of ['en-US', 'zh-TW'] as const) {
      const l = (key: MessageKey) => t(locale, key);
      for (const finding of RECONCILE_FINDINGS) {
        // A window that has just started: nothing is known of the task but its state.
        works = new Map();
        status = outside(UNKNOWN, 'cancelled');
        await show(task('running'), [], locale);
        await show(task('cancelled'), [], locale);
        const name = `${locale} ${finding}`;
        expect(panel()!.querySelectorAll('button'), name).toHaveLength(1);
        for (const key of ['pr.unknown.beforeResume', 'pr.unknown.beforeRetry'] as const) expect(text(), name).not.toContain(l(key));
        handlers.operation_reconcile = () => { status = outside(PR_VIEW, 'cancelled'); return { finding, evidence }; };
        await click(button(l('pr.check')));
        expect(text(), name).toContain(l(finding === 'applied' ? 'pr.finding.applied' : `pr.finding.cancelled.${finding}`));
        expect(text(), name).not.toMatch(/try again|再試|重試/);
        expect(text().includes(evidence), name).toBe(finding === 'undeterminable');
        expect(panel()!.querySelectorAll('button'), name).toHaveLength(0);
      }
    }
  });

  it('a_cancelled_task_without_an_unknown_outcome_shows_nothing', async () => {
    const reading = deferred();
    status = () => reading.promise;
    await show(task('cancelled'));
    expect(panel()).toBeNull();
    await act(async () => reading.resolve(outside({ ...PUSHED, pull_request: PULL_REQUEST }, 'cancelled')));
    expect(calls('task_pr_status')).not.toHaveLength(0);
    expect(panel()).toBeNull();
    status = () => { throw refusal('internal'); };
    await storeChanged();
    expect(button('Read again')).toBeDefined();
  });

  it('a_failed_task_is_asked_about_an_unknown_outcome_after_a_restart', async () => {
    for (const code of ['operation_failed', 'abandoned_by_user']) {
      const failed = task('failed', { failure: { code } });
      for (const finding of RECONCILE_FINDINGS) {
        works = new Map();
        status = outside(UNKNOWN, 'failed');
        await show(task('running'));
        await show(failed);
        const name = `${code} ${finding}`;
        expect(text(), name).toContain('cannot be retried until then');
        expect([...panel()!.querySelectorAll('button')].map(b => b.textContent), name).toEqual(['Check result']);
        handlers.operation_reconcile = () => { status = outside(PR_VIEW, 'failed'); return { finding, evidence: 'x' }; };
        await click(button('Check result'));
        expect(text(), name).toContain(t('en-US', `pr.finding.${finding}`));
        expect(panel()!.querySelectorAll('button'), name).toHaveLength(0);
      }
      // The next start: nothing is left to say, also while the status is being read.
      const reading = deferred();
      works = new Map();
      status = () => reading.promise;
      await show(task('running'));
      await show(failed);
      expect(panel(), code).toBeNull();
      await act(async () => reading.resolve(outside({ ...PUSHED, pull_request: PULL_REQUEST }, 'failed')));
      expect(panel(), code).toBeNull();
    }
  });

  it('every_text_that_sends_the_user_to_the_check_names_the_button_as_it_is', () => {
    const named = (Object.keys(catalogs['en-US']) as MessageKey[])
      .filter(key => key !== 'pr.check' && catalogs['en-US'][key].includes(catalogs['en-US']['pr.check']));
    expect(named).toEqual(expect.arrayContaining([
      'publish.fix.needs_reconcile', 'publish.fix.push_unconfirmed', 'publish.fix.outcome_unknown', 'publish.fix.result_not_recorded',
    ]));
    for (const key of named) expect(catalogs['zh-TW'][key], key).toContain(`「${catalogs['zh-TW']['pr.check']}」`);
  });

  it('cancel_during_a_push_leads_to_check_result', async () => {
    const wait = deferred();
    handlers.task_push = () => wait.promise;
    await show(task());
    await click(button('Push branch'));
    status = outside(PR_VIEW, 'cancelled');
    await show(task('cancelled'));
    expect(panel()).toBeNull();
    status = outside(UNKNOWN, 'cancelled');
    await act(async () => wait.reject(refusal('outcome_unknown')));
    expect(button('Check result')!.disabled).toBe(false);
    expect(button('Push branch')).toBeUndefined();
  });

  it('a_refused_check_of_a_cancelled_task_can_be_tried_again', async () => {
    status = outside(UNKNOWN, 'cancelled');
    handlers.operation_reconcile = () => { throw refusal('gh_not_found'); };
    await show(task('cancelled'));
    await click(button('Check result'));
    expect(alertText()).not.toBe('');
    expect(button('Check result')!.disabled).toBe(false);
  });

  it('each_finding_has_its_own_text_and_nothing_is_sent_again', async () => {
    const evidence = '<img src=x onerror="alert(1)"> https://github.com/o/r/pull/7';
    const own = { applied: 'It reached GitHub.', not_applied: 'It did not reach GitHub.', undeterminable: 'AgentDock cannot tell.' };
    for (const finding of RECONCILE_FINDINGS) {
      status = UNKNOWN;
      handlers.operation_reconcile = () => { status = finding === 'applied' ? PUSHED : PR_VIEW; return { finding, evidence }; };
      await show(task());
      await storeChanged();
      await click(button('Check result'));
      for (const [other, words] of Object.entries(own)) expect(text().includes(words), `${finding}: ${other}`).toBe(other === finding);
      expect(text().includes(evidence), finding).toBe(finding === 'undeterminable');
      expect(panel()!.querySelector('img, a')).toBeNull();
      expect(button('Check result')).toBeUndefined();
    }
    expect(calls('task_push')).toHaveLength(0);
  });

  it('the_finding_stays_in_interrupted_until_the_task_moves_on', async () => {
    status = outside(UNKNOWN, 'interrupted');
    handlers.operation_reconcile = () => { status = outside(PR_VIEW, 'interrupted'); return { finding: 'not_applied', evidence: 'x' }; };
    await show(task('interrupted'));
    await click(button('Check result'));
    expect(text()).toContain('It did not reach GitHub.');
    status = PR_VIEW;
    await show(task('pr'));
    expect(text()).not.toContain('It did not reach GitHub.');
    expect(button('Push branch')!.disabled).toBe(false);
  });
});

describe('pull request and CI', () => {
  it('null_blockers_are_not_a_pass', async () => {
    status = WITH_PR;
    await show(task());
    expect(text()).toContain('has not been checked yet');
    expect(steps()).toEqual(['Done', 'Done', 'Needs you']);
    expect(button('Check again')!.disabled).toBe(false);
  });

  it('each_blocker_has_text_and_a_next_step_in_both_languages', async () => {
    for (const locale of ['en-US', 'zh-TW'] as const) {
      status = { ...WITH_PR, phase: { kind: 'pr', blockers: BLOCKERS } };
      await show(task(), [], locale);
      await storeChanged();
      const items = [...panel()!.querySelectorAll('[role="status"] li')].map(li => li.textContent!);
      // `not_pushed_this_round` and `no_pr` are the steps themselves.
      expect(items).toHaveLength(BLOCKERS.length - 2);
      expect(new Set(items).size).toBe(items.length);
      expect(items.join()).not.toContain('{');
      expect(items.join()).toContain('bbbbbbbbbbbb');
      expect(items.at(-1)).toContain('gh auth status');
      expect(text()).not.toContain(t(locale, 'pr.notChecked'));
    }
  });

  it('check_again_shows_its_own_answer_until_the_evidence_changes', async () => {
    status = WITH_PR;
    handlers.task_pr_check = () => ({ ...WITH_PR, phase: { kind: 'pr', blockers: [{ kind: 'pr_is_draft' }] } });
    await show(task());
    await click(button('Check again'));
    expect(calls('task_pr_check')).toEqual([['task_pr_check', { taskId: ID }]]);
    expect(text()).toContain('The pull request is a draft.');
    status = { ...WITH_PR, pushed_sha: 'd'.repeat(40) };
    await storeChanged();
    expect(text()).not.toContain('is a draft');
    expect(text()).toContain('has not been checked yet');
  });

  it('a_running_command_turns_every_command_off', async () => {
    const wait = deferred();
    status = WITH_PR;
    handlers.task_pr_check = () => wait.promise;
    await show(task());
    await click(button('Check again'));
    expect(button('Check again')!.disabled).toBe(true);
    expect(text()).toContain('Reading GitHub…');
    await act(async () => wait.resolve(WITH_PR));
    expect(button('Check again')!.disabled).toBe(false);
  });

  it('a_refused_check_uses_the_task_texts', async () => {
    status = WITH_PR;
    handlers.task_pr_check = () => { throw refusal('transition_refused'); };
    await show(task());
    await click(button('Check again'));
    expect(alertText()).toBe('The task or its CI result changed, so nothing was done. Look at the current status.');
  });

  it('the_address_is_text_with_a_copy_button', async () => {
    const write = vi.fn(async () => undefined);
    Object.defineProperty(navigator, 'clipboard', { configurable: true, value: { writeText: write } });
    status = WITH_PR;
    await show(task());
    expect(panel()!.querySelector('a')).toBeNull();
    expect(panel()!.querySelector('code')!.textContent).toBe(PULL_REQUEST.url);
    await click(button('Copy link'));
    expect(write).toHaveBeenCalledWith(PULL_REQUEST.url);
    expect(text()).toContain('Copied');
    write.mockRejectedValueOnce(new Error('denied'));
    await click(button('Copy link'));
    expect(text()).toContain('Could not copy');
  });

  it('a_starting_watch_is_reading_not_no_ci', async () => {
    for (const ci_watch of ['none', 'starting'] as const) {
      status = ciView({ kind: 'no_checks' }, { ci_watch });
      await show(task('ci'));
      await storeChanged();
      expect(text()).toContain('Reading the CI status…');
      expect(text()).not.toContain('No CI check');
      expect(steps()).toEqual(['Done', 'Done', 'In progress']);
    }
    status = ciView({ kind: 'no_checks' });
    await storeChanged();
    expect(text()).toContain('No CI check has been reported');
    expect(text()).not.toContain('Reading the CI status…');
  });

  it('each_ci_status_has_its_own_text', async () => {
    const seen = new Set<string>();
    for (const ci of CI_STATUSES) {
      status = ciView(ci, ci.kind === 'head_changed' ? { ci_watch: 'stopped' } : {});
      await show(task('ci'));
      await storeChanged();
      const line = [...panel()!.querySelectorAll('p[role="status"]')].map(p => p.textContent).join();
      expect(line, ci.kind).not.toContain('{');
      seen.add(line);
    }
    expect(seen.size).toBe(CI_STATUSES.length);
    expect([...seen].join()).toContain('CI / build, lint');
    status = ciView({ kind: 'head_changed', expected: PUSHED_SHA, found: '' }, { ci_watch: 'stopped' });
    await storeChanged();
    expect(text()).toContain('found unreadable');
    const green = ciView({ kind: 'success' });
    status = { ...green, actions: { ...green.actions, accept: { actor: 'user', available: false, reason: 'earlier_failure' } } };
    await storeChanged();
    expect(text()).toContain('a CI check failed earlier');
    expect(text()).not.toContain('waits for your decision');
    expect(steps()[2]).toBe('Needs you');
    status = { ...green, actions: { ...green.actions, accept: { actor: 'user', available: false, reason: 'ci_pending' } } };
    await storeChanged();
    expect(steps()[2]).toBe('In progress');
    status = green;
    await storeChanged();
    expect(steps()[2]).toBe('Needs you');
  });
});

describe('reading', () => {
  it('failed_status_read_disables_commands_and_keeps_the_last_view', async () => {
    status = WITH_PR;
    await show(task());
    status = () => { throw refusal('internal'); };
    await storeChanged();
    expect(alertText()).toContain('The pull request status could not be read: AgentDock could not read or change the task.');
    expect(text()).toContain(PULL_REQUEST.url);
    expect(button('Check again')!.disabled).toBe(true);
    status = WITH_PR;
    button('Read again')!.focus();
    await click(button('Read again'));
    await settle();
    expect(alertText()).toBe('');
    expect(button('Check again')!.disabled).toBe(false);
    expect(document.activeElement).toBe(panel());
  });

  it('nothing_is_offered_before_the_first_answer', async () => {
    const first = deferred();
    status = () => first.promise;
    await show(task());
    expect(text()).toContain('Reading the pull request status…');
    expect(panel()!.querySelectorAll('button')).toHaveLength(0);
    await act(async () => first.reject(refusal('starting')));
    expect(alertText()).toContain('AgentDock is still starting.');
    expect(button('Read again')).toBeTruthy();
  });

  it('late_answer_of_the_previous_task_is_dropped', async () => {
    const late = deferred();
    const other = task('pr', { task_id: 'task_other' });
    status = args => args.taskId === ID ? late.promise : PR_VIEW;
    await show(task(), [other]);
    await show(other, [task()]);
    await act(async () => late.resolve(WITH_PR));
    expect(text()).not.toContain(PULL_REQUEST.url);
    expect(button('Push branch')).toBeTruthy();
  });

  it('the_previous_task_is_not_shown_while_the_next_one_is_read', async () => {
    const other = task('pr', { task_id: 'task_other' });
    status = args => args.taskId === ID ? WITH_PR : deferred().promise;
    await show(task(), [other]);
    expect(text()).toContain(PULL_REQUEST.url);
    await show(other, [task()]);
    expect(text()).not.toContain(PULL_REQUEST.url);
    expect(text()).toContain('Reading the pull request status…');
  });

  it('a_change_during_a_read_reads_once_more', async () => {
    await show(task());
    const slow = deferred();
    const before = calls('task_pr_status').length;
    status = () => slow.promise;
    await storeChanged();
    await storeChanged();
    await storeChanged();
    expect(calls('task_pr_status')).toHaveLength(before + 1);
    status = PUSHED;
    await act(async () => slow.resolve(PR_VIEW));
    expect(calls('task_pr_status')).toHaveLength(before + 2);
    expect(text()).toContain('Pushed commit');
  });
});

describe('focus', () => {
  it('moves_to_the_error_and_never_away_from_where_the_user_is', async () => {
    const wait = deferred();
    handlers.task_push = () => wait.promise;
    await show(task());
    button('Push branch')!.focus();
    await click(button('Push branch'));
    await settle();
    expect(button('Push branch')).toBeUndefined();
    expect(document.activeElement).toBe(panel());
    await act(async () => wait.reject(refusal('push_rejected')));
    await settle();
    expect(document.activeElement).toBe(panel()!.querySelector('[role="alert"]'));

    status = PUSHED;
    handlers.task_push = () => publishFixture.views.push;
    button('Push branch')!.focus();
    await click(button('Push branch'));
    await settle();
    expect(document.activeElement).toBe(panel());
    status = PR_VIEW;
    await storeChanged();

    const second = deferred();
    handlers.task_push = () => second.promise;
    button('Push branch')!.focus();
    await click(button('Push branch'));
    button('elsewhere')!.focus();
    await act(async () => second.reject(refusal('push_rejected')));
    await settle();
    expect(document.activeElement).toBe(button('elsewhere'));
  });

  it('a_command_that_ends_at_once_still_gives_the_focus_to_the_error', async () => {
    handlers.task_push = () => { throw refusal('push_rejected'); };
    await show(task());
    button('Push branch')!.focus();
    vi.useFakeTimers({ toFake: ['setTimeout'] });
    try {
      await click(button('Push branch'));
      expect(alertText()).not.toBe('');
      act(() => { vi.runAllTimers(); });
    } finally {
      vi.useRealTimers();
    }
    expect(document.activeElement).toBe(panel()!.querySelector('[role="alert"]'));
  });

  it('stays_on_a_button_that_is_only_disabled_until_the_answer', async () => {
    const wait = deferred();
    status = WITH_PR;
    handlers.task_pr_check = () => wait.promise;
    await show(task());
    const check = button('Check again')!;
    check.focus();
    await click(check);
    await settle();
    expect(check.disabled).toBe(true);
    expect(document.activeElement).toBe(check);
    await act(async () => wait.resolve(WITH_PR));
    await settle();
    expect(document.activeElement).toBe(panel());
  });
});
