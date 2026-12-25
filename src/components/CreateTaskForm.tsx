import { useEffect, useRef, useState, type KeyboardEvent } from 'react';
import { useT } from '../i18n/context';
import type { MessageKey } from '../i18n/messages';
import { adaptersList, lastAdapterReports, type AdapterConfig } from '../ipc/adapters';
import type { ProjectView } from '../ipc/projects';
import { TASK_ERROR_CODES, taskCreate } from '../ipc/tasks';
import { ipcErrorCode } from '../ipc/trust';
import { PolicyTierBadge } from './PolicyTierBadge';
import { useTierUpgrade } from './TierUpgradeNotice';

/** The backend (`MAX_OBJECTIVE_CHARS`) counts characters, not UTF-16 units. */
export const OBJECTIVE_MAX = 20_000;
/** Same set as Rust `str::trim` / `char::is_whitespace` (`White_Space`): U+0085 counts, U+FEFF does not. */
const ONLY_WHITESPACE = /^\p{White_Space}*$/u;
export const ERROR_TEXT_CODES: readonly string[] = [...TASK_ERROR_CODES, 'starting', 'startup_failed'];

type AdapterStatus = 'passed' | 'failed' | 'untested';

function adapterStatus(id: string): AdapterStatus {
  const report = lastAdapterReports().get(id);
  if (report === undefined) return 'untested';
  return report.stage === 'done' && report.error_code === null ? 'passed' : 'failed';
}

const STATUS_KEYS: Record<AdapterStatus, MessageKey> = {
  passed: 'tasks.create.agentPassed',
  failed: 'tasks.create.agentFailed',
  untested: 'tasks.create.agentUntested',
};
const WARNING_KEYS: Record<Exclude<AdapterStatus, 'passed'>, MessageKey> = {
  failed: 'tasks.create.warnFailed',
  untested: 'tasks.create.warnUntested',
};

export interface CreateTaskFormProps {
  /** Live projects (`projects_list`). */
  projects: ProjectView[];
  initialProjectId?: string;
  initialAdapterId?: string;
  /** The new task, the project it was created in and the agent it uses; also called when the dialog was closed while the request ran. */
  onCreated: (taskId: string, projectId: string, adapterId: string) => void;
  onAddProject: () => void;
  /** A project's tier was recorded here: read the projects again. */
  onProjectsChanged?: () => void;
  onCancel?: () => void;
  /** True while the Add project dialog is open above this form; focus comes back here when it closes. */
  addProjectOpen?: boolean;
  /** Tells the shell while a request is running; the shell then refuses to open or close any New task dialog. */
  onBusyChange?: (busy: boolean) => void;
}

/**
 * The "New task" dialog: project, agent and objective; Enter never submits (the objective is multi-line).
 * While a request runs the dialog cannot be closed (Escape and Cancel are ignored), so there is never a second instance.
 */
