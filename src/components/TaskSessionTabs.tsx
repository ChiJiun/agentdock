import { useEffect, useId, useRef, useState, type KeyboardEvent as ReactKeyboardEvent } from 'react';
import { useT } from '../i18n/context';
import type { MessageKey } from '../i18n/messages';
import { useStoreChanges } from '../hooks/useStoreChanges';
import type { SessionRole } from '../ipc/contract';
import { sessionConfig, type SessionConfigView } from '../ipc/sessionConfig';
import { taskSessions, TRANSCRIPT_ERROR_CODES, type TaskSessionView } from '../ipc/transcript';
import { ipcErrorCode } from '../ipc/trust';
import { SessionConfigBadge } from './SessionConfigBadge';

/** A new `SessionRole` fails `npm run typecheck` until it has a label. */
const ROLE_KEYS: Record<SessionRole, MessageKey> = {
  primary: 'taskSessions.role.primary',
  implementation: 'taskSessions.role.implementation',
  review: 'taskSessions.role.review',
  repair: 'taskSessions.role.repair',
  explore: 'taskSessions.role.explore',
  subtask: 'taskSessions.role.subtask',
};

interface Loaded { list: TaskSessionView[]; picked: string | null }

/** `picked` (a user choice) wins; else the live session; else the newest one (every session has ended). */
export function effectiveSession(loaded: Loaded | null): TaskSessionView | null {
  if (loaded === null) return null;
  const { list, picked } = loaded;
  return list.find(s => s.session_id === picked) ?? list.find(s => s.live) ?? list[list.length - 1] ?? null;
}

/**
 * The user's choice survives a refetch unless the session is gone, or it was the live session and
 * a new live one took over (repair relaunch): then the selection follows.
 */
function nextPicked(previous: Loaded | null, list: TaskSessionView[]): string | null {
  const picked = previous?.picked ?? null;
  if (picked === null || !list.some(s => s.session_id === picked)) return null;
  const oldLive = previous?.list.find(s => s.live)?.session_id;
  const newLive = list.find(s => s.live)?.session_id;
  return picked === oldLive && newLive !== undefined && newLive !== picked ? null : picked;
}

/**
 * Session tabs of one task. `onSelect` reports the selected session (null while none exists), so a
 * transcript, the composer and the environment warning can follow it; `onLive` reports the task's
 * live session whichever tab is shown, so a composer can stay mounted behind a read-only tab. Results of a request that
 * started under another `taskId` are dropped; mount with `key={taskId}` as well. A new `refresh` reads
 * the list again: a prompt that waits for its turn is not in the store, so no change announces it.
 * `open` (a new object per request) selects a session as if its tab was pressed, once the list has it.
 * `onEmpty` reports whether the list was read and the task has no session.
 */
