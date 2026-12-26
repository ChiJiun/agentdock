//! What the agent reported about a tool call **before** it asked for permission (#253).
//!
//! codex-acp sends the diff of a file change in the `tool_call` update and then asks for
//! permission with nothing but a kind, a title and `locations`: the request alone does not tell an
//! edit from a delete or a move. `ReportedCalls` keeps the paths and the shape of those diffs so
//! the approval card can show them.
//!
//! **Untrusted and for display only.** The agent wrote the report and may do something else, so it
//! never reaches the classifier or a policy rule: a report that looks like an ordinary edit would
//! otherwise let an Allow rule approve a delete (#252).

use serde::Serialize;
use serde_json::Value;

use crate::bound::{LOCATION, TOOL_CALL_ID};

/// What the structure of one reported diff says. `_meta` is never read: its values are the
/// adapter's own and codex-acp marks a move as an update.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ReportedEffect {
    /// No `oldText`.
    NewFile,
    /// All of the old text is gone: a delete, or a file that was emptied.
    Emptied,
    Edited,
    /// Neither text: a rename without an edit, or an empty file.
    NoText,
    /// Not a diff: a path of the request that no kept change names. Only the card sets it. With
    /// [`ReportedCall::more`] the agent may have reported it.
    NotReported,
}

/// The changes one tool call reported. `Debug` prints sizes only: a path may hold a secret.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct ReportedCall {
    /// Raw path and effect, in the order of the report, without repeats.
    pub changes: Vec<(String, ReportedEffect)>,
    /// The report holds a change that `changes` does not (over a bound, or unreadable).
    pub more: bool,
}

impl std::fmt::Debug for ReportedCall {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ReportedCall")
            .field("changes", &self.changes.len())
            .field("more", &self.more)
            .finish()
    }
}

/// Tool calls kept at once; the oldest one is forgotten.
const MAX_CALLS: usize = 64;
/// Changes kept of one tool call.
const MAX_CHANGES: usize = 200;
/// Bytes of the paths kept of one tool call.
const MAX_PATH_BYTES: usize = 64 * 1024;

impl ReportedCall {
    fn of(content: &[Value]) -> Self {
        let mut out = Self::default();
        for item in content {
            if item.get("type").and_then(Value::as_str) != Some("diff") {
                continue;
            }
            match change(item) {
                Some((path, effect)) => out.push(path, effect),
                None => out.more = true,
            }
        }
        out
    }

    fn push(&mut self, path: &str, effect: ReportedEffect) {
        if self.changes.iter().any(|(p, e)| p == path && *e == effect) {
            return;
        }
        let kept: usize = self.changes.iter().map(|(p, _)| p.len()).sum();
        if self.changes.len() >= MAX_CHANGES
            || kept + path.len() > MAX_PATH_BYTES
            || path.chars().count() > LOCATION
        {
            self.more = true;
            return;
        }
        self.changes.push((path.to_owned(), effect));
    }
}

/// `None`: not a diff the card can describe.
fn change(diff: &Value) -> Option<(&str, ReportedEffect)> {
    let path = diff.get("path")?.as_str().filter(|p| !p.is_empty())?;
    let new = diff.get("newText")?.as_str()?;
    let effect = match diff.get("oldText") {
        None | Some(Value::Null) => ReportedEffect::NewFile,
        Some(Value::String(old)) => match (old.is_empty(), new.is_empty()) {
            (true, true) => ReportedEffect::NoText,
            (false, true) => ReportedEffect::Emptied,
            _ => ReportedEffect::Edited,
        },
        Some(_) => return None,
    };
    Some((path, effect))
}

/// The reports of the open tool calls of one turn, oldest first.
#[derive(Default)]
pub(crate) struct ReportedCalls(Vec<(String, ReportedCall)>);

impl ReportedCalls {
    /// Reads one raw `session/update`. An update without a usable tool call id is ignored.
    pub(crate) fn observe(&mut self, update: &Value) {
        let kind = update.get("sessionUpdate").and_then(Value::as_str);
        let new = match kind {
            Some("tool_call") => true,
            Some("tool_call_update") => false,
            _ => return,
        };
        let Some(id) = update
            .get("toolCallId")
            .and_then(Value::as_str)
            .filter(|id| id.chars().count() <= TOOL_CALL_ID)
        else {
            return;
        };
        let ended = matches!(
            update.get("status").and_then(Value::as_str),
            Some("completed" | "failed")
        );
        let content = update.get("content").and_then(Value::as_array);
        if new || ended || content.is_some() {
            self.0.retain(|(known, _)| known != id);
        }
        // ACP: `content` of an update replaces the whole list; without it nothing changes.
        let Some(content) = content.filter(|_| !ended) else {
            return;
        };
        let call = ReportedCall::of(content);
        if call == ReportedCall::default() {
            return;
        }
        if self.0.len() >= MAX_CALLS {
            self.0.remove(0);
        }
        self.0.push((id.to_owned(), call));
    }

