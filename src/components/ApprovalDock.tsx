import { ApprovalsView } from './ApprovalCard';

export const APPROVE_DELAY_MS = 500;

/**
 * The only mount point of `ApprovalsView` on the desktop main pane: directly above the composer. While a card is
 * pending or an error is shown, `styles.css` keeps it at the bottom of the visible pane; it takes no focus and scrolls
 * nothing by itself.
 */
export function ApprovalDock({ taskId, taskName }: { taskId: string; taskName: string }) {
  return <div className="approval-dock"><ApprovalsView taskId={taskId} taskName={taskName} approveDelayMs={APPROVE_DELAY_MS}/></div>;
}
