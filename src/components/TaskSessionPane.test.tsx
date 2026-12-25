import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const tauri = vi.hoisted(() => ({ invoke: vi.fn() }));
vi.mock('@tauri-apps/api/core', () => ({ invoke: tauri.invoke }));
const events = vi.hoisted(() => ({ storeChanged: undefined as undefined | ((event: { payload: unknown }) => void) }));
vi.mock('@tauri-apps/api/event', () => ({
  listen: async (_name: string, cb: (event: { payload: unknown }) => void) => { events.storeChanged = cb; return () => undefined; },
}));
vi.mock('./EnvironmentWarning', () => ({
  EnvironmentWarning: ({ adapterId }: { adapterId?: string }) => <div data-testid="env" data-adapter={adapterId}/>,
}));
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import taskFixture from '../../src-tauri/tests/fixtures/ipc/task_view.json';
import transcriptFixture from '../../src-tauri/tests/fixtures/ipc/transcript_page.json';
import configFixture from '../../src-tauri/tests/fixtures/ipc/session_config_view.json';
import { TaskSessionPane } from './TaskSessionPane';
import { LanguageProvider } from '../i18n/context';
import type { TaskView } from '../ipc/tasks';
import type { TaskSessionView } from '../ipc/transcript';

(globalThis as typeof globalThis & { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const internals = window as unknown as Record<string, unknown>;
const TASK = { ...(taskFixture.view as TaskView), state: 'running' } as TaskView;
const SESSIONS = transcriptFixture.sessions as TaskSessionView[];
const SINGLE = transcriptFixture.single as TaskSessionView[];
let root: Root | undefined;
let container: HTMLDivElement | undefined;
let sessions: TaskSessionView[];

const flush = () => act(async () => { await new Promise(r => setTimeout(r, 0)); await new Promise(r => setTimeout(r, 0)); });
async function render() {
  container = document.createElement('div');
  document.body.appendChild(container);
  root = createRoot(container);
  const transcript = vi.fn((s: TaskSessionView | null) => <div data-testid="transcript" data-session={s?.session_id ?? ''}/>);
  await act(async () => {
    root?.render(<LanguageProvider locale="en-US"><TaskSessionPane task={TASK} report={null} onChanged={() => undefined} transcript={transcript}/></LanguageProvider>);
  });
  await flush();
  return container;
}
const tabs = (page: HTMLElement) => [...page.querySelectorAll<HTMLButtonElement>('[role="tab"]')];
const stopButton = (page: HTMLElement) => [...page.querySelectorAll<HTMLButtonElement>('button')].find(b => b.textContent?.trim() === 'Stop');

beforeEach(() => {
  internals.__TAURI_INTERNALS__ = {};
  sessions = SINGLE;
  tauri.invoke.mockReset();
  tauri.invoke.mockImplementation(async (command: string) => {
    switch (command) {
      case 'task_sessions': return sessions;
      case 'session_config': return configFixture.view;
      case 'approvals_pending': return [];
      case 'task_prompt': return undefined;
      case 'task_stop_turn': return undefined;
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

describe('TaskSessionPane', () => {
  it('lays out tabs, transcript slot, approval dock and composer from top to bottom, then the environment warning', async () => {
    const page = await render();
    const order = ['.session-tabs', '[data-testid="transcript"]', '.approval-dock', 'form.composer', '[data-testid="env"]'].map(s => page.querySelector(s));
    order.forEach(el => expect(el).not.toBeNull());
    for (let i = 1; i < order.length; i += 1) {
      expect(order[i - 1]!.compareDocumentPosition(order[i]!) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
    }
  });

  it('shows the composer for the only primary session, and the transcript slot and the warning follow it', async () => {
    const page = await render();
    expect(page.querySelector('form.composer')).not.toBeNull();
    expect(page.querySelector('[data-testid="transcript"]')!.getAttribute('data-session')).toBe(SINGLE[0]!.session_id);
    expect(page.querySelector('[data-testid="env"]')!.getAttribute('data-adapter')).toBe(SINGLE[0]!.adapter_id);
  });

  it('shows Stop with the composer of a live session whose turn is running', async () => {
    sessions = [{ ...SINGLE[0]!, state: 'active' }];
    const page = await render();
    expect(stopButton(page)).toBeDefined();
  });

  it('offers Stop for a sent prompt that waits for its turn, although no store event announces it', async () => {
    const page = await render();
    expect(stopButton(page)).toBeUndefined();
    const input = page.querySelector<HTMLTextAreaElement>('form.composer textarea')!;
    await act(async () => {
      Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!.call(input, 'hello');
      input.dispatchEvent(new Event('input', { bubbles: true }));
    });
    sessions = [{ ...SINGLE[0]!, state: 'idle', prompt_waiting: true }];
    await act(async () => { page.querySelector<HTMLButtonElement>('form.composer button[type="submit"]')!.click(); });
    await flush();
    expect(tauri.invoke.mock.calls.filter(c => c[0] === 'task_prompt')).toHaveLength(1);
    expect(stopButton(page)).toBeDefined();

    sessions = [{ ...SINGLE[0]!, state: 'idle' }];
    await act(async () => { stopButton(page)!.click(); });
    await flush();
    expect(tauri.invoke.mock.calls.filter(c => c[0] === 'task_stop_turn')).toHaveLength(1);
    expect(stopButton(page)).toBeUndefined();
  });

  it('hides the composer and Stop for a session that is not live, but keeps the approval dock', async () => {
    sessions = SESSIONS.map(s => ({ ...s, state: s.live ? 'active' as const : s.state }));
    const page = await render();
    expect(page.querySelector<HTMLFormElement>('form.composer')!.hidden).toBe(false);
    expect(stopButton(page)).toBeDefined();
    await act(async () => { tabs(page)[0]!.click(); });
    await flush();
    expect(page.querySelector('[data-testid="transcript"]')!.getAttribute('data-session')).toBe(SESSIONS[0]!.session_id);
    expect(page.querySelector<HTMLFormElement>('form.composer')!.hidden).toBe(true);
    expect(page.querySelector('.approval-dock')).not.toBeNull();
  });

  it('shows no composer while the task has no session yet, and says why', async () => {
    sessions = [];
    const page = await render();
    expect(page.querySelector('form.composer')).toBeNull();
    expect(page.querySelector('[role="status"]')?.textContent).toBe('Messages can be sent once the agent has started.');
    expect(page.querySelector('.approval-dock')).not.toBeNull();
  });
  it('a failed send survives a tab change: the draft and the error are still there when the user comes back', async () => {
    sessions = SESSIONS;
    let fail!: (reason: unknown) => void;
    const base = tauri.invoke.getMockImplementation()!;
    tauri.invoke.mockImplementation(async (command: string, args?: unknown) => {
      if (command === 'task_prompt') return new Promise((_, reject) => { fail = reject; });
      return base(command, args);
    });
    const page = await render();
    const area = page.querySelector<HTMLTextAreaElement>('textarea')!;
    await act(async () => {
      Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!.call(area, 'keep me');
      area.dispatchEvent(new Event('input', { bubbles: true }));
    });
    await act(async () => { page.querySelector<HTMLButtonElement>('button[type="submit"]')!.click(); });
    await act(async () => { tabs(page)[0]!.click(); });
    await flush();
    expect(page.querySelector<HTMLFormElement>('form.composer')!.hidden).toBe(true);
    await act(async () => { fail({ code: 'transition_refused', message: 'raw' }); });
    await act(async () => { tabs(page)[1]!.click(); });
    await flush();
    const form = page.querySelector<HTMLFormElement>('form.composer')!;
    expect(form.hidden).toBe(false);
    expect(form.querySelector('textarea')!.value).toBe('keep me');
    expect(form.querySelector('[role="alert"]')?.textContent).toBe('The task cannot do that in its current state; the state may have just changed. Check the task\'s current state.');
  });

  it('a new live session starts without the Pause timer of the one it replaced', async () => {
    sessions = [{ ...SINGLE[0]!, state: 'active' }];
    const page = await render();
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] });
    await act(async () => { stopButton(page)!.click(); });
    expect(tauri.invoke).toHaveBeenCalledWith('task_stop_turn', { taskId: TASK.task_id });
    await act(async () => { await vi.advanceTimersByTimeAsync(4_000); });
    sessions = [
      { ...SINGLE[0]!, state: 'closed', live: false, outcome: 'superseded' },
      { ...SINGLE[0]!, session_id: 'ses_01JDQ006000000000000000009', role: 'repair', state: 'active', live: true, supersedes_session_id: SINGLE[0]!.session_id },
    ];
    await act(async () => { events.storeChanged?.({ payload: { head_seq: 9 } }); await vi.advanceTimersByTimeAsync(10); });
    expect(page.querySelectorAll('form.composer')).toHaveLength(1);
    await act(async () => { await vi.advanceTimersByTimeAsync(10_000); });
    expect(page.textContent).not.toContain('The agent has not stopped yet');
  });
});
