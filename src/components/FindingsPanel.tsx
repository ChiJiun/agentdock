import { useCallback, useEffect, useId, useRef, useState, type FormEvent, type ReactElement } from 'react';
import { useStoreChanges } from '../hooks/useStoreChanges';
import { useT } from '../i18n/context';
import type { MessageKey } from '../i18n/messages';
import { reviewFindings, reviewRerun, reviewSendBack, type Finding, type FindingsView, type ReviewerStatus, type VerdictView } from '../ipc/review';
import { TASK_ERROR_CODES, type TaskView } from '../ipc/tasks';
import { ipcErrorCode } from '../ipc/trust';
import { useTaskActionRunner } from './TaskActions';
import { useAcceptWithoutPr, useProceedToPr } from './useAcceptWithoutPr';

/** While a reviewer is open. Store changes and task state changes also read again (see `useFindings`). */
export const REVIEW_POLL_MS = 2000;
/** `MAX_OBJECTIVE_CHARS` of the orchestrator, counted in characters as it does. */
export const NOTE_MAX_CHARS = 20_000;

const ERROR_TEXT_CODES: readonly string[] = [...TASK_ERROR_CODES, 'starting', 'startup_failed'];
/** Codes whose own text already says what to do next. */
const COMPLETE_TEXT: Readonly<Record<string, MessageKey>> = {
  reviewer_running: 'tasks.error.reviewer_running',
  no_mergeable_verdict: 'tasks.error.no_mergeable_verdict',
  commit_already_pushed: 'tasks.error.commit_already_pushed',
  bad_objective: 'tasks.error.bad_objective',
  worktree_changed_after_checks: 'review.error.worktreeChanged',
  worktree_not_ready: 'review.error.worktreeNotReady',
};
const VERDICT_HEADINGS: Readonly<Record<VerdictView['verdict'], MessageKey>> = {
  mergeable: 'review.mergeable',
  blocking: 'review.blocking',
  unparseable: 'review.unparseable',
};
const REVIEWER_TEXT = {
  stuck: 'review.reviewerStuck',
  closing: 'review.closing',
  denied: 'review.denialLimit',
  running: 'review.running',
} as const satisfies Record<string, MessageKey>;

/** One phase at a time: a round that is over (`closing`) is not running, and what the view shows is its own result. */
function phaseOf(r: ReviewerStatus): keyof typeof REVIEWER_TEXT {
  return r.close_failed ? 'stuck' : r.closing ? 'closing' : r.denial_limit ? 'denied' : 'running';
}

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

/** One task's send-back note. */
export interface ReviewDraft {
  note: string;
  /**
   * The send in progress, or the one that succeeded, until the task is seen outside `review`: a panel mounted
   * meanwhile follows it instead of offering the note a second time. A failed send removes it.
   */
  sending?: Promise<void>;
}
/** By task id, owned by the mounting component so that closing the panel keeps the notes. */
export type ReviewDrafts = Map<string, ReviewDraft>;

/** Ends the memory of a send for every task that is not in `review`: its next stay starts with a new note. */
export function forgetSends(drafts: ReviewDrafts, inReview: (taskId: string) => boolean) {
  for (const [id, draft] of drafts) if (draft.sending !== undefined && !inReview(id)) drafts.set(id, { note: draft.note });
}

/** What the user's command did, and the task state it leads to. */
const DONE = {
  sent: { text: 'review.sendBack.done', state: 'running' },
  accepted: { text: 'review.accepted', state: 'completed' },
  proceeded: { text: 'review.proceeded', state: 'pr' },
} as const satisfies Record<string, { text: MessageKey; state: TaskView['state'] }>;

type PanelProps = {
  task: TaskView;
  onChanged: () => void;
  drafts?: ReviewDrafts;
};

