import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const tauri = vi.hoisted(() => ({ invoke: vi.fn() }));
vi.mock('@tauri-apps/api/core', () => ({ invoke: tauri.invoke }));

import fixture from '../../src-tauri/tests/fixtures/ipc/update.json';
import {
  UPDATE_ERROR_CODES, isUpdateSettings, isUpdateStatus, updateCheck, updateInstall, updateSettingsGet, updateSettingsSet,
} from './update';
import { catalogs } from '../i18n/messages';

const internals = window as unknown as Record<string, unknown>;

describe('update IPC (P9-4)', () => {
  beforeEach(() => {
    internals.__TAURI_INTERNALS__ = {};
    tauri.invoke.mockReset();
  });
  afterEach(() => {
    delete internals.__TAURI_INTERNALS__;
  });

  it('error_codes_equal_fixture', () => {
    expect([...UPDATE_ERROR_CODES]).toEqual(fixture.error_codes);
  });

  it('every_error_code_has_en_and_zh_text', () => {
    for (const locale of ['en-US', 'zh-TW'] as const) {
      const table = catalogs[locale] as Readonly<Record<string, string>>;
      for (const code of [...UPDATE_ERROR_CODES, 'starting', 'startup_failed', 'internal']) {
        expect(table[`update.error.${code}`], `${locale} ${code}`).toMatch(/\S/);
      }
    }
  });

  it('fixture_shapes_match_the_type_guards', () => {
    expect(isUpdateStatus(fixture.status_available)).toBe(true);
    expect(isUpdateStatus(fixture.status_current)).toBe(true);
    expect(isUpdateSettings(fixture.settings_default)).toBe(true);
    expect(isUpdateStatus({ ...fixture.status_available, tag: undefined })).toBe(false);
    expect(isUpdateStatus({ ...fixture.status_current, tag: 'v0.1.0-alpha.1' })).toBe(false);
    expect(isUpdateStatus({ current: '0.1.0-alpha.0', available: null })).toBe(false);
    expect(isUpdateSettings({ update_auto_check: 'yes' })).toBe(false);
  });

  it('wrappers_call_the_commands_with_fixed_argument_names', async () => {
    tauri.invoke.mockResolvedValueOnce(fixture.status_available);
    expect(await updateCheck()).toEqual(fixture.status_available);
    expect(tauri.invoke).toHaveBeenLastCalledWith('update_check');
    tauri.invoke.mockResolvedValueOnce(undefined);
    await updateInstall('v0.1.0-alpha.1');
    expect(tauri.invoke).toHaveBeenLastCalledWith('update_install', { tag: 'v0.1.0-alpha.1' });
    tauri.invoke.mockResolvedValueOnce(fixture.settings_default);
    await updateSettingsGet();
    expect(tauri.invoke).toHaveBeenLastCalledWith('update_settings_get');
    tauri.invoke.mockResolvedValueOnce({ update_auto_check: false });
    await updateSettingsSet(false);
    expect(tauri.invoke).toHaveBeenLastCalledWith('update_settings_set', { updateAutoCheck: false });
  });

  it('bad_shapes_throw', async () => {
    tauri.invoke.mockResolvedValueOnce({ current: 1 });
    await expect(updateCheck()).rejects.toThrow('unexpected shape');
    delete internals.__TAURI_INTERNALS__;
    await expect(updateCheck()).rejects.toThrow('not running inside Tauri');
  });
});
