import { afterEach, describe, expect, test, vi } from 'vitest';

const tauri = vi.hoisted(() => ({ invoke: vi.fn() }));
vi.mock('@tauri-apps/api/core', () => ({ invoke: tauri.invoke }));
import fixture from '../../src-tauri/tests/fixtures/ipc/project_view.json';
import { PROJECT_ERROR_CODES, isProjectView, projectRegister, projectRemove, projectsList } from './projects';

const internals = window as unknown as Record<string, unknown>;
afterEach(() => { delete internals.__TAURI_INTERNALS__; });

describe('project registry IPC contract', () => {
  test('a registration sends the tier arguments only for a choice, with the names Rust takes', async () => {
    internals.__TAURI_INTERNALS__ = {};
    tauri.invoke.mockResolvedValue(fixture.view);
    await projectRegister('p');
    expect(tauri.invoke).toHaveBeenLastCalledWith('project_register', { path: 'p', name: null });
    await projectRegister('p', 'n', { tier: 1, shownDigest: 'd', confirmLower: true });
    expect(tauri.invoke).toHaveBeenLastCalledWith('project_register', { path: 'p', name: 'n', policyTier: 1, shownDigest: 'd', confirmLower: true });
  });
  test('the Rust fixture view satisfies the TS shape, with and without optional fields', () => {
    expect(isProjectView(fixture.view)).toBe(true);
    const { remote_origin: _r, default_branch: _b, ...bare } = fixture.view;
    expect(isProjectView(bare)).toBe(true);
  });
  test('rejects wrong shapes', () => {
    expect(isProjectView({ ...fixture.view, policy_tier: '2' })).toBe(false);
    expect(isProjectView({ ...fixture.view, remote_origin: null })).toBe(false);
    expect(isProjectView(null)).toBe(false);
  });
  test('error codes equal the fixture', () => {
    expect([...PROJECT_ERROR_CODES]).toEqual(fixture.error_codes);
  });
  test('outside Tauri the wrappers fail explicitly', async () => {
    await expect(projectsList()).rejects.toThrow(/not running inside Tauri/);
    await expect(projectRegister('C:\\src\\my-repo')).rejects.toThrow(/not running inside Tauri/);
    await expect(projectRemove('prj_1')).rejects.toThrow(/not running inside Tauri/);
  });
});
