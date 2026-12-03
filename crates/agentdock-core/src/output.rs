//! Output governance for streamed agent text (P3-5a): coalescing, per-turn limits and
//! cross-chunk redaction. Pure functions of their inputs: no I/O, and time is a parameter
//! (`now_ms`, a monotonic clock supplied by the caller).
//!
//! # How cross-chunk redaction works
//!
//! Text that has not been emitted yet is kept **raw** (the "carry"). A flush scans
//! `carry + new text` and may only emit a prefix `W[..c]` when the cut `c` is *safe*: at least
//! [`OutputLimits::carry_chars`] characters from the end, and no redaction match crosses it. The
//! check uses only the public [`Redactor`] API:
//! `redact(W[..c]) + redact(W[c..]) == redact(W)`. When a cut fails, it moves left (distance
//! doubles each time), so a token that was already partially matched at the end of the window is
//! never emitted half redacted. Clean text takes a fast path (one redaction pass).
//!
//! # Guarantee (frozen scope)
//!
//! A secret whose single match is not longer than `carry_chars` (default 256) never has a
//! substring of 8 or more characters in any `Delta`, however the text is cut into chunks, whatever
//! the timing, and whether or not a limit fires.
//!
//! A match that is longer than that and for which no safe cut exists (a long header value, a long
//! structured array) **fails closed**: the channel enters a dropping state. **All remaining output
//! of that message is dropped**, counted in `dropped_bytes`, until the next message boundary: a
//! channel change, [`OutputGovernor::before_other_event`], [`OutputGovernor::end_turn`], or a
//! per-message or per-turn byte limit (which stops all text anyway). No structure is parsed:
//! dropping too much is the point.
//!
//! On entering that state the window `W` is cut at a **provably safe** point `c` and only
//! `redact(W[..c])` is emitted (its `applied` set lists the rules whose marker is in that text,
//! plus `Truncated`). `W[c..]` is dropped. `c` must satisfy all of
//!
//! 1. at least `carry_chars` raw characters lie after `c`;
//! 2. `c` is on a char boundary;
//! 3. `redact(W[..c]) + redact(W[c..]) == redact(W)`.
//!
//! Unlike the cut of the normal path, the tail after `c` is not limited in length, because it is
//! dropped anyway. Safety argument: take any secret whose single match is at most `carry_chars`
//! characters and that crosses `c`. It starts before `c` and, because of condition 1, ends inside
//! `W`, so `redact(W)` recognizes it whole. `redact(W[..c])` and `redact(W[c..])` each see only a
//! piece of it, so the equality of condition 3 does not hold and that `c` is never chosen. (This
//! does not depend on the secret containing no whitespace.) Matches longer than `carry_chars` are
//! outside the guarantee, as everywhere else. (When the equality holds, the emitted text is
//! `redact(W[..c])` and a prefix of `redact(W)`, so which candidate is picked only changes how
//! much is kept, never safety; the one exception is a candidate that violates condition 1.) With no
//! qualifying `c` the whole window is dropped and the `Delta` that carries `Truncated` contains only the marker `[REDACTED:truncated]`.
//!
//! Cost: candidates are tried from the back, at most `FALLBACK_CANDIDATES` (32) of them (the
//! latest allowed position, then the position after each whitespace character to its left, then
//! the line start); each costs two `redact_text` calls on at most one window (about 12,288
//! characters). The fallback runs at most once per message, so the work is bounded by
//! 33 window redactions per entry into the dropping state.
//!
//! Limits and events: each [`LimitKind`] is reported at most once per turn. `max_turn_events` keeps
//! counting after a text limit, so a text limit can be followed by `Limited(MaxTurnEvents)`; the
//! reverse does not happen (after the events limit text is already stopped, so no text limit is
//! reported). In `TurnCancelled` mode that can mean two `Limited` events: downstream should act on
//! [`OutputGovernor::cancel_requested`] and send `session/cancel` once. `Suppressed` is not produced
//! when a text limit is already in effect: `Limited` is the signal then.
//!
//! [`GovernorOutput::Suppressed`] corresponds to the event `session.output_limited` with
//! `limit: redaction_fallback` and `action: truncated` (see `docs/contracts/events.md`); P3-5b
//! writes it. It is not a size cap.
//!
//! Each time a channel enters the state, [`GovernorOutput::Suppressed`] is produced once, after
//! the delta that carries `Truncated`; P3-5b should write it as "the rest of this message is
//! hidden". It also covers a state that begins and ends inside one flush (`before_other_event`,
//! channel change, `end_turn`), where [`OutputGovernor::is_dropping`] can no longer see it.
//!
//! [`OutputGovernor::is_dropping`] tells the caller that a channel is in that state: it turns true
//! in the call that emitted the `Truncated` delta and false again in the call that ends the
//! message. P3-5b should check it after every `push_chunk` and `tick` and record or show it (for
//! example in the event that carries the `Truncated` delta); `dropped_bytes` gives the amount.
//!
//! # Known limits, to be repeated in any UI or doc that mentions this module
//!
//! - Redaction stays best effort (see [`crate::redact`]).
//! - Many whitespace characters after a header separator can put the two halves of one match
//!   further apart than the carry.
//! - A known secret or token longer than `carry_chars` that does not trigger the fallback can
//!   still be cut by a flush.
//! - A private key `BEGIN` line that is split by `before_other_event` (or a channel change) is
//!   not detected; a `BEGIN` without `END` drops the rest of the turn's text on that channel.
//! - The last `carry_chars` characters of a stream are held back. When a stream pauses they are
//!   only sent after the next chunk, [`OutputGovernor::before_other_event`] or
//!   [`OutputGovernor::end_turn`] (a tick flushes only what is older than the cut).
//! - `before_other_event` and a channel change flush everything: a secret that straddles such a
//!   flush is not detected (the halves belong to different events). In particular, calling them in
//!   the middle of a long array or a long header value cuts that value in two; P3-5b must not
//!   interleave other events or channels inside one message.
//! - When a limit fires, the text before the cut is redacted first and the last `carry_chars`
//!   characters (which could be the start of a secret) are discarded and counted as dropped.
//! - `carry_chars` larger than 4096 is clamped to 4096 by [`OutputGovernor::new`].
//! - With a carry between `carry_chars` and 4 x `carry_chars` and every chunk already due for a
//!   flush, each byte costs a constant factor more (about 20 to 33 microseconds per byte), which
//!   cannot exhaust resources in practice.
//! - `now_ms` that goes backwards is treated as "no time has passed" (age saturates at 0).
//! - A flush can cost tens of redaction passes over up to ~12,000 characters when a long match
//!   keeps cuts unsafe (about 11 s per 8 MiB of unclosed structured value before the fail-closed
//!   path, far less now). P3-5b must call this module from a blocking thread, never from an async
//!   task.
//!
//! # `dropped_bytes`
//!
//! [`OutputGovernor::dropped_bytes`] counts bytes that were received but never emitted in the
//! current turn: raw bytes of chunks after a limit fired or the part of a chunk beyond the limit,
//! raw bytes of the discarded tail at a limit, raw bytes dropped by the fail-closed state or
//! inside a private key body, and *redacted* bytes of deltas dropped because of
//! the event limit (so it mixes raw and redacted bytes and is only an indicator). The value in
//! [`GovernorOutput::Limited`] is a snapshot at the moment the limit fired; the total, including
//! what [`OutputGovernor::end_turn`] dropped while flushing, stays readable after `end_turn` until
//! the next turn receives its first chunk or event.

