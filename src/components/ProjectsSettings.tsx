import { useCallback, useEffect, useState } from 'react';
import { useT } from '../i18n/context';
import { projectsList, type ProjectView } from '../ipc/projects';
import { AddProjectDialog } from './AddProjectDialog';
import { ProjectList } from './ProjectList';

/** Settings → Projects (P8-5a): every live project with removal, and "Add project". */
export function ProjectsSettings({ onChanged }: { onChanged?: () => void }) {
  const tr = useT();
  const [projects, setProjects] = useState<ProjectView[]>([]);
  const [adding, setAdding] = useState(false);
  const [failure, setFailure] = useState<string>();
  const load = useCallback(() => {
    projectsList().then(list => { setProjects(list); setFailure(undefined); }, (err: unknown) => setFailure(err instanceof Error ? err.message : String((err as { message?: unknown } | null)?.message ?? 'unknown')));
  }, []);
  useEffect(load, [load]);
  const changed = () => { load(); onChanged?.(); };
  return <div>
    {failure !== undefined && <p role="alert">{tr('tasks.shell.loadFailed', { message: failure })}</p>}
    <ProjectList projects={projects} onRemoved={changed} onTierChanged={changed}/>
    <button type="button" className="primary-button" onClick={() => setAdding(true)}>{tr('tasks.sidebar.addProject')}</button>
    {adding && <AddProjectDialog onAdded={() => { setAdding(false); changed(); }} onClose={() => setAdding(false)}/>}
  </div>;
}
