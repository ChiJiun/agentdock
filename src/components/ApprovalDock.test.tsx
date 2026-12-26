import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const tauri = vi.hoisted(() => ({ invoke: vi.fn() }));
vi.mock('@tauri-apps/api/core', () => ({ invoke: tauri.invoke }));
vi.mock('@tauri-apps/api/event', () => ({ listen: async () => () => undefined }));
import { readFileSync } from 'node:fs';
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import approvalFixture from '../../src-tauri/tests/fixtures/ipc/approval_view.json';
import taskFixture from '../../src-tauri/tests/fixtures/ipc/task_view.json';
import transcriptFixture from '../../src-tauri/tests/fixtures/ipc/transcript_page.json';
import configFixture from '../../src-tauri/tests/fixtures/ipc/session_config_view.json';
import { APPROVE_DELAY_MS, ApprovalDock } from './ApprovalDock';
import { TaskSessionPane } from './TaskSessionPane';
import { LanguageProvider } from '../i18n/context';
import { catalogs } from '../i18n/messages';
import { APPROVALS_POLL_MS } from '../ipc/approvals';
import type { TaskView } from '../ipc/tasks';

(globalThis as typeof globalThis & { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const internals = window as unknown as Record<string, unknown>;
const TASK = { ...(taskFixture.view as TaskView), state: 'awaiting_approval' } as TaskView;
let root: Root | undefined;
let container: HTMLDivElement | undefined;

const flush = () => act(async () => { await new Promise(r => setTimeout(r, 0)); await new Promise(r => setTimeout(r, 0)); });
async function render(node: React.ReactNode) {
  container = document.createElement('div');
  document.body.appendChild(container);
  root = createRoot(container);
  await act(async () => { root?.render(<LanguageProvider locale="en-US">{node}</LanguageProvider>); });
  await flush();
  return container;
}

beforeEach(() => {
  internals.__TAURI_INTERNALS__ = {};
  tauri.invoke.mockReset();
  tauri.invoke.mockImplementation(async (command: string) => {
    switch (command) {
      case 'approvals_pending': return [{ ...approvalFixture, task_id: TASK.task_id, expires_at: new Date(Date.now() + 600_000).toISOString() }];
      case 'task_sessions': return [{ ...transcriptFixture.single[0], state: 'awaiting_permission' }];
      case 'session_config': return configFixture.view;
      default: throw { code: 'internal', message: `unexpected ${command}` };
    }
  });
});
afterEach(() => {
  vi.useRealTimers();
  act(() => root?.unmount());
  root = undefined;
  container?.remove();
  delete internals.__TAURI_INTERNALS__;
});

describe('ApprovalDock', () => {
  it('asks the backend about its task only and renders the approval card', async () => {
    const page = await render(<ApprovalDock taskId={TASK.task_id} taskName={TASK.title}/>);
    expect(tauri.invoke).toHaveBeenCalledWith('approvals_pending', { taskId: TASK.task_id });
    expect(page.querySelectorAll('article[data-approval-id]')).toHaveLength(1);
  });

  it('renders ApprovalsView exactly once on the pane, directly above the composer', async () => {
    const page = await render(<TaskSessionPane task={TASK} report={null} onChanged={() => undefined}/>);
    expect(page.querySelectorAll('section.approvals')).toHaveLength(1);
    expect(page.querySelectorAll('article[data-approval-id]')).toHaveLength(1);
    expect(tauri.invoke.mock.calls.filter(c => c[0] === 'approvals_pending').every(c => (c[1] as { taskId: string }).taskId === TASK.task_id)).toBe(true);
    const dock = page.querySelector('.approval-dock')!;
    const composer = page.querySelector('form.composer')!;
    expect(dock.nextElementSibling).toBe(composer);
  });
});

const en = catalogs['en-US'];
const A = `${approvalFixture.approval_id.slice(0, -1)}1`;
const B = `${approvalFixture.approval_id.slice(0, -1)}2`;
const C = `${approvalFixture.approval_id.slice(0, -1)}3`;
/** What `approvals_pending` returns. */
let listed: string[];
let resolveReply: (id: string) => Promise<void>;

const settle = () => act(async () => { for (let i = 0; i < 5; i++) await Promise.resolve(); });
const wait = async (ms: number) => { await act(async () => { vi.advanceTimersByTime(ms); }); await settle(); };
const decided = () => tauri.invoke.mock.calls.filter(c => c[0] === 'approval_resolve')
  .map(c => { const a = c[1] as { approvalId: string; decision: string }; return [a.approvalId, a.decision]; });
const pendingIds = (page: HTMLElement) => [...page.querySelectorAll<HTMLElement>('article:not(.approval-card-resolved)')].map(a => a.dataset.approvalId);
const press = (page: HTMLElement, id: string, which: 'approve' | 'deny') => {
  const target = page.querySelector<HTMLButtonElement>(`article[data-approval-id="${id}"] .approval-${which}`);
  expect(target, `${which} of ${id}`).not.toBeNull();
  act(() => target!.click());
  return target!;
};

async function mountDock(...ids: string[]) {
  vi.useFakeTimers();
  listed = ids;
  resolveReply = async id => { listed = listed.filter(other => other !== id); };
  tauri.invoke.mockImplementation(async (command: string, args: { approvalId: string }) => {
    if (command === 'approvals_pending') {
      return listed.map(id => ({ ...approvalFixture, approval_id: id, task_id: TASK.task_id, reported_changes: [], expires_at: new Date(Date.now() + 600_000).toISOString() }));
    }
    if (command === 'approval_resolve') return resolveReply(args.approvalId);
    throw { code: 'internal', message: `unexpected ${command}` };
  });
  container = document.createElement('div');
  document.body.appendChild(container);
  root = createRoot(container);
  const page = container;
  act(() => root?.render(<LanguageProvider locale="en-US"><ApprovalDock taskId={TASK.task_id} taskName={TASK.title}/></LanguageProvider>));
  await settle();
  expect(pendingIds(page)).toEqual(ids);
  return page;
}

describe('ApprovalDock: approve waits after the cards changed', () => {
  it('a_new_card_cannot_be_approved_for_the_delay_and_keeps_its_focus', async () => {
    const page = await mountDock(A);
    const approve = press(page, A, 'approve');
    approve.focus();
    expect(approve.getAttribute('aria-disabled')).toBe('true');
    expect(approve.disabled).toBe(false);
    await wait(APPROVE_DELAY_MS - 1);
    press(page, A, 'approve');
    expect(decided()).toEqual([]);
    await wait(1);
    expect(approve.hasAttribute('aria-disabled')).toBe(false);
    expect(document.activeElement).toBe(approve);
    press(page, A, 'approve');
    await settle();
    expect(decided()).toEqual([[A, 'approve']]);
  });

  it('deny_never_waits', async () => {
    const page = await mountDock(A);
    expect(press(page, A, 'deny').hasAttribute('aria-disabled')).toBe(false);
    await settle();
    expect(decided()).toEqual([[A, 'deny']]);
  });

  it('a_second_card_locks_the_first_one_again', async () => {
    const page = await mountDock(A);
    await wait(APPROVE_DELAY_MS);
    listed = [A, B];
    await wait(APPROVALS_POLL_MS);
    expect(pendingIds(page)).toEqual([A, B]);
    press(page, A, 'approve');
    press(page, B, 'approve');
    await wait(APPROVE_DELAY_MS - 1);
    press(page, A, 'approve');
    press(page, B, 'approve');
    expect(decided()).toEqual([]);
    await wait(1);
    press(page, B, 'approve');
    await settle();
    expect(decided()).toEqual([[B, 'approve']]);
  });

  it('the_very_render_that_adds_a_card_is_already_locked', async () => {
    const page = await mountDock(A);
    await wait(APPROVE_DELAY_MS);
    listed = [A, B];
    // Without `act`, effects run in a later task than the commit; the observer clicks between the two.
    const seen: (string | null)[] = [];
    const observer = new MutationObserver(() => {
      const approve = page.querySelector<HTMLButtonElement>(`article[data-approval-id="${B}"] .approval-approve`);
      if (approve === null || seen.length > 0) return;
      seen.push(approve.getAttribute('aria-disabled'));
      approve.click();
    });
    observer.observe(page, { childList: true, subtree: true });
    const env = globalThis as typeof globalThis & { IS_REACT_ACT_ENVIRONMENT?: boolean };
    env.IS_REACT_ACT_ENVIRONMENT = false;
    try {
      vi.advanceTimersByTime(APPROVALS_POLL_MS);
      vi.useRealTimers();
      for (let i = 0; i < 100 && seen.length === 0; i++) await new Promise(done => setTimeout(done, 5));
    } finally {
      env.IS_REACT_ACT_ENVIRONMENT = true;
      observer.disconnect();
    }
    await flush();
    expect(seen).toEqual(['true']);
    expect(decided()).toEqual([]);
  });

  it('a_double_click_on_one_card_cannot_approve_the_card_that_moves_into_its_place', async () => {
    const page = await mountDock(A, B);
    await wait(APPROVE_DELAY_MS);
    press(page, A, 'approve');
    await settle();
    expect(pendingIds(page)).toEqual([B]);
    press(page, B, 'approve');
    expect(decided()).toEqual([[A, 'approve']]);
    await wait(APPROVE_DELAY_MS);
    press(page, B, 'approve');
    await settle();
    expect(decided()).toEqual([[A, 'approve'], [B, 'approve']]);
  });

  it('a_card_that_came_and_went_within_the_delay_still_locks_the_one_left', async () => {
    const page = await mountDock(A);
    await wait(APPROVE_DELAY_MS);
    listed = [A, B];
    await wait(APPROVALS_POLL_MS);
    press(page, B, 'deny');
    await settle();
    expect(pendingIds(page)).toEqual([A]);
    press(page, A, 'approve');
    expect(decided()).toEqual([[B, 'deny']]);
  });

  it('an_unchanged_poll_does_not_lock_again', async () => {
    const page = await mountDock(A);
    await wait(APPROVALS_POLL_MS);
    expect(tauri.invoke.mock.calls.filter(c => c[0] === 'approvals_pending').length).toBeGreaterThan(1);
    press(page, A, 'approve');
    await settle();
    expect(decided()).toEqual([[A, 'approve']]);
  });

  it('a_new_card_moves_no_focus_and_scrolls_nothing', async () => {
    const page = await mountDock();
    const draft = document.createElement('textarea');
    page.appendChild(draft);
    draft.focus();
    const scroll = vi.fn();
    Element.prototype.scrollIntoView = scroll;
    try {
      listed = [A];
      await wait(APPROVALS_POLL_MS);
      await wait(APPROVE_DELAY_MS);
      expect(pendingIds(page)).toEqual([A]);
      expect(document.activeElement).toBe(draft);
      expect(scroll).not.toHaveBeenCalled();
    } finally {
      delete (Element.prototype as Partial<Element>).scrollIntoView;
    }
  });
});

describe('ApprovalDock: what stays on screen', () => {
  // jsdom has no layout: this checks the rule's condition against the DOM, not where the dock is drawn.
  // Read from disk: vitest gives an empty string for an imported stylesheet, `?raw` included.
  const styles = readFileSync('src/styles.css', 'utf8');
  const rule = /\.approval-dock:has\((.+)\) \{([^}]*)\}/.exec(styles);
  const pinned = (page: HTMLElement) => page.querySelector('.approval-dock')!.querySelector(rule?.[1] ?? '') !== null;

  it('the_pinning_rule_exists_and_scrolls_inside', () => {
    expect(rule?.[2]).toMatch(/position: sticky; bottom: -25px;/);
    expect(rule?.[2]).toMatch(/max-height: 55vh; overflow-y: auto;/);
    expect(styles.match(/\.approval-dock[^{]*\{[^}]*position:/g)).toHaveLength(1);
  });

  it('is_pinned_only_while_a_card_is_pending_or_an_error_is_shown', async () => {
    const page = await mountDock();
    expect(pinned(page)).toBe(false);
    listed = [A];
    await wait(APPROVALS_POLL_MS);
    expect(pinned(page)).toBe(true);
    press(page, A, 'deny');
    await settle();
    expect(page.textContent).toContain(en['approval.result.denied']);
    expect(pinned(page)).toBe(false);
    listed = [B];
    await wait(APPROVALS_POLL_MS);
    resolveReply = async () => { listed = []; throw { code: 'not_pending', message: 'x' }; };
    press(page, B, 'deny');
    await settle();
    expect(pendingIds(page)).toEqual([]);
    expect(page.textContent).toContain(en['approval.error.not_pending']);
    expect(pinned(page)).toBe(true);
  });

  it('only_the_newest_result_is_kept_and_a_decided_card_never_comes_back', async () => {
    const page = await mountDock(A, B, C);
    await wait(APPROVE_DELAY_MS);
    // The list still has the decided cards, as an answer read before the decision would.
    resolveReply = async () => undefined;
    const results = () => [...page.querySelectorAll('.approval-card-resolved')].map(e => e.textContent);
    press(page, A, 'approve');
    await settle();
    expect(results()).toEqual([en['approval.result.approved']]);
    press(page, B, 'deny');
    await settle();
    await wait(APPROVALS_POLL_MS);
    expect(results()).toEqual([en['approval.result.denied']]);
    expect(pendingIds(page)).toEqual([C]);
    expect(page.querySelector(`article[data-approval-id="${C}"] pre`)).not.toBeNull();
  });
});
