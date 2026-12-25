import { useEffect, useId, useRef, useState } from 'react';
import { useT } from '../i18n/context';
import type { MessageKey } from '../i18n/messages';
import { ipcErrorCode } from '../ipc/trust';
import { PROJECT_ERROR_CODES, projectRegister, type ProjectErrorCode, type ProjectView } from '../ipc/projects';

export interface AddProjectFormProps {
  onAdded: (view: ProjectView) => void;
  onCancel?: () => void;
  /** Called with true while `project_register` is running, so a dialog around the form can refuse to close. */
  onBusyChange?: (busy: boolean) => void;
}

export const PROJECT_ERROR_KEYS: Record<ProjectErrorCode, MessageKey> = {
  not_found: 'projects.error.not_found',
  not_repo_root: 'projects.error.not_repo_root',
  already_registered: 'projects.error.already_registered',
  nested_path: 'projects.error.nested_path',
  unknown_project: 'projects.error.unknown_project',
  has_open_tasks: 'projects.error.has_open_tasks',
  bad_name: 'projects.error.bad_name',
  untrusted_repo_config: 'projects.error.untrusted_repo_config',
  git_failed: 'projects.error.git_failed',
  store_failed: 'projects.error.store_failed',
  assessment_changed: 'projects.error.assessment_changed',
  lower_not_confirmed: 'projects.error.lower_not_confirmed',
  trust_failed: 'projects.error.trust_failed',
  bad_tier: 'projects.error.bad_tier',
};

function errorMessage(err: unknown): string {
  if (typeof err === 'object' && err !== null && typeof (err as { message?: unknown }).message === 'string') {
    return (err as { message: string }).message;
  }
  return String(err);
}

/** The text shown for a rejected project command: the code's own message plus the backend detail. */
export function projectErrorText(tr: ReturnType<typeof useT>, err: unknown): string {
  const code = ipcErrorCode(err);
  const known = (PROJECT_ERROR_CODES as readonly string[]).includes(code ?? '');
  return known
    ? tr(PROJECT_ERROR_KEYS[code as ProjectErrorCode], { detail: errorMessage(err) })
    : tr('projects.error.other', { detail: errorMessage(err) });
}

/** The path is sent exactly as typed; the backend trims, canonicalizes and checks it (P2-9b). */
export function AddProjectForm({ onAdded, onCancel, onBusyChange }: AddProjectFormProps) {
  const tr = useT();
  const [path, setPath] = useState('');
  const [name, setName] = useState('');
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string>();
  const pathId = useId();
  const nameId = useId();
  const active = useRef(true);
  useEffect(() => {
    active.current = true;
    return () => {
      active.current = false;
    };
  }, []);

  useEffect(() => { onBusyChange?.(busy); }, [busy, onBusyChange]);

  const submit = async () => {
    setBusy(true);
    setError(undefined);
    try {
      const view = await projectRegister(path, name.trim() === '' ? undefined : name);
      if (!active.current) return;
      setPath('');
      setName('');
      onAdded(view);
    } catch (err) {
      if (active.current) setError(projectErrorText(tr, err));
    } finally {
      if (active.current) setBusy(false);
    }
  };

  return <form className="adapter-manual" aria-labelledby="add-project-title" onSubmit={e => {
    e.preventDefault();
    void submit();
  }}>
    <h3 id="add-project-title">{tr('projects.add.title')}</h3>
    <div className="adapter-field">
      <label htmlFor={pathId}>{tr('projects.add.path')}</label>
      <input id={pathId} type="text" value={path} onChange={e => setPath(e.target.value)}
        placeholder="C:\src\my-repo" spellCheck={false} autoComplete="off"/>
      <small>{tr('projects.add.pathHint')}</small>
    </div>
    <div className="adapter-field">
      <label htmlFor={nameId}>{tr('projects.add.name')}</label>
      <input id={nameId} type="text" value={name} onChange={e => setName(e.target.value)} autoComplete="off"/>
    </div>
    {error !== undefined && <p className="adapter-error" role="alert">{error}</p>}
    <div className="composer-buttons">
      <button type="submit" className="primary-button" disabled={busy || path.trim() === ''}>
        {tr(busy ? 'projects.add.adding' : 'projects.add.submit')}
      </button>
      {onCancel !== undefined && <button type="button" className="secondary-button" disabled={busy} onClick={onCancel}>{tr('projects.cancel')}</button>}
    </div>
  </form>;
}
