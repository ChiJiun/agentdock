import { useEffect, useId, useReducer, useRef, useState, type ReactElement } from 'react';
import { useT } from '../i18n/context';
import type { MessageKey } from '../i18n/messages';
import { taskFailPr, taskPrCheck, type OpenOperation, type PrCiStatusView, type PublishBlocker } from '../ipc/ci';
import type { OperationKind } from '../ipc/contract';
import { operationReconcile, publishFailureOf, taskPush, type PublishErrorCode } from '../ipc/publish';
import type { TaskView } from '../ipc/tasks';
import { ConfirmedCommand } from './ConfirmedCommand';
import { PrCiSection } from './PrCiSection';
import { PrCreateForm, PrPreviewText } from './PrCreateForm';
import { PublishDetails, problemText } from './publishProblem';
import { startPrCommand, type PrOutcome, type PrWork, type PrWorks } from './prWorks';
import { refocus } from './TaskActions';
import { usePrStatus } from './usePrStatus';

type Translate = ReturnType<typeof useT>;
type StepState = 'todo' | 'now' | 'busy' | 'done';

const STEPS = ['push', 'create', 'ci'] as const;
/** Unless an open operation tells more. */
const SENDING_TEXT = {
  push: 'pr.sending.push', create: 'pr.sending.create', preview: 'pr.sending.preview', check: 'pr.sending.check', reconcile: 'pr.sending.check',
  accept: 'pr.sending.accept', send_back: 'pr.sending.sendBack', give_up: 'pr.sending.giveUp',
} as const satisfies Record<NonNullable<PrWork['sending']>['kind'], MessageKey>;
/** Their next step may need a new commit or new checks, which a task in `pr` cannot get. */
const NEEDS_AGENT: readonly PublishErrorCode[] = ['worktree_dirty', 'untested_commit', 'sensitive_files_in_range'];
/** The exit when the next step of a failed push needs the agent. After a failed operation "Give up" leads back to it; then cancelling would throw the task away. */
function agentExit(code: PublishErrorCode, view: PrCiStatusView): MessageKey | null {
  if (view.can_give_up) return NEEDS_AGENT.includes(code) || code === 'push_rejected' ? 'pr.agentByGiveUp' : null;
  return NEEDS_AGENT.includes(code) ? 'pr.noWayBack' : null;
}
/** Their operation may wait for an approval; no other command does. */
const sends = (sending: PrWork['sending']) => sending?.kind === 'push' || sending?.kind === 'create';
const short = (sha: string) => sha.slice(0, 12);
const statusKey = (v: PrCiStatusView) => JSON.stringify([v.pushed_sha, v.pull_request?.number, v.open_operations]);

function operationText(kind: OperationKind): 'push' | 'create' | 'other' {
  return kind === 'git_push' ? 'push' : kind === 'pr_create' ? 'create' : 'other';
}

function stepStates(view: PrCiStatusView, sending: PrWork['sending']): StepState[] {
  if (view.phase.kind === 'ci') {
    const { status } = view.phase;
    const waiting = view.ci_watch === 'none' || view.ci_watch === 'starting' || status.kind === 'pending'
      || (status.kind === 'success' && view.actions.accept.reason === 'ci_pending');
    return ['done', 'done', waiting ? 'busy' : 'now'];
  }
  const running = (kind: OperationKind) => view.open_operations.some(o => o.kind === kind && o.state === 'started');
  const waits = view.open_operations.length > 0;
  const push = view.pushed_sha !== null ? 'done' : running('git_push') || (sending?.kind === 'push' && !waits) ? 'busy' : 'now';
  const create = view.pull_request !== null ? 'done' : push !== 'done' ? 'todo' : running('pr_create') || (sending?.kind === 'create' && !waits) ? 'busy' : 'now';
  return [push, create, push === 'done' && create === 'done' ? 'now' : 'todo'];
}

/** The steps before these say it for `not_pushed_this_round` and `no_pr`. */
function blockerText(tr: Translate, blocker: PublishBlocker): string | null {
  switch (blocker.kind) {
    case 'not_pushed_this_round': case 'no_pr': return null;
    case 'pr_head_mismatch': return tr('pr.blocker.pr_head_mismatch', { expected: short(blocker.expected), found: short(blocker.found) || tr('pr.shaUnread') });
    default: return tr(`pr.blocker.${blocker.kind}`);
  }
}

