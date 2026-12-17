//! Read-only tier detector (P2-10a §6). Temp directories contain a space and CJK characters
//! (CONVENTIONS §5).

use std::path::Path;
use std::time::{Duration, Instant};

use agentdock_core::payload::project::MAX_TIER_EVIDENCE;
use agentdock_policy::tier::detect::{
    builtin_tier_rules, collect_facts, detect, rules_version, Ecosystem, RepoFacts, TierRules,
    MAX_DEPTH, MAX_EVIDENCE, MAX_LISTED_FILES, MAX_MANIFESTS, MAX_MANIFEST_BYTES,
    MAX_VISITED_ENTRIES,
};
use agentdock_policy::tier::{PolicyTier, TierSignalKind};
use agentdock_policy::WorkspaceScope;

fn tmp() -> tempfile::TempDir {
    tempfile::Builder::new()
        .prefix("agent dock 測試-")
        .tempdir()
        .unwrap()
}

fn write(root: &Path, rel: &str, content: &[u8]) {
    let path = rel.split('/').fold(root.to_path_buf(), |p, c| p.join(c));
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, content).unwrap();
}

/// Far enough that a loaded machine (antivirus scanning thousands of new files) never hits it;
/// `deadline_returns_partial_truncated` covers the deadline itself.
fn later() -> Instant {
    Instant::now() + Duration::from_secs(600)
}

fn facts_of(root: &Path) -> RepoFacts {
    let scope = WorkspaceScope::new(&[root.to_path_buf()]).unwrap();
    collect_facts(&scope, root, &builtin_tier_rules(), later())
}

fn rule_ids(root: &Path) -> (PolicyTier, Vec<String>) {
    let d = detect(&facts_of(root), &builtin_tier_rules());
    (d.tier, d.evidence.into_iter().map(|e| e.rule_id).collect())
}

fn facts(files: &[&str], truncated: bool) -> RepoFacts {
    RepoFacts {
        files: files.iter().map(|f| f.to_string()).collect(),
        listing_truncated: truncated,
        skipped_content: false,
        dependencies: Vec::new(),
        stopped_by_deadline: false,
    }
}

#[cfg(unix)]
fn link_dir(target: &Path, link: &Path) {
    std::os::unix::fs::symlink(target, link).unwrap();
}

#[cfg(windows)]
fn link_dir(target: &Path, link: &Path) {
    junction::create(target, link).unwrap();
}

const PKG_STRIPE: &[u8] = br#"{"dependencies": {"stripe": "^14"}}"#;

#[test]
fn detector_never_executes_repo_files() {
    let repo = tmp();
    let root = repo.path();
    let marker = root.join("marker.txt");
    let m = marker.to_string_lossy().replace('\\', "/");
    write(
        root,
        "package.json",
        format!(r#"{{"scripts": {{"postinstall": "touch '{m}'", "prepare": "touch '{m}'"}}, "dependencies": {{"stripe": "1"}}}}"#)
            .as_bytes(),
    );
    write(
        root,
        "build.rs",
        format!("fn main() {{ std::fs::write(r\"{m}\", \"x\").unwrap(); }}").as_bytes(),
    );
    write(
        root,
        "Makefile",
        format!("all:\n\ttouch '{m}'\n").as_bytes(),
    );
    write(
        root,
        "setup.py",
        format!("open(r'{m}', 'w').write('x')\n").as_bytes(),
    );
    write(
        root,
        ".git/hooks/post-checkout",
        format!("#!/bin/sh\ntouch '{m}'\n").as_bytes(),
    );
    let d = detect(&facts_of(root), &builtin_tier_rules());
    assert_eq!(d.tier, PolicyTier::Tier3);
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            assert_ne!(entry.file_name(), "marker.txt");
            if entry.file_type().unwrap().is_dir() {
                stack.push(entry.path());
            }
        }
    }
}

#[test]
fn tier_module_spawns_no_process() {
    for source in [
        include_str!("../src/tier.rs"),
        include_str!("../src/tier/detect.rs"),
        include_str!("../src/tier/declaration.rs"),
    ] {
        for needle in ["std::process", "Command::new", "tokio::process"] {
            assert!(!source.contains(needle), "{needle}");
        }
    }
}

#[test]
#[ignore = "full size: minutes on Windows; detect.rs file_limit_boundary runs by default"]
fn listing_stops_at_max_files() {
    let repo = tmp();
    for i in 0..=MAX_LISTED_FILES {
        write(repo.path(), &format!("d{}/f{i:05}.md", i % 7), b"");
    }
    let first = facts_of(repo.path());
    assert_eq!(first.files.len(), MAX_LISTED_FILES);
    assert!(first.listing_truncated);
    assert!(!first.stopped_by_deadline);
    let second = facts_of(repo.path());
    assert_eq!(first.files, second.files);
    let (_, ids) = rule_ids(repo.path());
    assert!(!ids.contains(&"builtin.docs_only".to_string()));
}

#[test]
#[ignore = "full size: minutes on Windows; detect.rs file_limit_boundary runs by default"]
fn exactly_max_files_is_not_truncated() {
    let repo = tmp();
    for i in 0..MAX_LISTED_FILES {
        write(repo.path(), &format!("d{}/f{i:05}.md", i % 7), b"");
    }
    let facts = facts_of(repo.path());
    assert_eq!(facts.files.len(), MAX_LISTED_FILES);
    assert!(!facts.listing_truncated);
}

#[test]
#[ignore = "full size: minutes on Windows; detect.rs visited_limit_boundary runs by default"]
fn many_empty_dirs_bounded() {
    // All in the root.
    let repo = tmp();
    for i in 0..60_000 {
        std::fs::create_dir(repo.path().join(format!("e{i:05}"))).unwrap();
    }
    write(repo.path(), "e59999/zz.tla", b"");
    let facts = facts_of(repo.path());
    assert!(facts.listing_truncated);
    assert!(facts.files.is_empty());

    // Spread over 300 directories; the file sorts last.
    let repo = tmp();
    for d in 0..300 {
        let dir = repo.path().join(format!("d{d:03}"));
        std::fs::create_dir(&dir).unwrap();
        for i in 0..200 {
            std::fs::create_dir(dir.join(format!("e{i:03}"))).unwrap();
        }
    }
    write(repo.path(), "d299/zz.tla", b"");
    let facts = facts_of(repo.path());
    assert!(facts.listing_truncated);
    assert!(facts.files.is_empty());
    assert_eq!(
        detect(&facts, &builtin_tier_rules()).tier,
        PolicyTier::Tier2
    );
}

