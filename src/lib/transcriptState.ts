import type { Delivery, TranscriptItem, TranscriptPage } from '../ipc/transcript';

type AgentText = Extract<TranscriptItem, { kind: 'agent_text' }>;
type ToolCall = Extract<TranscriptItem, { kind: 'tool_call' }>;

/** `MAX_ITEM_TEXT` and `SHORTENED` of `src-tauri/src/commands/transcript.rs`; the unit is UTF-8 bytes. */
export const MAX_ITEM_TEXT = 64 * 1024;
export const SHORTENED = '…(shortened)';

const encoder = new TextEncoder();
const decoder = new TextDecoder();
const SHORTENED_BYTES = encoder.encode(SHORTENED).length;

export const utf8Length = (text: string) => encoder.encode(text).length;

/** At most `max` UTF-8 bytes, cut on a code point boundary (never inside a multi-byte sequence). */
export function cutUtf8(text: string, max: number): string {
  const bytes = encoder.encode(text);
  if (bytes.length <= max) return text;
  let end = max;
  while (end > 0 && (bytes[end]! & 0xc0) === 0x80) end -= 1;
  return decoder.decode(bytes.subarray(0, end));
}

/**
 * The backend keeps an uncut text at most `MAX_ITEM_TEXT` bytes and a cut one longer (the cut
 * body plus `SHORTENED`), so the length alone says whether a text was cut. The text itself never
 * does: an agent can write the marker.
 */
const wasCut = (text: string) => utf8Length(text) > MAX_ITEM_TEXT;

/** `bounded(head, add)` of the backend, for two texts that are already stored items. */
export function joinText(head: string, add: string): string {
  if (wasCut(head)) return head;
  const addCut = wasCut(add);
  const body = addCut ? decoder.decode(encoder.encode(add).subarray(0, utf8Length(add) - SHORTENED_BYTES)) : add;
  const text = head + body;
  return addCut || utf8Length(text) > MAX_ITEM_TEXT ? cutUtf8(text, MAX_ITEM_TEXT) + SHORTENED : text;
}

export interface TranscriptState {
  items: TranscriptItem[];
  /** Seq of the first / last session event covered, including events that made no item. */
  firstSeq: number;
  lastSeq: number;
  hasEarlier: boolean;
  turnRunning: boolean;
}

const startOf = (item: TranscriptItem) => item.kind === 'agent_text' ? item.first_seq : item.seq;
/** pending < in_progress < completed = failed; an unknown status ranks with the final ones so it is never hidden. */
const STATUS_RANK = new Map([['pending', 0], ['in_progress', 1]]);
const rank = (status: string) => STATUS_RANK.get(status) ?? 2;

/** `older` and `newer` are the same `tool_call_id` in seq order. */
function mergeTool(older: ToolCall, newer: ToolCall): ToolCall {
  const artifacts = [...older.artifacts];
  for (const a of newer.artifacts) {
    if (!artifacts.some(b => b.sha256 === a.sha256 && b.bytes === a.bytes)) artifacts.push(a);
  }
  return {
    ...older,
    title: newer.title ?? older.title,
    tool_kind: newer.tool_kind ?? older.tool_kind,
    approval_id: newer.approval_id ?? older.approval_id,
    locations: newer.locations.length > 0 ? newer.locations : older.locations,
    status: rank(newer.status) >= rank(older.status) ? newer.status : older.status,
    artifacts,
  };
}

/** One row per `tool_call_id`; the input is in seq order. */
function combine(items: TranscriptItem[]): TranscriptItem[] {
  const out: TranscriptItem[] = [];
  const tools = new Map<string, number>();
  for (const item of items) {
    if (item.kind === 'tool_call') {
      const at = tools.get(item.tool_call_id);
      if (at !== undefined) {
        out[at] = mergeTool(out[at] as ToolCall, item);
        continue;
      }
      tools.set(item.tool_call_id, out.length);
    }
    out.push(item);
  }
  return out;
}

/** The structure the backend merges on: same turn and channel (a missing turn equals only a missing one). */
const sameRun = (a: AgentText, b: AgentText) => a.turn_id === b.turn_id && a.channel === b.channel;