/** The desktop app cannot open a browser: the address is text to select or copy, never a link. */
function PullRequestAddress({ url }: { url: string }) {
  const tr = useT();
  const [copy, setCopy] = useState<'idle' | 'copied' | 'failed'>('idle');
  const onCopy = async () => {
    try {
      await navigator.clipboard.writeText(url);
      setCopy('copied');
    } catch {
      setCopy('failed');
    }
  };
  return <p className="pr-address">
    <code>{url}</code> <button type="button" className="secondary-button" onClick={() => void onCopy()}>{tr('pr.copyLink')}</button>{' '}
    <span role="status">{copy !== 'idle' && tr(copy === 'copied' ? 'pr.linkCopied' : 'pr.copyFailed')}</span>
  </p>;
}

type PanelProps = { task: TaskView; works: PrWorks; onChanged: () => void };

function Panel({ task, works, onChanged }: PanelProps): ReactElement | null {
  const tr = useT();
  const id = task.task_id;
  const { view, failed: unread, stale, reload, invalidate } = usePrStatus(id, task.state);
  const [, redraw] = useReducer((n: number) => n + 1, 0);
  const [ended, commandEnded] = useReducer((n: number) => n + 1, 0);
  const uid = useId();
  const root = useRef<HTMLElement>(null);
  const alertEl = useRef<HTMLDivElement>(null);
  const previewEl = useRef<HTMLDivElement>(null);
  /** The button of the last command (the panel once that is gone), and "Read again": disabled or gone when the answer comes. */
  const pressed = useRef<HTMLElement | null>(null);
  const reloadPressed = useRef<HTMLElement | null>(null);
  const alive = useRef(true);
  useEffect(() => {
    alive.current = true;
    return () => { alive.current = false; };
  }, []);

  // `works` is not React state: also a command that an earlier mount of this panel started is followed here.
  const work = works.get(id);
  const { sending, outcome } = work ?? {};
  useEffect(() => {
    void sending?.done.then(() => {
      if (!alive.current) return;
      invalidate();
      commandEnded();
    });
  }, [sending, invalidate]);
  // After the render that shows the outcome: only then is the alert or the preview there to take the focus.
  useEffect(() => {
    refocus(pressed.current, () => alertEl.current ?? previewEl.current ?? root.current);
    pressed.current = null;
  }, [ended]);
  useEffect(() => {
    if (unread !== null) return;
    refocus(reloadPressed.current, () => root.current);
    reloadPressed.current = null;
  }, [unread]);

  const start = (button: HTMLElement, command: Parameters<typeof startPrCommand>[2], action: () => Promise<PrOutcome | undefined>) => {
    pressed.current = button;
    // After a restart a cancelled or failed task is not in `works` yet.
    if (!works.has(id)) works.set(id, { state: task.state });
    startPrCommand(works, id, command, action, onChanged);
    redraw();
    // An approval may take minutes: the focus must not wait on `body` when the button is gone meanwhile.
    refocus(button, () => pressed.current === button && !button.isConnected ? (pressed.current = root.current) : null);
  };
  const push = (button: HTMLElement) => start(button, { kind: 'push', family: 'publish' },
    async () => (await taskPush(id)).already_pushed ? { kind: 'already_pushed' } : undefined);
  const check = (button: HTMLElement) => start(button, { kind: 'check', family: 'task' }, async () => {
    const checked = await taskPrCheck(id);
    return checked.phase.kind === 'pr' && checked.phase.blockers !== null
      ? { kind: 'checked', key: statusKey(checked), blockers: checked.phase.blockers } : undefined;
  });
  const reconcile = (button: HTMLElement, op: OpenOperation) => start(button, { kind: 'reconcile', family: 'publish' },
    async () => ({ kind: 'reconciled', ...await operationReconcile(id, op.operation_id) }));

  const cancelled = task.state === 'cancelled';
  const left = task.state === 'interrupted' || task.state === 'failed' || cancelled;
  const awaiting = task.state === 'awaiting_approval';
  const completed = task.state === 'completed';
  const phase = view?.phase.kind;
  const ops = view?.open_operations ?? [];
  const unknown = ops.filter(o => o.state === 'outcome_unknown');
  const open = ops.find(o => o.state !== 'outcome_unknown');
  const failed = outcome?.kind === 'failed' ? outcome : undefined;
  const finding = outcome?.kind === 'reconciled' ? outcome : undefined;
  // A cancelled task needs the user only for an unknown outcome: how its last push or pull request ended is no news.
  const settled = cancelled ? sending?.kind !== 'reconcile' : failed === undefined && sending === undefined;
  const quiet = unknown.length === 0 && finding === undefined && settled && unread === null;
  const done = phase === 'completed' ? view?.pull_request ?? null : null;
  // Not known to have had a pull request: neither a wait nor a failed read is worth showing then.
  if (completed && done === null && (work === undefined || phase === 'completed')) return null;
  if (quiet && !completed && done === null && (left || (view !== null && phase !== 'pr' && phase !== 'ci'))) return null;

  // Unknown or outdated status keeps every command off.
  const blocked = view === null || unread !== null || stale || sending !== undefined;
  const recheck = (primary: boolean) => <div className="composer-buttons">
    <button type="button" className={primary ? 'primary-button' : 'secondary-button'} disabled={blocked} onClick={e => check(e.currentTarget)}>{tr('pr.recheck')}</button>
  </div>;

  const step = (shown: PrCiStatusView): ReactElement | null => {
    if (shown.phase.kind === 'ci') return <>
      {shown.pushed_sha !== null && <p>{tr('pr.pushed', { sha: short(shown.pushed_sha) })}</p>}
      {shown.pull_request !== null && <PullRequestAddress key={shown.pull_request.url} url={shown.pull_request.url}/>}
      {work !== undefined && <PrCiSection taskId={id} view={shown} phase={shown.phase} work={work} disabled={blocked}
        onEdit={redraw} onStart={(button, kind, action) => start(button, { kind, family: 'task' }, action)}/>}
      {recheck(false)}
    </>;
    if (shown.phase.kind !== 'pr') return null;
    if (shown.pushed_sha === null) {
      if (outcome?.kind === 'already_pushed' && !stale) return <p>{tr('pr.push.sameCommit')}</p>;
      return <>
        <p id={`${uid}-push`}>{tr('pr.push.help')}</p>
        <div className="composer-buttons">
          <button type="button" className="primary-button" aria-describedby={`${uid}-push`} disabled={blocked} onClick={e => push(e.currentTarget)}>{tr('pr.push')}</button>
        </div>
      </>;
    }
    const pushed = <p>{tr('pr.pushed', { sha: short(shown.pushed_sha) })}</p>;
    if (shown.pull_request === null) return <>
      {pushed}
      <p>{tr('pr.needPr')}</p>
      {work !== undefined && <PrCreateForm taskId={id} defaultTitle={task.title} work={work} disabled={blocked} region={previewEl}
        onEdit={redraw} onStart={(button, kind, action) => start(button, { kind, family: 'publish' }, action)}/>}
    </>;
    const blockers = outcome?.kind === 'checked' && outcome.key === statusKey(shown) ? outcome.blockers : shown.phase.blockers;
    const reasons = (blockers ?? []).map(b => blockerText(tr, b)).filter(text => text !== null);
    return <>
      {pushed}
      <PullRequestAddress key={shown.pull_request.url} url={shown.pull_request.url}/>
      <div role="status">
        {blockers === null && <p>{tr('pr.notChecked')}</p>}
        {reasons.length > 0 && <ul>{reasons.map((text, n) => <li key={n}>{text}</li>)}</ul>}
      </div>
      {recheck(true)}
    </>;
  };

  const progress = sending !== undefined && !sends(sending) ? SENDING_TEXT[sending.kind]
    : open?.state === 'recorded' || (awaiting && open === undefined) ? 'pr.waitApproval'
      : open !== undefined ? `pr.sending.${operationText(open.kind)}` as const
        : sending !== undefined ? SENDING_TEXT[sending.kind] : null;
  const failure = failed?.family === 'publish' ? publishFailureOf(failed.err) : undefined;
  const exit = failure !== undefined && view !== null ? agentExit(failure.code, view) : null;
  return <section className="pr-phase-panel" aria-label={tr('pr.title')} tabIndex={-1} ref={root}>
    <h2>{tr('pr.title')}</h2>
    {unread !== null && <div role="alert">
      <p>{tr('pr.loadFailed', { message: problemText(tr, unread.err, 'task') })}</p>
      <button type="button" className="secondary-button" onClick={e => { reloadPressed.current = e.currentTarget; reload(); }}>{tr('pr.reload')}</button>
    </div>}
    {view !== null && !left && !completed && (phase === 'pr' || phase === 'ci') && <ol className="pr-steps">
      {stepStates(view, sending).map((state, n) => <li key={STEPS[n]} aria-current={state === 'now' || state === 'busy' ? 'step' : undefined}>
        <span>{tr(`pr.step.${STEPS[n]!}`)}</span> <span className="pr-step-state">{tr(`pr.stepState.${state}`)}</span>
      </li>)}
    </ol>}
    <div role="status">
      {(view === null || (completed && done === null)) && unread === null && sending === undefined && <p>{tr('pr.loading')}</p>}
      {progress !== null && <p>{tr(progress)}</p>}
      {finding !== undefined && <p>{tr(cancelled && finding.finding !== 'applied' ? `pr.finding.cancelled.${finding.finding}` : `pr.finding.${finding.finding}`)}</p>}
      {outcome?.kind === 'created' && <p>{tr(outcome.reused ? 'pr.reused' : 'pr.created')} {tr('pr.createdState', { state: tr(`pr.state.${outcome.state ?? 'unread'}`) })}</p>}
      {finding?.finding === 'undeterminable' && <p className="pr-evidence">{finding.evidence}</p>}
    </div>
    {unknown.length > 0 ? <>
      <ul>
        {unknown.map(op => <li key={op.operation_id}>
          <p id={`${uid}-${op.operation_id}`}>{tr(`pr.unknown.${operationText(op.kind)}`)}</p>
          <button type="button" className="primary-button" aria-describedby={`${uid}-${op.operation_id}`} disabled={blocked} onClick={e => reconcile(e.currentTarget, op)}>{tr('pr.check')}</button>
        </li>)}
      </ul>
      {left && !cancelled && <p>{tr(task.state === 'failed' ? 'pr.unknown.beforeRetry' : 'pr.unknown.beforeResume')}</p>}
    </> : view !== null && !left && !completed && !awaiting && open === undefined && !sends(sending) && <>
      {step(view)}
      {phase === 'pr' && view.can_give_up && <ConfirmedCommand label={tr('pr.giveUp')} body={tr('pr.giveUp.body')} confirm={tr('pr.giveUp.confirm')} disabled={blocked}
        onConfirm={button => start(button, { kind: 'give_up', family: 'task' }, async () => { await taskFailPr(id); return undefined; })}/>}
    </>}
    {done !== null && <>
      <p>{tr('pr.done')}</p>
      <PullRequestAddress key={done.url} url={done.url}/>
    </>}
    {sending?.kind === 'create' && work?.preview !== undefined && <PrPreviewText shown={work.preview.shown} region={previewEl}/>}
    {failed !== undefined && <div role="alert" tabIndex={-1} ref={alertEl}>
      <p>{problemText(tr, failed.err, failed.family)}</p>
      {failure !== undefined && <PublishDetails failure={failure}/>}
      {exit !== null && <p>{tr(exit)}</p>}
    </div>}
  </section>;
}

/**
 * Push, pull request and CI of the selected task (P8-4 step 5), the pull request of a completed one, and the operations of
 * a cancelled or failed one whose outcome is unknown. Mounted only while `showsPrPanel`, between the task header and the
 * conversation; it stays mounted during `awaiting_approval`, where a push waits for the approval card below.
 */
export function PrPhasePanel(props: PanelProps) {
  return <Panel key={props.task.task_id} {...props}/>;
}
