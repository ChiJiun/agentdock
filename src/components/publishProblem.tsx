import type { ReactElement } from 'react';
import { useT } from '../i18n/context';
import type { MessageKey } from '../i18n/messages';
import { publishFailureOf, type PublishFailure } from '../ipc/publish';
import { TASK_ERROR_CODES } from '../ipc/tasks';
import { ipcErrorCode } from '../ipc/trust';

type Translate = ReturnType<typeof useT>;
/** Which commands rejected: those of `ipc/publish.ts`, or the task commands of `ipc/ci.ts`. Both use some of the same codes. */
export type PublishFamily = 'publish' | 'task';

const TASK_TEXT_CODES: readonly string[] = [...TASK_ERROR_CODES, 'starting', 'startup_failed'];

function publishText(tr: Translate, failure: PublishFailure): string {
  return `${tr(`publish.error.${failure.code}`)} ${tr(`publish.fix.${failure.code}`)}`;
}

/** What went wrong and what to do. The backend's English `message` is shown only for a task command, where the text asks for it. */
export function problemText(tr: Translate, err: unknown, family: PublishFamily): string {
  const failure = publishFailureOf(err);
  if (family === 'publish') return failure === undefined ? tr('publish.error.unknown') : publishText(tr, failure);
  const code = ipcErrorCode(err);
  if (code === 'transition_refused') return tr('pr.error.changed');
  if (code === 'ci_not_accepted') return tr('ci.notAccepted');
  const raw = (err as { message?: unknown } | null | undefined)?.message;
  const message = typeof raw === 'string' ? raw : String(err);
  if (code !== undefined && TASK_TEXT_CODES.includes(code)) return tr(`tasks.error.${code}` as MessageKey, { message });
  if (failure !== undefined) return publishText(tr, failure);
  return tr('tasks.error.unknown', { message });
}

/** The data of a publish failure. Repository text: text nodes only. */
export function PublishDetails({ failure }: { failure: PublishFailure }): ReactElement | null {
  const tr = useT();
  const { branch, sha, files = [], filesOmitted = 0 } = failure;
  if (branch === undefined && sha === undefined && files.length === 0) return null;
  return <div className="publish-details">
    {branch !== undefined && <p>{tr('pr.detail.branch', { branch })}</p>}
    {sha !== undefined && <p>{tr('pr.detail.commit', { sha: sha.slice(0, 12) })}</p>}
    {files.length > 0 && <>
      <p>{tr('pr.detail.files')}</p>
      <ul>
        {files.map((file, n) => <li key={n}><code>{file.path}</code>{file.commit !== undefined && <small> {file.commit.slice(0, 12)}</small>}</li>)}
        {filesOmitted > 0 && <li>{tr('pr.detail.moreFiles', { count: filesOmitted })}</li>}
      </ul>
    </>}
  </div>;
}
