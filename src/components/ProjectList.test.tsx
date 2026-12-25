import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const tauri = vi.hoisted(() => ({ invoke: vi.fn() }));
vi.mock('@tauri-apps/api/core', () => ({ invoke: tauri.invoke }));
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import tierFixture from '../../src-tauri/tests/fixtures/ipc/project_tier_view.json';
import fixture from '../../src-tauri/tests/fixtures/ipc/project_view.json';
import { ProjectList, remoteHost } from './ProjectList';
import { LanguageProvider } from '../i18n/context';
import type { ProjectView } from '../ipc/projects';

(globalThis as typeof globalThis & { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const internals = window as unknown as Record<string, unknown>;
let root: Root | undefined;
let container: HTMLDivElement | undefined;

const project: ProjectView = fixture.view;

async function render(projects: ProjectView[] = [project]) {
  container = document.createElement('div');
  document.body.appendChild(container);
  root = createRoot(container);
  const onRemoved = vi.fn();
  const onTierChanged = vi.fn();
  await act(async () => {
    root?.render(<LanguageProvider locale="en-US"><ProjectList projects={projects} onRemoved={onRemoved} onTierChanged={onTierChanged}/></LanguageProvider>);
  });
  return { page: container, onRemoved, onTierChanged };
}

function button(page: HTMLElement, text: string): HTMLButtonElement | undefined {
  return [...page.querySelectorAll('button')].find(b => b.textContent === text);
}

async function click(el: HTMLElement | undefined) {
  expect(el).toBeDefined();
  await act(async () => {
    el!.click();
  });
}

beforeEach(() => {
  internals.__TAURI_INTERNALS__ = {};
  tauri.invoke.mockReset();
});

afterEach(() => {
  act(() => root?.unmount());
  root = undefined;
  container?.remove();
  container = undefined;
  delete internals.__TAURI_INTERNALS__;
});

describe('ProjectList', () => {
  it('shows the remote host only, the path and the tier as text', async () => {
    const { page } = await render();
    const text = page.textContent!;
    expect(page.querySelector('[data-testid="project-remote"]')!.textContent).toBe('github.com');
    expect(text).not.toContain(project.remote_origin!);
    expect(text).not.toContain('owner/my-repo');
    expect(text).toContain(project.local_path);
    expect(page.querySelector('[data-tier-badge="2"]')!.textContent).toBe('Tier 2 · Team product');
  });

  it('"Change tier" assesses that project, and a saved tier makes the shell read the projects again', async () => {
    const other = { ...project, project_id: 'prj_other', name: 'Other' };
    tauri.invoke.mockImplementation(async (command: string) => command === 'project_tier_assess' ? tierFixture.view : 3);
    const { page, onTierChanged } = await render([project, other]);
    await click([...page.querySelectorAll('button')].filter(b => b.textContent === 'Change tier')[1]);
    expect(tauri.invoke).toHaveBeenCalledWith('project_tier_assess', { projectId: 'prj_other' });
    expect(page.querySelector('[role="dialog"]')!.textContent).toContain('Policy tier of Other');
    await click(button(page, 'Save tier'));
    expect(tauri.invoke).toHaveBeenLastCalledWith('project_tier_set', expect.objectContaining({ projectId: 'prj_other', tier: 3 }));
    expect(onTierChanged).toHaveBeenCalledTimes(1);
    expect(page.querySelector('[role="dialog"]')).toBeNull();
  });

  it('remoteHost keeps the host of every remote form and nothing else', () => {
    expect(remoteHost('https://github.com/o/r.git')).toBe('github.com');
    expect(remoteHost('ssh://git@example.com:2222/o/r.git')).toBe('example.com');
    expect(remoteHost('git@github.com:o/r.git')).toBe('github.com');
    expect(remoteHost('github.com:o/r.git')).toBe('github.com');
    expect(remoteHost('C:\\other\\repo')).toBeUndefined();
    expect(remoteHost('/srv/repo.git')).toBeUndefined();
  });

  it('remove asks for confirmation before calling project_remove', async () => {
    tauri.invoke.mockResolvedValue(null);
    const { page, onRemoved } = await render();
    await click(button(page, 'Remove'));
    expect(tauri.invoke).not.toHaveBeenCalled();
    const dialog = page.querySelector('[role="dialog"]')!;
    expect(dialog.textContent).toContain('AgentDock forgets this project; files and Git data are not touched');
    await click(button(page, 'Cancel'));
    expect(page.querySelector('[role="dialog"]')).toBeNull();
    expect(tauri.invoke).not.toHaveBeenCalled();

    await click(button(page, 'Remove'));
    await click([...page.querySelector('[role="dialog"]')!.querySelectorAll('button')].find(b => b.textContent === 'Remove'));
    expect(tauri.invoke).toHaveBeenCalledWith('project_remove', { projectId: project.project_id });
    expect(onRemoved).toHaveBeenCalledWith(project.project_id);
  });

  it('a refused remove shows its message and keeps the project', async () => {
    tauri.invoke.mockRejectedValue({ code: 'has_open_tasks', message: 'the project still has tasks that are not finished' });
    const { page, onRemoved } = await render();
    await click(button(page, 'Remove'));
    await click([...page.querySelector('[role="dialog"]')!.querySelectorAll('button')].find(b => b.textContent === 'Remove'));
    expect(page.querySelector('[role="alert"]')!.textContent).toMatch(/unfinished tasks/);
    expect(onRemoved).not.toHaveBeenCalled();
  });

  it('shows the project id with a copy button for checks.json', async () => {
    const writeText = vi.fn().mockResolvedValue(undefined);
    Object.defineProperty(navigator, 'clipboard', { value: { writeText }, configurable: true });
    const { page } = await render();
    expect(page.textContent).toContain(project.project_id);
    expect(page.textContent).toContain('for checks.json');
    await click(button(page, 'Copy ID'));
    expect(writeText).toHaveBeenCalledWith(project.project_id);
    expect(button(page, 'Copied')).toBeDefined();
  });

  it('a refused copy selects the project id and says to press Ctrl+C', async () => {
    const writeText = vi.fn().mockRejectedValue(new Error('denied'));
    Object.defineProperty(navigator, 'clipboard', { value: { writeText }, configurable: true });
    const { page } = await render();
    await click(button(page, 'Copy ID'));
    expect(writeText).toHaveBeenCalledTimes(1);
    expect(page.querySelector('[role="alert"]')!.textContent).toContain('press Ctrl+C');
    expect(window.getSelection()!.toString()).toBe(project.project_id);
    expect(button(page, 'Copied')).toBeUndefined();
  });
});
