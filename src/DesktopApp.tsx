import { Fragment, useCallback, useEffect, useMemo, useReducer, useRef, useState, type KeyboardEvent as ReactKeyboardEvent } from 'react';
import { Bell, Bot, ChevronRight, FileDiff, FolderGit2, Globe2, MonitorCog, PanelRightClose, Plus } from 'lucide-react';
import { AcceptanceChecklist } from './components/AcceptanceChecklist';
import { AddProjectDialog } from './components/AddProjectDialog';
import { AttentionInbox, inboxRows, rowCounts, type InboxRow } from './components/AttentionInbox';
import { ChangesView } from './components/ChangesPanel';
import { ChecksTab, failedCount, useChecksPolling } from './components/ChecksPanel';
import { CommitDialog } from './components/CommitDialog';
import { CreateTaskForm } from './components/CreateTaskForm';
import { EnvironmentPanel, useEnvironmentReport } from './components/EnvironmentPanel';
import { FailedTaskNotice } from './components/FailedTaskNotice';
import { FindingsPanel, forgetSends, type ReviewDrafts } from './components/FindingsPanel';
import { InboxBadge, badgeLabel } from './components/InboxBadge';
import { InterruptedTaskNotice } from './components/InterruptedTaskNotice';
import { LanguageSettingsPanel } from './components/LanguageSettingsPanel';
import { PrPhasePanel } from './components/PrPhasePanel';
import { notePrTasks, showsPrPanel, type PrWorks } from './components/prWorks';
import { SettingsView } from './components/SettingsView';
import { StartupGate } from './components/StartupBanner';
import { UpdateBanner } from './components/UpdateBanner';
import { isUpdateDialogOpen, useUpdateDialogOpen } from './hooks/useUpdateInstalling';
import { TASK_STATE_KEYS, TaskSidebar } from './components/TaskSidebar';
import { TaskActions } from './components/TaskActions';
import { TaskDoneActions } from './components/TaskDoneActions';
import { TaskSessionPane } from './components/TaskSessionPane';
import { TranscriptView } from './components/TranscriptView';
import { useAcknowledgeOpened, useInbox, type Shown } from './hooks/useInbox';
import { useStoreChanges } from './hooks/useStoreChanges';
import { LanguageProvider, useT } from './i18n/context';
import { loadLanguageSettings, resolveUiLocale, saveLanguageSettings, type LanguageSettings } from './i18n/language';
import { visibleItems } from './ipc/attention';
import type { TaskState } from './ipc/contract';
import { projectsList, type ProjectView } from './ipc/projects';
import { tasksList, type TaskView } from './ipc/tasks';

/** A UI preference only; the registry (`projects_list`) stays the authority. */
export const SELECTED_PROJECT_KEY = 'agentdock.selectedProject.v1';
/** The agent of the last task created here; `CreateTaskForm` ignores it when that agent no longer exists. */
export const LAST_ADAPTER_KEY = 'agentdock.lastAdapter.v1';
/** One retry after a failed read (startup may not be finished); after that `useStoreChanges`' fallback tick is the only retry. */
export const RETRY_MS = 1500;
const DEFINABLE: readonly TaskState[] = ['queued', 'preparing', 'running'];

function storedProject(): string | null {
  try { return window.localStorage.getItem(SELECTED_PROJECT_KEY); } catch { return null; }
}
function storeProject(id: string): void {
  try { window.localStorage.setItem(SELECTED_PROJECT_KEY, id); } catch { /* a preference only */ }
}

function storedAdapter(): string | null {
  try { return window.localStorage.getItem(LAST_ADAPTER_KEY); } catch { return null; }
}
function storeAdapter(id: string): void {
  try { window.localStorage.setItem(LAST_ADAPTER_KEY, id); } catch { /* a preference only */ }
}

type InspectorTab = 'changes' | 'checks' | 'acceptance' | 'findings';
const TAB_ORDER: InspectorTab[] = ['changes', 'checks', 'acceptance', 'findings'];

