import { useEffect, useRef, useState, type KeyboardEvent } from 'react';
import { useT } from '../i18n/context';
import type { MessageKey } from '../i18n/messages';
import { changesSummary, type ChangeKind, type ChangesSummary } from '../ipc/changes';
import { TASK_ERROR_CODES, taskDone } from '../ipc/tasks';
import { ipcErrorCode } from '../ipc/trust';

/** `MAX_COMMIT_MESSAGE_CHARS` in crates/agentdock-integrations/src/git/write.rs. */
export const COMMIT_MESSAGE_MAX = 8_000;
/** Same set as Rust `str::trim_end` / `char::is_whitespace`; used only to decide "blank", never to rewrite the text. */
const ONLY_WHITESPACE = /^\p{White_Space}*$/u;
const ERROR_TEXT_CODES: readonly string[] = [...TASK_ERROR_CODES, 'starting', 'startup_failed'];
const CHANGES_ERROR_CODES: readonly string[] = ['not_found', 'worktree_not_ready', 'internal', 'git_failed', 'starting', 'startup_failed'];

const KIND_KEYS: Record<ChangeKind, MessageKey> = {
  added: 'changes.kind.added', modified: 'changes.kind.modified', deleted: 'changes.kind.deleted', renamed: 'changes.kind.renamed',
  untracked: 'changes.kind.untracked', type_changed: 'changes.kind.type_changed', conflicted: 'changes.kind.conflicted',
};

/** The backend's dirty rule (`head.dirty` in tasks/verify.rs): committed changes since the task start do not count. */
export function isDirty(summary: ChangesSummary): boolean {
  const s = summary.status;
  return s.staged + s.unstaged + s.untracked + s.conflicted > 0;
}

export function messageProblem(message: string): boolean {
  return ONLY_WHITESPACE.test(message) || message.includes('\u0000') || Array.from(message).length > COMMIT_MESSAGE_MAX;
}

export interface CommitDialogProps {
  taskId: string;
  onClose: () => void;
  /** The task the commit request was sent for; also called when the dialog has moved to another task meanwhile. */
  onCommitted: (taskId: string) => void;
  /** True from the moment a request is sent until its result is handled; the shell refuses to close or reopen meanwhile. */
  onBusyChange?: (busy: boolean) => void;
}

type Loaded = { status: 'loading' } | { status: 'ok'; summary: ChangesSummary } | { status: 'failed'; code?: string; message: string };

function failureOf(err: unknown) {
  const message = typeof err === 'object' && err !== null && typeof (err as { message?: unknown }).message === 'string'
    ? (err as { message: string }).message : String(err);
  return { code: ipcErrorCode(err), message };
}

/**
 * "Done — run checks" on a dirty worktree (P8-5b PR 1): the changed files as text and a message field.
 * Only "Commit and run checks" sends, with exactly the text of the field. While a request runs the dialog
 * cannot be closed and nothing can be sent twice; a result of a request that started for another task is ignored.
 */
