//! Output governance for streamed agent text (P3-5a): coalescing, per-turn limits and
//! cross-chunk redaction. Pure functions of their inputs: no I/O, and time is a parameter
//! (`now_ms`, a monotonic clock supplied by the caller).
//!
//! Limits, to be repeated in any UI or doc that mentions this module:
//!
//! - Redaction stays best effort (see [`crate::redact`]). Cross-chunk detection only looks back
//!   [`OutputLimits::carry_chars`] characters (default 256): a secret, header line or key header
//!   that is longer than that and straddles a flush can still be left half visible.
//! - A turn that hits a limit stops storing text for the rest of the turn (see [`OutputGovernor`]).
//! - `now_ms` that goes backwards is treated as "no time has passed" (age saturates at 0).

use std::collections::BTreeSet;
use std::sync::LazyLock;

use regex::Regex;

use crate::redact::{RedactionRule, Redactor, MAX_TEXT_CHARS};

/// At most this many raw characters go through one redaction pass, so that the redacted window
/// (plus carry) stays far below [`MAX_TEXT_CHARS`] even when a marker is longer than its secret.
const PIECE_CHARS: usize = MAX_TEXT_CHARS / 2;
/// Raw characters kept while a private key is open, so an `-----END ...-----` line that is split
/// between two chunks is still recognized.
const KEY_TAIL_CHARS: usize = 64;
const MARKER_PREFIX: &str = "[REDACTED:";
const MARKER_RULES: [RedactionRule; 5] = [
    RedactionRule::ApiKey,
    RedactionRule::GithubToken,
    RedactionRule::AuthHeader,
    RedactionRule::PrivateKey,
    RedactionRule::KnownSecret,
];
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
    /// Characters of the redacted tail held back by every flush except the last one.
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
    Delta {
        channel: Channel,
        text: String,
        coalesced_chunks: u32,
        applied: BTreeSet<RedactionRule>,
    },
    /// Written once per turn, when the first limit fires. `dropped_bytes` is the total dropped so
    /// far; later drops are visible through [`OutputGovernor::dropped_bytes`].
    Limited {
        limit: LimitKind,
        action: LimitAction,
        dropped_bytes: u64,
    },
}

/// Per-channel buffer. `carry` is already redacted and not yet emitted; `pending` is raw text
/// that has not been through the redactor.
#[derive(Default)]
struct ChannelBuf {
    carry: String,
    pending: String,
    chunks: u32,
    first_at_ms: u64,
    applied: BTreeSet<RedactionRule>,
    in_private_key: bool,
    key_tail: String,
}

struct Part {
    text: String,
    chunks: u32,
    applied: BTreeSet<RedactionRule>,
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
}

