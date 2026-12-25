import { useEffect, useRef, useState } from 'react';
import { useT } from '../i18n/context';
import type { MessageKey } from '../i18n/messages';
import type { InterruptionReason } from '../ipc/contract';
import { taskCancel, taskResume, type DispatchRefusal, type TaskView } from '../ipc/tasks';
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

/** `auth_required` because of the adapter's entry (P3-12): the way out is in the settings, not a sign-in. */
export const REFUSAL_KEYS: Record<DispatchRefusal, MessageKey> = {
  adapter_not_allowed: 'tasks.interrupted.adapterNotAllowed',
  adapter_terms_unconfirmed: 'tasks.interrupted.adapterTermsUnconfirmed',
};

function refusalKey({ reason, detail }: NonNullable<TaskView['interruption']>): MessageKey | undefined {
  return reason === 'auth_required' && detail !== undefined && Object.hasOwn(REFUSAL_KEYS, detail)
    ? REFUSAL_KEYS[detail as DispatchRefusal]
    : undefined;
}

/**
 * The way out of every `interrupted` task (P8-3 step 11): "Resume task" and "Cancel task" at all
 * times, plus "Review workspace trust" for `workspace_trust_required`. Nothing resumes on its own.
 */
export function InterruptedTaskNotice({ task, onChanged }: { task: TaskView; onChanged: () => void }) {
  const tr = useT();
  const { busy, error, run, alertEl } = useTaskActionRunner(task.task_id, onChanged);
  const [dialogFor, setDialogFor] = useState<string | null>(null);
  const reviewButton = useRef<HTMLButtonElement>(null);
  const openedFor = useRef<string | null>(null);
  const interruption = task.state === 'interrupted' ? task.interruption : null;
  const interrupted = interruption !== null;
  const reason = interruption?.reason;
  const dialogOpen = interrupted && reason === 'workspace_trust_required' && dialogFor === task.task_id;
  useEffect(() => {
    setDialogFor(null);
  }, [task.task_id, task.state]);
  useEffect(() => {
    if (dialogOpen) {
      openedFor.current = task.task_id;
    } else if (openedFor.current !== null) {
      if (openedFor.current === task.task_id) reviewButton.current?.focus();
      openedFor.current = null;
    }
  }, [dialogOpen, task.task_id]);
  if (interruption === null) return null;
  const refused = refusalKey(interruption);
  const resume = async (returnFocus?: HTMLElement) => {
    setDialogFor(null);
    await run(() => taskResume(task.task_id), returnFocus ?? reviewButton.current);
  };
  return <section className="interrupted-notice" role="region" aria-label={tr('tasks.interrupted.title')}>
    <p>{tr(refused ?? REASON_KEYS[interruption.reason])}</p>
    {refused === undefined && interruption.detail && <p className="interrupted-detail">{tr('tasks.interrupted.detail', { detail: interruption.detail })}</p>}
    <div className="composer-buttons">
      {reason === 'workspace_trust_required' &&
        <button type="button" className="secondary-button" ref={reviewButton} disabled={busy} onClick={() => setDialogFor(task.task_id)}>{tr('tasks.action.reviewTrust')}</button>}
      <button type="button" className="primary-button" disabled={busy} onClick={e => void resume(e.currentTarget)}>{tr('tasks.action.resume')}</button>
      <button type="button" className="secondary-button" disabled={busy} onClick={e => void run(() => taskCancel(task.task_id), e.currentTarget)}>{tr('tasks.action.cancel')}</button>
    </div>
    {error !== null && <p role="alert" tabIndex={-1} ref={alertEl}>{error}</p>}
    {dialogOpen &&
      <WorkspaceTrustDialog
        projectId={task.project_id}
        taskId={task.task_id}
        onResume={busy ? undefined : () => void resume()}
        onClose={() => setDialogFor(null)}
      />}
  </section>;
}
