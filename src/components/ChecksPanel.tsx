import { useEffect, useRef, useState, type ReactElement } from 'react';
import { CircleCheck, CircleSlash, CircleX, LoaderCircle } from 'lucide-react';
import { useT } from '../i18n/context';
import type { MessageKey } from '../i18n/messages';
import {
  badgeOf, checkLog, checksCancel, checksHold, checksList, checksRun, displayCommand,
  type CheckBadge, type ChecksHold, type CheckState, type CheckView,
} from '../ipc/checks';
import { ipcErrorCode } from '../ipc/trust';

/** P6-2 §5: poll while the Checks tab is shown (P8-2 replaces this with the event subscription). */
export const CHECKS_POLL_MS = 1000;

/**
 * IPC-only: authority = `ERROR_CODES` in src-tauri/src/commands/checks.rs; the fixture
 * `check_view.json` `error_codes` lists the same set (a test compares them).
 */
export const RUN_ERRORS: Record<string, MessageKey> = {
  not_found: 'checks.error.not_found',
  conflict: 'checks.error.conflict',
  unknown_check: 'checks.error.unknown_check',
  worktree_not_ready: 'checks.error.worktree_not_ready',
  checks_config_invalid: 'checks.error.checks_config_invalid',
  git_unavailable: 'checks.error.git_unavailable',
  log_unavailable: 'checks.error.log_unavailable',
  internal: 'checks.error.internal',
  worktree_changed_after_checks: 'checks.error.worktree_changed_after_checks',
};

const STARTUP_ERRORS: Record<string, MessageKey> = {
  starting: 'checks.error.starting',
  startup_failed: 'checks.error.startup_failed',
};

/** Text per state. Everything that is not a result (`errored`, `cancelled`, `outcome_unknown`) is BLOCKED with its own reason, never FAIL. */
const STATUS_TEXT: Record<CheckState, MessageKey> = {
  running: 'checks.status.running',
  passed: 'checks.status.pass',
  failed: 'checks.status.fail',
  errored: 'checks.blocked.errored',
  cancelled: 'checks.blocked.cancelled',
  outcome_unknown: 'checks.blocked.outcome_unknown',
};

const ICONS: Record<CheckBadge, typeof CircleCheck> = {
  pass: CircleCheck,
  fail: CircleX,
  blocked: CircleSlash,
  running: LoaderCircle,
};

/** Checks that failed. A BLOCKED check is not a failure of the code, so it is not counted. */
export function failedCount(checks: CheckView[]): number {
  return checks.filter(c => c.state === 'failed').length;
}

type Failure = { code?: string; message: string };
/** `preparing`: the task was still being prepared when the request that failed was started. */
type PolledFailure = Failure & { preparing?: boolean };

const isPreparing = (state: string | undefined) => state === 'preparing' || state === 'queued';

function toFailure(err: unknown): Failure {
  const message = typeof err === 'object' && err !== null && typeof (err as { message?: unknown }).message === 'string'
    ? (err as { message: string }).message : String(err);
  return { code: ipcErrorCode(err), message };
}

function useFailureText() {
  const tr = useT();
  return (f: Failure) => {
    const key = f.code !== undefined
      ? (Object.hasOwn(RUN_ERRORS, f.code) ? RUN_ERRORS[f.code] : STARTUP_ERRORS[f.code])
      : undefined;
    return tr(key ?? 'checks.error.unknown', { message: f.message });
  };
}

export interface ChecksPanelProps {
  checks: CheckView[];
  /** Why passed checks did not move the task to review (`checks_hold`); shown only while `verifying`. */
  hold?: ChecksHold | null;
  /** `TaskState` snake_case; only `verifying` allows running the checks. */
  taskState: string;
  onRun: () => Promise<void>;
  onCancel: () => Promise<void>;
  loadLog: (checkId: string) => Promise<{ text: string; truncated: boolean }>;
  /** P8-5b: opens Settings → Checks; offered with the reason when `verifying` has no check row. */
  onOpenSettings?: () => void;
}

type LogState =
  | { open: boolean; status: 'loading' }
  | { open: boolean; status: 'ok'; text: string; truncated: boolean }
  | { open: boolean; status: 'failed' };

/**
 * Checks tab (P6-2, UX-64, UX-67, UX-80): only checks AgentDock itself ran. Status is an icon
 * plus text (never color alone); the command, the exit code and the log are rendered as text
 * nodes. Nothing here sends a result: "Run checks again" and "Cancel" only start or stop the
 * backend's own run. What the agent says about tests in chat is not shown.
 */
