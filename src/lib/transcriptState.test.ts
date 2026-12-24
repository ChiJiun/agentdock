import { describe, expect, it } from 'vitest';
import type { TranscriptItem, TranscriptPage } from '../ipc/transcript';
import {
  appendPage, closingPromptSeq, cutUtf8, fromLatest, joinText, MAX_ITEM_TEXT, prependPage, SHORTENED, sentPromptSeqs, setDelivery, utf8Length,
  type TranscriptState,
} from './transcriptState';

type Agent = Extract<TranscriptItem, { kind: 'agent_text' }>;
type Tool = Extract<TranscriptItem, { kind: 'tool_call' }>;

const agent = (first: number, last: number, text: string, extra: Partial<Agent> = {}): Agent =>
  ({ kind: 'agent_text', first_seq: first, last_seq: last, turn_id: 't1', channel: 'agent_message', text, ...extra });
const tool = (seq: number, status: string, extra: Partial<Tool> = {}): Tool =>
  ({ kind: 'tool_call', seq, tool_call_id: 'c1', status, locations: [], artifacts: [], ...extra });
const page = (items: TranscriptItem[], first: number, last: number, extra: Partial<TranscriptPage> = {}): TranscriptPage =>
  ({ items, first_seq: first, last_seq: last, has_earlier: false, turn_running: false, ...extra });
const textOf = (state: TranscriptState) => state.items.map(i => i.kind === 'agent_text' ? i.text : '|').join('');

describe('text length (backend bounded(): UTF-8 bytes, code point boundary)', () => {
  it('cut_never_splits_a_multibyte_character', () => {
    const s = `${'a'.repeat(MAX_ITEM_TEXT - 1)}你`;
    expect(cutUtf8(s, MAX_ITEM_TEXT)).toBe('a'.repeat(MAX_ITEM_TEXT - 1));
    const emoji = `${'a'.repeat(MAX_ITEM_TEXT - 3)}😀`;
    expect(cutUtf8(emoji, MAX_ITEM_TEXT)).toBe('a'.repeat(MAX_ITEM_TEXT - 3));
  });

  it('join_cuts_by_bytes_for_cjk_and_emoji', () => {
    const cjk = '你'.repeat(21845);
    expect(utf8Length(cjk)).toBe(MAX_ITEM_TEXT - 1);
    expect(cjk.length).toBeLessThan(MAX_ITEM_TEXT / 2);
    expect(joinText(cjk, 'xy')).toBe(cjk + 'x' + SHORTENED);
    expect(joinText('a'.repeat(MAX_ITEM_TEXT - 1), '你好')).toBe('a'.repeat(MAX_ITEM_TEXT - 1) + SHORTENED);
    expect(joinText('a'.repeat(MAX_ITEM_TEXT - 3), '😀!')).toBe('a'.repeat(MAX_ITEM_TEXT - 3) + SHORTENED);
  });

  it('text_that_fits_is_joined_whole', () => {
    expect(joinText('你好', '😀 world')).toBe('你好😀 world');
    expect(joinText('a'.repeat(MAX_ITEM_TEXT - 4), '😀')).toBe('a'.repeat(MAX_ITEM_TEXT - 4) + '😀');
  });

  it('an_already_cut_text_takes_nothing_more', () => {
    const cutText = 'a'.repeat(MAX_ITEM_TEXT) + SHORTENED;
    expect(joinText(cutText, 'more')).toBe(cutText);
  });

  it('a_marker_written_by_the_agent_changes_nothing', () => {
    expect(joinText(`quoting ${SHORTENED}`, ' and more')).toBe(`quoting ${SHORTENED} and more`);
    expect(joinText(SHORTENED, SHORTENED)).toBe(SHORTENED + SHORTENED);
    const state = fromLatest(page([agent(1, 2, `says ${SHORTENED}`)], 1, 2));
    expect(textOf(appendPage(state, page([agent(3, 3, 'next')], 3, 3)))).toBe(`says ${SHORTENED}next`);
  });

  it('a_cut_piece_alone_keeps_its_marker_once', () => {
    const cutPiece = 'a'.repeat(MAX_ITEM_TEXT - 3) + SHORTENED;
    expect(joinText('', cutPiece)).toBe(cutPiece);
  });

  it('a_cut_later_piece_stays_cut_when_joined_behind_a_short_one', () => {
    const later = 'b'.repeat(MAX_ITEM_TEXT) + SHORTENED;
    expect(joinText('a', later)).toBe('a' + 'b'.repeat(MAX_ITEM_TEXT - 1) + SHORTENED);
    expect(utf8Length(joinText('a', later))).toBeGreaterThan(MAX_ITEM_TEXT);
  });
});

