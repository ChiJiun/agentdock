import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const tauri = vi.hoisted(() => ({ invoke: vi.fn() }));
vi.mock('@tauri-apps/api/core', () => ({ invoke: tauri.invoke }));

import fixture from '../../src-tauri/tests/fixtures/ipc/dogfood.json';
import { DOGFOOD_ERROR_CODES, DOGFOOD_FORMATS, GATE8_ITEMS, dogfoodErrorCode, dogfoodExport, dogfoodSummary, isRunSummary } from './dogfood';

const internals = window as unknown as Record<string, unknown>;
beforeEach(() => { internals.__TAURI_INTERNALS__ = {}; tauri.invoke.mockReset(); });
afterEach(() => { delete internals.__TAURI_INTERNALS__; });

describe('dogfood IPC (P9-2a)', () => {
  it('the value sets equal the shared fixture', () => {
    expect([...DOGFOOD_FORMATS]).toEqual(fixture.formats);
    expect([...DOGFOOD_ERROR_CODES]).toEqual(fixture.error_codes);
    expect([...GATE8_ITEMS]).toEqual(Object.keys(fixture.view.gate8));
  });

  it('accepts both fixture views and refuses malformed ones', async () => {
    expect(isRunSummary(fixture.view)).toBe(true);
    expect(isRunSummary(fixture.empty_view)).toBe(true);
    for (const bad of [
      null, {}, { ...fixture.view, tasks: '12' }, { ...fixture.view, median_wall_clock_ms: null },
      { ...fixture.view, gate8: { ...fixture.view.gate8, ten_completed: 'yes' } }, { ...fixture.view, gate8: {} },
    ]) expect(isRunSummary(bad)).toBe(false);
    tauri.invoke.mockResolvedValueOnce({});
    await expect(dogfoodSummary()).rejects.toThrow('unexpected shape');
  });

  it('sends camelCase arguments and maps unknown errors to internal', async () => {
    tauri.invoke.mockResolvedValueOnce(null);
    await dogfoodExport('csv', 'C:\\x.csv', false);
    expect(tauri.invoke.mock.calls).toEqual([['dogfood_export', { format: 'csv', path: 'C:\\x.csv', confirmInsideRepo: false }]]);
    expect(dogfoodErrorCode({ code: 'dogfood_file_exists' })).toBe('dogfood_file_exists');
    expect(dogfoodErrorCode({ code: 'something_else' })).toBe('internal');
    expect(dogfoodErrorCode(new Error('x'))).toBe('internal');
  });

  it('is refused outside the desktop app', async () => {
    delete internals.__TAURI_INTERNALS__;
    await expect(dogfoodSummary()).rejects.toThrow('not running inside Tauri');
    await expect(dogfoodExport('csv', 'x', true)).rejects.toThrow('not running inside Tauri');
    expect(tauri.invoke).not.toHaveBeenCalled();
  });
});
