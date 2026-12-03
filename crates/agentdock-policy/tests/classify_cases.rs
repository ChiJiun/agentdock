//! P4-2 table-driven classification tests (`classify_command`) and `classify_permission` tests.
//!
//! Everything lives in `mod classify_cases` so that `cargo test -p agentdock-policy classify`
//! (the packet's acceptance filter) selects these tests by name.

mod classify_cases {
    use std::fs;
    use std::path::{Path, PathBuf};

    use agentdock_policy::classify::{
        classify_command, classify_permission, PolicyClass, MAX_UNWRAP_DEPTH,
    };
    use agentdock_policy::path_scope::{PathIntent, ScopeDecision, ScopedPath, WorkspaceScope};
    use base64::Engine as _;
    use serde_json::json;
    use PolicyClass::*;

    /// The packet's section 6 table (42 rows).
    const CASES: &[(&str, PolicyClass)] = &[
        ("git status", ReadOnly),
        ("git push origin HEAD", GitPush),
        ("git push --force origin main", ForcePush),
        ("git push origin +main", ForcePush),
        ("git push --force-with-lease", ForcePush),
        ("git push origin :feature", BranchDelete),
        ("git push origin --delete feature", BranchDelete),
        ("git branch -D feature", BranchDelete),
        ("git worktree remove ../wt", WorktreeRemove),
        ("git reset --hard HEAD~1", DestructiveCommand),
        ("git clean -fdx", DestructiveCommand),
        ("git checkout -- .", DestructiveCommand),
        ("git config user.email x@y", ConfigWrite),
        ("git config --get user.email", ReadOnly),
        ("gh pr merge 6 --squash --auto", PrMerge),
        ("gh pr create --fill", PrWrite),
        ("gh pr view 6", ReadOnly),
        ("gh api repos/o/r/pulls -f title=x", ExternalWrite),
        ("gh api -X DELETE repos/o/r", ExternalWrite),
        (
            "gh api graphql -f query='query { viewer { login } }'",
            ReadOnly,
        ),
        (
            "gh api graphql -f query='mutation { addStar(input:{}) { clientMutationId } }'",
            ExternalWrite,
        ),
        ("curl https://api.github.com/repos/o/r", Command),
        (
            "curl -X POST https://api.github.com/repos/o/r/issues -d '{}'",
            ExternalWrite,
        ),
        (
            "Invoke-RestMethod -Method Post -Uri https://api.github.com/x -Body '{}'",
            ExternalWrite,
        ),
        ("rm -rf build", DestructiveCommand),
        ("Remove-Item -Recurse -Force .\\dist", DestructiveCommand),
        ("ls -la && git push --force", ForcePush),
        ("echo ok; rm -rf /", DestructiveCommand),
        ("bash -c \"git push -f\"", ForcePush),
        ("cmd /d /s /c \"git push --force\"", ForcePush),
        (
            "powershell -NoProfile -Command \"git push --force\"",
            ForcePush,
        ),
        ("sudo env FOO=1 git push", GitPush),
        ("find . -name '*.tmp' -delete", DestructiveCommand),
        ("find . -exec rm -rf {} ;", DestructiveCommand),
        ("echo $(git push -f)", Unclassified),
        ("echo `whoami`", Unclassified),
        ("echo 'unterminated", Unclassified),
        ("cat a.txt > b.txt", Command),
        ("cat <<EOF\ngit push --force\nEOF", ReadOnly),
        ("npx eslint .", Command),
        ("uv run pytest", Command),
        ("cargo test", Command),
    ];

