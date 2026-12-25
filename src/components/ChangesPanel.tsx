import { useCallback, useEffect, useRef, useState } from 'react';
import { useT } from '../i18n/context';
import type { MessageKey } from '../i18n/messages';
import {
  CHANGES_POLL_MS, changesFileDiff, changesSummary,
  type ChangeKind, type ChangedFile, type ChangesErrorCode, type ChangesSummary, type FileDiff, type StartupCode,
  type UpstreamState,
} from '../ipc/changes';
import { ipcErrorCode } from '../ipc/trust';
import type { TaskState } from '../ipc/contract';

/** Letter and text label per kind (a new kind fails `npm run typecheck` until it has both). */
const KINDS: Record<ChangeKind, [string, MessageKey]> = {
  added: ['A', 'changes.kind.added'],
  modified: ['M', 'changes.kind.modified'],
  deleted: ['D', 'changes.kind.deleted'],
  renamed: ['R', 'changes.kind.renamed'],
  untracked: ['?', 'changes.kind.untracked'],
  type_changed: ['T', 'changes.kind.type_changed'],
  conflicted: ['U', 'changes.kind.conflicted'],
};

const ERRORS: Record<ChangesErrorCode | StartupCode, MessageKey> = {
  not_found: 'changes.error.not_found',
  worktree_not_ready: 'changes.error.worktree_not_ready',
  internal: 'changes.error.internal',
  git_failed: 'changes.error.git_failed',
  untrusted_repo_config: 'changes.error.untrusted_repo_config',
  path_not_changed: 'changes.error.path_not_changed',
  sensitive_file: 'changes.sensitive',
  binary_file: 'changes.binaryFile',
  file_not_readable: 'changes.error.file_not_readable',
  starting: 'changes.error.starting',
  startup_failed: 'changes.error.startup_failed',
};

type Failure = { code?: string; message: string };

const isPreparing = (state: TaskState | undefined) => state === 'preparing' || state === 'queued';

function toFailure(err: unknown): Failure {
  const message = typeof err === 'object' && err !== null && typeof (err as { message?: unknown }).message === 'string'
    ? (err as { message: string }).message : String(err);
  return { code: ipcErrorCode(err), message };
}

function useFailureText() {
  const tr = useT();
  return (f: Failure) => {
    const key = f.code !== undefined && Object.hasOwn(ERRORS, f.code) ? ERRORS[f.code as keyof typeof ERRORS] : undefined;
    return tr(key ?? 'changes.error.unknown', { message: f.message });
  };
}

/**
 * Polls `changes_summary` every {@link CHANGES_POLL_MS} while mounted (the Inspector unmounts the
 * view when another tab is chosen). The next poll is scheduled only after the previous answer, so
 * a slow backend never gets overlapping calls; answers after unmount or a task switch are dropped.
 * A failure remembers whether the task was still being prepared when its request started, so a
 * "worktree not ready" answer from before the task started running is never shown as an error.
 * A changed `refreshKey` reads at once; an answer requested before the change is dropped and read
 * again, still one request at a time, so the key must change only on rare events (never per store change).
 */
function useChangesSummary(taskId: string | undefined, taskState: TaskState | undefined, refreshKey: string | undefined) {
  const [state, setState] = useState<{ summary?: ChangesSummary; failure?: Failure & { preparing: boolean } }>({});
  const current = useRef(taskState);
  current.current = taskState;
  const seenKey = useRef(refreshKey);
  const refresh = useRef<() => void>(() => undefined);
  // Must stay above the `refreshKey` effect: when both change, the new task's read already covers the new key.
  useEffect(() => {
    seenKey.current = refreshKey;
    setState({});
    if (taskId === undefined) return;
    let active = true;
    let timer: ReturnType<typeof setTimeout> | undefined;
    let reading = false;
    let outdated = false;
    const poll = () => {
      const preparing = isPreparing(current.current);
      reading = true;
      outdated = false;
      changesSummary(taskId)
        .then(summary => { if (active && !outdated) setState({ summary }); },
          (err: unknown) => { if (active && !outdated) setState(old => ({ summary: old.summary, failure: { ...toFailure(err), preparing } })); })
        .finally(() => {
          reading = false;
          if (!active) return;
          if (outdated) poll();
          else timer = setTimeout(poll, CHANGES_POLL_MS);
        });
    };
    refresh.current = () => {
      if (reading) {
        outdated = true;
        return;
      }
      clearTimeout(timer);
      poll();
    };
    poll();
    return () => {
      active = false;
      refresh.current = () => undefined;
      if (timer !== undefined) clearTimeout(timer);
    };
  }, [taskId]);
  useEffect(() => {
    if (seenKey.current === refreshKey) return;
    seenKey.current = refreshKey;
    refresh.current();
  }, [refreshKey]);
  return state;
}

