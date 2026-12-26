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
import { SettingsView } from './SettingsView';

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

describe('PolicySettings (P4-7 PR 5a)', () => {
  it('the fixture view passes the guard and loads with no arguments', async () => {
    expect(isPolicySettingsView(fixture.view)).toBe(true);
    expect(POLICY_SETTINGS_ERROR_CODES).toHaveLength(12);
    await mount(baseView());
    expect(tauri.invoke.mock.calls).toEqual([['policy_settings_load']]);
  });

  it('draws exactly three switches, in order, and none for the ten other classes', async () => {
    await mount(baseView());
    const all = switches();
    expect(all).toHaveLength(3);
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
    let disabled = 0;
    let enabled = 0;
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
        const row = s.closest('[data-policy-row]')!;
        const ids = (s.getAttribute('aria-describedby') ?? '').split(/\s+/).filter(Boolean);
        expect(ids.length, 'aria-describedby').toBeGreaterThan(0);
        const reason = row.querySelector('[data-reason]');
        expect(s.disabled, 'a reason is shown exactly when the switch is disabled').toBe(reason !== null);
        if (reason === null) enabled += 1;
        else {
          disabled += 1;
          expect(document.getElementById(ids[0]!), 'first id is the row reason').toBe(reason);
        }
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
    // precondition: both kinds of row occur (base 1 + denied 2 + ignored 3 disabled of 12)
    expect([disabled, enabled]).toEqual([6, 6]);
  });

  describe.each([
    ['en-US', {
      file: 'policy.json could not be read cleanly, so nothing can be changed here.',
      deny: 'Denied by your rule no-edit; edit policy.json to change it.',
      allow: 'Allowed by your rule my-allow; edit policy.json to change it',
      notManaged: 'This setting is not managed by this screen; edit policy.json to change it.',
    }],
    ['zh-TW', {
      file: 'policy.json 無法正常讀取，所以這裡不能變更任何設定。',
      deny: '被你的規則 no-edit 拒絕；要改請編輯 policy.json。',
      allow: '由你的規則 my-allow 允許；要改請編輯 policy.json',
      notManaged: '這項設定不由這個畫面管理；要改請編輯 policy.json。',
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

  it('a switch that can be used has no reason text; one held by your rule names it', async () => {
    await mount(baseView());
    const reason = (cls: string) => container!.querySelector(`[data-policy-row="${cls}"] [data-reason]`)?.textContent;
    expect(reason('read_only')).toBeUndefined();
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

const catalog = (locale: Locale) => catalogs[locale] as Readonly<Record<string, string>>;
type SaveArgs = { toggles: { class: string; auto: boolean }[]; digest: string; confirmLoosen: string[] };
type Reply = (args: SaveArgs) => Promise<unknown>;

/** All three switches ask; `digest-0`. */
const allAsk = () => viewWith(v => {
  v.digest = 'digest-0';
  for (const cls of ['read_only', 'workspace_edit', 'command']) Object.assign(setting(v, cls), { state: 'ask', ui_managed: false, rule_ids: [] });
});
const uiOn = (v: PolicySettingsView, cls: string) => { Object.assign(setting(v, cls), { state: 'auto', ui_managed: true, rule_ids: [] }); return v; };

describe('PolicySettings saves (P4-7 PR 5b)', () => {
  let saves: SaveArgs[];
  let loads: number;
  let stored: PolicySettingsView;

  /** A backend that applies the toggles and returns a new digest, unless `reply` answers. */
  async function mountSaving(view: PolicySettingsView, options: { reply?: Reply; locale?: Locale; settings?: () => void } = {}) {
    saves = [];
    loads = 0;
    stored = view;
    internals.__TAURI_INTERNALS__ = {};
    tauri.invoke.mockReset();
    tauri.invoke.mockImplementation(async (command: string, args?: unknown) => {
      if (command === 'policy_settings_load') { loads += 1; return structuredClone(stored); }
      if (command !== 'policy_settings_save') throw new Error(`unexpected ${command}`);
      const sent = args as SaveArgs;
      saves.push(structuredClone(sent));
      if (options.reply) return options.reply(sent);
      return applied(sent);
    });
    container = document.createElement('div');
    document.body.appendChild(container);
    root = createRoot(container);
    const node = options.settings ? <SettingsView initialSection="approvals" onClose={options.settings}/> : <PolicySettings/>;
    await act(async () => root?.render(<LanguageProvider locale={options.locale ?? 'en-US'}>{node}</LanguageProvider>));
  }
  function applied(args: SaveArgs): PolicySettingsView {
    stored = structuredClone(stored);
    stored.digest = `digest-${saves.length}`;
    for (const t of args.toggles) Object.assign(setting(stored, t.class), { state: t.auto ? 'auto' : 'ask', ui_managed: t.auto, rule_ids: [] });
    return structuredClone(stored);
  }
  const sw = (cls: string) => container!.querySelector<HTMLInputElement>(`[data-policy-row="${cls}"] input`)!;
  const dialog = () => container!.querySelector<HTMLElement>('[role="dialog"][aria-labelledby]:not([data-settings-view])');
  const inDialog = (name: string) => [...dialog()!.querySelectorAll('button')].find(b => b.textContent === name)!;
  const understand = () => dialog()!.querySelector<HTMLInputElement>('input[type="checkbox"]');
  const alerts = () => [...container!.querySelectorAll<HTMLElement>('[role="alert"]')];
  const click = async (el: HTMLElement) => { await act(async () => { el.focus(); el.click(); }); };
  const key = async (target: EventTarget, name: string) => { await act(async () => { target.dispatchEvent(new KeyboardEvent('keydown', { key: name, bubbles: true, cancelable: true })); }); };
  const settle = () => act(async () => { await new Promise(resolve => setTimeout(resolve, 5)); });
  /** `focus()` calls, because jsdom keeps focus on a control that becomes disabled and so hides a missing call. */
  function spyFocus() {
    const focused: Element[] = [];
    const real = HTMLElement.prototype.focus;
    const spy = vi.spyOn(HTMLElement.prototype, 'focus').mockImplementation(function (this: HTMLElement, o?: FocusOptions) { focused.push(this); real.call(this, o); });
    return { focused, restore: () => spy.mockRestore() };
  }

  it('enables a switch only by the rule of §5 PR 5a step 3', async () => {
    const hand = viewWith(v => {
      Object.assign(setting(v, 'read_only'), { state: 'denied_by_rule', ui_managed: false, rule_ids: ['no-read'] });
      Object.assign(setting(v, 'workspace_edit'), { state: 'auto', ui_managed: true, rule_ids: ['mine'] });
      Object.assign(setting(v, 'command'), { state: 'auto', ui_managed: true, rule_ids: [] });
    });
    const table: [string, PolicySettingsView, boolean[]][] = [
      ['loaded, ask', allAsk(), [true, true, true]],
      ['absent, ask', absentView(), [true, true, true]],
      ['loaded, denied / hand allow / ui', hand, [false, false, true]],
      ['deny_rules_only', broken('deny_rules_only', 'parse'), [false, false, false]],
      ['ignored', broken('ignored', 'parse'), [false, false, false]],
    ];
    for (const [name, view, enabled] of table) {
      await mountSaving(view);
      expect(switches().map(s => !s.disabled), name).toEqual(enabled);
      for (const s of switches()) if (s.disabled) await click(s);
      expect(saves, name).toEqual([]);
      expect(dialog(), name).toBeNull();
      unmount();
    }
  });

  it.each(['read_only', 'workspace_edit', 'command'])('turning %s on asks first and sends confirmLoosen for exactly that class', async cls => {
    await mountSaving(allAsk());
    await click(sw(cls));
    expect(dialog()?.getAttribute('aria-modal')).toBe('true');
    expect(document.getElementById(dialog()!.getAttribute('aria-labelledby')!)?.textContent).toBe(`Auto-approve “${catalog('en-US')[`approvals.class.${cls}`]}”?`);
    expect(sw(cls).checked, 'nothing changed yet').toBe(false);
    expect(saves).toEqual([]);
    await click(inDialog('Allow'));
    expect(tauri.invoke.mock.calls.filter(c => c[0] === 'policy_settings_save')).toEqual([
      ['policy_settings_save', { toggles: [{ class: cls, auto: true }], digest: 'digest-0', confirmLoosen: [cls] }],
    ]);
    expect(dialog()).toBeNull();
    expect(sw(cls).checked).toBe(true);
    expect(alerts()).toHaveLength(0);
    await settle();
    expect(document.activeElement).toBe(sw(cls));
  });

  it('focus starts on Cancel, so Enter does not confirm; Cancel sends nothing', async () => {
    await mountSaving(allAsk());
    await click(sw('command'));
    expect(document.activeElement).toBe(inDialog('Cancel'));
    await key(document.activeElement!, 'Enter');
    expect(saves).toEqual([]);
    await click(inDialog('Cancel'));
    expect(dialog()).toBeNull();
    expect(saves).toEqual([]);
    expect(sw('command').checked).toBe(false);
  });

  it('Escape closes only the dialog and gives focus back to the switch, also with focus on body', async () => {
    const closed = vi.fn();
    for (const fromBody of [false, true]) {
      await mountSaving(allAsk(), { settings: closed });
      await click(sw('command'));
      expect(dialog()).not.toBeNull();
      if (fromBody) {
        await act(async () => (document.activeElement as HTMLElement).blur());
        expect(document.activeElement).toBe(document.body);
      }
      await key(document.activeElement!, 'Escape');
      expect(dialog()).toBeNull();
      expect(closed).not.toHaveBeenCalled();
      expect(container!.querySelector('[data-settings-view]')).not.toBeNull();
      await settle();
      expect(document.activeElement).toBe(sw('command'));
      expect(saves).toEqual([]);
      unmount();
    }
    // precondition: without the dialog the same key does close Settings
    await mountSaving(allAsk(), { settings: closed });
    await key(document.body, 'Escape');
    expect(closed).toHaveBeenCalledTimes(1);
  });

  it('while an Allow is pending Escape does nothing and a second Allow is not sent', async () => {
    const closed = vi.fn();
    let finish: (v: unknown) => void = () => undefined;
    await mountSaving(allAsk(), { settings: closed, reply: () => new Promise(resolve => { finish = resolve; }) });
    await click(sw('command'));
    const allow = inDialog('Allow');
    await act(async () => { allow.click(); allow.click(); });
    expect(saves).toHaveLength(1);
    expect(dialog()!.textContent).toContain('Saving…');
    expect(allow.disabled).toBe(true);
    await key(dialog()!, 'Escape');
    await act(async () => (document.activeElement as HTMLElement).blur());
    await key(document.body, 'Escape');
    expect(dialog()).not.toBeNull();
    expect(closed).not.toHaveBeenCalled();
    await act(async () => finish(applied(saves[0]!)));
    expect(dialog()).toBeNull();
    expect(sw('command').checked).toBe(true);
  });

  it('turning a switch off sends at once with an empty confirmLoosen', async () => {
    await mountSaving(uiOn(allAsk(), 'command'));
    await click(sw('command'));
    expect(dialog()).toBeNull();
    expect(saves).toEqual([{ toggles: [{ class: 'command', auto: false }], digest: 'digest-0', confirmLoosen: [] }]);
    expect(sw('command').checked).toBe(false);
  });

  it('every save sends the digest of the last view received', async () => {
    await mountSaving(uiOn(uiOn(allAsk(), 'command'), 'read_only'));
    await click(sw('command'));
    await click(sw('read_only'));
    await click(sw('workspace_edit'));
    await click(inDialog('Allow'));
    expect(saves.map(s => s.digest)).toEqual(['digest-0', 'digest-1', 'digest-2']);
    expect(loads).toBe(1);
  });

  it('while a save is pending every switch is aria-disabled, keeps focus and sends nothing', async () => {
    let finish: (v: unknown) => void = () => undefined;
    await mountSaving(uiOn(uiOn(allAsk(), 'command'), 'read_only'), { reply: () => new Promise(resolve => { finish = resolve; }) });
    expect(switches().map(s => s.hasAttribute('aria-disabled'))).toEqual([false, false, false]);
    await act(async () => { sw('command').focus(); sw('command').click(); sw('read_only').click(); });
    expect(saves).toHaveLength(1);
    for (const s of switches()) {
      expect(s.getAttribute('aria-disabled')).toBe('true');
      expect(s.disabled).toBe(false);
      expect(document.getElementById(s.getAttribute('aria-describedby')!.split(' ')[0]!)?.textContent).toBe('Saving…');
    }
    expect(document.activeElement).toBe(sw('command'));
    await click(sw('read_only'));
    await click(sw('workspace_edit'));
    expect(saves).toHaveLength(1);
    expect(dialog()).toBeNull();
    expect(sw('command').checked, 'the old state until the backend answers').toBe(true);
    await act(async () => finish(applied(saves[0]!)));
    expect(sw('command').checked).toBe(false);
    expect(switches().some(s => s.hasAttribute('aria-disabled'))).toBe(false);
  });

  describe.each(['en-US', 'zh-TW'] as const)('workspace_edit with command in %s', locale => {
    const t = (k: string) => catalog(locale)[k]!;

    it.each([['workspace_edit', 'command'], ['command', 'workspace_edit']])('turning %s on while %s is on needs a second check', async (cls, other) => {
      await mountSaving(uiOn(allAsk(), other), { locale });
      await click(sw(cls));
      const warning = dialog()!.querySelector('[data-policy-both]')!;
      expect(warning.textContent).toContain(t('approvals.class.workspace_edit'));
      expect(warning.textContent).toContain(t('approvals.class.command'));
      expect(warning.textContent).not.toMatch(/[{}]/);
      expect(text()).not.toMatch(/full access|skip confirm|完全權限|略過確認/i);
      const allow = inDialog(t('approvals.confirm.allow'));
      expect(allow.disabled).toBe(true);
      await click(allow);
      expect(saves).toEqual([]);
      await click(understand()!);
      expect(allow.disabled).toBe(false);
      await click(allow);
      expect(saves).toEqual([{ toggles: [{ class: cls, auto: true }], digest: 'digest-0', confirmLoosen: [cls] }]);
    });

    it.each([['read_only', 'command'], ['command', 'read_only'], ['command', null]])('turning %s on with only %s on needs none', async (cls, other) => {
      await mountSaving(other === null ? allAsk() : uiOn(allAsk(), other), { locale });
      await click(sw(cls));
      expect(dialog()!.querySelector('[data-policy-both]')).toBeNull();
      expect(understand()).toBeNull();
      expect(inDialog(t('approvals.confirm.allow')).disabled).toBe(false);
    });
  });

  it('a hand-written Allow of the other class also triggers the second check', async () => {
    const view = allAsk();
    Object.assign(setting(view, 'command'), { state: 'auto', ui_managed: false, rule_ids: ['my-allow'] });
    await mountSaving(view);
    await click(sw('workspace_edit'));
    expect(understand()).not.toBeNull();
    expect(inDialog('Allow').disabled).toBe(true);
  });

  it('the dialog shows the warning text of the class it turns on, and that running tasks are included', async () => {
    await mountSaving(allAsk());
    await click(sw('command'));
    expect(dialog()!.textContent).toContain(catalog('en-US')['approvals.row.command']);
    expect(dialog()!.textContent).toContain('tasks that are already running');
  });

  describe('failures', () => {
    const refuse = (code: string, message = 'raw backend text'): Reply => () => Promise.reject({ code, message });
    const RETRY = ['starting', 'startup_failed', 'policy_write_failed'];
    const HAND_EDIT = ['policy_file_invalid', 'policy_unknown_fields', 'policy_reserved_id', 'class_has_hand_written_rule', 'policy_too_many_rules'];

    it('a failed Allow keeps the dialog open with one focused alert; Cancel then offers Reload', async () => {
      await mountSaving(allAsk(), { reply: refuse('policy_changed_on_disk') });
      await click(sw('command'));
      const spy = spyFocus();
      await act(async () => inDialog('Allow').click());
      spy.restore();
      expect(alerts()).toHaveLength(1);
      expect(dialog()!.contains(alerts()[0]!)).toBe(true);
      expect(alerts()[0]!.textContent).toBe('policy.json was changed outside AgentDock. Reload to see the current rules.');
      expect(spy.focused).toContain(alerts()[0]);
      expect(document.activeElement).toBe(alerts()[0]);
      expect(inDialog('Allow').disabled, 'the stale digest is not sent again').toBe(true);
      expect(sw('command').checked).toBe(false);
      await key(alerts()[0]!, 'Escape');
      expect(dialog()).toBeNull();
      await settle();
      expect(document.activeElement).toBe(sw('command'));
      expect(alerts()).toHaveLength(1);
      expect(button('Try again')).toBeUndefined();
      expect([saves.length, loads]).toEqual([1, 1]);
      stored = uiOn(allAsk(), 'read_only');
      stored.digest = 'outside';
      await click(button('Reload')!);
      expect([saves.length, loads]).toEqual([1, 2]);
      expect(alerts()).toHaveLength(0);
      expect(sw('read_only').checked).toBe(true);
      await click(sw('read_only'));
      expect(saves[1]!.digest).toBe('outside');
    });

    it('a write failure can be confirmed again in the dialog', async () => {
      let fail = true;
      await mountSaving(allAsk(), { reply: args => fail ? Promise.reject({ code: 'policy_write_failed', message: 'x' }) : Promise.resolve(applied(args)) });
      await click(sw('command'));
      await click(inDialog('Allow'));
      expect(alerts()).toHaveLength(1);
      fail = false;
      await click(inDialog('Allow'));
      expect(saves).toHaveLength(2);
      expect(saves[1]).toEqual(saves[0]);
      expect(dialog()).toBeNull();
      expect(alerts()).toHaveLength(0);
      expect(sw('command').checked).toBe(true);
    });

    it('a failed switch-off focuses its alert, and Try again sends the same request', async () => {
      let fail = true;
      await mountSaving(uiOn(allAsk(), 'command'), { reply: args => fail ? Promise.reject({ code: 'policy_write_failed', message: 'x' }) : Promise.resolve(applied(args)) });
      const spy = spyFocus();
      await click(sw('command'));
      spy.restore();
      expect(dialog()).toBeNull();
      expect(alerts()).toHaveLength(1);
      expect(spy.focused).toContain(alerts()[0]);
      expect(document.activeElement).toBe(alerts()[0]);
      expect(sw('command').checked).toBe(true);
      fail = false;
      await click(button('Try again')!);
      expect(saves).toHaveLength(2);
      expect(saves[1]).toEqual({ toggles: [{ class: 'command', auto: false }], digest: 'digest-0', confirmLoosen: [] });
      expect(sw('command').checked).toBe(false);
      expect(alerts()).toHaveLength(0);
      expect(document.activeElement).toBe(sw('command'));
    });

    it('after a failed Allow is cancelled the page never offers to turn it on without the dialog', async () => {
      await mountSaving(allAsk(), { reply: refuse('policy_write_failed') });
      await click(sw('command'));
      await click(inDialog('Allow'));
      await click(inDialog('Cancel'));
      expect(alerts()).toHaveLength(1);
      expect(button('Reload')).toBeDefined();
      expect(button('Try again')).toBeUndefined();
    });

    it('the dialog of another switch does not start with the failure of the last save', async () => {
      await mountSaving(uiOn(allAsk(), 'command'), { reply: refuse('policy_changed_on_disk') });
      await click(sw('command'));
      expect(alerts()).toHaveLength(1);
      await click(sw('read_only'));
      expect(dialog()).not.toBeNull();
      expect(alerts()).toHaveLength(0);
      expect(inDialog('Allow').disabled).toBe(false);
      await click(inDialog('Cancel'));
      expect(alerts(), 'nor does it come back').toHaveLength(0);
    });

    it('a rejection that is not an IPC code, or an answer of the wrong shape, shows the generic error', async () => {
      const generic = 'Could not save. Reload to see the current rules.';
      for (const reply of [() => Promise.reject(new Error('boom')), refuse('not_a_policy_code'), () => Promise.resolve({ file_state: 'loaded' })] as Reply[]) {
        await mountSaving(allAsk(), { reply });
        await click(sw('command'));
        await click(inDialog('Allow'));
        expect(alerts().map(a => a.textContent)).toEqual([generic]);
        expect(dialog()!.contains(alerts()[0]!)).toBe(true);
        expect(inDialog('Allow').disabled).toBe(true);
        unmount();
        await mountSaving(uiOn(allAsk(), 'command'), { reply });
        await click(sw('command'));
        expect(alerts().map(a => a.textContent)).toEqual([generic]);
        expect(button('Reload')).toBeDefined();
        expect(button('Try again')).toBeUndefined();
        unmount();
      }
    });

    it.each(['en-US', 'zh-TW'] as const)('every code has its own text and exit in %s', async locale => {
      const t = (k: string) => catalog(locale)[k]!;
      const seen = new Set<string>();
      expect(POLICY_SETTINGS_ERROR_CODES).toHaveLength(12);
      for (const code of POLICY_SETTINGS_ERROR_CODES) {
        await mountSaving(uiOn(allAsk(), 'command'), { reply: refuse(code, 'rules[2].scope'), locale });
        await click(sw('command'));
        const shown = alerts()[0]!.querySelector('p')!.textContent!;
        expect(shown, code).toMatch(/\S/);
        expect(shown).not.toMatch(/[{}]/);
        expect(shown).not.toBe(t('approvals.saveError.unknown'));
        if (code.includes('_')) expect(shown).not.toContain(code);
        if (locale === 'zh-TW') expect(shown).toMatch(/[\u4e00-\u9fff]/);
        seen.add(shown);
        expect(alerts()[0]!.textContent!.includes('rules[2].scope'), `${code} detail`).toBe(code === 'policy_unknown_fields' || code === 'policy_reserved_id');
        expect(button(t('approvals.reload')), code).toBeDefined();
        expect(button(t('approvals.saveRetry')) !== undefined, `${code} retry`).toBe(RETRY.includes(code));
        expect(button(t('approvals.copyPath')) !== undefined, `${code} copy path`).toBe(HAND_EDIT.includes(code));
        expect(container!.querySelector('[data-save-failure] code')?.textContent, code).toBe(HAND_EDIT.includes(code) ? 'C:\\app data\\policy.json' : undefined);
        unmount();
      }
      expect(seen.size).toBe(12);
    });

    it('an answer after the screen is gone changes nothing', async () => {
      let finish: (v: unknown) => void = () => undefined;
      await mountSaving(uiOn(allAsk(), 'command'), { reply: () => new Promise(resolve => { finish = resolve; }) });
      await click(sw('command'));
      const errors = vi.spyOn(console, 'error').mockImplementation(() => undefined);
      unmount();
      await act(async () => finish(applied(saves[0]!)));
      expect(errors).not.toHaveBeenCalled();
      errors.mockRestore();
      await mount(stored);
      expect(switches()[2]!.checked).toBe(false);
    });
  });
});