#[test]
fn only_docs_false_when_empty_or_truncated() {
    let rules = builtin_tier_rules();
    let empty = tmp();
    let d = detect(&facts_of(empty.path()), &rules);
    assert_eq!(d.tier, PolicyTier::Tier2);
    assert!(d.evidence.is_empty());

    let d = detect(&facts(&["a.md", "b/c.md"], true), &rules);
    assert_eq!(d.tier, PolicyTier::Tier2);
    assert!(d.evidence.iter().all(|e| e.rule_id != "builtin.docs_only"));

    let mut cut = facts(&["a.md"], true);
    cut.stopped_by_deadline = true;
    assert_eq!(detect(&cut, &rules).tier, PolicyTier::Tier2);

    let docs = tmp();
    write(docs.path(), "README.md", b"# x");
    write(docs.path(), "img/logo.PNG", b"");
    let d = detect(&facts_of(docs.path()), &rules);
    assert_eq!(d.tier, PolicyTier::Tier0);
    assert_eq!(d.evidence[0].rule_id, "builtin.docs_only");
    assert_eq!(d.evidence[0].signal, TierSignalKind::OnlyDocs);

    // A file without an extension is not documentation, and neither is a build or dependency
    // file with a documentation extension.
    for other in [
        "LICENSE",
        "CMakeLists.txt",
        "src/cmakelists.TXT",
        "requirements.txt",
        "py/requirements-dev.txt",
        "requirements_dev.txt",
        "dev-requirements.txt",
        "requirements.dev.txt",
        "Requirements/base.txt",
        "py/requirements/base.txt",
        "constraints-ci.txt",
    ] {
        assert_eq!(
            detect(&facts(&["README.md", other], false), &rules).tier,
            PolicyTier::Tier2,
            "{other}"
        );
    }
    for doc in [
        "notes.txt",
        "manual/requirements.md",
        "requirements/README.md",
    ] {
        assert_eq!(
            detect(&facts(&["README.md", doc], false), &rules).tier,
            PolicyTier::Tier0,
            "{doc}"
        );
    }

    // The signal itself refuses a truncated listing, also in a rule above tier 2.
    let strict = table(
        r#"{"version": 1, "skip_dirs": [], "rules": [{"id": "t.docs", "tier": 3,
            "when": [{"signal": "only_docs", "extensions": ["md"]}],
            "message": {"en_us": "x", "zh_tw": "x"}}]}"#,
    );
    assert_eq!(
        detect(&facts(&["a.md"], true), &strict).tier,
        PolicyTier::Tier2
    );
    assert_eq!(
        detect(&facts(&["a.md"], false), &strict).tier,
        PolicyTier::Tier3
    );
    let mut hidden = facts(&["a.md"], false);
    hidden.skipped_content = true;
    assert_eq!(detect(&hidden, &strict).tier, PolicyTier::Tier2);
}

#[test]
fn manifest_count_limit() {
    let repo = tmp();
    for i in 0..MAX_MANIFESTS {
        write(repo.path(), &format!("p{i:02}/package.json"), b"{}");
    }
    write(repo.path(), "p64/package.json", PKG_STRIPE);
    let facts = facts_of(repo.path());
    assert!(facts.dependencies.is_empty());
    assert!(facts.listing_truncated);

    std::fs::write(repo.path().join("p00").join("package.json"), PKG_STRIPE).unwrap();
    std::fs::remove_dir_all(repo.path().join("p64")).unwrap();
    let facts = facts_of(repo.path());
    assert_eq!(facts.dependencies.len(), 1);
    assert!(!facts.listing_truncated);
}

/// Manifests are taken by (depth, path): a shallow manifest is read even when the walk lists
/// `MAX_MANIFESTS` deeper ones before it.
#[test]
fn root_manifest_read_first() {
    let repo = tmp();
    for i in 0..MAX_MANIFESTS {
        write(repo.path(), &format!("a/p{i:02}/package.json"), b"{}");
    }
    write(repo.path(), "b/package.json", PKG_STRIPE);
    let facts = facts_of(repo.path());
    assert_eq!(
        facts.files.last().map(String::as_str),
        Some("b/package.json")
    );
    assert_eq!(facts.dependencies.len(), 1);
    assert_eq!(facts.dependencies[0].1, "b/package.json");
    assert!(facts.listing_truncated);
}

/// Each directory's files are listed before its subdirectories are walked, both in byte order of
/// the name (upper case first), whatever order the OS returns.
#[test]
fn walk_order_is_byte_sorted() {
    let repo = tmp();
    for rel in [
        "b.md", "C.md", "a.md", "sub/b.md", "sub/C.md", "sub/a.md", "B/x.md",
    ] {
        write(repo.path(), rel, b"");
    }
    assert_eq!(
        facts_of(repo.path()).files,
        ["C.md", "a.md", "b.md", "B/x.md", "sub/C.md", "sub/a.md", "sub/b.md"]
    );
}

/// What the walk leaves out (a skip dir other than `.git`, a link or junction) may hide code, so
/// rules below tier 2 and `only_docs` do not hold; the listing itself is not truncated.
#[test]
fn skipped_content_blocks_low_tiers() {
    let rules = builtin_tier_rules();
    let repo = tmp();
    write(repo.path(), "README.md", b"");
    write(repo.path(), "vendor/app.py", b"");
    let got = facts_of(repo.path());
    assert_eq!(got.files, ["README.md"]);
    assert!(got.skipped_content);
    assert!(!got.listing_truncated);
    assert_eq!(rule_ids(repo.path()), (PolicyTier::Tier2, vec![]));

    write(repo.path(), "mkdocs.yml", b"");
    assert_eq!(rule_ids(repo.path()), (PolicyTier::Tier2, vec![]));

    // Skip dirs compare ASCII case-insensitively.
    let repo = tmp();
    write(repo.path(), "README.md", b"");
    write(repo.path(), "Node_Modules/x/index.js", b"");
    let got = facts_of(repo.path());
    assert_eq!(got.files, ["README.md"]);
    assert!(got.skipped_content);

    // A link or junction to a folder of documents is left out too.
    let repo = tmp();
    let outside = tmp();
    write(repo.path(), "README.md", b"");
    write(outside.path(), "x.md", b"");
    link_dir(outside.path(), &repo.path().join("site"));
    let got = facts_of(repo.path());
    assert_eq!(got.files, ["README.md"]);
    assert!(got.skipped_content);
    assert_eq!(detect(&got, &rules).tier, PolicyTier::Tier2);

    // `.git` holds the history of the listed files, not other content.
    let repo = tmp();
    write(repo.path(), "README.md", b"");
    write(repo.path(), ".git/hooks/pre-commit", b"");
    let got = facts_of(repo.path());
    assert!(!got.skipped_content);
    assert_eq!(detect(&got, &rules).tier, PolicyTier::Tier0);

    // Only the root's `.git` (exact name outside Windows) is exempt; a `.git` deeper down, or a
    // `.GIT` on a case-sensitive file system, is skipped content.
    #[cfg(windows)]
    let hidden: [&str; 3] = [".venv/x.py", "a/.git/x.py", "notes/.git/x.py"];
    #[cfg(not(windows))]
    let hidden: [&str; 4] = [".venv/x.py", "a/.git/x.py", "notes/.git/x.py", ".GIT/x.py"];
    for rel in hidden {
        let repo = tmp();
        write(repo.path(), "README.md", b"");
        write(repo.path(), rel, b"");
        let got = facts_of(repo.path());
        assert_eq!(got.files, ["README.md"], "{rel}");
        assert!(got.skipped_content, "{rel}");
        assert_eq!(detect(&got, &rules).tier, PolicyTier::Tier2, "{rel}");
    }

    // The gate reads the flag, not only the listing.
    let mut hidden = facts(&["mkdocs.yml", "site/index.md"], false);
    assert_eq!(detect(&hidden, &rules).tier, PolicyTier::Tier0);
    hidden.skipped_content = true;
    let d = detect(&hidden, &rules);
    assert_eq!(d.tier, PolicyTier::Tier2);
    assert!(d.evidence.is_empty());
}

