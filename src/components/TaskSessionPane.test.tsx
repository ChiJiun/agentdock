import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const tauri = vi.hoisted(() => ({ invoke: vi.fn() }));
vi.mock('@tauri-apps/api/core', () => ({ invoke: tauri.invoke }));
vi.mock('@tauri-apps/api/event', () => ({ listen: async () => () => undefined }));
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
      default: throw { code: 'internal', message: `unexpected ${command}` };
    }
  });
});
afterEach(() => {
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

  it('hides the composer and Stop for a session that is not live, but keeps the approval dock', async () => {
    sessions = SESSIONS.map(s => ({ ...s, state: s.live ? 'active' as const : s.state }));
    const page = await render();
    expect(page.querySelector('form.composer')).not.toBeNull();
    expect(stopButton(page)).toBeDefined();
    await act(async () => { tabs(page)[0]!.click(); });
    await flush();
    expect(page.querySelector('[data-testid="transcript"]')!.getAttribute('data-session')).toBe(SESSIONS[0]!.session_id);
    expect(page.querySelector('form.composer')).toBeNull();
    expect(stopButton(page)).toBeUndefined();
    expect(page.querySelector('.approval-dock')).not.toBeNull();
  });

  it('shows no composer while the task has no session yet', async () => {
    sessions = [];
    const page = await render();
    expect(page.querySelector('form.composer')).toBeNull();
    expect(page.querySelector('.approval-dock')).not.toBeNull();
  });
});
