import { useCallback, useEffect, useId, useRef, useState, type FormEvent, type ReactElement } from 'react';
import { useStoreChanges } from '../hooks/useStoreChanges';
import { useT } from '../i18n/context';
import type { MessageKey } from '../i18n/messages';
import { reviewFindings, reviewRerun, reviewSendBack, type Finding, type FindingsView, type VerdictView } from '../ipc/review';
import { TASK_ERROR_CODES, type TaskView } from '../ipc/tasks';
import { ipcErrorCode } from '../ipc/trust';
import { useTaskActionRunner } from './TaskActions';
import { useAcceptWithoutPr } from './useAcceptWithoutPr';

/** While a reviewer is open. Store changes and task state changes also read again (see `useFindings`). */
export const REVIEW_POLL_MS = 2000;
/** `MAX_OBJECTIVE_CHARS` of the orchestrator, counted in characters as it does. */
const NOTE_MAX_CHARS = 20_000;

const ERROR_TEXT_CODES: readonly string[] = [...TASK_ERROR_CODES, 'starting', 'startup_failed'];
/** Codes whose own text already says what to do next. */
const COMPLETE_TEXT: Readonly<Record<string, MessageKey>> = {
  reviewer_running: 'tasks.error.reviewer_running',
  no_mergeable_verdict: 'tasks.error.no_mergeable_verdict',
  bad_objective: 'tasks.error.bad_objective',
  worktree_changed_after_checks: 'review.error.worktreeChanged',
  worktree_not_ready: 'review.error.worktreeNotReady',
};
const VERDICT_HEADINGS: Readonly<Record<VerdictView['verdict'], MessageKey>> = {
  mergeable: 'review.mergeable',
  blocking: 'review.blocking',
  unparseable: 'review.unparseable',
};

function messageOf(err: unknown): string {
  return typeof err === 'object' && err !== null && typeof (err as { message?: unknown }).message === 'string'
    ? (err as { message: string }).message : String(err);
}

/**
 * Reads `review_findings` on mount, on every store change (which also has a 10 s fallback) and task state change, and
 * every {@link REVIEW_POLL_MS} while a reviewer is open: a failed round may write no event, and `reviewer` and
 * `failure` can both be null for a moment. One read at a time; nothing is applied after unmount. `invalidate` marks
 * the view as out of date until a read that starts after it has answered.
 */
function useFindings(taskId: string, taskState: string) {
  const { version } = useStoreChanges();
  const [data, setData] = useState<{ view: FindingsView | null; error: string | null; epoch: number }>({ view: null, error: null, epoch: 0 });
  const [wanted, setWanted] = useState(0);
  const epoch = useRef(0);
  const reader = useRef<() => void>(() => undefined);
  useEffect(() => {
    let active = true;
    let inFlight = false;
    let again = false;
    let open = false;
    let timer: ReturnType<typeof setTimeout> | undefined;
    const read = () => {
      if (!active) return;
      if (inFlight) { again = true; return; }
      inFlight = true;
      clearTimeout(timer);
      const started = epoch.current;
      reviewFindings(taskId)
        .then(view => {
          open = view.reviewer !== null;
          if (active) setData({ view, error: null, epoch: started });
        }, (err: unknown) => {
          if (active) setData(old => ({ ...old, error: messageOf(err) }));
        })
        .finally(() => {
          inFlight = false;
          if (!active) return;
          if (again) { again = false; read(); } else if (open) timer = setTimeout(read, REVIEW_POLL_MS);
        });
    };
    reader.current = read;
    return () => {
      active = false;
      clearTimeout(timer);
    };
  }, [taskId]);
  useEffect(() => reader.current(), [taskId, taskState, version]);
  const reload = useCallback(() => reader.current(), []);
  const invalidate = useCallback(() => {
    epoch.current += 1;
    setWanted(epoch.current);
    reader.current();
  }, []);
  return { view: data.view, error: data.error, stale: data.epoch < wanted, reload, invalidate };
}

