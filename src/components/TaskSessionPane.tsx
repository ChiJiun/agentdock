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
 * `live` is read-only: no composer and no Stop. Mount with `key={task.task_id}`.
 */
export function TaskSessionPane({ task, report, onChanged, transcript }: {
  task: TaskView;
  report: EnvReport | null;
  onChanged: () => void;
  transcript?: (session: TaskSessionView | null) => ReactNode;
}) {
  const [session, setSession] = useState<TaskSessionView | null>(null);
  return <>
    <TaskSessionTabs taskId={task.task_id} onSelect={setSession}/>
    {transcript?.(session)}
    <ApprovalDock taskId={task.task_id} taskName={task.title}/>
    {session?.live === true && <TaskComposer task={task} session={session} onChanged={onChanged}/>}
    <EnvironmentWarning report={report} adapterId={session?.adapter_id}/>
  </>;
}
