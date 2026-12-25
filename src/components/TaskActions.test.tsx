import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const tauri = vi.hoisted(() => ({ invoke: vi.fn() }));
vi.mock('@tauri-apps/api/core', () => ({ invoke: tauri.invoke }));
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import fixture from '../../src-tauri/tests/fixtures/ipc/task_view.json';
import acceptance from '../../src-tauri/tests/fixtures/ipc/acceptance_view.json';
import findings from '../../src-tauri/tests/fixtures/ipc/findings_view.json';
import { TaskActions } from './TaskActions';
import { LanguageProvider } from '../i18n/context';
import type { Locale } from '../i18n/language';
import { TASK_STATES, type TaskState } from '../ipc/contract';
import { TASK_ERROR_CODES, type TaskView } from '../ipc/tasks';
import { REVIEW_ERROR_CODES } from '../ipc/review';
import { catalogs, t } from '../i18n/messages';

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
    expect(page.querySelector('[role="alert"]')?.textContent).toBe('The task cannot do that in its current state; the state may have just changed. Check the task\'s current state.');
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

  it('a_text_with_details_shows_the_backend_message', async () => {
    tauri.invoke.mockRejectedValueOnce({ code: 'git_failed', message: 'gpg failed' });
    const { page } = await render(view('running'));
    await click(button(page, 'Pause'));
    expect(page.querySelector('[role="alert"]')?.textContent).toBe(t('en-US', 'tasks.error.git_failed', { message: 'gpg failed' }));
  });

  it('every_task_error_code_has_text_in_both_locales', () => {
    for (const locale of ['en-US', 'zh-TW'] as const) {
      const table = catalogs[locale] as Readonly<Record<string, string>>;
      for (const code of TASK_ERROR_CODES) expect(table[`tasks.error.${code}`]).toMatch(/\S/);
    }
  });
});

function reviewView(withChecklist = true): TaskView {
  return { ...view('review'), acceptance: withChecklist ? (acceptance.checklist as TaskView['acceptance']) : null };
}

function checkboxes(page: HTMLElement): HTMLInputElement[] {
  return [...page.querySelectorAll<HTMLInputElement>('input[type="checkbox"]')];
}

const COMPLETE = 'Complete without PR';
const CONFIRM = 'Complete task';