/// A name that is not valid Unicode cannot be listed: the listing is truncated.
#[test]
fn non_utf8_file_name_truncates() {
    let repo = tmp();
    write(repo.path(), "README.md", b"");
    #[cfg(windows)]
    let name = {
        use std::os::windows::ffi::OsStringExt;
        let wide: Vec<u16> = [0xD800].into_iter().chain("x.md".encode_utf16()).collect();
        std::ffi::OsString::from_wide(&wide)
    };
    #[cfg(unix)]
    let name = {
        use std::os::unix::ffi::OsStrExt;
        std::ffi::OsStr::from_bytes(b"\xFFx.md").to_os_string()
    };
    std::fs::write(repo.path().join(name), b"").unwrap();
    let facts = facts_of(repo.path());
    assert_eq!(facts.files, ["README.md"]);
    assert!(facts.listing_truncated);
    assert_eq!(
        detect(&facts, &builtin_tier_rules()).tier,
        PolicyTier::Tier2
    );
}

#[test]
fn deadline_returns_partial_truncated() {
    let repo = tmp();
    write(repo.path(), "a.tla", b"");
    write(repo.path(), "package.json", PKG_STRIPE);
    let scope = WorkspaceScope::new(&[repo.path().to_path_buf()]).unwrap();
    let past = Instant::now() - Duration::from_millis(1);
    let facts = collect_facts(&scope, repo.path(), &builtin_tier_rules(), past);
    assert!(facts.files.is_empty());
    assert!(facts.dependencies.is_empty());
    assert!(facts.listing_truncated);
    assert!(facts.stopped_by_deadline);
}

#[test]
fn depth_limit() {
    let repo = tmp();
    let dirs: Vec<String> = (1..MAX_DEPTH).map(|i| format!("d{i}")).collect();
    let at_limit = format!("{}/ok.md", dirs.join("/"));
    let below = format!("{}/d{MAX_DEPTH}/deep.tla", dirs.join("/"));
    write(repo.path(), &at_limit, b"");
    write(repo.path(), &below, b"");
    let facts = facts_of(repo.path());
    assert_eq!(facts.files, vec![at_limit]);
    assert!(facts.listing_truncated);
    assert_eq!(
        detect(&facts, &builtin_tier_rules()).tier,
        PolicyTier::Tier2
    );
}

#[test]
fn manifest_over_limit_skipped() {
    let repo = tmp();
    let mut big = PKG_STRIPE[..PKG_STRIPE.len() - 1].to_vec();
    big.resize(MAX_MANIFEST_BYTES as usize, b' ');
    big.push(b'}');
    assert_eq!(big.len() as u64, MAX_MANIFEST_BYTES + 1);
    write(repo.path(), "package.json", &big);
    let facts = facts_of(repo.path());
    assert!(facts.dependencies.is_empty());
    assert!(facts.listing_truncated);

    // At the limit it is read.
    big.pop();
    big.pop();
    big.push(b'}');
    assert_eq!(big.len() as u64, MAX_MANIFEST_BYTES);
    write(repo.path(), "package.json", &big);
    let facts = facts_of(repo.path());
    assert_eq!(facts.dependencies.len(), 1);
    assert!(!facts.listing_truncated);
}