impl OutputGovernor {
    pub fn new(limits: OutputLimits, on_limit: LimitAction) -> Self {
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
        }
    }

    /// Feed one ACP text chunk. `now_ms` is a monotonic clock from the caller.
    ///
    /// A chunk that crosses a byte limit is admitted up to the limit (cut on a character
    /// boundary), flushed, and followed by one `Limited`; the rest is dropped. A chunk that ends
    /// exactly at a limit is not over it.
    pub fn push_chunk(
        &mut self,
        channel: Channel,
        text: &str,
        now_ms: u64,
        redactor: &Redactor,
    ) -> Vec<GovernorOutput> {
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
                self.flush_channel(cur, true, redactor, &mut out);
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
            self.flush_channel(channel, true, redactor, &mut out);
            self.dropped_bytes += (text.len() - cut) as u64;
            if !self.stopped {
                self.fire(kind, &mut out);
            }
            return out;
        }

        self.turn_bytes += text.len();
        self.message_bytes += text.len();
        self.append(channel, text, now_ms);
        let buf = &self.bufs[channel.index()];
        let age = now_ms.saturating_sub(buf.first_at_ms);
        if buf.pending.len() >= self.limits.flush_bytes || age >= self.limits.flush_interval_ms {
            self.flush_channel(channel, false, redactor, &mut out);
        }
        out
    }

    /// A non-text event (tool call, plan, usage) is about to be written: flush everything first so
    /// order is kept, and count it toward `max_turn_events`.
    pub fn before_other_event(&mut self, _now_ms: u64, redactor: &Redactor) -> Vec<GovernorOutput> {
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
            let buf = &self.bufs[channel.index()];
            if !buf.pending.is_empty()
                && now_ms.saturating_sub(buf.first_at_ms) >= self.limits.flush_interval_ms
            {
                self.flush_channel(channel, false, redactor, &mut out);
            }
        }
        out
    }

    /// End of turn: flush everything including the carried tail; resets per-turn state.
    pub fn end_turn(&mut self, redactor: &Redactor) -> Vec<GovernorOutput> {
        let mut out = Vec::new();
        self.flush_all(redactor, &mut out);
        self.bufs = Default::default();
        self.current = None;
        self.turn_bytes = 0;
        self.message_bytes = 0;
        self.turn_events = 0;
        self.dropped_bytes = 0;
        self.stopped = false;
        self.cancel = false;
        out
    }

    /// True once a `TurnCancelled` limit fired; the caller must send `session/cancel` exactly once.
    pub fn cancel_requested(&self) -> bool {
        self.cancel
    }

    /// Bytes dropped since the turn started (after a limit fired).
    pub fn dropped_bytes(&self) -> u64 {
        self.dropped_bytes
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
            self.flush_channel(channel, true, redactor, out);
        }
    }

    fn flush_channel(
        &mut self,
        channel: Channel,
        final_flush: bool,
        redactor: &Redactor,
        out: &mut Vec<GovernorOutput>,
    ) {
        let parts = flush_buf(
            &mut self.bufs[channel.index()],
            final_flush,
            self.limits.carry_chars,
            redactor,
        );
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

/// Runs the pending raw text of one channel through the redactor. Non-final flushes hold back the
/// last `carry_chars` characters of the *redacted* window; the next flush scans them together with
/// the new text, so a secret that completes later is still seen whole.
fn flush_buf(
    buf: &mut ChannelBuf,
    final_flush: bool,
    carry_chars: usize,
    redactor: &Redactor,
) -> Vec<Part> {
    let mut parts = Vec::new();
    if buf.pending.is_empty() && (!final_flush || buf.carry.is_empty()) {
        return parts;
    }
    let mut raw = std::mem::take(&mut buf.pending);
    loop {
        let end = raw
            .char_indices()
            .nth(PIECE_CHARS)
            .map_or(raw.len(), |(i, _)| i);
        let rest = raw.split_off(end);
        let last = rest.is_empty();
        buf.step(&raw, redactor);

        let keep_chars = if final_flush && last { 0 } else { carry_chars };
        let mut window = std::mem::take(&mut buf.carry);
        let cut = carry_cut(&window, keep_chars);
        let keep = window.split_off(cut);
        if !window.is_empty() {
            let mut applied = std::mem::take(&mut buf.applied);
            applied.extend(marker_rules(&window));
            parts.push(Part {
                text: window,
                chunks: buf.chunks.max(1),
                applied,
            });
            buf.chunks = 0;
            buf.applied = marker_rules(&keep);
        }
        buf.carry = keep;
        if last {
            break;
        }
        raw = rest;
    }
    parts
}

impl ChannelBuf {
    /// Folds one raw piece into `carry` (redacted), tracking an open private key.
    fn step(&mut self, piece: &str, redactor: &Redactor) {
        let mut input = piece.to_owned();
        if self.in_private_key {
            self.applied.insert(RedactionRule::PrivateKey);
            let hay = format!("{}{}", self.key_tail, piece);
            match KEY_END.find(&hay) {
                Some(m) => {
                    self.in_private_key = false;
                    self.key_tail.clear();
                    input = hay[m.end()..].to_owned();
                }
                None => {
                    self.key_tail = last_chars(&hay, KEY_TAIL_CHARS).to_owned();
                    return;
                }
            }
        }
        let window = format!("{}{}", self.carry, input);
        if has_open_private_key(&window) {
            self.in_private_key = true;
            self.key_tail = last_chars(&window, KEY_TAIL_CHARS).to_owned();
        }
        let redacted = redactor.redact_text(&window);
        self.applied.extend(redacted.applied);
        self.carry = redacted.value;
    }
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

/// Byte index at which `redacted` is split: the tail kept back holds at least `keep_chars`
/// characters and never starts inside a `[REDACTED:...]` marker (so a marker is never split and
/// the rules of an emitted text can be read from it).
fn carry_cut(redacted: &str, keep_chars: usize) -> usize {
    let total = redacted.chars().count();
    if keep_chars == 0 {
        return redacted.len();
    }
    if total <= keep_chars {
        return 0;
    }
    let mut cut = redacted
        .char_indices()
        .nth(total - keep_chars)
        .map_or(0, |(i, _)| i);
    if let Some(start) = redacted[..cut].rfind('[') {
        let seg = &redacted[start..cut];
        if !seg.contains(']') && (seg.starts_with(MARKER_PREFIX) || MARKER_PREFIX.starts_with(seg))
        {
            cut = start;
        }
    }
    cut
}

fn marker_rules(text: &str) -> BTreeSet<RedactionRule> {
    if !text.contains(MARKER_PREFIX) {
        return BTreeSet::new();
    }
    MARKER_RULES
        .into_iter()
        .filter(|r| text.contains(&format!("{MARKER_PREFIX}{}]", r.as_str())))
        .collect()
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
