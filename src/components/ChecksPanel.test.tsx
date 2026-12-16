import { afterEach, describe, expect, it, vi } from 'vitest';

const tauri = vi.hoisted(() => ({ invoke: vi.fn() }));
vi.mock('@tauri-apps/api/core', () => ({ invoke: tauri.invoke }));
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import fixture from '../../src-tauri/tests/fixtures/ipc/check_view.json';
import { ChecksPanel, ChecksTab, RUN_ERRORS, failedCount } from './ChecksPanel';
import { LanguageProvider } from '../i18n/context';
import type { Locale } from '../i18n/language';
import { catalogs } from '../i18n/messages';
import { CHECK_STATES } from '../ipc/contract';
import {
  badgeOf, displayCommand, isCheckView, isChecksHold, type CheckBadge, type ChecksHold, type CheckState, type CheckView,
} from '../ipc/checks';

(globalThis as typeof globalThis & { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const en = catalogs['en-US'];
const zh = catalogs['zh-TW'];
let root: Root | undefined;
let container: HTMLDivElement | undefined;

/** The shared Rust fixture, checked by the type guard before any test uses it. */
function view(overrides: Partial<CheckView> = {}, base: 'finished' | 'running' = 'finished'): CheckView {
  const value: unknown = { ...structuredClone(fixture[base]), ...overrides };
  if (!isCheckView(value)) throw new Error('check_view.json does not match CheckView');
  return value;
}

interface Handlers {
  onRun: ReturnType<typeof vi.fn<() => Promise<void>>>;
  onCancel: ReturnType<typeof vi.fn<() => Promise<void>>>;
  loadLog: ReturnType<typeof vi.fn<(checkId: string) => Promise<{ text: string; truncated: boolean }>>>;
}

function handlers(): Handlers {
  return {
    onRun: vi.fn(async () => undefined),
    onCancel: vi.fn(async () => undefined),
    loadLog: vi.fn(async () => ({ text: 'log body', truncated: false })),
  };
}

async function render(
  checks: CheckView[], taskState = 'verifying', h: Handlers = handlers(), locale: Locale = 'en-US', onOpenSettings?: () => void,
  hold: ChecksHold | null = null,
) {
  container = document.createElement('div');
  document.body.appendChild(container);
  root = createRoot(container);
  await act(async () => {
    root?.render(<LanguageProvider locale={locale}>
      <ChecksPanel checks={checks} hold={hold} taskState={taskState} onRun={h.onRun} onCancel={h.onCancel} loadLog={h.loadLog} onOpenSettings={onOpenSettings}/>
    </LanguageProvider>);
  });
  return { page: container, h };
}

function button(page: HTMLElement, label: string): HTMLButtonElement {
  const found = [...page.querySelectorAll('button')].find(b => b.textContent?.includes(label));
  if (!found) throw new Error(`no button "${label}"`);
  return found;
}

afterEach(() => {
  act(() => root?.unmount());
  root = undefined;
  container?.remove();
  container = undefined;
});

describe('ChecksPanel', () => {
  it('badge_mapping_covers_all_states', () => {
    const want: Record<CheckState, CheckBadge> = {
      running: 'running', passed: 'pass', failed: 'fail',
      errored: 'blocked', cancelled: 'blocked', outcome_unknown: 'blocked',
    };
    expect([...CHECK_STATES].sort()).toEqual(Object.keys(want).sort());
    for (const state of CHECK_STATES) expect(badgeOf(state), state).toBe(want[state]);
  });

  it('status_text_visible_without_color', async () => {
    const rows = [
      view({ state: 'running' }, 'running'), view({ state: 'passed' }), view({ state: 'failed' }), view({ state: 'errored' }),
    ];
    const { page } = await render(rows);
    const items = [...page.querySelectorAll('li')];
    expect(items).toHaveLength(4);
    const texts = items.map(li => li.querySelector('.check-status')?.textContent);
    expect(texts).toEqual([en['checks.status.running'], en['checks.status.pass'], en['checks.status.fail'], en['checks.blocked.errored']]);
    // The text is in the text content itself, not only in an aria-label.
    for (const li of items) expect(li.textContent).toContain(li.querySelector('.check-status')?.textContent ?? '\0');
    expect(page.querySelectorAll('li svg[aria-hidden="true"]').length).toBe(4);
  });

  it('errored_cancelled_unknown_show_blocked_with_reason', async () => {
    const rows = (['errored', 'cancelled', 'outcome_unknown'] as const).map(state => view({ state, check_id: `chk_${state}` }));
    const { page } = await render(rows);
    const texts = [...page.querySelectorAll('li .check-status')].map(e => e.textContent);
    expect(texts).toEqual([en['checks.blocked.errored'], en['checks.blocked.cancelled'], en['checks.blocked.outcome_unknown']]);
    for (const text of texts) {
      expect(text).toContain('BLOCKED');
      expect(text).not.toContain('FAIL');
    }
    expect(new Set(texts).size).toBe(3);
  });

  it('empty_state_says_agent_claims_not_listed', async () => {
    const { page } = await render([]);
    expect(page.textContent).toContain('Test results the agent mentions in chat are not listed here');
    expect(page.querySelector('li')).toBeNull();
  });

  it('command_rendered_as_text', async () => {
    const hostile = '<img src=x onerror=alert(1)>';
    const { page } = await render([view({ command: [hostile] })]);
    expect(page.querySelector('img')).toBeNull();
    // The text is the quoted display form; the markup is not interpreted.
    expect(page.querySelector('code')?.textContent).toBe(`"${hostile}"`);
  });

  it('display_command_quotes_spaces', () => {
    expect(displayCommand(['/opt/node bin/node', 'a b', 'x"y'])).toBe('"/opt/node bin/node" "a b" "x\\"y"');
    expect(displayCommand(['npm', 'run', 'test'])).toBe('npm run test');
    expect(displayCommand(['a', ''])).toBe('a ""');
    expect(displayCommand([])).toBe('');
  });

  it('run_disabled_unless_verifying', async () => {
    for (const state of ['running', 'review', 'queued', '']) {
      const { page, h } = await render([], state);
      const run = button(page, en['checks.run']);
      expect(run.disabled, state).toBe(true);
      expect(page.textContent).toContain(en['checks.runDisabled']);
      await act(async () => run.click());
      expect(h.onRun, state).not.toHaveBeenCalled();
      act(() => root?.unmount());
      container?.remove();
    }
    const { page, h } = await render([], 'verifying');
    const run = button(page, en['checks.run']);
    expect(run.disabled).toBe(false);
    expect(page.textContent).not.toContain(en['checks.runDisabled']);
    await act(async () => run.click());
    expect(h.onRun).toHaveBeenCalledTimes(1);
  });

  it('cancel_only_when_running', async () => {
    const none = await render([view({ state: 'passed' }), view({ state: 'failed' })]);
    expect([...none.page.querySelectorAll('button')].some(b => b.textContent === en['checks.cancel'])).toBe(false);
    act(() => root?.unmount());
    container?.remove();
    const running = await render([view({ state: 'running' }, 'running')]);
    const cancel = button(running.page, en['checks.cancel']);
    await act(async () => cancel.click());
    expect(running.h.onCancel).toHaveBeenCalledTimes(1);
  });

  it('log_loads_on_expand_and_marks_truncated', async () => {
    const h = handlers();
    h.loadLog.mockResolvedValue({ text: 'line one\n<b>not html</b>', truncated: true });
    const row = view();
    const { page } = await render([row], 'verifying', h);
    expect(h.loadLog).not.toHaveBeenCalled();
    const toggle = button(page, en['checks.viewLog']);
    expect(toggle.getAttribute('aria-expanded')).toBe('false');
    await act(async () => toggle.click());
    expect(h.loadLog).toHaveBeenCalledTimes(1);
    expect(h.loadLog).toHaveBeenCalledWith(row.check_id);
    expect(toggle.getAttribute('aria-expanded')).toBe('true');
    expect(page.textContent).toContain('Showing only the last 256 KiB');
    expect(page.querySelector('pre')?.textContent).toBe('line one\n<b>not html</b>');
    expect(page.querySelector('pre b')).toBeNull();
    // Collapse and expand again: the log is not requested a second time.
    await act(async () => toggle.click());
    await act(async () => toggle.click());
    expect(h.loadLog).toHaveBeenCalledTimes(1);
  });

  it('log_not_shown_without_artifact_and_truncation_notice_only_when_cut', async () => {
    const { page } = await render([view({ has_log: false })]);
    expect([...page.querySelectorAll('button')].some(b => b.textContent === en['checks.viewLog'])).toBe(false);
    act(() => root?.unmount());
    container?.remove();
    const uncut = await render([view()]);
    await act(async () => button(uncut.page, en['checks.viewLog']).click());
    expect(uncut.page.textContent).not.toContain('Showing only the last 256 KiB');
  });

  it('failed_count_only_counts_failed', () => {
    const states: CheckState[] = ['failed', 'errored', 'passed', 'failed'];
    expect(failedCount(states.map(state => view({ state })))).toBe(2);
    expect(failedCount([])).toBe(0);
  });

  it('ipc_module_exposes_no_result_writer', async () => {
    const mod = await import('../ipc/checks');
    expect(Object.keys(mod).sort()).toEqual(
      ['badgeOf', 'checkLog', 'checksCancel', 'checksHold', 'checksList', 'checksRun', 'displayCommand', 'isCheckView', 'isChecksHold']);
  });

  it('ipc_fixture_matches_type_guard', () => {
    expect(isCheckView(fixture.finished)).toBe(true);
    expect(isCheckView(fixture.running)).toBe(true);
    expect('exit_code' in fixture.running).toBe(false);
    expect(isCheckView({ ...fixture.finished, state: 'passed ' })).toBe(false);
    expect(isCheckView({ ...fixture.finished, exit_code: null })).toBe(false);
    expect(isCheckView({ ...fixture.finished, command: 'npm test' })).toBe(false);
    expect(new Set(Object.keys(RUN_ERRORS))).toEqual(new Set(fixture.error_codes));
  });

  it('zh_and_en_strings_present', async () => {
    const table = [
      'checks.status.running', 'checks.status.pass', 'checks.status.fail',
      'checks.blocked.errored', 'checks.blocked.cancelled', 'checks.blocked.outcome_unknown',
    ] as const;
    const rows = [
      view({ state: 'running' }, 'running'), view({ state: 'passed' }), view({ state: 'failed' }),
      view({ state: 'errored' }), view({ state: 'cancelled' }), view({ state: 'outcome_unknown' }),
    ];
    for (const [locale, catalog] of [['en-US', en], ['zh-TW', zh]] as const) {
      const { page } = await render(rows, 'verifying', handlers(), locale);
      for (const key of table) expect(page.textContent, `${locale} ${key}`).toContain(catalog[key]);
      expect(button(page, catalog['checks.run'])).toBeTruthy();
      act(() => root?.unmount());
      container?.remove();
    }
    expect(zh['checks.status.pass']).toBe('通過');
    expect(zh['checks.blocked.errored']).toBe('BLOCKED — 無法執行');
    expect(en['checks.blocked.outcome_unknown']).toBe('BLOCKED — result unknown after restart');
  });

  it('verifying_without_rows_shows_the_reason_and_a_link_to_settings_checks', async () => {
    const open = vi.fn();
    const { page } = await render([], 'verifying', handlers(), 'en-US', open);
    expect(page.querySelector('[data-checks-reason]')!.textContent).toContain(en['checks.emptyNoRow']);
    expect(page.textContent).toContain(en['checks.emptyAgentNote']);
    await act(async () => button(page, en['checks.settingsLink']).click());
    expect(open).toHaveBeenCalledTimes(1);
  });

  it('verifying_without_rows_names_checks_config_invalid_after_a_refused_run', async () => {
    const h = handlers();
    h.onRun.mockRejectedValue({ code: 'checks_config_invalid', message: 'raw' });
    const { page } = await render([], 'verifying', h, 'zh-TW', () => undefined);
    expect(page.querySelector('[data-checks-reason]')!.textContent).toContain(zh['checks.emptyNoRow']);
    await act(async () => button(page, zh['checks.run']).click());
    expect(page.querySelector('[data-checks-reason]')!.textContent).toContain(zh['checks.emptyInvalid']);
    expect(page.querySelector('[data-checks-reason]')!.textContent).toContain(zh['checks.settingsLink']);
  });

  it('run_again_in_the_checks_tab_calls_checks_run_with_the_task_id_and_no_rerun_command', async () => {
    (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__ = {};
    tauri.invoke.mockReset();
    tauri.invoke.mockResolvedValue(undefined);
    container = document.createElement('div');
    document.body.appendChild(container);
    root = createRoot(container);
    await act(async () => {
      root?.render(<LanguageProvider locale="en-US">
        <ChecksTab taskId="tsk_a" taskState="verifying" poll={{ checks: [view({ state: 'errored' })], hold: null, loaded: true }}/>
      </LanguageProvider>);
    });
    await act(async () => button(container!, en['checks.run']).click());
    expect(tauri.invoke.mock.calls).toEqual([['checks_run', { taskId: 'tsk_a' }]]);
    delete (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__;
  });

  it('run_error_is_shown_with_its_code_text', async () => {
    const h = handlers();
    h.onRun.mockRejectedValue({ code: 'conflict', message: 'task is not verifying' });
    const { page } = await render([], 'verifying', h);
    await act(async () => button(page, en['checks.run']).click());
    expect(page.querySelector('[role="alert"]')?.textContent).toBe(en['checks.error.conflict']);
  });

  it('hold_fixture_matches_type_guard', () => {
    expect(isChecksHold(fixture.hold)).toBe(true);
    expect(isChecksHold({ ...fixture.hold, code: 'other' })).toBe(false);
    expect(isChecksHold({ ...fixture.hold, files: 'gen.txt' })).toBe(false);
    expect(isChecksHold({ ...fixture.hold, dirty: 'yes' })).toBe(false);
    expect(isChecksHold({ ...fixture.hold, branch_changed: undefined })).toBe(false);
    expect(isChecksHold({ ...fixture.hold, head: 7 })).toBe(false);
    expect(isChecksHold({ ...fixture.hold, tested_head: null, head: null })).toBe(true);
    expect(isChecksHold(null)).toBe(false);
  });

  it('hold_explains_the_reason_lists_files_and_the_way_out_in_both_languages', async () => {
    const hold = { ...fixture.hold, head_changed: true } as ChecksHold;
    for (const [locale, catalog] of [['en-US', en], ['zh-TW', zh]] as const) {
      const { page } = await render([view()], 'verifying', handlers(), locale, undefined, hold);
      const text = page.querySelector('.checks-hold')?.textContent ?? '';
      for (const key of ['checks.hold.title', 'checks.hold.dirty', 'checks.hold.files'] as const) {
        expect(text, `${locale} ${key}`).toContain(catalog[key]);
      }
      // The two short SHAs are shown, and the way out of the dirty case names the current HEAD.
      expect(text).toContain(hold.tested_head ?? 'missing');
      expect(text).toContain(hold.head ?? 'missing');
      expect(text).toContain(catalog['checks.hold.howDirty'].replace('{head}', hold.head ?? ''));
      for (const file of fixture.hold.files) expect(text).toContain(file);
      expect(button(page, catalog['checks.run']).disabled).toBe(false);
      act(() => root?.unmount());
      container?.remove();
    }
  });

  it('hold_is_hidden_without_a_hold_or_outside_verifying', async () => {
    const none = await render([view()], 'verifying');
    expect(none.page.querySelector('.checks-hold')).toBeNull();
    act(() => root?.unmount());
    container?.remove();
    const review = await render([view()], 'review', handlers(), 'en-US', undefined, fixture.hold as ChecksHold);
    expect(review.page.querySelector('.checks-hold')).toBeNull();
  });

  it('hold_for_a_moved_head_only_says_to_rerun_and_for_a_branch_change_to_switch_back', async () => {
    const moved = { ...fixture.hold, dirty: false, head_changed: true } as ChecksHold;
    for (const [locale, catalog] of [['en-US', en], ['zh-TW', zh]] as const) {
      const { page } = await render([view()], 'verifying', handlers(), locale, undefined, moved);
      const text = page.querySelector('.checks-hold')?.textContent ?? '';
      expect(text).toContain(catalog['checks.hold.howHead'].replace('{head}', moved.head ?? '').replace('{tested}', moved.tested_head ?? ''));
      expect(text).not.toContain(catalog['checks.hold.dirty']);
      act(() => root?.unmount());
      container?.remove();
      const detached = { ...moved, head_changed: false, branch_changed: true, files: [], head: null } as ChecksHold;
      const again = await render([view()], 'verifying', handlers(), locale, undefined, detached);
      const second = again.page.querySelector('.checks-hold')?.textContent ?? '';
      expect(second).toContain(catalog['checks.hold.branch']);
      expect(second).toContain(catalog['checks.hold.howBranch']);
      act(() => root?.unmount());
      container?.remove();
    }
  });

  it('refused_rerun_shows_the_worktree_changed_text', async () => {
    const h = handlers();
    h.onRun.mockRejectedValue({ code: 'worktree_changed_after_checks', message: 'the worktree has changes' });
    const { page } = await render([], 'verifying', h);
    await act(async () => button(page, en['checks.run']).click());
    expect(page.querySelector('[role="alert"]')?.textContent).toBe(en['checks.error.worktree_changed_after_checks']);
  });
});