use std::collections::BTreeSet;
use std::sync::LazyLock;

use regex::Regex;

use crate::redact::{RedactionRule, Redactor};

/// Raw characters folded into one flush step. With the carry that is kept raw (at most
/// [`MAX_CARRY_CHARS`]) a window is at most 12,288 characters, so even a 4x marker expansion stays
/// below the redactor's 65,536-character bound: no `Delta` is ever truncated or too long.
const SEGMENT_CHARS: usize = 8192;
/// A raw carry longer than this is not held back any further (see "Limits").
const MAX_CARRY_CHARS: usize = 4096;
/// Raw characters kept while a private key is open, so an `-----END ...-----` line that is split
/// between two chunks is still recognized.
const KEY_TAIL_CHARS: usize = 64;
const MARKER_PREFIX: &str = "[REDACTED:";
const CHANNELS: [Channel; 3] = [
    Channel::AgentMessage,
    Channel::AgentThought,
    Channel::UserMessage,
];

// Same shapes as the private key rule of `redact.rs`; compile-time constants covered by tests.
#[allow(clippy::expect_used)]
static KEY_BEGIN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"-----BEGIN [A-Z ]*PRIVATE KEY(?: BLOCK)?-----").expect("static pattern")
});
#[allow(clippy::expect_used)]
static KEY_END: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"-----END [A-Z ]*PRIVATE KEY(?: BLOCK)?-----").expect("static pattern")
});