export function ChecksPanel({ checks, hold, taskState, onRun, onCancel, loadLog, onOpenSettings }: ChecksPanelProps): ReactElement {
  const tr = useT();
  const failureText = useFailureText();
  const [logs, setLogs] = useState<Record<string, LogState>>({});
  const [busy, setBusy] = useState(false);
  const [failure, setFailure] = useState<Failure>();
  const canRun = taskState === 'verifying';
  const running = checks.some(c => c.state === 'running');

  async function act(job: () => Promise<void>) {
    setBusy(true);
    setFailure(undefined);
    try {
      await job();
    } catch (err) {
      setFailure(toFailure(err));
    } finally {
      setBusy(false);
    }
  }

  async function toggleLog(checkId: string) {
    const known = logs[checkId];
    if (known) {
      setLogs(old => ({ ...old, [checkId]: { ...known, open: !known.open } }));
      return;
    }
    setLogs(old => ({ ...old, [checkId]: { open: true, status: 'loading' } }));
    try {
      const log = await loadLog(checkId);
      setLogs(old => ({ ...old, [checkId]: { open: old[checkId]?.open ?? true, status: 'ok', ...log } }));
    } catch {
      // Not cached: closing and opening again retries.
      setLogs(old => ({ ...old, [checkId]: { open: old[checkId]?.open ?? true, status: 'failed' } }));
    }
  }

  return <div className="checks-panel">
    <div className="checks-actions">
      <button type="button" className="checks-run" disabled={!canRun || busy} onClick={() => void act(onRun)}>{tr('checks.run')}</button>
      {running && <button type="button" className="checks-cancel" onClick={() => void act(onCancel)}>{tr('checks.cancel')}</button>}
      {!canRun && <small className="checks-reason">{tr('checks.runDisabled')}</small>}
    </div>
    {failure && <div className="checks-error" role="alert">{failureText(failure)}</div>}
    {canRun && hold && <HoldNotice hold={hold}/>}
    {checks.length === 0
      ? canRun
        ? <div className="checks-empty" data-checks-reason>
          <p>{tr(failure?.code === 'checks_config_invalid' ? 'checks.emptyInvalid' : 'checks.emptyNoRow')}</p>
          <p>{tr('checks.emptyAgentNote')}</p>
          {onOpenSettings !== undefined && <button type="button" onClick={onOpenSettings}>{tr('checks.settingsLink')}</button>}
        </div>
        : <p className="checks-empty">{tr('checks.empty')}</p>
      : <ul className="checks-list" aria-label={tr('checks.list')}>
        {checks.map(check => {
          const badge = badgeOf(check.state);
          const Icon = ICONS[badge];
          const log = logs[check.check_id];
          const open = log?.open === true;
          const logId = `check-log-${check.check_id}`;
          return <li key={check.check_id} className={`check-row check-${badge}`} data-check-id={check.check_id}>
            <div className="check-row-head">
              <span className={`check-status check-status-${badge}`}>
                <Icon size={15} aria-hidden="true" className={badge === 'running' ? 'spin' : undefined}/>
                {tr(STATUS_TEXT[check.state])}
              </span>
              <strong className="check-name">{check.name}</strong>
              {check.origin === 'ci' && <small className="check-origin">{tr('checks.origin.ci')}</small>}
            </div>
            <code className="check-command">{displayCommand(check.command)}</code>
            <div className="check-meta">
              {check.exit_code !== undefined && <small>{tr('checks.exitCode', { code: check.exit_code })}</small>}
              {check.duration_ms !== undefined && <small>{tr('checks.duration', { seconds: (check.duration_ms / 1000).toFixed(1) })}</small>}
              {check.has_log && <button
                type="button" className="check-log-toggle" aria-expanded={open} aria-controls={logId}
                onClick={() => void toggleLog(check.check_id)}
              >{open ? tr('checks.hideLog') : tr('checks.viewLog')}</button>}
            </div>
            {open && <div className="check-log" id={logId}>
              {log?.status === 'loading' && <small>{tr('checks.logLoading')}</small>}
              {log?.status === 'failed' && <small role="alert">{tr('checks.logError')}</small>}
              {log?.status === 'ok' && <>
                {log.truncated && <small className="check-log-note">{tr('checks.logTruncated')}</small>}
                <pre>{log.text === '' ? tr('checks.logEmpty') : log.text}</pre>
              </>}
            </div>}
          </li>;
        })}
      </ul>}
  </div>;
}