/// `(file, content, stripe found, listing_truncated)`. Names read before a parse error still
/// count (more evidence, never less); the manifest is then reported as truncated.
#[test]
fn hostile_manifests_fail_safe() {
    let rules = builtin_tier_rules();
    let utf16: Vec<u8> = [0xFF, 0xFE]
        .into_iter()
        .chain("stripe\n".encode_utf16().flat_map(u16::to_le_bytes))
        .collect();
    let deep = [
        br#"{"dependencies": {"stripe": "1"}, "x": "#.as_slice(),
        &[b'['; 100_000],
    ]
    .concat();
    let dup_section = br#"{"dependencies": {"stripe": "1"}, "dependencies": {}}"#;
    let dup_key = br#"{"dependencies": {"stripe": "1", "stripe": "2"}}"#;
    let cases: Vec<(&str, Vec<u8>, bool, bool)> = vec![
        // Duplicate keys: every occurrence counts; the last one does not hide the first.
        ("package.json", dup_section.to_vec(), true, false),
        ("package.json", dup_key.to_vec(), true, false),
        // A UTF-8 BOM, and UTF-16 with a BOM as pip reads it.
        (
            "package.json",
            [b"\xEF\xBB\xBF".as_slice(), PKG_STRIPE].concat(),
            true,
            false,
        ),
        (
            "requirements.txt",
            b"\xEF\xBB\xBFStripe==7\n".to_vec(),
            true,
            false,
        ),
        ("requirements.txt", utf16, true, false),
        // Deep nesting, trailing data, invalid UTF-8, wrong shapes.
        ("package.json", deep, true, true),
        (
            "package.json",
            [PKG_STRIPE, b"{}".as_slice()].concat(),
            true,
            true,
        ),
        (
            "package.json",
            b"{\"devDependencies\": {\"\xFF\": \"1\"}}".to_vec(),
            false,
            true,
        ),
        ("package.json", b"[\"stripe\"]".to_vec(), false, true),
        (
            "package.json",
            br#"{"dependencies": ["stripe"]}"#.to_vec(),
            false,
            true,
        ),
        (
            "Cargo.toml",
            b"[dependencies]\n\xFF = 1\nasync-stripe = 1\n".to_vec(),
            true,
            true,
        ),
        ("requirements.txt", b"stripe\n\xFF\n".to_vec(), true, true),
        ("requirements.txt", vec![0xFF, 0xFE, b's'], false, true),
        // Cargo: a `[` line inside an array or a multi-line string is not a section header.
        (
            "Cargo.toml",
            b"[dependencies]\na = [\n[1],\n]\nasync-stripe = \"1\"\n".to_vec(),
            true,
            false,
        ),
        (
            "Cargo.toml",
            b"[dependencies]\na = \"\"\"\n[package]\n\"\"\"\nasync-stripe = \"1\"\n".to_vec(),
            true,
            false,
        ),
        (
            "Cargo.toml",
            b"[dependencies]\nb = '''\n[package]\n'''\nasync_stripe = \"1\"\n".to_vec(),
            true,
            false,
        ),
        // Still open at the end of the file: incomplete.
        (
            "Cargo.toml",
            b"[dependencies]\nasync-stripe = [\n".to_vec(),
            true,
            true,
        ),
        (
            "Cargo.toml",
            b"[dependencies]\na = \"\"\"\n".to_vec(),
            false,
            true,
        ),
        // A form the scanner does not know (a multi-line inline table): the name still counts.
        (
            "Cargo.toml",
            b"[dependencies]\npay = {\n  package = \"async-stripe\"\n}\n".to_vec(),
            true,
            false,
        ),
        // pip splits lines like Python's `str.splitlines`.
        ("requirements.txt", b"flask\rstripe\n".to_vec(), true, false),
        (
            "requirements.txt",
            b"flask\x0cstripe\n".to_vec(),
            true,
            false,
        ),
        (
            "requirements.txt",
            "flask\u{2028}stripe\n".as_bytes().to_vec(),
            true,
            false,
        ),
        // A continuation joins lines; nested files and editable installs are not read.
        ("requirements.txt", b"stri\\\npe==7\n".to_vec(), true, true),
        ("requirements.txt", b"-r base.txt\n".to_vec(), false, true),
        (
            "requirements.txt",
            b"--requirement=b.txt\n".to_vec(),
            false,
            true,
        ),
        (
            "requirements.txt",
            b"-c c.txt\nflask\n".to_vec(),
            false,
            true,
        ),
        (
            "requirements.txt",
            b"-e git+https://x/y.git#egg=stripe\n".to_vec(),
            true,
            true,
        ),
        // Other options are harmless.
        (
            "requirements.txt",
            b"--index-url https://x/simple\nstripe\n".to_vec(),
            true,
            false,
        ),
        (
            "requirements.txt",
            b"--pre\n--hash=sha256:ab\n-i https://x/simple\nflask\n".to_vec(),
            false,
            false,
        ),
        // An option not on the known list (pip also takes abbreviations) is not trusted.
        ("requirements.txt", b"--requ b.txt\n".to_vec(), false, true),
        (
            "requirements.txt",
            b"--edit x\nflask\n".to_vec(),
            false,
            true,
        ),
        // A URL, path or archive requirement: the name is taken from the archive file name.
        (
            "requirements.txt",
            b"./wheels/stripe-7.0.0-py3-none-any.whl\n".to_vec(),
            true,
            true,
        ),
        (
            "requirements.txt",
            b"https://x/pkgs/Stripe-7.1.tar.gz#sha256=ab\n".to_vec(),
            true,
            true,
        ),
        (
            "requirements.txt",
            b"/opt/pkgs/flask\n".to_vec(),
            false,
            true,
        ),
        // npm aliases count the aliased package; git, URL and path specs are not read.
        (
            "package.json",
            br#"{"dependencies": {"pay": "npm:stripe@^14"}}"#.to_vec(),
            true,
            false,
        ),
        (
            "package.json",
            br#"{"devDependencies": {"ui": "npm:@stripe/stripe-js"}}"#.to_vec(),
            true,
            false,
        ),
        (
            "package.json",
            br#"{"dependencies": {"x": "git+https://x/stripe.git", "y": "1"}}"#.to_vec(),
            false,
            true,
        ),
        (
            "package.json",
            br#"{"dependencies": {"x": "file:../pay"}}"#.to_vec(),
            false,
            true,
        ),
        (
            "package.json",
            br#"{"dependencies": {"x": "user/repo"}}"#.to_vec(),
            false,
            true,
        ),
        (
            "package.json",
            br#"{"dependencies": {"x": 1, "stripe": "1"}}"#.to_vec(),
            true,
            true,
        ),
        (
            "package.json",
            br#"{"dependencies": {"x": "workspace:*", "stripe": "latest"}}"#.to_vec(),
            true,
            false,
        ),
        // TOML `\u` / `\U` escapes in a key, a table header or a rename are decoded.
        (
            "Cargo.toml",
            b"[dependencies]\n\"\\u0061sync-stripe\" = \"1\"\n".to_vec(),
            true,
            true,
        ),
        (
            "Cargo.toml",
            b"[dependencies.\"\\u0061sync-stripe\"]\nversion = \"1\"\n".to_vec(),
            true,
            true,
        ),
        (
            "Cargo.toml",
            b"[dependencies]\npay = { package = \"\\U00000061sync-stripe\" }\n".to_vec(),
            true,
            true,
        ),
        // `\x` (a newer TOML edition) is decoded like `\u`; an escape outside the known list
        // makes the manifest incomplete, so the listing counts as truncated.
        (
            "Cargo.toml",
            b"[dependencies]\n\"async-\\x73tripe\" = \"1\"\n".to_vec(),
            true,
            true,
        ),
        (
            "Cargo.toml",
            b"[dependencies]\n\"\\q\" = \"1\"\n".to_vec(),
            false,
            true,
        ),
        // A line-ending backslash in a multi-line basic string joins the lines: Cargo reads the
        // package name `async-stripe`.
        (
            "Cargo.toml",
            b"[dependencies.pay]\npackage = \"\"\"async-\\\n    stripe\"\"\"\nversion = \"1\"\n".to_vec(),
            true,
            true,
        ),
        (
            "Cargo.toml",
            b"[dependencies.pay]\r\npackage = \"\"\"async-\\\r\n    stripe\"\"\"\r\nversion = \"1\"\r\n".to_vec(),
            true,
            true,
        ),
        (
            "Cargo.toml",
            b"[dependencies]\npay = { package = \"\"\"async-\\\n  stripe\"\"\", version = \"1\" }\n".to_vec(),
            true,
            true,
        ),
        (
            "Cargo.toml",
            b"[dependencies]\r\npay = { package = \"\"\"async-\\\r\n  stripe\"\"\", version = \"1\" }\r\n".to_vec(),
            true,
            true,
        ),
        // npm: the `npm:` prefix in any case, and local paths or tarballs without `:` or `/`.
        (
            "package.json",
            br#"{"dependencies": {"pay": "NPM:stripe@^14", "x": "Npm:y"}}"#.to_vec(),
            true,
            false,
        ),
        (
            "package.json",
            br#"{"dependencies": {"pay": "stripe-7.0.0.tgz"}}"#.to_vec(),
            true,
            true,
        ),
        (
            "package.json",
            br#"{"dependencies": {"pay": "STRIPE-7.0.0.TGZ"}}"#.to_vec(),
            true,
            true,
        ),
        (
            "package.json",
            br#"{"dependencies": {"pay": "..\\vendor\\stripe"}}"#.to_vec(),
            true,
            true,
        ),
        // A path with `/` or a drive letter: the name its last component starts with is counted.
        (
            "package.json",
            br#"{"dependencies": {"pay": "~/vendor/stripe"}}"#.to_vec(),
            true,
            true,
        ),
        (
            "package.json",
            br#"{"dependencies": {"pay": "C:\\vendor\\stripe"}}"#.to_vec(),
            true,
            true,
        ),
        (
            "package.json",
            br#"{"dependencies": {"pay": "/opt/stripe-1.tar"}}"#.to_vec(),
            true,
            true,
        ),
        (
            "package.json",
            br#"{"dependencies": {"x": "."}}"#.to_vec(),
            false,
            true,
        ),
        (
            "package.json",
            br#"{"dependencies": {"x": ".."}}"#.to_vec(),
            false,
            true,
        ),
        // Keys that change what a name resolves to are not read.
        (
            "package.json",
            br#"{"overrides": {"x": "npm:stripe"}}"#.to_vec(),
            false,
            true,
        ),
        (
            "package.json",
            br#"{"resolutions": {"x": "npm:stripe"}}"#.to_vec(),
            false,
            true,
        ),
        (
            "package.json",
            br#"{"pnpm": {"overrides": {"x": "npm:stripe"}}}"#.to_vec(),
            false,
            true,
        ),
        // A line-ending backslash in a comment must not glue the next line's name onto the
        // comment's last word.
        (
            "Cargo.toml",
            b"[\"dependencies\"] # see x\\\nasync-stripe = \"1\"\n".to_vec(),
            true,
            true,
        ),
        (
            "Cargo.toml",
            b"[\"dependencies\"] # see x\\\r\nasync-stripe = \"1\"\r\n".to_vec(),
            true,
            true,
        ),
        (
            "Cargo.toml",
            b"[dependencies]\n\"async-stripe\" = \"1\" # \\e\n".to_vec(),
            true,
            true,
        ),
        // npm: only a registry name range or dist-tag is read; anything else is not, whatever its
        // spelling (a backslash makes npm on Windows read a directory).
        (
            "package.json",
            br#"{"dependencies": {"pay": "vendor\\\\stripe"}}"#.to_vec(),
            true,
            true,
        ),
        (
            "package.json",
            br#"{"dependencies": {"pay": "lib\\\\stripe"}}"#.to_vec(),
            true,
            true,
        ),
        (
            "package.json",
            br#"{"dependencies": {"pay": "a\\\\b\\\\stripe-7.0.0"}}"#.to_vec(),
            true,
            true,
        ),
        (
            "package.json",
            br#"{"dependencies": {"pay": "file:stripe-7.0.0.tgz"}}"#.to_vec(),
            true,
            true,
        ),
        (
            "package.json",
            br#"{"dependencies": {"pay": "FILE:..\\\\stripe"}}"#.to_vec(),
            true,
            true,
        ),
        (
            "package.json",
            br#"{"dependencies": {"pay": "link:stripe"}}"#.to_vec(),
            true,
            true,
        ),
        // npm 10 reads `.tar` plus any character plus `gz` as a tarball.
        (
            "package.json",
            br#"{"dependencies": {"pay": "stripe-7.0.0.tar_gz"}}"#.to_vec(),
            true,
            true,
        ),
        (
            "package.json",
            br#"{"dependencies": {"pay": "stripe.tar-gz"}}"#.to_vec(),
            true,
            true,
        ),
        (
            "package.json",
            br#"{"dependencies": {"pay": "STRIPE.TAR_GZ"}}"#.to_vec(),
            true,
            true,
        ),
        (
            "package.json",
            br#"{"dependencies": {"pay": "stripe.tarXgz"}}"#.to_vec(),
            true,
            true,
        ),
        (
            "package.json",
            br#"{"dependencies": {"x": "1.0.0.tar+gz"}}"#.to_vec(),
            false,
            true,
        ),
        (
            "package.json",
            br#"{"dependencies": {"x": "1.2.3.4"}}"#.to_vec(),
            false,
            true,
        ),
        (
            "package.json",
            br#"{"dependencies": {"x": "latest.1"}}"#.to_vec(),
            false,
            true,
        ),
        (
            "package.json",
            br#"{"dependencies": {"x": "1v"}}"#.to_vec(),
            false,
            true,
        ),
        (
            "package.json",
            br#"{"dependencies": {"x": "1.0.0\u00a0"}}"#.to_vec(),
            false,
            true,
        ),
        (
            "package.json",
            br#"{"dependencies": {"x": "\u00a01.0.0"}}"#.to_vec(),
            false,
            true,
        ),
        (
            "package.json",
            br#"{"dependencies": {"x": "1.0.0\u2003|| 2"}}"#.to_vec(),
            false,
            true,
        ),
        (
            "package.json",
            br#"{"dependencies": {"x": "1.0.0\n"}}"#.to_vec(),
            false,
            true,
        ),
        (
            "package.json",
            br#"{"dependencies": {"x": "1.2.3-a.tar"}}"#.to_vec(),
            false,
            true,
        ),
        (
            "package.json",
            br#"{"dependencies": {"x": "1.2.3-beta.TAR_GZ"}}"#.to_vec(),
            false,
            true,
        ),
        (
            "package.json",
            br#"{"dependencies": {"x": "1.2.3+x.tgz"}}"#.to_vec(),
            false,
            true,
        ),
        (
            "package.json",
            br#"{"dependencies": {"x": " npm:stripe@^1"}}"#.to_vec(),
            false,
            true,
        ),
        (
            "package.json",
            br#"{"dependencies": {"x": "\tnpm:a/b@1"}}"#.to_vec(),
            false,
            true,
        ),
        (
            "package.json",
            br#"{"dependencies": {"x": " workspace:*"}}"#.to_vec(),
            false,
            true,
        ),
        (
            "package.json",
            br#"{"dependencies": {"x": "\u00e9"}}"#.to_vec(),
            false,
            true,
        ),
        (
            "package.json",
            br#"{"dependencies": {"pay": "FILE:stripe-7.0.0.tgz"}}"#.to_vec(),
            true,
            true,
        ),
        (
            "package.json",
            br#"{"dependencies": {"pay": "stripe-7.0.0.tgz "}}"#.to_vec(),
            true,
            true,
        ),
        (
            "package.json",
            br#"{"dependencies": {"x": " x.tar"}}"#.to_vec(),
            false,
            true,
        ),
        (
            "package.json",
            br#"{"dependencies": {"pay": "file:../stripe"}}"#.to_vec(),
            true,
            true,
        ),
        (
            "package.json",
            br#"{"dependencies": {"pay": "github:user/stripe"}}"#.to_vec(),
            true,
            true,
        ),
        (
            "package.json",
            br#"{"dependencies": {"x": "~\\\\x"}}"#.to_vec(),
            false,
            true,
        ),
        (
            "package.json",
            br#"{"dependencies": {"x": "user/repo"}}"#.to_vec(),
            false,
            true,
        ),
        (
            "package.json",
            br#"{"dependencies": {"x": ""}}"#.to_vec(),
            false,
            true,
        ),
        (
            "package.json",
            br#"{"dependencies": {"x": 1}}"#.to_vec(),
            false,
            true,
        ),
        (
            "package.json",
            br#"{"dependencies": {"x": "npm:stripe@file:../y"}}"#.to_vec(),
            true,
            true,
        ),
        (
            "package.json",
            br#"{"dependencies": {"x": "^1.2.3"}}"#.to_vec(),
            false,
            false,
        ),
        (
            "package.json",
            br#"{"dependencies": {"x": "~1.2"}}"#.to_vec(),
            false,
            false,
        ),
        (
            "package.json",
            br#"{"dependencies": {"x": ">=1 <2 || 3.x"}}"#.to_vec(),
            false,
            false,
        ),
        (
            "package.json",
            br#"{"dependencies": {"x": "1.2.3-beta.1"}}"#.to_vec(),
            false,
            false,
        ),
        (
            "package.json",
            br#"{"dependencies": {"x": "latest"}}"#.to_vec(),
            false,
            false,
        ),
        (
            "package.json",
            br#"{"dependencies": {"x": "*"}}"#.to_vec(),
            false,
            false,
        ),
        (
            "package.json",
            br#"{"dependencies": {"x": "1.x"}}"#.to_vec(),
            false,
            false,
        ),
        (
            "package.json",
            br#"{"dependencies": {"x": "v2.0.0"}}"#.to_vec(),
            false,
            false,
        ),
        (
            "package.json",
            br#"{"dependencies": {"x": "1.2.3 - 2.3.4"}}"#.to_vec(),
            false,
            false,
        ),
        (
            "package.json",
            br#"{"dependencies": {"x": "npm:y@^1"}}"#.to_vec(),
            false,
            false,
        ),
        (
            "package.json",
            br#"{"dependencies": {"x": "workspace:*"}}"#.to_vec(),
            false,
            false,
        ),
        (
            "package.json",
            br#"{"dependencies": {"x": "next-2"}}"#.to_vec(),
            false,
            false,
        ),
        // pip expands `${VAR}` from its environment.
        (
            "requirements.txt",
            b"flask\n${PKG}\n".to_vec(),
            false,
            true,
        ),
    ];
    for (name, content, stripe, truncated) in cases {
        let repo = tmp();
        write(repo.path(), name, &content);
        let facts = facts_of(repo.path());
        let d = detect(&facts, &rules);
        let label = String::from_utf8_lossy(&content[..content.len().min(40)]).to_string();
        let want = if stripe {
            PolicyTier::Tier3
        } else {
            PolicyTier::Tier2
        };
        assert_eq!(d.tier, want, "{name}: {label}");
        assert_eq!(facts.listing_truncated, truncated, "{name}: {label}");
    }
}