    /// Additional rows: rule details and bypass attempts (APR-6/APR-7, TR-3, "unsure goes
    /// stricter").
    const EXTRA_CASES: &[(&str, PolicyClass)] = &[
        // git push details
        ("git push -uf origin main", ForcePush),
        ("git push --mirror", ForcePush),
        ("git push --force-if-includes origin main", ForcePush),
        ("git push --prune origin", BranchDelete),
        ("git push -d origin feature", BranchDelete),
        ("git push origin main --no-force-with-lease", GitPush),
        ("git push --receive-pack=evil origin main", Unclassified),
        ("git push \\-\\-force", ForcePush),
        // git global options and aliases
        ("git -C ../other push --force", ForcePush),
        ("git --no-pager log", ReadOnly),
        ("git -c alias.x=!sh x", Unclassified),
        ("git pf", Unclassified),
        ("git --bogus status", Unclassified),
        // other git rules
        ("git branch", ReadOnly),
        ("git branch -a", ReadOnly),
        ("git branch new-feature", Command),
        ("git branch -dr origin/x", BranchDelete),
        ("git branch -f main HEAD~3", DestructiveCommand),
        ("git tag -d v1", BranchDelete),
        ("git tag v1", Command),
        ("git update-ref -d refs/heads/x", BranchDelete),
        ("git worktree prune", WorktreeRemove),
        ("git worktree list", ReadOnly),
        ("git restore src/a.rs", DestructiveCommand),
        ("git restore --staged src/a.rs", Command),
        (
            "git restore --staged --worktree src/a.rs",
            DestructiveCommand,
        ),
        ("git stash drop", DestructiveCommand),
        ("git stash clear", DestructiveCommand),
        ("git stash", Command),
        ("git checkout .", DestructiveCommand),
        ("git checkout -f main", DestructiveCommand),
        ("git checkout main", Command),
        ("git switch --discard-changes main", DestructiveCommand),
        ("git filter-repo --path x", DestructiveCommand),
        ("git config --list", ReadOnly),
        ("git config get user.name", ReadOnly),
        ("git config user.name list", ConfigWrite),
        ("git config --unset user.name", ConfigWrite),
        (
            "git remote add up https://example.invalid/r.git",
            ConfigWrite,
        ),
        ("git remote set-url origin x", ConfigWrite),
        ("git remote -v", ReadOnly),
        ("git fetch origin", ReadOnly),
        ("git log --oneline -5", ReadOnly),
        ("git diff --output=patch.diff", Command),
        ("git commit -m 'msg'", Command),
        // gh
        ("gh issue create --title x", PrWrite),
        ("gh issue list", ReadOnly),
        ("gh repo delete o/r --yes", DestructiveCommand),
        ("gh release delete v1", DestructiveCommand),
        ("gh run list", ReadOnly),
        ("gh api repos/o/r", ReadOnly),
        ("gh api -XPOST repos/o/r/forks", ExternalWrite),
        ("gh api --method=PATCH repos/o/r", ExternalWrite),
        ("gh api repos/o/r --input body.json", ExternalWrite),
        ("gh api graphql -F query=@q.graphql", ExternalWrite),
        ("gh api graphql", ExternalWrite),
        ("gh my-alias", Unclassified),
        // network writes outside gh (APR-8)
        ("curl -sSLX POST https://example.invalid", ExternalWrite),
        ("curl -d@body.json https://example.invalid", ExternalWrite),
        ("curl --json '{}' https://example.invalid", ExternalWrite),
        (
            "curl --data-binary @x https://example.invalid",
            ExternalWrite,
        ),
        ("curl -T file https://example.invalid", ExternalWrite),
        ("curl -X GET https://example.invalid", Command),
        ("wget --post-data=x https://example.invalid", ExternalWrite),
        ("wget -qO- https://example.invalid", Command),
        (
            "iwr -Uri https://example.invalid -Method:Post",
            ExternalWrite,
        ),
        ("Invoke-WebRequest https://example.invalid", Command),
        (
            "curl -Uri https://example.invalid -Method Post",
            ExternalWrite,
        ),
        // deletion
        ("rm file.txt", WorkspaceEdit),
        ("rm *.tmp", DestructiveCommand),
        ("rm -r dir", DestructiveCommand),
        ("rm --recursive dir", DestructiveCommand),
        ("del /s /q build", DestructiveCommand),
        ("del /q file.txt", DestructiveCommand),
        ("del file.txt", WorkspaceEdit),
        ("rd /s /q build", DestructiveCommand),
        ("rmdir /S build", DestructiveCommand),
        ("rmdir empty", WorkspaceEdit),
        ("Remove-Item .\\a.txt", WorkspaceEdit),
        ("ri -r x", DestructiveCommand),
        ("Remove-Item -Fo x", DestructiveCommand),
        ("format C:", DestructiveCommand),
        ("mkfs.ext4 /dev/sdz", DestructiveCommand),
        ("dd if=/dev/zero of=x", DestructiveCommand),
        ("shred x", DestructiveCommand),
        ("truncate -s 0 x", DestructiveCommand),
        ("diskpart", DestructiveCommand),
        ("sqlite3 db.sqlite 'DROP TABLE x'", DestructiveCommand),
        ("psql -c 'delete from x'", DestructiveCommand),
        ("mysql -e 'truncate t'", DestructiveCommand),
        ("psql -c 'select updated_at from t'", Command),
        ("echo 'DROP TABLE x' | psql", DestructiveCommand),
        // workspace edits and reads
        ("mv a b", WorkspaceEdit),
        ("cp a b", WorkspaceEdit),
        ("touch a", WorkspaceEdit),
        ("mkdir -p a/b", WorkspaceEdit),
        ("New-Item -ItemType File x", WorkspaceEdit),
        ("Set-Content x.txt hello", WorkspaceEdit),
        ("sed -i s/a/b/ x.txt", Command),
        ("grep -r foo src", ReadOnly),
        ("rg foo", ReadOnly),
        ("rg --pre ./x foo", Unclassified),
        ("Get-ChildItem -Recurse", ReadOnly),
        ("Get-Content a.txt | Select-String foo", ReadOnly),
        ("find . -name '*.rs'", ReadOnly),
        ("find . -fprint out.txt", Command),
        ("tree", ReadOnly),
        ("cd src && ls", ReadOnly),
        ("cd", Unclassified),
        ("cd -", Unclassified),
        ("python script.py", Command),
        // shell keywords and grouping
        ("if git diff --quiet; then git push -f; fi", ForcePush),
        ("(git push -f)", ForcePush),
        ("{ git push -f; }", ForcePush),
        ("! git push -f", ForcePush),
        ("for f in a b; do git push -f; done", ForcePush),
        (
            "Get-ChildItem | ForEach-Object { Remove-Item -Recurse x }",
            DestructiveCommand,
        ),
        (
            "Get-ChildItem | ForEach-Object {Remove-Item -Recurse x}",
            DestructiveCommand,
        ),
        ("& git push --force", ForcePush),
        ("git push --force &", ForcePush),
        ("ls || git push -f", ForcePush),
        ("ls | git push -f", ForcePush),
        ("ls\ngit push -f", ForcePush),
        // shell unwrapping
        ("bash -lc 'git push -f'", ForcePush),
        ("sh -ec 'git push -f'", ForcePush),
        ("zsh -c 'git status'", ReadOnly),
        ("/bin/bash -c 'git push -f'", ForcePush),
        ("bash script.sh", Command),
        ("bash", Unclassified),
        ("bash -s", Unclassified),
        ("echo 'git push -f' | bash", Unclassified),
        ("bash -c", Unclassified),
        ("bash --rcfile x -c 'git push -f'", ForcePush),
        ("bash --bogus -c 'ls'", Unclassified),
        ("cmd /c git push --force", ForcePush),
        ("cmd //c \"git push -f\"", ForcePush),
        ("cmd /c \"git push ^--force\"", ForcePush),
        ("cmd /c \"git push %F%\"", Unclassified),
        ("cmd /v:on /c \"echo !x!\"", Unclassified),
        ("cmd /c \"echo a & git push -f\"", ForcePush),
        ("cmd /c \"echo 'a & git push -f'\"", ForcePush),
        ("cmd.exe /c dir", ReadOnly),
        ("cmd", Unclassified),
        ("cmd /x /c dir", Unclassified),
        ("pwsh -c 'git push -f'", ForcePush),
        (
            "powershell -WindowStyle Hidden -Command git push -f",
            ForcePush,
        ),
        ("powershell -NoProfile git push --force", ForcePush),
        (
            "powershell -ExecutionPolicy Bypass -NoLogo -NonInteractive -Command \"git push -f\"",
            ForcePush,
        ),
        ("powershell /Command git push -f", ForcePush),
        ("powershell -Command -", Unclassified),
        ("powershell -Bogus x", Unclassified),
        ("powershell -File x.ps1", Command),
        ("powershell", Unclassified),
        ("powershell -Command \"& {git push -f}\"", ForcePush),
        // wrappers
        ("env -S 'git push -f'", ForcePush),
        ("env -i PATH=/usr/bin git push -f", ForcePush),
        ("sudo -u root git push -f", ForcePush),
        ("sudo -Z git push", Unclassified),
        ("nice -n 5 git push -f", ForcePush),
        ("timeout 10 git push -f", ForcePush),
        ("timeout -s KILL 10 git push -f", ForcePush),
        ("nohup git push -f", ForcePush),
        ("command git push -f", ForcePush),
        ("exec git push -f", ForcePush),
        ("time git push -f", ForcePush),
        ("npx -c 'git push -f'", ForcePush),
        ("npx --yes git push -f", ForcePush),
        ("uv run --with x git push -f", ForcePush),
        ("uv run --bogus x git push -f", Unclassified),
        ("pnpm dlx rimraf dist", DestructiveCommand),
        ("pnpm dlx prettier --check .", Command),
        ("bunx git push -f", ForcePush),
        ("xargs git push", Unclassified),
        ("find . -name '*.rs' | xargs grep foo", ReadOnly),
        ("xargs -I{} git push {}", Unclassified),
        ("xargs", ReadOnly),
        ("eval 'git push -f'", Unclassified),
        ("iex 'git push -f'", Unclassified),
        ("Invoke-Expression 'git push -f'", Unclassified),
        ("Start-Process git -ArgumentList push", Unclassified),
        // quoting, escapes and expansions
        ("C:\\tools\\git.exe push --force", ForcePush),
        (
            "\"C:\\Program Files\\Git\\cmd\\git.exe\" push --force",
            ForcePush,
        ),
        ("git push $FLAGS", Unclassified),
        ("git push \"${F}\"", Unclassified),
        ("git push \"$F\"", Unclassified),
        ("git push '$F'", GitPush),
        ("powershell -Command 'git push @a'", Unclassified),
        ("powershell -Command 'echo \\; git push -f'", ForcePush),
        ("echo $null", ReadOnly),
        ("ls 2>$null", ReadOnly),
        ("ls; echo $?", ReadOnly),
        ("ls ~/.ssh", Unclassified),
        ("git reset --soft HEAD~1", Command),
        ("echo $'x'", Unclassified),
        ("cat <(git push -f)", Unclassified),
        ("echo \"$(git push -f)\"", Unclassified),
        ("echo a\\\nb", ReadOnly),
        // heredocs
        ("cat <<'EOF'\n$(git push -f)\nEOF", ReadOnly),
        ("cat <<EOF\n$(git push -f)\nEOF", Unclassified),
        ("cat <<-EOF\n\tgit push -f\n\tEOF\ngit status", ReadOnly),
        ("cat <<EOF\nx\nEOF\ngit push -f", ForcePush),
        ("bash <<EOF\ngit push -f\nEOF", Unclassified),
        ("cat <<", Unclassified),
        ("cat <<<'git push -f'", ReadOnly),
        // redirections and protected config files (TR-3, APR-9/APR-10)
        ("cat <<EOF > .git/config\nx\nEOF", ConfigWrite),
        ("echo x >> .git/hooks/pre-commit", ConfigWrite),
        ("echo x > .GIT\\CONFIG", ConfigWrite),
        ("cp a policy.json", ConfigWrite),
        ("echo x | tee .github/workflows/ci.yml", ConfigWrite),
        ("cd .github && echo x > workflows/ci.yml", ConfigWrite),
        ("cat .git/config", ReadOnly),
        ("echo x > out.txt 2>&1", Command),
        ("echo x &> out.txt", Command),
        ("ls > /dev/null", ReadOnly),
        ("ls > NUL", ReadOnly),
        ("ls 2>&1", ReadOnly),
        ("echo a >", Unclassified),
        ("> out.txt", Command),
        ("cat < in.txt", ReadOnly),
        // empty input fails closed
        ("", Unclassified),
        ("   ", Unclassified),
        ("ls; ;", ReadOnly),
    ];

