//! Fixed acceptance checklist for the header/credential rules (`docs/contracts/redaction-acceptance.md`).
//!
//! Section letters and numbers in the test names match the checklist: `a_*` names, `b01_*` ..
//! `b11_*` spellings, `c_*` invariants. Every secret below is the obvious fake `FAKEVAL9`.

use std::collections::BTreeMap;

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

struct SecretShapeFixture {
    name: &'static str,
    input: String,
    forbidden: &'static str,
    rule: RedactionRule,
    marker: &'static str,
}

#[test]
fn named_secret_shape_fixtures_prove_each_rule_fired() {
    let ghp = format!("ghp_{}", "0".repeat(36));
    let pat = format!("github_pat_{}", "A1b2C3d4E5".repeat(4));
    let fixtures = [
        SecretShapeFixture {
            name: "api_key/sk",
            input: "key sk-ant-api03-Ab1Ab1Ab1Ab1Ab1Ab1Ab1Ab1".into(),
            forbidden: "sk-ant-api03-Ab1Ab1Ab1Ab1Ab1Ab1Ab1Ab1",
            rule: RedactionRule::ApiKey,
            marker: "[REDACTED:api_key]",
        },
        SecretShapeFixture {
            name: "github_token/ghp",
            input: format!("token {ghp} end"),
            forbidden: "ghp_000000000000000000000000000000000000",
            rule: RedactionRule::GithubToken,
            marker: "[REDACTED:github_token]",
        },
        SecretShapeFixture {
            name: "github_token/pat",
            input: format!("token {pat} end"),
            forbidden: "github_pat_A1b2C3d4E5A1b2C3d4E5",
            rule: RedactionRule::GithubToken,
            marker: "[REDACTED:github_token]",
        },
        SecretShapeFixture {
            name: "auth_header/authorization",
            input: "Authorization: Basic FAKEVAL9".into(),
            forbidden: FAKE,
            rule: RedactionRule::AuthHeader,
            marker: "[REDACTED:auth_header]",
        },
        SecretShapeFixture {
            name: "auth_header/cookie",
            input: "Cookie: sid=FAKEVAL9; Path=/".into(),
            forbidden: FAKE,
            rule: RedactionRule::AuthHeader,
            marker: "[REDACTED:auth_header]",
        },
        SecretShapeFixture {
            name: "auth_header/bearer",
            input: "Bearer FAKEVAL9".into(),
            forbidden: FAKE,
            rule: RedactionRule::AuthHeader,
            marker: "[REDACTED:auth_header]",
        },
        SecretShapeFixture {
            name: "private_key/block",
            input: "-----BEGIN PRIVATE KEY-----\nFAKEVAL9\n-----END PRIVATE KEY-----".into(),
            forbidden: FAKE,
            rule: RedactionRule::PrivateKey,
            marker: "[REDACTED:private_key]",
        },
        SecretShapeFixture {
            name: "known_secret/configured",
            input: "configured s3cr3t-value-123 here".into(),
            forbidden: "s3cr3t-value-123",
            rule: RedactionRule::KnownSecret,
            marker: "[REDACTED:known_secret]",
        },
        SecretShapeFixture {
            name: "home_path/windows",
            input: "open C:\\Users\\alice\\secret.txt".into(),
            forbidden: "C:\\Users\\alice",
            rule: RedactionRule::HomePath,
            marker: "~\\secret.txt",
        },
        SecretShapeFixture {
            name: "home_path/unix",
            input: "open /home/alice/secret.txt".into(),
            forbidden: "/home/alice",
            rule: RedactionRule::HomePath,
            marker: "~/secret.txt",
        },
    ];

    let mut exercised: BTreeMap<&'static str, usize> = BTreeMap::new();
    for fixture in &fixtures {
        assert!(
            fixture.input.contains(fixture.forbidden),
            "{} precondition did not contain its forbidden shape",
            fixture.name
        );
        let out = red().redact_text(&fixture.input);
        assert!(
            !out.value.contains(fixture.forbidden),
            "{} leaked forbidden shape: {:?}",
            fixture.name,
            out.value
        );
        assert!(
            out.applied.contains(&fixture.rule),
            "{} did not report {:?}; applied={:?} output={:?}",
            fixture.name,
            fixture.rule,
            out.applied,
            out.value
        );
        assert!(
            out.value.contains(fixture.marker),
            "{} missing marker {:?} in {:?}",
            fixture.name,
            fixture.marker,
            out.value
        );
        let again = red().redact_text(&out.value);
        assert_eq!(again.value, out.value, "{} not idempotent", fixture.name);
        assert!(
            again.applied.is_empty(),
            "{} second pass reported {:?}",
            fixture.name,
            again.applied
        );
        *exercised.entry(fixture.rule.as_str()).or_default() += 1;
    }

    for rule in [
        RedactionRule::ApiKey,
        RedactionRule::GithubToken,
        RedactionRule::AuthHeader,
        RedactionRule::PrivateKey,
        RedactionRule::KnownSecret,
        RedactionRule::HomePath,
    ] {
        assert!(
            exercised.get(rule.as_str()).copied().unwrap_or_default() > 0,
            "rule {} was not exercised; exercised={exercised:?}",
            rule.as_str()
        );
    }
    assert_eq!(exercised.values().sum::<usize>(), fixtures.len());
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

/// `{V}` is replaced by a value from the matching value list; every value list entry carries the
/// fake secret. Bare forms take any value, quoted forms take values without quotes or backslashes.
const BARE_FORMS: &[&str] = &[
    "Authorization: {V}",
    "cookie: {V}",
    "Set-Cookie: {V}; Path=/",
    "Proxy-Authorization: {V}",
    "HTTP_AUTHORIZATION={V}",
    "HTTP_COOKIE={V}",
    "$env:HTTP_COOKIE={V}",
    "cookie={V}",
    "> Authorization: {V}",
    "x\\r\\nAuthorization: {V}",
    // value starting with a backslash and `[` (round 6, B-2)
    "Cookie: \\[x {V}",
    "authorization=\\[{V}",
    "Cookie: \\\\[{V}",
    // PHP/Ruby fat arrow with a bare value (round 6, B-3)
    "Cookie => {V}",
];
const QUOTED_FORMS: &[&str] = &[
    "\"Authorization\":\"{V}\"",
    "{\\\"Cookie\\\":\\\"{V}\\\"}",
    "{'Cookie': '{V}'}",
    "('Authorization', '{V}')",
    "curl -H \"Authorization: {V}\" https://x.test",
    "curl -H 'Cookie: {V}' https://x.test",
    "\"Authorization\": \" {V}\"",
    "'Authorization' => '{V}'",
];
const BEARER_FORMS: &[&str] = &[
    "Bearer {V}",
    "bearer\t{V}",
    "x\\nBearer {V}",
    "\"Bearer {V}\"",
];
const ARRAY_FORMS: &[&str] = &[
    "\"Cookie\": [{V}]",
    "Cookie: [{V}]",
    "{'set-cookie': [{V}]}",
    "map[Cookie:[{V}]]",
    "\"Set-Cookie\":[ {V} ]",
    "Cookie: [\n{V}\n]",
    // PHP/Ruby fat arrow with an array, also over several lines (round 6, B-3)
    "'Cookie' => [{V}]",
    "'Cookie' => [\n {V},\n]",
    "\"Set-Cookie\" => [\n  {V}\n]",
    // two headers on one line, the second one a multi-line array (round 6, B-1)
    "{\"Cookie\": [\"a\"], \"Set-Cookie\": [\n  {V}\n]}",
    "Cookie: [a] Set-Cookie: [\n{V}\n]",
    // junk between two headers on one line (round 7); `{J}` is filled in by `header_case`
    "Cookie: [a]{J} Set-Cookie: [\n{V}\n]",
    "{\"Cookie\": [\"a\"{J}], \"Set-Cookie\": [\n  {V}\n]}",
    "Authorization: x{J} Cookie: [\n{V}\n]",
    "'Cookie' => [a]{J} 'Set-Cookie' => [\n{V}\n]",
    // CRLF and lone CR line breaks, string elements with a real line break (round 8)
    "Cookie: [\r\n{V}\r\n]",
    "Cookie: [\r{V}\r]",
    "'Cookie' => ['a\n]',\n{V}]",
    "\"Cookie\" => [\"a\n]\",\n{V}]",
    "{'Cookie': ['''a\n]''',\n{V}]}",
    "Cookie: [\"a\r\n]\",\r\n{V}]",
    // object values, also over several lines
    "Cookie: {\"k\": \"v\",\n \"w\": [{V}]\n}",
];

const BARE_VALUES: &[&str] = &[
    "FAKEVAL9",
    "Basic FAKEVAL9",
    "s3cr3t-value-123; csrf=FAKEVAL9",
    "s3cr3t-value-123 FAKEVAL9",
    "s3cr3t-value-123FAKEVAL9",
    "-----BEGIN PRIVATE KEY-----\nx\n-----END PRIVATE KEY----- FAKEVAL9",
    "-----BEGIN PRIVATE KEY-----FAKEVAL9",
    "a]b FAKEVAL9",
    "[x] FAKEVAL9",
    "[[a],[b]] FAKEVAL9",
    "[REDACTED:known_secret] FAKEVAL9",
    "[REDACTED:private_key]FAKEVAL9",
];
const QUOTED_VALUES: &[&str] = &[
    "FAKEVAL9",
    "Basic FAKEVAL9",
    "s3cr3t-value-123 FAKEVAL9",
    "s3cr3t-value-123FAKEVAL9",
    "a]b FAKEVAL9",
    " FAKEVAL9",
    "[x] FAKEVAL9",
];
const TOKEN_VALUES: &[&str] = &[
    "FAKEVAL9",
    "s3cr3t-value-123FAKEVAL9",
    "my-Bearer FAKEVAL9",
    "x/Bearer FAKEVAL9",
    "a.b-bearer  FAKEVAL9",
    "x/Bearer y/Bearer FAKEVAL9",
];
const ARRAY_CONTENTS: &[&str] = &[
    "\"a]b\", \"FAKEVAL9\"",
    "{\"a\":[\"x\"]}, {\"v\":\"FAKEVAL9\"}",
    "[\"sid\",\"FAKEVAL9\"],[\"c\",\"FAKEVAL9\"]",
    "[[\"a\"],[\"b\",[\"FAKEVAL9\"]]]",
    "\"s3cr3t-value-123\", \"FAKEVAL9\"",
    "'a]b', 'FAKEVAL9'",
    "\\\"a]b\\\", \\\"FAKEVAL9\\\"",
    "\"x\" , [\"FAKEVAL9\"]",
    "\"a\\\"]b\", \"FAKEVAL9\"",
    "'''a'x]''',\n'FAKEVAL9'",
    "\"\"\"a\"x]\"\"\",\n\"FAKEVAL9\"",
    "'''a'''', 'x]',\n'FAKEVAL9'",
    "\"\"\"a\"\"\"\", \"x]\",\n\"FAKEVAL9\"",
];

fn header_case(rng: &mut Rng) -> String {
    let (forms, values) = match rng.next() % 4 {
        0 => (BARE_FORMS, BARE_VALUES),
        1 => (QUOTED_FORMS, QUOTED_VALUES),
        2 => (BEARER_FORMS, TOKEN_VALUES),
        _ => (ARRAY_FORMS, ARRAY_CONTENTS),
    };
    let form = rng.pick(forms).replace("{V}", rng.pick(values));
    if form.contains("{J}") {
        let j = junk(rng, 3);
        return form.replace("{J}", &j);
    }
    form
}

fn junk(rng: &mut Rng, max_parts: u64) -> String {
    let n = rng.next() % (max_parts + 1);
    (0..n).map(|_| rng.pick(JUNK)).collect()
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
        // Junk before, one header spelling whose value varies (and always carries the fake
        // secret), junk after. A header name glued to a preceding word character (`xAuthorization`)
        // is a different name, so such a prefix gets a space.
        // (No private key BEGIN in the junk before: it would pair with the END inside the form's
        // value and swallow the form's own header name, which is the private key rule working.)
        let mut before = loop {
            let j = junk(&mut rng, 4);
            if !j.contains("BEGIN") {
                break j;
            }
        };
        if before
            .chars()
            .last()
            .is_some_and(|c| c.is_alphanumeric() || c == '_')
        {
            before.push(' ');
        }
        let input = format!("{before}{}{}", header_case(&mut rng), junk(&mut rng, 4));
        let out = r.redact_text(&input);
        assert!(
            !out.value.contains(FAKE),
            "case {i} leaked\n  input:  {input:?}\n  output: {:?}",
            out.value
        );
        assert!(out.value.chars().count() <= MAX_TEXT_CHARS);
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

// ---- Regression tests for review round 4 (each input is a reproduction from the review) ----

#[test]
fn r4_b1_known_secret_or_private_key_at_value_start_does_not_hide_the_rest() {
    assert_all_clean(&[
        "Cookie: s3cr3t-value-123; csrf=FAKEVAL9",
        "Authorization: s3cr3t-value-123 FAKEVAL9",
        "curl -H \"Authorization: s3cr3t-value-123 FAKEVAL9\" https://x.test",
        r#"{"Authorization":"s3cr3t-value-123 FAKEVAL9"}"#,
        "Bearer s3cr3t-value-123FAKEVAL9",
        "Authorization: -----BEGIN PRIVATE KEY-----\nabc\n-----END PRIVATE KEY----- FAKEVAL9",
        "Cookie: -----BEGIN PRIVATE KEY-----FAKEVAL9",
        // markers typed by the input itself are not special
        "Cookie: [REDACTED:known_secret] FAKEVAL9",
        "Authorization: [REDACTED:private_key] FAKEVAL9",
    ]);
}

#[test]
fn r4_b2_bearer_token_containing_bearer_does_not_hide_the_next_token() {
    assert_all_clean(&[
        "bearer x/Bearer FAKEVAL9",
        "Bearer my-Bearer FAKEVAL9",
        "Bearer a/Bearer b-bearer FAKEVAL9",
        "bearer\tabcdefgh/c/Users/alice/Bearer FAKEVAL9HTTP_COOKIEC:\\Users\\alice",
    ]);
    // Ordinary words after `bearer` are still left alone (the 8-character minimum).
    assert_eq!(
        red().redact_text("the bearer of bad news").value,
        "the bearer of bad news"
    );
}

#[test]
fn r4_b3_arrays_are_redacted_through_the_matching_bracket() {
    assert_all_clean(&[
        r#""Cookie": ["a]b", "FAKEVAL9"]"#,
        r#""Cookie": [{"a":["x"]}, {"v":"FAKEVAL9"}]"#,
        "Cookie: [x] FAKEVAL9",
        "Cookie: [[a],[b]] FAKEVAL9",
        r#"Cookie: [\"a]b\", \"FAKEVAL9\"]"#,
        "Cookie: [\n  [\"a\"],\n  [\"b\", \"FAKEVAL9\"]\n] FAKEVAL9",
        "Cookie: [unterminated FAKEVAL9",
    ]);
    // `]]` does not eat the next line, and a line break ends the text a `]` extends over.
    let out = red().redact_text("map[Cookie:[a]]\nnext log line FAKEVAL9");
    assert_eq!(
        out.value,
        "map[Cookie:[REDACTED:auth_header]\nnext log line FAKEVAL9"
    );
}

#[test]
fn r4_b4_known_secret_that_is_part_of_a_marker_converges() {
    for secret in [
        "REDACTED",
        "known_secret",
        "auth_header",
        "REDACTED:",
        "[REDACTED",
        "truncated",
        "chars]",
    ] {
        let r = Redactor::new(&[secret.to_string()], &[]);
        let input = format!("x {secret} y Cookie: z {secret} [REDACTED:known_secret]");
        let (out, passes) = r.redact_text_counting(&input);
        assert!(passes <= 3, "{secret}: {passes} passes");
        assert!(out.value.chars().count() < 200, "{secret}: {}", out.value);
        assert_eq!(r.redact_text(&out.value).value, out.value, "{secret}");
        assert!(r.redact_text(&out.value).applied.is_empty(), "{secret}");
    }
    let r = Redactor::new(&["REDACTED".into()], &[]);
    assert_eq!(
        r.redact_text("x REDACTED y").value,
        "x [REDACTED:known_secret] y"
    );
}

#[test]
fn r4_rerunning_redact_json_and_home_tilde_report_no_rules() {
    let v = json!({
        "headers": [{"name": "Authorization", "value": "Basic FAKEVAL9"}, ["Cookie", "sid=FAKEVAL9"]],
        "Cookie": ["a", "b"],
        "deep": nested(140),
    });
    let once = red().redact_json(&v);
    let twice = red().redact_json(&once.value);
    assert_eq!(twice.value, once.value);
    assert!(twice.applied.is_empty(), "{:?}", twice.applied);

    let tilde = Redactor::new(&[], &["~".into()]);
    let out = tilde.redact_text("a ~ b ~/x");
    assert_eq!(out.value, "a ~ b ~/x");
    assert!(out.applied.is_empty());
}

// ---- Regression tests for review round 6 (inputs from the review) ----

#[test]
fn r6_b1_second_header_array_on_the_same_line_keeps_tracking_its_strings() {
    assert_all_clean(&[
        "{\"Cookie\": [\"a\"], \"Set-Cookie\": [\n  \"x]y\",\n  \"FAKEVAL9\"\n]}",
        "{\"Cookie\": [\"a\"], \"Set-Cookie\": [\n  \"x]y\",\n  [\"z]\", \"FAKEVAL9\"]\n]}",
        "Cookie: [a] Set-Cookie: [\n'p]q',\n'FAKEVAL9'\n]",
        // three headers on one line
        "Cookie: [a] Cookie: [b] Set-Cookie: [\n\"]\", FAKEVAL9\n]",
    ]);
}

#[test]
fn r6_b2_value_starting_with_backslash_and_bracket_is_redacted() {
    assert_all_clean(&[
        r"Cookie: \[x FAKEVAL9",
        r"authorization=\[FAKEVAL9",
        r"Cookie: \\[FAKEVAL9",
        r#"{"Cookie": "\[FAKEVAL9"}"#,
    ]);
}

#[test]
fn r6_b3_fat_arrow_with_array_values_including_multiline() {
    assert_all_clean(&[
        "'Cookie' => [\n 'FAKEVAL9',\n]",
        "\"Set-Cookie\" => [\n  \"a]b\",\n  \"FAKEVAL9\"\n]",
        "$h = ['Cookie' => ['FAKEVAL9'], 'Accept' => 'x'];",
        "{ 'Authorization' => [ 'Basic FAKEVAL9' ] }",
        "Cookie => FAKEVAL9",
        "Cookie=>FAKEVAL9",
    ]);
}

// ---- Regression tests for review round 7 (header values are found by a linear scanner) ----

#[test]
fn r7_junk_between_two_headers_on_one_line_never_hides_the_second_array() {
    assert_all_clean(&[
        "Cookie: [a]\"x Set-Cookie: [\n  \"y]\", FAKEVAL9\n]",
        "Cookie: [a]' Set-Cookie: [\n  'y]', FAKEVAL9\n]",
        "Cookie: [a]\\\" Set-Cookie: [\n\"]\", FAKEVAL9\n]",
        "{\"Cookie\": [\"a\"], \"x\": \"q, \"Set-Cookie\": [\n  \"]\", FAKEVAL9\n]}",
        "Authorization: x [ Cookie: [\n\"]\", FAKEVAL9\n]",
    ]);
}

#[test]
fn r7_fat_arrow_converges_in_two_passes_and_keeps_the_separator() {
    let r = red();
    for input in [
        "Authorization => FAKEVAL9",
        "'Cookie' => 'FAKEVAL9'",
        "Cookie=>FAKEVAL9",
        "authorization =>FAKEVAL9",
    ] {
        let (out, passes) = r.redact_text_counting(input);
        assert!(passes <= 2, "{input:?}: {passes} passes");
        assert!(out.value.contains("=>"), "{input:?} -> {:?}", out.value);
        assert!(!out.value.contains(FAKE));
        assert_eq!(r.redact_text(&out.value).value, out.value);
    }
}

#[test]
fn r7_object_value_is_redacted_through_its_closing_brace_over_lines() {
    let r = red();
    let input = "Cookie: {\"k\": \"}\",\n \"w\": \"FAKEVAL9\"\n} tail FAKEVAL9\nnext line";
    let out = r.redact_text(input).value;
    assert_eq!(out, "Cookie: [REDACTED:auth_header]\nnext line");
    assert_eq!(r.redact_text(&out).value, out);
}

#[test]
fn r7_output_format_is_name_separator_marker() {
    let r = red();
    assert_eq!(
        r.redact_text("Authorization: Basic FAKEVAL9 trailing")
            .value,
        "Authorization: [REDACTED:auth_header]"
    );
    assert_eq!(
        r.redact_text("{\"Cookie\": [\"a\", \"FAKEVAL9\"]} more")
            .value,
        "{\"Cookie\": [REDACTED:auth_header]"
    );
    assert_eq!(
        r.redact_text("Cookie:\nFAKEVAL9").value,
        "Cookie:\nFAKEVAL9"
    );
}

#[test]
fn r7_many_open_headers_stay_linear() {
    let r = red();
    let input = "Cookie: [\n".repeat(20_000) + FAKE;
    let start = std::time::Instant::now();
    let out = r.redact_text(&input).value;
    assert!(!out.contains(FAKE));
    assert!(start.elapsed().as_secs() < 20, "took {:?}", start.elapsed());
}

// ---- Regression tests for review round 8 ----

#[test]
fn r8_many_plain_headers_on_one_line_are_linear() {
    let r = red();
    for unit in ["Cookie:a ", "Authorization: x ", "Cookie=a; "] {
        let input = unit.repeat(200_000) + FAKE;
        let start = std::time::Instant::now();
        let out = r.redact_text(&input);
        assert!(!out.value.contains(FAKE), "{unit:?}");
        // Quadratic behavior took 90 s and more; the linear scan takes well under a second.
        assert!(
            start.elapsed().as_secs() < 30,
            "{unit:?} took {:?}",
            start.elapsed()
        );
    }
}

#[test]
fn r8_string_elements_with_a_real_line_break_do_not_end_the_array() {
    assert_all_clean(&[
        "'Cookie' => ['a\n]',\n'FAKEVAL9']",
        "\"Cookie\" => [\"a\n]\",\n\"FAKEVAL9\"]",
        "{'Cookie': ['''a\n]''',\n'FAKEVAL9']}",
        "Cookie: [\"a\r\n]\",\r\n\"FAKEVAL9\"]",
        "Cookie: [\r\n'x',\r\n'FAKEVAL9'\r\n]",
        "Cookie: [\r'x',\r'FAKEVAL9'\r]",
    ]);
}

fn nested(levels: usize) -> serde_json::Value {
    let mut v = json!("leaf");
    for _ in 0..levels {
        v = serde_json::Value::Array(vec![v]);
    }
    v
}
