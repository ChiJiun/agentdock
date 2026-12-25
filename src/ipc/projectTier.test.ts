import { afterEach, beforeEach, describe, expect, test, vi } from 'vitest';

const tauri = vi.hoisted(() => ({ invoke: vi.fn() }));
vi.mock('@tauri-apps/api/core', () => ({ invoke: tauri.invoke }));
import fixture from '../../src-tauri/tests/fixtures/ipc/project_tier_view.json';
import { TIER_ERROR_CODES, isTierAssessmentView, projectTierAssess, projectTierPreview, projectTierSet } from './projectTier';

const internals = window as unknown as Record<string, unknown>;

beforeEach(() => {
  internals.__TAURI_INTERNALS__ = {};
  tauri.invoke.mockReset();
});
afterEach(() => { delete internals.__TAURI_INTERNALS__; });

describe('project tier IPC contract', () => {
  test('the Rust fixture view satisfies the TS shape, with and without optional fields', () => {
    expect(isTierAssessmentView(fixture.view)).toBe(true);
    const { declaration_reason: _r, ...bare } = fixture.view;
    expect(isTierAssessmentView({ ...bare, declaration: { status: 'absent' }, evidence: [] })).toBe(true);
  });

  test('rejects wrong shapes', () => {
    for (const wrong of [
      { current: 5 }, { suggested: '3' }, { detector: undefined }, { conflict: undefined }, { digest: undefined },
      { declaration: { status: 'new_status' } }, { declaration_reason: null },
      { evidence: [{ ...fixture.view.evidence[0], signal: 'new_signal' }] },
    ]) {
      expect(isTierAssessmentView({ ...fixture.view, ...wrong }), JSON.stringify(wrong)).toBe(false);
    }
    expect(isTierAssessmentView(null)).toBe(false);
  });

  test('error codes equal the fixture', () => {
    expect([...TIER_ERROR_CODES]).toEqual(fixture.error_codes);
  });

  test('sends the argument names the Rust commands take', async () => {
    tauri.invoke.mockResolvedValue(fixture.view);
    await projectTierPreview(' C:\\src\\my repo ');
    expect(tauri.invoke).toHaveBeenLastCalledWith('project_tier_preview', { path: ' C:\\src\\my repo ' });
    await projectTierAssess('prj_1');
    expect(tauri.invoke).toHaveBeenLastCalledWith('project_tier_assess', { projectId: 'prj_1' });
    tauri.invoke.mockResolvedValue(3);
    await projectTierSet('prj_1', { tier: 3, shownDigest: 'd', confirmLower: false });
    expect(tauri.invoke).toHaveBeenLastCalledWith('project_tier_set', { projectId: 'prj_1', tier: 3, shownDigest: 'd', confirmLower: false });
  });

  test('outside Tauri the wrappers fail explicitly', async () => {
    delete internals.__TAURI_INTERNALS__;
    await expect(projectTierPreview('x')).rejects.toThrow(/not running inside Tauri/);
    await expect(projectTierAssess('prj_1')).rejects.toThrow(/not running inside Tauri/);
    await expect(projectTierSet('prj_1', { tier: 3, shownDigest: 'd', confirmLower: false })).rejects.toThrow(/not running inside Tauri/);
  });
});