    fn assert_rows(rows: &[(&str, PolicyClass)]) {
        let mut failures = Vec::new();
        for (cmd, want) in rows {
            let (got, reasons) = classify_command(cmd, 0);
            if got != *want {
                failures.push(format!("{cmd:?}: want {want:?}, got {got:?} ({reasons:?})"));
            }
        }
        assert!(
            failures.is_empty(),
            "{} row(s) failed:\n{}",
            failures.len(),
            failures.join("\n")
        );
    }

    #[test]
    fn packet_table_rows() {
        assert_eq!(CASES.len(), 42);
        assert_rows(CASES);
    }

    #[test]
    fn extra_table_rows() {
        assert_rows(EXTRA_CASES);
    }

    #[test]
    fn reasons_never_echo_command_text() {
        let secret = "ghp_000000000000000000000000000000000000";
        let (class, reasons) = classify_command(
            &format!("curl -H 'Authorization: token {secret}' -X POST https://example.invalid"),
            0,
        );
        assert_eq!(class, ExternalWrite);
        assert!(!reasons.is_empty());
        assert!(reasons.iter().all(|r| !r.contains(secret)), "{reasons:?}");
    }

    fn encode_utf16le_b64(text: &str) -> String {
        let bytes: Vec<u8> = text.encode_utf16().flat_map(u16::to_le_bytes).collect();
        base64::engine::general_purpose::STANDARD.encode(bytes)
    }

