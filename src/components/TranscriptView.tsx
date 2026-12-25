import { memo, useCallback, useEffect, useLayoutEffect, useRef, useState } from 'react';
import { useStoreChanges } from '../hooks/useStoreChanges';
import { useT } from '../i18n/context';
import type { MessageKey } from '../i18n/messages';
import {
  MAX_PAGE_EVENTS, TRANSCRIPT_ERROR_CODES, transcriptErrorKey, transcriptPage,
  type TranscriptErrorCode, type TranscriptItem,
} from '../ipc/transcript';
import {
  appendPage, closingPromptSeq, fromLatest, latestPlanSeq, prependPage, sentPromptSeqs, setDelivery, type TranscriptState,
} from '../lib/transcriptState';

/** Sent prompts whose delivery is re-read per pass, after the ones already settled against this `lastSeq` are skipped. */
const DELIVERY_REFRESH_MAX = 3;
/** The same prompt is read again at most this often. */
export const DELIVERY_REFRESH_MS = 1000;
const NEAR_BOTTOM_PX = 48;

interface Run {
  alive: boolean;
  version: number;
  busy: boolean;
  dirty: boolean;
  loadingEarlier: boolean;
  state: TranscriptState | null;
  /** Prompt seq → the `lastSeq` its delivery was last settled against; it cannot change before `lastSeq` moves. */
  checked: Map<number, number>;
  /** Prompt seq → when it was last read again. */
  readAt: Map<number, number>;
  timer?: ReturnType<typeof setTimeout>;
  /** When a failed read of a prompt (or a waiting one) is tried again. */
  retryIn: number;
  wake: () => void;
}

export type Failure = { code?: TranscriptErrorCode; message: string };

export function failureOf(err: unknown): Failure {
  const code = (err as { code?: unknown } | null)?.code;
  const known = TRANSCRIPT_ERROR_CODES.find(c => c === code);
  if (known) return { code: known, message: '' };
  return { message: err instanceof Error ? err.message : String((err as { message?: unknown } | null)?.message ?? err) };
}

export function formatBytes(bytes: number): string {
  if (bytes < 1024) return `${bytes} B`;
  const round = (n: number) => String(Math.round(n * 10) / 10);
  return bytes < 1024 * 1024 ? `${round(bytes / 1024)} KiB` : `${round(bytes / 1024 / 1024)} MiB`;
}

export function failureText(tr: (key: MessageKey) => string, failure: Failure): string {
  return failure.code ? tr(transcriptErrorKey(failure.code)) : failure.message;
}

const TOOL_KINDS = ['read', 'edit', 'delete', 'move', 'search', 'execute', 'think', 'fetch', 'switch_mode', 'other'] as const;
const ORIGINS = ['orchestrator', 'handoff'] as const;

const TOOL_STATUS_KEYS: Record<string, MessageKey> = {
  pending: 'transcript.tool.status.pending',
  in_progress: 'transcript.tool.status.in_progress',
  completed: 'transcript.tool.status.completed',
  failed: 'transcript.tool.status.failed',
};

/** Text only: nothing from the agent is ever parsed as markup. */
const ItemView = memo(function ItemView({ item, planSeq }: { item: TranscriptItem; planSeq: number | undefined }) {
  const tr = useT();
  const compacted = <span className="transcript-compacted">{tr('transcript.compacted')}</span>;
  switch (item.kind) {
    case 'user_prompt':
      return <div className="transcript-item transcript-user" data-seq={item.seq}>
        <div className="transcript-meta">{item.origin === 'user' ? tr('transcript.you') : (ORIGINS as readonly string[]).includes(item.origin) ? tr(`transcript.origin.${item.origin as typeof ORIGINS[number]}`) : tr('transcript.unknown', { value: item.origin })}</div>
        <p className="transcript-text">{item.text === '' ? compacted : item.text}</p>
        <div className={`transcript-delivery transcript-delivery-${item.delivery}`}>{tr(`transcript.delivery.${item.delivery}`)}</div>
      </div>;
    case 'agent_text': {
      const body = <p className="transcript-text">{item.text === '' ? compacted : item.text}</p>;
      if (item.channel === 'agent_thought') {
        return <details className="transcript-item transcript-thought" data-seq={item.first_seq}>
          <summary>{tr('transcript.thought')}</summary>{body}
        </details>;
      }
      return <div className="transcript-item transcript-agent" data-seq={item.first_seq}>
        <div className="transcript-meta">{item.channel === 'agent_message' ? tr('transcript.agent') : tr('transcript.echo')}</div>
        {body}
      </div>;
    }
    case 'tool_call': {
      const statusKey = TOOL_STATUS_KEYS[item.status];
      return <div className="transcript-item transcript-tool" data-seq={item.seq}>
        <div className="transcript-meta">
          {tr('transcript.tool')}{item.tool_kind ? ` · ${(TOOL_KINDS as readonly string[]).includes(item.tool_kind) ? tr(`transcript.toolKind.${item.tool_kind as typeof TOOL_KINDS[number]}`) : tr('transcript.unknown', { value: item.tool_kind })}` : ''} · {statusKey ? tr(statusKey) : tr('transcript.unknown', { value: item.status })}
        </div>
        <p className="transcript-text">{item.title ?? item.tool_call_id}</p>
        {item.locations.length > 0 && <ul className="transcript-locations">{item.locations.map(l => <li key={l}>{l}</li>)}</ul>}
        {item.artifacts.map(a => <div key={`${a.sha256}:${a.bytes}`} className="transcript-artifact">{tr('transcript.output', { size: formatBytes(a.bytes) })}</div>)}
      </div>;
    }
    case 'plan':
      if (item.seq !== planSeq) return null;
      return <div className="transcript-item transcript-plan" data-seq={item.seq}>
        <div className="transcript-meta">{tr('transcript.plan')}</div>
        <ol>{item.entries.map((entry, i) => <li key={i}>{entry}</li>)}</ol>
      </div>;
    case 'notice':
      return <div className="transcript-item transcript-notice" data-seq={item.seq}>
        <span>{tr(`transcript.notice.${item.code}`)}</span>{item.text !== '' && <span className="transcript-detail"> {item.text}</span>}
      </div>;
    default:
      return <div className="transcript-item transcript-approval" data-seq={item.seq} title={item.approval_id}>{tr('transcript.approval')}</div>;
  }
});