#[derive(Debug, Clone, Copy)]
pub struct OutputLimits {
    pub flush_interval_ms: u64,
    pub flush_bytes: usize,
    pub max_turn_bytes: usize,
    pub max_turn_events: u32,
    pub max_message_bytes: usize,
    /// Characters held back by every flush except the last one.
    pub carry_chars: usize,
}

impl Default for OutputLimits {
    fn default() -> Self {
        Self {
            flush_interval_ms: 100,
            flush_bytes: 16 * 1024,
            max_turn_bytes: 8 * 1024 * 1024,
            max_turn_events: 20_000,
            max_message_bytes: 1024 * 1024,
            carry_chars: 256,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Channel {
    AgentMessage,
    AgentThought,
    UserMessage,
}

impl Channel {
    fn index(self) -> usize {
        match self {
            Channel::AgentMessage => 0,
            Channel::AgentThought => 1,
            Channel::UserMessage => 2,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LimitKind {
    MaxTurnBytes,
    MaxTurnEvents,
    MaxMessageBytes,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LimitAction {
    Truncated,
    TurnCancelled,
}

#[derive(Debug, Clone, PartialEq)]
pub enum GovernorOutput {
    /// `applied` lists the rules that fired on exactly the text of this delta.
    Delta {
        channel: Channel,
        text: String,
        coalesced_chunks: u32,
        applied: BTreeSet<RedactionRule>,
    },
    /// The rest of the current message on `channel` is hidden (fail closed, see the module
    /// documentation). Written once each time the dropping state is entered, after the `Delta`
    /// that carries `Truncated`. It does not count toward `max_turn_events`.
    Suppressed { channel: Channel },
    /// Written once per [`LimitKind`] per turn, when that limit first fires. `dropped_bytes` is a
    /// snapshot; see the module documentation.
    Limited {
        limit: LimitKind,
        action: LimitAction,
        dropped_bytes: u64,
    },
}

/// Per-channel buffer. Both `carry` and `pending` are raw text that was not emitted yet.
#[derive(Default)]
struct ChannelBuf {
    carry: String,
    pending: String,
    chunks: u32,
    first_at_ms: u64,
    in_private_key: bool,
    key_tail: String,
    /// Fail-closed state after a fallback: everything up to the next message boundary is
    /// dropped.
    dropping: bool,
    /// The dropping state was entered since the last `Suppressed` output.
    suppressed: bool,
    /// `carry.chars().count()`, kept in step with `carry`.
    carry_chars: usize,
}

struct Part {
    text: String,
    chunks: u32,
    applied: BTreeSet<RedactionRule>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    /// Size or time flush: hold back the carry.
    Partial,
    /// Everything goes out (end of turn, other event, channel change).
    Final,
    /// A limit fired: emit the safe prefix, discard the carry.
    Limit,
}

/// Coalesces, limits and redacts the text of one turn.
///
/// Once any limit fires, the governor stops storing text until [`OutputGovernor::end_turn`]:
/// further text only adds to `dropped_bytes`. Deltas it emits count toward `max_turn_events`
/// together with the events announced through [`OutputGovernor::before_other_event`].
pub struct OutputGovernor {
    limits: OutputLimits,
    on_limit: LimitAction,
    bufs: [ChannelBuf; 3],
    current: Option<Channel>,
    turn_bytes: usize,
    message_bytes: usize,
    turn_events: u32,
    dropped_bytes: u64,
    stopped: bool,
    fired: [bool; 3],
    cancel: bool,
    /// `end_turn` ran; `dropped_bytes` is cleared when the next turn starts.
    ended: bool,
}

impl OutputGovernor {
    /// `limits.carry_chars` above 4096 is clamped to 4096.
    pub fn new(mut limits: OutputLimits, on_limit: LimitAction) -> Self {
        limits.carry_chars = limits.carry_chars.min(MAX_CARRY_CHARS);
        Self {
            limits,
            on_limit,
            bufs: Default::default(),
            current: None,
            turn_bytes: 0,
            message_bytes: 0,
            turn_events: 0,
            dropped_bytes: 0,
            stopped: false,
            fired: [false; 3],
            cancel: false,
            ended: false,
        }
    }

    /// Feed one ACP text chunk. `now_ms` is a monotonic clock from the caller.
    ///
    /// A chunk that crosses a byte limit is admitted up to the limit (cut on a character
    /// boundary), the admitted text is flushed with its last `carry_chars` characters discarded
    /// (a secret may continue in the dropped part), and one `Limited` follows. A chunk that ends
    /// exactly at a limit is not over it.
    pub fn push_chunk(
        &mut self,
        channel: Channel,
        text: &str,
        now_ms: u64,
        redactor: &Redactor,
    ) -> Vec<GovernorOutput> {
        self.begin_turn();
        let mut out = Vec::new();
        if text.is_empty() {
            return out;
        }
        if self.stopped {
            self.dropped_bytes += text.len() as u64;
            return out;
        }
        if let Some(cur) = self.current {
            if cur != channel {
                self.flush_channel(cur, Mode::Final, redactor, &mut out);
                self.message_bytes = 0;
            }
        }
        self.current = Some(channel);

        let turn_room = self.limits.max_turn_bytes.saturating_sub(self.turn_bytes);
        let message_room = self
            .limits
            .max_message_bytes
            .saturating_sub(self.message_bytes);
        let room = turn_room.min(message_room);
        if text.len() > room {
            let kind = if turn_room <= message_room {
                LimitKind::MaxTurnBytes
            } else {
                LimitKind::MaxMessageBytes
            };
            let cut = floor_char_boundary(text, room);
            if cut > 0 {
                self.turn_bytes += cut;
                self.message_bytes += cut;
                self.append(channel, &text[..cut], now_ms);
            }
            self.flush_channel(channel, Mode::Limit, redactor, &mut out);
            self.dropped_bytes += (text.len() - cut) as u64;
            if !self.stopped {
                self.fire(kind, &mut out);
            }
            return out;
        }

        self.turn_bytes += text.len();
        self.message_bytes += text.len();
        if self.bufs[channel.index()].dropping {
            // Fail closed: counted now, never buffered.
            self.dropped_bytes += text.len() as u64;
            return out;
        }
        self.append(channel, text, now_ms);
        if self.due(channel, now_ms) {
            self.flush_channel(channel, Mode::Partial, redactor, &mut out);
        }
        out
    }

    /// A non-text event (tool call, plan, usage) is about to be written: flush everything first so
    /// order is kept, and count it toward `max_turn_events`.
    pub fn before_other_event(&mut self, _now_ms: u64, redactor: &Redactor) -> Vec<GovernorOutput> {
        self.begin_turn();
        let mut out = Vec::new();
        self.flush_all(redactor, &mut out);
        self.current = None;
        self.message_bytes = 0;
        self.turn_events = self.turn_events.saturating_add(1);
        if self.turn_events > self.limits.max_turn_events {
            self.fire(LimitKind::MaxTurnEvents, &mut out);
        }
        out
    }

    /// Timer tick; flushes buffers older than `flush_interval_ms`.
    pub fn tick(&mut self, now_ms: u64, redactor: &Redactor) -> Vec<GovernorOutput> {
        let mut out = Vec::new();
        for channel in CHANNELS {
            if self.due(channel, now_ms) {
                self.flush_channel(channel, Mode::Partial, redactor, &mut out);
            }
        }
        out
    }

    /// End of turn: flush everything including the carried tail; resets per-turn state except
    /// `dropped_bytes`, which stays readable until the next turn starts.
    pub fn end_turn(&mut self, redactor: &Redactor) -> Vec<GovernorOutput> {
        let mut out = Vec::new();
        self.flush_all(redactor, &mut out);
        self.bufs = Default::default();
        self.current = None;
        self.turn_bytes = 0;
        self.message_bytes = 0;
        self.turn_events = 0;
        self.stopped = false;
        self.fired = [false; 3];
        self.cancel = false;
        self.ended = true;
        out
    }

    /// True once a `TurnCancelled` limit fired; the caller must send `session/cancel` exactly once.
    pub fn cancel_requested(&self) -> bool {
        self.cancel
    }

    /// Whether `channel` is in the fail-closed dropping state (see the module documentation).
    pub fn is_dropping(&self, channel: Channel) -> bool {
        self.bufs[channel.index()].dropping
    }

    /// Bytes received but not emitted in the current turn (see the module documentation); still
    /// readable after `end_turn` until the next turn receives its first chunk or event.
    pub fn dropped_bytes(&self) -> u64 {
        self.dropped_bytes
    }

    fn begin_turn(&mut self) {
        if self.ended {
            self.ended = false;
            self.dropped_bytes = 0;
        }
    }

    /// Whether a size or time flush is due. A raw carry that is much longer than usual (a match
    /// that cannot be cut yet) is only retried when as much new text arrived, which keeps the
    /// work linear.
    fn due(&self, channel: Channel, now_ms: u64) -> bool {
        let buf = &self.bufs[channel.index()];
        if buf.pending.is_empty() {
            return false;
        }
        // Characters against characters decide "unusually long carry"; the floor itself is in bytes
        // because it is compared with `pending.len()`.
        let floor = if buf.carry_chars > self.limits.carry_chars.saturating_mul(4) {
            buf.carry.len()
        } else {
            0
        };
        if buf.pending.len() < floor {
            return false;
        }
        buf.pending.len() >= self.limits.flush_bytes
            || now_ms.saturating_sub(buf.first_at_ms) >= self.limits.flush_interval_ms
    }

    fn append(&mut self, channel: Channel, text: &str, now_ms: u64) {
        let buf = &mut self.bufs[channel.index()];
        if buf.pending.is_empty() {
            buf.first_at_ms = now_ms;
        }
        buf.pending.push_str(text);
        buf.chunks = buf.chunks.saturating_add(1);
    }

    fn flush_all(&mut self, redactor: &Redactor, out: &mut Vec<GovernorOutput>) {
        for channel in CHANNELS {
            self.flush_channel(channel, Mode::Final, redactor, out);
        }
    }

    fn flush_channel(
        &mut self,
        channel: Channel,
        mode: Mode,
        redactor: &Redactor,
        out: &mut Vec<GovernorOutput>,
    ) {
        let (parts, discarded, suppressed) = flush_buf(
            &mut self.bufs[channel.index()],
            mode,
            self.limits.carry_chars,
            redactor,
        );
        self.dropped_bytes += discarded;
        for part in parts {
            if self.stopped {
                self.dropped_bytes += part.text.len() as u64;
            } else if self.turn_events >= self.limits.max_turn_events {
                self.dropped_bytes += part.text.len() as u64;
                self.fire(LimitKind::MaxTurnEvents, out);
            } else {
                self.turn_events += 1;
                out.push(GovernorOutput::Delta {
                    channel,
                    text: part.text,
                    coalesced_chunks: part.chunks,
                    applied: part.applied,
                });
            }
        }
        if suppressed && !self.stopped {
            out.push(GovernorOutput::Suppressed { channel });
        }
    }

    fn fire(&mut self, limit: LimitKind, out: &mut Vec<GovernorOutput>) {
        self.stopped = true;
        let slot = &mut self.fired[limit as usize];
        if *slot {
            return;
        }
        *slot = true;
        if self.on_limit == LimitAction::TurnCancelled {
            self.cancel = true;
        }
        out.push(GovernorOutput::Limited {
            limit,
            action: self.on_limit,
            dropped_bytes: self.dropped_bytes,
        });
    }
}

/// Folds the pending raw text of one channel into `Part`s (segment by segment, by offset) and
/// returns them with the number of raw bytes discarded (`Mode::Limit` only).
fn flush_buf(
    buf: &mut ChannelBuf,
    mode: Mode,
    carry_chars: usize,
    redactor: &Redactor,
) -> (Vec<Part>, u64, bool) {
    let mut parts = Vec::new();
    let mut discarded = 0u64;
    if buf.pending.is_empty() && (mode == Mode::Partial || buf.carry.is_empty()) {
        if mode == Mode::Final {
            buf.dropping = false;
        }
        return (parts, discarded, false);
    }
    let raw = std::mem::take(&mut buf.pending);
    let mut off = 0;
    loop {
        let rest = &raw[off..];
        let end = off
            + rest
                .char_indices()
                .nth(SEGMENT_CHARS)
                .map_or(rest.len(), |(i, _)| i);
        let last = end == raw.len();
        let step_mode = if last { mode } else { Mode::Partial };
        discarded += buf.step(&raw[off..end], step_mode, carry_chars, redactor, &mut parts);
        if last {
            break;
        }
        off = end;
    }
    if mode == Mode::Final {
        // Another event or channel, or the end of the turn: the interrupted line is over.
        buf.dropping = false;
    }
    (parts, discarded, std::mem::take(&mut buf.suppressed))
}

impl ChannelBuf {
    fn emit(&mut self, parts: &mut Vec<Part>, text: String, applied: BTreeSet<RedactionRule>) {
        if text.is_empty() {
            return;
        }
        parts.push(Part {
            text,
            chunks: self.chunks.max(1),
            applied,
        });
        self.chunks = 0;
    }

    /// One flush step over `carry + piece`; returns the raw bytes it discarded.
    fn step(
        &mut self,
        piece: &str,
        mode: Mode,
        carry_chars: usize,
        redactor: &Redactor,
        parts: &mut Vec<Part>,
    ) -> u64 {
        let mut input = piece.to_owned();
        let mut dropped = 0u64;
        if self.in_private_key {
            // The marker was already emitted; the key body is dropped until its END line.
            let hay = format!("{}{}", self.key_tail, piece);
            match KEY_END.find(&hay) {
                Some(m) => {
                    dropped += m.end().saturating_sub(self.key_tail.len()) as u64;
                    self.in_private_key = false;
                    self.key_tail.clear();
                    input = hay[m.end()..].to_owned();
                }
                None => {
                    self.key_tail = last_chars(&hay, KEY_TAIL_CHARS).to_owned();
                    return piece.len() as u64;
                }
            }
        }
        if self.dropping {
            // Fail closed: nothing is emitted until the next message boundary.
            return dropped + input.len() as u64;
        }
        let mut window = std::mem::take(&mut self.carry);
        self.carry_chars = 0;
        window.push_str(&input);

        if has_open_private_key(&window) {
            // Everything from the BEGIN line on is replaced by the marker, and nothing of the
            // body may come out later: emit it all and switch to dropping.
            let r = redactor.redact_text(&window);
            self.in_private_key = true;
            self.key_tail = last_chars(&window, KEY_TAIL_CHARS).to_owned();
            self.emit(parts, r.value, r.applied);
            return dropped;
        }
        if mode == Mode::Final {
            let r = redactor.redact_text(&window);
            self.emit(parts, r.value, r.applied);
            return dropped;
        }

        let (cut, prefix) = safe_cut(&window, carry_chars, redactor);
        let tail = &window[cut..];
        let mut discarded = dropped;
        if mode == Mode::Limit {
            discarded += tail.len() as u64;
        } else if cut == 0 && window.chars().count() > MAX_CARRY_CHARS {
            // No safe cut and the carry cannot grow any more: fail closed. Emit only up to a
            // provably safe cut (see the module documentation) and drop the rest of the message.
            let (c, head) = fallback_cut(&window, carry_chars, redactor);
            let mut applied = head.applied;
            applied.insert(RedactionRule::Truncated);
            self.dropping = true;
            self.suppressed = true;
            let lost = (window.len() - c) as u64;
            let mut text = head.value;
            if text.is_empty() {
                // Nothing could be kept: still send the visible truncation marker so that the
                // `Truncated` rule is carried by a `Delta`.
                text = format!("[REDACTED:{}]", RedactionRule::Truncated.as_str());
            }
            self.emit(parts, text, applied);
            return dropped + lost;
        } else {
            self.carry = tail.to_owned();
            self.carry_chars = tail.chars().count();
        }
        self.emit(parts, prefix.value, prefix.applied);
        discarded
    }
}

/// Largest safe cut of `window`: a byte index `c` at least `carry_chars` characters from the end
/// such that `redact(w[..c]) + redact(w[c..]) == redact(w)`, with the redacted prefix. `(0, ..)`
/// when there is none.
fn safe_cut(
    window: &str,
    carry_chars: usize,
    redactor: &Redactor,
) -> (usize, crate::redact::Redacted<String>) {
    let none = crate::redact::Redacted {
        value: String::new(),
        applied: BTreeSet::new(),
    };
    let n = window.chars().count();
    if n <= carry_chars {
        return (0, none);
    }
    let whole = redactor.redact_text(window);
    let clean = whole.applied.is_empty() && whole.value == window;
    let mut d = carry_chars;
    while d < n && d <= MAX_CARRY_CHARS.max(carry_chars) {
        let base = if d == 0 {
            window.len()
        } else {
            window.char_indices().nth(n - d).map_or(0, |(i, _)| i)
        };
        // The base cut usually lands inside a line or a word; also try the start of the line
        // and of the word, where matches rarely straddle.
        let head_of = &window[..base];
        let line = head_of.rfind('\n').map(|i| i + 1);
        let word = head_of.rfind([' ', '\t']).map(|i| i + 1);
        for (k, c) in [Some(base), line, word].into_iter().enumerate() {
            let Some(c) = c else { continue };
            // Same cut as an earlier candidate of this round: already tried.
            if (k == 1 && line == Some(base)) || (k == 2 && (word == Some(base) || word == line)) {
                continue;
            }
            if c == 0 || window[c..].chars().count() > MAX_CARRY_CHARS.max(carry_chars) {
                continue;
            }
            if clean {
                let prefix = crate::redact::Redacted {
                    value: window[..c].to_owned(),
                    applied: BTreeSet::new(),
                };
                return (c, prefix);
            }
            let head = redactor.redact_text(&window[..c]);
            let tail = redactor.redact_text(&window[c..]);
            if head.value.len() + tail.value.len() == whole.value.len()
                && whole.value.starts_with(&head.value)
                && whole.value.ends_with(&tail.value)
            {
                return (c, head);
            }
        }
        d = if d == 0 { 1 } else { d * 2 };
    }
    // Last resort before failing closed: right after the last newline. Like every other
    // candidate it needs at least `carry_chars` characters after it (otherwise a secret that
    // contains a newline could straddle the cut); the text after it stays raw. Not allowed when a
    // match runs to the end of the window (a structured value that is still open).
    if !ends_with_marker(&whole.value) {
        if let Some(nl) = window.rfind('\n') {
            let c = nl + 1;
            let after = window[c..].chars().count();
            if c > 0 && after >= carry_chars && after <= MAX_CARRY_CHARS.max(carry_chars) {
                let head = redactor.redact_text(&window[..c]);
                let tail = redactor.redact_text(&window[c..]);
                if head.value.len() + tail.value.len() == whole.value.len()
                    && whole.value.starts_with(&head.value)
                    && whole.value.ends_with(&tail.value)
                {
                    return (c, head);
                }
            }
        }
    }
    (0, none)
}

/// Number of candidate cuts tried by [`fallback_cut`].
const FALLBACK_CANDIDATES: usize = 32;

/// Cut for the fail-closed fallback: a byte index `c` on a char boundary with at least
/// `carry_chars` characters after it and `redact(w[..c]) + redact(w[c..]) == redact(w)`, with the
/// redacted prefix. The tail length is not limited. `(0, empty)` when no candidate qualifies.
fn fallback_cut(
    window: &str,
    carry_chars: usize,
    redactor: &Redactor,
) -> (usize, crate::redact::Redacted<String>) {
    let none = crate::redact::Redacted {
        value: String::new(),
        applied: BTreeSet::new(),
    };
    let n = window.chars().count();
    if n <= carry_chars {
        return (0, none);
    }
    let whole = redactor.redact_text(window);
    // Latest allowed cut: `carry_chars` characters before the end.
    let latest = window
        .char_indices()
        .nth(n - carry_chars)
        .map_or(window.len(), |(i, _)| i);
    let mut cands: Vec<usize> = vec![latest];
    let mut end = latest;
    while cands.len() < FALLBACK_CANDIDATES - 1 {
        match window[..end].rfind(char::is_whitespace) {
            Some(i) => {
                let ch = window[i..].chars().next().map_or(1, char::len_utf8);
                end = i;
                cands.push(i + ch);
            }
            None => break,
        }
    }
    if let Some(nl) = window[..latest].rfind('\n') {
        cands.push(nl + 1);
    }
    let mut seen = std::collections::HashSet::new();
    cands.retain(|c| seen.insert(*c));
    for c in cands {
        if c == 0 || c > latest {
            continue;
        }
        let head = redactor.redact_text(&window[..c]);
        let tail = redactor.redact_text(&window[c..]);
        if head.value.len() + tail.value.len() == whole.value.len()
            && whole.value.starts_with(&head.value)
            && whole.value.ends_with(&tail.value)
        {
            return (c, head);
        }
    }
    (0, none)
}

/// True when `redacted` ends with a complete `[REDACTED:...]` marker.
fn ends_with_marker(redacted: &str) -> bool {
    redacted.rfind(MARKER_PREFIX).is_some_and(|m| {
        redacted[m..]
            .find(']')
            .is_some_and(|e| m + e + 1 == redacted.len())
    })
}

/// True when the last `-----BEGIN ... PRIVATE KEY-----` of `text` has no END after it.
fn has_open_private_key(text: &str) -> bool {
    let mut pos = 0;
    while let Some(begin) = KEY_BEGIN.find_at(text, pos) {
        match KEY_END.find_at(text, begin.end()) {
            Some(end) => pos = end.end(),
            None => return true,
        }
    }
    false
}

fn last_chars(text: &str, n: usize) -> &str {
    let total = text.chars().count();
    if total <= n {
        return text;
    }
    text.char_indices()
        .nth(total - n)
        .map_or(text, |(i, _)| &text[i..])
}

/// Largest index `<= max` that is a character boundary of `text`.
fn floor_char_boundary(text: &str, max: usize) -> usize {
    let mut i = max.min(text.len());
    while !text.is_char_boundary(i) {
        i -= 1;
    }
    i
}
