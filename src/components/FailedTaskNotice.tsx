import { useT } from '../i18n/context';
import type { MessageKey } from '../i18n/messages';
import { TASK_FAILURE_CODES, type TaskFailureCode, type TaskView } from '../ipc/tasks';
import { OpenSettingsButton, type NoticeSettings, type OpenSettings } from './OpenSettingsButton';

type FailureKeys = { reason: MessageKey; next: MessageKey; settings?: NoticeSettings };
/** A new `TaskFailureCode` without texts fails `npm run typecheck` here. */
const FAILURE_KEYS: Record<TaskFailureCode, FailureKeys> = {
  project_unavailable: { reason: 'tasks.failed.project_unavailable', next: 'tasks.failed.next.project', settings: 'projects' },
  git_unavailable: { reason: 'tasks.failed.git_unavailable', next: 'tasks.failed.next.git' },
  repository_unavailable: { reason: 'tasks.failed.repository_unavailable', next: 'tasks.failed.next.repository', settings: 'projects' },
  worktree: { reason: 'tasks.failed.worktree', next: 'tasks.failed.next.general' },
  worktree_symlink_not_permitted: { reason: 'tasks.failed.worktree_symlink_not_permitted', next: 'tasks.failed.next.symlink' },
  adapter_unavailable: { reason: 'tasks.failed.adapter_unavailable', next: 'tasks.failed.next.adapter', settings: 'agents' },
  launch_failed: { reason: 'tasks.failed.launch_failed', next: 'tasks.failed.next.launch', settings: 'agents' },
  auth_required: { reason: 'tasks.failed.auth_required', next: 'tasks.failed.next.signIn', settings: 'agents' },
  preparation_failed: { reason: 'tasks.failed.preparation_failed', next: 'tasks.failed.next.general' },
  resume_refused: { reason: 'tasks.failed.resume_refused', next: 'tasks.failed.next.general' },
  repair_limit: { reason: 'tasks.failed.repair_limit', next: 'tasks.failed.next.repairLimit' },
  abandoned_by_user: { reason: 'tasks.failed.abandoned_by_user', next: 'tasks.failed.next.abandoned' },
  operation_failed: { reason: 'tasks.failed.operation_failed', next: 'tasks.failed.next.abandoned' },
};
const UNKNOWN_KEYS: FailureKeys = { reason: 'tasks.failed.unknown', next: 'tasks.failed.next.general' };

/**
 * Why a `failed` task stopped, the redacted detail (plain text, it may quote the agent) and what to
 * do next, with a button when that is in the settings. "Retry task" itself is in `TaskActions`.
 */
export function FailedTaskNotice({ task, onOpenSettings }: { task: TaskView; onOpenSettings?: OpenSettings }) {
  const tr = useT();
  const failure = task.failure;
  if (task.state !== 'failed' || failure === undefined) return null;
  const code = TASK_FAILURE_CODES.find(c => c === failure.code);
  const keys = code === undefined ? UNKNOWN_KEYS : FAILURE_KEYS[code];
  return <section className="failed-notice" role="region" aria-label={tr('tasks.failed.title')}>
    <p>{tr(keys.reason)}</p>
    {failure.detail && <p className="task-failure-detail">{tr('tasks.failed.detail', { detail: failure.detail })}</p>}
    <p>{tr(keys.next)}</p>
    {keys.settings !== undefined && onOpenSettings !== undefined &&
      <div className="composer-buttons"><OpenSettingsButton section={keys.settings} onOpen={onOpenSettings}/></div>}
  </section>;
}
