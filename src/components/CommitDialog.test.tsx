import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const tauri = vi.hoisted(() => ({ invoke: vi.fn() }));
vi.mock('@tauri-apps/api/core', () => ({ invoke: tauri.invoke }));
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import fixture from '../../src-tauri/tests/fixtures/ipc/changes_summary.json';
import { CommitDialog, isDirty } from './CommitDialog';
import { LanguageProvider } from '../i18n/context';
import type { Locale } from '../i18n/language';
import { catalogs, t } from '../i18n/messages';
import { isChangesSummary, type ChangesSummary } from '../ipc/changes';
import { TASK_ERROR_CODES } from '../ipc/tasks';

(globalThis as typeof globalThis & { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
const internals = window as unknown as Record<string, unknown>;

function summary(): ChangesSummary {
  const value: unknown = structuredClone(fixture.summary);
  if (!isChangesSummary(value)) throw new Error('changes_summary.json does not match ChangesSummary');
  return value;
}

let doneHandler: (args: Record<string, unknown>) => unknown;
let summaryHandler: (args: Record<string, unknown>) => unknown;
let root: Root | undefined;
let container: HTMLDivElement | undefined;

interface Handlers { onClose: ReturnType<typeof vi.fn>; onCommitted: ReturnType<typeof vi.fn>; onBusyChange: ReturnType<typeof vi.fn> }

function tree(taskId: string, h: Handlers, locale: Locale, taskTitle?: string) {
  return <LanguageProvider locale={locale}>
    <CommitDialog taskId={taskId} taskTitle={taskTitle} onClose={h.onClose} onCommitted={h.onCommitted} onBusyChange={h.onBusyChange}/>
  </LanguageProvider>;
}

async function render(taskId = 'tsk_a', locale: Locale = 'en-US', taskTitle?: string) {
  container = document.createElement('div');
  document.body.appendChild(container);
  root = createRoot(container);
  const h: Handlers = { onClose: vi.fn(), onCommitted: vi.fn(), onBusyChange: vi.fn() };
  await act(async () => { root?.render(tree(taskId, h, locale, taskTitle)); });
  await flush();
  const rerender = (id: string) => act(async () => { root?.render(tree(id, h, locale, taskTitle)); });
  return { page: container, h, rerender };
}

const flush = () => act(async () => { await new Promise(r => setTimeout(r, 0)); await new Promise(r => setTimeout(r, 0)); });
const field = (page: HTMLElement) => page.querySelector<HTMLTextAreaElement>('textarea')!;
const button = (page: HTMLElement, label: string) => [...page.querySelectorAll<HTMLButtonElement>('button')].find(b => b.textContent === label)!;
const commitButton = (page: HTMLElement) => button(page, 'Commit and run checks') ?? button(page, 'Committing…');
const doneCalls = () => tauri.invoke.mock.calls.filter(c => c[0] === 'task_done').map(c => c[1]);

async function type(page: HTMLElement, value: string) {
  const area = field(page);
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!.call(area, value);
    area.dispatchEvent(new Event('input', { bubbles: true }));
  });
}
async function press(target: Element, key: string, init: KeyboardEventInit = {}) {
  await act(async () => { target.dispatchEvent(new KeyboardEvent('keydown', { key, bubbles: true, cancelable: true, ...init })); });
}

