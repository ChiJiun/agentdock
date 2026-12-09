import { useCallback, useEffect, useRef, useState } from 'react';
import { useT } from '../i18n/context';
import type { MessageKey } from '../i18n/messages';
import {
  APPROVALS_POLL_MS, approvalResolve, approvalReveal, approvalsPending, singleLine, visibleCommand,
  type ApprovalReveal, type ApprovalView, type Decision, type ResolveError,
} from '../ipc/approvals';
import type { ApprovalState } from '../ipc/contract';
import { ipcErrorCode } from '../ipc/trust';
import { ApprovalBanner } from './ApprovalBanner';

type Outcome = Exclude<ApprovalState, 'pending'>;

/**
 * The one line a resolved card collapses to, chosen from the outcome (P4-5a adds the `refusal`
 * marker of a `cancelled` resolution here). A new `ApprovalState` fails `npm run typecheck`
 * until it has a line.
 */
const RESOLVED_LINES: Record<Outcome, MessageKey> = {
  approved: 'approval.result.approved',
  denied: 'approval.result.denied',
  expired: 'approval.result.expired',
  cancelled: 'approval.result.cancelled',
  invalidated: 'approval.result.invalidated',
  answered: 'approval.result.answered',
};

export function resolvedLineKey(outcome: Outcome): MessageKey {
  return RESOLVED_LINES[outcome];
}

/** A new `ResolveError` fails `npm run typecheck` until it has a message. */
const ERROR_LINES: Record<ResolveError, MessageKey> = {
  not_found: 'approval.error.not_found',
  not_pending: 'approval.error.not_pending',
  expired: 'approval.error.expired',
  wrong_task: 'approval.error.wrong_task',
  fingerprint_mismatch: 'approval.error.fingerprint_mismatch',
  reveal_required: 'approval.error.reveal_required',
  rejected: 'approval.error.rejected',
};

function clock(ms: number): string {
  const total = Math.max(0, Math.floor(ms / 1000));
  return `${Math.floor(total / 60)}:${String(total % 60).padStart(2, '0')}`;
}

/** Remaining milliseconds, re-read every second; `undefined` when the approval never expires. */
function useRemaining(expiresAt: string | undefined): number | undefined {
  const [now, setNow] = useState(() => Date.now());
  const deadline = expiresAt === undefined ? Number.NaN : Date.parse(expiresAt);
  const known = Number.isFinite(deadline);
  const expired = known && deadline - now <= 0;
  useEffect(() => {
    if (!known || expired) return;
    setNow(Date.now());
    const timer = setInterval(() => setNow(Date.now()), 1000);
    return () => clearInterval(timer);
  }, [known, expired, deadline]);
  return known ? deadline - now : undefined;
}

/**
 * The button row is its own element so P4-5a can swap it for one button per agent option
 * (`ApprovalOptions`); host-policy approvals keep these two. Buttons are plain `<button>`s: Tab and
 * Enter/Space work as for any button, and nothing here (or in the card) listens for keys (UX-61).
 */
function ApprovalActions({ disabled, approveDisabled, describedBy, onDecide }: {
  disabled: boolean;
  /** Approve only (a card that hid something and was not revealed); Deny stays available. */
  approveDisabled: boolean;
  /** Ids of the warnings that apply to approving. */
  describedBy: string | undefined;
  onDecide: (d: Decision) => void;
}) {
  const tr = useT();
  return <div className="approval-actions">
    <button type="button" className="approval-approve" disabled={disabled || approveDisabled} aria-describedby={describedBy} onClick={() => onDecide('approve')}>{tr('approval.approve')}</button>
    <button type="button" className="approval-deny" disabled={disabled} onClick={() => onDecide('deny')}>{tr('approval.deny')}</button>
  </div>;
}

/** Agent text and the command box keep their own left-to-right direction, isolated from the card (#149 reviews). Inline, so no stylesheet can drop it. */
const ISOLATED = { direction: 'ltr', unicodeBidi: 'isolate' } as const;

export type RevealResult = { ok: true; value: ApprovalReveal } | { ok: false; error: ResolveError };

export interface ApprovalCardProps {
  approval: ApprovalView;
  /** Reports its own failures; the card only guards against a second click while it runs. */
  onResolve: (decision: Decision) => Promise<void>;
  /** `approval_reveal` for this card. Without it a card that hid something cannot be approved. */
  onReveal?: () => Promise<RevealResult>;
  resolved?: { outcome: Outcome };
}