/// A tier 4 dependency hidden by a line-ending backslash is found too, in both layouts and with
/// both line endings.
#[test]
fn split_toml_name_still_tier4() {
    let rules = builtin_tier_rules();
    for content in [
        "[dependencies.r]\npackage = \"\"\"openr\\\n   aft\"\"\"\n",
        "[dependencies.r]\r\npackage = \"\"\"openr\\\r\n   aft\"\"\"\r\n",
        "[dependencies]\nr = { package = \"\"\"openr\\\naft\"\"\", version = \"0.9\" }\n",
        "[dependencies]\r\nr = { package = \"\"\"openr\\\r\naft\"\"\", version = \"0.9\" }\r\n",
        "[\"dependencies\"] # see x\\\nopenraft = \"1\"\n",
        "[\"dependencies\"] # see x\\\r\nopenraft = \"1\"\r\n",
    ] {
        let repo = tmp();
        write(repo.path(), "Cargo.toml", content.as_bytes());
        let facts = facts_of(repo.path());
        assert_eq!(
            detect(&facts, &rules).tier,
            PolicyTier::Tier4,
            "{content:?}"
        );
        assert!(facts.listing_truncated, "{content:?}");
    }
}

#[test]
fn dependency_names_are_normalized() {
    let repo = tmp();
    write(
        repo.path(),
        "py/requirements-dev.txt",
        b"# c\n-r base.txt\n\nCCXT[extra]>=1 ; python_version>'3'\n",
    );
    write(
        repo.path(),
        "rs/Cargo.toml",
        b"[dependencies]\nAsync_Stripe = \"1\"\npay = { package = \"openraft\", version = \"1\" }\n",
    );
    write(
        repo.path(),
        "web/package.json",
        br#"{"devDependencies": {"@Stripe/Stripe-JS": "1"}}"#,
    );
    let facts = facts_of(repo.path());
    let mut deps: Vec<(Ecosystem, &str, &str)> = facts
        .dependencies
        .iter()
        .map(|(e, p, n)| (*e, p.as_str(), n.as_str()))
        .collect();
    deps.sort();
    assert_eq!(
        deps,
        vec![
            (Ecosystem::Npm, "web/package.json", "@stripe/stripe-js"),
            (Ecosystem::Cargo, "rs/Cargo.toml", "async-stripe"),
            (Ecosystem::Cargo, "rs/Cargo.toml", "openraft"),
            (Ecosystem::Pip, "py/requirements-dev.txt", "ccxt"),
        ]
    );
}

