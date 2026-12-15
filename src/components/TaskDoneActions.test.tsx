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
let doneHandler: (args: Record<string, unknown>) => unknown;
let runHandler: (args: Record<string, unknown>) => unknown;
let checks: CheckView[];
let root: Root | undefined;
let container: HTMLDivElement | undefined;
const flush = () => act(async () => { await new Promise(r => setTimeout(r, 0)); await new Promise(r => setTimeout(r, 0)); });
const calls = (command: string) => tauri.invoke.mock.calls.filter(c => c[0] === command).map(c => c[1]);

function tree(view: TaskView, onChanged = vi.fn(), onNeedCommit = vi.fn()) {
  return <LanguageProvider locale="en-US"><TaskDoneActions task={view} onChanged={onChanged} onNeedCommit={onNeedCommit}/></LanguageProvider>;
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
  doneHandler = () => undefined;
  runHandler = () => undefined;
  checks = [];
  tauri.invoke.mockReset();
  tauri.invoke.mockImplementation(async (command: string, args?: Record<string, unknown>) => {
    if (command === 'changes_summary') return summaryHandler();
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

  it('shows the backend refusal (session not idle) and can be tried again', async () => {
    doneHandler = () => { throw { code: 'session_failed', message: 'raw' }; };
    const { page } = await render(task('t1', 'running'));
    await click(find(page, 'Done — run checks'));
    expect(page.querySelector('[role="alert"]')!.textContent).toBe(t('en-US', 'tasks.error.session_failed'));
    expect((find(page, 'Done — run checks') as HTMLButtonElement).disabled).toBe(false);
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

describe('"Re-run checks"', () => {
  it('is shown in verifying for errored, cancelled, failed and for no check row; not for passed or running rows', async () => {
    const cases: [string, CheckView[], boolean][] = [
      ['errored', [check('errored')], true], ['cancelled', [check('cancelled')], true], ['failed', [check('failed')], true],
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
    expect(page.querySelector('[role="alert"]')!.textContent).toBe(t('en-US', 'tasks.error.checks_config_invalid'));
    runHandler = () => { throw { code: 'conflict', message: 'raw' }; };
    await click(find(page, 'Re-run checks'));
    expect(page.querySelector('[role="alert"]')!.textContent).toBe(t('en-US', 'tasks.error.checks_running'));
  });
});
