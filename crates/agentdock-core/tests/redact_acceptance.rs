//! Fixed acceptance checklist for the header/credential rules (`docs/contracts/redaction-acceptance.md`).
//!
//! Section letters and numbers in the test names match the checklist: `a_*` names, `b01_*` ..
//! `b11_*` spellings, `c_*` invariants. Every secret below is the obvious fake `FAKEVAL9`.

use agentdock_core::redact::*;
use serde_json::json;

const FAKE: &str = "FAKEVAL9";

fn red() -> Redactor {
    Redactor::new(
        &["s3cr3t-value-123".into()],
        &["C:\\Users\\alice".into(), "/home/alice".into()],
    )
}

/// The invariants of section C for one input: the fake value is gone, the output fits, and
/// redacting the output changes nothing.
fn assert_clean(input: &str) -> String {
    let out = red().redact_text(input);
    assert!(
        !out.value.contains(FAKE),
        "leaked {FAKE}\n  input:  {input:?}\n  output: {:?}",
        out.value
    );
    assert!(out.value.chars().count() <= MAX_TEXT_CHARS);
    assert_eq!(
        red().redact_text(&out.value).value,
        out.value,
        "not idempotent for {input:?}"
    );
    out.value
}

fn assert_all_clean(cases: &[&str]) {
    for c in cases {
        assert_clean(c);
    }
}

// ---- A. Names -----------------------------------------------------------------------------

#[test]
fn a_names_in_every_case_and_separator_variant_text_and_json_key() {
    let bases = [
        "Authorization",
        "Proxy-Authorization",
        "Cookie",
        "Set-Cookie",
        "HTTP_AUTHORIZATION",
        "HTTP_PROXY_AUTHORIZATION",
        "HTTP_COOKIE",
    ];
    for base in bases {
        let mut variants = vec![
            base.to_string(),
            base.to_uppercase(),
            base.to_lowercase(),
            base.replace('-', "_"),
            base.replace('_', "-"),
        ];
        if !base.starts_with("HTTP_") {
            variants.push(format!("Http-{base}"));
        }
        variants.dedup();
        for name in variants {
            assert_clean(&format!("{name}: {FAKE}"));
            assert_clean(&format!("{name}={FAKE}"));
            for v in [json!(FAKE), json!([FAKE, "x"]), json!({"a": FAKE})] {
                let out = red().redact_json(&json!({ name.clone(): v }));
                assert!(
                    !out.value.to_string().contains(FAKE),
                    "json key {name}: {}",
                    out.value
                );
            }
        }
    }
}

#[test]
fn a_standalone_bearer_token() {
    assert_all_clean(&[
        "Bearer FAKEVAL9",
        "bearer   FAKEVAL9",
        "BEARER FAKEVAL9",
        "token is Bearer FAKEVAL9 ok",
        "\"Bearer FAKEVAL9\"",
    ]);
}

// ---- B. Spellings -------------------------------------------------------------------------

#[test]
fn b01_curl_header_arguments() {
    assert_all_clean(&[
        r#"curl -H "Authorization: Basic FAKEVAL9" https://example.test"#,
        r#"curl --header 'Cookie: sid=FAKEVAL9' https://example.test"#,
        r#"curl -H "Authorization: Bearer FAKEVAL9" -H "Accept: x" https://example.test"#,
        "curl -H 'Proxy-Authorization: Basic FAKEVAL9' url",
    ]);
}

#[test]
fn b02_http_raw_request_real_and_literal_escapes() {
    assert_all_clean(&[
        "GET / HTTP/1.1\r\nHost: x\r\nAuthorization: Basic FAKEVAL9\r\nAccept: */*\r\n\r\n",
        "GET / HTTP/1.1\nCookie: sid=FAKEVAL9\n",
        // literal (escaped) sequences directly in front of the name (B3 of review round 3)
        r"send: b'GET / HTTP/1.1\r\nAuthorization: Basic FAKEVAL9\r\n'",
        r#"{"raw":"GET / HTTP/1.1\r\nCookie: sid=FAKEVAL9\r\n"}"#,
        r#"{"raw":"x\nBearer FAKEVAL9FAKEVAL9"}"#,
        r"x\tAuthorization: Basic FAKEVAL9",
        r"x\rSet-Cookie: sid=FAKEVAL9",
        r"x\nBearer FAKEVAL9",
        r"x\\r\\nAuthorization: Basic FAKEVAL9",
    ]);
}

