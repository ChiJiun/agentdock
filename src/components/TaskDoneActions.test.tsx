import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const tauri = vi.hoisted(() => ({ invoke: vi.fn() }));
vi.mock('@tauri-apps/api/core', () => ({ invoke: tauri.invoke }));
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import changesFixture from '../../src-tauri/tests/fixtures/ipc/changes_summary.json';
import checkFixture from '../../src-tauri/tests/fixtures/ipc/check_view.json';
import { TaskDoneActions } from './TaskDoneActions';
import { LanguageProvider } from '../i18n/context';
import { t } from '../i18n/messages';
import { isChangesSummary, type ChangesSummary } from '../ipc/changes';
import { isCheckView, type CheckState, type CheckView } from '../ipc/checks';
import type { TaskSessionView } from '../ipc/transcript';
import type { TaskState } from '../ipc/contract';
import type { TaskView } from '../ipc/tasks';

(globalThis as typeof globalThis & { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
const internals = window as unknown as Record<string, unknown>;

const task = (id: string, state: TaskState): TaskView =>
  ({ task_id: id, project_id: 'p1', title: id, state, interruption: null, acceptance: null, attention_reason: null });

function summary(dirty: boolean): ChangesSummary {
  const value = structuredClone(changesFixture.summary) as unknown;
  if (!isChangesSummary(value)) throw new Error('fixture');
  value.status = { ...value.status, staged: dirty ? 1 : 0, unstaged: 0, untracked: 0, conflicted: 0 };
  return value;
}
function check(state: CheckState): CheckView {
  const value: unknown = { ...structuredClone(checkFixture.finished), state };
  if (!isCheckView(value)) throw new Error('fixture');
  return value;
}

let summaryHandler: () => unknown;
let sessions: TaskSessionView[];
let selected: (id: string) => boolean;
const session = (state: TaskSessionView['state'], extra: Partial<TaskSessionView> = {}): TaskSessionView =>
  ({ session_id: 's1', role: 'primary', state, adapter_id: 'claude', live: true, ...extra });
let doneHandler: (args: Record<string, unknown>) => unknown;
let runHandler: (args: Record<string, unknown>) => unknown;
let checks: CheckView[];
let root: Root | undefined;
let container: HTMLDivElement | undefined;
const flush = () => act(async () => { await new Promise(r => setTimeout(r, 0)); await new Promise(r => setTimeout(r, 0)); });
const calls = (command: string) => tauri.invoke.mock.calls.filter(c => c[0] === command).map(c => c[1]);

function tree(view: TaskView, onChanged = vi.fn(), onNeedCommit = vi.fn()) {
  return <LanguageProvider locale="en-US"><TaskDoneActions task={view} onChanged={onChanged} onNeedCommit={onNeedCommit} isSelected={id => selected(id)}/></LanguageProvider>;
}
async function render(view: TaskView) {
  container = document.createElement('div');
  document.body.appendChild(container);
  root = createRoot(container);
  const onChanged = vi.fn();
  const onNeedCommit = vi.fn();
  await act(async () => { root?.render(tree(view, onChanged, onNeedCommit)); });
  await flush();
  return { page: container, onChanged, onNeedCommit, rerender: (v: TaskView) => act(async () => { root?.render(tree(v, onChanged, onNeedCommit)); }) };
}
const buttons = (page: HTMLElement) => [...page.querySelectorAll('button')].map(b => b.textContent);
const find = (page: HTMLElement, label: string) => [...page.querySelectorAll('button')].find(b => b.textContent === label)!;
const click = async (el: HTMLElement) => { await act(async () => { el.click(); }); await flush(); };

beforeEach(() => {
  vi.useRealTimers();
  internals.__TAURI_INTERNALS__ = {};
  summaryHandler = () => summary(false);
  sessions = [session('idle')];
  selected = () => true;
  doneHandler = () => undefined;
  runHandler = () => undefined;
  checks = [];
  tauri.invoke.mockReset();
  tauri.invoke.mockImplementation(async (command: string, args?: Record<string, unknown>) => {
    if (command === 'changes_summary') return summaryHandler();
    if (command === 'task_sessions') return sessions;
    if (command === 'task_done') return doneHandler(args ?? {});
    if (command === 'checks_run') return runHandler(args ?? {});
    if (command === 'checks_list') return checks;
    throw { code: 'internal', message: `unmocked ${command}` };
  });
});

afterEach(() => {
  act(() => root?.unmount());
  root = undefined;
  container?.remove();
  container = undefined;
  delete internals.__TAURI_INTERNALS__;
});

describe('"Done — run checks"', () => {
  it('is shown in running only', async () => {
    for (const state of ['queued', 'preparing', 'awaiting_approval', 'review', 'pr', 'ci', 'completed', 'failed', 'interrupted'] as const) {
      const { page } = await render(task('t1', state));
      expect(buttons(page), state).toEqual([]);
      act(() => root?.unmount());
      container?.remove();
    }
    const { page } = await render(task('t1', 'running'));
    expect(buttons(page)).toEqual(['Done — run checks']);
  });

  it('on a clean worktree calls task_done with no message, once', async () => {
    let release: () => void = () => undefined;
    doneHandler = () => new Promise<void>(resolve => { release = resolve; });
    const { page, onNeedCommit, onChanged } = await render(task('t1', 'running'));
    await click(find(page, 'Done — run checks'));
    await click(find(page, 'Done — run checks'));
    expect(calls('changes_summary')).toEqual([{ taskId: 't1' }]);
    expect(calls('task_done')).toEqual([{ taskId: 't1', commitMessage: null }]);
    expect(onNeedCommit).not.toHaveBeenCalled();
    await act(async () => { release(); });
    await flush();
    expect(calls('task_done')).toHaveLength(1);
    expect(onChanged).toHaveBeenCalled();
  });

  it('on a dirty worktree opens the dialog for this task and sends nothing', async () => {
    summaryHandler = () => summary(true);
    const { page, onNeedCommit } = await render(task('t1', 'running'));
    await click(find(page, 'Done — run checks'));
    expect(onNeedCommit).toHaveBeenCalledWith('t1');
    expect(calls('task_done')).toEqual([]);
  });

  it('judges by the summary read at the click, not by an earlier one', async () => {
    const { page, onNeedCommit } = await render(task('t1', 'running'));
    await click(find(page, 'Done — run checks'));
    expect(calls('task_done')).toEqual([{ taskId: 't1', commitMessage: null }]);
    summaryHandler = () => summary(true);
    await click(find(page, 'Done — run checks'));
    expect(calls('changes_summary')).toHaveLength(2);
    expect(onNeedCommit).toHaveBeenCalledTimes(1);
    expect(calls('task_done')).toHaveLength(1);
  });

  it('never sends task_done(task, null) when the summary cannot be read, and shows an error', async () => {
    summaryHandler = () => { throw { code: 'worktree_not_ready', message: 'raw' }; };
    const { page, onNeedCommit } = await render(task('t1', 'running'));
    await click(find(page, 'Done — run checks'));
    expect(calls('task_done')).toEqual([]);
    expect(onNeedCommit).not.toHaveBeenCalled();
    expect(page.querySelector('[role="alert"]')!.textContent).toBe(t('en-US', 'tasks.error.worktree_not_ready'));
    summaryHandler = () => { throw new Error('unexpected shape'); };
    await click(find(page, 'Done — run checks'));
    expect(calls('task_done')).toEqual([]);
    expect(page.querySelector('[role="alert"]')!.textContent).toContain('unexpected shape');
  });

  it('says why Git refused the repository config, and sends nothing', async () => {
    summaryHandler = () => { throw { code: 'untrusted_repo_config', message: 'core.hookspath: can run a program' }; };
    const { page, onNeedCommit } = await render(task('t1', 'running'));
    await click(find(page, 'Done — run checks'));
    expect(calls('task_done')).toEqual([]);
    expect(onNeedCommit).not.toHaveBeenCalled();
    expect(page.querySelector('[role="alert"]')!.textContent)
      .toBe(t('en-US', 'tasks.error.untrusted_repo_config', { message: 'core.hookspath: can run a program' }));
  });

  it('shows the specific "agent still working" text when the backend refuses with session_failed, and can be tried again', async () => {
    doneHandler = () => { throw { code: 'session_failed', message: 'raw' }; };
    const { page } = await render(task('t1', 'running'));
    await click(find(page, 'Done — run checks'));
    expect(page.querySelector('[role="alert"]')!.textContent).toBe(t('en-US', 'tasks.done.agentBusy'));
    expect((find(page, 'Done — run checks') as HTMLButtonElement).disabled).toBe(false);
  });

  it('needs an idle implementation session: otherwise it reads no summary, sends nothing and says why', async () => {
    const cases: [string, TaskSessionView[]][] = [
      ['active', [session('active')]], ['awaiting_permission', [session('awaiting_permission')]], ['starting', [session('starting')]],
      ['none', []], ['only a review session', [session('idle', { role: 'review' })]],
      ['the live coding session is busy although an older one is idle', [session('idle', { session_id: 'old', live: false }), session('active', { session_id: 'new' })]],
    ];
    for (const [name, list] of cases) {
      sessions = list;
      const { page, onNeedCommit } = await render(task('t1', 'running'));
      await click(find(page, 'Done — run checks'));
      expect(page.querySelector('[role="alert"]')!.textContent, name).toBe(t('en-US', 'tasks.done.agentBusy'));
      expect(calls('changes_summary'), name).toEqual([]);
      expect(calls('task_done'), name).toEqual([]);
      expect(onNeedCommit, name).not.toHaveBeenCalled();
      act(() => root?.unmount());
      container?.remove();
    }
    sessions = [session('idle', { session_id: 'r', role: 'repair' })];
    const { page } = await render(task('t1', 'running'));
    await click(find(page, 'Done — run checks'));
    expect(calls('task_done')).toEqual([{ taskId: 't1', commitMessage: null }]);
  });

  it('does not send anything when the sessions cannot be read', async () => {
    tauri.invoke.mockImplementation(async (command: string) => {
      if (command === 'task_sessions') throw { code: 'internal', message: 'raw' };
      return undefined;
    });
    const { page } = await render(task('t1', 'running'));
    await click(find(page, 'Done — run checks'));
    expect(calls('task_done')).toEqual([]);
    expect(page.querySelector('[role="alert"]')).not.toBeNull();
  });

  it('a clean summary that arrives after the task is no longer the selected one sends nothing', async () => {
    let release: (value: unknown) => void = () => undefined;
    summaryHandler = () => new Promise(resolve => { release = resolve; });
    const { page } = await render(task('t1', 'running'));
    await click(find(page, 'Done — run checks'));
    selected = () => false;
    await act(async () => { release(summary(false)); });
    await flush();
    expect(calls('task_done')).toEqual([]);
  });

  it('a clean summary that arrives after the component was unmounted sends nothing', async () => {
    let release: (value: unknown) => void = () => undefined;
    summaryHandler = () => new Promise(resolve => { release = resolve; });
    const { page } = await render(task('t1', 'running'));
    await click(find(page, 'Done — run checks'));
    act(() => root?.unmount());
    await act(async () => { release(summary(false)); });
    await flush();
    expect(calls('task_done')).toEqual([]);
    expect(page.textContent).toBe('');
  });

  it('a read that finishes after the task changed shows nothing on the new task', async () => {
    let fail: (err: unknown) => void = () => undefined;
    summaryHandler = () => new Promise((_, reject) => { fail = reject; });
    const { page, rerender, onNeedCommit } = await render(task('t1', 'running'));
    await click(find(page, 'Done — run checks'));
    await rerender(task('t2', 'running'));
    summaryHandler = () => summary(false);
    await act(async () => { fail({ code: 'internal', message: 'late' }); });
    await flush();
    expect(page.querySelector('[role="alert"]')).toBeNull();
    expect((find(page, 'Done — run checks') as HTMLButtonElement).disabled).toBe(false);
    expect(onNeedCommit).not.toHaveBeenCalled();
    expect(calls('task_done')).toEqual([]);
  });
});

describe('"Done — run checks" progress', () => {
  const status = (page: HTMLElement) => page.querySelector('[role="status"]')?.textContent ?? null;
  const doneButton = (page: HTMLElement) => find(page, 'Done — run checks') as HTMLButtonElement;

  it('says it is checking the agent while the sessions are being read', async () => {
    const base = tauri.invoke.getMockImplementation()!;
    tauri.invoke.mockImplementation(async (command: string, args?: Record<string, unknown>) =>
      command === 'task_sessions' ? new Promise(() => undefined) : base(command, args));
    const { page } = await render(task('t1', 'running'));
    expect(status(page)).toBeNull();
    await click(doneButton(page));
    expect(status(page)).toBe(t('en-US', 'tasks.done.progress.agent'));
    expect(calls('changes_summary')).toEqual([]);
  });

  it('says it is reading changes, disables the button and sends nothing twice', async () => {
    let release: (value: unknown) => void = () => undefined;
    summaryHandler = () => new Promise(resolve => { release = resolve; });
    const { page, onNeedCommit } = await render(task('t1', 'running'));
    await click(doneButton(page));
    expect(calls('task_sessions')).toHaveLength(1);
    expect(calls('changes_summary')).toHaveLength(1);
    expect(doneButton(page).disabled).toBe(true);
    expect(doneButton(page).getAttribute('aria-busy')).toBe('true');
    expect(status(page)).toBe(t('en-US', 'tasks.done.progress.changes'));
    await click(doneButton(page));
    expect(calls('task_sessions')).toHaveLength(1);
    expect(calls('changes_summary')).toHaveLength(1);
    await act(async () => { release(summary(true)); });
    await flush();
    expect(onNeedCommit.mock.calls).toEqual([['t1']]);
    expect(status(page)).toBeNull();
    expect(doneButton(page).getAttribute('aria-busy')).toBe('false');
  });

  it('says it is starting the checks while task_done is pending', async () => {
    let release: () => void = () => undefined;
    doneHandler = () => new Promise<void>(resolve => { release = resolve; });
    const { page } = await render(task('t1', 'running'));
    await click(doneButton(page));
    expect(calls('task_done')).toHaveLength(1);
    expect(status(page)).toBe(t('en-US', 'tasks.done.progress.starting'));
    await act(async () => { release(); });
    await flush();
    expect(status(page)).toBeNull();
  });

  it('clears the progress text when a step fails', async () => {
    sessions = [session('active')];
    const { page } = await render(task('t1', 'running'));
    await click(doneButton(page));
    expect(page.querySelector('[role="alert"]')).not.toBeNull();
    expect(status(page)).toBeNull();
    sessions = [session('idle')];
    summaryHandler = () => { throw { code: 'git_failed', message: 'raw' }; };
    await click(doneButton(page));
    expect(page.querySelector('[role="alert"]')).not.toBeNull();
    expect(status(page)).toBeNull();
    expect(doneButton(page).disabled).toBe(false);
  });

  it('shows no progress of the previous task after the task changed', async () => {
    summaryHandler = () => new Promise(() => undefined);
    const { page, rerender } = await render(task('t1', 'running'));
    await click(doneButton(page));
    expect(status(page)).not.toBeNull();
    await rerender(task('t2', 'running'));
    expect(status(page)).toBeNull();
  });

  it('has the progress text in zh-TW', async () => {
    summaryHandler = () => new Promise(() => undefined);
    container = document.createElement('div');
    document.body.appendChild(container);
    root = createRoot(container);
    await act(async () => { root?.render(<LanguageProvider locale="zh-TW"><TaskDoneActions task={task('t1', 'running')} onChanged={vi.fn()} onNeedCommit={vi.fn()} isSelected={() => true}/></LanguageProvider>); });
    await click(find(container, t('zh-TW', 'tasks.action.done')));
    expect(status(container)).toBe(t('zh-TW', 'tasks.done.progress.changes'));
  });
});

describe('"Re-run checks"', () => {
  it('is shown in verifying for errored, cancelled, failed and for no check row; not for passed or running rows', async () => {
    const cases: [string, CheckView[], boolean][] = [
      ['errored', [check('errored')], true], ['cancelled', [check('cancelled')], true], ['failed', [check('failed')], true],
      ['outcome_unknown', [check('outcome_unknown')], true],
      ['no row', [], true], ['passed', [check('passed')], false], ['running', [check('running'), check('failed')], false],
    ];
    for (const [name, rows, shown] of cases) {
      checks = rows;
      const { page } = await render(task('t1', 'verifying'));
      expect(buttons(page), name).toEqual(shown ? ['Re-run checks'] : []);
      act(() => root?.unmount());
      container?.remove();
    }
  });

  it('is not shown, and nothing is polled, outside verifying', async () => {
    checks = [check('failed')];
    const { page } = await render(task('t1', 'running'));
    expect(buttons(page)).not.toContain('Re-run checks');
    expect(calls('checks_list')).toEqual([]);
  });

  it('calls checks_run with the task id and no other re-run command', async () => {
    checks = [check('errored')];
    const { page, onChanged } = await render(task('t1', 'verifying'));
    await click(find(page, 'Re-run checks'));
    expect(calls('checks_run')).toEqual([{ taskId: 't1' }]);
    expect(tauri.invoke.mock.calls.some(c => String(c[0]).includes('rerun'))).toBe(false);
    expect(onChanged).toHaveBeenCalled();
  });

  it('shows a refused run with the text of its code', async () => {
    checks = [];
    runHandler = () => { throw { code: 'checks_config_invalid', message: 'raw' }; };
    const { page } = await render(task('t1', 'verifying'));
    await click(find(page, 'Re-run checks'));
    expect(page.querySelector('[role="alert"]')!.textContent).toBe(t('en-US', 'checks.error.checks_config_invalid'));
    runHandler = () => { throw { code: 'conflict', message: 'raw' }; };
    await click(find(page, 'Re-run checks'));
    expect(page.querySelector('[role="alert"]')!.textContent).toBe(t('en-US', 'checks.error.conflict'));
    runHandler = () => { throw { code: 'worktree_not_ready', message: 'raw' }; };
    await click(find(page, 'Re-run checks'));
    expect(page.querySelector('[role="alert"]')!.textContent).toBe(t('en-US', 'checks.error.worktree_not_ready'));
  });
});
