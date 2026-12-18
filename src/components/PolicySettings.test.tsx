import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const tauri = vi.hoisted(() => ({ invoke: vi.fn() }));
vi.mock('@tauri-apps/api/core', () => ({ invoke: tauri.invoke }));

import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import fixture from '../../src-tauri/tests/fixtures/ipc/policy_settings_view.json';
import { LanguageProvider } from '../i18n/context';
import type { Locale } from '../i18n/language';
import { POLICY_SETTINGS_ERROR_CODES, isPolicySettingsView, type ClassSetting, type PolicySettingsView } from '../ipc/policySettings';
import { PolicySettings, canEnableSwitch } from './PolicySettings';

(globalThis as typeof globalThis & { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const internals = window as unknown as Record<string, unknown>;
let root: Root | undefined;
let container: HTMLDivElement | undefined;

const baseView = () => structuredClone(fixture.view) as unknown as PolicySettingsView;
const setting = (v: PolicySettingsView, cls: string): ClassSetting => v.classes.find(c => c.class === cls)!;
function viewWith(edit: (v: PolicySettingsView) => void): PolicySettingsView {
  const v = baseView();
  edit(v);
  return v;
}
const plain = (s: string) => s.replace(/`/g, '');

async function mount(view: PolicySettingsView | Error, locale: Locale = 'en-US') {
  internals.__TAURI_INTERNALS__ = {};
  tauri.invoke.mockReset();
  tauri.invoke.mockImplementation(async (command: string) => {
    if (command !== 'policy_settings_load') throw new Error(`unexpected ${command}`);
    if (view instanceof Error) throw view;
    return view;
  });
  container = document.createElement('div');
  document.body.appendChild(container);
  root = createRoot(container);
  await act(async () => root?.render(<LanguageProvider locale={locale}><PolicySettings/></LanguageProvider>));
}

afterEach(() => {
  act(() => root?.unmount());
  root = undefined;
  container?.remove();
  container = undefined;
  delete internals.__TAURI_INTERNALS__;
  vi.unstubAllGlobals();
});

const switches = () => [...container!.querySelectorAll<HTMLInputElement>('input[role="switch"]')];
const button = (name: string) => [...container!.querySelectorAll<HTMLButtonElement>('button')].find(b => b.textContent === name);
const text = () => plain(container!.textContent ?? '');

describe('PolicySettings (P4-7 PR 5a, read-only)', () => {
  it('the fixture view passes the guard and loads with no arguments', async () => {
    expect(isPolicySettingsView(fixture.view)).toBe(true);
    expect(POLICY_SETTINGS_ERROR_CODES).toHaveLength(12);
    await mount(baseView());
    expect(tauri.invoke.mock.calls).toEqual([['policy_settings_load']]);
  });

  it('draws exactly three disabled switches, in order, and none for the ten other classes', async () => {
    await mount(baseView());
    const all = switches();
    expect(all).toHaveLength(3);
    expect(all.every(s => s.disabled)).toBe(true);
    expect(all.map(s => s.closest('[data-policy-row]')?.getAttribute('data-policy-row'))).toEqual(['read_only', 'workspace_edit', 'command']);
    // precondition: the other classes are on screen as plain rows, so "no switch" is not vacuous
    const others = [...container!.querySelectorAll('[data-policy-other]')].map(e => e.getAttribute('data-policy-other'));
    expect(others).toHaveLength(10);
    for (const cls of others) expect(container!.querySelector(`[data-policy-row="${cls}"] input`)).toBeNull();
    expect(container!.querySelectorAll('input').length).toBe(3);
  });

  it('shows the backend state: checked only for auto, with a state text that does not rely on colour', async () => {
    await mount(baseView());
    expect(switches().map(s => s.checked)).toEqual([true, false, true]);
    const row = (cls: string) => container!.querySelector<HTMLElement>(`[data-policy-row="${cls}"]`)!;
    expect(row('read_only').querySelector('[data-state-text]')?.textContent).toBe('Auto-approved');
    expect(row('workspace_edit').querySelector('[data-state-text]')?.textContent).toBe('Asks you');
    expect(row('command').querySelector('[data-state-text]')?.textContent).toBe('Auto-approved');
  });

  it('shows a denied row off with the rule ids', async () => {
    await mount(viewWith(v => { Object.assign(setting(v, 'workspace_edit'), { state: 'denied_by_rule', rule_ids: ['no-edit'] }); }));
    expect(switches()[1]!.checked).toBe(false);
    const row = container!.querySelector('[data-policy-row="workspace_edit"]')!;
    expect(row.querySelector('[data-state-text]')?.textContent).toBe('Always denied by your rule no-edit');
  });

  it('every disabled switch points aria-describedby at visible text that says why', async () => {
    const variants: PolicySettingsView[] = [
      baseView(),
      viewWith(v => { Object.assign(setting(v, 'workspace_edit'), { state: 'denied_by_rule', rule_ids: ['no-edit'] }); }),
      viewWith(v => { v.file_state = 'ignored'; v.file_error = 'parse'; }),
      viewWith(v => { v.file_state = 'absent'; for (const c of v.classes) { c.state = c.state === 'auto' ? 'ask' : c.state; c.rule_ids = []; } }),
    ];
    for (const view of variants) {
      await mount(view);
      expect(switches()).toHaveLength(3);
      for (const s of switches()) {
        expect(s.disabled).toBe(true);
        const ids = (s.getAttribute('aria-describedby') ?? '').split(/\s+/).filter(Boolean);
        expect(ids.length, 'aria-describedby').toBeGreaterThan(0);
        for (const id of ids) {
          const target = document.getElementById(id);
          expect(target, id).not.toBeNull();
          expect(target!.hidden).toBe(false);
          expect(target!.textContent).toMatch(/\S/);
        }
      }
      act(() => root?.unmount());
      container?.remove();
      root = undefined;
      container = undefined;
    }
  });

  it('the reason text names your rule, the broken file, or the read-only version', async () => {
    await mount(baseView());
    const reason = (cls: string) => container!.querySelector(`[data-policy-row="${cls}"] [data-reason]`)?.textContent;
    expect(reason('read_only')).toBe('This version only shows these settings; changing them here is not available yet.');
    expect(reason('command')).toBe('Allowed by your rule my-allow; edit policy.json to change it');
  });

  it('canEnableSwitch: enabled only for loaded/absent with ask, or auto managed by the screen with no hand-written rule', () => {
    const cls = (state: ClassSetting['state'], ui_managed: boolean, rule_ids: string[]): ClassSetting => ({ class: 'command', state, ui_managed, rule_ids });
    const table: Array<[PolicySettingsView['file_state'], ClassSetting, boolean]> = [
      ['loaded', cls('ask', false, []), true],
      ['absent', cls('ask', false, []), true],
      ['loaded', cls('auto', true, []), true],
      ['absent', cls('auto', true, []), true],
      ['loaded', cls('auto', true, ['my-allow']), false],
      ['loaded', cls('auto', false, ['my-allow']), false],
      ['loaded', cls('auto', false, []), false],
      ['loaded', cls('denied_by_rule', false, ['my-deny']), false],
      ['loaded', cls('user_only', false, []), false],
      ['loaded', cls('not_offered', false, []), false],
      ['deny_rules_only', cls('ask', false, []), false],
      ['deny_rules_only', cls('auto', true, []), false],
      ['ignored', cls('ask', false, []), false],
      ['ignored', cls('auto', true, []), false],
    ];
    for (const [file_state, c, expected] of table) {
      expect(canEnableSwitch(file_state, c), `${file_state} ${c.state} ui=${c.ui_managed} ids=${c.rule_ids.join()}`).toBe(expected);
    }
  });

  it('banner for deny_rules_only and ignored: kind, path, Copy path, Reload, and no Reset', async () => {
    for (const [file_state, banner] of [
      ['deny_rules_only', 'policy.json could not be read: only its Deny rules apply'],
      ['ignored', 'policy.json could not be read: every request asks you'],
    ] as const) {
      const writeText = vi.fn().mockResolvedValue(undefined);
      Object.defineProperty(navigator, 'clipboard', { value: { writeText }, configurable: true });
      await mount(viewWith(v => { v.file_state = file_state; v.file_error = 'parse'; }));
      expect(text()).toContain(banner);
      expect(text()).toContain('Reason: parse');
      expect(container!.querySelector('code')?.textContent).toBe('C:\\app data\\policy.json');
      expect([...container!.querySelectorAll('button')].some(b => /reset|重設/i.test(b.textContent ?? ''))).toBe(false);
      await act(async () => button('Copy path')!.click());
      expect(writeText).toHaveBeenCalledWith('C:\\app data\\policy.json');
      expect(text()).toContain('Path copied');
      tauri.invoke.mockClear();
      await act(async () => button('Reload')!.click());
      expect(tauri.invoke.mock.calls).toEqual([['policy_settings_load']]);
      act(() => root?.unmount());
      container?.remove();
      root = undefined;
      container = undefined;
    }
  });

  it('a loaded file has no banner; a failed clipboard write says so', async () => {
    await mount(baseView());
    expect(button('Copy path')).toBeUndefined();
    expect(button('Reload')).toBeUndefined();
    act(() => root?.unmount());
    container?.remove();
    Object.defineProperty(navigator, 'clipboard', { value: { writeText: vi.fn().mockRejectedValue(new Error('denied')) }, configurable: true });
    await mount(viewWith(v => { v.file_state = 'ignored'; v.file_error = 'io'; }));
    await act(async () => button('Copy path')!.click());
    expect(text()).toContain('Could not copy the path.');
  });

  it('notes the ignored hand-written rules', async () => {
    await mount(baseView());
    expect(text()).toContain('These hand-written rules are ignored, because they allow a kind of request that is never auto-approved: push-ok');
    act(() => root?.unmount());
    container?.remove();
    await mount(viewWith(v => { v.ignored_rule_ids = []; }));
    expect(text()).not.toContain('are ignored');
  });

  it('a failed load shows an alert and no switches; Reload loads again', async () => {
    await mount(new Error('boom'));
    expect(container!.querySelector('[role="alert"]')?.textContent).toContain('could not be loaded');
    expect(switches()).toHaveLength(0);
    tauri.invoke.mockReset();
    tauri.invoke.mockResolvedValue(baseView());
    await act(async () => button('Reload')!.click());
    expect(tauri.invoke.mock.calls).toEqual([['policy_settings_load']]);
    expect(switches()).toHaveLength(3);
    expect(container!.querySelector('[role="alert"]')).toBeNull();
  });

  it('shows Loading… until the view arrives', async () => {
    internals.__TAURI_INTERNALS__ = {};
    tauri.invoke.mockReset();
    tauri.invoke.mockImplementation(() => new Promise(() => undefined));
    container = document.createElement('div');
    document.body.appendChild(container);
    root = createRoot(container);
    await act(async () => root?.render(<LanguageProvider locale="en-US"><PolicySettings/></LanguageProvider>));
    expect(text()).toContain('Loading…');
    expect(switches()).toHaveLength(0);
  });

  describe.each([
    ['en-US', {
      readOnly: 'Reading files inside the task worktree. Git commands and reads that name a secret file directly (`.env`, private keys) still ask. Searching, listing or reading a whole folder or a wildcard pattern (`grep -r`, `rg`, a search tool, a read tool with a pattern such as `**/.env`) can still show the contents of secret files without asking; only a read that names a secret file directly asks. A secret in a file with an ordinary name is not recognised.',
      edit: 'Creating and changing files inside the task worktree. Deleting and moving files still ask.',
      codex: 'No effect for Codex (codex-acp 2.9.0): its edit requests do not show AgentDock what they change, so they always ask.',
      command: 'Equals running code from the task worktree. Covers fixed build and test forms (`cargo build|check|test|clippy`, `cargo fmt --check`, `npm|pnpm|yarn test`, `go test`, `dotnet build|test`, `pytest`, `python -m pytest`) and also any `npm|pnpm|yarn run <script>` and any `make <target>` the repository defines, including existing deploy or release scripts. What this code (scripts, builds and tests) does itself (network access, git push, deploy) AgentDock cannot see and does not ask about again. Of the requests the agent sends directly, web fetches and git commands still ask. Pipelines, `&&` and unknown programs always ask.',
      sentences: [
        'What this code (scripts, builds and tests) does itself (network access, git push, deploy) AgentDock cannot see and does not ask about again.',
        'Searching, listing or reading a whole folder or a wildcard pattern (`grep -r`, `rg`, a search tool, a read tool with a pattern such as `**/.env`) can still show the contents of secret files without asking',
        'Requests sent to AgentDock that name a path outside the worktree always ask or are refused.',
      ],
      global: 'These rules apply to every project.',
      trusted: 'They apply only to sessions AgentDock started in trusted workspaces and to requests that reach AgentDock.',
      native: 'An agent running in its own auto or bypass mode is not governed by these switches',
      userOnly: 'Only you can approve this',
      notOffered: 'AgentDock never auto-approves this',
      denied: 'Always denied by your rule my-deny',
    }],
    ['zh-TW', {
      readOnly: '讀取 task worktree 內的檔案。git 指令與直接點名機密檔（`.env`、私鑰）的讀取仍會問。搜尋、列出或讀取整個資料夾或萬用字元樣式（grep -r、rg、搜尋工具、讀取工具用 `**/.env` 這類樣式讀檔）時，仍可能顯示機密檔內容而不會問；只有直接點名機密檔的讀取才會問。名稱普通的檔案裡的機密無法辨識。',
      edit: '建立與修改 task worktree 內的檔案。刪除與搬移檔案仍會問。',
      codex: '對 Codex（codex-acp 2.9.0）沒有作用：它的修改請求沒有讓 AgentDock 看到要改什麼，所以一律會問。',
      command: '等於執行 task worktree 裡的程式碼。涵蓋固定的建置與測試形式（`cargo build|check|test|clippy`、`cargo fmt --check`、`npm|pnpm|yarn test`、`go test`、`dotnet build|test`、`pytest`、`python -m pytest`），也涵蓋 repo 定義的任何 `npm|pnpm|yarn run <script>` 與 `make <target>`，包括既有的部署或發布 script。這些程式碼（script、建置與測試）自己做的事（連網、git push、部署），AgentDock 看不到也不會再問。agent 直接送出的請求中，web fetch 與 git 指令仍會問。管線、`&&` 和不認得的程式一律會問。',
      sentences: [
        '這些程式碼（script、建置與測試）自己做的事（連網、git push、部署），AgentDock 看不到也不會再問。',
        '搜尋、列出或讀取整個資料夾或萬用字元樣式（grep -r、rg、搜尋工具、讀取工具用 `**/.env` 這類樣式讀檔）時，仍可能顯示機密檔內容而不會問',
        '送到 AgentDock、而且點名 worktree 外路徑的請求，一律會問或被拒絕。',
      ],
      global: '這些規則套用到所有專案。',
      trusted: '只適用於 AgentDock 在受信任工作區啟動的 session，而且只針對送到 AgentDock 的請求。',
      native: 'agent 在自己的自動或略過模式下運作時，不受這些開關管轄',
      userOnly: '只有你能核准',
      notOffered: 'AgentDock 一律不會自動核准',
      denied: '一律被你的規則 my-deny 拒絕',
    }],
  ] as const)('wording in %s', (locale, w) => {
    beforeEach(async () => { await mount(baseView(), locale); });

    it('the three row texts are exactly the packet wording', () => {
      const rowText = (cls: string) => plain(container!.querySelector(`[data-policy-row="${cls}"] [data-row-text]`)?.textContent ?? '');
      expect(rowText('read_only')).toBe(plain(w.readOnly));
      expect(rowText('workspace_edit')).toBe(plain(w.edit));
      expect(rowText('command')).toBe(plain(w.command));
    });

    it('the verbatim sentences, the scope text and the Codex note are on screen', () => {
      for (const sentence of w.sentences) expect(text()).toContain(plain(sentence));
      expect(text()).toContain(w.global);
      expect(text()).toContain(w.trusted);
      expect(text()).toContain(w.native);
      expect(container!.querySelector('[data-policy-row="workspace_edit"] [data-codex-note]')?.textContent).toBe(w.codex);
      expect(container!.querySelector('[data-policy-row="read_only"] [data-codex-note]')).toBeNull();
      expect(container!.querySelector('[data-policy-row="command"] [data-codex-note]')).toBeNull();
    });

    it('the other ten rows say why they have no switch', () => {
      const other = (cls: string) => container!.querySelector(`[data-policy-other="${cls}"]`)?.textContent ?? '';
      expect(other('config_write')).toContain(w.userOnly);
      expect(other('external_write')).toContain(w.notOffered);
      expect(other('git_push')).toContain(w.denied);
    });

    it('says nothing about tiers and never says full access or skipping confirmations', () => {
      // precondition: the section and its rows are rendered
      expect(switches()).toHaveLength(3);
      expect(container!.querySelectorAll('[data-policy-other]')).toHaveLength(10);
      expect(text()).not.toMatch(/full access|skip confirm|完全權限|略過確認/i);
      expect(text()).not.toMatch(/\btiers?\b|層級/i);
    });
  });
});
