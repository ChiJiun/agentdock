import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const tauri = vi.hoisted(() => ({ invoke: vi.fn() }));
vi.mock('@tauri-apps/api/core', () => ({ invoke: tauri.invoke }));

import fixture from '../../src-tauri/tests/fixtures/ipc/policy_settings_view.json';
import { POLICY_CLASSES } from './contract';
import {
  POLICY_CLASS_STATES, POLICY_FILE_ERROR_KINDS, POLICY_FILE_STATES, POLICY_SETTINGS_ERROR_CODES,
  isPolicySettingsView, policySettingsLoad, policySettingsSave, type PolicySettingsView,
} from './policySettings';

const internals = window as unknown as Record<string, unknown>;
const view = () => structuredClone(fixture.view) as unknown as PolicySettingsView;

describe('policy settings IPC (P4-7 PR 4)', () => {
  it('value_sets_equal_fixture', () => {
    expect([...POLICY_CLASS_STATES]).toEqual(fixture.states);
    expect([...POLICY_FILE_STATES]).toEqual(fixture.file_states);
    expect([...POLICY_FILE_ERROR_KINDS]).toEqual(fixture.file_errors);
    expect([...POLICY_SETTINGS_ERROR_CODES]).toEqual(fixture.error_codes);
    expect(POLICY_SETTINGS_ERROR_CODES).toHaveLength(12);
  });

  it('view_fixture_uses_known_values', () => {
    const view = fixture.view as PolicySettingsView;
    expect(view.classes.map((c) => c.class).sort()).toEqual([...POLICY_CLASSES].sort());
    for (const c of view.classes) expect(POLICY_CLASS_STATES).toContain(c.state);
    expect(POLICY_FILE_STATES).toContain(view.file_state);
    expect('file_error' in view).toBe(false);
  });

  it('fixture_view_passes_the_guard_and_malformed_views_fail', () => {
    expect(isPolicySettingsView(fixture.view)).toBe(true);
    const bad = (edit: (v: Record<string, any>) => void) => {
      const v = view() as unknown as Record<string, any>;
      edit(v);
      return isPolicySettingsView(v);
    };
    expect(bad(() => undefined)).toBe(true);
    expect(isPolicySettingsView(null)).toBe(false);
    expect(bad(v => { v.file_state = 'broken'; })).toBe(false);
    expect(bad(v => { v.file_error = 'nope'; })).toBe(false);
    expect(bad(v => { v.file_error = 'parse'; })).toBe(true);
    expect(bad(v => { v.digest = 5; })).toBe(false);
    expect(bad(v => { v.file_path = undefined; })).toBe(false);
    expect(bad(v => { v.ignored_rule_ids = [1]; })).toBe(false);
    expect(bad(v => { v.classes[0].state = 'maybe'; })).toBe(false);
    expect(bad(v => { v.classes[0].class = 'everything'; })).toBe(false);
    expect(bad(v => { v.classes[0].ui_managed = 'yes'; })).toBe(false);
    expect(bad(v => { v.classes[0].rule_ids = [null]; })).toBe(false);
    expect(bad(v => { v.classes.pop(); })).toBe(false);
    expect(bad(v => { v.classes.push({ ...v.classes[0] }); })).toBe(false);
    // one class replaced by another: still 13 entries, `command` twice and `config_write` missing
    expect(bad(v => { v.classes[3].class = 'command'; })).toBe(false);
  });

  it('views that contradict the loader are refused', () => {
    const bad = (edit: (v: Record<string, any>) => void) => {
      const v = view() as unknown as Record<string, any>;
      edit(v);
      return isPolicySettingsView(v);
    };
    const cls = (v: Record<string, any>, name: string) => v.classes.find((c: any) => c.class === name);
    expect(bad(v => { v.file_state = 'ignored'; })).toBe(false);          // the fixture has auto and denied rows
    expect(bad(v => { v.file_state = 'deny_rules_only'; })).toBe(false);  // auto rows
    expect(bad(v => { v.file_state = 'absent'; })).toBe(false);
    expect(bad(v => { cls(v, 'git_push').rule_ids = []; })).toBe(false);  // denied without a rule id
    expect(bad(v => { cls(v, 'config_write').rule_ids = ['x']; })).toBe(false);
    // each refusing condition on its own: the only contradiction in an otherwise valid absent / ignored view
    const asAbsent = (v: Record<string, any>) => {
      v.file_state = 'absent';
      v.ignored_rule_ids = [];
      for (const c of v.classes) Object.assign(c, { state: c.state === 'user_only' || c.state === 'not_offered' ? c.state : 'ask', ui_managed: false, rule_ids: [] });
    };
    expect(bad(v => { asAbsent(v); })).toBe(true);
    expect(bad(v => { asAbsent(v); cls(v, 'read_only').ui_managed = true; })).toBe(false);
    expect(bad(v => { asAbsent(v); cls(v, 'read_only').rule_ids = ['x']; })).toBe(false);
    expect(bad(v => { asAbsent(v); Object.assign(cls(v, 'pr_merge'), { state: 'denied_by_rule', rule_ids: ['d'] }); })).toBe(false);
    expect(bad(v => { asAbsent(v); cls(v, 'read_only').state = 'auto'; })).toBe(false);
    const asIgnored = (v: Record<string, any>) => {
      asAbsent(v);
      v.file_state = 'ignored';
      v.file_error = 'parse';
    };
    expect(bad(v => { asIgnored(v); })).toBe(true);
    expect(bad(v => { asIgnored(v); Object.assign(cls(v, 'git_push'), { state: 'denied_by_rule', rule_ids: ['d'] }); })).toBe(false);
    expect(bad(v => { asIgnored(v); cls(v, 'read_only').state = 'auto'; })).toBe(false);
    // contradiction-free files of each kind pass
    expect(bad(v => { v.file_state = 'deny_rules_only'; cls(v, 'read_only').state = 'ask'; cls(v, 'command').state = 'ask'; cls(v, 'command').rule_ids = []; })).toBe(true);
  });

  describe('invoke wrappers', () => {
    beforeEach(() => {
      internals.__TAURI_INTERNALS__ = {};
      tauri.invoke.mockReset();
    });
    afterEach(() => {
      delete internals.__TAURI_INTERNALS__;
    });

    it('load_takes_no_arguments_and_returns_the_view', async () => {
      tauri.invoke.mockResolvedValue(fixture.view);
      await expect(policySettingsLoad()).resolves.toEqual(fixture.view);
      expect(tauri.invoke.mock.calls).toEqual([['policy_settings_load']]);
    });

    it('load_rejects_an_unexpected_shape_and_a_missing_host', async () => {
      tauri.invoke.mockResolvedValue({ file_state: 'loaded' });
      await expect(policySettingsLoad()).rejects.toThrow(/unexpected shape/);
      delete internals.__TAURI_INTERNALS__;
      tauri.invoke.mockClear();
      await expect(policySettingsLoad()).rejects.toThrow(/not running inside Tauri/);
      expect(tauri.invoke).not.toHaveBeenCalled();
    });

    it('save_sends_camelCase_confirmLoosen_and_never_confirm_loosen', async () => {
      tauri.invoke.mockResolvedValue(fixture.view);
      await policySettingsSave([{ class: 'command', auto: true }], 'd1', ['command']);
      const [command, args] = tauri.invoke.mock.calls[0]!;
      expect(command).toBe('policy_settings_save');
      expect(Object.keys(args as object).sort()).toEqual(['confirmLoosen', 'digest', 'toggles']);
      expect(args).toEqual({ toggles: [{ class: 'command', auto: true }], digest: 'd1', confirmLoosen: ['command'] });
      expect('confirm_loosen' in (args as object)).toBe(false);
    });

    it('save_returns_ok_with_the_view', async () => {
      tauri.invoke.mockResolvedValue(fixture.view);
      await expect(policySettingsSave([], 'd1', [])).resolves.toEqual({ ok: true, value: fixture.view });
    });

    it('save_returns_ok_false_for_a_known_code_and_throws_for_anything_else', async () => {
      for (const code of POLICY_SETTINGS_ERROR_CODES) {
        tauri.invoke.mockRejectedValueOnce({ code, message: 'x' });
        await expect(policySettingsSave([], 'd1', [])).resolves.toEqual({ ok: false, error: code, message: 'x' });
      }
      tauri.invoke.mockRejectedValueOnce({ code: 'policy_write_failed', message: 5 });
      await expect(policySettingsSave([], 'd1', [])).resolves.toEqual({ ok: false, error: 'policy_write_failed' });
      const unknown = { code: 'not_a_policy_code', message: 'x' };
      tauri.invoke.mockRejectedValueOnce(unknown);
      await expect(policySettingsSave([], 'd1', [])).rejects.toBe(unknown);
      const plain = new Error('boom');
      tauri.invoke.mockRejectedValueOnce(plain);
      await expect(policySettingsSave([], 'd1', [])).rejects.toBe(plain);
      tauri.invoke.mockResolvedValueOnce({ file_state: 'loaded' });
      await expect(policySettingsSave([], 'd1', [])).rejects.toThrow(/unexpected shape/);
    });
  });
});
