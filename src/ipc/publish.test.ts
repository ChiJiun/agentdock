import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const tauri = vi.hoisted(() => ({ invoke: vi.fn() }));
vi.mock('@tauri-apps/api/core', () => ({ invoke: tauri.invoke }));

import fixture from '../../src-tauri/tests/fixtures/ipc/publish_view.json';
import {
  PR_STATES, PUBLISH_ERROR_CODES, isPrPreview, isPublishedPr, isPushView, operationReconcile, publishFailureOf,
  taskCreatePr, taskPrPreview, taskPush,
} from './publish';
import { catalogs } from '../i18n/messages';

const internals = window as unknown as Record<string, unknown>;
const { views, errors } = fixture;

describe('publish IPC (P7-2b-3)', () => {
  beforeEach(() => {
    internals.__TAURI_INTERNALS__ = {};
    tauri.invoke.mockReset();
  });
  afterEach(() => {
    delete internals.__TAURI_INTERNALS__;
  });

  it('literal_values_equal_fixture', () => {
    expect([...PUBLISH_ERROR_CODES]).toEqual(fixture.error_codes);
    expect([...PR_STATES]).toEqual(fixture.pr_states);
  });

  it('every_error_code_has_text_and_a_fix_in_both_languages', () => {
    const [en, zh] = [catalogs['en-US'], catalogs['zh-TW']] as Readonly<Record<string, string>>[];
    for (const code of PUBLISH_ERROR_CODES) {
      for (const key of [`publish.error.${code}`, `publish.fix.${code}`]) {
        expect(en[key], key).toMatch(/\S/);
        expect(zh[key], key).toMatch(/[\u4e00-\u9fff]/);
        expect(zh[key], key).not.toBe(en[key]);
      }
    }
    const known = PUBLISH_ERROR_CODES.flatMap(code => [`publish.error.${code}`, `publish.fix.${code}`]);
    const listed = Object.keys(en).filter(key => key.startsWith('publish.'));
    expect(listed.sort()).toEqual([...known, 'publish.error.unknown'].sort());
  });

  it('the_fix_names_the_setting_or_command_in_both_languages', () => {
    const hints: [string, string][] = [
      ['push_url_differs', 'remote.origin.pushurl'], ['push_url_differs', 'url.*.pushInsteadOf'],
      ['mirror_remote', 'remote.origin.mirror'], ['repo_moved', 'git remote set-url origin'],
      ['gh_not_found', 'https://cli.github.com'], ['gh_failed', 'gh auth status'],
      ['sensitive_files_in_range', 'git rebase -i'], ['origin_changed', 'git remote -v'],
      ['earlier_pr_unreadable', 'gh auth status'],
    ];
    for (const locale of ['en-US', 'zh-TW'] as const) {
      const table = catalogs[locale] as Readonly<Record<string, string>>;
      for (const [code, hint] of hints) expect(table[`publish.fix.${code}`], `${locale} ${code}`).toContain(hint);
    }
  });

  it('the_fix_of_a_refused_push_or_creation_names_its_cause', () => {
    const causes: [string, RegExp, RegExp][] = [
      ['push_rejected', /branch.*protection/i, /分支.*保護/], ['gh_failed', /base branch/i, /目標分支/],
      ['unsupported_remote', /user name or password/i, /帳號或密碼/],
      ['result_not_recorded', /restart AgentDock/i, /重新啟動 AgentDock/],
      ['outcome_unknown', /network.*sign-in.*git ls-remote origin/i, /網路.*登入.*git ls-remote origin/],
      ['pr_base_locked', /original base branch.*on GitHub after.*no longer exists.*open the pull request on GitHub/i, /原本的目標分支.*建立後到 GitHub.*刪除.*到 GitHub 開 PR/],
      ['bad_pr_text', /65,536 characters/, /內文.*65,536 個字元/],
      ['denied_by_policy', /policy\.json.*deny.*git_push.*pr_write/, /policy\.json.*git_push.*pr_write.*deny/],
      ['untrusted_repo_config', /\.git\/config/, /\.git\/config/],
      ['unsafe_repo_layout', /rebase.*network path.*--reference/, /rebase.*網路路徑.*--reference/],
      ['submodule_limit', /32 submodules.*git worktree prune/, /32 個 submodule.*git worktree prune/],
    ];
    for (const [code, en, zh] of causes) {
      expect((catalogs['en-US'] as Readonly<Record<string, string>>)[`publish.fix.${code}`]).toMatch(en);
      expect((catalogs['zh-TW'] as Readonly<Record<string, string>>)[`publish.fix.${code}`]).toMatch(zh);
    }
  });

  it('guards_accept_the_fixture_and_nothing_near_it', () => {
    expect(isPrPreview(views.preview)).toBe(true);
    expect(isPublishedPr(views.pull_request)).toBe(true);
    expect(isPublishedPr(views.pull_request_unread)).toBe(true);
    expect(isPushView(views.push)).toBe(true);
    for (const key of Object.keys(views.preview)) {
      expect(isPrPreview({ ...views.preview, [key]: undefined }), key).toBe(false);
    }
    expect(isPrPreview({ ...views.preview, digest: 'abc' })).toBe(false);
    expect(isPushView({ ...views.push, remote_sha: 'HEAD' })).toBe(false);
    for (const bad of [
      { state: null }, { state: 'reopened' }, { number: 13 }, { number: '12' }, { reused_existing: undefined },
      { url: 'http://github.com/o/r/pull/12' }, { url: 'https://github.com.evil.example/o/r/pull/12' },
      { url: 'https://user@github.com/o/r/pull/12' }, { url: 'https://github.com/o/r/pull/12#x' },
      { url: 'javascript:alert(1)//github.com/o/r/pull/12' },
    ]) {
      expect(isPublishedPr({ ...views.pull_request, ...bad }), JSON.stringify(bad)).toBe(false);
    }
  });

  it('failures_are_read_from_fields_not_from_the_message', () => {
    expect(publishFailureOf(errors.plain)).toEqual({ code: 'untested_commit' });
    expect(publishFailureOf(errors.wrong_state)).toEqual({ code: 'wrong_task_state', taskState: 'running' });
    expect(publishFailureOf(errors.sensitive_range)).toEqual({
      code: 'sensitive_files_in_range', files: errors.sensitive_range.data.files,
    });
    expect(publishFailureOf(errors.committed)).toEqual({
      code: 'committed_without_checkpoint', branch: 'agentdock/task-1', sha: 'd'.repeat(40),
    });
    expect(publishFailureOf(errors.base_locked)).toEqual({ code: 'pr_base_locked', base: 'main' });
    const capped = { ...errors.sensitive_range, data: { ...errors.sensitive_range.data, files_omitted: 4 } };
    expect(publishFailureOf(capped)?.filesOmitted).toBe(4);
    const odd = { code: 'wrong_task_state', data: { task_state: 'x', files: [{ path: 1 }], sha: 'HEAD', branch: 2, base: 3 } };
    expect(publishFailureOf(odd)).toEqual({ code: 'wrong_task_state' });
    for (const other of [undefined, null, 'x', new Error('x'), { code: 'nope' }, [errors.plain]]) {
      expect(publishFailureOf(other)).toBeUndefined();
    }
  });

  it('wrappers_call_the_commands_with_fixed_argument_names', async () => {
    const text = { title: 't', body: 'b', base: 'main', draft: false };
    tauri.invoke.mockResolvedValueOnce(views.push);
    expect(await taskPush('task_1')).toEqual(views.push);
    expect(tauri.invoke).toHaveBeenLastCalledWith('task_push', { taskId: 'task_1' });
    tauri.invoke.mockResolvedValueOnce(views.preview);
    const shown = await taskPrPreview('task_1', text);
    expect(tauri.invoke).toHaveBeenLastCalledWith('task_pr_preview', { taskId: 'task_1', ...text });
    tauri.invoke.mockResolvedValueOnce(views.pull_request);
    expect(await taskCreatePr('task_1', text, shown)).toEqual(views.pull_request);
    expect(tauri.invoke).toHaveBeenLastCalledWith('task_create_pr', {
      taskId: 'task_1', ...text, shownDigest: views.preview.digest,
    });
    tauri.invoke.mockResolvedValueOnce(views.reconcile);
    expect(await operationReconcile('task_1', 'op_1')).toEqual(views.reconcile);
    expect(tauri.invoke).toHaveBeenLastCalledWith('operation_reconcile', { taskId: 'task_1', operationId: 'op_1' });
  });

  it('bad_shapes_and_a_missing_backend_throw', async () => {
    for (const bad of [{ ...views.reconcile, finding: 'maybe' }, { finding: 'undeterminable' }]) {
      tauri.invoke.mockResolvedValueOnce(bad);
      await expect(operationReconcile('t', 'o')).rejects.toThrow('unexpected shape');
    }
    tauri.invoke.mockRejectedValueOnce(errors.plain);
    await expect(taskPush('t')).rejects.toEqual(errors.plain);
    delete internals.__TAURI_INTERNALS__;
    await expect(taskPush('t')).rejects.toThrow('not running inside Tauri');
  });
});
