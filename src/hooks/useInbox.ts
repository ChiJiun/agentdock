import { useEffect, useRef, useState } from 'react';
import { acknowledgeOpened, attentionList, type AckTarget, type AttentionItem, type AttentionView } from '../ipc/attention';
import type { AttentionReason, TaskState } from '../ipc/contract';
import type { TaskView } from '../ipc/tasks';

export interface Inbox {
  /** The last list that was read; null before the first one. */
  view: AttentionView | null;
  /** The latest read failed: `view` may be out of date. The next `version` reads again. */
  failed: boolean;
  /** Number of the read `view` comes from; reads are numbered in the order they start. */
  read: number;
  /** The number of the newest read that has started. */
  started: () => number;
}

export function useInbox(version: number, reload: number): Inbox {
  const [state, setState] = useState<Omit<Inbox, 'started'>>({ view: null, failed: false, read: 0 });
  const seq = useRef({ started: 0, applied: 0 });
  const mounted = useRef(true);
  useEffect(() => {
    mounted.current = true;
    return () => { mounted.current = false; };
  }, []);
  // A response older than one already applied is dropped; an older one that arrives first is applied.
  useEffect(() => {
    const id = ++seq.current.started;
    const stale = () => !mounted.current || id < seq.current.applied;
    attentionList().then(view => {
      if (stale()) return;
      seq.current.applied = id;
      setState({ view, failed: false, read: id });
    }, (err: unknown) => {
      if (stale()) return;
      console.warn('attention_list failed', err);
      setState(old => ({ ...old, failed: true }));
    });
  }, [version, reload]);
  const started = useRef(() => seq.current.started);
  return { ...state, started: started.current };
}

/** What the session view has rendered of `taskId`. */
export interface Shown {
  taskId: string;
  /** null: the task has no session, so its state is all there is to show. */
  sessionId: string | null;
  /** The rendered transcript contains the end of the session. */
  ended: boolean;
}

/** The states a task-level result item can stand for. */
const RESULT_STATES: Partial<Record<AttentionReason, readonly TaskState[]>> = {
  task_outcome_unviewed: ['completed', 'cancelled'],
  failure_needs_decision: ['failed'],
  interruption_needs_decision: ['interrupted'],
};

export function openedTargets(items: AttentionItem[], task: TaskView, shown: Shown): AckTarget[] {
  if (shown.taskId !== task.task_id) return [];
  return items.filter(i => i.kind === 'needs_review' && i.task_id === task.task_id).flatMap((i): AckTarget[] => {
    if (i.session_id !== undefined) return shown.ended && i.session_id === shown.sessionId ? [{ target: 'session', session_id: i.session_id }] : [];
    return RESULT_STATES[i.reason]?.includes(task.state) ? [{ target: 'task', task_id: i.task_id }] : [];
  });
}

/**
 * "Opened" (UX §4): a listed result is acknowledged once it is rendered, uncovered, in the focused
 * window. Selecting an inbox row never does it by itself.
 */
export function useAcknowledgeOpened({ inbox, task, shown, covered }: { inbox: Inbox; task: TaskView | null; shown: Shown | null; covered: boolean }): void {
  const [focus, setFocus] = useState(0);
  useEffect(() => {
    const onFocus = () => setFocus(n => n + 1);
    window.addEventListener('focus', onFocus);
    return () => window.removeEventListener('focus', onFocus);
  }, []);
  /**
   * Target → the newest read started when its request was answered (Infinity while it runs). Only a later read can
   * list the same target again as a new result (the task ran and ended again), or after a refused request.
   */
  const sent = useRef(new Map<string, number>());
  useEffect(() => {
    if (inbox.view === null || task === null || shown === null || covered || !document.hasFocus()) return;
    for (const target of openedTargets(inbox.view.items, task, shown)) {
      const key = JSON.stringify(target);
      if (inbox.read <= (sent.current.get(key) ?? 0)) continue;
      sent.current.set(key, Infinity);
      const answered = () => { sent.current.set(key, inbox.started()); };
      acknowledgeOpened(target).then(answered, (err: unknown) => {
        answered();
        console.warn('acknowledge_opened failed', err);
      });
    }
  // `inbox.view` changes only together with `inbox.read`.
  }, [inbox.read, task?.task_id, task?.state, shown, covered, focus]);
}
