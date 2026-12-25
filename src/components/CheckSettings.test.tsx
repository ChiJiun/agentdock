import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const tauri = vi.hoisted(() => ({ invoke: vi.fn(), listen: vi.fn() }));
vi.mock('@tauri-apps/api/core', () => ({ invoke: tauri.invoke }));
vi.mock('@tauri-apps/api/event', () => ({ listen: tauri.listen }));

import { StrictMode, act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import fixture from '../../src-tauri/tests/fixtures/ipc/check_settings_view.json';
import policyFixture from '../../src-tauri/tests/fixtures/ipc/policy_settings_view.json';
import { LanguageProvider } from '../i18n/context';
import type { Locale } from '../i18n/language';
import { catalogs } from '../i18n/messages';
import { CHECK_EDIT_ERROR_CODES, CHECK_PLATFORMS, TEMPLATE_IDS, isCheckDef, type CheckDef, type CheckTemplate } from '../ipc/checkSettings';
import { CheckSettings } from './CheckSettings';
import { SettingsView, SETTINGS_SECTIONS } from './SettingsView';

(globalThis as typeof globalThis & { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const internals = window as unknown as Record<string, unknown>;
const en = catalogs['en-US'];
const zh = catalogs['zh-TW'];
let root: Root | undefined;
let container: HTMLDivElement | undefined;

const view = () => structuredClone(fixture.view) as unknown as { checks: CheckDef[]; digest: string };
const DIGEST = fixture.view.digest;
const project = (id: string, name: string) => ({ project_id: id, name, local_path: `C:\\code\\${name}`, policy_tier: 1, created_at: '2026-01-01T00:00:00Z' });
const PROJECTS = [project('prj_A', 'alpha'), project('prj_B', 'beta')];
const emptyDef = (name: string, program: string, args: string[]): CheckDef => ({ name, program, args });
const TEMPLATES: CheckTemplate[] = [
  { id: 'rust_cargo_test', program_found: true, def: emptyDef('cargo test', 'C:\\tools\\cargo.exe', ['test', '--workspace']) },
  { id: 'node_npm_test', program_found: false, def: emptyDef('npm test', '', []) },
  { id: 'python_pytest', program_found: false, def: emptyDef('pytest', '', ['-m', 'pytest']) },
  { id: 'custom', program_found: true, def: emptyDef('check', '', []) },
];

type Handler = (args: Record<string, unknown>) => unknown;
let handlers: Record<string, Handler>;
const calls = (command: string) => tauri.invoke.mock.calls.filter(c => c[0] === command);

beforeEach(() => {
  internals.__TAURI_INTERNALS__ = {};
  tauri.listen.mockResolvedValue(() => undefined);
  handlers = {
    projects_list: () => PROJECTS,
    check_templates: () => TEMPLATES,
    checks_load: () => view(),
    checks_save: () => ({ digest: 'b'.repeat(64) }),
    adapters_list: () => ({ version: 1, adapters: [] }),
    adapters_discover: () => [],
  };
  tauri.invoke.mockImplementation(async (command: string, args?: Record<string, unknown>) => {
    const handler = handlers[command];
    if (!handler) throw { code: 'internal', message: `unmocked ${command}` };
    return handler(args ?? {});
  });
});

afterEach(() => {
  act(() => root?.unmount());
  root = undefined;
  container?.remove();
  container = undefined;
  tauri.invoke.mockReset();
  tauri.listen.mockReset();
  delete internals.__TAURI_INTERNALS__;
});

async function mount(node: React.ReactNode, locale: Locale = 'en-US') {
  container = document.createElement('div');
  document.body.appendChild(container);
  root = createRoot(container);
  await act(async () => root?.render(<LanguageProvider locale={locale}>{node}</LanguageProvider>));
  return container;
}

const q = <T extends Element = HTMLElement>(selector: string) => container!.querySelector<T & HTMLElement>(selector);
const all = <T extends Element = HTMLElement>(selector: string) => [...container!.querySelectorAll<T & HTMLElement>(selector)];
const button = (label: string) => {
  const found = all<HTMLButtonElement>('button').find(b => b.textContent === label || b.getAttribute('aria-label') === label);
  if (!found) throw new Error(`no button ${label}`);
  return found;
};
const click = (element: HTMLElement) => act(async () => element.click());
const saveButton = () => q<HTMLButtonElement>('[data-checks-save]')!;
const rows = () => all('[data-check-row]');
const field = (row: number, name: string) => rows()[row]!.querySelector<HTMLInputElement>(`[data-field="${name}"]`)!;
const argValues = (row: number) => [...rows()[row]!.querySelectorAll<HTMLInputElement | HTMLTextAreaElement>('[data-field="arg"]')].map(i => i.value);
const projectSelect = () => q<HTMLSelectElement>('[data-checks-project]')!;
const confirmDialog = () => q('[data-checks-confirm]');
const escape = () => act(async () => { (document.activeElement ?? document.body).dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true })); });

