import { Fragment, useCallback, useEffect, useRef, useState } from 'react';
import { useT } from '../i18n/context';
import type { MessageKey } from '../i18n/messages';
import {
  APPROVALS_POLL_MS, approvalResolve, approvalReveal, approvalsPending, isKnownRule, looksLikeChipLabel, looksLikeMarker,
  segmentCuts, segmentHides, singleLine, visibleCommand,
  type ApprovalReveal, type ApprovalView, type Decision, type ResolveError, type Segment,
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
  incomplete: 'approval.error.incomplete',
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
 * A locked Approve ({@link ApprovalsView}'s `approveDelayMs`) ignores the click but stays focusable: `disabled`
 * would drop the focus of a keyboard user to the body.
 */
function ApprovalActions({ disabled, approveDisabled, approveLocked, describedBy, onDecide }: {
  disabled: boolean;
  /** Approve only (a card that cannot show everything, or hid something and was not revealed); Deny stays available. */
  approveDisabled: boolean;
  approveLocked: boolean;
  /** Ids of the warnings that apply to approving. */
  describedBy: string | undefined;
  onDecide: (d: Decision) => void;
}) {
  const tr = useT();
  return <div className="approval-actions">
    <button type="button" className="approval-approve" disabled={disabled || approveDisabled} aria-disabled={approveLocked || undefined} aria-describedby={describedBy}
      onClick={() => { if (!approveLocked) onDecide('approve'); }}>{tr('approval.approve')}</button>
    <button type="button" className="approval-deny" disabled={disabled} onClick={() => onDecide('deny')}>{tr('approval.deny')}</button>
  </div>;
}

/** Agent text and the command box keep their own left-to-right direction, isolated from the card (#149 reviews). Inline, so no stylesheet can drop it. */
const ISOLATED = { direction: 'ltr', unicodeBidi: 'isolate' } as const;

type Visible = (text: string) => { text: string; hidden: boolean };
type Shown = { parts: Segment[]; hidden: boolean };

/** Segments with every text made visible by `show`; markers stay markers, text stays text. */
function shownParts(segments: Segment[], show: Visible): Shown {
  let hidden = false;
  const parts = segments.map((s): Segment => {
    if (s.kind !== 'text') return s;
    const v = show(s.text);
    hidden ||= v.hidden;
    return { kind: 'text', text: v.text };
  });
  return { parts, hidden };
}

/**
 * A marker AgentDock wrote (#176 round 2 review): an element of its own with a border, a background and an icon,
 * named for screen readers. The agent's text is only ever a text node, so no text it sends can draw one.
 */
function Marker({ segment }: { segment: Exclude<Segment, { kind: 'text' }> }) {
  const tr = useT();
  const depth = segment.kind === 'redacted' && !segmentHides(segment);
  const cut = segment.kind === 'truncated' || depth;
  let label: string;
  let copy: string;
  if (segment.kind === 'truncated') {
    label = tr('approval.marker.truncated', { count: segment.omitted });
    copy = `[cut: ${segment.omitted} chars]`;
  } else if (depth) {
    label = tr('approval.marker.depth');
    copy = '[cut: nested]';
  } else {
    label = isKnownRule(segment.rule)
      ? tr('approval.marker.redacted', { rule: tr(`approval.marker.rule.${segment.rule}`) })
      : tr('approval.marker.redactedOther');
    copy = `[hidden: ${segment.rule}]`;
  }
  return <span className={`approval-marker approval-marker-${cut ? 'truncated' : 'redacted'}`} role="img" aria-label={label} data-copy={copy}>
    <svg aria-hidden="true" focusable="false" viewBox="0 0 12 12" width="10" height="10">
      {cut
        ? <><circle cx="2" cy="6" r="1.3" fill="currentColor"/><circle cx="6" cy="6" r="1.3" fill="currentColor"/><circle cx="10" cy="6" r="1.3" fill="currentColor"/></>
        : <><path d="M3.5 5V3.5a2.5 2.5 0 0 1 5 0V5" fill="none" stroke="currentColor" strokeWidth="1.4"/><rect x="2" y="5" width="8" height="6" rx="1" fill="currentColor"/></>}
    </svg>
    <span aria-hidden="true">{label}</span>
  </span>;
}

/**
 * Copying from a card that holds a marker (#176 round 3 review, #204 round 1 review): what the browser copies of a
 * chip is not what runs, so the card takes the copy over whenever the selection touches a box that holds a marker,
 * wherever the selection starts (the title, a warning, Ctrl+A). The listener is on the document, in the capture
 * phase: the copy event is dispatched on the element the selection starts in, which may be outside the card.
 * Only a selection that lies inside one such box is written, with each marker as its `data-copy` placeholder
 * (`[hidden: <rule>]`, `[cut: …]`, never the chip's label); any other selection that touches one writes an empty
 * clipboard, because what the browser would copy skips the chip without saying so. {@link ApprovalCard} warns that
 * a copy is not what runs.
 */
export function guardCopy(card: HTMLElement, e: { clipboardData: Pick<DataTransfer, 'setData'> | null; preventDefault: () => void }) {
  const selection = window.getSelection();
  if (selection === null || selection.rangeCount === 0 || selection.isCollapsed || e.clipboardData === null) return;
  const range = selection.getRangeAt(0);
  const touched = [...card.querySelectorAll('pre.approval-command, .approval-locations code')]
    .filter(box => box.querySelector('[data-copy]') !== null && range.intersectsNode(box));
  if (touched.length === 0) return;
  e.preventDefault();
  const [box] = touched;
  if (touched.length !== 1 || box === undefined || !box.contains(range.startContainer) || !box.contains(range.endContainer)) {
    e.clipboardData.setData('text/plain', '');
    return;
  }
  const fragment = range.cloneContents();
  for (const m of [...fragment.querySelectorAll('[data-copy]')]) m.replaceWith(document.createTextNode(m.getAttribute('data-copy') ?? ''));
  e.clipboardData.setData('text/plain', fragment.textContent ?? '');
}

function Parts({ parts }: { parts: Segment[] }) {
  return <>{parts.map((p, i) => p.kind === 'text' ? <Fragment key={i}>{p.text}</Fragment> : <Marker key={i} segment={p}/>)}</>;
}

export type RevealResult = { ok: true; value: ApprovalReveal } | { ok: false; error: ResolveError };

export interface ApprovalCardProps {
  approval: ApprovalView;
  /** Reports its own failures; the card only guards against a second click while it runs. */
  onResolve: (decision: Decision) => Promise<void>;
  /** `approval_reveal` for this card. Without it a card that hid something cannot be approved. */
  onReveal?: () => Promise<RevealResult>;
  resolved?: { outcome: Outcome };
  /** Approve ignores clicks for now; Deny does not. */
  approveLocked?: boolean;
}

/**
 * One pending approval (UX-60): operation class, the full command wrapped (cut only past the
 * backend's bound, and then marked), scope, rule and whether only the user may approve. `title`
 * and `command` come from the agent: they are React text nodes only, never HTML. The command box
 * shows only `command` (CSS `pre-wrap` keeps its line breaks; every other invisible or
 * direction-changing character is shown as `⟨U+XXXX⟩`, #149 review B2). An ACP title is the
 * agent's own, unverified description, on one line in its own box (a quote inside it closes
 * nothing), and never stands in for the command (ADR-0002 PRL-8, #135 review B1). A host-policy
 * title is AgentDock's and its command box holds the operation's target. What AgentDock hid or cut
 * arrives as a marker segment and is drawn by {@link Marker}; text is never parsed into one
 * (#176 round 2 review). Warnings: the card cannot show everything, part of the command or a
 * location redacted, invisible, right-to-left or look-alike characters in the command, the title or
 * a location, text that looks like a marker (shown or original), no command at all, and what the agent
 * reported earlier about a file change whose request shows nothing (#253: its claim, never verified). A card that cannot show everything is only denied (#149 round 3
 * review; the backend refuses otherwise). A card that hid anything is approved only after "Show
 * original" fetched the unredacted input (#149 round 2 review; the backend refuses otherwise): it
 * lives in this component's state only and is gone when the card closes. Deny never waits for a
 * reveal.
 */
export function ApprovalCard({ approval, onResolve, onReveal, resolved, approveLocked = false }: ApprovalCardProps) {
  const tr = useT();
  const remaining = useRemaining(approval.expires_at);
  const [submitting, setSubmitting] = useState(false);
  const busy = useRef(false);
  const revealBusy = useRef(false);
  const expired = remaining !== undefined && remaining <= 0;
  const [original, setOriginal] = useState<ApprovalReveal>();
  const [revealing, setRevealing] = useState(false);
  const [revealError, setRevealError] = useState<ResolveError>();
  const originalRef = useRef<HTMLDivElement>(null);
  const revealedNow = useRef(false);
  const cardRef = useRef<HTMLElement>(null);

  useEffect(() => {
    const onCopy = (e: ClipboardEvent) => { if (cardRef.current !== null) guardCopy(cardRef.current, e); };
    document.addEventListener('copy', onCopy, true);
    return () => document.removeEventListener('copy', onCopy, true);
  }, []);

  const reveal = useCallback(async () => {
    if (onReveal === undefined || revealBusy.current) return;
    revealBusy.current = true;
    setRevealing(true);
    setRevealError(undefined);
    try {
      const result = await onReveal();
      if (result.ok) {
        revealedNow.current = true;
        setOriginal(result.value);
      } else {
        setRevealError(result.error);
      }
    } catch {
      setRevealError('rejected');
    } finally {
      revealBusy.current = false;
      setRevealing(false);
    }
  }, [onReveal]);

  // The original replaces the reveal button, which had the focus: it moves to the original.
  useEffect(() => {
    if (original === undefined || !revealedNow.current) return;
    revealedNow.current = false;
    originalRef.current?.focus();
  }, [original]);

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
  // An agent title is not checked for look-alikes. A host-policy card runs nothing: the PR title in it is a sentence, its other fields are identities.
  const title = singleLine(approval.title, host && 'sentence');
  const commandCheck = host ? 'target' : true;
  const review = approval.agent_review === undefined ? undefined : singleLine(approval.agent_review);
  const command = approval.command === undefined ? undefined : shownParts(approval.command, t => visibleCommand(t, commandCheck));
  const locations = approval.locations.map(l => shownParts(l, t => singleLine(t)));
  const originalCommand = original?.command === undefined ? undefined : visibleCommand(original.command, commandCheck);
  const reported = approval.reported_changes.map(c => ({ ...c, ...shownParts(c.path, t => singleLine(t)) }));
  const originalLocations = (original?.locations ?? []).map(l => singleLine(l));
  const originalReported = (original?.reported ?? []).map(l => singleLine(l));
  // What the segments say is read with what the backend says: either one means the card hid or cut something
  // (#176 round 3 review). A rule this build does not know hides.
  const allSegments = [...(approval.command ?? []), ...approval.locations.flat(), ...approval.reported_changes.flatMap(c => c.path)];
  const hidBySegments = allSegments.some(segmentHides);
  const flagHides = approval.command_redacted || approval.locations_redacted;
  const hidesSomething = flagHides || hidBySegments;
  const needsReveal = hidesSomething && original === undefined;
  // Only U+FFFD tells: the backend shows a reserved character with it and sets the flag without any marker.
  const replacedChars = allSegments.some(s => s.kind === 'text' && s.text.includes('\uFFFD'));
  const reservedOnly = flagHides && !hidBySegments && replacedChars;
  const hasMarker = allSegments.some(s => s.kind !== 'text');
  // The backend sets `incomplete` whenever it cut the command; `command_truncated` alone blocks too, and so does a cut marker.
  const incomplete = approval.incomplete || approval.command_truncated || allSegments.some(segmentCuts);
  const markerLookalike = approval.marker_lookalike ||
    allSegments.some(s => s.kind === 'text' && looksLikeChipLabel(s.text));
  const hiddenChars = [title, command, originalCommand, ...locations, ...originalLocations, ...reported, ...originalReported]
    .some(v => v?.hidden === true);
  const literalMarker = original !== undefined &&
    [original.command ?? '', ...original.locations, ...original.reported].some(looksLikeMarker);
  const warn = (name: string) => `approval-${name}-${approval.approval_id}`;
  // [class suffix, text, shown]; each is also named by the Approve button (aria-describedby).
  const warnings = ([
    ['incomplete', 'approval.incomplete', incomplete],
    ['no-command', host ? 'approval.noTarget' : 'approval.noCommand', command === undefined],
    ['changes-unseen', 'approval.changesUnseen', approval.changes_unseen],
    ['reported-unlisted', 'approval.reported.unlistedWarning', reported.some(c => !c.listed)],
    ['reported-more', 'approval.reported.more', approval.reported_more],
    ['redacted', original === undefined ? 'approval.commandRedacted' : 'approval.revealedNotice', hidesSomething && !reservedOnly],
    ['reserved', original === undefined ? 'approval.commandReserved' : 'approval.revealedNotice', reservedOnly],
    ['hidden-chars', 'approval.commandHiddenChars', hiddenChars],
    ['marker-lookalike', 'approval.markerLookalike', markerLookalike],
    ['literal-marker', 'approval.literalMarker', literalMarker],
    ['copy-note', 'approval.copyNote', hasMarker],
  ] satisfies [string, MessageKey, boolean][]).filter(([, , shown]) => shown);
  const describedBy = warnings.length === 0 ? undefined : warnings.map(([name]) => warn(name)).join(' ');
  const revealedLabel = `approval-revealed-${approval.approval_id}`;
  return <article className="approval-card" ref={cardRef} data-approval-id={approval.approval_id} aria-labelledby={headingId}>
    <h3 id={headingId} tabIndex={-1}>{heading}</h3>
    <p className={host ? 'approval-title approval-title-host' : 'approval-title'}>
      <span className="approval-title-label">{tr(host ? 'approval.hostTitle' : 'approval.agentTitle')}</span>
      {' '}
      <span className="approval-title-text" style={ISOLATED}>{title.text}</span>
    </p>
    {review !== undefined && <p className="approval-title approval-agent-review">
      <span className="approval-title-label">{tr('approval.agentReview')}</span>
      {' '}
      <span className="approval-title-text" style={ISOLATED}>{review.text}</span>
    </p>}
    {command !== undefined && <pre className="approval-command" style={ISOLATED} aria-describedby={describedBy}><Parts parts={command.parts}/></pre>}
    {warnings.map(([name, key]) => <p key={name} id={warn(name)} className={`approval-warning approval-${name}`}
      aria-live={name === 'redacted' || name === 'reserved' ? 'polite' : undefined}>{tr(key)}</p>)}
    {locations.length > 0 && <div className="approval-locations">
      <small>{tr('approval.locations')}</small>
      <ul>{locations.map((location, i) => <li key={i}><code style={ISOLATED}><Parts parts={location.parts}/></code></li>)}</ul>
    </div>}
    {reported.length > 0 && <div className="approval-locations approval-reported">
      <small>{tr('approval.reported')}</small>
      <ul>{reported.map((c, i) => <li key={i}>
        <span>{tr(c.effect === 'not_reported' && approval.reported_more ? 'approval.reported.not_kept' : `approval.reported.${c.effect}`)}</span>{' '}
        <code style={ISOLATED}><Parts parts={c.parts}/></code>
        {!c.listed && <>{' '}<strong>{tr('approval.reported.unlisted')}</strong></>}
      </li>)}</ul>
    </div>}
    {needsReveal && <p className="approval-reveal-row">
      <button type="button" className="approval-reveal" disabled={revealing || submitting || onReveal === undefined}
        aria-describedby={warn(reservedOnly ? 'reserved' : 'redacted')} onClick={() => { void reveal(); }}>
        {revealing ? tr('approval.revealing') : tr('approval.reveal')}
      </button>
      {revealError !== undefined && <span className="approval-reveal-error" role="status">{tr(ERROR_LINES[revealError])}</span>}
    </p>}
    {original !== undefined && <div className="approval-original" ref={originalRef} tabIndex={-1} role="region" aria-labelledby={revealedLabel}>
      <small id={revealedLabel}>{tr('approval.revealed')}</small>
      {originalCommand !== undefined && <pre className="approval-command approval-original-command" style={ISOLATED}>{originalCommand.text}</pre>}
      {originalLocations.length > 0 && <ul>{originalLocations.map((location, i) => <li key={`${i}-${location.text}`}><code style={ISOLATED}>{location.text}</code></li>)}</ul>}
      {originalReported.length > 0 && <>
        <small>{tr('approval.reported')}</small>
        <ul className="approval-original-reported">{originalReported.map((path, i) => <li key={`${i}-${path.text}`}><code style={ISOLATED}>{path.text}</code></li>)}</ul>
      </>}
    </div>}
    <p className="approval-meta">
      <span>{tr('approval.scopeOnce')}</span>
      <span>{tr(`approval.rule.${approval.policy_hint}`)}</span>
      {remaining !== undefined && <span>{expired ? tr('approval.expired') : tr('approval.remaining', { time: clock(remaining) })}</span>}
    </p>
    {approval.user_only && <p className="approval-user-only">{tr('approval.userOnly')}</p>}
    <ApprovalActions disabled={submitting || expired} approveDisabled={incomplete || needsReveal} approveLocked={approveLocked} describedBy={describedBy} onDecide={d => { void decide(d); }}/>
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
 * decision with the fingerprint the card showed. Only the newest result line is kept. Without a task it renders
 * nothing and calls no IPC.
 *
 * `approveDelayMs`: every time the set of pending cards changes, no card can be approved for this long. A new card, or
 * the next one after a decision, can land under a click that was meant for another card, and the fingerprint cannot
 * tell: it is the one of the card that was hit. Only against a misclick; the permission is the backend's.
 */
export function ApprovalsView({ taskId, taskName, approveDelayMs = 0 }: { taskId: string | undefined; taskName?: string; approveDelayMs?: number }) {
  const tr = useT();
  const [items, setItems] = useState<ApprovalView[]>([]);
  const [done, setDone] = useState<{ approval: ApprovalView; outcome: Outcome }[]>([]);
  const [notice, setNotice] = useState<Notice>();
  const [announcement, setAnnouncement] = useState('');
  const [offscreen, setOffscreen] = useState<ReadonlySet<string>>(() => new Set());
  const [unlockedKey, setUnlockedKey] = useState<string>();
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
  // Compared while rendering, so the render that moves the cards already locks them.
  const approveLocked = approveDelayMs > 0 && unlockedKey !== pendingKey;
  useEffect(() => {
    setUnlockedKey(undefined);
    if (approveDelayMs <= 0 || pendingKey === '') return;
    const timer = setTimeout(() => setUnlockedKey(pendingKey), approveDelayMs);
    return () => clearTimeout(timer);
  }, [approveDelayMs, pendingKey]);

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
    {pending.map(a => <ApprovalCard key={a.approval_id} approval={a} approveLocked={approveLocked} onResolve={d => resolve(a, d)}
      onReveal={() => approvalReveal(taskId, a.approval_id)}/>)}
    {done.slice(-1).map(d => <ApprovalCard key={d.approval.approval_id} approval={d.approval} resolved={{ outcome: d.outcome }} onResolve={async () => undefined}/>)}
  </section>;
}
