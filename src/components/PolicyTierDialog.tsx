import { useCallback, useEffect, useRef, useState } from 'react';
import { useT } from '../i18n/context';
import type { MessageKey } from '../i18n/messages';
import { TIER_ERROR_CODES, projectTierAssess, projectTierSet, type TierAssessmentView, type TierErrorCode } from '../ipc/projectTier';
import { ipcErrorCode } from '../ipc/trust';
import { projectErrorText } from './AddProjectForm';
import { ModalDialog } from './ModalDialog';
import { PolicyTierChoice } from './PolicyTierChoice';

/** The codes whose text differs from the project registry's (`projectErrorText`). */
const TIER_ONLY_KEYS: Partial<Record<TierErrorCode, MessageKey>> = {
  tier_unchanged: 'tier.error.tier_unchanged',
  not_found: 'tier.error.not_found',
};

export function tierErrorText(tr: ReturnType<typeof useT>, err: unknown): string {
  const code = TIER_ERROR_CODES.find(c => c === ipcErrorCode(err));
  const own = code === undefined ? undefined : TIER_ONLY_KEYS[code];
  return own === undefined ? projectErrorText(tr, err) : tr(own);
}

/** What the user saw is out of date: assess again and show the reason there. */
const REASSESS: readonly (string | undefined)[] = ['assessment_changed', 'lower_not_confirmed', 'tier_unchanged'];

type State =
  | { kind: 'loading' }
  | { kind: 'view'; view: TierAssessmentView; notice?: string }
  | { kind: 'failed'; message: string };

export interface PolicyTierDialogProps {
  projectId: string;
  projectName: string;
  /** A tier was recorded; the dialog then closes itself with `onClose`. */
  onChanged: () => void;
  onClose: () => void;
}

/** Shows a registered project's tier assessment, made when the dialog opens, and records the tier the user confirms. */
export function PolicyTierDialog({ projectId, projectName, onChanged, onClose }: PolicyTierDialogProps) {
  const tr = useT();
  const [state, setState] = useState<State>({ kind: 'loading' });
  const [saving, setSaving] = useState(false);
  const failure = useRef<HTMLParagraphElement>(null);
  const active = useRef(true);
  useEffect(() => {
    active.current = true;
    return () => {
      active.current = false;
    };
  }, []);
  useEffect(() => {
    if (state.kind === 'failed') failure.current?.focus();
  }, [state]);

  const text = useRef(tr);
  text.current = tr;
  const load = useCallback(async (notice?: string) => {
    setState({ kind: 'loading' });
    try {
      const view = await projectTierAssess(projectId);
      if (active.current) setState({ kind: 'view', view, notice });
    } catch (err) {
      if (active.current) setState({ kind: 'failed', message: tierErrorText(text.current, err) });
    }
  }, [projectId]);
  useEffect(() => {
    void load();
  }, [load]);

  const save = async (view: TierAssessmentView, tier: number, confirmLower: boolean) => {
    setSaving(true);
    try {
      await projectTierSet(projectId, { tier, shownDigest: view.digest, confirmLower });
    } catch (err) {
      if (!active.current) return;
      setSaving(false);
      const notice = tierErrorText(tr, err);
      if (REASSESS.includes(ipcErrorCode(err))) void load(notice);
      else setState({ kind: 'view', view, notice });
      return;
    }
    onChanged();
    if (active.current) onClose();
  };

  return <ModalDialog titleId="policy-tier-title" onClose={onClose} canClose={!saving}>
    <div className="dialog-body">
      <h3 id="policy-tier-title">{tr('tier.title', { name: projectName })}</h3>
      {state.kind === 'view'
        ? <PolicyTierChoice assessment={state.view} notice={state.notice} busy={saving} onBack={onClose}
          onConfirm={(tier, confirmLower) => void save(state.view, tier, confirmLower)}/>
        : <>
          {state.kind === 'loading' ? <p role="status">{tr('tier.checking')}</p> : <p role="alert" tabIndex={-1} ref={failure}>{state.message}</p>}
          <div className="composer-buttons dialog-actions">
            {state.kind === 'failed' && <button type="button" className="secondary-button" onClick={() => void load()}>{tr('tier.retry')}</button>}
            <button type="button" className="secondary-button" onClick={onClose}>{tr('projects.cancel')}</button>
          </div>
        </>}
    </div>
  </ModalDialog>;
}