type DiffState = { path: string; entry: string } & (
  | { status: 'loading' }
  | { status: 'ok'; diff: FileDiff }
  | { status: 'withheld'; key: MessageKey }
  | { status: 'failed'; failure: Failure });

type DiffLine = { kind: 'added' | 'removed' | 'context' | 'hunk' | 'meta'; sign: string; text: string };

/** Splits the unified diff body into sign + content; everything stays plain text. */
function diffLines(text: string): DiffLine[] {
  const lines = text.split('\n');
  if (lines[lines.length - 1] === '') lines.pop();
  return lines.map(line => {
    if (line.startsWith('+')) return { kind: 'added', sign: '+', text: line.slice(1) };
    if (line.startsWith('-')) return { kind: 'removed', sign: '−', text: line.slice(1) };
    if (line.startsWith(' ')) return { kind: 'context', sign: '', text: line.slice(1) };
    return { kind: line.startsWith('@@') ? 'hunk' : 'meta', sign: '', text: line };
  });
}

/**
 * Changes tab (P7-1b, UX-64): read-only Git status and per-file diff of the task's worktree, only
 * through `changes_summary` / `changes_file_diff`. Without a task it says so and calls nothing.
 * Sensitive and binary files are never requested. All content is rendered as text nodes.
 */
export function ChangesView({ taskId, taskState, refreshKey }: { taskId: string | undefined; taskState?: TaskState; refreshKey?: string }) {
  const tr = useT();
  const failureText = useFailureText();
  const { summary, failure: polled } = useChangesSummary(taskId, taskState, refreshKey);
  // A not-ready answer given while the task was preparing is stale once it is not: wait for the next poll instead of flashing an error.
  const outdated = polled?.preparing === true && polled.code === 'worktree_not_ready' && !isPreparing(taskState);
  const failure = outdated ? undefined : polled;
  const [diff, setDiff] = useState<DiffState>();
  const request = useRef(0);
  useEffect(() => {
    setDiff(undefined);
    return () => { request.current += 1; };
  }, [taskId]);

  const select = useCallback((file: ChangedFile) => {
    const id = ++request.current;
    const base = { path: file.path, entry: JSON.stringify(file) };
    if (file.sensitive || file.binary) {
      setDiff({ ...base, status: 'withheld', key: file.sensitive ? 'changes.sensitive' : 'changes.binaryFile' });
      return;
    }
    if (taskId === undefined) return;
    setDiff({ ...base, status: 'loading' });
    changesFileDiff(taskId, file.path).then(
      d => { if (request.current === id) setDiff({ ...base, status: 'ok', diff: d }); },
      (err: unknown) => { if (request.current === id) setDiff({ ...base, status: 'failed', failure: toFailure(err) }); });
  }, [taskId]);

  // A new summary: drop the diff of a file that left the change set, re-read one whose entry changed.
  useEffect(() => {
    if (!diff || !summary) return;
    const file = summary.changes.files.find(f => f.path === diff.path);
    if (!file) {
      request.current += 1;
      setDiff(undefined);
    } else if (JSON.stringify(file) !== diff.entry) {
      select(file);
    }
  }, [summary, diff, select]);

  if (taskId === undefined) return <div className="changes-note">{tr('changes.notLinked')}</div>;
  return <div className="changes-panel">
    {failure && (failure.code === 'worktree_not_ready' && isPreparing(taskState)
      ? <div className="changes-note" role="status" data-preparing>{tr('workspace.preparing')}</div>
      : <div className="changes-error" role="status">{failureText(failure)}{summary && ` ${tr('changes.stale')}`}</div>)}
    {!summary && !failure && (isPreparing(taskState)
      ? <div className="changes-note" role="status" data-preparing>{tr('workspace.preparing')}</div>
      : <div className="changes-note">{tr('changes.loading')}</div>)}
    {summary && <Summary summary={summary} diff={diff} onSelect={select}/>}
  </div>;
}