    pub(crate) fn for_call(&self, tool_call_id: &str) -> Option<ReportedCall> {
        self.0
            .iter()
            .find(|(id, _)| id == tool_call_id)
            .map(|(_, call)| call.clone())
    }

    pub(crate) fn clear(&mut self) {
        self.0.clear();
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use serde_json::json;

    fn diff(path: &str, old: Value, new: &str) -> Value {
        json!({"type": "diff", "path": path, "oldText": old, "newText": new})
    }

    fn tool_call(id: &str, content: Value) -> Value {
        json!({"sessionUpdate": "tool_call", "toolCallId": id, "kind": "edit",
               "status": "in_progress", "content": content})
    }

    fn changes(content: Value) -> Vec<(String, ReportedEffect)> {
        let mut calls = ReportedCalls::default();
        calls.observe(&tool_call("c", content));
        calls.for_call("c").unwrap_or_default().changes
    }

    #[test]
    fn effects_come_from_the_diff_structure() {
        let got = changes(json!([
            diff("null.txt", Value::Null, "new"),
            {"type": "diff", "path": "absent.txt", "newText": "new"},
            diff("gone.txt", json!("old"), ""),
            diff("edited.txt", json!("old"), "new"),
            diff("filled.txt", json!(""), "new"),
            diff("renamed.txt", json!(""), ""),
        ]));
        let want = [
            ("null.txt", ReportedEffect::NewFile),
            ("absent.txt", ReportedEffect::NewFile),
            ("gone.txt", ReportedEffect::Emptied),
            ("edited.txt", ReportedEffect::Edited),
            ("filled.txt", ReportedEffect::Edited),
            ("renamed.txt", ReportedEffect::NoText),
        ];
        assert_eq!(got, want.map(|(p, e)| (p.to_owned(), e)));
    }

    #[test]
    fn meta_kind_is_ignored() {
        let mut edit = diff("a.txt", json!("old"), "new");
        edit["_meta"] = json!({"kind": "delete"});
        assert_eq!(
            changes(json!([edit])),
            [("a.txt".to_owned(), ReportedEffect::Edited)]
        );
    }

    #[test]
    fn hunks_of_one_file_are_one_change() {
        let got = changes(json!([
            diff("a.txt", json!("one"), "1"),
            diff("a.txt", json!("two"), "2"),
            diff("a.txt", json!("three"), ""),
        ]));
        assert_eq!(
            got,
            [
                ("a.txt".to_owned(), ReportedEffect::Edited),
                ("a.txt".to_owned(), ReportedEffect::Emptied)
            ]
        );
    }

    #[test]
    fn a_diff_that_cannot_be_read_is_counted_and_other_content_is_not() {
        let mut calls = ReportedCalls::default();
        let other = json!({"type": "content", "content": {"type": "text", "text": "hi"}});
        calls.observe(&tool_call("c", json!([other])));
        assert_eq!(calls.for_call("c"), None);
        for bad in [
            json!({"type": "diff", "oldText": "a", "newText": "b"}),
            json!({"type": "diff", "path": "", "oldText": "a", "newText": "b"}),
            json!({"type": "diff", "path": "a.txt", "oldText": "a"}),
            json!({"type": "diff", "path": "a.txt", "oldText": 1, "newText": "b"}),
        ] {
            calls.observe(&tool_call("c", json!([bad])));
            let call = calls.for_call("c").unwrap();
            assert!(call.more && call.changes.is_empty(), "{bad}");
        }
    }

    #[test]
    fn content_replaces_and_absent_content_keeps() {
        let mut calls = ReportedCalls::default();
        calls.observe(&tool_call("c", json!([diff("a.txt", json!("o"), "n")])));
        let first = calls.for_call("c").unwrap();
        for keeps in [
            json!({"sessionUpdate": "tool_call_update", "toolCallId": "c", "title": "x"}),
            json!({"sessionUpdate": "tool_call_update", "toolCallId": "c", "content": null}),
            json!({"sessionUpdate": "agent_message_chunk", "toolCallId": "c", "content": []}),
            json!({"sessionUpdate": "tool_call_update", "content": []}),
        ] {
            calls.observe(&keeps);
            assert_eq!(calls.for_call("c").as_ref(), Some(&first), "{keeps}");
        }
        calls.observe(
            &json!({"sessionUpdate": "tool_call_update", "toolCallId": "c",
                              "content": [diff("b.txt", Value::Null, "n")]}),
        );
        assert_eq!(
            calls.for_call("c").unwrap().changes,
            [("b.txt".to_owned(), ReportedEffect::NewFile)]
        );
    }

    #[test]
    fn an_empty_content_array_clears_the_changes() {
        let mut calls = ReportedCalls::default();
        calls.observe(&tool_call("c", json!([diff("a.txt", json!("o"), "n")])));
        assert!(calls.for_call("c").is_some());
        calls.observe(
            &json!({"sessionUpdate": "tool_call_update", "toolCallId": "c", "content": []}),
        );
        assert_eq!(calls.for_call("c"), None);
    }

    #[test]
    fn a_new_tool_call_with_the_same_id_starts_over() {
        let mut calls = ReportedCalls::default();
        calls.observe(&tool_call("c", json!([diff("a.txt", json!("o"), "n")])));
        assert!(calls.for_call("c").is_some());
        calls.observe(&json!({"sessionUpdate": "tool_call", "toolCallId": "c", "kind": "edit"}));
        assert_eq!(calls.for_call("c"), None);
    }

    #[test]
    fn completed_and_failed_forget_the_call() {
        for status in ["completed", "failed"] {
            let mut calls = ReportedCalls::default();
            let content = json!([diff("a.txt", json!("o"), "n")]);
            calls.observe(&tool_call("c", content.clone()));
            calls.observe(&tool_call("other", content.clone()));
            let update = |status: &str| {
                json!({"sessionUpdate": "tool_call_update", "toolCallId": "c", "status": status,
                       "content": content})
            };
            calls.observe(&update("in_progress"));
            assert!(calls.for_call("c").is_some());
            calls.observe(&update(status));
            assert_eq!(calls.for_call("c"), None, "{status}");
            assert!(calls.for_call("other").is_some());
        }
    }

    #[test]
    fn calls_and_changes_are_bounded() {
        let one = || json!([diff("a.txt", json!("o"), "n")]);
        let mut calls = ReportedCalls::default();
        for i in 0..MAX_CALLS {
            calls.observe(&tool_call(&format!("c{i}"), one()));
        }
        assert!(calls.for_call("c0").is_some());
        calls.observe(&tool_call("last", one()));
        assert_eq!(calls.for_call("c0"), None);
        assert!(calls.for_call("c1").is_some() && calls.for_call("last").is_some());

        let report = |paths: Vec<String>| {
            let items: Vec<Value> = paths.iter().map(|p| diff(p, json!("o"), "n")).collect();
            let mut calls = ReportedCalls::default();
            calls.observe(&tool_call("c", json!(items)));
            let call = calls.for_call("c").unwrap();
            (call.changes.len(), call.more)
        };
        let named = |n: usize| (0..n).map(|i| format!("f{i}")).collect::<Vec<_>>();
        assert_eq!(report(named(MAX_CHANGES)), (MAX_CHANGES, false));
        assert_eq!(report(named(MAX_CHANGES + 1)), (MAX_CHANGES, true));

        assert_eq!(report(vec!["p".repeat(LOCATION)]), (1, false));
        assert_eq!(report(vec!["p".repeat(LOCATION + 1)]), (0, true));

        // Paths of the longest allowed length: exactly the byte bound, then one more byte.
        let long = |i: usize| format!("{i:0>width$}", width = LOCATION);
        let full: Vec<String> = (0..MAX_PATH_BYTES / LOCATION).map(long).collect();
        assert_eq!(report(full.clone()), (full.len(), false));
        let over: Vec<String> = full.iter().cloned().chain(["x".to_owned()]).collect();
        assert_eq!(report(over), (full.len(), true));
    }

    #[test]
    fn a_tool_call_id_over_the_bound_is_not_kept() {
        let mut calls = ReportedCalls::default();
        for (len, kept) in [(TOOL_CALL_ID, true), (TOOL_CALL_ID + 1, false)] {
            let id = "i".repeat(len);
            calls.observe(&tool_call(&id, json!([diff("a.txt", json!("o"), "n")])));
            assert_eq!(calls.for_call(&id).is_some(), kept);
        }
    }

    #[test]
    fn debug_prints_no_path() {
        let mut calls = ReportedCalls::default();
        calls.observe(&tool_call(
            "c",
            json!([diff("hidden-name.txt", Value::Null, "n")]),
        ));
        let text = format!("{:?}", calls.for_call("c").unwrap());
        assert!(text.contains("changes: 1"), "{text}");
        assert!(!text.contains("hidden-name"), "{text}");
    }
}