beforeEach(() => {
  internals.__TAURI_INTERNALS__ = {};
  doneHandler = () => undefined;
  summaryHandler = () => summary();
  tauri.invoke.mockReset();
  tauri.invoke.mockImplementation(async (command: string, args?: Record<string, unknown>) => {
    if (command === 'changes_summary') return summaryHandler(args ?? {});
    if (command === 'task_done') return doneHandler(args ?? {});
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

describe('CommitDialog', () => {
  it('lists the changed files as text, with the status counts', async () => {
    const { page } = await render();
    const list = page.querySelector('.changes-files')!;
    const items = [...list.querySelectorAll('li')].map(li => li.textContent);
    expect(items).toHaveLength(4);
    expect(items.join('\n')).toContain('<script>alert(1)</script>.md');
    expect(items.join('\n')).toContain('src/old name.ts → src/新 名稱.ts');
    expect(list.querySelector('script')).toBeNull();
    expect(page.textContent).toContain('Staged 1 · Unstaged 2 · Untracked 2');
    expect(tauri.invoke).toHaveBeenCalledWith('changes_summary', { taskId: 'tsk_a' });
  });

  it('has no draft button and never invokes task_commit_draft', async () => {
    const { page } = await render();
    await type(page, 'fix: x');
    await act(async () => { commitButton(page).click(); });
    expect(page.textContent?.toLowerCase()).not.toContain('draft');
    expect(tauri.invoke.mock.calls.some(c => String(c[0]).includes('draft'))).toBe(false);
  });

  it('sends exactly the text of the field, with surrounding whitespace and lines intact', async () => {
    const { page, h } = await render();
    const text = '  feat: add login\n\n  body line 1\nbody line 2  \n\n';
    await type(page, text);
    await act(async () => { commitButton(page).click(); });
    await flush();
    expect(doneCalls()).toEqual([{ taskId: 'tsk_a', commitMessage: text }]);
    expect(h.onCommitted).toHaveBeenCalledWith('tsk_a');
  });

  it('disables the button for an empty or whitespace-only message, as the backend refuses it', async () => {
    const { page } = await render();
    expect(commitButton(page).disabled).toBe(true);
    for (const blank of [' ', '\n\t ', ' ', '\u0085', '　']) {
      await type(page, blank);
      expect(commitButton(page).disabled, JSON.stringify(blank)).toBe(true);
    }
    await type(page, 'x');
    expect(commitButton(page).disabled).toBe(false);
    await type(page, 'x'.repeat(8_001));
    expect(commitButton(page).disabled).toBe(true);
    await type(page, 'x'.repeat(8_000));
    expect(commitButton(page).disabled).toBe(false);
    await type(page, 'a\u0000b');
    expect(commitButton(page).disabled).toBe(true);
    expect(doneCalls()).toEqual([]);
  });

  it('sends one request while it runs: repeated clicks, Escape, Cancel and typing do nothing', async () => {
    let release: () => void = () => undefined;
    doneHandler = () => new Promise<void>(resolve => { release = resolve; });
    const { page, h } = await render();
    await type(page, 'fix: once');
    await act(async () => { commitButton(page).click(); });
    expect(commitButton(page).disabled).toBe(true);
    expect(commitButton(page).textContent).toBe('Committing…');
    expect(field(page).disabled).toBe(true);
    expect(button(page, 'Cancel').disabled).toBe(true);
    await act(async () => { commitButton(page).click(); commitButton(page).click(); button(page, 'Cancel').click(); });
    await press(page.querySelector('[role="dialog"]')!, 'Escape');
    await press(field(page), 'Escape');
    expect(h.onClose).not.toHaveBeenCalled();
    expect(doneCalls()).toHaveLength(1);
    expect(h.onBusyChange).toHaveBeenLastCalledWith(true);
    await act(async () => { release(); });
    await flush();
    expect(doneCalls()).toHaveLength(1);
    expect(h.onCommitted).toHaveBeenCalledTimes(1);
    expect(h.onBusyChange).toHaveBeenLastCalledWith(false);
  });

  it('Escape and Cancel close the dialog when idle', async () => {
    const { page, h } = await render();
    await press(page.querySelector('[role="dialog"]')!, 'Escape');
    expect(h.onClose).toHaveBeenCalledTimes(1);
    await act(async () => { button(page, 'Cancel').click(); });
    expect(h.onClose).toHaveBeenCalledTimes(2);
    expect(doneCalls()).toEqual([]);
  });

  it('keeps the dialog and the typed text after a failure, shows the code text, and allows a second try', async () => {
    doneHandler = () => { throw { code: 'sensitive_files', message: 'raw' }; };
    const { page, h } = await render();
    const text = '\n  fix: keep me  \nsecond line';
    await type(page, text);
    await act(async () => { commitButton(page).click(); });
    await flush();
    expect(page.querySelector('[role="alert"]')!.textContent).toBe(t('en-US', 'tasks.error.sensitive_files', { message: 'raw' }));
    expect(field(page).value).toBe(text);
    expect(field(page).disabled).toBe(false);
    expect(commitButton(page).disabled).toBe(false);
    expect(h.onClose).not.toHaveBeenCalled();
    expect(h.onCommitted).not.toHaveBeenCalled();
    expect(h.onBusyChange).toHaveBeenLastCalledWith(false);
    doneHandler = () => undefined;
    await act(async () => { commitButton(page).click(); });
    await flush();
    expect(doneCalls()).toEqual([{ taskId: 'tsk_a', commitMessage: text }, { taskId: 'tsk_a', commitMessage: text }]);
    expect(h.onCommitted).toHaveBeenCalledTimes(1);
  });

  it('says how to set the commit identity, keeps the text, and sends again on the next click', async () => {
    doneHandler = () => { throw { code: 'commit_identity_missing', message: 'raw' }; };
    const { page, h } = await render();
    await type(page, 'fix: keep me');
    await act(async () => { commitButton(page).click(); });
    await flush();
    expect(page.querySelector('[role="alert"]')!.textContent).toContain('git config --global user.name');
    expect(field(page).value).toBe('fix: keep me');
    expect(h.onClose).not.toHaveBeenCalled();
    await act(async () => { commitButton(page).click(); });
    await flush();
    expect(doneCalls()).toHaveLength(2);
  });

  it('shows what Git said as plain text', async () => {
    doneHandler = () => { throw { code: 'git_failed', message: '<img src=x>' }; };
    const { page } = await render();
    await type(page, 'x');
    await act(async () => { commitButton(page).click(); });
    await flush();
    const alert = page.querySelector('[role="alert"]')!;
    expect(alert.textContent).toContain('<img src=x>');
    expect(alert.textContent).not.toContain('{message}');
    expect(alert.querySelector('img')).toBeNull();
  });

  it('shows the raw message for a code it does not know', async () => {
    doneHandler = () => { throw { code: 'zzz', message: 'boom' }; };
    const { page } = await render();
    await type(page, 'x');
    await act(async () => { commitButton(page).click(); });
    await flush();
    expect(page.querySelector('[role="alert"]')!.textContent).toBe(t('en-US', 'tasks.error.unknown', { message: 'boom' }));
  });

  it('has an English and a Traditional Chinese text for every task error code the dialog can show', async () => {
    for (const code of [...TASK_ERROR_CODES, 'starting', 'startup_failed']) {
      const key = `tasks.error.${code}` as keyof typeof catalogs['en-US'];
      expect(catalogs['en-US'][key], `en-US ${code}`).toBeTruthy();
      expect(catalogs['zh-TW'][key], `zh-TW ${code}`).toBeTruthy();
    }
    doneHandler = () => { throw { code: 'commit_message_required', message: 'raw' }; };
    const { page } = await render('tsk_a', 'zh-TW');
    await type(page, 'x');
    await act(async () => { [...page.querySelectorAll('button')].find(b => b.textContent === catalogs['zh-TW']['tasks.commit.submit'])!.click(); });
    await flush();
    expect(page.querySelector('[role="alert"]')!.textContent).toBe(catalogs['zh-TW']['tasks.error.commit_message_required']);
  });

  it('ignores the result of a request that started for another task', async () => {
    let release: () => void = () => undefined;
    doneHandler = () => new Promise<void>(resolve => { release = resolve; });
    const { page, h, rerender } = await render('tsk_a');
    await type(page, 'fix: for a');
    await act(async () => { commitButton(page).click(); });
    await flush();
    await rerender('tsk_b');
    await flush();
    expect(field(page).value).toBe('');
    expect(commitButton(page).disabled).toBe(true);
    expect(tauri.invoke).toHaveBeenCalledWith('changes_summary', { taskId: 'tsk_b' });
    expect(h.onBusyChange).toHaveBeenLastCalledWith(false);
    await type(page, 'fix: for b');
    await act(async () => { release(); });
    await flush();
    expect(h.onCommitted).toHaveBeenCalledTimes(1);
    expect(h.onCommitted).toHaveBeenCalledWith('tsk_a');
    expect(field(page).value).toBe('fix: for b');
    expect(commitButton(page).disabled).toBe(false);
    expect(page.querySelector('[role="alert"]')).toBeNull();
    expect(h.onClose).not.toHaveBeenCalled();
  });

  it('does not show a late failure of another task', async () => {
    let fail: (err: unknown) => void = () => undefined;
    doneHandler = () => new Promise<void>((_, reject) => { fail = reject; });
    const { page, rerender } = await render('tsk_a');
    await type(page, 'x');
    await act(async () => { commitButton(page).click(); });
    await flush();
    await rerender('tsk_b');
    await act(async () => { fail({ code: 'internal', message: 'late' }); });
    await flush();
    expect(page.querySelector('[role="alert"]')).toBeNull();
  });

  it('cannot commit while the file list is missing; it says why and reads the list again on request', async () => {
    summaryHandler = () => { throw { code: 'worktree_not_ready', message: 'raw' }; };
    const { page } = await render();
    expect(page.textContent).toContain(t('en-US', 'changes.error.worktree_not_ready'));
    expect(page.textContent).toContain(t('en-US', 'tasks.commit.listFailed'));
    expect(page.querySelector('.changes-files')).toBeNull();
    await type(page, 'x');
    expect(commitButton(page).disabled).toBe(true);
    await act(async () => { commitButton(page).click(); });
    expect(doneCalls()).toEqual([]);
    summaryHandler = () => summary();
    await act(async () => { button(page, 'Read the file list again').click(); });
    await flush();
    expect(page.querySelector('.changes-files')).not.toBeNull();
    expect(commitButton(page).disabled).toBe(false);
  });

  it('shows the task name and says the whole worktree is committed', async () => {
    const { page } = await render('tsk_a', 'en-US', 'Fix the login bug');
    expect(page.textContent).toContain('Task: Fix the login bug');
    expect(page.textContent).toContain(t('en-US', 'tasks.commit.scope'));
  });

  it('reads the changes again before sending; a list that differs is shown and nothing is sent that time', async () => {
    const { page, h } = await render();
    await type(page, 'fix: x');
    const changed = summary();
    changed.changes.files.push({ path: 'src/new-file.ts', kind: 'added', binary: false, sensitive: false });
    summaryHandler = () => changed;
    await act(async () => { commitButton(page).click(); });
    await flush();
    expect(doneCalls()).toEqual([]);
    expect(page.textContent).toContain('src/new-file.ts');
    expect(page.querySelector('[role="status"]')!.textContent).toBe(t('en-US', 'tasks.commit.listChanged'));
    expect(field(page).value).toBe('fix: x');
    expect(commitButton(page).disabled).toBe(false);
    expect(h.onCommitted).not.toHaveBeenCalled();
    await act(async () => { commitButton(page).click(); });
    await flush();
    expect(doneCalls()).toEqual([{ taskId: 'tsk_a', commitMessage: 'fix: x' }]);
    expect(page.textContent).not.toContain(t('en-US', 'tasks.commit.listChanged'));
  });

  it('a change of the status counts alone also asks for a new confirmation', async () => {
    const { page } = await render();
    await type(page, 'fix: x');
    const changed = summary();
    changed.status.untracked += 1;
    summaryHandler = () => changed;
    await act(async () => { commitButton(page).click(); });
    await flush();
    expect(doneCalls()).toEqual([]);
    expect(page.textContent).toContain(t('en-US', 'tasks.commit.listChanged'));
  });

  it('sends nothing when the re-read before sending fails, and keeps the dialog and the text', async () => {
    const { page, h } = await render();
    await type(page, 'fix: keep');
    summaryHandler = () => { throw { code: 'git_failed', message: 'status broke' }; };
    await act(async () => { commitButton(page).click(); });
    await flush();
    expect(doneCalls()).toEqual([]);
    expect(page.querySelector('[role="alert"]')!.textContent).toBe(t('en-US', 'changes.error.git_failed', { message: 'status broke' }));
    expect(field(page).value).toBe('fix: keep');
    expect(h.onBusyChange).toHaveBeenLastCalledWith(false);
    expect(h.onClose).not.toHaveBeenCalled();
  });

  it('shows the "agent still working" text when the backend refuses with session_failed', async () => {
    doneHandler = () => { throw { code: 'session_failed', message: 'raw' }; };
    const { page } = await render();
    await type(page, 'x');
    await act(async () => { commitButton(page).click(); });
    await flush();
    expect(page.querySelector('[role="alert"]')!.textContent).toBe(t('en-US', 'tasks.done.agentBusy'));
  });

  it('two clicks before React re-renders still start one request', async () => {
    let release: () => void = () => undefined;
    doneHandler = () => new Promise<void>(resolve => { release = resolve; });
    const { page } = await render();
    await type(page, 'x');
    const submit = commitButton(page);
    const onClick = Object.entries(submit).find(([key]) => key.startsWith('__reactProps'))![1] as { onClick: () => void };
    await act(async () => { onClick.onClick(); onClick.onClick(); });
    await flush();
    expect(doneCalls()).toHaveLength(1);
    await act(async () => { release(); });
    await flush();
  });

  it('traps Tab inside the dialog', async () => {
    const { page } = await render();
    await type(page, 'x');
    const dialog = page.querySelector<HTMLElement>('[role="dialog"]')!;
    expect(dialog.getAttribute('aria-modal')).toBe('true');
    const last = button(page, 'Cancel');
    last.focus();
    const event = new KeyboardEvent('keydown', { key: 'Tab', bubbles: true, cancelable: true });
    await act(async () => { last.dispatchEvent(event); });
    expect(event.defaultPrevented).toBe(true);
    expect(document.activeElement).toBe(field(page));
  });
});

describe('isDirty', () => {
  it('counts staged, unstaged, untracked and conflicted entries, not committed changes since the start', () => {
    const clean = summary();
    clean.status = { ...clean.status, staged: 0, unstaged: 0, untracked: 0, conflicted: 0 };
    expect(clean.changes.files.length).toBeGreaterThan(0);
    expect(isDirty(clean)).toBe(false);
    for (const key of ['staged', 'unstaged', 'untracked', 'conflicted'] as const) {
      expect(isDirty({ ...clean, status: { ...clean.status, [key]: 1 } }), key).toBe(true);
    }
  });
});