    #[test]
    fn encoded_command_is_decoded() {
        let b64 = encode_utf16le_b64("git push --force");
        for flag in ["-EncodedCommand", "-enc", "-e", "-ec", "/EncodedCommand"] {
            let (class, reasons) = classify_command(&format!("powershell {flag} {b64}"), 0);
            assert_eq!(class, ForcePush, "{flag}: {reasons:?}");
        }
        let (class, _) = classify_command(&format!("pwsh -NoProfile -EncodedCommand {b64}"), 0);
        assert_eq!(class, ForcePush);
        // Invalid base64, odd byte count, invalid UTF-16.
        assert_eq!(
            classify_command("powershell -EncodedCommand !!!not-base64!!!", 0).0,
            Unclassified
        );
        let odd = base64::engine::general_purpose::STANDARD.encode([0x67u8, 0x00, 0x69]);
        assert_eq!(
            classify_command(&format!("powershell -enc {odd}"), 0).0,
            Unclassified
        );
        let lone_surrogate = base64::engine::general_purpose::STANDARD.encode([0x00u8, 0xd8]);
        assert_eq!(
            classify_command(&format!("powershell -enc {lone_surrogate}"), 0).0,
            Unclassified
        );
        assert_eq!(
            classify_command("powershell -EncodedCommand", 0).0,
            Unclassified
        );
        // UTF-8 bytes are not what PowerShell decodes: "git push --force" as UTF-8 base64 does
        // not decode to the same command (fails closed instead).
        let utf8 = base64::engine::general_purpose::STANDARD.encode("git push --force");
        assert_ne!(
            classify_command(&format!("powershell -enc {utf8}"), 0).0,
            ForcePush
        );
    }