const joinItems = (a: AgentText, b: AgentText): AgentText =>
  ({ ...a, first_seq: a.first_seq, last_seq: b.last_seq, text: joinText(a.text, b.text) });

export function fromLatest(page: TranscriptPage): TranscriptState {
  return {
    items: combine(page.items),
    firstSeq: page.first_seq,
    lastSeq: page.last_seq,
    hasEarlier: page.has_earlier,
    turnRunning: page.turn_running,
  };
}

/**
 * `page` was read with `after_seq` = `state.lastSeq`, so no session event lies between the two.
 * The last item and the first item of the page are one text only when the first ends at
 * `state.lastSeq`, the second starts at `page.first_seq` and both have the same turn and channel.
 */
export function appendPage(state: TranscriptState, page: TranscriptPage): TranscriptState {
  const fresh = page.items.filter(item => startOf(item) > state.lastSeq);
  let head = state.items;
  const tail = head[head.length - 1];
  const first = fresh[0];
  if (tail?.kind === 'agent_text' && first?.kind === 'agent_text' && tail.last_seq === state.lastSeq &&
    first.first_seq === page.first_seq && sameRun(tail, first)) {
    head = [...head.slice(0, -1), joinItems(tail, first)];
    fresh.shift();
  }
  return {
    ...state,
    items: combine([...head, ...fresh]),
    lastSeq: Math.max(state.lastSeq, page.last_seq),
    turnRunning: page.turn_running,
  };
}

/**
 * `page` was read with `before_seq` = `state.firstSeq`. It is put in front of the items; nothing
 * is replaced.
 */
export function prependPage(state: TranscriptState, page: TranscriptPage): TranscriptState {
  if (page.last_seq >= state.firstSeq) return { ...state, hasEarlier: page.has_earlier };
  const older = [...page.items];
  const last = older[older.length - 1];
  const next = state.items[0];
  let rest = state.items;
  if (last?.kind === 'agent_text' && next?.kind === 'agent_text' && last.last_seq === page.last_seq &&
    next.first_seq === state.firstSeq && sameRun(last, next)) {
    older[older.length - 1] = joinItems(last, next);
    rest = rest.slice(1);
  }
  return {
    ...state,
    items: combine([...older, ...rest]),
    firstSeq: page.first_seq,
    hasEarlier: page.has_earlier,
  };
}

/** Only `sent` moves, and only to a final value. */
export function setDelivery(state: TranscriptState, seq: number, delivery: Delivery): TranscriptState {
  if (delivery === 'sent') return state;
  let changed = false;
  const items = state.items.map(item => {
    if (item.kind !== 'user_prompt' || item.seq !== seq || item.delivery !== 'sent') return item;
    changed = true;
    return { ...item, delivery };
  });
  return changed ? { ...state, items } : state;
}

/** Newest first. */
export function sentPromptSeqs(state: TranscriptState): number[] {
  const seqs: number[] = [];
  for (const item of state.items) if (item.kind === 'user_prompt' && item.delivery === 'sent') seqs.push(item.seq);
  return seqs.reverse();
}

/**
 * Seq of the first later prompt of another turn: the backend's search for the delivery of the
 * prompt at `seq` ends there. A read that already covered that seq has the final answer (which
 * can be `agent_responded`, `no_response` or `sent`); an older read has not.
 */
export function closingPromptSeq(state: TranscriptState, seq: number): number | undefined {
  const own = state.items.find(item => item.kind === 'user_prompt' && item.seq === seq);
  if (own?.kind !== 'user_prompt') return undefined;
  for (const item of state.items) {
    if (item.kind === 'user_prompt' && item.seq > seq && item.turn_id !== own.turn_id) return item.seq;
  }
  return undefined;
}

/** Seq of the plan to show: a plan update replaces the whole plan, so only the newest is rendered. */
export function latestPlanSeq(items: readonly TranscriptItem[]): number | undefined {
  let seq: number | undefined;
  for (const item of items) if (item.kind === 'plan') seq = item.seq;
  return seq;
}
