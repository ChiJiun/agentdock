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

    // ---- round 5: supported surface reduced -----------------------------------------------
    //
    // Each test below covers one item of the round-5 list and runs every input on both
    // platforms (POSIX reading; on Windows also the PowerShell reading and the cmd character
    // check). `expect` collects every mismatch before failing.

    use PolicyClass::{
        Command, ConfigWrite, DestructiveCommand, ForcePush, ReadOnly, Unclassified,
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
    fn round5_item3_git_fetch_is_command_without_stdin_or_set_upstream() {
        // Round 6 (B4) narrows this further: only `git fetch [remote]` is `command`.
        both(&["git fetch", "git fetch origin"], Command);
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
    fn round5_item4_cargo_fmt_is_command() {
        // `fmt` and `clippy` are external subcommands that a `.cargo/config.toml` alias can
        // replace; every cargo subcommand read here is `command`.
        both(
            &[
                "cargo fmt --check",
                "cargo fmt --all -- --check",
                "cargo fmt",
                "cargo +stable fmt --check",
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
                "powershell -NoProfile -NonInteractive -NoLogo -ExecutionPolicy Bypass -Command git status",
                "pwsh -nop -noni -nol -ex Bypass -c git status",
                "powershell -Sta -Command git status",
                "pwsh -Mta -Command git status",
                "PowerShell -NOPROFILE -COMMAND git status",
            ],
            ReadOnly,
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
            ("git log --format=a,b", ReadOnly, Unclassified),
            ("git commit -m 'say \"hi\"'", Command, Unclassified),
            ("git commit -m ''", Command, Unclassified),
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
    fn round5_item9_git_directory_writes_are_config_write() {
        // Unix exact; on Windows the PowerShell reading may only be stricter.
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
            "touch GIT~1/config",
            "touch .GIT/CONFIG",
            "touch .git./config",
            "ln -s .git/config link",
        ];
        let mut failures = Vec::new();
        for cmd in rows {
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
            ("git status | grep x", ReadOnly, Unclassified),
            ("git status && git log", ReadOnly, Unclassified),
            ("git log > out.txt", Command, Unclassified),
            ("cat < a.txt", ReadOnly, Unclassified),
            ("git log --format=%H", ReadOnly, Unclassified),
            ("git status ^& calc", Unclassified, Unclassified),
            ("git commit -m \"a\" \"", Unclassified, Unclassified),
            ("git commit -m 'a\"b'", Command, Unclassified),
            ("git status", ReadOnly, ReadOnly),
            ("git commit -m \"a b\"", Command, Command),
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
                "git reset --soft HEAD~1",
                "git reset --mixed HEAD~1",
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
        both(
            &[
                "git commit -m x",
                "git pull --no-rebase",
                "git pull --rebase=false origin main",
            ],
            Command,
        );
        both(&["git pull --force"], DestructiveCommand);
        both(&["git push --force"], ForcePush);
    }

    #[test]
    fn round5_item12_long_option_lookup_is_fast() {
        // The reviewer's input: 2300 abbreviated long options (16 KiB, under 4096 words).
        let cmd = format!("git log {}", "--onel ".repeat(2_300));
        assert!(cmd.len() <= MAX_INPUT_BYTES);
        for p in PLATFORMS {
            let t = Instant::now();
            let class = on(p, &cmd);
            assert!(
                t.elapsed() < Duration::from_secs(1),
                "{p:?} {:?}",
                t.elapsed()
            );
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
        both(&["sudo git status", "env CI=1 git status"], ReadOnly);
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
        // Reading with a wildcard is still `read_only`.
        both(
            &["ls src/*.rs", "cat src/*.rs", "git log -- '*.rs'"],
            ReadOnly,
        );
    }

    #[test]
    fn round6_b2_sed_only_exact_shapes() {
        // An unquoted comma is a PowerShell array (round 5): quoted, the range reads on both.
        expect(&[("sed -n 1,20p x", ReadOnly, Unclassified)]);
        both(
            &[
                "sed -n 5p x",
                "sed -n '1,20p' x",
                "sed -n '3,$p' x",
                "sed 10q x",
                "sed -n 1p",
                "sed -n 1p a b",
            ],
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
    fn round6_b4_git_fetch_only_bare_or_one_remote() {
        both(
            &["git fetch", "git fetch origin", "git fetch upstream-2"],
            Command,
        );
        both(
            &[
                "git fetch --prune",
                "git fetch -p origin",
                "git fetch --prune-tags origin",
                "git fetch -P origin",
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
        both(&["git mv a.txt b.txt", "git mv -v a.txt b.txt"], Command);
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
        both(&["git switch -c feat", "git checkout -b feat"], Command);
        both(
            &[
                "git checkout main",
                "git checkout -b feat origin/main",
                "git checkout --detach HEAD~1",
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
            "cd .git; ls",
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
        both(&["cd src", "cd src; ls"], ReadOnly);
    }
}