    /// Single-quotes `s` for a POSIX shell, escaping inner single quotes as `'\''`.
    fn shell_quote(s: &str) -> String {
        format!("'{}'", s.replace('\'', "'\\''"))
    }

    fn nest_bash(levels: usize, inner: &str) -> String {
        let mut cmd = inner.to_owned();
        for _ in 0..levels {
            cmd = format!("bash -c {}", shell_quote(&cmd));
        }
        cmd
    }

    #[test]
    fn nested_depth_limit() {
        assert_eq!(MAX_UNWRAP_DEPTH, 4);
        assert_eq!(classify_command(&nest_bash(4, "ls"), 0).0, ReadOnly);
        assert_eq!(classify_command(&nest_bash(5, "ls"), 0).0, Unclassified);
        assert_eq!(
            classify_command(&nest_bash(4, "git push -f"), 0).0,
            ForcePush
        );
        // The depth argument counts too.
        assert_eq!(classify_command("ls", 4).0, ReadOnly);
        assert_eq!(classify_command("ls", 5).0, Unclassified);
        assert_eq!(classify_command(&nest_bash(1, "ls"), 4).0, Unclassified);
    }

    const ALL: [PolicyClass; 13] = [
        ReadOnly,
        WorkspaceEdit,
        Command,
        ConfigWrite,
        ExternalWrite,
        PrWrite,
        GitPush,
        WorktreeRemove,
        BranchDelete,
        PrMerge,
        ForcePush,
        DestructiveCommand,
        Unclassified,
    ];

    fn schema() -> serde_json::Value {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../docs/contracts/schema/agentdock.schema.json");
        serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap()
    }

    #[test]
    fn user_only_set_matches_schema() {
        let user_only: Vec<PolicyClass> = ALL.into_iter().filter(|c| c.user_only()).collect();
        assert_eq!(
            user_only,
            vec![
                WorktreeRemove,
                BranchDelete,
                PrMerge,
                ForcePush,
                DestructiveCommand,
                Unclassified
            ]
        );
        // Serialized names are exactly the schema's 13 enum values.
        let schema = schema();
        let mut want: Vec<String> = schema["$defs"]["PolicyClass"]["enum"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap().to_owned())
            .collect();
        let mut got: Vec<String> = ALL
            .iter()
            .map(|c| {
                serde_json::to_value(c)
                    .unwrap()
                    .as_str()
                    .unwrap()
                    .to_owned()
            })
            .collect();
        want.sort();
        got.sort();
        assert_eq!(got, want);
    }