#[cfg(unix)]
#[test]
fn symlink_not_followed() {
    let repo = tmp();
    let outside = tmp();
    write(outside.path(), "x.tla", b"");
    write(outside.path(), "package.json", PKG_STRIPE);
    std::os::unix::fs::symlink(outside.path(), repo.path().join("link")).unwrap();
    std::os::unix::fs::symlink(
        outside.path().join("package.json"),
        repo.path().join("package.json"),
    )
    .unwrap();
    let facts = facts_of(repo.path());
    assert!(facts.files.is_empty());
    assert_eq!(
        detect(&facts, &builtin_tier_rules()).tier,
        PolicyTier::Tier2
    );
}

/// A FIFO met by the walk is neither listed nor opened (`detect.rs` tests swap one in before
/// the open).
#[cfg(unix)]
#[test]
fn fifo_in_walk_is_skipped() {
    let repo = tmp();
    let fifo = repo.path().join("package.json");
    nix::unistd::mkfifo(&fifo, nix::sys::stat::Mode::S_IRWXU).unwrap();
    let facts = facts_of(repo.path());
    assert!(facts.files.is_empty());
    assert!(facts.skipped_content);
}

#[cfg(windows)]
#[test]
fn symlink_not_followed() {
    let repo = tmp();
    let outside = tmp();
    write(outside.path(), "x.tla", b"");
    write(outside.path(), "sub/package.json", PKG_STRIPE);
    junction::create(outside.path(), repo.path().join("link")).unwrap();
    let facts = facts_of(repo.path());
    assert!(facts.files.is_empty());
    assert_eq!(
        detect(&facts, &builtin_tier_rules()).tier,
        PolicyTier::Tier2
    );
}

