//! P4-2 hostile-input tests (ADR-0002 APR-2, APR-3): bounded time, no stack overflow, fail
//! closed. They must pass in debug and release builds. `mod classify_hostile` keeps them under
//! the packet's `cargo test -p agentdock-policy classify` filter. Every input runs for both
//! platforms (Windows also reads a top-level string as PowerShell).

mod classify_hostile {
    use std::time::{Duration, Instant};

    use agentdock_policy::classify::{classify_command_on, Platform, PolicyClass, MAX_INPUT_BYTES};

    const PLATFORMS: [Platform; 2] = [Platform::Unix, Platform::Windows];

    fn on(platform: Platform, cmd: &str) -> PolicyClass {
        classify_command_on(cmd, 0, platform).0
    }

    #[test]
    fn many_git_tokens_then_merge_is_fast_and_caught() {
        let cmd = format!(
            "echo {}; gh pr merge 6 --squash --auto",
            "git ".repeat(30_000)
        );
        for p in PLATFORMS {
            let t = Instant::now();
            let class = on(p, &cmd);
            assert!(t.elapsed() < Duration::from_secs(1));
            assert_eq!(class, PolicyClass::Unclassified); // > 16 KiB → fail closed (still user-only)
        }
    }

    #[test]
    fn under_cap_merge_is_found() {
        let cmd = format!(
            "echo {}; gh pr merge 6 --squash --auto",
            "git ".repeat(3_000)
        );
        assert!(cmd.len() <= MAX_INPUT_BYTES);
        for p in PLATFORMS {
            assert_eq!(on(p, &cmd), PolicyClass::PrMerge, "{p:?}");
        }
    }

    #[test]
    fn glob_like_input_is_linear() {
        let cmd = format!("ls {}", "*a".repeat(5_000));
        for p in PLATFORMS {
            let t = Instant::now();
            let _ = on(p, &cmd);
            assert!(t.elapsed() < Duration::from_millis(500));
        }
    }

    #[test]
    fn deeply_nested_quotes_do_not_overflow() {
        let cmd: String = "'\"".repeat(4_000);
        assert_eq!(cmd.len(), 8_000);
        // The quote state cycles every six characters ('…' then "…"), so 8_000 characters end
        // inside a single-quoted string: unterminated, fail closed.
        assert_eq!(on(Platform::Unix, &cmd), PolicyClass::Unclassified);
        // One more quote closes it: a (strange) program name, not in the known list (round 4).
        let closed = format!("{cmd}'");
        assert_eq!(on(Platform::Unix, &closed), PolicyClass::Unclassified);
        let singles = "'".repeat(8_001);
        assert_eq!(on(Platform::Unix, &singles), PolicyClass::Unclassified);
        // The PowerShell reading only adds strictness.
        assert_eq!(on(Platform::Windows, &cmd), PolicyClass::Unclassified);
        assert!(on(Platform::Windows, &closed) >= PolicyClass::Command);
        assert_eq!(on(Platform::Windows, &singles), PolicyClass::Unclassified);
    }

    #[test]
    fn exactly_at_cap_is_classified_and_one_byte_over_is_not() {
        let head = "echo ";
        let tail = "; git push -f";
        let fill = MAX_INPUT_BYTES - head.len() - tail.len();
        let at_cap = format!("{head}{}{tail}", "a".repeat(fill));
        assert_eq!(at_cap.len(), MAX_INPUT_BYTES);
        let over = format!("{head}{}{tail}", "a".repeat(fill + 1));
        for p in PLATFORMS {
            assert_eq!(on(p, &at_cap), PolicyClass::ForcePush, "{p:?}");
            assert_eq!(on(p, &over), PolicyClass::Unclassified, "{p:?}");
        }
    }

    fn assert_fast(inputs: &[String]) {
        let budget = Duration::from_secs(1);
        for input in inputs {
            let input = &input[..input.len().min(MAX_INPUT_BYTES)];
            for p in PLATFORMS {
                let t = Instant::now();
                let _ = on(p, input);
                assert!(
                    t.elapsed() < budget,
                    "{p:?} slow on input starting {:?}",
                    input.chars().take(20).collect::<String>()
                );
            }
        }
    }

