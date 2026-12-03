//! A Tauri command is registered in three places (CONVENTIONS §0 rule 8): the `AppManifest`
//! command list in `build.rs`, an `allow-*` permission in the capability, and
//! `generate_handler!` in `lib.rs`. A missing one makes Tauri refuse the call at run time, which
//! no other test notices. Every packet that adds a command adds its name to `COMMANDS`.

use std::collections::BTreeSet;

const COMMANDS: &[&str] = &[
    "app_info",
    "adapters_list",
    "adapters_discover",
    "adapters_save",
    "startup_status",
    "workspace_trust_status",
    "workspace_trust_confirm",
    "workspace_trust_revoke",
];

fn expected() -> BTreeSet<String> {
    let set: BTreeSet<String> = COMMANDS.iter().map(|c| c.to_string()).collect();
    assert_eq!(set.len(), COMMANDS.len(), "duplicate in COMMANDS");
    set
}

/// The text between `open` (first occurrence after `start`) and the next `close`.
fn between<'a>(text: &'a str, start: &str, open: &str, close: &str) -> &'a str {
    let from = text
        .find(start)
        .unwrap_or_else(|| panic!("{start} not found"));
    let rest = &text[from..];
    let body = &rest[rest.find(open).unwrap() + open.len()..];
    &body[..body.find(close).unwrap()]
}

/// The quoted names inside `build.rs`'s `.commands(&[..])`.
fn build_rs_commands() -> BTreeSet<String> {
    let list = between(include_str!("../build.rs"), ".commands(", "&[", "]");
    list.split('"')
        .skip(1)
        .step_by(2)
        .map(str::to_string)
        .collect()
}

/// The `allow-*` entries of the capability's `permissions`, as command names.
fn capability_commands() -> BTreeSet<String> {
    let cap: serde_json::Value =
        serde_json::from_str(include_str!("../capabilities/default.json")).unwrap();
    cap["permissions"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|p| p.as_str())
        .filter_map(|p| p.strip_prefix("allow-"))
        .map(|p| p.replace('-', "_"))
        .collect()
}

/// The items of `generate_handler![..]`, each reduced to its last `::` segment.
fn handler_commands() -> BTreeSet<String> {
    let list = between(include_str!("../src/lib.rs"), "generate_handler!", "[", "]");
    list.split(',')
        .map(str::trim)
        .filter(|item| !item.is_empty())
        .map(|item| item.rsplit("::").next().unwrap().to_string())
        .collect()
}

#[test]
fn every_command_is_registered() {
    let expected = expected();
    assert_eq!(
        build_rs_commands(),
        expected,
        "src-tauri/build.rs AppManifest"
    );
    assert_eq!(
        capability_commands(),
        expected,
        "src-tauri/capabilities/default.json allow-* permissions"
    );
    assert_eq!(
        handler_commands(),
        expected,
        "generate_handler! in src-tauri/src/lib.rs"
    );
}