async function type(element: HTMLInputElement | HTMLTextAreaElement, value: string) {
  await act(async () => {
    const proto = element instanceof HTMLTextAreaElement ? HTMLTextAreaElement.prototype : HTMLInputElement.prototype;
    Object.getOwnPropertyDescriptor(proto, 'value')!.set!.call(element, value);
    element.dispatchEvent(new Event('input', { bubbles: true }));
  });
}
async function pick(value: string) {
  await act(async () => {
    const select = projectSelect();
    Object.getOwnPropertyDescriptor(HTMLSelectElement.prototype, 'value')!.set!.call(select, value);
    select.dispatchEvent(new Event('change', { bubbles: true }));
  });
}
function deferred<T>() {
  let resolve!: (v: T) => void;
  let reject!: (e: unknown) => void;
  const promise = new Promise<T>((a, b) => { resolve = a; reject = b; });
  return { promise, resolve, reject };
}
const sent = () => calls('checks_save')[0]![1] as { projectId: string; checks: CheckDef[]; digest: string };
const add = (id: string) => click(q(`[data-template="${id}"]`)!);

describe('checkSettings IPC values', () => {
  it('mirror the Rust fixture', () => {
    expect([...TEMPLATE_IDS]).toEqual(fixture.templates);
    expect([...CHECK_EDIT_ERROR_CODES]).toEqual(fixture.error_codes);
    expect(fixture.view.checks.every(isCheckDef)).toBe(true);
    for (const platform of fixture.view.checks.flatMap(c => c.platforms)) expect(CHECK_PLATFORMS).toContain(platform);
  });

  it('every error code has its own text in both languages', () => {
    for (const code of [...CHECK_EDIT_ERROR_CODES, 'unknown_project', 'store_failed', 'starting', 'startup_failed', 'internal', 'unknown']) {
      const key = `checkSettings.error.${code}` as keyof typeof en;
      expect(en[key], key).toBeTruthy();
      expect(zh[key], key).toBeTruthy();
    }
  });
});

