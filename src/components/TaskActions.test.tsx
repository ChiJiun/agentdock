import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const tauri = vi.hoisted(() => ({ invoke: vi.fn() }));
vi.mock('@tauri-apps/api/core', () => ({ invoke: tauri.invoke }));
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import fixture from '../../src-tauri/tests/fixtures/ipc/task_view.json';
import { TaskActions } from './TaskActions';
import { LanguageProvider } from '../i18n/context';
import type { Locale } from '../i18n/language';
import { TASK_STATES, type TaskState } from '../ipc/contract';
import { TASK_ERROR_CODES, type TaskView } from '../ipc/tasks';
import { catalogs } from '../i18n/messages';

(globalThis as typeof globalThis & { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const internals = window as unknown as Record<string, unknown>;
let root: Root | undefined;
let container: HTMLDivElement | undefined;

function view(state: TaskState): TaskView {
  return { ...(fixture.view as TaskView), state, interruption: null };
}

async function render(task: TaskView, onChanged = vi.fn(), locale: Locale = 'en-US') {
  container = document.createElement('div');
  document.body.appendChild(container);
  root = createRoot(container);
  await act(async () => {
    root?.render(<LanguageProvider locale={locale}><TaskActions task={task} onChanged={onChanged}/></LanguageProvider>);
  });
  return { page: container, onChanged };
}

function button(page: HTMLElement, text: string): HTMLButtonElement | undefined {
  return [...page.querySelectorAll('button')].find(b => b.textContent === text);
}

async function click(el: HTMLElement | undefined) {
  expect(el).toBeDefined();
  await act(async () => {
    el!.click();
  });
}

beforeEach(() => {
  internals.__TAURI_INTERNALS__ = {};
  tauri.invoke.mockReset();
  tauri.invoke.mockResolvedValue(undefined);
});

afterEach(() => {
  act(() => root?.unmount());
  root = undefined;
  container?.remove();
  container = undefined;
  delete internals.__TAURI_INTERNALS__;
});

const PAUSE = ['preparing', 'running', 'awaiting_approval', 'verifying', 'review', 'pr', 'ci'];
const NO_CANCEL = ['completed', 'failed', 'cancelled', 'interrupted'];

describe('TaskActions', () => {
  it('pause_and_cancel_by_state', async () => {
    for (const state of TASK_STATES) {
      const { page } = await render(view(state));
      expect(button(page, 'Pause') !== undefined, `Pause in ${state}`).toBe(PAUSE.includes(state));
      expect(button(page, 'Cancel task') !== undefined, `Cancel task in ${state}`).toBe(!NO_CANCEL.includes(state));
      act(() => root?.unmount());
      container?.remove();
    }
  });

  it('pause_and_cancel_invoke_and_notify', async () => {
    const { page, onChanged } = await render(view('running'));
    await click(button(page, 'Pause'));
    expect(tauri.invoke).toHaveBeenLastCalledWith('task_pause', { taskId: fixture.view.task_id });
    expect(onChanged).toHaveBeenCalledTimes(1);
    await click(button(page, 'Cancel task'));
    expect(tauri.invoke).toHaveBeenLastCalledWith('task_cancel', { taskId: fixture.view.task_id });
    expect(onChanged).toHaveBeenCalledTimes(2);
  });

  it('retry_only_when_failed', async () => {
    for (const state of TASK_STATES) {
      const { page } = await render(view(state));
      expect(button(page, 'Retry task') !== undefined, `Retry task in ${state}`).toBe(state === 'failed');
      act(() => root?.unmount());
      container?.remove();
    }
    const { page, onChanged } = await render(view('failed'));
    await click(button(page, 'Retry task'));
    expect(tauri.invoke).toHaveBeenCalledTimes(1);
    expect(tauri.invoke).toHaveBeenCalledWith('task_retry', { taskId: fixture.view.task_id });
    expect(onChanged).toHaveBeenCalledTimes(1);
  });

  it('failure_shows_the_error_and_skips_onChanged', async () => {
    tauri.invoke.mockRejectedValueOnce({ code: 'transition_refused', message: 'raw' });
    const { page, onChanged } = await render(view('running'));
    await click(button(page, 'Pause'));
    expect(page.querySelector('[role="alert"]')?.textContent).toBe('The task cannot do that in its current state.');
    expect(onChanged).not.toHaveBeenCalled();
    expect(button(page, 'Pause')!.disabled).toBe(false);
  });

  it('unknown_failure_shows_its_message', async () => {
    tauri.invoke.mockRejectedValueOnce(new Error('boom'));
    const { page } = await render(view('running'));
    await click(button(page, 'Cancel task'));
    expect(page.querySelector('[role="alert"]')?.textContent).toBe('The task action failed: boom');
  });

  it('buttons_are_disabled_while_the_request_is_pending', async () => {
    let finish: () => void = () => {};
    tauri.invoke.mockReturnValueOnce(new Promise<void>(resolve => {
      finish = resolve;
    }));
    const { page, onChanged } = await render(view('running'));
    await click(button(page, 'Pause'));
    expect(button(page, 'Pause')!.disabled).toBe(true);
    expect(button(page, 'Cancel task')!.disabled).toBe(true);
    await click(button(page, 'Pause'));
    expect(tauri.invoke).toHaveBeenCalledTimes(1);
    await act(async () => {
      finish();
    });
    expect(button(page, 'Pause')!.disabled).toBe(false);
    expect(onChanged).toHaveBeenCalledTimes(1);
  });

  it('error_resets_when_the_task_changes', async () => {
    tauri.invoke.mockRejectedValueOnce({ code: 'transition_refused', message: 'raw' });
    const { page } = await render(view('running'));
    await click(button(page, 'Pause'));
    expect(page.querySelector('[role="alert"]')).not.toBeNull();
    await act(async () => {
      root?.render(<LanguageProvider locale="en-US"><TaskActions task={{ ...view('running'), task_id: 'tsk_other' }} onChanged={vi.fn()}/></LanguageProvider>);
    });
    expect(page.querySelector('[role="alert"]')).toBeNull();
  });

  it('focus_returns_to_the_button_after_a_failure', async () => {
    tauri.invoke.mockRejectedValueOnce({ code: 'transition_refused', message: 'raw' });
    const { page } = await render(view('running'));
    const pause = button(page, 'Pause')!;
    await click(pause);
    await act(async () => { await new Promise(r => setTimeout(r, 10)); });
    expect(document.activeElement).toBe(pause);
  });

  it('zh_tw_labels', async () => {
    const { page } = await render(view('running'), vi.fn(), 'zh-TW');
    expect(button(page, '暫停')).toBeDefined();
    expect(button(page, '取消任務')).toBeDefined();
  });

  it('every_task_error_code_has_text_in_both_locales', () => {
    for (const locale of ['en-US', 'zh-TW'] as const) {
      const table = catalogs[locale] as Readonly<Record<string, string>>;
      for (const code of TASK_ERROR_CODES) expect(table[`tasks.error.${code}`]).toMatch(/\S/);
    }
  });
});
