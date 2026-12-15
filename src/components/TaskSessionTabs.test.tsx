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
import type { TaskSessionView } from '../ipc/transcript';

(globalThis as typeof globalThis & { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const internals = window as unknown as Record<string, unknown>;
const SESSIONS = transcriptFixture.sessions as TaskSessionView[];
const SINGLE = transcriptFixture.single as TaskSessionView[];
const [OLD, REPAIR, REVIEW] = SESSIONS as [TaskSessionView, TaskSessionView, TaskSessionView];
const NEWEST = 'ses_01JDQ006000000000000000009';
let root: Root | undefined;
let container: HTMLDivElement | undefined;
/** What `task_sessions` answers per task id; a function result may be a pending promise. */
let sessionsOf: Record<string, TaskSessionView[] | (() => Promise<TaskSessionView[]>)>;

const flush = () => act(async () => { await new Promise(r => setTimeout(r, 0)); await new Promise(r => setTimeout(r, 0)); });
async function render(taskId: string, onSelect = vi.fn(), locale: Locale = 'en-US') {
  const ui = (id: string) => <LanguageProvider locale={locale}><TaskSessionTabs taskId={id} onSelect={onSelect}/></LanguageProvider>;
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
    expect(labels(page)).toEqual(['Implementation (replaced)', 'Repair 1', 'Reviewer']);
    expect(selectedTab(page)?.textContent).toBe('Repair 1');
    expect(lastSelected(onSelect)).toEqual(REPAIR);
  });

  it('labels the tabs in zh-TW', async () => {
    const { page } = await render('t1', vi.fn(), 'zh-TW');
    expect(labels(page)).toEqual(['實作（已被取代）', '修復 1', '審查者']);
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
    expect(labels(page)).toEqual(['Implementation (replaced)', 'Repair 1 (replaced)', 'Repair 2', 'Reviewer']);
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

  it('renders nothing for a task without sessions', async () => {
    sessionsOf.t1 = [];
    const { page, onSelect } = await render('t1');
    expect(page.innerHTML).toBe('');
    expect(lastSelected(onSelect)).toBeNull();
  });
});
