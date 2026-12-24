import { useCallback, useEffect, useRef, useState } from 'react';
import { ModalDialog } from './ModalDialog';
import { useT } from '../i18n/context';
import type { MessageKey } from '../i18n/messages';
import {
  ipcErrorCode, workspaceTrustConfirm, workspaceTrustStatus, type DetectedConfigView, type TrustView,
} from '../ipc/trust';

export interface WorkspaceTrustDialogProps {
  projectId: string;
  /** When given, the task's worktree is scanned as well (what the launch would expose). */
  taskId?: string;
  onConfirmed?: () => void;
  /** P8-3a's `InterruptedTaskNotice` passes it; it calls `task_resume`, whose relaunch re-checks. */
  onResume?: () => void;
  onClose: () => void;
}

type State =
  | { kind: 'loading' }
  | { kind: 'view'; view: TrustView; confirmed: boolean; notice?: string }
  | { kind: 'store_unavailable'; message: string }
  | { kind: 'failed'; message: string };

function errorMessage(err: unknown): string {
  if (typeof err === 'object' && err !== null && typeof (err as { message?: unknown }).message === 'string') {
    return (err as { message: string }).message;
  }
  return String(err);
}

/**
 * Lists the project-level agent configuration a launch would expose and lets the user trust
 * exactly that list (P3-9 §5 step 7). Everything is rendered as text. No keyboard shortcut
 * confirms, and the "Trust" button never receives focus on its own.
 */