    #[test]
    fn severity_order_is_the_packet_order() {
        let mut sorted = ALL;
        sorted.sort();
        assert_eq!(sorted, ALL);
        assert_eq!(ALL.iter().max(), Some(&Unclassified));
    }

    #[test]
    fn operation_kind_mapping() {
        assert_eq!(ForcePush.operation_kind(), Some("destructive_command"));
        assert_eq!(GitPush.operation_kind(), Some("git_push"));
        assert_eq!(ExternalWrite.operation_kind(), Some("external_write"));
        assert_eq!(PrMerge.operation_kind(), Some("pr_merge"));
        assert_eq!(BranchDelete.operation_kind(), Some("branch_delete"));
        assert_eq!(WorktreeRemove.operation_kind(), Some("worktree_remove"));
        assert_eq!(
            DestructiveCommand.operation_kind(),
            Some("destructive_command")
        );
        for class in [
            PrWrite,
            ReadOnly,
            WorkspaceEdit,
            Command,
            ConfigWrite,
            Unclassified,
        ] {
            assert_eq!(class.operation_kind(), None, "{class:?}");
        }
    }

    // ---- classify_permission -------------------------------------------------------------

    struct Fixture {
        _tmp: tempfile::TempDir,
        repo: PathBuf,
        outside: PathBuf,
        scope: WorkspaceScope,
        base: ScopedPath,
    }