function FindingList({ heading, tag, findings, kind }: { heading: string; tag: string; findings: Finding[]; kind: 'blocking' | 'suggestion' }) {
  if (findings.length === 0) return null;
  // Everything here was written by an AI: text nodes only, `file` is a label and never a link or a path to open.
  return <>
    <h3>{heading}</h3>
    <ul className="finding-list">
      {findings.map((f, n) => <li key={n} className={`finding finding-${kind}`}>
        <p><span className="finding-tag">{tag}</span> <strong>{f.title}</strong> <small>{f.category}</small></p>
        {f.file !== null && <code>{f.line === null ? f.file : `${f.file}:${f.line}`}</code>}
        {f.detail !== '' && <p className="finding-detail">{f.detail}</p>}
      </li>)}
    </ul>
  </>;
}

type PanelProps = {
  task: TaskView;
  onChanged: () => void;
  /** Unsent send-back notes by task id, owned by the mounting component so that closing the panel keeps them. */
  drafts?: Map<string, string>;
};

function Panel({ task, onChanged, drafts }: PanelProps): ReactElement {
  const tr = useT();
  const { view, error: loadError, stale, reload, invalidate } = useFindings(task.task_id, task.state);
  const { busy, error, run, alertEl, clearError } = useTaskActionRunner(task.task_id, onChanged);
  const [note, setNote] = useState(() => drafts?.get(task.task_id) ?? '');
  // The task left `review` by the user's own command, but `tasks_list` has not answered yet.
  const [left, setLeft] = useState(false);
  const noteId = useId();
  const hintId = useId();
  const inReview = task.state === 'review';
  const reviewer = view?.reviewer ?? null;
  // Unknown reviewer state (nothing read yet, or an action not yet read back) keeps every command off.
  const blocked = view === null || reviewer !== null || stale || left;

  // A rejection is about the state it was refused in: drop it once that state, or the reviewer it named, is gone.
  useEffect(() => { clearError(); setLeft(false); }, [task.state, clearError]);
  const reviewerOpen = reviewer !== null;
  useEffect(() => { if (!reviewerOpen) clearError(); }, [reviewerOpen, clearError]);

  const describe = (err: unknown) => {
    invalidate();
    const code = ipcErrorCode(err);
    if (code === 'reviewer_running' && (err as { close_failed?: unknown }).close_failed === true) return tr('review.reviewerStuck');
    if (code !== undefined && Object.hasOwn(COMPLETE_TEXT, code)) return tr(COMPLETE_TEXT[code]!);
    const text = code !== undefined && ERROR_TEXT_CODES.includes(code)
      ? tr(`tasks.error.${code}` as MessageKey)
      : tr('tasks.error.unknown', { message: messageOf(err) });
    return `${text} ${tr('review.error.nextStep')}`;
  };
  const accepted = () => { setLeft(true); invalidate(); };
  const accept = useAcceptWithoutPr({ task, busy, disabled: blocked, run, onChanged, describeOther: describe, onAccepted: accepted });

  const tooLong = [...note].length > NOTE_MAX_CHARS;
  const canSend = !busy && !blocked && !tooLong && note.trim() !== '';
  const sendBack = (e: FormEvent<HTMLFormElement>) => {
    e.preventDefault();
    if (!canSend) return;
    const button = e.currentTarget.querySelector<HTMLButtonElement>('button[type="submit"]');
    void run(() => reviewSendBack(task.task_id, note), button, describe).then(ok => {
      if (!ok) return;
      // Also after this panel is gone; a note typed since the send stays.
      if (drafts?.get(task.task_id) === note) drafts.delete(task.task_id);
      setNote('');
      setLeft(true);
      invalidate();
    });
  };
  const rerun = (button: HTMLElement) => {
    void run(() => reviewRerun(task.task_id), button, describe).then(ok => { if (ok) invalidate(); });
  };

  const verdict = view?.verdict ?? null;
  const failure = view?.failure ?? null;
  return <div className="findings-panel">
    <h2>{tr('review.title')}</h2>
    {loadError !== null && <div role="alert">
      <p>{tr('review.loadFailed', { message: loadError })}</p>
      <button type="button" className="secondary-button" onClick={reload}>{tr('review.reload')}</button>
    </div>}
    {view === null && loadError === null && <p>{tr('review.loading')}</p>}
    <div role="status">
      {reviewer !== null && (reviewer.close_failed
        ? <p>{tr('review.reviewerStuck')}</p>
        : <>
          <p>{tr('review.running')}</p>
          {reviewer.denial_limit && <p>{tr('review.denialLimit')}</p>}
          <p><small>{tr('review.runningLimit')}</small></p>
        </>)}
      {failure !== null && <div className="review-failure">
        <p>{tr(`review.failure.${failure.code}`)}</p>
        {failure.detail !== null && <p className="finding-detail">{failure.detail}</p>}
      </div>}
      {verdict !== null && <p><strong>{tr(VERDICT_HEADINGS[verdict.verdict])}</strong></p>}
    </div>
    {view !== null && verdict === null && reviewer === null && failure === null && <p>{tr('review.empty')}</p>}
    {verdict !== null && <section>
      {!inReview && <p>{tr('review.leftReview')}</p>}
      {/* `current` is also false outside `review` and while a reviewer is open: neither makes this an earlier round. */}
      {inReview && !left && reviewer === null && !verdict.current && <p>{tr('review.stale')}</p>}
      <p><small>{tr('review.commit', { sha: verdict.head_sha.slice(0, 12) })}</small></p>
      {verdict.error !== null && <p>{tr(`review.verdictError.${verdict.error}`)}</p>}
      {verdict.error !== null && inReview && !left && reviewer === null && <p>{tr('review.verdictError.nextStep')}</p>}
      {inReview && verdict.current && verdict.verdict === 'mergeable' && <p>{tr('review.noPrStep')}</p>}
      <FindingList kind="blocking" heading={tr('review.blockingList', { count: verdict.blocking.length })} tag={tr('review.tag.blocking')} findings={verdict.blocking}/>
      <FindingList kind="suggestion" heading={tr('review.suggestionList', { count: verdict.suggestions.length })} tag={tr('review.tag.suggestion')} findings={verdict.suggestions}/>
    </section>}
    {inReview && <>
      <form className="review-send-back" onSubmit={sendBack}>
        <label htmlFor={noteId}>{tr('review.sendBack.label')}</label>
        <textarea id={noteId} aria-describedby={hintId} rows={4} value={note} readOnly={busy} onChange={e => { drafts?.set(task.task_id, e.target.value); setNote(e.target.value); }}/>
        <small id={hintId}>{tr('review.sendBack.hint')}</small>
        {tooLong && <small>{tr('tasks.error.bad_objective')}</small>}
        <div className="composer-buttons">
          <button type="submit" className="primary-button" disabled={!canSend}>{tr('review.sendBack.submit')}</button>
        </div>
      </form>
      <div className="composer-buttons">
        <button type="button" className="secondary-button" disabled={busy || blocked || failure?.code === 'no_tested_commit'} onClick={e => rerun(e.currentTarget)}>{tr('review.rerun')}</button>
        {accept.trigger}
      </div>
    </>}
    {error !== null && <p role="alert" tabIndex={-1} ref={alertEl}>{error}</p>}
    {accept.panel}
  </div>;
}

/**
 * The AI review of the selected task (P8-3b step 6). A `mergeable` verdict is never shown as an approval, and there is
 * no "Proceed to PR" until `PrPhasePanel` is mounted (docs/tasks/ui-mount-map.md). Keyed by task, so no answer, note
 * or confirm carries over to another task.
 */
export function FindingsPanel(props: PanelProps) {
  return <Panel key={props.task.task_id} {...props}/>;
}
