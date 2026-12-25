import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const tauri = vi.hoisted(() => ({ invoke: vi.fn() }));
vi.mock('@tauri-apps/api/core', () => ({ invoke: tauri.invoke }));

import fixture from '../../src-tauri/tests/fixtures/ipc/findings_view.json';
import {
  REVIEW_ERROR_CODES, REVIEW_FAILURE_CODES, isFindingsView, reviewFindings, reviewProceedToPr, reviewRerun, reviewSendBack,
} from './review';

const internals = window as unknown as Record<string, unknown>;

describe('review IPC (P8-3b)', () => {
  beforeEach(() => {
    internals.__TAURI_INTERNALS__ = {};
    tauri.invoke.mockReset();
  });
  afterEach(() => {
    delete internals.__TAURI_INTERNALS__;
  });

  it('codes_equal_fixture', () => {
    expect([...REVIEW_ERROR_CODES]).toEqual(fixture.error_codes);
    expect([...REVIEW_FAILURE_CODES]).toEqual(fixture.failure_codes);
  });

  it('fixture_view_matches_type_guard', () => {
    expect(isFindingsView(fixture.view)).toBe(true);
    expect(isFindingsView({ verdict: null, reviewer: null, failure: null })).toBe(true);
    expect(isFindingsView({ verdict: null, reviewer: fixture.reviewer, failure: null })).toBe(true);
    expect(isFindingsView({ ...fixture.view, failure: fixture.sign_in_failure })).toBe(true);
    const unparseable = { ...fixture.view.verdict, verdict: 'unparseable', error: 'no_block', blocking: [], suggestions: [] };
    expect(isFindingsView({ ...fixture.view, verdict: unparseable })).toBe(true);
  });

  it('type_guard_refuses_bad_views', () => {
    const v = fixture.view;
    const verdict = (patch: object) => ({ ...v, verdict: { ...v.verdict, ...patch } });
    for (const [name, bad] of Object.entries({
      'mergeable with blocking findings': verdict({ verdict: 'mergeable' }),
      'blocking without findings': verdict({ blocking: [] }),
      'unparseable without an error': verdict({ verdict: 'unparseable', blocking: [] }),
      'an error on a parsed verdict': verdict({ error: 'no_block' }),
      'an unknown verdict': verdict({ verdict: 'approved' }),
      'no current flag': verdict({ current: undefined }),
      'a finding without a title': verdict({ blocking: [{ ...v.verdict.blocking[0], title: null }] }),
      'a line that is no number': verdict({ blocking: [{ ...v.verdict.blocking[0], line: '3' }] }),
      'an agent that is no text': { ...v, failure: { ...fixture.sign_in_failure, agent: null } },
      'an unknown failure code': { ...v, failure: { code: 'other', detail: null } },
      'a reviewer without close_failed': { ...v, reviewer: { ...fixture.reviewer, close_failed: undefined } },
      'a reviewer without denial_limit': { ...v, reviewer: { ...fixture.reviewer, denial_limit: undefined } },
      'a reviewer without closing': { ...v, reviewer: { ...fixture.reviewer, closing: undefined } },
      'a missing reviewer': { verdict: null, failure: null },
    })) {
      expect(isFindingsView(bad), name).toBe(false);
    }
  });

  it('commands_send_their_arguments', async () => {
    tauri.invoke.mockResolvedValueOnce(fixture.view);
    expect(await reviewFindings('t')).toEqual(fixture.view);
    expect(tauri.invoke).toHaveBeenLastCalledWith('review_findings', { taskId: 't' });
    tauri.invoke.mockResolvedValueOnce({ verdict: 'mergeable' });
    await expect(reviewFindings('t')).rejects.toThrow('unexpected shape');
    await reviewProceedToPr('t', ['ac_1']);
    expect(tauri.invoke).toHaveBeenLastCalledWith('review_proceed_to_pr', { taskId: 't', acknowledgedIds: ['ac_1'] });
    await reviewSendBack('t', 'note');
    expect(tauri.invoke).toHaveBeenLastCalledWith('review_send_back', { taskId: 't', note: 'note' });
    await reviewRerun('t');
    expect(tauri.invoke).toHaveBeenLastCalledWith('review_rerun', { taskId: 't' });
  });

  it('commands_reject_outside_tauri', async () => {
    delete internals.__TAURI_INTERNALS__;
    for (const call of [reviewFindings('t'), reviewProceedToPr('t', []), reviewSendBack('t', 'x'), reviewRerun('t')]) {
      await expect(call).rejects.toThrow('not running inside Tauri');
    }
    expect(tauri.invoke).not.toHaveBeenCalled();
  });
});
