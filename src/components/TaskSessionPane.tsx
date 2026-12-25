import { useState, type ReactNode } from 'react';
import type { EnvReport } from '../ipc/environment';
import type { TaskView } from '../ipc/tasks';
import type { TaskSessionView } from '../ipc/transcript';
import { ApprovalDock } from './ApprovalDock';
import { TaskComposer } from './Composer';
import { EnvironmentWarning } from './EnvironmentWarning';
import { TaskSessionTabs } from './TaskSessionTabs';

/**
 * Session tabs, the conversation, the approval dock and the composer of one task, top to bottom.
 * `transcript` is the slot for the conversation of the selected session. A session that is not
 * `live` is read-only: its composer stays mounted (so a draft and the error of a send in flight
 * survive a tab change) but hidden. `open` and `onEmpty`: see `TaskSessionTabs`. Mount with
 * `key={task.task_id}`.
 */
export function TaskSessionPane({ task, report, onChanged, transcript, open, onEmpty }: {
  task: TaskView;
  report: EnvReport | null;
  onChanged: () => void;
  transcript?: (session: TaskSessionView | null) => ReactNode;
  open?: { sessionId: string } | null;
  onEmpty?: (empty: boolean) => void;
}) {
  const [session, setSession] = useState<TaskSessionView | null>(null);
  const [live, setLive] = useState<TaskSessionView | null>(null);
  const [refresh, setRefresh] = useState(0);
  const changed = () => { setRefresh(n => n + 1); onChanged(); };
  return <>
    <TaskSessionTabs taskId={task.task_id} refresh={refresh} onSelect={setSession} onLive={setLive} open={open} onEmpty={onEmpty}/>
    {/* Its own key scope: the slot's key is the session id, as the composer's is for the live session. */}
    <>{transcript?.(session)}</>
    <ApprovalDock taskId={task.task_id} taskName={task.title}/>
    {live !== null && <TaskComposer key={live.session_id} task={task} session={live} onChanged={changed} hidden={session?.live !== true}/>}
    <EnvironmentWarning report={report} adapterId={session?.adapter_id}/>
  </>;
}
