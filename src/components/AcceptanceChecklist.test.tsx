import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const tauri = vi.hoisted(() => ({ invoke: vi.fn() }));
vi.mock('@tauri-apps/api/core', () => ({ invoke: tauri.invoke }));
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import fixture from '../../src-tauri/tests/fixtures/ipc/acceptance_view.json';
import { AcceptanceChecklist } from './AcceptanceChecklist';
import { LanguageProvider } from '../i18n/context';
import { catalogs, type MessageKey } from '../i18n/messages';
import { ACCEPTANCE_ERROR_CODES, isChecklist, type Checklist } from '../ipc/acceptance';
import { ACCEPTANCE_STATUSES } from '../ipc/contract';

(globalThis as typeof globalThis & { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const internals = window as unknown as Record<string, unknown>;
let root: Root | undefined;
let container: HTMLDivElement | undefined;

type Props = Parameters<typeof AcceptanceChecklist>[0];

if (!isChecklist(fixture.checklist)) throw new Error('acceptance_view.json checklist does not match Checklist');
const checklist: Checklist = fixture.checklist;

async function render(props: Partial<Props> = {}) {
  container = document.createElement('div');
  document.body.appendChild(container);
  root = createRoot(container);
  const all: Props = { taskId: 'tsk_1', checklist, canDefine: false, onChanged: vi.fn(), ...props };
  await act(async () => {
    root?.render(<LanguageProvider locale="en-US"><AcceptanceChecklist {...all}/></LanguageProvider>);
  });
  return { page: container, props: all };
}

function buttons(page: HTMLElement, text: string): HTMLButtonElement[] {
  return [...page.querySelectorAll('button')].filter(b => b.textContent === text);
}

function row(page: HTMLElement, id: string): HTMLElement {
  return page.querySelector<HTMLElement>(`[data-item-id="${id}"]`)!;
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
  tauri.invoke.mockResolvedValue(null);
});

afterEach(() => {
  act(() => root?.unmount());
  root = undefined;
  container?.remove();
  container = undefined;
  delete internals.__TAURI_INTERNALS__;
});

describe('AcceptanceChecklist', () => {
  it('status_texts', async () => {
    const { page } = await render();
    const en = catalogs['en-US'];
    for (const status of ACCEPTANCE_STATUSES) {
      const items = checklist.items.filter(i => i.status === status);
      expect(items.length, `fixture has a ${status} item`).toBeGreaterThan(0);
      expect(en[`acceptance.status.${status}` as MessageKey], status).toBeDefined();
      expect(catalogs['zh-TW'][`acceptance.status.${status}` as MessageKey], status).toBeDefined();
      for (const item of items) {
        const text = row(page, item.item_id).querySelector('[data-testid="acceptance-status"]')!.textContent;
        expect(text, item.item_id).toBeTruthy();
      }
    }
    const status = (id: string) => row(page, id).querySelector('[data-testid="acceptance-status"]')!.textContent;
    expect(status('ac_1')).toBe('Not yet verified');
    expect(status('ac_tests')).toBe('Agent says done (not verified)');
    expect(status('ac_docs')).toBe('Verified by you on 2026-12-04T02:00:07.000Z');
    expect(status('ac_lint')).toContain('chk_01JD0000000000000000000000');
    // No editor outside queued / preparing / running (canDefine false).
    expect(buttons(page, 'Define checklist')).toHaveLength(0);
    // A claimed item can still be verified, and is offered "Mark verified".
    expect(row(page, 'ac_tests').textContent).toContain('Mark verified');
  });

  it('confirm_dialog_shows_item_text', async () => {
    const onChanged = vi.fn();
    const { page } = await render({ onChanged });
    expect(page.querySelector('[role="dialog"]')).toBeNull();
    await click(buttons(row(page, 'ac_tests'), 'Mark verified')[0]);
    const dialog = page.querySelector<HTMLElement>('[role="dialog"]')!;
    expect(dialog.querySelector('[data-testid="acceptance-confirm-item"]')!.textContent).toBe('cargo test passes');
    expect(tauri.invoke).not.toHaveBeenCalled();
    await click(buttons(dialog, 'I checked this myself')[0]);
    expect(tauri.invoke).toHaveBeenCalledWith('acceptance_confirm', { taskId: 'tsk_1', itemId: 'ac_tests', shownStatus: 'claimed' });
    expect(onChanged).toHaveBeenCalledTimes(1);
    expect(page.querySelector('[role="dialog"]')).toBeNull();

    // Cancel writes nothing; a stale answer is explained.
    tauri.invoke.mockReset();
    await click(buttons(row(page, 'ac_1'), 'Mark verified')[0]);
    await click(buttons(page.querySelector<HTMLElement>('[role="dialog"]')!, 'Cancel')[0]);
    expect(tauri.invoke).not.toHaveBeenCalled();
    tauri.invoke.mockRejectedValue({ code: 'acceptance_stale', message: 'the item changed since you looked at it' });
    await click(buttons(row(page, 'ac_1'), 'Mark verified')[0]);
    await click(buttons(page.querySelector<HTMLElement>('[role="dialog"]')!, 'I checked this myself')[0]);
    expect(page.querySelector('[role="alert"]')!.textContent).toContain('changed since you looked');
  });

  it('no_verify_all_button', async () => {
    const { page } = await render({ canDefine: true });
    const notPassed = checklist.items.filter(i => i.status !== 'passed').length;
    expect(buttons(page, 'Mark verified')).toHaveLength(notPassed);
    for (const b of page.querySelectorAll('button')) {
      expect(b.textContent ?? '').not.toMatch(/all/i);
    }
    // No keyboard shortcut confirms: Enter on the dialog does nothing.
    await click(buttons(page, 'Mark verified')[0]);
    const dialog = page.querySelector<HTMLElement>('[role="dialog"]')!;
    await act(async () => {
      dialog.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }));
    });
    expect(tauri.invoke).not.toHaveBeenCalled();
  });

  it('description_rendered_as_text', async () => {
    const { page } = await render();
    expect(page.querySelector('img')).toBeNull();
    expect(row(page, 'ac_1').textContent).toContain('<img src=x onerror=alert(1)>');
    await click(buttons(row(page, 'ac_1'), 'Mark verified')[0]);
    expect(page.querySelector('img')).toBeNull();
    expect(page.querySelector('[data-testid="acceptance-confirm-item"]')!.textContent).toContain('<img src=x onerror=alert(1)>');
  });

  it('ipc_fixture_matches_types', async () => {
    const { page } = await render({ configuredChecks: ['cargo test'] });
    expect(page.querySelectorAll('li[data-item-id]')).toHaveLength(checklist.items.length);
    expect(new Set(ACCEPTANCE_ERROR_CODES)).toEqual(new Set(fixture.error_codes));
    expect(ACCEPTANCE_ERROR_CODES).toHaveLength(fixture.error_codes.length);
    // `cargo clippy` is not configured: the item says so (it still needs a manual confirm).
    expect(row(page, 'ac_lint').textContent).toContain('check not configured');
    expect(row(page, 'ac_tests').textContent).not.toContain('check not configured');
  });

  it('explains_why_the_editor_is_gone_when_the_task_is_interrupted', async () => {
    const { page, props } = await render({ canDefine: true, taskState: 'running' });
    expect(buttons(page, 'Define checklist')).toHaveLength(1);
    await act(async () => {
      root?.render(<LanguageProvider locale="en-US"><AcceptanceChecklist {...props} canDefine={false} taskState="interrupted"/></LanguageProvider>);
    });
    expect(buttons(page, 'Define checklist')).toHaveLength(0);
    expect(page.textContent).toContain(catalogs['en-US']['acceptance.notDefinable.interrupted']);
    expect(page.textContent).not.toContain(catalogs['en-US']['acceptance.notDefinable.other']);
  });

  it('explains_why_the_editor_is_gone_in_other_states', async () => {
    const { page } = await render({ canDefine: false, taskState: 'review' });
    expect(buttons(page, 'Define checklist')).toHaveLength(0);
    expect(page.textContent).toContain(catalogs['en-US']['acceptance.notDefinable.other']);
  });

  it('wrong_state_answer_is_localized', async () => {
    const code = ACCEPTANCE_ERROR_CODES.find(c => c === 'acceptance_wrong_state')!;
    const backend = 'the checklist can only be defined while the task is queued, preparing or running';
    tauri.invoke.mockRejectedValue({ code, message: backend });
    const { page } = await render({ checklist: undefined, canDefine: true, taskState: 'running' });
    await click(buttons(page, 'Define checklist')[0]);
    expect(tauri.invoke).toHaveBeenCalledWith('acceptance_define', { taskId: 'tsk_1', input: { lines: '' } });
    const alert = page.querySelector('[role="alert"]')!.textContent;
    expect(alert).toBe(catalogs['en-US']['acceptance.wrongState']);
    expect(alert).not.toContain(backend);
  });

  it('defines_from_lines', async () => {
    const defined: Checklist = { version: 1, items: [{ item_id: 'ac_1', description: 'New', verification: { kind: 'manual' }, status: 'failing' }] };
    tauri.invoke.mockResolvedValue(defined);
    const { page } = await render({ checklist: undefined, canDefine: true });
    expect(page.textContent).toContain('No acceptance checklist yet.');
    const area = page.querySelector('textarea')!;
    await act(async () => {
      const set = Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!;
      set.call(area, 'New');
      area.dispatchEvent(new Event('input', { bubbles: true }));
    });
    await click(buttons(page, 'Define checklist')[0]);
    expect(tauri.invoke).toHaveBeenCalledWith('acceptance_define', { taskId: 'tsk_1', input: { lines: 'New' } });
    expect(row(page, 'ac_1').textContent).toContain('Not yet verified');
  });

  async function typeText(area: HTMLTextAreaElement, value: string) {
    await act(async () => {
      Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!.call(area, value);
      area.dispatchEvent(new Event('input', { bubbles: true }));
    });
  }

  it('clears the input after the checklist was defined', async () => {
    tauri.invoke.mockResolvedValue(checklist);
    const { page } = await render({ checklist: undefined, canDefine: true });
    const area = page.querySelector('textarea')!;
    await typeText(area, 'A\nB');
    expect(area.value).toBe('A\nB');
    await click(buttons(page, 'Define checklist')[0]);
    expect(tauri.invoke).toHaveBeenCalledWith('acceptance_define', { taskId: 'tsk_1', input: { lines: 'A\nB' } });
    expect(area.value).toBe('');
  });

  it('keeps the input when defining failed', async () => {
    tauri.invoke.mockRejectedValue({ code: 'internal', message: 'x' });
    const { page } = await render({ checklist: undefined, canDefine: true });
    const area = page.querySelector('textarea')!;
    await typeText(area, 'A\nB');
    await click(buttons(page, 'Define checklist')[0]);
    expect(page.querySelector('[role="alert"]')).not.toBeNull();
    expect(area.value).toBe('A\nB');
  });

  it('uses the app form styles and visible labels for the inputs', async () => {
    const { page } = await render({ canDefine: true });
    const en = catalogs['en-US'];
    const area = page.querySelector('textarea')!;
    expect(area.closest('.adapter-manual')).not.toBeNull();
    expect(area.parentElement!.matches('label.adapter-field')).toBe(true);
    expect(area.parentElement!.firstChild!.textContent).toBe(en['acceptance.input.lines']);
    const radios = [...page.querySelectorAll<HTMLInputElement>('input[type="radio"]')];
    expect(radios).toHaveLength(2);
    for (const radio of radios) expect(radio.closest('fieldset')?.querySelector('legend')?.textContent).toBe(en['acceptance.input.format']);
    await click(radios[1]);
    expect(area.parentElement!.firstChild!.textContent).toBe(en['acceptance.input.json']);
    expect(buttons(page, 'Define checklist')[0]!.classList.contains('secondary-button')).toBe(true);
  });
});
