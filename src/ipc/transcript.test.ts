import { afterEach, describe, expect, it, vi } from 'vitest';
import fixture from '../../src-tauri/tests/fixtures/ipc/transcript_page.json';
import { SESSION_ROLES, SESSION_STATES } from './contract';
import { t } from '../i18n/messages';
import {
  DELIVERIES, NOTICE_CODES, TRANSCRIPT_ERROR_CODES, TRANSCRIPT_ITEM_KINDS, isTaskSessionView, isTranscriptPage,
  taskSessions, transcriptErrorKey, transcriptPage,
} from './transcript';

const tauri = vi.hoisted(() => ({ invoke: vi.fn() }));
vi.mock('@tauri-apps/api/core', () => ({ invoke: tauri.invoke }));

const internals = window as unknown as Record<string, unknown>;

function sameSet(mirror: readonly string[], values: string[]) {
  expect(new Set(mirror)).toEqual(new Set(values));
  expect(mirror.length).toBe(values.length);
}

describe('transcript IPC (P8-6a)', () => {
  afterEach(() => {
    delete internals.__TAURI_INTERNALS__;
  });

  it('mirrors_match_fixture', () => {
    sameSet(TRANSCRIPT_ITEM_KINDS, fixture.item_kinds);
    sameSet(DELIVERIES, fixture.deliveries);
    sameSet(NOTICE_CODES, fixture.notice_codes);
    sameSet(TRANSCRIPT_ERROR_CODES, fixture.error_codes);
  });

  it('fixture_page_has_every_kind_and_delivery', () => {
    expect(isTranscriptPage(fixture.page)).toBe(true);
    const items = fixture.page.items;
    expect(new Set(items.map(i => i.kind))).toEqual(new Set(TRANSCRIPT_ITEM_KINDS));
    expect(new Set(items.flatMap(i => ('delivery' in i ? [i.delivery] : [])))).toEqual(new Set(DELIVERIES));
    const tool = items.find(i => i.kind === 'tool_call');
    expect(JSON.stringify(tool)).not.toContain('path');
  });

  it('item_shape_requires_the_typed_fields', () => {
    const prompt = fixture.page.items.find(i => i.kind === 'user_prompt')!;
    const agent = fixture.page.items.find(i => i.kind === 'agent_text')!;
    const page = (item: unknown) => ({ ...fixture.page, items: [item] });
    expect(isTranscriptPage(page(prompt))).toBe(true);
    expect(isTranscriptPage(page(agent))).toBe(true);
    for (const field of ['turn_id', 'origin', 'text', 'delivery']) {
      expect(isTranscriptPage(page({ ...prompt, [field]: undefined }))).toBe(false);
    }
    for (const field of ['channel', 'text']) {
      expect(isTranscriptPage(page({ ...agent, [field]: undefined }))).toBe(false);
    }
    expect(isTranscriptPage(page({ ...agent, channel: 3 }))).toBe(false);
    expect(isTranscriptPage(page({ ...agent, turn_id: 3 }))).toBe(false);
    expect(isTranscriptPage(page({ ...agent, turn_id: null }))).toBe(false);
    expect(isTranscriptPage(page({ ...prompt, seq: -1 }))).toBe(false);
    expect(isTranscriptPage(page({ ...prompt, delivery: 'delivered' }))).toBe(false);
  });

  it('fixture_sessions_use_schema_roles_and_states', () => {
    for (const view of [...fixture.sessions, ...fixture.single]) {
      expect(isTaskSessionView(view)).toBe(true);
      expect(SESSION_ROLES).toContain(view.role);
      expect(SESSION_STATES).toContain(view.state);
    }
    expect(JSON.stringify(fixture)).not.toContain('null');
    expect(fixture.single.filter(v => v.live)).toHaveLength(1);
    expect(fixture.sessions.filter(v => v.live).map(v => v.role)).toEqual(['repair']);
    for (const bad of [
      { role: 'boss' }, { state: 'zombie' }, { supersedes_session_id: null }, { outcome: null }, { outcome: 3 }, { prompt_waiting: 1 },
    ]) {
      expect(isTaskSessionView({ ...fixture.single[0], ...bad })).toBe(false);
    }
  });

  it('every_error_code_has_both_languages', () => {
    for (const code of TRANSCRIPT_ERROR_CODES) {
      const key = transcriptErrorKey(code);
      expect(t('en-US', key)).not.toBe(key);
      expect(t('zh-TW', key)).not.toBe(t('en-US', key));
    }
  });

  it('wrappers_invoke_with_cursor_and_check_shape', async () => {
    await expect(transcriptPage('ses_x', {}, 500)).rejects.toThrow('not running inside Tauri');
    internals.__TAURI_INTERNALS__ = {};
    tauri.invoke.mockResolvedValueOnce(fixture.page);
    await expect(transcriptPage('ses_x', { beforeSeq: 7 }, 500)).resolves.toEqual(fixture.page);
    expect(tauri.invoke).toHaveBeenCalledWith('transcript_page', {
      sessionId: 'ses_x', afterSeq: null, beforeSeq: 7, limit: 500,
    });
    tauri.invoke.mockResolvedValueOnce({ items: [{ kind: 'html', seq: 1 }] });
    await expect(transcriptPage('ses_x', {}, 500)).rejects.toThrow('unexpected shape');
    tauri.invoke.mockResolvedValueOnce(fixture.sessions);
    await expect(taskSessions('tsk_x')).resolves.toEqual(fixture.sessions);
    expect(tauri.invoke).toHaveBeenLastCalledWith('task_sessions', { taskId: 'tsk_x' });
    tauri.invoke.mockResolvedValueOnce([{ ...fixture.single[0], live: 'yes' }]);
    await expect(taskSessions('tsk_x')).rejects.toThrow('unexpected shape');
  });
});
