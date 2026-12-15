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

function errorCode(code: string): string {
  const found = TASK_ERROR_CODES.find(c => c === code);
  expect(found, code).toBeDefined();
  return found!;
}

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
    tauri.invoke.mockRejectedValueOnce({ code: errorCode('transition_refused'), message: 'raw' });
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
    tauri.invoke.mockRejectedValueOnce({ code: errorCode('transition_refused'), message: 'raw' });
    const { page } = await render(view('running'));
    await click(button(page, 'Pause'));
    expect(page.querySelector('[role="alert"]')).not.toBeNull();
    await act(async () => {
      root?.render(<LanguageProvider locale="en-US"><TaskActions task={{ ...view('running'), task_id: 'tsk_other' }} onChanged={vi.fn()}/></LanguageProvider>);
    });
    expect(page.querySelector('[role="alert"]')).toBeNull();
  });

  it('failure_focuses_the_alert_not_the_button', async () => {
    tauri.invoke.mockRejectedValueOnce({ code: errorCode('transition_refused'), message: 'raw' });
    const { page } = await render(view('running'));
    await click(button(page, 'Cancel task'));
    await act(async () => { await new Promise(r => setTimeout(r, 10)); });
    const alert = page.querySelector('[role="alert"]');
    expect(alert?.getAttribute('tabindex')).toBe('-1');
    expect(document.activeElement).toBe(alert);
  });

  it('success_returns_focus_to_the_button', async () => {
    const { page } = await render(view('running'));
    const pause = button(page, 'Pause')!;
    await click(pause);
    await act(async () => { await new Promise(r => setTimeout(r, 10)); });
    expect(document.activeElement).toBe(pause);
  });

  it('focus_the_user_moved_elsewhere_is_not_taken_back', async () => {
    let finish: () => void = () => {};
    tauri.invoke.mockReturnValueOnce(new Promise<void>(resolve => { finish = resolve; }));
    const { page } = await render(view('running'));
    const other = document.createElement('input');
    page.appendChild(other);
    await click(button(page, 'Pause'));
    other.focus();
    await act(async () => { finish(); });
    await act(async () => { await new Promise(r => setTimeout(r, 10)); });
    expect(document.activeElement).toBe(other);
  });

  it('failure_does_not_steal_focus_the_user_moved_elsewhere', async () => {
    let fail: (e: unknown) => void = () => {};
    tauri.invoke.mockReturnValueOnce(new Promise<void>((_, reject) => { fail = reject; }));
    const { page } = await render(view('running'));
    const other = document.createElement('input');
    page.appendChild(other);
    await click(button(page, 'Pause'));
    other.focus();
    await act(async () => { fail({ code: errorCode('transition_refused'), message: 'raw' }); });
    await act(async () => { await new Promise(r => setTimeout(r, 10)); });
    expect(page.querySelector('[role="alert"]')).not.toBeNull();
    expect(document.activeElement).toBe(other);
  });

  it('retry_after_a_failure_runs_again', async () => {
    tauri.invoke.mockRejectedValueOnce({ code: errorCode('transition_refused'), message: 'raw' });
    const { page, onChanged } = await render(view('running'));
    await click(button(page, 'Pause'));
    expect(onChanged).not.toHaveBeenCalled();
    tauri.invoke.mockResolvedValueOnce(undefined);
    await click(button(page, 'Pause'));
    expect(tauri.invoke).toHaveBeenCalledTimes(2);
    expect(onChanged).toHaveBeenCalledTimes(1);
    expect(page.querySelector('[role="alert"]')).toBeNull();
  });

  it('onChanged_throwing_is_not_shown_as_an_action_failure', async () => {
    const log = vi.spyOn(console, 'error').mockImplementation(() => {});
    const onChanged = vi.fn(() => { throw new Error('refetch broke'); });
    const { page } = await render(view('running'), onChanged);
    await click(button(page, 'Pause'));
    expect(onChanged).toHaveBeenCalledTimes(1);
    expect(page.querySelector('[role="alert"]')).toBeNull();
    expect(button(page, 'Pause')!.disabled).toBe(false);
    expect(log).toHaveBeenCalled();
    log.mockRestore();
  });

  for (const outcome of ['resolve', 'reject'] as const) {
    it(`late_${outcome}_of_the_previous_task_does_not_touch_the_new_one`, async () => {
      const settle: Array<(fail: boolean) => void> = [];
      tauri.invoke.mockImplementation(() => new Promise<void>((res, rej) => {
        settle.push(fail => (fail ? rej({ code: errorCode('transition_refused'), message: 'raw' }) : res()));
      }));
      const onChanged = vi.fn();
      const { page } = await render(view('running'), onChanged);
      await click(button(page, 'Pause'));
      await act(async () => {
        root?.render(<LanguageProvider locale="en-US"><TaskActions task={{ ...view('running'), task_id: 'tsk_other' }} onChanged={onChanged}/></LanguageProvider>);
      });
      await click(button(page, 'Pause'));
      expect(tauri.invoke).toHaveBeenCalledTimes(2);
      expect(button(page, 'Pause')!.disabled).toBe(true);
      await act(async () => { settle[0](outcome === 'reject'); });
      await act(async () => { await new Promise(r => setTimeout(r, 10)); });
      expect(button(page, 'Pause')!.disabled).toBe(true);
      expect(page.querySelector('[role="alert"]')).toBeNull();
      await click(button(page, 'Pause'));
      expect(tauri.invoke).toHaveBeenCalledTimes(2);
      expect(onChanged).toHaveBeenCalledTimes(outcome === 'resolve' ? 1 : 0);
    });
  }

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
