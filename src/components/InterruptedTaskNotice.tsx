import { useEffect, useRef, useState } from 'react';
import { useT } from '../i18n/context';
import type { MessageKey } from '../i18n/messages';
import type { InterruptionReason } from '../ipc/contract';
import { taskCancel, taskResume, type TaskView } from '../ipc/tasks';
import { WorkspaceTrustDialog } from './WorkspaceTrustDialog';
import { useTaskActionRunner } from './TaskActions';

/** A new `InterruptionReason` without a text fails `npm run typecheck` here. */
export const REASON_KEYS: Record<InterruptionReason, MessageKey> = {
  quota_exhausted: 'tasks.interrupted.quota_exhausted',
  rate_limited: 'tasks.interrupted.rate_limited',
  adapter_disconnected: 'tasks.interrupted.adapter_disconnected',
  process_crashed: 'tasks.interrupted.process_crashed',
  host_crashed: 'tasks.interrupted.host_crashed',
  auth_required: 'tasks.interrupted.auth_required',
  user_paused: 'tasks.interrupted.user_paused',
  remote_unreachable: 'tasks.interrupted.remote_unreachable',
  integration_unavailable: 'tasks.interrupted.integration_unavailable',
  session_unavailable: 'tasks.interrupted.session_unavailable',
  denial_limit_reached: 'tasks.interrupted.denial_limit_reached',
  workspace_trust_required: 'attention.safetyStop.workspaceTrustRequired',
};

/**
 * The way out of every `interrupted` task (P8-3 step 11): "Resume task" and "Cancel task" at all
 * times, plus "Review workspace trust" for `workspace_trust_required`. Nothing resumes on its own.
 */
export function InterruptedTaskNotice({ task, onChanged }: { task: TaskView; onChanged: () => void }) {
  const tr = useT();
  const { busy, error, run } = useTaskActionRunner(task.task_id, onChanged);
  const [dialogOpen, setDialogOpen] = useState(false);
  const reviewButton = useRef<HTMLButtonElement>(null);
  const wasOpen = useRef(false);
  useEffect(() => {
    setDialogOpen(false);
  }, [task.task_id]);
  useEffect(() => {
    if (wasOpen.current && !dialogOpen) reviewButton.current?.focus();
    wasOpen.current = dialogOpen;
  }, [dialogOpen]);
  if (task.state !== 'interrupted' || task.interruption === null) return null;
  const reason = task.interruption.reason;
  const resume = async (returnFocus?: HTMLElement) => {
    setDialogOpen(false);
    await run(() => taskResume(task.task_id), returnFocus ?? reviewButton.current);
  };
  return <section className="interrupted-notice" role="region" aria-label={tr('tasks.interrupted.title')}>
    <p>{tr(REASON_KEYS[reason])}</p>
    <div className="composer-buttons">
      {reason === 'workspace_trust_required' &&
        <button type="button" ref={reviewButton} disabled={busy} onClick={() => setDialogOpen(true)}>{tr('tasks.action.reviewTrust')}</button>}
      <button type="button" className="primary-button" disabled={busy} onClick={e => void resume(e.currentTarget)}>{tr('tasks.action.resume')}</button>
      <button type="button" disabled={busy} onClick={e => void run(() => taskCancel(task.task_id), e.currentTarget)}>{tr('tasks.action.cancel')}</button>
    </div>
    {error !== null && <p role="alert">{error}</p>}
    {dialogOpen && reason === 'workspace_trust_required' &&
      <WorkspaceTrustDialog
        projectId={task.project_id}
        taskId={task.task_id}
        onResume={() => void resume()}
        onClose={() => setDialogOpen(false)}
      />}
  </section>;
}