/**
 * The conversation of one session, newest at the bottom. `sessionId` is the only input; a result
 * that belongs to an earlier `sessionId` is dropped (`Run.alive`). `onRendered` gets what is on
 * screen: null until the first page is rendered and after unmounting; `ended`: the end of the
 * session is part of it.
 */
export function TranscriptView({ sessionId, onRendered }: { sessionId: string; onRendered?: (shown: { sessionId: string; ended: boolean } | null) => void }) {
  const tr = useT();
  const { version } = useStoreChanges();
  const [state, setState] = useState<TranscriptState | null>(null);
  const [failure, setFailure] = useState<Failure>();
  const [loadingEarlier, setLoadingEarlier] = useState(false);
  const run = useRef<Run | null>(null);
  const box = useRef<HTMLDivElement>(null);
  const stick = useRef(true);
  const heightBefore = useRef<number | null>(null);
  const earlierButton = useRef<HTMLButtonElement>(null);
  const focusAfterEarlier = useRef(false);

  const publish = (r: Run) => { if (r.alive && r.state) setState(r.state); };

  const sync = useCallback(async (r: Run) => {
    try {
      if (!r.state) {
        const page = await transcriptPage(sessionId, {}, MAX_PAGE_EVENTS);
        if (!r.alive) return;
        r.state = fromLatest(page);
        for (const item of page.items) if (item.kind === 'user_prompt' && item.delivery === 'sent') r.checked.set(item.seq, page.last_seq);
        publish(r);
      } else {
        for (;;) {
          const after = r.state.lastSeq;
          const page = await transcriptPage(sessionId, { afterSeq: after }, MAX_PAGE_EVENTS);
          if (!r.alive) return;
          r.state = appendPage(r.state, page);
          for (const item of page.items) if (item.kind === 'user_prompt' && item.delivery === 'sent') r.checked.set(item.seq, page.last_seq);
          publish(r);
          if (page.last_seq <= after) break;
        }
        let read = false;
        const settled = r.state;
        const stale = sentPromptSeqs(settled).filter(seq => {
          const done = r.checked.get(seq) ?? -1;
          const closing = closingPromptSeq(settled, seq);
          return settled.lastSeq > done && !(closing !== undefined && done >= closing);
        });
        let nextWait = Infinity;
        r.retryIn = Infinity;
        for (const seq of stale.slice(0, DELIVERY_REFRESH_MAX)) {
          const known = r.state.lastSeq;
          const wait = (r.readAt.get(seq) ?? -Infinity) + DELIVERY_REFRESH_MS - Date.now();
          if (wait > 0) {
            nextWait = Math.min(nextWait, wait);
            continue;
          }
          r.retryIn = Math.min(nextWait, DELIVERY_REFRESH_MS);
          read = true;
          r.readAt.set(seq, Date.now());
          const page = await transcriptPage(sessionId, { afterSeq: seq - 1 }, MAX_PAGE_EVENTS);
          if (!r.alive) return;
          r.checked.set(seq, known);
          const prompt = page.items.find(item => item.kind === 'user_prompt' && item.seq === seq);
          if (prompt?.kind === 'user_prompt' && r.state) {
            r.state = setDelivery(r.state, seq, prompt.delivery);
            publish(r);
          }
        }
        if (nextWait < Infinity) {
          clearTimeout(r.timer);
          r.timer = setTimeout(() => { if (r.alive) r.wake(); }, nextWait);
        }
        r.retryIn = Infinity;
        if (read && stale.length > DELIVERY_REFRESH_MAX) r.dirty = true;
      }
      if (r.alive) setFailure(undefined);
    } catch (err) {
      if (r.alive) setFailure(failureOf(err));
      if (r.alive && r.retryIn < Infinity) {
        clearTimeout(r.timer);
        r.timer = setTimeout(() => { if (r.alive) r.wake(); }, r.retryIn);
      }
      r.retryIn = Infinity;
    }
  }, [sessionId]);

  const kick = useCallback(async (r: Run) => {
    if (r.busy) { r.dirty = true; return; }
    r.busy = true;
    do {
      r.dirty = false;
      await sync(r);
    } while (r.dirty && r.alive);
    r.busy = false;
  }, [sync]);

  useEffect(() => {
    const r: Run = { alive: true, version, busy: false, dirty: false, loadingEarlier: false, state: null, checked: new Map(), readAt: new Map(), retryIn: Infinity, wake: () => undefined };
    r.wake = () => { void kick(r); };
    run.current = r;
    stick.current = true;
    setState(null);
    setFailure(undefined);
    setLoadingEarlier(false);
    void kick(r);
    return () => { r.alive = false; clearTimeout(r.timer); };
    // `version` is read once, for the run's baseline; the next effect reacts to its changes.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [sessionId, kick]);

  useEffect(() => {
    const r = run.current;
    if (!r || r.version === version) return;
    r.version = version;
    void kick(r);
  }, [version, kick]);

  const loadEarlier = async () => {
    const r = run.current;
    if (!r?.state || !r.state.hasEarlier || r.loadingEarlier) return;
    const before = r.state.firstSeq;
    r.loadingEarlier = true;
    setLoadingEarlier(true);
    try {
      const page = await transcriptPage(sessionId, { beforeSeq: before }, MAX_PAGE_EVENTS);
      if (!r.alive) return;
      if (r.state) {
        heightBefore.current = box.current?.scrollHeight ?? null;
        focusAfterEarlier.current = true;
        r.state = prependPage(r.state, page);
        publish(r);
      }
      setFailure(undefined);
    } catch (err) {
      if (r.alive) setFailure(failureOf(err));
    } finally {
      r.loadingEarlier = false;
      if (r.alive) setLoadingEarlier(false);
    }
  };

  useLayoutEffect(() => {
    const el = box.current;
    if (!el) return;
    if (heightBefore.current !== null) {
      el.scrollTop += el.scrollHeight - heightBefore.current;
      heightBefore.current = null;
    } else if (stick.current) {
      el.scrollTop = el.scrollHeight;
    }
  }, [state]);

  useEffect(() => {
    if (!focusAfterEarlier.current || loadingEarlier) return;
    focusAfterEarlier.current = false;
    if (!earlierButton.current) box.current?.focus();
  }, [state, loadingEarlier]);

  const rendered = state !== null;
  const ended = state?.items.some(i => i.kind === 'notice' && (i.code === 'session_closed' || i.code === 'session_failed')) ?? false;
  const report = useRef(onRendered);
  report.current = onRendered;
  useEffect(() => {
    if (!rendered) return;
    report.current?.({ sessionId, ended });
    return () => report.current?.(null);
  }, [sessionId, rendered, ended]);

  const planSeq = state ? latestPlanSeq(state.items) : undefined;
  return <section className="transcript">
    {failure && <div className="transcript-error" role="alert">
      <span>{failureText(tr, failure)}</span>
      <button type="button" onClick={() => { const r = run.current; if (r) void kick(r); }}>{tr('transcript.retry')}</button>
    </div>}
    <div
      ref={box}
      className="transcript-scroll"
      role="log"
      aria-live="polite"
      aria-label={tr('transcript.label')}
      tabIndex={0}
      onScroll={event => {
        const el = event.currentTarget;
        stick.current = el.scrollHeight - el.scrollTop - el.clientHeight < NEAR_BOTTOM_PX;
      }}
    >
      {state === null ? (failure ? null : <p className="transcript-status">{tr('transcript.loading')}</p>) : <>
        {state.hasEarlier && <button ref={earlierButton} type="button" className="transcript-earlier" aria-disabled={loadingEarlier} onClick={() => void loadEarlier()}>
          {tr(loadingEarlier ? 'transcript.loadingEarlier' : 'transcript.loadEarlier')}
        </button>}
        {state.items.length === 0 && !state.hasEarlier && <p className="transcript-status">{tr('transcript.empty')}</p>}
        {state.items.map(item => <ItemView key={`${item.kind}:${item.kind === 'agent_text' ? item.first_seq : item.seq}`} item={item} planSeq={planSeq}/>)}
      </>}
    </div>
  </section>;
}