    #[test]
    fn many_segments_and_wrappers_stay_fast() {
        assert_fast(&[
            "ls;".repeat(5_000),
            "sudo ".repeat(3_000) + "git push -f",
            "(".repeat(16_000),
            "{ ".repeat(8_000),
            "<<A\n".repeat(4_000),
            "bash -c ".repeat(2_000),
            "a\\".repeat(8_000),
            "cmd /c ".repeat(2_000),
            "find . -exec ".repeat(1_000),
            "\"$".repeat(8_000),
        ]);
    }

    #[test]
    fn round2_constructs_stay_fast() {
        // Brace scans, comments, assignments, PowerShell quotes and comments, sed scripts.
        assert_fast(&[
            "{".repeat(16_000),
            "{a".repeat(8_000),
            "x{".repeat(8_000),
            "{'".repeat(8_000),
            "# \\\n".repeat(4_000),
            "A=1 ".repeat(4_000) + "git push -f",
            format!("powershell -Command \"{}\"", "<# #>".repeat(3_000)),
            format!("powershell -Command \"{}\"", "\u{2018}".repeat(5_000)),
            format!("powershell -Command \"{}\"", "''".repeat(7_000)),
            format!("sed '{}' f", "s/a/b/;".repeat(2_000)),
            format!("sed '{}' f", "/".repeat(16_000)),
            "cat <<'E\r'\n".repeat(1_000),
        ]);
    }

    #[test]
    fn round3_constructs_stay_fast() {
        // Character gate, option lists (long-option prefix matching), PowerShell parameters.
        assert_fast(&[
            "\r\n".repeat(8_000),
            "a\r".repeat(8_000),
            "\u{a0}".repeat(5_000),
            format!("echo '{}'", "\u{6e2c}".repeat(5_000)),
            format!("git log {}", "--n ".repeat(4_000)),
            format!("git log {}", "--no-a ".repeat(2_000)),
            format!("git push {}", "-o x ".repeat(3_000)),
            format!("gh pr list {}", "--label x ".repeat(1_500)),
            format!("find . {}", "-name x ".repeat(2_000)),
            format!("Remove-Item {}", "-Re ".repeat(4_000)),
            format!(
                "powershell -Command \"Remove-Item {}\"",
                "-Fo ".repeat(3_000)
            ),
            format!("powershell -Command \"{}\"", "& x;".repeat(3_000)),
            format!("cmd /c \"{}\"", "a=,;".repeat(3_000)),
        ]);
    }

    #[test]
    fn wrappers_before_a_force_push_are_all_stripped() {
        let cmd = "sudo ".repeat(3_000) + "git push -f";
        // Round 4 (B12): only listed variables may prefix a command.
        let assigned = "CI=1 ".repeat(3_000) + "git push -f";
        let unlisted = "A=1 ".repeat(3_000) + "git push -f";
        for p in PLATFORMS {
            assert_eq!(on(p, &cmd), PolicyClass::ForcePush, "{p:?}");
            assert_eq!(on(p, &assigned), PolicyClass::ForcePush, "{p:?}");
            assert_eq!(on(p, &unlisted), PolicyClass::Unclassified, "{p:?}");
        }
    }

    #[test]
    fn too_many_words_fail_closed() {
        // Round 4: over 4096 words (under the byte cap) is `unclassified`, within budget.
        let over = "echo ".to_owned() + &"x ".repeat(5_000);
        let under = "echo ".to_owned() + &"x ".repeat(4_000);
        assert!(over.len() <= MAX_INPUT_BYTES);
        for p in PLATFORMS {
            let t = Instant::now();
            assert_eq!(on(p, &over), PolicyClass::Unclassified, "{p:?}");
            assert!(t.elapsed() < Duration::from_secs(1));
            assert_eq!(on(p, &under), PolicyClass::ReadOnly, "{p:?}");
        }
    }

    #[test]
    fn deep_unwrap_through_every_shell_kind_fails_closed() {
        // bash → cmd → powershell → sh → bash → ls: five unwraps, over the limit.
        let cmd = "bash -c \"cmd /c powershell -Command sh -c 'bash -c ls'\"";
        for p in PLATFORMS {
            assert_eq!(on(p, cmd), PolicyClass::Unclassified, "{p:?}");
        }
    }
}