describe('CheckSettings', () => {
  it('loads the first project and shows its checks and what running them means', async () => {
    await mount(<CheckSettings/>);
    expect(calls('checks_load')[0]![1]).toEqual({ projectId: 'prj_A' });
    expect(field(0, 'name').value).toBe('cargo test');
    expect(field(0, 'program').value).toBe('C:\\tools\\cargo.exe');
    expect(argValues(0)).toEqual(['test', '--workspace']);
    expect(field(0, 'timeout').value).toBe('600');
    expect(container!.textContent).toContain(en['checkSettings.runsDirectly']);
    // Fields the screen does not edit are still shown, without the variable's value.
    expect(rows()[0]!.textContent).toContain('web');
    expect(rows()[0]!.textContent).toContain('CI');
    expect(saveButton().disabled).toBe(true);
  });

  it('initialProjectId preselects that project and loads its checks', async () => {
    await mount(<CheckSettings initialProjectId="prj_B"/>);
    expect(projectSelect().value).toBe('prj_B');
    expect(calls('checks_load')).toHaveLength(1);
    expect(calls('checks_load')[0]![1]).toEqual({ projectId: 'prj_B' });
  });

  it('adding a template fills a row', async () => {
    handlers.checks_load = () => ({ checks: [], digest: 'absent' });
    await mount(<CheckSettings/>);
    await add('rust_cargo_test');
    expect(rows()).toHaveLength(1);
    expect(field(0, 'name').value).toBe('cargo test');
    expect(field(0, 'program').value).toBe('C:\\tools\\cargo.exe');
    expect(argValues(0)).toEqual(['test', '--workspace']);
  });

  it('a template whose program is missing says it was not found on PATH and to fill it in', async () => {
    handlers.checks_load = () => ({ checks: [], digest: 'absent' });
    await mount(<CheckSettings/>);
    await add('python_pytest');
    expect(rows()[0]!.querySelector('[data-not-found]')!.textContent).toBe(en['checkSettings.notFound.python_pytest']);
    await add('node_npm_test');
    const node = rows()[1]!.querySelector('[data-not-found]')!.textContent!;
    expect(node).toContain('PATH');
    expect(node).toContain('npm-cli.js');
    expect(node).toContain('link');
    expect(container!.textContent).toContain('.cmd');
    await type(field(0, 'program'), 'C:\\py\\python.exe');
    expect(rows()[0]!.querySelector('[data-not-found]')).toBeNull();
  });

  it('saves with the loaded digest, keeps arguments as they are and fields it does not edit', async () => {
    await mount(<CheckSettings/>);
    await click(rows()[0]!.querySelector<HTMLButtonElement>('[data-add-arg]')!);
    await type(rows()[0]!.querySelectorAll<HTMLInputElement>('[data-field="arg"]')[2]!, ' --filter "a b"  c ');
    await click(saveButton());
    expect(sent()).toEqual({
      projectId: 'prj_A',
      digest: DIGEST,
      checks: [{ ...fixture.view.checks[0], args: ['test', '--workspace', ' --filter "a b"  c '] }],
    });
    expect(container!.textContent).toContain(en['checkSettings.saved']);
    expect(saveButton().disabled).toBe(true);
    // The next save uses the digest of the file just written.
    await type(field(0, 'name'), 'renamed');
    await click(saveButton());
    expect((calls('checks_save')[1]![1] as { digest: string }).digest).toBe('b'.repeat(64));
  });

  it('an argument with a line break keeps it', async () => {
    handlers.checks_load = () => ({ checks: [emptyDef('a', 'C:\\a.exe', ['-c', 'x\ny'])], digest: DIGEST });
    await mount(<CheckSettings/>);
    expect(argValues(0)).toEqual(['-c', 'x\ny']);
    await type(field(0, 'name'), 'b');
    await click(saveButton());
    expect(sent().checks[0]!.args).toEqual(['-c', 'x\ny']);
  });

  it('timeout and platforms: empty means the default and every platform', async () => {
    await mount(<CheckSettings/>);
    await type(field(0, 'timeout'), '');
    for (const box of rows()[0]!.querySelectorAll<HTMLInputElement>('input[type="checkbox"]:checked')) await click(box);
    await click(saveButton());
    expect(sent().checks[0]).not.toHaveProperty('timeout_secs');
    expect(sent().checks[0]).not.toHaveProperty('platforms');
  });

  it('a timeout that is not a whole number cannot be saved', async () => {
    await mount(<CheckSettings/>);
    for (const bad of ['1.5', '-1', 'abc', '99999999999999999999']) {
      await type(field(0, 'timeout'), bad);
      expect(saveButton().disabled, bad).toBe(true);
      expect(container!.textContent).toContain(en['checkSettings.badTimeout']);
    }
    await type(field(0, 'timeout'), '30');
    expect(saveButton().disabled).toBe(false);
  });

  it('removing a check saves the rest, down to an empty list', async () => {
    await mount(<CheckSettings/>);
    await click(rows()[0]!.querySelector<HTMLButtonElement>('[data-remove]')!);
    expect(rows()).toHaveLength(0);
    await click(saveButton());
    expect(sent().checks).toEqual([]);
  });

  it('checks_changed_on_disk shows the reload text and discards edits only after a confirm', async () => {
    handlers.checks_save = () => { throw { code: 'checks_changed_on_disk', message: 'x' }; };
    await mount(<CheckSettings/>);
    await type(field(0, 'name'), 'mine');
    await click(saveButton());
    expect(container!.textContent).toContain(en['checkSettings.error.checks_changed_on_disk']);
    expect(saveButton().disabled).toBe(true);

    await click(button(en['checkSettings.reload']));
    expect(confirmDialog()).not.toBeNull();
    expect(document.activeElement).toBe(button(en['checkSettings.confirm.stay']));
    await click(button(en['checkSettings.confirm.stay']));
    expect(field(0, 'name').value).toBe('mine');
    expect(calls('checks_load')).toHaveLength(1);

    await click(button(en['checkSettings.reload']));
    await click(button(en['checkSettings.confirm.discard']));
    expect(calls('checks_load')).toHaveLength(2);
    expect(field(0, 'name').value).toBe('cargo test');
    expect(container!.textContent).not.toContain(en['checkSettings.error.checks_changed_on_disk']);
  });

  it('checks_unknown_fields from a save blocks saving and says what to do', async () => {
    const code = 'checks_unknown_fields';
    handlers.checks_save = () => { throw { code, message: 'projects.prj_A[0].retries' }; };
    await mount(<CheckSettings/>);
    await type(field(0, 'name'), 'mine');
    await click(saveButton());
    const alert = q('[role="alert"]')!.textContent!;
    expect(alert).toContain('projects.prj_A[0].retries');
    expect(alert).toContain('checks.json');
    expect(saveButton().disabled).toBe(true);
    await type(field(0, 'name'), 'mine again');
    expect(saveButton().disabled).toBe(true);
    expect(button(en['checkSettings.reload'])).toBeTruthy();
  });

  it('checks_unreadable from a save may be a passing lock: saving again stays possible with the same digest', async () => {
    let locked = true;
    handlers.checks_save = () => { if (locked) throw { code: 'checks_unreadable', message: 'permission denied' }; return { digest: 'b'.repeat(64) }; };
    await mount(<CheckSettings/>);
    await type(field(0, 'name'), 'mine');
    await click(saveButton());
    expect(q('[role="alert"]')!.textContent).toContain('permission denied');
    expect(saveButton().disabled).toBe(false);
    locked = false;
    await click(saveButton());
    expect(calls('checks_save').map(c => (c[1] as { digest: string }).digest)).toEqual([DIGEST, DIGEST]);
    expect(field(0, 'name').value).toBe('mine');
    expect(container!.textContent).toContain(en['checkSettings.saved']);
  });

  it('a change of platforms alone is an unsaved change', async () => {
    await mount(<CheckSettings/>);
    await click(rows()[0]!.querySelector<HTMLInputElement>('input[type="checkbox"]')!);
    expect(saveButton().disabled).toBe(false);
    expect(container!.textContent).toContain(en['checkSettings.unsaved']);
  });

  it('checks_invalid counts the entries from 1 and names the one that was sent', async () => {
    handlers.checks_load = () => ({ checks: [emptyDef('a', 'C:\\a.exe', []), emptyDef('b', 'b.exe', [])], digest: DIGEST });
    handlers.checks_save = () => { throw { code: 'checks_invalid', message: 'invalid check 1: program must be an absolute path' }; };
    await mount(<CheckSettings/>);
    await type(field(0, 'name'), 'a2');
    await click(saveButton());
    expect(q('[role="alert"]')!.textContent).toContain('#2 b: ');
  });

  it('a failed save moves focus to the error', async () => {
    handlers.checks_save = () => { throw { code: 'checks_write_failed', message: 'x' }; };
    await mount(<CheckSettings/>);
    await type(field(0, 'name'), 'mine');
    saveButton().focus();
    await click(saveButton());
    expect(document.activeElement).toBe(q('[role="alert"]'));
  });

  it('after a reload that discards edits, focus is in the editor', async () => {
    await mount(<CheckSettings/>);
    handlers.checks_save = () => { throw { code: 'checks_changed_on_disk', message: 'x' }; };
    await type(field(0, 'name'), 'mine');
    await click(saveButton());
    const reply = deferred<unknown>();
    handlers.checks_load = () => reply.promise;
    button(en['checkSettings.reload']).focus();
    await click(button(en['checkSettings.reload']));
    await click(button(en['checkSettings.confirm.discard']));
    await act(async () => reply.resolve(view()));
    await act(() => new Promise(done => setTimeout(done, 0)));
    expect(document.activeElement).toBe(q('.check-editor'));
  });

  it('after the project list is read again, focus stays on the screen', async () => {
    handlers.checks_save = () => { throw { code: 'unknown_project', message: 'x' }; };
    await mount(<CheckSettings/>);
    await type(field(0, 'name'), 'mine');
    await click(saveButton());
    handlers.projects_list = () => [PROJECTS[1]];
    await click(button(en['checkSettings.reloadProjects']));
    await click(button(en['checkSettings.confirm.discard']));
    await act(() => new Promise(done => setTimeout(done, 0)));
    expect(projectSelect().value).toBe('prj_B');
    expect(document.activeElement).toBe(q('[data-check-settings]'));
  });

  it.each([
    ['project list', 'projects_list', () => PROJECTS],
    ['templates', 'check_templates', () => TEMPLATES],
  ] as const)('retry keeps the focus in the section: %s', async (_, command, answer) => {
    handlers[command] = () => { throw { code: 'store_failed', message: 'x' }; };
    await mount(<CheckSettings/>);
    handlers[command] = answer;
    const retry = q('[data-retry]')!;
    retry.focus();
    await click(retry);
    expect(calls(command)).toHaveLength(2);
    expect(q('[data-retry]')).toBeNull();
    expect(document.activeElement).toBe(q('[data-check-settings]'));
  });

  it('opening the section does not take the focus', async () => {
    const outside = document.body.appendChild(document.createElement('button'));
    try {
      outside.focus();
      await mount(<CheckSettings/>);
      expect(rows()).toHaveLength(1);
      expect(document.activeElement).toBe(outside);
    } finally {
      outside.remove();
    }
  });

  it('an argument with LF line breaks stays LF when its text is edited', async () => {
    handlers.checks_load = () => ({ checks: [emptyDef('a', 'C:\\a.exe', ['x\ny'])], digest: DIGEST });
    await mount(<CheckSettings/>);
    await type(rows()[0]!.querySelector<HTMLTextAreaElement>('textarea[data-field="arg"]')!, 'x\nyz');
    await click(saveButton());
    expect(sent().checks[0]!.args).toEqual(['x\nyz']);
  });

  it('an argument with mixed line breaks becomes LF when its text is edited, and is unchanged when not', async () => {
    handlers.checks_load = () => ({ checks: [emptyDef('a', 'C:\\a.exe', ['a\r\nb\nc'])], digest: DIGEST });
    await mount(<CheckSettings/>);
    await type(field(0, 'name'), 'b');
    await click(saveButton());
    expect(sent().checks[0]!.args).toEqual(['a\r\nb\nc']);
    await type(rows()[0]!.querySelector<HTMLTextAreaElement>('textarea[data-field="arg"]')!, 'a\nb\ncd');
    await click(saveButton());
    expect((calls('checks_save')[1]![1] as { checks: CheckDef[] }).checks[0]!.args).toEqual(['a\nb\ncd']);
  });

  it('an empty argument is kept', async () => {
    handlers.checks_load = () => ({ checks: [emptyDef('a', 'C:\\a.exe', ['', 'x'])], digest: DIGEST });
    await mount(<CheckSettings/>);
    expect(argValues(0)).toEqual(['', 'x']);
    await type(field(0, 'name'), 'b');
    await click(saveButton());
    expect(sent().checks[0]!.args).toEqual(['', 'x']);
  });

  it.each(['answer', 'failure'])('a late %s of an earlier load of the same project is ignored', async kind => {
    // StrictMode runs the load effect twice; without it two loads of one project never overlap.
    const replies = [deferred<unknown>(), deferred<unknown>()];
    let n = 0;
    handlers.checks_load = () => replies[n++]!.promise;
    await mount(<StrictMode><CheckSettings/></StrictMode>);
    expect(calls('checks_load').map(c => c[1])).toEqual([{ projectId: 'prj_A' }, { projectId: 'prj_A' }]);
    await act(async () => replies[1]!.resolve({ checks: [emptyDef('second', 'C:\\b.exe', [])], digest: 'c'.repeat(64) }));
    await act(async () => {
      if (kind === 'answer') replies[0]!.resolve(view());
      else replies[0]!.reject({ code: 'checks_unreadable', message: 'late' });
    });
    expect(field(0, 'name').value).toBe('second');
    expect(q('[role="alert"]')).toBeNull();
  });

  it('an argument with CRLF line breaks keeps them when its text is edited', async () => {
    handlers.checks_load = () => ({ checks: [emptyDef('a', 'C:\\a.exe', ['x\r\ny'])], digest: DIGEST });
    await mount(<CheckSettings/>);
    const arg = () => rows()[0]!.querySelector<HTMLTextAreaElement>('textarea[data-field="arg"]')!;
    await type(arg(), 'x\nyz');
    await type(arg(), 'x\ny');
    // Back to what was loaded.
    expect(saveButton().disabled).toBe(true);
    await type(arg(), 'x\nyz\nw');
    await click(saveButton());
    expect(sent().checks[0]!.args).toEqual(['x\r\nyz\r\nw']);
  });

  it('each check is a named group, told apart by number and name', async () => {
    handlers.checks_load = () => ({ checks: [emptyDef('lint', 'C:\\a.exe', []), emptyDef('', 'C:\\b.exe', [])], digest: DIGEST });
    await mount(<CheckSettings/>, 'zh-TW');
    const names = rows().map(r => r.querySelector('[role="group"]')!.getAttribute('aria-label'));
    expect(names).toEqual(['檢查 1：lint', '檢查 2']);
  });

  it('the not-found and timeout messages describe their fields', async () => {
    handlers.checks_load = () => ({ checks: [], digest: 'absent' });
    await mount(<CheckSettings/>);
    await add('python_pytest');
    await add('node_npm_test');
    const described = (e: Element) => document.getElementById(e.getAttribute('aria-describedby') ?? '')?.textContent;
    expect(described(field(0, 'program'))).toBe(en['checkSettings.notFound.python_pytest']);
    expect(described(field(1, 'program'))).toBe(en['checkSettings.notFound.node_npm_test']);
    expect(field(0, 'timeout').hasAttribute('aria-describedby')).toBe(false);
    await type(field(1, 'timeout'), 'x');
    expect(described(field(1, 'timeout'))).toBe(en['checkSettings.badTimeout']);
    await type(field(0, 'program'), 'C:\\py.exe');
    expect(field(0, 'program').hasAttribute('aria-describedby')).toBe(false);
  });

  it('the button that removes an argument is styled like the other icon buttons', async () => {
    await mount(<CheckSettings/>);
    expect(button(en['checkSettings.removeArg'].replace('{n}', '1')).classList.contains('icon-button')).toBe(true);
  });

  it('an unreadable file on load shows why, offers a reload and no save', async () => {
    let bad = true;
    handlers.checks_load = () => { if (bad) throw { code: 'checks_unreadable', message: 'not valid JSON' }; return view(); };
    await mount(<CheckSettings/>);
    expect(q('[role="alert"]')!.textContent).toContain('not valid JSON');
    expect(container!.textContent).not.toContain(en['checkSettings.loading']);
    expect(saveButton()).toBeNull();
    bad = false;
    await click(button(en['checkSettings.reload']));
    expect(rows()).toHaveLength(1);
  });

  it.each([
    ['1st reason', 'program must not be a .cmd, .bat or .ps1 shim', 'checkSettings.reason.shim'],
    ['2nd reason', 'program must be an absolute path', 'checkSettings.reason.absolute'],
    ['3rd reason', 'duplicate check name', 'checkSettings.reason.duplicate'],
  ] as const)('checks_invalid names the check and translates the %s', async (_, reason, key) => {
    handlers.checks_save = () => { throw { code: 'checks_invalid', message: `invalid check 0: ${reason}` }; };
    await mount(<CheckSettings/>, 'zh-TW');
    await type(field(0, 'name'), 'mine');
    await click(saveButton());
    const alert = q('[role="alert"]')!.textContent!;
    expect(alert).toContain('mine');
    expect(alert).toContain(zh[key]);
    // The user can correct the value and try again.
    expect(saveButton().disabled).toBe(false);
  });

  it.each([
    [{ code: 'checks_write_failed', message: 'x' }, 'checks_write_failed'],
    [{ code: 'unknown_project', message: 'x' }, 'unknown_project'],
    [{ code: 'store_failed', message: 'x' }, 'store_failed'],
    [{ code: 'starting', message: 'x' }, 'starting'],
    [{ code: 'startup_failed', message: 'x' }, 'startup_failed'],
    [{ code: 'internal', message: 'x' }, 'internal'],
    [{ code: 'something_new', message: 'boom' }, 'unknown'],
    ['invalid args `checks`', 'unknown'],
    [new Error('boom'), 'unknown'],
  ])('a load rejected with %o is explained and does not stay loading', async (rejection, code) => {
    handlers.checks_load = () => { throw rejection; };
    await mount(<CheckSettings/>);
    const message = typeof rejection === 'string' ? rejection : rejection.message;
    expect(q('[role="alert"]')!.textContent).toContain(en[`checkSettings.error.${code}` as keyof typeof en].replace('{message}', message));
    expect(container!.textContent).not.toContain(en['checkSettings.loading']);
  });

  it('a reply of the wrong shape is an error, not a blank list', async () => {
    handlers.checks_load = () => ({ checks: [{ name: 1 }], digest: 'x' });
    await mount(<CheckSettings/>);
    expect(q('[role="alert"]')!.textContent).toContain('unexpected shape');
    expect(saveButton()).toBeNull();
  });

  it('a failed project list or template list can be retried', async () => {
    let fail = true;
    handlers.projects_list = () => { if (fail) throw { code: 'store_failed', message: 'x' }; return PROJECTS; };
    handlers.check_templates = () => { if (fail) throw 'no templates'; return TEMPLATES; };
    await mount(<CheckSettings/>);
    expect(container!.textContent).toContain(en['checkSettings.error.store_failed']);
    expect(container!.textContent).toContain('no templates');
    expect(container!.textContent).not.toContain(en['checkSettings.loading']);
    fail = false;
    for (const retry of all<HTMLButtonElement>('[data-retry]')) await click(retry);
    expect(rows()).toHaveLength(1);
    expect(q('[data-template="custom"]')).not.toBeNull();
  });

  it('with no project it says to add one', async () => {
    handlers.projects_list = () => [];
    await mount(<CheckSettings/>);
    expect(container!.textContent).toContain(en['checkSettings.noProject']);
    expect(calls('checks_load')).toHaveLength(0);
  });

  it('unknown_project offers to read the project list again, after a confirm when there are edits', async () => {
    handlers.checks_save = () => { throw { code: 'unknown_project', message: 'x' }; };
    await mount(<CheckSettings/>);
    await type(field(0, 'name'), 'mine');
    await click(saveButton());
    handlers.projects_list = () => [PROJECTS[1]];
    await click(button(en['checkSettings.reloadProjects']));
    expect(calls('projects_list')).toHaveLength(1);
    await click(button(en['checkSettings.confirm.discard']));
    expect(projectSelect().value).toBe('prj_B');
    expect(field(0, 'name').value).toBe('cargo test');
  });

  it('switching project with unsaved edits asks first', async () => {
    await mount(<CheckSettings/>);
    await type(field(0, 'name'), 'mine');
    await pick('prj_B');
    expect(confirmDialog()).not.toBeNull();
    expect(calls('checks_load')).toHaveLength(1);
    await click(button(en['checkSettings.confirm.stay']));
    expect(projectSelect().value).toBe('prj_A');
    expect(field(0, 'name').value).toBe('mine');
    await pick('prj_B');
    await click(button(en['checkSettings.confirm.discard']));
    expect(projectSelect().value).toBe('prj_B');
    expect(calls('checks_load')[1]![1]).toEqual({ projectId: 'prj_B' });
    expect(field(0, 'name').value).toBe('cargo test');
  });

  it('a late reply for the previous project does not replace the new one', async () => {
    const slow = deferred<unknown>();
    handlers.checks_load = args => args.projectId === 'prj_A' ? slow.promise
      : { checks: [emptyDef('beta check', 'C:\\b.exe', [])], digest: 'c'.repeat(64) };
    await mount(<CheckSettings/>);
    await pick('prj_B');
    await act(async () => slow.resolve(view()));
    expect(field(0, 'name').value).toBe('beta check');
    await type(field(0, 'name'), 'x');
    await click(saveButton());
    expect(sent()).toMatchObject({ projectId: 'prj_B', digest: 'c'.repeat(64) });
  });

  it('while saving, everything that could change or lose the edits is disabled', async () => {
    const saving = deferred<unknown>();
    handlers.checks_save = () => saving.promise;
    await mount(<CheckSettings/>);
    await type(field(0, 'name'), 'mine');
    await click(saveButton());
    expect(saveButton().disabled).toBe(true);
    expect(projectSelect().disabled).toBe(true);
    expect(field(0, 'name').matches(':disabled')).toBe(true);
    await click(saveButton());
    expect(calls('checks_save')).toHaveLength(1);
    await act(async () => saving.resolve({ digest: 'b'.repeat(64) }));
    expect(field(0, 'name').matches(':disabled')).toBe(false);
  });
});

