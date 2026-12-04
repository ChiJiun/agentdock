import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const tauri = vi.hoisted(() => ({ invoke: vi.fn() }));
vi.mock('@tauri-apps/api/core', () => ({ invoke: tauri.invoke }));
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import fixture from '../../src-tauri/tests/fixtures/ipc/trust_view.json';
import { WorkspaceTrustDialog } from './WorkspaceTrustDialog';
import { LanguageProvider } from '../i18n/context';
import {
  NEED_REASONS, SCAN_PROBLEMS, SCAN_ROOTS, TRUST_EFFECTS, TRUST_ERROR_CODES, TRUST_VIEW_STATUSES, isTrustView,
} from '../ipc/trust';

(globalThis as typeof globalThis & { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const internals = window as unknown as Record<string, unknown>;
let root: Root | undefined;
let container: HTMLDivElement | undefined;

type Props = Parameters<typeof WorkspaceTrustDialog>[0];

async function render(props: Partial<Props> = {}) {
  container = document.createElement('div');
  document.body.appendChild(container);
  root = createRoot(container);
  const all: Props = { projectId: 'prj_1', onClose: vi.fn(), ...props };
  await act(async () => {
    root?.render(<LanguageProvider locale="en-US"><WorkspaceTrustDialog {...all}/></LanguageProvider>);
  });
  return { page: container, props: all };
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

/** Answers `workspace_trust_status` with `status` and `workspace_trust_confirm` with `confirm`. */
function answer(status: () => Promise<unknown>, confirm: () => Promise<unknown> = async () => null) {
  tauri.invoke.mockImplementation((command: string) =>
    command === 'workspace_trust_status' ? status() : command === 'workspace_trust_confirm' ? confirm() : Promise.reject(new Error(command)));
}

function calls(command: string) {
  return tauri.invoke.mock.calls.filter(([c]) => c === command);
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

describe('WorkspaceTrustDialog', () => {
  it('renders_paths_as_text', async () => {
    answer(async () => fixture.needs_confirmation);
    const { page } = await render();
    expect(page.querySelector('img')).toBeNull();
    expect(page.textContent).toContain('<img src=x onerror=alert(1)>');
    expect(page.textContent).toContain('.claude/settings.json');
    expect(page.textContent).toContain('.mcp.json');
  });

  it('no_keyboard_confirm', async () => {
    answer(async () => fixture.needs_confirmation);
    const { page } = await render();
    const dialog = page.querySelector<HTMLElement>('[role="dialog"]')!;
    expect(dialog).not.toBeNull();
    const trust = button(page, 'Trust this workspace');
    expect(trust).toBeDefined();
    expect(document.activeElement).not.toBe(trust);
    for (const key of ['Enter', ' ', 'y', 'Y']) {
      await act(async () => {
        dialog.dispatchEvent(new KeyboardEvent('keydown', { key, bubbles: true }));
        dialog.dispatchEvent(new KeyboardEvent('keydown', { key, ctrlKey: true, bubbles: true }));
        document.dispatchEvent(new KeyboardEvent('keydown', { key, metaKey: true, bubbles: true }));
      });
    }
    expect(calls('workspace_trust_confirm')).toHaveLength(0);
  });

  it('shows_coverage_notice', async () => {
    answer(async () => fixture.needs_confirmation);
    const { page } = await render();
    expect(page.textContent).toContain('AgentDock only controls agents it starts. Agents you run yourself still read these files. The detection list can be out of date for new agent versions.');
  });

  it('sends_shown_digest', async () => {
    answer(async () => fixture.needs_confirmation);
    const onConfirmed = vi.fn();
    const { page } = await render({ taskId: 'tsk_1', onConfirmed });
    expect(calls('workspace_trust_status')).toEqual([['workspace_trust_status', { projectId: 'prj_1', taskId: 'tsk_1' }]]);
    await click(button(page, 'Trust this workspace'));
    expect(calls('workspace_trust_confirm')).toEqual([[
      'workspace_trust_confirm',
      { projectId: 'prj_1', taskId: 'tsk_1', shownDigest: fixture.needs_confirmation.shown_digest },
    ]]);
    expect(onConfirmed).toHaveBeenCalledTimes(1);
  });

  it('store_unavailable_hides_trust_button', async () => {
    const message = 'C:\\data\\workspace-trust.json is not a valid trust file; fix or remove it';
    answer(async () => Promise.reject({ code: 'trust_store_unavailable', message }));
    const { page } = await render();
    expect(page.textContent).toContain(message);
    expect(button(page, 'Trust this workspace')).toBeUndefined();
    expect(calls('workspace_trust_status')).toHaveLength(1);
    await click(button(page, 'Check again'));
    expect(calls('workspace_trust_status')).toHaveLength(2);
  });

  it('ipc_fixture_matches_types', () => {
    const asSet = (items: readonly string[]) => new Set(items);
    expect(asSet(TRUST_ERROR_CODES)).toEqual(asSet(fixture.error_codes));
    expect(asSet(TRUST_VIEW_STATUSES)).toEqual(asSet(fixture.values.statuses));
    expect(asSet(NEED_REASONS)).toEqual(asSet(fixture.values.need_reasons));
    expect(asSet(SCAN_PROBLEMS)).toEqual(asSet(fixture.values.scan_problems));
    expect(asSet(SCAN_ROOTS)).toEqual(asSet(fixture.values.scan_roots));
    expect(asSet(TRUST_EFFECTS)).toEqual(asSet(fixture.values.effects));
    expect(isTrustView(fixture.needs_confirmation)).toBe(true);
    expect(isTrustView(fixture.trusted)).toBe(true);
    expect(isTrustView({ ...fixture.trusted, reason: null })).toBe(false);
    expect(isTrustView({ ...fixture.needs_confirmation, shown_digest: undefined })).toBe(false);
  });

  it('trusted_status_offers_resume', async () => {
    answer(async () => fixture.trusted);
    const onResume = vi.fn();
    const { page } = await render({ taskId: 'tsk_1', onResume });
    expect(page.textContent).toContain('This workspace is trusted for the agent configuration found now.');
    expect(button(page, 'Trust this workspace')).toBeUndefined();
    await click(button(page, 'Resume task'));
    expect(onResume).toHaveBeenCalledTimes(1);
    act(() => root?.unmount());
    container?.remove();
    const again = await render({ taskId: 'tsk_1' });
    expect(again.page.textContent).toContain('This workspace is trusted');
    expect(button(again.page, 'Resume task')).toBeUndefined();
  });
});
