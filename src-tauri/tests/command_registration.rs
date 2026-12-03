//! CONVENTIONS §0 rule 8: every Tauri command is registered in the AppManifest (`build.rs`), the
//! capability (`allow-<name>`) and `generate_handler!` (`src/lib.rs`). A missing entry makes
//! Tauri refuse the call at run time, which no other test notices.

use std::collections::BTreeSet;

/// Every `#[tauri::command]` of the app. A packet that adds a command adds it here.
const COMMANDS: &[&str] = &[
    "app_info",
    "adapters_list",
    "adapters_discover",
    "adapters_save",
    "startup_status",
    "environment_report",
];

fn expected() -> BTreeSet<String> {
    COMMANDS.iter().map(|c| c.to_string()).collect()
}

/// The text between `open` (first occurrence) and the next `close`.
fn between<'a>(text: &'a str, open: &str, close: &str) -> &'a str {
    let start = text.find(open).expect("opening marker") + open.len();
    let len = text[start..].find(close).expect("closing marker");
    &text[start..start + len]
}

#[test]
fn every_command_is_registered() {
    // (1) build.rs: the quoted names inside `.commands(&[..])`.
    let build = include_str!("../build.rs");
    let list = between(build, ".commands(&[", "]");
    let manifest: BTreeSet<String> = list
        .split('"')
        .skip(1)
        .step_by(2)
        .map(str::to_string)
        .collect();
    assert_eq!(manifest, expected(), "build.rs AppManifest command list");

    // (2) capabilities/default.json: `allow-*` permissions, `allow-` removed, `-` -> `_`.
    let cap: serde_json::Value =
        serde_json::from_str(include_str!("../capabilities/default.json")).unwrap();
    let allowed: BTreeSet<String> = cap["permissions"]
        .as_array()
        .expect("permissions array")
        .iter()
        .filter_map(|p| p.as_str())
        .filter_map(|p| p.strip_prefix("allow-"))
        .map(|p| p.replace('-', "_"))
        .collect();
    assert_eq!(allowed, expected(), "capability allow-* permissions");

    // (3) lib.rs: the items of `generate_handler![..]`, last `::` segment of each.
    let lib = include_str!("../src/lib.rs");
    let handlers: BTreeSet<String> = between(lib, "generate_handler![", "]")
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.rsplit("::").next().unwrap_or(s).to_string())
        .collect();
    assert_eq!(handlers, expected(), "generate_handler! in src/lib.rs");
}
