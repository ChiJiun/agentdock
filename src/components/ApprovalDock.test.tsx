import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const tauri = vi.hoisted(() => ({ invoke: vi.fn() }));
vi.mock('@tauri-apps/api/core', () => ({ invoke: tauri.invoke }));
vi.mock('@tauri-apps/api/event', () => ({ listen: async () => () => undefined }));
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import approvalFixture from '../../src-tauri/tests/fixtures/ipc/approval_view.json';
import taskFixture from '../../src-tauri/tests/fixtures/ipc/task_view.json';
import transcriptFixture from '../../src-tauri/tests/fixtures/ipc/transcript_page.json';
import configFixture from '../../src-tauri/tests/fixtures/ipc/session_config_view.json';
import { ApprovalDock } from './ApprovalDock';
import { TaskSessionPane } from './TaskSessionPane';
import { LanguageProvider } from '../i18n/context';
import type { TaskView } from '../ipc/tasks';

(globalThis as typeof globalThis & { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const internals = window as unknown as Record<string, unknown>;
const TASK = { ...(taskFixture.view as TaskView), state: 'awaiting_approval' } as TaskView;
let root: Root | undefined;
let container: HTMLDivElement | undefined;

const flush = () => act(async () => { await new Promise(r => setTimeout(r, 0)); await new Promise(r => setTimeout(r, 0)); });
async function render(node: React.ReactNode) {
  container = document.createElement('div');
  document.body.appendChild(container);
  root = createRoot(container);
  await act(async () => { root?.render(<LanguageProvider locale="en-US">{node}</LanguageProvider>); });
  await flush();
  return container;
}

beforeEach(() => {
  internals.__TAURI_INTERNALS__ = {};
  tauri.invoke.mockReset();
  tauri.invoke.mockImplementation(async (command: string) => {
    switch (command) {
      case 'approvals_pending': return [{ ...approvalFixture, task_id: TASK.task_id, expires_at: new Date(Date.now() + 600_000).toISOString() }];
      case 'task_sessions': return [{ ...transcriptFixture.single[0], state: 'awaiting_permission' }];
      case 'session_config': return configFixture.view;
      default: throw { code: 'internal', message: `unexpected ${command}` };
    }
  });
});
afterEach(() => {
  act(() => root?.unmount());
  root = undefined;
  container?.remove();
  delete internals.__TAURI_INTERNALS__;
});

describe('ApprovalDock', () => {
  it('asks the backend about its task only and renders the approval card', async () => {
    const page = await render(<ApprovalDock taskId={TASK.task_id} taskName={TASK.title}/>);
    expect(tauri.invoke).toHaveBeenCalledWith('approvals_pending', { taskId: TASK.task_id });
    expect(page.querySelectorAll('article[data-approval-id]')).toHaveLength(1);
  });

  it('renders ApprovalsView exactly once on the pane, directly above the composer', async () => {
    const page = await render(<TaskSessionPane task={TASK} report={null} onChanged={() => undefined}/>);
    expect(page.querySelectorAll('section.approvals')).toHaveLength(1);
    expect(page.querySelectorAll('article[data-approval-id]')).toHaveLength(1);
    expect(tauri.invoke.mock.calls.filter(c => c[0] === 'approvals_pending').every(c => (c[1] as { taskId: string }).taskId === TASK.task_id)).toBe(true);
    const dock = page.querySelector('.approval-dock')!;
    const composer = page.querySelector('form.composer')!;
    expect(dock.nextElementSibling).toBe(composer);
  });
});