describe('SettingsView Checks section', () => {
  const tab = (label: string) => all<HTMLButtonElement>('.settings-nav button').find(b => b.textContent === label)!;

  async function dirty(onClose = vi.fn()) {
    await mount(<SettingsView initialSection="checks" onClose={onClose}/>);
    await type(field(0, 'name'), 'mine');
    return onClose;
  }

  it('renders CheckSettings and passes the project on', async () => {
    expect(SETTINGS_SECTIONS).toContain('checks');
    await mount(<SettingsView initialSection="checks" initialProjectId="prj_B" onClose={() => undefined}/>);
    expect(q('[data-check-settings]')).not.toBeNull();
    expect(projectSelect().value).toBe('prj_B');
  });

  it('closes without asking when nothing was changed', async () => {
    const onClose = vi.fn();
    await mount(<SettingsView initialSection="checks" onClose={onClose}/>);
    await click(button(en['settings.close']));
    expect(onClose).toHaveBeenCalledTimes(1);
  });

  it.each([['the close button', () => click(button(en['settings.close']))], ['Escape', escape]])('%s with unsaved edits asks first', async (_, close) => {
    const onClose = await dirty();
    await close();
    expect(confirmDialog()).not.toBeNull();
    expect(onClose).not.toHaveBeenCalled();
    // Escape closes only the question.
    await escape();
    expect(confirmDialog()).toBeNull();
    expect(onClose).not.toHaveBeenCalled();
    expect(field(0, 'name').value).toBe('mine');
    await close();
    await click(button(en['checkSettings.confirm.discard']));
    expect(onClose).toHaveBeenCalledTimes(1);
  });

  it('switching section with unsaved edits asks first', async () => {
    await dirty();
    await click(tab(en['settings.section.agents']));
    expect(q('[data-check-settings]')).not.toBeNull();
    await click(button(en['checkSettings.confirm.stay']));
    expect(field(0, 'name').value).toBe('mine');
    await click(tab(en['settings.section.agents']));
    await click(button(en['checkSettings.confirm.discard']));
    expect(q('[data-check-settings]')).toBeNull();
    expect(q('[data-adapter-settings]')).not.toBeNull();
    // Nothing is dirty any more.
    await click(tab(en['settings.section.checks']));
    expect(field(0, 'name').value).toBe('cargo test');
    await click(tab(en['settings.section.agents']));
    expect(confirmDialog()).toBeNull();
  });

  it('leaving for Approvals with unsaved edits asks first too', async () => {
    handlers.policy_settings_load = () => policyFixture.view;
    await dirty();
    await click(tab(en['settings.section.approvals']));
    expect(q('[data-policy-settings]')).toBeNull();
    await click(button(en['checkSettings.confirm.discard']));
    expect(q('[data-check-settings]')).toBeNull();
    expect(q('[data-policy-settings]')).not.toBeNull();
  });

  const tabKey = async (shiftKey = false) => {
    const event = new KeyboardEvent('keydown', { key: 'Tab', shiftKey, bubbles: true, cancelable: true });
    await act(async () => { document.activeElement!.dispatchEvent(event); });
    return event;
  };

  it('Tab from the saved note, behind the last control, stays in the dialog', async () => {
    await dirty();
    await click(saveButton());
    const note = q('.adapter-saved')!;
    expect(document.activeElement).toBe(note);
    expect((await tabKey()).defaultPrevented).toBe(true);
    expect(document.activeElement).toBe(button(en['settings.close']));
    // Shift+Tab from there is the browser's own: the note has controls before it.
    note.focus();
    expect((await tabKey(true)).defaultPrevented).toBe(false);
  });

  it.each(SETTINGS_SECTIONS)('Shift+Tab from the heading, in front of the first control, stays in the dialog (%s)', async section => {
    await mount(<SettingsView initialSection={section} onClose={() => undefined}/>);
    const heading = q('#settings-title')!;
    expect(document.activeElement).toBe(heading);
    expect((await tabKey()).defaultPrevented).toBe(false);
    expect((await tabKey(true)).defaultPrevented).toBe(true);
    const inside = q('[data-settings-view]')!;
    expect(inside.contains(document.activeElement)).toBe(true);
    expect(document.activeElement).not.toBe(heading);
  });

  it('Tab while a save is running, with every control disabled, stays in the dialog', async () => {
    const saving = deferred<unknown>();
    handlers.checks_save = () => saving.promise;
    await dirty();
    saveButton().focus();
    await click(saveButton());
    // Not on the button that is now disabled: a browser would move that to <body>, outside the key handler.
    expect(document.activeElement).toBe(q('.check-editor'));
    for (const shift of [false, true]) expect((await tabKey(shift)).defaultPrevented).toBe(true);
    await act(async () => saving.resolve({ digest: 'b'.repeat(64) }));
  });

  it('cannot be left while a save is running', async () => {
    const saving = deferred<unknown>();
    handlers.checks_save = () => saving.promise;
    const onClose = await dirty();
    await click(saveButton());
    expect(button(en['settings.close']).disabled).toBe(true);
    expect(tab(en['settings.section.agents']).disabled).toBe(true);
    await escape();
    expect(onClose).not.toHaveBeenCalled();
    await act(async () => saving.reject({ code: 'checks_write_failed', message: 'x' }));
    expect(q('[role="alert"]')!.textContent).toBe(en['checkSettings.error.checks_write_failed']);
    expect(button(en['settings.close']).disabled).toBe(false);
  });
});
