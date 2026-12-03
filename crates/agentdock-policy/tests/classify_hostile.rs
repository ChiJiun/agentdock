//! P4-2 hostile-input tests (ADR-0002 APR-2, APR-3): bounded time, no stack overflow, fail
//! closed. They must pass in debug and release builds. `mod classify_hostile` keeps them under
//! the packet's `cargo test -p agentdock-policy classify` filter.

mod classify_hostile {
    use std::time::{Duration, Instant};

    use agentdock_policy::classify::{classify_command, PolicyClass, MAX_INPUT_BYTES};

    #[test]
    fn many_git_tokens_then_merge_is_fast_and_caught() {
        let cmd = format!(
            "echo {}; gh pr merge 6 --squash --auto",
            "git ".repeat(30_000)
        );
        let t = Instant::now();
        let (class, _) = classify_command(&cmd, 0);
        assert!(t.elapsed() < Duration::from_secs(1));
        assert_eq!(class, PolicyClass::Unclassified); // > 16 KiB → fail closed (still user-only)
    }

    #[test]
    fn under_cap_merge_is_found() {
        let cmd = format!(
            "echo {}; gh pr merge 6 --squash --auto",
            "git ".repeat(3_000)
        );
        assert!(cmd.len() <= MAX_INPUT_BYTES);
        assert_eq!(classify_command(&cmd, 0).0, PolicyClass::PrMerge);
    }

    #[test]
    fn glob_like_input_is_linear() {
        let cmd = format!("ls {}", "*a".repeat(5_000));
        let t = Instant::now();
        let _ = classify_command(&cmd, 0);
        assert!(t.elapsed() < Duration::from_millis(500));
    }

    #[test]
    fn deeply_nested_quotes_do_not_overflow() {
        let cmd: String = "'\"".repeat(4_000);
        assert_eq!(cmd.len(), 8_000);
        // The quote state cycles every six characters ('…' then "…"), so 8_000 characters end
        // inside a single-quoted string: unterminated, fail closed.
        assert_eq!(classify_command(&cmd, 0).0, PolicyClass::Unclassified);
        // One more quote closes it: a (strange) program name, never read_only.
        let closed = format!("{cmd}'");
        assert_eq!(classify_command(&closed, 0).0, PolicyClass::Command);
        let singles = "'".repeat(8_001);
        assert_eq!(classify_command(&singles, 0).0, PolicyClass::Unclassified);
    }

    #[test]
    fn exactly_at_cap_is_classified_and_one_byte_over_is_not() {
        let head = "echo ";
        let tail = "; git push -f";
        let fill = MAX_INPUT_BYTES - head.len() - tail.len();
        let at_cap = format!("{head}{}{tail}", "a".repeat(fill));
        assert_eq!(at_cap.len(), MAX_INPUT_BYTES);
        assert_eq!(classify_command(&at_cap, 0).0, PolicyClass::ForcePush);
        let over = format!("{head}{}{tail}", "a".repeat(fill + 1));
        assert_eq!(classify_command(&over, 0).0, PolicyClass::Unclassified);
    }

    #[test]
    fn many_segments_and_wrappers_stay_fast() {
        let budget = Duration::from_secs(1);
        let inputs = [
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
        ];
        for input in &inputs {
            let input = &input[..input.len().min(MAX_INPUT_BYTES)];
            let t = Instant::now();
            let _ = classify_command(input, 0);
            assert!(
                t.elapsed() < budget,
                "slow on input starting {:?}",
                &input[..20]
            );
        }
    }

    #[test]
    fn wrappers_before_a_force_push_are_all_stripped() {
        let cmd = "sudo ".repeat(3_000) + "git push -f";
        assert_eq!(classify_command(&cmd, 0).0, PolicyClass::ForcePush);
    }

    #[test]
    fn deep_unwrap_through_every_shell_kind_fails_closed() {
        // bash → cmd → powershell → sh → bash → ls: five unwraps, over the limit.
        let cmd = "bash -c \"cmd /c powershell -Command sh -c 'bash -c ls'\"";
        assert_eq!(classify_command(cmd, 0).0, PolicyClass::Unclassified);
    }
}
