import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const tauri = vi.hoisted(() => ({ invoke: vi.fn(), listeners: [] as Array<(e: { payload: unknown }) => void> }));
vi.mock('@tauri-apps/api/core', () => ({ invoke: tauri.invoke }));
vi.mock('@tauri-apps/api/event', () => ({
  listen: (_name: string, handler: (e: { payload: unknown }) => void) => {
    tauri.listeners.push(handler);
    return Promise.resolve(() => { tauri.listeners.splice(tauri.listeners.indexOf(handler), 1); });
  },
}));
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import taskFixture from '../../src-tauri/tests/fixtures/ipc/task_view.json';
import fixture from '../../src-tauri/tests/fixtures/ipc/findings_view.json';
import { FindingsPanel, REVIEW_POLL_MS, type ReviewDrafts } from './FindingsPanel';
import { LanguageProvider } from '../i18n/context';
import type { Locale } from '../i18n/language';
import { catalogs, t } from '../i18n/messages';
import { REVIEW_VERDICT_ERRORS, type TaskState } from '../ipc/contract';
import { TASK_ERROR_CODES, type TaskView } from '../ipc/tasks';
import { REVIEW_ERROR_CODES, REVIEW_FAILURE_CODES, type FindingsView, type VerdictView } from '../ipc/review';

