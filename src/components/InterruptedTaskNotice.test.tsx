import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const tauri = vi.hoisted(() => ({ invoke: vi.fn() }));
vi.mock('@tauri-apps/api/core', () => ({ invoke: tauri.invoke }));
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import fixture from '../../src-tauri/tests/fixtures/ipc/task_view.json';
import trust from '../../src-tauri/tests/fixtures/ipc/trust_view.json';
import { InterruptedTaskNotice, NEXT_KEYS, REASON_KEYS, REFUSAL_KEYS } from './InterruptedTaskNotice';
import { LanguageProvider } from '../i18n/context';
import type { Locale } from '../i18n/language';
import { INTERRUPTION_REASONS, RESUME_PHASES, TASK_STATES, type InterruptionReason } from '../ipc/contract';
import { DISPATCH_REFUSALS, TASK_ERROR_CODES, type TaskView } from '../ipc/tasks';
import { TRUST_ERROR_CODES } from '../ipc/trust';
import { catalogs } from '../i18n/messages';

(globalThis as typeof globalThis & { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const internals = window as unknown as Record<string, unknown>;
let root: Root | undefined;
let container: HTMLDivElement | undefined;
const base = fixture.view as TaskView;

function interrupted(reason: InterruptionReason): TaskView {
  return { ...base, state: 'interrupted', interruption: { reason, phase: RESUME_PHASES[0] } };
}

async function render(task: TaskView, onChanged = vi.fn(), locale: Locale = 'en-US', onOpenSettings?: (section: string) => void) {
  container = document.createElement('div');
  document.body.appendChild(container);
  root = createRoot(container);
  await act(async () => {
    root?.render(<LanguageProvider locale={locale}><InterruptedTaskNotice task={task} onChanged={onChanged} onOpenSettings={onOpenSettings}/></LanguageProvider>);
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

function errorCode(code: string): string {
  const found = TASK_ERROR_CODES.find(c => c === code);
  expect(found, code).toBeDefined();
  return found!;
}

function trustCode(code: string): string {
  const found = TRUST_ERROR_CODES.find(c => c === code);
  expect(found, code).toBeDefined();
  return found!;
}

function catalogCode(code: string): string {
  const found = Object.keys(catalogs['en-US']).find(k => k === `tasks.error.${code}`);
  expect(found, code).toBeDefined();
  return code;
}

async function rerender(task: TaskView) {
  await act(async () => {
    root?.render(<LanguageProvider locale="en-US"><InterruptedTaskNotice task={task} onChanged={vi.fn()}/></LanguageProvider>);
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

  it.each([
    ['en-US', 'Stopped after repeated denials. Review what the agent tried, then resume or cancel.', ['Resume task', 'Cancel task']],
    ['zh-TW', '因為多次被拒絕而停止。請檢視 agent 嘗試做的事，再決定繼續或取消任務。', ['繼續任務', '取消任務']],
  ] as const)('denial_limit_offers_resume_and_cancel (%s)', async (locale, text, buttons) => {
    const { page } = await render(interrupted('denial_limit_reached'), vi.fn(), locale);
    expect([...page.querySelectorAll('p')].map(p => p.textContent)).toEqual([text]);
    expect([...page.querySelectorAll('button')].map(b => b.textContent)).toEqual(buttons);
  });

  it('agent_detail_is_shown_as_plain_text_below_the_reason', async () => {
    const withDetail = fixture.view_with_detail as TaskView;
    const detail = withDetail.interruption!.detail!;
    const { page } = await render(withDetail, vi.fn(), 'zh-TW');
    const lines = [...page.querySelectorAll('p')].map(p => p.textContent);
    expect(lines.slice(0, 2)).toEqual(['已中斷：agent 需要你重新登入。', `詳細資訊：${detail}`]);
    expect(button(page, '繼續任務')).toBeDefined();
    expect(button(page, '取消任務')).toBeDefined();
    await rerender({ ...withDetail, interruption: { ...withDetail.interruption!, detail: '<img src=x onerror=alert(1)>' } });
    expect(page.querySelector('img')).toBeNull();
    expect(page.textContent).toContain('Details: <img src=x onerror=alert(1)>');
  });

  it('no_detail_line_without_detail', async () => {
    const { page } = await render(interrupted('auth_required'));
    expect([...page.querySelectorAll('p')].map(p => p.textContent)).toEqual([catalogs['en-US']['tasks.interrupted.auth_required'], catalogs['en-US']['tasks.interrupted.next.signIn']]);
    expect(page.textContent).not.toContain('Details:');
    expect(button(page, 'Resume task')).toBeDefined();
    expect(button(page, 'Cancel task')).toBeDefined();
  });

  it('empty_detail_shows_no_detail_line', async () => {
    const task = interrupted('auth_required');
    const { page } = await render({ ...task, interruption: { ...task.interruption!, detail: '' } });
    expect([...page.querySelectorAll('p')].map(p => p.textContent)).toEqual([catalogs['en-US']['tasks.interrupted.auth_required'], catalogs['en-US']['tasks.interrupted.next.signIn']]);
  });

  it('detail_with_placeholder_and_replacement_patterns_is_shown_verbatim', async () => {
    const task = interrupted('auth_required');
    const detail = 'bad template {detail} $& $1 $$';
    const { page } = await render({ ...task, interruption: { ...task.interruption!, detail } });
    expect(page.querySelector('.interrupted-detail')?.textContent).toBe(`Details: ${detail}`);
  });

  it('a refused adapter points to the settings, never to a sign-in', async () => {
    const auth = (detail: string | undefined, reason: InterruptionReason = 'auth_required'): TaskView =>
      ({ ...base, state: 'interrupted', interruption: { reason, phase: RESUME_PHASES[0], detail } });
    const text = async (task: TaskView, locale: Locale) => {
      const { page } = await render(task, vi.fn(), locale);
      expect(page.querySelectorAll('button')).toHaveLength(2);
      const shown = page.querySelector('p')?.textContent;
      const code = DISPATCH_REFUSALS.some(refusal => refusal === task.interruption?.detail) && task.interruption?.reason === 'auth_required';
      expect(page.querySelector('.interrupted-detail') === null).toBe(code || task.interruption?.detail === undefined);
      act(() => root?.unmount());
      container?.remove();
      return shown;
    };
    for (const locale of ['en-US', 'zh-TW'] as const) {
      const catalog = catalogs[locale];
      for (const refusal of DISPATCH_REFUSALS) {
        const shown = await text(auth(refusal), locale);
        expect(shown).toBe(catalog[REFUSAL_KEYS[refusal]]);
        expect(shown).toMatch(locale === 'en-US' ? /Settings → Agents/ : /設定 → Agent/);
        expect(shown).not.toBe(catalog['tasks.interrupted.auth_required']);
        expect(await text(auth(refusal, 'user_paused'), locale)).toBe(catalog['tasks.interrupted.user_paused']);
      }
      for (const other of [undefined, 'token expired', 'constructor']) {
        expect(await text(auth(other), locale)).toBe(catalog['tasks.interrupted.auth_required']);
      }
    }
  });

  it('every_reason_written_today_has_a_next_step_below_the_detail', async () => {
    for (const reason of ['auth_required', 'session_unavailable', 'adapter_disconnected', 'host_crashed'] as const) {
      for (const locale of ['en-US', 'zh-TW'] as const) {
        const task = interrupted(reason);
        const { page } = await render({ ...task, interruption: { ...task.interruption!, detail: '<img src=x>' } }, vi.fn(), locale);
        const lines = [...page.querySelectorAll('p')].map(p => p.textContent);
        expect(lines, reason).toHaveLength(3);
        expect(lines[1]).toContain('<img src=x>');
        expect(lines[2], `${reason} ${locale}`).toMatch(locale === 'zh-TW' ? /^下一步：/ : /^Next step: /);
        expect(page.querySelector('img')).toBeNull();
        act(() => root?.unmount());
        container?.remove();
      }
    }
  });

  it('in_pr_and_ci_the_next_step_names_check_result_before_resume', async () => {
    for (const locale of ['en-US', 'zh-TW'] as const) {
      const texts = catalogs[locale];
      expect(texts['tasks.interrupted.next.checkFirst']).toContain(texts['pr.check']);
      for (const phase of RESUME_PHASES) {
        const { page } = await render({ ...base, state: 'interrupted', interruption: { reason: 'host_crashed', phase } }, vi.fn(), locale);
        const next = texts['tasks.interrupted.next.hostCrashed'];
        expect([...page.querySelectorAll('p')].at(-1)!.textContent, phase)
          .toBe(phase === 'pr' || phase === 'ci' ? `${next} ${texts['tasks.interrupted.next.checkFirst']}` : next);
        act(() => root?.unmount());
        container?.remove();
      }
    }
  });

  it('a_failed_session_names_the_usage_limit_and_the_connection_test', () => {
    expect(NEXT_KEYS.session_unavailable).toBe('tasks.interrupted.next.session');
    expect(catalogs['zh-TW']['tasks.interrupted.next.session']).toMatch(/額度.*「測試連線」/);
    expect(catalogs['en-US']['tasks.interrupted.next.session']).toMatch(/usage limit.*"Test connection"/);
  });

  it('the_settings_button_opens_agents_and_runs_no_command', async () => {
    const withButton: InterruptionReason[] = ['adapter_disconnected', 'process_crashed', 'auth_required', 'session_unavailable'];
    for (const reason of INTERRUPTION_REASONS) {
      const onOpenSettings = vi.fn();
      const { page } = await render(interrupted(reason), vi.fn(), 'en-US', onOpenSettings);
      const open = button(page, 'Open Settings → Agents');
      expect(open !== undefined, reason).toBe(withButton.includes(reason));
      if (open !== undefined) {
        await click(open);
        expect(onOpenSettings.mock.calls).toEqual([['agents']]);
        expect(tauri.invoke).not.toHaveBeenCalled();
      }
      act(() => root?.unmount());
      container?.remove();
    }
  });

  it('a_refused_adapter_shows_no_raw_code_and_one_way_out', async () => {
    for (const detail of DISPATCH_REFUSALS) {
      const task = interrupted('auth_required');
      const { page } = await render({ ...task, interruption: { ...task.interruption!, detail } }, vi.fn(), 'en-US', vi.fn());
      expect(page.textContent).not.toContain(detail);
      expect(page.textContent).not.toContain('Details:');
      expect(page.querySelectorAll('p')).toHaveLength(1);
      expect(button(page, 'Open Settings → Agents')).toBeDefined();
      act(() => root?.unmount());
      container?.remove();
    }
  });

  it('the_settings_button_waits_while_a_command_runs', async () => {
    let finish: () => void = () => undefined;
    tauri.invoke.mockImplementation(() => new Promise<void>(resolve => { finish = resolve; }));
    const { page } = await render(interrupted('session_unavailable'), vi.fn(), 'en-US', vi.fn());
    await click(button(page, 'Resume task'));
    expect(button(page, 'Open Settings → Agents')!.disabled).toBe(true);
    await act(async () => { finish(); });
    expect(button(page, 'Open Settings → Agents')!.disabled).toBe(false);
  });

  it('renders_nothing_unless_interrupted', async () => {
    for (const state of TASK_STATES.filter(s => s !== 'interrupted')) {
      for (const interruption of [null, { reason: 'user_paused' as const, phase: RESUME_PHASES[0] }]) {
        const { page } = await render({ ...base, state, interruption });
        expect(page.innerHTML, `${state} ${interruption === null ? 'null' : 'set'}`).toBe('');
        act(() => root?.unmount());
        container?.remove();
      }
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

  it.each(['en-US', 'zh-TW'] as const)('after the write the focus is on the "trusted" text, not on "Resume task" (%s)', async locale => {
    let finish: () => void = () => {};
    answer(async () => trust.needs_confirmation, () => new Promise<void>(r => { finish = r; }));
    const t = catalogs[locale];
    const { page } = await render(interrupted(TRUST), vi.fn(), locale);
    await click(button(page, t['tasks.action.reviewTrust']));
    const dialog = page.querySelector('[role="dialog"]') as HTMLElement;
    const trustNode = button(dialog, t['trust.trust'])!;
    await click(trustNode);
    expect(trustNode.disabled).toBe(true);
    expect(trustNode.textContent).toBe(t['trust.trusting']);
    await act(async () => { finish(); });
    expect(trustNode.isConnected).toBe(false);
    const resume = button(dialog, t['trust.resume']);
    expect(resume).toBeDefined();
    expect(resume).not.toBe(trustNode);
    expect(document.activeElement?.textContent).toBe(t['trust.trusted']);
    expect(document.activeElement?.tagName).not.toBe('BUTTON');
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
    tauri.invoke.mockImplementation(() => Promise.reject({ code: errorCode('transition_refused'), message: 'raw' }));
    const { page, onChanged } = await render(interrupted('user_paused'));
    await click(button(page, 'Resume task'));
    expect(page.querySelector('[role="alert"]')?.textContent).toBe('The task cannot do that in its current state; the state may have just changed. Check the task\'s current state.');
    expect(onChanged).not.toHaveBeenCalled();
    expect(button(page, 'Resume task')!.disabled).toBe(false);
  });

  it('trust_reason_text_is_the_p3_9_attention_text', async () => {
    for (const locale of ['en-US', 'zh-TW'] as const) {
      const want = (catalogs[locale] as Readonly<Record<string, string>>)['attention.safetyStop.workspaceTrustRequired'];
      expect(want).toMatch(/\S/);
      const { page } = await render(interrupted(TRUST), vi.fn(), locale);
      expect(page.querySelector('p')?.textContent).toBe(want);
      act(() => root?.unmount());
      container?.remove();
    }
  });

  it('dialog_is_not_rendered_for_other_reasons', async () => {
    const { page } = await render(interrupted('user_paused'));
    expect(page.querySelector('[role="dialog"]')).toBeNull();
  });

  it('resume_from_dialog_is_ignored_while_cancel_is_pending', async () => {
    let finish: () => void = () => {};
    tauri.invoke.mockImplementation((command: string) => {
      if (command === 'task_cancel') return new Promise<void>(r => { finish = r; });
      if (command === 'workspace_trust_status') return Promise.resolve(trust.trusted);
      return Promise.resolve(undefined);
    });
    const { page, onChanged } = await render(interrupted(TRUST));
    await click(button(page, 'Review workspace trust'));
    const dialog = page.querySelector('[role="dialog"]') as HTMLElement;
    expect(button(dialog, 'Resume task')).toBeDefined();
    // the Notice's own buttons are behind the dialog in the DOM; press Cancel through them
    await click([...page.querySelectorAll('.interrupted-notice > .composer-buttons button')].find(b => b.textContent === 'Cancel task') as HTMLElement);
    expect(button(page.querySelector('[role="dialog"]') as HTMLElement, 'Resume task')).toBeUndefined();
    expect(page.querySelector('[role="dialog"]')).not.toBeNull();
    expect(calls('task_resume')).toHaveLength(0);
    await act(async () => { finish(); });
    expect(calls('task_cancel')).toHaveLength(1);
    expect(onChanged).toHaveBeenCalledTimes(1);
  });

  it('resume_failure_from_dialog_closes_it_and_shows_the_error', async () => {
    tauri.invoke.mockImplementation((command: string) =>
      command === 'workspace_trust_status' ? Promise.resolve(trust.trusted) : Promise.reject({ code: errorCode('transition_refused'), message: 'raw' }));
    const { page, onChanged } = await render(interrupted(TRUST));
    await click(button(page, 'Review workspace trust'));
    await click(button(page.querySelector('[role="dialog"]') as HTMLElement, 'Resume task'));
    expect(page.querySelector('[role="dialog"]')).toBeNull();
    expect(page.querySelector('[role="alert"]')?.textContent).toBe('The task cannot do that in its current state; the state may have just changed. Check the task\'s current state.');
    expect(onChanged).not.toHaveBeenCalled();
  });

  it('starting_and_startup_failed_have_their_own_text', async () => {
    for (const [code, text] of [[catalogCode('starting'), 'AgentDock is still starting.'], [catalogCode('startup_failed'), 'AgentDock failed to start; tasks are unavailable. Restart it and follow the message at the top.']]) {
      tauri.invoke.mockImplementation(() => Promise.reject({ code, message: 'raw' }));
      const { page } = await render(interrupted('user_paused'));
      await click(button(page, 'Resume task'));
      expect(page.querySelector('[role="alert"]')?.textContent).toBe(text);
      act(() => root?.unmount());
      container?.remove();
    }
  });

  it('digest_mismatch_rescans_and_keeps_resume_and_cancel', async () => {
    answer(async () => trust.needs_confirmation, async () => Promise.reject({ code: trustCode('trust_digest_mismatch'), message: 'changed' }));
    const { page } = await render(interrupted(TRUST));
    await click(button(page, 'Review workspace trust'));
    const dialog = page.querySelector('[role="dialog"]') as HTMLElement;
    await click(button(dialog, 'Trust this workspace'));
    expect(calls('workspace_trust_status')).toHaveLength(2);
    expect(button(page, 'Resume task')).toBeDefined();
    expect(button(page, 'Cancel task')).toBeDefined();
  });

  it('trust_required_on_confirm_keeps_cancel_working', async () => {
    answer(async () => trust.needs_confirmation, async () => Promise.reject({ code: trustCode('trust_required'), message: trust.needs_confirmation.reason }));
    const { page } = await render(interrupted(TRUST));
    await click(button(page, 'Review workspace trust'));
    await click(button(page.querySelector('[role="dialog"]') as HTMLElement, 'Trust this workspace'));
    const cancel = [...page.querySelectorAll('.interrupted-notice > .composer-buttons button')].find(b => b.textContent === 'Cancel task') as HTMLButtonElement;
    expect(cancel.disabled).toBe(false);
    await click(cancel);
    expect(calls('task_cancel')).toEqual([['task_cancel', { taskId: base.task_id }]]);
  });

  it('focus_returns_to_the_review_button_after_the_dialog_closes', async () => {
    answer(async () => trust.needs_confirmation);
    const { page } = await render(interrupted(TRUST));
    const review = button(page, 'Review workspace trust')!;
    await click(review);
    await click(button(page.querySelector('[role="dialog"]') as HTMLElement, 'Not now'));
    expect(document.activeElement).toBe(review);
  });

  it('failure_focuses_the_alert_not_cancel', async () => {
    tauri.invoke.mockImplementation(() => Promise.reject({ code: errorCode('transition_refused'), message: 'raw' }));
    const { page } = await render(interrupted('user_paused'));
    await click(button(page, 'Cancel task'));
    await act(async () => { await new Promise(r => setTimeout(r, 10)); });
    const alert = page.querySelector('[role="alert"]');
    expect(alert?.getAttribute('tabindex')).toBe('-1');
    expect(document.activeElement).toBe(alert);
  });

  it('retry_after_a_failure_runs_again', async () => {
    tauri.invoke.mockImplementationOnce(() => Promise.reject({ code: errorCode('transition_refused'), message: 'raw' }));
    const { page, onChanged } = await render(interrupted('user_paused'));
    await click(button(page, 'Resume task'));
    expect(onChanged).not.toHaveBeenCalled();
    await click(button(page, 'Resume task'));
    expect(calls('task_resume')).toHaveLength(2);
    expect(onChanged).toHaveBeenCalledTimes(1);
    expect(page.querySelector('[role="alert"]')).toBeNull();
  });

  it('cancel_retry_after_a_failure_runs_again', async () => {
    tauri.invoke.mockImplementationOnce(() => Promise.reject({ code: errorCode('transition_refused'), message: 'raw' }));
    const { page, onChanged } = await render(interrupted('user_paused'));
    await click(button(page, 'Cancel task'));
    await click(button(page, 'Cancel task'));
    expect(calls('task_cancel')).toHaveLength(2);
    expect(onChanged).toHaveBeenCalledTimes(1);
  });

  it('onChanged_throwing_is_not_shown_as_an_action_failure', async () => {
    const log = vi.spyOn(console, 'error').mockImplementation(() => {});
    const { page } = await render(interrupted('user_paused'), vi.fn(() => { throw new Error('refetch broke'); }));
    await click(button(page, 'Resume task'));
    expect(calls('task_resume')).toHaveLength(1);
    expect(page.querySelector('[role="alert"]')).toBeNull();
    log.mockRestore();
  });

  it('dialog_closes_when_the_task_changes_and_does_not_reload_trust', async () => {
    const { page } = await render(interrupted(TRUST));
    await click(button(page, 'Review workspace trust'));
    expect(calls('workspace_trust_status')).toHaveLength(1);
    await rerender({ ...interrupted(TRUST), task_id: 'tsk_other' });
    expect(page.querySelector('[role="dialog"]')).toBeNull();
    expect(calls('workspace_trust_status')).toHaveLength(1);
    expect(button(page, 'Review workspace trust')).toBeDefined();
  });

  it('dialog_does_not_reappear_when_the_same_task_returns_to_interrupted', async () => {
    const { page } = await render(interrupted(TRUST));
    await click(button(page, 'Review workspace trust'));
    expect(page.querySelector('[role="dialog"]')).not.toBeNull();
    await rerender({ ...base, state: 'running', interruption: null });
    expect(page.innerHTML).toBe('');
    await rerender(interrupted(TRUST));
    expect(page.querySelector('[role="dialog"]')).toBeNull();
    expect(calls('workspace_trust_status')).toHaveLength(1);
  });

  it('changing_task_does_not_move_focus_to_the_review_button', async () => {
    const { page } = await render(interrupted(TRUST));
    await click(button(page, 'Review workspace trust'));
    const other = document.createElement('input');
    document.body.appendChild(other);
    other.focus();
    await rerender({ ...interrupted(TRUST), task_id: 'tsk_other' });
    expect(document.activeElement).toBe(other);
    other.remove();
  });

  it('task_error_codes_match_fixture', () => {
    expect(new Set(TASK_ERROR_CODES)).toEqual(new Set(fixture.error_codes));
    expect(TASK_ERROR_CODES.length).toBe(fixture.error_codes.length);
    for (const reason of INTERRUPTION_REASONS) {
      for (const locale of ['en-US', 'zh-TW'] as const) {
        expect((catalogs[locale] as Readonly<Record<string, string>>)[REASON_KEYS[reason]]).toMatch(/\S/);
      }
    }
  });
});
