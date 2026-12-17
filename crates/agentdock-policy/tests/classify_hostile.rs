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

    /// The time limit for one classification. Round 8 (N3): time is checked in release builds
    /// only (2 s, with room for a loaded runner); a debug build is several times slower and
    /// its timing under load is not stable, so it runs the same inputs (bounded, fail closed)
    /// without a time limit. Every input here is linear; a quadratic one takes far longer
    /// than 2 s in release.
    fn budget() -> Duration {
        if cfg!(debug_assertions) {
            Duration::MAX
        } else {
            Duration::from_secs(2)
        }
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
            assert!(t.elapsed() < budget());
            assert_eq!(class, PolicyClass::Unclassified); // > 16 KiB → fail closed (still user-only)
        }
    }

    #[test]
    fn under_cap_merge_is_found() {
        // Round 8: `;` is outside the allowlist, so the joined form is `unclassified`; a long
        // single command under the cap is still read.
        let joined = format!(
            "echo {}; gh pr merge 6 --squash --auto",
            "git ".repeat(3_000)
        );
        let wrapped = format!("{}gh pr merge 6 --squash --auto", "sudo ".repeat(3_000));
        assert!(joined.len() <= MAX_INPUT_BYTES && wrapped.len() <= MAX_INPUT_BYTES);
        for p in PLATFORMS {
            assert_eq!(on(p, &joined), PolicyClass::Unclassified, "{p:?}");
            assert_eq!(on(p, &wrapped), PolicyClass::PrMerge, "{p:?}");
        }
    }

    #[test]
    fn glob_like_input_is_linear() {
        let cmd = format!("ls {}", "*a".repeat(5_000));
        for p in PLATFORMS {
            let t = Instant::now();
            let _ = on(p, &cmd);
            assert!(t.elapsed() < budget());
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
        // Round 8: one command (no `;`); the refspec fills the input.
        let head = "git push -f origin ";
        let tail = "";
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
        let budget = budget();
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
        let over = "echo".to_owned() + &" x".repeat(5_000);
        let under = "echo".to_owned() + &" x".repeat(4_000);
        assert!(over.len() <= MAX_INPUT_BYTES);
        for p in PLATFORMS {
            let t = Instant::now();
            assert_eq!(on(p, &over), PolicyClass::Unclassified, "{p:?}");
            assert!(t.elapsed() < budget());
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

    // ---- round 5: supported surface reduced -----------------------------------------------
    //
    // Each test below covers one item of the round-5 list and runs every input on both
    // platforms (POSIX reading; on Windows also the PowerShell reading and the cmd character
    // check). `expect` collects every mismatch before failing.

    use PolicyClass::{
        BranchDelete, Command, ConfigWrite, DestructiveCommand, ExternalWrite, ForcePush, GitPush,
        PrMerge, PrWrite, ReadOnly, Unclassified,
    };

    /// Each `(command, Unix, Windows)` row must classify exactly so.
    fn expect(rows: &[(&str, PolicyClass, PolicyClass)]) {
        let mut failures = Vec::new();
        for &(cmd, unix, windows) in rows {
            for (p, want) in [(Platform::Unix, unix), (Platform::Windows, windows)] {
                let (got, reasons) = classify_command_on(cmd, 0, p);
                if got != want {
                    failures.push(format!(
                        "{p:?} {cmd:?}: want {want:?}, got {got:?} {reasons:?}"
                    ));
                }
            }
        }
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }

    /// Every command is `class` on both platforms.
    fn both(cmds: &[&str], class: PolicyClass) {
        let rows: Vec<_> = cmds.iter().map(|&c| (c, class, class)).collect();
        expect(&rows);
    }

    #[test]
    fn round5_item1_program_named_by_a_path_is_unclassified() {
        both(
            &[
                "./git status",
                "../git status",
                "/usr/bin/git status",
                "bin/ls",
                "C:\\tools\\git.exe status",
                "\"C:\\Program Files\\Git\\cmd\\git.exe\" status",
                "C:/tools/git status",
                "c:git status",
                ".\\git.exe status",
                "sudo ./git status",
                "env /bin/rm x",
                "bash -c './git status'",
                "powershell -Command \"C:\\tools\\git.exe status\"",
                // Batch files run through cmd.
                "run.bat",
                "git.cmd status",
                "build.CMD",
            ],
            Unclassified,
        );
        both(&["git status"], ReadOnly);
    }

    #[test]
    fn round5_item2_package_runners_are_unclassified() {
        both(
            &[
                "npx eslint .",
                "npx --yes git status",
                "npx -c 'git status'",
                "pnpx eslint .",
                "npm exec eslint .",
                "npm exec -- git status",
                "npm x eslint .",
                "pnpm dlx eslint .",
                "pnpm exec eslint .",
                "yarn dlx eslint .",
                "yarn exec eslint .",
                "bunx eslint .",
                "bun x eslint .",
                "bun exec 'git status'",
                "uvx ruff check",
                "uv run pytest",
                "uv tool run ruff",
                "poetry run pytest",
                "pipx run black .",
                "pdm run pytest",
                "hatch run test",
                "rye run test",
                "cross-env CI=1 git status",
                "sudo npx eslint .",
            ],
            Unclassified,
        );
    }

    #[test]
    fn round5_item3_git_fetch_is_unclassified() {
        // Round 6 (B4) narrowed this to `git fetch [remote]`; round 7: every fetch changes git
        // state and is not in the exact table.
        both(&["git fetch", "git fetch origin"], Unclassified);
        both(
            &[
                "git fetch --stdin",
                "git fetch --std",
                "git fetch --set-upstream origin main",
                "git fetch --set-up origin",
                "git pull --set-upstream origin main",
                "git fetch origin +main:main",
                "git fetch -f",
            ],
            Unclassified,
        );
    }

    #[test]
    fn round5_item4_cargo_fmt_without_check_is_unclassified() {
        // `fmt` and `clippy` are external subcommands that a `.cargo/config.toml` alias can
        // replace; every cargo subcommand read here is `command`. Round 7: `cargo fmt` without
        // `--check` rewrites files, so it is not.
        // Round 9 (audit): `+toolchain` is not audited.
        both(
            &[
                "cargo fmt",
                "cargo fmt --all",
                "cargo +stable fmt",
                "cargo +stable fmt --check",
            ],
            Unclassified,
        );
        both(
            &[
                "cargo fmt --check",
                "cargo fmt --all -- --check",
                "cargo clippy",
                "cargo clippy --workspace --all-targets -- -D warnings",
                "cargo build",
                "cargo check",
                "cargo test",
            ],
            Command,
        );
    }

    #[test]
    fn round5_item5_sed_in_place_suffix_is_unclassified() {
        both(
            &[
                "sed -i.bak 's/a/b/' x",
                "sed -ie 's/a/b/' x",
                "sed -i'../x/*' 's/a/b/' x",
                "sed --in-place=.bak 's/a/b/' x",
                "sed --in-place=../ 's/a/b/' x",
                "sed --in-pl=.bak 's/a/b/' x",
                "sed -n -i.bak 's/a/b/' x",
            ],
            Unclassified,
        );
        // Round 6 (B2): `-i` without a suffix is `unclassified` too.
        both(
            &["sed -i 's/a/b/' x", "sed --in-place 's/a/b/' x"],
            Unclassified,
        );
        both(&["sed -n 1p x"], ReadOnly);
    }

    /// Every parameter of `pwsh` 7 and `powershell` 5.1 (from `pwsh -Help` and the
    /// about_Pwsh / about_PowerShell_exe documentation), before a `-Command`.
    const PWSH_REJECTED: &[&str] = &[
        "-File x.ps1",
        "-f x.ps1",
        "-CommandWithArgs",
        "-cwa",
        "-WorkingDirectory ..",
        "-wd ..",
        "-ConfigurationName x",
        "-config x",
        "-ConfigurationFile x.pssc",
        "-SettingsFile x.json",
        "-settings x.json",
        "-PSConsoleFile x.psc1",
        "-CustomPipeName x",
        "-SSHServerMode",
        "-sshs",
        "-Login",
        "-l",
        "-Interactive",
        "-i",
        "-NoExit",
        "-noe",
        "-InputFormat Text",
        "-inp Text",
        "-if Text",
        "-OutputFormat Text",
        "-o Text",
        "-of Text",
        "-WindowStyle Hidden",
        "-w Hidden",
        "-Version 2",
        "-v 2",
        "-NoProfileLoadTime",
        "-Help",
        "-h",
        "-?",
        "-EncodedArguments x",
        "-ea x",
        "-ep Bypass",
        "-ec x",
        "-Comm",
        "-NoProf",
        "/Command",
        "/NoProfile",
        "-NoProfile:",
        "-ExecutionPolicy:Bypass",
        "-ExecutionPolicy",
        "-ExecutionPolicy '' ",
    ];

    #[test]
    fn round5_item6_pwsh_parameters_outside_the_list_are_unclassified() {
        let mut rows = Vec::new();
        for exe in ["powershell", "pwsh", "powershell.exe", "pwsh.exe"] {
            for param in PWSH_REJECTED {
                rows.push(format!("{exe} {param} -Command git status"));
            }
            // A first positional argument: pwsh 7 runs it as a file, 5.1 as a command.
            rows.push(format!("{exe} git status"));
            rows.push(format!("{exe} -NoProfile x.ps1"));
            // Commands from standard input.
            rows.push(format!("{exe} -Command -"));
            rows.push(exe.to_owned());
            rows.push(format!("{exe} -NoProfile"));
        }
        let refs: Vec<&str> = rows.iter().map(String::as_str).collect();
        both(&refs, Unclassified);
        // The listed switches, by full name and by the aliases both versions read.
        both(
            &[
                "powershell -NoProfile -NonInteractive -NoLogo -Command git status",
                "pwsh -nop -noni -nol -c git status",
                "PowerShell -NOPROFILE -COMMAND git status",
            ],
            ReadOnly,
        );
        // Round 9 (audit): without `-NoProfile`, or with `-Sta`, `-Mta` or
        // `-ExecutionPolicy`, a low class is `unclassified`.
        both(
            &[
                "powershell -NoProfile -NonInteractive -NoLogo -ExecutionPolicy Bypass -Command git status",
                "pwsh -nop -noni -nol -ex Bypass -c git status",
                "powershell -Sta -Command git status",
                "pwsh -Mta -Command git status",
                "powershell -NoProfile -Sta -Command git status",
                "powershell -Command git status",
            ],
            Unclassified,
        );
    }

    #[test]
    fn round5_item7_powershell_syntax_not_modelled_is_unclassified() {
        // Inside `powershell -Command` (PowerShell on both platforms).
        both(
            &[
                "powershell -Command \"git push origin,main\"",
                "powershell -Command \"git push 'a',--force\"",
                "powershell -Command \"git push \\\"a\\\",--force\"",
                "powershell -Command \"git status ,\"",
                "powershell -Command \"git push , -f\"",
                "powershell -Command \"Get-Content a,b\"",
                "powershell -Command \"git log $(x)\"",
                "powershell -Command \"git log @(1)\"",
                "powershell -Command \"git log (x)\"",
                // 5.1 and 7 pass these to a native program differently.
                "powershell -Command \"git commit -m 'say \\\"hi\\\"'\"",
                "powershell -Command \"git commit -m ''\"",
                "powershell -Command \"git log 'a b\\'\"",
            ],
            Unclassified,
        );
        // At the top level: POSIX reads a comma as text, PowerShell does not (Windows).
        expect(&[
            ("ls a,b", ReadOnly, Unclassified),
            ("git log --format=a,b", Unclassified, Unclassified),
            // Round 7: `git commit` is not in the exact table.
            ("git commit -m 'say \"hi\"'", Unclassified, Unclassified),
            ("git commit -m ''", Unclassified, Unclassified),
        ]);
    }

    #[test]
    fn round5_item8_cmd_is_not_supported() {
        both(
            &[
                "cmd /c dir",
                "cmd /k dir",
                "cmd",
                "cmd.exe /c \"git status\"",
                "cmd /d /s /c \"git status\"",
                "CMD /C dir",
                "cmd //c dir",
                "C:\\Windows\\System32\\cmd.exe /c dir",
                "bash -c 'cmd /c dir'",
                "powershell -Command \"cmd /c dir\"",
                // Reviewer item 8: `\"` is not an escape for cmd.
                "cmd /c git push \\\"-f\\\"",
                // Reviewer item 10: cmd looks in the current directory first.
                "cmd /c git status",
                "start git status",
                "forfiles /c \"cmd /c echo\"",
            ],
            Unclassified,
        );
    }

    #[test]
    fn round5_item9_git_repository_selection_is_unclassified() {
        both(
            &[
                "git -C .. status",
                "git -C sub status",
                "git -C . status",
                "git --git-dir=evil status",
                "git --git-dir evil status",
                "git --work-tree=.. status",
                "git --work-tree .. status",
                "git --bare status",
                "git --exec-path=. status",
                "git --exec-path status",
                "git -c core.pager=x log",
                "git -c core.fsmonitor=x status",
                "git --config-env=core.pager=X log",
                "git --super-prefix=x status",
                "GIT_DIR=evil git status",
                "GIT_WORK_TREE=.. git status",
                "GIT_CONFIG_GLOBAL=x git status",
                "GIT_CONFIG_PARAMETERS=x git status",
                "GIT_EXEC_PATH=. git status",
                "env GIT_DIR=evil git status",
                "export GIT_DIR=evil; git status",
            ],
            Unclassified,
        );
    }

    #[test]
    fn round5_item9_git_directory_writes_are_unclassified() {
        // Round 7: a shell command that writes is `unclassified` (it was `config_write`); the
        // protected-path reason is still given.
        let rows = [
            "touch .git/modules/x/config",
            "touch .git/worktrees/w/config.worktree",
            "cp a.txt .git/hooks/sub/pre-commit",
            "cp a.txt .git/info/attributes",
            "touch .git",
            "touch sub/.git",
            "mkdir .git/x",
            "touch evil/HEAD",
            "cp a.txt evil/config",
            "touch evil/commondir",
            "touch .GIT/CONFIG",
            "touch .git./config",
            "ln -s .git/config link",
        ];
        let mut failures = Vec::new();
        for cmd in rows {
            for p in PLATFORMS {
                let (got, reasons) = classify_command_on(cmd, 0, p);
                let protected = reasons
                    .iter()
                    .any(|r| r.contains("protected configuration"));
                if got != Unclassified || (p == Platform::Unix && !protected) {
                    failures.push(format!("{p:?} {cmd}: {got:?} {reasons:?}"));
                }
            }
        }
        assert!(failures.is_empty(), "{}", failures.join("\n"));
        // Round 8: `~` is outside the allowlist (the `GIT~1` short name is still protected for
        // ACP paths).
        both(&["touch GIT~1/config"], Unclassified);
        // Archives and server-named downloads write names that are not visible.
        both(
            &[
                "Expand-Archive a.zip",
                "Expand-Archive a.zip -DestinationPath out",
                "curl -O https://e.invalid/x",
                "curl -JO https://e.invalid/x",
                "curl --remote-name-all https://e.invalid/x",
                "wget https://e.invalid/x",
                "wget -P out https://e.invalid/x",
            ],
            Unclassified,
        );
    }

    #[test]
    fn round5_item9_reviewer_git_dir_chain_ends_unclassified() {
        // The reviewer's chain: make a repository layout, write HEAD and config (a config that
        // runs a program), then point git at it.
        let steps = [
            "mkdir evil/objects evil/refs",
            "cp a.txt evil/HEAD",
            "cp a.txt evil/config",
            "git --git-dir=evil status",
        ];
        for p in PLATFORMS {
            assert!(on(p, steps[0]) <= Unclassified, "{p:?}");
            assert!(on(p, steps[1]) >= ConfigWrite, "{p:?}");
            assert!(on(p, steps[2]) >= ConfigWrite, "{p:?}");
            assert_eq!(on(p, steps[3]), Unclassified, "{p:?}");
        }
    }

    #[test]
    fn round5_item10_windows_cmd_characters_are_unclassified() {
        expect(&[
            ("git status & calc", Unclassified, Unclassified),
            ("git status | grep x", Unclassified, Unclassified),
            ("git status && git log", Unclassified, Unclassified),
            // Round 7: a shell command that writes a file is `unclassified`.
            ("git log > out.txt", Unclassified, Unclassified),
            ("cat < a.txt", Unclassified, Unclassified),
            ("git log --format=%H", Unclassified, Unclassified),
            ("git status ^& calc", Unclassified, Unclassified),
            ("git commit -m \"a\" \"", Unclassified, Unclassified),
            ("git commit -m 'a\"b'", Unclassified, Unclassified),
            ("git status", ReadOnly, ReadOnly),
            ("git commit -m \"a b\"", Unclassified, Unclassified),
        ]);
    }

    #[test]
    fn round5_item11_git_history_rewrites_are_destructive() {
        both(
            &[
                "git rebase main",
                "git rebase --onto main a b",
                "git rebase --continue",
                "git commit --amend -m x",
                "git commit --amend --no-edit",
                "git commit --am -m x",
                "git reset",
                "git reset --soft main",
                "git reset --mixed main",
                "git reset HEAD a.txt",
                "git reset --hard",
                "git filter-branch --tree-filter true HEAD",
                "git replace a b",
                "git update-ref refs/heads/x HEAD",
                "git update-ref -d refs/heads/x",
                "git pull",
                "git pull --rebase",
                "git pull -r origin main",
                "git pull --rebase=merges",
                "git pull --no-rebase --rebase",
            ],
            DestructiveCommand,
        );
        // Round 7: the rest of commit and pull is not in the exact table.
        both(
            &[
                "git commit -m x",
                "git pull --no-rebase",
                "git pull --rebase=false origin main",
            ],
            Unclassified,
        );
        both(&["git pull --force"], DestructiveCommand);
        both(&["git push --force"], ForcePush);
    }

    #[test]
    fn round5_item12_long_option_lookup_is_fast() {
        // The reviewer's input: 2300 abbreviated long options (16 KiB, under 4096 words).
        // Round 9 (audit): abbreviations are not read; the full name `--raw` is.
        let cmd = format!("git log {}", "--raw ".repeat(2_300).trim_end());
        assert!(cmd.len() <= MAX_INPUT_BYTES);
        for p in PLATFORMS {
            let t = Instant::now();
            let class = on(p, &cmd);
            assert!(t.elapsed() < budget(), "{p:?} {:?}", t.elapsed());
            assert_eq!(class, ReadOnly, "{p:?}");
        }
        assert_fast(&[
            format!("git log {}", "--no-ab ".repeat(2_000)),
            format!("git fetch {}", "--pru ".repeat(2_500)),
            format!("rg {}", "--hidd ".repeat(2_500)),
        ]);
    }

    #[test]
    fn round5_working_directory_and_shell_wrappers_are_unclassified() {
        both(
            &[
                "env -C .. git status",
                "env --chdir=.. git status",
                "env -C.. git status",
                "env -S 'git status'",
                "env --split-string='git status'",
                "sudo -i git status",
                "sudo -s git status",
                "sudo --login git status",
                "doas -C x git status",
            ],
            Unclassified,
        );
        both(&["env CI=1 git status"], ReadOnly);
        // Round 9 (audit): `sudo` is not an audited wrapper.
        both(&["sudo git status"], Unclassified);
    }

    #[test]
    fn round5_suggestions_provider_paths_and_posix_syntax_are_unclassified() {
        both(
            &[
                "Get-Content HKCU:\\Software\\x",
                "Get-Content -Path HKLM:\\SOFTWARE\\x",
                "gc Cert:\\CurrentUser",
                "Get-Content Registry::HKEY_CURRENT_USER\\x",
                "echo $[1+1]",
                "echo \"$[x]\"",
                "rm !(keep)",
                "ls @(a|b)",
                "ls +(a)",
                "ls ?(a)",
                "ls *(a)",
                "a=(x y)",
            ],
            Unclassified,
        );
    }

    // ---- round 6: exact shapes -------------------------------------------------------------

    #[test]
    fn round6_b1_wildcards_in_writing_commands_are_unclassified() {
        both(
            &[
                "cp evil.cfg .gi[t]/confi[g]",
                "cp evil.cfg .git*/config",
                "mv x .gi?/config",
                "tee .gi[t]/hook[s]/pre-commit",
                "touch .githu[b]/workflow[s]/ci.yml",
                "chmod +x .gi[t]/hooks/*",
                "mkdir .gi[t]/x",
                "ln -s x .gi[t]/config",
                "echo x > .gi[t]/config",
                "git ls-files > .gi[t]/info/x",
                "bash -c 'cp evil.cfg .gi[t]/confi[g]'",
                "sudo cp evil.cfg .gi[t]/config",
                // PowerShell cmdlets expand `-Path` wildcards even when quoted.
                "powershell -Command \"Copy-Item evil.cfg '.gi[t]/confi[g]'\"",
                "powershell -Command \"Set-Content -Path '.gi[t]/config' -Value x\"",
            ],
            Unclassified,
        );
        // Round 8: reading with a wildcard is `unclassified` too (`*` is outside the allowlist).
        both(
            &["ls src/*.rs", "cat src/*.rs", "git log -- '*.rs'"],
            Unclassified,
        );
    }

    #[test]
    fn round6_b2_sed_only_exact_shapes() {
        // An unquoted comma is a PowerShell array (round 5): quoted, the range reads on both.
        expect(&[("sed -n 1,20p x", ReadOnly, Unclassified)]);
        // Round 8: quotes and `$` are outside the allowlist.
        both(&["sed -n '1,20p' x", "sed -n '3,$p' x"], Unclassified);
        both(
            &["sed -n 5p x", "sed 10q x", "sed -n 1p", "sed -n 1p a b"],
            ReadOnly,
        );
        both(
            &[
                // The reviewer's three scripts.
                "sed 's/[/]/;a/e' x",
                "sed ':a\ne touch pwned' x",
                "sed ':a;t a e touch pwned' x",
                // Any other script, option or form.
                "sed -i 1d x",
                "sed -i 's/a/b/' x",
                "sed --in-place 's/a/b/' x",
                "sed 's/a/b/' x",
                "sed -n p x",
                "sed -n /x/p x",
                "sed -n 1,/x/p x",
                "sed -n 1p -i x",
                "sed -n 1p --in-place x",
                "sed -E 1q x",
                "sed -e 1q x",
                "sed --quiet 1p x",
                "sed 1d x",
                "sed -n 1q x",
                "sed 1p x",
                "sed -n 1pw x",
                "sed",
            ],
            Unclassified,
        );
    }

    #[test]
    fn round6_b3_curl_wget_and_gh_downloads_are_unclassified() {
        both(
            &[
                "curl https://e.invalid",
                "curl -o \"#1\" \"https://e.invalid/[1-2]\"",
                "curl -o '#1' 'https://e.invalid/{config,HEAD}'",
                "curl -o x https://e.invalid",
                "curl --output-dir .. -O https://e.invalid/x",
                "curl -D h.txt https://e.invalid",
                "curl -c jar https://e.invalid",
                "curl -K cfg",
                "curl.exe https://e.invalid",
                "wget https://e.invalid",
                "wget -O x https://e.invalid",
                "wget -qO- https://e.invalid",
                "gh run download 1",
                "gh run download 1 -D out",
                "gh release download v1",
                "gh release download v1 -D out",
                "bash -c 'curl https://e.invalid'",
                "powershell -Command \"curl https://e.invalid\"",
            ],
            Unclassified,
        );
    }

    #[test]
    fn round6_b4_git_fetch_is_unclassified() {
        // Round 7: no fetch is in the exact table; pruning ones delete refs (B3).
        both(
            &["git fetch", "git fetch origin", "git fetch upstream-2"],
            Unclassified,
        );
        both(
            &[
                "git fetch --prune",
                "git fetch -p origin",
                "git fetch --prune-tags origin",
                "git fetch -P origin",
            ],
            DestructiveCommand,
        );
        both(
            &[
                "git fetch --refmap= origin",
                "git fetch --refmap=x origin",
                "git fetch origin main",
                "git fetch origin main:main",
                "git fetch origin +main:main",
                "git fetch origin 'refs/heads/*:refs/remotes/o/*'",
                "git fetch --all",
                "git fetch --force origin",
                "git fetch -- origin",
                "git fetch ../other",
                "git fetch https://e.invalid/r",
                "git fetch -q origin",
            ],
            Unclassified,
        );
        // Refspec wildcards are not read for push either.
        both(
            &["git push origin 'refs/heads/*:refs/heads/*'"],
            Unclassified,
        );
    }

    #[test]
    fn round6_git_mv_switch_clone_and_checkout() {
        // Round 7: `git mv` is not in the exact table; into protected paths it is still named.
        both(
            &["git mv a.txt b.txt", "git mv -v a.txt b.txt"],
            Unclassified,
        );
        let mut failures = Vec::new();
        for cmd in [
            "git mv config .git",
            "git mv HEAD evil",
            "git mv x .git/hooks/pre-commit",
            "git mv x .github/workflows/ci.yml",
            "git mv x evil/config",
        ] {
            for p in PLATFORMS {
                let (got, reasons) = classify_command_on(cmd, 0, p);
                let protected = reasons
                    .iter()
                    .any(|r| r.contains("protected configuration"));
                if got != Unclassified || (p == Platform::Unix && !protected) {
                    failures.push(format!("{p:?} {cmd}: {got:?} {reasons:?}"));
                }
            }
        }
        assert!(failures.is_empty(), "{}", failures.join("\n"));
        both(
            &[
                "git mv -f a b",
                "git mv -k a b",
                "git mv a b c",
                "git mv a",
                "git switch main",
                "git switch -c feat origin/main",
                "git switch --detach HEAD~1",
                "git clone https://e.invalid/r.git",
                "git clone https://e.invalid/r.git d",
            ],
            Unclassified,
        );
        both(
            &["git switch -c feat", "git checkout -b feat"],
            Unclassified,
        );
        both(
            &[
                "git checkout main",
                "git checkout -b feat origin/main",
                "git checkout --detach main",
                "git checkout -t origin/x",
            ],
            DestructiveCommand,
        );
    }

    #[test]
    fn round6_cd_into_protected_directory_is_config_write() {
        let mut failures = Vec::new();
        for cmd in [
            "cd .git",
            "cd .git/hooks",
            "cd .GIT",
            "cd .git.",
            "cd sub/.git",
            "cd .github",
            "cd .github/workflows",
            "cd evil/HEAD",
            "Set-Location .git",
        ] {
            for p in PLATFORMS {
                let (got, reasons) = classify_command_on(cmd, 0, p);
                let ok = match p {
                    Platform::Unix => got == ConfigWrite,
                    Platform::Windows => got >= ConfigWrite,
                };
                if !ok {
                    failures.push(format!("{p:?} {cmd}: {got:?} {reasons:?}"));
                }
            }
        }
        assert!(failures.is_empty(), "{}", failures.join("\n"));
        both(&["cd src"], ReadOnly);
        // Round 8: `;` is outside the allowlist.
        both(&["cd src; ls", "cd .git; ls"], Unclassified);
    }

    // ---- round 7: shell commands never edit; tiny exact tables -----------------------------

    #[test]
    fn round7_b1_zsh_equals_and_tilde_expansion_are_unclassified() {
        both(
            &[
                "=rg foo",
                "=git push",
                "ls =rg",
                "cat =ls",
                "echo =x",
                "sudo =rg foo",
                "bash -c '=rg foo'",
                "ls --x=~/y",
                "ls a:~/b",
                "~/bin/rg foo",
                "cat ~",
            ],
            Unclassified,
        );
        // `=` inside a word or quoted is text.
        both(&["rg -e=x foo"], ReadOnly);
        // Round 10: echo words are identifiers (`=` is not in one).
        both(&["echo a=b"], Unclassified);
        // Round 8: quotes are outside the allowlist.
        both(&["echo '=x'"], Unclassified);
    }

    #[test]
    fn round7_b2_downloads_and_clones_are_unclassified() {
        both(
            &[
                "Invoke-WebRequest https://e.invalid -OutFile out",
                "Invoke-WebRequest -Uri https://e.invalid -OutFile src",
                "Invoke-WebRequest https://e.invalid -OutFile .github",
                "iwr https://e.invalid -OutFile .git",
                "Invoke-RestMethod https://e.invalid -OutFile x",
                "irm https://e.invalid",
                "powershell -Command \"Invoke-WebRequest https://e.invalid -OutFile x\"",
                "gh repo clone o/r",
                "gh repo clone o/r dir",
                "gh pr checkout 6",
                "git clone https://e.invalid/r.git",
            ],
            Unclassified,
        );
    }

    #[test]
    fn round7_b3_ref_pruning_and_forced_resets_are_destructive() {
        both(
            &[
                "git worktree add -B feat ../wt",
                "git worktree add -Bfeat ../wt",
                "git worktree add -f ../wt",
                "git worktree add --force ../wt",
                "git remote prune origin",
                "git remote prune -n origin",
                "git remote update -p",
                "git remote update --prune origin",
                "git pull --prune --no-rebase",
                "git pull -p --no-rebase",
                "git fetch --prune",
                "git fetch -pq origin",
                "git submodule update --force",
                "git submodule update -f",
                "git submodule update --rebase",
                "git submodule update --init --rebase",
            ],
            DestructiveCommand,
        );
        both(
            &[
                "git worktree add ../wt",
                "git remote update",
                "git submodule update --init",
                "git submodule set-url sub https://e.invalid/r.git",
                "git submodule sync",
                "git branch -m a b",
            ],
            Unclassified,
        );
    }

    #[test]
    fn round7_b4_git_rm_is_unclassified() {
        both(
            &[
                "git rm ../x",
                "git rm ':(top)x'",
                "git rm ':(top,glob)**/*.rs'",
                "git rm .github/workflows/ci.yml",
                "git rm -- '*.rs'",
                "git rm x",
                "git rm --cached x",
                "git add .",
                "git add -A",
            ],
            Unclassified,
        );
        // Recursive or forced removal stays `destructive_command`.
        both(&["git rm -r src", "git rm -f x"], DestructiveCommand);
    }

    #[test]
    fn round7_b6_moves_into_a_protected_directory_are_unclassified() {
        let mut failures = Vec::new();
        for cmd in [
            "mv workflows .github",
            "mv workflows .github/",
            "cp -r workflows .github",
            "ln -s x .github",
            "git mv workflows .github",
            "mv hooks .git",
            "cp config .git",
        ] {
            for p in PLATFORMS {
                let (got, reasons) = classify_command_on(cmd, 0, p);
                let protected = reasons
                    .iter()
                    .any(|r| r.contains("protected configuration"));
                if got != Unclassified || (p == Platform::Unix && !protected) {
                    failures.push(format!("{p:?} {cmd}: {got:?} {reasons:?}"));
                }
            }
        }
        assert!(failures.is_empty(), "{}", failures.join("\n"));
        both(
            &[
                "Move-Item x .github",
                "Copy-Item x .github",
                "Rename-Item x .github",
            ],
            Unclassified,
        );
    }

    /// Every shell command that writes, moves, copies, links or creates a path.
    const WRITING_COMMANDS: &[&str] = &[
        "cp a b",
        "cp -a src dst",
        "mv a b",
        "ln -s a b",
        "ln a b",
        "tee a.txt",
        "echo x | tee a.txt",
        "touch a",
        "mkdir a",
        "mkdir -p a/b",
        "chmod +x a",
        "rm a.txt",
        "rmdir a",
        "New-Item -ItemType File x",
        "New-Item -ItemType Directory x",
        "Set-Content x.txt hi",
        "Add-Content x.txt hi",
        "Out-File x.txt",
        "Copy-Item a b",
        "Move-Item a b",
        "Rename-Item a b",
        "Remove-Item a.txt",
        "Invoke-WebRequest https://e.invalid -OutFile x",
        "Invoke-RestMethod https://e.invalid -OutFile x",
        "echo x > a.txt",
        "echo x >> a.txt",
        "cat a > b",
        "git log > out.txt",
        "> out.txt",
        "sed -i 's/a/b/' x",
        "cargo fmt",
        "go build -o bin/app .",
        "sort -o out.txt in.txt",
        "find . -fprint out.txt",
        "bash -c 'cp a b'",
        "powershell -Command \"Copy-Item a b\"",
    ];

    #[test]
    fn round7_shell_commands_never_get_workspace_edit() {
        both(WRITING_COMMANDS, Unclassified);
    }

    #[test]
    fn round7_read_only_is_an_exact_table() {
        both(
            &[
                "git status",
                "git diff",
                "git diff --stat",
                "git log --oneline",
                "git show HEAD",
                "rg foo",
                "grep -n foo a.txt",
                "ls",
                "ls src",
                "cat a.txt",
                "head -n 5 a.txt",
                "tail a.txt",
                "wc -l a.txt",
                "find . -name x",
                "Get-Content a.txt",
                "Get-ChildItem src",
                "Select-String foo a.txt",
                "pwd",
                "echo hi",
            ],
            ReadOnly,
        );
        both(
            &[
                // Print the environment (tokens).
                "env",
                "printenv",
                "printenv HOME",
                "Get-ChildItem env:",
                "gci Env:\\",
                "Get-Content env:PATH",
                "set",
                "export",
                // Not in the table.
                "git ls-remote",
                "git ls-remote origin",
                "git help -w log",
                "git help log",
                "git --help",
                "git --version",
                "git branch",
                "git tag -l",
                "git config --get user.email",
                "git remote -v",
                "git grep foo",
                "gh pr view 6",
                "gh api repos/o/r",
                "gh issue list",
                "git diff --no-index a b",
                "git diff --no-index -- a ../b",
                "git show --output=x HEAD",
                "git diff --ext-diff",
                "rg --pre cat foo",
                "rg --pre=cat foo",
                "grep --pre cat foo",
                "find . -exec ls {} \\;",
                "find . -execdir ls {} +",
                "find . -ok ls {} \\;",
                "find . -fls out",
                "find . -fprintf out x",
                "sort a.txt",
                "jq . a.json",
                "diff a b",
                "Test-Path x",
                "Get-Item x",
            ],
            Unclassified,
        );
    }

    #[test]
    fn round7_command_is_an_exact_table() {
        both(
            &[
                "cargo build",
                "cargo test",
                "cargo clippy",
                "cargo check",
                "npm test",
                "npm run build",
                "pnpm test",
                "pnpm run lint",
                "yarn test",
                "yarn run build",
                "pytest",
                "go test ./...",
                "dotnet build",
                "dotnet test",
                "make",
            ],
            Command,
        );
        both(
            &[
                "git add .",
                "git commit -m x",
                "git branch feat",
                "git branch -m a b",
                "git stash",
                "git checkout -b feat",
                "git switch -c feat",
                "git worktree add ../wt",
                "git remote add up https://e.invalid/r.git",
                "git remote rm up",
                "git pull --no-rebase",
                "git fetch",
                "git submodule update --init",
                "git submodule set-url sub https://e.invalid/r.git",
                "git submodule sync",
                "git tag v1",
                "git init x",
                "git restore --staged a",
                "gh pr checkout 6",
                "gh repo clone o/r",
                // Build and test tools outside the table.
                "go build ./...",
                "go vet ./...",
                "node --test",
                "bun test",
                "bun run build",
            ],
            Unclassified,
        );
        // History rewrites, ref deletions and pushes keep their class.
        both(&["git reset --hard", "git rebase main"], DestructiveCommand);
        both(&["git push --force"], ForcePush);
    }

    // ---- round 8: character allowlist ------------------------------------------------------

    #[test]
    fn round8_b1_heredoc_expansions_are_unclassified() {
        // The reviewer's forms (reconstructed from the review summary): bash expands `${x@P}`
        // (prompt expansion, which runs `$(...)` in the value) and `$[...]` inside an unquoted
        // heredoc body.
        both(
            &[
                "cat <<EOF\n${x@P}\nEOF",
                "cat <<EOF\n$[1+1]\nEOF",
                "cat <<EOF\n$[$(touch pwned)]\nEOF",
                "cat <<'EOF'\n${x@P}\nEOF",
                "git status <<EOF\nx\nEOF",
            ],
            Unclassified,
        );
    }

    #[test]
    fn round8_b2_descriptor_redirections_are_unclassified() {
        both(
            &[
                "echo x >&2x",
                "git log >&2x",
                "ls >&2",
                "ls 2>&1",
                "cat a.txt >&-",
                "cat a.txt <&0",
            ],
            Unclassified,
        );
    }

    /// The characters a command string may use (round 8): ASCII letters and digits,
    /// `. _ / - = : @ + , %` and single spaces between words.
    const SAFE_PUNCTUATION: &str = "._/-=:@+,%";

    #[test]
    fn round8_characters_outside_the_allowlist_are_unclassified() {
        let mut rows = Vec::new();
        for c in [
            '$', '`', '<', '>', '|', ';', '&', '\'', '"', '\\', '(', ')', '{', '}', '[', ']', '*',
            '?', '~', '!', '#', '\n', '\t', '\r', '^', '\u{0}', '\u{a0}', '\u{e9}', '\u{6e2c}',
            '\u{2013}', '\u{201c}',
        ] {
            assert!(!SAFE_PUNCTUATION.contains(c));
            rows.push(format!("ls a{c}b"));
            rows.push(format!("git status {c}"));
            rows.push(format!("{c}ls"));
        }
        for spacing in ["ls  src", " ls", "ls ", "", " "] {
            rows.push(spacing.to_owned());
        }
        let refs: Vec<&str> = rows.iter().map(String::as_str).collect();
        both(&refs, Unclassified);
    }

    #[test]
    fn round8_allowlisted_characters_keep_the_exact_tables() {
        expect(&[
            ("ls src/a.rs", ReadOnly, ReadOnly),
            ("cat a_b-c.txt", ReadOnly, ReadOnly),
            // Round 10: echo words are identifiers.
            ("echo user@host", Unclassified, Unclassified),
            ("git log --since=2.weeks", ReadOnly, ReadOnly),
            ("cargo +stable test", Unclassified, Unclassified),
            ("cargo test -p agentdock-policy", Command, Command),
            // `%` is a cmd special character and `,` a PowerShell array on Windows.
            ("git log --format=%H", Unclassified, Unclassified),
            ("ls a,b", ReadOnly, Unclassified),
            // `@` starts a PowerShell splat.
            // Round 10 (B4): `@` starts an argument file too.
            ("echo @x", Unclassified, Unclassified),
            ("git push --force", ForcePush, ForcePush),
            ("git push origin main", GitPush, GitPush),
        ]);
    }

    #[test]
    fn round8_destructive_detection_is_not_weakened() {
        // Without characters outside the allowlist the class is as before ...
        expect(&[
            ("rm -rf build", DestructiveCommand, Unclassified),
            ("git reset --hard", DestructiveCommand, DestructiveCommand),
            ("git push -f", ForcePush, ForcePush),
            ("git branch -D x", BranchDelete, BranchDelete),
            ("gh pr merge 6 --squash", PrMerge, PrMerge),
            (
                "Remove-Item -Recurse build",
                DestructiveCommand,
                DestructiveCommand,
            ),
        ]);
        // ... and with them it is `unclassified`, the strictest class (never lower).
        both(
            &[
                "echo ok; rm -rf /",
                "find . -exec rm -rf {} ;",
                "ls | xargs rm -rf",
                "true && git push --force",
                "cat <<EOF\ngit push --force\nEOF",
                "bash -c 'git push -f'",
            ],
            Unclassified,
        );
    }

    #[test]
    fn round8_compound_commands_are_unclassified() {
        both(
            &[
                "cd src && cargo test",
                "cargo test | tail",
                "cargo test > out.txt",
                "cargo test; ls",
                "(cd src && ls)",
                "git status && git log",
            ],
            Unclassified,
        );
    }

    #[test]
    fn round8_n1_xargs_is_unclassified() {
        both(
            &["xargs ls", "xargs -n1 ls", "xargs rm", "xargs"],
            Unclassified,
        );
    }

    #[test]
    fn round8_n4_git_signature_formats_are_unclassified() {
        both(
            &[
                "git log --format=%G",
                "git log --format=%GS",
                "git log --pretty=format:%GK",
                "git show --format=%GG HEAD",
                "git log --pretty=tformat:%Gs",
            ],
            Unclassified,
        );
        // Round 9 (B4): any format string is `unclassified`.
        expect(&[("git log --format=%H", Unclassified, Unclassified)]);
    }

    #[test]
    fn round8_n8_symlink_following_reads_are_unclassified() {
        both(
            &[
                "grep -R foo src",
                "grep -rR foo src",
                "grep -nR foo src",
                "grep --dereference-recursive foo src",
                "rg --follow foo",
                "rg -L foo",
                "rg -iL foo",
                "find -L src",
                "find src -follow",
            ],
            Unclassified,
        );
        both(
            &["rg foo", "grep -n foo a.txt", "find src -name x"],
            ReadOnly,
        );
    }

    #[test]
    fn round8_n10_git_push_remote_is_a_name() {
        both(
            &[
                "git push https://e.invalid/r.git main",
                "git push ../other main",
                "git push /tmp/r main",
                "git push git@host:r.git main",
                "git push file:/x main",
                "git push -- origin main",
                "git push C:/r main",
            ],
            Unclassified,
        );
        both(
            &[
                "git push origin main",
                "git push up-stream feat",
                "git push",
            ],
            GitPush,
        );
    }

    #[test]
    fn round8_b4_git_diff_with_two_paths_is_unclassified() {
        both(&["git diff a b", "git diff a.txt ../b.txt"], Unclassified);
        both(
            &[
                "git diff -- a b",
                "git diff HEAD",
                "git diff",
                "git diff --stat",
            ],
            ReadOnly,
        );
    }

    #[test]
    fn round8_b6_gh_with_local_files_is_unclassified() {
        both(
            &[
                "gh pr create --title x --body-file b.md",
                "gh pr create --body-file=b.md --title x",
                "gh pr create -F b.md -t x",
                "gh pr create -dF b.md -t x",
                "gh pr create -t x -b y -T tpl.md",
                "gh issue create -t x -F b.md",
                "gh issue comment 6 --body-file b.md",
                "gh pr review 6 --approve -F b.md",
                "gh api repos/o/r/issues --input body.json",
                "gh api repos/o/r/issues -F body=@b.md",
                "gh api repos/o/r/issues -f body=@b.md",
                "gh release create v1 a.zip",
                "gh release create v1 --notes-file n.md",
                "gh release upload v1 a.zip",
                "gh gist create a.txt",
                "gh gist edit 1",
                "gh gist list",
                "gh gist view 1",
                "gh codespace list",
                "gh cs ssh",
                "gh attestation verify a.tgz",
                "gh ssh-key add k.pub",
                "gh gpg-key add k.asc",
                "gh workflow run ci -F x=@f",
            ],
            Unclassified,
        );
        expect(&[
            ("gh pr merge 6 --squash", PrMerge, PrMerge),
            ("gh pr create --title x --body y", PrWrite, PrWrite),
            ("gh pr comment 6 --body x", PrWrite, PrWrite),
            (
                "gh api -X POST repos/o/r/issues -f title=x",
                ExternalWrite,
                ExternalWrite,
            ),
        ]);
    }

    // ---- round 9 ------------------------------------------------------------------------

    /// Round 9 (B1): only the exact devices `/dev/null`, `/dev/stdin`, `/dev/stdout`,
    /// `/dev/stderr` and `/dev/fd/<digits>` skip P4-1; any other `/dev/` path is
    /// `unclassified` (`/dev/fd/..` used to leave the workspace without a check).
    #[test]
    fn round9_b1_dev_paths_are_exact() {
        both(
            &[
                "cat /dev/fd/../../../etc/passwd",
                "cat /dev/fd/0/../../etc/passwd",
                "head /dev/fd/",
                "cat /dev/fd/3x",
                "cat /dev/tty",
                "cat /dev/sda",
                "wc /dev/./null",
                "cat /DEV/FD/../x",
                "grep foo /dev/stdin/..",
            ],
            Unclassified,
        );
        // Round 14: devices were devices on Unix only. Round 15 (direction change): there is no
        // device exception; every `/dev` path is `unclassified` in the POSIX dialect, on both
        // platforms (it was `read_only` on Unix).
        both(
            &[
                "cat /dev/null",
                "cat /dev/stdin",
                "cat /dev/fd/0",
                "head -n 1 /dev/fd/12",
            ],
            Unclassified,
        );
    }

    /// Round 9 (B2): options that read a list of paths (`--files0-from`) are not allowed.
    #[test]
    fn round9_b2_path_list_options_are_unclassified() {
        both(
            &[
                "wc --files0-from=list.txt",
                "wc --files0-from list.txt",
                "wc -l --files0-from=-",
                "find . -files0-from list.txt",
                "find -files0-from list.txt -name x",
            ],
            Unclassified,
        );
        both(&["wc -l a.txt", "find . -name x"], ReadOnly);
    }

    /// Round 9 (B3): every option that follows links is `unclassified`; on PowerShell any
    /// recursion is (Windows PowerShell 5.1 has no `-FollowSymlink` switch to tell).
    #[test]
    fn round9_b3_link_following_options_are_unclassified() {
        both(
            &[
                "ls -RL",
                "ls -R --dereference",
                "ls -L src",
                "ls -H src",
                "ls -lL src",
                "ls --dereference-command-line src",
                "ls --dereference-command-line-symlink-to-dir src",
                "find -H src",
                "find -L src -name x",
                "find src -follow",
                "find src -xtype f",
                "find src -readable",
                "rg -L foo",
                "rg --follow foo",
                "grep -R foo src",
                "grep --dereference-recursive foo src",
            ],
            Unclassified,
        );
        expect(&[
            (
                "Get-ChildItem -Recurse -FollowSymlink",
                Unclassified,
                Unclassified,
            ),
            ("Get-ChildItem -Recurse src", Unclassified, Unclassified),
            ("gci -Depth 2", Unclassified, Unclassified),
            (
                "Get-ChildItem -FollowSymlink src",
                Unclassified,
                Unclassified,
            ),
            ("ls -R src", ReadOnly, Unclassified),
            ("Get-ChildItem src", ReadOnly, ReadOnly),
        ]);
        both(
            &["grep -r foo src", "rg --no-follow foo", "find src -type f"],
            ReadOnly,
        );
    }

    /// Round 9 (B4): `--format` and `--pretty` take a built-in name only; any format string
    /// (`%`, `format:`, `tformat:`) or other name is `unclassified`.
    #[test]
    fn round9_b4_git_formats_are_named_only() {
        both(
            &[
                "git log --format=%+G",
                "git log --format=%-G",
                "git log --format=%H",
                "git log --pretty=format:%h",
                "git log --pretty=tformat:%h",
                "git show --format=format:x HEAD",
                "git log --format=myalias",
                "git log --pretty=email",
                "git log --pretty=mboxrd",
                "git log --format=",
            ],
            Unclassified,
        );
        both(
            &[
                "git log --oneline",
                "git log --pretty=oneline",
                "git log --format=fuller",
                "git show --format=raw HEAD",
                "git log --pretty=reference",
            ],
            ReadOnly,
        );
    }

    /// Round 9 (B5): `go test` takes `-mod=readonly|vendor` only and local packages only
    /// (`.` or `./...`).
    #[test]
    fn round9_b5_go_test_is_local_only() {
        both(
            &[
                "go test -mod=mod example.com/x",
                "go test example.com/x",
                "go test -mod=mod .",
                "go test -mod mod .",
                "go test -mod=x .",
                "go test ../other",
                "go test std",
                "go test all",
                "go test -c ./...",
                "go test -o x.test ./...",
                "go test -coverprofile=c.out ./...",
                "go test -coverpkg=example.com/x ./...",
                "go test x_test.go",
            ],
            Unclassified,
        );
        both(
            &[
                "go test",
                "go test .",
                "go test ./...",
                "go test ./pkg/...",
                "go test -mod=readonly ./...",
                "go test -mod=vendor .",
                "go test -mod vendor .",
                "go test -run TestX -count=1 ./pkg",
            ],
            Command,
        );
    }

    /// Round 9 (extra): response files (`@file`), `npm run env`, `yarn run env` and
    /// `gh auth token`.
    #[test]
    fn round9_extras_response_files_env_and_tokens() {
        both(
            &[
                "pytest @args.txt",
                "pytest -q @args.txt",
                "python -m pytest @args.txt",
                "dotnet test @x.rsp",
                "dotnet build @x.rsp",
                "npm run env",
                "yarn run env",
                "pnpm run env",
                "gh auth token",
                "gh auth token --hostname github.com",
            ],
            Unclassified,
        );
        both(
            &[
                "pytest tests",
                "dotnet test",
                "npm run build",
                "yarn run lint",
            ],
            Command,
        );
    }

    /// Round 9 (audit): wrappers, shells and `powershell` keep a low class only in their
    /// audited forms; elsewhere a low class becomes `unclassified` (severe classes stay).
    #[test]
    fn round9_audit_wrappers_and_shells() {
        both(
            &[
                "sudo cat a.txt",
                "doas cat a.txt",
                "nice cat a.txt",
                "nice -n 5 cargo test",
                "nohup cargo test",
                "setsid cat a.txt",
                "stdbuf -o0 cat a.txt",
                "exec cat a.txt",
                "command cat a.txt",
                "command -v ls",
                "busybox cat a.txt",
                "winpty cat a.txt",
                "time -p cargo test",
                "env -i cat a.txt",
                "env -u HOME cat a.txt",
                "zsh -c ls",
                "fish -c ls",
                "ksh -c ls",
                "bash --debugger -c ls",
                "bash -i -c ls",
                "bash -o posix -c ls",
                "bash -O extglob -c ls",
                "powershell -Command Get-Location",
                "pwsh -c Get-Location",
                "powershell -NoProfile -Sta -Command Get-Location",
                "powershell -NoProfile -ExecutionPolicy Bypass -Command Get-Location",
                "git -p log",
                "git --paginate log",
                "git --list-cmds=main log",
                "git --namespace=x log",
                "cargo +nightly test",
                "tail -f a.txt",
                "tail -F a.txt",
                "tail --follow a.txt",
            ],
            Unclassified,
        );
        expect(&[
            ("sudo rm -rf /", DestructiveCommand, Unclassified),
            ("nice git push --force origin main", ForcePush, ForcePush),
            ("nohup git push origin :feature", BranchDelete, BranchDelete),
            ("sudo git push --force origin main", ForcePush, ForcePush),
            ("bash -c ls", ReadOnly, ReadOnly),
            ("sh -ec ls", ReadOnly, ReadOnly),
            ("dash -c ls", ReadOnly, ReadOnly),
            ("bash --norc --noprofile -c ls", ReadOnly, ReadOnly),
            (
                "powershell -NoProfile -NonInteractive -Command Get-ChildItem",
                ReadOnly,
                ReadOnly,
            ),
            ("git --no-pager log", ReadOnly, ReadOnly),
            ("git -P log --oneline", ReadOnly, ReadOnly),
            ("timeout 60 cargo test", Command, Command),
            ("timeout -s KILL 60 cargo test", Command, Command),
            ("time cargo test", Command, Command),
            ("env RUST_LOG=debug cargo test", Command, Command),
            ("RUST_BACKTRACE=1 cargo test", Command, Command),
            ("tail -n 5 a.txt", ReadOnly, ReadOnly),
        ]);
    }

    /// Round 9 (audit): option names are matched exactly (no abbreviations) in the audited
    /// read and command tables.
    #[test]
    fn round9_audit_options_are_exact_names() {
        both(
            &[
                "git log --onel",
                "git status --shor",
                "git diff --stat --name-onl",
                "Get-Content -Tot 5 a.txt",
                "Select-String -Patt foo a.txt",
            ],
            Unclassified,
        );
        both(
            &[
                "git log --oneline",
                "git status --short",
                "Get-Content -TotalCount 5 a.txt",
                "Select-String -Pattern foo a.txt",
            ],
            ReadOnly,
        );
    }

    // ---- round 10 -----------------------------------------------------------------------

    /// Round 10 (B3): `git status -u` / `--untracked-files` / `--ignored` list untracked or
    /// ignored files, walking directories (junctions included on Windows): not allowed. Other
    /// git commands that list untracked or ignored files are not `read_only` either.
    #[test]
    fn round10_b3_git_untracked_and_ignored_listings_are_unclassified() {
        both(
            &[
                "git status -uall",
                "git status -u",
                "git status -unormal",
                "git status --untracked-files",
                "git status --untracked-files=all",
                "git status --ignored",
                "git status --ignored=matching",
                "git status -s --ignored",
                "git ls-files -o",
                "git ls-files --others",
                "git ls-files -i --exclude-standard",
                "git clean -n",
                "git clean --dry-run",
            ],
            Unclassified,
        );
        expect(&[
            ("git status", ReadOnly, ReadOnly),
            ("git status -s", ReadOnly, ReadOnly),
        ]);
    }

    /// Round 10 (B4): any token of a `read_only` or `command` rule that starts with `@` or `~`
    /// (an argument file, a home directory), or holds `=@` / `=~`, is `unclassified`, option
    /// values included (`pytest -k @args.txt` expands the file).
    #[test]
    fn round10_b4_at_and_tilde_tokens_are_unclassified() {
        both(
            &[
                "pytest -k @args.txt",
                "pytest -m @x",
                "pytest @args.txt",
                "dotnet build -c @x.rsp",
                "dotnet test --filter @x",
                "cargo test @x",
                "cargo build -p @x",
                "npm run @x",
                "make @x",
                "git log --author=@x",
                "git log --grep @x",
                "grep -e @x src",
                "rg @x",
                "ls @x",
                "cat @x",
                "go test -run @x ./...",
                "echo @x",
            ],
            Unclassified,
        );
    }

    /// Round 10 (direction): every option value and positional of a `read_only` or `command`
    /// rule is a path (P4-1), a typed value (an integer, a listed name, or an identifier
    /// `[A-Za-z0-9_.-]+` that does not start with `-` or `.` and has no `..`), or a search
    /// pattern (grep, rg, Select-String). A value outside its type is `unclassified`.
    #[test]
    fn round10_value_types_are_enforced() {
        both(
            &[
                // Integers.
                "head -n x src/a.rs",
                "tail -c 1.5 src/a.rs",
                "grep -A x pat src",
                "rg -m x pat",
                "git log -n x",
                "git log --max-count=x",
                "find . -maxdepth x",
                "find . -mtime x",
                "cargo build -j x",
                "pytest --maxfail x",
                "go test -count x ./...",
                // Listed names.
                "git status --porcelain=v9",
                "git log --date=format:x",
                "git log --color=sometimes",
                "ls --sort=owner",
                "ls --format=custom",
                "wc --total=sometimes",
                "grep --binary-files=raw pat src",
                "rg --sort=size pat",
                "rg --engine=x pat",
                "find . -type x",
                "cargo build --message-format=x",
                "cargo test -- --format=x",
                "cargo clippy -- --cap-lints x",
                "pytest --tb=x",
                "go test -covermode x ./...",
                "dotnet build -v x",
                // Identifiers (no `/`, no leading `.` or `-`, no `..`, no `:`).
                "ls -I a/b",
                "ls --hide=.x",
                "grep --include=a/b pat src",
                "grep --exclude-dir=a..b pat src",
                "rg -g a/b pat",
                "rg -t a/b pat",
                "find . -name a/b",
                "find . -path ./src",
                "git log --author=a/b",
                "git log --since=a:b",
                "cargo build -p a/b",
                "cargo build --features a/b",
                "cargo test a/b",
                "cargo test -- a/b",
                "cargo clippy -- -D clippy::all",
                "npm run a.b/c",
                "make a/b",
                "make .x",
                "pytest -k a/b",
                "go test -run a/b ./...",
                "go test -tags a,b ./...",
                "dotnet build -c a/b",
                "dotnet build -f .x",
                "echo a/b",
                "timeout 5/x ls",
                "timeout -s a/b 5 ls",
                "TZ=America/New_York ls",
                "LANG=C:x ls",
                "LC_ALL=../x ls",
                "RUST_LOG=a/b cargo test",
                "NO_COLOR= ls",
                // Options without an audited value type.
                "rg --colors match:fg:red pat",
                "rg --type-add x:y pat",
                "rg --path-separator x pat",
                "find . -printf x",
                "find . -context x",
                "git log --relative=src",
                "pytest --deselect a.py",
            ],
            Unclassified,
        );
        // Typed values that fit.
        expect(&[
            ("head -n 5 src/a.rs", ReadOnly, ReadOnly),
            ("git log -n 5", ReadOnly, ReadOnly),
            ("git log --date=iso --author=alice", ReadOnly, ReadOnly),
            ("git status --porcelain=v1", ReadOnly, ReadOnly),
            ("grep -A 3 -e pat src", ReadOnly, ReadOnly),
            ("rg --sort path -t rust pat", ReadOnly, ReadOnly),
            ("find . -name a.rs -type f -maxdepth 2", ReadOnly, ReadOnly),
            ("cargo build -p agentdock-policy -j 4", Command, Command),
            ("cargo test policy -- --test-threads 1", Command, Command),
            ("cargo clippy -- -D warnings", Command, Command),
            ("npm run build", Command, Command),
            ("pytest -k test_x --maxfail 1 --tb short", Command, Command),
            ("go test -run TestX -count 1 ./...", Command, Command),
            ("make all", Command, Command),
            ("dotnet build -c Release -v q", Command, Command),
            ("TZ=UTC LANG=C.UTF-8 cargo test", Command, Command),
            ("timeout 30s cargo test", Command, Command),
            ("echo ok", ReadOnly, ReadOnly),
        ]);
    }

    // ---- round 11 -----------------------------------------------------------------------

    /// Round 11 (B1, G4): PowerShell splits a word that starts with one `-` at its first `.`:
    /// `-ex./../o/s.txt` reaches the program as `-ex` and `./../o/s.txt` (measured with pwsh
    /// 7.7 and Windows PowerShell 5.1, for native programs and cmdlets alike), so
    /// `grep -ex./../outside/secret.txt` reads outside the workspace. On Windows (read as
    /// PowerShell) such a word is `unclassified`, also after `--`.
    #[test]
    fn round11_b1_powershell_splits_a_dash_word_at_its_first_dot() {
        let split = [
            "grep -ex./../outside/secret.txt",
            "grep -e pat -- -x./../outside/secret.txt",
            "rg -- -x./../outside/secret.txt",
            "rg -ex./../outside/secret.txt",
            "cat -A./../outside/secret.txt",
            "head -n1./../outside/secret.txt",
            "grep -ex=./../outside/secret.txt",
            "grep -e/../../outside/secret.txt",
            "ls -x:-y./../outside",
            "git log -Sx./../outside",
            "Get-Content -Path./../outside/secret.txt",
            "Get-Content -LiteralPath./../outside/secret.txt",
            "Select-String -Pattern x -Path./../outside/secret.txt",
            "Get-ChildItem -Filter./../x",
        ];
        let mut failures = Vec::new();
        for cmd in split {
            let (got, reasons) = classify_command_on(cmd, 0, Platform::Windows);
            if got != Unclassified {
                failures.push(format!("Windows {cmd:?}: got {got:?} {reasons:?}"));
            }
        }
        assert!(failures.is_empty(), "{}", failures.join("\n"));
        // Words that PowerShell does not split keep their class: `--` options, a `-` followed
        // by a digit, words without a `.`.
        expect(&[
            ("git log --since=2.weeks", ReadOnly, ReadOnly),
            ("head -5 src/a.rs", ReadOnly, ReadOnly),
            ("grep -e pat src/a.rs", ReadOnly, ReadOnly),
            ("rg --glob=a.rs pat", ReadOnly, ReadOnly),
        ]);
    }

    /// Round 11 (extra): every segment after `::` in a pytest node id is an identifier; a test
    /// that fails when that check is removed.
    #[test]
    fn round11_pytest_node_id_segments_are_identifiers() {
        both(
            &[
                "pytest src/a.py::a=b",
                "pytest src/a.py::x/y",
                "pytest src/a.py::",
                "pytest src/a.py::.x",
                "pytest src/a.py::a..b",
                "pytest src/a.py::TestX::a=b",
            ],
            Unclassified,
        );
        expect(&[
            ("pytest src/a.py::TestX::test_y", Command, Command),
            ("pytest src/a.py::test_y", Command, Command),
        ]);
    }

    // ---- round 12 -----------------------------------------------------------------------

    /// Round 12 (B1): after `-Name:` and a space PowerShell binds the next word to `-Name`.
    /// Without a next word, or after a switch, the word is `unclassified`; with one it is the
    /// value (a path goes to P4-1, which `classify_command` does not consult).
    #[test]
    fn round12_b1_powershell_empty_attached_value() {
        expect(&[
            ("Get-ChildItem -Path:", Unclassified, Unclassified),
            ("gci -LiteralPath:", Unclassified, Unclassified),
            ("Get-Content -Path:", Unclassified, Unclassified),
            ("Get-ChildItem -Force: src", Unclassified, Unclassified),
            ("Get-ChildItem src -Force:", Unclassified, Unclassified),
            ("Get-ChildItem -Filter: *.rs", Unclassified, Unclassified),
            ("Get-ChildItem -Path: src", ReadOnly, ReadOnly),
            ("Get-ChildItem -Filter: x src", ReadOnly, ReadOnly),
            ("Get-Content -TotalCount: 3 a.rs", ReadOnly, ReadOnly),
            (
                "Get-Content -TotalCount: x a.rs",
                Unclassified,
                Unclassified,
            ),
        ]);
    }

    /// Move destinations of a Codex `changes` entry, in every position the entry may carry one
    /// (top level, and inside `add`, `update` and `delete`): each non-null one is checked as a
    /// written path, and a malformed or contradictory one is `unclassified`. Every row has a
    /// precondition: the same shape with an ordinary destination inside the workspace.
    mod codex_move_destinations {
        use std::fs;
        use std::path::PathBuf;

        use agentdock_policy::classify::{
            classify_permission_with_path, Classification, Platform, PolicyClass,
        };
        use agentdock_policy::path_scope::{PathIntent, ScopeDecision, ScopedPath, WorkspaceScope};
        use agentdock_policy::rules::{exclude_from_auto, PolicyDecision};
        use serde_json::{json, Value};

        use super::PLATFORMS;

        struct Ws {
            _tmp: tempfile::TempDir,
            repo: PathBuf,
            outside: PathBuf,
            scope: WorkspaceScope,
            base: ScopedPath,
        }

        fn ws() -> Ws {
            let tmp = tempfile::Builder::new()
                .prefix("agent dock 測試-")
                .tempdir()
                .unwrap();
            let root = dunce::canonicalize(tmp.path()).unwrap();
            let repo = root.join("repo");
            let outside = root.join("outside");
            fs::create_dir_all(&repo).unwrap();
            fs::create_dir_all(&outside).unwrap();
            fs::write(repo.join("a.txt"), "x").unwrap();
            let scope = WorkspaceScope::new(std::slice::from_ref(&repo)).unwrap();
            let base = match scope.check(repo.to_str().unwrap(), None, PathIntent::Cwd) {
                ScopeDecision::Allow(p) => p,
                other => panic!("repo root not allowed: {other:?}"),
            };
            Ws {
                _tmp: tmp,
                repo,
                outside,
                scope,
                base,
            }
        }

        /// An edit of `a.txt` whose only change entry is `change`.
        fn run(w: &Ws, change: &Value, platform: Platform) -> Classification {
            let call = json!({"toolCallId": "x", "kind": "edit",
                              "locations": [{"path": w.repo.join("a.txt").to_str().unwrap()}],
                              "rawInput": {"changes": {"a.txt": change}}});
            let path = std::env::join_paths([&w.outside]).unwrap();
            classify_permission_with_path(&call, &w.scope, &w.base, platform, Some(&path))
        }

        fn decision<'a>(c: &'a Classification, raw: &str) -> Option<&'a ScopeDecision> {
            c.paths.iter().find(|(p, _)| p == raw).map(|(_, d)| d)
        }

        /// Destinations outside the workspace, in the spellings of the host.
        fn outside(w: &Ws) -> Vec<String> {
            let mut v = vec![
                w.outside.join("x.txt").to_str().unwrap().to_owned(),
                "../../x".to_owned(),
                "../outside/x.txt".to_owned(),
            ];
            if cfg!(windows) {
                let drive = w.repo.to_str().unwrap().chars().next().unwrap();
                let other = if drive.eq_ignore_ascii_case(&'Z') {
                    'Y'
                } else {
                    'Z'
                };
                v.extend([
                    r"..\..\x".to_owned(),
                    r"..\outside\x.txt".to_owned(),
                    r"\\server\share\x".to_owned(),
                    format!(r"\\?\{}", w.outside.join("x.txt").to_str().unwrap()),
                    format!(r"{other}:\x"),
                    format!("{other}:x"),
                ]);
            } else {
                v.extend(["//server/share/x".to_owned(), "/x".to_owned()]);
            }
            v
        }

        /// The change shapes that carry a destination `d` in one position.
        fn shapes(d: &Value) -> Vec<(&'static str, Value)> {
            vec![
                (
                    "null top, update.move_path",
                    json!({"type": "update", "move_path": null, "update": {"move_path": d}}),
                ),
                (
                    "untagged null top, update.move_path",
                    json!({"move_path": null, "update": {"move_path": d}}),
                ),
                (
                    "update.move_path with a diff",
                    json!({"update": {"unified_diff": "@@", "move_path": d}}),
                ),
                ("top move_path", json!({"type": "update", "move_path": d})),
                (
                    "add.move_path",
                    json!({"add": {"content": "x", "move_path": d}}),
                ),
                (
                    "null top, add.move_path",
                    json!({"move_path": null, "add": {"move_path": d}}),
                ),
                ("delete.move_path", json!({"delete": {"move_path": d}})),
                (
                    "typed delete, delete.move_path",
                    json!({"type": "delete", "delete": {"move_path": d}}),
                ),
            ]
        }

        /// The shapes a move may legitimately use (an update), against those it may not.
        fn legit(name: &str) -> bool {
            !name.contains("add") && !name.contains("delete")
        }

        #[test]
        fn every_destination_outside_is_checked_and_unclassified() {
            let w = ws();
            let mut rows = 0;
            for d in outside(&w) {
                for (name, change) in shapes(&json!(d)) {
                    for p in PLATFORMS {
                        let c = run(&w, &change, p);
                        let why = format!("{name} {d} {p:?}: {:?} {:?}", c.class, c.reasons);
                        assert_eq!(c.class, PolicyClass::Unclassified, "{why}");
                        assert!(
                            decision(&c, &d).is_some_and(|x| !matches!(x, ScopeDecision::Allow(_))),
                            "destination not checked or allowed: {why} {:?}",
                            c.paths
                        );
                        assert!(c.exclusions.delete_or_move, "{why}");
                        let approve = PolicyDecision::Approve {
                            rule_id: "ui.auto.x".to_owned(),
                        };
                        assert_eq!(
                            exclude_from_auto(approve, c.class, &c.exclusions),
                            PolicyDecision::AskUser,
                            "{why}"
                        );
                        rows += 1;
                    }
                }
            }
            assert!(rows >= 80, "{rows}");
        }

        /// Precondition of the table above: an update moving to `b.txt` is an ordinary edit,
        /// with `b.txt` checked and allowed; an add or delete carrying one is not.
        #[test]
        fn inside_destination_is_an_edit_only_on_an_update() {
            let w = ws();
            for (name, change) in shapes(&json!("b.txt")) {
                for p in PLATFORMS {
                    let c = run(&w, &change, p);
                    let why = format!("{name} {p:?}: {:?} {:?}", c.class, c.reasons);
                    assert!(
                        matches!(decision(&c, "b.txt"), Some(ScopeDecision::Allow(_))),
                        "{why} {:?}",
                        c.paths
                    );
                    assert!(c.exclusions.delete_or_move, "{why}");
                    let want = if legit(name) {
                        PolicyClass::WorkspaceEdit
                    } else {
                        PolicyClass::Unclassified
                    };
                    assert_eq!(c.class, want, "{why}");
                }
            }
        }

        /// Two destinations in one entry: checked both, and `unclassified` unless they agree.
        #[test]
        fn top_and_nested_destinations_must_agree() {
            let w = ws();
            let out = w.outside.join("x.txt").to_str().unwrap().to_owned();
            for (top, nested) in [
                ("b.txt", "c.txt"),
                ("b.txt", out.as_str()),
                (out.as_str(), "b.txt"),
            ] {
                let change = json!({"type": "update", "move_path": top,
                                    "update": {"move_path": nested}});
                let c = run(&w, &change, Platform::host());
                let why = format!("{top} {nested}: {:?} {:?}", c.class, c.reasons);
                assert_eq!(c.class, PolicyClass::Unclassified, "{why}");
                assert!(decision(&c, top).is_some(), "{why} {:?}", c.paths);
                assert!(decision(&c, nested).is_some(), "{why} {:?}", c.paths);
                assert!(c.exclusions.delete_or_move, "{why}");
            }
            let same = json!({"type": "update", "move_path": "b.txt",
                              "update": {"move_path": "b.txt"}});
            let c = run(&w, &same, Platform::host());
            assert_eq!(c.class, PolicyClass::WorkspaceEdit, "{:?}", c.reasons);
        }

        /// Every other move field (`MOVE_DESTINATIONS` of a move tool) is outside the known
        /// lists of a change entry, wherever it appears; it is still checked.
        #[test]
        fn other_destination_keys_are_unclassified_and_checked() {
            let w = ws();
            let out = w.outside.join("x.txt").to_str().unwrap().to_owned();
            for key in ["new_path", "newPath", "destination", "target"] {
                for d in ["b.txt", out.as_str()] {
                    let mut top = json!({"type": "update"});
                    top[key] = json!(d);
                    let mut rows = vec![("top", top)];
                    for inner in ["update", "add", "delete"] {
                        let mut change = json!({inner: {}});
                        change[inner][key] = json!(d);
                        rows.push((inner, change));
                    }
                    for (pos, change) in rows {
                        let c = run(&w, &change, Platform::host());
                        let why = format!("{key} in {pos} = {d}: {:?} {:?}", c.class, c.reasons);
                        assert_eq!(c.class, PolicyClass::Unclassified, "{why}");
                        assert!(decision(&c, d).is_some(), "{why} {:?}", c.paths);
                        assert!(c.exclusions.delete_or_move, "{why}");
                    }
                }
            }
        }

        /// A destination that is not a non-empty string is `unclassified`, in every position,
        /// also behind a null top-level `move_path`.
        #[test]
        fn malformed_destinations_are_unclassified() {
            let w = ws();
            let bad = [
                json!(""),
                json!(3),
                json!(true),
                json!([]),
                json!(["b.txt"]),
                json!({}),
                json!({"path": "b.txt"}),
            ];
            let mut rows = 0;
            for d in &bad {
                for (name, change) in shapes(d) {
                    let c = run(&w, &change, Platform::host());
                    let why = format!("{name} {d}: {:?} {:?}", c.class, c.reasons);
                    assert_eq!(c.class, PolicyClass::Unclassified, "{why}");
                    // For the reason the field is malformed, not only because the scope
                    // refuses what it names (`""` is refused there as well).
                    assert!(
                        c.reasons
                            .iter()
                            .any(|r| r.contains("rawInput changes malformed")),
                        "{why}"
                    );
                    assert!(c.exclusions.delete_or_move, "{why}");
                    rows += 1;
                }
            }
            assert_eq!(rows, bad.len() * shapes(&json!(null)).len());
            // A null destination is no destination.
            for (name, change) in shapes(&json!(null)) {
                let c = run(&w, &change, Platform::host());
                if !name.contains("delete") {
                    assert!(!c.exclusions.delete_or_move, "{name}: {:?}", c.reasons);
                }
                if legit(name) {
                    assert_eq!(
                        c.class,
                        PolicyClass::WorkspaceEdit,
                        "{name}: {:?}",
                        c.reasons
                    );
                }
            }
        }
    }
}
