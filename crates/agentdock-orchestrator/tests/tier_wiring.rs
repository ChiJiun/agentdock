//! P2-10b step 5 (`docs/tasks/P2-10-project-policy-tier.md` §11): every call of the policy's
//! `decide`, `decide_for_role` or `decide_reviewer` outside tests is an argument of `tighten(`,
//! so a project's tier applies to every policy decision.

use std::path::{Path, PathBuf};

/// The files that call the policy's decide functions, with their sources.
const CALL_SITES: [(&str, &str); 2] = [
    ("approvals.rs", include_str!("../src/approvals.rs")),
    ("guarded.rs", include_str!("../src/guarded.rs")),
];

const DECIDE_FNS: [&str; 3] = ["decide", "decide_for_role", "decide_reviewer"];

fn is_ident(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// The source without its unit-test module and without whole-line comments.
fn non_test_code(src: &str) -> String {
    let code = src.find("mod tests {").map_or(src, |at| &src[..at]);
    code.lines()
        .filter(|l| !l.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Byte offsets of the calls of a decide function (not a definition, not a method call).
fn decide_calls(code: &str) -> Vec<usize> {
    let mut calls = Vec::new();
    for name in DECIDE_FNS {
        let call = format!("{name}(");
        for (at, _) in code.match_indices(&call) {
            let before = &code[..at];
            let prev = before.chars().next_back();
            if prev.is_some_and(|c| is_ident(c) || c == '.') || before.ends_with("fn ") {
                continue;
            }
            calls.push(at);
        }
    }
    calls.sort_unstable();
    calls
}

/// The call at `at` is inside the parentheses of a `tighten(` that opens before it.
fn inside_tighten(code: &str, at: usize) -> bool {
    code[..at].match_indices("tighten(").any(|(start, m)| {
        if code[..start].chars().next_back().is_some_and(is_ident) {
            return false;
        }
        let mut depth = 1usize;
        for c in code[start + m.len()..at].chars() {
            match c {
                '(' => depth += 1,
                ')' => {
                    depth -= 1;
                    if depth == 0 {
                        return false;
                    }
                }
                _ => {}
            }
        }
        true
    })
}

fn unwrapped_calls(src: &str) -> Vec<usize> {
    let code = non_test_code(src);
    decide_calls(&code)
        .into_iter()
        .filter(|&at| !inside_tighten(&code, at))
        .collect()
}

#[test]
fn every_decide_call_site_is_tightened() {
    for (name, src) in CALL_SITES {
        let code = non_test_code(src);
        // Not vacuous: each listed file still calls a decide function.
        assert!(
            !decide_calls(&code).is_empty(),
            "{name}: no decide call found; update CALL_SITES"
        );
        assert_eq!(
            unwrapped_calls(src),
            Vec::<usize>::new(),
            "{name}: a decide call is not wrapped in tighten("
        );
    }
}

/// Negative fixtures: the scan finds an unwrapped call, and a wrapped one passes.
#[test]
fn scan_finds_unwrapped_decide_calls() {
    let unwrapped = "fn f() { let d = decide(class, paths, &file); }";
    assert_eq!(unwrapped_calls(unwrapped).len(), 1);
    let role = "let d = decide_for_role(role, class, paths, &file).map_err(|_| x)?;";
    assert_eq!(unwrapped_calls(role).len(), 1);
    let reviewer = "let d = agentdock_policy::decide_reviewer(class, paths, &file);";
    assert_eq!(unwrapped_calls(reviewer).len(), 1);
    let closed_before = "let t = tighten(a, b, c);\nlet d = decide(class, paths, &file);";
    assert_eq!(unwrapped_calls(closed_before).len(), 1);
    let other_fn = "let d = untighten(decide(class, paths, &file), class, tier);";
    assert_eq!(unwrapped_calls(other_fn).len(), 1);
    let one_of_two = "let a = tighten(decide(c, p, &f), c, t);\nlet b = decide(c, p, &f);";
    assert_eq!(unwrapped_calls(one_of_two).len(), 1);

    let wrapped = "let d = tighten(\n    decide_for_role(r, c, p, &f(x)).map_err(|e| e)?,\n    c,\n    tier,\n);";
    assert_eq!(unwrapped_calls(wrapped), Vec::<usize>::new());
    assert_eq!(decide_calls(&non_test_code(wrapped)).len(), 1);
    let ignored =
        "fn decide(c: C) {}\nself.decide(input)\n// decide(x)\nmod tests {\n decide(x);\n}";
    assert_eq!(decide_calls(&non_test_code(ignored)), Vec::<usize>::new());
}

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            rust_files(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

/// A file that imports a decide function from `agentdock_policy`.
fn imports_decide(src: &str) -> bool {
    let code = non_test_code(src);
    code.match_indices("agentdock_policy").any(|(at, _)| {
        let rest = &code[at..];
        let stmt = &rest[..rest.find(';').unwrap_or(rest.len())];
        stmt.split(|c: char| !is_ident(c))
            .any(|word| DECIDE_FNS.contains(&word))
    })
}

/// Every other workspace source that imports a decide function is listed in `CALL_SITES`, so
/// a new call site cannot escape the scan above.
#[test]
fn call_site_list_is_complete() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..");
    let mut files = Vec::new();
    rust_files(&root.join("src-tauri").join("src"), &mut files);
    for entry in std::fs::read_dir(root.join("crates")).unwrap().flatten() {
        if entry.file_name() == "agentdock-policy" {
            continue;
        }
        rust_files(&entry.path().join("src"), &mut files);
    }
    assert!(files.len() > 20, "the workspace walk found too few files");
    let mut importing: Vec<String> = files
        .iter()
        .filter(|f| imports_decide(&std::fs::read_to_string(f).unwrap()))
        .map(|f| f.file_name().unwrap().to_string_lossy().into_owned())
        .collect();
    importing.sort();
    let mut listed: Vec<String> = CALL_SITES.iter().map(|(n, _)| (*n).to_owned()).collect();
    listed.sort();
    assert_eq!(importing, listed);
    assert!(!imports_decide(
        "use agentdock_policy::{tighten, PolicyTier};"
    ));
    assert!(imports_decide(
        "use agentdock_policy::{\n    classify, decide_for_role, PathVerdict,\n};"
    ));
}
