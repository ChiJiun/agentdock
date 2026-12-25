import { useCallback, useEffect, useRef, useState, type Ref, type FormEvent } from 'react';
import { ArrowUp, Loader2, Paperclip, Square, Zap } from 'lucide-react';
import { useT } from '../i18n/context';
import type { MessageKey } from '../i18n/messages';
import { TASK_ERROR_CODES, taskPause, taskPrompt, taskStopTurn, type TaskView } from '../ipc/tasks';
import type { TaskSessionView } from '../ipc/transcript';
import { ipcErrorCode } from '../ipc/trust';

/** Stop pressed, turn still running after this long: offer Pause (Stop only cancels the turn). */
export const STOP_HINT_MS = 10_000;

const ERROR_CODES: readonly string[] = [...TASK_ERROR_CODES, 'starting', 'startup_failed'];
const OWN_ERROR_CODES: readonly string[] = ['bad_objective', 'no_live_turn'];

export function Composer({ onSubmit, busy = false, waiting = false, onStop, onPause, awaitingApproval = false, unavailable = false, preview = false, hidden = false, inputRef }: {
  /** A rejection keeps the draft and shows its code's text. */
  onSubmit: (message: string) => void | Promise<void>;
  /** A turn is running: Stop appears and send is disabled. */
  busy?: boolean;
  /** `busy` only because a prompt has not reached the agent yet. */
  waiting?: boolean;
  onStop?: () => Promise<void>;
  onPause?: () => Promise<void>;
  /** Only the input and send are disabled; Stop and the Pause hint stay usable. */
  awaitingApproval?: boolean;
  /** The task is not running: input and send are disabled. */
  unavailable?: boolean;
  /** The browser demo (`App.tsx`): no live agent, preview wording. */
  preview?: boolean;
  /** Kept mounted while another tab is shown, so a draft and an error of a send in flight survive. */
  hidden?: boolean;
  inputRef?: Ref<HTMLTextAreaElement>;
}) {
  const tr = useT();
  const [draft, setDraft] = useState('');
  const [sending, setSending] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [hint, setHint] = useState(false);
  const [pausing, setPausing] = useState(false);
  const internalRef = useRef<HTMLTextAreaElement>(null);
  const alive = useRef(true);
  const sendInFlight = useRef(false);
  const stopInFlight = useRef(false);
  const pauseInFlight = useRef(false);
  const hintTimer = useRef<ReturnType<typeof setTimeout>>(undefined);
  const busyRef = useRef(busy);
  busyRef.current = busy;
  const wasBusy = useRef(busy);
  const setInputRef = useCallback((node: HTMLTextAreaElement | null) => {
    internalRef.current = node;
    if (typeof inputRef === 'function') inputRef(node);
    else if (inputRef) inputRef.current = node;
  }, [inputRef]);

  useEffect(() => {
    alive.current = true;
    return () => { alive.current = false; clearTimeout(hintTimer.current); };
  }, []);
  // A turn started or ended: no pending hint, and a turn never inherits one of the turn before.
  useEffect(() => {
    clearTimeout(hintTimer.current);
    setHint(false);
    setPausing(false);
    // Stop disappears with the turn: keep the focus in the composer instead of letting it fall to the body.
    if (wasBusy.current && !busy && (document.activeElement === null || document.activeElement === document.body)) {
      internalRef.current?.focus();
    }
    wasBusy.current = busy;
  }, [busy]);

  const show = (err: unknown) => {
    const code = ipcErrorCode(err);
    const message = typeof err === 'object' && err !== null && typeof (err as { message?: unknown }).message === 'string'
      ? (err as { message: string }).message : String(err);
    setError(code !== undefined && OWN_ERROR_CODES.includes(code) ? tr(`composer.error.${code}` as MessageKey)
      : code !== undefined && ERROR_CODES.includes(code) ? tr(`tasks.error.${code}` as MessageKey, { message })
        : tr('tasks.error.unknown', { message }));
  };

  const locked = busy || awaitingApproval || unavailable;
  async function send(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if (!draft.trim() || locked || sendInFlight.current) return;
    sendInFlight.current = true;
    setError(null);
    try {
      const pending = onSubmit(draft);
      if (pending !== undefined) {
        setSending(true);
        await pending;
      }
      if (!alive.current) return;
      setDraft('');
      internalRef.current?.focus();
    } catch (err) {
      if (alive.current) show(err);
    } finally {
      sendInFlight.current = false;
      if (alive.current) setSending(false);
    }
  }

  async function stop() {
    if (!onStop || stopInFlight.current) return;
    stopInFlight.current = true;
    setError(null);
    try {
      await onStop();
      if (!alive.current) return;
      clearTimeout(hintTimer.current);
      hintTimer.current = setTimeout(() => { if (busyRef.current) setHint(true); }, STOP_HINT_MS);
    } catch (err) {
      if (alive.current) show(err);
    } finally {
      stopInFlight.current = false;
    }
  }

  async function pause() {
    if (!onPause || pauseInFlight.current) return;
    pauseInFlight.current = true;
    setPausing(true);
    setError(null);
    try {
      await onPause();
    } catch (err) {
      if (alive.current) { show(err); setPausing(false); }
    } finally {
      pauseInFlight.current = false;
    }
  }

  return (
    <form className="composer" onSubmit={send} aria-busy={sending} hidden={hidden}>
      <label className="visually-hidden" htmlFor="message-input">{tr('composer.label')}</label>
      <textarea
        id="message-input"
        ref={setInputRef}
        placeholder={tr('composer.placeholder')}
        rows={2}
        value={draft}
        disabled={unavailable && !awaitingApproval}
        readOnly={sending || awaitingApproval}
        aria-describedby={awaitingApproval ? 'composer-awaiting-approval' : undefined}
        onChange={event => setDraft(event.target.value)}
        onKeyDown={event => {
          if (event.key === 'Enter' && !event.shiftKey && !event.nativeEvent.isComposing) {
            event.preventDefault();
            event.currentTarget.form?.requestSubmit();
          }
        }}
      />
      {error !== null && <p className="composer-error" role="alert">{error}</p>}
      {awaitingApproval && <p id="composer-awaiting-approval" className="composer-note" role="status">{tr('composer.awaitingApproval')}</p>}
      {!awaitingApproval && unavailable && <p className="composer-note" role="status">{tr('composer.notRunning')}</p>}
      {hint && <div className="composer-note composer-stop-hint" role="status">
        <span>{tr('composer.stopHint')}</span>
        {onPause && <button type="button" onClick={() => void pause()} disabled={pausing}>{tr('composer.pause')}</button>}
      </div>}
      <div className="composer-actions">
        {preview
          ? <div className="composer-hint"><Zap size={13} /> {tr('composer.preview')} <span>·</span> {tr('composer.disconnected')}</div>
          : <div className="composer-hint" role="status">{busy ? <><Loader2 size={13} /> {tr(waiting ? 'composer.waiting' : 'composer.working')}</> : sending ? tr('composer.sending') : ''}</div>}
        <div className="composer-buttons">
          {preview && <button type="button" className="icon-button muted" aria-label={tr('composer.attachments')} disabled title={tr('composer.attachmentsInfo')}><Paperclip size={16} /></button>}
          {busy && onStop && <button type="button" className="stop-button" title={tr('composer.stopTitle')} onClick={() => void stop()}><Square size={14} /> {tr('composer.stop')}</button>}
          <button type="submit" className="send-button" disabled={!draft.trim() || locked || sending} aria-label={tr(preview ? 'composer.send' : 'composer.sendLive')}><ArrowUp size={17} /></button>
        </div>
      </div>
    </form>
  );
}

/**
 * The composer of a task's live session. A turn is running when the session is `active` or
 * `awaiting_permission` (the same rule as `TranscriptPage.turn_running`), which needs no transcript
 * read: the session list already carries the state. A sent prompt that waits for its turn counts too:
 * Stop withdraws it. A refused Stop also reports a change: no store event says that a waiting prompt is gone.
 */
export function TaskComposer({ task, session, onChanged, hidden = false }: { task: TaskView; session: TaskSessionView; onChanged: () => void; hidden?: boolean }) {
  const busy = session.state === 'active' || session.state === 'awaiting_permission' || session.prompt_waiting === true;
  const awaitingApproval = task.state === 'awaiting_approval';
  return <Composer
    busy={busy}
    waiting={session.prompt_waiting === true && session.state === 'idle'}
    hidden={hidden}
    awaitingApproval={awaitingApproval}
    unavailable={task.state !== 'running' && !awaitingApproval}
    onSubmit={async text => { await taskPrompt(task.task_id, text); onChanged(); }}
    onStop={async () => { try { await taskStopTurn(task.task_id); } finally { onChanged(); } }}
    onPause={async () => { await taskPause(task.task_id); onChanged(); }}
  />;
}
