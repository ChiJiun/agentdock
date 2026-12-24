import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const tauri = vi.hoisted(() => ({ invoke: vi.fn() }));
vi.mock('@tauri-apps/api/core', () => ({ invoke: tauri.invoke }));
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { ChangesView } from './ChangesPanel';
import { CHECKS_POLL_MS, ChecksTab, useChecksPolling } from './ChecksPanel';
import { CHANGES_POLL_MS } from '../ipc/changes';
import { LanguageProvider } from '../i18n/context';
import type { Locale } from '../i18n/language';
import { catalogs } from '../i18n/messages';
import type { TaskState } from '../ipc/contract';

(globalThis as typeof globalThis & { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
const internals = window as unknown as Record<string, unknown>;
let root: Root | undefined;
let container: HTMLDivElement | undefined;

async function mount(node: React.ReactNode, locale: Locale = 'en-US') {
  container = document.createElement('div');
  document.body.appendChild(container);
  root = createRoot(container);
  await act(async () => { root?.render(<LanguageProvider locale={locale}>{node}</LanguageProvider>); });
  await act(async () => { await new Promise(r => setTimeout(r, 0)); });
  return container;
}

beforeEach(() => {
  internals.__TAURI_INTERNALS__ = {};
  tauri.invoke.mockReset();
  tauri.invoke.mockImplementation(async () => { throw { code: 'worktree_not_ready', message: 'x' }; });
});
afterEach(() => {
  act(() => root?.unmount());
  root = undefined;
  container?.remove();
  container = undefined;
  delete internals.__TAURI_INTERNALS__;
});

describe('workspace panel while the worktree is being prepared (U1)', () => {
  for (const state of ['preparing', 'queued'] as TaskState[]) {
    it(`Changes shows a neutral note, not the error style, while the task is ${state}`, async () => {
      const page = await mount(<ChangesView taskId="t1" taskState={state}/>);
      expect(page.querySelector('[data-preparing]')?.textContent).toBe(catalogs['en-US']['workspace.preparing']);
      expect(page.querySelector('.changes-error')).toBeNull();
      expect(page.textContent).not.toContain(catalogs['en-US']['changes.error.worktree_not_ready']);
    });
  }

  it('Changes keeps the error style once the task is no longer preparing', async () => {
    for (const state of ['running', 'failed', undefined] as Array<TaskState | undefined>) {
      const page = await mount(<ChangesView taskId="t1" taskState={state}/>);
      expect(page.querySelector('[data-preparing]')).toBeNull();
      expect(page.querySelector('.changes-error')?.textContent).toContain(catalogs['en-US']['changes.error.worktree_not_ready']);
      act(() => root?.unmount());
      container?.remove();
    }
  });

  it('Changes has the zh-TW text', async () => {
    const page = await mount(<ChangesView taskId="t1" taskState="preparing"/>, 'zh-TW');
    expect(page.querySelector('[data-preparing]')?.textContent).toBe('正在準備工作區…');
  });

  it('Checks shows the same neutral note while preparing, and the error style otherwise', async () => {
    const poll = { checks: [], hold: null, loaded: false, failure: { code: 'worktree_not_ready', message: 'x' } };
    const preparing = await mount(<ChecksTab taskId="t1" taskState="preparing" poll={poll}/>);
    expect(preparing.querySelector('[data-preparing]')?.textContent).toBe(catalogs['en-US']['workspace.preparing']);
    expect(preparing.querySelector('.checks-error')).toBeNull();
    act(() => root?.unmount());
    container?.remove();
    const running = await mount(<ChecksTab taskId="t1" taskState="running" poll={poll}/>);
    expect(running.querySelector('[data-preparing]')).toBeNull();
    expect(running.querySelector('.checks-error')?.textContent).toContain(catalogs['en-US']['checks.error.worktree_not_ready']);
  });

  it('Checks, already loaded, hides a not-ready failure while preparing and shows it once running', async () => {
    const poll = { checks: [], hold: null, loaded: true, failure: { code: 'worktree_not_ready', message: 'x' } };
    const preparing = await mount(<ChecksTab taskId="t1" taskState="preparing" poll={poll}/>);
    expect(preparing.querySelector('.checks-error')).toBeNull();
    act(() => root?.unmount());
    container?.remove();
    const running = await mount(<ChecksTab taskId="t1" taskState="running" poll={poll}/>);
    expect(running.querySelector('.checks-error')?.textContent).toContain(catalogs['en-US']['checks.error.worktree_not_ready']);
  });

  it('Changes says "preparing", not "reading Git status", before the first answer', async () => {
    tauri.invoke.mockImplementation(() => new Promise(() => undefined));
    for (const state of ['preparing', 'queued', 'running'] as TaskState[]) {
      const page = await mount(<ChangesView taskId="t1" taskState={state}/>);
      expect(tauri.invoke.mock.calls.some(c => c[0] === 'changes_summary')).toBe(true);
      const en = catalogs['en-US'];
      expect(page.querySelector('[data-preparing]')?.textContent).toBe(state === 'running' ? undefined : en['workspace.preparing']);
      expect(page.textContent?.includes(en['changes.loading'])).toBe(state === 'running');
      act(() => root?.unmount());
      container?.remove();
    }
    const page = await mount(<ChangesView taskId="t1" taskState="preparing"/>, 'zh-TW');
    expect(page.querySelector('[data-preparing]')?.textContent).toBe('正在準備工作區…');
  });

  it('Checks says "preparing", not "reading checks", before the first answer', async () => {
    const poll = { checks: [], hold: null, loaded: false };
    const en = catalogs['en-US'];
    const preparing = await mount(<ChecksTab taskId="t1" taskState="preparing" poll={poll}/>);
    expect(preparing.querySelector('[data-preparing]')?.textContent).toBe(en['workspace.preparing']);
    expect(preparing.textContent).not.toContain(en['checks.loading']);
    act(() => root?.unmount());
    container?.remove();
    const running = await mount(<ChecksTab taskId="t1" taskState="running" poll={poll}/>);
    expect(running.querySelector('[data-preparing]')).toBeNull();
    expect(running.textContent).toContain(en['checks.loading']);
  });

  it('Changes does not flash the error when preparing turns into running, and shows it if the next poll still fails', async () => {
    vi.useFakeTimers();
    try {
      const view = (state: TaskState) => <LanguageProvider locale="en-US"><ChangesView taskId="t1" taskState={state}/></LanguageProvider>;
      const page = document.createElement('div');
      container = page;
      document.body.appendChild(page);
      root = createRoot(page);
      await act(async () => { root?.render(view('preparing')); });
      await act(async () => { await vi.advanceTimersByTimeAsync(0); });
      expect(page.querySelector('[data-preparing]')).not.toBeNull();
      await act(async () => { root?.render(view('running')); });
      expect(page.querySelector('.changes-error')).toBeNull();
      expect(page.querySelector('[data-preparing]')).toBeNull();
      await act(async () => { await vi.advanceTimersByTimeAsync(CHANGES_POLL_MS + 10); });
      expect(page.querySelector('.changes-error')?.textContent).toContain(catalogs['en-US']['changes.error.worktree_not_ready']);
    } finally {
      vi.useRealTimers();
    }
  });

  it('Checks does not flash the error when preparing turns into running, and shows it if the next poll still fails', async () => {
    vi.useFakeTimers();
    try {
      const Harness = ({ state }: { state: TaskState }) => <ChecksTab taskId="t1" taskState={state} poll={useChecksPolling('t1', true, state)}/>;
      const view = (state: TaskState) => <LanguageProvider locale="en-US"><Harness state={state}/></LanguageProvider>;
      const page = document.createElement('div');
      container = page;
      document.body.appendChild(page);
      root = createRoot(page);
      await act(async () => { root?.render(view('preparing')); });
      await act(async () => { await vi.advanceTimersByTimeAsync(0); });
      expect(page.querySelector('[data-preparing]')).not.toBeNull();
      await act(async () => { root?.render(view('running')); });
      expect(page.querySelector('.checks-error')).toBeNull();
      expect(page.querySelector('[data-preparing]')).toBeNull();
      await act(async () => { await vi.advanceTimersByTimeAsync(CHECKS_POLL_MS + 10); });
      expect(page.querySelector('.checks-error')?.textContent).toContain(catalogs['en-US']['checks.error.worktree_not_ready']);
    } finally {
      vi.useRealTimers();
    }
  });

  it('Checks judges "preparing" at the start of the request: an answer that arrives after the task started running is still not an error', async () => {
    vi.useFakeTimers();
    try {
      const pending: Array<(error: unknown) => void> = [];
      tauri.invoke.mockImplementation((command: string) => {
        if (command === 'checks_list') return new Promise((_resolve, reject) => { pending.push(reject); });
        return Promise.reject({ code: 'internal', message: 'x' });
      });
      const Harness = ({ state }: { state: TaskState }) => <ChecksTab taskId="t1" taskState={state} poll={useChecksPolling('t1', true, state)}/>;
      const view = (state: TaskState) => <LanguageProvider locale="en-US"><Harness state={state}/></LanguageProvider>;
      const page = document.createElement('div');
      container = page;
      document.body.appendChild(page);
      root = createRoot(page);
      await act(async () => { root?.render(view('preparing')); });
      await act(async () => { await vi.advanceTimersByTimeAsync(0); });
      expect(pending).toHaveLength(1);
      await act(async () => { root?.render(view('running')); });
      await act(async () => { pending[0]!({ code: 'worktree_not_ready', message: 'x' }); await vi.advanceTimersByTimeAsync(0); });
      expect(page.querySelector('.checks-error')).toBeNull();
      await act(async () => { await vi.advanceTimersByTimeAsync(CHECKS_POLL_MS + 10); });
      expect(pending).toHaveLength(2);
      await act(async () => { pending[1]!({ code: 'worktree_not_ready', message: 'x' }); await vi.advanceTimersByTimeAsync(0); });
      expect(page.querySelector('.checks-error')?.textContent).toContain(catalogs['en-US']['checks.error.worktree_not_ready']);
    } finally {
      vi.useRealTimers();
    }
  });
});
