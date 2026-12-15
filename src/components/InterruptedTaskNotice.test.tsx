import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const tauri = vi.hoisted(() => ({ invoke: vi.fn() }));
vi.mock('@tauri-apps/api/core', () => ({ invoke: tauri.invoke }));
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import fixture from '../../src-tauri/tests/fixtures/ipc/task_view.json';
import trust from '../../src-tauri/tests/fixtures/ipc/trust_view.json';
import { InterruptedTaskNotice } from './InterruptedTaskNotice';
import { LanguageProvider } from '../i18n/context';
import type { Locale } from '../i18n/language';
import { INTERRUPTION_REASONS, RESUME_PHASES, TASK_STATES, type InterruptionReason } from '../ipc/contract';
import { TASK_ERROR_CODES, type TaskView } from '../ipc/tasks';
import { catalogs } from '../i18n/messages';

(globalThis as typeof globalThis & { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const internals = window as unknown as Record<string, unknown>;
let root: Root | undefined;
let container: HTMLDivElement | undefined;
const base = fixture.view as TaskView;

function interrupted(reason: InterruptionReason): TaskView {
  return { ...base, state: 'interrupted', interruption: { reason, phase: RESUME_PHASES[0] } };
}

async function render(task: TaskView, onChanged = vi.fn(), locale: Locale = 'en-US') {
  container = document.createElement('div');
  document.body.appendChild(container);
  root = createRoot(container);
  await act(async () => {
    root?.render(<LanguageProvider locale={locale}><InterruptedTaskNotice task={task} onChanged={onChanged}/></LanguageProvider>);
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

function answer(status: () => Promise<unknown>, confirm: () => Promise<unknown> = async () => null) {
  tauri.invoke.mockImplementation((command: string) => {
    if (command === 'workspace_trust_status') return status();
    if (command === 'workspace_trust_confirm') return confirm();
    if (command === 'task_resume' || command === 'task_cancel') return Promise.resolve(undefined);
    return Promise.reject(new Error(command));
  });
}

function calls(command: string) {
  return tauri.invoke.mock.calls.filter(([c]) => c === command);
}

beforeEach(() => {
  internals.__TAURI_INTERNALS__ = {};
  tauri.invoke.mockReset();
  answer(async () => trust.trusted);
});

afterEach(() => {
  act(() => root?.unmount());
  root = undefined;
  container?.remove();
  container = undefined;
  delete internals.__TAURI_INTERNALS__;
});

const TRUST = 'workspace_trust_required';

describe('InterruptedTaskNotice', () => {
  it('every_interrupted_reason_offers_resume_and_cancel', async () => {
    for (const reason of INTERRUPTION_REASONS) {
      for (const locale of ['en-US', 'zh-TW'] as const) {
        tauri.invoke.mockClear();
        const { page, onChanged } = await render(interrupted(reason), vi.fn(), locale);
        expect(page.querySelector('p')?.textContent, `${reason} ${locale}`).toMatch(/\S/);
        const [resume, cancel] = locale === 'en-US' ? ['Resume task', 'Cancel task'] : ['繼續任務', '取消任務'];
        await click(button(page, resume));
        expect(tauri.invoke.mock.calls, reason).toEqual([['task_resume', { taskId: base.task_id }]]);
        expect(onChanged).toHaveBeenCalledTimes(1);
        tauri.invoke.mockClear();
        await click(button(page, cancel));
        expect(tauri.invoke.mock.calls, reason).toEqual([['task_cancel', { taskId: base.task_id }]]);
        act(() => root?.unmount());
        container?.remove();
      }
    }
  });

  it('renders_nothing_unless_interrupted', async () => {
    for (const state of TASK_STATES.filter(s => s !== 'interrupted')) {
      const { page } = await render({ ...base, state, interruption: null });
      expect(page.innerHTML, state).toBe('');
      act(() => root?.unmount());
      container?.remove();
    }
  });

  it('trust_pause_shows_review_button', async () => {
    for (const reason of INTERRUPTION_REASONS) {
      const { page } = await render(interrupted(reason));
      expect(button(page, 'Review workspace trust') !== undefined, reason).toBe(reason === TRUST);
      act(() => root?.unmount());
      container?.remove();
    }
  });

  it('opens_dialog_with_task_id', async () => {
    const { page } = await render(interrupted(TRUST));
    expect(page.querySelector('[role="dialog"]')).toBeNull();
    await click(button(page, 'Review workspace trust'));
    expect(page.querySelector('[role="dialog"]')).not.toBeNull();
    expect(tauri.invoke.mock.calls[0]).toEqual([
      'workspace_trust_status', { projectId: base.project_id, taskId: base.task_id },
    ]);
    expect(button(page, 'Resume task')).toBeDefined();
  });

  it('trusted_status_offers_resume', async () => {
    const { page, onChanged } = await render(interrupted(TRUST));
    await click(button(page, 'Review workspace trust'));
    const dialog = page.querySelector('[role="dialog"]')!;
    expect(dialog.textContent).toContain('This workspace is trusted');
    await click([...dialog.querySelectorAll('button')].find(b => b.textContent === 'Resume task'));
    expect(calls('task_resume')).toEqual([['task_resume', { taskId: base.task_id }]]);
    expect(calls('workspace_trust_confirm')).toHaveLength(0);
    expect(onChanged).toHaveBeenCalledTimes(1);
  });

  it('nothing_resumes_automatically', async () => {
    const { page, onChanged } = await render(interrupted(TRUST));
    await click(button(page, 'Review workspace trust'));
    expect(calls('task_resume')).toHaveLength(0);
    expect(onChanged).not.toHaveBeenCalled();
  });

  it('resume_after_confirm', async () => {
    answer(async () => trust.needs_confirmation);
    const { page, onChanged } = await render(interrupted(TRUST));
    await click(button(page, 'Review workspace trust'));
    const dialog = page.querySelector('[role="dialog"]')!;
    expect([...dialog.querySelectorAll('button')].some(b => b.textContent === 'Resume task')).toBe(false);
    await click(button(dialog as HTMLElement, 'Trust this workspace'));
    expect(calls('workspace_trust_confirm')).toEqual([[
      'workspace_trust_confirm',
      { projectId: base.project_id, taskId: base.task_id, shownDigest: trust.needs_confirmation.shown_digest },
    ]]);
    expect(calls('task_resume')).toHaveLength(0);
    await click([...dialog.querySelectorAll('button')].find(b => b.textContent === 'Resume task'));
    expect(calls('task_resume')).toEqual([['task_resume', { taskId: base.task_id }]]);
    expect(onChanged).toHaveBeenCalledTimes(1);
  });

  it('reopen_after_close_rescans', async () => {
    answer(async () => trust.needs_confirmation);
    const { page } = await render(interrupted(TRUST));
    await click(button(page, 'Review workspace trust'));
    expect(calls('workspace_trust_status')).toHaveLength(1);
    await click(button(page.querySelector('[role="dialog"]') as HTMLElement, 'Not now'));
    expect(page.querySelector('[role="dialog"]')).toBeNull();
    expect(button(page, 'Resume task')).toBeDefined();
    expect(button(page, 'Cancel task')).toBeDefined();
    await click(button(page, 'Review workspace trust'));
    expect(calls('workspace_trust_status')).toHaveLength(2);
    expect(calls('workspace_trust_confirm')).toHaveLength(0);
  });

  it('store_unavailable_offers_check_again', async () => {
    const message = 'C:\\data\\workspace-trust.json is not a valid trust file; fix or remove it';
    answer(async () => Promise.reject({ code: 'trust_store_unavailable', message }));
    const { page } = await render(interrupted(TRUST));
    await click(button(page, 'Review workspace trust'));
    const dialog = page.querySelector('[role="dialog"]') as HTMLElement;
    expect(dialog.textContent).toContain(message);
    expect(button(dialog, 'Trust this workspace')).toBeUndefined();
    expect(calls('workspace_trust_status')).toHaveLength(1);
    await click(button(dialog, 'Check again'));
    expect(calls('workspace_trust_status')).toHaveLength(2);
    await click(button(page, 'Cancel task'));
    expect(calls('task_cancel')).toEqual([['task_cancel', { taskId: base.task_id }]]);
  });

  it('resume_failure_is_shown', async () => {
    tauri.invoke.mockImplementation(() => Promise.reject({ code: 'transition_refused', message: 'raw' }));
    const { page, onChanged } = await render(interrupted('user_paused'));
    await click(button(page, 'Resume task'));
    expect(page.querySelector('[role="alert"]')?.textContent).toBe('The task cannot do that in its current state.');
    expect(onChanged).not.toHaveBeenCalled();
    expect(button(page, 'Resume task')!.disabled).toBe(false);
  });

  it('task_error_codes_match_fixture', () => {
    expect(new Set(TASK_ERROR_CODES)).toEqual(new Set(fixture.error_codes));
    expect(TASK_ERROR_CODES.length).toBe(fixture.error_codes.length);
    for (const reason of INTERRUPTION_REASONS) {
      for (const locale of ['en-US', 'zh-TW'] as const) {
        expect((catalogs[locale] as Readonly<Record<string, string>>)[`tasks.interrupted.${reason}`]).toMatch(/\S/);
      }
    }
  });
});
