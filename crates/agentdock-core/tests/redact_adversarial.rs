use agentdock_core::redact::*;
use std::time::{Duration, Instant};

fn r() -> Redactor {
    Redactor::new(
        &["s3cr3t-value-123".into()],
        &[r"C:\Users\alice".into(), "/home/alice".into()],
    )
}

fn assert_linear(input: &str) {
    let t = Instant::now();
    let _ = r().redact_text(input);
    // Linear: about 2 s on a slow CI runner (debug build). Rescanning the rest of the text at
    // every near-match took 90 s and more on a faster machine.
    assert!(
        t.elapsed() < Duration::from_secs(20),
        "took {:?}",
        t.elapsed()
    );
}

#[test]
fn github_token_is_removed_and_rule_recorded() {
    let tok = format!("ghp_{}", "0".repeat(36));
    let out = r().redact_text(&format!("push with {tok} now"));
    assert_eq!(out.value, "push with [REDACTED:github_token] now");
    assert!(out.applied.contains(&RedactionRule::GithubToken));
}

#[test]
fn authorization_header_value_removed_case_insensitive() {
    let out = r().redact_text("AUTHORIZATION: Bearer abc.def.ghi\nnext line");
    assert_eq!(
        out.value,
        "AUTHORIZATION: [REDACTED:auth_header]\nnext line"
    );
}

#[test]
fn private_key_block_removed_even_without_end() {
    let out = r().redact_text("x\n-----BEGIN OPENSSH PRIVATE KEY-----\nAAAA\nBBBB");
    assert_eq!(out.value, "x\n[REDACTED:private_key]");
}

#[test]
fn known_secret_removed_inside_json_values_not_keys() {
    let v = serde_json::json!({"s3cr3t-value-123": "token=s3cr3t-value-123;"});
    let out = r().redact_json(&v);
    assert_eq!(
        out.value,
        serde_json::json!({"s3cr3t-value-123": "token=[REDACTED:known_secret];"})
    );
}

#[test]
fn short_known_secret_is_ignored() {
    let red = Redactor::new(&["abc".into()], &[]);
    assert_eq!(red.redact_text("abc abc").value, "abc abc");
}

#[test]
fn home_path_generalized_case_insensitive_on_windows_form() {
    let out = r().redact_text(r"opened c:\users\ALICE\repo\a.rs");
    assert_eq!(out.value, r"opened ~\repo\a.rs");
    assert!(out.applied.contains(&RedactionRule::HomePath));
}

#[test]
fn home_path_generalized_unix_form() {
    let out = r().redact_text("opened /home/alice/repo/a.rs");
    assert_eq!(out.value, "opened ~/repo/a.rs");
}

#[test]
fn hostile_input_finishes_within_budget() {
    // APR-3 style: long near-matches must not cause super-linear time.
    let s = format!("{}{}", "ghp_".repeat(200_000), "sk-".repeat(100_000));
    assert_linear(&s);
}

#[test]
fn deep_json_does_not_overflow_stack() {
    // Building the tree is iterative and fine; dropping a 10,000-level serde_json::Value recurses
    // inside serde_json and overflows the default 2 MiB test-thread stack in debug builds, so the
    // deep input is leaked instead of dropped. redact_json's own output is only 128 levels deep.
    let mut v = serde_json::json!("leaf");
    for _ in 0..10_000 {
        v = serde_json::Value::Array(vec![v]);
    }
    let out = r().redact_json(&v);
    std::mem::forget(v);
    assert!(out.applied.contains(&RedactionRule::Truncated));
}

#[test]
fn bound_text_counts_chars_not_bytes() {
    let (s, cut) = bound_text(&"測".repeat(70_000), MAX_TEXT_CHARS);
    assert!(cut);
    assert!(s.starts_with(&"測".repeat(MAX_TEXT_CHARS)));
    assert!(s.ends_with("…[truncated 4464 chars]"));
}

