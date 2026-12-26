import { afterEach, beforeEach, describe, expect, it as baseIt, vi } from 'vitest';

const tauri = vi.hoisted(() => ({
  invoke: vi.fn(),
  storeChanged: undefined as undefined | ((event: { payload: unknown }) => void),
  /** `store-changed` registers but never resolves, so the hook's first bump cannot mask a missing retry. */
  hang: false,
  /** Every `store-changed` listener (`storeChanged` keeps only the last one registered). */
  storeListeners: [] as ((event: { payload: unknown }) => void)[],
}));
vi.mock('@tauri-apps/api/core', () => ({ invoke: tauri.invoke }));
vi.mock('@tauri-apps/api/event', () => ({
  listen: async (name: string, cb: (event: { payload: unknown }) => void) => {
    if (name === 'store-changed') {
      tauri.storeChanged = cb;
      tauri.storeListeners.push(cb);
      if (tauri.hang) return new Promise<() => void>(() => undefined);
    }
    return () => undefined;
  },
}));
vi.mock('./components/ApprovalCard', () => ({
  ApprovalsView: ({ taskId }: { taskId?: string }) => <div data-testid="approvals" data-task={taskId}/>,
}));
vi.mock('./components/ChangesPanel', () => ({
  ChangesView: ({ taskId, refreshKey }: { taskId?: string; refreshKey?: string }) => <div data-testid="changes" data-task={taskId} data-refresh={refreshKey}/>,
}));
const checksStub = vi.hoisted(() => ({ checks: [] as { check_id: string; state: string }[], enabled: {} as Record<string, boolean>, loaded: true }));
vi.mock('./components/ChecksPanel', async importOriginal => ({
  STATUS_TEXT: (await importOriginal<typeof import('./components/ChecksPanel')>()).STATUS_TEXT,
  ChecksTab: ({ taskId, taskState, onOpenSettings }: { taskId?: string; taskState: string; onOpenSettings?: () => void }) =>
    <div data-testid="checks" data-task={taskId} data-state={taskState}><button type="button" onClick={onOpenSettings}>stub check settings</button></div>,
  failedCount: () => 0,
  useChecksPolling: (taskId: string, enabled: boolean) => {
    checksStub.enabled[taskId] = enabled;
    return { checks: checksStub.checks, loaded: checksStub.loaded };
  },
}));
const acceptanceStub = vi.hoisted(() => ({ on: true }));
vi.mock('./components/AcceptanceChecklist', async importOriginal => {
  const actual = await importOriginal<typeof import('./components/AcceptanceChecklist')>();
  return {
    AcceptanceChecklist: (props: Parameters<typeof actual.AcceptanceChecklist>[0]) => {
      if (!acceptanceStub.on) return <actual.AcceptanceChecklist {...props}/>;
      const { taskId, canDefine, taskState, checklist, configuredChecks } = props;
      return <div data-testid="acceptance" data-task={taskId} data-can-define={String(canDefine)} data-task-state={String(taskState)} data-items={checklist?.items.length ?? 'none'} data-configured={String(configuredChecks)}/>;
    },
  };
});
const stub = vi.hoisted(() => ({ on: false, props: [] as { onCreated: (id: string, projectId: string, adapterId: string) => void; onCancel?: () => void; onBusyChange?: (busy: boolean) => void }[] }));
vi.mock('./components/CreateTaskForm', async importOriginal => {
  const actual = await importOriginal<typeof import('./components/CreateTaskForm')>();
  return {
    ...actual,
    CreateTaskForm: (props: Parameters<typeof actual.CreateTaskForm>[0]) => {
      if (!stub.on) return <actual.CreateTaskForm {...props}/>;
      stub.props.push(props);
      return <div role="dialog" data-testid="stub-form"><textarea data-testid="stub-draft"/><button type="button" onClick={props.onCancel}>stub cancel</button></div>;
    },
  };
});
const commitStub = vi.hoisted(() => ({ on: false, props: [] as { taskId: string; onClose: () => void; onCommitted: (taskId: string) => void; onBusyChange?: (busy: boolean) => void }[] }));
vi.mock('./components/CommitDialog', async importOriginal => {
  const actual = await importOriginal<typeof import('./components/CommitDialog')>();
  return {
    ...actual,
    CommitDialog: (props: Parameters<typeof actual.CommitDialog>[0]) => {
      if (!commitStub.on) return <actual.CommitDialog {...props}/>;
      commitStub.props.push(props);
      return <div role="dialog" data-commit-dialog data-testid="stub-commit" data-task={props.taskId}/>;
    },
  };
});
vi.mock('./hooks/useUpdateCheck', async importOriginal => {
  const actual = await importOriginal<typeof import('./hooks/useUpdateCheck')>();
  // A real 10 s wait would make the mount test slow; the delay itself is tested in UpdateBanner.test.tsx.
  return { ...actual, useUpdateCheck: (timings: Parameters<typeof actual.useUpdateCheck>[0] = {}) => actual.useUpdateCheck({ firstDelayMs: 30, ...timings }) };
});
vi.mock('./components/AdapterSettings', () => ({ AdapterSettings: () => <div data-testid="adapters"/> }));

