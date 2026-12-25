import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const tauri = vi.hoisted(() => ({ invoke: vi.fn() }));
vi.mock('@tauri-apps/api/core', () => ({ invoke: tauri.invoke }));

import fixture from '../../src-tauri/tests/fixtures/ipc/attention_view.json';
import { ACK_RESULTS, acknowledgeOpened, attentionList, isAttentionView, visibleItems, type AttentionItem } from './attention';

const internals = window as unknown as Record<string, unknown>;

describe('attention IPC contract', () => {
  beforeEach(() => { internals.__TAURI_INTERNALS__ = {}; tauri.invoke.mockReset(); });
  afterEach(() => { delete internals.__TAURI_INTERNALS__; });

  it('ipc_fixture_matches_type_guard', async () => {
    expect(isAttentionView(fixture.view)).toBe(true);
    tauri.invoke.mockResolvedValue(fixture.view);
    await expect(attentionList()).resolves.toEqual(fixture.view);
    expect(tauri.invoke).toHaveBeenCalledWith('attention_list');
  });

  it('rejects other shapes', async () => {
    const item = fixture.view.items[0]!;
    for (const bad of [
      null, {}, { ...fixture.view, counts: undefined }, { ...fixture.view, head_seq: '42' },
      { ...fixture.view, counts: { ...fixture.view.counts, background: null } },
      { ...fixture.view, items: [{ ...item, kind: 'other' }] },
      { ...fixture.view, items: [{ ...item, reason: 'other' }] },
      { ...fixture.view, items: [{ ...item, session_id: null }] },
    ]) expect(isAttentionView(bad), JSON.stringify(bad)).toBe(false);
    tauri.invoke.mockResolvedValue({});
    await expect(attentionList()).rejects.toThrow(/unexpected shape/);
  });

  it('sends the target object and returns the result', async () => {
    expect([...ACK_RESULTS]).toEqual(fixture.ack_results);
    tauri.invoke.mockResolvedValue('written');
    await expect(acknowledgeOpened({ target: 'task', task_id: 't' })).resolves.toBe('written');
    expect(tauri.invoke).toHaveBeenLastCalledWith('acknowledge_opened', { target: { target: 'task', task_id: 't' } });
    await acknowledgeOpened({ target: 'session', session_id: 's' });
    expect(tauri.invoke).toHaveBeenLastCalledWith('acknowledge_opened', { target: { target: 'session', session_id: 's' } });
    tauri.invoke.mockResolvedValue('done');
    await expect(acknowledgeOpened({ target: 'task', task_id: 't' })).rejects.toThrow(/unexpected shape/);
  });

  it('outside Tauri the wrappers fail explicitly', async () => {
    delete internals.__TAURI_INTERNALS__;
    await expect(attentionList()).rejects.toThrow(/not running inside Tauri/);
    await expect(acknowledgeOpened({ target: 'task', task_id: 't' })).rejects.toThrow(/not running inside Tauri/);
  });

  it('on_screen_session_hidden_unless_reply', () => {
    const items: AttentionItem[] = [
      { kind: 'needs_reply', reason: 'approval_pending', task_id: 't', session_id: 's1', ref_id: 'a' },
      { kind: 'background', reason: 'agent_working', task_id: 't', session_id: 's1' },
      { kind: 'background', reason: 'agent_working', task_id: 't', session_id: 's2' },
      { kind: 'background', reason: 'queued', task_id: 't2' },
    ];
    expect(visibleItems(items, 's1')).toEqual([items[0], items[2], items[3]]);
    expect(visibleItems(items)).toEqual(items);
  });
});
