import { afterEach, describe, expect, it, vi } from 'vitest';
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import fixture from '../../src-tauri/tests/fixtures/ipc/task_view.json';
import { FailedTaskNotice } from './FailedTaskNotice';
import { LanguageProvider } from '../i18n/context';
import type { Locale } from '../i18n/language';
import { catalogs, type MessageKey } from '../i18n/messages';
import { TASK_STATES } from '../ipc/contract';
import { TASK_FAILURE_CODES, type TaskFailureCode, type TaskView } from '../ipc/tasks';

(globalThis as typeof globalThis & { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

let root: Root | undefined;
let container: HTMLDivElement | undefined;
const failedView = fixture.failed_view as TaskView;

function failed(code: string, detail?: string): TaskView {
  return { ...failedView, failure: detail === undefined ? { code } : { code, detail } };
}

function code(value: TaskFailureCode): TaskFailureCode {
  expect(fixture.failure_codes).toContain(value);
  return value;
}

function render(task: TaskView, locale: Locale = 'en-US', onOpenSettings?: (section: string) => void) {
  act(() => root?.unmount());
  container?.remove();
  container = document.createElement('div');
  document.body.appendChild(container);
  root = createRoot(container);
  act(() => {
    root?.render(<LanguageProvider locale={locale}><FailedTaskNotice task={task} onOpenSettings={onOpenSettings}/></LanguageProvider>);
  });
  return container;
}

const lines = (page: HTMLElement) => [...page.querySelectorAll('p')].map(p => p.textContent);

afterEach(() => {
  act(() => root?.unmount());
  root = undefined;
  container?.remove();
  container = undefined;
});

describe('FailedTaskNotice', () => {
  it('auth_required_shows_reason_detail_and_how_to_sign_in', () => {
    const detail = 'agent returned error -32000: Authentication required: token [REDACTED:github_token]';
    const task = failed(code('auth_required'), detail);
    const zh = render(task, 'zh-TW');
    expect(zh.querySelector('[role="region"]')?.getAttribute('aria-label')).toBe('這個任務失敗了');
    expect(lines(zh)).toEqual([
      '無法啟動 agent：agent 需要你先登入。',
      `詳細資訊：${detail}`,
      '下一步：在終端機用這個 agent 自己的 CLI 登入，再按「重試任務」或重新建立任務。',
    ]);
    expect(lines(render(task))).toEqual([
      'The agent could not start: it needs you to sign in first.',
      `Details: ${detail}`,
      'Next step: sign in with this agent\'s own CLI in a terminal, then press "Retry task" or create the task again.',
    ]);
  });

  it('every_failure_code_has_its_own_reason_and_a_next_step', () => {
    for (const locale of ['en-US', 'zh-TW'] as const) {
      const unknown = lines(render(failed('another_code'), locale));
      const reasons = TASK_FAILURE_CODES.map(c => {
        const shown = lines(render(failed(c), locale));
        expect(shown, `${locale} ${c}`).toHaveLength(2);
        expect(shown[1], `${locale} ${c}`).toMatch(locale === 'zh-TW' ? /^下一步：.*「重試任務」/ : /^Next step: .*"Retry task"/);
        return shown[0];
      });
      expect(new Set([...reasons, unknown[0]]).size, locale).toBe(TASK_FAILURE_CODES.length + 1);
    }
  });

  it('each_failure_code_shows_its_own_reason_and_next_step', () => {
    const expected: Record<TaskFailureCode, [reason: MessageKey, next: MessageKey]> = {
      project_unavailable: ['tasks.failed.project_unavailable', 'tasks.failed.next.project'],
      git_unavailable: ['tasks.failed.git_unavailable', 'tasks.failed.next.git'],
      repository_unavailable: ['tasks.failed.repository_unavailable', 'tasks.failed.next.repository'],
      worktree: ['tasks.failed.worktree', 'tasks.failed.next.general'],
      worktree_symlink_not_permitted: ['tasks.failed.worktree_symlink_not_permitted', 'tasks.failed.next.symlink'],
      adapter_unavailable: ['tasks.failed.adapter_unavailable', 'tasks.failed.next.adapter'],
      launch_failed: ['tasks.failed.launch_failed', 'tasks.failed.next.launch'],
      auth_required: ['tasks.failed.auth_required', 'tasks.failed.next.signIn'],
      preparation_failed: ['tasks.failed.preparation_failed', 'tasks.failed.next.general'],
      resume_refused: ['tasks.failed.resume_refused', 'tasks.failed.next.general'],
      repair_limit: ['tasks.failed.repair_limit', 'tasks.failed.next.repairLimit'],
      abandoned_by_user: ['tasks.failed.abandoned_by_user', 'tasks.failed.next.abandoned'],
      operation_failed: ['tasks.failed.operation_failed', 'tasks.failed.next.abandoned'],
    };
    expect(Object.keys(expected)).toEqual(fixture.failure_codes);
    for (const locale of ['en-US', 'zh-TW'] as const) {
      for (const [c, keys] of Object.entries(expected)) {
        expect(lines(render(failed(c), locale)), `${locale} ${c}`).toEqual(keys.map(k => catalogs[locale][k]));
      }
    }
  });

  it('a_failure_fixed_in_the_settings_has_a_button_to_that_section', () => {
    const expected: Record<TaskFailureCode, 'agents' | 'projects' | null> = {
      project_unavailable: 'projects', git_unavailable: null, repository_unavailable: 'projects', worktree: null, worktree_symlink_not_permitted: null,
      adapter_unavailable: 'agents', launch_failed: 'agents', auth_required: 'agents', preparation_failed: null,
      resume_refused: null, repair_limit: null, abandoned_by_user: null, operation_failed: null,
    };
    expect(Object.keys(expected)).toEqual(fixture.failure_codes);
    const labels = { agents: 'Open Settings → Agents', projects: 'Open Settings → Projects' };
    for (const [c, section] of [...Object.entries(expected), ['another_code', null] as const]) {
      const onOpenSettings = vi.fn();
      const buttons = [...render(failed(c), 'en-US', onOpenSettings).querySelectorAll('button')];
      expect(buttons.map(b => b.textContent), c).toEqual(section === null ? [] : [labels[section]]);
      act(() => buttons[0]?.click());
      expect(onOpenSettings.mock.calls, c).toEqual(section === null ? [] : [[section]]);
      expect(render(failed(c)).querySelector('button'), c).toBeNull();
    }
  });

  it('a_registered_project_without_git_or_repository_is_not_called_unregistered', () => {
    const wrong = { 'en-US': /not registered|was removed/, 'zh-TW': /尚未登記|已被移除/ };
    for (const locale of ['en-US', 'zh-TW'] as const) {
      expect(lines(render(failed(code('project_unavailable')), locale))[0]).toMatch(wrong[locale]);
      for (const c of [code('git_unavailable'), code('repository_unavailable'), code('preparation_failed')]) {
        expect(render(failed(c), locale).textContent, `${locale} ${c}`).not.toMatch(wrong[locale]);
      }
    }
  });

  it('a_refused_symbolic_link_names_developer_mode_and_core_symlinks', () => {
    const task = failed(code('worktree_symlink_not_permitted'));
    expect(lines(render(task, 'zh-TW'))).toEqual([
      'Git 無法在新的 worktree 建立符號連結。',
      '下一步：Windows 請開啟開發人員模式，或把這個 repo 的 `core.symlinks` 設為 `false`；其他系統請檢查 worktree 資料夾的權限。再按「重試任務」。',
    ]);
    expect(lines(render(task))).toEqual([
      'Git could not create a symbolic link in the new worktree.',
      'Next step: on Windows, turn on Developer Mode or set `core.symlinks` to `false` for this repository; on other systems, check the permissions of the worktree folder. Then press "Retry task".',
    ]);
  });

  // T25 (checks) and T31 (review, #276) write the same code; `repeated_category_fails_task` has the detail.
  it('a_repair_limit_reached_in_review_is_not_blamed_on_the_checks', () => {
    const task = failed(code('repair_limit'), 'the reviewer reported the same finding categories twice in a row: style');
    expect(lines(render(task, 'zh-TW'))).toEqual([
      '自動修復沒有解決問題，AgentDock 已停止。',
      `詳細資訊：${task.failure?.detail}`,
      '下一步：到「檢查」或「審查結果」分頁查看仍未解決的問題。「重試任務」會在同一個 worktree 重新開始。',
    ]);
    expect(lines(render(task))).toEqual([
      'The automatic repairs did not solve the problem, so AgentDock stopped.',
      `Details: ${task.failure?.detail}`,
      'Next step: see what is still open on the Checks or Findings tab. "Retry task" starts again in the same worktree.',
    ]);
    for (const locale of ['en-US', 'zh-TW'] as const) {
      for (const tab of ['inspector.checks', 'inspector.findings'] as const) {
        expect(catalogs[locale]['tasks.failed.next.repairLimit']).toContain(catalogs[locale][tab]);
      }
    }
  });

  it('a_code_this_version_does_not_know_gets_the_general_text_and_the_detail', () => {
    expect(fixture.failure_codes).not.toContain(failedView.failure?.code);
    expect(lines(render(failedView))).toEqual([
      'The task failed.',
      'Details: 2 repair rounds',
      'Next step: fix the cause, then press "Retry task" or create the task again.',
    ]);
    expect(lines(render(failed('constructor')))[0]).toBe('The task failed.');
  });

  it('detail_is_plain_text_and_shown_verbatim', () => {
    const detail = '<img src=x onerror=alert(1)> {detail} $& $1\nsecond line';
    const page = render(failed(code('launch_failed'), detail));
    expect(page.querySelector('img')).toBeNull();
    expect(page.querySelector('.task-failure-detail')?.textContent).toBe(`Details: ${detail}`);
  });

  it('no_detail_line_without_detail', () => {
    for (const task of [failed(code('launch_failed')), failed(code('launch_failed'), '')]) {
      expect(render(task).querySelector('.task-failure-detail')).toBeNull();
    }
  });

  it('renders_nothing_unless_failed_with_a_failure', () => {
    for (const state of TASK_STATES.filter(s => s !== 'failed')) {
      expect(render({ ...failedView, state }).textContent, state).toBe('');
    }
    expect(render({ ...failedView, failure: undefined }).textContent).toBe('');
  });
});