describe('joining a text a page boundary split (structure and seq only)', () => {
  const start = () => fromLatest(page([agent(1, 4, 'one ')], 1, 4));

  it('after_page_is_joined_when_nothing_lies_between', () => {
    const next = appendPage(start(), page([agent(5, 6, 'two')], 5, 6));
    expect(next.items).toEqual([agent(1, 6, 'one two')]);
    expect(next.lastSeq).toBe(6);
  });

  it('a_skipped_event_between_keeps_two_items', () => {
    const next = appendPage(start(), page([agent(6, 6, 'two')], 5, 6));
    expect(next.items).toHaveLength(2);
  });

  it('the_page_ending_in_another_event_keeps_two_items', () => {
    const state = fromLatest(page([agent(1, 4, 'one ')], 1, 5));
    expect(appendPage(state, page([agent(6, 6, 'two')], 6, 6)).items).toHaveLength(2);
  });

  it('another_turn_or_channel_or_a_missing_turn_keeps_two_items', () => {
    for (const other of [{ turn_id: 't2' }, { channel: 'agent_thought' }, { turn_id: undefined }]) {
      const next = appendPage(start(), page([agent(5, 5, 'two', other)], 5, 5));
      expect(next.items).toHaveLength(2);
    }
    const noTurn = fromLatest(page([agent(1, 4, 'one ', { turn_id: undefined })], 1, 4));
    expect(appendPage(noTurn, page([agent(5, 5, 'two', { turn_id: undefined })], 5, 5)).items).toHaveLength(1);
  });

  it('an_item_between_keeps_two_items', () => {
    const next = appendPage(start(), page([{ kind: 'plan', seq: 5, entries: ['p'] }, agent(6, 6, 'two')], 5, 6));
    expect(next.items.map(i => i.kind)).toEqual(['agent_text', 'plan', 'agent_text']);
  });

  it('load_earlier_is_put_in_front_and_joined_at_the_edge', () => {
    const state = fromLatest(page([agent(11, 12, 'world')], 11, 12, { has_earlier: true }));
    const next = prependPage(state, page([{ kind: 'plan', seq: 3, entries: [] }, agent(9, 10, 'hello ')], 3, 10, { has_earlier: true }));
    expect(next.items.map(i => i.kind)).toEqual(['plan', 'agent_text']);
    expect(next.items[1]).toEqual(agent(9, 12, 'hello world'));
    expect(next.firstSeq).toBe(3);
    expect(next.hasEarlier).toBe(true);
  });

  it('load_earlier_does_not_join_when_the_held_first_event_made_no_item', () => {
    const state = fromLatest(page([agent(12, 12, 'world')], 11, 12));
    const next = prependPage(state, page([agent(9, 10, 'hello ')], 9, 10));
    expect(next.items).toHaveLength(2);
    expect(textOf(next)).toBe('hello world');
  });

  it('load_earlier_does_not_join_across_a_skipped_event', () => {
    const state = fromLatest(page([agent(11, 12, 'world')], 11, 12));
    const next = prependPage(state, page([agent(8, 9, 'hello ')], 8, 10));
    expect(next.items).toHaveLength(2);
  });

  it('an_empty_earlier_page_keeps_every_item', () => {
    const state = fromLatest(page([agent(11, 12, 'world')], 11, 12, { has_earlier: true }));
    const next = prependPage(state, page([], 11, 11, { has_earlier: false }));
    expect(next.items).toEqual(state.items);
    expect(next.hasEarlier).toBe(false);
    expect(next.firstSeq).toBe(11);
  });

  it('items_of_a_page_that_overlaps_what_is_held_are_ignored', () => {
    const state = fromLatest(page([agent(5, 6, 'held')], 5, 6, { has_earlier: true }));
    const again = appendPage(state, page([agent(5, 6, 'held'), agent(7, 7, '!')], 5, 7));
    expect(again.items.map(i => i.kind === 'agent_text' ? i.first_seq : -1)).toEqual([5, 7]);
  });

  it('an_item_seq_is_never_shown_twice', () => {
    const state = fromLatest(page([agent(1, 2, 'a'), { kind: 'plan', seq: 3, entries: [] }], 1, 3));
    const next = appendPage(state, page([{ kind: 'plan', seq: 3, entries: [] }, { kind: 'plan', seq: 4, entries: [] }], 3, 4));
    expect(next.items.map(i => i.kind === 'agent_text' ? i.first_seq : i.seq)).toEqual([1, 3, 4]);
  });
});