#[test]
fn already_redacted_marker_is_stable() {
    let once = r().redact_text(&format!("ghp_{}", "1".repeat(40))).value;
    let twice = r().redact_text(&once).value;
    assert_eq!(once, twice);
}

// ---- Additional cases beyond the task packet (all secrets below are obvious fakes). ----

#[test]
fn every_api_key_shape_is_removed() {
    let samples = [
        format!("sk-test-FAKE{}", "a".repeat(20)),
        format!("sk-ant-test-FAKE{}", "b".repeat(20)),
        format!("AKIA{}", "0".repeat(16)),
        "xoxb-FAKE-0123456789".to_string(),
        format!("AIza{}", "c".repeat(35)),
    ];
    for s in samples {
        let out = r().redact_text(&format!("k={s} end"));
        assert_eq!(out.value, "k=[REDACTED:api_key] end", "sample {s}");
        assert!(out.applied.contains(&RedactionRule::ApiKey));
    }
    let pat = format!("github_pat_{}", "d".repeat(22));
    assert_eq!(r().redact_text(&pat).value, "[REDACTED:github_token]");
}

#[test]
fn cookie_headers_keep_name_and_lose_value() {
    let out = r().redact_text(
        "Cookie: a=1; b=2\r\nSet-Cookie: sid=FAKE; Path=/\nProxy-Authorization: Basic ZmFrZQ==",
    );
    assert_eq!(
        out.value,
        "Cookie: [REDACTED:auth_header]\r\nSet-Cookie: [REDACTED:auth_header]\nProxy-Authorization: [REDACTED:auth_header]"
    );
}

#[test]
fn bearer_token_in_prose_is_removed_and_word_kept() {
    let out = r().redact_text("curl -H 'x: Bearer FAKE.token.value-123'");
    assert_eq!(out.value, "curl -H 'x: Bearer [REDACTED:auth_header]'");
}

#[test]
fn complete_private_key_block_keeps_text_after_end() {
    let text = "a\n-----BEGIN RSA PRIVATE KEY-----\nFAKE\n-----END RSA PRIVATE KEY-----\nafter";
    let out = r().redact_text(text);
    assert_eq!(out.value, "a\n[REDACTED:private_key]\nafter");
}

#[test]
fn home_path_does_not_match_longer_user_name() {
    let out = r().redact_text("/home/alice2/x and C:\\Users\\alicebob\\x");
    assert_eq!(out.value, "/home/alice2/x and C:\\Users\\alicebob\\x");
    assert!(out.applied.is_empty());
}

#[test]
fn windows_home_accepts_forward_slashes() {
    let out = r().redact_text("see C:/Users/Alice/repo");
    assert_eq!(out.value, "see ~/repo");
}

#[test]
fn secret_crossing_the_truncation_point_is_not_left_half_visible() {
    let secret = "s3cr3t-value-123";
    let text = format!(
        "{}{}{}",
        "x".repeat(MAX_TEXT_CHARS - 5),
        secret,
        "y".repeat(100)
    );
    let out = r().redact_text(&text);
    assert!(out.applied.contains(&RedactionRule::KnownSecret));
    assert!(out.applied.contains(&RedactionRule::Truncated));
    assert!(!out.value.contains("s3cr3"));
}

#[test]
fn multibyte_text_is_truncated_on_char_boundary() {
    let out = r().redact_text(&"😀測".repeat(40_000));
    assert!(out.applied.contains(&RedactionRule::Truncated));
    assert!(out.value.starts_with("😀測"));
    assert!(out.value.ends_with("chars]"));
}

#[test]
fn nested_json_strings_are_redacted_and_non_strings_kept() {
    let v = serde_json::json!({"a": [{"b": "x s3cr3t-value-123 y"}, 1, true, null, 2.5]});
    let out = r().redact_json(&v);
    assert_eq!(
        out.value,
        serde_json::json!({"a": [{"b": "x [REDACTED:known_secret] y"}, 1, true, null, 2.5]})
    );
}