function DesktopInspector({ task, commitEpoch, findingsAsk, reviewDrafts, onClose, onChanged, onConfirmingChange, onOpenChecksSettings }: { task: TaskView; commitEpoch: number; findingsAsk: number; reviewDrafts: ReviewDrafts; onClose: () => void; onChanged: () => void; onConfirmingChange: (open: boolean) => void; onOpenChecksSettings: () => void }) {
  const tr = useT();
  const inReview = task.state === 'review';
  const [tab, setTab] = useState<InspectorTab>(inReview ? 'findings' : 'changes');
  // The review verdict is what the user acts on: show it when a task in review is selected or enters review.
  useEffect(() => { if (inReview) setTab('findings'); }, [task.task_id, inReview]);
  // Each press of "Review results": the Inspector may be open on another tab.
  useEffect(() => { if (findingsAsk > 0 && inReview) setTab('findings'); }, [findingsAsk]);
  const verifying = task.state === 'verifying';
  const polled = useChecksPolling(task.task_id, tab === 'checks' || verifying, task.state);
  const failed = failedCount(polled.checks);
  // A check that ends without a state change (failed, held) is seen only here. Not the store version: other tasks bump it constantly.
  const finished = verifying && polled.loaded ? polled.checks.filter(c => c.state !== 'running').map(c => c.check_id).join() : undefined;
  // The first list is a baseline: counting it would drop the changes read already in flight.
  const [ends, setEnds] = useState({ finished, count: 0 });
  if (ends.finished !== finished) setEnds({ finished, count: ends.count + (ends.finished !== undefined && finished !== undefined ? 1 : 0) });
  const labels: Record<InspectorTab, string> = {
    changes: tr('inspector.changes'),
    checks: failed > 0 ? tr('inspector.checksFailed', { count: failed }) : tr('inspector.checks'),
    acceptance: tr('inspector.acceptance'),
    findings: tr('inspector.findings'),
  };
  function handleTabKeys(event: ReactKeyboardEvent<HTMLDivElement>) {
    if (event.altKey || event.ctrlKey || event.metaKey || event.shiftKey || event.nativeEvent.isComposing) return;
    const current = TAB_ORDER.indexOf(tab);
    let next = current;
    if (event.key === 'ArrowRight') next = (current + 1) % TAB_ORDER.length;
    else if (event.key === 'ArrowLeft') next = (current + TAB_ORDER.length - 1) % TAB_ORDER.length;
    else if (event.key === 'Home') next = 0;
    else if (event.key === 'End') next = TAB_ORDER.length - 1;
    else return;
    event.preventDefault();
    setTab(TAB_ORDER[next]!);
    event.currentTarget.querySelectorAll<HTMLButtonElement>('[role="tab"]')[next]?.focus();
  }
  return <aside className="inspector">
    <div className="inspector-header"><strong>{tr('inspector.workspace')}</strong><button className="icon-button" onClick={onClose} aria-label={tr('inspector.close')} title={tr('inspector.close')}><PanelRightClose size={17}/></button></div>
    <div className="inspector-tabs" role="tablist" aria-label={tr('inspector.tabs')} onKeyDown={handleTabKeys}>
      {TAB_ORDER.map(id => <button key={id} id={`inspector-tab-${id}`} role="tab" tabIndex={tab === id ? 0 : -1} aria-selected={tab === id} aria-controls="inspector-pane" onClick={() => setTab(id)}>{labels[id]}</button>)}
    </div>
    <div className="inspector-body" id="inspector-pane" role="tabpanel" aria-labelledby={`inspector-tab-${tab}`}>
      {tab === 'changes' && <ChangesView taskId={task.task_id} taskState={task.state} refreshKey={`${task.state}|${commitEpoch}|${ends.count}`}/>}
      {tab === 'checks' && <ChecksTab taskId={task.task_id} taskState={task.state} poll={polled} onOpenSettings={onOpenChecksSettings}/>}
      {tab === 'acceptance' && <AcceptanceChecklist
        key={task.task_id}
        taskId={task.task_id}
        checklist={task.acceptance ?? undefined}
        canDefine={DEFINABLE.includes(task.state)}
        taskState={task.state}
        onChanged={onChanged}
        onConfirmingChange={onConfirmingChange}
      />}
      {tab === 'findings' && <FindingsPanel task={task} drafts={reviewDrafts} onChanged={onChanged}/>}
    </div>
  </aside>;
}

