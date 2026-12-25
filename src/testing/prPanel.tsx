import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, vi, type Mock } from 'vitest';
import taskFixture from '../../src-tauri/tests/fixtures/ipc/task_view.json';
import { PrPhasePanel } from '../components/PrPhasePanel';
import { notePrTasks, showsPrPanel, type PrWorks } from '../components/prWorks';
import { LanguageProvider } from '../i18n/context';
import type { Locale } from '../i18n/language';
import type { PrCiStatusView } from '../ipc/ci';
import type { TaskState } from '../ipc/contract';
import type { TaskView } from '../ipc/tasks';
import { PR_VIEW } from './prStatus';

type Handler = (args: Record<string, unknown>) => unknown;
/** The test file's own `vi.hoisted` mocks: `vi.mock` works only from there. */
export interface TauriMock { invoke: Mock; listeners: Array<(e: { payload: unknown }) => void> }

export const ID = (taskFixture.view as TaskView).task_id;
export const refusal = (code: string, data?: Record<string, unknown>) => ({ code, message: 'raw backend text', ...(data && { data }) });
export function prTask(state: TaskState = 'pr', extra: Partial<TaskView> = {}): TaskView {
  const interruption = state === 'interrupted' ? { reason: 'user_paused' as const, phase: 'pr' as const } : null;
  return { ...(taskFixture.view as TaskView), title: 'Fix the parser', state, interruption, acceptance: null, ...extra };
}
export function deferred() {
  let resolve!: (v: unknown) => void;
  let reject!: (e: unknown) => void;
  const promise = new Promise((ok, no) => { resolve = ok; reject = no; });
  return { promise, resolve, reject };
}

/** `PrPhasePanel` mounted as `DesktopWorkspace` does it, on a mocked backend that `status` and `handlers` answer for. */
export function prPanelHarness(tauri: TauriMock) {
  (globalThis as typeof globalThis & { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
  const internals = window as unknown as Record<string, unknown>;
  let root: Root | undefined;
  let container: HTMLDivElement;
  const h = {
    status: PR_VIEW as PrCiStatusView | (() => unknown),
    handlers: {} as Record<string, Handler>,
    works: new Map() as PrWorks,
    calls: (command: string) => tauri.invoke.mock.calls.filter(c => c[0] === command).map(c => c[1] as Record<string, unknown>),
    async show(selected: TaskView, others: TaskView[] = [], locale: Locale = 'en-US') {
      notePrTasks(h.works, [selected, ...others]);
      await act(async () => {
        root?.render(<LanguageProvider locale={locale}>
          {showsPrPanel(h.works, selected) && <PrPhasePanel task={selected} works={h.works} onChanged={() => undefined}/>}
        </LanguageProvider>);
      });
    },
    panel: () => container.querySelector<HTMLElement>('.pr-phase-panel'),
    text: () => h.panel()?.textContent ?? '',
    alertText: () => h.panel()?.querySelector('[role="alert"]')?.textContent ?? '',
    buttons: () => [...container.querySelectorAll('button')].map(b => b.textContent),
    button: (name: string) => [...container.querySelectorAll('button')].find(b => b.textContent === name),
    steps: () => [...container.querySelectorAll('.pr-step-state')].map(s => s.textContent),
    /** The control that `<label>` text names. */
    field(label: string) {
      const found = [...container.querySelectorAll('label')].find(l => l.textContent?.trim().startsWith(label));
      return (found?.control ?? null) as HTMLInputElement | HTMLTextAreaElement | null;
    },
    async click(el: HTMLElement | undefined) {
      expect(el).toBeTruthy();
      await act(async () => { el!.click(); });
      await h.settle();
    },
    async type(label: string, value: string) {
      const el = h.field(label)!;
      const proto = el instanceof HTMLTextAreaElement ? HTMLTextAreaElement.prototype : HTMLInputElement.prototype;
      await act(async () => {
        Object.getOwnPropertyDescriptor(proto, 'value')!.set!.call(el, value);
        el.dispatchEvent(new Event('input', { bubbles: true }));
      });
    },
    storeChanged: () => act(async () => { tauri.listeners.forEach(l => l({ payload: { head_seq: 1 } })); }),
    /** Also lets `refocus`'s timeout run. */
    settle: () => act(async () => { await new Promise(r => setTimeout(r, 0)); }),
  };
  beforeEach(() => {
    internals.__TAURI_INTERNALS__ = {};
    tauri.invoke.mockReset();
    tauri.listeners.length = 0;
    h.status = PR_VIEW;
    h.handlers = {};
    h.works = new Map();
    tauri.invoke.mockImplementation(async (command: string, args: Record<string, unknown>) => {
      if (command === 'task_pr_status') return typeof h.status === 'function' ? h.status() : h.status;
      if (h.handlers[command] === undefined) throw new Error(`unexpected command ${command}`);
      return h.handlers[command](args);
    });
    container = document.createElement('div');
    document.body.appendChild(container);
    root = createRoot(container);
  });
  afterEach(() => {
    act(() => root?.unmount());
    root = undefined;
    container.remove();
    delete internals.__TAURI_INTERNALS__;
    vi.restoreAllMocks();
  });
  return h;
}
