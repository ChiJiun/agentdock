import { describe, expect, test } from 'vitest';
import fixture from '../../src-tauri/tests/fixtures/ipc/project_view.json';
import { PROJECT_ERROR_CODES, isProjectView, projectRegister, projectRemove, projectsList } from './projects';

describe('project registry IPC contract', () => {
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