#[test]
fn json_depth_limit_replaces_only_the_deep_part() {
    let mut v = serde_json::json!("s3cr3t-value-123");
    for _ in 0..(MAX_JSON_DEPTH + 5) {
        v = serde_json::Value::Array(vec![v]);
    }
    let out = r().redact_json(&v);
    assert!(out.applied.contains(&RedactionRule::Truncated));
    assert!(!out.value.to_string().contains("s3cr3t"));
}

#[test]
fn very_long_json_key_is_untouched_and_value_is_redacted() {
    let key = "k".repeat(200_000);
    let mut map = serde_json::Map::new();
    map.insert(key.clone(), serde_json::json!("s3cr3t-value-123"));
    let out = r().redact_json(&serde_json::Value::Object(map));
    assert_eq!(
        out.value.get(&key),
        Some(&serde_json::json!("[REDACTED:known_secret]"))
    );
}

#[test]
fn longest_known_secret_wins_over_its_prefix() {
    let red = Redactor::new(&["abcdefgh".into(), "abcdefgh-long".into()], &[]);
    assert_eq!(
        red.redact_text("abcdefgh-long").value,
        "[REDACTED:known_secret]"
    );
}

#[test]
fn known_secret_with_regex_metacharacters_is_matched_literally() {
    let red = Redactor::new(&["a.b*c+d(e)[f]".into()], &[]);
    assert_eq!(
        red.redact_text("x a.b*c+d(e)[f] y aXbbbcd").value,
        "x [REDACTED:known_secret] y aXbbbcd"
    );
}

#[test]
fn hostile_private_key_and_header_inputs_finish_within_budget() {
    let keys = "-----BEGIN PRIVATE KEY-----".repeat(40_000);
    let headers = "authorization:".repeat(40_000);
    assert_linear(&format!("{keys}{headers}"));
    // The open key block above hides every header from the header rule.
    assert_linear(&headers);
}

#[test]
fn redacting_twice_is_stable_for_all_rules() {
    let text = "Authorization: Bearer FAKEFAKEFAKE\nsk-test-FAKEFAKEFAKEFAKEFAKE s3cr3t-value-123 /home/alice/x\n-----BEGIN PRIVATE KEY-----\nFAKE\n-----END PRIVATE KEY-----";
    let once = r().redact_text(text).value;
    assert_eq!(r().redact_text(&once).value, once);
}

// ---- Review round 1 fixes ----

#[test]
fn redacted_text_never_exceeds_max_chars_including_marker() {
    for n in [MAX_TEXT_CHARS + 1, 70_000, 1_000_000] {
        let out = r().redact_text(&"a".repeat(n));
        assert!(out.applied.contains(&RedactionRule::Truncated));
        assert!(out.value.chars().count() <= MAX_TEXT_CHARS, "n={n}");
        assert!(out.value.contains("…[truncated "));
        let again = r().redact_text(&out.value);
        assert_eq!(again.value, out.value);
        assert!(again.applied.is_empty());
    }
    let exact = "b".repeat(MAX_TEXT_CHARS);
    let out = r().redact_text(&exact);
    assert_eq!(out.value, exact);
    assert!(out.applied.is_empty());
}

