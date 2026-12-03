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
//! structured array) **fails closed**: the window is emitted redacted (its `applied` set gains
//! `Truncated`) and the channel enters a dropping state. The rest of the interrupted match is
//! dropped, counted in `dropped_bytes`, up to the next newline outside any open `[`/`{` (the
//! structure depth is tracked conservatively: the larger of a quote-aware and a quote-blind
//! count). The dropping state ends there (the newline itself is kept), or at `end_turn`, a
//! channel change or `before_other_event`; it never lasts longer than the per-message and
//! per-turn byte limits, which already bound every byte that can reach it. Better to drop too
//! much than to leak.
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
//!   flush is not detected (the halves belong to different events).
//! - When a limit fires, the text before the cut is redacted first and the last `carry_chars`
//!   characters (which could be the start of a secret) are discarded and counted as dropped.
//! - `carry_chars` larger than 4096 is clamped to 4096 by [`OutputGovernor::new`].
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
    /// Written once per turn, when the first limit fires. `dropped_bytes` is a snapshot; see the
    /// module documentation.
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
    /// Fail-closed state after a fallback: the rest of the interrupted match is dropped.
    dropping: Option<DropState>,
}

/// Bracket depth of the match that a fallback interrupted, tracked in two ways (honoring quotes
/// and blind to them); the larger depth decides, so the state never ends early.
#[derive(Default)]
struct DropState {
    depth_quoted: u32,
    depth_blind: u32,
    quote: Option<char>,
    escaped: bool,
}

impl DropState {
    /// Depth after the text of the interrupted match: from the header name (found through the
    /// marker the redactor left at the end of the window) or, when that is not possible, from the
    /// start of the last line.
    fn seed(window: &str, redacted: &str) -> Self {
        let mut state = Self::default();
        state.feed(seed_text(window, redacted), false);
        state
    }

    /// Scans `text`; with `stop_at_newline`, returns the index of the first newline that is
    /// outside every structure.
    fn feed(&mut self, text: &str, stop_at_newline: bool) -> Option<usize> {
        for (i, c) in text.char_indices() {
            if c == '\n' && stop_at_newline && self.depth_quoted.max(self.depth_blind) == 0 {
                return Some(i);
            }
            match c {
                '[' | '{' => self.depth_blind = self.depth_blind.saturating_add(1),
                ']' | '}' => self.depth_blind = self.depth_blind.saturating_sub(1),
                _ => {}
            }
            if self.escaped {
                self.escaped = false;
            } else if c == '\\' {
                self.escaped = true;
            } else if let Some(q) = self.quote {
                if c == q {
                    self.quote = None;
                }
            } else if c == '"' || c == '\'' {
                self.quote = Some(c);
            } else if c == '[' || c == '{' {
                self.depth_quoted = self.depth_quoted.saturating_add(1);
            } else if c == ']' || c == '}' {
                self.depth_quoted = self.depth_quoted.saturating_sub(1);
            }
        }
        None
    }
}

/// The part of `window` that belongs to the match that runs to the end of the window.
fn seed_text<'a>(window: &'a str, redacted: &str) -> &'a str {
    let last_line = window.rfind('\n').map_or(window, |i| &window[i + 1..]);
    let Some(marker) = redacted
        .rfind(MARKER_PREFIX)
        .filter(|_| ends_with_marker(redacted))
    else {
        return last_line;
    };
    let line_start = redacted[..marker].rfind('\n').map_or(0, |i| i + 1);
    let header = redacted[line_start..marker].trim();
    if header.is_empty() {
        return last_line;
    }
    window.rfind(header).map_or(last_line, |p| &window[p..])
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
        if !self.stopped {
            self.turn_events = self.turn_events.saturating_add(1);
            if self.turn_events > self.limits.max_turn_events {
                self.fire(LimitKind::MaxTurnEvents, &mut out);
            }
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
        self.cancel = false;
        self.ended = true;
        out
    }

    /// True once a `TurnCancelled` limit fired; the caller must send `session/cancel` exactly once.
    pub fn cancel_requested(&self) -> bool {
        self.cancel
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
        let floor = if buf.carry.chars().count() > self.limits.carry_chars.saturating_mul(4) {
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
        let (parts, discarded) = flush_buf(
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
    }

    fn fire(&mut self, limit: LimitKind, out: &mut Vec<GovernorOutput>) {
        self.stopped = true;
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
) -> (Vec<Part>, u64) {
    let mut parts = Vec::new();
    let mut discarded = 0u64;
    if buf.pending.is_empty() && (mode == Mode::Partial || buf.carry.is_empty()) {
        if mode == Mode::Final {
            buf.dropping = None;
        }
        return (parts, discarded);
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
        buf.dropping = None;
    }
    (parts, discarded)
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
        if let Some(state) = self.dropping.as_mut() {
            // Fail closed: the rest of the interrupted match is not emitted. The newline that
            // ends it is kept.
            match state.feed(&input, true) {
                Some(i) => {
                    dropped += i as u64;
                    input = input[i..].to_owned();
                    self.dropping = None;
                }
                None => return dropped + input.len() as u64,
            }
        }
        let mut window = std::mem::take(&mut self.carry);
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
            // No safe cut and the carry cannot grow any more: emit the redacted window and fail
            // closed, dropping the rest of the interrupted match.
            let r = redactor.redact_text(&window);
            let mut applied = r.applied;
            applied.insert(RedactionRule::Truncated);
            self.dropping = Some(DropState::seed(&window, &r.value));
            self.emit(parts, r.value, applied);
            return dropped;
        } else {
            self.carry = tail.to_owned();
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
    // Last resort before failing closed: right after the last newline. No plain match and no
    // token spans a newline, and the text after it (shorter than the usual carry) stays raw. Not
    // allowed when a match runs to the end of the window (a structured value that is still
    // open).
    if !ends_with_marker(&whole.value) {
        if let Some(nl) = window.rfind('\n') {
            let c = nl + 1;
            if window[c..].chars().count() <= MAX_CARRY_CHARS.max(carry_chars) {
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