/**
 * One pending approval (UX-60): operation class, the full command wrapped (cut only past the
 * backend's bound, and then marked), scope, rule and whether only the user may approve. `title`
 * and `command` come from the agent: they are React text nodes only, never HTML. The command box
 * shows only `command` (CSS `pre-wrap` keeps its line breaks; every other invisible or
 * direction-changing character is shown as `⟨U+XXXX⟩`, #149 review B2). An ACP title is the
 * agent's own, unverified description, on one line in its own box (a quote inside it closes
 * nothing), and never stands in for the command (ADR-0002 PRL-8, #135 review B1). A host-policy
 * title is AgentDock's and its command box holds the operation's target. Warnings: part of the
 * command or a location redacted, invisible or right-to-left characters, cut at the bound, no
 * command at all. A card that hid anything is approved only after "Show original" fetched the
 * unredacted input (#149 round 2 review; the backend refuses otherwise): it lives in this
 * component's state only and is gone when the card closes.
 */
export function ApprovalCard({ approval, onResolve, onReveal, resolved }: ApprovalCardProps) {
  const tr = useT();
  const remaining = useRemaining(approval.expires_at);
  const [submitting, setSubmitting] = useState(false);
  const busy = useRef(false);
  const expired = remaining !== undefined && remaining <= 0;
  const [original, setOriginal] = useState<ApprovalReveal>();
  const [revealing, setRevealing] = useState(false);
  const [revealError, setRevealError] = useState<ResolveError>();

  const reveal = useCallback(async () => {
    if (onReveal === undefined || busy.current) return;
    busy.current = true;
    setRevealing(true);
    setRevealError(undefined);
    try {
      const result = await onReveal();
      if (result.ok) setOriginal(result.value); else setRevealError(result.error);
    } catch {
      setRevealError('rejected');
    } finally {
      busy.current = false;
      setRevealing(false);
    }
  }, [onReveal]);

  const decide = useCallback(async (decision: Decision) => {
    if (busy.current) return;
    busy.current = true;
    setSubmitting(true);
    try {
      await onResolve(decision);
    } finally {
      busy.current = false;
      setSubmitting(false);
    }
  }, [onResolve]);

  if (resolved) {
    return <article className="approval-card approval-card-resolved" data-approval-id={approval.approval_id}>
      <p className="approval-resolved">{tr(resolvedLineKey(resolved.outcome))}</p>
    </article>;
  }

  const headingId = `approval-heading-${approval.approval_id}`;
  const heading = approval.classified_kind === undefined
    ? tr('approval.kind.none') : tr(`approval.kind.${approval.classified_kind}`);
  const host = approval.source === 'host_policy';
  const title = singleLine(approval.title);
  const command = approval.command === undefined ? undefined : visibleCommand(approval.command);
  const originalCommand = original?.command === undefined ? undefined : visibleCommand(original.command);
  const hidesSomething = approval.command_redacted || approval.locations_redacted;
  const needsReveal = hidesSomething && original === undefined;
  const warn = (name: string) => `approval-${name}-${approval.approval_id}`;
  // [class suffix, text, shown]; each is also named by the Approve button (aria-describedby).
  const warnings = ([
    ['no-command', 'approval.noCommand', command === undefined],
    ['redacted', 'approval.commandRedacted', hidesSomething],
    ['hidden-chars', 'approval.commandHiddenChars', Boolean(command?.hidden || originalCommand?.hidden)],
    ['truncated', 'approval.commandTruncated', command !== undefined && approval.command_truncated],
  ] satisfies [string, MessageKey, boolean][]).filter(([, , shown]) => shown);
  const describedBy = warnings.length === 0 ? undefined : warnings.map(([name]) => warn(name)).join(' ');
  return <article className="approval-card" data-approval-id={approval.approval_id} aria-labelledby={headingId}>
    <h3 id={headingId} tabIndex={-1}>{heading}</h3>
    <p className={host ? 'approval-title approval-title-host' : 'approval-title'}>
      <span className="approval-title-label">{tr(host ? 'approval.hostTitle' : 'approval.agentTitle')}</span>
      {' '}
      <span className="approval-title-text" style={ISOLATED}>{title}</span>
    </p>
    {command !== undefined && <pre className="approval-command" style={ISOLATED} aria-describedby={describedBy}>{command.text}</pre>}
    {warnings.map(([name, key]) => <p key={name} id={warn(name)} className={`approval-warning approval-${name}`}>{tr(key)}</p>)}
    {approval.locations.length > 0 && <div className="approval-locations">
      <small>{tr('approval.locations')}</small>
      <ul>{approval.locations.map((location, i) => <li key={`${i}-${location}`}><code style={ISOLATED}>{singleLine(location)}</code></li>)}</ul>
    </div>}
    {needsReveal && <p className="approval-reveal-row">
      <button type="button" className="approval-reveal" disabled={revealing || onReveal === undefined} onClick={() => { void reveal(); }}>
        {revealing ? tr('approval.revealing') : tr('approval.reveal')}
      </button>
      {revealError !== undefined && <span className="approval-reveal-error" role="status">{tr(ERROR_LINES[revealError])}</span>}
    </p>}
    {original !== undefined && <div className="approval-original">
      <small>{tr('approval.revealed')}</small>
      {originalCommand !== undefined && <pre className="approval-command approval-original-command" style={ISOLATED}>{originalCommand.text}</pre>}
      {original.locations.length > 0 && <ul>{original.locations.map((location, i) => <li key={`${i}-${location}`}><code style={ISOLATED}>{singleLine(location)}</code></li>)}</ul>}
    </div>}
    <p className="approval-meta">
      <span>{tr('approval.scopeOnce')}</span>
      <span>{tr(`approval.rule.${approval.policy_hint}`)}</span>
      {remaining !== undefined && <span>{expired ? tr('approval.expired') : tr('approval.remaining', { time: clock(remaining) })}</span>}
    </p>
    {approval.user_only && <p className="approval-user-only">{tr('approval.userOnly')}</p>}
    <ApprovalActions disabled={submitting || expired} approveDisabled={needsReveal} describedBy={describedBy} onDecide={d => { void decide(d); }}/>
  </article>;
}

