import { describe, expect, it, vi } from 'vitest';

const tauri = vi.hoisted(() => ({ invoke: vi.fn(), listeners: [] as Array<(e: { payload: unknown }) => void> }));
vi.mock('@tauri-apps/api/core', () => ({ invoke: tauri.invoke }));
vi.mock('@tauri-apps/api/event', () => ({
  listen: (_name: string, handler: (e: { payload: unknown }) => void) => {
    tauri.listeners.push(handler);
    return Promise.resolve(() => { tauri.listeners.splice(tauri.listeners.indexOf(handler), 1); });
  },
}));
import { act } from 'react';
import { notePrTasks } from './prWorks';
import { catalogs, t } from '../i18n/messages';
import { ACTION_REASONS, type CiCheckView, type PrCiStatusView } from '../ipc/ci';
import { CHECK_STATES } from '../ipc/contract';
import { ID, deferred, prPanelHarness, prTask, refusal } from '../testing/prPanel';
import { CI_CHECK, CI_STATUSES, GREEN_NOT_ACCEPTABLE, PR_VIEW, PULL_REQUEST, PUSHED_SHA, ciView } from '../testing/prStatus';

const h = prPanelHarness(tauri);
const GREEN = ciView({ kind: 'success' });
const COMPLETED: PrCiStatusView = { ...PR_VIEW, task_state: 'completed', phase: { kind: 'completed' }, pull_request: PULL_REQUEST };
const CAN_GIVE_UP: PrCiStatusView = { ...PR_VIEW, can_give_up: true };
const primary = () => [...h.panel()!.querySelectorAll('.primary-button')].map(b => b.textContent);
const confirm = () => h.panel()!.querySelector<HTMLElement>('.accept-confirm');
const checks = (...states: CiCheckView['state'][]) => states.map(state => ({ ...CI_CHECK, state }));
const withAccept = (view: PrCiStatusView, available: boolean): PrCiStatusView =>
  ({ ...view, actions: { ...view.actions, accept: { actor: 'user', available, reason: available ? null : 'ci_failed' } } });
const failing = (...states: CiCheckView['state'][]) => {
  const view = ciView({ kind: 'failure', failed: ['x'] });
  return { ...view, phase: { ...view.phase, checks: checks(...states) } } as PrCiStatusView;
};