function Panel({ task, onChanged, drafts }: PanelProps): ReactElement {
  const tr = useT();
  const { view, error: loadError, stale, reload, invalidate } = useFindings(task.task_id, task.state);
  const { busy, error, run, alertEl, clearError } = useTaskActionRunner(task.task_id, onChanged);
  const ownDrafts = useRef<ReviewDrafts>(new Map());
  const store = drafts ?? ownDrafts.current;
  const [note, setNote] = useState(() => store.get(task.task_id)?.note ?? '');
  // The task left `review` by the user's own command, but `tasks_list` has not answered yet.
  const [left, setLeft] = useState(false);
  const [done, setDone] = useState<keyof typeof DONE | null>(null);
  const noteId = useId();
  const hintId = useId();
  const inReview = task.state === 'review';
  const reviewer = view?.reviewer ?? null;
  // Unknown reviewer state (nothing read yet, or an action not yet read back) keeps every command off.
  const blocked = view === null || reviewer !== null || stale || left;

  // A rejection is about the state it was refused in: drop it once that state, or the reviewer it named, is gone.
  useEffect(() => {
    clearError();
    setLeft(false);
    setDone(old => old !== null && DONE[old].state === task.state ? old : null);
    forgetSends(store, id => id !== task.task_id || task.state === 'review');
  }, [task.task_id, task.state, store, clearError]);
  const reviewerOpen = reviewer !== null;
  useEffect(() => { if (!reviewerOpen) clearError(); }, [reviewerOpen, clearError]);

  const describe = (err: unknown) => {
    invalidate();
    const code = ipcErrorCode(err);
    if (code === 'reviewer_running' && (err as { close_failed?: unknown }).close_failed === true) return tr('review.reviewerStuck');
    if (code !== undefined && Object.hasOwn(COMPLETE_TEXT, code)) return tr(COMPLETE_TEXT[code]!);
    const text = code !== undefined && ERROR_TEXT_CODES.includes(code)
      ? tr(`tasks.error.${code}` as MessageKey, { message: messageOf(err) })
      : tr('tasks.error.unknown', { message: messageOf(err) });
    return `${text} ${tr('review.error.nextStep')}`;
  };
  const describeProceed = (err: unknown) => {
    const text = describe(err);
    return ipcErrorCode(err) === 'worktree_changed_after_checks' ? tr('review.error.worktreeChangedPr') : text;
  };
  const decided = (how: 'accepted' | 'proceeded') => { setLeft(true); setDone(how); invalidate(); };
  // Only then can the user follow a "run the review again" or "send it back".
  const canAct = inReview && !left && reviewer === null;
  const mergeable = canAct && view?.verdict?.verdict === 'mergeable' && view.verdict.current;
  const accept = useAcceptWithoutPr({ task, busy, disabled: blocked, run, onChanged, describeOther: describe, onDone: () => decided('accepted'), onOpen: () => proceed.close() });
  const proceed = useProceedToPr({ task, busy, disabled: blocked, available: mergeable, run, onChanged, describeOther: describeProceed, onDone: () => decided('proceeded'), onOpen: () => accept.close() });

  const tooLong = [...note].length > NOTE_MAX_CHARS;
  const canSend = !busy && !blocked && !tooLong && note.trim() !== '';
  const sendBack = (e: FormEvent<HTMLFormElement>) => {
    e.preventDefault();
    if (!canSend) return;
    const button = e.currentTarget.querySelector<HTMLButtonElement>('button[type="submit"]');
    const sending = reviewSendBack(task.task_id, note);
    store.set(task.task_id, { note, sending });
    // Also after this panel is gone.
    sending.then(() => {
      const draft = store.get(task.task_id);
      if (draft !== undefined) store.set(task.task_id, { ...draft, note: '' });
    }, () => store.set(task.task_id, { note }));
    follow(sending, button);
  };
  const follow = (sending: Promise<void>, button?: HTMLElement | null) => {
    setDone(null);
    void run(() => sending, button, describe).then(ok => {
      if (!ok) return;
      setNote('');
      setLeft(true);
      setDone('sent');
      invalidate();
    });
  };
  // A send that an earlier mount of this panel started.
  useEffect(() => {
    const sending = store.get(task.task_id)?.sending;
    if (sending !== undefined) follow(sending);
    // Once per mount: `Panel` is keyed by task.
  }, []);
  const rerun = (button: HTMLElement) => {
    setDone(null);
    void run(() => reviewRerun(task.task_id), button, describe).then(ok => { if (ok) invalidate(); });
  };

  const phase = reviewer && phaseOf(reviewer);
  const verdict = view?.verdict ?? null;
  const failure = view?.failure ?? null;
  const listed = verdict !== null && verdict.blocking.length + verdict.suggestions.length > 0;
  // `current: false`: the backend sends only the findings of this stay in `review`, which the view does not tell.
  const hint = !listed ? 'review.sendBack.hint' : verdict.current ? 'review.sendBack.hintFindings' : 'review.sendBack.hintOld';
  return <div className="findings-panel">
    <h2>{tr('review.title')}</h2>
    {loadError !== null && <div role="alert">
      <p>{tr('review.loadFailed', { message: loadError })}</p>
      <button type="button" className="secondary-button" onClick={reload}>{tr('review.reload')}</button>
    </div>}
    {view === null && loadError === null && <p>{tr('review.loading')}</p>}
    <div role="status">
      {done !== null && <p>{tr(DONE[done].text)}</p>}
      {phase !== null && <p>{tr(REVIEWER_TEXT[phase])}</p>}
      {phase === 'running' && <p><small>{tr('review.runningLimit')}</small></p>}
      {failure !== null && <div className="review-failure">
        <p>{tr(`review.failure.${failure.code}`)}</p>
        {failure.agent !== undefined && <p>{tr('review.failure.agent', { agent: failure.agent })}</p>}
        {failure.detail !== null && <p className="finding-detail">{failure.detail}</p>}
        {canAct && <p>{tr(`review.failure.${failure.code}.nextStep`)}</p>}
      </div>}
      {verdict !== null && inReview && !left && phase === 'running' && <p>{tr('review.lastWhileRunning')}</p>}
      {verdict !== null && <p><strong>{tr(VERDICT_HEADINGS[verdict.verdict])}</strong></p>}
    </div>
    {view !== null && verdict === null && reviewer === null && failure === null && <p>{tr('review.empty')}</p>}
    {verdict !== null && <section>
      {!inReview && <p>{tr('review.leftReview')}</p>}
      {/* `current` is also false outside `review` and while a reviewer is open: neither makes this an earlier round. */}
      {canAct && !verdict.current && <p>{tr('review.stale')}</p>}
      <p><small>{tr('review.commit', { sha: verdict.head_sha.slice(0, 12) })}</small></p>
      {verdict.error !== null && <p>{tr(`review.verdictError.${verdict.error}`)}</p>}
      {/* A failure gives its own next step above. */}
      {verdict.error !== null && canAct && failure === null && <p>{tr('review.verdictError.nextStep')}</p>}
      {mergeable && <p>{tr('review.mergeableNext')}</p>}
      <FindingList kind="blocking" heading={tr('review.blockingList', { count: verdict.blocking.length })} tag={tr('review.tag.blocking')} findings={verdict.blocking}/>
      <FindingList kind="suggestion" heading={tr('review.suggestionList', { count: verdict.suggestions.length })} tag={tr('review.tag.suggestion')} findings={verdict.suggestions}/>
    </section>}
    {inReview && <>
      {mergeable && <div className="composer-buttons">{proceed.trigger}</div>}
      {proceed.panel}
      <form className="review-send-back" onSubmit={sendBack}>
        <label htmlFor={noteId}>{tr('review.sendBack.label')}</label>
        <textarea id={noteId} aria-describedby={hintId} aria-required="true" rows={4} value={note} readOnly={busy} onChange={e => { store.set(task.task_id, { ...store.get(task.task_id), note: e.target.value }); setNote(e.target.value); }}/>
        <small id={hintId}>{tr(hint)}</small>
        {tooLong && <small>{tr('tasks.error.bad_objective')}</small>}
        <div className="composer-buttons">
          <button type="submit" className={mergeable ? 'secondary-button' : 'primary-button'} disabled={!canSend}>{tr('review.sendBack.submit')}</button>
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
 * The AI review of the selected task (P8-3b step 6). A `mergeable` verdict is never shown as an approval: it only offers
 * "Proceed to PR", which the user confirms (P8-5c). Keyed by task, so no answer, note or confirm carries over to another
 * task.
 */
export function FindingsPanel(props: PanelProps) {
  return <Panel key={props.task.task_id} {...props}/>;
}
