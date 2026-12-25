import { useCallback, useEffect, useRef, useState } from 'react';
import { useStoreChanges } from '../hooks/useStoreChanges';
import { taskPrStatus, type PrCiStatusView } from '../ipc/ci';
import type { TaskState } from '../ipc/contract';

/**
 * Reads `task_pr_status` on mount and on every store change and task state change. The 10 s fallback of
 * `useStoreChanges` also covers what writes no event (GitHub unreadable, no checks yet, head changed). One read at a
 * time; nothing is applied after unmount. A failed read keeps the last view. `invalidate` marks the view as out of date
 * until a read that starts after it has answered. Mount with `key={taskId}`.
 */
export function usePrStatus(taskId: string, taskState: TaskState) {
  const { version } = useStoreChanges();
  const [data, setData] = useState<{ view: PrCiStatusView | null; failed: { err: unknown } | null; epoch: number }>({ view: null, failed: null, epoch: 0 });
  const [wanted, setWanted] = useState(0);
  const epoch = useRef(0);
  const reader = useRef<() => void>(() => undefined);
  useEffect(() => {
    let active = true;
    let inFlight = false;
    let again = false;
    const read = () => {
      if (!active) return;
      if (inFlight) { again = true; return; }
      inFlight = true;
      const started = epoch.current;
      taskPrStatus(taskId)
        .then(view => {
          if (active) setData({ view, failed: null, epoch: started });
        }, (err: unknown) => {
          if (active) setData(old => ({ ...old, failed: { err } }));
        })
        .finally(() => {
          inFlight = false;
          if (again) { again = false; read(); }
        });
    };
    reader.current = read;
    return () => { active = false; };
  }, [taskId]);
  useEffect(() => reader.current(), [taskId, taskState, version]);
  const reload = useCallback(() => reader.current(), []);
  const invalidate = useCallback(() => {
    epoch.current += 1;
    setWanted(epoch.current);
    reader.current();
  }, []);
  return { view: data.view, failed: data.failed, stale: data.epoch < wanted, reload, invalidate };
}