#[test]
fn header_written_as_json_or_dict_text_is_redacted() {
    let out = r().redact_text(r#"{"Authorization":"Basic ZmFrZQ==","x":1}"#);
    assert!(!out.value.contains("ZmFrZQ"));
    assert!(out.value.contains("[REDACTED:auth_header]"));
    let out = r().redact_text("{'Cookie': 'sid=FAKESESSION'}");
    assert!(!out.value.contains("FAKESESSION"));
    let out = r().redact_text("cookie=sid=FAKESESSION");
    assert!(!out.value.contains("FAKESESSION"));
    assert!(out.applied.contains(&RedactionRule::AuthHeader));
}

#[test]
fn header_named_object_keys_have_values_redacted_keys_kept() {
    let v = serde_json::json!({
        "headers": {"AUTHORIZATION": "Basic ZmFrZQ==", "set-cookie": "sid=FAKE", "Accept": "x"},
        "Proxy-Authorization": "Basic ZmFrZQ=="
    });
    let out = r().redact_json(&v);
    assert_eq!(
        out.value,
        serde_json::json!({
            "headers": {
                "AUTHORIZATION": "[REDACTED:auth_header]",
                "set-cookie": "[REDACTED:auth_header]",
                "Accept": "x"
            },
            "Proxy-Authorization": "[REDACTED:auth_header]"
        })
    );
    assert!(out.applied.contains(&RedactionRule::AuthHeader));
}

#[test]
fn known_secret_overlapping_other_rules_is_fully_removed() {
    let out = r().redact_text("Authorization: Bearer s3cr3t-value-123");
    assert!(!out.value.contains("value-123"));
    let out = r().redact_text("note sk-test-FAKEFAKEFAKEFAKEFAKE-s3cr3t-value-123 end");
    assert!(!out.value.contains("value-123"));
}

#[test]
fn header_named_keys_redact_array_and_object_values_but_not_scalars() {
    let v = serde_json::json!({
        "set-cookie": ["sid=FAKE1", "b=FAKE2"],
        "Cookie": {"sid": "FAKE3"},
        "HTTP_AUTHORIZATION": "Basic ZmFrZQ==",
        "authorization": null,
        "proxy-authorization": 7,
        "cookie ": true
    });
    let out = r().redact_json(&v);
    assert_eq!(
        out.value,
        serde_json::json!({
            "set-cookie": "[REDACTED:auth_header]",
            "Cookie": "[REDACTED:auth_header]",
            "HTTP_AUTHORIZATION": "[REDACTED:auth_header]",
            "authorization": null,
            "proxy-authorization": 7,
            "cookie ": true
        })
    );
}

#[test]
fn more_text_header_spellings_are_redacted() {
    let cases = [
        r#"{\"Authorization\":\"Basic FAKEB64\",\"x\":1}"#,
        "HTTP_AUTHORIZATION=Basic FAKEB64",
        "HTTP_COOKIE=sid=FAKEB64",
        "HTTP_PROXY_AUTHORIZATION=Basic FAKEB64",
        "('Authorization', 'Basic FAKEB64')",
        "(\"Cookie\", \"sid=FAKEB64\")",
        "{'set-cookie': ['sid=FAKEB64']}",
        "{'set-cookie': [\n  'sid=FAKEB64',\n  'b=FAKEB64'\n], 'x': 1}",
        "Cookie: [\n 'FAKEB64'\n]",
    ];
    for c in cases {
        let out = r().redact_text(c);
        assert!(
            !out.value.contains("FAKEB64"),
            "case {c:?} -> {:?}",
            out.value
        );
        assert!(
            out.applied.contains(&RedactionRule::AuthHeader),
            "case {c:?}"
        );
        assert_eq!(r().redact_text(&out.value).value, out.value, "stable {c:?}");
    }
    // The multi-line array is removed through its closing bracket, text after it survives.
    let out = r().redact_text("{'set-cookie': [\n 'a=FAKEB64'\n]}\nnext");
    assert!(out.value.ends_with("\nnext"));
}

#[test]
fn truncation_point_inside_home_path_is_stable() {
    // The cut lands right after `C:\Users\alice` (followed by a name character in the input, so the
    // path did not match before the cut but does once the truncation marker follows it).
    let mut saw_marker_after_path = false;
    for pad in 36..46usize {
        let head = "x".repeat(MAX_TEXT_CHARS - 80 + pad);
        let text = format!("{head} C:\\Users\\alice9{}", "y".repeat(200));
        let once = r().redact_text(&text);
        assert!(once.value.chars().count() <= MAX_TEXT_CHARS);
        assert!(!once.value.contains("alice…"), "pad {pad}");
        assert_eq!(r().redact_text(&once.value).value, once.value, "pad {pad}");
        saw_marker_after_path |= once.value.contains("~…[truncated");
    }
    assert!(
        saw_marker_after_path,
        "no pad put the cut right after the path"
    );
}

#[test]
fn derived_home_path_forms_are_generalized() {
    assert_eq!(r().redact_text("file:///home/alice/x").value, "file://~/x");
    assert_eq!(r().redact_text("/c/Users/Alice/repo").value, "~/repo");
    assert_eq!(
        r().redact_text("at /mnt/c/Users/alice/repo").value,
        "at ~/repo"
    );
    assert_eq!(
        r().redact_text("file:///C:/Users/alice/x").value,
        "file:///~/x"
    );
    // Not a home directory of the configured user.
    assert_eq!(
        r().redact_text("/mnt/home/alice/x /mnt/d/Users/bob/x /ab/c/Users/alice")
            .value,
        "/mnt/home/alice/x /mnt/d/Users/bob/x /ab/c/Users/alice"
    );
}

#[test]
fn overlapping_known_secrets_leave_no_tail() {
    let red = Redactor::new(&["abcdefgh".into(), "efghijkl".into()], &[]);
    assert_eq!(
        red.redact_text("x abcdefghijkl y").value,
        "x [REDACTED:known_secret] y"
    );
    let red = Redactor::new(&["aaaaaaaa".into()], &[]);
    assert_eq!(
        red.redact_text("b aaaaaaaaaaaa c").value,
        "b [REDACTED:known_secret] c"
    );
    let red = Redactor::new(
        &["abcdefgh".into(), "cdefghij".into(), "zzzzzzzz".into()],
        &[],
    );
    assert_eq!(
        red.redact_text("abcdefghij zzzzzzzz").value,
        "[REDACTED:known_secret] [REDACTED:known_secret]"
    );
}

#[test]
fn pgp_private_key_block_is_removed() {
    let t =
        "a\n-----BEGIN PGP PRIVATE KEY BLOCK-----\nFAKE\n-----END PGP PRIVATE KEY BLOCK-----\nb";
    assert_eq!(r().redact_text(t).value, "a\n[REDACTED:private_key]\nb");
}

#[test]
fn json_escaped_windows_home_and_unix_boundaries() {
    let out = r().redact_text(r"opened C:\\Users\\alice\\repo");
    assert_eq!(out.value, r"opened ~\\repo");
    let out = r().redact_text("/mnt/home/alice/x and /home/alice/y");
    assert_eq!(out.value, "/mnt/home/alice/x and ~/y");
    let out = r().redact_text("/home/alice /home/alice /home/alice");
    assert_eq!(out.value, "~ ~ ~");
    assert_eq!(r().redact_text("\"/home/alice/z\"").value, "\"~/z\"");
}

// ---- Review round 7 (second fresh review): triple-quoted string elements, truncation marker ----

#[test]
fn triple_quoted_elements_with_inner_quote_and_bracket_do_not_end_the_value() {
    for input in [
        "{'Cookie': ['''a'x]''',\n'FAKEVAL9']}",
        "{\"Cookie\": [\"\"\"a\"x]\"\"\",\n\"FAKEVAL9\"]}",
        "[('Cookie', ['''it's]''',\n'FAKEVAL9'])]",
        "Cookie = ['''a'x]''',\n'FAKEVAL9']",
        // TOML: the content of a multi-line string may end in one or two quotes
        "Cookie = ['''a'''', 'x]',\n'FAKEVAL9']",
        "Cookie = [\"\"\"a\"\"\"\", \"x]\",\n\"FAKEVAL9\"]",
        "Cookie = ['''a'''', 'x]', 'y',\n'FAKEVAL9']",
        "Cookie = ['''a''''', 'x]',\n'FAKEVAL9']",
    ] {
        let out = r().redact_text(input);
        assert!(
            !out.value.contains("FAKEVAL9"),
            "{input:?} -> {:?}",
            out.value
        );
        assert_eq!(r().redact_text(&out.value).value, out.value, "{input:?}");
    }
}

#[test]
fn truncation_marker_survives_a_second_pass_and_the_output_is_unchanged() {
    let red = r();
    // Cut points that fall inside text a header rule would otherwise swallow with the marker.
    let mut cases = vec![format!("{}tail", "a".repeat(MAX_TEXT_CHARS + 500))];
    for pad in 0..40 {
        cases.push(format!(
            "{}\nAuthorization: Basic FAKEVAL9 and more\n{}",
            "x".repeat(MAX_TEXT_CHARS - 60 + pad),
            "y".repeat(200)
        ));
    }
    for input in cases {
        let first = red.redact_text(&input);
        assert!(first.value.chars().count() <= MAX_TEXT_CHARS);
        assert!(
            first.value.contains("…[truncated "),
            "no marker, first pass"
        );
        let second = red.redact_text(&first.value);
        assert_eq!(second.value, first.value);
        assert!(second.applied.is_empty(), "{:?}", second.applied);
        assert!(second.value.contains("…[truncated "));
    }
}

/// Splits a result into the kept text and the `N` of its trailing `…[truncated N chars]`.
fn split_truncated(value: &str) -> (&str, usize) {
    let at = value.rfind("…[truncated ").expect("truncation marker");
    let n = value
        .get(at + "…[truncated ".len()..)
        .and_then(|t| t.strip_suffix(" chars]"))
        .and_then(|t| t.parse().ok())
        .expect("marker count");
    (value.get(..at).unwrap_or_default(), n)
}

#[test]
fn cut_never_lands_inside_a_marker_so_the_second_pass_is_a_no_op() {
    let red = r();
    // (text after the filler, length of that text once redacted); the redacted tail is always
    // followed by 300 `y`.
    let templates: [(&str, usize); 4] = [
        (
            "\nCookie: FAKEVAL9 x\n",
            1 + "Cookie: [REDACTED:auth_header]".len() + 1,
        ),
        (
            "\nAuthorization: Basic FAKEVAL9\n",
            1 + "Authorization: [REDACTED:auth_header]".len() + 1,
        ),
        (
            "\nx s3cr3t-value-123 x\n",
            1 + "x [REDACTED:known_secret] x".len() + 1,
        ),
        (
            "\nsk-ant-api03-abcdefghijklmnopqrstuvwxyz0123456789\n",
            1 + "[REDACTED:api_key]".len() + 1,
        ),
    ];
    let mut cuts_in_marker = 0;
    for (template, redacted_len) in templates {
        for pad in 0..60 {
            let filler = MAX_TEXT_CHARS - 70 + pad;
            let input = format!("{}{template}{}", "x".repeat(filler), "y".repeat(300));
            let first = red.redact_text(&input);
            assert!(first.value.chars().count() <= MAX_TEXT_CHARS);
            let (kept, n) = split_truncated(&first.value);
            // N is exactly what was dropped from the redacted text.
            assert_eq!(
                kept.chars().count() + n,
                filler + redacted_len + 300,
                "{template:?} pad {pad}"
            );
            assert!(!kept.contains("FAKEVAL9") && !kept.contains("s3cr3t"));
            if kept.ends_with(' ') || kept.ends_with('\n') {
                cuts_in_marker += 1;
            }
            let second = red.redact_text(&first.value);
            assert_eq!(second.value, first.value, "{template:?} pad {pad}");
            assert!(
                second.applied.is_empty(),
                "{template:?} pad {pad}: {:?}",
                second.applied
            );
        }
    }
    assert!(cuts_in_marker > 0, "the scan never backed up from a marker");
}
