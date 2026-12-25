import { useRef, type Ref } from 'react';
import { FolderGit2, Layers3, Plus, Settings2 } from 'lucide-react';
import { useT } from '../i18n/context';
import type { MessageKey } from '../i18n/messages';
import type { TaskState } from '../ipc/contract';
import type { ProjectView } from '../ipc/projects';
import type { TaskView } from '../ipc/tasks';
import { TASK_GROUPS, groupTasks, type TaskGroup } from '../lib/groupTasks';
import { PolicyTierBadge } from './PolicyTierBadge';
import { useTierUpgrade } from './TierUpgradeNotice';

/** A new `TaskState` without a text fails `npm run typecheck` here. */
export const TASK_STATE_KEYS: Record<TaskState, MessageKey> = {
  queued: 'tasks.state.queued',
  preparing: 'tasks.state.preparing',
  running: 'tasks.state.running',
  awaiting_approval: 'tasks.state.awaiting_approval',
  verifying: 'tasks.state.verifying',
  review: 'tasks.state.review',
  pr: 'tasks.state.pr',
  ci: 'tasks.state.ci',
  completed: 'tasks.state.completed',
  interrupted: 'tasks.state.interrupted',
  failed: 'tasks.state.failed',
  cancelled: 'tasks.state.cancelled',
};

const GROUP_KEYS: Record<TaskGroup, MessageKey> = {
  needs_you: 'tasks.group.needs_you',
  running: 'tasks.group.running',
  queued: 'tasks.group.queued',
  done: 'tasks.group.done',
};

export interface TaskSidebarProps {
  projects: ProjectView[];
  /** Whether `projects` is known: only a read, error-free and empty list says "add a project first". Default `ready`. */
  projectsStatus?: 'loading' | 'error' | 'ready';
  selectedProjectId: string | null;
  /** The tasks of the selected project. */
  tasks: TaskView[];
  selectedTaskId: string | null;
  openedFailed: ReadonlySet<string>;
  onSelectProject: (id: string) => void;
  onSelectTask: (id: string) => void;
  onAddProject: () => void;
  onNewTask: () => void;
  onManageProjects: () => void;
  /** A project's tier was recorded here: read the projects again. */
  onProjectsChanged?: () => void;
  /** False while another modal is open: "Review" then opens no tier dialog. */
  canReviewTier?: () => boolean;
  /** True while the tier dialog of this sidebar is open. */
  onReviewingTier?: (open: boolean) => void;
  onOpenSettings: () => void;
  /** The shell returns focus here when Settings closes. */
  settingsRef?: Ref<HTMLButtonElement>;
  /** The shell moves focus here when the opener of the New task dialog is gone. */
  newTaskRef?: Ref<HTMLButtonElement>;
  /** The shell moves focus here when New task is disabled and its opener is gone. */
  addProjectRef?: Ref<HTMLButtonElement>;
}

/** Project switcher on top, then the tasks of the selected project in four fixed groups (P8-5 §1). */
export function TaskSidebar(props: TaskSidebarProps) {
  const tr = useT();
  const groups = groupTasks(props.tasks, props.openedFailed);
  const status = props.projectsStatus ?? 'ready';
  const needsProject = status === 'ready' && props.projects.length === 0;
  const activeProject = useRef<HTMLButtonElement>(null);
  const tierUpgrade = useTierUpgrade({
    project: props.projects.find(p => p.project_id === props.selectedProjectId),
    onChanged: props.onProjectsChanged,
    focusAfterSave: () => activeProject.current?.focus(),
    canReview: props.canReviewTier,
    onReviewingChange: props.onReviewingTier,
  });
  return <aside className="sidebar task-sidebar">
    <div className="side-heading">
      <div className="product-logo"><Layers3 size={19}/></div>
      <span className="product-wordmark">agentdock<span className="logo-period">.</span></span>
    </div>
    <div className="side-section" role="group" aria-label={tr('tasks.sidebar.projects')}>
      <div className="section-label">{tr('tasks.sidebar.projects')}
        <button ref={props.addProjectRef} type="button" onClick={props.onAddProject} aria-label={tr('tasks.sidebar.addProject')} title={tr('tasks.sidebar.addProject')}><Plus size={14}/></button>
      </div>
      {props.projects.length === 0 && <div className="empty-sidebar">{tr(status === 'loading' ? 'tasks.shell.loading' : status === 'error' ? 'tasks.sidebar.loadFailed' : 'tasks.sidebar.noProjects')}</div>}
      {props.projects.map(project => <div key={project.project_id} className="project-row"><button
        ref={project.project_id === props.selectedProjectId ? activeProject : undefined}
        type="button"
        className={`project-item ${project.project_id === props.selectedProjectId ? 'project-active' : ''}`}
        aria-current={project.project_id === props.selectedProjectId ? 'page' : undefined}
        onClick={() => props.onSelectProject(project.project_id)}
      ><FolderGit2 size={16}/><span>{project.name}</span></button><PolicyTierBadge tier={project.policy_tier} compact/></div>)}
      <button type="button" className="settings-link" onClick={props.onManageProjects}>{tr('tasks.sidebar.manage')}</button>
    </div>
    <div className="side-section session-section" role="group" aria-label={tr('tasks.sidebar.tasks')}>
      <button ref={props.newTaskRef} type="button" className="primary-button" disabled={needsProject}
        title={needsProject ? tr('tasks.sidebar.newTaskNeedsProject') : undefined}
        aria-describedby={needsProject ? 'new-task-needs-project' : undefined}
        onClick={props.onNewTask}><Plus size={14}/> {tr('tasks.sidebar.newTask')}</button>
      {needsProject && <span id="new-task-needs-project" className="visually-hidden">{tr('tasks.sidebar.newTaskNeedsProject')}</span>}
      {tierUpgrade.notice}
      {TASK_GROUPS.map(group => <div key={group} data-task-group={group}>
        <div className="section-label"><span>{tr(GROUP_KEYS[group])}</span> <b>{groups[group].length}</b></div>
        {groups[group].map(task => <button
          key={task.task_id}
          type="button"
          className={`session-item ${task.task_id === props.selectedTaskId ? 'session-selected' : ''}`}
          aria-current={task.task_id === props.selectedTaskId ? 'page' : undefined}
          onClick={() => props.onSelectTask(task.task_id)}
        ><span className="session-text"><strong>{task.title}</strong><small>{tr(TASK_STATE_KEYS[task.state])}</small></span></button>)}
      </div>)}
    </div>
    <div className="sidebar-bottom">
      <button ref={props.settingsRef} className="settings-link" type="button" title={tr('nav.settings')} onClick={props.onOpenSettings}><Settings2 size={16}/> {tr('nav.settings')}</button>
    </div>
    {tierUpgrade.dialog}
  </aside>;
}
