import type { Delivery, TranscriptItem, TranscriptPage } from '../ipc/transcript';

/**
 * Test-only model of `transcript_page` (`src-tauri/src/commands/transcript.rs`): the same cursor,
 * limit, merge, look-ahead and 64 KiB rules, written independently of `transcriptState.ts` so a
 * test over both is not circular. A `noise` event makes no item and is no evidence (an event
 * that is skipped, or a state change that only moves the session); `end` ends the turn.
 * Modelled as in `build_items` / `verdict_of`: a tool call is evidence only for its own turn (or
 * with none), a tool update replaces `locations` when given and adds a new artifact link, and a
 * later prompt of another turn ends the delivery search. Not modelled: state changes to
 * closed/failed/disconnected as evidence and notices; tests do not use them.
 */
export type SimEvent =
  | { seq: number; kind: 'prompt'; turn: string; text: string }
  | { seq: number; kind: 'delta'; turn?: string; channel?: string; text: string }
  | { seq: number; kind: 'tool'; id: string; status: string; title?: string; bytes?: number; locations?: string[]; turn?: string }
  | { seq: number; kind: 'plan'; entries: string[] }
  | { seq: number; kind: 'noise' }
  | { seq: number; kind: 'end' };

const MAX = 64 * 1024;
const MARK = '…(shortened)';
const LOOKAHEAD = 500;

function cut(text: string): string {
  let bytes = Buffer.from(text, 'utf8');
  if (bytes.length <= MAX) return text;
  let end = MAX;
  while (end > 0 && (bytes[end]! & 0xc0) === 0x80) end -= 1;
  bytes = bytes.subarray(0, end);
  return bytes.toString('utf8') + MARK;
}
const bounded = (head: string, add: string) => Buffer.byteLength(head, 'utf8') > MAX ? head : cut(head + add);

function verdict(after: readonly SimEvent[], turn: string): Delivery | undefined {
  for (const e of after) {
    if (e.kind === 'delta' && (e.channel ?? 'agent_message') === 'agent_message' && (e.turn === undefined || e.turn === turn)) return 'agent_responded';
    if (e.kind === 'tool' && (e.turn === undefined || e.turn === turn)) return 'agent_responded';
    if (e.kind === 'plan') return 'agent_responded';
    if (e.kind === 'end') return 'no_response';
    if (e.kind === 'prompt' && e.turn !== turn) return 'sent';
  }
  return undefined;
}

function build(events: readonly SimEvent[], more: readonly SimEvent[]): TranscriptItem[] {
  const items: TranscriptItem[] = [];
  const tools = new Map<string, number>();
  let prevDelta = false;
  for (const e of events) {
    const wasDelta = prevDelta;
    prevDelta = false;
    if (e.kind === 'prompt') {
      const after = events.filter(x => x.seq > e.seq);
      const v = verdict(after, e.turn) ?? verdict(more, e.turn) ?? 'sent';
      items.push({ kind: 'user_prompt', seq: e.seq, turn_id: e.turn, origin: 'user', text: bounded('', e.text), delivery: v });
    } else if (e.kind === 'delta') {
      prevDelta = true;
      const channel = e.channel ?? 'agent_message';
      const last = items[items.length - 1];
      if (wasDelta && last?.kind === 'agent_text' && last.turn_id === e.turn && last.channel === channel) {
        last.last_seq = e.seq;
        last.text = bounded(last.text, e.text);
      } else {
        items.push({ kind: 'agent_text', first_seq: e.seq, last_seq: e.seq, ...(e.turn ? { turn_id: e.turn } : {}), channel, text: bounded('', e.text) });
      }
    } else if (e.kind === 'tool') {
      const at = tools.get(e.id);
      const link = e.bytes === undefined ? [] : [{ sha256: 'a'.repeat(64), bytes: e.bytes }];
      const row = at === undefined ? undefined : items[at];
      if (row?.kind === 'tool_call') {
        row.status = e.status;
        if (e.title) row.title = e.title;
        if (e.locations) row.locations = e.locations;
        for (const l of link) if (!row.artifacts.some(a => a.sha256 === l.sha256 && a.bytes === l.bytes)) row.artifacts.push(l);
      } else {
        tools.set(e.id, items.length);
        items.push({ kind: 'tool_call', seq: e.seq, tool_call_id: e.id, ...(e.title ? { title: e.title } : {}), status: e.status, locations: e.locations ?? [], artifacts: link });
      }
    } else if (e.kind === 'plan') {
      items.push({ kind: 'plan', seq: e.seq, entries: e.entries });
    }
  }
  return items;
}

export function simPage(
  all: readonly SimEvent[],
  cursor: { afterSeq?: number | null; beforeSeq?: number | null },
  limit: number,
  turnRunning = false,
): TranscriptPage {
  const n = Math.min(Math.max(limit, 1), 500);
  const sorted = [...all].sort((a, b) => a.seq - b.seq);
  let events: SimEvent[];
  if (cursor.afterSeq != null) events = sorted.filter(e => e.seq > cursor.afterSeq!).slice(0, n);
  else {
    const before = cursor.beforeSeq ?? Number.MAX_SAFE_INTEGER;
    events = sorted.filter(e => e.seq < before).slice(-n);
  }
  const anchor = cursor.afterSeq != null ? cursor.afterSeq + 1 : cursor.beforeSeq ?? undefined;
  const first = events[0]?.seq ?? anchor ?? 0;
  const last = events[events.length - 1]?.seq ?? cursor.afterSeq ?? first;
  const more = sorted.filter(e => e.seq > last).slice(0, LOOKAHEAD);
  return {
    items: build(events, more),
    first_seq: first,
    last_seq: last,
    has_earlier: first > 1 && sorted.some(e => e.seq < first),
    turn_running: turnRunning,
  };
}

/** What one request for the whole session would give: the reference for "nothing lost, nothing twice". */
export function wholeItems(all: readonly SimEvent[]): TranscriptItem[] {
  return build([...all].sort((a, b) => a.seq - b.seq), []);
}