import { StrictMode, act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import tierFixture from '../src-tauri/tests/fixtures/ipc/project_tier_view.json';
import App from './App';
import { demoProjects, demoSessions } from './demo';
import findingsFixture from '../src-tauri/tests/fixtures/ipc/findings_view.json';
import { DEFAULT_SETTINGS, saveLanguageSettings } from './i18n/language';
import { t } from './i18n/messages';
import { LAST_ADAPTER_KEY, RETRY_MS, SELECTED_PROJECT_KEY } from './DesktopApp';
import { TASK_STATES } from './ipc/contract';
import type { AttentionItem } from './ipc/attention';
import type { PrCiStatusView } from './ipc/ci';
import type { ProjectView } from './ipc/projects';
import type { TaskView } from './ipc/tasks';
import { BLOCKERS, CI_STATUSES, GREEN_NOT_ACCEPTABLE, PR_VIEW, PULL_REQUEST, PUSHED_SHA, ciView, operation } from './testing/prStatus';
import { trackTest, trackedTestSettled } from './testing/trackedTest';

const it = (name: string, fn: () => unknown, timeout?: number) => baseIt(name, trackTest(fn), timeout);

(globalThis as typeof globalThis & { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
const internals = window as unknown as Record<string, unknown>;

const project = (id: string, name: string): ProjectView => ({ project_id: id, name, local_path: `C:\\src\\${name}`, policy_tier: 1, created_at: '2026-12-01T00:00:00Z' });
const task = (id: string, projectId: string, state: TaskView['state'], title = id): TaskView =>
  ({ task_id: id, project_id: projectId, title, state, interruption: null, acceptance: null, attention_reason: null });

let data: { projects: ProjectView[]; tasks: TaskView[] };
let attention: AttentionItem[];
let createTask: (args: Record<string, unknown>) => unknown;
let sessionsOf: Record<string, unknown[]>;
let root: Root | undefined;
let container: HTMLDivElement | undefined;

const flush = () => act(async () => { await new Promise(r => setTimeout(r, 0)); await new Promise(r => setTimeout(r, 0)); });

async function render(strict = false) {
  container = document.createElement('div');
  document.body.appendChild(container);
  root = createRoot(container);
  await act(async () => { root?.render(strict ? <StrictMode><App/></StrictMode> : <App/>); });
  await flush();
  return container;
}
const EMPTY_BELL = 'Inbox: nothing needs you, 0 running in background';
const INBOX = '[role="dialog"][aria-label="Inbox"]';
const calls = (command: string) => tauri.invoke.mock.calls.filter(c => c[0] === command);
const q = (page: HTMLElement, selector: string) => page.querySelector<HTMLElement>(selector);
function button(page: HTMLElement, name: string) {
  return [...page.querySelectorAll<HTMLButtonElement>('button')].find(b => b.getAttribute('aria-label') === name || b.textContent?.trim() === name);
}
async function click(el: HTMLElement | null | undefined) {
  expect(el).toBeTruthy();
  await act(async () => { el!.click(); });
  await flush();
}
const sidebarTask = (page: HTMLElement, title: string) => [...page.querySelectorAll<HTMLElement>('.task-sidebar .session-item')].find(b => b.textContent?.includes(title));

beforeEach(() => {
  window.localStorage.clear();
  saveLanguageSettings({ ...DEFAULT_SETTINGS, global: { ...DEFAULT_SETTINGS.global, uiLocale: 'en-US' } });
  internals.__TAURI_INTERNALS__ = {};
  data = {
    projects: [project('p1', 'Alpha repo'), project('p2', 'Beta repo')],
    tasks: [task('t1', 'p1', 'running', 'Fix login'), task('t2', 'p1', 'verifying', 'Add tests'), task('t3', 'p2', 'queued', 'Beta task'),
      { ...task('t4', 'p1', 'interrupted', 'Crashed one'), interruption: { reason: 'process_crashed', phase: 'running' } }],
  };
  attention = [];
  tauri.storeChanged = undefined;
  tauri.storeListeners = [];
  sessionsOf = {};
  stub.on = false;
  stub.props = [];
  createTask = args => {
    data.tasks = [...data.tasks, task('t-new', String(args.projectId), 'queued', 'Brand new')];
    return 't-new';
  };
  tauri.hang = false;
  tauri.invoke.mockReset();
  tauri.invoke.mockImplementation(async (command: string, args?: Record<string, unknown>) => {
    switch (command) {
      case 'startup_status': return { state: 'ready', recovered_items: 0 };
      case 'projects_list': return data.projects;
      case 'tasks_list': return data.tasks;
      case 'project_tier_preview': return tierFixture.view;
      case 'project_register': {
        const added = project('p3', 'Gamma repo');
        data.projects = [...data.projects, added];
        return { ...added, local_path: String(args?.path) };
      }
      case 'adapters_list': return { version: 1, adapters: [{ id: 'claude', label: 'Claude', launch: { type: 'executable', program: 'C:\\bin\\claude.exe' }, args: [], auth_env_names: [], extra_env: [], client_fs: false }] };
      // The backend's own counts must not matter: the shell counts the rows it shows.
      case 'attention_list': return { items: attention, counts: { needs_reply: 0, needs_review: 0, background: 0 }, head_seq: 1 };
      case 'acknowledge_opened': return 'written';
      case 'task_create': return createTask(args ?? {});
      case 'review_findings': return { verdict: null, reviewer: null, failure: null };
      case 'task_pr_status': return data.tasks.some(t => t.task_id === args?.taskId && t.state === 'ci') ? ciView({ kind: 'pending' }) : PR_VIEW;
      case 'environment_report': throw { code: 'internal', message: 'not under test' };
      case 'task_sessions': return sessionsOf[String(args?.taskId)] ?? [];
      case 'transcript_page': return {
        items: [{ kind: 'agent_text', first_seq: 1, last_seq: 1, channel: 'agent_message', text: `reply in ${String(args?.sessionId)}` }],
        first_seq: 1, last_seq: 1, has_earlier: false, turn_running: false,
      };
      default: return undefined;
    }
  });
});

afterEach(async () => {
  try {
    await trackedTestSettled();
  } finally {
    act(() => root?.unmount());
    root = undefined;
    container?.remove();
    container = undefined;
    delete internals.__TAURI_INTERNALS__;
  }
});

describe('desktop shell (Tauri mode)', () => {
  it('shows the update bar inside the main area when the automatic check finds a newer version', async () => {
    const base = tauri.invoke.getMockImplementation();
    tauri.invoke.mockImplementation(async (command: string, args?: Record<string, unknown>) => {
      if (command === 'update_settings_get') return { update_auto_check: true };
      if (command === 'update_check') return { current: '0.1.0-alpha.0', latest: '0.1.0-alpha.1', tag: 'v0.1.0-alpha.1', available: true };
      return base?.(command, args);
    });
    const page = await render();
    for (let i = 0; i < 100 && q(page, 'main.main [data-update-banner]') === null; i++) await act(async () => { await new Promise(r => setTimeout(r, 50)); });
    const bar = q(page, 'main.main [data-update-banner]');
    expect(bar?.textContent).toContain('AgentDock 0.1.0-alpha.1 is available');
  });

  it('the update dialog and another modal never open together, in either order', async () => {
    const base = tauri.invoke.getMockImplementation();
    tauri.invoke.mockImplementation(async (command: string, args?: Record<string, unknown>) => {
      if (command === 'update_settings_get') return { update_auto_check: true };
      if (command === 'update_check') return { current: '0.1.0-alpha.0', latest: '0.1.0-alpha.1', tag: 'v0.1.0-alpha.1', available: true };
      return base?.(command, args);
    });
    const page = await render();
    for (let i = 0; i < 100 && q(page, 'main.main [data-update-banner]') === null; i++) await act(async () => { await new Promise(r => setTimeout(r, 50)); });
    // A modal is open: the bar's Update waits.
    await click(button(page, 'New task'));
    expect(q(page, '[role="dialog"] textarea')).not.toBeNull();
    expect(button(page, 'Update')?.disabled).toBe(true);
    await escape(q(page, '[role="dialog"] textarea'));
    expect(button(page, 'Update')?.disabled).toBe(false);
    // The update dialog is open: New task cannot open over it.
    await click(button(page, 'Update'));
    expect(q(page, '[data-update-dialog]')).not.toBeNull();
    await click(button(page, 'New task'));
    expect(q(page, '[role="dialog"] textarea')).toBeNull();
  });

  it('shows no demo data at all', async () => {
    const page = await render();
    await click(button(page, EMPTY_BELL));
    const text = page.textContent ?? '';
    for (const name of [...demoProjects.map(p => p.name), ...demoSessions.map(s => s.title), 'Refactor event types']) expect(text, name).not.toContain(name);
    expect(text).not.toContain('Review CI workflow');
    expect(q(page, '.preview-banner')).toBeNull();
    expect(q(page, '.mode-pill')).toBeNull();
    expect(q(page, '.timeline')).toBeNull();
    expect(text).toContain('Alpha repo');
    expect(text).toContain('Fix login');
  });

  it('has no session-search button and Ctrl+K opens no switcher', async () => {
    const page = await render();
    expect(button(page, 'Switch sessions (Ctrl/Cmd+K)')).toBeUndefined();
    act(() => window.dispatchEvent(new KeyboardEvent('keydown', { key: 'k', ctrlKey: true, bubbles: true })));
    expect(page.querySelector('[role="dialog"]')).toBeNull();
  });

  it('binds the selected task to Approvals (once), Changes, Checks and Acceptance', async () => {
    const page = await render();
    expect(q(page, '[data-testid="approvals"]')).toBeNull();
    await click(sidebarTask(page, 'Fix login'));
    expect(page.querySelectorAll('[data-testid="approvals"]')).toHaveLength(1);
    expect(q(page, '[data-testid="approvals"]')!.dataset.task).toBe('t1');
    expect(q(page, '[data-testid="changes"]')!.dataset.task).toBe('t1');
    await click(button(page, 'Checks'));
    expect(q(page, '[data-testid="checks"]')!.dataset.task).toBe('t1');
    expect(q(page, '[data-testid="checks"]')!.dataset.state).toBe('running');
    await click(button(page, 'Acceptance'));
    expect(q(page, '[data-testid="acceptance"]')!.dataset.task).toBe('t1');
    await click(sidebarTask(page, 'Add tests'));
    expect(q(page, '[data-testid="approvals"]')!.dataset.task).toBe('t2');
    expect(q(page, '[data-testid="acceptance"]')!.dataset.task).toBe('t2');
  });

  it('shows the transcript of the selected task\'s live session and never the demo timeline', async () => {
    const live = (id: string) => ({ session_id: id, role: 'primary', state: 'idle', adapter_id: 'claude', live: true });
    sessionsOf = { t1: [live('ses_one')] };
    const page = await render();
    expect(q(page, '.transcript')).toBeNull();
    await click(sidebarTask(page, 'Fix login'));
    expect(calls('task_sessions').map(c => c[1])).toContainEqual({ taskId: 't1' });
    expect(page.querySelectorAll('.transcript')).toHaveLength(1);
    expect(q(page, '.transcript')!.textContent).toContain('reply in ses_one');
    expect(q(page, '.timeline')).toBeNull();
    await click(sidebarTask(page, 'Add tests'));
    expect(page.textContent).not.toContain('reply in ses_one');
    expect(q(page, '.transcript')).toBeNull();
    expect(calls('transcript_page').every(c => (c[1] as { sessionId: string }).sessionId === 'ses_one')).toBe(true);
  });

  it('feeds Acceptance from TaskView.acceptance and allows defining only before verification', async () => {
    const item = (id: string) => ({ item_id: id, description: id, verification: { kind: 'manual' }, status: 'failing' });
    const checklist = { version: 1, items: [item('i1'), item('i2')] };
    data.tasks[0] = { ...data.tasks[0]!, acceptance: checklist as unknown as TaskView['acceptance'] };
    const page = await render();
    await click(sidebarTask(page, 'Fix login'));
    await click(button(page, 'Acceptance'));
    expect(q(page, '[data-testid="acceptance"]')!.dataset).toMatchObject({ canDefine: 'true', items: '2', configured: 'undefined' });
    await click(sidebarTask(page, 'Add tests'));
    expect(q(page, '[data-testid="acceptance"]')!.dataset).toMatchObject({ canDefine: 'false', items: 'none' });
  });

  it('switches between two projects and the task list follows', async () => {
    const page = await render();
    expect(sidebarTask(page, 'Fix login')).toBeDefined();
    expect(sidebarTask(page, 'Beta task')).toBeUndefined();
    await click(button(page, 'Beta repo'));
    expect(sidebarTask(page, 'Beta task')).toBeDefined();
    expect(sidebarTask(page, 'Fix login')).toBeUndefined();
    expect(window.localStorage.getItem(SELECTED_PROJECT_KEY)).toBe('p2');
  });

  it('restores the stored project, and falls back to the first one when it is gone', async () => {
    window.localStorage.setItem(SELECTED_PROJECT_KEY, 'p2');
    let page = await render();
    expect(sidebarTask(page, 'Beta task')).toBeDefined();
    act(() => root?.unmount());
    root = undefined;
    page.remove();
    window.localStorage.setItem(SELECTED_PROJECT_KEY, 'gone');
    page = await render();
    expect(sidebarTask(page, 'Fix login')).toBeDefined();
  });

  it('keeps the "+" button with projects present, and selects the project it registers', async () => {
    const page = await render();
    await click(button(page, 'Add project'));
    const dialog = q(page, '[role="dialog"]')!;
    expect(dialog.querySelector('form')).not.toBeNull();
    const input = dialog.querySelector<HTMLInputElement>('input[type="text"]')!;
    await act(async () => {
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!.call(input, 'C:\\src\\gamma');
      input.dispatchEvent(new Event('input', { bubbles: true }));
    });
    await click([...dialog.querySelectorAll<HTMLButtonElement>('button[type="submit"]')][0]);
    expect(calls('project_register')).toHaveLength(0);
    await click([...dialog.querySelectorAll('button')].find(b => b.textContent === 'Add project'));
    expect(calls('project_register')).toHaveLength(1);
    expect(q(page, '[role="dialog"]')).toBeNull();
    expect(button(page, 'Gamma repo')!.getAttribute('aria-current')).toBe('page');
    expect(window.localStorage.getItem(SELECTED_PROJECT_KEY)).toBe('p3');
  });

  it('a tier saved from the sidebar or from the New task dialog makes the shell read the projects again', async () => {
    const inner = tauri.invoke.getMockImplementation()!;
    tauri.invoke.mockImplementation(async (command: string, args?: Record<string, unknown>) => {
      if (command === 'project_tier_assess') {
        const current = data.projects.find(p => p.project_id === args?.projectId)!.policy_tier;
        return { ...tierFixture.view, current, suggested: 4, detector: 4, upgrade_suggested: current < 4 };
      }
      if (command === 'project_tier_set') {
        data.projects = data.projects.map(p => p.project_id === args?.projectId ? { ...p, policy_tier: Number(args?.tier) } : p);
        return args?.tier;
      }
      return inner(command, args);
    });
    const page = await render();
    await click(button(page, 'Review'));
    await click(q(page, '[role="dialog"] input[value="3"]'));
    await click(button(page, 'Save tier'));
    expect(q(page, '.project-row [data-tier-badge]')!.dataset.tierBadge).toBe('3');
    expect(q(page, '.task-sidebar [data-tier-upgrade]')!.textContent).toContain('(now tier 3)');

    await click(button(page, 'New task'));
    await click(q(page, '[data-create-task] [data-tier-upgrade] button'));
    await click(button(page, 'Save tier'));
    expect(q(page, '[data-create-task] [data-tier-badge]')!.dataset.tierBadge).toBe('4');
    expect(q(page, '[data-tier-upgrade]')).toBeNull();
  });

  it('"Manage projects" opens Settings on the Projects section with the project list', async () => {
    const page = await render();
    await click(button(page, 'Manage projects'));
    const settings = q(page, '[data-settings-view]')!;
    expect(settings.querySelector('#settings-section-title')!.textContent).toBe('Projects');
    expect(settings.querySelector('[data-testid="adapters"]')).toBeNull();
    expect(settings.textContent).toContain('Alpha repo');
    expect(settings.textContent).toContain('Beta repo');
  });

  it('a failed or interrupted task opens the settings section it names, and runs no task command', async () => {
    data.tasks = [
      { ...task('f1', 'p1', 'failed', 'Not signed in'), failure: { code: 'auth_required' } },
      { ...task('f2', 'p1', 'failed', 'Folder gone'), failure: { code: 'repository_unavailable' } },
      { ...task('i1', 'p1', 'interrupted', 'Agent stopped'), interruption: { reason: 'adapter_disconnected', phase: 'running' } },
    ];
    for (const [title, label, section] of [
      ['Not signed in', 'Open Settings → Agents', 'Agents'],
      ['Folder gone', 'Open Settings → Projects', 'Projects'],
      ['Agent stopped', 'Open Settings → Agents', 'Agents'],
    ] as const) {
      const page = await render();
      await click(sidebarTask(page, title));
      await click(button(page, label));
      expect(q(page, '[data-settings-view] #settings-section-title')?.textContent, title).toBe(section);
      act(() => root?.unmount());
      page.remove();
    }
    for (const command of ['task_retry', 'task_resume', 'task_cancel']) expect(calls(command), command).toEqual([]);
  });

  it('the Checks panel link opens Settings → Checks on the project of the task', async () => {
    const page = await render();
    await click(button(page, 'Beta repo'));
    await click(sidebarTask(page, 'Beta task'));
    await click(button(page, 'Checks'));
    await click(button(page, 'stub check settings'));
    const settings = q(page, '[data-settings-view]')!;
    expect(settings.querySelector('#settings-section-title')!.textContent).toBe('Checks');
    expect(settings.querySelector<HTMLSelectElement>('[data-checks-project]')!.value).toBe('p2');
    expect(calls('checks_load')[0]![1]).toEqual({ projectId: 'p2' });
  });

  it('the Settings button is enabled and opens Settings on its first section', async () => {
    const page = await render();
    const settingsButton = [...page.querySelectorAll<HTMLButtonElement>('.sidebar-bottom button')][0]!;
    expect(settingsButton.disabled).toBe(false);
    await click(settingsButton);
    expect(q(page, '[data-settings-view]')).not.toBeNull();
    expect(q(page, '[data-testid="adapters"]')).not.toBeNull();
  });

  it('keeps the environment, language and notification buttons; the bell has no count and no items when nothing is listed', async () => {
    const page = await render();
    expect(button(page, 'Environment check')).toBeDefined();
    expect(button(page, 'Language settings')).toBeDefined();
    const bell = button(page, EMPTY_BELL)!;
    expect(bell).toBeDefined();
    expect(q(page, '.bell-count')).toBeNull();
    await click(bell);
    const inbox = q(page, '[role="dialog"][aria-label="Inbox"]')!;
    expect(inbox.querySelectorAll('.monitor-card')).toHaveLength(0);
    expect(inbox.textContent).not.toContain('Review CI workflow');
    await click(button(page, 'Toggle details'));
  });

  it('mounts TaskActions and InterruptedTaskNotice, and refetches after an action', async () => {
    const page = await render();
    await click(sidebarTask(page, 'Fix login'));
    expect(q(page, '.interrupted-notice')).toBeNull();
    const before = calls('tasks_list').length;
    await click(button(page, 'Pause'));
    expect(calls('task_pause')).toEqual([['task_pause', { taskId: 't1' }]]);
    expect(calls('tasks_list').length).toBeGreaterThan(before);
    await click(sidebarTask(page, 'Crashed one'));
    expect(q(page, '.interrupted-notice')).not.toBeNull();
    expect(button(page, 'Resume task')).toBeDefined();
  });

  it('shows why a failed task stopped, next to Retry task', async () => {
    data.tasks = [...data.tasks, { ...task('t5', 'p1', 'failed', 'Not signed in'), failure: { code: 'auth_required', detail: 'agent returned error -32000' } }];
    const page = await render();
    await click(sidebarTask(page, 'Not signed in'));
    const notice = q(page, '.failed-notice')!;
    expect(notice.textContent).toContain(t('en-US', 'tasks.failed.auth_required'));
    expect(notice.textContent).toContain('Details: agent returned error -32000');
    expect(notice.textContent).toContain(t('en-US', 'tasks.failed.next.signIn'));
    expect(button(page, 'Retry task')).toBeDefined();
    await click(sidebarTask(page, 'Fix login'));
    expect(q(page, '.failed-notice')).toBeNull();
  });

  it('shows the state as text in the task header', async () => {
    const page = await render();
    await click(sidebarTask(page, 'Add tests'));
    expect(q(page, '.session-content h1')!.textContent).toBe('Add tests');
    expect(q(page, '.session-content .status')!.textContent).toBe('Task state: Checking');
  });

  it('refetches the lists when store-changed arrives', async () => {
    const page = await render();
    expect(sidebarTask(page, 'Late task')).toBeUndefined();
    data.tasks = [...data.tasks, task('t9', 'p1', 'queued', 'Late task')];
    expect(tauri.storeChanged).toBeDefined();
    await act(async () => { tauri.storeChanged!({ payload: { head_seq: 99 } }); });
    await flush();
    expect(sidebarTask(page, 'Late task')).toBeDefined();
  });

  it('with no project it shows the empty state and an "Add project" button', async () => {
    data = { projects: [], tasks: [] };
    const page = await render();
    expect(q(page, '.empty-main')!.textContent).toContain('Add a project to start');
    await click(q(page, '.empty-main button'));
    expect(q(page, '[role="dialog"] form')).not.toBeNull();
  });

  it('the empty state disables New task, and the Add project dialog opened there makes the rest inert and gives it back', async () => {
    data = { projects: [], tasks: [] };
    const page = await render();
    const newTask = button(page, 'New task') as HTMLButtonElement;
    expect(newTask.disabled).toBe(true);
    expect(newTask.title).toBe('Add a project first');
    const opener = q(page, '.empty-main button') as HTMLButtonElement;
    opener.focus();
    await click(opener);
    const dialog = q(page, '[role="dialog"][aria-labelledby="add-project-title"]')!;
    expect(dialog.getAttribute('aria-modal')).toBe('true');
    const shell = q(page, '.app-shell')!;
    const others = [...shell.children].filter(child => !child.contains(dialog)) as HTMLElement[];
    expect(others.length).toBeGreaterThan(1);
    others.forEach(child => expect(child.inert).toBe(true));
    await act(async () => { dialog.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true })); });
    await act(async () => { await new Promise(r => setTimeout(r, 5)); });
    expect(q(page, '[role="dialog"]')).toBeNull();
    others.forEach(child => expect(child.inert).toBeFalsy());
    expect(document.activeElement).toBe(q(page, '.empty-main button'));
  });

  it('every header icon button has an accessible name, and the task actions use the theme secondary button', async () => {
    const page = await render();
    await click(sidebarTask(page, 'Fix login'));
    for (const el of page.querySelectorAll<HTMLButtonElement>('.topbar button, .inspector-header button')) {
      const name = el.getAttribute('aria-label') ?? el.textContent;
      expect(name?.trim(), el.outerHTML).toBeTruthy();
    }
    for (const label of ['Pause', 'Cancel task']) expect(button(page, label)?.classList.contains('secondary-button'), label).toBe(true);
  });

  const typeObjective = async (page: HTMLElement, value: string) => {
    const area = q(page, '[role="dialog"] textarea') as HTMLTextAreaElement;
    await act(async () => {
      Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!.call(area, value);
      area.dispatchEvent(new Event('input', { bubbles: true }));
    });
  };
  const escape = async (el: Element | null) => { await act(async () => { el!.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true })); }); };
  const heading = (page: HTMLElement) => q(page, '.session-content h1')?.textContent;
  const formSelect = (page: HTMLElement, id: string) => q(page, `#create-task-${id}`) as HTMLSelectElement;

  it('"New task" opens the real form on the selected project, focuses the objective, and Escape returns focus to the button', async () => {
    const page = await render();
    await click(button(page, 'Beta repo'));
    const newTask = button(page, 'New task')!;
    newTask.focus();
    await click(newTask);
    expect(formSelect(page, 'project').value).toBe('p2');
    expect([...formSelect(page, 'project').options].map(o => o.value)).toEqual(['p1', 'p2']);
    expect(document.activeElement).toBe(q(page, '[role="dialog"] textarea'));
    await escape(q(page, '[role="dialog"] textarea'));
    expect(q(page, '[role="dialog"]')).toBeNull();
    await act(async () => { await new Promise(r => setTimeout(r, 5)); });
    expect(document.activeElement).toBe(newTask);
  });

  it('creates a task with { projectId, adapterId, objective }, selects it and refetches', async () => {
    const page = await render();
    await click(button(page, 'New task'));
    await typeObjective(page, 'Do the thing');
    const before = calls('tasks_list').length;
    await click([...page.querySelectorAll<HTMLButtonElement>('[role="dialog"] button')].find(b => b.textContent === 'Create'));
    expect(calls('task_create')).toEqual([['task_create', { projectId: 'p1', adapterId: 'claude', objective: 'Do the thing' }]]);
    expect(q(page, '[role="dialog"]')).toBeNull();
    expect(calls('tasks_list').length).toBeGreaterThan(before);
    expect(sidebarTask(page, 'Brand new')!.getAttribute('aria-current')).toBe('page');
    expect(heading(page)).toBe('Brand new');
  });

  it('while the request runs: Escape and Cancel do not close the dialog, task_create is called once, and the result is selected', async () => {
    let release: (id: string) => void = () => undefined;
    createTask = args => new Promise<string>(resolve => {
      release = id => { data.tasks = [...data.tasks, task('t-new', String(args.projectId), 'queued', 'Brand new')]; resolve(id); };
    });
    const page = await render();
    await click(button(page, 'New task'));
    await typeObjective(page, 'Slow one');
    const create = () => [...page.querySelectorAll<HTMLButtonElement>('[role="dialog"] button')].find(b => b.textContent === 'Create' || b.textContent === 'Creating…')!;
    await click(create());
    await escape(q(page, '[role="dialog"] textarea'));
    await click([...page.querySelectorAll<HTMLButtonElement>('[role="dialog"] button')].find(b => b.textContent === 'Cancel'));
    await click(create());
    expect(q(page, '[role="dialog"]')).not.toBeNull();
    expect(calls('task_create')).toHaveLength(1);
    await act(async () => { release('t-new'); });
    await flush();
    expect(calls('task_create')).toHaveLength(1);
    expect(q(page, '[role="dialog"]')).toBeNull();
    expect(heading(page)).toBe('Brand new');
  });

  it('a task created in another project than the selected one switches to that project and selects it', async () => {
    let release: () => void = () => undefined;
    createTask = args => new Promise<string>(resolve => {
      release = () => { data.tasks = [...data.tasks, task('t-new', String(args.projectId), 'queued', 'Brand new')]; resolve('t-new'); };
    });
    const page = await render();
    await click(button(page, 'New task'));
    await act(async () => {
      Object.getOwnPropertyDescriptor(HTMLSelectElement.prototype, 'value')!.set!.call(formSelect(page, 'project'), 'p2');
      formSelect(page, 'project').dispatchEvent(new Event('change', { bubbles: true }));
    });
    await typeObjective(page, 'In beta');
    await click([...page.querySelectorAll<HTMLButtonElement>('[role="dialog"] button')].find(b => b.textContent === 'Create'));
    await act(async () => { release(); });
    await flush();
    expect(calls('task_create')).toEqual([['task_create', { projectId: 'p2', adapterId: 'claude', objective: 'In beta' }]]);
    expect(window.localStorage.getItem(SELECTED_PROJECT_KEY)).toBe('p2');
    expect(heading(page)).toBe('Brand new');
    expect(sidebarTask(page, 'Brand new')!.getAttribute('aria-current')).toBe('page');
  });

  it('does not rely on the project that was selected when Create was clicked (the user moved on while it ran)', async () => {
    let release: () => void = () => undefined;
    createTask = args => new Promise<string>(resolve => {
      release = () => { data.tasks = [...data.tasks, task('t-new', String(args.projectId), 'queued', 'Brand new')]; resolve('t-new'); };
    });
    const page = await render();
    await click(button(page, 'New task'));
    await typeObjective(page, 'In alpha');
    await click([...page.querySelectorAll<HTMLButtonElement>('[role="dialog"] button')].find(b => b.textContent === 'Create'));
    await click(button(page, 'Beta repo'));
    expect(sidebarTask(page, 'Beta task')).toBeDefined();
    await act(async () => { release(); });
    await flush();
    expect(window.localStorage.getItem(SELECTED_PROJECT_KEY)).toBe('p1');
    expect(heading(page)).toBe('Brand new');
  });

  const isInert = (el: Element | null) => { for (let n: Element | null = el; n; n = n.parentElement) if ((n as HTMLElement).inert === true) return true; return false; };
  const formDialog = (page: HTMLElement) => q(page, '[role="dialog"][aria-labelledby="create-task-title"]');
  const submitButton = (page: HTMLElement) => [...page.querySelectorAll<HTMLButtonElement>('[role="dialog"] button')].find(b => b.textContent === 'Create' || b.textContent === 'Creating…')!;

  async function startSlowCreate(page: HTMLElement, opener: () => HTMLElement | undefined) {
    let release: () => void = () => undefined;
    createTask = args => new Promise<string>(resolve => {
      release = () => { data.tasks = [...data.tasks, task('t-new', String(args.projectId), 'queued', 'Brand new')]; resolve('t-new'); };
    });
    await click(opener());
    await typeObjective(page, 'Only once');
    await click(submitButton(page));
    expect(calls('task_create')).toHaveLength(1);
    return { release: async () => { await act(async () => { release(); }); await flush(); } };
  }

  it('while the request runs every background entry point is inert, and even if one is clicked task_create runs once and the dialog closes with the result', async () => {
    const page = await render();
    const { release } = await startSlowCreate(page, () => button(page, 'New task'));
    const background: [string, () => HTMLElement | undefined][] = [
      ['New task', () => button(page, 'New task')],
      ['other task', () => sidebarTask(page, 'Add tests')],
      ['Inspector toggle', () => button(page, 'Toggle details')],
      ['Manage projects', () => button(page, 'Manage projects')],
      ['Settings', () => [...page.querySelectorAll<HTMLButtonElement>('.sidebar-bottom button')][0]],
      ['project switch', () => button(page, 'Beta repo')],
    ];
    for (const [name, find] of background) {
      const el = find();
      expect(el, name).toBeDefined();
      expect(isInert(el!), `${name} is inert`).toBe(true);
      await click(el);
      expect(formDialog(page), `${name} did not close the dialog`).not.toBeNull();
      expect(calls('task_create'), name).toHaveLength(1);
    }
    expect(page.querySelectorAll('[role="dialog"][aria-labelledby="create-task-title"]')).toHaveLength(1);
    await release();
    expect(formDialog(page)).toBeNull();
    expect(calls('task_create')).toHaveLength(1);
    expect(heading(page)).toBe('Brand new');
  });

  it('the empty-state button cannot start a second request either', async () => {
    data.tasks = data.tasks.filter(t => t.project_id !== 'p2');
    const page = await render();
    await click(button(page, 'Beta repo'));
    const first = button(page, 'Create your first task')!;
    const { release } = await startSlowCreate(page, () => first);
    expect(isInert(first)).toBe(true);
    await click(first);
    expect(formDialog(page)).not.toBeNull();
    expect(calls('task_create')).toHaveLength(1);
    await release();
    expect(formDialog(page)).toBeNull();
    expect(calls('task_create')).toHaveLength(1);
  });

  it('makes everything outside the dialog inert while the form is open, and restores it on close', async () => {
    const page = await render();
    const shell = q(page, '.app-shell')!;
    const outside = () => [...shell.children].filter(c => !c.hasAttribute('data-create-task')) as HTMLElement[];
    expect(outside().some(e => e.inert)).toBe(false);
    await click(button(page, 'New task'));
    expect(outside().length).toBeGreaterThan(1);
    for (const el of outside()) expect(el.inert, el.className).toBe(true);
    expect(q(page, '[data-create-task]')!.inert).toBeFalsy();
    await escape(q(page, '[role="dialog"] textarea'));
    for (const el of [...shell.children] as HTMLElement[]) expect(el.inert, el.className).toBeFalsy();
  });

  it('the Add project dialog on top of the form makes the form inert, and gives it back when closed', async () => {
    data = { projects: [project('p1', 'Alpha repo')], tasks: [] };
    const page = await render();
    await click(button(page, 'New task'));
    data = { projects: [], tasks: [] };
    await act(async () => { tauri.storeChanged!({ payload: { head_seq: 50 } }); });
    await flush();
    await click([...formDialog(page)!.querySelectorAll<HTMLButtonElement>('button')].find(b => b.textContent === 'Add project'));
    expect(q(page, '[data-create-task]')!.inert).toBe(true);
    expect(q(page, '[data-add-project]')!.inert).toBeFalsy();
    await escape(q(page, '[data-add-project] section'));
    await act(async () => { await new Promise(r => setTimeout(r, 5)); });
    expect(q(page, '[data-create-task]')!.inert).toBeFalsy();
  });

  it('refuses to close the dialog while the shell knows a request is running', async () => {
    stub.on = true;
    const page = await render();
    await click(button(page, 'New task'));
    const props = stub.props.at(-1)!;
    await act(async () => { props.onBusyChange?.(true); });
    await click(button(page, 'stub cancel'));
    expect(q(page, '[data-testid="stub-form"]')).not.toBeNull();
    await act(async () => { props.onBusyChange?.(false); });
    await click(button(page, 'stub cancel'));
    expect(q(page, '[data-testid="stub-form"]')).toBeNull();
  });

  it('a result that belongs to an older dialog does not close a newer one, but still selects its task', async () => {
    stub.on = true;
    const page = await render();
    await click(button(page, 'New task'));
    const older = stub.props.at(-1)!;
    await click(button(page, 'stub cancel'));
    await click(button(page, 'New task'));
    const draft = q(page, '[data-testid="stub-draft"]');
    expect(draft).not.toBeNull();
    data.tasks = [...data.tasks, task('t-new', 'p1', 'queued', 'Brand new')];
    await act(async () => { older.onCreated('t-new', 'p1', 'claude'); });
    await flush();
    expect(q(page, '[data-testid="stub-form"]')).not.toBeNull();
    expect(q(page, '[data-testid="stub-draft"]')).toBe(draft);
    expect(heading(page)).toBe('Brand new');
  });

  it('focus goes to the New task button when the opener (the empty-state button) is gone after creating', async () => {
    data.tasks = data.tasks.filter(t => t.project_id !== 'p2');
    const page = await render();
    await click(button(page, 'Beta repo'));
    const first = button(page, 'Create your first task')!;
    first.focus();
    await click(first);
    await typeObjective(page, 'First');
    await click([...page.querySelectorAll<HTMLButtonElement>('[role="dialog"] button')].find(b => b.textContent === 'Create'));
    await act(async () => { await new Promise(r => setTimeout(r, 5)); });
    expect(first.isConnected).toBe(false);
    expect(document.activeElement).toBe(button(page, 'New task'));
  });

  it('closing the form when its opener is disabled (the last project went away) focuses the sidebar Add project button', async () => {
    data = { projects: [project('p1', 'Alpha repo')], tasks: [] };
    const page = await render();
    const newTask = button(page, 'New task') as HTMLButtonElement;
    newTask.focus();
    await click(newTask);
    data = { projects: [], tasks: [] };
    await act(async () => { tauri.storeChanged!({ payload: { head_seq: 50 } }); });
    await flush();
    expect(newTask.disabled).toBe(true);
    await escape(q(page, '[role="dialog"]'));
    await act(async () => { await new Promise(r => setTimeout(r, 5)); });
    expect(q(page, '[role="dialog"]')).toBeNull();
    expect(document.activeElement).toBe(q(page, '.task-sidebar .section-label button'));
    expect(document.activeElement?.getAttribute('aria-label')).toBe('Add project');
  });

  it('closing the form whose opener sits in an inert container falls through to the next usable target', async () => {
    const page = await render();
    const newTask = button(page, 'New task') as HTMLButtonElement;
    newTask.focus();
    await click(newTask);
    newTask.closest('.session-section')!.setAttribute('inert', '');
    await escape(q(page, '[role="dialog"]'));
    await act(async () => { await new Promise(r => setTimeout(r, 5)); });
    expect(q(page, '[role="dialog"]')).toBeNull();
    expect(document.activeElement).not.toBe(newTask);
    expect(document.activeElement).toBe(q(page, '.task-sidebar .section-label button'));
  });

  describe('Try again after a failed first load', () => {
    let release: Array<(ok: boolean) => void>;
    let alive: boolean;
    const slowRetry = () => {
      const base = tauri.invoke.getMockImplementation();
      release = [];
      alive = false;
      tauri.invoke.mockImplementation(async (command: string, args?: Record<string, unknown>) => {
        if (command === 'projects_list' || command === 'tasks_list') {
          if (alive && command === 'projects_list') {
            await new Promise<void>((resolve, reject) => { release.push(ok => (ok ? resolve() : reject({ code: 'internal', message: 'still down' }))); });
          } else if (!alive) throw { code: 'internal', message: 'store down' };
        }
        return base?.(command, args);
      });
    };

    it('disables the button and says it is reading while the read runs, then shows a new alert when it fails again', async () => {
      slowRetry();
      const page = await render();
      const before = q(page, '[role="alert"]')!;
      expect(before.textContent).toContain('store down');
      alive = true;
      await click(button(page, 'Try again'));
      const reading = q(page, '.empty-main button') as HTMLButtonElement;
      expect(reading.disabled).toBe(true);
      expect(reading.textContent).toBe('Reading projects and tasks…');
      expect(q(page, '[role="alert"]')).toBeNull();
      await act(async () => { release[0]!(false); });
      await flush();
      const after = q(page, '[role="alert"]')!;
      expect(after.textContent).toContain('still down');
      expect(after).not.toBe(before);
      const again = button(page, 'Try again') as HTMLButtonElement;
      expect(again.disabled).toBe(false);
      expect(document.activeElement).toBe(again);
    });

    it('moves focus to New task once the read succeeds', async () => {
      slowRetry();
      const page = await render();
      alive = true;
      await click(button(page, 'Try again'));
      await act(async () => { release[0]!(true); });
      await flush();
      expect(q(page, '[role="alert"]')).toBeNull();
      expect(document.activeElement).toBe(button(page, 'New task'));
    });
  });

  it('closing the form whose opener was the page body (nothing focused) still lands on New task', async () => {
    const page = await render();
    const newTask = button(page, 'New task') as HTMLButtonElement;
    (document.activeElement as HTMLElement | null)?.blur();
    expect(document.activeElement).toBe(document.body);
    await click(newTask);
    await escape(q(page, '[role="dialog"]'));
    await act(async () => { await new Promise(r => setTimeout(r, 5)); });
    expect(q(page, '[role="dialog"]')).toBeNull();
    expect(document.activeElement).toBe(newTask);
  });

  describe('the agent used last time', () => {
    const adapter = (id: string) => ({ id, label: id, launch: { type: 'executable', program: `C:\\bin\\${id}.exe` }, args: [], auth_env_names: [], extra_env: [], client_fs: false });
    const twoAdapters = () => {
      const base = tauri.invoke.getMockImplementation();
      tauri.invoke.mockImplementation(async (command: string, args?: Record<string, unknown>) =>
        command === 'adapters_list' ? { version: 1, adapters: [adapter('claude'), adapter('codex')] } : base?.(command, args));
    };

    it('is preselected in New task, and creating a task remembers the agent that was used', async () => {
      twoAdapters();
      window.localStorage.setItem(LAST_ADAPTER_KEY, 'codex');
      const page = await render();
      await click(button(page, 'New task'));
      expect(formSelect(page, 'agent').value).toBe('codex');
      await typeObjective(page, 'Do the thing');
      await click([...page.querySelectorAll<HTMLButtonElement>('[role="dialog"] button')].find(b => b.textContent === 'Create'));
      expect(calls('task_create')[0]![1]).toMatchObject({ adapterId: 'codex' });
      expect(window.localStorage.getItem(LAST_ADAPTER_KEY)).toBe('codex');
    });

    it('a choice other than the preselected one becomes the next preselection', async () => {
      twoAdapters();
      const page = await render();
      await click(button(page, 'New task'));
      const agent = formSelect(page, 'agent');
      expect(agent.value).toBe('claude');
      await act(async () => {
        Object.getOwnPropertyDescriptor(HTMLSelectElement.prototype, 'value')!.set!.call(agent, 'codex');
        agent.dispatchEvent(new Event('change', { bubbles: true }));
      });
      await typeObjective(page, 'Do the thing');
      await click([...page.querySelectorAll<HTMLButtonElement>('[role="dialog"] button')].find(b => b.textContent === 'Create'));
      expect(window.localStorage.getItem(LAST_ADAPTER_KEY)).toBe('codex');
      await click(button(page, 'New task'));
      expect(formSelect(page, 'agent').value).toBe('codex');
    });

    it('is ignored when that agent no longer exists', async () => {
      twoAdapters();
      window.localStorage.setItem(LAST_ADAPTER_KEY, 'gone');
      const page = await render();
      await click(button(page, 'New task'));
      expect(formSelect(page, 'agent').value).toBe('claude');
    });
  });

  it('a first load that fails shows the failure with a retry in the main area and a hint in the sidebar, not "Reading…"', async () => {
    const base = tauri.invoke.getMockImplementation();
    let failing = true;
    tauri.invoke.mockImplementation(async (command: string, args?: Record<string, unknown>) => {
      if (failing && (command === 'projects_list' || command === 'tasks_list')) throw { code: 'internal', message: 'store down' };
      return base?.(command, args);
    });
    const page = await render();
    expect(q(page, '[role="alert"]')?.textContent).toContain('store down');
    expect(q(page, '.empty-main')!.textContent).toContain('Projects and tasks could not be read yet.');
    expect(q(page, '.empty-main')!.textContent).not.toContain('Reading projects and tasks');
    expect(q(page, '.task-sidebar .empty-sidebar')!.textContent).toBe('Projects could not be read.');
    failing = false;
    await click(button(page, 'Try again'));
    expect(q(page, '[role="alert"]')).toBeNull();
    expect(button(page, 'Alpha repo')).toBeDefined();
    expect(page.textContent).not.toContain('could not be read yet');
  });

  it('has the zh-TW text for the failed first load', async () => {
    saveLanguageSettings({ ...DEFAULT_SETTINGS, global: { ...DEFAULT_SETTINGS.global, uiLocale: 'zh-TW' } });
    const base = tauri.invoke.getMockImplementation();
    tauri.invoke.mockImplementation(async (command: string, args?: Record<string, unknown>) => {
      if (command === 'projects_list' || command === 'tasks_list') throw { code: 'internal', message: 'x' };
      return base?.(command, args);
    });
    const page = await render();
    expect(q(page, '.empty-main')!.textContent).toContain('還沒能讀取專案與任務。');
    expect(button(page, '重試')).toBeDefined();
    expect(q(page, '.task-sidebar .empty-sidebar')!.textContent).toBe('無法讀取專案。');
  });

  it('while the projects could not be read New task stays enabled and nothing says to add a project first', async () => {
    const base = tauri.invoke.getMockImplementation();
    tauri.invoke.mockImplementation(async (command: string, args?: Record<string, unknown>) => {
      if (command === 'projects_list') throw { code: 'internal', message: 'store down' };
      return base?.(command, args);
    });
    const page = await render();
    expect(q(page, '[role="alert"]')?.textContent).toContain('store down');
    const newTask = button(page, 'New task') as HTMLButtonElement;
    expect(newTask.disabled).toBe(false);
    expect(page.textContent).not.toContain('Add a project first');
    expect(page.textContent).not.toContain('No project yet.');
  });

  it('"Add project" from the form: Escape closes only the add dialog, focus returns to the form button, Escape then closes the form', async () => {
    data = { projects: [project('p1', 'Alpha repo')], tasks: [] };
    const page = await render();
    await click(button(page, 'New task'));
    data = { projects: [], tasks: [] };
    await act(async () => { tauri.storeChanged!({ payload: { head_seq: 50 } }); });
    await flush();
    const form = q(page, '[role="dialog"]')!;
    expect(form.querySelector('#create-task-project')).toBeNull();
    await click([...form.querySelectorAll<HTMLButtonElement>('button')].find(b => b.textContent === 'Add project'));
    const add = q(page, '[role="dialog"][aria-labelledby="add-project-title"]')!;
    await escape(add);
    await act(async () => { await new Promise(r => setTimeout(r, 5)); });
    expect(q(page, '[role="dialog"][aria-labelledby="add-project-title"]')).toBeNull();
    expect(q(page, '[role="dialog"][aria-labelledby="create-task-title"]')).not.toBeNull();
    expect(document.activeElement!.textContent).toBe('Add project');
    await escape(document.activeElement);
    expect(q(page, '[role="dialog"]')).toBeNull();
  });

  it('shows the empty state with a "Create your first task" button for a project with no task', async () => {
    data.tasks = data.tasks.filter(t => t.project_id !== 'p2');
    const page = await render();
    expect(q(page, '.empty-main')!.textContent).not.toContain('Create your first task');
    await click(button(page, 'Beta repo'));
    expect(q(page, '.empty-main')!.textContent).toContain('This project has no tasks yet.');
    await click(button(page, 'Create your first task'));
    expect(formSelect(page, 'project').value).toBe('p2');
  });

  it('switching tasks leaves exactly one TaskActions, acting on the selected task, with no duplicate key', async () => {
    const errors = vi.spyOn(console, 'error').mockImplementation(() => undefined);
    const page = await render();
    for (const title of ['Fix login', 'Add tests', 'Crashed one', 'Fix login']) await click(sidebarTask(page, title));
    expect(page.querySelectorAll('.task-actions')).toHaveLength(1);
    await click(button(page, 'Pause'));
    await click(button(page, 'Cancel task'));
    expect(calls('task_pause')).toEqual([['task_pause', { taskId: 't1' }]]);
    expect(calls('task_cancel')).toEqual([['task_cancel', { taskId: 't1' }]]);
    expect(errors.mock.calls.map(c => String(c[0]) + String(c[1] ?? ''))).not.toEqual(expect.arrayContaining([expect.stringMatching(/same key|duplicate key|unique "key"/i)]));
    expect(errors.mock.calls.filter(c => /key/i.test(String(c[0])))).toHaveLength(0);
    errors.mockRestore();
  });

  it('the inbox is not worded as a preview and says that nothing waits', async () => {
    const page = await render();
    await click(button(page, EMPTY_BELL));
    const text = q(page, INBOX)!.textContent ?? '';
    for (const key of ['monitor.explainer', 'monitor.empty', 'monitor.footer', 'monitor.subheading'] as const) expect(text, key).not.toContain(t('en-US', key));
    expect(text).not.toContain('SESSION SENTINEL');
    expect(text).toContain(t('en-US', 'inbox.empty'));
  });

  it('a failed task moves to Done once it is selected', async () => {
    data.tasks = [...data.tasks, task('t5', 'p1', 'failed', 'Broke')];
    const page = await render();
    const inGroup = (group: string) => [...page.querySelectorAll(`[data-task-group="${group}"] .session-item`)].some(b => b.textContent?.includes('Broke'));
    expect(inGroup('needs_you')).toBe(true);
    await click(sidebarTask(page, 'Broke'));
    expect(inGroup('done')).toBe(true);
    expect(inGroup('needs_you')).toBe(false);
  });

  it('retries a failing read once and then leaves it to the store-changed fallback', async () => {
    const base = tauri.invoke.getMockImplementation()!;
    tauri.invoke.mockImplementation(async (c: string, a?: Record<string, unknown>) => {
      if (c === 'tasks_list') throw { code: 'starting', message: 'starting' };
      return base(c, a);
    });
    const page = await render();
    expect(page.querySelector('[role="alert"]')).not.toBeNull();
    await act(async () => { await new Promise(r => setTimeout(r, RETRY_MS + 300)); });
    const afterRetry = calls('tasks_list').length;
    expect(afterRetry).toBeLessThanOrEqual(4);
    await act(async () => { await new Promise(r => setTimeout(r, RETRY_MS + 300)); });
    expect(calls('tasks_list').length).toBe(afterRetry);
  });

  it('applies a newer response over a slower older one, and an older one that arrives first', async () => {
    const base = tauri.invoke.getMockImplementation()!;
    const pending: Array<(tasks: TaskView[]) => void> = [];
    tauri.invoke.mockImplementation(async (c: string, a?: Record<string, unknown>) =>
      c === 'tasks_list' ? new Promise<TaskView[]>(resolve => pending.push(resolve)) : base(c, a));
    const page = await render();
    pending.splice(0).forEach(resolve => resolve(data.tasks));
    await flush();
    const fire = async (head: number) => { await act(async () => { tauri.storeChanged!({ payload: { head_seq: head } }); }); await flush(); };
    await fire(1);
    await fire(2);
    expect(pending).toHaveLength(2);
    pending[0]!([...data.tasks, task('s1', 'p1', 'queued', 'Stale A')]);
    await flush();
    expect(sidebarTask(page, 'Stale A')).toBeDefined();
    pending[1]!([...data.tasks, task('s2', 'p1', 'queued', 'Fresh B')]);
    await flush();
    expect(sidebarTask(page, 'Fresh B')).toBeDefined();
    expect(sidebarTask(page, 'Stale A')).toBeUndefined();
    await fire(3);
    await fire(4);
    pending[3]!([...data.tasks, task('s4', 'p1', 'queued', 'Fresh D')]);
    await flush();
    pending[2]!([...data.tasks, task('s3', 'p1', 'queued', 'Stale C')]);
    await flush();
    expect(sidebarTask(page, 'Fresh D')).toBeDefined();
    expect(sidebarTask(page, 'Stale C')).toBeUndefined();
  });

  it('Escape in the Add project dialog opened from Settings closes only the dialog', async () => {
    const page = await render();
    await click(button(page, 'Manage projects'));
    const settings = q(page, '[data-settings-view]')!;
    await click([...settings.querySelectorAll<HTMLButtonElement>('button')].find(b => b.textContent === 'Add project'));
    const dialog = q(page, '[role="dialog"][aria-labelledby="add-project-title"]')!;
    await act(async () => { dialog.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true })); });
    expect(q(page, '[role="dialog"][aria-labelledby="add-project-title"]')).toBeNull();
    expect(q(page, '[data-settings-view]')).not.toBeNull();
  });

  it('loads the lists under React.StrictMode (effects run twice in development)', async () => {
    const page = await render(true);
    expect(sidebarTask(page, 'Fix login')).toBeDefined();
    expect(page.textContent).not.toContain('Reading projects and tasks');
  });

  it('retries a read that failed at startup, within RETRY_MS, and then loads', async () => {
    tauri.hang = true;
    const base = tauri.invoke.getMockImplementation()!;
    let attempts = 0;
    tauri.invoke.mockImplementation(async (c: string, a?: Record<string, unknown>) => {
      if (c === 'tasks_list' && attempts++ === 0) throw { code: 'starting', message: 'starting' };
      return base(c, a);
    });
    const page = await render();
    expect(sidebarTask(page, 'Fix login')).toBeUndefined();
    expect(calls('tasks_list')).toHaveLength(1);
    await act(async () => { await new Promise(r => setTimeout(r, RETRY_MS + 300)); });
    expect(calls('tasks_list')).toHaveLength(2);
    expect(sidebarTask(page, 'Fix login')).toBeDefined();
  });

  it('after a success the next failure is retried again (fail, succeed, fail, retry)', async () => {
    tauri.hang = true;
    const base = tauri.invoke.getMockImplementation()!;
    let attempts = 0;
    tauri.invoke.mockImplementation(async (c: string, a?: Record<string, unknown>) => {
      if (c === 'tasks_list') {
        const n = ++attempts;
        if (n === 1 || n === 3) throw { code: 'starting', message: 'starting' };
      }
      return base(c, a);
    });
    const page = await render();
    await act(async () => { await new Promise(r => setTimeout(r, RETRY_MS + 300)); });
    expect(sidebarTask(page, 'Fix login')).toBeDefined();
    data.tasks = [...data.tasks, task('t9', 'p1', 'queued', 'Late task')];
    await act(async () => { tauri.storeChanged!({ payload: { head_seq: 5 } }); });
    await flush();
    expect(sidebarTask(page, 'Late task')).toBeUndefined();
    await act(async () => { await new Promise(r => setTimeout(r, RETRY_MS + 300)); });
    expect(attempts).toBe(4);
    expect(sidebarTask(page, 'Late task')).toBeDefined();
  });

  it('a task in review opens Findings by itself, also with the Inspector closed, and reads that task\'s review', async () => {
    data.tasks = [...data.tasks, task('t6', 'p1', 'review', 'Reviewing')];
    const page = await render();
    await click(sidebarTask(page, 'Fix login'));
    expect(q(page, '.findings-panel')).toBeNull();
    expect(calls('review_findings')).toHaveLength(0);
    await click(button(page, 'Toggle details'));
    expect(q(page, '.inspector')).toBeNull();
    await click(sidebarTask(page, 'Reviewing'));
    expect(q(page, '.task-actions')).not.toBeNull();
    expect([...page.querySelectorAll('[role="tab"]')].map(t => t.textContent)).toEqual(['Changes', 'Checks', 'Acceptance', 'Findings']);
    expect(q(page, '[role="tab"][aria-selected="true"]')?.textContent).toBe('Findings');
    expect(q(page, '.inspector .findings-panel')?.textContent).toContain('No review yet');
    expect(calls('review_findings')[0]).toEqual(['review_findings', { taskId: 't6' }]);
  });

  it('a task entering review switches the open Inspector to Findings; other states keep the chosen tab', async () => {
    const page = await render();
    await click(sidebarTask(page, 'Fix login'));
    await click(button(page, 'Checks'));
    expect(q(page, '[role="tab"][aria-selected="true"]')?.textContent).toBe('Checks');
    data.tasks = data.tasks.map(t => t.task_id === 't1' ? { ...t, state: 'review' as const } : t);
    await click(button(page, 'Pause'));
    await flush();
    expect(q(page, '[role="tab"][aria-selected="true"]')?.textContent).toBe('Findings');
    await click(button(page, 'Changes'));
    await click(button(page, 'Pause'));
    await flush();
    expect(q(page, '[role="tab"][aria-selected="true"]')?.textContent).toBe('Changes');
  });

  it('"Review results" brings the findings back from another tab and from a closed Inspector, only in review', async () => {
    data.tasks = [...data.tasks, task('t6', 'p1', 'review', 'Reviewing')];
    const page = await render();
    const tab = () => q(page, '[role="tab"][aria-selected="true"]')?.textContent;
    await click(sidebarTask(page, 'Fix login'));
    expect(button(page, 'Review results')).toBeUndefined();
    await click(sidebarTask(page, 'Reviewing'));
    for (const other of ['Changes', 'Checks']) {
      await click(button(page, other));
      expect(tab()).toBe(other);
      await click(button(page, 'Review results'));
      expect(tab()).toBe('Findings');
    }
    await click(button(page, 'Changes'));
    await click(button(page, 'Toggle details'));
    expect(q(page, '.inspector')).toBeNull();
    await click(button(page, 'Review results'));
    expect(q(page, '.inspector .findings-panel')).not.toBeNull();
  });

  it('"Proceed to PR" takes a reviewed task to the pull request panel', async () => {
    data.tasks = [task('t6', 'p1', 'review', 'Reviewing')];
    const base = tauri.invoke.getMockImplementation();
    tauri.invoke.mockImplementation(async (command: string, args?: Record<string, unknown>) => {
      if (command === 'review_findings') return { verdict: { ...findingsFixture.view.verdict, verdict: 'mergeable', blocking: [] }, reviewer: null, failure: null };
      if (command === 'review_proceed_to_pr') { data.tasks = [task('t6', 'p1', 'pr', 'Reviewing')]; return undefined; }
      return base?.(command, args);
    });
    const page = await render();
    await click(sidebarTask(page, 'Reviewing'));
    expect(q(page, '.pr-phase-panel')).toBeNull();
    await click(button(page, 'Proceed to PR'));
    await click(button(page, 'Go to the PR step'));
    await flush();
    expect(calls('review_proceed_to_pr').map(c => c[1])).toEqual([{ taskId: 't6', acknowledgedIds: [] }]);
    expect(q(page, '.pr-phase-panel')?.textContent).toContain('1. Push the branch');
    expect(button(page, 'Review results')).toBeUndefined();
  });

  it('every state of the PR part has a way out, also for a window that has just started', async () => {
    const lost = { ...PR_VIEW, open_operations: [operation('git_push', 'outcome_unknown')] };
    const outside = { ...PR_VIEW, phase: { kind: 'outside' as const } };
    const inCi = [...CI_STATUSES.map(s => ciView(s)), ...GREEN_NOT_ACCEPTABLE, ciView({ kind: 'no_checks' }, { ci_watch: 'stopped' })];
    const stopped = (phase: 'pr' | 'ci') => ({ interruption: { reason: 'host_crashed' as const, phase } });
    const cases: Array<[TaskView['state'], PrCiStatusView, string[], Partial<TaskView>?]> = [
      ['pr', PR_VIEW, ['Push branch', 'Pause', 'Cancel task']],
      ['pr', { ...PR_VIEW, can_give_up: true }, ['Push branch', 'Give up', 'Cancel task']],
      ['pr', { ...PR_VIEW, pushed_sha: PUSHED_SHA }, ['Preview', 'Cancel task']],
      ['pr', { ...PR_VIEW, pushed_sha: PUSHED_SHA, pull_request: PULL_REQUEST, phase: { kind: 'pr', blockers: BLOCKERS } }, ['Check again', 'Cancel task']],
      ['pr', lost, ['Check result', 'Cancel task']],
      ['awaiting_approval', PR_VIEW, ['Pause', 'Cancel task']],
      ...inCi.map((view): (typeof cases)[number] => ['ci', view, ['Check again', 'Pause', 'Cancel task']]),
      ...(['pr', 'ci'] as const).flatMap((phase): typeof cases => [
        ['interrupted', { ...outside, open_operations: lost.open_operations }, ['Check result', 'Resume task', 'Cancel task'], stopped(phase)],
        ['interrupted', outside, ['Resume task', 'Cancel task'], stopped(phase)],
      ]),
      ['cancelled', { ...outside, open_operations: lost.open_operations }, ['Check result']],
      ...['operation_failed', 'abandoned_by_user'].map((code): (typeof cases)[number] =>
        ['failed', { ...outside, open_operations: lost.open_operations }, ['Check result'], { failure: { code } }]),
      ['failed', outside, ['Retry task'], { failure: { code: 'operation_failed' } }],
    ];
    let shown: PrCiStatusView = PR_VIEW;
    const base = tauri.invoke.getMockImplementation();
    tauri.invoke.mockImplementation(async (command: string, args?: Record<string, unknown>) =>
      command === 'task_pr_status' ? shown : base?.(command, args));
    for (const [n, [state, view, exits, extra]] of cases.entries()) {
      shown = view;
      data.tasks = [{ ...task(`x${n}`, 'p1', state, `Case ${n}`), ...extra }];
      const page = await render();
      const name = `${n} ${state} ${JSON.stringify(view.phase)}`;
      await click(sidebarTask(page, `Case ${n}`));
      for (const exit of exits) expect(button(page, exit)?.disabled, `${name}: ${exit}`).toBe(false);
      if (state === 'ci') expect(page.querySelector<HTMLTextAreaElement>('.pr-phase-panel .review-send-back textarea')?.readOnly, name).toBe(false);
      if (state === 'awaiting_approval') expect(q(page, '[data-testid="approvals"]')?.dataset.task).toBe(`x${n}`);
      act(() => root?.unmount());
      container!.remove();
    }
  });

  it('a half-written send-back note survives switching tabs and closing the Inspector', async () => {
    data.tasks = [...data.tasks, task('t6', 'p1', 'review', 'Reviewing')];
    const page = await render();
    await click(sidebarTask(page, 'Reviewing'));
    const note = () => q(page, '.findings-panel textarea') as HTMLTextAreaElement;
    const set = Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!;
    await act(async () => { set.call(note(), 'half written'); note().dispatchEvent(new Event('input', { bubbles: true })); });
    await click(button(page, 'Changes'));
    await click(button(page, 'Findings'));
    expect(note().value).toBe('half written');
    await click(button(page, 'Toggle details'));
    expect(q(page, '.inspector')).toBeNull();
    await click(button(page, 'Toggle details'));
    await click(button(page, 'Findings'));
    expect(note().value).toBe('half written');
  });

  it('a sent note is not offered again after a tab switch, and the next stay in review can send one', async () => {
    data.tasks = [...data.tasks, task('t6', 'p1', 'review', 'Reviewing')];
    const page = await render();
    await click(sidebarTask(page, 'Reviewing'));
    const note = () => q(page, '.findings-panel textarea') as HTMLTextAreaElement;
    const set = Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!;
    const type = (text: string) => act(async () => { set.call(note(), text); note().dispatchEvent(new Event('input', { bubbles: true })); });
    const moveTo = async (state: 'running' | 'review') => {
      data.tasks = data.tasks.map(t => t.task_id === 't6' ? { ...t, state } : t);
      await click(button(page, 'Pause')); // reads the list again
      await flush();
    };
    await type('please fix');
    await click(button(page, 'Send back'));
    await click(button(page, 'Changes'));
    await click(button(page, 'Findings'));
    await flush();
    expect(note().value).toBe('');
    await type('again');
    expect((button(page, 'Send back') as HTMLButtonElement).disabled).toBe(true);
    await type('');
    expect(calls('review_send_back')).toEqual([['review_send_back', { taskId: 't6', note: 'please fix' }]]);
    // The panel is not mounted while the task runs and comes back.
    await click(button(page, 'Changes'));
    await moveTo('running');
    expect(q(page, '.findings-panel')).toBeNull();
    await moveTo('review');
    await type('second round');
    expect((button(page, 'Send back') as HTMLButtonElement).disabled).toBe(false);
  });

  it('canDefine is true only in queued, preparing and running', async () => {
    data.tasks = TASK_STATES.map(state => ({
      ...task(`s-${state}`, 'p1', state, `[${state}]`),
      interruption: state === 'interrupted' ? { reason: 'process_crashed' as const, phase: 'running' as const } : null,
    }));
    const page = await render();
    await click(sidebarTask(page, `[${TASK_STATES[0]}]`));
    await click(button(page, 'Acceptance'));
    for (const state of TASK_STATES) {
      await click(sidebarTask(page, `[${state}]`));
      await click(button(page, 'Acceptance')); // `review` switches to Findings by itself
      expect(q(page, '[data-testid="acceptance"]')!.dataset.canDefine, state).toBe(['queued', 'preparing', 'running'].includes(state) ? 'true' : 'false');
      expect(q(page, '[data-testid="acceptance"]')!.dataset.taskState).toBe(state);
    }
  });

  it('the pull request panel is there for pr and ci, and through the approval of a push', async () => {
    data.tasks = [task('t1', 'p1', 'pr', 'In PR'), task('t2', 'p1', 'ci', 'In CI')];
    const page = await render();
    await click(sidebarTask(page, 'In PR'));
    const panel = q(page, '.pr-phase-panel');
    expect(panel?.textContent).toContain('1. Push the branch');
    expect(panel!.compareDocumentPosition(q(page, '[data-testid="approvals"]')!) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
    data.tasks = [task('t1', 'p1', 'awaiting_approval', 'In PR'), data.tasks[1]!];
    await act(async () => { tauri.storeListeners.forEach(l => l({ payload: { head_seq: 5 } })); });
    await flush();
    expect(q(page, '.pr-phase-panel')).toBe(panel);
    expect(panel!.textContent).toContain('Waiting for your approval below.');
    await click(sidebarTask(page, 'In CI'));
    expect(q(page, '.pr-phase-panel')!.textContent).toContain('CI is running.');
    expect(new Set(calls('task_pr_status').map(c => c[1].taskId))).toEqual(new Set(['t1', 't2']));
  });

  it('a task outside pr and ci shows no pull request panel, and only an ended one is asked for its pull request or an unknown outcome', async () => {
    const states = TASK_STATES.filter(state => state !== 'pr' && state !== 'ci');
    data.tasks = states.map(state => ({
      ...task(`s-${state}`, 'p1', state, `[${state}]`),
      interruption: state === 'interrupted' ? { reason: 'process_crashed' as const, phase: 'running' as const } : null,
    }));
    const page = await render();
    for (const state of states) {
      await click(sidebarTask(page, `[${state}]`));
      expect(q(page, 'h1')!.textContent).toBe(`[${state}]`);
      expect(q(page, '.pr-phase-panel'), state).toBeNull();
    }
    expect(new Set(calls('task_pr_status').map(c => c[1].taskId))).toEqual(new Set(['s-completed', 's-cancelled']));
  });

  it('a failed action on one task does not leave its error on the next task', async () => {
    const base = tauri.invoke.getMockImplementation()!;
    tauri.invoke.mockImplementation(async (c: string, a?: Record<string, unknown>) => {
      if (c === 'task_pause') throw { code: 'internal', message: 'boom' };
      return base(c, a);
    });
    const page = await render();
    await click(sidebarTask(page, 'Fix login'));
    await click(button(page, 'Pause'));
    expect(q(page, '.task-actions [role="alert"]')).not.toBeNull();
    await click(sidebarTask(page, 'Add tests'));
    expect(q(page, '.task-actions')).not.toBeNull();
    expect(q(page, '.task-actions [role="alert"]')).toBeNull();
  });

  it('after switching project, no TaskActions, notice or Inspector tab is left for a task that is not shown', async () => {
    const page = await render();
    await click(sidebarTask(page, 'Crashed one'));
    expect(q(page, '.interrupted-notice')).not.toBeNull();
    await click(sidebarTask(page, 'Fix login'));
    expect(q(page, '.task-actions')).not.toBeNull();
    expect(page.querySelectorAll('[role="tab"]').length).toBeGreaterThan(0);
    await click(button(page, 'Beta repo'));
    expect(q(page, '.task-actions')).toBeNull();
    expect(q(page, '.interrupted-notice')).toBeNull();
    expect(page.querySelectorAll('[role="tab"]')).toHaveLength(0);
    expect(q(page, '[data-testid="approvals"]')).toBeNull();
  });

  it('a pause on task A that rejects after switching to task B shows no alert on B and does not unlock B', async () => {
    let reject!: (reason: unknown) => void;
    const pending = new Promise<void>((_, r) => { reject = r; });
    const base = tauri.invoke.getMockImplementation()!;
    tauri.invoke.mockImplementation(async (c: string, a?: Record<string, unknown>) => {
      if (c === 'task_pause' && a?.taskId === 't1') return pending;
      return base(c, a);
    });
    const page = await render();
    await click(sidebarTask(page, 'Fix login'));
    await click(button(page, 'Pause'));
    expect(calls('task_pause')).toEqual([['task_pause', { taskId: 't1' }]]);
    await click(sidebarTask(page, 'Add tests'));
    const pauseB = button(page, 'Pause') as HTMLButtonElement;
    expect(pauseB.disabled).toBe(false);
    await act(async () => { reject({ code: 'internal', message: 'late boom' }); });
    await flush();
    expect(q(page, '.task-actions [role="alert"]')).toBeNull();
    expect((button(page, 'Pause') as HTMLButtonElement).disabled).toBe(false);
    await click(button(page, 'Pause'));
    expect(calls('task_pause')).toEqual([['task_pause', { taskId: 't1' }], ['task_pause', { taskId: 't2' }]]);
  });
});