describe('a long conversation keeps every item', () => {
  const tools = (from: number, to: number) => Array.from({ length: to - from + 1 }, (_, i) => tool(from + i, 'completed', { tool_call_id: `c${from + i}` }));
  const all = tools(1, 1500);

  it('appended_pages_drop_nothing', () => {
    let state = fromLatest(page(tools(1, 500), 1, 500));
    for (const first of [501, 1001]) state = appendPage(state, page(tools(first, first + 499), first, first + 499));
    expect(state.items).toEqual(all);
  });

  it('earlier_pages_drop_nothing', () => {
    let state = fromLatest(page(tools(1001, 1500), 1001, 1500, { has_earlier: true }));
    for (const first of [501, 1]) state = prependPage(state, page(tools(first, first + 499), first, first + 499, { has_earlier: first > 1 }));
    expect(state.items).toEqual(all);
  });
});

describe('tool_call rows', () => {
  it('one_row_per_id_and_status_never_goes_back', () => {
    let state = fromLatest(page([tool(2, 'completed', { title: 'Run' })], 1, 2));
    state = appendPage(state, page([tool(5, 'pending')], 5, 5));
    state = appendPage(state, page([tool(7, 'in_progress')], 7, 7));
    expect(state.items).toHaveLength(1);
    expect(state.items[0]).toMatchObject({ seq: 2, status: 'completed', title: 'Run' });
  });

  it('failed_also_holds_and_a_final_status_can_still_be_replaced_by_a_final_one', () => {
    let state = fromLatest(page([tool(2, 'failed')], 1, 2));
    state = appendPage(state, page([tool(4, 'pending')], 4, 4));
    expect(state.items[0]).toMatchObject({ status: 'failed' });
    state = appendPage(state, page([tool(6, 'completed')], 6, 6));
    expect(state.items[0]).toMatchObject({ status: 'completed' });
  });

  it('pending_then_progress_then_done_advances', () => {
    let state = fromLatest(page([tool(2, 'pending')], 1, 2));
    state = appendPage(state, page([tool(4, 'in_progress')], 4, 4));
    expect(state.items[0]).toMatchObject({ status: 'in_progress' });
    state = appendPage(state, page([tool(6, 'completed')], 6, 6));
    expect(state.items[0]).toMatchObject({ status: 'completed' });
  });

  it('in_progress_is_not_replaced_by_pending_in_a_later_page', () => {
    let state = fromLatest(page([tool(2, 'in_progress', { title: 'Run' })], 1, 2));
    state = appendPage(state, page([tool(5, 'pending')], 5, 5));
    expect(state.items).toHaveLength(1);
    expect(state.items[0]).toMatchObject({ status: 'in_progress', title: 'Run' });
    const older = prependPage(fromLatest(page([tool(30, 'in_progress')], 30, 30, { has_earlier: true })), page([tool(5, 'pending')], 5, 6));
    expect(older.items[0]).toMatchObject({ seq: 5, status: 'in_progress' });
  });

  it('other_fields_change_only_with_a_new_value_and_artifacts_are_united', () => {
    const a = { sha256: 'a'.repeat(64), bytes: 10 };
    const b = { sha256: 'b'.repeat(64), bytes: 20 };
    let state = fromLatest(page([tool(2, 'pending', { title: 'Run', tool_kind: 'execute', locations: ['x.rs'], artifacts: [a] })], 1, 2));
    state = appendPage(state, page([tool(4, 'in_progress', { artifacts: [a, b] })], 4, 4));
    expect(state.items[0]).toMatchObject({ title: 'Run', tool_kind: 'execute', locations: ['x.rs'], artifacts: [a, b] });
    state = appendPage(state, page([tool(6, 'completed', { title: 'Run tests', locations: ['y.rs'] })], 6, 6));
    expect(state.items[0]).toMatchObject({ title: 'Run tests', tool_kind: 'execute', locations: ['y.rs'] });
  });

  it('an_earlier_page_with_the_same_id_merges_into_the_older_position', () => {
    const state = fromLatest(page([agent(20, 20, 'x'), tool(30, 'completed')], 20, 30, { has_earlier: true }));
    const next = prependPage(state, page([tool(5, 'pending', { title: 'Run' })], 5, 6));
    expect(next.items.map(i => i.kind)).toEqual(['tool_call', 'agent_text']);
    expect(next.items[0]).toMatchObject({ seq: 5, status: 'completed', title: 'Run' });
  });
});

