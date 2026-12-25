import { afterEach, beforeEach, describe, expect, it as baseIt, vi } from 'vitest';

const tauri = vi.hoisted(() => ({
  invoke: vi.fn(),
  storeChanged: undefined as undefined | ((event: { payload: unknown }) => void),
}));
vi.mock('@tauri-apps/api/core', () => ({ invoke: tauri.invoke }));
vi.mock('../i18n/context', async importOriginal => {
  const actual = await importOriginal<typeof import('../i18n/context')>();
  return { ...actual, useT: vi.fn(actual.useT) };
});
vi.mock('@tauri-apps/api/event', () => ({
  listen: async (name: string, cb: (event: { payload: unknown }) => void) => {
    if (name === 'store-changed') tauri.storeChanged = cb;
    return () => undefined;
  },
}));

import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import fixture from '../../src-tauri/tests/fixtures/ipc/transcript_page.json';
import { LanguageProvider, useT } from '../i18n/context';
import type { Locale } from '../i18n/language';
import { t } from '../i18n/messages';
import { DELIVERIES, isTranscriptPage, NOTICE_CODES, TRANSCRIPT_ITEM_KINDS, type TranscriptPage } from '../ipc/transcript';
import { SHORTENED } from '../lib/transcriptState';
import { DELIVERY_REFRESH_MS, TranscriptView } from './TranscriptView';
import ownSource from './TranscriptView.test.tsx?raw';
import { simPage, wholeItems, type SimEvent } from './transcriptSim';
import { trackTest, trackedTestSettled } from '../testing/trackedTest';

const it = (name: string, fn: () => unknown, timeout?: number) => baseIt(name, trackTest(fn), timeout);

