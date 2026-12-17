//! P4-7 §6 PR 1 (P2-10b step 5): every call of the policy's `decide`, `decide_for_role` or
//! `decide_reviewer` in the orchestrator's sources sits directly inside `tighten(`. A text scan,
//! not a parser; the behaviour tests (`tier4_command_allow_rule_asks_user`,
//! `tier_read_error_is_tier4`, `tier3_push_allow_rule_asks_user_guarded`) are the main protection.

use std::path::{Path, PathBuf};

const DECIDE_FNS: [&str; 3] = ["decide", "decide_for_role", "decide_reviewer"];

/// Workspace files that may import a decide function, or alias or glob-import
/// `agentdock_policy`. Both are under the orchestrator's `src`, so the call scan covers them.
const CALL_SITES: [&str; 2] = [
    "crates/agentdock-orchestrator/src/approvals.rs",
    "crates/agentdock-orchestrator/src/guarded.rs",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Finding {
    /// A decide call not directly inside `tighten(`.
    Unwrapped,
    /// `decide as x`.
    Renamed,
    /// A decide name that is not a call, a `fn` definition or a plain `use` import.
    BareUse,
    /// A `tighten` that is not `agentdock_policy`'s (a local definition, binding or import).
    ForeignTighten,
}

#[derive(Debug, Default)]
struct Scan {
    calls: usize,
    findings: Vec<Finding>,
}

fn is_ident(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

fn raw_string_start(b: &[char], i: usize) -> Option<(usize, usize)> {
    let mut j = i;
    if b.get(j) == Some(&'b') {
        j += 1;
    }
    if b.get(j) != Some(&'r') {
        return None;
    }
    j += 1;
    let mut hashes = 0;
    while b.get(j) == Some(&'#') {
        hashes += 1;
        j += 1;
    }
    (b.get(j) == Some(&'"')).then_some((hashes, j))
}

/// Comments, string and char literals removed (a literal becomes `""` or `' '`); newlines kept.
fn strip(src: &str) -> String {
    let b: Vec<char> = src.chars().collect();
    let n = b.len();
    let mut out = String::with_capacity(src.len());
    let mut i = 0;
    while i < n {
        let c = b[i];
        let next = b.get(i + 1).copied();
        let prev_ident = i > 0 && is_ident(b[i - 1]);
        if c == '/' && next == Some('/') {
            while i < n && b[i] != '\n' {
                i += 1;
            }
        } else if c == '/' && next == Some('*') {
            let mut depth = 0usize;
            while i < n {
                if b[i] == '/' && b.get(i + 1) == Some(&'*') {
                    depth += 1;
                    i += 2;
                } else if b[i] == '*' && b.get(i + 1) == Some(&'/') {
                    depth -= 1;
                    i += 2;
                    if depth == 0 {
                        break;
                    }
                } else {
                    if b[i] == '\n' {
                        out.push('\n');
                    }
                    i += 1;
                }
            }
            out.push(' ');
        } else if let Some((hashes, quote)) =
            (!prev_ident).then(|| raw_string_start(&b, i)).flatten()
        {
            i = quote + 1;
            while i < n && !(b[i] == '"' && (1..=hashes).all(|k| b.get(i + k) == Some(&'#'))) {
                if b[i] == '\n' {
                    out.push('\n');
                }
                i += 1;
            }
            i += 1 + hashes;
            out.push_str("\"\"");
        } else if c == '"' {
            i += 1;
            while i < n && b[i] != '"' {
                if b[i] == '\\' {
                    i += 1;
                }
                if b.get(i) == Some(&'\n') {
                    out.push('\n');
                }
                i += 1;
            }
            i += 1;
            out.push_str("\"\"");
        } else if c == '\'' && next == Some('\\') {
            i += 3;
            while i < n && b[i] != '\'' {
                i += 1;
            }
            i += 1;
            out.push_str("' '");
        } else if c == '\'' && b.get(i + 2) == Some(&'\'') {
            i += 3;
            out.push_str("' '");
        } else {
            out.push(c);
            i += 1;
        }
    }
    out
}

fn skip_ws(b: &[char], mut i: usize) -> usize {
    while i < b.len() && b[i].is_whitespace() {
        i += 1;
    }
    i
}

fn skip_ws_back(b: &[char], mut i: usize) -> usize {
    while i > 0 && b[i - 1].is_whitespace() {
        i -= 1;
    }
    i
}

/// The identifier starting at `i` and the index after it.
fn ident_at(b: &[char], i: usize) -> Option<(String, usize)> {
    let mut j = i;
    while j < b.len() && is_ident(b[j]) {
        j += 1;
    }
    (j > i).then(|| (b[i..j].iter().collect(), j))
}

/// The identifier ending at `end` and its start.
fn ident_back(b: &[char], end: usize) -> Option<(String, usize)> {
    let mut j = end;
    while j > 0 && is_ident(b[j - 1]) {
        j -= 1;
    }
    (j < end).then(|| (b[j..end].iter().collect(), j))
}

/// The index after the bracket that closes the one at `open`.
fn closing(b: &[char], open: usize, (o, c): (char, char)) -> Option<usize> {
    let mut depth = 0usize;
    for (k, &ch) in b.iter().enumerate().skip(open) {
        if ch == o {
            depth += 1;
        } else if ch == c {
            depth -= 1;
            if depth == 0 {
                return Some(k + 1);
            }
        }
    }
    None
}

/// `#[cfg(test)]`, any further attributes, then `mod <name> { .. }`: the index after its `}`.
fn test_module_end(b: &[char], i: usize) -> Option<usize> {
    if b[i] != '#' || b.get(skip_ws(b, i + 1)) != Some(&'[') {
        return None;
    }
    let end = closing(b, skip_ws(b, i + 1), ('[', ']'))?;
    let attr: String = b[i..end].iter().filter(|c| !c.is_whitespace()).collect();
    if attr != "#[cfg(test)]" {
        return None;
    }
    let mut j = skip_ws(b, end);
    while b.get(j) == Some(&'#') {
        j = skip_ws(b, closing(b, skip_ws(b, j + 1), ('[', ']'))?);
    }
    let (mut word, mut k) = ident_at(b, j)?;
    if word == "pub" {
        k = skip_ws(b, k);
        if b.get(k) == Some(&'(') {
            k = closing(b, k, ('(', ')'))?;
        }
        (word, k) = ident_at(b, skip_ws(b, k))?;
    }
    if word != "mod" {
        return None;
    }
    let (_, k) = ident_at(b, skip_ws(b, k))?;
    let k = skip_ws(b, k);
    if b.get(k) != Some(&'{') {
        return None;
    }
    closing(b, k, ('{', '}'))
}

/// The source as the scan sees it: no comments or literals, no `#[cfg(test)]` modules.
fn scanned_code(src: &str) -> Vec<char> {
    let b: Vec<char> = strip(src).chars().collect();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match test_module_end(&b, i) {
            Some(end) => i = end,
            None => {
                out.push(b[i]);
                i += 1;
            }
        }
    }
    out
}

/// Identifier tokens: `(name, start, end)`.
fn tokens(b: &[char]) -> Vec<(String, usize, usize)> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        if is_ident(b[i]) && (i == 0 || !is_ident(b[i - 1])) {
            let (name, end) = ident_at(b, i).unwrap_or_default();
            out.push((name, i, end));
            i = end;
        } else {
            i += 1;
        }
    }
    out
}

