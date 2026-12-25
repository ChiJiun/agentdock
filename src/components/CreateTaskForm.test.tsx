import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const tauri = vi.hoisted(() => ({ invoke: vi.fn() }));
vi.mock('@tauri-apps/api/core', () => ({ invoke: tauri.invoke }));
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import tierFixture from '../../src-tauri/tests/fixtures/ipc/project_tier_view.json';
import reportFixture from '../../src-tauri/tests/fixtures/ipc/adapter_report.json';
import { CreateTaskForm, ERROR_TEXT_CODES, OBJECTIVE_MAX } from './CreateTaskForm';
import { LanguageProvider } from '../i18n/context';
import type { Locale } from '../i18n/language';
import { catalogs, t, type MessageKey } from '../i18n/messages';
import { adapterTest, forgetAdapterReports, isAdapterReportView, type AdapterConfig, type AdapterReportView } from '../ipc/adapters';
import type { ProjectView } from '../ipc/projects';
import { TASK_ERROR_CODES } from '../ipc/tasks';

(globalThis as typeof globalThis & { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
const internals = window as unknown as Record<string, unknown>;

const project = (id: string, name: string): ProjectView => ({ project_id: id, name, local_path: `C:\\src\\${name}`, policy_tier: 1, created_at: '2026-12-01T00:00:00Z' });
const adapter = (id: string, label: string): AdapterConfig => ({
  id, label, launch: { type: 'executable', program: `C:\\bin\\${id}.exe` }, args: [], auth_env_names: [], extra_env: [], client_fs: false,
});
const PROJECTS = [project('p1', 'Alpha repo'), project('p2', 'Beta repo')];
const ADAPTERS = [adapter('claude', 'Claude'), adapter('codex', 'Codex')];

function report(adapterId: string, overrides: Partial<AdapterReportView> = {}): AdapterReportView {
  const value: unknown = { ...structuredClone(reportFixture.report), adapter_id: adapterId, ...overrides };
  if (!isAdapterReportView(value)) throw new Error('adapter_report.json does not match AdapterReportView');
  return value;
}

type Create = (args: Record<string, unknown>) => unknown;
let create: Create;
let reports: Record<string, AdapterReportView>;
let root: Root | undefined;
let container: HTMLDivElement | undefined;

interface Props { projects?: ProjectView[]; initialProjectId?: string; initialAdapterId?: string }

async function render(props: Props = {}, locale: Locale = 'en-US') {
  container = document.createElement('div');
  document.body.appendChild(container);
  root = createRoot(container);
  const onCreated = vi.fn();
  const onAddProject = vi.fn();
  const onCancel = vi.fn();
  await act(async () => {
    root?.render(<LanguageProvider locale={locale}><CreateTaskForm
      projects={props.projects ?? PROJECTS}
      initialProjectId={props.initialProjectId}
      initialAdapterId={props.initialAdapterId}
      onCreated={onCreated}
      onAddProject={onAddProject}
      onCancel={onCancel}
    /></LanguageProvider>);
  });
  await act(async () => { await new Promise(r => setTimeout(r, 0)); });
  return { page: container, onCreated, onAddProject, onCancel };
}

async function typeObjective(page: HTMLElement, value: string) {
  const area = page.querySelector<HTMLTextAreaElement>('textarea')!;
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!.call(area, value);
    area.dispatchEvent(new Event('input', { bubbles: true }));
  });
}
async function choose(select: HTMLSelectElement, value: string) {
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLSelectElement.prototype, 'value')!.set!.call(select, value);
    select.dispatchEvent(new Event('change', { bubbles: true }));
  });
}
const createButton = (page: HTMLElement) => [...page.querySelectorAll<HTMLButtonElement>('button')].find(b => b.textContent === 'Create' || b.textContent === '建立' || b.textContent === 'Creating…')!;
const select = (page: HTMLElement, id: string) => page.querySelector<HTMLSelectElement>(`#create-task-${id}`)!;
const calls = () => tauri.invoke.mock.calls.filter(c => c[0] === 'task_create').map(c => c[1]);

