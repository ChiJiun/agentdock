import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const tauri = vi.hoisted(() => ({ invoke: vi.fn() }));
vi.mock('@tauri-apps/api/core', () => ({ invoke: tauri.invoke }));

import fixture from '../../src-tauri/tests/fixtures/ipc/task_view.json';
import acceptance from '../../src-tauri/tests/fixtures/ipc/acceptance_view.json';
import {
  DISPATCH_REFUSALS, TASK_ERROR_CODES, TASK_FAILURE_CODES, isTaskView, taskCancel, taskCreate, taskDone, taskPause, taskPrompt, taskResume, taskRetry, taskStopTurn, tasksList,
} from './tasks';
import { catalogs } from '../i18n/messages';

const internals = window as unknown as Record<string, unknown>;

describe('tasks IPC (P8-3a a3-1)', () => {
  beforeEach(() => {
    internals.__TAURI_INTERNALS__ = {};
    tauri.invoke.mockReset();
  });
  afterEach(() => {
    delete internals.__TAURI_INTERNALS__;
  });

  it('error_codes_equal_fixture', () => {
    expect([...TASK_ERROR_CODES]).toEqual(fixture.error_codes);
  });

  it('every_error_code_has_en_and_zh_text', () => {
    for (const locale of ['en-US', 'zh-TW'] as const) {
      const table = catalogs[locale] as Readonly<Record<string, string>>;
      for (const code of [...TASK_ERROR_CODES, 'starting', 'startup_failed']) {
        expect(table[`tasks.error.${code}`], `${locale} ${code}`).toMatch(/\S/);
      }
    }
  });

  it('every_task_error_says_what_to_do_next', () => {
    const codes = [
      'worktree_not_ready', 'checks_config_invalid', 'session_failed', 'project_unavailable', 'git_unavailable', 'worktree_failed',
      'checks_failed', 'internal', 'transition_refused', 'startup_failed', 'publish_failed', 'commit_identity_missing',
      'committed_without_checkpoint', 'git_timeout', 'git_failed', 'bad_git_argument', 'untrusted_repo_config', 'unsafe_repo_layout',
      'submodule_limit',
    ] as const;
    for (const code of codes) {
      expect(catalogs['zh-TW'][`tasks.error.${code}`], code).toMatch(/請|再按|再試/);
      expect(catalogs['en-US'][`tasks.error.${code}`], code).toMatch(/Check|Look|Open|Wait|Restart|restart|Install|Fix|Remove|Finish|Clean|press|run /);
    }
  });

  it('texts_that_quote_the_backend_have_its_placeholder', () => {
    for (const locale of ['en-US', 'zh-TW'] as const) {
      const table = catalogs[locale] as Readonly<Record<string, string>>;
      for (const code of ['git_failed', 'untrusted_repo_config', 'sensitive_files']) {
        expect(table[`tasks.error.${code}`], `${locale} ${code}`).toContain('{message}');
      }
      expect(table['changes.error.untrusted_repo_config']).toBe(table['tasks.error.untrusted_repo_config']);
    }
  });

  it('fixture_view_matches_type_guard', () => {
    expect(isTaskView(fixture.view)).toBe(true);
    expect(isTaskView({ ...fixture.view, acceptance: acceptance.checklist })).toBe(true);
  });

  it('failure_codes_equal_fixture', () => {
    expect([...TASK_FAILURE_CODES]).toEqual(fixture.failure_codes);
  });

  it('fixture_failed_view_matches_type_guard', () => {
    const v = fixture.failed_view;
    expect(isTaskView(v)).toBe(true);
    expect(isTaskView({ ...v, failure: { code: 'launch_failed' } })).toBe(true);
    expect(isTaskView({ ...v, failure: undefined })).toBe(true);
    for (const failure of [null, 'launch_failed', {}, { code: 1 }, { code: 'launch_failed', detail: null }]) {
      expect(isTaskView({ ...v, failure }), JSON.stringify(failure)).toBe(false);
    }
    expect(isTaskView({ ...v, state: 'queued' })).toBe(false);
  });

  it('fixture_view_with_detail_matches_type_guard', () => {
    const v = fixture.view_with_detail;
    expect(isTaskView(v)).toBe(true);
    expect(isTaskView({ ...v, interruption: { ...v.interruption, detail: 42 } })).toBe(false);
    expect(isTaskView({ ...v, interruption: { ...v.interruption, detail: null } })).toBe(false);
  });

  it('a refused adapter reaches the UI as the detail of auth_required', () => {
    const v = fixture.view_refused;
    expect([...DISPATCH_REFUSALS]).toEqual(fixture.dispatch_refusals);
    expect(isTaskView(v)).toBe(true);
    for (const detail of [42, null]) {
      expect(isTaskView({ ...v, interruption: { ...v.interruption, detail } })).toBe(false);
    }
  });

  it('type_guard_refuses_bad_rows', () => {
    const v = fixture.view;
    expect(isTaskView({ ...v, state: 'paused' })).toBe(false);
    expect(isTaskView({ ...v, interruption: null })).toBe(false);
    expect(isTaskView({ ...v, state: 'running' })).toBe(false);
    expect(isTaskView({ ...v, interruption: { reason: 'workspace_trust_required', phase: 'preparing' } })).toBe(false);
    expect(isTaskView({ ...v, attention_reason: 'urgent' })).toBe(false);
    expect(isTaskView({ ...v, acceptance: { version: 1 } })).toBe(false);
    expect(isTaskView({ ...v, title: undefined })).toBe(false);
  });

  it('tasks_list_drops_invalid_rows', async () => {
    const warn = vi.spyOn(console, 'warn').mockImplementation(() => {});
    tauri.invoke.mockResolvedValueOnce([fixture.view, { ...fixture.view, state: 'paused' }]);
    expect(await tasksList()).toEqual([fixture.view]);
    expect(tauri.invoke).toHaveBeenCalledWith('tasks_list');
    expect(warn).toHaveBeenCalledTimes(1);
    warn.mockRestore();
  });

  it('commands_send_camel_case_arguments', async () => {
    tauri.invoke.mockResolvedValue(undefined);
    tauri.invoke.mockResolvedValueOnce('tsk_1');
    expect(await taskCreate('prj_1', 'claude', 'Fix it')).toBe('tsk_1');
    await taskPrompt('tsk_1', 'more');
    await taskDone('tsk_1', 'Fix parser');
    await taskPause('tsk_1');
    await taskStopTurn('tsk_1');
    await taskCancel('tsk_1');
    await taskResume('tsk_1');
    await taskRetry('tsk_1');
    expect(tauri.invoke.mock.calls).toEqual([
      ['task_create', { projectId: 'prj_1', adapterId: 'claude', objective: 'Fix it' }],
      ['task_prompt', { taskId: 'tsk_1', text: 'more' }],
      ['task_done', { taskId: 'tsk_1', commitMessage: 'Fix parser' }],
      ['task_pause', { taskId: 'tsk_1' }],
      ['task_stop_turn', { taskId: 'tsk_1' }],
      ['task_cancel', { taskId: 'tsk_1' }],
      ['task_resume', { taskId: 'tsk_1' }],
      ['task_retry', { taskId: 'tsk_1' }],
    ]);
  });

  it('create_refuses_a_non_string_id', async () => {
    tauri.invoke.mockResolvedValueOnce({ id: 'tsk_1' });
    await expect(taskCreate('prj_1', 'claude', 'x')).rejects.toThrow('unexpected shape');
  });

  it('outside_tauri_nothing_is_invoked', async () => {
    delete internals.__TAURI_INTERNALS__;
    await expect(tasksList()).rejects.toThrow('not running inside Tauri');
    expect(tauri.invoke).not.toHaveBeenCalled();
  });
});