/// `use` statements: `(start, end)` from the `use` keyword to the `;`.
fn use_ranges(b: &[char], toks: &[(String, usize, usize)]) -> Vec<(usize, usize)> {
    toks.iter()
        .filter(|(name, _, _)| name == "use")
        .map(|&(_, start, end)| {
            let semi = b[end..].iter().position(|&c| c == ';');
            (start, semi.map_or(b.len(), |p| end + p))
        })
        .collect()
}

/// `a::b::` path segments that end right before `at`, and where the path starts.
fn path_back(b: &[char], mut at: usize) -> (Vec<String>, usize) {
    let mut segments = Vec::new();
    loop {
        let t = skip_ws_back(b, at);
        if t < 2 || b[t - 2..t] != [':', ':'] {
            return (segments, at);
        }
        match ident_back(b, skip_ws_back(b, t - 2)) {
            Some((seg, start)) => {
                segments.insert(0, seg);
                at = start;
            }
            None => return (segments, at),
        }
    }
}

/// The decide name at `start` is the first argument of `agentdock_policy`'s `tighten(`.
fn directly_inside_tighten(b: &[char], start: usize) -> bool {
    let (_, path_start) = path_back(b, start);
    let p = skip_ws_back(b, path_start);
    if p == 0 || b[p - 1] != '(' {
        return false;
    }
    let Some((name, name_start)) = ident_back(b, skip_ws_back(b, p - 1)) else {
        return false;
    };
    if name != "tighten" {
        return false;
    }
    let (segments, q) = path_back(b, name_start);
    let allowed = matches!(
        segments
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>()
            .as_slice(),
        [] | ["tier"] | ["agentdock_policy"] | ["agentdock_policy", "tier"]
    );
    let q = skip_ws_back(b, q);
    allowed && !(q > 0 && matches!(b[q - 1], '.' | ':'))
}

