import { useEffect, useLayoutEffect, useRef, useState, type ReactNode } from 'react';
import { useT } from '../i18n/context';
import type { ProjectView } from '../ipc/projects';
import { projectTierAssess, type TierAssessmentView } from '../ipc/projectTier';
import { PolicyTierDialog } from './PolicyTierDialog';

/** Says that the repository looks stricter than the project's tier; nothing changes until the user confirms in the dialog. */
export function TierUpgradeNotice({ projectName, assessment, disabled = false, onReview }: { projectName: string; assessment: TierAssessmentView; disabled?: boolean; onReview: () => void }) {
  const tr = useT();
  return <div className="adapter-warning tier-upgrade" role="status" data-tier-upgrade>
    <span>{tr('tier.upgrade', { name: projectName, suggested: assessment.suggested, current: assessment.current })}</span>
    <button type="button" disabled={disabled} onClick={onReview}>{tr('tier.review')}</button>
  </div>;
}

export interface TierUpgrade {
  notice: ReactNode;
  /** Rendered apart from the notice: outside an element that handles keys for its own dialog. */
  dialog: ReactNode;
}

/**
 * Assesses `project` when it is shown and after its tier changed; a stricter suggestion gives the notice and its
 * dialog. A failed assessment shows nothing here: it is only a hint, and "Change tier" shows the error.
 */
export function useTierUpgrade({ project, disabled, onChanged, focusAfterSave, canReview, onReviewingChange }: {
  project: ProjectView | undefined;
  disabled?: boolean;
  /** A tier was recorded: read the projects again. */
  onChanged?: () => void;
  /** The notice, and so the button that opened the dialog, goes away after a save. */
  focusAfterSave: () => void;
  /** Asked when "Review" is pressed: false while another modal is open. */
  canReview?: () => boolean;
  /** True while the dialog is open, so the shell opens no other modal over it. */
  onReviewingChange?: (open: boolean) => void;
}): TierUpgrade {
  const id = project?.project_id;
  const key = project === undefined ? undefined : `${project.project_id} ${project.policy_tier}`;
  const [assessed, setAssessed] = useState<{ key: string; view: TierAssessmentView }>();
  const [reviewing, setReviewing] = useState<{ id: string; name: string }>();
  useEffect(() => {
    if (id === undefined || key === undefined) return;
    let current = true;
    projectTierAssess(id).then(view => { if (current) setAssessed({ key, view }); }, () => undefined);
    return () => { current = false; };
  }, [id, key]);

  const open = reviewing !== undefined;
  const report = useRef(onReviewingChange);
  report.current = onReviewingChange;
  useLayoutEffect(() => {
    if (!open) return;
    report.current?.(true);
    return () => report.current?.(false);
  }, [open]);

  const saved = useRef(false);
  const focus = useRef(focusAfterSave);
  focus.current = focusAfterSave;
  useEffect(() => {
    if (reviewing !== undefined || !saved.current) return;
    saved.current = false;
    // Later than the closed dialog's own cleanup, which ends `inert` and returns focus to its opener.
    setTimeout(() => focus.current(), 0);
  }, [reviewing]);

  const shown = project !== undefined && assessed !== undefined && assessed.key === key && assessed.view.upgrade_suggested;
  return {
    notice: shown ? <TierUpgradeNotice projectName={project.name} assessment={assessed.view} disabled={disabled}
      onReview={() => { if (canReview?.() ?? true) setReviewing({ id: project.project_id, name: project.name }); }}/> : null,
    dialog: reviewing === undefined ? null : <PolicyTierDialog projectId={reviewing.id} projectName={reviewing.name}
      onChanged={() => { saved.current = true; setAssessed(undefined); onChanged?.(); }} onClose={() => setReviewing(undefined)}/>,
  };
}
