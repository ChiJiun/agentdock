import { ApprovalsView } from './ApprovalCard';

/** The only mount point of `ApprovalsView` on the desktop main pane: directly above the composer. */
export function ApprovalDock({ taskId, taskName }: { taskId: string; taskName: string }) {
  return <div className="approval-dock"><ApprovalsView taskId={taskId} taskName={taskName}/></div>;
}
