import { useEffect, useState } from 'react';
import { useStoreChanges } from '../hooks/useStoreChanges';
import { useT } from '../i18n/context';
import { taskSessions, type TaskSessionView } from '../ipc/transcript';
import { failureOf, failureText, type Failure, TranscriptView } from './TranscriptView';

/** `TaskSessionView.live` already means role `primary` or `repair`; the role check keeps a reviewer session out. */
export function liveSession(sessions: readonly TaskSessionView[]): TaskSessionView | undefined {
  return sessions.find(s => s.live && (s.role === 'primary' || s.role === 'repair'));
}

/** `sessions` is the last answer that worked for `taskId`; `error` is the newest failure after it. */
type Loaded = { taskId: string; sessions?: TaskSessionView[]; error?: Failure };

/**
 * The transcript of the live session of one task (P8-6b PR 1; the session tabs come with PR 2).
 * A `task_sessions` answer for an earlier `taskId` is dropped (`alive`), and an answer that is on screen
 * is shown only for its own `taskId`, so neither reaches the new task.
 */
export function TaskTranscript({ taskId }: { taskId: string }) {
  const tr = useT();
  const { version } = useStoreChanges();
  const [loaded, setLoaded] = useState<Loaded>();

  useEffect(() => {
    let alive = true;
    taskSessions(taskId).then(sessions => {
      if (alive) setLoaded({ taskId, sessions });
    }, (err: unknown) => {
      if (alive) setLoaded(old => ({ taskId, sessions: old?.taskId === taskId ? old.sessions : undefined, error: failureOf(err) }));
    });
    return () => { alive = false; };
  }, [taskId, version]);

  const mine = loaded?.taskId === taskId ? loaded : undefined;
  if (!mine) return <p className="transcript-status">{tr('transcript.loading')}</p>;
  const error = mine.error && <p className="transcript-status" role="alert">{failureText(tr, mine.error)}</p>;
  const live = mine.sessions && liveSession(mine.sessions);
  if (!live) return <>{error}{mine.sessions && <p className="transcript-status">{tr('transcript.noSession')}</p>}</>;
  return <>{error}<TranscriptView key={live.session_id} sessionId={live.session_id}/></>;
}