#[test]
fn b03_curl_verbose_lines() {
    assert_all_clean(&[
        "> GET / HTTP/1.1\n> Authorization: Basic FAKEVAL9\n> Accept: */*\n",
        "< HTTP/1.1 200 OK\n< Set-Cookie: sid=FAKEVAL9; Path=/; HttpOnly\n",
        "> Cookie: a=1; b=FAKEVAL9\n",
    ]);
}

#[test]
fn b04_yaml_toml_logfmt_and_name_equals_value() {
    assert_all_clean(&[
        "headers:\n  Authorization: Basic FAKEVAL9\n  Accept: x\n",
        "authorization: \"Basic FAKEVAL9\"",
        "cookie: 'sid=FAKEVAL9'",
        "Authorization = \"Basic FAKEVAL9\"",
        "[headers]\nauthorization = 'Bearer FAKEVAL9'",
        "level=info msg=req authorization=\"Basic FAKEVAL9\" status=200",
        "level=info cookie=sid=FAKEVAL9",
        "Authorization=Basic FAKEVAL9",
        "HTTP_COOKIE=sid=FAKEVAL9",
    ]);
}

#[test]
fn b05_go_map_formatting() {
    assert_all_clean(&[
        "map[Accept:[*/*] Authorization:[Basic FAKEVAL9] User-Agent:[x]]",
        "map[Cookie:[sid=FAKEVAL9 b=FAKEVAL9]]",
        "map[Authorization:[Basic FAKEVAL9] Cookie:[sid=FAKEVAL9]]",
        "Header: map[Set-Cookie:[sid=FAKEVAL9; Path=/]]",
    ]);
}

#[test]
fn b06_python_tuple_and_js_entries_text() {
    assert_all_clean(&[
        "[('Authorization', 'Basic FAKEVAL9')]",
        "[('Accept', '*/*'), ('Cookie', 'sid=FAKEVAL9')]",
        "(\"Proxy-Authorization\", \"Basic FAKEVAL9\")",
        r#"[["Authorization","Basic FAKEVAL9"]]"#,
        r#"Object.entries -> [ [ 'Cookie', 'sid=FAKEVAL9' ] ]"#,
        "{'set-cookie': ['sid=FAKEVAL9']}",
    ]);
}

#[test]
fn b07_php_and_ruby_fat_arrow() {
    assert_all_clean(&[
        "'Authorization' => 'Basic FAKEVAL9'",
        "\"Cookie\" => \"sid=FAKEVAL9\"",
        "$headers = ['Authorization' => 'Bearer FAKEVAL9', 'Accept' => 'x'];",
        "{ \"Set-Cookie\" => \"sid=FAKEVAL9\" }",
        "{ :authorization => 'Basic FAKEVAL9' }",
        "{ authorization: 'Basic FAKEVAL9' }",
    ]);
}

#[test]
fn b08_powershell_env() {
    assert_all_clean(&[
        "$env:HTTP_AUTHORIZATION = \"Basic FAKEVAL9\"",
        "$env:HTTP_COOKIE='sid=FAKEVAL9'",
        "$env:HTTP_PROXY_AUTHORIZATION=\"Basic FAKEVAL9\"",
        "PS> $env:HTTP_AUTHORIZATION=Basic FAKEVAL9",
    ]);
}