describe('P8-6b follow-up: switching tasks leaves nothing of the old composer (Tauri mode)', () => {
  const session = (taskId: string) => ({ session_id: `ses-${taskId}`, role: 'primary', state: 'active', adapter_id: 'claude', live: true });
  const stopHint = 'The agent has not stopped yet. Pause the task to end the agent process.';
  const area = (page: HTMLElement) => q(page, 'form.composer textarea') as HTMLTextAreaElement;
  const stopButton = (page: HTMLElement) => [...page.querySelectorAll<HTMLButtonElement>('form.composer button')].find(b => b.textContent?.trim() === 'Stop');

  it('the draft and the Stop timer of the old task do not follow to the new one, and Stop reaches only the new task', async () => {
    data.tasks = [...data.tasks, task('t5', 'p1', 'running', 'Second runner')];
    const base = tauri.invoke.getMockImplementation()!;
    tauri.invoke.mockImplementation(async (command: string, args?: Record<string, unknown>) => {
      if (command === 'task_sessions') return [session(String(args?.taskId))];
      return base(command, args);
    });
    const page = await render();
    await click(sidebarTask(page, 'Fix login'));
    expect(area(page)).toBeTruthy();
    await act(async () => {
      Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!.call(area(page), 'draft for the old task');
      area(page).dispatchEvent(new Event('input', { bubbles: true }));
    });
    expect(area(page).value).toBe('draft for the old task');
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] });
    try {
      await act(async () => { stopButton(page)!.click(); });
      await act(async () => { await vi.advanceTimersByTimeAsync(4_000); });
      await act(async () => { sidebarTask(page, 'Second runner')!.click(); });
      await act(async () => { await vi.advanceTimersByTimeAsync(50); });
      expect(q(page, 'h1')?.textContent).toBe('Second runner');
      expect(area(page).value).toBe('');
      await act(async () => { await vi.advanceTimersByTimeAsync(10_000); });
      expect(page.textContent).not.toContain(stopHint);
      await act(async () => { stopButton(page)!.click(); });
      expect(calls('task_stop_turn')).toEqual([['task_stop_turn', { taskId: 't1' }], ['task_stop_turn', { taskId: 't5' }]]);
      await act(async () => { await vi.advanceTimersByTimeAsync(9_999); });
      expect(page.textContent).not.toContain(stopHint);
    } finally {
      vi.useRealTimers();
    }
  });
});