export function CommitDialog({ taskId, onClose, onCommitted, onBusyChange }: CommitDialogProps) {
  const tr = useT();
  const [message, setMessage] = useState('');
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string>();
  const [loaded, setLoaded] = useState<Loaded>({ status: 'loading' });
  const inFlight = useRef(false);
  const generation = useRef(0);
  const alive = useRef(true);
  const busyChange = useRef(onBusyChange);
  busyChange.current = onBusyChange;
  const fieldRef = useRef<HTMLTextAreaElement>(null);
  const alertRef = useRef<HTMLParagraphElement>(null);
  const dialogRef = useRef<HTMLElement>(null);

  useEffect(() => {
    alive.current = true;
    return () => { alive.current = false; };
  }, []);
  useEffect(() => {
    generation.current += 1;
    if (inFlight.current) busyChange.current?.(false);
    inFlight.current = false;
    setBusy(false);
    setError(undefined);
    setMessage('');
    setLoaded({ status: 'loading' });
    fieldRef.current?.focus();
    let current = true;
    changesSummary(taskId).then(
      summary => { if (current) setLoaded({ status: 'ok', summary }); },
      (err: unknown) => { if (current) setLoaded({ status: 'failed', ...failureOf(err) }); },
    );
    return () => { current = false; };
  }, [taskId]);
  useEffect(() => {
    if (error !== undefined) alertRef.current?.focus();
  }, [error]);

  const invalid = messageProblem(message);

  const submit = async () => {
    if (inFlight.current || invalid) return;
    inFlight.current = true;
    const started = generation.current;
    const sentFor = taskId;
    busyChange.current?.(true);
    setBusy(true);
    setError(undefined);
    let failed = false;
    try {
      await taskDone(sentFor, message);
    } catch (err) {
      failed = true;
      if (alive.current && started === generation.current) {
        const { code, message: raw } = failureOf(err);
        setError(code !== undefined && ERROR_TEXT_CODES.includes(code)
          ? tr(`tasks.error.${code}` as MessageKey)
          : tr('tasks.error.unknown', { message: raw }));
      }
    }
    const current = started === generation.current;
    if (current) {
      inFlight.current = false;
      busyChange.current?.(false);
      if (alive.current) setBusy(false);
    }
    if (!failed) {
      try {
        onCommitted(sentFor);
      } catch (err) {
        console.error('CommitDialog onCommitted threw', err);
      }
    }
  };

  function trapTab(event: KeyboardEvent<HTMLElement>) {
    if (event.key !== 'Tab' || event.nativeEvent.isComposing) return;
    const dialog = dialogRef.current;
    if (!dialog) return;
    const focusable = [...dialog.querySelectorAll<HTMLElement>('button:not([disabled]), textarea:not([disabled]), [tabindex]:not([tabindex="-1"])')];
    if (focusable.length === 0) { event.preventDefault(); return; }
    const first = focusable[0]!;
    const last = focusable[focusable.length - 1]!;
    const outside = !dialog.contains(document.activeElement);
    if (event.shiftKey && (document.activeElement === first || outside)) { event.preventDefault(); last.focus(); }
    else if (!event.shiftKey && (document.activeElement === last || outside)) { event.preventDefault(); first.focus(); }
  }

  const failure = loaded.status === 'failed' ? loaded : undefined;
  return <div className="switcher-backdrop" data-commit-dialog>
    <section
      ref={dialogRef}
      tabIndex={-1}
      className="switcher create-task"
      role="dialog"
      aria-modal="true"
      aria-labelledby="commit-dialog-title"
      onKeyDown={event => {
        trapTab(event);
        if (event.key !== 'Escape' || event.nativeEvent.isComposing) return;
        event.preventDefault();
        event.stopPropagation();
        if (!busy) onClose();
      }}
    >
      <form className="adapter-manual" aria-labelledby="commit-dialog-title" onSubmit={event => event.preventDefault()}>
        <h3 id="commit-dialog-title">{tr('tasks.commit.title')}</h3>
        <p>{tr('tasks.commit.help')}</p>
        {loaded.status === 'loading' && <p>{tr('changes.loading')}</p>}
        {failure !== undefined && <p role="status">{tr(
          failure.code !== undefined && CHANGES_ERROR_CODES.includes(failure.code) ? `changes.error.${failure.code}` as MessageKey : 'changes.error.unknown',
          { message: failure.message },
        )}</p>}
        {loaded.status === 'ok' && <>
          <small className="changes-status">{tr('changes.counts', {
            staged: loaded.summary.status.staged, unstaged: loaded.summary.status.unstaged, untracked: loaded.summary.status.untracked,
            ignored: loaded.summary.status.ignored_capped ? `${loaded.summary.status.ignored}+` : loaded.summary.status.ignored,
          })}</small>
          {loaded.summary.changes.files_capped && <small>{tr('changes.filesCapped', { count: loaded.summary.changes.files.length })}</small>}
          {loaded.summary.changes.files.length === 0
            ? <p>{tr('changes.empty.noBase')}</p>
            : <ul className="changes-files" aria-label={tr('changes.files')}>
              {loaded.summary.changes.files.map(file => <li key={file.path}>
                <span>{tr(KIND_KEYS[file.kind])}</span> <span>{file.old_path !== undefined ? `${file.old_path} → ${file.path}` : file.path}</span>
              </li>)}
            </ul>}
        </>}
        <div className="adapter-field">
          <label htmlFor="commit-dialog-message">{tr('tasks.commit.message')}</label>
          <textarea
            id="commit-dialog-message"
            ref={fieldRef}
            rows={6}
            value={message}
            disabled={busy}
            autoFocus
            onChange={e => setMessage(e.target.value)}
            aria-describedby="commit-dialog-limit"
          />
          <small id="commit-dialog-limit">{tr('tasks.commit.limit', { max: COMMIT_MESSAGE_MAX.toLocaleString('en-US') })}</small>
        </div>
        {error !== undefined && <p ref={alertRef} tabIndex={-1} className="adapter-error" role="alert">{error}</p>}
        <div className="composer-buttons">
          <button type="button" className="primary-button" disabled={busy || invalid} onClick={() => void submit()}>
            {tr(busy ? 'tasks.commit.submitting' : 'tasks.commit.submit')}
          </button>
          <button type="button" disabled={busy} onClick={onClose}>{tr('projects.cancel')}</button>
        </div>
      </form>
    </section>
  </div>;
}