describe('accept', () => {
  it('accept_follows_actions_not_status', async () => {
    for (const status of CI_STATUSES) {
      for (const available of [true, false]) {
        h.status = withAccept(ciView(status), available);
        await h.show(prTask('ci'));
        await h.storeChanged();
        expect(h.button('Accept')!.disabled, `${status.kind} ${available}`).toBe(!available);
      }
    }
  });

  it('a_green_status_that_cannot_be_accepted_says_why', async () => {
    const en = catalogs['en-US'];
    const reasons: string[] = [];
    for (const view of GREEN_NOT_ACCEPTABLE) {
      h.status = view;
      await h.show(prTask('ci'));
      await h.storeChanged();
      expect(h.button('Accept')!.disabled).toBe(true);
      expect(h.text()).toContain(en['ci.successOnly']);
      expect(h.text()).not.toContain('waits for your decision');
      const reason = view.actions.accept.reason!;
      expect(h.text()).toContain(t('en-US', 'ci.accept.blocked', { reason: en[`ci.accept.${reason}` as keyof typeof en] }));
      reasons.push(reason);
    }
    expect(reasons).toEqual(['ci_pending', 'earlier_failure']);
    h.status = GREEN;
    await h.storeChanged();
    expect(h.text()).toContain('waits for your decision');
    expect(h.text()).not.toContain('Accept is not available now');
  });

  it('every_reason_is_shown_and_none_before_github_was_read', async () => {
    const seen = new Set<string>();
    for (const reason of ACTION_REASONS) {
      const view = ciView({ kind: 'pending' });
      view.actions = { ...view.actions, accept: { actor: 'user', available: false, reason } };
      h.status = view;
      await h.show(prTask('ci'));
      await h.storeChanged();
      const line = [...h.panel()!.querySelectorAll('p')].map(p => p.textContent!).find(p => p.startsWith('Accept is not available now: '))!;
      expect(line, reason).not.toMatch(/[{}]/);
      seen.add(line);
    }
    // `publish_blocked` and `not_evaluated` belong to `publish`; the backend never gives them for an accept.
    expect(seen.size).toBe(ACTION_REASONS.length - 2);
    for (const ci_watch of ['none', 'starting'] as const) {
      h.status = ciView({ kind: 'no_checks' }, { ci_watch });
      await h.storeChanged();
      expect(h.text()).not.toContain('Accept is not available now');
    }
  });

  it('accept_needs_confirm_and_runs_once', async () => {
    const wait = deferred();
    h.status = GREEN;
    h.handlers.task_accept_ci = () => wait.promise;
    await h.show(prTask('ci'));
    // What the decision is about is on screen before it is asked.
    expect(h.text()).toContain(`Pushed commit: ${PUSHED_SHA.slice(0, 12)}`);
    expect(h.text()).toContain(PULL_REQUEST.url);
    await h.click(h.button('Accept'));
    expect(h.calls('task_accept_ci')).toHaveLength(0);
    expect(primary()).toEqual(['Accept and complete']);
    expect(document.activeElement).toBe(confirm());
    expect(document.getElementById(confirm()!.getAttribute('aria-describedby')!)!.textContent).toContain('The pull request is not merged');
    const send = h.button('Accept and complete')!;
    expect(send.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', repeat: true, bubbles: true, cancelable: true }))).toBe(false);
    await act(async () => { send.click(); send.click(); });
    expect(h.calls('task_accept_ci')).toEqual([{ taskId: ID }]);
    expect(h.button('Accept')!.disabled).toBe(true);
    expect(confirm()).toBeNull();
    expect(h.text()).toContain('then completing the task…');
    await h.settle();
    expect(document.activeElement).toBe(h.panel());
    h.status = COMPLETED;
    await act(async () => wait.resolve(null));
    await h.show(prTask('completed'));
    expect(h.text()).toContain('merge it there yourself');
    expect(h.buttons()).toEqual(['Copy link']);
  });

  it('back_sends_nothing_and_returns_the_focus', async () => {
    h.status = GREEN;
    await h.show(prTask('ci'));
    await h.click(h.button('Accept'));
    await h.click(h.button('Back'));
    expect(confirm()).toBeNull();
    expect(document.activeElement).toBe(h.button('Accept'));
    expect(h.calls('task_accept_ci')).toHaveLength(0);
    await h.click(h.button('Accept'));
    h.status = () => { throw refusal('internal'); };
    await h.storeChanged();
    await h.click(h.button('Back'));
    expect(h.button('Accept')!.disabled).toBe(true);
    expect(document.activeElement).toBe(h.panel());
  });

  it('an_open_confirm_closes_when_the_result_changes', async () => {
    h.status = GREEN;
    await h.show(prTask('ci'));
    await h.click(h.button('Accept'));
    h.status = ciView({ kind: 'pending' });
    await h.storeChanged();
    expect(confirm()).toBeNull();
    await h.settle();
    expect(document.activeElement).toBe(h.panel());
    h.status = GREEN;
    await h.storeChanged();
    expect(confirm()).toBeNull();
  });

  it('an_open_confirm_cannot_be_used_while_the_status_is_unknown', async () => {
    h.status = GREEN;
    await h.show(prTask('ci'));
    await h.click(h.button('Accept'));
    h.status = () => { throw refusal('internal'); };
    await h.storeChanged();
    expect(h.button('Accept and complete')!.disabled).toBe(true);
  });

  it('a_refused_accept_says_why_and_stays_in_ci', async () => {
    for (const [code, words] of [['ci_not_accepted', 'CI does not allow completing the task now'], ['transition_refused', 'The task or its CI result changed']] as const) {
      h.status = GREEN;
      h.handlers.task_accept_ci = () => { h.status = ciView({ kind: 'unavailable', consecutive_failures: 1 }); throw refusal(code, { reason: 'ci_unavailable' }); };
      await h.show(prTask('ci'));
      await h.storeChanged();
      await h.click(h.button('Accept'));
      await h.click(h.button('Accept and complete'));
      expect(h.alertText(), code).toContain(words);
      expect(document.activeElement, code).toBe(h.panel()!.querySelector('[role="alert"]'));
      expect(h.text()).toContain('could not be read 1 times');
    }
  });
});

describe('CI status', () => {
  it('failure_tells_whether_the_task_goes_back_by_itself', async () => {
    const auto = 'sends the task back to the agent by itself';
    const cancelled = 'A cancelled check does not send the task back by itself.';
    for (const [states, words] of [
      [['failed', 'running'], auto], [['cancelled', 'failed'], auto], [['cancelled', 'passed'], cancelled], [['passed'], null],
    ] as const) {
      h.status = failing(...states);
      await h.show(prTask('ci'));
      await h.storeChanged();
      for (const other of [auto, cancelled]) expect(h.text().includes(other), `${states.join()}: ${other}`).toBe(other === words);
    }
  });

  it('no_checks_and_head_changed_have_a_way_out', async () => {
    h.status = ciView({ kind: 'no_checks' });
    await h.show(prTask('ci'));
    expect(h.text()).toContain('you can complete it without a pull request');
    h.status = ciView({ kind: 'no_checks' }, { ci_watch: 'starting' });
    await h.storeChanged();
    expect(h.text()).not.toContain('you can complete it without a pull request');
    h.status = ciView({ kind: 'head_changed', expected: PUSHED_SHA, found: 'c'.repeat(40) }, { ci_watch: 'stopped' });
    await h.storeChanged();
    expect(h.text()).toContain('AgentDock never force-pushes');
    expect(h.button('Check again')!.disabled).toBe(false);
  });

  it('each_check_is_text_with_its_own_state', async () => {
    const view = failing(...CHECK_STATES);
    if (view.phase.kind === 'ci') view.phase.checks[0]!.name = '<img src=x>\u202E build';
    h.status = view;
    await h.show(prTask('ci'));
    const items = [...h.panel()!.querySelectorAll('ul[aria-label="CI checks"] li')].map(li => li.textContent!);
    expect(items).toHaveLength(CHECK_STATES.length);
    expect(items[0]).toContain('<img src=x>⟨U+202E⟩ build');
    expect(items.map((_, n) => items[n]!.includes('PASS'))).toEqual(CHECK_STATES.map(s => s === 'passed'));
    expect(new Set(items.slice(1)).size).toBe(CHECK_STATES.length - 1);
    expect(h.panel()!.querySelector('img, a')).toBeNull();
    h.status = { ...view, ci_watch: 'starting' };
    await h.storeChanged();
    expect(h.panel()!.querySelector('ul[aria-label="CI checks"]')).toBeNull();
  });
});

describe('send back', () => {
  const NOTE = 'Note to the implementation agent';

  it('send_back_needs_a_note', async () => {
    h.status = ciView({ kind: 'no_checks' });
    h.handlers.task_ci_send_back = () => null;
    await h.show(prTask('ci'));
    for (const [value, good] of [['', false], [' \n', false], ['😀'.repeat(20_001), false], ['😀'.repeat(20_000), true], ['fix it', true]] as const) {
      await h.type(NOTE, value);
      expect(h.button('Send back')!.disabled, String(value.length)).toBe(!good);
      if (!good) await act(async () => { h.panel()!.querySelector('form')!.dispatchEvent(new Event('submit', { bubbles: true, cancelable: true })); });
    }
    expect(h.calls('task_ci_send_back')).toHaveLength(0);
    const note = h.field(NOTE)!;
    expect(document.getElementById(note.getAttribute('aria-describedby')!)!.textContent).toContain('has to make a new commit');
    await h.click(h.button('Send back'));
    expect(h.calls('task_ci_send_back')).toEqual([{ taskId: ID, note: 'fix it' }]);
    expect(h.field(NOTE)!.value).toBe('');
  });

  it('send_back_is_possible_whatever_ci_says', async () => {
    for (const status of CI_STATUSES) {
      h.status = ciView(status);
      await h.show(prTask('ci'));
      await h.storeChanged();
      await h.type(NOTE, 'x');
      expect(h.button('Send back')!.disabled, status.kind).toBe(false);
    }
  });

  it('send_back_failure_keeps_the_note', async () => {
    const wait = deferred();
    h.status = GREEN;
    h.handlers.task_ci_send_back = () => wait.promise;
    await h.show(prTask('ci'));
    await h.type(NOTE, 'fix it');
    await h.click(h.button('Send back'));
    expect(h.text()).toContain('Sending the task back…');
    expect((h.field(NOTE) as HTMLTextAreaElement).readOnly).toBe(true);
    expect(h.button('Send back')!.disabled).toBe(true);
    await act(async () => { h.panel()!.querySelector('form')!.dispatchEvent(new Event('submit', { bubbles: true, cancelable: true })); });
    expect(h.calls('task_ci_send_back')).toHaveLength(1);
    await act(async () => wait.reject(refusal('transition_refused')));
    expect(h.alertText()).toContain('The task or its CI result changed');
    expect(h.field(NOTE)!.value).toBe('fix it');
  });

  it('the_note_survives_a_task_switch_and_ends_with_the_stay', async () => {
    const other = prTask('running', { task_id: 'task_other' });
    h.status = GREEN;
    await h.show(prTask('ci'), [other]);
    await h.type(NOTE, 'half written');
    await h.show(other, [prTask('ci')]);
    await h.show(prTask('ci'), [other]);
    expect(h.field(NOTE)!.value).toBe('half written');
    notePrTasks(h.works, [prTask('running')]);
    await h.show(prTask('running'));
    await h.show(prTask('ci'));
    expect(h.field(NOTE)!.value).toBe('');
  });
});

describe('give up', () => {
  it('give_up_only_when_backend_says_so', async () => {
    await h.show(prTask());
    expect(h.button('Give up')).toBeUndefined();
    for (const view of [CAN_GIVE_UP, { ...CAN_GIVE_UP, pushed_sha: PUSHED_SHA }, { ...CAN_GIVE_UP, pushed_sha: PUSHED_SHA, pull_request: PULL_REQUEST }]) {
      h.status = view;
      await h.storeChanged();
      expect(h.button('Give up')!.disabled).toBe(false);
    }
    h.status = ciView({ kind: 'pending' }, { can_give_up: true });
    await h.show(prTask('ci'));
    expect(h.button('Give up')).toBeUndefined();
  });

  it('give_up_needs_confirm', async () => {
    h.status = CAN_GIVE_UP;
    h.handlers.task_fail_pr = () => { h.status = { ...PR_VIEW, task_state: 'failed', phase: { kind: 'outside' } }; return null; };
    await h.show(prTask());
    await h.click(h.button('Give up'));
    expect(confirm()!.textContent).toContain('The task ends as failed.');
    expect(primary()).toEqual(['Push branch']);
    expect(h.calls('task_fail_pr')).toHaveLength(0);
    await h.click(h.button('Give up on this task'));
    expect(h.calls('task_fail_pr')).toEqual([{ taskId: ID }]);
    await h.show(prTask('failed'));
    expect(h.panel()).toBeNull();
  });

  it('a_refused_give_up_says_why', async () => {
    h.status = CAN_GIVE_UP;
    h.handlers.task_fail_pr = () => { h.status = PR_VIEW; throw refusal('transition_refused'); };
    await h.show(prTask());
    await h.click(h.button('Give up'));
    await h.click(h.button('Give up on this task'));
    expect(h.alertText()).toContain('nothing was done');
    expect(h.button('Give up')).toBeUndefined();
  });
});

describe('completed', () => {
  it('completed_shows_the_pr_and_no_merge_button', async () => {
    h.status = COMPLETED;
    await h.show(prTask('completed'));
    expect(h.panel()!.querySelector('code')!.textContent).toBe(PULL_REQUEST.url);
    expect(h.text()).toContain('AgentDock does not merge it');
    expect(h.buttons()).toEqual(['Copy link']);
    expect(h.steps()).toEqual([]);
  });

  it('completed_after_a_send_back_does_not_offer_the_older_pr_as_the_result', async () => {
    h.handlers.task_ci_send_back = () => null;
    h.status = ciView({ kind: 'no_checks' });
    await h.show(prTask('ci'));
    // The way out that this screen itself names.
    expect(h.text()).toContain('you can complete it without a pull request');
    expect(h.text()).toContain('or complete the task without a pull request');
    await h.type('Note to the implementation agent', 'fix it');
    await h.click(h.button('Send back'));
    for (const state of ['running', 'review'] as const) {
      await h.show(prTask(state));
      expect(h.panel(), state).toBeNull();
    }
    h.status = COMPLETED;
    await h.show(prTask('completed'));
    expect(h.text()).toContain(PULL_REQUEST.url);
    expect(h.text()).toContain('Anything changed after the last push is not in it');
    expect(h.text()).toContain('sent back and then completed without a pull request');
    expect(h.text()).toContain('check on GitHub that it has the commits you want before you merge it');
    await h.show(prTask('completed'), [], 'zh-TW');
    expect(h.text()).toContain('最後一次推送之後的修改不在裡面');
    expect(h.text()).toContain('請先在 GitHub 確認 PR 裡是你要的 commit');
  });

  it('completed_without_pr_shows_nothing_even_while_reading_or_unreadable', async () => {
    const wait = deferred();
    h.status = () => wait.promise;
    await h.show(prTask('completed'));
    expect(h.panel()).toBeNull();
    await act(async () => wait.reject(refusal('internal')));
    expect(h.panel()).toBeNull();
    h.status = { ...COMPLETED, pull_request: null };
    await h.storeChanged();
    expect(h.panel()).toBeNull();
  });

  it('a_task_seen_in_ci_keeps_its_panel_until_the_link_is_read', async () => {
    h.status = GREEN;
    await h.show(prTask('ci'));
    const panel = h.panel();
    const wait = deferred();
    h.status = () => wait.promise;
    await h.show(prTask('completed'));
    expect(h.panel()).toBe(panel);
    expect(h.buttons()).toEqual([]);
    expect(h.steps()).toEqual([]);
    expect(h.text()).toContain('Reading the pull request status…');
    await act(async () => wait.reject(refusal('internal')));
    expect(h.alertText()).toContain('The pull request status could not be read');
    h.status = COMPLETED;
    await h.click(h.button('Read again'));
    expect(h.text()).toContain('AgentDock does not merge it');
  });
});

it('every_button_and_field_is_named_in_both_languages', async () => {
  for (const locale of ['en-US', 'zh-TW'] as const) {
    h.status = GREEN;
    await h.show(prTask('ci', { task_id: `task_${locale}` }), [], locale);
    await h.click(h.button(t(locale, 'ci.accept')));
    expect(h.button(t(locale, 'ci.accept.confirm'))).toBeTruthy();
    expect(h.field(t(locale, 'review.sendBack.label'))).not.toBeNull();
    expect(h.text()).not.toMatch(/\b(ci|pr)\.[a-zA-Z]/);
  }
  const zh = catalogs['zh-TW'] as Record<string, string>;
  for (const [key, en] of Object.entries(catalogs['en-US'])) {
    if (key.startsWith('ci.') || key.startsWith('pr.giveUp')) expect(zh[key], key).not.toBe(en);
  }
});