fn scan(src: &str) -> Scan {
    let b = scanned_code(src);
    let toks = tokens(&b);
    let uses = use_ranges(&b, &toks);
    let in_use = |at: usize| uses.iter().find(|&&(s, e)| s <= at && at < e).copied();
    let mut scan = Scan::default();
    for (k, (name, start, end)) in toks.iter().enumerate() {
        let after = skip_ws(&b, *end);
        let next_is = |c: char| b.get(after) == Some(&c);
        let next_word = toks
            .get(k + 1)
            .filter(|t| t.1 == after)
            .map(|t| t.0.as_str());
        let prev_word = k
            .checked_sub(1)
            .and_then(|p| toks.get(p))
            .filter(|t| skip_ws_back(&b, *start) == t.2)
            .map(|t| t.0.as_str());
        if DECIDE_FNS.contains(&name.as_str()) {
            let finding = if next_word == Some("as") {
                Some(Finding::Renamed)
            } else if in_use(*start).is_some() || prev_word == Some("fn") {
                None
            } else if next_is('(') {
                scan.calls += 1;
                (!directly_inside_tighten(&b, *start)).then_some(Finding::Unwrapped)
            } else {
                Some(Finding::BareUse)
            };
            scan.findings.extend(finding);
        } else if name == "tighten" {
            let foreign = match in_use(*start) {
                Some((use_start, _)) => {
                    let first = toks.iter().find(|t| t.1 > use_start).map(|t| t.0.as_str());
                    first != Some("agentdock_policy") || next_word == Some("as")
                }
                None => prev_word == Some("fn") || !next_is('('),
            };
            if foreign {
                scan.findings.push(Finding::ForeignTighten);
            }
        }
    }
    scan
}

/// The file imports a decide function, aliases `agentdock_policy` (`as`, `self as`) or
/// glob-imports from it, or calls a decide function through an `agentdock_policy::` path.
fn reaches_decide(src: &str) -> bool {
    let b = scanned_code(src);
    let toks = tokens(&b);
    let uses = use_ranges(&b, &toks);
    let hit = uses.iter().any(|&(s, e)| {
        let words: Vec<&str> = toks
            .iter()
            .filter(|t| t.1 >= s && t.2 <= e)
            .map(|t| t.0.as_str())
            .collect();
        words.contains(&"agentdock_policy")
            && (words.contains(&"as")
                || b[s..e].contains(&'*')
                || words.iter().any(|w| DECIDE_FNS.contains(w)))
    });
    hit || toks.iter().enumerate().any(|(k, (name, _, end))| {
        if name != "agentdock_policy" {
            return false;
        }
        if toks
            .get(k + 1)
            .is_some_and(|t| t.0 == "as" && t.1 == skip_ws(&b, *end))
        {
            return true;
        }
        let mut at = *end;
        let mut next = k + 1;
        loop {
            let t = skip_ws(&b, at);
            if b.get(t..t + 2) != Some(&[':', ':'][..]) {
                return false;
            }
            let Some(seg) = toks.get(next).filter(|s| s.1 == skip_ws(&b, t + 2)) else {
                return false;
            };
            if DECIDE_FNS.contains(&seg.0.as_str()) {
                return true;
            }
            at = seg.2;
            next += 1;
        }
    })
}

