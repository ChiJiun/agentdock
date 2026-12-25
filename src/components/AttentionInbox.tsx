import { useEffect, useId, useLayoutEffect, useRef, type KeyboardEvent as ReactKeyboardEvent } from 'react';
import { AlertCircle, CheckCircle2, Clock3, X } from 'lucide-react';
import { useT } from '../i18n/context';
import type { AttentionItem, InboxCounts } from '../ipc/attention';
import { ATTENTION_KINDS, type AttentionKind } from '../ipc/contract';
import type { ProjectView } from '../ipc/projects';
import type { TaskView } from '../ipc/tasks';

export interface InboxRow { item: AttentionItem; task: TaskView; project: ProjectView }

/** Items whose task or project is not known (a removed project, or a task the task list has not delivered yet) are left out. */
export function inboxRows(items: AttentionItem[], tasks: TaskView[], projects: ProjectView[]): InboxRow[] {
  return items.flatMap(item => {
    const task = tasks.find(t => t.task_id === item.task_id);
    const project = projects.find(p => p.project_id === task?.project_id);
    return task && project ? [{ item, task, project }] : [];
  });
}

export function rowCounts(rows: InboxRow[]): InboxCounts {
  const counts: InboxCounts = { needs_reply: 0, needs_review: 0, background: 0 };
  for (const { item } of rows) counts[item.kind] += 1;
  return counts;
}

const GLYPHS: Record<AttentionKind, typeof AlertCircle> = { needs_reply: AlertCircle, needs_review: CheckCircle2, background: Clock3 };

/**
 * The inbox of the desktop app. A row only selects its task: nothing is approved, dismissed or marked as viewed here.
 * `rows` null: nothing has been read yet.
 */
export function AttentionInbox({ rows, failed, onSelect, onClose }: {
  rows: InboxRow[] | null;
  failed: boolean;
  onSelect: (row: InboxRow) => void;
  onClose: () => void;
}) {
  const tr = useT();
  const uid = useId();
  const panel = useRef<HTMLElement>(null);
  const focused = useRef<HTMLElement | null>(null);
  const rowButtons = () => [...(panel.current?.querySelectorAll<HTMLButtonElement>('.monitor-card-main') ?? [])];
  const focusFirst = () => (rowButtons()[0] ?? panel.current)?.focus();
  useEffect(focusFirst, []);
  // A live update may remove the focused row; the keyboard stays in the inbox.
  useLayoutEffect(() => {
    if (focused.current !== null && !focused.current.isConnected) focusFirst();
  }, [rows]);

  const onKeyDown = (event: ReactKeyboardEvent<HTMLElement>) => {
    if (event.key === 'Escape') { event.preventDefault(); onClose(); return; }
    if (event.altKey || event.ctrlKey || event.metaKey || event.shiftKey) return;
    const all = rowButtons();
    const at = all.indexOf(document.activeElement as HTMLButtonElement);
    const next = event.key === 'ArrowDown' ? Math.min(at + 1, all.length - 1)
      : event.key === 'ArrowUp' ? Math.max(at - 1, 0)
        : event.key === 'Home' ? 0 : event.key === 'End' ? all.length - 1 : -1;
    if (next < 0 || all.length === 0) return;
    event.preventDefault();
    all[next]!.focus();
  };

  return <section ref={panel} tabIndex={-1} className="monitor-panel" role="dialog" aria-label={tr('inbox.heading')} aria-modal="false"
    onKeyDown={onKeyDown} onFocus={event => { focused.current = event.target; }} onBlur={() => { focused.current = null; }}>
    <header className="monitor-header">
      <h2>{tr('inbox.heading')}</h2>
      <button type="button" className="icon-button" onClick={onClose} aria-label={tr('inbox.close')}><X size={17}/></button>
    </header>
    <div className="monitor-scroll">
      {failed && <p className="inbox-failed" role="status">{tr('inbox.failed')}</p>}
      {rows === null && !failed && <p className="inbox-loading" role="status">{tr('inbox.loading')}</p>}
      {rows?.length === 0 && <div className="monitor-empty"><CheckCircle2 size={21}/> {tr('inbox.empty')}</div>}
      {ATTENTION_KINDS.map(kind => {
        const list = rows?.filter(row => row.item.kind === kind) ?? [];
        if (list.length === 0) return null;
        const Glyph = GLYPHS[kind];
        return <section key={kind} className="monitor-group" data-inbox-section={kind} aria-labelledby={`${uid}-${kind}`}>
          <h3 id={`${uid}-${kind}`} className="monitor-group-title"><span>{tr(`inbox.section.${kind}`)}</span> <b>{list.length}</b></h3>
          {list.map(row => <article key={[row.item.reason, row.item.task_id, row.item.session_id, row.item.ref_id].join('|')} className={`monitor-card ${kind === 'needs_reply' ? 'monitor-decision' : ''}`}>
            <button type="button" className="monitor-card-main" onClick={() => onSelect(row)}>
              <span className="monitor-card-icon"><Glyph size={17}/></span>
              <span className="monitor-card-content"><strong>{row.task.title}</strong> <span className="monitor-summary">{tr(`inbox.reason.${row.item.reason}`)}</span> <small>{row.project.name}</small></span>
            </button>
          </article>)}
        </section>;
      })}
    </div>
  </section>;
}
