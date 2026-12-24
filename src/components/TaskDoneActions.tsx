import { useEffect, useRef, useState } from 'react';
import { changesSummary } from '../ipc/changes';
import { checksRun, type CheckState } from '../ipc/checks';
import { taskDone, type TaskView } from '../ipc/tasks';
import { taskSessions } from '../ipc/transcript';
import { ipcErrorCode } from '../ipc/trust';
import { useT } from '../i18n/context';
import type { MessageKey } from '../i18n/messages';
import { RUN_ERRORS, useChecksPolling } from './ChecksPanel';
import { isDirty } from './CommitDialog';
import { useTaskActionRunner } from './TaskActions';

/** Results that did not finish a run properly (P8-5 §1 "Re-run checks"). `outcome_unknown` shows the same BLOCKED badge as `errored`. */
const RERUN_STATES: readonly CheckState[] = ['errored', 'cancelled', 'outcome_unknown', 'failed'];
/** Frontend-only code: the implementation session is not idle (the backend's own refusal is `session_failed`). */
const AGENT_BUSY = 'agent_busy';

type Step = 'agent' | 'changes' | 'starting';
const STEP_TEXT: Record<Step, MessageKey> = {
  agent: 'tasks.done.progress.agent',
  changes: 'tasks.done.progress.changes',
  starting: 'tasks.done.progress.starting',
};

class AgentBusy extends Error {
  readonly code = AGENT_BUSY;
}

export interface TaskDoneActionsProps {
  task: TaskView;
  onChanged: () => void;
  /** The worktree is dirty: the shell opens `CommitDialog` for this task, or refuses (another modal, another task). */
  onNeedCommit: (taskId: string) => void;
  /** True while `taskId` is the task the user has selected now. */
  isSelected: (taskId: string) => boolean;
}

/**
 * Task header buttons of P8-5b PR 1: "Done — run checks" (`running`) and "Re-run checks" (`verifying`).
 * "Done" first requires the implementation session to be idle (`task_sessions`), then reads the Changes summary
 * at the click: dirty -> `onNeedCommit`; clean -> `task_done(task, null)`; a failed read sends nothing; a result
 * that arrives after the task was left sends nothing. "Re-run checks" is the existing `checks_run`.
 * Mount with `key={task.task_id}`; a request that started under another task never writes state afterwards.
 */
export function TaskDoneActions({ task, onChanged, onNeedCommit, isSelected }: TaskDoneActionsProps) {
  const tr = useT();
  const { busy, error, run, alertEl } = useTaskActionRunner(task.task_id, onChanged);
  const alive = useRef(true);
  const [progress, setProgress] = useState<{ taskId: string; step: Step } | null>(null);
  useEffect(() => {
    alive.current = true;
    return () => { alive.current = false; };
  }, []);
  const verifying = task.state === 'verifying';
  const polled = useChecksPolling(task.task_id, verifying);
  const done = task.state === 'running';
  const rerun = verifying && polled.loaded && !polled.checks.some(c => c.state === 'running') &&
    (polled.checks.length === 0 || polled.checks.some(c => RERUN_STATES.includes(c.state)));
  if (!done && !rerun && error === null) return null;
  const id = task.task_id;
  const describeDone = (err: unknown) => {
    const code = ipcErrorCode(err);
    return code === AGENT_BUSY || code === 'session_failed' ? tr('tasks.done.agentBusy') : undefined;
  };
  const describeRerun = (err: unknown) => {
    const code = ipcErrorCode(err);
    return code !== undefined && Object.hasOwn(RUN_ERRORS, code) ? tr(RUN_ERRORS[code]!) : undefined;
  };
  const step = progress?.taskId === id ? progress.step : null;
  const show = (next: Step) => { if (alive.current) setProgress({ taskId: id, step: next }); };
  const clickDone = async () => {
    show('agent');
    const sessions = await taskSessions(id);
    // The backend's `current_coding_session`: the latest session of a coding role (primary, repair); a live one wins.
    const roles = sessions.filter(s => s.role === 'primary' || s.role === 'repair');
    const coding = roles.filter(s => s.live).at(-1) ?? roles.at(-1);
    if (coding?.state !== 'idle') throw new AgentBusy();
    show('changes');
    const summary = await changesSummary(id);
    if (!alive.current || !isSelected(id)) return;
    if (isDirty(summary)) {
      onNeedCommit(id);
      return;
    }
    show('starting');
    await taskDone(id, null);
  };
  const runDone = async () => {
    try {
      await clickDone();
    } finally {
      if (alive.current) setProgress(p => p?.taskId === id ? null : p);
    }
  };
  return <div className="task-done-actions">
    <div className="composer-buttons">
      {done && <button type="button" className="primary-button" disabled={busy} aria-busy={step !== null} onClick={e => void run(runDone, e.currentTarget, describeDone)}>{tr('tasks.action.done')}</button>}
      {rerun && <button type="button" className="secondary-button" disabled={busy} onClick={e => void run(() => checksRun(id), e.currentTarget, describeRerun)}>{tr('tasks.action.rerunChecks')}</button>}
    </div>
    {step !== null && <p role="status">{tr(STEP_TEXT[step])}</p>}
    {error !== null && <p role="alert" tabIndex={-1} ref={alertEl}>{error}</p>}
  </div>;
}