(globalThis as typeof globalThis & { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const internals = window as unknown as Record<string, unknown>;
let root: Root | undefined;
let container: HTMLDivElement | undefined;

const EMPTY: FindingsView = { verdict: null, reviewer: null, failure: null };
const BLOCKING = fixture.view.verdict as unknown as VerdictView;
const MERGEABLE: VerdictView = { ...BLOCKING, verdict: 'mergeable', blocking: [] };
const RUNNING = { close_failed: false, denial_limit: false, closing: false };

function task(state: TaskState = 'review', extra: Partial<TaskView> = {}): TaskView {
  return { ...(taskFixture.view as TaskView), state, interruption: null, acceptance: null, ...extra };
}

type Handler = (args: Record<string, unknown>) => unknown;
/** `review_findings` answers `views[task id]`; other commands answer through `handlers`. */
function backend(views: Record<string, FindingsView>, handlers: Record<string, Handler> = {}) {
  tauri.invoke.mockImplementation(async (command: string, args: Record<string, unknown>) => {
    if (command === 'review_findings') return views[String(args.taskId)] ?? EMPTY;
    return handlers[command]?.(args);
  });
}
const calls = (command: string) => tauri.invoke.mock.calls.filter(c => c[0] === command);
const only = (view: FindingsView, handlers: Record<string, Handler> = {}) => backend({ [task().task_id]: view }, handlers);

async function draw(t: TaskView, onChanged: () => void, locale: Locale) {
  await act(async () => {
    root?.render(<LanguageProvider locale={locale}><FindingsPanel task={t} onChanged={onChanged}/></LanguageProvider>);
  });
}

async function render(t: TaskView = task(), locale: Locale = 'en-US') {
  const onChanged = vi.fn();
  container = document.createElement('div');
  document.body.appendChild(container);
  root = createRoot(container);
  await draw(t, onChanged, locale);
  return { page: container, onChanged, rerender: (next: TaskView) => draw(next, onChanged, locale) };
}

const button = (page: HTMLElement, text: string) => [...page.querySelectorAll('button')].find(b => b.textContent === text);
const note = (page: HTMLElement) => page.querySelector('textarea')!;
const alertText = (page: HTMLElement) => page.querySelector('[role="alert"]')?.textContent ?? '';

async function click(el: HTMLElement | undefined | null) {
  expect(el).toBeTruthy();
  await act(async () => { el!.click(); });
}
async function type(page: HTMLElement, text: string) {
  const el = note(page);
  const set = Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!;
  await act(async () => { set.call(el, text); el.dispatchEvent(new Event('input', { bubbles: true })); });
}
const storeChanged = (head: number) => act(async () => { tauri.listeners.forEach(h => h({ payload: { head_seq: head } })); });
const advance = (ms: number) => act(async () => { await vi.advanceTimersByTimeAsync(ms); });
const reviewButtons = (page: HTMLElement) => ['Send back', 'Rerun review', 'Complete without PR'].map(t => button(page, t)!);

beforeEach(() => {
  internals.__TAURI_INTERNALS__ = {};
  tauri.invoke.mockReset();
  tauri.listeners.length = 0;
});

afterEach(() => {
  act(() => root?.unmount());
  root = undefined;
  container?.remove();
  container = undefined;
  vi.useRealTimers();
  delete internals.__TAURI_INTERNALS__;
});

describe('FindingsPanel content', () => {
  it('shows Blocking and Suggestion tags as text with title, category, location and detail', async () => {
    only({ ...EMPTY, verdict: BLOCKING });
    const { page } = await render();
    const items = [...page.querySelectorAll('li.finding')];
    expect(items.map(li => li.querySelector('.finding-tag')?.textContent)).toEqual(['Blocking', 'Suggestion']);
    expect(items[0]!.textContent).toContain('Panic on empty input');
    expect(items[0]!.textContent).toContain('bug');
    expect(items[0]!.textContent).toContain('src/parser.rs:42');
    expect(items[0]!.textContent).toContain('parse("") unwraps None.');
    expect(page.textContent).toContain('AI reviewer: blocking findings');
    expect(page.textContent).toContain('0123456789ab');
    expect(page.textContent).not.toContain('earlier round');
  });

  it('renders markup and links in a finding as plain text', async () => {
    const evil = '<img src=x onerror="alert(1)"> [x](javascript:alert(1)) https://example.invalid';
    const finding = { title: evil, category: 'bug', file: evil, line: null, detail: evil };
    only({ ...EMPTY, verdict: { ...BLOCKING, blocking: [finding], suggestions: [] }, failure: { code: 'not_sent_back', detail: evil } });
    const { page } = await render();
    expect(page.querySelector('img, a')).toBeNull();
    expect(page.querySelector('li.finding')!.textContent!.split(evil)).toHaveLength(4);
    expect(page.textContent).toContain(evil);
  });

  it('says "No review yet" without a verdict, reviewer or failure', async () => {
    only(EMPTY);
    const { page } = await render();
    expect(page.textContent).toContain('No review yet');
  });

  it.each([
    ['en-US', 'AI reviewer: no blocking findings — not an approval'],
    ['zh-TW', 'AI reviewer：沒有必修問題 — 這不是人的核准'],
  ] as const)('mergeable_is_labelled_not_an_approval (%s)', async (locale, label) => {
    only({ ...EMPTY, verdict: MERGEABLE });
    const { page } = await render(task(), locale);
    expect(page.textContent).toContain(label);
    expect(page.textContent).not.toMatch(/approved|已核准|✓|✔|✅/i);
    expect(page.querySelector('svg, img')).toBeNull();
  });

  it('keeps "approved" and check marks out of every review message', () => {
    for (const catalog of Object.values(catalogs)) {
      for (const [key, text] of Object.entries(catalog)) {
        if (key.startsWith('review.')) expect(text, key).not.toMatch(/approved|已核准|✓|✔|✅/i);
      }
    }
  });

  it('marks a verdict that is not current as an earlier round', async () => {
    only({ ...EMPTY, verdict: { ...MERGEABLE, current: false } });
    const { page } = await render();
    expect(page.textContent).toContain('earlier round');
  });

  it.each(REVIEW_VERDICT_ERRORS)('explains an unparseable verdict: %s', async error => {
    only({ ...EMPTY, verdict: { ...MERGEABLE, verdict: 'unparseable', error, suggestions: [] } });
    const { page } = await render();
    expect(page.textContent).toContain('AI reviewer: the result could not be read');
    expect(page.textContent).toContain(catalogs['en-US'][`review.verdictError.${error}`]);
  });

  it.each(REVIEW_FAILURE_CODES)('explains the failure %s and shows its detail', async code => {
    only({ ...EMPTY, failure: { code, detail: 'the host said why' } });
    const { page } = await render();
    expect(page.textContent).toContain(catalogs['en-US'][`review.failure.${code}`]);
    expect(page.textContent).toContain(catalogs['en-US'][`review.failure.${code}.nextStep`]);
    expect(page.textContent).toContain('the host said why');
    expect(page.textContent).not.toContain('No review yet');
    expect(button(page, 'Rerun review')!.disabled).toBe(code === 'no_tested_commit');
  });
});

describe('proceed to PR', () => {
  const PROCEED = 'Proceed to PR';
  const GO = 'Go to the PR step';
  const en = catalogs['en-US'];
  const VERDICT: FindingsView = { ...EMPTY, verdict: MERGEABLE };
  const withItems = task('review', { acceptance: { items: [
    { item_id: 'a', description: 'first', status: 'pending' },
    { item_id: 'b', description: 'second', status: 'passed' },
    { item_id: 'c', description: 'third', status: 'failed' },
  ] } as unknown as TaskView['acceptance'] });
  const groups = (page: HTMLElement) => [...page.querySelectorAll('.accept-confirm')].map(g => document.getElementById(g.getAttribute('aria-labelledby')!)!.textContent);
  const primary = (page: HTMLElement) => [...page.querySelectorAll('.primary-button')].map(b => b.textContent);

  it('proceed_only_for_a_current_mergeable_verdict', async () => {
    const views: Record<string, FindingsView> = { [task().task_id]: VERDICT };
    backend(views);
    const { page, rerender } = await render();
    expect(button(page, PROCEED)!.disabled).toBe(false);
    expect(primary(page)).toEqual([PROCEED]);
    const without: FindingsView[] = [
      EMPTY,
      { ...EMPTY, verdict: { ...MERGEABLE, current: false } },
      { ...EMPTY, verdict: BLOCKING },
      { ...EMPTY, verdict: { ...MERGEABLE, verdict: 'unparseable', error: 'bad_json', suggestions: [] } },
      { ...VERDICT, reviewer: RUNNING },
      { ...VERDICT, reviewer: { ...RUNNING, close_failed: true } },
    ];
    for (const [n, view] of without.entries()) {
      views[task().task_id] = view;
      await storeChanged(n + 2);
      expect(button(page, PROCEED), JSON.stringify(view)).toBeUndefined();
      expect(primary(page)).toEqual(['Send back']);
      expect(page.textContent).not.toContain(en['review.mergeableNext']);
    }
    views[task().task_id] = VERDICT;
    await storeChanged(50);
    expect(button(page, PROCEED)).toBeDefined();
    await rerender(task('running'));
    expect(button(page, PROCEED)).toBeUndefined();
  });

  it('proceed_sends_exactly_the_ticked_ids', async () => {
    only(VERDICT);
    const { page, onChanged, rerender } = await render(withItems);
    await click(button(page, PROCEED));
    expect(calls('review_proceed_to_pr')).toHaveLength(0);
    expect(page.textContent).toContain(en['review.proceed.body']);
    expect(page.textContent).toContain(en['review.proceed.unverified']);
    expect(page.textContent).not.toContain(en['tasks.acceptWithoutPr.body']);
    const boxes = [...page.querySelectorAll<HTMLInputElement>('input[type="checkbox"]')];
    expect(boxes.map(b => b.closest('label')!.textContent!.trim())).toEqual(['first', 'third']);
    expect(document.activeElement).toBe(boxes[0]);
    await click(boxes[0]);
    expect(button(page, GO)!.disabled).toBe(true);
    await click(boxes[1]);
    // A newer checklist does not change what the user ticked.
    await rerender({ ...withItems, acceptance: { items: [{ item_id: 'z', description: 'new', status: 'pending' }] } as unknown as TaskView['acceptance'] });
    await click(button(page, GO));
    expect(calls('review_proceed_to_pr')).toEqual([['review_proceed_to_pr', { taskId: task().task_id, acknowledgedIds: ['a', 'c'] }]]);
    expect(calls('review_accept_without_pr')).toHaveLength(0);
    expect(onChanged).toHaveBeenCalled();
    expect(page.querySelector('[role="status"]')!.textContent).toContain(en['review.proceeded']);
    expect(page.querySelector('.accept-confirm')).toBeNull();
    expect(button(page, PROCEED)).toBeUndefined();
    await rerender(task('pr'));
    expect(page.querySelector('[role="status"]')!.textContent).toContain(en['review.proceeded']);
  });

  it('proceed_unverified_items_asks_again_with_its_own_text', async () => {
    let refuse = true;
    only(VERDICT, {
      review_proceed_to_pr: () => {
        if (!refuse) return undefined;
        refuse = false;
        return Promise.reject({ code: 'unverified_items', message: 'x', ids: ['b'] });
      },
    });
    const { page } = await render(task('review', { ...withItems, acceptance: { items: [withItems.acceptance!.items[1]!] } as unknown as TaskView['acceptance'] }));
    await click(button(page, PROCEED));
    expect(page.querySelector('input[type="checkbox"]')).toBeNull();
    await click(button(page, GO));
    expect(alertText(page)).toBe(en['review.proceed.unverifiedChanged']);
    const box = page.querySelector<HTMLInputElement>('input[type="checkbox"]')!;
    expect(box.closest('label')!.textContent).toContain('second');
    expect(button(page, GO)!.disabled).toBe(true);
    await click(box);
    await click(button(page, GO));
    expect(calls('review_proceed_to_pr').map(c => c[1].acknowledgedIds)).toEqual([[], ['b']]);
  });

  it('only_one_confirm_is_open', async () => {
    only(VERDICT);
    const { page } = await render();
    await click(button(page, PROCEED));
    expect(groups(page)).toEqual([PROCEED]);
    expect(primary(page)).toEqual([GO]);
    await click(button(page, 'Complete without PR'));
    expect(groups(page)).toEqual(['Complete without PR']);
    await click(button(page, PROCEED));
    expect(groups(page)).toEqual([PROCEED]);
  });

  it('proceed_waits_for_the_findings_after_a_new_review_was_asked_for', async () => {
    let answer: ((view: FindingsView) => void) | undefined;
    tauri.invoke.mockImplementation(async (command: string) => {
      if (command !== 'review_findings') return undefined;
      return calls('review_rerun').length === 0 ? VERDICT : new Promise<FindingsView>(done => { answer = done; });
    });
    const { page } = await render();
    await click(button(page, PROCEED));
    await click(button(page, 'Rerun review'));
    expect(calls('review_rerun')).toHaveLength(1);
    expect(button(page, GO)!.disabled).toBe(true);
    await click(button(page, 'Back'));
    expect(button(page, PROCEED)!.disabled).toBe(true);
    await act(async () => answer!(VERDICT));
    expect(button(page, PROCEED)!.disabled).toBe(false);
    expect(calls('review_proceed_to_pr')).toHaveLength(0);
  });

  it('an open confirm goes away with the verdict it was about', async () => {
    const views: Record<string, FindingsView> = { [task().task_id]: VERDICT };
    backend(views);
    const { page } = await render();
    await click(button(page, PROCEED));
    views[task().task_id] = { ...VERDICT, reviewer: RUNNING };
    await storeChanged(2);
    expect(groups(page)).toEqual([]);
    views[task().task_id] = VERDICT;
    await storeChanged(3);
    expect(groups(page)).toEqual([]);
    expect(button(page, PROCEED)!.disabled).toBe(false);
  });

  it.each([
    ['worktree_changed_after_checks', 'review.error.worktreeChangedPr'],
    ['worktree_not_ready', 'review.error.worktreeNotReady'],
    ['commit_already_pushed', 'tasks.error.commit_already_pushed'],
    ['no_mergeable_verdict', 'tasks.error.no_mergeable_verdict'],
    ['reviewer_running', 'tasks.error.reviewer_running'],
  ] as const)('a refusal leaves the other ways out: %s', async (code, key) => {
    only(VERDICT, { review_proceed_to_pr: () => Promise.reject({ code, message: 'x' }) });
    const { page } = await render();
    await type(page, 'please fix');
    await click(button(page, PROCEED));
    await click(button(page, GO));
    expect(alertText(page)).toBe(en[key]);
    expect(page.textContent).not.toContain(en['review.proceeded']);
    for (const b of reviewButtons(page)) expect(b.disabled, b.textContent!).toBe(false);
  });
});

describe('FindingsPanel sign-in', () => {
  it.each([
    ['en-US', 'The reviewer could not start: its agent needs you to sign in first.', 'Agent: Claude Code', 'Sign in with this agent’s own CLI in a terminal, then run the review again.'],
    ['zh-TW', '無法啟動 reviewer：它的 agent 需要你先登入。', 'Agent：Claude Code', '請在終端機用這個 agent 自己的 CLI 登入，再重新審查。'],
  ] as const)('names the agent to sign in to (%s)', async (locale, reason, agent, next) => {
    only({ ...EMPTY, failure: { code: 'auth_required', detail: 'Authentication required', agent: 'Claude Code' } });
    const { page } = await render(task(), locale);
    const failure = page.querySelector('.review-failure')!;
    expect([...failure.querySelectorAll('p')].map(p => p.textContent)).toEqual([reason, agent, 'Authentication required', next]);
    expect(button(page, catalogs[locale]['review.rerun'])!.disabled).toBe(false);
  });

  it('names no agent for any other failure', async () => {
    only({ ...EMPTY, failure: { code: 'launch_failed', detail: null } });
    const { page } = await render();
    expect(page.textContent).not.toContain('Agent: ');
  });
});

describe('FindingsPanel reviewer state', () => {
  it('reviewer_close_failed_says_pause_or_cancel', async () => {
    only({ ...EMPTY, reviewer: { close_failed: true, denial_limit: false, closing: false } });
    const { page } = await render();
    expect(page.textContent).toContain('Pause or cancel the task to close it');
    expect(reviewButtons(page).map(b => b.disabled)).toEqual([true, true, true]);
    expect(page.textContent).not.toContain(catalogs['en-US']['review.denialLimit']);
  });

  it('reviewer_denial_limit_shows_auto_close_note', async () => {
    only({ ...EMPTY, reviewer: { close_failed: false, denial_limit: true, closing: false } });
    const { page } = await render();
    expect(page.textContent).toContain(catalogs['en-US']['review.denialLimit']);
    expect(page.textContent).toContain('closes it shortly');
    expect(page.textContent).not.toContain(catalogs['en-US']['review.running']);
    expect(page.textContent).not.toContain('30 minutes');
    expect(reviewButtons(page).map(b => b.disabled)).toEqual([true, true, true]);
    expect(page.textContent).not.toContain('Pause or cancel the task to close it');
  });

  it('with no reviewer shows neither text and enables the buttons once a note is typed', async () => {
    only(EMPTY);
    const { page } = await render();
    expect(page.textContent).not.toContain('Pause or cancel the task to close it');
    expect(page.textContent).not.toContain(catalogs['en-US']['review.denialLimit']);
    await type(page, 'fix it');
    expect(reviewButtons(page).map(b => b.disabled)).toEqual([false, false, false]);
  });

  it('says a round lasts at most 30 minutes including permission waits, and polls until the reviewer ends', async () => {
    vi.useFakeTimers();
    const views = { [task().task_id]: { ...EMPTY, reviewer: RUNNING } as FindingsView };
    backend(views);
    const { page } = await render();
    expect(page.textContent).toContain('The reviewer is running');
    expect(page.textContent).toContain('30 minutes');
    expect(page.textContent).toContain('permission');
    views[task().task_id] = { ...EMPTY, verdict: MERGEABLE };
    await advance(REVIEW_POLL_MS);
    expect(page.textContent).not.toContain('The reviewer is running');
    expect(page.textContent).toContain('no blocking findings');
    const after = calls('review_findings').length;
    await advance(REVIEW_POLL_MS * 3);
    expect(calls('review_findings')).toHaveLength(after);
  });

  it('reads again on a store change and on a task state change although reviewer and failure were null', async () => {
    const views: Record<string, FindingsView> = { [task().task_id]: EMPTY };
    backend(views);
    const { page, rerender } = await render();
    views[task().task_id] = { ...EMPTY, failure: { code: 'launch_failed', detail: null } };
    await storeChanged(7);
    expect(page.textContent).toContain(catalogs['en-US']['review.failure.launch_failed']);
    views[task().task_id] = { ...EMPTY, verdict: { ...BLOCKING, current: false } };
    await rerender(task('running'));
    expect(page.textContent).toContain('Panic on empty input');
  });

  it('reads again after the fallback time without any event', async () => {
    vi.useFakeTimers();
    const views: Record<string, FindingsView> = { [task().task_id]: EMPTY };
    backend(views);
    const { page } = await render();
    views[task().task_id] = { ...EMPTY, failure: { code: 'prepare_failed', detail: null } };
    await advance(10_000);
    expect(page.textContent).toContain(catalogs['en-US']['review.failure.prepare_failed']);
  });

  it('stops polling on unmount', async () => {
    vi.useFakeTimers();
    only({ ...EMPTY, reviewer: RUNNING });
    await render();
    await advance(REVIEW_POLL_MS);
    act(() => root?.unmount());
    root = undefined;
    const after = calls('review_findings').length;
    await advance(30_000);
    expect(calls('review_findings')).toHaveLength(after);
  });

  it('drops a late answer of the previous task and stops polling it', async () => {
    vi.useFakeTimers();
    let late: ((v: FindingsView) => void) | undefined;
    tauri.invoke.mockImplementation((_c: string, args: { taskId: string }) => args.taskId === 'task_old'
      ? new Promise<FindingsView>(resolve => { late = resolve; })
      : Promise.resolve(EMPTY));
    const { page, rerender } = await render(task('review', { task_id: 'task_old' }));
    await rerender(task('review', { task_id: 'task_new' }));
    await act(async () => { late!({ ...EMPTY, reviewer: RUNNING, verdict: BLOCKING }); });
    expect(page.textContent).not.toContain('Panic on empty input');
    expect(page.textContent).toContain('No review yet');
    await advance(REVIEW_POLL_MS * 3);
    expect(calls('review_findings').filter(c => (c[1] as { taskId: string }).taskId === 'task_old')).toHaveLength(1);
  });

  it('shows a failed read with a retry, with the buttons disabled until it works', async () => {
    let fail = true;
    tauri.invoke.mockImplementation(async () => { if (fail) throw { code: 'internal', message: 'boom' }; return EMPTY; });
    const { page } = await render();
    expect(alertText(page)).toContain('boom');
    expect(reviewButtons(page).map(b => b.disabled)).toEqual([true, true, true]);
    fail = false;
    await click(button(page, 'Read again'));
    expect(page.textContent).toContain('No review yet');
    expect(page.querySelector('[role="alert"]')).toBeNull();
  });

  it('outside review shows the findings without any command', async () => {
    only({ ...EMPTY, verdict: { ...BLOCKING, current: false } });
    const { page } = await render(task('running'));
    expect(page.textContent).toContain('Panic on empty input');
    expect(page.querySelector('button, textarea')).toBeNull();
  });
});

describe('FindingsPanel commands', () => {
  it('sends the note from a labelled textarea once, with the buttons disabled meanwhile, then clears it', async () => {
    let done: (() => void) | undefined;
    only(EMPTY, { review_send_back: () => new Promise<void>(resolve => { done = resolve; }) });
    const { page, onChanged } = await render();
    expect(note(page).labels?.[0]?.textContent).toBe('Note to the implementation agent');
    expect(button(page, 'Send back')!.disabled).toBe(true);
    await type(page, '   ');
    expect(button(page, 'Send back')!.disabled).toBe(true);
    await type(page, 'please fix');
    expect(button(page, 'Send back')!.type).toBe('submit');
    await click(button(page, 'Send back'));
    await act(async () => { note(page).form!.requestSubmit(); });
    expect(calls('review_send_back')).toEqual([['review_send_back', { taskId: task().task_id, note: 'please fix' }]]);
    expect(reviewButtons(page).map(b => b.disabled)).toEqual([true, true, true]);
    await act(async () => { done!(); });
    expect(note(page).value).toBe('');
    expect(onChanged).toHaveBeenCalledTimes(1);
  });

  it('keeps the note when sending fails', async () => {
    only(EMPTY, { review_send_back: () => Promise.reject({ code: 'session_failed', message: 'x' }) });
    const { page } = await render();
    await type(page, 'please fix');
    await click(button(page, 'Send back'));
    expect(note(page).value).toBe('please fix');
    expect(alertText(page)).toContain(catalogs['en-US']['tasks.error.session_failed']);
    expect(alertText(page)).toContain(catalogs['en-US']['review.error.nextStep']);
    expect(button(page, 'Send back')!.disabled).toBe(false);
  });

  it('refuses a note over 20,000 characters and says why', async () => {
    only(EMPTY);
    const { page } = await render();
    await type(page, 'x'.repeat(20_001));
    expect(button(page, 'Send back')!.disabled).toBe(true);
    expect(page.textContent).toContain(catalogs['en-US']['tasks.error.bad_objective']);
  });

  it('reruns once and keeps the buttons disabled until the panel is read again', async () => {
    let answer: ((v: FindingsView) => void) | undefined;
    let held = false;
    tauri.invoke.mockImplementation((command: string) => {
      if (command !== 'review_findings') { held = true; return Promise.resolve(); }
      return held ? new Promise<FindingsView>(resolve => { answer = resolve; }) : Promise.resolve(EMPTY);
    });
    const { page } = await render();
    await click(button(page, 'Rerun review'));
    expect(calls('review_rerun')).toEqual([['review_rerun', { taskId: task().task_id }]]);
    expect(button(page, 'Rerun review')!.disabled).toBe(true);
    await act(async () => { answer!(EMPTY); });
    expect(button(page, 'Rerun review')!.disabled).toBe(false);
  });

  it.each([...new Set([...REVIEW_ERROR_CODES, ...TASK_ERROR_CODES, 'starting', 'startup_failed'])])('has readable text and a next step for %s', async code => {
    only(EMPTY, { review_rerun: () => Promise.reject({ code, message: 'raw-backend-text' }) });
    const { page } = await render();
    await click(button(page, 'Rerun review'));
    const en = catalogs['en-US'];
    const own: Record<string, string> = {
      worktree_changed_after_checks: en['review.error.worktreeChanged'],
      worktree_not_ready: en['review.error.worktreeNotReady'],
    };
    const key = `tasks.error.${code}` as keyof typeof en;
    const quotes = own[code] === undefined && en[key].includes('{message}');
    expect(alertText(page)).toContain(own[code] ?? t('en-US', key, { message: 'raw-backend-text' }));
    expect(alertText(page).includes('raw-backend-text')).toBe(quotes);
    if (!own[code] && !['reviewer_running', 'no_mergeable_verdict', 'commit_already_pushed', 'bad_objective'].includes(code)) expect(alertText(page)).toContain(en['review.error.nextStep']);
  });

  it('says pause or cancel when reviewer_running carries close_failed, and reads the panel again', async () => {
    only(EMPTY, { review_rerun: () => Promise.reject({ code: 'reviewer_running', message: 'x', close_failed: true }) });
    const { page } = await render();
    const before = calls('review_findings').length;
    await click(button(page, 'Rerun review'));
    expect(alertText(page)).toBe(catalogs['en-US']['review.reviewerStuck']);
    expect(calls('review_findings').length).toBeGreaterThan(before);
  });

  it('lists the unverified items again with the current ids after unverified_items', async () => {
    const items = [
      { item_id: 'a', description: 'first', status: 'pending' },
      { item_id: 'b', description: 'second', status: 'passed' },
    ];
    const withList = task('review', { acceptance: { items } as unknown as TaskView['acceptance'] });
    let refuse = true;
    only(EMPTY, {
      review_accept_without_pr: () => {
        if (!refuse) return undefined;
        refuse = false;
        return Promise.reject({ code: 'unverified_items', message: 'x', ids: ['a', 'b'] });
      },
    });
    const { page, onChanged } = await render(withList);
    await click(button(page, 'Complete without PR'));
    expect(page.querySelectorAll('input[type="checkbox"]')).toHaveLength(1);
    await click(page.querySelector('input'));
    await click(button(page, 'Complete task'));
    expect(alertText(page)).toBe(catalogs['en-US']['tasks.error.unverified_items']);
    const boxes = [...page.querySelectorAll<HTMLInputElement>('input[type="checkbox"]')];
    expect(boxes.map(b => b.checked)).toEqual([false, false]);
    expect(button(page, 'Complete task')!.disabled).toBe(true);
    for (const box of boxes) await click(box);
    await click(button(page, 'Complete task'));
    expect(calls('review_accept_without_pr').map(c => c[1])).toEqual([
      { taskId: task().task_id, acknowledgedIds: ['a'] },
      { taskId: task().task_id, acknowledgedIds: ['a', 'b'] },
    ]);
    expect(onChanged).toHaveBeenCalled();
    expect(page.querySelector('input[type="checkbox"]')).toBeNull();
  });
});

describe('FindingsPanel wording by task state', () => {
  const OLD = { ...BLOCKING, current: false };
  const earlier = (locale: Locale) => catalogs[locale]['review.stale'];

  it.each([
    ['running', null],
    ['failed', null],
    ['completed', null],
    ['review', { close_failed: true, denial_limit: false, closing: false }],
    ['review', { close_failed: false, denial_limit: false, closing: false }],
  ] as const)('does not call the latest verdict an earlier round: %s %o', async (state, reviewer) => {
    for (const locale of ['en-US', 'zh-TW'] as const) {
      only({ ...EMPTY, verdict: OLD, reviewer });
      const { page } = await render(task(state), locale);
      expect(page.textContent).toContain('Panic on empty input');
      expect(page.textContent).not.toMatch(/earlier round|較早一輪/i);
      expect(page.textContent!.includes(catalogs[locale]['review.leftReview'])).toBe(state !== 'review');
      act(() => root?.unmount());
      container!.remove();
    }
  });

  it('still marks an earlier round in review after a later round failed to launch', async () => {
    only({ ...EMPTY, verdict: OLD, failure: { code: 'launch_failed', detail: null } });
    const { page } = await render();
    expect(page.textContent).toContain(earlier('en-US'));
    expect(page.textContent).not.toContain(catalogs['en-US']['review.leftReview']);
  });

  it('asks to run the review again only while the task is in review', async () => {
    only({ ...EMPTY, verdict: { ...MERGEABLE, verdict: 'unparseable', error: 'bad_json', suggestions: [] } });
    const { page, rerender } = await render();
    expect(page.textContent).toContain(catalogs['en-US']['review.verdictError.nextStep']);
    await rerender(task('running'));
    expect(page.textContent).toContain(catalogs['en-US']['review.verdictError.bad_json']);
    expect(page.textContent).not.toMatch(/run the review again/i);
  });

  it.each(REVIEW_FAILURE_CODES.flatMap(code => (['en-US', 'zh-TW'] as const).map(locale => [code, locale] as const)))(
    'a failure next to an unreadable verdict gives one next step, its own: %s (%s)', async (code, locale) => {
      const text = catalogs[locale];
      const steps = new Set<string>([...REVIEW_FAILURE_CODES.map(c => text[`review.failure.${c}.nextStep`]), text['review.verdictError.nextStep']]);
      const verdict: VerdictView = { ...MERGEABLE, verdict: 'unparseable', error: 'turn_not_ended', suggestions: [] };
      only({ ...EMPTY, verdict, failure: { code, detail: null } });
      const { page } = await render(task(), locale);
      const shown = [...page.querySelectorAll('p')].map(p => p.textContent!).filter(t => steps.has(t));
      expect(shown).toEqual([text[`review.failure.${code}.nextStep`]]);
      expect(page.textContent).toContain(text['review.verdictError.turn_not_ended']);
    });

  it('a timeout offers the send back too, as an unreadable verdict does', () => {
    for (const text of Object.values(catalogs)) {
      expect(text['review.failure.turn_timeout.nextStep']).toBe(text['review.verdictError.nextStep']);
    }
  });

  it('says from here on nothing about a PR step outside review or for a verdict that is not current', async () => {
    only({ ...EMPTY, verdict: MERGEABLE });
    const { page, rerender } = await render();
    expect(page.textContent).toContain(catalogs['en-US']['review.mergeableNext']);
    await rerender(task('running'));
    expect(page.textContent).not.toContain(catalogs['en-US']['review.mergeableNext']);
  });

  it('names the accept button the same way in every zh-TW text', () => {
    for (const [key, text] of Object.entries(catalogs['zh-TW'])) {
      if (key.startsWith('review.')) expect(text, key).not.toContain('不開 PR 直接完成');
    }
  });

  it('announces the verdict and the failure in the status region', async () => {
    const views: Record<string, FindingsView> = { [task().task_id]: { ...EMPTY, reviewer: RUNNING } };
    backend(views);
    const { page } = await render();
    const status = page.querySelector('[role="status"]')!;
    views[task().task_id] = { ...EMPTY, verdict: MERGEABLE };
    await storeChanged(2);
    expect(status.textContent).toContain(catalogs['en-US']['review.mergeable']);
    views[task().task_id] = { ...EMPTY, failure: { code: 'turn_timeout', detail: null } };
    await storeChanged(3);
    expect(status.textContent).toContain(catalogs['en-US']['review.failure.turn_timeout']);
  });
});

describe('FindingsPanel state across changes', () => {
  const refused = () => Promise.reject({ code: 'worktree_changed_after_checks', message: 'x' });

  it('drops a command error when the task state changes', async () => {
    only(EMPTY, { review_rerun: refused });
    const { page, rerender } = await render();
    await click(button(page, 'Rerun review'));
    expect(alertText(page)).not.toBe('');
    await rerender(task('interrupted'));
    expect(page.querySelector('[role="alert"]')).toBeNull();
  });

  it('drops a reviewer_running error when that reviewer ends', async () => {
    const views: Record<string, FindingsView> = { [task().task_id]: EMPTY };
    backend(views, {
      review_rerun: () => {
        views[task().task_id] = { ...EMPTY, reviewer: RUNNING };
        return Promise.reject({ code: 'reviewer_running', message: 'x' });
      },
    });
    const { page } = await render();
    await click(button(page, 'Rerun review'));
    expect(alertText(page)).toContain(catalogs['en-US']['tasks.error.reviewer_running']);
    views[task().task_id] = EMPTY;
    await storeChanged(2);
    expect(page.querySelector('[role="alert"]')).toBeNull();
  });

  it.each([
    ['Send back', 'review_send_back'],
    ['Complete task', 'review_accept_without_pr'],
  ])('keeps the commands off after %s until the task is read again', async (label, command) => {
    const views: Record<string, FindingsView> = { [task().task_id]: { ...EMPTY, verdict: MERGEABLE } };
    backend(views, { [command]: () => { views[task().task_id] = { ...EMPTY, verdict: { ...MERGEABLE, current: false } }; } });
    const { page, rerender } = await render();
    if (command === 'review_send_back') await type(page, 'please fix');
    else await click(button(page, 'Complete without PR'));
    await click(button(page, label));
    expect(calls(command)).toHaveLength(1);
    expect(button(page, 'Rerun review')!.disabled).toBe(true);
    expect(button(page, 'Complete without PR')!.disabled).toBe(true);
    expect(page.textContent).not.toContain('earlier round');
    await rerender(task('running'));
    await rerender(task('review'));
    expect(button(page, 'Rerun review')!.disabled).toBe(false);
  });

  it('carries no note or old data over to another task', async () => {
    let answer = false;
    tauri.invoke.mockImplementation((_c: string, args: { taskId: string }) => args.taskId === 'task_a' || answer
      ? Promise.resolve({ ...EMPTY, verdict: BLOCKING })
      : new Promise(() => undefined));
    const { page, rerender } = await render(task('review', { task_id: 'task_a' }));
    await type(page, 'for task a');
    await rerender(task('review', { task_id: 'task_b' }));
    expect(note(page).value).toBe('');
    expect(page.textContent).not.toContain('Panic on empty input');
    expect(reviewButtons(page).map(b => b.disabled)).toEqual([true, true, true]);
    answer = true;
  });

  it('reads once more after an event that arrived during a read', async () => {
    const answers: Array<(v: FindingsView) => void> = [];
    tauri.invoke.mockImplementation(() => new Promise<FindingsView>(resolve => { answers.push(resolve); }));
    const { page } = await render();
    await storeChanged(2);
    expect(answers).toHaveLength(1);
    await act(async () => { answers[0]!(EMPTY); });
    expect(answers).toHaveLength(2);
    await act(async () => { answers[1]!({ ...EMPTY, verdict: BLOCKING }); });
    expect(page.textContent).toContain('Panic on empty input');
  });

  it('does not re-enable the buttons with a read that started before the command', async () => {
    const answers: Array<(v: FindingsView) => void> = [];
    let hold = false;
    tauri.invoke.mockImplementation((command: string) => {
      if (command !== 'review_findings') return Promise.resolve();
      return hold ? new Promise<FindingsView>(resolve => { answers.push(resolve); }) : Promise.resolve(EMPTY);
    });
    const { page } = await render();
    hold = true;
    await storeChanged(2);
    await click(button(page, 'Rerun review'));
    await act(async () => { answers[0]!(EMPTY); });
    expect(button(page, 'Rerun review')!.disabled).toBe(true);
    await act(async () => { answers[1]!(EMPTY); });
    expect(button(page, 'Rerun review')!.disabled).toBe(false);
  });

  it('keeps the last read findings when a later read fails', async () => {
    let fail = false;
    tauri.invoke.mockImplementation(async () => { if (fail) throw { code: 'internal', message: 'boom' }; return { ...EMPTY, verdict: BLOCKING }; });
    const { page } = await render();
    fail = true;
    await storeChanged(2);
    expect(alertText(page)).toContain('boom');
    expect(page.textContent).toContain('Panic on empty input');
  });

  it('disables the open confirm when a reviewer appears', async () => {
    const views: Record<string, FindingsView> = { [task().task_id]: EMPTY };
    backend(views);
    const { page } = await render();
    await click(button(page, 'Complete without PR'));
    expect(button(page, 'Complete task')!.disabled).toBe(false);
    views[task().task_id] = { ...EMPTY, reviewer: RUNNING };
    await storeChanged(2);
    expect(button(page, 'Complete task')!.disabled).toBe(true);
  });

  it('keeps the note per task in `drafts` across a remount, and drops it once sent', async () => {
    only(EMPTY);
    const drafts: ReviewDrafts = new Map();
    const panel = (key: number) => act(async () => {
      root!.render(<LanguageProvider locale="en-US"><FindingsPanel key={key} task={task()} drafts={drafts} onChanged={() => undefined}/></LanguageProvider>);
    });
    const { page } = await render();
    await panel(1);
    await type(page, 'half written');
    await panel(2);
    expect(note(page).value).toBe('half written');
    await click(button(page, 'Send back'));
    await panel(3);
    expect(note(page).value).toBe('');
  });
});

describe('FindingsPanel P8-3b follow-up', () => {
  const T = task().task_id;
  const LOCALES = ['en-US', 'zh-TW'] as const;
  const STUCK = { close_failed: true, denial_limit: false, closing: false };

  it.each(LOCALES)('a failure with a reviewer that did not close gives the reason but no next step (%s)', async locale => {
    const text = catalogs[locale];
    for (const code of REVIEW_FAILURE_CODES) {
      const views = { [T]: { ...EMPTY, failure: { code, detail: null }, reviewer: STUCK } as FindingsView };
      backend(views);
      const { page } = await render(task(), locale);
      expect(page.textContent).toContain(text['review.reviewerStuck']);
      expect(page.textContent).toContain(text[`review.failure.${code}`]);
      expect(page.textContent).not.toContain(text[`review.failure.${code}.nextStep`]);
      expect(page.textContent).not.toMatch(/was stopped|已被停止|而被停止/);
      views[T] = { ...views[T]!, reviewer: null };
      await storeChanged(2);
      expect(page.textContent).toContain(text[`review.failure.${code}.nextStep`]);
      act(() => root?.unmount());
      container!.remove();
    }
  });

  it.each(REVIEW_VERDICT_ERRORS)('an unreadable result with a reviewer that did not close asks for nothing: %s', async error => {
    only({ ...EMPTY, verdict: { ...MERGEABLE, verdict: 'unparseable', error, suggestions: [], current: false }, reviewer: STUCK });
    const { page } = await render();
    expect(page.textContent).toContain(catalogs['en-US'][`review.verdictError.${error}`]);
    expect(page.textContent).not.toContain('was stopped');
    expect(page.textContent).not.toContain(catalogs['en-US']['review.verdictError.nextStep']);
  });

  it('says nothing about the PR step for a mergeable verdict that is not current', async () => {
    only({ ...EMPTY, verdict: { ...MERGEABLE, current: false } });
    const { page } = await render();
    expect(page.textContent).toContain(catalogs['en-US']['review.mergeable']);
    expect(page.textContent).not.toContain(catalogs['en-US']['review.mergeableNext']);
  });

  it.each(LOCALES)('says the shown result is the last recorded one while a new review runs (%s)', async locale => {
    const text = catalogs[locale]['review.lastWhileRunning'];
    const old = { ...MERGEABLE, current: false };
    const views: Record<string, FindingsView> = { [T]: { ...EMPTY, verdict: old, reviewer: RUNNING } };
    backend(views);
    const { page, rerender } = await render(task(), locale);
    expect(page.textContent).toContain(text);
    for (const other of [
      { ...EMPTY, verdict: old, reviewer: STUCK },
      { ...EMPTY, verdict: old },
      { ...EMPTY, reviewer: RUNNING },
    ]) {
      views[T] = other;
      await storeChanged(2);
      expect(page.textContent).not.toContain(text);
    }
    views[T] = { ...EMPTY, verdict: old, reviewer: RUNNING };
    await rerender(task('running'));
    expect(page.textContent).not.toContain(text);
  });

  it.each(LOCALES)('a round that is over is never called running, nor its result an earlier one (%s)', async locale => {
    const text = catalogs[locale];
    const own: VerdictView = { ...MERGEABLE, verdict: 'unparseable', error: 'turn_not_ended', suggestions: [], current: false };
    const closing = (denial_limit: boolean) => ({ close_failed: false, denial_limit, closing: true });
    const cases: FindingsView[] = [
      { verdict: { ...MERGEABLE, current: false }, reviewer: closing(false), failure: null },
      { verdict: { ...own, error: 'denial_limit' }, reviewer: closing(true), failure: null },
      ...REVIEW_FAILURE_CODES.flatMap(code => [false, true].flatMap(denial => [own, null].map(verdict => (
        { verdict, reviewer: closing(denial), failure: { code, detail: null } })))),
    ];
    const views: Record<string, FindingsView> = {};
    backend(views);
    const { page } = await render(task(), locale);
    await type(page, 'please fix');
    for (const [n, view] of cases.entries()) {
      views[T] = view;
      await storeChanged(n + 2);
      const status = page.querySelector('[role="status"]')!.textContent!;
      expect(status).toContain(text['review.closing']);
      for (const wrong of ['review.running', 'review.runningLimit', 'review.denialLimit', 'review.lastWhileRunning', 'review.reviewerStuck'] as const) {
        expect(status, `${wrong} in ${JSON.stringify(view)}`).not.toContain(text[wrong]);
      }
      if (view.failure !== null) {
        expect(status).toContain(text[`review.failure.${view.failure.code}`]);
        expect(status).not.toContain(text[`review.failure.${view.failure.code}.nextStep`]);
      }
      expect(page.textContent).not.toContain(text['review.verdictError.nextStep']);
      expect([...page.querySelectorAll<HTMLButtonElement>('.composer-buttons button')].map(b => b.disabled)).toEqual([true, true, true]);
    }
    views[T] = { ...cases[0]!, reviewer: null };
    await storeChanged(99);
    expect(page.textContent).not.toContain(text['review.closing']);
  });

  it('does not offer the send back again right after it succeeded, while the task still shows as in review', async () => {
    let reads = 0;
    // The view is not read back yet: the panel still holds the current verdict.
    tauri.invoke.mockImplementation((command: string) => {
      if (command !== 'review_findings') return Promise.resolve();
      reads += 1;
      return reads === 1 ? Promise.resolve({ ...EMPTY, verdict: MERGEABLE }) : new Promise(() => undefined);
    });
    const { page } = await render();
    expect(page.textContent).toContain(catalogs['en-US']['review.mergeableNext']);
    await type(page, 'please fix');
    await click(button(page, 'Send back'));
    expect(page.textContent).toContain(catalogs['en-US']['review.sendBack.done']);
    expect(page.textContent).not.toContain(catalogs['en-US']['review.mergeableNext']);
  });

  it.each(LOCALES)('the hint says the note is required and names findings only when they are sent (%s)', async locale => {
    const text = catalogs[locale];
    const hints = ['review.sendBack.hint', 'review.sendBack.hintFindings', 'review.sendBack.hintOld'] as const;
    const views: Record<string, FindingsView> = {};
    backend(views);
    const cases: Array<[FindingsView, (typeof hints)[number]]> = [
      [EMPTY, 'review.sendBack.hint'],
      [{ ...EMPTY, verdict: { ...MERGEABLE, suggestions: [] } }, 'review.sendBack.hint'],
      [{ ...EMPTY, verdict: { ...MERGEABLE, verdict: 'unparseable', error: 'no_block', suggestions: [] } }, 'review.sendBack.hint'],
      [{ ...EMPTY, verdict: BLOCKING }, 'review.sendBack.hintFindings'],
      [{ ...EMPTY, verdict: MERGEABLE }, 'review.sendBack.hintFindings'],
      [{ ...EMPTY, verdict: { ...BLOCKING, current: false } }, 'review.sendBack.hintOld'],
    ];
    const { page } = await render(task(), locale);
    for (const [view, key] of cases) {
      views[T] = view;
      await storeChanged(2);
      const hint = page.querySelector(`[id="${note(page).getAttribute('aria-describedby')}"]`)!;
      expect(hint.textContent).toBe(text[key]);
    }
    for (const key of hints) expect(text[key]).toMatch(/A note is required|說明為必填/);
    expect(note(page).getAttribute('aria-required')).toBe('true');
  });

  /** `FindingsPanel` as `DesktopInspector` mounts it: gone while another tab is shown. */
  async function tabs(drafts: ReviewDrafts) {
    const { page } = await render(task('running'));
    let state: TaskState = 'review';
    const draw = (shown: boolean) => act(async () => {
      root!.render(<LanguageProvider locale="en-US">{shown && <FindingsPanel task={task(state)} drafts={drafts} onChanged={() => undefined}/>}</LanguageProvider>);
    });
    await draw(true);
    return { page, draw, setState: (next: TaskState) => { state = next; } };
  }

  it('a tab switch during and after the send neither offers the sent note again nor sends it twice', async () => {
    let done: (() => void) | undefined;
    only(EMPTY, { review_send_back: () => new Promise<void>(resolve => { done = resolve; }) });
    const { page, draw, setState } = await tabs(new Map());
    await type(page, 'please fix');
    await click(button(page, 'Send back'));
    await draw(false);
    await draw(true);
    expect(note(page).readOnly).toBe(true);
    expect(reviewButtons(page).map(b => b.disabled)).toEqual([true, true, true]);
    await act(async () => { note(page).form!.requestSubmit(); });
    await act(async () => { done!(); });
    for (let n = 0; n < 2; n += 1) {
      expect(note(page).value).toBe('');
      expect(page.querySelector('[role="status"]')!.textContent).toContain(catalogs['en-US']['review.sendBack.done']);
      await type(page, 'again');
      expect(reviewButtons(page).map(b => b.disabled)).toEqual([true, true, true]);
      await type(page, '');
      await draw(false);
      await draw(true);
    }
    expect(calls('review_send_back')).toHaveLength(1);
    // The next stay in review starts clean.
    setState('running');
    await draw(true);
    setState('review');
    await draw(false);
    await draw(true);
    await type(page, 'second round');
    expect(button(page, 'Send back')!.disabled).toBe(false);
  });

  it('a note sent while the panel was closed is not back in the next stay in review', async () => {
    let done: (() => void) | undefined;
    only(EMPTY, { review_send_back: () => new Promise<void>(resolve => { done = resolve; }) });
    const { page, draw, setState } = await tabs(new Map());
    await type(page, 'please fix');
    await click(button(page, 'Send back'));
    await draw(false);
    await act(async () => { done!(); });
    setState('running');
    await draw(true);
    setState('review');
    await draw(true);
    expect(note(page).value).toBe('');
    await draw(false);
    await draw(true);
    expect(note(page).value).toBe('');
  });

  it('a send that fails after a tab switch gives the note back with the reason', async () => {
    let fail: ((e: unknown) => void) | undefined;
    only(EMPTY, { review_send_back: () => new Promise<void>((_, reject) => { fail = reject; }) });
    const { page, draw } = await tabs(new Map());
    await type(page, 'please fix');
    await click(button(page, 'Send back'));
    await draw(false);
    await draw(true);
    await act(async () => { fail!({ code: 'session_failed', message: 'x' }); });
    expect(note(page).value).toBe('please fix');
    expect(alertText(page)).toContain(catalogs['en-US']['tasks.error.session_failed']);
    expect(button(page, 'Send back')!.disabled).toBe(false);
    await draw(false);
    await draw(true);
    expect(note(page).value).toBe('please fix');
    expect(button(page, 'Send back')!.disabled).toBe(false);
    expect(page.querySelector('[role="alert"]')).toBeNull();
  });

  it.each([
    ['Send back', 'review.sendBack.done', 'running', 'verifying'],
    ['Complete task', 'review.accepted', 'completed', 'review'],
  ] as const)('announces "%s" in the status region until the task moves on', async (label, key, next, later) => {
    only(EMPTY);
    const { page, rerender } = await render();
    const status = page.querySelector('[role="status"]')!;
    if (label === 'Send back') await type(page, 'please fix');
    else await click(button(page, 'Complete without PR'));
    expect(status.textContent).not.toContain(catalogs['en-US'][key]);
    await click(button(page, label));
    expect(status.textContent).toContain(catalogs['en-US'][key]);
    await rerender(task(next));
    expect(page.querySelector('[role="status"]')).toBe(status);
    expect(status.textContent).toContain(catalogs['en-US'][key]);
    await rerender(task(later));
    expect(status.textContent).not.toContain(catalogs['en-US'][key]);
  });

  it('announces nothing when the command is refused', async () => {
    only(EMPTY, { review_send_back: () => Promise.reject({ code: 'session_failed', message: 'x' }) });
    const { page } = await render();
    await type(page, 'please fix');
    await click(button(page, 'Send back'));
    expect(page.querySelector('[role="status"]')!.textContent).toBe('');
  });
});