type Notice = { key: MessageKey; vars?: Record<string, string> };

/**
 * A new approval's announcement first empties the assertive region and writes the text this
 * much later: the same text as the last announcement is still a change, so a screen reader
 * announces it again (UX-52, #135 review B2).
 */
export const ANNOUNCE_DELAY_MS = 100;

/**
 * A task's pending approvals (P4-4 §5): polls `approvals_pending` every {@link APPROVALS_POLL_MS}
 * (P8-2 replaces this with event subscription), announces a newly appeared approval once through
 * the assertive region, shows the sticky banner while a card is off screen, and sends each
 * decision with the fingerprint the card showed. Without a task it renders nothing and calls no IPC.
 */
export function ApprovalsView({ taskId, taskName }: { taskId: string | undefined; taskName?: string }) {
  const tr = useT();
  const [items, setItems] = useState<ApprovalView[]>([]);
  const [done, setDone] = useState<{ approval: ApprovalView; outcome: Outcome }[]>([]);
  const [notice, setNotice] = useState<Notice>();
  const [announcement, setAnnouncement] = useState('');
  const [offscreen, setOffscreen] = useState<ReadonlySet<string>>(() => new Set());
  const rootRef = useRef<HTMLElement>(null);
  const seen = useRef<ReadonlySet<string>>(new Set());
  const seq = useRef({ started: 0, applied: 0 });
  const active = useRef<string | undefined>(undefined);
  const announceTimer = useRef<ReturnType<typeof setTimeout> | undefined>(undefined);
  const nameRef = useRef(taskName);
  nameRef.current = taskName;
  const label = useRef(tr);
  label.current = tr;

  /** Reads the list; an answer older than one already applied, or for another task, is dropped. */
  const load = useCallback(async (task: string) => {
    const id = ++seq.current.started;
    let list: ApprovalView[];
    try {
      list = await approvalsPending(task);
    } catch {
      return; // a failed poll keeps the last list; the next poll retries
    }
    if (active.current !== task || id < seq.current.applied) return;
    seq.current.applied = id;
    const fresh = list.filter(a => !seen.current.has(a.approval_id));
    seen.current = new Set(list.map(a => a.approval_id));
    setItems(list);
    if (fresh.length > 0) {
      const name = nameRef.current ?? label.current('approval.thisTask');
      const text = list.length > 1
        ? label.current('approval.announceCount', { task: name, count: list.length })
        : label.current('approval.announce', { task: name });
      if (announceTimer.current !== undefined) clearTimeout(announceTimer.current);
      setAnnouncement('');
      // Scheduled only while `task` is shown (checked above); leaving it clears the timer.
      announceTimer.current = setTimeout(() => {
        announceTimer.current = undefined;
        setAnnouncement(text);
      }, ANNOUNCE_DELAY_MS);
    }
  }, []);

  useEffect(() => {
    active.current = taskId;
    seen.current = new Set();
    seq.current = { started: 0, applied: 0 };
    setItems([]); setDone([]); setNotice(undefined); setAnnouncement(''); setOffscreen(new Set());
    if (taskId === undefined) return;
    let alive = true;
    let timer: ReturnType<typeof setTimeout> | undefined;
    const poll = () => {
      void load(taskId).finally(() => { if (alive) timer = setTimeout(poll, APPROVALS_POLL_MS); });
    };
    poll();
    return () => {
      alive = false;
      active.current = undefined;
      if (timer !== undefined) clearTimeout(timer);
      if (announceTimer.current !== undefined) clearTimeout(announceTimer.current);
      announceTimer.current = undefined;
    };
  }, [taskId, load]);

  const doneIds = new Set(done.map(d => d.approval.approval_id));
  const pending = items.filter(a => !doneIds.has(a.approval_id));
  const pendingKey = pending.map(a => a.approval_id).join(',');

  // Which pending cards are off screen. Without IntersectionObserver the banner stays visible.
  const observable = typeof IntersectionObserver !== 'undefined';
  useEffect(() => {
    setOffscreen(new Set());
    const root = rootRef.current;
    if (!observable || !root || pendingKey === '') return;
    const observer = new IntersectionObserver(entries => {
      setOffscreen(old => {
        const next = new Set(old);
        for (const entry of entries) {
          const id = (entry.target as HTMLElement).dataset.approvalId;
          if (id === undefined) continue;
          if (entry.isIntersecting) next.delete(id); else next.add(id);
        }
        return next;
      });
    });
    for (const card of root.querySelectorAll('article[data-approval-id]:not(.approval-card-resolved)')) observer.observe(card);
    return () => observer.disconnect();
  }, [observable, pendingKey]);

  /** Focus goes to the card heading, never to a button (UX-54). */
  function show() {
    const root = rootRef.current;
    if (!root) return;
    const target = pending.find(a => offscreen.has(a.approval_id)) ?? pending[0];
    if (!target) return;
    const card = [...root.querySelectorAll<HTMLElement>('article[data-approval-id]')]
      .find(el => el.dataset.approvalId === target.approval_id);
    if (typeof card?.scrollIntoView === 'function') card.scrollIntoView({ block: 'center' });
    card?.querySelector<HTMLElement>('h3')?.focus();
  }

  async function resolve(approval: ApprovalView, decision: Decision) {
    if (taskId === undefined) return;
    setNotice(undefined);
    try {
      const result = await approvalResolve(taskId, approval.approval_id, decision, approval.operation_fingerprint);
      if (active.current !== taskId) return;
      if (result.ok) {
        setDone(old => [...old, { approval, outcome: decision === 'approve' ? 'approved' : 'denied' }]);
      } else {
        setNotice({ key: ERROR_LINES[result.error] });
      }
    } catch (err) {
      const code = ipcErrorCode(err);
      const message = typeof err === 'object' && err !== null && typeof (err as { message?: unknown }).message === 'string'
        ? (err as { message: string }).message : String(err);
      if (active.current === taskId) setNotice({ key: 'approval.error.unknown', vars: { message: code ?? message } });
    }
    // Whatever happened, show what the backend says is pending now.
    await load(taskId);
  }

  if (taskId === undefined) return null;
  return <section className="approvals" ref={rootRef} aria-label={tr('approval.list')}>
    <ApprovalBanner
      count={pending.length}
      summary={tr('approval.banner', { count: pending.length })}
      announcement={announcement}
      visible={!observable || offscreen.size > 0}
      onShow={show}/>
    {notice && <p className="approval-notice" role="status">{tr(notice.key, notice.vars)}</p>}
    {pending.map(a => <ApprovalCard key={a.approval_id} approval={a} onResolve={d => resolve(a, d)}
      onReveal={() => approvalReveal(taskId, a.approval_id)}/>)}
    {done.map(d => <ApprovalCard key={d.approval.approval_id} approval={d.approval} resolved={{ outcome: d.outcome }} onResolve={async () => undefined}/>)}
  </section>;
}