#[test]
fn b09_json_key_text_with_nested_escapes_and_odd_value_starts() {
    assert_all_clean(&[
        r#"{"Authorization":"Basic FAKEVAL9"}"#,
        r#"{\"Authorization\":\"Basic FAKEVAL9\"}"#,
        r#"{\\\"Authorization\\\":\\\"Basic FAKEVAL9\\\"}"#,
        r#"{\\\\\"Cookie\\\\\":\\\\\"sid=FAKEVAL9\\\\\"}"#,
        // value starting with a space or with an escaped quote (N1)
        r#"{"Authorization": " Basic FAKEVAL9"}"#,
        r#"{"Authorization": "\"Basic FAKEVAL9\""}"#,
        r#"{"Authorization":"  \"Basic FAKEVAL9\""}"#,
        r#"{"Cookie": "\\\"sid=FAKEVAL9\\\""}"#,
        r#"{ "Authorization" : "Basic FAKEVAL9" , "x" : 1 }"#,
    ]);
    // The same through the JSON tree.
    let v = json!({"a": {"Authorization": " Basic FAKEVAL9", "Cookie": "\"sid=FAKEVAL9\""}});
    assert!(!red().redact_json(&v).value.to_string().contains(FAKE));
}

#[test]
fn b10_arrays_and_objects_under_a_header_key_every_element() {
    // Text form: nested and multi-line arrays, every element (N2).
    assert_all_clean(&[
        r#""Cookie": [["sid","FAKEVAL9"],["csrf","FAKEVAL9"]]"#,
        r#""Cookie": [["sid","FAKEVAL9"], ["csrf","FAKEVAL9"], ["x","FAKEVAL9"]]"#,
        "Cookie: [\n  [\"sid\", \"FAKEVAL9\"],\n  [\"csrf\", \"FAKEVAL9\"]\n]",
        "{'set-cookie': [\n  'a=FAKEVAL9',\n  'b=FAKEVAL9'\n]}",
        r#""Set-Cookie": ["a=FAKEVAL9", "b=FAKEVAL9", "c=FAKEVAL9"]"#,
        "map[Cookie:[a=FAKEVAL9 b=FAKEVAL9]]",
    ]);
    // JSON tree: every element, whatever the container.
    let v = json!({
        "Cookie": [["sid", FAKE], ["csrf", FAKE]],
        "set-cookie": [FAKE, FAKE, FAKE],
        "Authorization": {"scheme": "Basic", "credentials": FAKE},
        "ok": "kept"
    });
    let out = red().redact_json(&v);
    assert!(!out.value.to_string().contains(FAKE));
    assert_eq!(out.value["ok"], json!("kept"));
    assert_eq!(out.value["Cookie"], json!("[REDACTED:auth_header]"));
}

#[test]
fn b11_name_value_object_and_pair_array_in_the_json_tree() {
    let v = json!({"headers": [{"name": "Authorization", "value": "Basic FAKEVAL9"}]});
    let out = red().redact_json(&v);
    assert_eq!(
        out.value,
        json!({"headers": [{"name": "Authorization", "value": "[REDACTED:auth_header]"}]})
    );
    assert!(out.applied.contains(&RedactionRule::AuthHeader));

    let v = json!({"headers": [["Authorization", "Basic FAKEVAL9"], ["Accept", "*/*"]]});
    assert_eq!(
        red().redact_json(&v).value,
        json!({"headers": [["Authorization", "[REDACTED:auth_header]"], ["Accept", "*/*"]]})
    );

    // Case-insensitive `name`/`value` keys and header names; `Cookie` value that is an array.
    let v = json!([{"Name": "cookie", "Value": ["sid=FAKEVAL9", "b=FAKEVAL9"]}]);
    assert!(!red().redact_json(&v).value.to_string().contains(FAKE));

    // A non-auth header is out of scope for this module (documented): it is left as is.
    let v = json!({"name": "X-Api-Key", "value": "kept-by-this-module"});
    assert_eq!(red().redact_json(&v).value, v);
}

// ---- C. Invariants ------------------------------------------------------------------------

#[test]
fn c_output_never_exceeds_the_limit_for_hostile_long_inputs() {
    for text in [
        "a".repeat(1_000_000),
        "Authorization: ".repeat(60_000),
        "C:\\Users\\alice\\".repeat(60_000),
        "/home/alice ".repeat(100_000),
        "Bearer FAKEVAL9 ".repeat(100_000),
        "[".repeat(300_000),
        "\u{1F600}".repeat(200_000),
    ] {
        let out = red().redact_text(&text);
        assert!(out.value.chars().count() <= MAX_TEXT_CHARS);
        assert_eq!(red().redact_text(&out.value).value, out.value);
    }
}