describe('P8-5b PR 1: Done, commit dialog, Re-run checks (Tauri mode)', () => {
  const summaryOf = (dirty: boolean) => ({
    status: { upstream: { kind: 'no_remote' }, staged: dirty ? 1 : 0, unstaged: 0, untracked: 0, conflicted: 0, ignored: 0, ignored_capped: false },
    changes: { files: dirty ? [{ path: 'src/a.ts', kind: 'modified', added: 1, removed: 0, binary: false, sensitive: false }] : [], files_capped: false, added: 0, removed: 0 },
  });
  let dirty: boolean;
  let sessionState: string;
  let doneHandler: (args: Record<string, unknown>) => unknown;
  let summaryHandler: (args: Record<string, unknown>) => unknown;
  const isInert = (el: Element | null) => { for (let n: Element | null = el; n; n = n.parentElement) if ((n as HTMLElement).inert === true) return true; return false; };
  const heading = (page: HTMLElement) => q(page, '.session-content h1')?.textContent;
  const dialog = (page: HTMLElement) => q(page, '[role="dialog"][aria-labelledby="commit-dialog-title"]');
  const dialogButton = (page: HTMLElement, label: string) => [...dialog(page)!.querySelectorAll<HTMLButtonElement>('button')].find(b => b.textContent === label)!;
  const typeMessage = async (page: HTMLElement, value: string) => {
    const area = q(page, '#commit-dialog-message') as HTMLTextAreaElement;
    await act(async () => {
      Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!.call(area, value);
      area.dispatchEvent(new Event('input', { bubbles: true }));
    });
  };
  const escape = async (el: Element | null) => { await act(async () => { el!.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true })); }); };

  beforeEach(() => {
    dirty = false;
    sessionState = 'idle';
    commitStub.on = false;
    commitStub.props = [];
    doneHandler = () => undefined;
    summaryHandler = () => summaryOf(dirty);
    const base = tauri.invoke.getMockImplementation()!;
    tauri.invoke.mockImplementation(async (c: string, a?: Record<string, unknown>) => {
      if (c === 'task_sessions') return [{ session_id: 's1', role: 'primary', state: sessionState, adapter_id: 'claude', live: true }];
      if (c === 'changes_summary') return summaryHandler(a ?? {});
      if (c === 'task_done') return doneHandler(a ?? {});
      return base(c, a);
    });
  });

  it('"Done — run checks" on a clean worktree calls task_done with no message and opens no dialog', async () => {
    const page = await render();
    await click(sidebarTask(page, 'Fix login'));
    await click(button(page, 'Done — run checks'));
    expect(calls('task_done')).toEqual([['task_done', { taskId: 't1', commitMessage: null }]]);
    expect(dialog(page)).toBeNull();
  });

  it('on a dirty worktree it opens CommitDialog first and sends nothing; the commit sends exactly the typed text', async () => {
    dirty = true;
    const page = await render();
    await click(sidebarTask(page, 'Fix login'));
    await click(button(page, 'Done — run checks'));
    expect(calls('task_done')).toEqual([]);
    expect(dialog(page)).not.toBeNull();
    expect(dialog(page)!.textContent).toContain('src/a.ts');
    const text = '  fix: login\n\nbody  \n';
    await typeMessage(page, text);
    const listsBefore = calls('tasks_list').length;
    await click(dialogButton(page, 'Commit and run checks'));
    expect(calls('task_done')).toEqual([['task_done', { taskId: 't1', commitMessage: text }]]);
    expect(dialog(page)).toBeNull();
    expect(calls('tasks_list').length).toBeGreaterThan(listsBefore);
    expect(isInert(button(page, 'New task') ?? null)).toBe(false);
  });

  it('does not call task_done(task, null) when the summary cannot be read', async () => {
    summaryHandler = () => { throw { code: 'git_failed', message: 'status failed' }; };
    const page = await render();
    await click(sidebarTask(page, 'Fix login'));
    await click(button(page, 'Done — run checks'));
    expect(calls('task_done')).toEqual([]);
    expect(dialog(page)).toBeNull();
    expect(q(page, '.task-done-actions [role="alert"]')).not.toBeNull();
  });

  it('while the commit runs: one task_done, Escape and Cancel do nothing, everything behind is inert', async () => {
    dirty = true;
    let release: () => void = () => undefined;
    doneHandler = () => new Promise<void>(resolve => { release = resolve; });
    const page = await render();
    await click(sidebarTask(page, 'Fix login'));
    const done = button(page, 'Done — run checks')!;
    await click(done);
    await typeMessage(page, 'fix: slow');
    await click(dialogButton(page, 'Commit and run checks'));
    await escape(q(page, '#commit-dialog-message'));
    await escape(dialog(page));
    await click(dialogButton(page, 'Cancel'));
    await click(dialogButton(page, 'Committing…'));
    expect(dialog(page)).not.toBeNull();
    for (const el of [done, button(page, 'New task'), sidebarTask(page, 'Add tests'), button(page, 'Toggle details')]) {
      expect(isInert(el ?? null)).toBe(true);
      await click(el);
    }
    expect(calls('task_done')).toHaveLength(1);
    expect(dialog(page)).not.toBeNull();
    await act(async () => { release(); });
    await flush();
    expect(calls('task_done')).toHaveLength(1);
    expect(dialog(page)).toBeNull();
    expect(isInert(done)).toBe(false);
  });

  it('a failed commit leaves the dialog open with the text and the error', async () => {
    dirty = true;
    doneHandler = () => { throw { code: 'sensitive_files', message: 'raw' }; };
    const page = await render();
    await click(sidebarTask(page, 'Fix login'));
    await click(button(page, 'Done — run checks'));
    await typeMessage(page, ' keep me ');
    await click(dialogButton(page, 'Commit and run checks'));
    expect(dialog(page)).not.toBeNull();
    expect((q(page, '#commit-dialog-message') as HTMLTextAreaElement).value).toBe(' keep me ');
    expect(q(page, '[role="dialog"] [role="alert"]')!.textContent).toBe(t('en-US', 'tasks.error.sensitive_files', { message: 'raw' }));
    await escape(q(page, '#commit-dialog-message'));
    expect(dialog(page)).toBeNull();
  });

  it('a summary read that finishes after switching to another task opens no dialog for it', async () => {
    let release: (value: unknown) => void = () => undefined;
    summaryHandler = () => new Promise(resolve => { release = resolve; });
    const page = await render();
    await click(sidebarTask(page, 'Fix login'));
    await click(button(page, 'Done — run checks'));
    await click(sidebarTask(page, 'Add tests'));
    await act(async () => { release(summaryOf(true)); });
    await flush();
    expect(dialog(page)).toBeNull();
    expect(calls('task_done')).toEqual([]);
    expect(heading(page)).toBe('Add tests');
  });

  it('"Re-run checks" in verifying calls checks_run for the task, and there is no task_rerun_checks', async () => {
    const page = await render();
    await click(sidebarTask(page, 'Add tests'));
    expect(button(page, 'Done — run checks')).toBeUndefined();
    await click(button(page, 'Re-run checks'));
    expect(calls('checks_run')).toEqual([['checks_run', { taskId: 't2' }]]);
    expect(tauri.invoke.mock.calls.some(c => c[0] === 'task_rerun_checks' || c[0] === 'task_commit_draft')).toBe(false);
  });

  /** Summary reads that stay open until `release(n)` answers them. */
  function pendingSummaries() {
    const waiting: ((value: unknown) => void)[] = [];
    summaryHandler = () => new Promise(resolve => { waiting.push(resolve); });
    return { release: async (n: number, isDirty = true) => { await act(async () => { waiting[n]!(summaryOf(isDirty)); }); await flush(); }, count: () => waiting.length };
  }
  const dialogs = (page: HTMLElement) => page.querySelectorAll('[role="dialog"]');
  const commitTask = (page: HTMLElement) => dialog(page)?.textContent ?? '';

  it('a dirty summary that arrives while New task is open opens no commit dialog: one modal, the form', async () => {
    const page = await render();
    await click(sidebarTask(page, 'Fix login'));
    const summaries = pendingSummaries();
    await click(button(page, 'Done — run checks'));
    await click(button(page, 'New task'));
    expect(dialogs(page)).toHaveLength(1);
    await summaries.release(0);
    expect(dialog(page)).toBeNull();
    expect(dialogs(page)).toHaveLength(1);
    expect(q(page, '[role="dialog"][aria-labelledby="create-task-title"]')).not.toBeNull();
    expect(calls('task_done')).toEqual([]);
  });

  /** The update bar is up (the automatic check found a newer version). */
  async function withUpdateBar() {
    const base = tauri.invoke.getMockImplementation()!;
    tauri.invoke.mockImplementation(async (c: string, a?: Record<string, unknown>) => {
      if (c === 'update_settings_get') return { update_auto_check: true };
      if (c === 'update_check') return { current: '0.1.0-alpha.0', latest: '0.1.0-alpha.1', tag: 'v0.1.0-alpha.1', available: true };
      return base(c, a);
    });
    const page = await render();
    for (let i = 0; i < 100 && q(page, '[data-update-banner]') === null; i++) await act(async () => { await new Promise(r => setTimeout(r, 50)); });
    expect(q(page, '[data-update-banner]')).not.toBeNull();
    return page;
  }
  const updateButton = (page: HTMLElement) => button(page, 'Update') as HTMLButtonElement;

  it('a dirty summary that arrives while the update dialog is open opens no commit dialog', async () => {
    const summaries = pendingSummaries();
    const page = await withUpdateBar();
    await click(sidebarTask(page, 'Fix login'));
    await click(button(page, 'Done — run checks'));
    await click(updateButton(page));
    expect(q(page, '[data-update-dialog]')).not.toBeNull();
    await summaries.release(0);
    expect(q(page, '[data-commit-dialog]')).toBeNull();
    expect(dialog(page)).toBeNull();
    expect(q(page, '[data-update-dialog]')).not.toBeNull();
    expect(calls('task_done')).toEqual([]);
  });

  it('the bar\'s Update is disabled while the commit dialog is open', async () => {
    dirty = true;
    const page = await withUpdateBar();
    await click(sidebarTask(page, 'Fix login'));
    expect(updateButton(page).disabled).toBe(false);
    await click(button(page, 'Done — run checks'));
    await flush();
    expect(q(page, '[data-commit-dialog]')).not.toBeNull();
    expect(updateButton(page).disabled).toBe(true);
  });

  it('the bar\'s Update is disabled while the Add project dialog is open, and Add project does not open over the update dialog', async () => {
    const page = await withUpdateBar();
    expect(updateButton(page).disabled).toBe(false);
    await click(button(page, 'Add project'));
    expect(q(page, '[role="dialog"][aria-labelledby="add-project-title"]')).not.toBeNull();
    expect(updateButton(page).disabled).toBe(true);
    await escape(q(page, '[role="dialog"]'));
    expect(q(page, '[role="dialog"]')).toBeNull();
    await click(updateButton(page));
    expect(q(page, '[data-update-dialog]')).not.toBeNull();
    await click(button(page, 'Add project'));
    expect(dialogs(page)).toHaveLength(1);
  });

  it('a dirty summary that arrives while Settings is open opens no commit dialog on top of it', async () => {
    const page = await render();
    await click(sidebarTask(page, 'Fix login'));
    const summaries = pendingSummaries();
    await click(button(page, 'Done — run checks'));
    await click([...page.querySelectorAll<HTMLButtonElement>('.sidebar-bottom button')][0]);
    expect(q(page, '#settings-section-title')).not.toBeNull();
    await summaries.release(0);
    expect(dialog(page)).toBeNull();
    expect(q(page, '#settings-section-title')).not.toBeNull();
  });

  describe('the tier dialog opened from the sidebar', () => {
    let finishSave: () => void;
    const review = (page: HTMLElement) => q(page, '.task-sidebar [data-tier-upgrade] button');
    const tierDialog = (page: HTMLElement) => q(page, '[role="dialog"][aria-labelledby="policy-tier-title"]');

    beforeEach(() => {
      const base = tauri.invoke.getMockImplementation()!;
      tauri.invoke.mockImplementation(async (c: string, a?: Record<string, unknown>) => {
        if (c === 'project_tier_assess') return tierFixture.view;
        if (c === 'project_tier_set') return new Promise(resolve => { finishSave = () => resolve(3); });
        return base(c, a);
      });
    });

    it('keeps a dirty summary that arrives meanwhile from opening the commit dialog; Done works again afterwards', async () => {
      const page = await render();
      await click(sidebarTask(page, 'Fix login'));
      const summaries = pendingSummaries();
      await click(button(page, 'Done — run checks'));
      await click(review(page));
      expect(tierDialog(page)).not.toBeNull();
      await summaries.release(0);
      expect(dialogs(page)).toHaveLength(1);
      expect(tierDialog(page)).not.toBeNull();
      expect(calls('task_done')).toEqual([]);
      await escape(tierDialog(page));
      expect(dialogs(page)).toHaveLength(0);
      await click(button(page, 'Done — run checks'));
      await summaries.release(1);
      expect(dialog(page)).not.toBeNull();
    });

    it('a dirty summary that arrives while the tier is being saved leaves no inert page behind', async () => {
      const page = await render();
      await click(sidebarTask(page, 'Fix login'));
      const summaries = pendingSummaries();
      await click(button(page, 'Done — run checks'));
      await click(review(page));
      await click(button(page, 'Save tier'));
      await summaries.release(0);
      await act(async () => { finishSave(); });
      await flush();
      if (dialog(page)) await escape(dialog(page));
      await flush();
      expect(dialogs(page)).toHaveLength(0);
      for (const child of q(page, '.app-shell')!.children) expect((child as HTMLElement).inert === true, child.className).toBe(false);
    });

    it('does not open over the commit dialog or the update dialog, and neither of the other sidebar dialogs opens over it', async () => {
      dirty = true;
      const page = await withUpdateBar();
      await click(sidebarTask(page, 'Fix login'));
      await click(button(page, 'Done — run checks'));
      expect(dialog(page)).not.toBeNull();
      await click(review(page));
      expect(dialogs(page)).toHaveLength(1);
      expect(tierDialog(page)).toBeNull();
      await escape(dialog(page));

      await click(review(page));
      expect(tierDialog(page)).not.toBeNull();
      expect(updateButton(page).disabled).toBe(true);
      await click(button(page, 'New task'));
      await click(button(page, 'Add project'));
      expect(dialogs(page)).toHaveLength(1);
      await escape(tierDialog(page));

      await click(updateButton(page));
      expect(q(page, '[data-update-dialog]')).not.toBeNull();
      await click(review(page));
      expect(tierDialog(page)).toBeNull();
    });
  });

  it('a dirty summary that arrives while New task is sending opens no commit dialog, and the later result leaves no dialog bound to the old task', async () => {
    let finish: () => void = () => undefined;
    createTask = args => new Promise<string>(resolve => {
      finish = () => { data.tasks = [...data.tasks, task('t-new', String(args.projectId), 'queued', 'Brand new')]; resolve('t-new'); };
    });
    const page = await render();
    await click(sidebarTask(page, 'Fix login'));
    const summaries = pendingSummaries();
    await click(button(page, 'Done — run checks'));
    await click(button(page, 'New task'));
    const area = q(page, '#create-task-objective') as HTMLTextAreaElement;
    await act(async () => {
      Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!.call(area, 'Slow one');
      area.dispatchEvent(new Event('input', { bubbles: true }));
    });
    await click([...page.querySelectorAll<HTMLButtonElement>('[role="dialog"] button')].find(b => b.textContent === 'Create'));
    expect(calls('task_create')).toHaveLength(1);
    await summaries.release(0);
    expect(dialog(page)).toBeNull();
    expect(dialogs(page)).toHaveLength(1);
    await act(async () => { finish(); });
    await flush();
    expect(heading(page)).toBe('Brand new');
    expect(dialogs(page)).toHaveLength(0);
    expect(calls('task_done')).toEqual([]);
  });

  it('after A → B → A two Done presses leave one commit dialog for the selected task, and the typed text stays', async () => {
    const page = await render();
    await click(sidebarTask(page, 'Fix login'));
    const summaries = pendingSummaries();
    await click(button(page, 'Done — run checks'));
    await click(sidebarTask(page, 'Add tests'));
    await click(sidebarTask(page, 'Fix login'));
    await click(button(page, 'Done — run checks'));
    expect(summaries.count()).toBe(2);
    await summaries.release(1);
    expect(dialogs(page)).toHaveLength(1);
    expect(commitTask(page)).toContain('Fix login');
    expect(heading(page)).toBe('Fix login');
    await typeMessage(page, 'fix: keep this text');
    const textarea = q(page, '#commit-dialog-message');
    await summaries.release(0);
    expect(dialogs(page)).toHaveLength(1);
    expect(q(page, '#commit-dialog-message')).toBe(textarea);
    expect((textarea as HTMLTextAreaElement).value).toBe('fix: keep this text');
  });

  it('a second dirty summary of the same still-mounted task never remounts an open dialog', async () => {
    commitStub.on = true;
    dirty = true;
    const page = await render();
    await click(sidebarTask(page, 'Fix login'));
    await click(button(page, 'Done — run checks'));
    const opened = q(page, '[data-testid="stub-commit"]');
    expect(opened!.getAttribute('data-task')).toBe('t1');
    const done = button(page, 'Done — run checks')!;
    expect(isInert(done)).toBe(true);
    await click(done);
    expect(calls('changes_summary')).toHaveLength(2);
    expect(page.querySelectorAll('[data-testid="stub-commit"]')).toHaveLength(1);
    expect(q(page, '[data-testid="stub-commit"]')).toBe(opened);
  });

  it('a clean summary that arrives after the user switched task sends no task_done', async () => {
    const page = await render();
    await click(sidebarTask(page, 'Fix login'));
    const summaries = pendingSummaries();
    await click(button(page, 'Done — run checks'));
    await click(sidebarTask(page, 'Add tests'));
    await summaries.release(0, false);
    expect(calls('task_done')).toEqual([]);
    expect(heading(page)).toBe('Add tests');
  });

  it('Done needs an idle agent: while it works no summary is read, no dialog opens and the text says why', async () => {
    sessionState = 'active';
    dirty = true;
    const page = await render();
    await click(sidebarTask(page, 'Fix login'));
    await click(button(page, 'Done — run checks'));
    expect(q(page, '.task-done-actions [role="alert"]')!.textContent).toBe(t('en-US', 'tasks.done.agentBusy'));
    expect(calls('changes_summary')).toEqual([]);
    expect(calls('task_done')).toEqual([]);
    expect(dialog(page)).toBeNull();
  });

  it('the shell ignores a close request while the dialog says it is sending, and closes it once idle', async () => {
    commitStub.on = true;
    dirty = true;
    const page = await render();
    await click(sidebarTask(page, 'Fix login'));
    await click(button(page, 'Done — run checks'));
    const props = commitStub.props.at(-1)!;
    await act(async () => { props.onBusyChange!(true); });
    await act(async () => { props.onClose(); });
    expect(q(page, '[data-testid="stub-commit"]')).not.toBeNull();
    await act(async () => { props.onBusyChange!(false); });
    await act(async () => { props.onClose(); });
    expect(q(page, '[data-testid="stub-commit"]')).toBeNull();
  });

  describe('when the Changes tab is told to read again', () => {
    const refreshKey = (page: HTMLElement) => q(page, '[data-testid="changes"]')!.getAttribute('data-refresh');
    const storeChanged = async (head: number) => { await act(async () => { tauri.storeListeners.forEach(cb => cb({ payload: { head_seq: head } })); }); await flush(); };
    afterEach(() => { checksStub.checks = []; checksStub.loaded = true; });

    it('after a state change, but not after another store change', async () => {
      const page = await render();
      await click(sidebarTask(page, 'Fix login'));
      const before = refreshKey(page);
      expect(before).not.toBeNull();
      const lists = calls('tasks_list').length;
      await storeChanged(5);
      expect(calls('tasks_list').length).toBeGreaterThan(lists);
      expect(refreshKey(page)).toBe(before);
      data.tasks = data.tasks.map(x => x.task_id === 't1' ? { ...x, state: 'verifying' as const } : x);
      await storeChanged(6);
      expect(refreshKey(page)).not.toBe(before);
    });

    it('after the commit dialog finished sending, even with the same task state', async () => {
      commitStub.on = true;
      dirty = true;
      const page = await render();
      await click(sidebarTask(page, 'Fix login'));
      await click(button(page, 'Done — run checks'));
      const props = commitStub.props.at(-1)!;
      const before = refreshKey(page);
      await act(async () => { props.onBusyChange!(true); });
      expect(refreshKey(page)).toBe(before);
      await act(async () => { props.onBusyChange!(false); });
      expect(refreshKey(page)).not.toBe(before);
    });

    it('when a check of a verifying task ends without a state change', async () => {
      checksStub.checks = [{ check_id: 'c1', state: 'running' }];
      const page = await render();
      await click(sidebarTask(page, 'Fix login'));
      expect(checksStub.enabled.t1).toBe(false);
      await click(sidebarTask(page, 'Add tests'));
      expect(checksStub.enabled.t2).toBe(true);
      const before = refreshKey(page);
      checksStub.checks = [{ check_id: 'c1', state: 'failed' }];
      await storeChanged(7);
      expect(refreshKey(page)).not.toBe(before);
    });

    it('not when a check starts, only when it ends', async () => {
      const page = await render();
      await click(sidebarTask(page, 'Add tests'));
      const before = refreshKey(page);
      checksStub.checks = [{ check_id: 'c1', state: 'running' }];
      await storeChanged(7);
      expect(refreshKey(page)).toBe(before);
      checksStub.checks = [{ check_id: 'c1', state: 'passed' }];
      await storeChanged(8);
      expect(refreshKey(page)).not.toBe(before);
    });

    it('when a check started and ended between two polls', async () => {
      checksStub.checks = [{ check_id: 'c1', state: 'failed' }];
      const page = await render();
      await click(sidebarTask(page, 'Add tests'));
      const before = refreshKey(page);
      checksStub.checks = [{ check_id: 'c1', state: 'failed' }, { check_id: 'c2', state: 'errored' }];
      await storeChanged(7);
      expect(refreshKey(page)).not.toBe(before);
    });

    it('not when the first list of checks arrives', async () => {
      checksStub.loaded = false;
      const page = await render();
      await click(sidebarTask(page, 'Add tests'));
      const before = refreshKey(page);
      checksStub.loaded = true;
      checksStub.checks = [{ check_id: 'c1', state: 'failed' }];
      await storeChanged(7);
      expect(refreshKey(page)).toBe(before);
    });
  });

  it('the result of an older commit dialog does not close a newer one', async () => {
    commitStub.on = true;
    dirty = true;
    const page = await render();
    await click(sidebarTask(page, 'Fix login'));
    await click(button(page, 'Done — run checks'));
    const first = commitStub.props.at(-1)!;
    await act(async () => { first.onClose(); });
    await click(button(page, 'Done — run checks'));
    const second = commitStub.props.at(-1)!;
    expect(second).not.toBe(first);
    await act(async () => { first.onCommitted('t1'); });
    expect(q(page, '[data-testid="stub-commit"]')).not.toBeNull();
    await act(async () => { second.onCommitted('t1'); });
    expect(q(page, '[data-testid="stub-commit"]')).toBeNull();
  });
});

