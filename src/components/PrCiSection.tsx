import { useId, type FormEvent, type ReactElement } from 'react';
import { useT } from '../i18n/context';
import type { MessageKey } from '../i18n/messages';
import { singleLine } from '../ipc/approvals';
import { taskAcceptCi, taskCiSendBack, type PrCiStatusView } from '../ipc/ci';
import { STATUS_TEXT } from './ChecksPanel';
import { ConfirmedCommand } from './ConfirmedCommand';
import { NOTE_MAX_CHARS } from './FindingsPanel';
import type { PrOutcome, PrWork } from './prWorks';

type Translate = ReturnType<typeof useT>;
type CiPhase = Extract<PrCiStatusView['phase'], { kind: 'ci' }>;
const short = (sha: string) => sha.slice(0, 12);

function ciText(tr: Translate, { actions }: PrCiStatusView, { status }: CiPhase): string {
  switch (status.kind) {
    case 'success': return tr(actions.accept.reason === 'earlier_failure' ? 'ci.earlier_failure' : 'ci.success');
    case 'failure': return tr('ci.failure', { names: status.failed.map(name => singleLine(name, false).text).join(', ') });
    case 'head_changed': return tr('ci.head_changed', { expected: short(status.expected), found: short(status.found) || tr('pr.shaUnread') });
    case 'unavailable': return tr('ci.unavailable', { count: status.consecutive_failures });
    default: return tr(`ci.${status.kind}`);
  }
}

/** What happens next, or what the user can do, where the status alone does not tell. */
function nextText({ status, checks }: CiPhase): MessageKey | null {
  switch (status.kind) {
    case 'failure': return checks.some(c => c.state === 'failed') ? 'ci.failure.next' : checks.some(c => c.state === 'cancelled') ? 'ci.failure.cancelled' : null;
    case 'head_changed': return 'ci.head_changed.next';
    case 'no_checks': return 'ci.no_checks.next';
    default: return null;
  }
}

/** CI of the pushed commit and the user's decision about it. Whether it can be accepted is the backend's answer, not read off the status. */
export function PrCiSection({ taskId, view, phase, work, disabled, onEdit, onStart }: {
  taskId: string;
  view: PrCiStatusView;
  phase: CiPhase;
  work: PrWork;
  disabled: boolean;
  /** `work` was changed here. */
  onEdit: () => void;
  onStart: (button: HTMLElement, kind: 'accept' | 'send_back', action: () => Promise<PrOutcome | undefined>) => void;
}): ReactElement {
  const tr = useT();
  const uid = useId();
  // The CI watcher has not read GitHub in this stay: whatever the status says then is not an answer.
  const unread = view.ci_watch === 'none' || view.ci_watch === 'starting';
  const next = unread ? null : nextText(phase);
  const note = work.note ?? '';
  const tooLong = [...note].length > NOTE_MAX_CHARS;
  const canSend = !disabled && !tooLong && note.trim() !== '';
  const sendBack = (e: FormEvent<HTMLFormElement>) => {
    e.preventDefault();
    if (!canSend) return;
    onStart(e.currentTarget.querySelector<HTMLButtonElement>('button[type="submit"]')!, 'send_back', async () => {
      await taskCiSendBack(taskId, note);
      work.note = undefined;
      return undefined;
    });
  };
  return <>
    <p role="status">{unread ? tr('ci.starting') : ciText(tr, view, phase)}</p>
    {next !== null && <p>{tr(next)}</p>}
    {!unread && phase.checks.length > 0 && <ul aria-label={tr('ci.checks')}>
      {phase.checks.map((check, n) => <li key={n}><span className="pr-check-name">{singleLine(check.name, false).text}</span> <span className="pr-step-state">{tr(STATUS_TEXT[check.state])}</span></li>)}
    </ul>}
    <ConfirmedCommand primary label={tr('ci.accept')} body={tr('ci.accept.body')} confirm={tr('ci.accept.confirm')} disabled={disabled} available={view.actions.accept.available}
      onConfirm={button => onStart(button, 'accept', async () => { await taskAcceptCi(taskId); return undefined; })}/>
    <form className="review-send-back" onSubmit={sendBack}>
      <label htmlFor={`${uid}-note`}>{tr('review.sendBack.label')}</label>
      <textarea id={`${uid}-note`} aria-describedby={`${uid}-hint`} aria-required="true" rows={3} value={note} readOnly={work.sending !== undefined}
        onChange={e => { work.note = e.target.value; onEdit(); }}/>
      <small id={`${uid}-hint`}>{tr('ci.sendBack.hint')}</small>
      {tooLong && <small role="status">{tr('tasks.error.bad_objective')}</small>}
      <div className="composer-buttons">
        <button type="submit" className="secondary-button" disabled={!canSend}>{tr('review.sendBack.submit')}</button>
      </div>
    </form>
  </>;
}
