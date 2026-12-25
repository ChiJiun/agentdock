import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const tauri = vi.hoisted(() => ({ invoke: vi.fn() }));
vi.mock('@tauri-apps/api/core', () => ({ invoke: tauri.invoke }));
import { act, type ReactNode } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import trustFixture from '../../src-tauri/tests/fixtures/ipc/trust_view.json';
import tierFixture from '../../src-tauri/tests/fixtures/ipc/project_tier_view.json';
import changesFixture from '../../src-tauri/tests/fixtures/ipc/changes_summary.json';
import { AddProjectDialog } from './AddProjectDialog';
import { CommitDialog } from './CommitDialog';
import { CreateTaskForm } from './CreateTaskForm';
import { UpdateInstallDialog } from './UpdateInstallDialog';
import { WorkspaceTrustDialog } from './WorkspaceTrustDialog';
import { LanguageProvider } from '../i18n/context';
import type { Locale } from '../i18n/language';

(globalThis as typeof globalThis & { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
const internals = window as unknown as Record<string, unknown>;

let root: Root | undefined;
let host: HTMLDivElement | undefined;
let background: HTMLDivElement | undefined;
let opener: HTMLButtonElement | undefined;

const wait = (ms = 5) => act(async () => { await new Promise(r => setTimeout(r, ms)); });

/** A page with an opener button outside the dialog, focused like a real click would leave it. */
async function open(node: ReactNode, locale: Locale = 'en-US') {
  background = document.createElement('div');
  opener = document.createElement('button');
  opener.textContent = 'opener';
  background.appendChild(opener);
  document.body.appendChild(background);
  opener.focus();
  host = document.createElement('div');
  document.body.appendChild(host);
  root = createRoot(host);
  await act(async () => { root?.render(<LanguageProvider locale={locale}>{node}</LanguageProvider>); });
  await wait(0);
  await wait(0);
  return host;
}
async function close() {
  act(() => root?.unmount());
  root = undefined;
  await wait(5);
}
async function key(target: Element | null, init: KeyboardEventInit) {
  await act(async () => { target?.dispatchEvent(new KeyboardEvent('keydown', { bubbles: true, cancelable: true, ...init })); });
}
const dialogOf = (page: HTMLElement) => page.querySelector<HTMLElement>('[role="dialog"]')!;
const focusables = (dialog: HTMLElement) => [...dialog.querySelectorAll<HTMLElement>('button:not([disabled]), select, textarea, input, [tabindex]:not([tabindex="-1"])')];

function expectDialogContract(dialog: HTMLElement) {
  expect(dialog.getAttribute('role')).toBe('dialog');
  expect(dialog.getAttribute('aria-modal')).toBe('true');
  const label = dialog.getAttribute('aria-labelledby');
  expect(label).toBeTruthy();
  const title = document.getElementById(label!);
  expect(title?.textContent?.trim()).toBeTruthy();
  expect(dialog.contains(title)).toBe(true);
}

beforeEach(() => {
  internals.__TAURI_INTERNALS__ = {};
  tauri.invoke.mockReset();
  tauri.invoke.mockImplementation(async (command: string) => {
    if (command === 'workspace_trust_status') return trustFixture.needs_confirmation;
    if (command === 'changes_summary') return changesFixture.summary;
    if (command === 'adapters_list') return { version: 1, adapters: [] };
    throw { code: 'internal', message: `unmocked ${command}` };
  });
});
afterEach(() => {
  act(() => root?.unmount());
  root = undefined;
  host?.remove();
  background?.remove();
  host = background = opener = undefined;
  delete internals.__TAURI_INTERNALS__;
});

describe('Workspace trust dialog shell', () => {
  it('has the dialog contract, a title row, and puts the secondary buttons on the theme button', async () => {
    const page = await open(<WorkspaceTrustDialog projectId="p" onClose={vi.fn()}/>);
    expectDialogContract(dialogOf(page));
    expect(page.querySelector('h3')?.textContent).toBe('Workspace trust');
    const secondary = [...page.querySelectorAll('button')].filter(b => b.textContent === 'Not now' || b.textContent === 'Check again');
    expect(secondary.length).toBe(2);
    secondary.forEach(b => expect(b.classList.contains('secondary-button')).toBe(true));
    expect([...page.querySelectorAll('button')].find(b => b.textContent === 'Trust this workspace')?.classList.contains('primary-button')).toBe(true);
  });

  it('makes the page behind it inert, closes on Escape, keeps Tab inside and returns focus to the opener', async () => {
    const onClose = vi.fn();
    const page = await open(<WorkspaceTrustDialog projectId="p" onClose={onClose}/>);
    const dialog = dialogOf(page);
    expect(background!.inert).toBe(true);
    expect(dialog.contains(document.activeElement)).toBe(true);
    const items = focusables(dialog);
    items.at(-1)!.focus();
    await key(items.at(-1)!, { key: 'Tab' });
    expect(document.activeElement).toBe(items[0]);
    await key(items[0]!, { key: 'Tab', shiftKey: true });
    expect(document.activeElement).toBe(items.at(-1));
    await key(dialog, { key: 'Escape', isComposing: true });
    expect(onClose).not.toHaveBeenCalled();
    await key(dialog, { key: 'Escape' });
    expect(onClose).toHaveBeenCalledTimes(1);
    await close();
    expect(background!.inert).toBeFalsy();
    expect(document.activeElement).toBe(opener);
  });

  it('still closes on Escape after focus fell to the page body', async () => {
    const onClose = vi.fn();
    await open(<WorkspaceTrustDialog projectId="p" onClose={onClose}/>);
    (document.activeElement as HTMLElement).blur();
    expect(document.activeElement).toBe(document.body);
    await key(document.body, { key: 'Escape' });
    expect(onClose).toHaveBeenCalledTimes(1);
  });
});

describe('Workspace trust dialog while trusting', () => {
  it('disables the buttons and ignores Escape until the write finished, and sends once', async () => {
    let finish: (() => void) | undefined;
    tauri.invoke.mockImplementation((command: string) => {
      if (command === 'workspace_trust_status') return Promise.resolve(trustFixture.needs_confirmation);
      if (command === 'workspace_trust_confirm') return new Promise<void>(resolve => { finish = resolve; });
      return Promise.reject({ code: 'internal', message: `unmocked ${command}` });
    });
    const onClose = vi.fn();
    const page = await open(<WorkspaceTrustDialog projectId="p" onClose={onClose}/>);
    const named = (label: string) => [...page.querySelectorAll('button')].find(b => b.textContent === label)!;
    const trust = named('Trust this workspace');
    await act(async () => { trust.click(); });
    expect(trust.disabled).toBe(true);
    expect(named('Not now').disabled).toBe(true);
    await act(async () => { trust.click(); });
    expect(tauri.invoke.mock.calls.filter(([c]) => c === 'workspace_trust_confirm')).toHaveLength(1);
    await key(dialogOf(page), { key: 'Escape' });
    (document.activeElement as HTMLElement).blur();
    await key(document.body, { key: 'Escape' });
    expect(onClose).not.toHaveBeenCalled();
    await act(async () => { finish?.(); });
    await wait(0);
    await key(dialogOf(page), { key: 'Escape' });
    expect(onClose).toHaveBeenCalledTimes(1);
  });
});

describe('Workspace trust dialog write feedback and locking', () => {
  const confirms = () => tauri.invoke.mock.calls.filter(([c]) => c === 'workspace_trust_confirm');
  const named = (page: HTMLElement, label: string) => [...page.querySelectorAll('button')].find(b => b.textContent === label)!;

  it('two clicks inside one act send workspace_trust_confirm once', async () => {
    tauri.invoke.mockImplementation((command: string) => command === 'workspace_trust_status'
      ? Promise.resolve(trustFixture.needs_confirmation)
      : command === 'workspace_trust_confirm' ? new Promise(() => undefined) : Promise.reject({ code: 'internal', message: command }));
    const page = await open(<WorkspaceTrustDialog projectId="p" onClose={vi.fn()}/>);
    const trust = named(page, 'Trust this workspace');
    await act(async () => { trust.click(); trust.click(); });
    expect(confirms()).toHaveLength(1);
  });

  it('shows progress text and the in-progress label while writing, then puts focus on the dialog content, not on Trust', async () => {
    let finish: (() => void) | undefined;
    tauri.invoke.mockImplementation((command: string) => command === 'workspace_trust_status'
      ? Promise.resolve(trustFixture.needs_confirmation)
      : command === 'workspace_trust_confirm' ? new Promise<void>(resolve => { finish = resolve; }) : Promise.reject({ code: 'internal', message: command }));
    const page = await open(<WorkspaceTrustDialog projectId="p" onClose={vi.fn()}/>);
    await act(async () => { named(page, 'Trust this workspace').click(); });
    const live = page.querySelector('[role="status"]')!;
    expect(live.textContent).toBe('Saving the trust decision…');
    expect(named(page, 'Trusting…').disabled).toBe(true);
    const actions = page.querySelector('.dialog-actions')!;
    expect(actions.getAttribute('aria-busy')).toBe('true');
    expect(live.closest('[aria-busy="true"]')).toBeNull();
    await act(async () => { finish?.(); });
    await wait(0);
    expect(actions.getAttribute('aria-busy')).toBe('false');
    expect(page.querySelector('[role="status"]')).toBe(live);
    expect(live.textContent).toBe('');
    const trusted = page.querySelector('[role="status"][tabindex="-1"]')!;
    expect(trusted.textContent).toContain('is trusted');
    expect(document.activeElement).toBe(trusted);
  });

  it('after a failed write whose answer is a notice, focus lands on the alert, not on Trust', async () => {
    tauri.invoke.mockImplementation((command: string) => command === 'workspace_trust_status'
      ? Promise.resolve(trustFixture.needs_confirmation)
      : command === 'workspace_trust_confirm' ? Promise.reject({ code: 'trust_required', message: 'first_use' }) : Promise.reject({ code: 'internal', message: command }));
    const page = await open(<WorkspaceTrustDialog projectId="p" onClose={vi.fn()}/>);
    await act(async () => { named(page, 'Trust this workspace').click(); });
    await wait(0);
    const alert = page.querySelector<HTMLElement>('[role="alert"]')!;
    expect(alert.textContent).toContain('Not trusted');
    expect(document.activeElement).toBe(alert);
  });

  it('after a digest mismatch, focus waits for the re-read and lands on its alert', async () => {
    let statusCalls = 0;
    tauri.invoke.mockImplementation((command: string) => command === 'workspace_trust_status'
      ? Promise.resolve(trustFixture.needs_confirmation)
      : command === 'workspace_trust_confirm' ? (statusCalls++, Promise.reject({ code: 'trust_digest_mismatch', message: 'changed' })) : Promise.reject({ code: 'internal', message: command }));
    const page = await open(<WorkspaceTrustDialog projectId="p" onClose={vi.fn()}/>);
    await act(async () => { named(page, 'Trust this workspace').click(); });
    await wait(0);
    await wait(0);
    const alert = page.querySelector<HTMLElement>('[role="alert"]')!;
    expect(alert).not.toBeNull();
    expect(document.activeElement).toBe(alert);
  });

  it('has zh-TW text for the progress state', async () => {
    tauri.invoke.mockImplementation((command: string) => command === 'workspace_trust_status'
      ? Promise.resolve(trustFixture.needs_confirmation)
      : command === 'workspace_trust_confirm' ? new Promise(() => undefined) : Promise.reject({ code: 'internal', message: command }));
    const page = await open(<WorkspaceTrustDialog projectId="p" onClose={vi.fn()}/>, 'zh-TW');
    await act(async () => { named(page, '信任這個工作區').click(); });
    expect(page.querySelector('[role="status"]')?.textContent).toBe('正在儲存信任決定…');
    expect(named(page, '信任中…').disabled).toBe(true);
  });

  it('after a digest mismatch only the write locks the dialog: a re-read that never answers can still be closed', async () => {
    let statusCalls = 0;
    tauri.invoke.mockImplementation((command: string) => {
      if (command === 'workspace_trust_status') return ++statusCalls === 1 ? Promise.resolve(trustFixture.needs_confirmation) : new Promise(() => undefined);
      if (command === 'workspace_trust_confirm') return Promise.reject({ code: 'trust_digest_mismatch', message: 'changed' });
      return Promise.reject({ code: 'internal', message: command });
    });
    const onClose = vi.fn();
    const page = await open(<WorkspaceTrustDialog projectId="p" onClose={onClose}/>);
    await act(async () => { named(page, 'Trust this workspace').click(); });
    await wait(0);
    expect(statusCalls).toBe(2);
    expect(named(page, 'Not now').disabled).toBe(false);
    await key(dialogOf(page), { key: 'Escape' });
    expect(onClose).toHaveBeenCalledTimes(1);
  });
});

describe('Add project dialog shell', () => {
  it('has the dialog contract with label above input, closes on Escape, and returns focus', async () => {
    const onClose = vi.fn();
    const page = await open(<AddProjectDialog onAdded={vi.fn()} onClose={onClose}/>);
    const dialog = dialogOf(page);
    expectDialogContract(dialog);
    expect(background!.inert).toBe(true);
    const labels = [...dialog.querySelectorAll('label')];
    expect(labels.length).toBe(2);
    labels.forEach(label => {
      const input = document.getElementById(label.htmlFor);
      expect(input?.tagName).toBe('INPUT');
      expect(label.parentElement?.classList.contains('adapter-field')).toBe(true);
    });
    expect(dialog.querySelector('form')?.classList.contains('adapter-manual')).toBe(true);
    expect([...dialog.querySelectorAll('button')].find(b => b.textContent === 'Cancel')?.classList.contains('secondary-button')).toBe(true);
    await key(dialog, { key: 'Escape' });
    expect(onClose).toHaveBeenCalledTimes(1);
    await close();
    expect(background!.inert).toBeFalsy();
    expect(document.activeElement).toBe(opener);
  });

  it('cannot be closed while the project is being registered, not by Escape and not by Back', async () => {
    let finish: ((view: unknown) => void) | undefined;
    tauri.invoke.mockImplementation((command: string) => command === 'project_register'
      ? new Promise(resolve => { finish = resolve; })
      : command === 'project_tier_preview' ? Promise.resolve(tierFixture.view)
      : Promise.reject({ code: 'internal', message: `unmocked ${command}` }));
    const onClose = vi.fn();
    const page = await open(<AddProjectDialog onAdded={vi.fn()} onClose={onClose}/>);
    const dialog = dialogOf(page);
    const path = dialog.querySelector<HTMLInputElement>('input')!;
    await act(async () => {
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!.call(path, 'C:\\src\\repo');
      path.dispatchEvent(new Event('input', { bubbles: true }));
    });
    await act(async () => { dialog.querySelector<HTMLButtonElement>('button[type="submit"]')!.click(); });
    await act(async () => { [...dialog.querySelectorAll('button')].find(b => b.textContent === 'Add project')!.click(); });
    expect(tauri.invoke).toHaveBeenCalledWith('project_register', expect.anything());
    const back = [...dialog.querySelectorAll('button')].find(b => b.textContent === 'Back')!;
    expect(back.disabled).toBe(true);
    await key(dialog, { key: 'Escape' });
    (document.activeElement as HTMLElement).blur();
    await key(document.body, { key: 'Escape' });
    await act(async () => { back.click(); });
    expect(onClose).not.toHaveBeenCalled();
    expect(dialog.querySelector('form')).toBeNull();
    await act(async () => { finish?.(new Error('stop')); });
    await wait(0);
    await key(dialog, { key: 'Escape' });
    expect(onClose).toHaveBeenCalledTimes(1);
  });

  it('leaves the page alone when the shell already makes it inert', async () => {
    await open(<AddProjectDialog outsideInert={false} onAdded={vi.fn()} onClose={vi.fn()}/>);
    expect(background!.inert).toBeFalsy();
  });
});

describe('the other dialogs keep the same contract', () => {
  it('New task', async () => {
    const onCancel = vi.fn();
    const page = await open(<CreateTaskForm projects={[]} onCreated={vi.fn()} onAddProject={vi.fn()} onCancel={onCancel}/>);
    const dialog = dialogOf(page);
    expectDialogContract(dialog);
    const secondary = [...dialog.querySelectorAll('button')].filter(b => b.textContent === 'Cancel' || b.textContent === 'Add project');
    expect(secondary.length).toBe(2);
    secondary.forEach(b => expect(b.classList.contains('secondary-button')).toBe(true));
    await key(dialog, { key: 'Escape' });
    expect(onCancel).toHaveBeenCalledTimes(1);
  });

  it('Commit', async () => {
    const onClose = vi.fn();
    const page = await open(<CommitDialog taskId="t" onClose={onClose} onCommitted={vi.fn()}/>);
    const dialog = dialogOf(page);
    expectDialogContract(dialog);
    expect([...dialog.querySelectorAll('button')].find(b => b.textContent === 'Cancel')?.classList.contains('secondary-button')).toBe(true);
    await key(dialog, { key: 'Escape' });
    expect(onClose).toHaveBeenCalledTimes(1);
  });

  it('Update confirm: inert, Escape, focus return', async () => {
    const onClose = vi.fn();
    const page = await open(<UpdateInstallDialog tag="v0.2.0" version="0.2.0" onClose={onClose}/>);
    const dialog = dialogOf(page);
    expectDialogContract(dialog);
    expect(background!.inert).toBe(true);
    expect([...dialog.querySelectorAll('button')].find(b => b.textContent === 'Cancel')?.classList.contains('secondary-button')).toBe(true);
    await key(dialog, { key: 'Escape' });
    expect(onClose).toHaveBeenCalledTimes(1);
    await close();
    expect(document.activeElement).toBe(opener);
  });
});