describe('inbox (P8-2)', () => {
  const REVIEWER = 'ses_review';
  const ended = (id: string, role = 'implementation') => ({ session_id: id, role, state: 'closed', adapter_id: 'claude', live: false, outcome: 'succeeded' });
  const failure: AttentionItem = { kind: 'needs_review', reason: 'failure_needs_decision', task_id: 't5' };
  const childResult: AttentionItem = { kind: 'needs_review', reason: 'child_result_unviewed', task_id: 't1', session_id: REVIEWER };
  let focused: boolean;
  let hasFocus: ReturnType<typeof vi.spyOn>;
  /** Sessions whose transcript never arrives. */
  let unread: Set<string>;
  const changed = async () => {
    await act(async () => { for (const listener of tauri.storeListeners) listener({ payload: { head_seq: 9 } }); });
    await flush();
  };
  const bell = (page: HTMLElement) => q(page, '.monitor-bell')!;
  const rowOf = (page: HTMLElement, text: string) => [...page.querySelectorAll<HTMLElement>(`${INBOX} .monitor-card-main`)].find(b => b.textContent?.includes(text));
  const acks = () => calls('acknowledge_opened').map(c => (c[1] as { target: unknown }).target);

  beforeEach(() => {
    focused = true;
    unread = new Set();
    hasFocus = vi.spyOn(document, 'hasFocus').mockImplementation(() => focused);
    data.tasks = [...data.tasks, task('t5', 'p1', 'failed', 'Broke')];
    sessionsOf = {
      t1: [ended(REVIEWER, 'review'), { session_id: 'ses_live', role: 'implementation', state: 'idle', adapter_id: 'claude', live: true }],
      t5: [ended('ses_t5')],
    };
    const base = tauri.invoke.getMockImplementation()!;
    tauri.invoke.mockImplementation(async (c: string, a?: Record<string, unknown>) => {
      if (c === 'transcript_page') {
        const id = String(a?.sessionId);
        if (unread.has(id)) return new Promise(() => undefined);
        const items: unknown[] = [{ kind: 'agent_text', first_seq: 1, last_seq: 1, channel: 'agent_message', text: `reply in ${id}` }];
        if (id !== 'ses_live') items.push({ kind: 'notice', seq: 2, code: 'session_closed', text: '' });
        return { items, first_seq: 1, last_seq: 2, has_earlier: false, turn_running: false };
      }
      return base(c, a);
    });
  });
  afterEach(() => { hasFocus.mockRestore(); commitStub.on = false; acceptanceStub.on = true; });

  it('shows the backend items on the bell and in the inbox, and follows a store change', async () => {
    attention = [
      { kind: 'needs_reply', reason: 'approval_pending', task_id: 't1', session_id: 'ses_live', ref_id: 'a1' }, failure,
      { kind: 'background', reason: 'queued', task_id: 't3' },
      { kind: 'needs_review', reason: 'failure_needs_decision', task_id: 'of-a-removed-project' },
    ];
    const page = await render();
    expect(bell(page).getAttribute('aria-label')).toBe('Inbox: 1 to answer, 1 to review, 1 running in background');
    expect(q(page, '.bell-count')!.textContent).toBe('!2');
    await click(bell(page));
    expect([...page.querySelectorAll(`${INBOX} .monitor-card-main strong`)].map(e => e.textContent)).toEqual(['Fix login', 'Broke', 'Beta task']);
    attention = [failure];
    await changed();
    expect([...page.querySelectorAll(`${INBOX} .monitor-card-main strong`)].map(e => e.textContent)).toEqual(['Broke']);
    expect(q(page, '.bell-count')!.textContent).toBe('1');
  });

  it('keeps the last list and says so when a read fails, until the next read works', async () => {
    attention = [failure];
    const page = await render();
    const base = tauri.invoke.getMockImplementation()!;
    const warn = vi.spyOn(console, 'warn').mockImplementation(() => undefined);
    let broken = true;
    tauri.invoke.mockImplementation(async (c: string, a?: Record<string, unknown>) => {
      if (c === 'attention_list' && broken) throw { code: 'internal', message: 'no' };
      return base(c, a);
    });
    await changed();
    await click(bell(page));
    expect(q(page, INBOX)!.textContent).toContain(t('en-US', 'inbox.failed'));
    expect(rowOf(page, 'Broke')).toBeDefined();
    broken = false;
    await changed();
    expect(q(page, INBOX)!.textContent).not.toContain(t('en-US', 'inbox.failed'));
    warn.mockRestore();
  });

  it('a row selects its task, also in another project, closes the inbox and focuses the task title', async () => {
    attention = [{ kind: 'background', reason: 'queued', task_id: 't3' }];
    const page = await render();
    await click(bell(page));
    await click(rowOf(page, 'Beta task'));
    expect(q(page, INBOX)).toBeNull();
    expect(q(page, 'h1')!.textContent).toBe('Beta task');
    expect(document.activeElement).toBe(q(page, 'h1'));
    expect(q(page, '.project-item.project-active')!.textContent).toContain('Beta repo');
    expect(window.localStorage.getItem(SELECTED_PROJECT_KEY)).toBe('p2');
  });

  it('a task in pr or ci: its row shows the PR panel, and nothing is acknowledged before the task ended', async () => {
    data.tasks = [...data.tasks, task('t7', 'p1', 'pr', 'Ready to push'), task('t8', 'p1', 'ci', 'Waits for CI')];
    sessionsOf.t8 = [ended('ses_t8')];
    attention = [{ kind: 'needs_reply', reason: 'phase_decision_pending', task_id: 't7' }, { kind: 'background', reason: 'workflow_step', task_id: 't8' }];
    const page = await render();
    expect(bell(page).getAttribute('aria-label')).toBe('Inbox: 1 to answer, 0 to review, 1 running in background');
    for (const title of ['Ready to push', 'Waits for CI']) {
      await click(bell(page));
      await click(rowOf(page, title));
      expect(q(page, 'h1')!.textContent).toBe(title);
      expect(q(page, '.pr-phase-panel'), title).not.toBeNull();
    }
    expect(page.textContent).toContain('reply in ses_t8');
    expect(acks()).toEqual([]);
    data.tasks = data.tasks.map(t => t.task_id === 't8' ? { ...t, state: 'completed' } : t);
    attention = [{ kind: 'needs_review', reason: 'task_outcome_unviewed', task_id: 't8' }];
    await changed();
    expect(acks()).toEqual([{ target: 'task', task_id: 't8' }]);
  });

  for (const [state, extra] of [['cancelled', {}], ['failed', { failure: { code: 'operation_failed' } }]] as const) it(`a ${state} task whose push has an unknown outcome: its row leads to "Check result", which clears it`, async () => {
    data.tasks = [...data.tasks, { ...task('t7', 'p1', state, 'Ended while pushing'), ...extra }];
    attention = [{ kind: 'needs_reply', reason: 'reconcile_needed', task_id: 't7', ref_id: 'op_1' }];
    let open = [operation('git_push', 'outcome_unknown')];
    const base = tauri.invoke.getMockImplementation()!;
    tauri.invoke.mockImplementation(async (c: string, a?: Record<string, unknown>) => {
      if (c === 'task_pr_status' && a?.taskId === 't7') return { ...PR_VIEW, task_state: state, phase: { kind: 'outside' }, open_operations: open };
      if (c === 'operation_reconcile') { open = []; attention = []; return { finding: 'not_applied', evidence: 'remote ref = absent' }; }
      return base(c, a);
    });
    const page = await render();
    expect(q(page, '.bell-count')!.textContent).toBe('!1');
    await click(bell(page));
    await click(rowOf(page, 'Ended while pushing'));
    await click(button(page, 'Check result'));
    expect(calls('operation_reconcile').map(c => c[1])).toEqual([{ taskId: 't7', operationId: 'op_1' }]);
    expect(q(page, '.pr-phase-panel')!.textContent).toContain('It did not reach GitHub.');
    expect(q(page, '.bell-count')).toBeNull();
    expect(bell(page).getAttribute('aria-label')).toBe(EMPTY_BELL);
    await click(bell(page));
    expect(rowOf(page, 'Ended while pushing')).toBeUndefined();
  });

  it('ack_called_once_when_focused_and_rendered', async () => {
    attention = [failure];
    focused = false;
    const page = await render();
    await click(sidebarTask(page, 'Broke'));
    expect(page.textContent).toContain('reply in ses_t5');
    expect(acks()).toEqual([]);
    focused = true;
    await act(async () => { window.dispatchEvent(new Event('focus')); });
    await flush();
    expect(acks()).toEqual([{ target: 'task', task_id: 't5' }]);
    await act(async () => { window.dispatchEvent(new Event('focus')); });
    await click(button(page, 'Toggle details'));
    expect(acks()).toHaveLength(1);
  });

  it('a result that comes back after the task ran again is acknowledged again', async () => {
    attention = [failure];
    const page = await render();
    await click(sidebarTask(page, 'Broke'));
    expect(acks()).toHaveLength(1);
    attention = [];
    await changed();
    expect(acks()).toHaveLength(1);
    attention = [failure];
    await changed();
    expect(acks()).toHaveLength(2);
  });

  it('a refused acknowledgement shows no error and is tried again with the next read', async () => {
    attention = [failure];
    const base = tauri.invoke.getMockImplementation()!;
    const warn = vi.spyOn(console, 'warn').mockImplementation(() => undefined);
    tauri.invoke.mockImplementation(async (c: string, a?: Record<string, unknown>) => {
      if (c === 'acknowledge_opened') throw { code: 'internal', message: 'no' };
      return base(c, a);
    });
    const page = await render();
    await click(sidebarTask(page, 'Broke'));
    expect(acks()).toHaveLength(1);
    expect(page.querySelector('[role="alert"]:not(.session-tabs-error)')).toBeNull();
    await changed();
    expect(acks()).toHaveLength(2);
    warn.mockRestore();
  });

  it('does not acknowledge before the conversation is rendered, or behind the settings', async () => {
    attention = [failure];
    unread.add('ses_t5');
    const page = await render();
    await click(sidebarTask(page, 'Broke'));
    expect(acks()).toEqual([]);
    await click(sidebarTask(page, 'Fix login'));
    unread.clear();
    await click(q(page, '.sidebar-bottom button'));
    await click(sidebarTask(page, 'Broke'));
    expect(page.textContent).toContain('reply in ses_t5');
    expect(acks()).toEqual([]);
    await act(async () => { q(page, '[data-settings-view]')!.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true })); });
    expect(q(page, '[data-settings-view]')).toBeNull();
    await flush();
    expect(acks()).toEqual([{ target: 'task', task_id: 't5' }]);
  });

  it('a result that arrives behind a dialog is acknowledged only once the dialog is closed', async () => {
    const press = (el: Element | null) => act(async () => { el!.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true })); });
    const TIER = '[role="dialog"][aria-labelledby="policy-tier-title"]';
    commitStub.on = true;
    sessionsOf.t1 = [ended(REVIEWER, 'review'), { session_id: 'ses_live', role: 'primary', state: 'idle', adapter_id: 'claude', live: true }];
    const base = tauri.invoke.getMockImplementation()!;
    tauri.invoke.mockImplementation(async (c: string, a?: Record<string, unknown>) => {
      if (c === 'project_tier_assess') return tierFixture.view;
      if (c === 'update_settings_get') return { update_auto_check: true };
      if (c === 'update_check') return { current: '0.1.0-alpha.0', latest: '0.1.0-alpha.1', tag: 'v0.1.0-alpha.1', available: true };
      if (c === 'changes_summary') return {
        status: { upstream: { kind: 'no_remote' }, staged: 1, unstaged: 0, untracked: 0, conflicted: 0, ignored: 0, ignored_capped: false },
        changes: { files: [], files_capped: false, added: 0, removed: 0 },
      };
      return base(c, a);
    });
    const page = await render();
    for (let i = 0; i < 100 && q(page, 'main.main [data-update-banner]') === null; i++) await act(async () => { await new Promise(r => setTimeout(r, 50)); });
    await click(sidebarTask(page, 'Fix login'));
    await click(q(page, `[data-session-id="${REVIEWER}"]`));
    const dialogs: Array<[string, string, () => Promise<void>]> = [
      ['New task', '[data-create-task]', () => press(q(page, '[data-create-task] textarea'))],
      ['Add project', '[data-add-project]', () => press(q(page, '[data-add-project] section'))],
      ['Done — run checks', '[data-commit-dialog]', () => act(async () => { commitStub.props.at(-1)!.onClose(); })],
      ['Update', '[data-update-dialog]', () => press(document.body)],
      ['Review', TIER, () => press(q(page, TIER))],
    ];
    for (const [n, [opener, dialog, close]] of dialogs.entries()) {
      await click(button(page, opener));
      expect(q(page, dialog), opener).not.toBeNull();
      attention = [childResult];
      await changed();
      expect(acks(), opener).toHaveLength(n);
      await close();
      await flush();
      expect(q(page, dialog), opener).toBeNull();
      expect(acks(), opener).toHaveLength(n + 1);
      attention = [];
      await changed();
    }
  });

  it('a result behind the workspace trust, acceptance or remove project dialog is acknowledged only once nothing covers it', async () => {
    acceptanceStub.on = false;
    data.tasks = data.tasks.map(t => t.task_id !== 't1' ? t : {
      ...t, state: 'interrupted', interruption: { reason: 'workspace_trust_required', phase: 'running' },
      acceptance: { version: 1, items: [{ item_id: 'i1', description: 'Works', verification: { kind: 'manual' }, status: 'claimed' }] },
    });
    sessionsOf.t1 = [ended(REVIEWER, 'review')];
    const base = tauri.invoke.getMockImplementation()!;
    tauri.invoke.mockImplementation(async (c: string, a?: Record<string, unknown>) => c === 'workspace_trust_status'
      ? { status: 'needs_confirmation', reason: 'first_use', detected: [], shown_digest: 'd1', rules_version: '1', scanned_worktree: true } : base(c, a));
    const page = await render();
    await click(sidebarTask(page, 'Fix login'));
    await click(button(page, 'Acceptance'));
    expect(page.textContent).toContain(`reply in ${REVIEWER}`);
    const press = (dialog: string, name: string) => click(button(q(page, dialog)!, name));
    const TRUST = '[aria-labelledby="workspace-trust-title"]';
    const CONFIRM = '[aria-labelledby="acceptance-confirm-title"]';
    const REMOVE = '[aria-labelledby="project-remove-title"]';
    const dialogs: Array<[string, string, () => Promise<void>]> = [
      ['Review workspace trust', TRUST, () => press(TRUST, 'Not now')],
      ['Mark verified', CONFIRM, () => press(CONFIRM, 'Cancel')],
      ['Remove', REMOVE, async () => {
        await press(REMOVE, 'Cancel');
        expect(acks(), 'the settings still cover it').toHaveLength(2);
        await click(button(page, 'Close settings'));
      }],
    ];
    for (const [n, [opener, dialog, close]] of dialogs.entries()) {
      if (opener === 'Remove') await click(button(page, 'Manage projects'));
      await click(button(page, opener));
      expect(q(page, dialog), opener).not.toBeNull();
      attention = [childResult];
      await changed();
      expect(acks(), opener).toHaveLength(n);
      await close();
      expect(q(page, dialog), opener).toBeNull();
      expect(acks(), opener).toHaveLength(n + 1);
      attention = [];
      await changed();
    }
  });

  it('what was rendered of the previous task does not count for the next one', async () => {
    data.tasks = [...data.tasks, task('t6', 'p1', 'failed', 'Broke too')];
    sessionsOf.t6 = [ended('ses_t6')];
    unread.add('ses_t6');
    attention = [failure, { ...failure, task_id: 't6' }];
    const page = await render();
    await click(sidebarTask(page, 'Broke'));
    await click(sidebarTask(page, 'Broke too'));
    expect(acks()).toEqual([{ target: 'task', task_id: 't5' }]);
  });

  it('a task that ended without any session is acknowledged from its state alone', async () => {
    attention = [failure];
    sessionsOf = {};
    const page = await render();
    await click(sidebarTask(page, 'Broke'));
    expect(acks()).toEqual([{ target: 'task', task_id: 't5' }]);
  });

  it('only a result that matches the state on screen is acknowledged', async () => {
    attention = [{ ...failure, reason: 'task_outcome_unviewed' }, { ...failure, task_id: 't1' }];
    const page = await render();
    await click(sidebarTask(page, 'Broke'));
    await click(sidebarTask(page, 'Fix login'));
    expect(acks()).toEqual([]);
  });

  it('inbox_click_does_not_ack: a sub-task row opens that session, whose rendered result is then acknowledged', async () => {
    attention = [childResult, failure];
    unread.add(REVIEWER);
    const page = await render();
    await click(sidebarTask(page, 'Fix login'));
    expect(q(page, '.session-tabs [aria-selected="true"]')!.dataset.sessionId).toBe('ses_live');
    await click(bell(page));
    expect(acks()).toEqual([]);
    await click(rowOf(page, 'A sub-task has a new result'));
    expect(q(page, '.session-tabs [aria-selected="true"]')!.dataset.sessionId).toBe(REVIEWER);
    expect(acks()).toEqual([]);
    unread.clear();
    await click(q(page, '[data-session-id="ses_live"]'));
    expect(q(page, '.session-tabs [aria-selected="true"]')!.dataset.sessionId).toBe('ses_live');
    await changed();
    expect(q(page, '.session-tabs [aria-selected="true"]')!.dataset.sessionId, 'the row does not pull the user back').toBe('ses_live');
    expect(acks()).toEqual([]);
    await click(q(page, `[data-session-id="${REVIEWER}"]`));
    expect(acks()).toEqual([{ target: 'session', session_id: REVIEWER }]);
  });

  it('a sub-task opened from the inbox is not opened again when the user comes back to its task', async () => {
    attention = [childResult];
    const page = await render();
    const tab = () => q(page, '.session-tabs [aria-selected="true"]')!.dataset.sessionId;
    await click(bell(page));
    await click(rowOf(page, 'A sub-task has a new result'));
    expect(tab()).toBe(REVIEWER);
    await click(sidebarTask(page, 'Broke'));
    expect(tab()).toBe('ses_t5');
    await click(sidebarTask(page, 'Fix login'));
    expect(tab()).toBe('ses_live');
  });

  it('a sub-task row, and every tab change after it, leaves one conversation on screen: the selected session\'s', async () => {
    attention = [childResult];
    const page = await render();
    await click(sidebarTask(page, 'Fix login'));
    const conversations = () => [...page.querySelectorAll('.transcript')].map(e => e.querySelector('.transcript-text')?.textContent);
    expect(conversations()).toEqual(['reply in ses_live']);
    await click(bell(page));
    await click(rowOf(page, 'A sub-task has a new result'));
    expect(conversations()).toEqual([`reply in ${REVIEWER}`]);
    expect(acks()).toEqual([{ target: 'session', session_id: REVIEWER }]);
    for (const id of ['ses_live', REVIEWER, 'ses_live']) {
      await click(q(page, `[data-session-id="${id}"]`));
      expect(conversations()).toEqual([`reply in ${id}`]);
      expect(page.querySelectorAll('form.composer')).toHaveLength(1);
    }
  });

  it('the tier dialog over the open inbox: focus returns, the result behind it then counts, and a row still leads to another project', async () => {
    const tierDialog = () => q(page, '[role="dialog"][aria-labelledby="policy-tier-title"]');
    const review = () => q(page, '.task-sidebar [data-tier-upgrade] button');
    const base = tauri.invoke.getMockImplementation()!;
    tauri.invoke.mockImplementation(async (c: string, a?: Record<string, unknown>) => c === 'project_tier_assess' ? tierFixture.view : base(c, a));
    const page = await render();
    await click(sidebarTask(page, 'Broke'));
    await click(bell(page));
    const opener = review();
    opener!.focus();
    await click(opener);
    expect(tierDialog()!.contains(document.activeElement)).toBe(true);
    attention = [failure, { kind: 'background', reason: 'queued', task_id: 't3' }];
    await changed();
    expect(tierDialog()!.contains(document.activeElement)).toBe(true);
    expect(acks()).toEqual([]);
    await act(async () => { tierDialog()!.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true })); });
    await flush();
    expect(tierDialog()).toBeNull();
    expect(acks()).toEqual([{ target: 'task', task_id: 't5' }]);
    expect(document.activeElement).toBe(opener);
    expect([...page.querySelectorAll<HTMLElement>('*')].filter(e => e.inert === true)).toEqual([]);
    await click(rowOf(page, 'Beta task'));
    expect(document.activeElement).toBe(q(page, 'h1'));
    expect(q(page, 'h1')!.textContent).toBe('Beta task');
    expect(q(page, '.task-sidebar [data-tier-upgrade]')!.textContent).toContain('Beta repo');
  });

  it('a sub-task that is still open on screen is not acknowledged, and is not listed unless it needs a reply', async () => {
    attention = [{ ...childResult, session_id: 'ses_live' }, { kind: 'background', reason: 'agent_working', task_id: 't1', session_id: 'ses_live' },
      { kind: 'needs_reply', reason: 'agent_turn_ended', task_id: 't1', session_id: 'ses_live' }];
    const page = await render();
    expect(q(page, '.bell-count')!.textContent).toBe('!2');
    await click(sidebarTask(page, 'Fix login'));
    expect(page.textContent).toContain('reply in ses_live');
    expect(acks()).toEqual([]);
    expect(bell(page).getAttribute('aria-label')).toBe('Inbox: 1 to answer, 0 to review, 0 running in background');
  });
});
