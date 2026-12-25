import { afterEach, describe, expect, it, vi } from 'vitest';

const tauri = vi.hoisted(() => ({ invoke: vi.fn() }));
vi.mock('@tauri-apps/api/core', () => ({ invoke: tauri.invoke }));
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import tierFixture from '../../src-tauri/tests/fixtures/ipc/project_tier_view.json';
import { LanguageProvider } from '../i18n/context';
import type { ProjectView } from '../ipc/projects';
import type { TaskView } from '../ipc/tasks';
import { TaskSidebar, type TaskSidebarProps } from './TaskSidebar';

(globalThis as typeof globalThis & { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const internals = window as unknown as Record<string, unknown>;
let root: Root | undefined;
let container: HTMLDivElement | undefined;

const project = (id: string, name: string): ProjectView => ({ project_id: id, name, local_path: `C:\\${name}`, policy_tier: 1, created_at: '2026-12-01T00:00:00Z' });
const task = (id: string, state: TaskView['state'], title = id): TaskView =>
  ({ task_id: id, project_id: 'p1', title, state, interruption: null, acceptance: null, attention_reason: null });

function render(overrides: Partial<TaskSidebarProps> = {}) {
  const props: TaskSidebarProps = {
    projects: [project('p1', 'Alpha'), project('p2', 'Beta')], selectedProjectId: 'p1',
    tasks: [], selectedTaskId: null, openedFailed: new Set(),
    onSelectProject: vi.fn(), onSelectTask: vi.fn(), onAddProject: vi.fn(), onNewTask: vi.fn(), onManageProjects: vi.fn(), onOpenSettings: vi.fn(),
    ...overrides,
  };
  container = document.createElement('div');
  document.body.appendChild(container);
  root = createRoot(container);
  act(() => root?.render(<LanguageProvider locale="en-US"><TaskSidebar {...props}/></LanguageProvider>));
  return { page: container, props };
}

afterEach(() => {
  act(() => root?.unmount());
  root = undefined;
  container?.remove();
  container = undefined;
  delete internals.__TAURI_INTERNALS__;
  tauri.invoke.mockReset();
});

describe('TaskSidebar', () => {
  it('disables New task and explains why while there is no project', () => {
    const { page, props } = render({ projects: [], selectedProjectId: null });
    const button = [...page.querySelectorAll<HTMLButtonElement>('button')].find(b => b.textContent?.includes('New task'))!;
    expect(button.disabled).toBe(true);
    expect(button.title).toBe('Add a project first');
    const hint = page.querySelector(`#${button.getAttribute('aria-describedby')}`);
    expect(hint?.textContent).toBe('Add a project first');
    act(() => button.click());
    expect(props.onNewTask).not.toHaveBeenCalled();
  });

  it.each(['loading', 'error'] as const)('does not claim a project is missing, nor disable New task, while the projects are %s', status => {
    const { page, props } = render({ projects: [], selectedProjectId: null, projectsStatus: status });
    const button = [...page.querySelectorAll<HTMLButtonElement>('button')].find(b => b.textContent?.includes('New task'))!;
    expect(button.disabled).toBe(false);
    expect(button.hasAttribute('title')).toBe(false);
    expect(button.hasAttribute('aria-describedby')).toBe(false);
    expect(page.textContent).not.toContain('Add a project first');
    expect(page.textContent).not.toContain('No project yet.');
    act(() => button.click());
    expect(props.onNewTask).toHaveBeenCalledTimes(1);
  });

  it('disables New task for a project list that was read without error and is empty', () => {
    const { page } = render({ projects: [], selectedProjectId: null, projectsStatus: 'ready' });
    const button = [...page.querySelectorAll<HTMLButtonElement>('button')].find(b => b.textContent?.includes('New task'))!;
    expect(button.disabled).toBe(true);
    expect(page.textContent).toContain('No project yet.');
  });

  it('keeps New task enabled, without the hint, when a project exists', () => {
    const { page, props } = render();
    const button = [...page.querySelectorAll<HTMLButtonElement>('button')].find(b => b.textContent?.includes('New task'))!;
    expect(button.disabled).toBe(false);
    expect(button.hasAttribute('aria-describedby')).toBe(false);
    act(() => button.click());
    expect(props.onNewTask).toHaveBeenCalledTimes(1);
  });

  it('shows the four groups in the fixed order, each with its count', () => {
    const { page } = render({ tasks: [task('a', 'queued'), task('b', 'running'), task('c', 'completed'), task('d', 'awaiting_approval'), task('e', 'running')] });
    const groups = [...page.querySelectorAll('[data-task-group]')];
    expect(groups.map(g => g.getAttribute('data-task-group'))).toEqual(['needs_you', 'running', 'queued', 'done']);
    expect(groups.map(g => g.querySelector('.section-label')?.textContent)).toEqual(['Needs you 1', 'Running 2', 'Queued 1', 'Done 1']);
    expect(groups[1]!.querySelectorAll('.session-item')).toHaveLength(2);
  });

  it('keeps empty groups with a zero count', () => {
    const { page } = render();
    expect([...page.querySelectorAll('[data-task-group] b')].map(b => b.textContent)).toEqual(['0', '0', '0', '0']);
  });

  it('renders a title as text, never as markup', () => {
    const { page } = render({ tasks: [task('a', 'running', '<img src=x onerror=alert(1)><b>bold</b>')] });
    expect(page.querySelector('img')).toBeNull();
    expect(page.querySelector('.session-item b')).toBeNull();
    expect(page.querySelector('.session-item strong')?.textContent).toBe('<img src=x onerror=alert(1)><b>bold</b>');
  });

  it('a failed task is under Needs you until it was opened', () => {
    const failed = [task('f', 'failed')];
    expect(render({ tasks: failed }).page.querySelector('[data-task-group="needs_you"] .session-item')).not.toBeNull();
    act(() => root?.unmount());
    container?.remove();
    expect(render({ tasks: failed, openedFailed: new Set(['f']) }).page.querySelector('[data-task-group="done"] .session-item')).not.toBeNull();
  });

  it('highlights the selected project and task, and reports clicks', () => {
    const { page, props } = render({ tasks: [task('a', 'running')], selectedTaskId: 'a' });
    const buttons = [...page.querySelectorAll<HTMLButtonElement>('.project-item')];
    expect(buttons.map(b => b.getAttribute('aria-current'))).toEqual(['page', null]);
    expect(page.querySelector('.session-item')?.getAttribute('aria-current')).toBe('page');
    act(() => buttons[1]!.click());
    expect(props.onSelectProject).toHaveBeenCalledWith('p2');
    act(() => page.querySelector<HTMLButtonElement>('.session-item')!.click());
    expect(props.onSelectTask).toHaveBeenCalledWith('a');
  });

  it('shows the tier of every project beside its name, not in its button', () => {
    const { page } = render({ projects: [project('p1', 'Alpha'), { ...project('p2', 'Beta'), policy_tier: 4 }] });
    const badges = [...page.querySelectorAll<HTMLElement>('.project-row [data-tier-badge]')];
    expect(badges.map(b => b.dataset.tierBadge)).toEqual(['1', '4']);
    expect(badges[0]!.title).toBe('Tier 1 · Personal tool');
    expect(badges[1]!.title).toContain('get a design review before merging');
    expect([...page.querySelectorAll('.project-item')].map(b => b.textContent)).toEqual(['Alpha', 'Beta']);
  });

  describe('tier upgrade notice', () => {
    const flush = () => act(async () => { await new Promise(r => setTimeout(r, 5)); });
    const again = (props: TaskSidebarProps, change: Partial<TaskSidebarProps>) =>
      act(async () => { root?.render(<LanguageProvider locale="en-US"><TaskSidebar {...props} {...change}/></LanguageProvider>); });
    const assessed = () => tauri.invoke.mock.calls.filter(c => c[0] === 'project_tier_assess').map(c => (c[1] as { projectId: string }).projectId);
    const upgrade = (page: HTMLElement) => page.querySelector<HTMLElement>('[data-tier-upgrade]');
    const click = (page: HTMLElement, name: string) => act(async () => { [...page.querySelectorAll('button')].find(b => b.textContent === name)!.click(); });

    it('is above "Needs you", opens the dialog, writes nothing by itself and reads the projects again after a save', async () => {
      internals.__TAURI_INTERNALS__ = {};
      tauri.invoke.mockImplementation(async (command: string) => command === 'project_tier_assess' ? tierFixture.view : 3);
      const onProjectsChanged = vi.fn();
      const { page, props } = render({ onProjectsChanged });
      await flush();
      expect(assessed()).toEqual(['p1']);
      expect(upgrade(page)!.textContent).toContain('Alpha looks like tier 3 (now tier 2).');
      expect(upgrade(page)!.compareDocumentPosition(page.querySelector('[data-task-group="needs_you"]')!) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
      expect(tauri.invoke.mock.calls.map(c => c[0])).toEqual(['project_tier_assess']);

      await click(page, 'Review');
      expect(page.querySelector('[role="dialog"]')!.textContent).toContain('Policy tier of Alpha');
      await click(page, 'Save tier');
      await flush();
      expect(tauri.invoke).toHaveBeenLastCalledWith('project_tier_set', expect.objectContaining({ projectId: 'p1', tier: 3 }));
      expect(onProjectsChanged).toHaveBeenCalledTimes(1);
      expect(page.querySelector('[role="dialog"]')).toBeNull();
      expect(upgrade(page)).toBeNull();
      expect(document.activeElement?.textContent).toBe('Alpha');

      tauri.invoke.mockResolvedValue({ ...tierFixture.view, current: 3, upgrade_suggested: false });
      await again(props, { projects: [{ ...project('p1', 'Alpha'), policy_tier: 3 }] });
      expect(assessed().at(-1)).toBe('p1');
      expect(upgrade(page)).toBeNull();
    });

    it('belongs to the selected project: a late answer for another one is not shown', async () => {
      internals.__TAURI_INTERNALS__ = {};
      const answers: Record<string, (view: unknown) => void> = {};
      tauri.invoke.mockImplementation((_: string, args: { projectId: string }) => new Promise(resolve => { answers[args.projectId] = resolve; }));
      const { page, props } = render();
      await again(props, { selectedProjectId: 'p2' });
      await act(async () => { answers.p1!(tierFixture.view); });
      expect(upgrade(page)).toBeNull();
      await act(async () => { answers.p2!(tierFixture.view); });
      expect(upgrade(page)!.textContent).toContain('Beta');
      await again(props, { selectedProjectId: 'p1' });
      expect(upgrade(page)).toBeNull();
    });

    it('is absent for a suggestion that is not stricter and for a failed assessment', async () => {
      internals.__TAURI_INTERNALS__ = {};
      tauri.invoke.mockResolvedValueOnce({ ...tierFixture.view, suggested: 0, upgrade_suggested: false });
      const { page, props } = render();
      await flush();
      expect(upgrade(page)).toBeNull();
      tauri.invoke.mockRejectedValueOnce({ code: 'not_found', message: 'x' });
      await again(props, { selectedProjectId: 'p2' });
      await flush();
      expect(assessed()).toEqual(['p1', 'p2']);
      expect(upgrade(page)).toBeNull();
    });
  });

  it('has an enabled "+", "Manage projects" and Settings button', () => {
    const { page, props } = render();
    const byLabel = (label: string) => [...page.querySelectorAll<HTMLButtonElement>('button')].find(b => b.getAttribute('aria-label') === label || b.textContent?.trim() === label)!;
    for (const [label, handler] of [['Add project', props.onAddProject], ['Manage projects', props.onManageProjects], ['Settings', props.onOpenSettings]] as const) {
      const button = byLabel(label);
      expect(button.disabled, label).toBe(false);
      act(() => button.click());
      expect(handler, label).toHaveBeenCalledTimes(1);
    }
  });
});
