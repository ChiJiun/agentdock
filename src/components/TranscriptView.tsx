import { useCallback, useEffect, useLayoutEffect, useRef, useState } from 'react';
import { useStoreChanges } from '../hooks/useStoreChanges';
import { useT } from '../i18n/context';
import type { MessageKey } from '../i18n/messages';
import {
  MAX_PAGE_EVENTS, TRANSCRIPT_ERROR_CODES, transcriptErrorKey, transcriptPage,
  type TranscriptErrorCode, type TranscriptItem,
} from '../ipc/transcript';
import {
  appendPage, fromLatest, latestPlanSeq, prependPage, sentPromptSeqs, setDelivery, type TranscriptState,
} from '../lib/transcriptState';

/** Sent prompts whose delivery is re-read per pass; the others keep their last value until they are newer. */
const DELIVERY_REFRESH_MAX = 3;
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
}

type Failure = { code?: TranscriptErrorCode; message: string };

function failureOf(err: unknown): Failure {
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

const TOOL_STATUS_KEYS: Record<string, MessageKey> = {
  pending: 'transcript.tool.status.pending',
  in_progress: 'transcript.tool.status.in_progress',
  completed: 'transcript.tool.status.completed',
  failed: 'transcript.tool.status.failed',
};

/** Text only: nothing from the agent is ever parsed as markup. */
function ItemView({ item, planSeq }: { item: TranscriptItem; planSeq: number | undefined }) {
  const tr = useT();
  const compacted = <span className="transcript-compacted">{tr('transcript.compacted')}</span>;
  switch (item.kind) {
    case 'user_prompt':
      return <div className="transcript-item transcript-user" data-seq={item.seq}>
        <div className="transcript-meta">{item.origin === 'user' ? tr('transcript.you') : item.origin}</div>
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
          {tr('transcript.tool')}{item.tool_kind ? ` · ${item.tool_kind}` : ''} · {statusKey ? tr(statusKey) : item.status}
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
}

/**
 * The conversation of one session, newest at the bottom. `sessionId` is the only input; a result
 * that belongs to an earlier `sessionId` is dropped (`Run.alive`).
 */
export function TranscriptView({ sessionId }: { sessionId: string }) {
  const tr = useT();
  const { version } = useStoreChanges();
  const [state, setState] = useState<TranscriptState | null>(null);
  const [failure, setFailure] = useState<Failure>();
  const [loadingEarlier, setLoadingEarlier] = useState(false);
  const run = useRef<Run | null>(null);
  const box = useRef<HTMLDivElement>(null);
  const stick = useRef(true);
  const heightBefore = useRef<number | null>(null);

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
        for (const seq of sentPromptSeqs(r.state).slice(0, DELIVERY_REFRESH_MAX)) {
          const known = r.state.lastSeq;
          if (known <= (r.checked.get(seq) ?? -1)) continue;
          const page = await transcriptPage(sessionId, { afterSeq: seq - 1 }, MAX_PAGE_EVENTS);
          if (!r.alive) return;
          r.checked.set(seq, known);
          const prompt = page.items.find(item => item.kind === 'user_prompt' && item.seq === seq);
          if (prompt?.kind === 'user_prompt' && r.state) {
            r.state = setDelivery(r.state, seq, prompt.delivery);
            publish(r);
          }
        }
      }
      if (r.alive) setFailure(undefined);
    } catch (err) {
      if (r.alive) setFailure(failureOf(err));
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
    const r: Run = { alive: true, version, busy: false, dirty: false, loadingEarlier: false, state: null, checked: new Map() };
    run.current = r;
    stick.current = true;
    setState(null);
    setFailure(undefined);
    setLoadingEarlier(false);
    void kick(r);
    return () => { r.alive = false; };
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
      if (r.state && r.state.firstSeq === before) {
        heightBefore.current = box.current?.scrollHeight ?? null;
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

  const planSeq = state ? latestPlanSeq(state.items) : undefined;
  return <section className="transcript" aria-label={tr('transcript.label')}>
    {failure && <div className="transcript-error" role="alert">
      <span>{failure.code ? tr(transcriptErrorKey(failure.code)) : failure.message}</span>
      <button type="button" onClick={() => { const r = run.current; if (r) void kick(r); }}>{tr('transcript.retry')}</button>
    </div>}
    <div
      ref={box}
      className="transcript-scroll"
      onScroll={event => {
        const el = event.currentTarget;
        stick.current = el.scrollHeight - el.scrollTop - el.clientHeight < NEAR_BOTTOM_PX;
      }}
    >
      {state === null ? (failure ? null : <p className="transcript-status">{tr('transcript.loading')}</p>) : <>
        {state.hasEarlier && <button type="button" className="transcript-earlier" disabled={loadingEarlier} onClick={() => void loadEarlier()}>
          {tr(loadingEarlier ? 'transcript.loadingEarlier' : 'transcript.loadEarlier')}
        </button>}
        {state.items.length === 0 && <p className="transcript-status">{tr('transcript.empty')}</p>}
        {state.items.map(item => <ItemView key={`${item.kind}:${item.kind === 'agent_text' ? item.first_seq : item.seq}`} item={item} planSeq={planSeq}/>)}
      </>}
    </div>
  </section>;
}