(globalThis as typeof globalThis & { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
const internals = window as unknown as Record<string, unknown>;

let world: Record<string, SimEvent[]>;
let pages: Record<string, TranscriptPage> | undefined;
let held: Array<{ args: Record<string, unknown>; release: () => void }>;
let holdAll: boolean;
let failing: Set<string>;
let clock: number | undefined;
let root: Root | undefined;
let container: HTMLDivElement | undefined;

const flush = async () => { for (let i = 0; i < 4; i++) await act(async () => { await new Promise(r => setImmediate(r)); }); };
const fakeTimers = (...toFake: 'Date'[]) => vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout', ...toFake] });
const advance = (ms: number) => act(async () => { await vi.advanceTimersByTimeAsync(ms); });
const calls = (command = 'transcript_page') => tauri.invoke.mock.calls.filter(c => c[0] === command).map(c => c[1] as Record<string, unknown>);
const cursors = () => calls().map(a => ({ after: a.afterSeq, before: a.beforeSeq }));
const seqsOnScreen = (page: HTMLElement) => [...page.querySelectorAll('.transcript-item')].map(e => e.getAttribute('data-seq'));

async function render(sessionId = 's1', locale: Locale = 'en-US') {
  container = document.createElement('div');
  document.body.appendChild(container);
  root = createRoot(container);
  const element = (id: string) => <LanguageProvider locale={locale}><TranscriptView sessionId={id}/></LanguageProvider>;
  await act(async () => { root?.render(element(sessionId)); });
  await flush();
  return { page: container, rerender: async (id: string) => { await act(async () => { root?.render(element(id)); }); await flush(); } };
}
async function grow(sessionId: string, events: SimEvent[]) {
  world[sessionId] = [...(world[sessionId] ?? []), ...events];
  const head = events[events.length - 1]!.seq;
  await act(async () => { tauri.storeChanged?.({ payload: { head_seq: head } }); });
  await flush();
}
const button = (page: HTMLElement, name: string) => [...page.querySelectorAll('button')].find(b => b.textContent === name);

const delta = (seq: number, text: string, extra: Partial<Extract<SimEvent, { kind: 'delta' }>> = {}): SimEvent => ({ seq, kind: 'delta', turn: 't1', text, ...extra });
const noise = (from: number, count: number): SimEvent[] => Array.from({ length: count }, (_, i) => ({ seq: from + i, kind: 'noise' as const }));
/** Every seq from `from` to `to` is an event, but only those in `seqs` make an item: mounting hundreds of items is what made these tests slow (#259). */
const sparse = (from: number, to: number, seqs: number[], make: (seq: number) => SimEvent, rest = (event: SimEvent) => event): SimEvent[] =>
  noise(from, to - from + 1).map(e => seqs.includes(e.seq) ? make(e.seq) : rest(e));
/** Only the newest plan is drawn, so `sparse(…, asPlan)` holds an item for every event and still mounts few. */
const asPlan = ({ seq }: SimEvent): SimEvent => ({ seq, kind: 'plan', entries: ['step'] });
const doneTool = (seq: number): SimEvent => ({ seq, kind: 'tool', id: `c${seq}`, status: 'completed' });
const prompt = (seq: number, turn = 't1', text = 'Fix it.'): SimEvent => ({ seq, kind: 'prompt', turn, text });
const agentTexts = (page: HTMLElement) => [...page.querySelectorAll('.transcript-agent .transcript-text, .transcript-thought .transcript-text')].map(e => e.textContent);

beforeEach(() => {
  internals.__TAURI_INTERNALS__ = {};
  world = {};
  pages = undefined;
  held = [];
  holdAll = false;
  failing = new Set();
  clock = undefined;
  tauri.storeChanged = undefined;
  tauri.invoke.mockReset();
  tauri.invoke.mockImplementation(async (command: string, args: Record<string, unknown>) => {
    if (command !== 'transcript_page') throw new Error(`unexpected command ${command}`);
    const sessionId = String(args.sessionId);
    if (failing.has(sessionId)) throw { code: 'store_error', message: 'x' };
    if (clock !== undefined && typeof args.afterSeq === 'number' && args.afterSeq <= 1) clock += 400;
    const answer = pages?.[sessionId] ?? simPage(world[sessionId] ?? [], { afterSeq: args.afterSeq as number | null, beforeSeq: args.beforeSeq as number | null }, Number(args.limit));
    if (holdAll) await new Promise<void>(release => held.push({ args, release }));
    return answer;
  });
});

afterEach(async () => {
  try {
    await trackedTestSettled();
  } finally {
    vi.useRealTimers();
    act(() => root?.unmount());
    root = undefined;
    container?.remove();
    container = undefined;
    delete internals.__TAURI_INTERNALS__;
  }
});

describe('this test file', () => {
  it('waits_for_no_real_timer', () => {
    expect(ownSource).toContain('advanceTimersByTimeAsync');
    expect(ownSource).not.toMatch(/setTimeout\(/);
  });
});

describe('TranscriptView items (fixture transcript_page.json)', () => {
  const fixturePage = fixture.page as unknown as TranscriptPage;

  it('the_fixture_is_a_valid_page_with_every_kind_and_delivery', () => {
    expect(isTranscriptPage(fixturePage)).toBe(true);
    expect([...new Set(fixturePage.items.map(i => i.kind))].sort()).toEqual([...TRANSCRIPT_ITEM_KINDS].sort());
    expect([...new Set(fixturePage.items.flatMap(i => i.kind === 'user_prompt' ? [i.delivery] : []))].sort()).toEqual([...DELIVERIES].sort());
  });

  it('every_kind_and_delivery_renders_as_text_in_en_and_zh', async () => {
    pages = { s1: fixturePage };
    for (const locale of ['en-US', 'zh-TW'] as const) {
      const { page } = await render('s1', locale);
      for (const kind of TRANSCRIPT_ITEM_KINDS) {
        const class_ = kind === 'user_prompt' ? 'transcript-user' : kind === 'agent_text' ? 'transcript-agent' : `transcript-${kind === 'tool_call' ? 'tool' : kind}`;
        expect(page.querySelector(`.${class_}`), `${locale} ${kind}`).toBeTruthy();
      }
      for (const delivery of DELIVERIES) expect(page.textContent).toContain(t(locale, `transcript.delivery.${delivery}`));
      for (const code of NOTICE_CODES) expect(t(locale, `transcript.notice.${code}`)).not.toBe('');
      expect(page.textContent).toContain(t(locale, 'transcript.notice.output_limited'));
      expect(page.textContent).toContain('Token [REDACTED:api_key] is not logged.');
      expect(page.textContent).toContain('Run tests');
      expect(page.textContent).toContain(t(locale, 'transcript.output', { size: '12 KiB' }));
      expect(page.textContent).toContain('Add tests');
      expect(page.textContent).toContain(t(locale, 'transcript.approval'));
      act(() => root?.unmount());
      container?.remove();
    }
    expect(t('en-US', 'transcript.delivery.sent')).toBe('Sent — waiting for the agent');
    expect(t('en-US', 'transcript.delivery.agent_responded')).toBe('Agent responded');
    expect(t('en-US', 'transcript.delivery.no_response')).toBe('The agent did not respond to this message');
  });

  it('every_notice_code_is_localized_by_code', async () => {
    pages = { s1: { ...fixturePage, items: NOTICE_CODES.map((code, i) => ({ kind: 'notice' as const, seq: i + 1, code, text: '' })) } };
    for (const locale of ['en-US', 'zh-TW'] as const) {
      const { page } = await render('s1', locale);
      for (const code of NOTICE_CODES) expect(page.textContent).toContain(t(locale, `transcript.notice.${code}`));
      act(() => root?.unmount());
      container?.remove();
    }
  });

  it('tool_output_shows_its_size_and_no_button_that_does_nothing', async () => {
    pages = { s1: fixturePage };
    const { page } = await render();
    expect(page.querySelector('.transcript-artifact')?.textContent).toBe('Output (12 KiB)');
    expect(page.querySelectorAll('button')).toHaveLength(0);
    expect(calls('artifact_preview')).toHaveLength(0);
  });

  it('agent_html_is_shown_literally', async () => {
    const html = '<img src=x onerror=alert(1)> <b>bold</b><script>1</script>';
    world.s1 = [prompt(1, 't1', html), delta(2, html)];
    const { page } = await render();
    expect(page.querySelector('img, b, script')).toBeNull();
    expect(agentTexts(page)).toEqual([html]);
    expect(page.querySelector('.transcript-user .transcript-text')?.textContent).toBe(html);
  });

  it('an_empty_text_says_the_content_was_compacted', async () => {
    pages = { s1: { ...fixturePage, items: [
      { kind: 'user_prompt', seq: 1, turn_id: 't', origin: 'user', text: '', delivery: 'sent' },
      { kind: 'agent_text', first_seq: 2, last_seq: 2, channel: 'agent_message', text: '' },
    ] } };
    const { page } = await render();
    expect(page.querySelectorAll('.transcript-compacted')).toHaveLength(2);
    expect(page.textContent).toContain(t('en-US', 'transcript.compacted'));
  });

  it('only_the_newest_plan_is_shown', async () => {
    world.s1 = [{ seq: 1, kind: 'plan', entries: ['old step'] }, delta(2, 'x'), { seq: 3, kind: 'plan', entries: ['new step'] }];
    const { page } = await render();
    expect(page.querySelectorAll('.transcript-plan')).toHaveLength(1);
    expect(page.textContent).toContain('new step');
    expect(page.textContent).not.toContain('old step');
  });

  it('a_backend_error_is_shown_by_code_and_can_be_retried', async () => {
    const ok = tauri.invoke.getMockImplementation()!;
    tauri.invoke.mockImplementation(async () => { throw { code: 'not_found', message: 'raw' }; });
    world.s1 = [delta(1, 'hello')];
    const { page } = await render();
    expect(page.querySelector('[role="alert"]')?.textContent).toContain(t('en-US', 'transcript.error.not_found'));
    tauri.invoke.mockImplementation(ok);
    await act(async () => { button(page, 'Try again')?.click(); });
    await flush();
    expect(page.querySelector('[role="alert"]')).toBeNull();
    expect(agentTexts(page)).toEqual(['hello']);
  });
});

describe('TranscriptView paging and following', () => {
  it('the_latest_page_is_read_first_and_load_earlier_sends_before_seq_equal_to_first_seq', async () => {
    const text = (seq: number) => delta(seq, 'x', { turn: `t${seq}` });
    world.s1 = [...sparse(1, 700, [1, 200, 201, 700], text), ...sparse(701, 1200, [701, 1200], text, asPlan)];
    const { page } = await render();
    expect(cursors()[0]).toEqual({ after: null, before: null });
    expect(calls()[0]!.limit).toBe(500);
    expect(seqsOnScreen(page)).toEqual(['701', '1199', '1200']);
    await act(async () => { button(page, 'Load earlier')?.click(); });
    await flush();
    const before = calls().filter(a => a.beforeSeq !== null);
    expect(before).toHaveLength(1);
    expect(before[0]!.beforeSeq).toBe(701);
    expect(before[0]!.afterSeq).toBeNull();
  });

  it('load_earlier_puts_items_in_front_and_replaces_nothing', async () => {
    world.s1 = [prompt(1), ...sparse(2, 200, [2, 100, 200], doneTool), ...sparse(201, 700, [201, 450, 700], doneTool, asPlan), ...sparse(701, 1200, [701, 950, 1200], doneTool)];
    const { page } = await render();
    expect(seqsOnScreen(page)).toEqual(['701', '950', '1200']);
    await act(async () => { button(page, 'Load earlier')?.click(); });
    await flush();
    expect(seqsOnScreen(page)).toEqual(['201', '450', '699', '700', '701', '950', '1200']);
    await act(async () => { button(page, 'Load earlier')?.click(); });
    await flush();
    expect(seqsOnScreen(page)).toEqual(['1', '2', '100', '200', '201', '450', '699', '700', '701', '950', '1200']);
    expect(button(page, 'Load earlier')).toBeUndefined();
  });

  it('a_store_change_reads_after_the_last_seq_and_appends', async () => {
    world.s1 = [prompt(1), delta(2, 'one')];
    const { page } = await render();
    const before = calls().length;
    await grow('s1', [{ seq: 3, kind: 'tool', id: 'c1', status: 'pending', title: 'Run' }]);
    const added = calls().slice(before);
    expect(added[0]!.afterSeq).toBe(2);
    expect(added.every(a => a.beforeSeq === null)).toBe(true);
    expect(page.textContent).toContain('Run');
    expect(agentTexts(page)).toEqual(['one']);
  });

  it('more_than_one_page_of_new_events_is_read_until_caught_up', async () => {
    world.s1 = [delta(1, 'a')];
    const { page } = await render();
    await grow('s1', sparse(2, 1301, [2, 250, 501, 502, 750, 1001, 1002, 1150, 1301], doneTool, asPlan));
    expect(seqsOnScreen(page)).toEqual(['1', '2', '250', '501', '502', '750', '1001', '1002', '1150', '1300', '1301']);
  });

  it('a_text_split_by_the_page_edge_is_joined_across_cjk_and_emoji_and_nothing_is_lost_or_doubled', async () => {
    const chars = ['你', '😀', 'a', '好', '🧪'];
    const events = Array.from({ length: 1200 }, (_, i) => delta(i + 1, chars[i % chars.length]!));
    world.s1 = events.slice(0, 700);
    const { page } = await render();
    expect(agentTexts(page)).toHaveLength(1);
    await grow('s1', events.slice(700));
    const joined = (list: SimEvent[]) => list.map(e => (e as { text: string }).text).join('');
    expect(agentTexts(page)).toEqual([joined(events.slice(200))]);
    await act(async () => { button(page, 'Load earlier')?.click(); });
    await flush();
    expect(agentTexts(page)).toEqual([joined(events)]);
    expect(calls().filter(a => a.beforeSeq !== null)).toHaveLength(1);
  });

  it('the_latest_page_edge_is_joined_when_loading_earlier', async () => {
    const events = Array.from({ length: 1200 }, (_, i) => delta(i + 1, i % 2 ? '😀' : '你'));
    world.s1 = events;
    const { page } = await render();
    expect(seqsOnScreen(page)).toEqual(['701']);
    await act(async () => { button(page, 'Load earlier')?.click(); });
    await flush();
    await act(async () => { button(page, 'Load earlier')?.click(); });
    await flush();
    expect(seqsOnScreen(page)).toEqual(['1']);
    expect(agentTexts(page)).toEqual([events.map(e => (e as { text: string }).text).join('')]);
  });

  it('a_marker_written_by_the_agent_does_not_change_how_pieces_join', async () => {
    const events = [
      delta(1, `I will say ${SHORTENED}`), delta(2, ' and then'),
      ...Array.from({ length: 600 }, (_, i) => delta(i + 3, `[${SHORTENED}]`)),
    ];
    world.s1 = events.slice(0, 2);
    const { page } = await render();
    await grow('s1', events.slice(2));
    const whole = events.map(e => (e as { text: string }).text).join('');
    expect(agentTexts(page)).toEqual([whole]);
    expect(wholeItems(events)[0]).toMatchObject({ text: whole });
  });

  it('an_event_that_makes_no_item_between_two_deltas_keeps_them_apart_across_a_page_edge', async () => {
    const events: SimEvent[] = [delta(1, 'before'), { seq: 2, kind: 'noise' }, delta(3, 'after')];
    world.s1 = events.slice(0, 2);
    const { page } = await render();
    await grow('s1', events.slice(2));
    expect(agentTexts(page)).toEqual(['before', 'after']);
  });

  it('load_earlier_does_not_join_when_the_latest_page_starts_with_an_event_that_made_no_item', async () => {
    world.s1 = sparse(1, 1000, [1, 499, 500, 502, 503, 1000], seq =>
      seq === 500 ? delta(seq, 'hello ') : seq === 502 ? delta(seq, 'world') : doneTool(seq));
    const { page } = await render();
    await act(async () => { button(page, 'Load earlier')?.click(); });
    await flush();
    expect(seqsOnScreen(page)).toEqual(['1', '499', '500', '502', '503', '1000']);
    expect(agentTexts(page)).toEqual(['hello ', 'world']);
  });

  it('a_store_change_during_a_read_schedules_one_more_read', async () => {
    world.s1 = [delta(1, 'one')];
    holdAll = true;
    const { page } = await render();
    expect(held.length).toBeGreaterThan(0);
    world.s1 = [...world.s1, delta(2, ' two')];
    await act(async () => { tauri.storeChanged?.({ payload: { head_seq: 2 } }); });
    holdAll = false;
    await act(async () => { held.splice(0).forEach(h => h.release()); });
    await flush();
    expect(agentTexts(page)).toEqual(['one two']);
    expect(calls().some(a => a.afterSeq === 1)).toBe(true);
  });

  it('the_log_is_focusable_and_focus_is_not_lost_when_load_earlier_goes_away', async () => {
    world.s1 = sparse(1, 700, [1, 200, 201, 700], seq => delta(seq, 'x', { turn: `t${seq}` }));
    const { page } = await render();
    const log = page.querySelector<HTMLElement>('[role="log"]')!;
    expect(log.getAttribute('aria-live')).toBe('polite');
    expect(log.tabIndex).toBe(0);
    const more = button(page, 'Load earlier')!;
    more.focus();
    expect(document.activeElement).toBe(more);
    await act(async () => { more.click(); });
    await flush();
    expect(button(page, 'Load earlier')).toBeUndefined();
    expect(document.activeElement).toBe(log);
  });

  it('load_earlier_clicked_again_while_it_is_still_loading_sends_one_request', async () => {
    world.s1 = sparse(1, 700, [1, 200, 201, 700], seq => delta(seq, 'x', { turn: `t${seq}` }));
    const { page } = await render();
    holdAll = true;
    const more = button(page, 'Load earlier')!;
    await act(async () => { more.click(); more.click(); more.click(); });
    await flush();
    expect(held.filter(h => h.args.beforeSeq !== null)).toHaveLength(1);
    holdAll = false;
    await act(async () => { held.splice(0).forEach(h => h.release()); });
    await flush();
    expect(seqsOnScreen(page)).toEqual(['1', '200', '201', '700']);
  });

  it('a_late_load_earlier_answer_of_the_old_session_leaves_the_new_one_alone', async () => {
    world.a = sparse(1, 700, [1, 200, 201, 700], seq => delta(seq, 'a', { turn: `a${seq}` }));
    failing.add('b');
    const { page, rerender } = await render('a');
    holdAll = true;
    await act(async () => { button(page, 'Load earlier')?.click(); });
    await flush();
    const early = held.filter(h => h.args.beforeSeq !== null);
    holdAll = false;
    await rerender('b');
    expect(page.querySelector('[role="alert"]')).toBeTruthy();
    await act(async () => { early.forEach(h => h.release()); });
    await flush();
    expect(page.querySelector('[role="alert"]')).toBeTruthy();
  });

  it('a_latest_page_of_events_that_make_no_item_does_not_say_the_session_is_empty_while_earlier_exists', async () => {
    world.s1 = [delta(1, 'old'), ...noise(2, 600)];
    const { page } = await render();
    expect(button(page, 'Load earlier')).toBeTruthy();
    expect(page.textContent).not.toContain(t('en-US', 'transcript.empty'));
  });

  it('a_text_over_64_kib_is_cut_by_bytes_where_the_backend_cuts_it', async () => {
    const piece = '你'.repeat(10000);
    const events = Array.from({ length: 4 }, (_, i) => delta(i + 1, piece));
    world.s1 = events.slice(0, 1);
    const { page } = await render();
    await grow('s1', events.slice(1));
    const [text] = agentTexts(page);
    expect(text).toBe(wholeItems(events).map(i => i.kind === 'agent_text' ? i.text : '').join(''));
    expect(text!.endsWith(SHORTENED)).toBe(true);
    expect(Buffer.byteLength(text!, 'utf8')).toBeGreaterThan(64 * 1024);
  });

  it('the_screen_always_equals_one_read_of_the_whole_session_for_any_page_boundary', async () => {
    const turns = ['t1', 't2'];
    let seq = 0;
    const events: SimEvent[] = [];
    for (let round = 0; round < 18; round++) {
      events.push({ seq: ++seq, kind: 'prompt', turn: turns[round % 2]!, text: `p${round}` });
      for (let i = 0; i < 17 + (round % 5) * 13; i++) {
        events.push(round % 7 === 3 && i === 9 ? { seq: ++seq, kind: 'noise' } : delta(++seq, i % 3 ? '你' : '😀', { turn: turns[round % 2]!, channel: i % 29 === 0 ? 'agent_thought' : 'agent_message' }));
      }
      events.push({ seq: ++seq, kind: 'tool', id: `c${round}`, status: 'pending' }, { seq: ++seq, kind: 'tool', id: `c${round}`, status: 'completed' }, { seq: ++seq, kind: 'end' });
    }
    const label = (e: SimEvent) => e.kind === 'delta' ? e.channel : e.kind === 'tool' ? e.status : e.kind;
    const pairAt = (at: number) => `${label(events[at - 1]!)}|${label(events[at]!)}`;
    const first = 560;
    const cuts = new Map<string, number>();
    for (let at = first; at < events.length; at++) if (!cuts.has(pairAt(at))) cuts.set(pairAt(at), at);
    expect([...cuts.keys()].sort()).toEqual([...new Set(events.slice(1).map((_, i) => pairAt(i + 1)))].sort());
    const edges = [...cuts.values(), events.length];
    world.s1 = events.slice(0, edges[0]);
    const { page } = await render();
    for (let i = 1; i < edges.length; i++) await grow('s1', events.slice(edges[i - 1], edges[i]));
    expect(button(page, 'Load earlier')).toBeTruthy();
    while (page.querySelector('.transcript-earlier')) {
      await act(async () => { button(page, 'Load earlier')?.click(); });
      await flush();
    }
    const expected = wholeItems(events).map(i => i.kind === 'agent_text' ? i.first_seq : i.seq);
    expect(seqsOnScreen(page).map(Number)).toEqual(expected);
    expect(agentTexts(page)).toEqual(wholeItems(events).flatMap(i => i.kind === 'agent_text' ? [i.text] : []));
  });
});

describe('tool_call rows', () => {
  it('one_row_per_call_across_pages_and_status_never_goes_back', async () => {
    const events: SimEvent[] = [{ seq: 1, kind: 'tool', id: 'c1', status: 'pending', title: 'Run tests' }, ...noise(2, 600),
      { seq: 700, kind: 'tool', id: 'c1', status: 'completed' }];
    world.s1 = events.slice(0, 1);
    const { page } = await render();
    await grow('s1', events.slice(1));
    expect(page.querySelectorAll('.transcript-tool')).toHaveLength(1);
    await grow('s1', [{ seq: 701, kind: 'tool', id: 'c1', status: 'pending' }, ...noise(702, 600), { seq: 1400, kind: 'tool', id: 'c1', status: 'in_progress' }]);
    const rows = page.querySelectorAll('.transcript-tool');
    expect(rows).toHaveLength(1);
    expect(rows[0]!.textContent).toContain(t('en-US', 'transcript.tool.status.completed'));
    expect(rows[0]!.textContent).toContain('Run tests');
  });
});

describe('rendering cost', () => {
  it('a_store_change_renders_only_the_new_items', async () => {
    world.s1 = Array.from({ length: 300 }, (_, i) => doneTool(i + 1));
    const { page } = await render();
    expect(page.querySelectorAll('.transcript-item')).toHaveLength(300);
    const before = vi.mocked(useT).mock.calls.length;
    await grow('s1', [doneTool(301)]);
    expect(page.querySelectorAll('.transcript-item')).toHaveLength(301);
    const renders = vi.mocked(useT).mock.calls.length - before;
    expect(renders).toBeGreaterThan(0);
    expect(renders).toBeLessThan(30);
  });
});

describe('tool status never goes back', () => {
  it('in_progress_is_not_replaced_by_a_pending_update_in_a_later_page', async () => {
    world.s1 = [{ seq: 1, kind: 'tool', id: 'c1', status: 'in_progress', title: 'Run tests' }];
    const { page } = await render();
    await grow('s1', [...noise(2, 600), { seq: 700, kind: 'tool', id: 'c1', status: 'pending' }]);
    const rows = page.querySelectorAll('.transcript-tool');
    expect(rows).toHaveLength(1);
    expect(rows[0]!.textContent).toContain(t('en-US', 'transcript.tool.status.in_progress'));
  });
});

describe('localized values', () => {
  it('origin_tool_kind_and_unknown_status_have_zh_TW_text', async () => {
    pages = { s1: { items: [
      { kind: 'user_prompt', seq: 1, turn_id: 't', origin: 'handoff', text: 'x', delivery: 'sent' },
      { kind: 'tool_call', seq: 2, tool_call_id: 'c', tool_kind: 'execute', status: 'weird', locations: [], artifacts: [] },
    ], first_seq: 1, last_seq: 2, has_earlier: false, turn_running: false } };
    const { page } = await render('s1', 'zh-TW');
    expect(page.querySelector('.transcript-user .transcript-meta')?.textContent).toBe('交接');
    expect(page.querySelector('.transcript-tool .transcript-meta')?.textContent).toBe('工具 · 執行 · 未知（weird）');
  });
});

describe('delivery of a prompt that was still sent', () => {
  const deliveryText = (page: HTMLElement) => [...page.querySelectorAll('.transcript-delivery')].map(e => e.textContent);

  it('becomes_responded_when_the_agent_answers_in_a_later_page', async () => {
    world.s1 = [prompt(1)];
    const { page } = await render();
    expect(deliveryText(page)).toEqual([t('en-US', 'transcript.delivery.sent')]);
    await grow('s1', [delta(2, 'on it')]);
    expect(deliveryText(page)).toEqual([t('en-US', 'transcript.delivery.agent_responded')]);
    expect(agentTexts(page)).toEqual(['on it']);
  });

  it('becomes_no_response_when_the_turn_ends_without_output', async () => {
    world.s1 = [prompt(1)];
    const { page } = await render();
    await grow('s1', [{ seq: 2, kind: 'end' }]);
    expect(deliveryText(page)).toEqual([t('en-US', 'transcript.delivery.no_response')]);
  });

  it('stays_sent_and_asks_nothing_when_nothing_new_arrived', async () => {
    world.s1 = [prompt(1)];
    await render();
    const before = calls().length;
    await act(async () => { tauri.storeChanged?.({ payload: { head_seq: 1 } }); });
    await flush();
    const added = calls().slice(before);
    expect(added.map(a => a.afterSeq)).toEqual([1]);
  });

  it('more_than_1000_events_that_are_no_evidence_do_not_stall_the_view', async () => {
    world.s1 = [prompt(1), ...noise(2, 10)];
    const { page } = await render();
    expect(deliveryText(page)).toEqual([t('en-US', 'transcript.delivery.sent')]);
    await grow('s1', noise(12, 1100));
    await grow('s1', [delta(1112, 'finally')]);
    expect(agentTexts(page)).toEqual(['finally']);
    expect(calls().some(a => a.afterSeq === 1111)).toBe(true);
    await grow('s1', [delta(1113, ' more'), { seq: 1114, kind: 'tool', id: 'late', status: 'completed', title: 'Last tool' }]);
    expect(agentTexts(page)).toEqual(['finally more']);
    expect(page.textContent).toContain('Last tool');
    expect(deliveryText(page)).toEqual([t('en-US', 'transcript.delivery.sent')]);
  });

  it('five_sent_prompts_are_all_settled_three_reads_at_a_time', async () => {
    world.s1 = [1, 2, 3, 4, 5].map(seq => prompt(seq));
    const { page } = await render();
    expect(deliveryText(page)).toHaveLength(5);
    await grow('s1', [delta(6, 'answer')]);
    expect(deliveryText(page)).toEqual(Array(5).fill(t('en-US', 'transcript.delivery.agent_responded')));
    const rereads = calls().filter(a => typeof a.afterSeq === 'number' && a.afterSeq < 5);
    expect(rereads.map(a => a.afterSeq).sort()).toEqual([0, 1, 2, 3, 4]);
  });

  const wholeDelivery = (events: SimEvent[]) =>
    wholeItems(events).flatMap(i => i.kind === 'user_prompt' ? [t('en-US', `transcript.delivery.${i.delivery}`)] : []);

  it('reply_turn_end_and_the_next_prompt_arriving_together_settle_the_first_prompt', async () => {
    world.s1 = [prompt(1, 't1')];
    const { page } = await render();
    await grow('s1', [delta(2, 'answer', { turn: 't1' }), { seq: 3, kind: 'end' }, prompt(4, 't2')]);
    expect(deliveryText(page)).toEqual(wholeDelivery(world.s1));
    expect(deliveryText(page)[0]).toBe(t('en-US', 'transcript.delivery.agent_responded'));
    const reads = calls().filter(a => a.afterSeq === 0).length;
    await grow('s1', [noise(5, 1)[0]!]);
    await grow('s1', [noise(6, 1)[0]!]);
    expect(calls().filter(a => a.afterSeq === 0)).toHaveLength(reads);
  });

  it('the_same_through_the_one_second_wait', async () => {
    fakeTimers('Date');
    world.s1 = [prompt(1, 't1')];
    const { page } = await render();
    await grow('s1', noise(2, 1));
    await grow('s1', [delta(3, 'answer', { turn: 't1' }), { seq: 4, kind: 'end' }]);
    await grow('s1', [prompt(5, 't2')]);
    expect(deliveryText(page)[0]).toBe(t('en-US', 'transcript.delivery.sent'));
    await advance(DELIVERY_REFRESH_MS + 200);
    await flush();
    expect(deliveryText(page)).toEqual(wholeDelivery(world.s1));
    const reads = calls().filter(a => a.afterSeq === 0).length;
    await grow('s1', noise(6, 1));
    await advance(50);
    expect(calls().filter(a => a.afterSeq === 0)).toHaveLength(reads);
  });

  it('a_prompt_closed_by_the_next_turn_with_no_reply_stays_sent_and_is_read_no_more', async () => {
    world.s1 = [prompt(1, 't1'), prompt(2, 't2')];
    const { page } = await render();
    await grow('s1', [delta(3, 'for nobody', { turn: 't9' })]);
    const reads = calls().filter(a => a.afterSeq === 0).length;
    expect(reads).toBe(0);
    expect(deliveryText(page)).toEqual(wholeDelivery(world.s1));
  });

  it('waiting_prompts_wake_at_the_earliest_deadline', async () => {
    fakeTimers();
    const spy = vi.spyOn(Date, 'now').mockImplementation(() => clock ?? 0);
    try {
      clock = 10_000;
      world.s1 = [prompt(1), prompt(2)];
      await render();
      await grow('s1', noise(3, 1));
      const reads = (afterSeq: number) => calls().filter(a => a.afterSeq === afterSeq).length;
      expect(reads(1)).toBe(1);
      await grow('s1', noise(4, 1));
      clock = 11_200;
      await advance(199);
      expect(reads(1)).toBe(1);
      await advance(1);
      await flush();
      expect(reads(1)).toBe(2);
    } finally {
      spy.mockRestore();
    }
  });

  it('a_prompt_brought_in_by_load_earlier_is_settled_by_a_read_that_looks_far_enough', async () => {
    world.s1 = [
      ...noise(1, 989), prompt(990, 't1'), ...noise(991, 610),
      delta(1601, 'answer', { turn: 't1' }), { seq: 1602, kind: 'end' }, prompt(1603, 't2'), ...noise(1604, 397),
    ];
    const { page } = await render();
    for (let i = 0; i < 2; i++) {
      await act(async () => { button(page, 'Load earlier')?.click(); });
      await flush();
    }
    expect(deliveryText(page)).toEqual([t('en-US', 'transcript.delivery.sent'), t('en-US', 'transcript.delivery.sent')]);
    await grow('s1', noise(2001, 1));
    await grow('s1', noise(2002, 1));
    expect(deliveryText(page)).toEqual(wholeDelivery(world.s1));
    expect(deliveryText(page)[0]).toBe(t('en-US', 'transcript.delivery.agent_responded'));
    const reads = () => calls().filter(a => a.afterSeq === 989).length;
    expect(reads()).toBe(1);
    await grow('s1', noise(2003, 1));
    expect(reads()).toBe(1);
  });

  it('a_prompt_with_no_evidence_before_the_next_turn_is_read_exactly_once_after_it_arrives', async () => {
    fakeTimers('Date');
    world.s1 = [prompt(1, 't1')];
    await render();
    await grow('s1', [prompt(2, 't2')]);
    const reads = () => calls().filter(a => a.afterSeq === 0).length;
    expect(reads()).toBe(1);
    for (let seq = 3; seq <= 7; seq++) await grow('s1', noise(seq, 1));
    await advance(DELIVERY_REFRESH_MS + 200);
    await flush();
    expect(reads()).toBe(1);
  });

  it('a_failed_read_of_a_prompt_is_tried_again_without_a_new_store_change', async () => {
    fakeTimers('Date');
    world.s1 = [prompt(1)];
    await render();
    const reads = () => calls().filter(a => a.afterSeq === 0).length;
    const ok = tauri.invoke.getMockImplementation()!;
    tauri.invoke.mockImplementation(async (command: string, args: Record<string, unknown>) => {
      if (args.afterSeq === 0) throw { code: 'store_error', message: 'x' };
      return ok(command, args);
    });
    await grow('s1', noise(2, 1));
    expect(reads()).toBe(1);
    tauri.invoke.mockImplementation(ok);
    await advance(DELIVERY_REFRESH_MS + 300);
    await flush();
    expect(reads()).toBe(2);
  });

  it('the_same_prompt_is_read_again_at_most_once_a_second_and_a_waiting_read_still_happens', async () => {
    fakeTimers('Date');
    world.s1 = [prompt(1)];
    await render();
    const reads = () => calls().filter(a => a.afterSeq === 0).length;
    await grow('s1', [delta(2, 'x', { turn: 't9' })]);
    await grow('s1', [delta(3, 'y', { turn: 't9' })]);
    await grow('s1', [delta(4, 'z', { turn: 't9' })]);
    expect(reads()).toBe(1);
    await advance(DELIVERY_REFRESH_MS - 1);
    expect(reads()).toBe(1);
    await advance(1);
    await flush();
    expect(reads()).toBe(2);
    await advance(DELIVERY_REFRESH_MS + 150);
    expect(reads()).toBe(2);
  });
});

describe('a result of an earlier session never reaches the new one', () => {
  it('session_switch_with_the_old_answer_arriving_last', async () => {
    world.a = [delta(1, 'from A')];
    world.b = [delta(1, 'from B')];
    holdAll = true;
    const { page, rerender } = await render('a');
    await rerender('b');
    const forB = held.filter(h => h.args.sessionId === 'b');
    const forA = held.filter(h => h.args.sessionId === 'a');
    expect(forA.length).toBeGreaterThan(0);
    expect(forB.length).toBeGreaterThan(0);
    holdAll = false;
    await act(async () => { forB.forEach(h => h.release()); });
    await flush();
    expect(agentTexts(page)).toEqual(['from B']);
    await act(async () => { forA.forEach(h => h.release()); });
    await flush();
    expect(agentTexts(page)).toEqual(['from B']);
    expect(page.textContent).not.toContain('from A');
  });

  it('a_load_earlier_answer_of_the_old_session_is_dropped', async () => {
    world.a = sparse(1, 700, [1, 200, 201, 700], seq => delta(seq, 'a', { turn: `a${seq}` }));
    world.b = [delta(1, 'only B')];
    const { page, rerender } = await render('a');
    expect(button(page, 'Load earlier')).toBeTruthy();
    holdAll = true;
    await act(async () => { button(page, 'Load earlier')?.click(); });
    await flush();
    const early = held.filter(h => h.args.beforeSeq !== null);
    expect(early).toHaveLength(1);
    holdAll = false;
    await rerender('b');
    await act(async () => { early.forEach(h => h.release()); });
    await flush();
    expect(agentTexts(page)).toEqual(['only B']);
    expect(seqsOnScreen(page)).toEqual(['1']);
  });
});