#[test]
fn strictest_rule_wins_all_evidence_listed() {
    let repo = tmp();
    write(repo.path(), "mkdocs.yml", b"");
    write(repo.path(), "py/requirements-dev.txt", b"stripe\n");
    write(repo.path(), "spec/spec.tla", b"");
    let d = detect(&facts_of(repo.path()), &builtin_tier_rules());
    assert_eq!(d.tier, PolicyTier::Tier4);
    let ids: Vec<(&str, PolicyTier)> = d
        .evidence
        .iter()
        .map(|e| (e.rule_id.as_str(), e.tier))
        .collect();
    assert_eq!(
        ids,
        vec![
            ("builtin.protocol_core", PolicyTier::Tier4),
            ("builtin.payments_auth", PolicyTier::Tier3),
            ("builtin.static_site", PolicyTier::Tier0),
        ]
    );
    assert_eq!(d.evidence[0].path.as_deref(), Some("spec/spec.tla"));
    assert_eq!(d.evidence[0].signal, TierSignalKind::FileExtension);
    assert_eq!(
        d.evidence[1].path.as_deref(),
        Some("py/requirements-dev.txt")
    );
    assert_eq!(d.evidence[1].detail.as_deref(), Some("pip: stripe"));
    assert_eq!(d.evidence[1].signal, TierSignalKind::Dependency);
    assert_eq!(d.evidence[2].path.as_deref(), Some("mkdocs.yml"));
    assert_eq!(d.rules_version, "builtin-2");

    // requirements.txt is in static_site's `unless`: a Python project with MkDocs is not a site.
    let repo = tmp();
    write(repo.path(), "mkdocs.yml", b"");
    write(repo.path(), "requirements.txt", b"stripe\n");
    write(repo.path(), "spec.tla", b"");
    write(repo.path(), ".github/workflows/ci.yml", b"");
    let (tier, ids) = rule_ids(repo.path());
    assert_eq!(tier, PolicyTier::Tier4);
    assert_eq!(
        ids,
        [
            "builtin.protocol_core",
            "builtin.payments_auth",
            "builtin.ci"
        ]
    );
}

#[test]
fn every_matching_rule_contributes_evidence() {
    let repo = tmp();
    write(repo.path(), "site/mkdocs.yml", b"");
    write(repo.path(), "a.md", b"");
    write(repo.path(), ".github/workflows/ci.yml", b"");
    write(repo.path(), ".gitlab-ci.yml", b"");
    let (tier, ids) = rule_ids(repo.path());
    assert_eq!(tier, PolicyTier::Tier2);
    assert_eq!(
        ids,
        ["builtin.ci", "builtin.ci_gitlab", "builtin.static_site"]
    );
}

#[test]
fn no_rule_matched_suggests_2() {
    let repo = tmp();
    write(repo.path(), "main.rs", b"fn main() {}");
    let d = detect(&facts_of(repo.path()), &builtin_tier_rules());
    assert_eq!(d.tier, PolicyTier::Tier2);
    assert!(d.evidence.is_empty());
    assert!(!d.evidence_truncated);
    assert!(!d.listing_truncated);
}

#[test]
fn static_site_with_manifest_not_tier0() {
    for code in ["package.json", "src/lib.rs"] {
        let repo = tmp();
        write(repo.path(), "mkdocs.yml", b"");
        write(repo.path(), code, b"{}");
        assert_eq!(rule_ids(repo.path()), (PolicyTier::Tier2, vec![]), "{code}");
    }
    let repo = tmp();
    write(repo.path(), "mkdocs.yml", b"");
    write(repo.path(), "site/index.md", b"");
    let (tier, ids) = rule_ids(repo.path());
    assert_eq!(tier, PolicyTier::Tier0);
    assert!(ids.contains(&"builtin.static_site".to_string()));

    // A rule below tier 2 rests on what is absent; a truncated listing cannot show that.
    let cut = facts(&["mkdocs.yml", "site/index.md"], true);
    let d = detect(&cut, &builtin_tier_rules());
    assert_eq!(d.tier, PolicyTier::Tier2);
    assert!(d.evidence.is_empty());
}

fn table(json: &str) -> TierRules {
    serde_json::from_str(json).unwrap()
}