function DesktopWorkspace({ settings, onSettings }: { settings: LanguageSettings; onSettings: (s: LanguageSettings) => void }) {
  const tr = useT();
  const uiLocale = resolveUiLocale(settings);
  const { version } = useStoreChanges();
  const [reload, setReload] = useState(0);
  const refetch = useCallback(() => setReload(n => n + 1), []);
  const [projects, setProjects] = useState<ProjectView[]>([]);
  const [tasks, setTasks] = useState<TaskView[]>([]);
  const [loaded, setLoaded] = useState(false);
  /** True from the press of "Try again" after a failed first load until that read is answered. */
  const [retrying, setRetrying] = useState(false);
  const retryButton = useRef<HTMLButtonElement>(null);
  const wasRetrying = useRef(false);
  const [loadError, setLoadError] = useState<string>();
  const [storedId, setStoredId] = useState<string | null>(storedProject);
  const [lastAdapter, setLastAdapter] = useState<string | null>(storedAdapter);
  const [taskId, setTaskId] = useState<string | null>(null);
  const [openedFailed, setOpenedFailed] = useState<ReadonlySet<string>>(() => new Set());
  const [addingProject, setAddingProject] = useState(false);
  const [creatingTask, setCreatingTask] = useState<number | null>(null);
  const [commit, setCommit] = useState<{ gen: number; taskId: string } | null>(null);
  const [commitEpoch, endCommit] = useReducer((n: number) => n + 1, 0);
  const dialogGen = useRef(0);
  /** True from the moment a New task request is sent until its result is handled; no dialog can open or close meanwhile. */
  const createInFlight = useRef(false);
  /** Same for the commit dialog: from the click on "Commit and run checks" until its result is handled. */
  const commitInFlight = useRef(false);
  const commitOpener = useRef<HTMLElement | null>(null);
  /** Generation of the commit dialog only; the New task dialog has its own (`dialogGen`), so neither can close the other. */
  const commitGen = useRef(0);
  const selectedTaskId = useRef<string | null>(null);
  /** Mirrors of the modal state, read by callbacks that outlive the render they were made in (the Done button's summary read). */
  const modals = useRef({ creating: false, adding: false, settings: false, commit: false, tier: false });
  const shell = useRef<HTMLDivElement>(null);
  const taskOpener = useRef<HTMLElement | null>(null);
  const newTaskButton = useRef<HTMLButtonElement>(null);
  const addProjectButton = useRef<HTMLButtonElement>(null);
  const [settingsOpen, setSettingsOpen] = useState<{ section?: string; projectId?: string } | null>(null);
  /** The tier dialog the sidebar opens (`useTierUpgrade`); the sidebar owns it, the shell only knows that it is open. */
  const [reviewingTier, setReviewingTier] = useState(false);
  /** These two dialogs belong to their components as well. */
  const [reviewingTrust, setReviewingTrust] = useState(false);
  const [confirmingAcceptance, setConfirmingAcceptance] = useState(false);
  const updateDialogOpen = useUpdateDialogOpen();
  const [envOpen, setEnvOpen] = useState(false);
  const [languageOpen, setLanguageOpen] = useState(false);
  const [monitorOpen, setMonitorOpen] = useState(false);
  const inbox = useInbox(version, reload);
  const [shown, setShown] = useState<Shown | null>(null);
  /** The inbox row pressed last, until another task or project is chosen. */
  const [opened, setOpened] = useState<{ sessionId: string } | null>(null);
  const heading = useRef<HTMLHeadingElement>(null);
  const focusHeading = useRef(false);
  const [showInspector, setShowInspector] = useState(true);
  const [findingsAsk, askFindings] = useReducer((n: number) => n + 1, 0);
  const reviewDrafts = useRef<ReviewDrafts>(new Map());
  // Here and not only in `FindingsPanel`, which may be closed while the task leaves `review` and comes back.
  useEffect(() => forgetSends(reviewDrafts.current, id => tasks.some(t => t.task_id === id && t.state === 'review')), [tasks]);
  const prWorks = useRef<PrWorks>(new Map());
  const env = useEnvironmentReport(true);
  const settingsButton = useRef<HTMLButtonElement>(null);
  const langButton = useRef<HTMLButtonElement>(null);
  const bell = useRef<HTMLButtonElement>(null);

  // A response older than one already applied is dropped; an older one that arrives first is still
  // applied, so a burst of store-changed events cannot starve the lists (same scheme as ApprovalsView).
  const seq = useRef({ started: 0, applied: 0, retries: 0 });
  const mounted = useRef(true);
  const retryTimer = useRef<ReturnType<typeof setTimeout>>(undefined);
  useEffect(() => {
    mounted.current = true;
    return () => { mounted.current = false; clearTimeout(retryTimer.current); };
  }, []);
  useEffect(() => {
    const id = ++seq.current.started;
    Promise.all([projectsList(), tasksList()]).then(([p, t]) => {
      if (!mounted.current || id < seq.current.applied) return;
      seq.current.applied = id;
      seq.current.retries = 0;
      notePrTasks(prWorks.current, t);
      setProjects(p);
      setTasks(t);
      setLoadError(undefined);
      setLoaded(true);
      setRetrying(false);
    }, (err: unknown) => {
      if (!mounted.current || id < seq.current.applied) return;
      setLoadError(err instanceof Error ? err.message : String((err as { message?: unknown } | null)?.message ?? err));
      setRetrying(false);
      if (seq.current.retries++ < 1) {
        clearTimeout(retryTimer.current);
        retryTimer.current = setTimeout(refetch, RETRY_MS);
      }
    });
  }, [version, reload, refetch]);

  // The pressed button is gone (success) or was disabled (failure): keep focus somewhere usable.
  useEffect(() => {
    if (wasRetrying.current && !retrying) {
      if (loaded) [newTaskButton.current, addProjectButton.current].find(usable)?.focus();
      else retryButton.current?.focus();
    }
    wasRetrying.current = retrying;
  }, [retrying, loaded]);

  const project = projects.find(p => p.project_id === storedId) ?? projects[0] ?? null;
  const projectTasks = useMemo(() => tasks.filter(t => t.project_id === project?.project_id), [tasks, project]);
  const task = projectTasks.find(t => t.task_id === taskId) ?? null;
  selectedTaskId.current = task?.task_id ?? null;
  modals.current = { creating: creatingTask !== null, adding: addingProject, settings: settingsOpen !== null, commit: commit !== null, tier: reviewingTier };
  const failedTaskId = task?.state === 'failed' ? task.task_id : null;
  useEffect(() => {
    if (failedTaskId !== null) setOpenedFailed(old => old.has(failedTaskId) ? old : new Set(old).add(failedTaskId));
  }, [failedTaskId]);
  const reviewTaskId = task?.state === 'review' ? task.task_id : null;
  useEffect(() => {
    if (reviewTaskId !== null) setShowInspector(true);
  }, [reviewTaskId]);

  const rows = useMemo(() => inbox.view === null || !loaded ? null : inboxRows(visibleItems(inbox.view.items, shown?.sessionId ?? undefined), tasks, projects),
    [inbox.view, loaded, shown?.sessionId, tasks, projects]);
  const inboxCounts = rows && rowCounts(rows);
  useAcknowledgeOpened({
    inbox, task, shown,
    covered: settingsOpen !== null || creatingTask !== null || addingProject || commit !== null || reviewingTier || reviewingTrust || confirmingAcceptance || updateDialogOpen,
  });
  const openFromInbox = ({ item, task: chosen }: InboxRow) => {
    setMonitorOpen(false);
    if (chosen.project_id !== project?.project_id) selectProject(chosen.project_id);
    selectTask(chosen.task_id);
    if (item.session_id !== undefined) setOpened({ sessionId: item.session_id });
    focusHeading.current = true;
  };
  useEffect(() => {
    if (!focusHeading.current) return;
    focusHeading.current = false;
    heading.current?.focus();
  });

  /** Same rule as New task and the commit dialog: no second modal over the update confirm dialog. */
  const openAddProject = () => { if (!modals.current.tier && !isUpdateDialogOpen()) setAddingProject(true); };
  const selectProject = (id: string) => { storeProject(id); setStoredId(id); selectTask(null); };
  const selectTask = (id: string | null) => { setTaskId(id); setOpened(null); };
  const openSettings = (section?: string, projectId?: string) => {
    setMonitorOpen(false); setLanguageOpen(false); setEnvOpen(false);
    setSettingsOpen({ section, projectId });
  };
  const closeSettings = useCallback(() => { setSettingsOpen(null); settingsButton.current?.focus(); }, []);
  const closeLanguage = useCallback(() => { setLanguageOpen(false); langButton.current?.focus(); }, []);
  const closeMonitor = useCallback(() => { setMonitorOpen(false); bell.current?.focus(); }, []);
  const closeEnv = useCallback(() => setEnvOpen(false), []);
  const openCreateTask = () => {
    if (creatingTask !== null || createInFlight.current || modals.current.commit || modals.current.tier || isUpdateDialogOpen()) return;
    taskOpener.current = document.activeElement instanceof HTMLElement ? document.activeElement : null;
    dialogGen.current += 1;
    setCreatingTask(dialogGen.current);
  };
  /** After a success the opener may be the empty-state button, which the new task removes: focus the sidebar button then. */
  const usable = (element: HTMLElement | null | undefined): element is HTMLElement =>
    !!element?.isConnected && element !== document.body && !(element as HTMLButtonElement).disabled && element.closest('[inert]') === null;
  /** The opener if it can still take focus, else New task, else (it is disabled with no project) the sidebar's Add project. */
  const refocus = (opener: HTMLElement | null) => {
    const target = [opener, newTaskButton.current, addProjectButton.current].find(usable);
    target?.focus();
  };
  const closeCreateTask = (created = false) => {
    if (createInFlight.current && !created) return;
    dialogGen.current += 1;
    setCreatingTask(null);
    const opener = taskOpener.current;
    taskOpener.current = null;
    setTimeout(() => refocus(created ? null : opener), 0);
  };
  /** `gen` is the dialog that sent the request: a result of an older dialog never closes a newer one. */
  const onCreated = (gen: number, id: string, createdIn: string, adapterId: string) => {
    storeAdapter(adapterId);
    setLastAdapter(adapterId);
    if (gen === dialogGen.current) closeCreateTask(true);
    selectProject(createdIn);
    setTaskId(id);
    refetch();
  };
  const modalOpen = () => {
    const open = modals.current;
    return open.commit || open.creating || open.adding || open.settings || open.tier || commitInFlight.current || createInFlight.current || isUpdateDialogOpen();
  };
  const onReviewingTier = (open: boolean) => {
    modals.current = { ...modals.current, tier: open };
    setReviewingTier(open);
  };
  /**
   * Called when the Done button's summary read finishes, possibly long after the click. It reads refs only (this
   * function is captured by that async callback): no other modal may be open or sending, and the task must still be
   * the selected one, otherwise nothing opens. A dialog that is already open is never mounted again.
   */
  const openCommit = (id: string) => {
    if (modalOpen()) return;
    if (id !== selectedTaskId.current) return;
    commitOpener.current = document.activeElement instanceof HTMLElement ? document.activeElement : null;
    commitGen.current += 1;
    setCommit({ gen: commitGen.current, taskId: id });
    modals.current = { ...modals.current, commit: true };
  };
  const closeCommit = (committed = false) => {
    if (commitInFlight.current && !committed) return;
    commitGen.current += 1;
    setCommit(null);
    const opener = commitOpener.current;
    commitOpener.current = null;
    setTimeout(() => refocus(committed ? null : opener), 0);
  };
  /** `gen` is the dialog that sent the request: the result of an older dialog never closes a newer one. */
  const onCommitted = (gen: number) => {
    if (gen === commitGen.current) closeCommit(true);
    refetch();
  };
  const onAdded = (view: ProjectView) => { setAddingProject(false); selectProject(view.project_id); refetch(); };

  // While the New task or Add project dialog is open, everything outside the topmost dialog is out of reach for pointer and keyboard.
  useEffect(() => {
    const root = shell.current;
    if ((creatingTask === null && !addingProject) || !root) return;
    const top = root.querySelector(addingProject ? '[data-add-project]' : '[data-create-task]');
    const others = [...root.children].filter(child => child !== top) as HTMLElement[];
    const previous = others.map(element => element.inert);
    others.forEach(element => { element.inert = true; });
    return () => others.forEach((element, index) => { element.inert = previous[index]!; });
  }, [creatingTask, addingProject]);

  // While the commit dialog is open, everything outside it is out of reach for pointer and keyboard.
  useEffect(() => {
    const root = shell.current;
    if (commit === null || !root) return;
    const top = root.querySelector('[data-commit-dialog]');
    const others = [...root.children].filter(child => child !== top) as HTMLElement[];
    const previous = others.map(element => element.inert);
    others.forEach(element => { element.inert = true; });
    return () => others.forEach((element, index) => { element.inert = previous[index]!; });
  }, [commit]);

  return <div ref={shell} className="app-shell" style={{ height: 'auto', flex: 1 }}>
    <TaskSidebar
      projects={projects}
      projectsStatus={!loaded || loadError !== undefined ? (loadError !== undefined ? 'error' : 'loading') : 'ready'}
      selectedProjectId={project?.project_id ?? null}
      tasks={projectTasks}
      selectedTaskId={task?.task_id ?? null}
      openedFailed={openedFailed}
      onSelectProject={selectProject}
      onSelectTask={selectTask}
      onAddProject={openAddProject}
      onNewTask={openCreateTask}
      newTaskRef={newTaskButton}
      addProjectRef={addProjectButton}
      onManageProjects={() => openSettings('projects')}
      onProjectsChanged={refetch}
      canReviewTier={() => !modalOpen()}
      onReviewingTier={onReviewingTier}
      onOpenSettings={() => openSettings()}
      settingsRef={settingsButton}
    />
    <main className="main">
      <UpdateBanner blocked={commit !== null || creatingTask !== null || addingProject || reviewingTier}/>
      <header className="topbar">
        <div className="breadcrumbs"><FolderGit2 size={15}/><span>{project?.name ?? ''}</span>{task && <><ChevronRight size={13}/><strong>{task.title}</strong></>}</div>
        <div className="topbar-actions">
          <div className="language-anchor"><button ref={langButton} className="language-toggle" onClick={() => { setMonitorOpen(false); setEnvOpen(false); setLanguageOpen(v => !v); }} aria-label={tr('header.language')} title={tr('header.language')} aria-expanded={languageOpen}><Globe2 size={14}/><span>{uiLocale === 'zh-TW' ? '繁中' : 'EN'}</span></button>{languageOpen && <LanguageSettingsPanel settings={settings} onChange={onSettings} projectId={project?.project_id ?? ''} onClose={closeLanguage}/>}</div>
          <div className="language-anchor"><button className="icon-button" onClick={() => { setMonitorOpen(false); setLanguageOpen(false); setEnvOpen(v => !v); }} aria-label={tr('env.open')} title={tr('env.open')} aria-expanded={envOpen}><MonitorCog size={16}/></button>{envOpen && <EnvironmentPanel report={env.report} loading={env.loading} error={env.error} onRefresh={env.refresh} onClose={closeEnv}/>}</div>
          <div className="monitor-anchor"><button ref={bell} className={`icon-button monitor-bell ${monitorOpen ? 'monitor-bell-active' : ''}`} aria-label={badgeLabel(tr, inboxCounts)} title={tr('inbox.heading')} aria-expanded={monitorOpen} onClick={() => { setLanguageOpen(false); setEnvOpen(false); setMonitorOpen(v => !v); }}><Bell size={17}/>{inboxCounts && <InboxBadge counts={inboxCounts}/>}</button>{monitorOpen && <AttentionInbox rows={rows} failed={inbox.failed} onSelect={openFromInbox} onClose={closeMonitor}/>}</div>
          <button className="icon-button" onClick={() => setShowInspector(v => !v)} title={tr('header.details')} aria-label={tr('header.details')}><FileDiff size={17}/></button>
        </div>
      </header>
      {loadError !== undefined && !retrying && <div className="preview-banner" role="alert"><span>{tr('tasks.shell.loadFailed', { message: loadError })}</span></div>}
      {task !== null ? <section className="session-content">
        <div className="session-title-row"><div>
          <div className="eyebrow"><span className="eyebrow-marker"/>{project?.name}</div>
          <h1 ref={heading} tabIndex={-1}>{task.title}</h1>
          <div className="session-summary"><span className="status"><span className="visually-hidden">{tr('tasks.shell.statusLabel')}</span>{tr(TASK_STATE_KEYS[task.state])}</span></div>
        </div>
          {task.state === 'review' && <button type="button" className="secondary-button" onClick={() => { setShowInspector(true); askFindings(); }}>{tr('review.showResults')}</button>}
        </div>
        <Fragment key={task.task_id}>
          <TaskActions task={task} onChanged={refetch}/>
          <FailedTaskNotice task={task} onOpenSettings={section => openSettings(section, task.project_id)}/>
          <InterruptedTaskNotice task={task} onChanged={refetch} onOpenSettings={section => openSettings(section, task.project_id)} onTrustDialogChange={setReviewingTrust}/>
          <TaskDoneActions task={task} onChanged={refetch} onNeedCommit={openCommit} isSelected={id => id === selectedTaskId.current}/>
          {showsPrPanel(prWorks.current, task) && <PrPhasePanel task={task} works={prWorks.current} onChanged={refetch}/>}
          <TaskSessionPane task={task} report={env.report} onChanged={refetch} open={opened} onEmpty={empty => setShown(empty ? { taskId: task.task_id, sessionId: null, ended: false } : null)}
            transcript={s => s && <TranscriptView key={s.session_id} sessionId={s.session_id} onRendered={r => setShown(r && { taskId: task.task_id, ...r })}/>}/>
        </Fragment>
      </section> : <section className="empty-main">
        <Bot size={32}/>
        {loaded && project === null ? <>
          <h1>{tr('tasks.shell.noProjectTitle')}</h1><p>{tr('tasks.shell.noProjectHelp')}</p>
          <button type="button" className="primary-button" onClick={openAddProject}><Plus size={16}/> {tr('tasks.sidebar.addProject')}</button>
        </> : loaded && projectTasks.length === 0 ? <>
          <p>{tr('tasks.shell.noTaskInProject')}</p>
          <button type="button" className="primary-button" onClick={openCreateTask}><Plus size={16}/> {tr('tasks.shell.createFirst')}</button>
        </> : !loaded && (loadError !== undefined || retrying) ? <>
          <p>{tr('tasks.shell.notLoaded')}</p>
          <button ref={retryButton} type="button" className="secondary-button" disabled={retrying} onClick={() => { setRetrying(true); refetch(); }}>{tr(retrying ? 'tasks.shell.loading' : 'tasks.shell.retry')}</button>
        </> : <p>{tr(loaded ? 'tasks.shell.noTask' : 'tasks.shell.loading')}</p>}
      </section>}
    </main>
    {showInspector && task !== null && <DesktopInspector task={task} commitEpoch={commitEpoch} findingsAsk={findingsAsk} reviewDrafts={reviewDrafts.current} onClose={() => setShowInspector(false)} onChanged={refetch} onConfirmingChange={setConfirmingAcceptance} onOpenChecksSettings={() => openSettings('checks', task.project_id)}/>}
    {settingsOpen !== null && <SettingsView initialSection={settingsOpen.section} initialProjectId={settingsOpen.projectId} onClose={closeSettings} onProjectsChanged={refetch}/>}
    {creatingTask !== null && <CreateTaskForm
      projects={projects}
      initialProjectId={project?.project_id}
      initialAdapterId={lastAdapter ?? undefined}
      onCreated={(id, createdIn, adapterId) => onCreated(creatingTask, id, createdIn, adapterId)}
      addProjectOpen={addingProject}
      onProjectsChanged={refetch}
      onAddProject={openAddProject}
      onCancel={() => closeCreateTask()}
      onBusyChange={busy => { createInFlight.current = busy; }}
    />}
    {commit !== null && <CommitDialog
      key={commit.gen}
      taskId={commit.taskId}
      taskTitle={tasks.find(t => t.task_id === commit.taskId)?.title}
      onClose={() => closeCommit()}
      onCommitted={() => onCommitted(commit.gen)}
      onBusyChange={busy => { commitInFlight.current = busy; if (!busy) endCommit(); }}
    />}
    {addingProject && <AddProjectDialog outsideInert={false} onAdded={onAdded} onClose={() => setAddingProject(false)}/>}
  </div>;
}

/** The desktop shell (`isTauri()`): IPC data only; no demo array is imported here. */
export function DesktopApp() {
  const [settings, setSettings] = useState<LanguageSettings>(loadLanguageSettings);
  const uiLocale = resolveUiLocale(settings);
  useEffect(() => saveLanguageSettings(settings), [settings]);
  useEffect(() => { document.documentElement.lang = uiLocale; }, [uiLocale]);
  return <LanguageProvider locale={uiLocale}><StartupGate><DesktopWorkspace settings={settings} onSettings={setSettings}/></StartupGate></LanguageProvider>;
}