/** The reason the passed checks left the task in `verifying`, the changed files, and the way out. Text only. */
function HoldNotice({ hold }: { hold: ChecksHold }): ReactElement {
  const tr = useT();
  const heads = { tested: hold.tested_head ?? '—', head: hold.head ?? '—' };
  return <div className="checks-hold" role="status">
    <strong>{tr('checks.hold.title')}</strong>
    {hold.branch_changed && <p>{tr('checks.hold.branch')}</p>}
    {hold.dirty && <p>{tr('checks.hold.dirty')}</p>}
    {hold.head_changed && <p>{tr('checks.hold.headMoved', heads)}</p>}
    {hold.files.length > 0 && <>
      <p>{tr('checks.hold.files')}</p>
      <ul className="checks-hold-files">{hold.files.map(f => <li key={f}><code>{f}</code></li>)}</ul>
      {hold.files_capped && <small>{tr('checks.hold.more')}</small>}
    </>}
    <p>{tr(hold.branch_changed ? 'checks.hold.howBranch' : hold.dirty ? 'checks.hold.howDirty' : 'checks.hold.howHead', heads)}</p>
  </div>;
}

/**
 * Polls `checks_list` every {@link CHECKS_POLL_MS} while `enabled` (the Checks tab is shown) and
 * the task is known. The next poll is scheduled only after the previous answer; answers after
 * the tab was left or the task changed are dropped. A failed poll keeps the last list and remembers
 * whether the task was still being prepared when its request started (`failure.preparing`), so a
 * "worktree not ready" answer from before the task started running is never shown as an error.
 */
export function useChecksPolling(taskId: string | undefined, enabled: boolean, taskState?: string) {
  const [state, setState] = useState<{ checks: CheckView[]; hold: ChecksHold | null; loaded: boolean; failure?: PolledFailure }>({ checks: [], hold: null, loaded: false });
  const current = useRef(taskState);
  current.current = taskState;
  useEffect(() => {
    setState({ checks: [], hold: null, loaded: false });
  }, [taskId]);
  useEffect(() => {
    if (taskId === undefined || !enabled) return;
    let active = true;
    let timer: ReturnType<typeof setTimeout> | undefined;
    const poll = () => {
      const preparing = isPreparing(current.current);
      // The hold is a hint: when it cannot be read the list still shows.
      Promise.all([checksList(taskId), checksHold(taskId).catch(() => null)])
        .then(([checks, hold]) => { if (active) setState({ checks, hold, loaded: true }); },
          (err: unknown) => { if (active) setState(old => ({ ...old, failure: { ...toFailure(err), preparing } })); })
        .finally(() => { if (active) timer = setTimeout(poll, CHECKS_POLL_MS); });
    };
    poll();
    return () => {
      active = false;
      if (timer !== undefined) clearTimeout(timer);
    };
  }, [taskId, enabled]);
  return state;
}

/** The desktop Checks tab: the polled list in {@link ChecksPanel}; without a task it says so and calls nothing. */
export function ChecksTab(
  { taskId, taskState, poll, onOpenSettings }: { taskId: string | undefined; taskState: string; poll: ReturnType<typeof useChecksPolling>; onOpenSettings?: () => void },
) {
  const tr = useT();
  const failureText = useFailureText();
  if (taskId === undefined) return <p className="checks-empty">{tr('checks.notLinked')}</p>;
  // Nothing was read yet: say so (or why not) instead of showing an empty list as "no checks".
  const notReady = poll.failure?.code === 'worktree_not_ready';
  const preparing = notReady && isPreparing(taskState);
  // Answered while preparing but the task runs now: wait for the next poll instead of flashing an error.
  const failure = notReady && poll.failure?.preparing === true && !isPreparing(taskState) ? undefined : poll.failure;
  if (!poll.loaded) {
    return failure
      ? preparing
        ? <p className="checks-empty" role="status" data-preparing>{tr('workspace.preparing')}</p>
        : <div className="checks-error" role="status">{failureText(failure)}</div>
      : isPreparing(taskState)
        ? <p className="checks-empty" role="status" data-preparing>{tr('workspace.preparing')}</p>
        : <p className="checks-empty">{tr('checks.loading')}</p>;
  }
  return <>
    {failure && !preparing && <div className="checks-error" role="status">{failureText(failure)} {tr('checks.stale')}</div>}
    <ChecksPanel
      checks={poll.checks}
      hold={poll.hold}
      taskState={taskState}
      onRun={() => checksRun(taskId)}
      onCancel={() => checksCancel(taskId)}
      loadLog={checkId => checkLog(taskId, checkId)}
      onOpenSettings={onOpenSettings}
    />
  </>;
}