describe('TaskActions complete without PR (P8-3c)', () => {
  it('complete_without_pr_only_in_review', async () => {
    for (const state of TASK_STATES) {
      const { page } = await render(view(state));
      expect(button(page, COMPLETE) !== undefined, `button in ${state}`).toBe(state === 'review');
      act(() => root?.unmount());
      container?.remove();
    }
  });

  it('complete_without_pr_is_localized', async () => {
    const { page } = await render(reviewView(false), vi.fn(), 'zh-TW');
    expect(button(page, '完成（不開 PR）')).toBeDefined();
  });

  it('no_unverified_items_asks_once_then_sends_an_empty_list', async () => {
    const { page, onChanged } = await render(reviewView(false));
    await click(button(page, COMPLETE));
    expect(tauri.invoke).not.toHaveBeenCalled();
    expect(checkboxes(page)).toHaveLength(0);
    await click(button(page, CONFIRM));
    expect(tauri.invoke).toHaveBeenCalledTimes(1);
    expect(tauri.invoke).toHaveBeenCalledWith('review_accept_without_pr', { taskId: fixture.view.task_id, acknowledgedIds: [] });
    expect(onChanged).toHaveBeenCalledTimes(1);
    expect(button(page, CONFIRM)).toBeUndefined();
  });

  it('complete_without_pr_sends_ack', async () => {
    const { page, onChanged } = await render(reviewView());
    await click(button(page, COMPLETE));
    const boxes = checkboxes(page);
    expect(boxes).toHaveLength(2);
    expect(page.textContent).toContain(acceptance.checklist.items[0]!.description);
    expect(button(page, CONFIRM)!.disabled).toBe(true);
    await click(boxes[0]);
    expect(button(page, CONFIRM)!.disabled).toBe(true);
    await click(boxes[1]);
    expect(button(page, CONFIRM)!.disabled).toBe(false);
    await click(button(page, CONFIRM));
    expect(tauri.invoke).toHaveBeenCalledTimes(1);
    expect(tauri.invoke).toHaveBeenCalledWith('review_accept_without_pr', { taskId: fixture.view.task_id, acknowledgedIds: ['ac_1', 'ac_tests'] });
    expect(onChanged).toHaveBeenCalledTimes(1);
  });

  it('stale_ack_shows_current_list', async () => {
    tauri.invoke.mockRejectedValueOnce({ code: 'unverified_items', message: 'x', ids: ['ac_tests'] });
    const { page, onChanged } = await render(reviewView());
    await click(button(page, COMPLETE));
    for (const box of checkboxes(page)) await click(box);
    await click(button(page, CONFIRM));
    expect(onChanged).toHaveBeenCalledTimes(1); // the view is fetched again
    const boxes = checkboxes(page);
    expect(boxes).toHaveLength(1);
    expect(boxes[0]!.checked).toBe(false);
    expect(button(page, CONFIRM)!.disabled).toBe(true);
    expect(page.querySelector('[role="alert"]')?.textContent).toBe(catalogs['en-US']['tasks.error.unverified_items']);
    await click(boxes[0]);
    await click(button(page, CONFIRM));
    expect(tauri.invoke).toHaveBeenLastCalledWith('review_accept_without_pr', { taskId: fixture.view.task_id, acknowledgedIds: ['ac_tests'] });
    expect(onChanged).toHaveBeenCalledTimes(2);
  });

  it('stale_ack_with_nothing_left_shows_an_empty_confirm', async () => {
    tauri.invoke.mockRejectedValueOnce({ code: 'unverified_items', message: 'x', ids: [] });
    const { page } = await render(reviewView());
    await click(button(page, COMPLETE));
    for (const box of checkboxes(page)) await click(box);
    await click(button(page, CONFIRM));
    expect(checkboxes(page)).toHaveLength(0);
    expect(button(page, CONFIRM)!.disabled).toBe(false);
    await click(button(page, CONFIRM));
    expect(tauri.invoke).toHaveBeenLastCalledWith('review_accept_without_pr', { taskId: fixture.view.task_id, acknowledgedIds: [] });
  });

  it('double_click_sends_once', async () => {
    let finish: () => void = () => {};
    tauri.invoke.mockReturnValueOnce(new Promise<void>(resolve => { finish = resolve; }));
    const { page, onChanged } = await render(reviewView(false));
    await click(button(page, COMPLETE));
    const confirm = button(page, CONFIRM)!;
    await click(confirm);
    await click(confirm);
    expect(confirm.disabled).toBe(true);
    expect(tauri.invoke).toHaveBeenCalledTimes(1);
    await act(async () => { finish(); });
    expect(tauri.invoke).toHaveBeenCalledTimes(1);
    expect(onChanged).toHaveBeenCalledTimes(1);
  });

  it('other_errors_keep_the_confirm_and_show_their_text', async () => {
    tauri.invoke.mockRejectedValueOnce({ code: errorCode('transition_refused'), message: 'raw' });
    const { page } = await render(reviewView(false));
    await click(button(page, COMPLETE));
    await click(button(page, CONFIRM));
    expect(page.querySelector('[role="alert"]')?.textContent).toBe('The task cannot do that in its current state; the state may have just changed. Check the task\'s current state.');
    expect(button(page, CONFIRM)).toBeDefined();
  });

  it('result_of_an_old_task_is_dropped_after_switching', async () => {
    let finish: () => void = () => {};
    tauri.invoke.mockReturnValueOnce(new Promise<void>(resolve => { finish = resolve; }));
    const { page } = await render(reviewView(false));
    await click(button(page, COMPLETE));
    await click(button(page, CONFIRM));
    const other = { ...reviewView(false), task_id: 'tsk_other' };
    await act(async () => {
      root?.render(<LanguageProvider locale="en-US"><TaskActions task={other} onChanged={vi.fn()}/></LanguageProvider>);
    });
    expect(button(page, CONFIRM)).toBeUndefined();
    await click(button(page, COMPLETE));
    await act(async () => { finish(); });
    // The old request's success must not close the confirm that was opened for the new task.
    expect(button(page, CONFIRM)).toBeDefined();
    expect(button(page, CONFIRM)!.disabled).toBe(false);
  });

  it('old_task_unverified_items_does_not_replace_the_new_confirm', async () => {
    let fail: (e: unknown) => void = () => {};
    tauri.invoke.mockReturnValueOnce(new Promise<void>((_, reject) => { fail = reject; }));
    const { page } = await render(reviewView());
    await click(button(page, COMPLETE));
    for (const box of checkboxes(page)) await click(box);
    await click(button(page, CONFIRM));
    const other = { ...reviewView(false), task_id: 'tsk_other' };
    await act(async () => {
      root?.render(<LanguageProvider locale="en-US"><TaskActions task={other} onChanged={vi.fn()}/></LanguageProvider>);
    });
    await click(button(page, COMPLETE));
    await act(async () => { fail({ code: 'unverified_items', message: 'x', ids: ['ac_1'] }); });
    expect(checkboxes(page)).toHaveLength(0);
    expect(page.querySelector('[role="alert"]')).toBeNull();
  });

  it('back_closes_the_confirm_without_sending', async () => {
    const { page } = await render(reviewView());
    await click(button(page, COMPLETE));
    await click(button(page, 'Back'));
    expect(button(page, CONFIRM)).toBeUndefined();
    expect(tauri.invoke).not.toHaveBeenCalled();
  });

  it('focus_moves_into_the_confirm_and_back_on_back', async () => {
    const { page } = await render(reviewView());
    const complete = button(page, COMPLETE)!;
    await click(complete);
    expect(document.activeElement).toBe(checkboxes(page)[0]);
    await click(button(page, 'Back'));
    await act(async () => { await new Promise(r => setTimeout(r, 10)); });
    expect(document.activeElement).toBe(button(page, COMPLETE));
  });

  it('focus_goes_to_the_group_not_the_confirm_button_when_there_is_nothing_to_tick', async () => {
    const { page } = await render(reviewView(false));
    await click(button(page, COMPLETE));
    const group = page.querySelector<HTMLElement>('[role="group"]')!;
    expect(group.getAttribute('tabindex')).toBe('-1');
    expect(document.activeElement).toBe(group);
    expect(document.activeElement).not.toBe(button(page, CONFIRM));
    expect(document.getElementById(group.getAttribute('aria-labelledby')!)?.textContent).toBe(COMPLETE);
    expect(document.getElementById(group.getAttribute('aria-describedby')!)?.textContent).toBe(catalogs['en-US']['tasks.acceptWithoutPr.body']);
  });

  it('the_confirm_is_true_for_a_task_that_was_pushed_before', () => {
    expect(catalogs['en-US']['tasks.acceptWithoutPr.body']).not.toMatch(/commits stay local|no pull request is created/);
    expect(catalogs['en-US']['tasks.acceptWithoutPr.body']).toContain('anything pushed earlier stays as it is');
    expect(catalogs['zh-TW']['tasks.acceptWithoutPr.body']).not.toContain('分支與 commit 只留在本機');
    expect(catalogs['zh-TW']['tasks.acceptWithoutPr.body']).toContain('先前已推送的內容維持原狀');
  });

  it('a_held_enter_on_the_confirm_button_is_ignored', async () => {
    const { page } = await render(reviewView(false));
    await click(button(page, COMPLETE));
    const confirm = button(page, CONFIRM)!;
    const key = (repeat: boolean) => new KeyboardEvent('keydown', { key: 'Enter', repeat, bubbles: true, cancelable: true });
    const first = key(false);
    const held = key(true);
    await act(async () => { confirm.dispatchEvent(first); confirm.dispatchEvent(held); });
    expect(first.defaultPrevented).toBe(false);
    expect(held.defaultPrevented).toBe(true);
    expect(tauri.invoke).not.toHaveBeenCalled();
  });

  it('stale_ack_reads_the_latest_acceptance_for_new_items', async () => {
    let fail: (e: unknown) => void = () => {};
    tauri.invoke.mockReturnValueOnce(new Promise<void>((_, reject) => { fail = reject; }));
    const { page, onChanged } = await render(reviewView());
    await click(button(page, COMPLETE));
    for (const box of checkboxes(page)) await click(box);
    await click(button(page, CONFIRM));
    const base = reviewView().acceptance!;
    const later: TaskView = { ...reviewView(), acceptance: { ...base, items: [...base.items, { item_id: 'ac_new', description: 'Added while sending', verification: { kind: 'manual' }, status: 'failing' }] } };
    await act(async () => {
      root?.render(<LanguageProvider locale="en-US"><TaskActions task={later} onChanged={onChanged}/></LanguageProvider>);
    });
    await act(async () => { fail({ code: 'unverified_items', message: 'x', ids: ['ac_new'] }); });
    expect(page.textContent).toContain('Added while sending');
    expect(onChanged).toHaveBeenCalledTimes(1);
  });

  it('an_item_the_view_did_not_have_gets_its_description_after_the_view_is_fetched_again', async () => {
    tauri.invoke.mockRejectedValueOnce({ code: 'unverified_items', message: 'x', ids: ['ac_new'] });
    const { page, onChanged } = await render(reviewView());
    await click(button(page, COMPLETE));
    for (const box of checkboxes(page)) await click(box);
    await click(button(page, CONFIRM));
    expect(page.textContent).toContain('ac_new');
    expect(page.textContent).not.toContain('Fetched later');
    const base = reviewView().acceptance!;
    const later: TaskView = { ...reviewView(), acceptance: { ...base, items: [...base.items, { item_id: 'ac_new', description: 'Fetched later', verification: { kind: 'manual' }, status: 'failing' }] } };
    await act(async () => {
      root?.render(<LanguageProvider locale="en-US"><TaskActions task={later} onChanged={onChanged}/></LanguageProvider>);
    });
    expect(page.textContent).toContain('Fetched later');
    expect(checkboxes(page)).toHaveLength(1);
  });

  it('a_focus_the_user_moved_elsewhere_is_not_taken_back_after_unverified_items', async () => {
    let fail: (e: unknown) => void = () => {};
    tauri.invoke.mockReturnValueOnce(new Promise<void>((_, reject) => { fail = reject; }));
    const { page } = await render(reviewView());
    const outside = document.createElement('button');
    outside.textContent = 'Elsewhere';
    document.body.appendChild(outside);
    try {
      await click(button(page, COMPLETE));
      for (const box of checkboxes(page)) await click(box);
      await click(button(page, CONFIRM));
      outside.focus();
      await act(async () => { fail({ code: 'unverified_items', message: 'x', ids: ['ac_tests'] }); });
      await act(async () => { await new Promise(r => setTimeout(r, 10)); });
      expect(checkboxes(page)).toHaveLength(1);
      expect(document.activeElement).toBe(outside);
    } finally {
      outside.remove();
    }
  });

  it('a_ticked_item_whose_description_was_rewritten_must_be_ticked_again', async () => {
    const { page, onChanged } = await render(reviewView());
    await click(button(page, COMPLETE));
    for (const box of checkboxes(page)) await click(box);
    expect(checkboxes(page).every(b => b.checked)).toBe(true);
    expect(button(page, CONFIRM)?.disabled).toBe(false);
    const base = reviewView().acceptance!;
    const shownIds = checkboxes(page).length;
    const rewritten: TaskView = { ...reviewView(), acceptance: { ...base, items: base.items.map((i, n) => (n === base.items.findIndex(x => x.status !== 'passed') ? { ...i, description: 'Rewritten after ticking' } : i)) } };
    await act(async () => {
      root?.render(<LanguageProvider locale="en-US"><TaskActions task={rewritten} onChanged={onChanged}/></LanguageProvider>);
    });
    expect(page.textContent).toContain('Rewritten after ticking');
    expect(checkboxes(page)).toHaveLength(shownIds);
    expect(checkboxes(page).filter(b => !b.checked)).toHaveLength(1);
    expect(button(page, CONFIRM)?.disabled).toBe(true);
    await click(checkboxes(page).find(b => !b.checked));
    expect(button(page, CONFIRM)?.disabled).toBe(false);
  });

  it('stale_ack_focus_goes_to_the_first_checkbox_or_the_group', async () => {
    tauri.invoke.mockRejectedValueOnce({ code: 'unverified_items', message: 'x', ids: ['ac_tests'] });
    const { page } = await render(reviewView());
    await click(button(page, COMPLETE));
    for (const box of checkboxes(page)) await click(box);
    await click(button(page, CONFIRM));
    await act(async () => { await new Promise(r => setTimeout(r, 10)); });
    expect(document.activeElement).toBe(checkboxes(page)[0]);
    const alert = page.querySelector('[role="alert"]')!;
    const group = page.querySelector('[role="group"]')!;
    expect(alert.compareDocumentPosition(group) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();

    act(() => root?.unmount());
    container?.remove();
    tauri.invoke.mockRejectedValueOnce({ code: 'unverified_items', message: 'x', ids: [] });
    const second = await render(reviewView());
    await click(button(second.page, COMPLETE));
    for (const box of checkboxes(second.page)) await click(box);
    await click(button(second.page, CONFIRM));
    await act(async () => { await new Promise(r => setTimeout(r, 10)); });
    expect(document.activeElement).toBe(second.page.querySelector('[role="group"]'));
  });

  it('stale_ack_shows_the_description_of_an_item_that_was_passed_in_the_view', async () => {
    tauri.invoke.mockRejectedValueOnce({ code: 'unverified_items', message: 'x', ids: ['ac_docs'] });
    const { page } = await render(reviewView());
    const passed = acceptance.checklist.items.find(i => i.item_id === 'ac_docs')!;
    expect(passed.status).toBe('passed');
    await click(button(page, COMPLETE));
    expect(page.textContent).not.toContain(passed.description);
    for (const box of checkboxes(page)) await click(box);
    await click(button(page, CONFIRM));
    expect(checkboxes(page)).toHaveLength(1);
    expect(page.textContent).toContain(passed.description);
  });

  it('review_error_codes_match_fixture', () => {
    expect([...REVIEW_ERROR_CODES].sort()).toEqual([...findings.error_codes].sort());
    for (const code of REVIEW_ERROR_CODES) expect(TASK_ERROR_CODES as readonly string[]).toContain(code);
  });
});
