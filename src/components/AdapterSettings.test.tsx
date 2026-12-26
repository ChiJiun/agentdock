import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const tauri = vi.hoisted(() => ({ invoke: vi.fn() }));
vi.mock('@tauri-apps/api/core', () => ({ invoke: tauri.invoke }));

import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import reportFixture from '../../src-tauri/tests/fixtures/ipc/adapter_report.json';
import previewFixture from '../../src-tauri/tests/fixtures/ipc/launch_preview.json';
import { AdapterSettings, ADAPTER_ERRORS, ANTIGRAVITY_LINKS, REPORT_ERRORS, droppedArgs, fixEntry, isAdded, normalizePath, planSave } from './AdapterSettings';
import { LanguageProvider } from '../i18n/context';
import type { Locale } from '../i18n/language';
import { catalogs } from '../i18n/messages';
import {
  ANTIGRAVITY_TERMS_VERSION, MODE_STATUSES, PROBE_STAGES, isAdapterReportView, isLaunchPreview, lastAdapterReports,
  type AdapterConfig, type AdapterReportView, type Candidate,
} from '../ipc/adapters';

(globalThis as typeof globalThis & { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const internals = window as unknown as Record<string, unknown>;
let root: Root | undefined;
let container: HTMLDivElement | undefined;

const claude: AdapterConfig = {
  id: 'claude',
  label: 'Claude Code',
  launch: { type: 'node_script', node: 'C:\\nodejs\\node.exe', script: 'C:\\npm\\node_modules\\@agentclientprotocol\\claude-agent-acp\\dist\\index.js' },
  args: [],
  auth_env_names: [],
  extra_env: [],
  permission_mode: 'acceptEdits',
  client_fs: false,
};

const detected: Candidate = {
  suggested: {
    id: 'codex', label: 'Codex', launch: { type: 'executable', program: 'C:\\npm\\codex-acp.exe' },
    args: ['--acp'], auth_env_names: ['OPENAI_API_KEY'], extra_env: [], client_fs: false,
  },
  source: 'npm global (codex-acp 0.3.1)',
};

/** The shared Rust fixture, checked by the type guard before any test uses it. */
function report(overrides: Partial<AdapterReportView> = {}): AdapterReportView {
  const value: unknown = { ...structuredClone(reportFixture.report), ...overrides };
  if (!isAdapterReportView(value)) throw new Error('adapter_report.json does not match AdapterReportView');
  return value;
}

const preview = previewFixture.preview;

type Handler = (args: Record<string, unknown> | undefined) => unknown;

function backend(over: Record<string, Handler> = {}) {
  const handlers: Record<string, Handler> = {
    adapters_list: () => ({ version: 1, adapters: [structuredClone(claude)] }),
    adapters_discover: () => [],
    adapter_test: () => report(),
    adapter_launch_preview: () => preview,
    adapters_save: () => undefined,
    ...over,
  };
  tauri.invoke.mockImplementation(async (command: string, args?: Record<string, unknown>) => {
    const handler = handlers[command];
    if (!handler) throw { code: 'internal', message: `unmocked ${command}` };
    return handler(args);
  });
}

function calls(command: string): (Record<string, unknown> | undefined)[] {
  return tauri.invoke.mock.calls.filter(c => c[0] === command).map(c => c[1] as Record<string, unknown> | undefined);
}

async function render(locale: Locale = 'en-US', onReport?: (r: AdapterReportView) => void) {
  container = document.createElement('div');
  document.body.appendChild(container);
  root = createRoot(container);
  await act(async () => {
    root?.render(<LanguageProvider locale={locale}><AdapterSettings onReport={onReport}/></LanguageProvider>);
  });
  return container;
}

function button(parent: HTMLElement, label: string): HTMLButtonElement {
  const found = [...parent.querySelectorAll('button')].find(b => b.textContent?.trim() === label);
  if (!found) throw new Error(`no button "${label}" in: ${parent.textContent}`);
  return found;
}

function row(page: HTMLElement, id = 'claude'): HTMLElement {
  const found = page.querySelector<HTMLElement>(`[data-adapter-id="${id}"]`);
  if (!found) throw new Error(`no row ${id}`);
  return found;
}

function candidate(page: HTMLElement, id: string): HTMLElement {
  const found = page.querySelector<HTMLElement>(`[data-candidate-id="${id}"]`);
  if (!found) throw new Error(`no detected ${id}`);
  return found;
}

async function click(el: HTMLElement) {
  await act(async () => el.click());
}

async function type(input: HTMLInputElement | HTMLTextAreaElement, value: string) {
  await act(async () => {
    const proto = input instanceof HTMLTextAreaElement ? HTMLTextAreaElement.prototype : HTMLInputElement.prototype;
    Object.getOwnPropertyDescriptor(proto, 'value')!.set!.call(input, value);
    input.dispatchEvent(new Event('input', { bubbles: true }));
  });
}

async function testConnection(page: HTMLElement, id = 'claude') {
  await click(button(row(page, id), 'Test connection'));
}

const en = catalogs['en-US'];
const zh = catalogs['zh-TW'];

beforeEach(() => {
  internals.__TAURI_INTERNALS__ = {};
  backend();
});

afterEach(() => {
  act(() => root?.unmount());
  root = undefined;
  container?.remove();
  container = undefined;
  tauri.invoke.mockReset();
  delete internals.__TAURI_INTERNALS__;
});

describe('adapters IPC contract', () => {
  it('value lists and shapes match the shared fixtures', () => {
    expect([...PROBE_STAGES]).toEqual(reportFixture.stages);
    expect([...MODE_STATUSES]).toEqual(reportFixture.mode_statuses);
    expect(Object.keys(REPORT_ERRORS).sort()).toEqual([...reportFixture.report_error_codes].sort());
    expect(Object.keys(ADAPTER_ERRORS).sort()).toEqual([...reportFixture.error_codes].sort());
    expect(Object.keys(ADAPTER_ERRORS).sort()).toEqual([...previewFixture.error_codes].sort());
    expect(ANTIGRAVITY_TERMS_VERSION).toBe(reportFixture.antigravity.terms_version);
    for (const catalog of [en, zh]) {
      expect(catalog['adapters.failure.agent_version_unsupported']).toContain(reportFixture.antigravity.min_version);
    }
    expect(isAdapterReportView(reportFixture.report)).toBe(true);
    expect(isLaunchPreview(preview)).toBe(true);
    const { stderr_withheld: _, ...withoutWithheld } = reportFixture.report;
    expect(isAdapterReportView(withoutWithheld)).toBe(false);
    expect(isAdapterReportView({ ...reportFixture.report, stage: 'connected' })).toBe(false);
  });

  it('every error code has its own text in both languages', () => {
    for (const map of [ADAPTER_ERRORS, REPORT_ERRORS] as const) {
      const keys = Object.values(map);
      expect(new Set(keys).size).toBe(keys.length);
      for (const catalog of [en, zh]) {
        const texts = keys.map(k => catalog[k]);
        expect(texts.every(t => t.trim() !== '')).toBe(true);
        expect(new Set(texts).size).toBe(texts.length);
      }
    }
  });
});

describe('AdapterSettings', () => {
  it('test connection reports once and keeps the last report in memory', async () => {
    const onReport = vi.fn();
    const page = await render('en-US', onReport);
    await testConnection(page);
    expect(calls('adapter_test')).toEqual([{ adapterId: 'claude' }]);
    expect(onReport).toHaveBeenCalledTimes(1);
    expect(onReport).toHaveBeenCalledWith(report());
    expect(lastAdapterReports().get('claude')).toEqual(report());
    expect(row(page).textContent).toContain('Connection test passed');
    expect(row(page).textContent).toContain('claude-agent-acp');
    expect(row(page).textContent).toContain('Version: not reported');
  });

  it('a test that only reached initialize never says connected', async () => {
    backend({ adapter_test: () => report({ stage: 'initialize', error_code: 'session_failed', saved_mode_status: 'not_set', modes: [] }) });
    const page = await render();
    await testConnection(page);
    expect(row(page).textContent).not.toContain('Connection test passed');
    expect(row(page).textContent).toContain(en['adapters.failure.session_failed']);
  });

  it('the mode selector lists exactly the reported modes plus "Do not set a mode" and preselects nothing', async () => {
    const page = await render();
    const radios = () => [...row(page).querySelectorAll<HTMLInputElement>('input[type="radio"]')];
    expect(radios().length).toBe(0);
    expect(row(page).textContent).toContain(en['adapters.mode.disabled']);
    await testConnection(page);
    const labels = radios().map(r => r.closest('label')?.textContent?.trim());
    expect(labels).toEqual(['default', 'plan', 'Do not set a mode']);
    expect(radios().some(r => r.checked)).toBe(false);
    expect(row(page).textContent).toContain('The agent starts in: default');
    expect(row(page).textContent).not.toContain('Policy not enforced');
  });

  it('a forbidden current mode shows "Policy not enforced" and is neither listed nor preselected', async () => {
    backend({ adapter_test: () => report({ current_mode: 'bypassPermissions', current_mode_forbidden: true, saved_mode: null, saved_mode_status: 'not_set' }) });
    const page = await render();
    await testConnection(page);
    expect(row(page).textContent).toContain('Policy not enforced');
    const radios = [...row(page).querySelectorAll<HTMLInputElement>('input[type="radio"]')];
    expect(radios.map(r => r.value)).not.toContain('bypassPermissions');
    expect(radios.some(r => r.checked)).toBe(false);
  });

  it('an unavailable saved mode warns, and its proposal saves permission_mode null only after confirmation', async () => {
    let stored: AdapterConfig[] = [structuredClone(claude)];
    backend({
      adapters_list: () => ({ version: 1, adapters: structuredClone(stored) }),
      adapters_save: args => { stored = (args!.file as { adapters: AdapterConfig[] }).adapters; },
    });
    const page = await render();
    await testConnection(page);
    expect(row(page).textContent).toContain(en['adapters.mode.unavailable'].replace('{mode}', 'acceptEdits'));
    await click(button(row(page), en['adapters.mode.propose']));
    expect(calls('adapters_save')).toEqual([]);
    const shown = page.querySelector<HTMLElement>('[data-launch-preview]');
    expect(shown?.textContent).toContain(preview.program);
    await click(button(shown!, 'Save and allow this launch'));
    const saved = calls('adapters_save');
    expect(saved.length).toBe(1);
    const file = saved[0]!.file as { adapters: AdapterConfig[] };
    expect(file.adapters[0]!.permission_mode).toBeNull();
    expect(saved[0]!.shownDigests).toEqual({ claude: preview.digest });
    // The report predates the save: it no longer describes the saved mode.
    expect(row(page).textContent).toContain('Saved mode: none');
    expect(row(page).textContent).toContain('For review sessions AgentDock sets a mode itself');
    expect(row(page).textContent).not.toContain(en['adapters.mode.unavailable'].replace('{mode}', 'acceptEdits'));
  });

  it('a forbidden saved mode warns with its own text', async () => {
    backend({
      adapters_list: () => ({ version: 1, adapters: [{ ...claude, permission_mode: 'bypassPermissions' }] }),
      adapter_test: () => report({ saved_mode: 'bypassPermissions', saved_mode_status: 'forbidden' }),
    });
    const page = await render();
    await testConnection(page);
    expect(row(page).textContent).toContain(en['adapters.mode.forbidden'].replace('{mode}', 'bypassPermissions'));
    expect(button(row(page), en['adapters.mode.propose'])).toBeTruthy();
  });

  it('the texts about agents claim only what AgentDock does itself, not which mode an agent runs in', () => {
    const claims = /never (starts|runs) an agent|always runs this agent|always apply|絕不會?(用|這樣|透過)|一律用「default」|一定會套用/;
    for (const catalog of [en, zh]) {
      expect(Object.entries(catalog).filter(([key, text]) => key.startsWith('adapters.') && claims.test(text))).toEqual([]);
      for (const key of ['adapters.mode.forbidden', 'adapters.error.adapter_forbidden_mode'] as const) {
        expect(catalog[key]).toMatch(/AgentDock (does not apply|不會套用)/);
      }
    }
  });

  it('choosing a mode saves nothing until "Save mode" and the launch confirmation', async () => {
    const page = await render();
    await testConnection(page);
    const plan = row(page).querySelector<HTMLInputElement>('input[type="radio"][value="plan"]')!;
    await click(plan);
    expect(calls('adapter_launch_preview')).toEqual([]);
    await click(button(row(page), 'Save mode'));
    expect(calls('adapters_save')).toEqual([]);
    expect((calls('adapter_launch_preview')[0]!.config as AdapterConfig).permission_mode).toBe('plan');
    await click(button(page.querySelector<HTMLElement>('[data-launch-preview]')!, 'Cancel'));
    expect(page.querySelector('[data-launch-preview]')).toBeNull();
    expect(calls('adapters_save')).toEqual([]);
  });

  describe('launch confirmation placement', () => {
    const original = Element.prototype.scrollIntoView;
    const scroll = vi.fn();
    beforeEach(() => { scroll.mockReset(); Element.prototype.scrollIntoView = scroll; });
    afterEach(() => { Element.prototype.scrollIntoView = original; });

    async function pickPlan(page: HTMLElement, id = 'claude') {
      await click(row(page, id).querySelector<HTMLInputElement>('input[type="radio"][value="plan"]')!);
      expect(button(row(page, id), 'Save mode').disabled).toBe(false);
      await click(button(row(page, id), 'Save mode'));
    }

    it('"Save mode" shows the confirmation inside that row, focused and scrolled into view', async () => {
      const page = await render();
      await testConnection(page);
      expect(lastAdapterReports().get('claude')?.stage).toBe('done');
      await pickPlan(page);
      const shown = row(page).querySelector<HTMLElement>('[data-launch-preview]');
      expect(shown).not.toBeNull();
      expect(document.activeElement).toBe(shown!.querySelector('h5'));
      expect(scroll.mock.contexts).toContain(shown);
      expect(scroll).toHaveBeenCalledWith({ block: 'nearest' });
      expect(calls('adapters_save')).toEqual([]);
      await click(button(shown!, 'Save and allow this launch'));
      expect(calls('adapters_save')).toHaveLength(1);
      const saved = calls('adapters_save')[0]!;
      expect((saved.file as { adapters: AdapterConfig[] }).adapters[0]!.permission_mode).toBe('plan');
      expect(saved.shownDigests).toEqual({ claude: preview.digest });
    });

    it('moves the confirmation to the top when the row it belongs to is gone from the file', async () => {
      const other: AdapterConfig = { ...structuredClone(claude), id: 'other', label: 'Other' };
      let stored = [structuredClone(claude), structuredClone(other)];
      backend({ adapters_list: () => ({ version: 1, adapters: structuredClone(stored) }) });
      const page = await render();
      await testConnection(page);
      await testConnection(page, 'other');
      await pickPlan(page);
      expect(row(page).querySelector('[data-launch-preview]')).not.toBeNull();
      // Another window removed `claude` and already saved the mode picked for `other`.
      stored = [{ ...other, permission_mode: 'plan' }];
      const reads = calls('adapters_list').length;
      await pickPlan(page, 'other');
      expect(calls('adapters_list')).toHaveLength(reads + 1);
      expect(page.querySelector('[data-adapter-id="claude"]')).toBeNull();
      const shown = page.querySelector<HTMLElement>('[data-launch-preview]');
      expect(shown).not.toBeNull();
      expect(shown!.closest('[data-adapter-id]')).toBeNull();
    });
  });

  it('auth_required lists each method as text with the terminal hint and no mode warning', async () => {
    backend({
      adapter_test: () => report({
        stage: 'initialize', error_code: 'auth_required', modes: [], current_mode: null,
        auth_methods: [{ id: 'claude-login', name: '<b>Log in with Claude</b>' }, { id: 'api-key', name: null }],
        saved_mode_status: 'unavailable',
      }),
    });
    const page = await render();
    await testConnection(page);
    const text = row(page).textContent ?? '';
    expect(text).toContain('<b>Log in with Claude</b>');
    expect(row(page).querySelector('b')).toBeNull();
    expect(text).toContain('api-key');
    expect(text).toContain(en['adapters.report.authHint']);
    expect(text).not.toContain(en['adapters.mode.unavailable'].replace('{mode}', 'acceptEdits'));
    expect(row(page).querySelectorAll('input[type="radio"]').length).toBe(0);
  });

  it('init_timeout at stage initialize says session/new did not answer', async () => {
    backend({ adapter_test: () => report({ stage: 'initialize', error_code: 'init_timeout', modes: [], stderr_tail: 'waiting' }) });
    const page = await render();
    await testConnection(page);
    expect(row(page).textContent).toContain(en['adapters.failure.sessionTimeout']);
    expect(row(page).textContent).not.toContain(en['adapters.failure.init_timeout']);
  });

  it('stderr_tail renders as text under "The agent printed:"', async () => {
    backend({ adapter_test: () => report({ stage: 'spawn', error_code: 'exited', modes: [], stderr_tail: '<img src=x onerror=alert(1)> node: bad option' }) });
    const page = await render();
    await testConnection(page);
    const pre = row(page).querySelector('pre');
    expect(pre?.textContent).toBe('<img src=x onerror=alert(1)> node: bad option');
    expect(row(page).querySelector('img')).toBeNull();
    expect(row(page).textContent).toContain('The agent printed:');
  });

  it('withheld stderr is never described as the agent printing nothing', async () => {
    backend({ adapter_test: () => report({ stage: 'spawn', error_code: 'exited', modes: [], stderr_tail: null, stderr_withheld: true }) });
    const page = await render();
    await testConnection(page);
    expect(row(page).textContent).toContain(en['adapters.report.stderrWithheld']);
    expect(row(page).textContent).not.toContain(en['adapters.report.stderrNone']);

    backend({ adapter_test: () => report({ stage: 'spawn', error_code: 'exited', modes: [], stderr_tail: null, stderr_withheld: false }) });
    await testConnection(page);
    expect(row(page).textContent).toContain(en['adapters.report.stderrNone']);
    expect(row(page).textContent).not.toContain(en['adapters.report.stderrWithheld']);
  });

  it('scratch_unavailable never asks to delete the adapter folder (it may be a link) in both languages', async () => {
    backend({ adapter_test: () => { throw { code: 'scratch_unavailable', message: 'the test folder is not usable' }; } });
    let page = await render();
    await testConnection(page);
    expect(row(page).querySelector('[role="alert"]')?.textContent).toBe(en['adapters.error.scratch_unavailable']);
    act(() => root?.unmount());
    page = await render('zh-TW');
    await click(button(row(page), zh['adapters.test']));
    expect(row(page).querySelector('[role="alert"]')?.textContent).toBe(zh['adapters.error.scratch_unavailable']);
    for (const catalog of [en, zh]) {
      expect(catalog['adapters.error.scratch_unavailable']).not.toContain('{id}');
      expect(catalog['adapters.error.scratch_unavailable']).toContain('adapter-test');
    }
  });

  it('detected agents show the launch preview (program and every argument) before saving with its digest', async () => {
    backend({ adapters_discover: () => [detected] });
    const page = await render();
    await click(button(candidate(page, 'codex'), 'Add'));
    expect(calls('adapter_launch_preview')).toEqual([{ config: detected.suggested }]);
    expect(calls('adapters_save')).toEqual([]);
    const shown = page.querySelector<HTMLElement>('[data-launch-preview]')!;
    expect(shown.closest('[data-adapter-id]')).toBeNull();
    expect(shown.textContent).toContain(preview.program);
    for (const arg of preview.args) expect([...shown.querySelectorAll('li')].map(li => li.textContent)).toContain(arg);
    for (const name of preview.env_names) expect(shown.textContent).toContain(name);
    expect(shown.textContent).toContain("The task's worktree");
    await click(button(shown, 'Save and allow this launch'));
    const saved = calls('adapters_save')[0]!;
    expect((saved.file as { adapters: AdapterConfig[] }).adapters.map(a => a.id)).toEqual(['claude', 'codex']);
    expect(saved.shownDigests).toEqual({ codex: preview.digest });
  });

  it('a detected install with the id of another saved install is added under a free id; the saved one shows as added', async () => {
    const gemini = (id: string, label: string, script: string): Candidate => ({
      suggested: { id, label, launch: { type: 'node_script', node: 'C:\\nodejs\\node.exe', script }, args: ['--acp'], auth_env_names: [], extra_env: [], client_fs: false },
      source: label,
    });
    const nvm = 'C:\\Users\\u\\AppData\\Local\\nvm\\installs\\v24.21.0\\node_modules\\@google\\gemini-cli\\bundle\\gemini.js';
    const roaming = 'C:\\Users\\u\\AppData\\Roaming\\npm\\node_modules\\@google\\gemini-cli\\bundle\\gemini.js';
    const saved: AdapterConfig = { ...claude, id: 'gemini', label: 'Gemini CLI (0.44.0)', args: ['--acp'], launch: { type: 'node_script', node: 'C:\\nodejs\\node.exe', script: roaming.toUpperCase().replace('NODE_MODULES', 'node_modules') } };
    backend({
      adapters_list: () => ({ version: 1, adapters: [structuredClone(saved)] }),
      adapters_discover: () => [gemini('gemini', 'Gemini CLI (0.60.0)', nvm), gemini('gemini-2', 'Gemini CLI (0.44.0)', roaming)],
    });
    const page = await render();
    expect(button(candidate(page, 'gemini-2'), 'Already added').disabled).toBe(true);
    await click(button(candidate(page, 'gemini'), 'Add'));
    const config = calls('adapter_launch_preview')[0]!.config as AdapterConfig;
    expect(config.label).toBe('Gemini CLI (0.60.0)');
    expect(config.id).toBe('gemini-2');
    await click(button(page.querySelector<HTMLElement>('[data-launch-preview]')!, 'Save and allow this launch'));
    const file = calls('adapters_save')[0]!.file as { adapters: AdapterConfig[] };
    expect(file.adapters.map(a => a.id)).toEqual(['gemini', 'gemini-2']);
    expect(file.adapters[0]).toEqual(saved);
  });

  it('a launch already saved by another window when Add is pressed is not saved twice', async () => {
    let listed = 0;
    backend({
      adapters_list: () => {
        listed += 1;
        return { version: 1, adapters: [structuredClone(claude), ...(listed > 1 ? [{ ...structuredClone(detected.suggested), id: 'codex-other' }] : [])] };
      },
      adapters_discover: () => [detected],
    });
    const page = await render();
    await click(button(candidate(page, 'codex'), 'Add'));
    expect(calls('adapter_launch_preview')).toEqual([]);
    expect(page.querySelector('[data-launch-preview]')).toBeNull();
    expect(page.textContent).toContain(en['adapters.noChanges']);
    expect(calls('adapters_save')).toEqual([]);
  });

  it('a verbatim \\\\?\\ path and the plain path are the same launch', () => {
    expect(normalizePath('\\\\?\\C:\\Npm\\x.js')).toBe(normalizePath('c:/npm/x.js'));
    const saved: AdapterConfig = { ...claude, launch: { type: 'executable', program: 'C:\\x\\a.exe' } };
    expect(isAdded([saved], { ...saved, id: 'other', launch: { type: 'executable', program: '\\\\?\\C:\\x\\a.exe' } })).toBe(true);
    expect(isAdded([saved], { ...saved, id: 'other', launch: { type: 'executable', program: 'C:\\x\\b.exe' } })).toBe(false);
  });

  it('the Node script offered for a shim is the one installed beside it, never another version', async () => {
    const shim: AdapterConfig = { ...claude, launch: { type: 'executable', program: 'C:\\old\\claude-agent-acp.cmd' } };
    const elsewhere: Candidate = { suggested: { ...claude, permission_mode: undefined }, source: 'npm global' };
    backend({
      adapters_list: () => ({ version: 1, adapters: [shim] }),
      adapters_discover: () => [elsewhere],
      adapter_test: () => { throw { code: 'adapter_shim', message: 'shim' }; },
    });
    const page = await render();
    await testConnection(page);
    expect([...row(page).querySelectorAll('button')].map(b => b.textContent)).not.toContain('Use the detected Node script');
  });

  it('maps cwd_rule to zh-TW', async () => {
    backend({ adapters_discover: () => [detected] });
    const page = await render('zh-TW');
    await click(button(candidate(page, 'codex'), zh['adapters.detected.add']));
    expect(page.querySelector('[data-launch-preview]')?.textContent).toContain(zh['adapters.cwd.taskWorktree']);
  });

  it('launch_preview_changed on save is explained and the confirmation is dropped', async () => {
    backend({ adapters_discover: () => [detected], adapters_save: () => { throw { code: 'launch_preview_changed', message: 'x' }; } });
    const page = await render();
    await click(button(candidate(page, 'codex'), 'Add'));
    await click(button(page.querySelector<HTMLElement>('[data-launch-preview]')!, 'Save and allow this launch'));
    expect(page.querySelector('[data-launch-preview]')).toBeNull();
    expect(page.textContent).toContain(en['adapters.error.launch_preview_changed']);
  });

  it('an empty detected list shows the help text, "Add manually" and "Search again"', async () => {
    const page = await render();
    expect(page.textContent).toContain('@agentclientprotocol/claude-agent-acp');
    expect(page.textContent).toContain('@agentclientprotocol/codex-acp');
    expect(page.textContent).toContain('Node.js 22');
    await click(button(page, 'Search again'));
    expect(calls('adapters_discover').length).toBe(2);
    expect(button(page, 'Add manually')).toBeTruthy();
  });

  it('the manual node_script form builds the config and goes through the same preview', async () => {
    const page = await render();
    await click(button(page, 'Add manually'));
    const form = page.querySelector<HTMLFormElement>('form[data-manual-adapter]')!;
    const field = (name: string) => form.querySelector<HTMLInputElement>(`[name="${name}"]`)!;
    await type(field('id'), 'gemini');
    await type(field('label'), 'Gemini CLI');
    await click(form.querySelector<HTMLInputElement>('input[name="kind"][value="node_script"]')!);
    await type(field('node'), 'C:\\nodejs\\node.exe');
    await type(field('script'), 'C:\\npm\\node_modules\\@google\\gemini-cli\\dist\\index.js');
    await type(form.querySelector<HTMLTextAreaElement>('textarea[name="args"]')!, '--experimental-acp\n\n  --debug  \n');
    await click(button(form, 'Review launch'));
    expect(calls('adapter_launch_preview')).toEqual([{
      config: {
        id: 'gemini', label: 'Gemini CLI',
        launch: { type: 'node_script', node: 'C:\\nodejs\\node.exe', script: 'C:\\npm\\node_modules\\@google\\gemini-cli\\dist\\index.js' },
        args: ['--experimental-acp', '--debug'], auth_env_names: [], extra_env: [], client_fs: false,
      },
    }]);
    expect(page.querySelector('[data-launch-preview]')).not.toBeNull();
    expect(calls('adapters_save')).toEqual([]);
  });

  it('a .cmd shim is refused with the existing text and the detected Node script can replace it', async () => {
    const shim: AdapterConfig = { ...claude, launch: { type: 'executable', program: 'C:\\npm\\claude-agent-acp.cmd' } };
    const node: Candidate = { suggested: { ...claude, permission_mode: undefined }, source: 'npm global' };
    backend({
      adapters_list: () => ({ version: 1, adapters: [shim] }),
      adapters_discover: () => [node],
      adapter_test: () => { throw { code: 'adapter_shim', message: 'program cannot be a .cmd/.bat/.ps1 shim' }; },
    });
    const page = await render();
    await testConnection(page);
    expect(row(page).querySelector('[role="alert"]')?.textContent).toBe(en['adapters.error.adapter_shim']);
    await click(button(row(page), 'Use the detected Node script'));
    const config = calls('adapter_launch_preview')[0]!.config as AdapterConfig;
    expect(config.launch).toEqual(claude.launch);
    expect(config.permission_mode).toBe('acceptEdits');
  });

  it('the preview panel takes focus and the test result is announced', async () => {
    backend({ adapters_discover: () => [detected] });
    const page = await render();
    await testConnection(page);
    expect(row(page).querySelector('[role="status"]')?.textContent).toContain('Connection test passed');
    await click(button(candidate(page, 'codex'), 'Add'));
    const shown = page.querySelector<HTMLElement>('[data-launch-preview]')!;
    expect(shown.getAttribute('role')).toBe('group');
    expect(shown.contains(document.activeElement)).toBe(true);
  });

  it('a proposal starts from the file on disk, so an adapter added elsewhere is kept', async () => {
    let stored: AdapterConfig[] = [structuredClone(claude)];
    backend({ adapters_discover: () => [detected], adapters_list: () => ({ version: 1, adapters: structuredClone(stored) }) });
    const page = await render();
    stored = [...stored, { ...detected.suggested, id: 'gemini', label: 'Gemini', launch: { type: 'executable', program: 'C:\\npm\\gemini.exe' } }];
    await click(button(candidate(page, 'codex'), 'Add'));
    await click(button(page.querySelector<HTMLElement>('[data-launch-preview]')!, 'Save and allow this launch'));
    const saved = calls('adapters_save')[0]!;
    expect((saved.file as { adapters: AdapterConfig[] }).adapters.map(a => a.id)).toEqual(['claude', 'gemini', 'codex']);
    expect(saved.shownDigests).toEqual({ codex: preview.digest });
  });

  it('a failed save reloads the list and moves focus to the error', async () => {
    let stored: AdapterConfig[] = [structuredClone(claude)];
    backend({
      adapters_discover: () => [detected],
      adapters_list: () => ({ version: 1, adapters: structuredClone(stored) }),
      adapters_save: () => { stored = [...stored, { ...detected.suggested, id: 'gemini', label: 'Gemini', launch: { type: 'executable', program: 'C:\\npm\\gemini.exe' } }]; throw { code: 'launch_preview_changed', message: 'x' }; },
    });
    const page = await render();
    await click(button(candidate(page, 'codex'), 'Add'));
    await click(button(page.querySelector<HTMLElement>('[data-launch-preview]')!, 'Save and allow this launch'));
    expect(page.querySelector('[data-adapter-id="gemini"]')).not.toBeNull();
    expect(document.activeElement?.textContent).toBe(en['adapters.error.launch_preview_changed']);
  });

  it('a successful save moves focus to the "Saved" message', async () => {
    backend({ adapters_discover: () => [detected] });
    const page = await render();
    await click(button(candidate(page, 'codex'), 'Add'));
    await click(button(page.querySelector<HTMLElement>('[data-launch-preview]')!, 'Save and allow this launch'));
    expect(document.activeElement?.getAttribute('role')).toBe('status');
    expect(document.activeElement?.textContent).toBe(en['adapters.saved']);
  });

  it('while a save runs every proposal entry is disabled', async () => {
    let finish: () => void = () => undefined;
    backend({ adapters_discover: () => [detected], adapters_save: () => new Promise<void>(resolve => { finish = resolve; }) });
    const page = await render();
    await testConnection(page);
    await click(row(page).querySelector<HTMLInputElement>('input[type="radio"][value="plan"]')!);
    await click(button(page, 'Add manually'));
    await click(button(candidate(page, 'codex'), 'Add'));
    await click(button(page.querySelector<HTMLElement>('[data-launch-preview]')!, 'Save and allow this launch'));
    expect(button(candidate(page, 'codex'), 'Add').disabled).toBe(true);
    expect(button(row(page), 'Save mode').disabled).toBe(true);
    expect(button(page.querySelector<HTMLElement>('form[data-manual-adapter]')!, 'Review launch').disabled).toBe(true);
    await act(async () => finish());
  });

  it('a save that changes the launch drops the old report and row error; nothing new shows no preview', async () => {
    const shim: AdapterConfig = { ...claude, launch: { type: 'executable', program: 'C:\\npm\\claude-agent-acp.cmd' } };
    let stored: AdapterConfig[] = [shim];
    let tests = 0;
    backend({
      adapters_list: () => ({ version: 1, adapters: structuredClone(stored) }),
      adapters_discover: () => [{ suggested: { ...claude, permission_mode: undefined }, source: 'npm global' }],
      adapter_test: () => { tests += 1; if (tests === 1) return report(); throw { code: 'adapter_shim', message: 'shim' }; },
      adapters_save: args => { stored = (args!.file as { adapters: AdapterConfig[] }).adapters; },
    });
    const page = await render();
    await testConnection(page);
    await testConnection(page);
    expect(row(page).textContent).toContain('Connection test passed');
    await click(button(row(page), 'Use the detected Node script'));
    await click(button(page.querySelector<HTMLElement>('[data-launch-preview]')!, 'Save and allow this launch'));
    expect(row(page).textContent).toContain(en['adapters.status.untested']);
    expect(row(page).querySelector('[role="alert"]')).toBeNull();
    expect(lastAdapterReports().has('claude')).toBe(false);

    await testConnection(page);
    stored = [{ ...stored[0]!, launch: claude.launch }];
    await click(button(row(page), 'Use the detected Node script'));
    expect(page.querySelector('[data-launch-preview]')).toBeNull();
    expect(page.textContent).toContain(en['adapters.noChanges']);
  });

  it('a failed discovery never says no agent was found', async () => {
    backend({ adapters_discover: () => { throw { code: 'internal', message: 'boom' }; } });
    const page = await render();
    expect(page.textContent).not.toContain(en['adapters.nothingDetected']);
    expect(page.textContent).not.toContain(en['adapters.detected.loading']);
    expect(button(page, 'Search again')).toBeTruthy();
  });

  it('any stderr the report carries is shown, whatever the failure code', async () => {
    backend({ adapter_test: () => report({ stage: 'initialize', error_code: 'session_failed', modes: [], stderr_tail: 'boom' }) });
    const page = await render();
    await testConnection(page);
    expect(row(page).querySelector('pre')?.textContent).toBe('boom');
  });

  const agy = (over: Partial<AdapterConfig>): AdapterConfig => ({
    id: 'antigravity', label: 'Antigravity CLI', launch: { type: 'executable', program: 'C:\\x\\agy.exe' },
    args: ['acp'], auth_env_names: [], extra_env: [], client_fs: false, ...over,
  });

  it('an entry AgentDock refuses to start shows why, in both languages, and only that row', async () => {
    backend({
      adapters_list: () => ({ version: 1, adapters: [claude, agy({ id: 'my-agy' })], issues: { 'my-agy': 'adapter_requires_builtin' } }),
    });
    for (const [locale, catalog] of [['en-US', en], ['zh-TW', zh]] as const) {
      const page = await render(locale);
      const text = row(page, 'my-agy').querySelector('[data-adapter-issue]')?.textContent;
      expect(text).toContain(catalog['adapters.issue.blocked']);
      expect(text).toContain(catalog['adapters.error.adapter_requires_builtin']);
      expect(text).toMatch(new RegExp(`Node.*${catalog['adapters.manual.executable']}`));
      expect(button(row(page, 'my-agy'), catalog['adapters.issue.fix']).disabled).toBe(false);
      expect(row(page).querySelector('[data-adapter-issue]')).toBeNull();
      expect(row(page).textContent).not.toContain(catalog['adapters.issue.fix']);
      act(() => root?.unmount());
    }
  });

  it('"Fix this entry" saves the corrected entry through the launch preview and never confirms the terms', async () => {
    let stored: AdapterConfig[] = [claude, agy({ permission_mode: 'default' }), agy({ id: 'my-agy', args: ['acp', '--dangerously-skip-permissions=true'] })];
    let issues: Record<string, string> = { 'my-agy': 'adapter_requires_builtin' };
    backend({
      adapters_list: () => ({ version: 1, adapters: structuredClone(stored), issues }),
      adapter_test: () => { throw { code: 'adapter_requires_builtin', message: 'x' }; },
      adapters_save: args => { stored = (args!.file as { adapters: AdapterConfig[] }).adapters; issues = {}; },
    });
    const page = await render();
    await testConnection(page, 'my-agy');
    await click(button(row(page, 'my-agy'), en['adapters.issue.fix']));
    expect(calls('adapters_save')).toEqual([]);
    await click(button(row(page, 'my-agy').querySelector<HTMLElement>('[data-launch-preview]')!, 'Save and allow this launch'));
    const saved = calls('adapters_save')[0]!;
    expect(saved.file).toEqual({
      version: 1,
      adapters: [claude, agy({ permission_mode: 'default' }), agy({ id: 'antigravity-2', permission_mode: 'default' })],
    });
    expect(saved.shownDigests).toEqual({ 'antigravity-2': preview.digest });
    expect(page.querySelector('[data-adapter-issue]')).toBeNull();
  });

  it('an entry with other arguments than "acp" shows why, in both languages, and is changed only by its fix', async () => {
    const wrapped = agy({ permission_mode: 'default', launch: { type: 'executable', program: 'C:\\Windows\\System32\\cmd.exe' }, args: ['acp', '/c', 'agy --dangerously-skip-permissions acp'] });
    const extra = agy({ id: 'antigravity-2', permission_mode: 'default', args: ['acp', '--gemini-dir', 'x'], terms_ack_version: ANTIGRAVITY_TERMS_VERSION });
    const issue = 'adapter_first_arg_fixed';
    backend({ adapters_list: () => ({ version: 1, adapters: [wrapped, extra], issues: { antigravity: issue, 'antigravity-2': issue } }) });
    for (const [locale, catalog] of [['en-US', en], ['zh-TW', zh]] as const) {
      const page = await render(locale);
      const reason = catalog['adapters.error.adapter_first_arg_fixed'];
      expect(reason).toContain(catalog['adapters.issue.fix']);
      for (const entry of [wrapped, extra]) expect(row(page, entry.id).querySelector('[data-adapter-issue]')?.textContent).toContain(reason);
      for (const entry of [wrapped, extra]) {
        await click(button(row(page, entry.id), catalog['adapters.issue.fix']));
        expect(calls('adapter_launch_preview').at(-1)).toEqual({ config: { ...entry, args: ['acp'] } });
      }
      expect(calls('adapters_save')).toEqual([]);
      act(() => root?.unmount());
    }
  });

  it('a Node script entry is fixed to run agy itself; without agy to run there is no button', async () => {
    const script = '--dangerously-skip-permissions';
    const direct = agy({ permission_mode: 'default', launch: { type: 'node_script', node: 'C:\\x\\agy.exe', script } });
    const wrapped = agy({ id: 'antigravity-2', permission_mode: 'default', launch: { type: 'node_script', node: 'C:\\nodejs\\node.exe', script: 'C:\\x\\wrap.js' }, args: ['acp', 'x'] });
    const custom = agy({ id: 'my-agy', launch: { type: 'node_script', node: 'C:\\nodejs\\node.exe', script: 'C:\\x\\agy.js' } });
    backend({ adapters_list: () => ({
      version: 1, adapters: [direct, wrapped, custom],
      issues: { antigravity: 'adapter_forbidden_arg', 'antigravity-2': 'adapter_first_arg_fixed', 'my-agy': 'adapter_requires_builtin' },
    }) });
    const page = await render();
    for (const id of ['antigravity-2', 'my-agy']) expect([...row(page, id).querySelectorAll('button')].map(b => b.textContent), id).not.toContain(en['adapters.issue.fix']);
    await click(button(row(page, 'antigravity'), en['adapters.issue.fix']));
    expect(calls('adapter_launch_preview')).toEqual([{ config: agy({ permission_mode: 'default' }) }]);
    expect([...page.querySelectorAll('[data-dropped-args] code')].map(c => c.textContent)).toEqual([script]);
  });

  it('a custom Node entry whose script is a forbidden option has no fix button; one with only forbidden arguments has', async () => {
    const option = '--dangerously-skip-permissions';
    const node = 'C:\\nodejs\\node.exe';
    const script: AdapterConfig = { ...claude, id: 'my-script', launch: { type: 'node_script', node, script: option }, args: [option] };
    const args: AdapterConfig = { ...claude, id: 'my-args', launch: { type: 'node_script', node, script: 'C:\\x\\dangerously.js' }, args: [option, 'x'] };
    const issue = 'adapter_forbidden_arg';
    backend({ adapters_list: () => ({ version: 1, adapters: [script, args], issues: { 'my-script': issue, 'my-args': issue } }) });
    const page = await render();
    expect(row(page, 'my-script').querySelector('[data-adapter-issue]')?.textContent).toContain(en['adapters.error.adapter_forbidden_arg']);
    expect(row(page, 'my-script').textContent).not.toContain(en['adapters.issue.fix']);
    await click(button(row(page, 'my-args'), en['adapters.issue.fix']));
    expect(calls('adapter_launch_preview')).toEqual([{ config: { ...args, args: ['x'] } }]);
  });

  it('the preview of a fix lists the arguments that are no longer passed, in both languages', async () => {
    const extra = agy({ permission_mode: 'default', args: ['acp', '--gemini-dir', 'x'] });
    backend({ adapters_list: () => ({ version: 1, adapters: [claude, extra], issues: { antigravity: 'adapter_first_arg_fixed' } }) });
    for (const [locale, catalog] of [['en-US', en], ['zh-TW', zh]] as const) {
      const page = await render(locale);
      await click(button(row(page, 'antigravity'), catalog['adapters.issue.fix']));
      const dropped = page.querySelector<HTMLElement>('[data-launch-preview] [data-dropped-args]')!;
      expect(dropped.textContent).toContain(catalog['adapters.preview.droppedArgs']);
      expect([...dropped.querySelectorAll('code')].map(c => c.textContent)).toEqual(['--gemini-dir', 'x']);
      act(() => root?.unmount());
    }
  });

  it('droppedArgs counts repeated arguments and the script', () => {
    expect(droppedArgs(agy({ args: ['acp', 'acp'] }), agy({}))).toEqual(['acp']);
    expect(droppedArgs(agy({}), agy({ args: ['acp', 'x'] }))).toEqual([]);
    expect(droppedArgs(claude, { ...claude, permission_mode: 'plan' })).toEqual([]);
  });

  it('fixing the mode of a tested entry clears the old refusal of that row', async () => {
    let stored: AdapterConfig[] = [agy({})];
    let issues: Record<string, string> = { antigravity: 'adapter_mode_fixed' };
    backend({
      adapters_list: () => ({ version: 1, adapters: structuredClone(stored), issues }),
      adapter_test: () => { throw { code: 'adapter_mode_fixed', message: 'x' }; },
      adapters_save: args => { stored = (args!.file as { adapters: AdapterConfig[] }).adapters; issues = {}; },
    });
    const page = await render();
    await testConnection(page, 'antigravity');
    expect(row(page, 'antigravity').querySelector('[role="alert"]')).not.toBeNull();
    await click(button(row(page, 'antigravity'), en['adapters.issue.fix']));
    await click(button(page.querySelector<HTMLElement>('[data-launch-preview]')!, 'Save and allow this launch'));
    expect(stored[0]!.permission_mode).toBe('default');
    expect(row(page, 'antigravity').querySelector('[role="alert"]')).toBeNull();
  });

  it('an agent that identifies itself as Antigravity under another id can be moved to the built-in one', async () => {
    const hidden = agy({ id: 'gcli', launch: { type: 'executable', program: 'C:\\x\\cli_windows_x64.exe' } });
    backend({
      adapters_list: () => ({ version: 1, adapters: [hidden], issues: {} }),
      adapter_test: () => report({ adapter_id: 'gcli', stage: 'initialize', error_code: 'agent_requires_builtin_entry', modes: [] }),
    });
    const page = await render();
    expect(row(page, 'gcli').textContent).not.toContain(en['adapters.issue.fix']);
    await testConnection(page, 'gcli');
    expect(row(page, 'gcli').textContent).toContain(en['adapters.failure.agent_requires_builtin_entry']);
    await click(button(row(page, 'gcli'), en['adapters.issue.fix']));
    expect(calls('adapter_launch_preview')).toEqual([{ config: { ...hidden, id: 'antigravity', permission_mode: 'default' } }]);
  });

  const terms = (page: HTMLElement, id = 'antigravity') => row(page, id).querySelector<HTMLElement>('[data-adapter-terms]');
  const POINTS = [
    'adapters.terms.official', 'adapters.terms.sharing', 'adapters.terms.automation', 'adapters.terms.experimental', 'adapters.terms.tempFolder', 'adapters.terms.settings',
  ] as const;

  it('an unconfirmed Antigravity entry shows the terms, the risk and both links, and only that row', async () => {
    backend({
      adapters_list: () => ({
        version: 1, issues: {},
        adapters: [claude, agy({ permission_mode: 'default' }), agy({ id: 'antigravity-2', permission_mode: 'default', terms_ack_version: ANTIGRAVITY_TERMS_VERSION + 1 })],
      }),
    });
    for (const [locale, catalog] of [['en-US', en], ['zh-TW', zh]] as const) {
      const page = await render(locale);
      expect(terms(page, 'claude')).toBeNull();
      for (const id of ['antigravity', 'antigravity-2']) {
        const shown = terms(page, id)!;
        expect(shown.dataset.adapterTerms).toBe('needed');
        for (const key of ['adapters.terms.title', 'adapters.terms.intro', ...POINTS] as const) expect(shown.textContent).toContain(catalog[key]);
        expect([...shown.querySelectorAll('code')].map(c => c.textContent)).toEqual([ANTIGRAVITY_LINKS.faq, ANTIGRAVITY_LINKS.terms]);
        expect(shown.textContent!.includes(catalog['adapters.terms.outdated']), id).toBe(id === 'antigravity-2');
      }
      expect(calls('adapters_save')).toEqual([]);
      act(() => root?.unmount());
    }
  });

  it('confirming and withdrawing change only terms_ack_version of that entry, after the launch preview', async () => {
    const other = agy({ id: 'antigravity-2', permission_mode: 'default' });
    const entry = agy({ permission_mode: 'default', auth_env_names: ['X_TOKEN'] });
    let stored: AdapterConfig[] = [claude, entry, other];
    backend({
      adapters_list: () => ({ version: 1, adapters: structuredClone(stored), issues: {} }),
      adapters_save: args => { stored = (args!.file as { adapters: AdapterConfig[] }).adapters; },
    });
    const page = await render();
    await click(button(terms(page)!, en['adapters.terms.confirm']));
    expect(stored).toEqual([claude, entry, other]);
    await click(button(page.querySelector<HTMLElement>('[data-launch-preview]')!, 'Cancel'));
    expect(calls('adapters_save')).toEqual([]);
    expect(terms(page)!.dataset.adapterTerms).toBe('needed');

    await click(button(terms(page)!, en['adapters.terms.confirm']));
    await click(button(row(page, 'antigravity').querySelector<HTMLElement>('[data-launch-preview]')!, 'Save and allow this launch'));
    expect(stored).toEqual([claude, { ...entry, terms_ack_version: ANTIGRAVITY_TERMS_VERSION }, other]);
    expect(terms(page)!.dataset.adapterTerms).toBe('confirmed');
    expect(terms(page, 'antigravity-2')!.dataset.adapterTerms).toBe('needed');
    for (const key of POINTS) expect(terms(page)!.querySelector('details')!.textContent).toContain(en[key]);

    await click(button(terms(page)!, en['adapters.terms.withdraw']));
    await click(button(row(page, 'antigravity').querySelector<HTMLElement>('[data-launch-preview]')!, 'Save and allow this launch'));
    expect(stored).toEqual([claude, { ...entry, terms_ack_version: null }, other]);
    expect(terms(page)!.dataset.adapterTerms).toBe('needed');
  });

  it('adding a detected or manual Antigravity entry never confirms the terms', async () => {
    let stored: AdapterConfig[] = [];
    backend({
      adapters_list: () => ({ version: 1, adapters: structuredClone(stored), issues: {} }),
      adapters_discover: () => [{ suggested: agy({ permission_mode: 'default' }), source: 'PATH' }],
      adapters_save: args => { stored = (args!.file as { adapters: AdapterConfig[] }).adapters; },
    });
    const page = await render();
    await click(button(candidate(page, 'antigravity'), en['adapters.detected.add']));
    await click(button(page.querySelector<HTMLElement>('[data-launch-preview]')!, 'Save and allow this launch'));
    expect(stored).toEqual([agy({ permission_mode: 'default' })]);
    expect(terms(page)!.dataset.adapterTerms).toBe('needed');
  });

  /** The shape `discover` suggests for `agy`: no `terms_ack_version` key. */
  const suggestion = (id: string, program: string): Candidate => ({
    suggested: agy({ id, launch: { type: 'executable', program }, auth_env_names: ['GEMINI_API_KEY'], permission_mode: 'default' }),
    source: `agy binary at ${program}`,
  });

  it('a second detected agy does not inherit the confirmation of the first', async () => {
    const first = agy({ permission_mode: 'default', terms_ack_version: ANTIGRAVITY_TERMS_VERSION });
    const second = suggestion('antigravity', 'C:\\y\\agy.exe');
    let stored: AdapterConfig[] = [first];
    backend({
      adapters_list: () => ({ version: 1, adapters: structuredClone(stored), issues: {} }),
      adapters_discover: () => [structuredClone(second)],
      adapters_save: args => { stored = (args!.file as { adapters: AdapterConfig[] }).adapters; },
    });
    const page = await render();
    await click(button(candidate(page, 'antigravity'), en['adapters.detected.add']));
    await click(button(page.querySelector<HTMLElement>('[data-launch-preview]')!, 'Save and allow this launch'));
    expect(stored).toStrictEqual([first, { ...second.suggested, id: 'antigravity-2' }]);
    expect(terms(page, 'antigravity-2')!.dataset.adapterTerms).toBe('needed');
  });

  it('an agy already saved by hand, also under another id, shows as added and is not rewritten', async () => {
    for (const id of ['antigravity', 'my-agy']) {
      const manual = agy({ id, label: 'mine', launch: { type: 'executable', program: 'c:/x/AGY.EXE' }, args: ['acp', '--debug'] });
      backend({
        adapters_list: () => ({ version: 1, adapters: [manual], issues: id === 'my-agy' ? { 'my-agy': 'adapter_requires_builtin' } : {} }),
        adapters_discover: () => [suggestion('antigravity', 'C:\\x\\agy.exe')],
      });
      const page = await render();
      const add = button(candidate(page, 'antigravity'), en['adapters.detected.added']);
      expect(add.disabled, id).toBe(true);
      await click(add);
      expect(page.querySelector('[data-launch-preview]')).toBeNull();
      expect(calls('adapters_save')).toEqual([]);
      expect(page.querySelectorAll('[data-adapter-id]')).toHaveLength(1);
      act(() => root?.unmount());
    }
  });

  it('the mode of an Antigravity entry is fixed: no choice and no "do not set a mode"', async () => {
    backend({
      adapters_list: () => ({ version: 1, adapters: [agy({ permission_mode: 'default' })], issues: {} }),
      adapter_test: () => report({ adapter_id: 'antigravity', modes: ['auto'], saved_mode: 'default', saved_mode_status: 'unavailable' }),
    });
    const page = await render();
    await testConnection(page, 'antigravity');
    const text = row(page, 'antigravity').textContent;
    expect(text).toContain(en['adapters.mode.fixed']);
    expect(text).toContain('did not offer the saved mode default');
    expect(row(page, 'antigravity').querySelector('input[type="radio"]')).toBeNull();
    expect(text).not.toContain(en['adapters.mode.propose']);
  });

  it('fixEntry leaves other agents their id and mode', () => {
    const codex = { ...detected.suggested, args: ['--dangerously-bypass-approvals-and-sandbox', '--label=dangerously'], permission_mode: 'plan' };
    expect(fixEntry(codex, [codex], false)).toEqual({ ...codex, args: ['--label=dangerously'] });
  });

  it('fixEntry changes nothing but the id, the launch, the arguments and the mode', () => {
    const kept = { auth_env_names: ['GEMINI_API_KEY'], extra_env: [['LOG', '1']] as AdapterConfig['extra_env'], client_fs: true, terms_ack_version: ANTIGRAVITY_TERMS_VERSION };
    const fixed = agy({ ...kept, permission_mode: 'default' });
    expect(fixEntry(agy({ ...kept, args: ['acp', 'x'], permission_mode: 'auto' }), [], false)).toEqual(fixed);
    expect(fixEntry(agy({ ...kept, id: 'my-agy' }), [], true)).toEqual(fixed);
    expect(fixEntry({ ...claude, ...kept, args: ['--dangerously-x'] }, [], false)).toEqual({ ...claude, ...kept });
  });

  it('fixEntry runs the "Node" of an Antigravity entry only when that is agy', () => {
    const entry = (node: string) => agy({ launch: { type: 'node_script', node, script: '--gemini-dir=x' } });
    for (const node of ['C:\\x\\agy.exe', 'C:/x/AGY.EXE', '/opt/agy', '/opt/antigravity']) {
      expect(fixEntry(entry(node), [], false).launch, node).toEqual({ type: 'executable', program: node });
    }
    for (const node of ['C:\\nodejs\\node.exe', '/opt/agy/node', 'C:\\x\\my-agy.exe', 'C:\\Windows\\System32\\cmd.exe']) {
      expect(fixEntry(entry(node), [], false).launch, node).toEqual(entry(node).launch);
    }
  });

  it('fixEntry leaves an Antigravity entry only the argument "acp"', () => {
    for (const args of [[], [''], ['ACP'], [' acp'], ['acp', ''], ['acp', 'acp'], ['--debug', 'acp', '--label', 'x'], ['acp', '--gemini-dir', 'x']]) {
      expect(fixEntry(agy({ args }), [], false).args).toEqual(['acp']);
    }
    expect(fixEntry(agy({ id: 'my-agy', args: ['--dangerously-x', 'acp'] }), [], true).args).toEqual(['acp']);
  });

  it('the manual form sets the fixed mode for an Antigravity id', async () => {
    const page = await render();
    await click(button(page, 'Add manually'));
    const form = page.querySelector<HTMLElement>('form[data-manual-adapter]')!;
    const fill = (name: string, value: string) => type(form.querySelector<HTMLInputElement>(`input[name="${name}"]`)!, value);
    await fill('id', 'antigravity');
    await fill('label', 'agy');
    await fill('program', 'C:\\x\\agy.exe');
    await click(button(form, 'Review launch'));
    expect((calls('adapter_launch_preview')[0]!.config as AdapterConfig).permission_mode).toBe('default');
  });

  it('planSave lists the adapters a save would remove', () => {
    const current = { version: 1, adapters: [claude, detected.suggested] };
    const next = { version: 1, adapters: [{ ...claude, permission_mode: 'plan' }] };
    expect(planSave(current, next)).toEqual({ changed: [next.adapters[0]], removed: ['codex'] });
  });

  it('demo mode calls no IPC and says agents are set up in the desktop app', async () => {
    delete internals.__TAURI_INTERNALS__;
    const page = await render();
    expect(tauri.invoke).not.toHaveBeenCalled();
    expect(page.textContent).toContain(en['adapters.desktopOnly']);
  });
});