describe('which sent prompts are read again', () => {
  const prompt = (seq: number, turn: string): TranscriptItem =>
    ({ kind: 'user_prompt', seq, turn_id: turn, origin: 'user', text: 'hi', delivery: 'sent' });

  it('every_sent_prompt_is_listed_newest_first_whatever_follows_it', () => {
    const state = fromLatest(page([prompt(1, 'a'), prompt(3, 'b'), prompt(5, 'b'), prompt(7, 'c')], 1, 7));
    expect(sentPromptSeqs(state)).toEqual([7, 5, 3, 1]);
  });

  it('the_closing_prompt_is_the_first_later_prompt_of_another_turn', () => {
    const state = fromLatest(page([prompt(1, 'a'), prompt(3, 'a'), prompt(5, 'b'), prompt(7, 'c')], 1, 7));
    expect(closingPromptSeq(state, 1)).toBe(5);
    expect(closingPromptSeq(state, 3)).toBe(5);
    expect(closingPromptSeq(state, 5)).toBe(7);
    expect(closingPromptSeq(state, 7)).toBeUndefined();
    expect(closingPromptSeq(state, 99)).toBeUndefined();
  });

  it('a_status_named_like_an_object_property_ranks_as_final', () => {
    const a = fromLatest(page([tool(2, 'in_progress')], 1, 2));
    expect(appendPage(a, page([tool(4, 'constructor')], 4, 4)).items[0]).toMatchObject({ status: 'constructor' });
  });
});

describe('delivery', () => {
  const prompt = (seq: number, delivery: 'sent' | 'agent_responded' | 'no_response'): TranscriptItem =>
    ({ kind: 'user_prompt', seq, turn_id: 't', origin: 'user', text: 'hi', delivery });

  it('sent_moves_forward_only', () => {
    const state = fromLatest(page([prompt(1, 'sent'), prompt(3, 'agent_responded')], 1, 3));
    expect((setDelivery(state, 1, 'no_response').items[0] as { delivery: string }).delivery).toBe('no_response');
    expect(setDelivery(state, 3, 'no_response')).toBe(state);
    expect(setDelivery(state, 1, 'sent')).toBe(state);
    const done = setDelivery(state, 1, 'agent_responded');
    expect(setDelivery(done, 1, 'no_response')).toBe(done);
  });
});