export function CreateTaskForm(props: CreateTaskFormProps) {
  const tr = useT();
  const { projects } = props;
  const [projectChoice, setProjectChoice] = useState<string | null>(null);
  const [adapterChoice, setAdapterChoice] = useState<string | null>(null);
  const [adapters, setAdapters] = useState<AdapterConfig[] | null>(null);
  const [adaptersError, setAdaptersError] = useState(false);
  const [objective, setObjective] = useState('');
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string>();
  const [staleAdapter, setStaleAdapter] = useState(false);
  const [reloads, setReloads] = useState(0);
  /** The project is fixed once chosen at open: a project switch in the background must not move the drop-down. */
  const [lockedProject, setLockedProject] = useState<string | null>(null);
  const objectiveRef = useRef<HTMLTextAreaElement>(null);
  const addProjectButton = useRef<HTMLButtonElement>(null);
  const wasAddProjectOpen = useRef(false);
  const inFlight = useRef(false);
  const alive = useRef(true);
  const alertRef = useRef<HTMLParagraphElement>(null);
  const dialogRef = useRef<HTMLElement>(null);

  useEffect(() => {
    alive.current = true;
    objectiveRef.current?.focus();
    return () => {
      alive.current = false;
    };
  }, []);
  useEffect(() => {
    let current = true;
    adaptersList().then(file => {
      if (current) setAdapters(file.adapters);
    }, () => {
      if (current) setAdaptersError(true);
    });
    return () => {
      current = false;
    };
  }, [reloads]);
  useEffect(() => {
    const was = wasAddProjectOpen.current;
    wasAddProjectOpen.current = props.addProjectOpen === true;
    // Later than the shell's own effects: the form is inert while the Add project dialog is on top.
    if (was && props.addProjectOpen !== true) setTimeout(() => (addProjectButton.current ?? objectiveRef.current)?.focus(), 0);
  }, [props.addProjectOpen]);
  const reloadAdapters = () => {
    setAdapters(null);
    setAdaptersError(false);
    setStaleAdapter(false);
    setReloads(n => n + 1);
  };

  const live = (id: string | null | undefined) => id != null && projects.some(p => p.project_id === id) ? id : undefined;
  const fallbackProject = live(props.initialProjectId) ?? projects[0]?.project_id ?? '';
  const projectId = live(projectChoice) ?? live(lockedProject) ?? fallbackProject;
  useEffect(() => {
    if (lockedProject === null && fallbackProject !== '') setLockedProject(fallbackProject);
  }, [lockedProject, fallbackProject]);
  const project = projects.find(p => p.project_id === projectId);
  const tierUpgrade = useTierUpgrade({
    project, disabled: busy, onChanged: props.onProjectsChanged, focusAfterSave: () => objectiveRef.current?.focus(),
  });
  const list = adapters ?? [];
  const known = (id: string | null | undefined) => id != null && list.some(a => a.id === id) ? id : undefined;
  /** Without an explicit choice: last used and passed, any passed, last used and untested, any untested, else none (never a failed one). */
  const preselected = () => {
    const last = known(props.initialAdapterId);
    const lastStatus = last === undefined ? undefined : adapterStatus(last);
    if (lastStatus === 'passed') return last;
    const passed = list.find(a => adapterStatus(a.id) === 'passed');
    if (passed !== undefined) return passed.id;
    if (lastStatus === 'untested') return last;
    return list.find(a => adapterStatus(a.id) === 'untested')?.id;
  };
  const adapterId = known(adapterChoice) ?? preselected() ?? '';
  const status = adapterId === '' ? null : adapterStatus(adapterId);
  const noUsableAgent = adapters !== null && list.length > 0 && adapterId === '';

  const count = Array.from(objective).length;
  const tooLong = count > OBJECTIVE_MAX;
  const valid = projectId !== '' && adapterId !== '' && !ONLY_WHITESPACE.test(objective) && !tooLong;

  const submit = async () => {
    if (inFlight.current || !valid) return;
    inFlight.current = true;
    props.onBusyChange?.(true);
    setBusy(true);
    setError(undefined);
    setStaleAdapter(false);
    let taskId: string | undefined;
    try {
      taskId = await taskCreate(projectId, adapterId, objective);
    } catch (err) {
      if (alive.current) {
        const code = ipcErrorCode(err);
        const message = typeof err === 'object' && err !== null && typeof (err as { message?: unknown }).message === 'string'
          ? (err as { message: string }).message
          : String(err);
        setStaleAdapter(code === 'adapter_unavailable' || code === 'adapter_not_allowed' || code === 'adapter_terms_unconfirmed');
        setError(code !== undefined && ERROR_TEXT_CODES.includes(code)
          ? tr(`tasks.error.${code}` as MessageKey, { message })
          : tr('tasks.error.unknown', { message }));
      }
    }
    try {
      // Outside the try above: the task exists now, so a throwing callback must never show "creation failed".
      if (taskId !== undefined) props.onCreated(taskId, projectId, adapterId);
    } catch (err) {
      console.error('CreateTaskForm onCreated threw', err);
    } finally {
      inFlight.current = false;
      props.onBusyChange?.(false);
      if (alive.current) setBusy(false);
    }
  };
  useEffect(() => {
    if (error !== undefined) alertRef.current?.focus();
  }, [error]);

  function trapTab(event: KeyboardEvent<HTMLElement>) {
    if (event.key !== 'Tab' || event.nativeEvent.isComposing) return;
    const dialog = dialogRef.current;
    if (!dialog) return;
    const focusable = [...dialog.querySelectorAll<HTMLElement>('button:not([disabled]), select:not([disabled]), textarea:not([disabled]), input:not([disabled]), [tabindex]:not([tabindex="-1"])')];
    if (focusable.length === 0) { event.preventDefault(); return; }
    const first = focusable[0]!;
    const last = focusable[focusable.length - 1]!;
    const outside = !dialog.contains(document.activeElement);
    if (event.shiftKey && (document.activeElement === first || outside)) { event.preventDefault(); last.focus(); }
    else if (!event.shiftKey && (document.activeElement === last || outside)) { event.preventDefault(); first.focus(); }
  }

  return <div className="switcher-backdrop" data-create-task>
    <section
      ref={dialogRef}
      tabIndex={-1}
      className="switcher create-task"
      role="dialog"
      aria-modal="true"
      aria-labelledby="create-task-title"
      onKeyDown={event => {
        trapTab(event);
        if (event.key !== 'Escape' || event.nativeEvent.isComposing) return;
        event.preventDefault();
        event.stopPropagation();
        if (!busy) props.onCancel?.();
      }}
    >
      <form className="adapter-manual" aria-labelledby="create-task-title" onSubmit={event => event.preventDefault()}>
        <h3 id="create-task-title">{tr('tasks.create.title')}</h3>
        <div className="adapter-field">
          {projects.length === 0
            ? <><span>{tr('tasks.create.project')}</span><p>{tr('tasks.create.noProject')} <button ref={addProjectButton} type="button" className="secondary-button small" onClick={props.onAddProject}>{tr('tasks.sidebar.addProject')}</button></p></>
            : <><label htmlFor="create-task-project">{tr('tasks.create.project')}</label><select id="create-task-project" value={projectId} onChange={e => setProjectChoice(e.target.value)}>
              {projects.map(p => <option key={p.project_id} value={p.project_id}>{p.name}</option>)}
            </select></>}
          {project !== undefined && <PolicyTierBadge tier={project.policy_tier}/>}
          {tierUpgrade.notice}
        </div>
        <div className="adapter-field">
          {adaptersError
            ? <><span>{tr('tasks.create.agent')}</span><p role="alert">{tr('tasks.create.agentsFailed')}</p></>
            : adapters === null
              ? <><span>{tr('tasks.create.agent')}</span><p>{tr('adapters.loading')}</p></>
              : list.length === 0
                ? <><span>{tr('tasks.create.agent')}</span><p>{tr('adapters.none')} {tr('tasks.create.agentsHint')}</p></>
                : <><label htmlFor="create-task-agent">{tr('tasks.create.agent')}</label><select id="create-task-agent" value={adapterId} aria-describedby={noUsableAgent ? 'create-task-no-agent' : undefined} onChange={e => setAdapterChoice(e.target.value)}>
                  {adapterId === '' && <option value="">{tr('tasks.create.agentPlaceholder')}</option>}
                  {list.map(a => <option key={a.id} value={a.id}>{a.label} {tr(STATUS_KEYS[adapterStatus(a.id)])}</option>)}
                </select></>}
          {(adaptersError || staleAdapter) && <button type="button" className="secondary-button small" onClick={reloadAdapters}>{tr('tasks.create.reload')}</button>}
          {noUsableAgent && <p id="create-task-no-agent" className="adapter-warning" role="status">{tr('tasks.create.noUsableAgent')}</p>}
          {status !== null && status !== 'passed' && <p className="adapter-warning" role="status">{tr(WARNING_KEYS[status])}</p>}
        </div>
        <div className="adapter-field">
          <label htmlFor="create-task-objective">{tr('tasks.create.objective')}</label>
          <textarea
            id="create-task-objective"
            ref={objectiveRef}
            rows={8}
            value={objective}
            onChange={e => setObjective(e.target.value)}
            aria-describedby="create-task-count"
          />
          <small id="create-task-count" aria-live="polite">
            {tr('tasks.create.count', { count: count.toLocaleString('en-US'), max: OBJECTIVE_MAX.toLocaleString('en-US') })}
            {tooLong && <> {tr('tasks.create.tooLong', { max: OBJECTIVE_MAX.toLocaleString('en-US') })}</>}
          </small>
        </div>
        {error !== undefined && <p ref={alertRef} tabIndex={-1} className="adapter-error" role="alert">{error}</p>}
        <div className="composer-buttons">
          <button type="button" className="primary-button" disabled={busy || !valid} onClick={() => void submit()}>
            {tr(busy ? 'tasks.create.creating' : 'tasks.create.submit')}
          </button>
          {props.onCancel !== undefined && <button type="button" className="secondary-button" disabled={busy} onClick={props.onCancel}>{tr('projects.cancel')}</button>}
        </div>
      </form>
    </section>
    {tierUpgrade.dialog}
  </div>;
}