export function WorkspaceTrustDialog({ projectId, taskId, onConfirmed, onResume, onClose }: WorkspaceTrustDialogProps) {
  const tr = useT();
  const [state, setState] = useState<State>({ kind: 'loading' });
  const [trusting, setTrusting] = useState(false);
  const sending = useRef(false);
  const content = useRef<HTMLDivElement>(null);
  const wasTrusting = useRef(false);
  const pendingFocus = useRef(false);
  const alertText = useRef<HTMLParagraphElement>(null);
  const trustedText = useRef<HTMLParagraphElement>(null);
  const active = useRef(true);
  useEffect(() => {
    active.current = true;
    return () => {
      active.current = false;
    };
  }, []);

  // The Trust button was disabled while writing, so focus fell to <body>. When the write ends and the dialog shows its
  // outcome (not the re-read after a digest mismatch), land on the alert, else on the "trusted" text, else on the
  // dialog content; never on Trust.
  useEffect(() => {
    if (wasTrusting.current && !trusting) pendingFocus.current = true;
    wasTrusting.current = trusting;
    if (pendingFocus.current && !trusting && state.kind !== 'loading') {
      pendingFocus.current = false;
      (alertText.current ?? trustedText.current ?? content.current)?.focus();
    }
  }, [trusting, state]);

  const load = useCallback(async (notice?: string) => {
    setState({ kind: 'loading' });
    try {
      const view = await workspaceTrustStatus(projectId, taskId);
      if (active.current) setState({ kind: 'view', view, confirmed: false, notice });
    } catch (err) {
      if (!active.current) return;
      setState(ipcErrorCode(err) === 'trust_store_unavailable'
        ? { kind: 'store_unavailable', message: errorMessage(err) }
        : { kind: 'failed', message: errorMessage(err) });
    }
  }, [projectId, taskId]);

  useEffect(() => {
    void load();
  }, [load]);

  const confirm = async (view: TrustView) => {
    if (view.shown_digest === undefined || sending.current) return;
    sending.current = true;
    setTrusting(true);
    try {
      await workspaceTrustConfirm(projectId, taskId, view.shown_digest);
      if (!active.current) return;
      setState({ kind: 'view', view, confirmed: true });
      onConfirmed?.();
    } catch (err) {
      if (!active.current) return;
      const code = ipcErrorCode(err);
      if (code === 'trust_digest_mismatch') {
        // The write is over; only the write locks the dialog, so a stuck re-read can still be closed.
        sending.current = false;
        setTrusting(false);
        await load(tr('trust.digestMismatch'));
      } else if (code === 'trust_required') {
        const reason = `trust.reason.${errorMessage(err)}`;
        const known = reason in REASON_KEYS ? tr(REASON_KEYS[reason]!) : errorMessage(err);
        setState({ kind: 'view', view, confirmed: false, notice: tr('trust.stillRequired', { reason: known }) });
      } else if (code === 'trust_store_unavailable') {
        setState({ kind: 'store_unavailable', message: errorMessage(err) });
      } else {
        setState({ kind: 'failed', message: errorMessage(err) });
      }
    } finally {
      sending.current = false;
      if (active.current) setTrusting(false);
    }
  };

  const checkAgain = <button key="check-again" type="button" className="secondary-button" disabled={trusting} onClick={() => void load()}>{tr('trust.checkAgain')}</button>;
  const notNow = <button key="not-now" type="button" className="secondary-button" disabled={trusting} onClick={onClose}>{tr('trust.notNow')}</button>;
  const resume = onResume ? <button key="resume" type="button" className="secondary-button" onClick={onResume}>{tr('trust.resume')}</button> : null;

  let body;
  let actions;
  if (state.kind === 'loading') {
    body = <p role="status">{tr('trust.loading')}</p>;
    actions = notNow;
  } else if (state.kind === 'store_unavailable' || state.kind === 'failed') {
    body = <p role="alert" tabIndex={-1} ref={alertText}>{tr(state.kind === 'store_unavailable' ? 'trust.storeUnavailable' : 'trust.failed', { message: state.message })}</p>;
    actions = <>{checkAgain}{notNow}</>;
  } else {
    const { view, confirmed, notice } = state;
    const trusted = confirmed || view.status === 'trusted';
    body = <>
      {notice !== undefined && <p role="alert" tabIndex={-1} ref={alertText}>{notice}</p>}
      {trusted
        ? <p role="status" tabIndex={-1} ref={trustedText}>{tr('trust.trusted')}</p>
        : view.reason !== undefined && <p>{tr(REASON_KEYS[`trust.reason.${view.reason}`]!)}</p>}
      {view.detected.length === 0
        ? <p>{tr('trust.nothingFound')}</p>
        : <ul>{view.detected.map(entry => <DetectedEntry key={`${entry.root}/${entry.rel_path}/${entry.rule_id}`} entry={entry}/>)}</ul>}
      <p><small>{tr('trust.coverage')}</small></p>
    </>;
    actions = trusted
      ? <>{resume}{notNow}</>
      : <>
        <button key="trust" type="button" className="primary-button" disabled={trusting} onClick={() => void confirm(view)}>{tr(trusting ? 'trust.trusting' : 'trust.trust')}</button>
        {checkAgain}{notNow}
      </>;
  }

  return <ModalDialog titleId="workspace-trust-title" onClose={onClose} canClose={!trusting}>
    <div className="dialog-body" ref={content} tabIndex={-1}>
      <h3 id="workspace-trust-title">{tr('trust.title')}</h3>
      <p role="status">{trusting ? tr('trust.writing') : ''}</p>
      {body}
      <div className="composer-buttons dialog-actions" aria-busy={trusting}>{actions}</div>
    </div>
  </ModalDialog>;
}

const REASON_KEYS: Record<string, MessageKey> = {
  'trust.reason.first_use': 'trust.reason.first_use',
  'trust.reason.config_changed': 'trust.reason.config_changed',
  'trust.reason.rules_changed': 'trust.reason.rules_changed',
  'trust.reason.unfingerprintable': 'trust.reason.unfingerprintable',
};

function DetectedEntry({ entry }: { entry: DetectedConfigView }) {
  const tr = useT();
  const effects = entry.effects.map(e => tr(`trust.effect.${e}` as MessageKey)).join(', ');
  return <li>
    <strong>{entry.rel_path}</strong> · {entry.agent} · {tr(`trust.root.${entry.root}` as MessageKey)} · {effects}
    {entry.top_level_keys.length > 0 && <><br/><small>{tr('trust.keys', { keys: entry.top_level_keys.join(', ') })}</small></>}
    {entry.problem !== undefined && <><br/><small role="alert">{tr(`trust.problem.${entry.problem}` as MessageKey)}</small></>}
  </li>;
}
