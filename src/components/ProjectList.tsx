import { useEffect, useRef, useState } from 'react';
import { useT } from '../i18n/context';
import { projectRemove, type ProjectView } from '../ipc/projects';
import { projectErrorText } from './AddProjectForm';
import { PolicyTierBadge } from './PolicyTierBadge';
import { PolicyTierDialog } from './PolicyTierDialog';

export interface ProjectListProps {
  projects: ProjectView[];
  onRemoved: (projectId: string) => void;
  /** A project's tier was recorded: read the projects again. */
  onTierChanged: () => void;
}

/**
 * The host of a remote URL (`https://host/...`, `ssh://user@host:22/...`, `git@host:owner/repo`);
 * `undefined` for anything else. Only the host is shown, never the full remote.
 */
export function remoteHost(remote: string): string | undefined {
  const withScheme = /^[a-z][a-z0-9+.-]*:\/\/([^/?#]*)/i.exec(remote);
  if (withScheme) {
    const authority = withScheme[1]!;
    const host = authority.slice(authority.lastIndexOf('@') + 1).replace(/:\d*$/, '');
    return host === '' ? undefined : host;
  }
  const scp = /^(?:[^@/\\]+@)?([^:/\\]+):/.exec(remote);
  // A single letter before `:` is a Windows drive, not a host.
  if (scp && scp[1]!.length > 1) return scp[1];
  return undefined;
}

function idElementId(projectId: string): string {
  return `project-id-${projectId}`;
}

export function ProjectList({ projects, onRemoved, onTierChanged }: ProjectListProps) {
  const tr = useT();
  const [removing, setRemoving] = useState<ProjectView>();
  const [tiering, setTiering] = useState<ProjectView>();
  const [notice, setNotice] = useState<string>();
  const [copied, setCopied] = useState<string>();
  const active = useRef(true);
  useEffect(() => {
    active.current = true;
    return () => {
      active.current = false;
    };
  }, []);

  const remove = async (project: ProjectView) => {
    setRemoving(undefined);
    setNotice(undefined);
    try {
      await projectRemove(project.project_id);
      if (active.current) onRemoved(project.project_id);
    } catch (err) {
      if (active.current) setNotice(projectErrorText(tr, err));
    }
  };

  const copy = async (projectId: string) => {
    try {
      await navigator.clipboard.writeText(projectId);
      if (active.current) setCopied(projectId);
    } catch {
      if (!active.current) return;
      const code = document.getElementById(idElementId(projectId));
      const selection = window.getSelection();
      if (code !== null && selection !== null) {
        const range = document.createRange();
        range.selectNodeContents(code);
        selection.removeAllRanges();
        selection.addRange(range);
      }
      setNotice(tr('projects.list.copyFailed'));
    }
  };

  return <section aria-labelledby="project-list-title">
    <h3 id="project-list-title">{tr('projects.list.title')}</h3>
    {notice !== undefined && <p role="alert">{notice}</p>}
    {projects.length === 0
      ? <p>{tr('projects.list.empty')}</p>
      : <ul>{projects.map(p => {
        const host = p.remote_origin === undefined ? undefined : remoteHost(p.remote_origin);
        return <li key={p.project_id} data-project-id={p.project_id}>
          <strong>{p.name}</strong> · <span>{p.local_path}</span>
          {' · '}<span data-testid="project-remote">{host ?? tr('projects.list.noRemoteHost')}</span>
          {' · '}<PolicyTierBadge tier={p.policy_tier}/>
          <div>
            <small>{tr('projects.list.projectId')} <code id={idElementId(p.project_id)}>{p.project_id}</code></small>{' '}
            <button type="button" onClick={() => void copy(p.project_id)}>
              {tr(copied === p.project_id ? 'projects.list.copied' : 'projects.list.copyId')}
            </button>{' '}
            <small>{tr('projects.list.copyHint')}</small>
          </div>
          <button type="button" onClick={() => setTiering(p)}>{tr('projects.list.changeTier')}</button>{' '}
          <button type="button" onClick={() => setRemoving(p)}>{tr('projects.list.remove')}</button>
        </li>;
      })}</ul>}
    {tiering !== undefined && <PolicyTierDialog projectId={tiering.project_id} projectName={tiering.name} onChanged={onTierChanged} onClose={() => setTiering(undefined)}/>}
    {removing !== undefined && <div className="switcher-backdrop">
      <section className="switcher" role="dialog" aria-modal="true" aria-labelledby="project-remove-title">
        <h2 id="project-remove-title">{tr('projects.remove.title', { name: removing.name })}</h2>
        <p>{tr('projects.remove.body')}</p>
        <div className="composer-buttons">
          <button type="button" className="primary-button" onClick={() => void remove(removing)}>{tr('projects.remove.confirm')}</button>
          <button type="button" onClick={() => setRemoving(undefined)}>{tr('projects.cancel')}</button>
        </div>
      </section>
    </div>}
  </section>;
}