#[test]
fn unless_cancels_rule() {
    let rules = table(
        r#"{"version": 9, "skip_dirs": [], "rules": [{"id": "t.site", "tier": 0,
            "when": [{"signal": "file_name", "paths": ["mkdocs.yml"]}],
            "unless": [{"signal": "file_name", "paths": ["Dockerfile"]}],
            "message": {"en_us": "x", "zh_tw": "x"}}]}"#,
    );
    let both = facts(&["mkdocs.yml", "Dockerfile"], false);
    assert_eq!(detect(&both, &rules).tier, PolicyTier::Tier2);
    assert!(detect(&both, &rules).evidence.is_empty());
    let only = facts(&["mkdocs.yml"], false);
    assert_eq!(detect(&only, &rules).tier, PolicyTier::Tier0);
    assert_eq!(rules_version(&rules), "builtin-9");
}

/// Detection fills at most `MAX_TIER_EVIDENCE - 1` entries: one is left for the declaration.
#[test]
fn evidence_truncated_leaves_declaration_slot() {
    let rules = table(
        r#"{"version": 1, "skip_dirs": [], "rules": [
            {"id": "t.b", "tier": 4, "when": [{"signal": "dir_has_files", "dir": "d"}],
             "message": {"en_us": "x", "zh_tw": "x"}},
            {"id": "t.a", "tier": 3, "when": [{"signal": "file_name", "paths":
              ["f0","f1","f2","f3","f4","f5","f6","f7","f8","f9","f10","f11","f12","f13","f14",
               "f15","f16","f17","f18","f19","f20","f21","f22","f23","f24","f25","f26","f27",
               "f28","f29","f30","f31","f32"]}], "message": {"en_us": "x", "zh_tw": "x"}}]}"#,
    );
    let mut files: Vec<String> = (0..33).map(|i| format!("f{i}")).collect();
    files.push("d/x".to_string());
    let f = RepoFacts {
        files,
        ..facts(&[], false)
    };
    let d = detect(&f, &rules);
    assert_eq!(d.tier, PolicyTier::Tier4);
    assert_eq!(MAX_EVIDENCE, MAX_TIER_EVIDENCE - 1);
    assert_eq!(d.evidence.len(), MAX_EVIDENCE);
    assert!(d.evidence_truncated);
    assert_eq!(d.evidence[0].rule_id, "t.b");
    assert_eq!(d.evidence[0].signal, TierSignalKind::DirHasFiles);
    // Exactly `MAX_EVIDENCE` entries are not truncated.
    let f = RepoFacts {
        files: (0..MAX_EVIDENCE).map(|i| format!("f{i}")).collect(),
        ..facts(&[], false)
    };
    let d = detect(&f, &rules);
    assert_eq!(d.evidence.len(), MAX_EVIDENCE);
    assert!(!d.evidence_truncated);
}

#[test]
fn unknown_signal_or_field_rejected() {
    for bad in [
        r#"{"version": 1, "skip_dirs": [], "rules": [{"id": "a", "tier": 1, "when": [{"signal": "author_count"}], "message": {"en_us": "x", "zh_tw": "x"}}]}"#,
        r#"{"version": 1, "skip_dirs": [], "rules": [{"id": "a", "tier": 5, "when": [], "message": {"en_us": "x", "zh_tw": "x"}}]}"#,
        r#"{"version": 1, "skip_dirs": [], "rules": [{"id": "a", "tier": 1, "when": [{"signal": "only_docs", "extensions": ["md"], "x": 1}], "message": {"en_us": "x", "zh_tw": "x"}}]}"#,
        r#"{"version": 1, "skip_dirs": [], "rules": [{"id": "a", "tier": 1, "when": [{"signal": "only_docs"}], "message": {"en_us": "x", "zh_tw": "x"}}]}"#,
        r#"{"version": 1, "skip_dirs": [], "rules": [], "extra": 1}"#,
    ] {
        assert!(serde_json::from_str::<TierRules>(bad).is_err(), "{bad}");
    }
}

#[test]
fn cargo_line_scanner() {
    let rules = builtin_tier_rules();
    let repo = tmp();
    write(
        repo.path(),
        "Cargo.toml",
        b"[package]\nname = \"x\"\nraft = \"1\"\n\n[dependencies]\nopenraft = \"0.9\"\nserde = { version = \"1\", features = [\"raft\"] }\n\n[dependencies.raft]\nversion = \"0.7\"\n\n[features]\nopenraft = []\n",
    );
    let facts = facts_of(repo.path());
    let names: Vec<&str> = facts.dependencies.iter().map(|d| d.2.as_str()).collect();
    assert_eq!(names, ["openraft", "raft"]);
    assert_eq!(detect(&facts, &rules).tier, PolicyTier::Tier4);

    // Every dependency table form.
    let repo = tmp();
    write(
        repo.path(),
        "Cargo.toml",
        b"[workspace.dependencies]\nraft.workspace = true\n[target.'cfg(unix)'.dev-dependencies]\n\"openraft\" = \"1\"\n[build-dependencies.async_stripe]\nversion = \"1\"\n",
    );
    let facts = facts_of(repo.path());
    let mut names: Vec<&str> = facts.dependencies.iter().map(|d| d.2.as_str()).collect();
    names.sort();
    assert_eq!(names, ["async-stripe", "openraft", "raft"]);
}

#[test]
fn skip_dirs_not_listed() {
    let repo = tmp();
    write(repo.path(), "node_modules/stripe/package.json", PKG_STRIPE);
    write(repo.path(), "a/target/x.tla", b"");
    write(repo.path(), ".git/x.tla", b"");
    write(repo.path(), "README.md", b"");
    let facts = facts_of(repo.path());
    assert_eq!(facts.files, ["README.md"]);
    assert!(!facts.listing_truncated);
}

#[test]
fn rule_table_valid_and_versioned() {
    let rules = builtin_tier_rules();
    assert_eq!(rules.version, 2);
    assert_eq!(rules_version(&rules), "builtin-2");
    assert_eq!(rules.rules.len(), 6);
    let mut ids: Vec<&str> = rules.rules.iter().map(|r| r.id.as_str()).collect();
    ids.sort();
    ids.dedup();
    assert_eq!(ids.len(), rules.rules.len());
    for rule in &rules.rules {
        assert!(rule.id.starts_with("builtin.") && rule.id.len() <= 64);
        assert!(!rule.when.is_empty());
        assert!(!rule.message.en_us.trim().is_empty());
        assert!(!rule.message.zh_tw.trim().is_empty());
    }
    assert!(rules.rules.iter().all(|r| r.tier != PolicyTier::Tier1));
    assert_eq!(MAX_VISITED_ENTRIES, 50_000);
}
