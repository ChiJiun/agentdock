import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const tauri = vi.hoisted(() => ({
  invoke: vi.fn(),
  storeChanged: undefined as undefined | ((event: { payload: unknown }) => void),
}));
vi.mock('@tauri-apps/api/core', () => ({ invoke: tauri.invoke }));
vi.mock('@tauri-apps/api/event', () => ({
  listen: async (_name: string, cb: (event: { payload: unknown }) => void) => {
    tauri.storeChanged = cb;
    return () => undefined;
  },
}));
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import transcriptFixture from '../../src-tauri/tests/fixtures/ipc/transcript_page.json';
import configFixture from '../../src-tauri/tests/fixtures/ipc/session_config_view.json';
import { LanguageProvider } from '../i18n/context';
import type { Locale } from '../i18n/language';
import { TaskSessionTabs } from './TaskSessionTabs';
import { catalogs } from '../i18n/messages';
import type { TaskSessionView } from '../ipc/transcript';

(globalThis as typeof globalThis & { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const internals = window as unknown as Record<string, unknown>;
const en = catalogs['en-US'];
const zh = catalogs['zh-TW'];
const SESSIONS = transcriptFixture.sessions as TaskSessionView[];
const SINGLE = transcriptFixture.single as TaskSessionView[];
const [OLD, REPAIR, REVIEW] = SESSIONS as [TaskSessionView, TaskSessionView, TaskSessionView];
const NEWEST = 'ses_01JDQ006000000000000000009';
let root: Root | undefined;
let container: HTMLDivElement | undefined;
/** What `task_sessions` answers per task id; a function result may be a pending promise. */
let sessionsOf: Record<string, TaskSessionView[] | (() => Promise<TaskSessionView[]>)>;

const flush = () => act(async () => { await new Promise(r => setTimeout(r, 0)); await new Promise(r => setTimeout(r, 0)); });
async function render(taskId: string, onSelect = vi.fn(), locale: Locale = 'en-US', open?: { sessionId: string }) {
  const ui = (id: string) => <LanguageProvider locale={locale}><TaskSessionTabs taskId={id} onSelect={onSelect} open={open}/></LanguageProvider>;
  container = document.createElement('div');
  document.body.appendChild(container);
  root = createRoot(container);
  await act(async () => { root?.render(ui(taskId)); });
  await flush();
  return { page: container, onSelect, rerender: async (id: string) => { await act(async () => { root?.render(ui(id)); }); await flush(); } };
}
const tabs = (page: HTMLElement) => [...page.querySelectorAll<HTMLButtonElement>('[role="tab"]')];
const labels = (page: HTMLElement) => tabs(page).map(t => t.textContent);
const selectedTab = (page: HTMLElement) => tabs(page).find(t => t.getAttribute('aria-selected') === 'true');
const lastSelected = (onSelect: ReturnType<typeof vi.fn>) => (onSelect.mock.calls.at(-1)![0] as TaskSessionView | null);
async function storeChangedWith(sessions: TaskSessionView[]) {
  sessionsOf.t1 = sessions;
  await act(async () => { tauri.storeChanged?.({ payload: { head_seq: 99 } }); });
  await flush();
}

beforeEach(() => {
  internals.__TAURI_INTERNALS__ = {};
  tauri.storeChanged = undefined;
  sessionsOf = { t1: SESSIONS, 't-single': SINGLE };
  tauri.invoke.mockReset();
  tauri.invoke.mockImplementation(async (command: string, args: { taskId?: string }) => {
    if (command === 'task_sessions') {
      const v = sessionsOf[args.taskId!];
      return typeof v === 'function' ? v() : v;
    }
    if (command === 'session_config') return configFixture.view;
    throw { code: 'internal', message: `unexpected ${command}` };
  });
});
afterEach(() => {
  act(() => root?.unmount());
  root = undefined;
  container?.remove();
  container = undefined;
  delete internals.__TAURI_INTERNALS__;
});

describe('TaskSessionTabs', () => {
  it('selects the only primary session and labels it Implementation', async () => {
    const { page, onSelect } = await render('t-single');
    expect(labels(page)).toEqual(['Implementation']);
    expect(selectedTab(page)?.textContent).toBe('Implementation');
    expect(lastSelected(onSelect)).toEqual(SINGLE[0]);
  });

  it('selects the live repair session by default and labels replaced, repair and reviewer sessions', async () => {
    const { page, onSelect } = await render('t1');
    expect(labels(page)).toEqual(['Implementation (replaced)', 'Repair 1 (live)', 'Reviewer']);
    expect(selectedTab(page)?.textContent).toBe('Repair 1 (live)');
    expect(lastSelected(onSelect)).toEqual(REPAIR);
  });

  it('labels the tabs in zh-TW', async () => {
    const { page } = await render('t1', vi.fn(), 'zh-TW');
    expect(labels(page)).toEqual(['實作（已被取代）', '修復 1（live）', '審查者']);
  });

  it('renders SessionConfigBadge for the selected session and re-reads it when the selection changes', async () => {
    const { page } = await render('t1');
    expect(page.querySelectorAll('[data-session-config]')).toHaveLength(1);
    expect(tauri.invoke).toHaveBeenCalledWith('session_config', { sessionId: REPAIR.session_id });
    await act(async () => { tabs(page)[2]!.click(); });
    await flush();
    expect(tauri.invoke).toHaveBeenCalledWith('session_config', { sessionId: REVIEW.session_id });
    expect(page.querySelectorAll('[data-session-config]')).toHaveLength(1);
  });

  it('picking the replaced session reports a non-live session and says it is read-only', async () => {
    const { page, onSelect } = await render('t1');
    expect(page.querySelector('[role="note"]')).toBeNull();
    await act(async () => { tabs(page)[0]!.click(); });
    expect(selectedTab(page)?.textContent).toBe('Implementation (replaced)');
    expect(lastSelected(onSelect)).toEqual(OLD);
    expect(page.querySelector('.session-tabs-note')?.textContent).toContain('read-only');
  });

  it('keeps a picked older session across a refetch', async () => {
    const { page, onSelect } = await render('t1');
    await act(async () => { tabs(page)[0]!.click(); });
    await storeChangedWith(SESSIONS);
    expect(lastSelected(onSelect)?.session_id).toBe(OLD.session_id);
    expect(selectedTab(page)?.textContent).toBe('Implementation (replaced)');
  });

  it('follows a new live session, also when the user had picked the previous live one', async () => {
    const relaunched: TaskSessionView[] = [
      OLD,
      { ...REPAIR, live: false, outcome: 'superseded' },
      { ...REPAIR, session_id: NEWEST, supersedes_session_id: REPAIR.session_id },
      REVIEW,
    ];
    const { page, onSelect } = await render('t1');
    await act(async () => { tabs(page)[1]!.click(); });
    expect(lastSelected(onSelect)?.session_id).toBe(REPAIR.session_id);
    await storeChangedWith(relaunched);
    expect(lastSelected(onSelect)?.session_id).toBe(NEWEST);
    expect(labels(page)).toEqual(['Implementation (replaced)', 'Repair 1 (replaced)', 'Repair 2 (live)', 'Reviewer']);
  });

  it('a session asked for before the list has it is opened once, and not over a tab the user pressed meanwhile', async () => {
    const asked = { sessionId: NEWEST };
    const later: TaskSessionView[] = [...SESSIONS, { ...REVIEW, session_id: NEWEST }];
    for (const pressed of [false, true]) {
      sessionsOf.t1 = SESSIONS;
      const { page, onSelect } = await render('t1', vi.fn(), 'en-US', asked);
      expect(lastSelected(onSelect)?.session_id).toBe(REPAIR.session_id);
      if (pressed) await act(async () => { tabs(page)[0]!.click(); });
      await storeChangedWith(later);
      expect(tabs(page)).toHaveLength(4);
      expect(lastSelected(onSelect)?.session_id, `pressed: ${pressed}`).toBe(pressed ? OLD.session_id : NEWEST);
      act(() => root?.unmount());
      page.remove();
    }
  });

  it('follows a new live session by default', async () => {
    const { onSelect } = await render('t1');
    await storeChangedWith([OLD, { ...REPAIR, live: false }, { ...REPAIR, session_id: NEWEST, supersedes_session_id: REPAIR.session_id }]);
    expect(lastSelected(onSelect)?.session_id).toBe(NEWEST);
  });

  it('does not apply the session list of a previous task', async () => {
    let release!: (list: TaskSessionView[]) => void;
    sessionsOf.slow = () => new Promise(resolve => { release = resolve; });
    const { page, onSelect, rerender } = await render('slow');
    await rerender('t-single');
    expect(labels(page)).toEqual(['Implementation']);
    await act(async () => { release(SESSIONS); });
    await flush();
    expect(labels(page)).toEqual(['Implementation']);
    expect(lastSelected(onSelect)).toEqual(SINGLE[0]);
  });

  it('drops an older response that arrives after a newer one', async () => {
    const releases: ((list: TaskSessionView[]) => void)[] = [];
    sessionsOf.t1 = () => new Promise(resolve => { releases.push(resolve); });
    const { page } = await render('t1');
    await act(async () => { tauri.storeChanged?.({ payload: { head_seq: 5 } }); });
    expect(releases.length).toBeGreaterThanOrEqual(2);
    await act(async () => { releases[releases.length - 1]!(SESSIONS); });
    await act(async () => { releases[0]!(SINGLE); });
    await flush();
    expect(tabs(page)).toHaveLength(3);
  });

  it('shows an error when the list cannot be read', async () => {
    sessionsOf.t1 = async () => { throw { code: 'store_error', message: 'x' }; };
    const { page } = await render('t1');
    expect(page.querySelector('[role="alert"]')?.textContent).toBe('The event store could not be read.');
  });

  it('says why there is no composer for a task without sessions (en and zh-TW), as a status line', async () => {
    sessionsOf.t1 = [];
    const { page, onSelect } = await render('t1');
    expect(page.querySelector('[role="status"]')?.textContent).toBe(en['taskSessions.empty']);
    expect(page.querySelector('[role="tablist"]')).toBeNull();
    expect(lastSelected(onSelect)).toBeNull();
    await act(async () => { root?.unmount(); });
    container?.remove();
    const zhPage = await render('t1', vi.fn(), 'zh-TW');
    expect(zhPage.page.querySelector('[role="status"]')?.textContent).toBe(zh['taskSessions.empty']);
  });

  it('marks the live tab with text, but only when there is more than one session', async () => {
    const { page } = await render('t1');
    expect(tabs(page).filter(t => t.textContent?.includes('(live)'))).toHaveLength(1);
    await act(async () => { root?.unmount(); });
    container?.remove();
    const single = await render('t-single');
    expect(labels(single.page)).toEqual(['Implementation']);
  });

  it('a read-only tab offers a button to the live session, which selects it', async () => {
    const { page, onSelect } = await render('t1');
    await act(async () => { tabs(page)[0]!.click(); });
    const go = [...page.querySelectorAll<HTMLButtonElement>('.session-tabs-note button')].find(b => b.textContent === en['taskSessions.goLive']);
    expect(go).toBeDefined();
    await act(async () => { go!.click(); });
    expect(lastSelected(onSelect)?.session_id).toBe(REPAIR.session_id);
    expect(page.querySelector('.session-tabs-note')).toBeNull();
  });

  it('every tab points at the tabpanel, which is labelled by the selected tab', async () => {
    const { page } = await render('t1');
    const panel = page.querySelector('[role="tabpanel"]')!;
    expect(panel.id).not.toBe('');
    for (const tab of tabs(page)) expect(tab.getAttribute('aria-controls')).toBe(panel.id);
    expect(panel.getAttribute('aria-labelledby')).toBe(selectedTab(page)!.id);
  });

  it('reports the live session through onLive whichever tab is shown', async () => {
    const onLive = vi.fn();
    container = document.createElement('div');
    document.body.appendChild(container);
    root = createRoot(container);
    await act(async () => { root?.render(<LanguageProvider locale="en-US"><TaskSessionTabs taskId="t1" onSelect={vi.fn()} onLive={onLive}/></LanguageProvider>); });
    await flush();
    await act(async () => { tabs(container!)[0]!.click(); });
    expect((onLive.mock.calls.at(-1)![0] as TaskSessionView).session_id).toBe(REPAIR.session_id);
  });

  it('re-reads session_config when the selection or its state changes, not on every store-changed', async () => {
    const { page } = await render('t1');
    const configCalls = () => tauri.invoke.mock.calls.filter(c => c[0] === 'session_config').length;
    expect(configCalls()).toBe(1);
    await storeChangedWith(SESSIONS);
    await storeChangedWith(SESSIONS);
    expect(configCalls()).toBe(1);
    await storeChangedWith(SESSIONS.map(s => s.live ? { ...s, state: 'active' as const } : s));
    expect(configCalls()).toBe(2);
    await act(async () => { tabs(page)[2]!.click(); });
    await flush();
    expect(configCalls()).toBe(3);
  });
});