fn workspace_root() -> PathBuf {
    dunce::canonicalize(Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..")).unwrap()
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

fn relative(path: &Path) -> String {
    let root = workspace_root();
    path.strip_prefix(&root)
        .unwrap_or(path)
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join("/")
}

#[test]
fn every_decide_call_site_is_tightened() {
    let mut files = Vec::new();
    rust_files(
        &workspace_root()
            .join("crates")
            .join("agentdock-orchestrator")
            .join("src"),
        &mut files,
    );
    let mut calls_in = Vec::new();
    for file in &files {
        let src = std::fs::read_to_string(file).unwrap();
        let scan = scan(&src);
        assert_eq!(scan.findings, Vec::new(), "{}", relative(file));
        if scan.calls > 0 {
            calls_in.push((relative(file), scan.calls));
        }
    }
    // Not vacuous: both known call sites are found.
    let total: usize = calls_in.iter().map(|(_, n)| n).sum();
    assert!(total >= 2, "{calls_in:?}");
    for site in CALL_SITES {
        assert!(
            calls_in.iter().any(|(f, _)| f == site),
            "{site}: {calls_in:?}"
        );
    }

    // Every other workspace source that could reach a decide function is a listed call site.
    let root = workspace_root();
    let mut all = Vec::new();
    rust_files(&root.join("src-tauri").join("src"), &mut all);
    for entry in std::fs::read_dir(root.join("crates")).unwrap().flatten() {
        if entry.file_name() != "agentdock-policy" {
            rust_files(&entry.path().join("src"), &mut all);
        }
    }
    assert!(
        all.len() > files.len(),
        "the workspace walk found too few files"
    );
    for file in &all {
        let rel = relative(file);
        if reaches_decide(&std::fs::read_to_string(file).unwrap()) {
            assert!(
                CALL_SITES.contains(&rel.as_str()),
                "{rel} is not a listed call site"
            );
        }
    }
}

/// Negative fixtures: forms that hide a decide call from a simpler scan are all flagged.
#[test]
fn scanner_flags_hidden_calls() {
    use Finding::*;
    let check = |src: &str, calls: usize, findings: &[Finding]| {
        let s = scan(src);
        assert_eq!((s.calls, s.findings.as_slice()), (calls, findings), "{src}");
    };
    // Precondition: the accepted form yields exactly one call.
    check("let d = tighten(\n    decide(c, p, f), c, t);", 1, &[]);
    check(
        "let d = tighten(\n    decide_for_role(r, c, p, &f(x)).map_err(|e| e)?,\n    c,\n    tier,\n);",
        1,
        &[],
    );
    check("tighten(agentdock_policy::decide(c, p, f), c, t)", 1, &[]);
    check("agentdock_policy::tighten(decide(c, p, f), c, t)", 1, &[]);
    check("tier::tighten(decide(c, p, f), c, t)", 1, &[]);

    // Not wrapped, or not wrapped by the right `tighten`.
    check("let d =\n    decide(\n        c, p, f);", 1, &[Unwrapped]);
    check("let v = vec![decide(c, p, f)];", 1, &[Unwrapped]);
    check(
        "let t = tighten(a, b, c);\nlet d = decide(c, p, f);",
        1,
        &[Unwrapped],
    );
    check(
        "let a = tighten(decide(c, p, f), c, t);\nlet b = decide(c, p, f);",
        2,
        &[Unwrapped],
    );
    check("tighten(x, c, { decide(c, p, f) })", 1, &[Unwrapped]);
    check("untighten(decide(c, p, f), c, t)", 1, &[Unwrapped]);
    check("local::tighten(decide(c, p, f), c, t)", 1, &[Unwrapped]);
    check("x.tighten(decide(c, p, f), c, t)", 1, &[Unwrapped]);
    check("let d = decide_reviewer(c, p, f);", 1, &[Unwrapped]);

    // `tighten(` in a comment or a string does not wrap anything.
    check(
        "let x = 1; // see tighten(\nlet d = decide(c, p, f);",
        1,
        &[Unwrapped],
    );
    check(
        "let s = \"tighten(\"; let d = decide(c, p, f);",
        1,
        &[Unwrapped],
    );
    check(
        "let s = r#\"tighten(\"#; let d = decide(c, p, f);",
        1,
        &[Unwrapped],
    );
    check("/* tighten( */ decide(c, p, f)", 1, &[Unwrapped]);
    // A decide call in a comment, string or char context is not seen.
    check(
        "// decide(c, p, f)\n/* decide(c) */ let s = \"decide(c)\"; let q = '(';",
        0,
        &[],
    );

    // Renames, function pointers and bare uses.
    check(
        "use agentdock_policy::rules::decide as d;\nlet x = d(c, p, f);",
        0,
        &[Renamed],
    );
    check(
        "use agentdock_policy::{decide_for_role as r, tighten};",
        0,
        &[Renamed],
    );
    check("let r = xs.iter().map(decide_for_role);", 0, &[BareUse]);
    check("let f = decide;\nlet d = f(c, p, f);", 0, &[BareUse]);
    check("let f = decide as fn(C, P, &F) -> D;", 0, &[Renamed]);

    // A plain import and a definition are not findings.
    check(
        "use agentdock_policy::{decide, tighten};\nfn decide(c: C) {}",
        0,
        &[],
    );

    // A `tighten` that is not agentdock_policy's.
    check(
        "fn tighten(d: D, c: C, t: T) -> D { d }",
        0,
        &[ForeignTighten],
    );
    check("use crate::fake::tighten;", 0, &[ForeignTighten]);
    check("let tighten = |d, c, t| d;", 0, &[ForeignTighten]);
    check(
        "use agentdock_policy::tier::tighten as t;",
        0,
        &[ForeignTighten],
    );

    // Only `#[cfg(test)]` modules are skipped, with any attributes between, on any lines.
    check("#[cfg(test)] mod t { decide(c, p, f) }", 0, &[]);
    check("#[cfg(test)] #[allow(x)] mod t { decide(c, p, f) }", 0, &[]);
    check(
        "#[cfg(test)]\n#[allow(clippy::unwrap_used, clippy::expect_used)]\nmod tests {\n    fn f() { decide(c, p, f); }\n}",
        0,
        &[],
    );
    check(
        "#[cfg(test)] mod t { decide(c, p, f) }\nfn after() { decide(c, p, f) }",
        1,
        &[Unwrapped],
    );
    check(
        "#[cfg(test)] fn helper() { decide(c, p, f) }",
        1,
        &[Unwrapped],
    );
    check(
        "#[cfg(not(test))] mod t { decide(c, p, f) }",
        1,
        &[Unwrapped],
    );
    // `mod tests {` in a comment or string does not end the scan.
    check(
        "/// see mod tests { below\nlet s = \"mod tests {\";\nlet d = decide(c, p, f);",
        1,
        &[Unwrapped],
    );
    // Lifetimes, char escapes and nested comments do not confuse the stripper.
    check(
        "fn f<'a>(x: &'a str) -> char { '\\'' }\n/* a /* b */ c */ let d = decide(c, p, f);",
        1,
        &[Unwrapped],
    );
}

/// Negative fixtures of the import check.
#[test]
fn import_check_flags_aliases_and_globs() {
    for src in [
        "use agentdock_policy as pol;",
        "use agentdock_policy::{self as pol, PolicyClass};",
        "use agentdock_policy::rules::*;",
        "use agentdock_policy::*;",
        "use agentdock_policy::{\n    classify, decide_for_role, PathVerdict,\n};",
        "let d = agentdock_policy::rules::decide(c, p, f);",
        "extern crate agentdock_policy as p;",
    ] {
        assert!(reaches_decide(src), "{src}");
    }
    for src in [
        "use agentdock_policy::{tighten, PolicyClass};",
        "use agentdock_policy::tier::PolicyTier;",
        "// use agentdock_policy::*;\nlet s = \"agentdock_policy::decide\";",
        "fn decide(app: App) {}\nlet x = decide(app);",
    ] {
        assert!(!reaches_decide(src), "{src}");
    }
}