#[test]
fn c_concatenated_home_paths_converge_in_few_passes_for_any_length() {
    // B2 of review round 3: the second path used to be consumed as the first one's tail.
    for n in [2usize, 3, 12, 50, 400] {
        for unit in [
            "C:\\Users\\alice",
            "C:\\Users\\alice\\x ",
            "/home/alice",
            "/home/alice ",
            "c:/users/ALICE/",
        ] {
            let text = format!("see {}", unit.repeat(n));
            let (out, passes) = red().redact_text_counting(&text);
            assert!(passes <= 3, "unit {unit:?} n={n}: {passes} passes");
            assert_eq!(
                red().redact_text(&out.value).value,
                out.value,
                "unit {unit:?} n={n}"
            );
        }
    }
    let (out, _) = red().redact_text_counting("see C:\\Users\\aliceC:\\Users\\alice\\x");
    assert_eq!(red().redact_text(&out.value).value, out.value);
    assert_eq!(
        red()
            .redact_text("C:\\Users\\alice /home/alice C:\\Users\\alice")
            .value,
        "~ ~ ~"
    );
}

#[test]
fn c_home_path_and_bearer_combinations_are_stable() {
    // B1 of review round 3: the `~` of a generalized path is a legal Bearer token character.
    let cases = [
        "Bearer C:/Users/alice/abcdefgh",
        "Use Bearer c:\\users\\alice/token-file now",
        "Bearer /home/alice/abcdefgh",
        "Bearer ~/abcdefgh",
        "Bearer C:\\Users\\alice\\abcdefgh",
        "Authorization: C:\\Users\\alice\\x",
        "Cookie: /home/alice/FAKEVAL9",
    ];
    for c in cases {
        let once = red().redact_text(c).value;
        assert_eq!(red().redact_text(&once).value, once, "case {c:?}");
    }
    assert_eq!(
        red().redact_text("Bearer C:/Users/alice/abcdefgh").value,
        "Bearer [REDACTED:auth_header]"
    );
}

// ---- C. Fuzz: idempotence and no-leak over at least 200,000 short strings ----------------

struct Rng(u64);
impl Rng {
    /// Fixed seed per test; `REDACT_FUZZ_SEED=<n>` xors another seed in for ad-hoc exploration.
    fn seeded(base: u64) -> Self {
        let extra = std::env::var("REDACT_FUZZ_SEED")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(0);
        Rng(base ^ extra.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1)
    }

    fn next(&mut self) -> u64 {
        // xorshift64*
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    fn pick<'a>(&mut self, items: &[&'a str]) -> &'a str {
        items[(self.next() % items.len() as u64) as usize]
    }
}

const JUNK: &[&str] = &[
    "",
    " ",
    "  ",
    "\n",
    "\r\n",
    "\t",
    "\\n",
    "\\r\\n",
    "\\t",
    "\"",
    "'",
    "\\\"",
    "\\\\\"",
    "[",
    "]",
    "[[",
    "]]",
    ",",
    ":",
    "=",
    "=>",
    "~",
    "/",
    "\\",
    "x",
    "9",
    "-",
    "_",
    ".",
    "}",
    "{",
    "Bearer ",
    "bearer\t",
    "C:\\Users\\alice",
    "c:/users/Alice",
    "C:\\\\Users\\\\alice",
    "/home/alice",
    "/mnt/c/Users/alice",
    "/c/Users/alice",
    "file:///home/alice",
    "/mnt/home/alice",
    "alice",
    "s3cr3t-value-123",
    "sk-test-FAKEFAKEFAKEFAKEFAKE",
    "ghp_000000000000000000000000000000000000",
    "[REDACTED:auth_header]",
    "[REDACTED:api_key]",
    "-----BEGIN PRIVATE KEY-----",
    "-----END PRIVATE KEY-----",
    "Authorization",
    "Cookie",
    "Set-Cookie",
    "HTTP_COOKIE",
    "authorization: ",
    "Cookie: ",
    "\"Authorization\":",
    "…[truncated 5 chars]",
    "abcdefgh",
    "測試",
    "😀",
];

