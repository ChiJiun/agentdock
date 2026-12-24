import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const tauri = vi.hoisted(() => ({ invoke: vi.fn() }));
vi.mock('@tauri-apps/api/core', () => ({ invoke: tauri.invoke }));

import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import fixture from '../../src-tauri/tests/fixtures/ipc/policy_settings_view.json';
import { LanguageProvider } from '../i18n/context';
import type { Locale } from '../i18n/language';
import { catalogs } from '../i18n/messages';
import { POLICY_CLASS_STATES, POLICY_FILE_ERROR_KINDS, POLICY_FILE_STATES, POLICY_SETTINGS_ERROR_CODES, isPolicySettingsView, type ClassSetting, type PolicySettingsView } from '../ipc/policySettings';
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
/** A view the loader can produce for a file that does not read cleanly: no Allow survives, and `ignored` keeps no Deny either. */
function broken(file_state: 'deny_rules_only' | 'ignored', file_error: PolicySettingsView['file_error']): PolicySettingsView {
  return viewWith(v => {
    v.file_state = file_state;
    v.file_error = file_error;
    for (const c of v.classes) {
      if (c.state === 'auto' || (file_state === 'ignored' && c.state === 'denied_by_rule')) Object.assign(c, { state: 'ask', ui_managed: false, rule_ids: [] });
    }
  });
}
function absentView(): PolicySettingsView {
  return viewWith(v => {
    v.file_state = 'absent';
    v.ignored_rule_ids = [];
    for (const c of v.classes) Object.assign(c, { state: c.state === 'user_only' || c.state === 'not_offered' ? c.state : 'ask', ui_managed: false, rule_ids: [] });
  });
}
function unmount() {
  act(() => root?.unmount());
  container?.remove();
  root = undefined;
  container = undefined;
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

  it('every disabled switch points aria-describedby at its own reason element, and that text is visible', async () => {
    const variants: PolicySettingsView[] = [
      baseView(),
      viewWith(v => { Object.assign(setting(v, 'workspace_edit'), { state: 'denied_by_rule', rule_ids: ['no-edit'] }); }),
      broken('ignored', 'parse'),
      absentView(),
    ];
    for (const view of variants) {
      await mount(view);
      expect(switches()).toHaveLength(3);
      for (const s of switches()) {
        expect(s.disabled).toBe(true);
        const row = s.closest('[data-policy-row]')!;
        const ids = (s.getAttribute('aria-describedby') ?? '').split(/\s+/).filter(Boolean);
        expect(ids.length, 'aria-describedby').toBeGreaterThan(0);
        expect(document.getElementById(ids[0]!), 'first id is the row reason').toBe(row.querySelector('[data-reason]'));
        for (const id of ids) {
          const target = document.getElementById(id);
          expect(target, id).not.toBeNull();
          expect(row.contains(target)).toBe(true);
          expect(target!.hidden).toBe(false);
          expect(target!.textContent).toMatch(/\S/);
        }
      }
      unmount();
    }
  });

  describe.each([
    ['en-US', {
      file: 'policy.json could not be read cleanly, so nothing can be changed here.',
      deny: 'Denied by your rule no-edit; edit policy.json to change it.',
      allow: 'Allowed by your rule my-allow; edit policy.json to change it',
      notManaged: 'This setting is not managed by this screen; edit policy.json to change it.',
      viewOnly: 'This version only shows these settings; changing them here is not available yet.',
    }],
    ['zh-TW', {
      file: 'policy.json 無法正常讀取，所以這裡不能變更任何設定。',
      deny: '被你的規則 no-edit 拒絕；要改請編輯 policy.json。',
      allow: '由你的規則 my-allow 允許；要改請編輯 policy.json',
      notManaged: '這項設定不由這個畫面管理；要改請編輯 policy.json。',
      viewOnly: '這個版本只顯示這些設定，還不能在這裡變更。',
    }],
  ] as const)('reason text in %s', (locale, r) => {
    const described = (cls: string) => {
      const s = container!.querySelector<HTMLInputElement>(`[data-policy-row="${cls}"] input`)!;
      return document.getElementById(s.getAttribute('aria-describedby')!.split(/\s+/)[0]!)!.textContent;
    };

    it('the element aria-describedby names says why, per reason', async () => {
      await mount(viewWith(v => {
        Object.assign(setting(v, 'workspace_edit'), { state: 'denied_by_rule', rule_ids: ['no-edit'] });
        Object.assign(setting(v, 'read_only'), { state: 'user_only', ui_managed: false, rule_ids: [] });
      }), locale);
      expect(described('read_only')).toBe(r.notManaged);
      expect(described('workspace_edit')).toBe(r.deny);
      expect(described('command')).toBe(r.allow);
      unmount();
      await mount(broken('ignored', 'parse'), locale);
      for (const cls of ['read_only', 'workspace_edit', 'command']) expect(described(cls)).toBe(r.file);
      unmount();
      await mount(baseView(), locale);
      expect(described('read_only')).toBe(r.viewOnly);
    });

    it('a broken file outranks a Deny rule', async () => {
      const view = broken('deny_rules_only', 'parse');
      Object.assign(setting(view, 'workspace_edit'), { state: 'denied_by_rule', rule_ids: ['no-edit'] });
      await mount(view, locale);
      expect(described('workspace_edit')).toBe(r.file);
      expect(described('workspace_edit')).not.toBe(r.deny);
      // the state text still names the rule
      expect(container!.querySelector('[data-policy-row="workspace_edit"] [data-state-text]')?.textContent).toContain('no-edit');
    });
  });

  it('checked follows state alone, whatever ui_managed and rule_ids say', async () => {
    await mount(viewWith(v => {
      Object.assign(setting(v, 'read_only'), { state: 'ask', ui_managed: true, rule_ids: ['x'] });
      Object.assign(setting(v, 'workspace_edit'), { state: 'auto', ui_managed: false, rule_ids: ['y'] });
      Object.assign(setting(v, 'command'), { state: 'auto', ui_managed: false, rule_ids: [] });
    }));
    expect(switches().map(s => s.checked)).toEqual([false, true, true]);
  });

  it('a contradictory view is refused: the screen shows the load error, not two reasons at once', async () => {
    const auto = (v: PolicySettingsView) => Object.assign(setting(v, 'read_only'), { state: 'auto' });
    await mount(viewWith(v => { v.file_state = 'ignored'; auto(v); }));
    expect(container!.querySelector('[role="alert"]')).not.toBeNull();
    expect(switches()).toHaveLength(0);
  });

  it('the reason text names your rule, the broken file, or the read-only version', async () => {
    await mount(baseView());
    const reason = (cls: string) => container!.querySelector(`[data-policy-row="${cls}"] [data-reason]`)?.textContent;
    expect(reason('read_only')).toBe('This version only shows these settings; changing them here is not available yet.');
    expect(reason('command')).toBe('Allowed by your rule my-allow; edit policy.json to change it');
  });

  it('canEnableSwitch over every file state × state × ui_managed × rule_ids', () => {
    let enabled = 0;
    let cases = 0;
    for (const file of POLICY_FILE_STATES) {
      for (const state of POLICY_CLASS_STATES) {
        for (const ui_managed of [false, true]) {
          for (const rule_ids of [[], ['r1']]) {
            const readable = file === 'loaded' || file === 'absent';
            const expected = readable && (state === 'ask' || (state === 'auto' && ui_managed && rule_ids.length === 0));
            const got = canEnableSwitch(file, { class: 'command', state, ui_managed, rule_ids });
            expect(got, `${file} ${state} ui=${ui_managed} ids=${rule_ids.length}`).toBe(expected);
            cases += 1;
            if (got) enabled += 1;
          }
        }
      }
    }
    expect(cases).toBe(4 * 5 * 2 * 2);
    // precondition: both outcomes occur (ask x 2 files x 4 combos = 8, auto + ui_managed + no ids x 2 files = 2)
    expect(enabled).toBe(10);
  });

  it('banner for deny_rules_only and ignored: kind, path, Copy path, Reload, and no Reset', async () => {
    for (const [file_state, banner] of [
      ['deny_rules_only', 'policy.json could not be read: only its Deny rules apply'],
      ['ignored', 'policy.json could not be read: every request asks you'],
    ] as const) {
      const writeText = vi.fn().mockResolvedValue(undefined);
      Object.defineProperty(navigator, 'clipboard', { value: { writeText }, configurable: true });
      await mount(broken(file_state, 'parse'));
      expect(text()).toContain(banner);
      expect(text()).toContain('Reason: the file is not valid JSON, does not have the expected structure, or is too large');
      expect(text()).not.toMatch(/Reason: parse/);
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
    await mount(broken('ignored', 'io'));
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

  it('every file error kind has its own English and Chinese text, never the raw identifier', () => {
    const seen = new Set<string>();
    for (const kind of POLICY_FILE_ERROR_KINDS) {
      for (const locale of ['en-US', 'zh-TW'] as const) {
        const text = (catalogs[locale] as Readonly<Record<string, string>>)[`approvals.fileError.${kind}`];
        expect(text, `${locale} ${kind}`).toMatch(/\S/);
        expect(text).not.toBe(kind);
        if (locale === 'zh-TW') expect(text).toMatch(/[\u4e00-\u9fff]/);
        seen.add(`${locale} ${text}`);
      }
    }
    expect(seen.size).toBe(POLICY_FILE_ERROR_KINDS.length * 2);
  });

  it('the banner shows a localized text for each file error kind', async () => {
    for (const kind of POLICY_FILE_ERROR_KINDS) {
      await mount(broken('ignored', kind), 'zh-TW');
      expect(text()).toContain('原因：');
      expect(text()).toContain('檔案：');
      expect(text()).not.toContain(kind === 'io' ? '原因：io' : kind);
      unmount();
    }
  });

  it('colons come from the strings: full-width in Chinese', async () => {
    await mount(baseView(), 'zh-TW');
    expect(container!.querySelector('[data-policy-other="config_write"]')?.textContent).toBe('修改設定檔：只有你能核准');
    unmount();
    await mount(baseView(), 'en-US');
    expect(container!.querySelector('[data-policy-other="config_write"]')?.textContent).toBe('Change configuration files: Only you can approve this');
  });

  describe('focus after Reload', () => {
    it('success: focus ends on the section, not on body', async () => {
      await mount(broken('ignored', 'parse'));
      const reload = button('Reload')!;
      reload.focus();
      expect(document.activeElement).toBe(reload);
      await act(async () => reload.click());
      expect(container!.querySelector('[data-policy-settings]')).toBe(document.activeElement);
      expect(document.activeElement).not.toBe(document.body);
    });

    it('failure: focus moves to the alert', async () => {
      await mount(broken('ignored', 'parse'));
      const reload = button('Reload')!;
      reload.focus();
      tauri.invoke.mockReset();
      tauri.invoke.mockRejectedValue(new Error('boom'));
      await act(async () => reload.click());
      const alert = container!.querySelector<HTMLElement>('[role="alert"]')!;
      expect(alert).not.toBeNull();
      expect(document.activeElement).toBe(alert);
    });

    it('the first load with focus on body leaves it on body', async () => {
      (document.activeElement as HTMLElement | null)?.blur();
      expect(document.activeElement).toBe(document.body);
      await mount(baseView());
      expect(switches()).toHaveLength(3);
      expect(document.activeElement).toBe(document.body);
    });

    it('a Reload does not pull focus back from a button the user moved to meanwhile', async () => {
      await mount(broken('ignored', 'parse'));
      const outside = document.createElement('button');
      document.body.appendChild(outside);
      const reload = button('Reload')!;
      reload.focus();
      let finish: (v: PolicySettingsView) => void = () => undefined;
      tauri.invoke.mockReset();
      tauri.invoke.mockImplementation(() => new Promise<PolicySettingsView>(resolve => { finish = resolve; }));
      await act(async () => reload.click());
      outside.focus();
      await act(async () => finish(baseView()));
      expect(switches()).toHaveLength(3);
      expect(document.activeElement).toBe(outside);
      outside.remove();
    });

    it('the Codex note is part of the workspace_edit switch description only', async () => {
      await mount(baseView());
      const note = container!.querySelector('[data-codex-note]')!;
      const described = (cls: string) => container!.querySelector(`[data-policy-row="${cls}"] input`)!.getAttribute('aria-describedby')!.split(/\s+/);
      expect(described('workspace_edit')).toContain(note.id);
      expect(described('read_only')).not.toContain(note.id);
      expect(described('command')).not.toContain(note.id);
    });

    it('the first load does not take focus', async () => {
      const outside = document.createElement('button');
      document.body.appendChild(outside);
      outside.focus();
      await mount(baseView());
      expect(document.activeElement).toBe(outside);
      outside.remove();
    });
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
