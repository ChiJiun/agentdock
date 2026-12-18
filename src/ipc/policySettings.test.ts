import { describe, expect, it } from 'vitest';
import fixture from '../../src-tauri/tests/fixtures/ipc/policy_settings_view.json';
import { POLICY_CLASSES } from './contract';
import {
  POLICY_CLASS_STATES, POLICY_FILE_ERROR_KINDS, POLICY_FILE_STATES, POLICY_SETTINGS_ERROR_CODES,
  type PolicySettingsView,
} from './policySettings';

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
});
