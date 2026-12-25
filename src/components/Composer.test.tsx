import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const tauri = vi.hoisted(() => ({ invoke: vi.fn() }));
vi.mock('@tauri-apps/api/core', () => ({ invoke: tauri.invoke }));
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import taskFixture from '../../src-tauri/tests/fixtures/ipc/task_view.json';
import transcriptFixture from '../../src-tauri/tests/fixtures/ipc/transcript_page.json';
import { STOP_HINT_MS, TaskComposer } from './Composer';
import { LanguageProvider } from '../i18n/context';
import type { Locale } from '../i18n/language';
import { catalogs } from '../i18n/messages';
import type { TaskState } from '../ipc/contract';
import { TASK_ERROR_CODES, type TaskView } from '../ipc/tasks';
import type { TaskSessionView } from '../ipc/transcript';

(globalThis as typeof globalThis & { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const internals = window as unknown as Record<string, unknown>;
const en = catalogs['en-US'];
const zh = catalogs['zh-TW'];
const SESSION = (transcriptFixture.single as TaskSessionView[])[0]!;
let root: Root | undefined;
let container: HTMLDivElement | undefined;

const task = (state: TaskState): TaskView => ({ ...(taskFixture.view as TaskView), state, interruption: null });
const session = (state: TaskSessionView['state']): TaskSessionView => ({ ...SESSION, state });
const IDLE = session('idle');
const RUNNING = session('active');

function ui(t: TaskView, s: TaskSessionView, locale: Locale, onChanged: () => void) {
  return <LanguageProvider locale={locale}><TaskComposer task={t} session={s} onChanged={onChanged}/></LanguageProvider>;
}
async function render(t: TaskView, s: TaskSessionView, locale: Locale = 'en-US') {
  container = document.createElement('div');
  document.body.appendChild(container);
  root = createRoot(container);
  const onChanged = vi.fn();
  await act(async () => { root?.render(ui(t, s, locale, onChanged)); });
  return {
    page: container,
    onChanged,
    rerender: async (nt: TaskView, ns: TaskSessionView) => { await act(async () => { root?.render(ui(nt, ns, locale, onChanged)); }); },
  };
}
const calls = (command: string) => tauri.invoke.mock.calls.filter(c => c[0] === command);
const textarea = (page: HTMLElement) => page.querySelector<HTMLTextAreaElement>('textarea')!;
const sendButton = (page: HTMLElement) => page.querySelector<HTMLButtonElement>('button[type="submit"]')!;
const named = (page: HTMLElement, text: string) => [...page.querySelectorAll<HTMLButtonElement>('button')].find(b => b.textContent?.trim() === text);
async function type(page: HTMLElement, text: string) {
  await act(async () => {
    const setter = Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!;
    setter.call(textarea(page), text);
    textarea(page).dispatchEvent(new Event('input', { bubbles: true }));
  });
}
async function click(el: HTMLElement | undefined) {
  expect(el).toBeDefined();
  await act(async () => { el!.click(); });
}
const advance = (ms: number) => act(async () => { await vi.advanceTimersByTimeAsync(ms); });

beforeEach(() => {
  internals.__TAURI_INTERNALS__ = {};
  tauri.invoke.mockReset();
  tauri.invoke.mockResolvedValue(undefined);
});
afterEach(() => {
  vi.useRealTimers();
  act(() => root?.unmount());
  root = undefined;
  container?.remove();
  delete internals.__TAURI_INTERNALS__;
});

describe('TaskComposer', () => {
  it('sends the text as typed (indentation and trailing newline kept) to task_prompt, clears the draft and tells the shell', async () => {
    const { page, onChanged } = await render(task('running'), IDLE);
    const text = '  fix the bug\n    indented line\n';
    await type(page, text);
    await click(sendButton(page));
    expect(calls('task_prompt')).toEqual([['task_prompt', { taskId: taskFixture.view.task_id, text }]]);
    expect(textarea(page).value).toBe('');
    expect(onChanged).toHaveBeenCalledTimes(1);
  });

  it('shows Stop only while a turn is running, and disables send then', async () => {
    const idle = await render(task('running'), IDLE);
    expect(named(idle.page, 'Stop')).toBeUndefined();
    await type(idle.page, 'hello');
    expect(sendButton(idle.page).disabled).toBe(false);
    await idle.rerender(task('running'), RUNNING);
    expect(named(idle.page, 'Stop')).toBeDefined();
    expect(idle.page.textContent).toContain('Agent is working…');
    expect(sendButton(idle.page).disabled).toBe(true);
    await idle.rerender(task('running'), IDLE);
    expect(named(idle.page, 'Stop')).toBeUndefined();
    expect(sendButton(idle.page).disabled).toBe(false);
  });

  it('says that a waiting prompt has not reached the agent, only until its turn runs', async () => {
    for (const [locale, catalog] of [['en-US', en], ['zh-TW', zh]] as const) {
      const { page, rerender } = await render(task('running'), { ...IDLE, prompt_waiting: true }, locale);
      expect(page.textContent).toContain(catalog['composer.waiting']);
      expect(catalog['composer.waiting']).toContain('default');
      expect(page.textContent).not.toContain(catalog['composer.working']);
      expect(named(page, catalog['composer.stop'])).toBeDefined();
      await rerender(task('running'), { ...RUNNING, prompt_waiting: true });
      expect(page.textContent).toContain(catalog['composer.working']);
      expect(page.textContent).not.toContain(catalog['composer.waiting']);
      act(() => root?.unmount());
    }
  });

  it('does not send while a turn runs, not even with Enter', async () => {
    const { page } = await render(task('running'), RUNNING);
    await type(page, 'hello');
    await act(async () => { textarea(page).dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true })); });
    expect(calls('task_prompt')).toHaveLength(0);
    expect(textarea(page).value).toBe('hello');
  });

  it('sends once when the send button and Enter are pressed again while the request is in flight', async () => {
    let finish!: () => void;
    tauri.invoke.mockImplementation(() => new Promise<void>(resolve => { finish = resolve; }));
    const { page } = await render(task('running'), IDLE);
    await type(page, 'hello');
    await click(sendButton(page));
    await click(sendButton(page));
    await act(async () => { textarea(page).form!.requestSubmit(); });
    expect(calls('task_prompt')).toHaveLength(1);
    expect(sendButton(page).disabled).toBe(true);
    await act(async () => { finish(); });
    expect(textarea(page).value).toBe('');
    expect(calls('task_prompt')).toHaveLength(1);
  });

  it('keeps the text and shows the error when sending fails (en and zh-TW)', async () => {
    tauri.invoke.mockRejectedValue({ code: 'transition_refused', message: 'raw' });
    const { page, onChanged } = await render(task('running'), IDLE);
    await type(page, 'keep me');
    await click(sendButton(page));
    expect(textarea(page).value).toBe('keep me');
    expect(page.querySelector('[role="alert"]')?.textContent).toBe(en['tasks.error.transition_refused']);
    expect(onChanged).not.toHaveBeenCalled();
    expect(sendButton(page).disabled).toBe(false);
    await act(async () => { root?.unmount(); });
    container?.remove();
    tauri.invoke.mockRejectedValue({ code: 'bad_objective', message: 'raw' });
    const zhPage = await render(task('running'), IDLE, 'zh-TW');
    await type(zhPage.page, 'x');
    await click(sendButton(zhPage.page));
    expect(zhPage.page.querySelector('[role="alert"]')?.textContent).toBe(zh['composer.error.bad_objective']);
    expect(zh['composer.error.bad_objective']).toContain('20,000');
  });

  it('fills in the backend message where the text asks for it', async () => {
    tauri.invoke.mockRejectedValue({ code: 'sensitive_files', message: '.env' });
    const { page } = await render(task('running'), IDLE);
    await type(page, 'x');
    await click(sendButton(page));
    expect(page.querySelector('[role="alert"]')?.textContent).toBe(en['tasks.error.sensitive_files'].replace('{message}', '.env'));
  });

  it('has an en and a zh-TW text for every task error code a Composer action can show', () => {
    for (const code of [...TASK_ERROR_CODES, 'starting', 'startup_failed']) {
      const key = `tasks.error.${code}` as keyof typeof en;
      expect(en[key], `en ${code}`).toBeTruthy();
      expect(zh[key], `zh ${code}`).toBeTruthy();
    }
    for (const key of ['composer.error.no_live_turn', 'composer.error.bad_objective'] as const) {
      expect(en[key]).toBeTruthy();
      expect(zh[key]).toBeTruthy();
    }
  });

  it('Stop calls task_stop_turn once and never task_pause', async () => {
    const { page, onChanged } = await render(task('running'), RUNNING);
    await click(named(page, 'Stop'));
    expect(calls('task_stop_turn')).toEqual([['task_stop_turn', { taskId: taskFixture.view.task_id }]]);
    expect(calls('task_pause')).toHaveLength(0);
    expect(onChanged).toHaveBeenCalled();
  });

  it('shows no_live_turn when Stop is refused, reads the state again and starts no Pause timer', async () => {
    vi.useFakeTimers();
    tauri.invoke.mockRejectedValue({ code: 'no_live_turn', message: 'raw' });
    const { page, onChanged } = await render(task('running'), RUNNING);
    await click(named(page, 'Stop'));
    expect(page.querySelector('[role="alert"]')?.textContent).toBe(en['composer.error.no_live_turn']);
    expect(onChanged).toHaveBeenCalledTimes(1);
    await advance(STOP_HINT_MS + 1000);
    expect(page.textContent).not.toContain(en['composer.stopHint']);
  });

  it('stop_hint_after_10s: still running 10 s after Stop offers Pause, which calls task_pause once', async () => {
    vi.useFakeTimers();
    const { page } = await render(task('running'), RUNNING);
    await click(named(page, 'Stop'));
    await advance(STOP_HINT_MS - 1);
    expect(page.textContent).not.toContain(en['composer.stopHint']);
    await advance(1);
    expect(page.textContent).toContain('The agent has not stopped yet. Pause the task to end the agent process.');
    expect(calls('task_pause')).toHaveLength(0);
    const pause = named(page, 'Pause');
    await click(pause);
    await click(pause);
    expect(calls('task_pause')).toEqual([['task_pause', { taskId: taskFixture.view.task_id }]]);
  });

  it('the hint is 10 s, not another number', async () => {
    vi.useFakeTimers();
    expect(STOP_HINT_MS).toBe(10_000);
    const { page } = await render(task('running'), RUNNING);
    await click(named(page, 'Stop'));
    await advance(9_999);
    expect(named(page, 'Pause')).toBeUndefined();
    await advance(1);
    expect(named(page, 'Pause')).toBeDefined();
  });

  it('shows no hint when the turn ended while the Stop request was still in flight', async () => {
    vi.useFakeTimers();
    let finish!: () => void;
    tauri.invoke.mockImplementation(() => new Promise<void>(resolve => { finish = resolve; }));
    const { page, rerender } = await render(task('running'), RUNNING);
    await click(named(page, 'Stop'));
    await rerender(task('running'), IDLE);
    await act(async () => { finish(); });
    await advance(STOP_HINT_MS + 1000);
    expect(page.textContent).not.toContain(en['composer.stopHint']);
    expect(named(page, 'Pause')).toBeUndefined();
  });

  it('shows no hint when the turn ended and the next one started within the 10 s of an earlier Stop', async () => {
    vi.useFakeTimers();
    const { page, rerender } = await render(task('running'), RUNNING);
    await click(named(page, 'Stop'));
    await advance(STOP_HINT_MS - 2000);
    await rerender(task('running'), IDLE);
    await rerender(task('running'), RUNNING);
    await advance(STOP_HINT_MS);
    expect(named(page, 'Pause')).toBeUndefined();
  });

  it('moves the focus to the input when Stop disappears with the turn', async () => {
    const { page, rerender } = await render(task('running'), RUNNING);
    named(page, 'Stop')!.focus();
    expect(document.activeElement).toBe(named(page, 'Stop'));
    await rerender(task('running'), IDLE);
    expect(document.activeElement).toBe(textarea(page));
  });

  it('does not take the focus from somewhere else when the turn ends', async () => {
    const { page, rerender } = await render(task('running'), RUNNING);
    const other = document.createElement('input');
    document.body.appendChild(other);
    other.focus();
    await rerender(task('running'), IDLE);
    expect(document.activeElement).toBe(other);
    other.remove();
    expect(textarea(page)).toBeDefined();
  });

  it('shows no attachment button outside preview mode', async () => {
    const { page } = await render(task('running'), IDLE);
    expect(page.querySelector('.icon-button')).toBeNull();
    expect(page.textContent).not.toMatch(/preview/i);
    expect(page.innerHTML).not.toMatch(/preview/i);
  });

  it('hidden keeps the form mounted, and the draft with it', async () => {
    const { page } = await render(task('running'), IDLE);
    await type(page, 'draft');
    await act(async () => { root?.render(<LanguageProvider locale="en-US"><TaskComposer task={task('running')} session={IDLE} onChanged={() => undefined} hidden/></LanguageProvider>); });
    const form = page.querySelector<HTMLFormElement>('form.composer')!;
    expect(form.hidden).toBe(true);
    expect(textarea(page).value).toBe('draft');
  });

  it('shows no hint when the turn ended before 10 s', async () => {
    vi.useFakeTimers();
    const { page, rerender } = await render(task('running'), RUNNING);
    await click(named(page, 'Stop'));
    await advance(4000);
    await rerender(task('running'), IDLE);
    await advance(STOP_HINT_MS);
    expect(page.textContent).not.toContain(en['composer.stopHint']);
    expect(named(page, 'Pause')).toBeUndefined();
  });

  it('a turn that starts after an earlier Stop does not inherit its timer', async () => {
    vi.useFakeTimers();
    const { page, rerender } = await render(task('running'), RUNNING);
    await click(named(page, 'Stop'));
    await advance(2000);
    await rerender(task('running'), IDLE);
    await advance(2000);
    await rerender(task('running'), RUNNING);
    await advance(STOP_HINT_MS);
    expect(page.textContent).not.toContain(en['composer.stopHint']);
  });

  it('hides the hint once the turn ends', async () => {
    vi.useFakeTimers();
    const { page, rerender } = await render(task('running'), RUNNING);
    await click(named(page, 'Stop'));
    await advance(STOP_HINT_MS);
    expect(named(page, 'Pause')).toBeDefined();
    await rerender(task('running'), IDLE);
    expect(named(page, 'Pause')).toBeUndefined();
  });

  it('composer_disabled_while_awaiting_approval: input and send are disabled, Stop and the Pause hint still work', async () => {
    vi.useFakeTimers();
    const { page } = await render(task('awaiting_approval'), session('awaiting_permission'));
    expect(textarea(page).readOnly).toBe(true);
    expect(textarea(page).disabled).toBe(false);
    textarea(page).focus();
    expect(document.activeElement).toBe(textarea(page));
    expect(sendButton(page).disabled).toBe(true);
    expect(page.textContent).toContain('Answer the approval above first');
    const stop = named(page, 'Stop');
    expect(stop?.disabled).toBe(false);
    await click(stop);
    expect(calls('task_stop_turn')).toHaveLength(1);
    await advance(STOP_HINT_MS);
    await click(named(page, 'Pause'));
    expect(calls('task_pause')).toHaveLength(1);
  });

  it('disables input and send, with a note, while the task is not running', async () => {
    const { page } = await render(task('verifying'), IDLE);
    expect(textarea(page).disabled).toBe(true);
    expect(sendButton(page).disabled).toBe(true);
    expect(page.textContent).toContain(en['composer.notRunning']);
  });

  it('keeps the draft out of a task that was left: unmounting during a send does not write state', async () => {
    let finish!: () => void;
    tauri.invoke.mockImplementation(() => new Promise<void>(resolve => { finish = resolve; }));
    const errors = vi.spyOn(console, 'error').mockImplementation(() => undefined);
    const { page, onChanged } = await render(task('running'), IDLE);
    await type(page, 'hello');
    await click(sendButton(page));
    await act(async () => { root?.unmount(); });
    await act(async () => { finish(); });
    expect(errors).not.toHaveBeenCalled();
    expect(onChanged).toHaveBeenCalledTimes(1);
    errors.mockRestore();
  });
});