function upstreamText(tr: ReturnType<typeof useT>, u: UpstreamState): string {
  switch (u.kind) {
    case 'no_remote': return tr('changes.upstream.no_remote');
    case 'no_upstream': return tr('changes.upstream.no_upstream');
    case 'tracking': return tr('changes.upstream.tracking', { ahead: u.ahead, behind: u.behind, upstream: u.upstream });
    case 'gone': return tr('changes.upstream.gone', { upstream: u.upstream });
  }
}

function Summary({ summary, diff, onSelect }: { summary: ChangesSummary; diff?: DiffState; onSelect: (f: ChangedFile) => void }) {
  const tr = useT();
  const { status, changes } = summary;
  const hasBase = changes.base_sha !== undefined;
  const count = changes.files.length;
  return <>
    <div className="diff-summary">
      <span>{tr(hasBase ? 'changes.sinceBase' : 'changes.fileCount', { count })}</span>
      <span><b className="added">+{changes.added}</b> <b className="removed">−{changes.removed}</b></span>
    </div>
    {!hasBase && <div className="changes-note">{tr('changes.noBase')}</div>}
    <div className="changes-status">
      <span>{status.branch !== undefined ? tr('changes.branch', { branch: status.branch }) : tr(status.head_sha === undefined ? 'changes.unborn' : 'changes.detached')}</span>
      <span data-upstream>{upstreamText(tr, status.upstream)}</span>
      <span>{tr('changes.counts', {
        staged: status.staged, unstaged: status.unstaged, untracked: status.untracked,
        ignored: status.ignored_capped ? `${status.ignored}+` : status.ignored,
      })}</span>
      {status.conflicted > 0 && <span>{tr('changes.conflicted', { count: status.conflicted })}</span>}
    </div>
    {changes.files_capped && <div className="changes-note">{tr('changes.filesCapped', { count })}</div>}
    {count === 0
      ? <div className="changes-note">{tr(hasBase ? 'changes.empty.base' : 'changes.empty.noBase')}</div>
      : <ul className="changes-files" aria-label={tr('changes.files')}>
        {changes.files.map(file => {
          const [letter, label] = KINDS[file.kind];
          const open = diff?.path === file.path;
          const delta = file.binary ? tr('changes.binary')
            : file.added === undefined || file.removed === undefined ? tr('changes.notCounted')
              : `+${file.added} −${file.removed}`;
          return <li key={file.path}>
            <button type="button" className="changed-file" data-path={file.path} aria-pressed={open} onClick={() => onSelect(file)}>
              <span className={`change-letter change-${file.kind}`} aria-label={tr(label)} title={tr(label)}>{letter}</span>
              <span>{file.old_path !== undefined ? `${file.old_path} → ${file.path}` : file.path}</span>
              <span className="file-delta">{file.sensitive && `${tr('changes.sensitiveTag')} · `}{delta}</span>
            </button>
            {open && diff && <DiffBody state={diff}/>}
          </li>;
        })}
      </ul>}
  </>;
}

function DiffBody({ state }: { state: DiffState }) {
  const tr = useT();
  const failureText = useFailureText();
  if (state.status === 'loading') return <div className="changes-note" data-diff-state>{tr('changes.diffLoading')}</div>;
  if (state.status === 'withheld') return <div className="changes-note" data-diff-state>{tr(state.key)}</div>;
  if (state.status === 'failed') return <div className="changes-error" data-diff-state>{failureText(state.failure)}</div>;
  const lines = diffLines(state.diff.hunks_text);
  return <>
    {state.diff.truncated && <div className="changes-note">{tr('changes.truncated')}</div>}
    {lines.length === 0
      ? <div className="changes-note">{tr('changes.emptyDiff')}</div>
      : <div className="diff-code" role="group" aria-label={tr('changes.diffLabel', { path: state.path })}>
        {lines.map((line, i) => <div key={i} className={`diff-line ${line.kind}`}>
          <span className="diff-sign">{line.sign}</span><span className="diff-text">{line.text}</span>
        </div>)}
      </div>}
  </>;
}