const HEADER_TEMPLATES: &[&str] = &[
    "Authorization: Basic FAKEVAL9",
    "Authorization: Bearer FAKEVAL9",
    "cookie: sid=FAKEVAL9",
    "Set-Cookie: sid=FAKEVAL9; Path=/",
    "Proxy-Authorization: Basic FAKEVAL9",
    "HTTP_AUTHORIZATION=Basic FAKEVAL9",
    "$env:HTTP_COOKIE='sid=FAKEVAL9'",
    "\"Authorization\":\"Basic FAKEVAL9\"",
    "\\\"Authorization\\\":\\\"Basic FAKEVAL9\\\"",
    "{'Cookie': 'sid=FAKEVAL9'}",
    "('Authorization', 'Basic FAKEVAL9')",
    "'Authorization' => 'Basic FAKEVAL9'",
    "map[Authorization:[Basic FAKEVAL9]]",
    "\"Cookie\": [[\"sid\",\"FAKEVAL9\"],[\"b\",\"FAKEVAL9\"]]",
    "\"Authorization\": \" Basic FAKEVAL9\"",
    "Bearer FAKEVAL9",
    "authorization=\"Basic FAKEVAL9\"",
];

fn junk(rng: &mut Rng, max_parts: u64) -> String {
    let n = rng.next() % (max_parts + 1);
    (0..n).map(|_| rng.pick(JUNK)).collect()
}

/// Junk without a second `Bearer` keyword: a `Bearer` token that itself contains the word
/// `Bearer` (`bearer x/Bearer FAKE`) is one token for the rule, which is out of the checklist.
fn junk_without_bearer(rng: &mut Rng, max_parts: u64) -> String {
    loop {
        let j = junk(rng, max_parts);
        if !j.to_ascii_lowercase().contains("bearer") {
            return j;
        }
    }
}

#[test]
fn c_fuzz_idempotent_and_bounded_over_200k_short_strings() {
    let r = red();
    let mut rng = Rng::seeded(0x9E37_79B9_7F4A_7C15);
    for i in 0..200_000u32 {
        let input = junk(&mut rng, 10);
        let out = r.redact_text(&input);
        assert!(out.value.chars().count() <= MAX_TEXT_CHARS);
        let again = r.redact_text(&out.value);
        assert_eq!(again.value, out.value, "case {i}: {input:?}");
        assert!(again.applied.is_empty(), "case {i}: {input:?}");
    }
}

#[test]
fn c_fuzz_header_spellings_never_leak_in_any_context_over_100k_strings() {
    let r = red();
    let mut rng = Rng::seeded(0xD1B5_4A32_D192_ED03);
    for i in 0..100_000u32 {
        // Junk before, one known header spelling carrying the fake value, junk after.
        // A header name glued to a preceding word character (`xAuthorization`) is a different
        // name, so such a prefix gets a space.
        let mut before = junk_without_bearer(&mut rng, 4);
        if before
            .chars()
            .last()
            .is_some_and(|c| c.is_alphanumeric() || c == '_')
        {
            before.push(' ');
        }
        let input = format!(
            "{before}{}{}",
            rng.pick(HEADER_TEMPLATES),
            junk(&mut rng, 4)
        );
        let out = r.redact_text(&input);
        assert!(
            !out.value.contains(FAKE),
            "case {i} leaked\n  input:  {input:?}\n  output: {:?}",
            out.value
        );
        assert_eq!(
            r.redact_text(&out.value).value,
            out.value,
            "case {i}: {input:?}"
        );
    }
}

#[test]
fn c_fuzz_json_trees_are_idempotent() {
    let r = red();
    let mut rng = Rng::seeded(0x1234_5678_9ABC_DEF1);
    for i in 0..20_000u32 {
        let v = json!({
            junk(&mut rng, 2): junk(&mut rng, 6),
            "headers": [{"name": junk(&mut rng, 1) + rng.pick(&["Authorization", "Cookie", "x"]), "value": junk(&mut rng, 4)}],
            "pairs": [[rng.pick(&["Authorization", "cookie", "y"]), junk(&mut rng, 4)]],
        });
        let once = r.redact_json(&v);
        let twice = r.redact_json(&once.value);
        assert_eq!(twice.value, once.value, "case {i}: {v}");
    }
}
