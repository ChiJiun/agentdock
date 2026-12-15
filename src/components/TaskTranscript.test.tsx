import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const tauri = vi.hoisted(() => ({ invoke: vi.fn(), listeners: new Set<(event: { payload: unknown }) => void>() }));
vi.mock('@tauri-apps/api/core', () => ({ invoke: tauri.invoke }));
vi.mock('@tauri-apps/api/event', () => ({
  listen: async (_name: string, cb: (event: { payload: unknown }) => void) => { tauri.listeners.add(cb); return () => { tauri.listeners.delete(cb); }; },
}));

import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import fixture from '../../src-tauri/tests/fixtures/ipc/transcript_page.json';
import { LanguageProvider } from '../i18n/context';
import { t } from '../i18n/messages';
import type { TaskSessionView, TranscriptPage } from '../ipc/transcript';
import { liveSession, TaskTranscript } from './TaskTranscript';

(globalThis as typeof globalThis & { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
const internals = window as unknown as Record<string, unknown>;

const sessions = fixture.sessions as unknown as TaskSessionView[];
const single = fixture.single as unknown as TaskSessionView[];
const textPage = (text: string): TranscriptPage => ({
  items: [{ kind: 'agent_text', first_seq: 1, last_seq: 1, channel: 'agent_message', text }],
  first_seq: 1, last_seq: 1, has_earlier: false, turn_running: false,
});

let lists: Record<string, TaskSessionView[]>;
let gates: Record<string, Promise<void>>;
let root: Root | undefined;
let container: HTMLDivElement | undefined;
const flush = async () => { for (let i = 0; i < 4; i++) await act(async () => { await new Promise(r => setTimeout(r, 0)); }); };
const calls = (command: string) => tauri.invoke.mock.calls.filter(c => c[0] === command).map(c => c[1] as Record<string, unknown>);

const element = (taskId: string) => <LanguageProvider locale="en-US"><TaskTranscript taskId={taskId}/></LanguageProvider>;
async function render(taskId: string) {
  container = document.createElement('div');
  document.body.appendChild(container);
  root = createRoot(container);
  await act(async () => { root?.render(element(taskId)); });
  await flush();
  return { page: container, rerender: async (id: string) => { await act(async () => { root?.render(element(id)); }); await flush(); } };
}

beforeEach(() => {
  internals.__TAURI_INTERNALS__ = {};
  lists = {};
  gates = {};
  tauri.invoke.mockReset();
  tauri.invoke.mockImplementation(async (command: string, args: Record<string, unknown>) => {
    if (command === 'task_sessions') {
      await gates[String(args.taskId)];
      const list = lists[String(args.taskId)];
      if (!list) throw { code: 'unknown_task', message: 'no such task' };
      return list;
    }
    if (command === 'transcript_page') return textPage(`text of ${String(args.sessionId)}`);
    throw new Error(`unexpected command ${command}`);
  });
});

afterEach(() => {
  act(() => root?.unmount());
  root = undefined;
  container?.remove();
  container = undefined;
  delete internals.__TAURI_INTERNALS__;
});

describe('TaskTranscript', () => {
  it('the_only_primary_session_is_shown', async () => {
    lists.t1 = single;
    const { page } = await render('t1');
    expect(calls('task_sessions')[0]).toEqual({ taskId: 't1' });
    expect(calls('transcript_page')[0]!.sessionId).toBe(single[0]!.session_id);
    expect(page.textContent).toContain(`text of ${single[0]!.session_id}`);
  });

  it('the_live_repair_session_is_shown_and_not_the_replaced_or_reviewer_one', async () => {
    lists.t1 = sessions;
    const { page } = await render('t1');
    expect(liveSession(sessions)?.role).toBe('repair');
    expect(new Set(calls('transcript_page').map(a => a.sessionId))).toEqual(new Set([sessions[1]!.session_id]));
    expect(page.textContent).toContain(`text of ${sessions[1]!.session_id}`);
  });

  it('a_live_reviewer_is_not_shown', () => {
    expect(liveSession([{ ...sessions[2]!, live: true }])).toBeUndefined();
  });

  it('without_a_live_session_it_says_so', async () => {
    lists.t1 = [sessions[0]!];
    const { page } = await render('t1');
    expect(page.textContent).toContain(t('en-US', 'transcript.noSession'));
    expect(calls('transcript_page')).toHaveLength(0);
  });

  it('an_error_is_shown_as_text', async () => {
    const { page } = await render('missing');
    expect(page.querySelector('[role="alert"]')?.textContent).toBe(t('en-US', 'transcript.error.unknown_task'));
  });

  it('a_failed_reread_keeps_the_transcript_and_shows_the_error_next_to_it', async () => {
    lists.t1 = single;
    const { page } = await render('t1');
    expect(page.textContent).toContain(`text of ${single[0]!.session_id}`);
    delete lists.t1;
    await act(async () => { tauri.listeners.forEach(cb => cb({ payload: { head_seq: 9 } })); });
    await flush();
    expect(page.textContent).toContain(`text of ${single[0]!.session_id}`);
    expect(page.querySelector('[role="alert"]')?.textContent).toBe(t('en-US', 'transcript.error.unknown_task'));
    lists.t1 = single;
    await act(async () => { tauri.listeners.forEach(cb => cb({ payload: { head_seq: 10 } })); });
    await flush();
    expect(page.querySelector('[role="alert"]')).toBeNull();
    expect(page.textContent).toContain(`text of ${single[0]!.session_id}`);
  });

  it('an_error_of_another_task_is_not_kept_for_the_new_one', async () => {
    lists.t1 = single;
    const { page, rerender } = await render('t1');
    await rerender('missing');
    expect(page.textContent).not.toContain(single[0]!.session_id);
    expect(page.querySelector('[role="alert"]')).toBeTruthy();
  });

  it('an_answer_for_the_old_task_never_reaches_the_new_one', async () => {
    lists.t1 = single;
    lists.t2 = [{ ...single[0]!, session_id: 'ses_task_two' }];
    let release!: () => void;
    gates.t1 = new Promise<void>(r => { release = r; });
    const { page, rerender } = await render('t1');
    await rerender('t2');
    expect(page.textContent).toContain('text of ses_task_two');
    await act(async () => { release(); });
    await flush();
    expect(page.textContent).toContain('text of ses_task_two');
    expect(page.textContent).not.toContain(single[0]!.session_id);
  });

  it('the_old_task_is_not_shown_while_the_new_one_is_loading', async () => {
    lists.t1 = single;
    lists.t2 = [{ ...single[0]!, session_id: 'ses_task_two' }];
    const { page, rerender } = await render('t1');
    expect(page.textContent).toContain(`text of ${single[0]!.session_id}`);
    let release!: () => void;
    gates.t2 = new Promise<void>(r => { release = r; });
    await rerender('t2');
    expect(page.textContent).not.toContain(single[0]!.session_id);
    expect(page.textContent).toContain(t('en-US', 'transcript.loading'));
    await act(async () => { release(); });
    await flush();
    expect(page.textContent).toContain('text of ses_task_two');
  });

  it('a_new_live_session_replaces_the_transcript_on_a_store_change', async () => {
    lists.t1 = single;
    const { page } = await render('t1');
    expect(page.textContent).toContain(`text of ${single[0]!.session_id}`);
    lists.t1 = sessions;
    await act(async () => { tauri.listeners.forEach(cb => cb({ payload: { head_seq: 50 } })); });
    await flush();
    expect(page.textContent).toContain(`text of ${sessions[1]!.session_id}`);
    expect(page.textContent).not.toContain(`text of ${single[0]!.session_id}`);
  });
});