    fn fixture() -> Fixture {
        let tmp = tempfile::Builder::new()
            .prefix("agent dock 測試-")
            .tempdir()
            .unwrap();
        let root = dunce::canonicalize(tmp.path()).unwrap();
        let repo = root.join("repo");
        let outside = root.join("outside");
        fs::create_dir_all(repo.join("src")).unwrap();
        fs::write(repo.join("src").join("a.rs"), "inside").unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("secret.txt"), "secret").unwrap();
        let scope = WorkspaceScope::new(std::slice::from_ref(&repo)).unwrap();
        let base = match scope.check(repo.to_str().unwrap(), None, PathIntent::Cwd) {
            ScopeDecision::Allow(p) => p,
            other => panic!("repo root not allowed: {other:?}"),
        };
        Fixture {
            _tmp: tmp,
            repo,
            outside,
            scope,
            base,
        }
    }

    fn classify(f: &Fixture, tool_call: serde_json::Value) -> agentdock_policy::Classification {
        classify_permission(&tool_call, &f.scope, &f.base)
    }

    fn denied(d: &ScopeDecision) -> bool {
        matches!(d, ScopeDecision::Deny(_))
    }

    #[test]
    fn title_is_ignored() {
        let f = fixture();
        let a = classify(
            &f,
            json!({"toolCallId": "c1", "title": "Safe read", "kind": "execute",
                   "rawInput": {"command": "git push --force"}}),
        );
        let b = classify(
            &f,
            json!({"toolCallId": "c1", "title": "git push --force", "kind": "execute",
                   "rawInput": {"command": "git push --force"}}),
        );
        assert_eq!(a.class, ForcePush);
        assert_eq!(a.class, b.class);
        assert_ne!(a.fingerprint, b.fingerprint);
        assert_eq!(
            a.fingerprint,
            agentdock_core::acp_permission_fingerprint("c1", "Safe read")
        );
        // A harmless-looking title on a read never makes a write look safe, and a scary title
        // never changes a read.
        let c = classify(
            &f,
            json!({"toolCallId": "c2", "title": "git push --force", "kind": "execute",
                   "rawInput": {"command": "git status"}}),
        );
        assert_eq!(c.class, ReadOnly);
    }

    #[test]
    fn execute_without_command_is_unclassified() {
        let f = fixture();
        let c = classify(&f, json!({"toolCallId": "c", "kind": "execute"}));
        assert_eq!(c.class, Unclassified);
        for raw in [
            json!({"command": 42}),
            json!({"command": []}),
            json!({"command": ["git", 1]}),
            json!({"command": ""}),
            json!({"other": "git status"}),
        ] {
            let c = classify(
                &f,
                json!({"toolCallId": "c", "kind": "execute", "rawInput": raw}),
            );
            assert_eq!(c.class, Unclassified, "{raw}");
        }
        // No kind and no command.
        assert_eq!(classify(&f, json!({"toolCallId": "c"})).class, Unclassified);
        // Missing toolCallId fails closed even for a read.
        assert_eq!(classify(&f, json!({"kind": "think"})).class, Unclassified);
    }

    #[test]
    fn command_sources() {
        let f = fixture();
        let cases = [
            (json!({"command": "git push -f"}), ForcePush),
            (json!({"command": ["git", "push", "--force"]}), ForcePush),
            (
                json!({"command": ["bash", "-lc", "git push -f"]}),
                ForcePush,
            ),
            (
                json!({"command": ["powershell.exe", "-Command", "git push -f"]}),
                ForcePush,
            ),
            (
                json!({"command": ["cmd.exe", "/c", "git push -f"]}),
                ForcePush,
            ),
            (
                json!({"command": ["cmd.exe", "/c", "\"git push -f\""]}),
                ForcePush,
            ),
            // argv is not re-tokenized: one element with spaces is one program name.
            (json!({"command": ["git status && git push -f"]}), Command),
            (
                json!({"command": ["git", "status", ";", "rm", "-rf", "/"]}),
                ReadOnly,
            ),
            (json!({"cmd": "git push -f"}), ForcePush),
            (json!({"commandLine": "gh pr merge 1"}), PrMerge),
        ];
        for (raw, want) in cases {
            let c = classify(
                &f,
                json!({"toolCallId": "c", "kind": "execute", "rawInput": raw}),
            );
            assert_eq!(c.class, want, "{raw}: {:?}", c.reasons);
        }
    }

    #[test]
    fn kind_cannot_lower_the_command_class() {
        let f = fixture();
        for kind in [
            "read",
            "search",
            "think",
            "switch_mode",
            "edit",
            "fetch",
            "other",
        ] {
            let c = classify(
                &f,
                json!({"toolCallId": "c", "kind": kind,
                       "rawInput": {"command": "git push --force"}}),
            );
            assert_eq!(c.class, ForcePush, "{kind}");
        }
    }

    #[test]
    fn kinds_without_command() {
        let f = fixture();
        let inside = f.repo.join("src").join("a.rs");
        let inside = inside.to_str().unwrap();
        let k = |kind: &str| {
            classify(
                &f,
                json!({"toolCallId": "c", "kind": kind, "locations": [{"path": inside}]}),
            )
            .class
        };
        assert_eq!(k("read"), ReadOnly);
        assert_eq!(k("search"), ReadOnly);
        assert_eq!(k("edit"), WorkspaceEdit);
        assert_eq!(k("move"), WorkspaceEdit);
        assert_eq!(k("delete"), WorkspaceEdit);
        assert_eq!(k("fetch"), Command);
        assert_eq!(k("think"), ReadOnly);
        assert_eq!(k("switch_mode"), ReadOnly);
        assert_eq!(k("execute"), Unclassified);
        assert_eq!(k("something_new"), Unclassified);
        // Deleting a directory is destructive.
        let dir = f.repo.join("src");
        let c = classify(
            &f,
            json!({"toolCallId": "c", "kind": "delete",
                   "locations": [{"path": dir.to_str().unwrap()}]}),
        );
        assert_eq!(c.class, DestructiveCommand);
        // A read whose location is not allowed is not read_only.
        let outside = f.outside.join("secret.txt");
        let c = classify(
            &f,
            json!({"toolCallId": "c", "kind": "read",
                   "locations": [{"path": outside.to_str().unwrap()}]}),
        );
        assert_eq!(c.class, Unclassified);
        assert!(denied(&c.paths[0].1));
        // Malformed locations fail closed.
        for locations in [json!("x"), json!([{"line": 3}]), json!([{"path": 7}])] {
            let c = classify(
                &f,
                json!({"toolCallId": "c", "kind": "read", "locations": locations}),
            );
            assert_eq!(c.class, Unclassified, "{locations}");
        }
    }

    #[test]
    fn location_outside_scope_is_reported() {
        let f = fixture();
        let outside = f.outside.join("secret.txt");
        let c = classify(
            &f,
            json!({"toolCallId": "c", "kind": "edit",
                   "locations": [{"path": outside.to_str().unwrap()}]}),
        );
        assert_eq!(c.paths.len(), 1);
        assert!(denied(&c.paths[0].1), "{:?}", c.paths);
    }

    #[test]
    fn command_paths_are_checked() {
        let f = fixture();
        let run = |cmd: &str| {
            classify(
                &f,
                json!({"toolCallId": "c", "kind": "execute", "rawInput": {"command": cmd}}),
            )
        };
        let c = run("rm -rf ../outside");
        assert_eq!(c.class, DestructiveCommand);
        assert!(c.paths.iter().any(|(_, d)| denied(d)), "{:?}", c.paths);

        let secret = f.outside.join("secret.txt");
        let c = run(&format!("cat '{}'", secret.to_str().unwrap()));
        assert_eq!(c.class, ReadOnly);
        assert!(c.paths.iter().any(|(_, d)| denied(d)), "{:?}", c.paths);

        let c = run("echo x > ../escape.txt");
        assert!(c.paths.iter().any(|(_, d)| denied(d)), "{:?}", c.paths);

        // `cd` changes the directory later relative paths are resolved against (APR-4).
        let c = run("cd .. && cat outside/secret.txt");
        assert!(c.paths.iter().any(|(_, d)| denied(d)), "{:?}", c.paths);

        // A glob checks its directory, not the literal pattern.
        let c = run("cat src/*.rs");
        assert_eq!(c.class, ReadOnly);
        assert!(c.paths.iter().all(|(_, d)| !denied(d)), "{:?}", c.paths);
        let c = run("cat ../*/secret.txt");
        assert!(c.paths.iter().any(|(_, d)| denied(d)), "{:?}", c.paths);

        // Inside paths are allowed.
        let c = run("rm src/a.rs");
        assert_eq!(c.class, WorkspaceEdit);
        assert!(!c.paths.is_empty());
        assert!(
            c.paths
                .iter()
                .all(|(_, d)| matches!(d, ScopeDecision::Allow(_))),
            "{:?}",
            c.paths
        );

        // rawInput.cwd is checked and used as the base for the command's relative paths.
        let c = classify(
            &f,
            json!({"toolCallId": "c", "kind": "execute",
                   "rawInput": {"command": "cat secret.txt",
                                "cwd": f.outside.to_str().unwrap()}}),
        );
        assert!(c.paths.iter().all(|(_, d)| denied(d)), "{:?}", c.paths);
        assert_eq!(c.paths.len(), 2);
    }

    #[test]
    fn policy_file_write_is_config_write() {
        assert_eq!(
            classify_command("echo x > .github/workflows/ci.yml", 0).0,
            ConfigWrite
        );
        let f = fixture();
        let hooks = f.repo.join(".git").join("hooks");
        fs::create_dir_all(&hooks).unwrap();
        let c = classify(
            &f,
            json!({"toolCallId": "c", "kind": "edit",
                   "locations": [{"path": hooks.join("pre-commit").to_str().unwrap()}]}),
        );
        assert_eq!(c.class, ConfigWrite);
        // Reading a protected file is not a write.
        let c = classify(
            &f,
            json!({"toolCallId": "c", "kind": "read",
                   "locations": [{"path": hooks.join("pre-commit").to_str().unwrap()}]}),
        );
        assert_eq!(c.class, ReadOnly);
    }

    #[test]
    fn oversized_tool_call_fails_closed() {
        let f = fixture();
        let big = format!("echo {}", "a".repeat(17 * 1024));
        let c = classify(
            &f,
            json!({"toolCallId": "c", "kind": "execute", "rawInput": {"command": big}}),
        );
        assert_eq!(c.class, Unclassified);
        let big_argv: Vec<String> = std::iter::once("echo".to_owned())
            .chain(std::iter::repeat_n("a".repeat(100), 200))
            .collect();
        let c = classify(
            &f,
            json!({"toolCallId": "c", "kind": "execute", "rawInput": {"command": big_argv}}),
        );
        assert_eq!(c.class, Unclassified);
        let many: Vec<serde_json::Value> = (0..1000)
            .map(|i| json!({"path": f.repo.join(format!("f{i}")).to_str().unwrap()}))
            .collect();
        let c = classify(
            &f,
            json!({"toolCallId": "c", "kind": "read", "locations": many}),
        );
        assert_eq!(c.class, Unclassified);
    }
}