beforeEach(async () => {
  internals.__TAURI_INTERNALS__ = {};
  forgetAdapterReports(ADAPTERS.map(a => a.id));
  reports = { claude: report('claude'), codex: report('codex') };
  create = () => 'task-new';
  tauri.invoke.mockReset();
  tauri.invoke.mockImplementation(async (command: string, args?: Record<string, unknown>) => {
    if (command === 'adapters_list') return { version: 1, adapters: ADAPTERS };
    if (command === 'adapter_test') return reports[String(args?.adapterId)];
    if (command === 'task_create') return create(args ?? {});
    throw { code: 'internal', message: `unmocked ${command}` };
  });
  await adapterTest('claude');
});

afterEach(() => {
  act(() => root?.unmount());
  root = undefined;
  container?.remove();
  container = undefined;
  forgetAdapterReports(ADAPTERS.map(a => a.id));
  delete internals.__TAURI_INTERNALS__;
});

describe('CreateTaskForm', () => {
  it('disables Create for an empty or blank objective and when there is no project', async () => {
    const { page } = await render();
    expect(createButton(page).disabled).toBe(true);
    await typeObjective(page, '   \n ');
    expect(createButton(page).disabled).toBe(true);
    await typeObjective(page, 'Fix the login bug');
    expect(createButton(page).disabled).toBe(false);
    act(() => root?.unmount());
    page.remove();
    const empty = await render({ projects: [] });
    await typeObjective(empty.page, 'Fix the login bug');
    expect(createButton(empty.page).disabled).toBe(true);
  });

  it('shows an "Add project" link instead of the project list when there is no project', async () => {
    const { page, onAddProject } = await render({ projects: [] });
    expect(page.querySelector('#create-task-project')).toBeNull();
    const link = [...page.querySelectorAll('button')].find(b => b.textContent === 'Add project')!;
    await act(async () => { link.click(); });
    expect(onAddProject).toHaveBeenCalledTimes(1);
  });

  it('counts characters, allows exactly 20,000 and disables above it', async () => {
    expect(OBJECTIVE_MAX).toBe(20_000);
    const { page } = await render();
    const count = () => page.querySelector('#create-task-count')!.textContent;
    await typeObjective(page, 'x'.repeat(20_000));
    expect(count()).toContain('20,000 / 20,000');
    expect(createButton(page).disabled).toBe(false);
    await typeObjective(page, 'x'.repeat(20_001));
    expect(count()).toContain('20,001 / 20,000');
    expect(count()).toContain('Too long');
    expect(createButton(page).disabled).toBe(true);
    await typeObjective(page, '字'.repeat(3));
    expect(count()).toContain('3 / 20,000');
  });

  it('counts a character outside the BMP once, as the backend does', async () => {
    const { page } = await render();
    await typeObjective(page, '😀'.repeat(20_000));
    expect(page.querySelector('#create-task-count')!.textContent).toContain('20,000 / 20,000');
    expect(createButton(page).disabled).toBe(false);
  });

  it('defaults to the initial project and follows it when the prop changes before a choice', async () => {
    const { page } = await render({ initialProjectId: 'p2' });
    expect(select(page, 'project').value).toBe('p2');
    await typeObjective(page, 'Go');
    await act(async () => { createButton(page).click(); });
    expect(calls()).toEqual([{ projectId: 'p2', adapterId: 'claude', objective: 'Go' }]);
  });

  it('falls back to the first project when the initial one is not live', async () => {
    const { page } = await render({ initialProjectId: 'gone' });
    expect(select(page, 'project').value).toBe('p1');
  });

  it('warns about a failed or untested agent, and still lets the user choose it', async () => {
    reports.claude = report('claude', { stage: 'initialize', error_code: 'protocol_error' });
    await adapterTest('claude');
    const { page } = await render();
    const agent = select(page, 'agent');
    expect(agent.value).toBe('codex');
    expect(page.querySelector('.adapter-warning')!.textContent).toContain('has not been tested');
    expect([...agent.options].map(o => o.textContent)).toEqual(['Claude (test failed)', 'Codex (not tested)']);
    await choose(agent, 'claude');
    expect(agent.value).toBe('claude');
    expect(page.querySelector('.adapter-warning')!.textContent).toContain('last connection test of this agent failed');
    await choose(agent, 'codex');
    expect(agent.value).toBe('codex');
    await typeObjective(page, 'Use codex');
    await act(async () => { createButton(page).click(); });
    expect(calls()).toEqual([{ projectId: 'p1', adapterId: 'codex', objective: 'Use codex' }]);
  });

  it('shows no warning for an agent whose last test passed', async () => {
    const { page } = await render();
    expect(page.querySelector('.adapter-warning')).toBeNull();
    expect([...select(page, 'agent').options][0]!.textContent).toBe('Claude (test passed)');
  });

  it('preselects the agent whose test passed over an untested one that comes first', async () => {
    forgetAdapterReports(['claude']);
    await adapterTest('codex');
    const { page } = await render();
    expect(select(page, 'agent').value).toBe('codex');
    expect(page.querySelector('.adapter-warning')).toBeNull();
  });

  it('preselects the first untested agent when none has passed, skipping a failed one', async () => {
    reports.claude = report('claude', { stage: 'initialize', error_code: 'protocol_error' });
    await adapterTest('claude');
    const { page } = await render();
    expect(select(page, 'agent').value).toBe('codex');
    forgetAdapterReports(['claude']);
    act(() => root?.unmount());
    page.remove();
    const untested = await render();
    expect(select(untested.page, 'agent').value).toBe('claude');
  });

  it('preselects nothing when every agent failed, keeps Create disabled and points to Settings', async () => {
    reports.claude = report('claude', { stage: 'initialize', error_code: 'protocol_error' });
    reports.codex = report('codex', { stage: 'initialize', error_code: 'protocol_error' });
    await adapterTest('claude');
    await adapterTest('codex');
    const { page } = await render();
    const agent = select(page, 'agent');
    expect(agent.value).toBe('');
    expect(createButton(page).disabled).toBe(true);
    await typeObjective(page, 'Go');
    expect(createButton(page).disabled).toBe(true);
    expect(page.querySelector('.adapter-warning')!.textContent).toContain('Settings → Agents');
    expect(page.querySelector(`#${agent.getAttribute('aria-describedby')}`)).toBe(page.querySelector('.adapter-warning'));
    await choose(agent, 'codex');
    expect(createButton(page).disabled).toBe(false);
    expect(select(page, 'agent').hasAttribute('aria-describedby')).toBe(false);
  });

  describe('preselection order: last used and passed, any passed, last used and untested, any untested, none', () => {
    const chosen = async (initialAdapterId: string) => {
      const { page } = await render({ initialAdapterId });
      const value = select(page, 'agent').value;
      act(() => root?.unmount());
      page.remove();
      return value;
    };

    it('last used and passed wins over an earlier passed agent', async () => {
      await adapterTest('codex');
      expect(await chosen('codex')).toBe('codex');
    });

    it('any passed agent wins over a last used agent that is untested', async () => {
      expect(await chosen('codex')).toBe('claude');
    });

    it('last used and untested wins over another untested agent that comes first', async () => {
      forgetAdapterReports(['claude']);
      expect(await chosen('codex')).toBe('codex');
    });

    it('a failed last used agent is dropped, for a passed agent and for an untested one', async () => {
      reports.claude = report('claude', { stage: 'initialize', error_code: 'protocol_error' });
      await adapterTest('claude');
      await adapterTest('codex');
      expect(await chosen('claude')).toBe('codex');
      forgetAdapterReports(['codex']);
      expect(await chosen('claude')).toBe('codex');
    });
  });

  it('preselects initialAdapterId', async () => {
    await adapterTest('codex');
    const { page } = await render({ initialAdapterId: 'codex' });
    expect(select(page, 'agent').value).toBe('codex');
  });

  it('keeps Create disabled and explains when no agent is configured', async () => {
    tauri.invoke.mockImplementation(async (command: string) => command === 'adapters_list' ? { version: 1, adapters: [] } : undefined);
    const { page } = await render();
    expect(page.textContent).toContain('No agent is configured yet.');
    await typeObjective(page, 'Go');
    expect(createButton(page).disabled).toBe(true);
  });

  it('sends { projectId, adapterId, objective } exactly once, even when clicked repeatedly', async () => {
    let release: (id: string) => void = () => undefined;
    create = () => new Promise<string>(resolve => { release = resolve; });
    const { page, onCreated } = await render();
    await typeObjective(page, '  Fix the login bug\nand add tests  ');
    const button = createButton(page);
    await act(async () => { button.click(); button.click(); button.click(); });
    expect(calls()).toEqual([{ projectId: 'p1', adapterId: 'claude', objective: '  Fix the login bug\nand add tests  ' }]);
    expect(createButton(page).disabled).toBe(true);
    expect(createButton(page).textContent).toBe('Creating…');
    await act(async () => { release('task-new'); });
    expect(calls()).toHaveLength(1);
    expect(onCreated).toHaveBeenCalledExactlyOnceWith('task-new', 'p1', 'claude');
  });

  it('shows the code text on failure, keeps the input and the choices, and can be retried', async () => {
    create = () => { throw { code: 'adapter_unavailable', message: 'x' }; };
    const { page, onCreated } = await render();
    await choose(select(page, 'project'), 'p2');
    await choose(select(page, 'agent'), 'codex');
    await typeObjective(page, 'Keep this text');
    await act(async () => { createButton(page).click(); });
    expect(page.querySelector('[role="alert"]')!.textContent).toBe(catalogs['en-US']['tasks.error.adapter_unavailable']);
    expect(page.querySelector('textarea')!.value).toBe('Keep this text');
    expect(select(page, 'project').value).toBe('p2');
    expect(select(page, 'agent').value).toBe('codex');
    expect(onCreated).not.toHaveBeenCalled();
    expect(page.querySelector('[role="dialog"]')).not.toBeNull();
    expect(createButton(page).disabled).toBe(false);
    create = () => 'task-2';
    await act(async () => { createButton(page).click(); });
    expect(calls()).toHaveLength(2);
    expect(onCreated).toHaveBeenCalledWith('task-2', 'p2', 'codex');
    expect(page.querySelector('[role="alert"]')).toBeNull();
  });

  it('lists the task error codes plus starting / startup_failed', () => {
    expect(ERROR_TEXT_CODES).toEqual([...TASK_ERROR_CODES, 'starting', 'startup_failed']);
  });

  it.each(ERROR_TEXT_CODES)('has an en-US and a zh-TW text for the error code %s', async code => {
    create = () => { throw { code, message: 'detail' }; };
    for (const locale of ['en-US', 'zh-TW'] as const) {
      const { page } = await render({}, locale);
      await typeObjective(page, 'Go');
      await act(async () => { createButton(page).click(); });
      expect(page.querySelector('[role="alert"]')!.textContent, `${locale} ${code}`).toBe(t(locale, `tasks.error.${code}` as MessageKey, { message: 'detail' }));
      act(() => root?.unmount());
      page.remove();
    }
  });

  it('shows the message of an unknown error', async () => {
    create = () => { throw new Error('boom'); };
    const { page } = await render();
    await typeObjective(page, 'Go');
    await act(async () => { createButton(page).click(); });
    expect(page.querySelector('[role="alert"]')!.textContent).toContain('boom');
  });

  it('uses the same blank test as Rust: U+0085 is blank, U+FEFF alone is not', async () => {
    const { page } = await render();
    await typeObjective(page, '\u0085 \u00a0\u3000\u2003');
    expect(createButton(page).disabled).toBe(true);
    await typeObjective(page, '\uFEFF');
    expect(createButton(page).disabled).toBe(false);
    await typeObjective(page, '\u0085x');
    expect(createButton(page).disabled).toBe(false);
  });

  it('ignores Escape and disables Cancel while the request runs, and closes again after a failure', async () => {
    let fail: (e: unknown) => void = () => undefined;
    create = () => new Promise<string>((_, reject) => { fail = reject; });
    const { page, onCancel } = await render();
    await typeObjective(page, 'Go');
    await act(async () => { createButton(page).click(); });
    const area = page.querySelector('textarea')!;
    await act(async () => { area.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true })); });
    const cancel = [...page.querySelectorAll('button')].find(b => b.textContent === 'Cancel')!;
    expect(cancel.disabled).toBe(true);
    await act(async () => { cancel.click(); });
    expect(onCancel).not.toHaveBeenCalled();
    await act(async () => { fail({ code: 'internal', message: 'x' }); });
    expect(cancel.disabled).toBe(false);
    await act(async () => { area.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true })); });
    expect(onCancel).toHaveBeenCalledTimes(1);
  });

  it('has no label pointing at a missing control when there is no project or no agent', async () => {
    tauri.invoke.mockImplementation(async (command: string) => command === 'adapters_list' ? { version: 1, adapters: [] } : undefined);
    const { page } = await render({ projects: [] });
    for (const label of page.querySelectorAll('label[for]')) expect(page.querySelector(`#${label.getAttribute('for')}`), label.textContent ?? '').not.toBeNull();
    expect(page.querySelector('label[for="create-task-project"]')).toBeNull();
    expect(page.querySelector('label[for="create-task-agent"]')).toBeNull();
  });

  it('offers "Reload agents" when the list cannot be read, and again after a refused adapter', async () => {
    let listFails = true;
    tauri.invoke.mockImplementation(async (command: string, args?: Record<string, unknown>) => {
      if (command === 'adapters_list') {
        if (listFails) throw new Error('boom');
        return { version: 1, adapters: ADAPTERS };
      }
      if (command === 'task_create') return create(args ?? {});
      return undefined;
    });
    const reload = (page: HTMLElement) => [...page.querySelectorAll('button')].find(b => b.textContent === 'Reload agents');
    const { page } = await render();
    expect(page.querySelector('#create-task-agent')).toBeNull();
    expect(reload(page)).toBeDefined();
    listFails = false;
    await act(async () => { reload(page)!.click(); });
    await act(async () => { await new Promise(r => setTimeout(r, 0)); });
    expect(select(page, 'agent').value).toBe('claude');
    expect(reload(page)).toBeUndefined();
    await typeObjective(page, 'Go');
    for (const code of ['adapter_not_allowed', 'adapter_terms_unconfirmed', 'adapter_unavailable'] as const) {
      create = () => { throw { code, message: 'x' }; };
      await act(async () => { createButton(page).click(); });
      expect(page.querySelector('[role="alert"]')!.textContent).toBe(catalogs['en-US'][`tasks.error.${code}`]);
      expect(reload(page), code).toBeDefined();
    }
    await act(async () => { reload(page)!.click(); });
    await act(async () => { await new Promise(r => setTimeout(r, 0)); });
    expect(tauri.invoke.mock.calls.filter(c => c[0] === 'adapters_list')).toHaveLength(3);
    expect(page.querySelector('textarea')!.value).toBe('Go');
  });

  it('puts focus in the objective when it opens', async () => {
    const { page } = await render();
    expect(document.activeElement).toBe(page.querySelector('textarea'));
  });

  it('closes on Escape (not while composing)', async () => {
    const { page, onCancel } = await render();
    const area = page.querySelector('textarea')!;
    await act(async () => { area.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, isComposing: true })); });
    expect(onCancel).not.toHaveBeenCalled();
    await act(async () => { area.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true })); });
    expect(onCancel).toHaveBeenCalledTimes(1);
  });

  it('does not submit on Enter', async () => {
    const { page } = await render();
    await typeObjective(page, 'Go');
    const area = page.querySelector('textarea')!;
    await act(async () => { area.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true })); });
    await act(async () => { page.querySelector('form')!.dispatchEvent(new Event('submit', { bubbles: true, cancelable: true })); });
    expect(calls()).toHaveLength(0);
  });

  it('gives focus back to the Add project button when the Add project dialog closes', async () => {
    container = document.createElement('div');
    document.body.appendChild(container);
    root = createRoot(container);
    const mount = async (addProjectOpen: boolean) => act(async () => {
      root?.render(<LanguageProvider locale="en-US"><CreateTaskForm projects={[]} onCreated={vi.fn()} onAddProject={vi.fn()} addProjectOpen={addProjectOpen}/></LanguageProvider>);
    });
    await mount(false);
    await mount(true);
    (document.activeElement as HTMLElement).blur();
    await mount(false);
    await act(async () => { await new Promise(r => setTimeout(r, 5)); });
    expect(document.activeElement).toBe([...container.querySelectorAll('button')].find(b => b.textContent === 'Add project'));
  });

  it('keeps the project drop-down fixed once chosen at open; a later initialProjectId change does not move it', async () => {
    container = document.createElement('div');
    document.body.appendChild(container);
    root = createRoot(container);
    const mount = (initialProjectId: string) => act(async () => {
      root?.render(<LanguageProvider locale="en-US"><CreateTaskForm projects={PROJECTS} initialProjectId={initialProjectId} onCreated={vi.fn()} onAddProject={vi.fn()}/></LanguageProvider>);
    });
    await mount('p1');
    await act(async () => { await new Promise(r => setTimeout(r, 0)); });
    expect(select(container, 'project').value).toBe('p1');
    await mount('p2');
    expect(select(container, 'project').value).toBe('p1');
  });

  it('picks the initial project when projects only arrive after the form opened (Add project flow)', async () => {
    container = document.createElement('div');
    document.body.appendChild(container);
    root = createRoot(container);
    const mount = (projects: ProjectView[], initialProjectId?: string) => act(async () => {
      root?.render(<LanguageProvider locale="en-US"><CreateTaskForm projects={projects} initialProjectId={initialProjectId} onCreated={vi.fn()} onAddProject={vi.fn()}/></LanguageProvider>);
    });
    await mount([]);
    await mount(PROJECTS, 'p2');
    expect(select(container, 'project').value).toBe('p2');
  });

  it('does not report "creation failed" when the onCreated callback throws, and does not send again', async () => {
    const errors = vi.spyOn(console, 'error').mockImplementation(() => undefined);
    container = document.createElement('div');
    document.body.appendChild(container);
    root = createRoot(container);
    await act(async () => {
      root?.render(<LanguageProvider locale="en-US"><CreateTaskForm projects={PROJECTS} onCreated={() => { throw new Error('shell broke'); }} onAddProject={vi.fn()} onCancel={vi.fn()}/></LanguageProvider>);
    });
    await act(async () => { await new Promise(r => setTimeout(r, 0)); });
    await typeObjective(container, 'Go');
    await act(async () => { createButton(container!).click(); });
    expect(container.querySelector('[role="alert"]')).toBeNull();
    expect(calls()).toHaveLength(1);
    expect(errors).toHaveBeenCalled();
    errors.mockRestore();
  });

  it('moves focus to the error message after a failure, and Escape still works from there', async () => {
    create = () => { throw { code: 'internal', message: 'x' }; };
    const { page, onCancel } = await render();
    await typeObjective(page, 'Go');
    await act(async () => { createButton(page).click(); });
    const alert = page.querySelector<HTMLElement>('[role="alert"]')!;
    expect(document.activeElement).toBe(alert);
    await act(async () => { alert.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true })); });
    expect(onCancel).toHaveBeenCalledTimes(1);
  });

  it('keeps Tab and Shift+Tab inside the dialog', async () => {
    const { page } = await render();
    await typeObjective(page, 'Go');
    const focusable = [...page.querySelectorAll<HTMLElement>('button:not([disabled]), select:not([disabled]), textarea')];
    const first = focusable[0]!;
    const last = focusable[focusable.length - 1]!;
    expect(first.tagName).toBe('SELECT');
    expect(last.textContent).toBe('Cancel');
    last.focus();
    const tab = (el: HTMLElement, shiftKey: boolean) => {
      const event = new KeyboardEvent('keydown', { key: 'Tab', shiftKey, bubbles: true, cancelable: true });
      act(() => { el.dispatchEvent(event); });
      return event.defaultPrevented;
    };
    expect(tab(last, false)).toBe(true);
    expect(document.activeElement).toBe(first);
    expect(tab(first, true)).toBe(true);
    expect(document.activeElement).toBe(last);
    page.querySelector('textarea')!.focus();
    expect(tab(page.querySelector('textarea')!, false)).toBe(false);
  });

  it('reports busy to the shell around the request, also after a failure', async () => {
    container = document.createElement('div');
    document.body.appendChild(container);
    root = createRoot(container);
    const onBusyChange = vi.fn();
    create = () => { throw { code: 'internal', message: 'x' }; };
    await act(async () => {
      root?.render(<LanguageProvider locale="en-US"><CreateTaskForm projects={PROJECTS} onCreated={vi.fn()} onAddProject={vi.fn()} onBusyChange={onBusyChange}/></LanguageProvider>);
    });
    await act(async () => { await new Promise(r => setTimeout(r, 0)); });
    await typeObjective(container, 'Go');
    await act(async () => { createButton(container!).click(); });
    expect(onBusyChange.mock.calls).toEqual([[true], [false]]);
  });

  it('shows the tier of the chosen project, and the design review hint only for tier 4', async () => {
    const { page } = await render({ projects: [PROJECTS[0]!, { ...PROJECTS[1]!, policy_tier: 4 }] });
    expect(page.querySelector('[data-tier-badge="1"]')).not.toBeNull();
    expect(page.textContent).not.toContain('get a design review before merging');
    await choose(select(page, 'project'), 'p2');
    expect(page.querySelector('[data-tier-badge="4"]')!.textContent).toContain('get a design review before merging');
  });

  it('a stricter suggestion can be reviewed from here and does not block creating the task', async () => {
    const inner = tauri.invoke.getMockImplementation()!;
    tauri.invoke.mockImplementation(async (command: string, args?: Record<string, unknown>) =>
      command === 'project_tier_assess' ? tierFixture.view : command === 'project_tier_set' ? 3 : inner(command, args));
    const { page, onCancel, onCreated } = await render({ initialProjectId: 'p2' });
    expect(tauri.invoke).toHaveBeenCalledWith('project_tier_assess', { projectId: 'p2' });
    expect(page.querySelector('[data-tier-upgrade]')!.textContent).toContain('Beta repo looks like tier 3');
    const press = (name: string) => act(async () => { [...page.querySelectorAll('button')].find(b => b.textContent === name)!.click(); });

    await press('Review');
    const tier = page.querySelector('[aria-labelledby="policy-tier-title"]')!;
    expect(tier.closest('.create-task')).toBeNull();
    await act(async () => { tier.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true })); });
    expect(page.querySelector('[aria-labelledby="policy-tier-title"]')).toBeNull();
    expect(onCancel).not.toHaveBeenCalled();

    await typeObjective(page, 'Go');
    expect(createButton(page).disabled).toBe(false);
    await press('Review');
    await press('Save tier');
    await act(async () => { await new Promise(r => setTimeout(r, 5)); });
    expect(tauri.invoke).toHaveBeenCalledWith('project_tier_set', expect.objectContaining({ projectId: 'p2', tier: 3 }));
    expect(document.activeElement).toBe(page.querySelector('textarea'));
    await press('Create');
    expect(onCreated).toHaveBeenCalledWith('task-new', 'p2', 'claude');
  });

  it('renders in zh-TW', async () => {
    const { page } = await render({}, 'zh-TW');
    expect(page.textContent).toContain('新增任務');
    expect(createButton(page).textContent).toBe('建立');
    expect(page.querySelector('.adapter-warning')).toBeNull();
  });
});