export function TaskSessionTabs({ taskId, refresh = 0, onSelect, onLive, open, onEmpty }: {
  taskId: string;
  refresh?: number;
  onSelect: (session: TaskSessionView | null) => void;
  onLive?: (session: TaskSessionView | null) => void;
  open?: { sessionId: string } | null;
  onEmpty?: (empty: boolean) => void;
}) {
  const tr = useT();
  const uid = useId();
  const panelId = `${uid}-panel`;
  const { version } = useStoreChanges();
  const [loaded, setLoaded] = useState<Loaded | null>(null);
  const [error, setError] = useState<string>();
  const [config, setConfig] = useState<{ sessionId: string; view: SessionConfigView } | null>(null);
  const [configFailed, setConfigFailed] = useState<string | null>(null);
  const generation = useRef(0);
  const listSeq = useRef({ started: 0, applied: 0 });
  const configSeq = useRef({ started: 0, applied: 0 });
  const wanted = useRef<string | null>(null);
  const report = useRef(onSelect);
  report.current = onSelect;
  const reportLive = useRef(onLive);
  reportLive.current = onLive;
  const tabs = useRef<HTMLDivElement>(null);

  useEffect(() => {
    generation.current += 1;
    listSeq.current = { started: 0, applied: 0 };
    setLoaded(null);
    setError(undefined);
  }, [taskId]);

  // A response older than one already applied is dropped, so a burst of events cannot starve the list.
  useEffect(() => {
    const mine = generation.current;
    const id = ++listSeq.current.started;
    const stale = () => mine !== generation.current || id < listSeq.current.applied;
    taskSessions(taskId).then(list => {
      if (stale()) return;
      listSeq.current.applied = id;
      setError(undefined);
      setLoaded(previous => ({ list, picked: nextPicked(previous, list) }));
    }, (err: unknown) => {
      if (stale()) return;
      const code = ipcErrorCode(err);
      setError(code !== undefined && (TRANSCRIPT_ERROR_CODES as readonly string[]).includes(code)
        ? tr(`transcript.error.${code as typeof TRANSCRIPT_ERROR_CODES[number]}`)
        : tr('taskSessions.loadFailed', { message: err instanceof Error ? err.message : String((err as { message?: unknown } | null)?.message ?? err) }));
    });
  }, [taskId, version, refresh]);

  const opened = useRef<typeof open>(null);
  useEffect(() => {
    if (!open || opened.current === open || !loaded?.list.some(s => s.session_id === open.sessionId)) return;
    opened.current = open;
    setLoaded(old => old === null ? old : { ...old, picked: open.sessionId });
  }, [open, loaded]);

  const empty = loaded?.list.length === 0;
  const reportEmpty = useRef(onEmpty);
  reportEmpty.current = onEmpty;
  useEffect(() => {
    if (!empty) return;
    reportEmpty.current?.(true);
    return () => reportEmpty.current?.(false);
  }, [empty]);

  const selected = effectiveSession(loaded);
  const selectedId = selected?.session_id ?? null;
  useEffect(() => { report.current(selected); }, [selectedId, selected?.state, selected?.live, selected?.adapter_id]);
  const live = loaded?.list.find(s => s.live) ?? null;
  useEffect(() => { reportLive.current?.(live); }, [live?.session_id, live?.state, live?.prompt_waiting]);

  useEffect(() => {
    wanted.current = selectedId;
    if (selectedId === null) { setConfig(null); setConfigFailed(null); return; }
    const id = ++configSeq.current.started;
    sessionConfig(selectedId).then(view => {
      if (wanted.current !== selectedId || id < configSeq.current.applied) return;
      configSeq.current.applied = id;
      setConfig({ sessionId: selectedId, view });
      setConfigFailed(null);
    }, () => {
      if (wanted.current !== selectedId || id < configSeq.current.applied) return;
      setConfigFailed(selectedId);
    });
  // Not on every store change: a burst of events during a stream would re-read it up to 10 times a second.
  }, [selectedId, selected?.state]);

  if (loaded === null) {
    return error === undefined ? null : <p className="session-tabs-error" role="alert">{error}</p>;
  }
  if (loaded.list.length === 0) {
    return <div className="session-tabs">
      <p className="session-tabs-note" role="status">{tr('taskSessions.empty')}</p>
      {error !== undefined && <p className="session-tabs-error" role="alert">{error}</p>}
    </div>;
  }
  const { list } = loaded;
  const replaced = new Set(list.flatMap(s => s.supersedes_session_id === undefined ? [] : [s.supersedes_session_id]));
  let repairs = 0;
  const label = (s: TaskSessionView) => {
    if (s.role === 'repair') repairs += 1;
    const name = tr(ROLE_KEYS[s.role], { n: repairs });
    if (replaced.has(s.session_id) || s.outcome === 'superseded') return tr('taskSessions.replaced', { name });
    return s.live && list.length > 1 ? tr('taskSessions.live', { name }) : name;
  };
  const labels = list.map(label);
  const pick = (index: number) => {
    opened.current = open;
    setLoaded(old => old === null ? old : { ...old, picked: list[index]!.session_id });
    tabs.current?.querySelectorAll<HTMLButtonElement>('[role="tab"]')[index]?.focus();
  };
  const onKeyDown = (event: ReactKeyboardEvent<HTMLDivElement>) => {
    if (event.altKey || event.ctrlKey || event.metaKey || event.shiftKey || event.nativeEvent.isComposing) return;
    const at = list.findIndex(s => s.session_id === selectedId);
    const next = event.key === 'ArrowRight' ? (at + 1) % list.length
      : event.key === 'ArrowLeft' ? (at + list.length - 1) % list.length
        : event.key === 'Home' ? 0 : event.key === 'End' ? list.length - 1 : -1;
    if (next < 0) return;
    event.preventDefault();
    pick(next);
  };
  return <div className="session-tabs">
    <div ref={tabs} className="inspector-tabs" role="tablist" aria-label={tr('taskSessions.label')} onKeyDown={onKeyDown}>
      {list.map((s, index) => <button
        key={s.session_id}
        type="button"
        role="tab"
        id={`${uid}-tab-${s.session_id}`}
        aria-controls={panelId}
        data-session-id={s.session_id}
        tabIndex={s.session_id === selectedId ? 0 : -1}
        aria-selected={s.session_id === selectedId}
        onClick={() => pick(index)}
      >{labels[index]}</button>)}
    </div>
    {error !== undefined && <p className="session-tabs-error" role="alert">{error}</p>}
    <div id={panelId} role="tabpanel" aria-labelledby={selectedId === null ? undefined : `${uid}-tab-${selectedId}`}>
      {selected !== null && !selected.live && <p className="session-tabs-note" role="note">
        {tr('taskSessions.readOnly')}
        {live !== null && <> <button type="button" onClick={() => pick(list.findIndex(s => s.session_id === live.session_id))}>{tr('taskSessions.goLive')}</button></>}
      </p>}
      {config !== null && config.sessionId === selectedId && <SessionConfigBadge view={config.view}/>}
      {configFailed === selectedId && config?.sessionId !== selectedId && <p className="session-tabs-error" role="alert">{tr('taskSessions.configFailed')}</p>}
    </div>
  </div>;
}
