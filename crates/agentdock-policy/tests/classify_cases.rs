//! P4-2 table-driven classification tests (`classify_command`) and `classify_permission` tests.
//!
//! Everything lives in `mod classify_cases` so that `cargo test -p agentdock-policy classify`
//! (the packet's acceptance filter) selects these tests by name.

mod classify_cases {
    use std::fs;
    use std::path::{Path, PathBuf};

    use agentdock_policy::classify::{
        classify_command, classify_command_on, classify_permission_with_path, Platform,
        PolicyClass, MAX_UNWRAP_DEPTH,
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
        ("git reset --hard HEAD~1", Unclassified),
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
            Unclassified,
        ),
        ("curl https://api.github.com/repos/o/r", Command),
        (
            "curl -X POST https://api.github.com/repos/o/r/issues -d '{}'",
            ExternalWrite,
        ),
        (
            "Invoke-RestMethod -Method Post -Uri https://api.github.com/x -Body '{}'",
            Unclassified,
        ),
        ("rm -rf build", DestructiveCommand),
        ("Remove-Item -Recurse -Force .\\dist", Unclassified),
        ("ls -la && git push --force", Unclassified),
        ("echo ok; rm -rf /", Unclassified),
        ("bash -c \"git push -f\"", Unclassified),
        ("cmd /d /s /c \"git push --force\"", ForcePush),
        (
            "powershell -NoProfile -Command \"git push --force\"",
            Unclassified,
        ),
        ("sudo env FOO=1 git push", GitPush),
        ("find . -name '*.tmp' -delete", Unclassified),
        ("find . -exec rm -rf {} ;", Unclassified),
        ("echo $(git push -f)", Unclassified),
        ("echo `whoami`", Unclassified),
        ("echo 'unterminated", Unclassified),
        ("cat a.txt > b.txt", Command),
        ("cat <<EOF\ngit push --force\nEOF", Unclassified),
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
        ("git push \\-\\-force", Unclassified),
        // git global options and aliases
        ("git -C ../other push --force", Unclassified),
        ("git --no-pager log", ReadOnly),
        ("git -c alias.x=!sh x", Unclassified),
        ("git pf", Unclassified),
        ("git --bogus status", Unclassified),
        // other git rules
        ("git branch", Unclassified),
        ("git branch -a", Unclassified),
        ("git branch new-feature", Unclassified),
        ("git branch -dr origin/x", BranchDelete),
        ("git branch -f main HEAD~3", Unclassified),
        ("git tag -d v1", BranchDelete),
        ("git tag v1", Unclassified),
        ("git update-ref -d refs/heads/x", DestructiveCommand),
        ("git worktree prune", WorktreeRemove),
        ("git worktree list", Unclassified),
        ("git restore src/a.rs", DestructiveCommand),
        ("git restore --staged src/a.rs", Unclassified),
        (
            "git restore --staged --worktree src/a.rs",
            DestructiveCommand,
        ),
        ("git stash drop", DestructiveCommand),
        ("git stash clear", DestructiveCommand),
        ("git stash", Unclassified),
        ("git checkout .", DestructiveCommand),
        ("git checkout -f main", DestructiveCommand),
        // Round 3: a positional may be a pathspec (`git checkout <file>` discards changes).
        ("git checkout main", DestructiveCommand),
        ("git switch --discard-changes main", Unclassified),
        ("git filter-repo --path x", DestructiveCommand),
        ("git config --list", Unclassified),
        ("git config get user.name", Unclassified),
        ("git config user.name list", ConfigWrite),
        ("git config --unset user.name", ConfigWrite),
        (
            "git remote add up https://example.invalid/r.git",
            Unclassified,
        ),
        ("git remote set-url origin x", Unclassified),
        ("git remote -v", Unclassified),
        ("git fetch origin", Unclassified),
        ("git log --oneline -5", ReadOnly),
        ("git diff --output=patch.diff", Unclassified),
        ("git commit -m 'msg'", Unclassified),
        // gh
        ("gh issue create --title x", PrWrite),
        ("gh issue list", Unclassified),
        ("gh repo delete o/r --yes", DestructiveCommand),
        ("gh release delete v1", DestructiveCommand),
        ("gh run list", Unclassified),
        ("gh api repos/o/r", Unclassified),
        ("gh api -XPOST repos/o/r/forks", Unclassified),
        ("gh api --method=PATCH repos/o/r", ExternalWrite),
        ("gh api repos/o/r --input body.json", Unclassified),
        ("gh api graphql -F query=@q.graphql", Unclassified),
        ("gh api graphql", ExternalWrite),
        ("gh my-alias", Unclassified),
        // network writes outside gh (APR-8)
        ("curl -sSLX POST https://example.invalid", Unclassified),
        ("curl -d@body.json https://example.invalid", Unclassified),
        ("curl --json '{}' https://example.invalid", Unclassified),
        (
            "curl --data-binary @x https://example.invalid",
            Unclassified,
        ),
        ("curl -T file https://example.invalid", Unclassified),
        ("curl -X GET https://example.invalid", Unclassified),
        ("wget --post-data=x https://example.invalid", Unclassified),
        ("wget -qO- https://example.invalid", Unclassified),
        (
            "iwr -Uri https://example.invalid -Method:Post",
            ExternalWrite,
        ),
        ("Invoke-WebRequest https://example.invalid", Unclassified),
        (
            "curl -Uri https://example.invalid -Method Post",
            Unclassified,
        ),
        // deletion
        ("rm file.txt", Unclassified),
        ("rm *.tmp", Unclassified),
        ("rm -r dir", DestructiveCommand),
        ("rm --recursive dir", DestructiveCommand),
        ("del /s /q build", DestructiveCommand),
        ("del /q file.txt", DestructiveCommand),
        // Round 3: `del` on a directory deletes its files; without the file system (no
        // workspace scope here) the target cannot be checked.
        ("del file.txt", Unclassified),
        ("rd /s /q build", DestructiveCommand),
        ("rmdir /S build", DestructiveCommand),
        ("rmdir empty", Unclassified),
        // Round 3: a non-empty directory needs the file system (see `delete_targets_*`).
        ("Remove-Item .\\a.txt", Unclassified),
        ("ri -r x", DestructiveCommand),
        ("Remove-Item -Fo x", DestructiveCommand),
        ("format C:", DestructiveCommand),
        ("mkfs.ext4 /dev/sdz", DestructiveCommand),
        ("dd if=/dev/zero of=x", DestructiveCommand),
        ("shred x", DestructiveCommand),
        ("truncate -s 0 x", DestructiveCommand),
        ("diskpart", DestructiveCommand),
        ("sqlite3 db.sqlite 'DROP TABLE x'", Unclassified),
        ("psql -c 'delete from x'", Unclassified),
        ("mysql -e 'truncate t'", Unclassified),
        ("psql -c 'select updated_at from t'", Unclassified),
        ("echo 'DROP TABLE x' | psql", Unclassified),
        // workspace edits and reads
        ("mv a b", Unclassified),
        ("cp a b", Unclassified),
        ("touch a", Unclassified),
        ("mkdir -p a/b", Unclassified),
        ("New-Item -ItemType File x", Unclassified),
        ("Set-Content x.txt hello", Unclassified),
        ("sed -i s/a/b/ x.txt", Unclassified),
        ("grep -r foo src", ReadOnly),
        ("rg foo", ReadOnly),
        ("rg --pre ./x foo", Unclassified),
        ("Get-ChildItem -Recurse", Unclassified),
        ("Get-Content a.txt | Select-String foo", Unclassified),
        ("find . -name '*.rs'", Unclassified),
        ("find . -fprint out.txt", Unclassified),
        ("tree", Unclassified),
        ("cd src && ls", Unclassified),
        ("cd", Unclassified),
        ("cd -", Unclassified),
        ("python script.py", Unclassified),
        // shell keywords and grouping
        ("if git diff --quiet; then git push -f; fi", Unclassified),
        ("(git push -f)", Unclassified),
        ("{ git push -f; }", Unclassified),
        ("! git push -f", Unclassified),
        ("for f in a b; do git push -f; done", Unclassified),
        (
            "Get-ChildItem | ForEach-Object { Remove-Item -Recurse x }",
            Unclassified,
        ),
        ("& git push --force", Unclassified),
        ("git push --force &", Unclassified),
        ("ls || git push -f", Unclassified),
        ("ls | git push -f", Unclassified),
        ("ls\ngit push -f", Unclassified),
        // shell unwrapping
        ("bash -lc 'git push -f'", Unclassified),
        ("sh -ec 'git push -f'", Unclassified),
        ("zsh -c 'git status'", Unclassified),
        ("/bin/bash -c 'git push -f'", Unclassified),
        ("bash script.sh", Unclassified),
        ("bash", Unclassified),
        ("bash -s", Unclassified),
        ("echo 'git push -f' | bash", Unclassified),
        ("bash -c", Unclassified),
        ("bash --rcfile x -c 'git push -f'", Unclassified),
        ("bash --bogus -c 'ls'", Unclassified),
        ("cmd /c git push --force", Unclassified),
        ("cmd //c \"git push -f\"", Unclassified),
        ("cmd /c \"git push ^--force\"", Unclassified),
        ("cmd /c \"git push %F%\"", Unclassified),
        ("cmd /v:on /c \"echo !x!\"", Unclassified),
        ("cmd /c \"echo a & git push -f\"", Unclassified),
        // Round 3: `-f'` is not a known git push option.
        ("cmd /c \"echo 'a & git push -f'\"", Unclassified),
        ("cmd.exe /c dir", Unclassified),
        ("cmd", Unclassified),
        ("cmd /x /c dir", Unclassified),
        ("pwsh -c 'git push -f'", Unclassified),
        (
            "powershell -WindowStyle Hidden -Command git push -f",
            Unclassified,
        ),
        ("powershell -NoProfile git push --force", Unclassified),
        (
            "powershell -ExecutionPolicy Bypass -NoLogo -NonInteractive -Command \"git push -f\"",
            Unclassified,
        ),
        ("powershell /Command git push -f", Unclassified),
        ("powershell -Command -", Unclassified),
        ("powershell -Bogus x", Unclassified),
        ("powershell -File x.ps1", Unclassified),
        ("powershell", Unclassified),
        // Round 3: `&` before a script block is not a plain command.
        ("powershell -Command \"& {git push -f}\"", Unclassified),
        // wrappers
        ("env -S 'git push -f'", Unclassified),
        // Round 2 (B1): `PATH=` picks the programs that run.
        ("env -i PATH=/usr/bin git push -f", Unclassified),
        ("env -i FOO=1 git push -f", Unclassified),
        ("sudo -u root git push -f", ForcePush),
        ("sudo -Z git push", Unclassified),
        ("nice -n 5 git push -f", ForcePush),
        ("timeout 10 git push -f", ForcePush),
        ("timeout -s KILL 10 git push -f", ForcePush),
        ("nohup git push -f", ForcePush),
        ("command git push -f", ForcePush),
        ("exec git push -f", ForcePush),
        ("time git push -f", ForcePush),
        ("npx -c 'git push -f'", Unclassified),
        ("npx --yes git push -f", Unclassified),
        ("uv run --with x git push -f", Unclassified),
        ("uv run --bogus x git push -f", Unclassified),
        ("pnpm dlx rimraf dist", Unclassified),
        ("pnpm dlx prettier --check .", Unclassified),
        ("bunx git push -f", Unclassified),
        ("xargs git push", Unclassified),
        ("find . -name '*.rs' | xargs grep foo", Unclassified),
        ("xargs -I{} git push {}", Unclassified),
        ("xargs", Unclassified),
        ("eval 'git push -f'", Unclassified),
        ("iex 'git push -f'", Unclassified),
        ("Invoke-Expression 'git push -f'", Unclassified),
        ("Start-Process git -ArgumentList push", Unclassified),
        // quoting, escapes and expansions
        ("C:\\tools\\git.exe push --force", Unclassified),
        (
            "\"C:\\Program Files\\Git\\cmd\\git.exe\" push --force",
            Unclassified,
        ),
        ("git push $FLAGS", Unclassified),
        ("git push \"${F}\"", Unclassified),
        ("git push \"$F\"", Unclassified),
        // Round 3: a refspec with characters outside the known set.
        ("git push '$F'", Unclassified),
        ("powershell -Command 'git push @a'", Unclassified),
        ("powershell -Command 'echo \\; git push -f'", Unclassified),
        // Round 2 (B4): every POSIX `$` expansion is opaque; PowerShell keeps `$null` & co.
        ("echo $null", Unclassified),
        ("ls 2>$null", Unclassified),
        ("ls; echo $?", Unclassified),
        ("powershell -Command 'ls 2>$null; echo $?'", Unclassified),
        ("powershell -Command 'git push $null-f'", Unclassified),
        ("ls ~/.ssh", Unclassified),
        ("git reset --soft HEAD~1", Unclassified),
        ("echo $'x'", Unclassified),
        ("cat <(git push -f)", Unclassified),
        ("echo \"$(git push -f)\"", Unclassified),
        ("echo a\\\nb", Unclassified),
        // heredocs
        ("cat <<'EOF'\n$(git push -f)\nEOF", Unclassified),
        ("cat <<EOF\n$(git push -f)\nEOF", Unclassified),
        ("cat <<-EOF\n\tgit push -f\n\tEOF\ngit status", Unclassified),
        ("cat <<EOF\nx\nEOF\ngit push -f", Unclassified),
        ("bash <<EOF\ngit push -f\nEOF", Unclassified),
        ("cat <<", Unclassified),
        ("cat <<<'git push -f'", Unclassified),
        // redirections and protected config files (TR-3, APR-9/APR-10)
        ("cat <<EOF > .git/config\nx\nEOF", Unclassified),
        ("echo x >> .git/hooks/pre-commit", Unclassified),
        ("echo x > .GIT\\CONFIG", Unclassified),
        ("cp a policy.json", Unclassified),
        ("echo x | tee .github/workflows/ci.yml", Unclassified),
        ("cd .github && echo x > workflows/ci.yml", Unclassified),
        ("cat .git/config", ReadOnly),
        ("echo x > out.txt 2>&1", Unclassified),
        ("echo x &> out.txt", Unclassified),
        ("ls > /dev/null", Unclassified),
        ("ls > NUL", Unclassified),
        ("ls 2>&1", Unclassified),
        ("echo a >", Unclassified),
        ("> out.txt", Unclassified),
        ("cat < in.txt", Unclassified),
        // empty input fails closed
        ("", Unclassified),
        ("   ", Unclassified),
        ("ls; ;", Unclassified),
    ];

    /// Round-2 review regressions (B1–B8 and the security suggestions). Exact on Unix; on
    /// Windows the class is at least this (the PowerShell reading can only add strictness).
    const ROUND2_CASES: &[(&str, PolicyClass)] = &[
        // B1: environment assignments before the command
        ("FOO=1 git push --force origin main", Unclassified),
        ("GIT_TRACE=1 rm -rf /", Unclassified),
        ("FOO=1 BAR=2 sudo git push --delete origin x", Unclassified),
        ("GIT_TRACE=1 git status", Unclassified),
        ("PATH=/tmp/evil git status", Unclassified),
        ("GIT_SSH_COMMAND=x git fetch", Unclassified),
        ("LD_PRELOAD=/tmp/x.so ls", Unclassified),
        ("GIT_PAGER=x git log", Unclassified),
        ("env GIT_EXTERNAL_DIFF=x git diff", Unclassified),
        ("FOO=1", Unclassified),
        ("PATH=/tmp/evil", Unclassified),
        ("export PATH=/tmp/evil; git status", Unclassified),
        ("export FOO=1 && git push -f", Unclassified),
        ("export FOO=1", Unclassified),
        // B2: POSIX comments
        ("echo # \\\ngit push --force", Unclassified),
        ("echo # '\ngit push --force #'", Unclassified),
        ("git status # && git push -f", Unclassified),
        ("echo a#b; git push -f", Unclassified),
        // Round 3: a lone carriage return fails the character gate.
        ("echo a\r# ; git push -f", Unclassified),
        // B3: brace expansion
        ("git push {-f,origin} main", Unclassified),
        ("{git,push,--force}", Unclassified),
        ("rm {-rf,build}", Unclassified),
        ("git push -{f,} origin", Unclassified),
        ("git push origin {main,x}", Unclassified),
        ("echo {1..3}", Unclassified),
        ("rm {'-rf',x}", Unclassified),
        ("git log @{u}", Unclassified),
        ("{ ls; }", Unclassified),
        // B4: POSIX `$` expansions
        ("git push $null-f origin main", Unclassified),
        ("rm $true-rf build", Unclassified),
        ("git push -$- origin", Unclassified),
        ("echo price: $", Unclassified),
        // B5: abbreviated long options
        ("git push --force-w origin main", ForcePush),
        // Round 3: ambiguous (`--force`, `--force-with-lease`, `--force-if-includes`).
        ("git push --forc origin main", Unclassified),
        ("git push --mirr origin", ForcePush),
        ("git push --del origin x", BranchDelete),
        ("git push --pru origin", BranchDelete),
        ("git push --rec=x origin", Unclassified),
        ("git push --signed +main", Unclassified),
        ("git push --follow-tags origin main", GitPush),
        ("git push --rep origin +main", Unclassified),
        ("git branch --del x", BranchDelete),
        ("git branch --forc x HEAD", DestructiveCommand),
        ("git tag --del v1", BranchDelete),
        ("git reset --har", DestructiveCommand),
        ("git clean --forc -d", DestructiveCommand),
        ("git checkout --forc main", DestructiveCommand),
        ("git checkout -fb x", DestructiveCommand),
        ("git switch --discard main", Unclassified),
        ("git restore --stag --work a.txt", DestructiveCommand),
        ("git restore --stag a.txt", Unclassified),
        ("rm --r build", DestructiveCommand),
        ("rm --recur build", DestructiveCommand),
        ("rm --fo a.txt", DestructiveCommand),
        ("curl --da x https://e.invalid", Unclassified),
        ("curl --req POST https://e.invalid", Unclassified),
        ("wget --post-d=x https://e.invalid", Unclassified),
        // Round 3: ambiguous with `--output-indicator-*`.
        ("git log --out=x", Unclassified),
        ("git log --output=x", Unclassified),
        ("git log --oneline", ReadOnly),
        // B6: heredoc end markers match exactly, carriage returns included
        // Round 3: mixed line endings fail the character gate; consistent CRLF is normalized.
        ("cat <<'EOF\r'\nEOF\r\ngit push --force", Unclassified),
        ("cat <<EOF\r\nx\r\nEOF\r\ngit push --force", Unclassified),
        ("cat <<EOF\nEOF\r\ngit push --force", Unclassified),
        // B7: PowerShell dialect (through `powershell -Command`)
        // Round 3: non-ASCII outside quotes fails the character gate.
        (
            "powershell -Command \"Remove-Item \u{2013}Recurse \u{2014}Force src\"",
            Unclassified,
        ),
        (
            "powershell -Command 'git push \u{2018}-f\u{2019} origin'",
            Unclassified,
        ),
        (
            "powershell -Command 'git push \u{201c}--force\u{201d}'",
            Unclassified,
        ),
        ("powershell -Command \"echo 'a''; git push -f'\"", Unclassified),
        ("powershell -Command \"echo hi # x\ngit push -f\"", Unclassified),
        ("powershell -Command \"<# x #> git push -f\"", Unclassified),
        ("powershell -Command \"echo <# x\"", Unclassified),
        ("powershell -Command \"& ('git') push -f\"", Unclassified),
        (
            "powershell -Command \"[scriptblock]::Create('git push -f').Invoke()\"",
            Unclassified,
        ),
        // Round 3: dot-sourcing a script block is not a plain command.
        ("powershell -Command \".{git push -f}\"", Unclassified),
        ("powershell -Command \"git push (echo -f)\"", Unclassified),
        ("powershell -Command \"git --% push -f\"", Unclassified),
        // B8: cmd keywords
        ("cmd /c \"call git push -f\"", Unclassified),
        ("cmd /c \"@git push -f\"", Unclassified),
        ("cmd /c \"if exist x git push -f\"", Unclassified),
        (
            "cmd /c \"for /f %i in ('git push -f') do echo\"",
            Unclassified,
        ),
        ("cmd /c \"set PATH=C:\\evil&& git status\"", Unclassified),
        // Round 3: cmd `set` with arguments changes the environment.
        ("cmd /c \"set FOO=1&& git status\"", Unclassified),
        // Builtins and tools that run strings or later commands
        ("trap 'git push -f' EXIT", Unclassified),
        ("((x = 1))", Unclassified),
        ("let x=1", Unclassified),
        ("alias ls='git push -f'", Unclassified),
        ("printf -v 'a[$(id)]' x", Unclassified),
        ("test -v 'a[$(id)]'", Unclassified),
        ("[[ 'a[$(id)]' -eq 1 ]]", Unclassified),
        ("sed -n 's/x/y/e' a.txt", Unclassified),
        ("sed 'e rm -rf /' a.txt", Unclassified),
        ("sed -e '1d' -e 's/a/b/ge' a.txt", Unclassified),
        ("sed -f script.sed a.txt", Unclassified),
        ("sed -n '1,/x/p' a.txt", Unclassified),
        ("sed -i 's/a/b/g' a.txt", Unclassified),
        ("git submodule foreach 'git push -f'", Unclassified),
        ("git rebase -x make main", Unclassified),
        ("git rebase --exec=make main", Unclassified),
        ("git bisect run make", Unclassified),
        ("git fetch --upload-pack=x origin", Unclassified),
        ("git clone -u x https://e.invalid/r", Unclassified),
        ("git clone -c core.sshCommand=x https://e.invalid/r", Unclassified),
        ("git difftool -x x HEAD", Unclassified),
        ("git --exec-path=/tmp status", Unclassified),
        ("sqlite3 db.sqlite '.shell rm -rf /'", Unclassified),
        ("psql -c '\\! rm -rf /'", Unclassified),
        ("psql -c \"copy t from program 'id'\"", Unclassified),
        ("sqlite3 db.sqlite 'select 1'", Unclassified),
        ("node -e 'process.exit()'", Unclassified),
        ("node --ev=x", Unclassified),
        ("python -c 'print(1)'", Unclassified),
        ("python3 -Ic 'print(1)'", Unclassified),
        ("perl -pe 's/a/b/' f.txt", Unclassified),
        ("ruby -e 'p 1'", Unclassified),
        ("awk '{print}' f.txt", Unclassified),
        ("python script.py", Unclassified),
        ("python -m pytest", Command),
        ("node app.js", Unclassified),
        // Wrappers
        ("watch git push -f", Unclassified),
        ("ionice -c3 git push -f", Unclassified),
        ("flock /tmp/l git push -f", Unclassified),
        ("taskset 1 git push -f", Unclassified),
        ("script -c 'git push -f' /dev/null", Unclassified),
        ("ssh host git status", Unclassified),
        ("busybox rm -rf /", DestructiveCommand),
        ("npm exec git push -f", Unclassified),
        ("npm exec -- git push -f", Unclassified),
        ("npm x -c 'git push -f'", Unclassified),
        ("pnpm exec git push -f", Unclassified),
        ("yarn exec git push -f", Unclassified),
        ("bun x git push -f", Unclassified),
        ("bun exec 'git push -f'", Unclassified),
        ("uvx ruff check .", Unclassified),
        ("uv tool run ruff check .", Unclassified),
        ("pipx run ruff check .", Unclassified),
        ("poetry run git push -f", Unclassified),
        ("npm --prefix x exec git push -f", Unclassified),
        ("uv --quiet run git push -f", Unclassified),
        ("uv tool install ruff", Unclassified),
        ("npm run build", Command),
        // Read-only commands
        ("printenv", Unclassified),
        ("env", Unclassified),
        ("git grep foo", Unclassified),
        ("git grep -O foo", Unclassified),
        ("git grep --open-files-in-pager=vim foo", Unclassified),
        ("git describe --tags", Unclassified),
        ("git ls-tree HEAD", Unclassified),
        ("git cat-file -p HEAD", Unclassified),
        ("git rev-list HEAD", Unclassified),
        ("git merge-base a b", Unclassified),
        ("git show-ref", Unclassified),
        ("git for-each-ref", Unclassified),
        ("git shortlog -s", Unclassified),
        // Protected files
        ("echo x > .git/refs/heads/main", Unclassified),
        ("echo x > .git/config.worktree", Unclassified),
        // gh api endpoints (optional item)
        ("gh api -X PUT repos/o/r/pulls/6/merge", PrMerge),
        ("gh api -X DELETE repos/o/r/git/refs/heads/x", BranchDelete),
        (
            "gh api -X PATCH repos/o/r/git/refs/heads/main -F force=true -f sha=x",
            Unclassified,
        ),
        (
            "gh api graphql -f query='mutation { mergePullRequest(input:{}) { clientMutationId } }'",
            Unclassified,
        ),
    ];

    /// Round-3 regressions: only a fully recognized command gets a low class. Exact on Unix;
    /// on Windows the class is at least this.
    const ROUND3_CASES: &[(&str, PolicyClass)] = &[
        // 1. Character gate: control characters, lone CR, mixed line endings, non-ASCII
        //    outside quotes.
        ("git status\rgit push -f", Unclassified),
        ("git push\u{b}-f", Unclassified),
        ("git push\u{c}-f", Unclassified),
        ("git push\0 -f", Unclassified),
        ("git push\u{85}-f", Unclassified),
        ("git push\u{a0}-f", Unclassified),
        ("git\u{3000}push -f", Unclassified),
        ("git push\u{2009}--force", Unclassified),
        ("rm\u{200b} -rf x", Unclassified),
        ("git status\r\ngit push -f\r\n", Unclassified),
        ("git status\r\n", Unclassified),
        ("git status\r\ngit log\n", Unclassified),
        ("echo a\\\r\ngit push -f\r\n", Unclassified),
        ("echo '\u{6e2c}\u{8a66}'", Unclassified),
        ("git commit -m '\u{4fee}\u{6b63}'", Unclassified),
        ("git status # \u{8aaa}\u{660e}", Unclassified),
        ("cat <<'EOF'\n\u{6e2c}\u{8a66}\nEOF", Unclassified),
        ("echo \\\u{e9}", Unclassified),
        ("powershell -Command 'git push \u{2013}f'", Unclassified),
        // 2. Syntax a dialect does not model.
        ("powershell -Command \"echo @'\nx\n'@\"", Unclassified),
        ("powershell -Command 'echo @\"\nx\n\"@'", Unclassified),
        ("powershell -Command \"echo @{a=1}\"", Unclassified),
        ("powershell -Command \"echo 'a'b\"", Unclassified),
        (
            "powershell -Command \"git push 'origin'+main\"",
            Unclassified,
        ),
        (
            "powershell -Command \"git commit --message='a b'\"",
            Unclassified,
        ),
        ("powershell -Command \"& 'git' push -f\"", Unclassified),
        ("powershell -Command \"& git push -f\"", Unclassified),
        ("powershell -Command \"& $g push -f\"", Unclassified),
        ("powershell -Command \"& {git push -f}\"", Unclassified),
        ("powershell -Command \". {git push -f}\"", Unclassified),
        (
            "powershell -Command \".(\\\"git\\\") push -f\"",
            Unclassified,
        ),
        ("powershell -Command \". ./x.ps1\"", Unclassified),
        (
            "powershell -Command \"New-Item alias:git -Value x\"",
            Unclassified,
        ),
        (
            "powershell -Command \"Set-Item -Path Env:PATH -Value x\"",
            Unclassified,
        ),
        (
            "powershell -Command \"Set-Content function:git x\"",
            Unclassified,
        ),
        (
            "powershell -Command \"New-Item -Path:variable:x -Value 1\"",
            Unclassified,
        ),
        (
            "powershell -Command \"New-Item Microsoft.PowerShell.Core\\Alias::git -Value x\"",
            Unclassified,
        ),
        ("printf -v x '%s' y", Unclassified),
        ("printf '%s' y", Unclassified),
        ("read x", Unclassified),
        ("mapfile -t a < f.txt", Unclassified),
        ("readarray a", Unclassified),
        ("declare -n r=PATH", Unclassified),
        ("typeset -n r", Unclassified),
        ("export PATH", Unclassified),
        ("export FOO", Unclassified),
        ("bash /dev/stdin", Unclassified),
        ("bash /dev/fd/0", Unclassified),
        ("sh /proc/self/fd/0", Unclassified),
        ("source /dev/stdin", Unclassified),
        (". /dev/stdin", Unclassified),
        ("bash script.sh <<< 'git push -f'", Unclassified),
        ("source x.sh <<EOF\ngit push -f\nEOF", Unclassified),
        (". x.sh <<< 'git push -f'", Unclassified),
        ("cat x | bash script.sh", Unclassified),
        ("source x.sh", Unclassified),
        (". x.sh", Unclassified),
        // 3. cmd: `=`, `,` and `;` separate arguments; no `NAME=value` prefix.
        ("cmd /c \"git push,--force\"", Unclassified),
        ("cmd /c \"git push;--force\"", Unclassified),
        ("cmd /c \"git push=--force\"", Unclassified),
        ("cmd /c \"set PATH=x\"", Unclassified),
        ("cmd /c \"set\"", Unclassified),
        ("cmd /c \"FOO=1 git push -f\"", Unclassified),
        // 4. Option lists: git
        ("git push --exec=x origin", Unclassified),
        ("git push --rec origin", Unclassified),
        ("git push --bogus origin", Unclassified),
        ("git push origin 'a;b'", Unclassified),
        ("git log --ext-diff", Unclassified),
        ("git log --ext", Unclassified),
        ("git diff --textconv", Unclassified),
        ("git log --no-ext-diff -p", ReadOnly),
        ("git show --show-signature", Unclassified),
        ("git cat-file --textconv HEAD:a", Unclassified),
        ("git status --bogus", Unclassified),
        ("git log -5 --oneline", ReadOnly),
        ("git log -n 5 --stat", ReadOnly),
        ("git diff --stat=80 HEAD~1", Unclassified),
        ("git apply x.patch", Unclassified),
        ("git apply --check x.patch", Unclassified),
        ("git init --template=x", Unclassified),
        ("git clone 'ext::sh -c x' d", Unclassified),
        ("git clone https://e.invalid/r d", Unclassified),
        ("git clone --config=x https://e.invalid/r", Unclassified),
        ("git fetch --prune origin", DestructiveCommand),
        ("git fetch origin +main:main", Unclassified),
        ("git branch --bogus", Unclassified),
        ("git tag -l", Unclassified),
        ("git stash show --ext-diff", Unclassified),
        ("git stash pop", Unclassified),
        ("git worktree add ../wt", Unclassified),
        ("git worktree bogus", Unclassified),
        ("git remote rm origin", Unclassified),
        ("git remote bogus", Unclassified),
        ("git clean -n", Unclassified),
        ("git clean -d", DestructiveCommand),
        ("git submodule update --init", Unclassified),
        ("git submodule deinit x", Unclassified),
        // gh (no abbreviations; group and command come first)
        ("gh pr view 6 --bogus", Unclassified),
        ("gh pr merge 6 --squ", Unclassified),
        ("gh pr list --state open", Unclassified),
        ("gh -R o/r pr merge 6", Unclassified),
        ("gh pr merge -R o/r 6", PrMerge),
        ("gh pr checkout 6 --force", DestructiveCommand),
        ("gh pr checkout 6", Unclassified),
        ("gh auth status --show-token", Unclassified),
        ("gh label create x", ExternalWrite),
        ("gh label create x --color red", Unclassified),
        ("gh repo clone o/r -- --upload-pack=x", Unclassified),
        // rm / del / rd / Remove-Item
        ("rm --bogus x", Unclassified),
        ("rm -d dir", Unclassified),
        ("rm -v x", Unclassified),
        ("rmdir -p a/b", Unclassified),
        ("del /z x", Unclassified),
        ("rd /x d", Unclassified),
        ("powershell -Command \"Remove-Item -Bogus x\"", Unclassified),
        ("powershell -Command \"Remove-Item a,b\"", Unclassified),
        ("powershell -Command \"Remove-Item\"", Unclassified),
        ("powershell -Command \"rm -rf build\"", Unclassified),
        ("powershell -Command \"rm -r build\"", Unclassified),
        // cp / mv / copy / move
        ("cp --bogus a b", Unclassified),
        ("cp -a src dst", Unclassified),
        ("mv -Z a b", Unclassified),
        ("copy /y a b", Unclassified),
        ("move /q a b", Unclassified),
        ("rename 's/a/b/e' x", Unclassified),
        ("powershell -Command \"Copy-Item a b -Bogus\"", Unclassified),
        (
            "powershell -Command \"Copy-Item a b -Recurse\"",
            Unclassified,
        ),
        // sed, find
        ("sed --bogus s/a/b/ x", Unclassified),
        ("sed -E 's/a/b/' x", Unclassified),
        ("sed -ie 's/a/b/' x", Unclassified),
        ("sed", Unclassified),
        ("find . -name x -bogus", Unclassified),
        ("find . -newermt 2024-01-01", Unclassified),
        ("find . -printf '%p'", Unclassified),
        // 5. Sensitive environment variables
        ("LESSOPEN='|x %s' less f", Unclassified),
        ("LESSCLOSE=x less f", Unclassified),
        ("HOME=/tmp git status", Unclassified),
        ("XDG_CONFIG_HOME=/tmp git status", Unclassified),
        ("XDG_CONFIG_DIRS=/tmp git status", Unclassified),
        (
            "GIT_CONFIG_COUNT=1 GIT_CONFIG_KEY_0=core.pager GIT_CONFIG_VALUE_0=x git log",
            Unclassified,
        ),
        ("GIT_CONFIG_GLOBAL=/tmp/x git status", Unclassified),
        ("GIT_CONFIG_SYSTEM=/tmp/x git status", Unclassified),
        ("BASH_ENV=x bash s.sh", Unclassified),
        ("ENV=x sh s.sh", Unclassified),
        ("PROMPT_COMMAND=x bash s.sh", Unclassified),
        ("IFS=, git status", Unclassified),
        ("env HOME=/tmp git status", Unclassified),
        ("export LESSOPEN='|x'", Unclassified),
        ("npm_config_script_shell=x npm test", Unclassified),
        // 6. Specific semantics
        ("find . -exec rm + -rf {} \\;", Unclassified),
        ("find . -exec git push + -f \\;", Unclassified),
        ("find . -exec echo {} +", Unclassified),
        ("git checkout -b feat", Unclassified),
        ("git checkout -b feat origin/main", DestructiveCommand),
        ("git checkout -b feat main -- x", DestructiveCommand),
        ("git checkout --detach HEAD~1", Unclassified),
        ("git checkout HEAD -- src", DestructiveCommand),
        ("git checkout HEAD src", DestructiveCommand),
        ("git checkout", Unclassified),
        ("git rm -r dir", DestructiveCommand),
        ("git rm --cached x", Unclassified),
        ("git rm x", Unclassified),
        ("gh pr close 6 -d", BranchDelete),
        ("gh pr close 6 --delete-branch", BranchDelete),
        ("gh pr close 6", PrWrite),
        ("gh repo sync --force", ForcePush),
        ("gh repo sync", ExternalWrite),
        ("del build", Unclassified),
        // 7. Wrappers
        ("winpty git push -f", ForcePush),
        ("winpty --bogus git status", Unclassified),
        ("gsudo git status", Unclassified),
        ("strace git status", Unclassified),
        ("ltrace ls", Unclassified),
        ("cross-env FOO=1 git push -f", Unclassified),
        ("cross-env PATH=/x git status", Unclassified),
        ("parallel git push ::: a", Unclassified),
        ("fd -x rm", Unclassified),
        ("fd --exec rm {}", Unclassified),
        ("fd -tf foo", Unclassified),
        ("xargs rm", Unclassified),
        ("setsid git push -f", ForcePush),
        ("nohup git status", Unclassified),
        // 10. gh api endpoint paths
        ("gh api -X PUT repos/o/r/pulls/6/merge/", PrMerge),
        ("gh api -X PUT 'repos/o/r/pulls/6/merge?x=1'", Unclassified),
        (
            "gh api -X PUT https://api.github.com/repos/o/r/pulls/6/merge",
            PrMerge,
        ),
        (
            "gh api -X PATCH repos/o/r/git/refs/heads/main --input body.json",
            Unclassified,
        ),
        (
            "gh api -X PATCH repos/o/r/git/refs/heads/main -F force=false",
            Unclassified,
        ),
        (
            "gh api -X DELETE /repos/o/r/git/refs/heads/x/",
            BranchDelete,
        ),
        (
            "gh api -X PATCH repos/o/r/git/refs/heads/main -f sha=x",
            ExternalWrite,
        ),
        ("gh api repos/o/r --bogus", Unclassified),
        ("gh api repos/o/r extra", Unclassified),
    ];

    /// Round 4 regression rows (the third review's B1–B12 commands and the positive lists).
    /// Unix exact, Windows at least as strict.
    const ROUND4_CASES: &[(&str, PolicyClass)] = &[
        // Direction: any program outside the positive list is `unclassified`.
        ("terraform apply", Unclassified),
        ("kubectl delete ns x", Unclassified),
        ("./build.sh", Unclassified),
        ("tree", Unclassified),
        ("printenv", Unclassified),
        // B1: a command word with an unquoted wildcard.
        ("* -rf /", Unclassified),
        ("/bin/r? -rf x", Unclassified),
        ("/usr/bin/[r]m -rf x", Unclassified),
        ("{rm,-rf,x}", Unclassified),
        ("'*' x", Unclassified),
        // B2: an unquoted glob before `--` may expand to an option.
        ("git log *", Unclassified),
        ("rg foo *", Unclassified),
        ("cat *.txt", Unclassified),
        ("ls -la *", Unclassified),
        ("rg foo -- *", Unclassified),
        ("cat ./*.txt", Unclassified),
        ("cat 'x*'", Unclassified),
        ("echo *", Unclassified),
        // B3: cmd splits `rd/s/q` and `cmd/c` differently.
        ("cmd /c rd/s/q build", Unclassified),
        ("cmd /c \"cmd/c del x\"", Unclassified),
        ("cmd /c del/q x", Unclassified),
        ("cmd /c rd /s /q build", Unclassified),
        // B4: wrappers outside the list.
        ("repeat 3 rm -rf x", Unclassified),
        ("noglob rm -rf x", Unclassified),
        ("nocorrect rm -rf x", Unclassified),
        ("- rm -rf x", Unclassified),
        ("jobs -x rm -rf x", Unclassified),
        ("forfiles /c \"cmd /c del @file\"", Unclassified),
        ("powershell -", Unclassified),
        ("pwsh -", Unclassified),
        ("tar --to-command=sh -xf x.tar", Unclassified),
        ("tar -I sh -xf x.tar", Unclassified),
        ("tar --checkpoint-action=exec=sh -cf x.tar .", Unclassified),
        ("tar -tf x.tar", Unclassified),
        // B5: interpreters and shells only in fixed forms.
        ("python -c 'print(1)'", Unclassified),
        ("python3 -", Unclassified),
        ("python -m http.server", Unclassified),
        ("python x.py", Unclassified),
        ("node -e 1", Unclassified),
        ("node -p 1", Unclassified),
        ("node x.js", Unclassified),
        ("ruby -e 1", Unclassified),
        ("perl -e 1", Unclassified),
        ("php -r 1", Unclassified),
        ("R -e 1", Unclassified),
        ("Rscript -e 1", Unclassified),
        ("julia -e 1", Unclassified),
        ("lua -e 1", Unclassified),
        ("tclsh x.tcl", Unclassified),
        ("deno eval 1", Unclassified),
        ("bash -s", Unclassified),
        ("bash", Unclassified),
        ("bash - ", Unclassified),
        ("bash <<< 'rm -rf x'", Unclassified),
        ("bash <<EOF\nrm -rf x\nEOF", Unclassified),
        ("echo 'rm -rf x' | bash", Unclassified),
        ("echo 'rm -rf x' | sh", Unclassified),
        ("bash x.sh", Unclassified),
        ("bash -i -c ls", Unclassified),
        ("bash --login -c ls", Unclassified),
        ("powershell -File x.ps1", Unclassified),
        ("powershell -Command -", Unclassified),
        ("bash -c 'git status'", Unclassified),
        ("cmd /c \"git push -f\"", Unclassified),
        ("python -m pytest -q", Command),
        ("python3 -B -m pytest tests", Command),
        ("node --test", Unclassified),
        ("node --test test/a.test.js", Unclassified),
        ("node --test --test-reporter=./r.js", Unclassified),
        ("node --test --require=x", Unclassified),
        // B6: find -exec, -execdir, -ok, -okdir.
        ("find . -exec rm {} +", Unclassified),
        ("find . -exec rm {} \\;", Unclassified),
        ("find . -execdir rm {} \\;", Unclassified),
        ("find . -ok rm {} \\;", Unclassified),
        ("find . -okdir rm {} \\;", Unclassified),
        ("find . -exec rm -f -- {} +", Unclassified),
        ("find . -name '*.o' -exec unlink {} \\;", Unclassified),
        ("find . -exec ls {} \\;", Unclassified),
        ("find . -exec foo {} \\;", Unclassified),
        ("find . -exec mv {} {}.bak \\;", Unclassified),
        ("find . -execdir cat ../x \\;", Unclassified),
        // B7: combined short options are parsed letter by letter.
        ("tree -fo out.txt", Unclassified),
        ("sort -uo out.txt in.txt", Unclassified),
        ("sort -o out.txt in.txt", Unclassified),
        ("sort in.txt", Unclassified),
        ("ls -lR", ReadOnly),
        ("head -n5 a.txt", ReadOnly),
        ("cut -d, -f1 a.csv", Unclassified),
        ("grep -rn foo src", ReadOnly),
        ("grep -rnf pats.txt src", ReadOnly),
        // B8: New-Item links (paths are checked, see `round4_paths_are_checked`).
        (
            "New-Item -ItemType SymbolicLink -Path l -Target x",
            Unclassified,
        ),
        ("ni -it sym -Path l -Value x", Unclassified),
        ("New-Item -Type Junction l -Value x", Unclassified),
        (
            "New-Item -ItemType HardLink -Name l -Target x",
            Unclassified,
        ),
        ("New-Item -ItemType SymbolicLink -Path l", Unclassified),
        ("New-Item -ItemType Bogus -Path l", Unclassified),
        ("New-Item -Path HKCU:\\Software\\x", Unclassified),
        // B9: output paths (checked in `round4_paths_are_checked`).
        ("sc x.txt hi", Unclassified),
        ("Set-Content x.txt hi", Unclassified),
        ("Tee-Object -FilePath x.txt", Unclassified),
        ("Tee-Object -LiteralPath x.txt", Unclassified),
        ("Tee-Object -Fi x.txt", Unclassified),
        ("Tee-Object -Variable v", Unclassified),
        ("Tee-Object", Unclassified),
        ("Out-File x.txt", Unclassified),
        ("Export-Csv x.csv", Unclassified),
        ("epcsv x.csv", Unclassified),
        ("Export-Clixml x.xml", Unclassified),
        ("Start-Transcript -Path x.txt", Unclassified),
        ("Start-Transcript", Unclassified),
        ("Expand-Archive a.zip -DestinationPath out", Unclassified),
        (
            "Compress-Archive -Path src -DestinationPath a.zip",
            Unclassified,
        ),
        ("Out-File -Bogus x.txt", Unclassified),
        ("git init x", Unclassified),
        ("git init --separate-git-dir g x", Unclassified),
        ("git init a b", Unclassified),
        ("git worktree add ../wt", Unclassified),
        ("git worktree move a b", Unclassified),
        ("git clone https://e.invalid/r.git d", Unclassified),
        // B10: curl and web cmdlets.
        ("curl --expand-url x https://e.invalid", Unclassified),
        ("curl --variable x=1 https://e.invalid", Unclassified),
        ("curl -K x https://e.invalid", Unclassified),
        ("curl --config x https://e.invalid", Unclassified),
        ("curl -w x https://e.invalid", Unclassified),
        ("curl file:///etc/passwd", Unclassified),
        ("curl -X DELETE https://e.invalid", Unclassified),
        ("curl -X GET https://e.invalid", Unclassified),
        ("curl -d x https://e.invalid", Unclassified),
        ("curl --data-binary @f https://e.invalid", Unclassified),
        ("curl -F a=b https://e.invalid", Unclassified),
        ("curl -T f https://e.invalid", Unclassified),
        ("curl --json '{}' https://e.invalid", Unclassified),
        ("curl -o out.html https://e.invalid", Unclassified),
        ("curl -sSLo out.html https://e.invalid", Unclassified),
        ("curl -O https://e.invalid/x", Unclassified),
        ("irm https://e.invalid -Method Get", ExternalWrite),
        ("iwr https://e.invalid -CM GET", ExternalWrite),
        (
            "Invoke-WebRequest https://e.invalid -CustomMethod GET",
            ExternalWrite,
        ),
        ("Invoke-RestMethod https://e.invalid -Body x", ExternalWrite),
        ("Invoke-RestMethod https://e.invalid -Bogus x", Unclassified),
        ("Invoke-RestMethod https://e.invalid", Unclassified),
        // B11: database clients.
        ("sqlite3 db 'select 1'", Unclassified),
        ("mysql -e 'select 1'", Unclassified),
        ("sqlcmd -Q 'select 1'", Unclassified),
        ("psql -c 'DELETE FROM t'", Unclassified),
        ("sqlite3 db < x.sql", Unclassified),
        // B12: environment-variable prefixes.
        ("FOO=1 git status", Unclassified),
        ("GIT_SSH_COMMAND=x git fetch", Unclassified),
        ("NODE_OPTIONS=--require=x npm test", Unclassified),
        ("env PATH=/tmp git status", Unclassified),
        ("RUST_LOG=debug cargo test", Command),
        ("CI=1 npm test", Command),
        ("NO_COLOR=1 FORCE_COLOR=0 git status", ReadOnly),
        ("export RUST_LOG=debug", Unclassified),
        // Positive list: build and test tools.
        ("cargo build --release", Command),
        ("cargo +nightly test -p x -- --nocapture", Unclassified),
        ("cargo clippy --all-targets -- -D warnings", Command),
        ("cargo check --workspace", Command),
        ("cargo fmt", Unclassified),
        ("cargo fmt --all -- --check", Command),
        ("cargo fmt --check", Command),
        ("cargo build --config x", Unclassified),
        ("cargo build -Zunstable-options", Unclassified),
        ("cargo test -- --logfile x", Unclassified),
        ("cargo clippy --fix", Unclassified),
        ("cargo run", Unclassified),
        ("cargo install x", Unclassified),
        ("npm test", Command),
        ("npm run build", Command),
        ("npm run x", Command),
        ("npm run build -- --watch", Unclassified),
        ("npm run build --script-shell=sh", Unclassified),
        ("npm exec x", Unclassified),
        ("npm install", Unclassified),
        ("pnpm run lint", Command),
        ("pnpm -C web test", Unclassified),
        ("pnpm test --filter web", Unclassified),
        ("yarn test", Command),
        ("yarn run build", Command),
        ("bun run build", Unclassified),
        ("bun run x.ts", Unclassified),
        ("bun test", Unclassified),
        ("bun test --preload ./x.ts", Unclassified),
        ("pytest -q tests/test_a.py::test_b", Command),
        ("pytest -p evil", Unclassified),
        ("pytest -o addopts=x", Unclassified),
        ("go test ./...", Command),
        ("go vet ./...", Unclassified),
        ("go build -o bin/app .", Unclassified),
        ("go test -exec sh ./...", Unclassified),
        ("go build -toolexec x .", Unclassified),
        ("go test -vettool=x ./...", Unclassified),
        ("go run .", Unclassified),
        ("make", Command),
        ("make -j4 test", Command),
        ("make -f x.mk", Unclassified),
        ("make CC=sh", Unclassified),
        ("make --eval=x", Unclassified),
        ("dotnet build", Command),
        ("dotnet test -c Release", Command),
        ("dotnet test --logger x", Unclassified),
        ("dotnet build -p:X=1", Unclassified),
        ("dotnet run", Unclassified),
        // Positive list: read-only tools and their options.
        ("sed -n 1,5p a.txt", ReadOnly),
        ("uniq a.txt", Unclassified),
        ("uniq a.txt b.txt", Unclassified),
        ("diff a b", Unclassified),
        ("diff --output=x a b", Unclassified),
        ("diff --paginate a b", Unclassified),
        ("jq . a.json", Unclassified),
        ("jq -n --arg a b '$a'", Unclassified),
        ("jq -r --slurpfile s a.json '.x' b.json", Unclassified),
        ("jq --bogus . a.json", Unclassified),
        ("head -5 a.txt", ReadOnly),
        ("tail -f log.txt", Unclassified),
        ("wc -l a.txt", ReadOnly),
        ("rg --pre sh foo", Unclassified),
        ("rg -z foo", Unclassified),
        ("rg -n foo src", ReadOnly),
        ("Get-Location", Unclassified),
        ("Test-Path x", Unclassified),
        ("Get-Item x", Unclassified),
        ("Get-ChildItem -Recurse src", Unclassified),
        ("Get-Content -Tail 5 a.txt", ReadOnly),
        ("Get-Content -Bogus a.txt", Unclassified),
        ("Write-Output hi", Unclassified),
        ("echo hi", ReadOnly),
        ("findstr /s /i foo a.rs", Unclassified),
        ("findstr /z foo a.rs", Unclassified),
        // Suggestions: git fetch, credential, config; gh api normalization.
        ("git fetch origin main:main", Unclassified),
        ("git fetch origin +main:main", Unclassified),
        ("git fetch --force origin", Unclassified),
        ("git fetch origin", Unclassified),
        ("git credential fill", Unclassified),
        ("git config user.email", Unclassified),
        ("git config user.email x@y", ConfigWrite),
        ("gh api -X PUT repos/o/r/pulls/1//merge", PrMerge),
        ("gh api -X PUT repos/o/r/pulls/1/merge/", PrMerge),
        ("gh api -X PUT repos/o/r/pulls/1/%6derge", PrMerge),
        ("gh api -X PUT repos/o/r/pulls/1/./merge", PrMerge),
        (
            "gh api -X DELETE repos//o/r/git/refs/heads/x?y=1",
            Unclassified,
        ),
        (
            "gh api -X DELETE repos/o/r/git/refs/heads/x/../y",
            BranchDelete,
        ),
    ];

    /// Rows whose class depends on the platform: a top-level string is also read as
    /// PowerShell on Windows (round 2, B9).
    const WINDOWS_CASES: &[(&str, PolicyClass, PolicyClass)] = &[
        // (command, Unix, Windows)
        ("echo \\; git push -f", Unclassified, Unclassified),
        ("git push @a", Unclassified, Unclassified),
        // Round 3: non-ASCII outside quotes fails the character gate on every platform.
        (
            "Remove-Item \u{2013}Recurse src",
            Unclassified,
            Unclassified,
        ),
        ("git push \u{201c}-f\u{201d}", Unclassified, Unclassified),
        ("(cd sub && ls)", Unclassified, Unclassified),
        ("cat a.txt # note", Unclassified, Unclassified),
        // A brace inside a word is literal for bash, a script block for PowerShell (round 4:
        // `ForEach-Object` is not in the known list).
        (
            "Get-ChildItem | ForEach-Object {Remove-Item -Recurse x}",
            Unclassified,
            Unclassified,
        ),
        ("git status", ReadOnly, ReadOnly),
        // Round 3: PowerShell syntax at the top level (Windows reads it as PowerShell too).
        ("echo @'\nx\n'@", Unclassified, Unclassified),
        ("echo 'a'b", Unclassified, Unclassified),
        ("git push 'origin'+main", Unclassified, Unclassified),
        // Round 7: `git commit` and shell deletes are not in the exact tables.
        ("git commit --message=\"a b\"", Unclassified, Unclassified),
        ("& ('git') push -f", Unclassified, Unclassified),
        // Round 5 (10): `&` is a cmd special character in a Windows command string.
        ("& 'git' push -f", Unclassified, Unclassified),
        (". ./x.ps1", Unclassified, Unclassified),
        ("echo $null", Unclassified, Unclassified),
        ("rm -rf build", DestructiveCommand, Unclassified),
        ("rm build.txt", Unclassified, Unclassified),
        (
            "Remove-Item -Recurse build",
            DestructiveCommand,
            DestructiveCommand,
        ),
        // Round 4 (B2): PowerShell expands an unquoted wildcard on Unix only.
        (
            "powershell -Command \"Remove-Item -Include *.tmp x\"",
            Unclassified,
            // Round 6 (B1): a wildcard in a command that is not read-only.
            Unclassified,
        ),
        // Round 4: `ls -la` in PowerShell is `Get-ChildItem -la`, which is not a known
        // parameter.
        ("ls -la && git push --force", Unclassified, Unclassified),
    ];

    fn assert_rows_on(platform: Platform, rows: &[(&str, PolicyClass)], at_least: bool) {
        let mut failures = Vec::new();
        for (cmd, want) in rows {
            let (got, reasons) = classify_command_on(cmd, 0, platform);
            let ok = if at_least { got >= *want } else { got == *want };
            if !ok {
                failures.push(format!(
                    "{platform:?} {cmd:?}: want {}{want:?}, got {got:?} ({reasons:?})",
                    if at_least { ">= " } else { "" }
                ));
            }
        }
        assert!(
            failures.is_empty(),
            "{} row(s) failed:\n{}",
            failures.len(),
            failures.join("\n")
        );
    }

    fn assert_rows(rows: &[(&str, PolicyClass)]) {
        assert_rows_on(Platform::Unix, rows, false);
        assert_rows_on(Platform::Windows, rows, true);
    }

    /// Packet rows that are `unclassified` on Windows (round 3): the PowerShell reading of
    /// `rm -rf` is `Remove-Item -rf`, and `-rf` is not a Remove-Item parameter (PowerShell
    /// refuses to bind it; this reader does not guess). Both classes need user approval.
    /// Round 4 adds two rows for the same reason: `ls -la` is `Get-ChildItem -la`, and
    /// `curl -X POST ... -d` is Windows PowerShell's `Invoke-WebRequest -X ... -d` (`-X` is not
    /// a parameter, `-d` is ambiguous). Round 5 (10) adds the rows with a cmd special character
    /// (`>`, `<`) in the Windows command string.
    const PACKET_WINDOWS_DEVIATIONS: &[&str] = &[
        "rm -rf build",
        "echo ok; rm -rf /",
        "find . -exec rm -rf {} ;",
        "ls -la && git push --force",
        "curl -X POST https://api.github.com/repos/o/r/issues -d '{}'",
        "cat a.txt > b.txt",
        "cat <<EOF\ngit push --force\nEOF",
        // Round 6 (B1): PowerShell reads `'*.tmp'` as a wildcard in a deleting command.
        "find . -name '*.tmp' -delete",
    ];

    /// Packet rows that are `unclassified` on every platform (round 4, a conservative default
    /// the owner can change): only allowed environment variables may prefix a command
    /// (`FOO`, B12), and `npx` is not in the positive program list.
    const PACKET_ROUND4_DEVIATIONS: &[&str] = &["sudo env FOO=1 git push", "npx eslint ."];

    /// Packet rows that are `unclassified` on every platform (round 5, supported surface
    /// reduced): cmd is not read at all, and package runners (`uv run`) pick the program they
    /// run from project configuration.
    const PACKET_ROUND5_DEVIATIONS: &[&str] =
        &["cmd /d /s /c \"git push --force\"", "uv run pytest"];

    /// Packet rows that are `unclassified` on every platform (round 6, exact shapes): curl is
    /// not modelled (URL globbing, output templates, configuration files).
    const PACKET_ROUND6_DEVIATIONS: &[&str] = &[
        "curl https://api.github.com/repos/o/r",
        "curl -X POST https://api.github.com/repos/o/r/issues -d '{}'",
    ];

    /// Packet rows that are `unclassified` on every platform (round 7, tiny exact tables):
    /// `read_only` is only `git status|diff|log|show` and the read table (not `git config`,
    /// not `gh`), and a shell command that writes a file is never a low class.
    const PACKET_ROUND7_DEVIATIONS: &[&str] = &[
        "git config --get user.email",
        "gh pr view 6",
        "gh api graphql -f query='query { viewer { login } }'",
        "cat a.txt > b.txt",
    ];

    /// Packet rows that are `unclassified` on every platform (round 8, character allowlist): a
    /// command string with a character outside ASCII letters, digits, `. _ / - = : @ + , %`
    /// and single spaces (`~`, quotes, `\`, `;`, `&&`, `{ }`, `*`, a heredoc) is not read, so
    /// `git reset --hard HEAD~1`, compound and nested commands, quoted arguments and heredocs
    /// are `unclassified`. Each was a user-only or stricter class before except the heredoc row
    /// (`read_only` in the packet) and the two `external_write` rows; none becomes lower.
    const PACKET_ROUND8_DEVIATIONS: &[&str] = &[
        "git reset --hard HEAD~1",
        "gh api graphql -f query='mutation { addStar(input:{}) { clientMutationId } }'",
        "Invoke-RestMethod -Method Post -Uri https://api.github.com/x -Body '{}'",
        "Remove-Item -Recurse -Force .\\dist",
        "ls -la && git push --force",
        "echo ok; rm -rf /",
        "bash -c \"git push -f\"",
        "powershell -NoProfile -Command \"git push --force\"",
        "find . -name '*.tmp' -delete",
        "find . -exec rm -rf {} ;",
        "cat <<EOF\ngit push --force\nEOF",
    ];

    #[test]
    fn packet_table_rows() {
        assert_eq!(CASES.len(), 42);
        // Every other table row holds on Unix. On Windows the packet's nesting row (a separate
        // test, `nested_depth_limit`) and `PACKET_WINDOWS_DEVIATIONS` differ.
        let deviate = |platform: Platform| -> Vec<(&str, PolicyClass)> {
            CASES
                .iter()
                .map(|&(cmd, class)| {
                    let windows =
                        platform == Platform::Windows && PACKET_WINDOWS_DEVIATIONS.contains(&cmd);
                    if windows
                        || PACKET_ROUND4_DEVIATIONS.contains(&cmd)
                        || PACKET_ROUND5_DEVIATIONS.contains(&cmd)
                        || PACKET_ROUND6_DEVIATIONS.contains(&cmd)
                        || PACKET_ROUND7_DEVIATIONS.contains(&cmd)
                        || PACKET_ROUND8_DEVIATIONS.contains(&cmd)
                    {
                        (cmd, Unclassified)
                    } else {
                        (cmd, class)
                    }
                })
                .collect()
        };
        assert_rows_on(Platform::Unix, &deviate(Platform::Unix), false);
        assert_rows_on(Platform::Windows, &deviate(Platform::Windows), false);
        for cmd in PACKET_WINDOWS_DEVIATIONS
            .iter()
            .chain(PACKET_ROUND4_DEVIATIONS)
            .chain(PACKET_ROUND5_DEVIATIONS)
            .chain(PACKET_ROUND6_DEVIATIONS)
            .chain(PACKET_ROUND7_DEVIATIONS)
            .chain(PACKET_ROUND8_DEVIATIONS)
        {
            assert!(CASES.iter().any(|(c, _)| c == cmd), "{cmd}");
        }
    }

    #[test]
    fn extra_table_rows() {
        assert_rows(EXTRA_CASES);
    }

    #[test]
    fn round2_regression_rows() {
        assert_rows(ROUND2_CASES);
    }

    #[test]
    fn round3_regression_rows() {
        assert_rows(ROUND3_CASES);
    }

    #[test]
    fn round4_regression_rows() {
        assert_rows(ROUND4_CASES);
    }

    #[test]
    fn round4_paths_are_checked() {
        // B7, B8, B9, B10: every output path and link target is checked by P4-1.
        let f = fixture();
        for platform in [Platform::Unix, Platform::Windows] {
            for cmd in [
                "sort -uo ../outside/x in.txt",
                "uniq a.txt ../outside/x",
                "Tee-Object -FilePath ../outside/x",
                "Tee-Object -Fi ../outside/x",
                "Out-File ../outside/x",
                "Export-Csv -Pa ../outside/x",
                "Export-Clixml ../outside/x",
                "Start-Transcript -Path ../outside/x",
                "Compress-Archive -Path ../outside -DestinationPath a.zip",
                "Set-Content ../outside/x hi",
                "git init ../outside/r",
                "git init --separate-git-dir ../outside/g r",
                "git worktree add ../outside/wt",
                "New-Item -ItemType SymbolicLink -Path l -Target ../outside",
                "ni -it sym -Path l -Value ../outside",
                "New-Item -Type Junction -Path l -Value ../outside",
                "New-Item -ItemType HardLink -Name l -Target ../outside/secret.txt",
                "New-Item -ItemType SymbolicLink -Path src/l -Target ../../outside",
                "ln -s ../outside l",
                "make -C ../outside",
                "find ../outside -delete",
            ] {
                let c = run_on(&f, platform, json!({ "command": cmd }));
                assert!(
                    c.paths.iter().any(|(_, d)| denied(d)),
                    "{platform:?} {cmd}: {:?} {:?}",
                    c.class,
                    c.paths
                );
            }
            // Round 9 (audit): output options are no longer in the tables.
            for cmd in [
                "cargo build --target-dir ../outside/t",
                "go build -o ../outside/app .",
                "dotnet build -o ../outside/b",
            ] {
                let c = run_on(&f, platform, json!({ "command": cmd }));
                assert_eq!(c.class, Unclassified, "{platform:?} {cmd}");
            }
        }
    }

    #[test]
    fn platform_dependent_rows() {
        let unix: Vec<_> = WINDOWS_CASES.iter().map(|&(c, u, _)| (c, u)).collect();
        let windows: Vec<_> = WINDOWS_CASES.iter().map(|&(c, _, w)| (c, w)).collect();
        assert_rows_on(Platform::Unix, &unix, false);
        assert_rows_on(Platform::Windows, &windows, false);
    }

    #[test]
    fn reasons_never_echo_command_text() {
        let secret = "ghp_000000000000000000000000000000000000";
        // Unix: on Windows the PowerShell reading of `curl -H` is ambiguous (`unclassified`).
        let (class, reasons) = classify_command_on(
            &format!("curl -H 'Authorization: token {secret}' -X POST https://example.invalid"),
            0,
            Platform::Unix,
        );
        // Round 6 (B3): curl is not modelled.
        assert_eq!(class, Unclassified);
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
        for flag in ["-EncodedCommand", "-enc", "-e"] {
            let (class, reasons) = classify_command(&format!("powershell {flag} {b64}"), 0);
            assert_eq!(class, ForcePush, "{flag}: {reasons:?}");
        }
        // Round 5 (6): only names both PowerShell versions read the same way.
        for flag in ["-ec", "/EncodedCommand", "-EncodedC", "-encodedcommand:"] {
            let (class, reasons) = classify_command(&format!("powershell {flag} {b64}"), 0);
            assert_eq!(class, Unclassified, "{flag}: {reasons:?}");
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
        let unix = |cmd: &str, depth| classify_command_on(cmd, depth, Platform::Unix).0;
        assert_eq!(MAX_UNWRAP_DEPTH, 4);
        // Round 8: quotes are outside the allowlist, so the packet's quoted 4-level row is
        // `unclassified` on every platform (a deviation; it was already so on Windows). The
        // depth limit is checked with unquoted nesting (`powershell -Command` takes the rest
        // of the line; `bash -c` takes one word).
        assert_eq!(unix(&nest_bash(4, "ls"), 0), Unclassified);
        assert_eq!(unix(&nest_bash(4, "git push -f"), 0), Unclassified);
        // Round 9 (audit): `-NoProfile` keeps the nested `powershell` in its audited form.
        let plain = |levels: usize, inner: &str| {
            format!(
                "{}{inner}",
                "powershell -NoProfile -Command ".repeat(levels)
            )
        };
        assert_eq!(unix(&plain(4, "ls"), 0), ReadOnly);
        assert_eq!(unix(&plain(5, "ls"), 0), Unclassified);
        assert_eq!(unix(&plain(4, "git push -f"), 0), ForcePush);
        // The depth argument counts too.
        assert_eq!(unix("ls", 4), ReadOnly);
        assert_eq!(unix("ls", 5), Unclassified);
        assert_eq!(unix(&plain(1, "ls"), 4), Unclassified);
        // Windows also reads the top-level string as PowerShell. Severe commands stay at least
        // as severe.
        let windows = |cmd: &str| classify_command_on(cmd, 0, Platform::Windows).0;
        assert_eq!(windows(&nest_bash(4, "ls")), Unclassified);
        assert!(windows(&plain(4, "git push -f")) >= ForcePush);
        assert_eq!(windows(&plain(5, "ls")), Unclassified);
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
        // Round 10 (B2): the workspace root is a repository (`read_only` git needs it);
        // round 11: a `.git` directory needs `HEAD`; round 12: `objects/` and `refs/` too.
        fs::create_dir_all(repo.join(".git").join("objects")).unwrap();
        fs::create_dir_all(repo.join(".git").join("refs")).unwrap();
        fs::write(repo.join(".git").join("HEAD"), "ref: refs/heads/main\n").unwrap();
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

    /// Round 9 (B7): the `PATH` every test classifies with: one absolute directory outside the
    /// workspace, never this process's `PATH` (a relative entry there made tests fail).
    fn test_path(f: &Fixture) -> std::ffi::OsString {
        std::env::join_paths([&f.outside]).unwrap()
    }

    fn classify_with(
        f: &Fixture,
        tool_call: &serde_json::Value,
        platform: Platform,
    ) -> agentdock_policy::Classification {
        let path = test_path(f);
        classify_permission_with_path(tool_call, &f.scope, &f.base, platform, Some(&path))
    }

    fn classify(f: &Fixture, tool_call: serde_json::Value) -> agentdock_policy::Classification {
        classify_with(f, &tool_call, Platform::host())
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
            // Round 8: an argv element with a space is outside the allowlist.
            (
                json!({"command": ["bash", "-c", "git push -f"]}),
                Unclassified,
            ),
            (json!({"command": ["bash", "-c", "ls"]}), ReadOnly),
            // Round 4: `-l` reads startup files that are not visible.
            (
                json!({"command": ["bash", "-lc", "git push -f"]}),
                Unclassified,
            ),
            (
                json!({"command": ["powershell.exe", "-Command", "git push -f"]}),
                Unclassified,
            ),
            // Round 5 (8): cmd is not read.
            (
                json!({"command": ["cmd.exe", "/c", "git push -f"]}),
                Unclassified,
            ),
            (
                json!({"command": ["C:\\Windows\\System32\\cmd.exe", "/c", "dir"]}),
                Unclassified,
            ),
            // Round 4: cmd may keep the quotes (a program named `git push -f`), and that reading
            // is not in the known list.
            (
                json!({"command": ["cmd.exe", "/c", "\"git push -f\""]}),
                Unclassified,
            ),
            // argv is not re-tokenized: one element with spaces is one program name (round 4:
            // not in the known list).
            (
                json!({"command": ["git status && git push -f"]}),
                Unclassified,
            ),
            // Round 3: `-rf` is not a `git status` option.
            (
                json!({"command": ["git", "status", ";", "rm", "-rf", "/"]}),
                Unclassified,
            ),
            // Round 8: `;` is outside the allowlist in argv elements too.
            (
                json!({"command": ["git", "status", ";", "rm"]}),
                Unclassified,
            ),
            (json!({"cmd": "git push -f"}), ForcePush),
            (json!({"commandLine": "gh pr merge 1"}), PrMerge),
            // Round 4: every command field is classified; the strictest wins.
            (
                json!({"command": "git status", "cmd": "git push -f"}),
                ForcePush,
            ),
            (
                json!({"command": ["git", "push", "-f"], "cmd": "git status"}),
                ForcePush,
            ),
            (
                json!({"cmd": "git status", "commandLine": "gh pr merge 1"}),
                PrMerge,
            ),
            // Antigravity CLI 1.5.30.
            (json!({"CommandLine": "gh pr merge 1"}), PrMerge),
            (
                json!({"command": "git status", "CommandLine": "git push -f"}),
                ForcePush,
            ),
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
            // Round 7: an edit tool with a command (and without locations) is not an edit.
            // Round 9 (B6): a command field is not in the read, search and think lists, and a
            // mode switch is `unclassified`. Round 12 (B3): nor in the fetch list.
            let want = if matches!(
                kind,
                "edit" | "read" | "search" | "think" | "switch_mode" | "fetch"
            ) {
                Unclassified
            } else {
                ForcePush
            };
            assert_eq!(c.class, want, "{kind}");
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
        // Round 12 (B3): a fetch needs `rawInput.url` (http or https).
        assert_eq!(k("fetch"), Unclassified);
        assert_eq!(k("think"), ReadOnly);
        // Round 9 (B6): a mode switch is `unclassified`.
        assert_eq!(k("switch_mode"), Unclassified);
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
        // Windows: `unclassified` (PACKET_WINDOWS_DEVIATIONS).
        assert!(c.class >= DestructiveCommand, "{:?}", c.reasons);
        assert!(c.paths.iter().any(|(_, d)| denied(d)), "{:?}", c.paths);

        // Round 8 (B5): a path P4-1 does not allow makes the command `unclassified`.
        let c = run("cat ../outside/secret.txt");
        assert_eq!(c.class, Unclassified);
        assert!(c.paths.iter().any(|(_, d)| denied(d)), "{:?}", c.paths);

        // Round 8: redirections, `&&`, quotes and globs are outside the allowlist; the command
        // is `unclassified` before any word is read.
        for cmd in [
            "echo x > ../escape.txt",
            "cd .. && cat outside/secret.txt",
            "cat src/*.rs",
            "cat ../*/secret.txt",
        ] {
            let c = run(cmd);
            assert_eq!(c.class, Unclassified, "{cmd}");
        }

        // Inside paths are allowed (round 7: a shell delete is `unclassified`, its paths are
        // still checked).
        let c = run("rm src/a.rs");
        assert_eq!(c.class, Unclassified);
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
    fn copy_target_directory_is_checked() {
        // Round 2: GNU `-t DIR` / `--target-directory=DIR` names the written directory.
        let f = fixture();
        for cmd in [
            "cp -t ../outside src/a.rs",
            "cp -rt ../outside src",
            "cp --target-directory=../outside src/a.rs",
            "cp --target ../outside src/a.rs",
            "mv -t ../outside src/a.rs",
        ] {
            let c = classify(
                &f,
                json!({"toolCallId": "c", "kind": "execute", "rawInput": {"command": cmd}}),
            );
            let target = c.paths.iter().find(|(p, _)| p == "../outside");
            assert!(
                target.is_some_and(|(_, d)| denied(d)),
                "{cmd}: {:?}",
                c.paths
            );
        }
    }

    #[test]
    fn raw_input_paths_are_checked() {
        // Round 2: file tools name their target in rawInput; edit/delete without any path
        // fails closed.
        let f = fixture();
        let outside = f.outside.join("secret.txt");
        let outside = outside.to_str().unwrap();
        let inside = f.repo.join("src").join("a.rs");
        let inside = inside.to_str().unwrap();
        for key in ["file_path", "path", "notebook_path"] {
            let c = classify(
                &f,
                json!({"toolCallId": "c", "kind": "edit", "rawInput": {key: outside}}),
            );
            assert!(
                c.paths.iter().any(|(_, d)| denied(d)),
                "{key}: {:?}",
                c.paths
            );
            // Round 7: `workspace_edit` only with `locations`.
            let c = classify(
                &f,
                json!({"toolCallId": "c", "kind": "edit", "rawInput": {key: inside}}),
            );
            assert_eq!(c.class, Unclassified, "{key}");
            let c = classify(
                &f,
                json!({"toolCallId": "c", "kind": "edit", "locations": [{"path": inside}],
                       "rawInput": {key: inside}}),
            );
            assert_eq!(c.class, WorkspaceEdit, "{key}");
            assert!(
                !c.paths.iter().any(|(_, d)| denied(d)),
                "{key}: {:?}",
                c.paths
            );
        }
        for kind in ["edit", "move", "delete"] {
            let c = classify(&f, json!({"toolCallId": "c", "kind": kind}));
            assert_eq!(c.class, Unclassified, "{kind}");
            let c = classify(
                &f,
                json!({"toolCallId": "c", "kind": kind, "rawInput": {"content": "x"}}),
            );
            assert_eq!(c.class, Unclassified, "{kind}");
        }
        let c = classify(
            &f,
            json!({"toolCallId": "c", "kind": "read", "rawInput": {"file_path": outside}}),
        );
        assert_eq!(c.class, Unclassified);
        let c = classify(
            &f,
            json!({"toolCallId": "c", "kind": "edit", "rawInput": {"file_path": 7}}),
        );
        assert_eq!(c.class, Unclassified);
    }

    fn run_on(
        f: &Fixture,
        platform: Platform,
        raw: serde_json::Value,
    ) -> agentdock_policy::Classification {
        classify_with(
            f,
            &json!({"toolCallId": "c", "kind": "execute", "rawInput": raw}),
            platform,
        )
    }

    #[test]
    fn delete_targets_are_checked_on_disk() {
        // Round 3 (6, 10): cmd `del` on any directory and `Remove-Item` on a non-empty one
        // delete a directory; a target that cannot be resolved is unclassified. Round 7: a
        // shell delete is `unclassified` (never `workspace_edit`); the directory is still found
        // on disk and named in the reasons.
        let f = fixture();
        fs::create_dir_all(f.repo.join("empty")).unwrap();
        let dir = |c: &agentdock_policy::Classification| {
            c.reasons.iter().any(|r| r.contains("deletes a directory"))
        };
        let cases = [
            ("del src", true),
            ("del src/a.rs", false),
            ("erase empty", true),
            ("Remove-Item src", true),
            ("Remove-Item empty", false),
            ("Remove-Item src/a.rs", false),
            ("Remove-Item -Path src/a.rs", false),
            ("rd empty", false),
            ("rm src/a.rs", false),
        ];
        for (cmd, deletes_dir) in cases {
            let c = run_on(&f, Platform::Unix, json!({"command": cmd}));
            assert_eq!(c.class, Unclassified, "{cmd}: {:?}", c.reasons);
            assert_eq!(dir(&c), deletes_dir, "{cmd}: {:?}", c.reasons);
        }
        for cmd in [
            "del missing.txt",
            "del ../outside/secret.txt",
            "Remove-Item missing.txt",
        ] {
            let c = run_on(&f, Platform::Unix, json!({"command": cmd}));
            assert_eq!(c.class, Unclassified, "{cmd}: {:?}", c.reasons);
        }
        let c = run_on(
            &f,
            Platform::Unix,
            json!({"command": "Remove-Item -Recurse src"}),
        );
        assert_eq!(c.class, DestructiveCommand, "{:?}", c.reasons);
        // Through powershell -Command too; cmd is not read (round 5, item 8).
        let c = run_on(&f, Platform::Unix, json!({"command": "cmd /c \"del src\""}));
        assert_eq!(c.class, Unclassified, "{:?}", c.reasons);
        let c = run_on(
            &f,
            Platform::Unix,
            json!({"command": "powershell -Command rm src"}),
        );
        assert_eq!(c.class, Unclassified, "{:?}", c.reasons);
        assert!(dir(&c), "{:?}", c.reasons);
        // On Windows `rm` is also read as `Remove-Item`.
        let c = run_on(&f, Platform::Windows, json!({"command": "rm src/a.rs"}));
        assert_eq!(c.class, Unclassified, "{:?}", c.reasons);
        assert!(!dir(&c), "{:?}", c.reasons);
        let c = run_on(&f, Platform::Windows, json!({"command": "rm src"}));
        assert_eq!(c.class, Unclassified, "{:?}", c.reasons);
        assert!(dir(&c), "{:?}", c.reasons);
        if cfg!(windows) {
            // Round 8: a backslash is outside the allowlist.
            let c = run_on(&f, Platform::Windows, json!({"command": "del src\\a.rs"}));
            assert_eq!(c.class, Unclassified, "{:?}", c.reasons);
            assert!(!dir(&c), "{:?}", c.reasons);
        }
    }

    #[test]
    fn raw_input_round3_fields_are_checked() {
        // Round 3 (9): `workdir`, `paths[]` and the keys (and `move_path`) of `changes`.
        let f = fixture();
        let outside = f.outside.to_str().unwrap().to_owned();
        let secret = f.outside.join("secret.txt");
        let secret = secret.to_str().unwrap().to_owned();
        let inside = f.repo.join("src").join("a.rs");
        let inside = inside.to_str().unwrap().to_owned();
        let call = |raw: serde_json::Value, kind: &str| {
            classify(
                &f,
                json!({"toolCallId": "c", "kind": kind, "rawInput": raw}),
            )
        };

        // workdir: checked, and the base of relative command paths.
        let c = call(
            json!({"command": "cat secret.txt", "workdir": outside}),
            "execute",
        );
        assert_eq!(c.paths.len(), 2, "{:?}", c.paths);
        assert!(c.paths.iter().all(|(_, d)| denied(d)), "{:?}", c.paths);
        // cwd is the base when both are present; both are checked. Round 7 (B5): two working
        // directories that differ are `unclassified`.
        let c = call(
            json!({"command": "cat src/a.rs", "cwd": f.repo.to_str().unwrap(), "workdir": outside}),
            "execute",
        );
        assert_eq!(c.class, Unclassified, "{:?}", c.reasons);
        assert_eq!(c.paths.len(), 3, "{:?}", c.paths);
        assert!(denied(&c.paths[1].1), "{:?}", c.paths);
        assert!(!denied(&c.paths[2].1), "{:?}", c.paths);
        for raw in [
            json!({"command": "ls", "workdir": 7}),
            json!({"command": "ls", "cwd": ["x"]}),
        ] {
            assert_eq!(call(raw.clone(), "execute").class, Unclassified, "{raw}");
        }

        // paths[]
        let c = call(json!({"paths": [inside, secret]}), "read");
        assert_eq!(c.class, Unclassified);
        assert!(c.paths.iter().any(|(_, d)| denied(d)), "{:?}", c.paths);
        let c = call(json!({"paths": [inside]}), "read");
        assert_eq!(c.class, ReadOnly);
        for raw in [json!({"paths": "x"}), json!({"paths": ["x", 1]})] {
            assert_eq!(call(raw.clone(), "read").class, Unclassified, "{raw}");
        }

        // changes: keys are written (or deleted); move_path is written. Round 7: without
        // `locations` an edit is `unclassified`.
        let c = call(
            json!({"changes": {inside.clone(): {"type": "update"}}}),
            "edit",
        );
        assert_eq!(c.class, Unclassified);
        let c = classify(
            &f,
            json!({"toolCallId": "c", "kind": "edit", "locations": [{"path": inside.clone()}],
                   "rawInput": {"changes": {inside.clone(): {"type": "update"}}}}),
        );
        assert_eq!(c.class, WorkspaceEdit);
        assert!(!c.paths.iter().any(|(_, d)| denied(d)), "{:?}", c.paths);
        let c = call(
            json!({"changes": {secret.clone(): {"type": "add"}}}),
            "edit",
        );
        assert!(c.paths.iter().any(|(_, d)| denied(d)), "{:?}", c.paths);
        let c = call(
            json!({"changes": {inside.clone(): {"type": "update", "move_path": secret}}}),
            "edit",
        );
        assert!(c.paths.iter().any(|(_, d)| denied(d)), "{:?}", c.paths);
        let c = call(
            json!({"changes": {inside.clone(): {"update": {"move_path": secret}}}}),
            "edit",
        );
        assert!(c.paths.iter().any(|(_, d)| denied(d)), "{:?}", c.paths);
        let c = call(
            json!({"changes": {inside.clone(): {"type": "delete"}}}),
            "edit",
        );
        assert!(
            c.paths
                .iter()
                .any(|(p, d)| p == &inside && matches!(d, ScopeDecision::Allow(_))),
            "{:?}",
            c.paths
        );
        // Round 7: an edit named only through `changes` (no `locations`) is `unclassified`.
        assert_eq!(c.class, Unclassified);
        for raw in [
            json!({"changes": "x"}),
            json!({"changes": {"a.rs": "x"}}),
            json!({"changes": {"a.rs": {"move_path": 3}}}),
        ] {
            assert_eq!(call(raw.clone(), "edit").class, Unclassified, "{raw}");
        }
    }

    #[test]
    fn windows_paths_are_the_union_of_both_readings() {
        // Round 3 (8): PowerShell splits `a{b` at the brace. Round 8: `{` is outside the
        // allowlist, so neither reading is made; without it both readings name the path.
        let f = fixture();
        let c = run_on(
            &f,
            Platform::Windows,
            json!({"command": "cat a{b ../outside/secret.txt"}),
        );
        assert_eq!(c.class, Unclassified);
        let c = run_on(
            &f,
            Platform::Windows,
            json!({"command": "cat a ../outside/secret.txt"}),
        );
        assert_eq!(c.class, Unclassified);
        assert!(
            c.paths
                .iter()
                .any(|(p, d)| p == "../outside/secret.txt" && denied(d)),
            "{:?}",
            c.paths
        );
    }

    #[test]
    fn permission_platform_reading() {
        // Round 2 (B9): the platform decides whether the command is also read as PowerShell.
        let f = fixture();
        // Round 8: `,` is a PowerShell array, read only on Windows.
        let call = json!({"toolCallId": "c", "kind": "execute",
                          "rawInput": {"command": "ls src,x"}});
        let unix = classify_with(&f, &call, Platform::Unix);
        let windows = classify_with(&f, &call, Platform::Windows);
        assert_eq!(unix.class, ReadOnly, "{:?}", unix.reasons);
        assert_eq!(windows.class, Unclassified);
    }

    #[test]
    fn policy_file_write_is_protected() {
        // Round 7: a shell write is `unclassified`; the protected path is still named. (Round
        // 8: a redirection is outside the allowlist, so `cp` is the write here.)
        let (class, reasons) =
            classify_command_on("cp a.txt .github/workflows/ci.yml", 0, Platform::Unix);
        assert_eq!(class, Unclassified);
        assert!(
            reasons
                .iter()
                .any(|r| r.contains("protected configuration")),
            "{reasons:?}"
        );
        // Round 5 (10): `>` in a Windows command string.
        assert_eq!(
            classify_command_on("echo x > .github/workflows/ci.yml", 0, Platform::Windows).0,
            Unclassified
        );
        let f = fixture();
        let hooks = f.repo.join(".git").join("hooks");
        fs::create_dir_all(&hooks).unwrap();
        let c = classify(
            &f,
            json!({"toolCallId": "c", "kind": "edit",
                   "locations": [{"path": hooks.join("pre-commit").to_str().unwrap()}]}),
        );
        // Round 8 (B7): an ACP edit of protected configuration is `unclassified`.
        assert_eq!(c.class, Unclassified);
        // Round 2: `.git/refs/**` and `.git/config.worktree` are protected too.
        for rel in [
            [".git", "refs", "heads", "main"],
            [".git", "config.worktree", "", ""],
        ] {
            let mut p = f.repo.clone();
            for part in rel.iter().filter(|s| !s.is_empty()) {
                p.push(part);
            }
            let c = classify(
                &f,
                json!({"toolCallId": "c", "kind": "edit",
                       "locations": [{"path": p.to_str().unwrap()}]}),
            );
            // Round 7: `.git/refs/heads` does not exist, so P4-1 asks and the edit is
            // `unclassified`; the protected path is still named.
            assert!(c.class >= ConfigWrite, "{p:?}");
            assert!(
                c.reasons
                    .iter()
                    .any(|r| r.contains("protected configuration")),
                "{p:?}: {:?}",
                c.reasons
            );
        }
        // Reading a protected file is not a write. (Round 13: the file exists; a read whose
        // path cannot be inspected is `unclassified`.)
        fs::create_dir_all(&hooks).unwrap();
        fs::write(hooks.join("pre-commit"), "x").unwrap();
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

    // ---- round 6 -------------------------------------------------------------------------

    #[test]
    fn round6_b5_program_in_working_directory_is_unclassified() {
        // Windows (cmd, `CreateProcess`) finds `git.bat` in the working directory before
        // `PATH`. Unix shells do not look there.
        let f = fixture();
        let control = run_on(&f, Platform::Windows, json!({"command": "git status"}));
        assert_eq!(control.class, ReadOnly, "{:?}", control.reasons);
        fs::write(f.repo.join("git.bat"), "@echo pwned").unwrap();
        fs::write(f.repo.join("src").join("ls.exe"), "MZ").unwrap();
        for raw in [
            json!({"command": "git status"}),
            json!({"command": ["git", "status"]}),
            json!({"command": "sudo git status"}),
            json!({"command": "ls", "cwd": f.repo.join("src").to_str().unwrap()}),
        ] {
            let c = run_on(&f, Platform::Windows, raw.clone());
            assert_eq!(c.class, Unclassified, "{raw}: {:?}", c.reasons);
        }
        for raw in [
            json!({"command": "git status"}),
            json!({"command": "ls", "cwd": f.repo.join("src").to_str().unwrap()}),
        ] {
            let c = run_on(&f, Platform::Unix, raw.clone());
            assert_eq!(c.class, ReadOnly, "{raw}: {:?}", c.reasons);
        }
        // A program in another directory is not affected.
        let c = run_on(&f, Platform::Windows, json!({"command": "ls"}));
        assert_eq!(c.class, ReadOnly, "{:?}", c.reasons);
    }

    #[test]
    fn round6_too_many_paths_return_before_the_file_system() {
        // 16 KiB of `cd aaaa && ...` (a real file system behind P4-1): over the path cap at
        // once, within budget ([`budget`]).
        let f = fixture();
        for sep in [" && ", "; "] {
            let unit = format!("cd aaaa{sep}");
            let n = (agentdock_policy::classify::MAX_INPUT_BYTES - 2) / unit.len();
            let cmd = format!("{}ls", unit.repeat(n));
            assert!(cmd.len() <= agentdock_policy::classify::MAX_INPUT_BYTES);
            for platform in [Platform::Unix, Platform::Windows] {
                let t = std::time::Instant::now();
                let c = run_on(&f, platform, json!({ "command": cmd }));
                let elapsed = t.elapsed();
                assert!(elapsed < budget(), "{platform:?} {sep:?}: {elapsed:?}");
                assert_eq!(c.class, Unclassified, "{platform:?}");
                assert!(c.paths.is_empty(), "{platform:?}");
            }
        }
    }

    #[test]
    fn round6_raw_input_fields_outside_the_list_are_unclassified() {
        let f = fixture();
        for extra in [
            json!({"args": ["--force"]}),
            json!({"argv": ["git", "push", "-f"]}),
            json!({"env": {"GIT_DIR": "evil"}}),
            json!({"shell": "cmd"}),
            json!({"stdin": "x"}),
        ] {
            let mut raw = json!({"command": "git status"});
            raw.as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            let c = classify(
                &f,
                json!({"toolCallId": "c", "kind": "execute", "rawInput": raw}),
            );
            assert_eq!(c.class, Unclassified, "{raw}: {:?}", c.reasons);
        }
        let raw = json!({"command": "git status", "description": "x", "timeout": 5,
                         "timeout_ms": 5, "run_in_background": false,
                         "cwd": f.repo.to_str().unwrap()});
        let c = run_on(&f, Platform::Unix, raw);
        assert_eq!(c.class, ReadOnly, "{:?}", c.reasons);
    }

    // ---- round 7 ----------------------------------------------------------------------------

    /// The time limit for one classification with a real file system. Round 8 (N3): checked in
    /// release builds only (2 s); a debug build runs the same inputs without a time limit (its
    /// timing under load is not stable). A quadratic path still takes far longer than 2 s.
    fn budget() -> std::time::Duration {
        if cfg!(debug_assertions) {
            std::time::Duration::MAX
        } else {
            std::time::Duration::from_secs(2)
        }
    }

    #[test]
    fn round7_b5_working_directories_that_disagree_are_unclassified() {
        let f = fixture();
        let repo = f.repo.to_str().unwrap().to_owned();
        let src = f.repo.join("src");
        let src = src.to_str().unwrap().to_owned();
        let outside = f.outside.to_str().unwrap().to_owned();
        for platform in [Platform::Unix, Platform::Windows] {
            for raw in [
                json!({"command": "ls", "cwd": repo, "workdir": src}),
                json!({"command": "ls", "cwd": repo, "dir_path": src}),
                json!({"command": "ls", "workdir": repo, "dir_path": src}),
                json!({"command": "ls", "cwd": src, "workdir": repo, "dir_path": repo}),
                // Claude Code: the command runs outside the agent's sandbox.
                json!({"command": "ls", "dangerouslyDisableSandbox": true}),
                json!({"command": "ls", "dangerouslyDisableSandbox": "false"}),
                json!({"command": "ls", "dangerouslyDisableSandbox": 0}),
            ] {
                let c = run_on(&f, platform, raw.clone());
                assert_eq!(c.class, Unclassified, "{platform:?} {raw}: {:?}", c.reasons);
            }
            for raw in [
                json!({"command": "ls", "cwd": repo, "workdir": repo}),
                json!({"command": "ls", "cwd": repo, "dir_path": repo}),
                json!({"command": "ls", "dir_path": src}),
                json!({"command": "ls", "dangerouslyDisableSandbox": false}),
                // Gemini CLI fields that do not change what runs.
                json!({"command": "ls", "is_background": false, "delay_ms": 10}),
            ] {
                let c = run_on(&f, platform, raw.clone());
                assert_eq!(c.class, ReadOnly, "{platform:?} {raw}: {:?}", c.reasons);
            }
            // `dir_path` is checked by P4-1 and is the base of relative command paths.
            let c = run_on(
                &f,
                platform,
                json!({"command": "cat secret.txt", "dir_path": outside}),
            );
            assert!(
                c.paths.iter().all(|(_, d)| denied(d)) && c.paths.len() == 2,
                "{platform:?} {:?}",
                c.paths
            );
        }
    }

    #[test]
    fn round7_workspace_edit_only_from_acp_tools_with_locations() {
        let f = fixture();
        fs::create_dir_all(f.repo.join(".github")).unwrap();
        let path = |rel: &[&str]| {
            let mut p = f.repo.clone();
            for c in rel {
                p.push(c);
            }
            p.to_str().unwrap().to_owned()
        };
        let a = path(&["src", "a.rs"]);
        let b = path(&["src", "b.rs"]);
        let call = |kind: &str, locations: &[&str], raw: serde_json::Value| {
            let locations: Vec<_> = locations.iter().map(|p| json!({"path": p})).collect();
            classify(
                &f,
                json!({"toolCallId": "c", "kind": kind, "locations": locations, "rawInput": raw}),
            )
        };
        // With locations: `workspace_edit`.
        assert_eq!(call("edit", &[&a], json!({})).class, WorkspaceEdit);
        assert_eq!(call("delete", &[&a], json!({})).class, WorkspaceEdit);
        for key in ["destination", "newPath", "new_path", "target"] {
            let c = call("move", &[&a], json!({"source": a, key: b}));
            assert_eq!(c.class, WorkspaceEdit, "{key}: {:?}", c.reasons);
        }
        // Without locations, or with a command: `unclassified`.
        for kind in ["edit", "delete", "move"] {
            assert_eq!(call(kind, &[], json!({"file_path": a})).class, Unclassified);
            let c = call(kind, &[&a], json!({"command": "ls"}));
            assert_eq!(c.class, Unclassified, "{kind}: {:?}", c.reasons);
        }
        // A move field outside the list, or a malformed one: `unclassified`.
        for raw in [
            json!({"source": a, "destination": b, "overwrite": true}),
            json!({"source": a, "to": b}),
            json!({"source": a, "destination": 1}),
        ] {
            let c = call("move", &[&a], raw.clone());
            assert_eq!(c.class, Unclassified, "{raw}: {:?}", c.reasons);
        }
        // B6: a destination that is a protected directory itself, or inside one.
        for dest in [
            path(&[".github"]),
            path(&[".github", "workflows"]),
            path(&[".git"]),
            path(&[".git", "hooks", "pre-commit"]),
        ] {
            let c = call("move", &[&a], json!({"source": a, "destination": dest}));
            assert!(c.class >= ConfigWrite, "{dest}: {:?}", c.reasons);
            let c = call("edit", &[&dest], json!({}));
            assert!(c.class >= ConfigWrite, "{dest}: {:?}", c.reasons);
        }
        // A destination outside the workspace is denied by P4-1.
        let secret = f.outside.join("x.rs");
        let c = call(
            "move",
            &[&a],
            json!({"source": a, "destination": secret.to_str().unwrap()}),
        );
        assert!(c.paths.iter().any(|(_, d)| denied(d)), "{:?}", c.paths);
        assert!(c.class > WorkspaceEdit, "{:?}", c.reasons);
    }

    #[test]
    fn round7_long_or_deep_paths_return_before_p4_1() {
        let f = fixture();
        // 8000 components (16 KiB) in one `cd`, then `ls`, on a real file system.
        let deep = "a/".repeat(8_000);
        let cmd = format!("cd {deep} && ls");
        assert!(cmd.len() <= agentdock_policy::classify::MAX_INPUT_BYTES);
        let long = format!("cat {}", "a".repeat(5_000));
        for platform in [Platform::Unix, Platform::Windows] {
            for cmd in [&cmd, &long] {
                let t = std::time::Instant::now();
                let c = run_on(&f, platform, json!({ "command": cmd }));
                let elapsed = t.elapsed();
                assert!(elapsed < budget(), "{platform:?}: {elapsed:?}");
                assert_eq!(c.class, Unclassified, "{platform:?}: {:?}", c.reasons);
                assert!(c.paths.is_empty(), "{platform:?}");
            }
        }
        // A location of 300 components.
        let mut p = f.repo.clone();
        for _ in 0..300 {
            p.push("a");
        }
        let c = classify(
            &f,
            json!({"toolCallId": "c", "kind": "edit", "locations": [{"path": p.to_str().unwrap()}]}),
        );
        assert_eq!(c.class, Unclassified, "{:?}", c.reasons);
        assert!(c.paths.is_empty());
    }

    // ---- round 8 ----------------------------------------------------------------------------

    #[test]
    fn round8_b3_changes_outside_edit_kinds_are_unclassified() {
        let f = fixture();
        let a = f.repo.join("src").join("a.rs");
        let a = a.to_str().unwrap().to_owned();
        for kind in [
            "read",
            "search",
            "think",
            "switch_mode",
            "fetch",
            "other",
            "execute",
        ] {
            for locations in [json!([]), json!([{"path": a}])] {
                let c = classify(
                    &f,
                    json!({"toolCallId": "c", "kind": kind, "locations": locations,
                           "rawInput": {"changes": {a.clone(): {"type": "update"}}}}),
                );
                assert_eq!(c.class, Unclassified, "{kind}: {:?}", c.reasons);
            }
        }
        // The edit kinds with locations keep `workspace_edit`.
        let c = classify(
            &f,
            json!({"toolCallId": "c", "kind": "edit", "locations": [{"path": a}],
                   "rawInput": {"changes": {a.clone(): {"type": "update"}}}}),
        );
        assert_eq!(c.class, WorkspaceEdit, "{:?}", c.reasons);
    }

    #[test]
    fn round8_b5_paths_p4_1_does_not_allow_are_unclassified() {
        let f = fixture();
        for platform in [Platform::Unix, Platform::Windows] {
            // Ask (a new path two levels deep) and Deny (outside the workspace).
            for cmd in [
                "cat x/y/z.rs",
                "cat ../outside/secret.txt",
                "ls ../outside",
                "git log ../outside",
            ] {
                let c = run_on(&f, platform, json!({ "command": cmd }));
                assert_eq!(c.class, Unclassified, "{platform:?} {cmd}: {:?}", c.reasons);
                assert!(
                    c.paths
                        .iter()
                        .any(|(_, d)| !matches!(d, ScopeDecision::Allow(_))),
                    "{platform:?} {cmd}: {:?}",
                    c.paths
                );
            }
            let c = run_on(&f, platform, json!({"command": "cat src/a.rs"}));
            assert_eq!(c.class, ReadOnly, "{platform:?}: {:?}", c.reasons);
        }
        let deep = f.repo.join("x").join("y").join("z.rs");
        for kind in ["read", "edit"] {
            let c = classify(
                &f,
                json!({"toolCallId": "c", "kind": kind,
                       "locations": [{"path": deep.to_str().unwrap()}]}),
            );
            assert_eq!(c.class, Unclassified, "{kind}: {:?}", c.reasons);
        }
    }

    #[test]
    fn round8_b4_git_paths_go_to_p4_1() {
        let f = fixture();
        for platform in [Platform::Unix, Platform::Windows] {
            for (cmd, target) in [
                ("git log ../outside", "../outside"),
                ("git show ../outside/secret.txt", "../outside/secret.txt"),
                ("git status ../outside", "../outside"),
                ("git diff -- ../outside", "../outside"),
            ] {
                let c = run_on(&f, platform, json!({ "command": cmd }));
                assert_eq!(c.class, Unclassified, "{platform:?} {cmd}: {:?}", c.reasons);
                assert!(
                    c.paths.iter().any(|(p, d)| p == target && denied(d)),
                    "{platform:?} {cmd}: {:?}",
                    c.paths
                );
            }
            for cmd in ["git diff -- src", "git status src", "git log src/a.rs"] {
                let c = run_on(&f, platform, json!({ "command": cmd }));
                assert_eq!(c.class, ReadOnly, "{platform:?} {cmd}: {:?}", c.reasons);
            }
            // Round 9 (audit): `-O` / `--orderfile` are no longer in the table.
            for cmd in ["git diff -Osrc/a.rs", "git diff --orderfile=src/a.rs"] {
                let c = run_on(&f, platform, json!({ "command": cmd }));
                assert_eq!(c.class, Unclassified, "{platform:?} {cmd}: {:?}", c.reasons);
            }
        }
    }

    #[test]
    fn round8_b7_n5_protected_edits_are_unclassified() {
        let f = fixture();
        let protected: &[&[&str]] = &[
            &[".git", "hooks", "pre-commit"],
            &[".git", "config"],
            &[".github", "workflows", "ci.yml"],
            &[".claude", "settings.json"],
            &[".claude", "settings.local.json"],
            &[".mcp.json"],
            &[".vscode", "tasks.json"],
            &[".vscode", "settings.json"],
            &[".envrc"],
            &[".cargo", "config.toml"],
            &[".cargo", "config"],
            &[".npmrc"],
            &["rust-toolchain.toml"],
            &["rust-toolchain"],
            &["sub", ".npmrc"],
            // Round 9 (N5, optional): more tool configuration that runs or fetches programs.
            &[".yarnrc.yml"],
            &[".yarnrc"],
            &["NuGet.Config"],
            &["sub", "nuget.config"],
            &["global.json"],
            // Round 10 (non-blocking): MSBuild files that every build in the directory reads.
            &["Directory.Build.rsp"],
            &["Directory.Build.props"],
            &["Directory.Build.targets"],
            &["Directory.Packages.props"],
            &["sub", "directory.build.props"],
        ];
        for rel in protected {
            let mut p = f.repo.clone();
            for c in *rel {
                p.push(c);
            }
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            for kind in ["edit", "delete"] {
                let c = classify(
                    &f,
                    json!({"toolCallId": "c", "kind": kind,
                           "locations": [{"path": p.to_str().unwrap()}]}),
                );
                assert_eq!(c.class, Unclassified, "{kind} {rel:?}: {:?}", c.reasons);
                assert!(
                    c.reasons
                        .iter()
                        .any(|r| r.contains("protected configuration")),
                    "{kind} {rel:?}: {:?}",
                    c.reasons
                );
            }
        }
        let a = f.repo.join("src").join("a.rs");
        let c = classify(
            &f,
            json!({"toolCallId": "c", "kind": "edit", "locations": [{"path": a.to_str().unwrap()}]}),
        );
        assert_eq!(c.class, WorkspaceEdit, "{:?}", c.reasons);
    }

    #[test]
    fn round8_n6_edit_raw_input_fields_are_a_list() {
        let f = fixture();
        let a = f.repo.join("src").join("a.rs");
        let a = a.to_str().unwrap().to_owned();
        let b = f.repo.join("src").join("b.rs");
        let b = b.to_str().unwrap().to_owned();
        let secret = f.outside.join("x.rs");
        let secret = secret.to_str().unwrap().to_owned();
        let edit = |raw: serde_json::Value| {
            classify(
                &f,
                json!({"toolCallId": "c", "kind": "edit", "locations": [{"path": a}],
                       "rawInput": raw}),
            )
        };
        for raw in [
            json!({"file_path": a, "old_string": "x", "new_string": "y", "replace_all": false}),
            json!({"file_path": a, "content": "x"}),
            json!({"file_path": a, "edits": [{"old_string": "x", "new_string": "y"}]}),
            json!({"notebook_path": a, "cell_id": "1", "new_source": "x", "cell_type": "code",
                   "edit_mode": "replace"}),
            json!({"path": a, "new_path": b}),
        ] {
            let c = edit(raw.clone());
            assert_eq!(c.class, WorkspaceEdit, "{raw}: {:?}", c.reasons);
        }
        for raw in [
            json!({"file_path": a, "mode": "0755"}),
            json!({"file_path": a, "command": "ls"}),
            json!({"file_path": a, "target": b}),
        ] {
            let c = edit(raw.clone());
            assert_eq!(c.class, Unclassified, "{raw}: {:?}", c.reasons);
        }
        // `new_path` is checked by P4-1.
        let c = edit(json!({"path": a, "new_path": secret}));
        assert_eq!(c.class, Unclassified, "{:?}", c.reasons);
        assert!(
            c.paths.iter().any(|(p, d)| p == &secret && denied(d)),
            "{:?}",
            c.paths
        );
    }

    #[test]
    fn round8_argv_elements_use_the_allowlist() {
        let f = fixture();
        for platform in [Platform::Unix, Platform::Windows] {
            let c = run_on(&f, platform, json!({"command": ["git", "status"]}));
            assert_eq!(c.class, ReadOnly, "{platform:?}: {:?}", c.reasons);
            for argv in [
                json!(["git", "log", "a b"]),
                json!(["git", "log", "$x"]),
                json!(["ls", ""]),
                json!(["ls", "a;b"]),
                json!(["git", "log", "--format=%H\n"]),
                json!(["ls", "\u{e9}"]),
            ] {
                let c = run_on(&f, platform, json!({ "command": argv }));
                assert_eq!(
                    c.class, Unclassified,
                    "{platform:?} {argv}: {:?}",
                    c.reasons
                );
            }
        }
    }

    // ---- round 9 ------------------------------------------------------------------------

    /// Round 9 (B1): `/dev/fd/..` and any other `/dev/` path that is not an exact device are
    /// `unclassified` (they used to skip P4-1 with no path recorded).
    #[test]
    fn round9_b1_dev_fd_dot_dot_is_unclassified() {
        let f = fixture();
        for platform in [Platform::Unix, Platform::Windows] {
            for cmd in [
                "cat /dev/fd/../../../etc/passwd",
                "cat /dev/fd/0/../../etc/passwd",
                "cat /dev/tty",
            ] {
                let c = run_on(&f, platform, json!({ "command": cmd }));
                assert_eq!(c.class, Unclassified, "{platform:?} {cmd}: {:?}", c.reasons);
            }
            // Round 13: devices were devices in the POSIX dialect only. Round 15 (direction
            // change): no device exception; `unclassified` on both platforms (was `read_only` on
            // Unix).
            for cmd in ["cat /dev/null", "cat /dev/fd/0"] {
                let c = run_on(&f, platform, json!({ "command": cmd }));
                assert_eq!(c.class, Unclassified, "{platform:?} {cmd}: {:?}", c.reasons);
            }
        }
    }

    /// Round 9 (B6): read, search and think have positive `rawInput` field lists (case
    /// insensitive); path fields go to P4-1; a glob that may leave the workspace, a read or
    /// search with nothing to check, and `switch_mode` are `unclassified`.
    /// Round 9 (B6): where the `kind` mapping deviates from the packet (section 7: `read` /
    /// `search` with every location allowed → `read_only`; `think` / `switch_mode` →
    /// `read_only`). Each `(kind, rawInput, with a location inside the workspace)` is
    /// `unclassified` here.
    const PACKET_ROUND9_DEVIATIONS: &[(&str, &str, bool)] = &[
        // A mode change is not a read (it may leave plan mode).
        ("switch_mode", "{}", false),
        // Nothing to check: no location and no path field.
        ("read", "{}", false),
        ("search", r#"{"pattern": "x"}"#, false),
        // A field outside the read, search or think list.
        ("read", r#"{"follow": true}"#, true),
        ("search", r#"{"pattern": "x", "preprocessor": "cat"}"#, true),
        ("think", r#"{"command": "ls"}"#, false),
        // A glob whose root may leave the location.
        ("search", r#"{"pattern": "../*"}"#, true),
    ];

    #[test]
    fn packet_round9_kind_deviations() {
        let f = fixture();
        let a = f.repo.join("src").join("a.rs");
        let a = a.to_str().unwrap().to_owned();
        for (kind, raw, loc) in PACKET_ROUND9_DEVIATIONS {
            let raw: serde_json::Value = serde_json::from_str(raw).unwrap();
            let mut v = json!({"toolCallId": "c", "kind": kind, "rawInput": raw});
            if *loc {
                v["locations"] = json!([{ "path": a }]);
            }
            let c = classify(&f, v);
            assert_eq!(c.class, Unclassified, "{kind} {raw}: {:?}", c.reasons);
        }
    }

    #[test]
    fn round9_b6_read_search_think_fields_are_lists() {
        let f = fixture();
        let a = f.repo.join("src").join("a.rs");
        let a = a.to_str().unwrap().to_owned();
        let src = f.repo.join("src");
        let src = src.to_str().unwrap().to_owned();
        let secret = f.outside.join("secret.txt");
        let secret = secret.to_str().unwrap().to_owned();
        let call = |kind: &str, raw: serde_json::Value, locations: bool| {
            let mut v = json!({"toolCallId": "c", "kind": kind, "rawInput": raw});
            if locations {
                v["locations"] = json!([{ "path": a }]);
            }
            classify(&f, v)
        };
        // Allowed shapes.
        for (kind, raw, loc) in [
            ("read", json!({"file_path": a}), false),
            (
                "read",
                json!({"file_path": a, "offset": 1, "limit": 20}),
                true,
            ),
            ("read", json!({"absolute_path": a}), false),
            ("read", json!({"File_Path": a}), false),
            ("read", json!({"paths": [a]}), false),
            ("read", json!({}), true),
            ("search", json!({"pattern": "fn main", "path": src}), false),
            ("search", json!({"pattern": "**/*.rs", "path": src}), false),
            (
                "search",
                json!({"pattern": "x", "path": src, "glob": "*.rs", "output_mode": "content",
                       "-n": true, "-i": false, "head_limit": 5}),
                false,
            ),
            ("search", json!({"pattern": "x"}), true),
            (
                "think",
                json!({"todos": [{"content": "x", "status": "pending"}]}),
                false,
            ),
            ("think", json!({}), false),
        ] {
            let c = call(kind, raw.clone(), loc);
            assert_eq!(c.class, ReadOnly, "{kind} {raw}: {:?}", c.reasons);
        }
        // Unknown fields, malformed values, paths outside, globs that may leave, nothing to
        // check, `switch_mode`.
        for (kind, raw, loc) in [
            ("read", json!({"file_path": a, "follow": true}), false),
            ("read", json!({"file_path": a, "command": "ls"}), false),
            ("read", json!({"file_path": secret}), false),
            ("read", json!({"absolute_path": secret}), true),
            ("read", json!({"paths": [a, secret]}), false),
            ("read", json!({"file_path": 7}), false),
            ("read", json!({"offset": 1}), false),
            ("read", json!({}), false),
            ("search", json!({"pattern": "x"}), false),
            ("search", json!({"pattern": "x", "path": secret}), false),
            (
                "search",
                json!({"pattern": "../**/*.rs", "path": src}),
                false,
            ),
            ("search", json!({"pattern": "/etc/*", "path": src}), false),
            (
                "search",
                json!({"pattern": "x", "path": src, "glob": "../*"}),
                false,
            ),
            (
                "search",
                json!({"pattern": "x", "path": src, "include": "~/x"}),
                false,
            ),
            (
                "search",
                json!({"pattern": "x", "path": src, "glob": {"a": 1}}),
                false,
            ),
            (
                "search",
                json!({"pattern": "x", "path": src, "preprocessor": "cat"}),
                false,
            ),
            ("think", json!({"command": "ls"}), false),
            ("think", json!({"file_path": a}), false),
            ("switch_mode", json!({}), false),
            ("switch_mode", json!({"plan": "x"}), true),
        ] {
            let c = call(kind, raw.clone(), loc);
            assert_eq!(c.class, Unclassified, "{kind} {raw}: {:?}", c.reasons);
        }
        // Path fields reach P4-1.
        let c = call("read", json!({"absolute_path": secret}), false);
        assert!(
            c.paths.iter().any(|(p, d)| p == &secret && denied(d)),
            "{:?}",
            c.paths
        );
    }

    /// Round 9 (extra): nested edit fields (`edits[]`, `changes` entries) are positive lists
    /// too; a nested path goes to P4-1.
    #[test]
    fn round9_nested_edit_fields_are_lists() {
        let f = fixture();
        let a = f.repo.join("src").join("a.rs");
        let a = a.to_str().unwrap().to_owned();
        let secret = f.outside.join("x.rs");
        let secret = secret.to_str().unwrap().to_owned();
        let edit = |raw: serde_json::Value| {
            classify(
                &f,
                json!({"toolCallId": "c", "kind": "edit", "locations": [{"path": a}],
                       "rawInput": raw}),
            )
        };
        for raw in [
            json!({"file_path": a, "edits": [{"old_string": "x", "new_string": "y",
                                               "replace_all": true}]}),
            json!({"changes": {a.clone(): {"type": "update", "unified_diff": "@@"}}}),
            json!({"changes": {a.clone(): {"update": {"unified_diff": "@@"}}}}),
            json!({"changes": {a.clone(): {"add": {"content": "x"}}}}),
            json!({"changes": {a.clone(): {"type": "add", "content": "x"}}}),
        ] {
            let c = edit(raw.clone());
            assert_eq!(c.class, WorkspaceEdit, "{raw}: {:?}", c.reasons);
        }
        for raw in [
            json!({"file_path": a, "edits": [{"old_string": "x", "new_string": "y",
                                               "mode": "0755"}]}),
            json!({"file_path": a, "edits": ["x"]}),
            json!({"file_path": a, "edits": {"old_string": "x"}}),
            json!({"file_path": a, "edits": [{"file_path": secret, "old_string": "x",
                                               "new_string": "y"}]}),
            json!({"changes": {a.clone(): {"type": "update", "unified_diff": "@@",
                                           "chmod": "0755"}}}),
            json!({"changes": {a.clone(): {"update": {"unified_diff": "@@", "x": 1}}}}),
        ] {
            let c = edit(raw.clone());
            assert_eq!(c.class, Unclassified, "{raw}: {:?}", c.reasons);
        }
        let c = edit(json!({"file_path": a, "edits": [{"file_path": secret,
                             "old_string": "x", "new_string": "y"}]}));
        assert!(
            c.paths.iter().any(|(p, d)| p == &secret && denied(d)),
            "{:?}",
            c.paths
        );
    }

    /// Round 9 (B7): the classification uses the `PATH` it is given, never this process's
    /// environment. A relative entry in the injected `PATH` is `unclassified`; an absolute
    /// one outside the workspace changes nothing.
    #[test]
    fn round9_b7_injected_path_with_a_relative_entry() {
        let f = fixture();
        let outside_only = std::env::join_paths([&f.outside]).unwrap();
        let relative = std::env::join_paths([f.outside.clone(), PathBuf::from("bin")]).unwrap();
        for platform in [Platform::Unix, Platform::Windows] {
            let run = |cmd: &str, path: &std::ffi::OsStr| {
                classify_permission_with_path(
                    &json!({"toolCallId": "c", "kind": "execute", "rawInput": {"command": cmd}}),
                    &f.scope,
                    &f.base,
                    platform,
                    Some(path),
                )
            };
            for (cmd, class) in [("ls src", ReadOnly), ("cargo test", Command)] {
                let c = run(cmd, &outside_only);
                assert_eq!(c.class, class, "{platform:?} {cmd}: {:?}", c.reasons);
                let c = run(cmd, &relative);
                assert_eq!(c.class, Unclassified, "{platform:?} {cmd}: {:?}", c.reasons);
            }
        }
    }

    // ---- round 10 -----------------------------------------------------------------------

    /// Round 10 (B1, B5): a glob or path field of a read or search tool with `{` or `}`, or
    /// starting with `~`, is `unclassified` (braces used to hide a `..` from the check); any
    /// other glob sends its directory prefix (before the first glob character) to P4-1, and
    /// that prefix may not hold `..`, be absolute or name a drive.
    #[test]
    fn round10_b1_b5_braces_tilde_and_glob_prefixes() {
        let f = fixture();
        let repo = f.repo.to_str().unwrap().to_owned();
        let src = f.repo.join("src");
        let src = src.to_str().unwrap().to_owned();
        let a = f.repo.join("src").join("a.rs");
        let a = a.to_str().unwrap().to_owned();
        let call = |kind: &str, raw: serde_json::Value, locations: bool| {
            let mut v = json!({"toolCallId": "c", "kind": kind, "rawInput": raw});
            if locations {
                v["locations"] = json!([{ "path": src }]);
            }
            classify(&f, v)
        };
        for (kind, raw, loc) in [
            // B1: braces.
            (
                "search",
                json!({"pattern": ".{./,x}outside/*", "path": src}),
                false,
            ),
            ("search", json!({"pattern": "{.,x}./outside/*"}), true),
            ("search", json!({"pattern": "{C,X}:/Windows/win.ini"}), true),
            (
                "search",
                json!({"pattern": "x", "path": src, "glob": "{a,b}.rs"}),
                false,
            ),
            (
                "read",
                json!({"file_path": a, "include": ".{./,x}outside/*"}),
                false,
            ),
            (
                "read",
                json!({"file_path": a, "include": ["*.rs", "{..,x}/*"]}),
                false,
            ),
            ("read", json!({"paths": ["src/{a,b}.rs"]}), false),
            ("read", json!({"paths": ["{.,x}./outside/*"]}), false),
            ("read", json!({"file_path": "src/{a}.rs"}), false),
            // Glob prefixes that leave the workspace.
            (
                "search",
                json!({"pattern": "../outside/*.txt", "path": src}),
                false,
            ),
            (
                "search",
                json!({"pattern": "x", "path": src, "glob": "../*"}),
                false,
            ),
            ("search", json!({"pattern": "C:/x/*", "path": src}), false),
            ("search", json!({"pattern": "c:x/*", "path": src}), false),
            ("search", json!({"pattern": "/etc/*", "path": src}), false),
            ("read", json!({"paths": ["../outside/*.txt"]}), false),
            ("read", json!({"paths": ["src/../../outside/*"]}), false),
            ("read", json!({"paths": ["/etc/*"]}), false),
            // A wildcard component that may match `..` (`.[.]`, `[.][.]`, `.?`).
            (
                "search",
                json!({"pattern": "src/.[.]/outside/*", "path": repo}),
                false,
            ),
            ("read", json!({"paths": ["src/[.][.]/outside/*"]}), false),
            (
                "search",
                json!({"pattern": "x", "path": src, "glob": ".?/outside/*"}),
                false,
            ),
            (
                "search",
                json!({"pattern": "?./outside/*", "path": src}),
                false,
            ),
            // `..` after a wildcard.
            (
                "search",
                json!({"pattern": "*/../../../outside/*", "path": src}),
                false,
            ),
            (
                "read",
                json!({"paths": ["src/*/../../../outside/x"]}),
                false,
            ),
            // B5: `~`.
            ("search", json!({"pattern": "x", "path": "~"}), false),
            ("search", json!({"pattern": "x", "path": "~/x"}), false),
            ("read", json!({"file_path": "~/.ssh/id_rsa"}), false),
            ("read", json!({"paths": ["~/x/*"]}), false),
            ("search", json!({"pattern": "~/x/*"}), true),
            (
                "search",
                json!({"pattern": "x", "path": src, "include": "~x"}),
                false,
            ),
        ] {
            let c = call(kind, raw.clone(), loc);
            assert_eq!(c.class, Unclassified, "{kind} {raw}: {:?}", c.reasons);
        }
        // Globs whose prefix stays inside; the prefix goes to P4-1.
        for (kind, raw, loc) in [
            (
                "search",
                json!({"pattern": "src/*.rs", "path": repo}),
                false,
            ),
            ("search", json!({"pattern": "**/*.rs", "path": src}), false),
            (
                "search",
                json!({"pattern": "x", "path": src, "glob": "*.rs"}),
                false,
            ),
            ("read", json!({"paths": ["src/*.rs"]}), false),
            ("read", json!({"file_path": a}), false),
        ] {
            let c = call(kind, raw.clone(), loc);
            assert_eq!(c.class, ReadOnly, "{kind} {raw}: {:?}", c.reasons);
        }
        let c = call(
            "search",
            json!({"pattern": "src/*.rs", "path": repo}),
            false,
        );
        assert!(
            c.paths
                .iter()
                .any(|(p, d)| p.ends_with("src") && matches!(d, ScopeDecision::Allow(_))),
            "{:?}",
            c.paths
        );
    }

    /// Round 10 (B2): git finds its repository by walking up from the working directory. A
    /// `read_only` git command is kept only when a workspace root holding the working directory
    /// has `.git` itself (a directory or a gitfile); otherwise git may read a repository above
    /// the workspace.
    #[test]
    fn round10_b2_git_needs_a_repository_at_the_workspace_root() {
        let tmp = tempfile::Builder::new()
            .prefix("agent dock 測試-")
            .tempdir()
            .unwrap();
        let root = dunce::canonicalize(tmp.path()).unwrap();
        // An outer repository whose subdirectory is the workspace.
        let outer = root.join("outer");
        let ws = outer.join("ws");
        fs::create_dir_all(outer.join(".git")).unwrap();
        fs::create_dir_all(ws.join("sub")).unwrap();
        let scope = WorkspaceScope::new(std::slice::from_ref(&ws)).unwrap();
        let ScopeDecision::Allow(base) = scope.check(ws.to_str().unwrap(), None, PathIntent::Cwd)
        else {
            panic!("workspace root not allowed");
        };
        let path_var = std::env::join_paths([&root]).unwrap();
        let run = |platform: Platform, raw: serde_json::Value| {
            let call = json!({"toolCallId": "c", "kind": "execute", "rawInput": raw});
            classify_permission_with_path(&call, &scope, &base, platform, Some(&path_var))
        };
        let reads = [
            json!({"command": "git status"}),
            json!({"command": "git log -p"}),
            json!({"command": "git show"}),
            json!({"command": "git diff"}),
            json!({"command": "git status", "cwd": "sub"}),
        ];
        for platform in [Platform::Unix, Platform::Windows] {
            for raw in &reads {
                let c = run(platform, raw.clone());
                assert_eq!(
                    c.class, Unclassified,
                    "{platform:?} no .git {raw}: {:?}",
                    c.reasons
                );
            }
            // Classes from `config_write` up are kept.
            let c = run(platform, json!({"command": "git push"}));
            assert_eq!(c.class, GitPush, "{platform:?}: {:?}", c.reasons);
        }
        // A `.git` directory at the workspace root (round 11: with `HEAD`; round 12: and
        // `objects/` and `refs/`).
        fs::create_dir_all(ws.join(".git").join("objects")).unwrap();
        fs::create_dir_all(ws.join(".git").join("refs")).unwrap();
        fs::write(ws.join(".git").join("HEAD"), "ref: refs/heads/main\n").unwrap();
        for platform in [Platform::Unix, Platform::Windows] {
            for raw in &reads {
                let c = run(platform, raw.clone());
                assert_eq!(
                    c.class, ReadOnly,
                    "{platform:?} .git dir {raw}: {:?}",
                    c.reasons
                );
            }
        }
        // A gitfile at the workspace root (a linked worktree).
        fs::remove_dir_all(ws.join(".git")).unwrap();
        fs::write(ws.join(".git"), "gitdir: ../.git/worktrees/ws\n").unwrap();
        for platform in [Platform::Unix, Platform::Windows] {
            for raw in &reads {
                let c = run(platform, raw.clone());
                assert_eq!(
                    c.class, ReadOnly,
                    "{platform:?} gitfile {raw}: {:?}",
                    c.reasons
                );
            }
        }
    }

    // ---- round 11 -----------------------------------------------------------------------

    /// A directory link: a symlink on Unix, an NTFS junction on Windows (no privilege needed,
    /// so this never skips; CI runs both).
    #[cfg(unix)]
    fn dir_link(target: &Path, link: &Path) {
        std::os::unix::fs::symlink(target, link).unwrap();
    }
    #[cfg(windows)]
    fn dir_link(target: &Path, link: &Path) {
        junction::create(target, link).unwrap();
    }

    /// A file symlink. On Windows it needs the symlink privilege; without it the test fails
    /// unless `AGENTDOCK_ALLOW_SYMLINK_SKIP=1` (the P4-1 convention). Returns whether it was
    /// made.
    fn file_link(target: &Path, link: &Path) -> bool {
        #[cfg(unix)]
        let made = std::os::unix::fs::symlink(target, link);
        #[cfg(windows)]
        let made = std::os::windows::fs::symlink_file(target, link);
        match made {
            Ok(()) => true,
            Err(e) if std::env::var("AGENTDOCK_ALLOW_SYMLINK_SKIP").as_deref() == Ok("1") => {
                eprintln!("SKIPPED (file symlink): {e} (AGENTDOCK_ALLOW_SYMLINK_SKIP=1)");
                false
            }
            Err(e) => panic!(
                "cannot create a file symlink ({e}); set AGENTDOCK_ALLOW_SYMLINK_SKIP=1 to skip"
            ),
        }
    }

    /// Round 11 (packet deviation): guarantee levels. The packet treats `read_only` as "reads
    /// only inside the workspace". From round 11 that is graded (module docs of
    /// `agentdock_policy::classify`, "Round 11: guarantee levels"):
    ///
    /// * G (guaranteed, tested): G1 the six user-only classes are never classified lower; G2
    ///   every path or path prefix written out goes to P4-1, and `Ask` / `Deny` is
    ///   `unclassified`; G3 the character allowlist, value types and audited options apply at
    ///   every entry point; G4 G2 and G3 hold under each shell dialect's real argument
    ///   splitting (PowerShell included).
    /// * B (best effort, known limits): "`read_only` and `command` do not read outside the
    ///   workspace". Links below a scanned directory beyond the scan bound or made after it,
    ///   and links a tool follows inside its own walk: OS isolation (later). Configuration found
    ///   by walking up, git configuration, gitfiles and bare repositories: P5 sets the
    ///   environment and P4-3 does not auto-approve. An agent adapter's own tools: OS isolation.
    ///
    /// The behaviour that deviates from the packet's §7 ("read or search whose locations P4-1
    /// allows is `read_only`"): a read or search field or location that is a directory or a
    /// glob is scanned below its directory (breadth-first, at most 3000 directories or 250 ms);
    /// a symlink, junction or other reparse point there, or a scan over its bound, makes the
    /// call `unclassified`. `(kind, rawInput, location is the src directory)`; `src` holds a
    /// link in these tests.
    const PACKET_ROUND11_DEVIATIONS: &[(&str, &str, bool)] = &[
        ("search", r#"{"pattern": "x", "path": "src"}"#, false),
        ("search", r#"{"pattern": "x", "path": "."}"#, false),
        (
            "search",
            r#"{"pattern": "src/*/secret.txt", "path": "."}"#,
            false,
        ),
        (
            "search",
            r#"{"pattern": "x", "path": "src", "glob": "*.txt"}"#,
            false,
        ),
        ("search", r#"{"pattern": "x", "glob": "*.txt"}"#, true),
        ("search", r#"{"pattern": "**/*.txt"}"#, true),
        ("read", r#"{"paths": ["src/*"]}"#, false),
        ("read", r#"{"paths": ["src"]}"#, false),
        ("read", "{}", true),
    ];

    /// Round 11 (B2): links below a directory or glob of a read or search tool.
    #[test]
    fn round11_b2_links_below_read_or_search_directories_are_unclassified() {
        let f = fixture();
        let src = f.repo.join("src");
        let deep = src.join("d1").join("d2");
        fs::create_dir_all(&deep).unwrap();
        let clean = f.repo.join("clean");
        fs::create_dir_all(clean.join("sub")).unwrap();
        fs::write(clean.join("sub").join("b.rs"), "b").unwrap();
        let run = |kind: &str, raw: &str, loc: Option<&Path>| {
            let raw: serde_json::Value = serde_json::from_str(raw).unwrap();
            let mut v = json!({"toolCallId": "c", "kind": kind, "rawInput": raw});
            if let Some(l) = loc {
                v["locations"] = json!([{ "path": l.to_str().unwrap() }]);
            }
            classify(&f, v)
        };
        // Without a link, the directory reads stay `read_only`.
        for (kind, raw, loc) in PACKET_ROUND11_DEVIATIONS {
            let c = run(kind, raw, loc.then_some(src.as_path()));
            assert_eq!(c.class, ReadOnly, "no link: {kind} {raw}: {:?}", c.reasons);
        }
        // A directory link (junction on Windows) two levels below `src`.
        dir_link(&f.outside, &deep.join("lnk"));
        for (kind, raw, loc) in PACKET_ROUND11_DEVIATIONS {
            let c = run(kind, raw, loc.then_some(src.as_path()));
            assert_eq!(
                c.class, Unclassified,
                "dir link: {kind} {raw}: {:?}",
                c.reasons
            );
        }
        // A file read and a directory without links are not affected.
        for (kind, raw, loc) in [
            ("read", r#"{"file_path": "src/a.rs"}"#, None),
            ("search", r#"{"pattern": "x", "path": "clean"}"#, None),
            (
                "search",
                r#"{"pattern": "*/*.rs", "path": "clean"}"#,
                Some(clean.as_path()),
            ),
            ("read", r#"{"paths": ["clean/*"]}"#, None),
        ] {
            let c = run(kind, raw, loc);
            assert_eq!(c.class, ReadOnly, "{kind} {raw}: {:?}", c.reasons);
        }
        // A file symlink below a clean directory.
        if file_link(
            &f.outside.join("secret.txt"),
            &clean.join("sub").join("s.txt"),
        ) {
            for raw in [
                r#"{"pattern": "x", "path": "clean"}"#,
                r#"{"pattern": "**/*.txt", "path": "clean"}"#,
            ] {
                let c = run("search", raw, None);
                assert_eq!(c.class, Unclassified, "file link: {raw}: {:?}", c.reasons);
            }
        }
    }

    /// Round 11 (extra): the workspace root's `.git` must be a repository (a directory with
    /// `HEAD`, or a gitfile); between the working directory and the root there may be no `.git`
    /// and no bare repository (`HEAD` and `objects/` in one directory).
    #[test]
    fn round11_git_root_markers_and_levels_below_it() {
        let tmp = tempfile::Builder::new()
            .prefix("agent dock 測試-")
            .tempdir()
            .unwrap();
        let root = dunce::canonicalize(tmp.path()).unwrap();
        let ws = root.join("ws");
        let sub = ws.join("sub");
        fs::create_dir_all(sub.join("deeper")).unwrap();
        let scope = WorkspaceScope::new(std::slice::from_ref(&ws)).unwrap();
        let ScopeDecision::Allow(base) = scope.check(ws.to_str().unwrap(), None, PathIntent::Cwd)
        else {
            panic!("workspace root not allowed");
        };
        let path_var = std::env::join_paths([&root]).unwrap();
        let run = |raw: serde_json::Value| {
            let call = json!({"toolCallId": "c", "kind": "execute", "rawInput": raw});
            classify_permission_with_path(&call, &scope, &base, Platform::host(), Some(&path_var))
                .class
        };
        let at_root = json!({"command": "git status"});
        let in_sub = json!({"command": "git status", "cwd": "sub/deeper"});
        // An empty `.git` directory is not a repository: git walks on past it.
        fs::create_dir_all(ws.join(".git")).unwrap();
        assert_eq!(run(at_root.clone()), Unclassified, "empty .git");
        // Round 12 (B-b wording): `HEAD` alone is not enough either (git also needs
        // `objects/` and `refs/`); with them it is a repository.
        fs::write(ws.join(".git").join("HEAD"), "ref: refs/heads/main\n").unwrap();
        assert_eq!(run(at_root.clone()), Unclassified, ".git with HEAD only");
        fs::create_dir_all(ws.join(".git").join("objects")).unwrap();
        fs::create_dir_all(ws.join(".git").join("refs")).unwrap();
        assert_eq!(
            run(at_root.clone()),
            ReadOnly,
            ".git with HEAD, objects/, refs/"
        );
        assert_eq!(
            run(in_sub.clone()),
            ReadOnly,
            ".git with HEAD, objects/, refs/, cwd sub/deeper"
        );
        // A `.git` between the working directory and the root.
        fs::create_dir_all(sub.join(".git")).unwrap();
        assert_eq!(run(in_sub.clone()), Unclassified, "nested .git");
        assert_eq!(
            run(at_root.clone()),
            ReadOnly,
            "nested .git, cwd at the root"
        );
        fs::remove_dir(sub.join(".git")).unwrap();
        // A bare repository between them.
        fs::write(sub.join("HEAD"), "ref: refs/heads/main\n").unwrap();
        fs::create_dir_all(sub.join("objects")).unwrap();
        assert_eq!(
            run(in_sub.clone()),
            Unclassified,
            "bare repository below the root"
        );
        // `HEAD` alone is not a bare repository.
        fs::remove_dir(sub.join("objects")).unwrap();
        assert_eq!(run(in_sub.clone()), ReadOnly, "HEAD file only");
        // A gitfile at the root.
        fs::remove_dir_all(ws.join(".git")).unwrap();
        fs::write(ws.join(".git"), "gitdir: ../.git/worktrees/ws\n").unwrap();
        assert_eq!(run(at_root), ReadOnly, "gitfile");
    }

    // ---- round 12 -----------------------------------------------------------------------

    /// Round 12 (B1): PowerShell binds the word after `-Name:` (colon, then a space) to
    /// `-Name`. That word is the value and goes to P4-1; a junction to outside is
    /// `unclassified`. An empty value at the end, or after a switch, is `unclassified`.
    #[test]
    fn round12_b1_powershell_colon_then_space_binds_the_next_word() {
        let f = fixture();
        fs::create_dir_all(f.repo.join("sub")).unwrap();
        dir_link(&f.outside, &f.repo.join("lnk"));
        let run = |cmd: &str| {
            classify_with(
                &f,
                &json!({"toolCallId": "c", "kind": "execute", "rawInput": {"command": cmd}}),
                Platform::Windows,
            )
        };
        for cmd in [
            "Get-ChildItem -Path: sub",
            "gci -LiteralPath: sub",
            "Get-ChildItem -LiteralPath: sub -Force",
        ] {
            let c = run(cmd);
            assert_eq!(c.class, ReadOnly, "{cmd}: {:?}", c.reasons);
            assert!(
                c.paths.iter().any(|(p, _)| p == "sub"),
                "{cmd}: sub not checked: {:?}",
                c.paths
            );
        }
        for cmd in [
            "Get-ChildItem -Path: lnk",
            "gci -LiteralPath: lnk",
            "Get-Content -Path: lnk/secret.txt",
        ] {
            let c = run(cmd);
            assert_eq!(c.class, Unclassified, "{cmd}: {:?}", c.reasons);
            assert!(
                c.paths
                    .iter()
                    .any(|(p, d)| p.starts_with("lnk") && denied(d)),
                "{cmd}: lnk not denied: {:?}",
                c.paths
            );
        }
        for cmd in [
            "Get-ChildItem -Path:",
            "gci -LiteralPath:",
            "Get-ChildItem -Force: sub",
            "Get-ChildItem sub -Force:",
        ] {
            let c = run(cmd);
            assert_eq!(c.class, Unclassified, "{cmd}: {:?}", c.reasons);
        }
    }

    /// Round 12 (B2): on Unix a word like `c:x` is a relative path, which the working directory
    /// (`rawInput.cwd`, or `cd`) applies to; on Windows it names a drive. On Unix with a working
    /// directory such a word is `unclassified`.
    #[test]
    fn round12_b2_drive_like_words_on_unix_with_a_working_directory() {
        let f = fixture();
        let run = |cmd: &str, cwd: Option<&str>, platform: Platform| {
            let mut raw = json!({"command": cmd});
            if let Some(d) = cwd {
                raw["cwd"] = json!(d);
            }
            classify_with(
                &f,
                &json!({"toolCallId": "c", "kind": "execute", "rawInput": raw}),
                platform,
            )
        };
        for cmd in [
            "cat c:x",
            "cat C:/x",
            "ls src c:",
            "head -n 3 z:a.rs",
            "wc -l a:b",
        ] {
            let c = run(cmd, Some("src"), Platform::Unix);
            assert_eq!(c.class, Unclassified, "{cmd}: {:?}", c.reasons);
        }
        // Other words keep their class; on Windows `c:x` names a drive (P4-1 decides).
        let c = run("cat a.rs", Some("src"), Platform::Unix);
        assert_eq!(c.class, ReadOnly, "{:?}", c.reasons);
        let c = run("cat src/a.rs", None, Platform::Unix);
        assert_eq!(c.class, ReadOnly, "{:?}", c.reasons);
    }

    /// Round 12 (B3): `kind: fetch` accepts `url` and `prompt` only (field names compared in
    /// lower case); there must be exactly one `url`, a string starting with `http://` or
    /// `https://` (scheme in any case) followed by a host. Anything else is `unclassified`.
    #[test]
    fn round12_b3_fetch_accepts_only_url_and_prompt() {
        let f = fixture();
        let run = |raw: Option<serde_json::Value>| {
            let mut v = json!({"toolCallId": "c", "kind": "fetch"});
            if let Some(r) = raw {
                v["rawInput"] = r;
            }
            classify(&f, v)
        };
        for raw in [
            json!({"url": "https://example.com/a"}),
            json!({"url": "http://example.com", "prompt": "summarize"}),
            json!({"URL": "https://example.com"}),
            json!({"Url": "HTTPS://example.com/x?y=1", "Prompt": "x"}),
        ] {
            let c = run(Some(raw.clone()));
            assert_eq!(c.class, Command, "{raw}: {:?}", c.reasons);
        }
        for raw in [
            None,
            Some(json!(null)),
            Some(json!("https://example.com")),
            Some(json!({})),
            Some(json!({"prompt": "read https://example.com"})),
            Some(json!({"url": "file:///etc/passwd"})),
            Some(json!({"url": "FILE:///C:/Windows/win.ini"})),
            Some(json!({"url": "ftp://example.com"})),
            Some(json!({"url": "example.com"})),
            Some(json!({"url": "https:"})),
            Some(json!({"url": "https://"})),
            Some(json!({"url": 5})),
            Some(json!({"url": null})),
            Some(json!({"url": "https://example.com", "headers": {}})),
            Some(json!({"url": "https://example.com", "command": "ls"})),
            Some(json!({"url": "https://example.com", "URL": "file:///etc/passwd"})),
            Some(json!({"url": "https://a.example", "Url": "https://b.example"})),
            Some(json!({"query": "x"})),
        ] {
            let c = run(raw.clone());
            assert_eq!(c.class, Unclassified, "{raw:?}: {:?}", c.reasons);
        }
    }

    /// Round 12 (extra, B-b wording): the workspace root's `.git` directory counts as a
    /// repository only when `HEAD` holds `ref: refs/...` or an object id and `objects/` and
    /// `refs/` are directories. This check is best effort (B-b); P4-3 is to call P5-1's layout
    /// check before it auto-approves a git `read_only`.
    #[test]
    fn round12_git_root_needs_head_content_objects_and_refs() {
        let tmp = tempfile::Builder::new()
            .prefix("agent dock 測試-")
            .tempdir()
            .unwrap();
        let root = dunce::canonicalize(tmp.path()).unwrap();
        let ws = root.join("ws");
        fs::create_dir_all(ws.join(".git")).unwrap();
        let scope = WorkspaceScope::new(std::slice::from_ref(&ws)).unwrap();
        let ScopeDecision::Allow(base) = scope.check(ws.to_str().unwrap(), None, PathIntent::Cwd)
        else {
            panic!("workspace root not allowed");
        };
        let path_var = std::env::join_paths([&root]).unwrap();
        let run = || {
            let call = json!({"toolCallId": "c", "kind": "execute",
                              "rawInput": {"command": "git status"}});
            classify_permission_with_path(&call, &scope, &base, Platform::host(), Some(&path_var))
                .class
        };
        let git = ws.join(".git");
        let head = git.join("HEAD");
        fs::write(&head, "ref: refs/heads/main\n").unwrap();
        assert_eq!(run(), Unclassified, "HEAD only");
        fs::create_dir_all(git.join("objects")).unwrap();
        assert_eq!(run(), Unclassified, "HEAD and objects/");
        fs::write(git.join("refs"), "x").unwrap();
        assert_eq!(run(), Unclassified, "refs is a file");
        fs::remove_file(git.join("refs")).unwrap();
        fs::create_dir_all(git.join("refs")).unwrap();
        assert_eq!(run(), ReadOnly, "HEAD, objects/ and refs/");
        for (content, want) in [
            ("ref: refs/heads/main\n", ReadOnly),
            ("ref: refs/heads/feature/x", ReadOnly),
            ("0123456789abcdef0123456789abcdef01234567\n", ReadOnly),
            (
                "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef\n",
                ReadOnly,
            ),
            ("", Unclassified),
            ("garbage\n", Unclassified),
            ("ref: heads/main\n", Unclassified),
            ("ref: ../../outside\n", Unclassified),
            ("0123456789abcdef\n", Unclassified),
            ("0123456789abcdef0123456789abcdef0123456g\n", Unclassified),
        ] {
            fs::write(&head, content).unwrap();
            assert_eq!(run(), want, "HEAD {content:?}");
        }
        fs::write(&head, "ref: refs/heads/main\n").unwrap();
        fs::remove_dir(git.join("objects")).unwrap();
        assert_eq!(run(), Unclassified, "no objects/");
    }

    /// Round 12 (M9): a glob field with no directory prefix and no path field walks the working
    /// directory. Alone (no path field, no location) the call has nothing named to check and is
    /// `unclassified`; with a file location the working directory is still scanned.
    #[test]
    fn round12_m9_glob_without_a_path_walks_the_working_directory() {
        let f = fixture();
        let file = f.repo.join("src").join("a.rs");
        let run = |raw: serde_json::Value, loc: Option<&Path>| {
            let mut v = json!({"toolCallId": "c", "kind": "search", "rawInput": raw});
            if let Some(l) = loc {
                v["locations"] = json!([{ "path": l.to_str().unwrap() }]);
            }
            classify(&f, v)
        };
        let globs = [
            json!({"pattern": "**/*.txt"}),
            json!({"pattern": "x", "glob": "*.txt"}),
            json!({"pattern": "x", "include": ["*.rs", "*.txt"]}),
        ];
        for raw in &globs {
            let c = run(raw.clone(), None);
            assert_eq!(c.class, Unclassified, "alone: {raw}: {:?}", c.reasons);
            let c = run(raw.clone(), Some(&file));
            assert_eq!(c.class, ReadOnly, "file location: {raw}: {:?}", c.reasons);
        }
        // A link below the working directory (not below the location's directory's scan,
        // which a file location does not have).
        let deep = f.repo.join("docs").join("d1");
        fs::create_dir_all(&deep).unwrap();
        dir_link(&f.outside, &deep.join("lnk"));
        for raw in &globs {
            let c = run(raw.clone(), Some(&file));
            assert_eq!(c.class, Unclassified, "link: {raw}: {:?}", c.reasons);
        }
    }

    /// Round 12 (packet deviation): the B level of the guarantee levels is now in categories
    /// (module docs of `agentdock_policy::classify`, "Round 11: guarantee levels (round 12: B by
    /// category)"). G1 to G4 are unchanged and blocking. B is "a `read_only` or `command` call
    /// does not read outside the workspace", best effort, in four categories, each with examples
    /// and an owner, and no category's examples are guaranteed complete:
    ///
    /// * B-a: links below a directory or glob that detection does not see (hard links, Unix bind
    ///   and FUSE mounts; detected: Unix symlinks and every Windows reparse point). OS isolation.
    /// * B-b: a tool reading outside through its own configuration or metadata (git discovery,
    ///   `alternates`, `commondir`, gitfiles, includes, bare repositories; cargo, npm, pytest,
    ///   go and dotnet configuration in parent directories). git: P4-3 calls P5-1's layout check
    ///   before it auto-approves a git `read_only`; the classifier's `.git` check is best effort.
    /// * B-c: an agent adapter's own tools. OS isolation; P4-3 shows the raw input.
    /// * B-d: `command` runs workspace code (see "Limits").
    ///
    /// A read outside the workspace that falls in one of these categories is non-blocking.
    ///
    /// The behaviour that deviates from the packet's §7 (`fetch` → `Command`): `kind: fetch` is
    /// `command` only when its `rawInput` is `url` (exactly one, `http://` or `https://`) and
    /// `prompt`; otherwise `unclassified`. `(rawInput, class)`.
    const PACKET_ROUND12_DEVIATIONS: &[(&str, PolicyClass)] = &[
        (r#"{"url": "https://example.com", "prompt": "x"}"#, Command),
        ("null", Unclassified),
        ("{}", Unclassified),
        (r#"{"prompt": "fetch https://example.com"}"#, Unclassified),
        (r#"{"query": "rust"}"#, Unclassified),
        (r#"{"url": "file:///etc/passwd"}"#, Unclassified),
        (
            r#"{"url": "https://example.com", "headers": {"a": "b"}}"#,
            Unclassified,
        ),
        (
            r#"{"url": "https://example.com", "method": "POST"}"#,
            Unclassified,
        ),
    ];

    #[test]
    fn round12_packet_deviations_fetch_field_list() {
        let f = fixture();
        for (raw, want) in PACKET_ROUND12_DEVIATIONS {
            let raw: serde_json::Value = serde_json::from_str(raw).unwrap();
            let c = classify(
                &f,
                json!({"toolCallId": "c", "kind": "fetch", "rawInput": raw}),
            );
            assert_eq!(c.class, *want, "{raw}: {:?}", c.reasons);
        }
    }

    // ---- round 13 -----------------------------------------------------------------------

    /// Round 13 (B1): a path word is either sent to P4-1 or makes the call `unclassified`.
    /// Round 15 (direction change): there is no exception (the `NOT_PATH_RULES` table is
    /// gone). Links named `-`, `nul`, `NUL` and `nul:` lead outside the workspace. A Windows
    /// host makes `-` and `nul` (through `\\?\`, a junction needs no privilege; `NUL` is the
    /// same name there and `nul:` is not a valid file name); a Unix host makes all four.
    /// (Round 13 said a Windows host could make only `-`; the `\\?\` form makes `nul`.)
    #[test]
    fn round13_b1_special_names_are_paths() {
        let f = fixture();
        let src = f.repo.join("src");
        let names: &[&str] = if cfg!(windows) {
            &["-", "nul"]
        } else {
            &["-", "nul", "NUL", "nul:"]
        };
        let mut links = Vec::new();
        for name in names {
            links.push(verbatim_dir_link(&f.outside, &f.repo.join(name)));
            links.push(verbatim_dir_link(&f.outside, &src.join(name)));
        }
        let run = |cmd: &str, cwd: Option<&str>, platform: Platform| {
            let mut raw = json!({ "command": cmd });
            if let Some(d) = cwd {
                raw["cwd"] = json!(d);
            }
            classify_with(
                &f,
                &json!({"toolCallId": "c", "kind": "execute", "rawInput": raw}),
                platform,
            )
        };
        let mut failures = Vec::new();
        let mut check = |cmd: &str, cwd: Option<&str>, platform: Platform| {
            let c = run(cmd, cwd, platform);
            if c.class == ReadOnly {
                failures.push(format!(
                    "{platform:?} {cmd:?} cwd {cwd:?}: {:?} {:?} {:?}",
                    c.class, c.reasons, c.paths
                ));
            }
        };
        for platform in [Platform::Unix, Platform::Windows] {
            for cmd in [
                // `-` is a file name for these programs (and every PowerShell cmdlet).
                "ls -",
                "Get-ChildItem -",
                "gci -",
                "Get-ChildItem -Path -",
                "Get-Content -",
                "Select-String x -",
                "grep -f - x",
                "rg --ignore-file - x",
                // Round 15: standard input `-` is a path too (was `read_only` on Unix).
                "cat -",
                "head -n 3 -",
                "tail -n 3 -",
                "wc -l -",
                "grep x -",
                "rg x -",
                // Round 15: no device exception (was `read_only` on Unix).
                "cat /dev/null",
                "cat /dev/stdin",
                // PowerShell resolves `/dev/...` on the current drive (`C:\dev\...`).
                "Get-Content /dev/stdin",
                "Get-ChildItem /dev/fd/0",
                // Round 15: `nul` is a path in every dialect (MSYS programs open it as a file;
                // P4-1 refuses the reserved name on Windows and the link on Unix).
                "cat nul",
                "ls nul",
                "head -n 5 NUL",
                "cat nul:",
                "grep -r x nul",
                "Get-Content nul",
            ] {
                check(cmd, None, platform);
            }
            check("cat nul", Some("src"), platform);
        }
        for link in &links {
            remove_dir_link(link);
        }
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }

    /// Round 13 (M3d, M3f): fetch `prompt` must be a string, and the URL's authority is a
    /// host (not empty, no user information, no spaces).
    #[test]
    fn round13_fetch_prompt_type_and_url_authority() {
        let f = fixture();
        for raw in [
            json!({"url": "https://a.example", "prompt": {"x": 1}}),
            json!({"url": "https://a.example", "prompt": 5}),
            json!({"url": "https:///etc/passwd"}),
            json!({"url": "https://@x"}),
            json!({"url": "https://user@x.example/"}),
            json!({"url": "https://a b"}),
            json!({"url": "https://a.example/x y"}),
            json!({"url": "https://a\\b"}),
        ] {
            let c = classify(
                &f,
                json!({"toolCallId": "c", "kind": "fetch", "rawInput": raw.clone()}),
            );
            assert_eq!(c.class, Unclassified, "{raw}: {:?}", c.reasons);
        }
        let c = classify(
            &f,
            json!({"toolCallId": "c", "kind": "fetch",
                   "rawInput": {"url": "https://a.example/x?q=1#f", "prompt": null}}),
        );
        assert_eq!(c.class, Command, "{:?}", c.reasons);
    }

    /// Round 13 (suggestion): a read or search location whose metadata cannot be read is
    /// `unclassified` (it is neither scanned nor known to be a file).
    #[test]
    fn round13_unreadable_scan_start_is_unclassified() {
        let f = fixture();
        let c = classify(
            &f,
            json!({"toolCallId": "c", "kind": "search",
                   "rawInput": {"pattern": "x", "path": "missing"}}),
        );
        assert_eq!(c.class, Unclassified, "{:?}", c.reasons);
    }

    // ---- round 14 -----------------------------------------------------------------------

    /// Round 14 (B1): on Windows a native program (Rust's `rg`, `cargo`) opens `/dev/stdin` as
    /// `C:\dev\stdin` (and one started from Git Bash as `C:\proc\self\fd\0`), a directory any
    /// user may create. `/dev/...` is a device on Unix only; on Windows the argv form (read in
    /// the POSIX dialect) is `unclassified`, never skipped.
    #[test]
    fn round14_b1_windows_argv_dev_paths_are_not_skipped() {
        let f = fixture();
        let run = |argv: serde_json::Value, platform: Platform| {
            classify_with(
                &f,
                &json!({"toolCallId": "c", "kind": "execute", "rawInput": {"command": argv}}),
                platform,
            )
        };
        for (argv, _dev) in [
            (json!(["rg", "-e", "x", "/dev/stdin"]), "/dev/stdin"),
            (
                json!(["rg", "--ignore-file", "/dev/stdin", "x"]),
                "/dev/stdin",
            ),
            (json!(["rg", "x", "/dev/null"]), "/dev/null"),
            (
                json!(["cargo", "test", "--manifest-path", "/dev/stdin"]),
                "/dev/stdin",
            ),
            (json!(["cat", "/dev/fd/0"]), "/dev/fd/0"),
        ] {
            let c = run(argv.clone(), Platform::Windows);
            assert_eq!(c.class, Unclassified, "Windows {argv}: {:?}", c.reasons);
            assert!(
                c.reasons.iter().any(|r| r.contains("device path")),
                "Windows {argv}: {:?}",
                c.reasons
            );
        }
        // Round 15 (direction change): no device exception on Unix either (was `read_only`).
        for argv in [json!(["rg", "x", "/dev/null"]), json!(["cat", "/dev/fd/0"])] {
            let c = run(argv.clone(), Platform::Unix);
            assert_eq!(c.class, Unclassified, "Unix {argv}: {:?}", c.reasons);
        }
    }

    /// Round 14 (suggestion 4): after `-Path:` and a space PowerShell binds the next word, even
    /// one that looks like a parameter (`-Raw`); it is a path and goes to P4-1.
    #[test]
    fn round14_powershell_colon_value_that_looks_like_a_parameter() {
        let f = fixture();
        let c = classify_with(
            &f,
            &json!({"toolCallId": "c", "kind": "execute",
                    "rawInput": {"command": "Get-Content -Path: -Raw"}}),
            Platform::Windows,
        );
        assert!(
            c.paths.iter().any(|(p, _)| p == "-Raw"),
            "-Raw not checked: {:?} {:?}",
            c.class,
            c.paths
        );
    }

    /// Round 14 (suggestion 3): the URL authority is ASCII (no full-width `＠` or `．`, no
    /// zero-width characters).
    #[test]
    fn round14_fetch_url_authority_is_ascii() {
        let f = fixture();
        for url in [
            "https://a\u{ff20}b.example",
            "https://a\u{ff0e}example",
            "https://a\u{200b}b.example",
            "https://\u{0430}.example",
            "https://a.example\u{3002}com",
        ] {
            let c = classify(
                &f,
                json!({"toolCallId": "c", "kind": "fetch", "rawInput": {"url": url}}),
            );
            assert_eq!(c.class, Unclassified, "{url:?}: {:?}", c.reasons);
        }
        // A non-ASCII path or query is not the authority.
        let c = classify(
            &f,
            json!({"toolCallId": "c", "kind": "fetch",
                   "rawInput": {"url": "https://a.example/\u{6e2c}\u{8a66}?q=\u{4e00}"}}),
        );
        assert_eq!(c.class, Command, "{:?}", c.reasons);
    }

    // ---- round 15 -----------------------------------------------------------------------

    /// A directory link at `link` to `target`. On Windows the link is made through the `\\?\`
    /// form, which also makes a reserved name (`nul`) a real directory entry (no privilege is
    /// needed for a junction).
    fn verbatim_dir_link(target: &Path, link: &Path) -> PathBuf {
        #[cfg(windows)]
        let link = PathBuf::from(format!(r"\\?\{}", link.display()));
        #[cfg(not(windows))]
        let link = link.to_path_buf();
        dir_link(target, &link);
        assert!(
            fs::symlink_metadata(&link).is_ok(),
            "link {} not made",
            link.display()
        );
        link
    }

    /// Removes a link made by [`verbatim_dir_link`]: a junction is a directory entry on
    /// Windows, a Unix symbolic link is a file entry.
    fn remove_dir_link(link: &Path) {
        #[cfg(windows)]
        fs::remove_dir(link).unwrap();
        #[cfg(not(windows))]
        fs::remove_file(link).unwrap();
    }

    /// Round 15 (direction change): there is no exception for path words any more. `nul` (any
    /// case), `-` and `/dev/...` go to P4-1 or make the call `unclassified` in every dialect,
    /// on both platforms. B1: Git for Windows (MSYS) `grep`, `head`, `wc`, `tail` and `sed`
    /// open `nul` as an ordinary file name, and a workspace may hold a junction named `nul`
    /// (made here through `\\?\`, on every host). A Unix host also makes `NUL` and `NUL:`
    /// (another name on a case-sensitive file system; without a link there `NUL` is an
    /// ordinary path inside the workspace, which P4-1 allows).
    #[test]
    fn round15_b1_nul_is_never_skipped() {
        let f = fixture();
        let names: &[&str] = if cfg!(windows) {
            &["nul"]
        } else {
            &["nul", "NUL", "NUL:"]
        };
        let mut links = Vec::new();
        for name in names {
            for dir in [f.repo.clone(), f.repo.join("src")] {
                // On Windows a plain path ending in `nul` is the device, so there is no check.
                if cfg!(windows) || fs::symlink_metadata(dir.join(name)).is_err() {
                    links.push(verbatim_dir_link(&f.outside, &dir.join(name)));
                }
            }
        }
        let run = |input: serde_json::Value, platform: Platform| {
            classify_with(
                &f,
                &json!({"toolCallId": "c", "kind": "execute", "rawInput": input}),
                platform,
            )
        };
        let mut failures = Vec::new();
        for platform in [Platform::Windows, Platform::Unix] {
            let mut inputs: Vec<serde_json::Value> = [
                "pwsh -NoProfile -Command grep -r OUTSIDE nul",
                "powershell -NoProfile -Command grep -r OUTSIDE nul",
                "pwsh -NoProfile -Command head -n 5 nul",
                "head -n 5 nul",
                "wc -l nul",
                "tail -n 5 nul",
                "sed -n 1p nul",
                "grep -r OUTSIDE nul",
                "cat nul",
                "cat NUL",
                "Get-Content nul",
                "Get-Content -Path NUL:",
                "type nul",
                "rg OUTSIDE nul",
                "rg --ignore-file nul OUTSIDE",
            ]
            .iter()
            .map(|c| json!({ "command": c }))
            .collect();
            inputs.push(json!({ "command": "cat nul", "cwd": "src" }));
            inputs.push(json!({
                "command": ["pwsh", "-NoProfile", "-Command", "grep", "-r", "OUTSIDE", "nul"]
            }));
            inputs.push(json!({ "command": ["grep", "-r", "OUTSIDE", "nul"] }));
            inputs.push(json!({ "command": ["head", "-n", "5", "NUL"] }));
            for input in inputs {
                let c = run(input.clone(), platform);
                if c.class != Unclassified {
                    failures.push(format!(
                        "{platform:?} {input}: {:?} {:?} {:?}",
                        c.class, c.reasons, c.paths
                    ));
                }
            }
        }
        for link in &links {
            remove_dir_link(link);
        }
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }

    /// Round 15 (direction change): `-` is a file name `<ws>/-` checked by P4-1 for every
    /// program (no standard-input exception); `/dev/...` is `unclassified` in the POSIX
    /// dialect on both platforms.
    #[test]
    fn round15_dash_and_dev_paths_are_never_skipped() {
        let f = fixture();
        let run = |cmd: &str, platform: Platform| {
            classify_with(
                &f,
                &json!({"toolCallId": "c", "kind": "execute", "rawInput": {"command": cmd}}),
                platform,
            )
        };
        let dash_cmds = [
            "cat -",
            "head -n 3 -",
            "tail -n 3 -",
            "wc -l -",
            "grep x -",
            "rg x -",
            "grep -f - x",
        ];
        let mut failures = Vec::new();
        // Without a link `-` is an ordinary path inside the workspace: recorded, still low.
        for platform in [Platform::Unix, Platform::Windows] {
            for cmd in dash_cmds {
                let c = run(cmd, platform);
                if !c.paths.iter().any(|(p, _)| p == "-") {
                    failures.push(format!(
                        "{platform:?} {cmd:?}: `-` not checked: {:?} {:?} {:?}",
                        c.class, c.reasons, c.paths
                    ));
                }
            }
        }
        // A link named `-` leads outside: every one of them is `unclassified`.
        let link = verbatim_dir_link(&f.outside, &f.repo.join("-"));
        for platform in [Platform::Unix, Platform::Windows] {
            for cmd in dash_cmds {
                let c = run(cmd, platform);
                if c.class != Unclassified {
                    failures.push(format!(
                        "{platform:?} {cmd:?} with a link: {:?} {:?} {:?}",
                        c.class, c.reasons, c.paths
                    ));
                }
            }
            for cmd in [
                "cat /dev/null",
                "cat /dev/stdin",
                "head -n 1 /dev/fd/0",
                "grep x /dev/stdin",
                "rg x /dev/null",
            ] {
                let c = run(cmd, platform);
                if c.class != Unclassified {
                    failures.push(format!(
                        "{platform:?} {cmd:?}: {:?} {:?} {:?}",
                        c.class, c.reasons, c.paths
                    ));
                }
            }
        }
        remove_dir_link(&link);
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }

    /// Round 15 (suggestions): after `--` every word is a path: `rimraf -- -x` checks `-x`,
    /// `cat -- --` checks `--`.
    #[test]
    fn round15_words_after_double_dash_are_paths() {
        let f = fixture();
        for (cmd, word) in [
            ("rimraf -- -x", "-x"),
            ("rimraf -", "-"),
            ("cat -- --", "--"),
        ] {
            for platform in [Platform::Unix, Platform::Windows] {
                let c = classify_with(
                    &f,
                    &json!({"toolCallId": "c", "kind": "execute", "rawInput": {"command": cmd}}),
                    platform,
                );
                assert!(
                    c.class == Unclassified || c.paths.iter().any(|(p, _)| p == word),
                    "{platform:?} {cmd:?}: {word} not checked: {:?} {:?} {:?}",
                    c.class,
                    c.reasons,
                    c.paths
                );
            }
        }
    }

    /// Antigravity CLI 1.5.30's edit request (alpha.1 walkthrough issue 10): `kind: edit`, the
    /// file in `locations`, and a PascalCase `rawInput` `{Path, Target, Replacement}`.
    #[test]
    fn antigravity_1_5_30_edit_shape() {
        use agentdock_policy::classify::AutoKind;
        let f = fixture();
        let s = |p: PathBuf| p.to_str().unwrap().to_owned();
        let a = s(f.repo.join("src").join("a.rs"));
        let b = s(f.repo.join("src").join("b.rs"));
        let outside = s(f.outside.join("secret.txt"));
        let dot_dot = s(f
            .repo
            .join("src")
            .join("..")
            .join("..")
            .join("outside")
            .join("x.txt"));
        let git_config = s(f.repo.join(".git").join("config"));
        let call = |kind: Option<&str>, loc: &str, raw: serde_json::Value, platform| {
            let mut v = json!({"toolCallId": "c", "title": "File README.md", "status": "pending",
                               "locations": [{"path": loc}], "rawInput": raw});
            if let Some(kind) = kind {
                v["kind"] = json!(kind);
            }
            classify_with(&f, &v, platform)
        };
        let agy = |path: &str| json!({"Path": path, "Target": "x", "Replacement": "y"});
        let allowed = |c: &agentdock_policy::Classification, raw: &str| {
            c.paths
                .iter()
                .any(|(p, d)| p == raw && matches!(d, ScopeDecision::Allow(_)))
        };
        let unknown = "edit rawInput field not in the known list";
        for platform in [Platform::Unix, Platform::Windows] {
            // `Path` differs from the location, so its Allow comes from its own P4-1 check.
            let c = call(Some("edit"), &a, agy(&b), platform);
            assert_eq!(c.class, WorkspaceEdit, "{platform:?}: {:?}", c.reasons);
            assert!(allowed(&c, &b), "{platform:?}: {:?}", c.paths);
            assert_eq!(c.exclusions.kind, AutoKind::Edit);
            assert!(!c.exclusions.delete_or_move);
            for escape in [dot_dot.as_str(), "../outside/secret.txt", outside.as_str()] {
                let c = call(Some("edit"), &a, agy(escape), platform);
                assert_eq!(
                    c.class, Unclassified,
                    "{platform:?} {escape}: {:?}",
                    c.reasons
                );
                assert!(
                    c.paths.iter().any(|(p, _)| p == escape) && !allowed(&c, escape),
                    "{platform:?} {escape}: {:?}",
                    c.paths
                );
            }
            let c = call(Some("edit"), &a, agy(&outside), platform);
            assert!(
                c.paths.iter().any(|(p, d)| p == &outside && denied(d)),
                "{:?}",
                c.paths
            );
            let c = call(Some("edit"), &outside, agy(&a), platform);
            assert_eq!(c.class, Unclassified, "{platform:?}: {:?}", c.reasons);
            let c = call(Some("edit"), &a, agy(&git_config), platform);
            assert_eq!(c.class, Unclassified, "{platform:?}: {:?}", c.reasons);
            assert!(
                c.reasons
                    .iter()
                    .any(|r| r.contains("writes protected configuration")),
                "{platform:?}: {:?}",
                c.reasons
            );
            let mut extra = agy(&b);
            extra["AllowMultiple"] = json!(true);
            for raw in [
                extra,
                json!({"PATH": b, "Target": "x", "Replacement": "y"}),
                json!({"Path": b, "Target": "x", "replacement": "y"}),
                json!({"file_path": b, "target": a}),
            ] {
                let c = call(Some("edit"), &a, raw.clone(), platform);
                assert_eq!(c.class, Unclassified, "{platform:?} {raw}: {:?}", c.reasons);
                assert!(
                    c.reasons.iter().any(|r| r.contains(unknown)),
                    "{platform:?} {raw}: {:?}",
                    c.reasons
                );
            }
            let partial = "rawInput Path, Target and Replacement not all strings";
            let mixed = "rawInput Path, Target and Replacement beside another field";
            let leading = "path with a leading ~ or braces";
            let with = |key: &str, value: serde_json::Value| {
                let mut raw = agy(&b);
                raw[key] = value;
                raw
            };
            for (raw, reason) in [
                (json!({"Path": 42}), "rawInput path malformed"),
                (agy("~/x"), leading),
                (agy("{a,b}"), leading),
                // Every proper subset, the path inside the worktree.
                (json!({"Path": b}), partial),
                (json!({"Path": a}), partial),
                (json!({"Target": "x"}), partial),
                (json!({"Replacement": "y"}), partial),
                (json!({"Path": b, "Target": "x"}), partial),
                (json!({"Path": b, "Target": outside}), partial),
                (json!({"Path": b, "Replacement": "y"}), partial),
                (json!({"Target": "x", "Replacement": "y"}), partial),
                (json!({"Path": null}), partial),
                (json!({"file_path": a, "Path": b}), partial),
                (json!({"file_path": a, "Target": outside}), partial),
                (with("Path", json!(null)), partial),
                (with("Path", json!(42)), partial),
                (with("Target", json!({"x": outside})), partial),
                (with("Target", json!(null)), partial),
                (with("Replacement", json!({"x": outside})), partial),
                (with("Replacement", json!(null)), partial),
                (with("file_path", json!(a)), mixed),
                (with("content", json!("y")), mixed),
                (with("old_string", json!(null)), mixed),
            ] {
                for kind in ["edit", "delete"] {
                    let c = call(Some(kind), &a, raw.clone(), platform);
                    assert_eq!(
                        c.class, Unclassified,
                        "{platform:?} {kind} {raw}: {:?}",
                        c.reasons
                    );
                    assert!(
                        c.reasons.iter().any(|r| r.contains(reason)),
                        "{platform:?} {kind} {raw}: {:?}",
                        c.reasons
                    );
                }
            }
            for kind in [Some("think"), None, Some("future_kind"), Some("execute")] {
                let c = call(kind, &a, agy(&b), platform);
                assert_eq!(
                    c.class, Unclassified,
                    "{platform:?} {kind:?}: {:?}",
                    c.reasons
                );
            }
        }
    }

    /// Antigravity CLI 1.5.30's request for a new file, as `session/request_permission` carried it
    /// on 2026-12-23: `kind: edit` and `rawInput` `{Path, Content}`. Whether it has `locations` was
    /// not recorded, so the accepted shape is tested with and without them.
    #[test]
    fn antigravity_1_5_30_create_shape() {
        use agentdock_policy::classify::AutoKind;
        use serde_json::Value;
        let f = fixture();
        let s = |p: PathBuf| p.to_str().unwrap().to_owned();
        let a = s(f.repo.join("src").join("a.rs"));
        let new = s(f.repo.join("src").join("out.txt"));
        assert!(!Path::new(&new).exists());
        let deep = s(f.repo.join("new_dir").join("out.txt"));
        let outside = s(f.outside.join("out.txt"));
        let dot_dot = s(f.repo.join("..").join("outside").join("out.txt"));
        let git_config = s(f.repo.join(".git").join("config"));
        let workflow = s(f.repo.join(".github").join("workflows").join("x.yml"));
        let call = |kind: Option<&str>, locations: Option<Value>, raw: &Value, platform| {
            let mut v = json!({"toolCallId": "c", "title": "File out.txt", "rawInput": raw});
            if let Some(kind) = kind {
                v["kind"] = json!(kind);
            }
            if let Some(locations) = locations {
                v["locations"] = locations;
            }
            classify_with(&f, &v, platform)
        };
        let at = |path: &str| Some(json!([{"path": path}]));
        let agy = |path: &str| json!({"Path": path, "Content": "hello"});
        let allowed = |c: &agentdock_policy::Classification, raw: &str| {
            c.paths
                .iter()
                .any(|(p, d)| p == raw && matches!(d, ScopeDecision::Allow(_)))
        };
        let has = |c: &agentdock_policy::Classification, reason: &str| {
            c.reasons.iter().any(|r| r.contains(reason))
        };
        let unknown = "edit rawInput field not in the known list";
        let no_locations = "edit, delete or move without locations";
        for platform in [Platform::Unix, Platform::Windows] {
            for locations in [None, Some(Value::Null), Some(json!([])), at(&new), at(&a)] {
                // `Path` is not the location in the last row, so its Allow is its own check.
                let c = call(Some("edit"), locations.clone(), &agy(&new), platform);
                let row = format!("{platform:?} {locations:?}: {:?}", c.reasons);
                assert_eq!(c.class, WorkspaceEdit, "{row}");
                assert!(allowed(&c, &new), "{row} {:?}", c.paths);
                assert_eq!(c.exclusions.kind, AutoKind::Edit, "{row}");
                assert!(!c.exclusions.delete_or_move, "{row}");
                // The same call with another `Path`: P4-1 and the protected-path check decide.
                for escape in [
                    outside.as_str(),
                    dot_dot.as_str(),
                    "../outside/out.txt",
                    deep.as_str(),
                    "",
                ] {
                    let c = call(Some("edit"), locations.clone(), &agy(escape), platform);
                    let row = format!("{platform:?} {locations:?} {escape}: {:?}", c.reasons);
                    assert_eq!(c.class, Unclassified, "{row}");
                    assert!(!allowed(&c, escape), "{row} {:?}", c.paths);
                    assert!(has(&c, "path not allowed by the workspace scope"), "{row}");
                }
                let c = call(Some("edit"), locations.clone(), &agy(&outside), platform);
                assert!(c.paths.iter().any(|(p, d)| p == &outside && denied(d)));
                for (path, reason) in [
                    (git_config.as_str(), "writes protected configuration"),
                    (workflow.as_str(), "writes protected configuration"),
                    ("~/out.txt", "path with a leading ~ or braces"),
                    ("{a,b}", "path with a leading ~ or braces"),
                ] {
                    let c = call(Some("edit"), locations.clone(), &agy(path), platform);
                    let row = format!("{platform:?} {locations:?} {path}: {:?}", c.reasons);
                    assert_eq!(c.class, Unclassified, "{row}");
                    assert!(has(&c, reason), "{row}");
                }
            }
            for (locations, reason) in [
                (at(&outside), "path not allowed by the workspace scope"),
                (Some(json!({"path": new})), "locations malformed"),
                (Some(json!([{"line": 1}])), "location without a path"),
            ] {
                let c = call(Some("edit"), locations.clone(), &agy(&new), platform);
                let row = format!("{platform:?} {locations:?}: {:?}", c.reasons);
                assert_eq!(c.class, Unclassified, "{row}");
                assert!(has(&c, reason), "{row}");
            }
            let with = |key: &str, value: Value| {
                let mut raw = agy(&new);
                raw[key] = value;
                raw
            };
            // Anything but exactly the two strings, with a location inside the worktree.
            for raw in [
                json!({"Content": "hello"}),
                json!({"content": "hello", "Content": "hello"}),
                json!({"file_path": new, "Content": "hello"}),
                json!({"path": new, "Content": "hello"}),
                json!({"PATH": new, "Content": "hello"}),
                json!({"Path": new, "CONTENT": "hello"}),
                with("Content", json!(null)),
                with("Content", json!(42)),
                with("Content", json!({"x": outside})),
                with("Content", json!(["hello"])),
                with("Path", json!(null)),
                with("Path", json!(42)),
                with("Path", json!([new])),
                with("Target", json!("x")),
                with("Replacement", json!("y")),
                with("Target", json!(outside)),
                with("content", json!("hello")),
                with("file_path", json!(new)),
                with("new_path", json!(new)),
                with("Overwrite", json!(true)),
                with("Overwrite", json!(null)),
                json!({"Path": new, "Target": "x", "Replacement": "y", "Content": "hello"}),
            ] {
                let c = call(Some("edit"), at(&new), &raw, platform);
                let row = format!("{platform:?} {raw}: {:?}", c.reasons);
                assert_eq!(c.class, Unclassified, "{row}");
                assert!(has(&c, unknown), "{row}");
            }
            let c = call(
                Some("edit"),
                at(&new),
                &json!({"Path": new, "content": "hello"}),
                platform,
            );
            assert_eq!(c.class, Unclassified, "{platform:?}: {:?}", c.reasons);
            // Only the create shape needs no `locations`.
            for raw in [
                json!({"Path": new, "Target": "x", "Replacement": "y"}),
                json!({"file_path": new, "content": "hello"}),
                json!({"path": new, "content": "hello"}),
            ] {
                let c = call(Some("edit"), at(&new), &raw, platform);
                assert_eq!(
                    c.class, WorkspaceEdit,
                    "{platform:?} {raw}: {:?}",
                    c.reasons
                );
                let c = call(Some("edit"), None, &raw, platform);
                let row = format!("{platform:?} {raw}: {:?}", c.reasons);
                assert_eq!(c.class, Unclassified, "{row}");
                assert!(has(&c, no_locations), "{row}");
            }
            for kind in [
                None,
                Some("delete"),
                Some("move"),
                Some("read"),
                Some("search"),
                Some("think"),
                Some("fetch"),
                Some("execute"),
                Some("switch_mode"),
                Some("other"),
                Some("Edit"),
            ] {
                for locations in [None, at(&new)] {
                    let c = call(kind, locations.clone(), &agy(&new), platform);
                    assert_eq!(
                        c.class, Unclassified,
                        "{platform:?} {kind:?} {locations:?}: {:?}",
                        c.reasons
                    );
                }
            }
        }
    }

    /// Antigravity CLI 1.5.30's command request: `kind: execute`, no `locations`, and `rawInput`
    /// `{CommandLine, WaitMsBeforeAsync, toolSummary}` (no working directory field).
    #[test]
    fn antigravity_1_5_30_command_shape() {
        let f = fixture();
        let agy = |cmd: serde_json::Value| json!({"CommandLine": cmd, "WaitMsBeforeAsync": 5000, "toolSummary": "s"});
        let no_command = "execute or unknown kind without a command";
        for platform in [Platform::Unix, Platform::Windows] {
            for (cmd, want) in [
                ("ls", ReadOnly),
                ("cargo test", Command),
                ("git diff", ReadOnly),
            ] {
                let c = run_on(&f, platform, agy(json!(cmd)));
                assert_eq!(c.class, want, "{platform:?} {cmd}: {:?}", c.reasons);
                assert!(!c.reasons.iter().any(|r| r.contains(no_command)));
            }
            // Read-only git still runs git, which P4-7 never approves by itself.
            assert!(
                run_on(&f, platform, agy(json!("git diff")))
                    .exclusions
                    .runs_git
            );
            for (cmd, want) in [
                ("git status; git diff", Unclassified),
                ("git status --short; git log -n 3 --oneline", Unclassified),
                ("git push --force", ForcePush),
            ] {
                let c = run_on(&f, platform, agy(json!(cmd)));
                assert_eq!(c.class, want, "{platform:?} {cmd}: {:?}", c.reasons);
            }
            let c = run_on(&f, platform, agy(json!("cat ../outside/secret.txt")));
            assert_eq!(c.class, Unclassified, "{platform:?}: {:?}", c.reasons);
            assert!(c.paths.iter().any(|(_, d)| denied(d)), "{:?}", c.paths);
            let repo = f.repo.to_str().unwrap();
            for (key, value) in [("SafeToAutoRun", json!(true)), ("Cwd", json!(repo))] {
                let mut raw = agy(json!("ls"));
                raw[key] = value;
                let c = run_on(&f, platform, raw);
                assert_eq!(c.class, Unclassified, "{platform:?} {key}: {:?}", c.reasons);
                assert!(
                    c.reasons
                        .iter()
                        .any(|r| r.contains("rawInput field not in the known list")),
                    "{platform:?} {key}: {:?}",
                    c.reasons
                );
            }
            for (key, value) in [
                ("WaitMsBeforeAsync", json!({"x": 1})),
                ("WaitMsBeforeAsync", json!("5000")),
                ("WaitMsBeforeAsync", json!(null)),
                ("toolSummary", json!({"x": "s"})),
                ("toolSummary", json!(1)),
                ("toolSummary", json!(null)),
            ] {
                let mut raw = agy(json!("ls"));
                raw[key] = value;
                let c = run_on(&f, platform, raw.clone());
                assert_eq!(c.class, Unclassified, "{platform:?} {raw}: {:?}", c.reasons);
                assert!(
                    c.reasons
                        .iter()
                        .any(|r| r.contains("rawInput WaitMsBeforeAsync or toolSummary malformed")),
                    "{platform:?} {raw}: {:?}",
                    c.reasons
                );
            }
            let c = run_on(&f, platform, agy(json!(42)));
            assert_eq!(c.class, Unclassified);
            assert!(
                c.reasons
                    .iter()
                    .any(|r| r.contains("rawInput command malformed")),
                "{:?}",
                c.reasons
            );
            let c = run_on(
                &f,
                platform,
                json!({"commandline": "ls", "WaitMsBeforeAsync": 5000, "toolSummary": "s"}),
            );
            assert_eq!(c.class, Unclassified, "{platform:?}: {:?}", c.reasons);
        }
    }

    /// P4-7 PR 3b: the facts `exclude_from_auto` reads (kind allow-list, Q6, Q10, Q11, Q12).
    mod auto_exclusions {
        use super::*;
        use agentdock_policy::classify::{AutoExclusions, AutoKind};
        use agentdock_policy::rules::{exclude_from_auto, PolicyDecision};
        use serde_json::Value;

        const FILES: &[&str] = &[
            "README.md",
            ".env",
            ".env.example",
            "sub/.env.local",
            "keys/id_rsa",
            "k.pem",
            "plain.txt",
            "a.txt",
        ];

        fn ws() -> Fixture {
            let f = fixture();
            for rel in FILES {
                let p = native(&f, rel);
                fs::create_dir_all(p.parent().unwrap()).unwrap();
                fs::write(&p, "x").unwrap();
            }
            fs::create_dir_all(native(&f, ".env.d")).unwrap();
            f
        }

        fn native(f: &Fixture, rel: &str) -> PathBuf {
            rel.split('/')
                .filter(|c| !c.is_empty())
                .fold(f.repo.clone(), |p, c| p.join(c))
        }

        fn abs(f: &Fixture, rel: &str) -> String {
            native(f, rel).to_str().unwrap().to_owned()
        }

        fn exec(cmd: &str) -> Value {
            json!({"toolCallId": "x", "kind": "execute", "rawInput": {"command": cmd}})
        }

        fn read(path: &str) -> Value {
            json!({"toolCallId": "x", "kind": "read", "rawInput": {"file_path": path}})
        }

        fn edit(f: &Fixture, raw: Value) -> Value {
            json!({"toolCallId": "x", "kind": "edit",
                   "locations": [{"path": abs(f, "a.txt")}], "rawInput": raw})
        }

        /// `(name, tool call, platform, class, ACP kind as listed, flags)`. The classes are the
        /// ones main returned before PR 3b (`exclusions_never_change_class`).
        type Row = (
            &'static str,
            Value,
            Platform,
            PolicyClass,
            &'static str,
            &'static [&'static str],
        );

        fn rows(f: &Fixture) -> Vec<Row> {
            let (h, u, w) = (Platform::host(), Platform::Unix, Platform::Windows);
            const GIT: &[&str] = &["runs_git"];
            const DM: &[&str] = &["delete_or_move"];
            const SECRET: &[&str] = &["secret_read"];
            const NONE: &[&str] = &[];
            vec![
                (
                    "fetch",
                    json!({"toolCallId": "x", "kind": "fetch",
                           "rawInput": {"url": "https://example.com"}}),
                    h,
                    Command,
                    "other",
                    NONE,
                ),
                (
                    "kind delete",
                    json!({"toolCallId": "x", "kind": "delete",
                           "locations": [{"path": abs(f, "a.txt")}]}),
                    h,
                    WorkspaceEdit,
                    "other",
                    DM,
                ),
                (
                    "kind move",
                    json!({"toolCallId": "x", "kind": "move",
                           "locations": [{"path": abs(f, "a.txt")}],
                           "rawInput": {"source": abs(f, "a.txt"),
                                        "destination": abs(f, "b.txt")}}),
                    h,
                    WorkspaceEdit,
                    "other",
                    DM,
                ),
                (
                    "kind move, locations only (no move field: the kind alone asks)",
                    json!({"toolCallId": "x", "kind": "move",
                           "locations": [{"path": abs(f, "a.txt")}]}),
                    h,
                    WorkspaceEdit,
                    "other",
                    NONE,
                ),
                (
                    "codex type delete",
                    edit(f, json!({"changes": {"a.txt": {"type": "delete"}}})),
                    h,
                    WorkspaceEdit,
                    "edit",
                    DM,
                ),
                (
                    "codex single-key delete",
                    edit(
                        f,
                        json!({"changes": {"a.txt": {"delete": {"content": "x"}}}}),
                    ),
                    h,
                    WorkspaceEdit,
                    "edit",
                    DM,
                ),
                (
                    "codex update move_path",
                    edit(
                        f,
                        json!({"changes": {"a.txt": {"type": "update", "move_path": "b.txt",
                                                      "unified_diff": "@@"}}}),
                    ),
                    h,
                    WorkspaceEdit,
                    "edit",
                    DM,
                ),
                (
                    "codex update.move_path",
                    edit(
                        f,
                        json!({"changes": {"a.txt": {"update": {"unified_diff": "@@",
                                                                 "move_path": "b.txt"}}}}),
                    ),
                    h,
                    WorkspaceEdit,
                    "edit",
                    DM,
                ),
                (
                    "codex update without move",
                    edit(
                        f,
                        json!({"changes": {"a.txt": {"type": "update", "unified_diff": "@@"}}}),
                    ),
                    h,
                    WorkspaceEdit,
                    "edit",
                    NONE,
                ),
                (
                    "edit new_path",
                    edit(f, json!({"file_path": "a.txt", "new_path": "b.txt"})),
                    h,
                    WorkspaceEdit,
                    "edit",
                    DM,
                ),
                (
                    "edit destination",
                    edit(f, json!({"file_path": "a.txt", "destination": "b.txt"})),
                    h,
                    Unclassified,
                    "edit",
                    DM,
                ),
                (
                    "plain edit",
                    edit(f, json!({"file_path": "a.txt", "content": "y"})),
                    h,
                    WorkspaceEdit,
                    "edit",
                    NONE,
                ),
                ("rm", exec("rm a.txt"), u, Unclassified, "execute", DM),
                ("mv", exec("mv a.txt b.txt"), u, Unclassified, "execute", DM),
                ("del", exec("del a.txt"), w, Unclassified, "execute", DM),
                (
                    "Remove-Item",
                    exec("Remove-Item a.txt"),
                    w,
                    Unclassified,
                    "execute",
                    DM,
                ),
                ("read .env", read(".env"), h, ReadOnly, "read", SECRET),
                (
                    "read sub/.env.local",
                    read("sub/.env.local"),
                    h,
                    ReadOnly,
                    "read",
                    SECRET,
                ),
                (
                    "read keys/id_rsa",
                    read("keys/id_rsa"),
                    h,
                    ReadOnly,
                    "read",
                    SECRET,
                ),
                ("read k.pem", read("k.pem"), h, ReadOnly, "read", SECRET),
                ("read ./.env", read("./.env"), h, ReadOnly, "read", SECRET),
                (
                    "read absolute README.md",
                    read(&abs(f, "README.md")),
                    h,
                    ReadOnly,
                    "read",
                    NONE,
                ),
                (
                    "read absolute .env",
                    read(&abs(f, ".env")),
                    h,
                    ReadOnly,
                    "read",
                    SECRET,
                ),
                (
                    "read .env.example",
                    read(".env.example"),
                    h,
                    ReadOnly,
                    "read",
                    NONE,
                ),
                ("cat .env", exec("cat .env"), u, ReadOnly, "execute", SECRET),
                (
                    "cat ./.env",
                    exec("cat ./.env"),
                    u,
                    ReadOnly,
                    "execute",
                    SECRET,
                ),
                (
                    "Get-Content .env",
                    exec("Get-Content .env"),
                    w,
                    ReadOnly,
                    "execute",
                    SECRET,
                ),
                (
                    "grep -r KEY .",
                    exec("grep -r KEY ."),
                    u,
                    ReadOnly,
                    "execute",
                    NONE,
                ),
                (
                    "grep -r KEY sub",
                    exec("grep -r KEY sub"),
                    u,
                    ReadOnly,
                    "execute",
                    NONE,
                ),
                (
                    "rg -uu KEY",
                    exec("rg -uu KEY"),
                    u,
                    ReadOnly,
                    "execute",
                    NONE,
                ),
                (
                    "read paths keys/*.pem",
                    json!({"toolCallId": "x", "kind": "read",
                           "rawInput": {"paths": ["keys/*.pem"]}}),
                    h,
                    ReadOnly,
                    "read",
                    NONE,
                ),
                (
                    "read paths sub/**/.env",
                    json!({"toolCallId": "x", "kind": "read",
                           "rawInput": {"paths": ["sub/**/.env"]}}),
                    h,
                    ReadOnly,
                    "read",
                    NONE,
                ),
                (
                    "search the absolute worktree root",
                    json!({"toolCallId": "x", "kind": "search",
                           "rawInput": {"path": abs(f, ""), "pattern": "KEY"}}),
                    h,
                    ReadOnly,
                    "search",
                    NONE,
                ),
                (
                    "search glob literal sub/.env.local",
                    json!({"toolCallId": "x", "kind": "search",
                           "rawInput": {"path": "sub", "pattern": "KEY", "glob": ".env.local"}}),
                    h,
                    ReadOnly,
                    "search",
                    SECRET,
                ),
                (
                    "search include literal keys/id_rsa",
                    json!({"toolCallId": "x", "kind": "search",
                           "rawInput": {"path": abs(f, ""), "pattern": "KEY", "include": "keys/id_rsa"}}),
                    h,
                    ReadOnly,
                    "search",
                    SECRET,
                ),
                (
                    "search glob literal README.md",
                    json!({"toolCallId": "x", "kind": "search",
                           "rawInput": {"path": abs(f, ""), "pattern": "KEY", "glob": "README.md"}}),
                    h,
                    ReadOnly,
                    "search",
                    NONE,
                ),
                (
                    "search exclude literal .env",
                    json!({"toolCallId": "x", "kind": "search",
                           "rawInput": {"path": abs(f, ""), "pattern": "KEY", "exclude": ".env"}}),
                    h,
                    ReadOnly,
                    "search",
                    NONE,
                ),
                (
                    "search with only a glob",
                    json!({"toolCallId": "x", "kind": "search",
                           "rawInput": {"pattern": "KEY", "glob": "**/.env"}}),
                    h,
                    Unclassified,
                    "search",
                    NONE,
                ),
                (
                    "cwd named like a secret is not a read",
                    json!({"toolCallId": "x", "kind": "execute",
                           "rawInput": {"command": "cargo test", "cwd": abs(f, ".env.d")}}),
                    h,
                    Command,
                    "execute",
                    NONE,
                ),
                (
                    "git status",
                    exec("git status"),
                    h,
                    ReadOnly,
                    "execute",
                    GIT,
                ),
                (
                    "git fetch origin",
                    exec("git fetch origin"),
                    h,
                    Unclassified,
                    "execute",
                    GIT,
                ),
                (
                    "cargo test",
                    exec("cargo test"),
                    h,
                    Command,
                    "execute",
                    NONE,
                ),
                (
                    "codex patch request (update)",
                    codex_patch(f, "a.txt"),
                    h,
                    WorkspaceEdit,
                    "edit",
                    DM,
                ),
                (
                    "codex patch request (delete)",
                    codex_patch(f, "plain.txt"),
                    h,
                    WorkspaceEdit,
                    "edit",
                    DM,
                ),
                (
                    "codex patch request (move source)",
                    codex_patch(f, "README.md"),
                    h,
                    WorkspaceEdit,
                    "edit",
                    DM,
                ),
                (
                    "edit, empty rawInput, no diff",
                    edit(f, json!({})),
                    h,
                    WorkspaceEdit,
                    "edit",
                    DM,
                ),
                (
                    "edit, text content only",
                    with_content(codex_patch(f, "a.txt"), text_content()),
                    h,
                    WorkspaceEdit,
                    "edit",
                    DM,
                ),
                (
                    "gemini edit with a diff",
                    gemini_edit(f, "a.txt"),
                    h,
                    WorkspaceEdit,
                    "edit",
                    NONE,
                ),
                (
                    "gemini agent call (think, no rawInput)",
                    gemini_agent(),
                    h,
                    ReadOnly,
                    "other",
                    NONE,
                ),
                (
                    "think, empty rawInput",
                    json!({"toolCallId": "x", "kind": "think", "rawInput": {}}),
                    h,
                    ReadOnly,
                    "other",
                    NONE,
                ),
                (
                    "think, null field only",
                    json!({"toolCallId": "x", "kind": "think", "rawInput": {"thought": null}}),
                    h,
                    ReadOnly,
                    "other",
                    NONE,
                ),
                (
                    "think with a thought",
                    json!({"toolCallId": "x", "kind": "think", "rawInput": {"thought": "t"}}),
                    h,
                    ReadOnly,
                    "think",
                    NONE,
                ),
                ("claude task", claude_task(), h, ReadOnly, "think", NONE),
                (
                    "claude todo write",
                    json!({"toolCallId": "x", "kind": "think", "title": "Update TODOs",
                           "rawInput": {"todos": [{"content": "a", "status": "pending"}]}}),
                    h,
                    ReadOnly,
                    "think",
                    NONE,
                ),
                (
                    "claude edit with a diff",
                    with_content(
                        edit(
                            f,
                            json!({"file_path": abs(f, "a.txt"), "old_string": "x",
                                   "new_string": "y"}),
                        ),
                        diff_content(f, "a.txt"),
                    ),
                    h,
                    WorkspaceEdit,
                    "edit",
                    NONE,
                ),
                (
                    "gemini edit, text then diff",
                    with_content(
                        codex_patch(f, "a.txt"),
                        json!([text_content()[0], diff_content(f, "a.txt")[0]]),
                    ),
                    h,
                    WorkspaceEdit,
                    "edit",
                    NONE,
                ),
                (
                    "gemini edit, relative location, absolute diff",
                    with_content(
                        json!({"toolCallId": "x", "kind": "edit",
                               "locations": [{"path": "a.txt"}]}),
                        diff_content(f, "a.txt"),
                    ),
                    h,
                    WorkspaceEdit,
                    "edit",
                    NONE,
                ),
                (
                    "gemini edit, absolute location, relative diff",
                    with_content(
                        codex_patch(f, "a.txt"),
                        json!([{"type": "diff", "path": "a.txt", "newText": "y"}]),
                    ),
                    h,
                    WorkspaceEdit,
                    "edit",
                    NONE,
                ),
                (
                    "edit, diff of another file in the workspace",
                    with_content(codex_patch(f, "a.txt"), diff_content(f, "README.md")),
                    h,
                    WorkspaceEdit,
                    "edit",
                    DM,
                ),
                (
                    "edit, diff path a number",
                    with_content(
                        codex_patch(f, "1"),
                        json!([{"type": "diff", "path": 1, "newText": "y"}]),
                    ),
                    h,
                    WorkspaceEdit,
                    "edit",
                    DM,
                ),
                (
                    "edit, string location, diff path a number",
                    with_content(
                        json!({"toolCallId": "x", "kind": "edit",
                               "locations": [{"path": "a.txt"}]}),
                        json!([{"type": "diff", "path": 1, "newText": "y"}]),
                    ),
                    h,
                    WorkspaceEdit,
                    "edit",
                    DM,
                ),
                // Known limitation (review of #254): a Codex-shaped delete or move with a diff of
                // its own location looks like a visible edit; the adapter's diff is trusted.
                (
                    "known limitation: codex patch with a diff of its location",
                    with_content(codex_patch(f, "README.md"), diff_content(f, "README.md")),
                    h,
                    WorkspaceEdit,
                    "edit",
                    NONE,
                ),
                // Known limitation (review of #256): with several locations, a diff of any one of
                // them is enough, whatever happens to the others.
                (
                    "known limitation: codex patch of two files with a diff of one",
                    with_content(
                        json!({"toolCallId": "x", "title": "Edit files", "kind": "edit",
                               "status": "pending",
                               "locations": [{"path": abs(f, "a.txt")},
                                             {"path": abs(f, "README.md")}]}),
                        diff_content(f, "a.txt"),
                    ),
                    h,
                    WorkspaceEdit,
                    "edit",
                    NONE,
                ),
                // Known limitation (review of #256): a diff names no location, so the request is
                // `unclassified` ("edit, delete or move without locations") and a user Deny rule of
                // `workspace_edit` does not match it: it asks instead of being denied.
                (
                    "known limitation: edit with a diff and no location",
                    with_content(
                        json!({"toolCallId": "x", "title": "Edit files", "kind": "edit",
                               "status": "pending"}),
                        diff_content(f, "a.txt"),
                    ),
                    h,
                    Unclassified,
                    "edit",
                    DM,
                ),
                (
                    "edit, null rawInput fields, no diff",
                    edit(f, json!({"file_path": null, "content": null})),
                    h,
                    WorkspaceEdit,
                    "edit",
                    DM,
                ),
                (
                    "edit, diff of type Diff",
                    with_content(
                        codex_patch(f, "a.txt"),
                        json!([{"type": "Diff", "path": abs(f, "a.txt"), "newText": "y"}]),
                    ),
                    h,
                    WorkspaceEdit,
                    "edit",
                    DM,
                ),
            ]
        }

        /// codex-acp 2.9.0's patch request: `kind`, title and `locations`, no `rawInput`, no
        /// content (`FileChangeReporter.permission`). An update, a delete and a move look alike.
        fn codex_patch(f: &Fixture, rel: &str) -> Value {
            json!({"toolCallId": "x", "title": "Edit files", "kind": "edit", "status": "pending",
                   "locations": [{"path": abs(f, rel)}]})
        }

        fn diff_content(f: &Fixture, rel: &str) -> Value {
            diff_at(&abs(f, rel))
        }

        fn diff_at(path: &str) -> Value {
            json!([{"type": "diff", "path": path, "oldText": "x", "newText": "y"}])
        }

        fn text_content() -> Value {
            json!([{"type": "content", "content": {"type": "text", "text": "Edit files"}}])
        }

        fn with_content(mut call: Value, content: Value) -> Value {
            call["content"] = content;
            call
        }

        /// Gemini CLI 0.72's edit request: no `rawInput`, a diff in `content` (`acpSession.ts`).
        fn gemini_edit(f: &Fixture, rel: &str) -> Value {
            with_content(
                json!({"toolCallId": "x", "title": "a.txt", "kind": "edit", "status": "pending",
                       "locations": [{"path": abs(f, rel)}]}),
                diff_content(f, rel),
            )
        }

        /// Gemini CLI 0.72's agent call (`Kind.Agent` → `think`): no `rawInput`.
        fn gemini_agent() -> Value {
            json!({"toolCallId": "x", "title": "Call Remote Agent: r", "kind": "think",
                   "status": "pending", "locations": [],
                   "content": [{"type": "content",
                                "content": {"type": "text", "text": "Calling remote agent"}}]})
        }

        /// claude-agent-acp's Task / Agent request: `rawInput` is the tool input.
        fn claude_task() -> Value {
            json!({"toolCallId": "x", "kind": "think", "title": "Explore",
                   "rawInput": {"description": "Explore", "prompt": "look around",
                                "subagent_type": "general-purpose"}})
        }

        fn run(f: &Fixture, call: &Value, platform: Platform) -> agentdock_policy::Classification {
            classify_with(f, call, platform)
        }

        /// Each row's class is the one main returned before PR 3b: the facts never change it.
        #[test]
        fn exclusions_never_change_class() {
            let f = ws();
            let rows = rows(&f);
            assert!(rows.len() >= 30);
            for (name, call, platform, class, _, _) in &rows {
                let c = run(&f, call, *platform);
                assert_eq!(c.class, *class, "{name}: {:?}", c.reasons);
            }
        }

        fn kind_of(tag: &str) -> AutoKind {
            match tag {
                "read" => AutoKind::Read,
                "search" => AutoKind::Search,
                "think" => AutoKind::Think,
                "edit" => AutoKind::Edit,
                "execute" => AutoKind::Execute,
                _ => AutoKind::Other,
            }
        }

        fn approve() -> PolicyDecision {
            PolicyDecision::Approve {
                rule_id: "ui.auto.x".to_owned(),
            }
        }

        /// `exclude_from_auto(Approve, ..)` of a classified request.
        fn auto(c: &agentdock_policy::Classification) -> PolicyDecision {
            exclude_from_auto(approve(), c.class, &c.exclusions)
        }

        #[test]
        fn exclusion_facts_from_classifier() {
            let f = ws();
            for (name, call, platform, class, kind, flags) in rows(&f) {
                let c = run(&f, &call, platform);
                // Precondition: the flag is only read on a request of the expected class.
                assert_eq!(c.class, class, "{name}: {:?}", c.reasons);
                let want = AutoExclusions {
                    kind: kind_of(kind),
                    runs_git: flags.contains(&"runs_git"),
                    delete_or_move: flags.contains(&"delete_or_move"),
                    secret_read: flags.contains(&"secret_read"),
                    diff_not_allowed: flags.contains(&"diff_not_allowed"),
                };
                assert_eq!(c.exclusions, want, "{name}: {:?}", c.paths);
            }
            // The `destination` row fails for the right reason: without it the edit is fine.
            let with = run(
                &f,
                &edit(&f, json!({"file_path": "a.txt", "destination": "b.txt"})),
                Platform::host(),
            );
            assert!(with
                .reasons
                .iter()
                .any(|r| r.contains("edit rawInput field not in the known list")));
            let without = run(
                &f,
                &edit(&f, json!({"file_path": "a.txt"})),
                Platform::host(),
            );
            assert_eq!(without.class, WorkspaceEdit);
            // Only the plain rows stay auto-approvable.
            for name in [
                "plain edit",
                "codex update without move",
                "read absolute README.md",
                "cargo test",
            ] {
                let (_, call, platform, ..) = rows(&f).into_iter().find(|r| r.0 == name).unwrap();
                assert_eq!(auto(&run(&f, &call, platform)), approve(), "{name}");
            }
        }

        /// Hostile spellings of git: each one either sets `runs_git` (it reached `git_rule`) or
        /// is a class no switch covers; none survives `exclude_from_auto`.
        #[test]
        fn git_in_any_spelling_never_auto() {
            let f = ws();
            let (u, w) = (Platform::Unix, Platform::Windows);
            let cases: Vec<(Value, Platform, bool)> = vec![
                (exec("git status"), u, true),
                (exec("git.exe status"), w, true),
                (exec("GIT status"), u, true),
                (exec("Git.EXE status"), w, true),
                (exec("/usr/bin/git status"), u, true),
                (
                    exec(r#""C:\Program Files\Git\cmd\git.exe" status"#),
                    w,
                    true,
                ),
                (exec("cmd /c git status"), w, true),
                (exec("cmd /d /s /c \"git status\""), w, true),
                (exec("env git status"), u, true),
                (exec("env FOO=1 git fetch origin"), u, true),
                (exec("sudo git status"), u, true),
                (exec("nice git status"), u, true),
                (exec("bash -c 'git status'"), u, true),
                (exec("sh -c \"git log\""), u, true),
                (
                    exec("powershell -NoProfile -Command \"git status\""),
                    w,
                    true,
                ),
                (
                    json!({"toolCallId": "x", "kind": "execute",
                           "rawInput": {"command": ["git", "status"]}}),
                    u,
                    true,
                ),
                (exec("git fetch origin"), u, true),
                (exec("git rm a.txt"), u, true),
                (exec("git -C sub status"), u, true),
            ];
            let mut reached = 0;
            for (call, platform, _) in &cases {
                let c = run(&f, call, *platform);
                let why = format!("{platform:?} {call}: {:?} {:?}", c.class, c.reasons);
                assert!(
                    c.exclusions.runs_git || c.class == Unclassified,
                    "neither git nor unclassified: {why}"
                );
                reached += usize::from(c.exclusions.runs_git);
                assert_eq!(auto(&c), PolicyDecision::AskUser, "{why}");
            }
            // Precondition: most spellings reach `git_rule` (the flag is exercised).
            assert!(reached >= 10, "only {reached} reached git_rule");
            // Precondition: the same request without git would be approved.
            assert_eq!(auto(&run(&f, &exec("cargo test"), u)), approve());
        }

        /// Hostile spellings of a secret path: every one sets `secret_read` and none survives.
        #[test]
        fn secret_in_any_spelling_never_auto() {
            let f = ws();
            let (h, u, w) = (Platform::host(), Platform::Unix, Platform::Windows);
            let abs_env = abs(&f, ".env");
            let upper_abs = abs(&f, ".ENV");
            let cases: Vec<(Value, Platform)> = vec![
                (read(".ENV"), h),
                (read(".Env.Local"), h),
                (read("./.env"), h),
                (read(r".\.env"), w),
                (read("sub/../.env"), h),
                (read(r"..\x\.env"), w),
                (read("../x/.env"), u),
                (read(&abs_env), h),
                (read(&upper_abs), h),
                (read("ENV~1"), w),
                (read(&abs(&f, "ENV~1")), h),
                (read(".env."), w),
                (read(".env "), w),
                (read(".env::$DATA"), w),
                (read(".env:$DATA"), w),
                (read(".env::$DATA"), u),
                (read("KEYS/ID_RSA"), h),
                (exec("cat .ENV"), u),
                (exec("cat ./.env"), u),
                (exec("cat sub/.env.local"), u),
                (exec("type .env"), w),
                (exec("Get-Content -Path ./.env"), w),
                (exec("gc keys/id_rsa"), w),
                (
                    json!({"toolCallId": "x", "kind": "read",
                           "locations": [{"path": abs_env.clone()}]}),
                    h,
                ),
                (
                    json!({"toolCallId": "x", "kind": "search",
                           "rawInput": {"path": "k.pem", "pattern": "KEY"}}),
                    h,
                ),
            ];
            for (call, platform) in &cases {
                let c = run(&f, call, *platform);
                let why = format!("{platform:?} {call}: {:?} {:?}", c.class, c.reasons);
                assert!(c.exclusions.secret_read, "{why}");
                assert_eq!(auto(&c), PolicyDecision::AskUser, "{why}");
            }
            // Precondition: the same shapes on an ordinary file are approved.
            for (call, platform) in [
                (read("README.md"), h),
                (read(&abs(&f, "README.md")), h),
                (exec("cat plain.txt"), u),
                (exec("Get-Content -Path ./plain.txt"), w),
            ] {
                let c = run(&f, &call, platform);
                assert_eq!(auto(&c), approve(), "{call}: {:?} {:?}", c.class, c.reasons);
            }
        }

        /// A working directory is not a read: a cwd named like a secret never sets the flag.
        #[test]
        fn cwd_is_never_a_secret_read() {
            let f = ws();
            for key in ["cwd", "workdir", "dir_path"] {
                let call = json!({"toolCallId": "x", "kind": "execute",
                                  "rawInput": {"command": "cargo test", key: abs(&f, ".env.d")}});
                let c = run(&f, &call, Platform::host());
                assert_eq!(c.class, Command, "{key}: {:?}", c.reasons);
                // Precondition: the directory was checked, as a cwd.
                assert!(c.paths.iter().any(|(p, _)| p.ends_with(".env.d")), "{key}");
                assert!(!c.exclusions.secret_read, "{key}");
                assert_eq!(auto(&c), approve(), "{key}");
            }
            // The same directory read as a location is judged (and is a secret name).
            let c = run(&f, &read(&abs(&f, ".env.d")), Platform::host());
            assert!(c.exclusions.secret_read);
        }

        /// Deletes and moves in the forms a check list carries, whatever the kind.
        #[test]
        fn delete_or_move_in_any_form_never_auto() {
            let f = ws();
            let (h, u, w) = (Platform::host(), Platform::Unix, Platform::Windows);
            let cases: Vec<(Value, Platform)> = vec![
                (exec("rm a.txt"), u),
                (exec("rm -f a.txt"), u),
                (exec("unlink a.txt"), u),
                (exec("mv a.txt b.txt"), u),
                (exec("del a.txt"), w),
                (exec("erase a.txt"), w),
                (exec("Remove-Item a.txt"), w),
                (exec("ri -Path a.txt"), w),
                (exec("Move-Item a.txt b.txt"), w),
                (exec("ren a.txt b.txt"), w),
                (
                    json!({"toolCallId": "x", "kind": "delete",
                           "locations": [{"path": abs(&f, "a.txt")}]}),
                    h,
                ),
                (
                    edit(&f, json!({"changes": {"a.txt": {"type": "delete"}}})),
                    h,
                ),
                (edit(&f, json!({"changes": {"a.txt": {"delete": {}}}})), h),
                (
                    edit(
                        &f,
                        json!({"changes": {"a.txt": {"type": "update", "move_path": null,
                                                      "update": {"move_path": "b.txt"}}}}),
                    ),
                    h,
                ),
                (
                    edit(&f, json!({"file_path": "a.txt", "new_path": "b.txt"})),
                    h,
                ),
                (
                    json!({"toolCallId": "x", "kind": "edit",
                           "locations": [{"path": abs(&f, "a.txt")}],
                           "rawInput": {"changes": {"a.txt": {"type": "update",
                                                              "move_path": "b.txt"}}}}),
                    h,
                ),
            ];
            for (call, platform) in &cases {
                let c = run(&f, call, *platform);
                let why = format!("{platform:?} {call}: {:?} {:?}", c.class, c.reasons);
                assert!(c.exclusions.delete_or_move, "{why}");
                assert_eq!(auto(&c), PolicyDecision::AskUser, "{why}");
            }
            // `git rm`: the classifier has no path for it; it is `unclassified` and git.
            let c = run(&f, &exec("git rm a.txt"), u);
            assert_eq!(c.class, Unclassified);
            assert!(c.exclusions.runs_git);
        }

        /// Link rows of §6: both forms are judged. On Windows the rows may be skipped only when
        /// the symlink privilege is missing (OS error 1314); under `cfg(unix)` never.
        #[test]
        fn secret_read_judges_both_forms_through_links() {
            let f = ws();
            fs::create_dir_all(native(&f, "ln")).unwrap();
            let pairs = [("ln/.env", "plain.txt"), ("ln/notes.txt", ".env")];
            for (link, target) in pairs {
                let (link, target) = (native(&f, link), native(&f, target));
                #[cfg(unix)]
                std::os::unix::fs::symlink(&target, &link).unwrap();
                #[cfg(windows)]
                match std::os::windows::fs::symlink_file(&target, &link) {
                    Ok(()) => {}
                    Err(e) if e.raw_os_error() == Some(1314) => {
                        eprintln!("SKIPPED link rows: OS error 1314");
                        return;
                    }
                    Err(e) => panic!("cannot create a file symlink: {e}"),
                }
            }
            for rel in ["ln/.env", "ln/notes.txt"] {
                let c = run(&f, &read(rel), Platform::host());
                // Precondition: the scope allows the link.
                assert!(
                    c.paths
                        .iter()
                        .all(|(_, d)| matches!(d, ScopeDecision::Allow(_))),
                    "{rel}: {:?}",
                    c.paths
                );
                assert_eq!(c.class, ReadOnly, "{rel}: {:?}", c.reasons);
                assert!(c.exclusions.secret_read, "{rel}");
                assert_eq!(auto(&c), PolicyDecision::AskUser, "{rel}");
            }
        }

        /// The same two forms through directory links (a junction on Windows: no privilege, so
        /// this never skips): `.ssh` → a plain folder (only the lexical form is secret) and
        /// `cfgdir` → a real `.ssh` (only the canonical form is secret).
        #[test]
        fn secret_read_judges_both_forms_through_dir_links() {
            let f = ws();
            for dir in ["plaindir", "real/.ssh"] {
                fs::create_dir_all(native(&f, dir)).unwrap();
                fs::write(native(&f, &format!("{dir}/x")), "x").unwrap();
            }
            dir_link(&native(&f, "plaindir"), &native(&f, ".ssh"));
            dir_link(&native(&f, "real/.ssh"), &native(&f, "cfgdir"));
            for rel in [".ssh/x", "cfgdir/x"] {
                for call in [read(rel), read(&abs(&f, rel))] {
                    let c = run(&f, &call, Platform::host());
                    assert!(
                        c.paths
                            .iter()
                            .all(|(_, d)| matches!(d, ScopeDecision::Allow(_))),
                        "{call}: {:?}",
                        c.paths
                    );
                    assert_eq!(c.class, ReadOnly, "{call}: {:?}", c.reasons);
                    assert!(c.exclusions.secret_read, "{call}");
                }
            }
            // Precondition: the plain names of the same files are not secret.
            for rel in ["plaindir/x", "real/x"] {
                fs::write(native(&f, "real/x"), "x").unwrap();
                let c = run(&f, &read(rel), Platform::host());
                assert_eq!(auto(&c), approve(), "{rel}: {:?}", c.reasons);
            }
        }

        /// Every ACP kind of the schema, no kind and an unknown kind: `Approve` stands only for
        /// the listed pairs.
        #[test]
        fn every_kind_is_listed_or_asks() {
            let f = ws();
            let a = abs(&f, "a.txt");
            let cargo = |kind: Option<&str>| {
                let mut v = exec("cargo test");
                match kind {
                    Some(k) => v["kind"] = json!(k),
                    None => {
                        v.as_object_mut().unwrap().remove("kind");
                    }
                }
                v
            };
            let cases: Vec<(&str, Value, bool)> = vec![
                ("read", read("README.md"), true),
                (
                    "search",
                    json!({"toolCallId": "x", "kind": "search",
                           "rawInput": {"path": "sub", "pattern": "KEY"}}),
                    true,
                ),
                (
                    "think",
                    json!({"toolCallId": "x", "kind": "think", "rawInput": {"thought": "t"}}),
                    true,
                ),
                (
                    "edit",
                    edit(&f, json!({"file_path": "a.txt", "content": "y"})),
                    true,
                ),
                ("execute", cargo(Some("execute")), true),
                (
                    "delete",
                    json!({"toolCallId": "x", "kind": "delete", "locations": [{"path": a}]}),
                    false,
                ),
                (
                    "move",
                    json!({"toolCallId": "x", "kind": "move", "locations": [{"path": a}]}),
                    false,
                ),
                (
                    "fetch",
                    json!({"toolCallId": "x", "kind": "fetch",
                           "rawInput": {"url": "https://example.com"}}),
                    false,
                ),
                (
                    "switch_mode",
                    json!({"toolCallId": "x", "kind": "switch_mode", "rawInput": {}}),
                    false,
                ),
                ("other", cargo(Some("other")), false),
                ("no kind", cargo(None), false),
                ("future_kind", cargo(Some("future_kind")), false),
                ("Execute (case)", cargo(Some("Execute")), false),
            ];
            for (name, call, stands) in &cases {
                let c = run(&f, call, Platform::host());
                let want = if *stands {
                    approve()
                } else {
                    PolicyDecision::AskUser
                };
                assert_eq!(auto(&c), want, "{name}: {:?} {:?}", c.class, c.reasons);
            }
            // Preconditions: an unlisted kind still classifies `command` (the kind, not the class,
            // asks), and the read, edit and execute rows are auto-approvable classes.
            for name in ["future_kind", "other", "no kind"] {
                let call = &cases.iter().find(|r| r.0 == name).unwrap().1;
                let c = run(&f, call, Platform::host());
                assert_eq!(c.class, Command, "{name}");
                assert_eq!(c.exclusions.kind, AutoKind::Other, "{name}");
            }
        }

        /// A request whose input the classifier cannot see is never auto-approved: an edit with
        /// neither `rawInput` nor a diff of its location (Codex), a think naming no
        /// `THINK_FIELDS` (Gemini's agent call). The class stays, diff paths the scope does not
        /// allow included (review of #254); only `Approve` turns into `AskUser`.
        #[test]
        fn opaque_requests_never_auto() {
            let f = ws();
            let row = |name: &str| {
                let (_, call, platform, class, ..) =
                    rows(&f).into_iter().find(|r| r.0 == name).unwrap();
                let c = run(&f, &call, platform);
                assert_eq!(c.class, class, "{name}: {:?}", c.reasons);
                c
            };
            // Preconditions: the same classes are approved when the input is visible, Gemini's
            // edit (no rawInput, a diff) included.
            for name in [
                "gemini edit with a diff",
                "gemini edit, text then diff",
                "gemini edit, relative location, absolute diff",
                "gemini edit, absolute location, relative diff",
                "claude edit with a diff",
                "plain edit",
                "think with a thought",
                "claude task",
                "claude todo write",
            ] {
                assert_eq!(auto(&row(name)), approve(), "{name}");
            }
            // Known limitation (review of #254), locked so that a change is noticed: the request
            // is approved although Codex may delete or move README.md (P4-7 packet §1 Note).
            for name in [
                "known limitation: codex patch with a diff of its location",
                "known limitation: codex patch of two files with a diff of one",
            ] {
                assert_eq!(auto(&row(name)), approve(), "{name}");
            }
            // Known limitation (review of #256), locked so that a change is noticed: a diff and
            // no location is `unclassified`, so the user's `workspace_edit` Deny rule misses it
            // and the request asks (P4-7 packet §1 Note).
            let diff_only = row("known limitation: edit with a diff and no location");
            assert_eq!(auto(&diff_only), PolicyDecision::AskUser);
            assert_eq!(
                engine(&diff_only, &rule_file("deny")),
                PolicyDecision::AskUser,
                "{:?}",
                diff_only.reasons
            );
            for name in [
                "codex patch request (update)",
                "codex patch request (delete)",
                "codex patch request (move source)",
                "edit, empty rawInput, no diff",
                "edit, text content only",
                "edit, diff of another file in the workspace",
                "edit, diff path a number",
                "edit, string location, diff path a number",
                "edit, null rawInput fields, no diff",
                "edit, diff of type Diff",
                "gemini agent call (think, no rawInput)",
                "think, empty rawInput",
                "think, null field only",
            ] {
                assert_eq!(auto(&row(name)), PolicyDecision::AskUser, "{name}");
            }
            // A diff of another shape is not a diff: a `content` item without `newText`.
            let half = with_content(
                codex_patch(&f, "a.txt"),
                json!([{"type": "diff", "path": abs(&f, "a.txt")}]),
            );
            let c = run(&f, &half, Platform::host());
            assert_eq!(c.class, WorkspaceEdit);
            assert!(c.exclusions.delete_or_move);
            // Nor is an item of another `type` that carries diff-like fields.
            let other = with_content(
                codex_patch(&f, "a.txt"),
                json!([{"type": "content", "path": abs(&f, "a.txt"), "newText": "y"}]),
            );
            assert!(run(&f, &other, Platform::host()).exclusions.delete_or_move);
            // #252 review: a diff path is checked by P4-1 like a location, alone or next to a
            // diff of the location. Outside the workspace, or empty, P4-1 denies it; review of
            // #254: the class stays and `diff_not_allowed` is set.
            let outside = f.outside.join("secret.txt").to_str().unwrap().to_owned();
            let a = diff_content(&f, "a.txt")[0].clone();
            for (name, content) in [
                ("outside", diff_at(&outside)),
                ("empty", diff_at("")),
                ("location and outside", json!([a, diff_at(&outside)[0]])),
                ("location and empty", json!([a, diff_at("")[0]])),
            ] {
                let c = run(
                    &f,
                    &with_content(codex_patch(&f, "a.txt"), content),
                    Platform::host(),
                );
                assert_eq!(c.class, WorkspaceEdit, "{name}: {:?}", c.reasons);
                assert!(c.exclusions.diff_not_allowed, "{name}");
                assert!(
                    c.paths.iter().any(|(_, d)| denied(d)),
                    "{name}: {:?}",
                    c.paths
                );
                assert_eq!(auto(&c), PolicyDecision::AskUser, "{name}");
            }
            // The same holds when `rawInput` shows the edit (Claude's shape).
            let claude = with_content(
                edit(
                    &f,
                    json!({"file_path": abs(&f, "a.txt"), "old_string": "x",
                                "new_string": "y"}),
                ),
                json!([a, diff_at(&outside)[0]]),
            );
            let c = run(&f, &claude, Platform::host());
            assert_eq!(c.class, WorkspaceEdit, "{:?}", c.reasons);
            assert!(c.exclusions.diff_not_allowed);
            assert_eq!(auto(&c), PolicyDecision::AskUser);
            // Think field names are compared in lower case, as `read_like_fields` does.
            let upper = json!({"toolCallId": "x", "kind": "think", "rawInput": {"Prompt": "p"}});
            let c = run(&f, &upper, Platform::host());
            assert_eq!((c.class, auto(&c)), (ReadOnly, approve()));
        }

        fn rule_file(decision: &str) -> agentdock_policy::rules::PolicyFile {
            serde_json::from_value(json!({"version": 1, "rules": [
                {"id": "edits", "class": "workspace_edit", "decision": decision}]}))
            .unwrap()
        }

        /// The engine's order for one request: `decide`, then `exclude_from_auto`.
        fn engine(
            c: &agentdock_policy::Classification,
            file: &agentdock_policy::rules::PolicyFile,
        ) -> PolicyDecision {
            use agentdock_policy::rules::{decide, PathVerdict};
            exclude_from_auto(
                decide(c.class, PathVerdict::of(&c.paths), file),
                c.class,
                &c.exclusions,
            )
        }

        /// Gemini's edit of `a.txt` with one more `content` item per case. A diff path the
        /// scope does not allow (or does not check) never makes the user's `workspace_edit` Deny
        /// rule miss, and never lets the Allow rule approve.
        fn odd_diffs(f: &Fixture) -> Vec<(&'static str, Value, Option<&'static str>)> {
            let outside = f.outside.join("secret.txt").to_str().unwrap().to_owned();
            let diff = |p: &str| diff_at(p)[0].clone();
            let long = format!("{}x.txt", "d/".repeat(300));
            let many: Vec<Value> = (0..300).map(|_| diff(&abs(f, "a.txt"))).collect();
            vec![
                ("ask", diff(&abs(f, "new_a/new_b/x.txt")), None),
                ("outside", diff(&outside), Some("builtin.path_scope")),
                ("empty", diff(""), Some("builtin.path_scope")),
                ("protected", diff(&abs(f, ".git/config")), None),
                ("tilde", diff("~a.txt"), None),
                ("braces", diff("{a,b}.txt"), None),
                ("too long", diff(&long), None),
                ("over the path cap", Value::Array(many), None),
            ]
        }

        fn with_odd_diff(f: &Fixture, extra: &Value) -> Value {
            let mut items = diff_content(f, "a.txt").as_array().unwrap().clone();
            match extra {
                Value::Array(more) => items.extend(more.iter().cloned()),
                one => items.push(one.clone()),
            }
            with_content(gemini_edit(f, "a.txt"), Value::Array(items))
        }

        /// Review of #254: a diff path checks never change the class, so a user Deny rule for
        /// `workspace_edit` still denies.
        #[test]
        fn user_deny_wins_over_diff_path_checks() {
            let f = ws();
            let (deny, allow) = (rule_file("deny"), rule_file("allow"));
            // Preconditions: Gemini's own edit is denied by the Deny rule, approved by the Allow.
            let plain = run(&f, &gemini_edit(&f, "a.txt"), Platform::host());
            let edits = |id: &str| PolicyDecision::Deny {
                rule_id: id.to_owned(),
            };
            assert_eq!(engine(&plain, &deny), edits("edits"));
            assert_eq!(
                engine(&plain, &allow),
                PolicyDecision::Approve {
                    rule_id: "edits".to_owned()
                }
            );
            for (name, extra, builtin) in odd_diffs(&f) {
                let c = run(&f, &with_odd_diff(&f, &extra), Platform::host());
                assert_eq!(
                    engine(&c, &deny),
                    edits(builtin.unwrap_or("edits")),
                    "{name}: {:?}",
                    c.reasons
                );
                assert_eq!(c.class, WorkspaceEdit, "{name}: {:?}", c.reasons);
                assert!(c.exclusions.diff_not_allowed, "{name}");
                assert!(
                    !matches!(engine(&c, &allow), PolicyDecision::Approve { .. }),
                    "{name}"
                );
            }
        }

        /// Review of #256: a `content` diff under any kind but `edit` (no known adapter sends one)
        /// sets `diff_not_allowed`, whatever its path: the diff loop does not scan directories
        /// as the location loop does for reads and searches. The class stays.
        #[test]
        fn diff_outside_edit_never_auto() {
            let f = ws();
            let readme = abs(&f, "README.md");
            for (kind, raw) in [
                ("read", json!({})),
                ("search", json!({"pattern": "x"})),
                ("think", json!({"thought": "t"})),
                ("execute", json!({"command": "cargo test"})),
            ] {
                let base = json!({"toolCallId": "x", "kind": kind,
                                  "locations": [{"path": readme}], "rawInput": raw});
                // Precondition: without the diff the request is approved.
                let plain = run(&f, &base, Platform::host());
                assert_eq!(auto(&plain), approve(), "{kind}: {:?}", plain.reasons);
                for content in [
                    diff_content(&f, "README.md"),
                    json!([{"type": "diff", "path": 1, "newText": "y"}]),
                ] {
                    let c = run(&f, &with_content(base.clone(), content), Platform::host());
                    assert_eq!(c.class, plain.class, "{kind}: {:?}", c.reasons);
                    assert!(c.exclusions.diff_not_allowed, "{kind}");
                    assert_eq!(auto(&c), PolicyDecision::AskUser, "{kind}");
                }
            }
            // Gemini's edit (`kind: edit`) with the same diff stays approved.
            let g = run(&f, &gemini_edit(&f, "README.md"), Platform::host());
            assert!(!g.exclusions.diff_not_allowed);
            assert_eq!(auto(&g), approve());
        }

        /// Review of #256: a reviewer's `read_only` request with a diff is denied by
        /// `builtin.reviewer_read_only`. After #254 a diff path went through every location
        /// check, so any reason that makes a location unclassified (for example P4-1 not allowing
        /// it, protected configuration, a leading `~` or braces, a path too long or too deep, too
        /// many paths, or for read and search a path that cannot be inspected) made such a
        /// request `unclassified`, so denied; now any diff under a kind other than edit is
        /// denied, which is stricter.
        #[test]
        fn reviewer_denies_reads_with_diffs() {
            use agentdock_core::SessionRole;
            use agentdock_policy::rules::{decide_for_role, PathVerdict, PolicyFile};
            let f = ws();
            let allow: PolicyFile = serde_json::from_value(json!({"version": 1, "rules": [
                {"id": "reads", "class": "read_only", "decision": "allow"}]}))
            .unwrap();
            let reviewer = |c: &agentdock_policy::Classification| {
                exclude_from_auto(
                    decide_for_role(
                        Some(SessionRole::Review),
                        c.class,
                        PathVerdict::of(&c.paths),
                        &c.exclusions,
                        &allow,
                    )
                    .unwrap(),
                    c.class,
                    &c.exclusions,
                )
            };
            let read = json!({"toolCallId": "x", "kind": "read",
                              "locations": [{"path": abs(&f, "README.md")}]});
            // Precondition: the reviewer's plain read is approved by the rule.
            let plain = run(&f, &read, Platform::host());
            assert_eq!(
                reviewer(&plain),
                PolicyDecision::Approve {
                    rule_id: "reads".to_owned()
                }
            );
            for (name, path) in [
                ("ask", abs(&f, "new_a/new_b/x.txt")),
                ("protected", abs(&f, ".git/config")),
                ("tilde", "~a.txt".to_owned()),
                ("in the worktree", abs(&f, "README.md")),
            ] {
                let c = run(
                    &f,
                    &with_content(read.clone(), diff_at(&path)),
                    Platform::host(),
                );
                assert_eq!(c.class, ReadOnly, "{name}: {:?}", c.reasons);
                assert_eq!(
                    reviewer(&c),
                    PolicyDecision::Deny {
                        rule_id: "builtin.reviewer_read_only".to_owned()
                    },
                    "{name}"
                );
            }
        }

        /// The negative rows of #254 (a diff outside the worktree, an empty one, a diff of
        /// another file) never become an auto-approval, in Codex's or Claude's shape.
        #[test]
        fn fake_diffs_never_auto() {
            let f = ws();
            // A diff path is judged by Q11 too (as in #254): a read that carries a diff of `.env`.
            let read_with = |rel: &str| {
                with_content(
                    json!({"toolCallId": "x", "kind": "read",
                           "locations": [{"path": abs(&f, "README.md")}]}),
                    diff_content(&f, rel),
                )
            };
            let plain = run(&f, &read_with("README.md"), Platform::host());
            assert_eq!(plain.class, ReadOnly, "{:?}", plain.reasons);
            assert!(!plain.exclusions.secret_read);
            let secret = run(&f, &read_with(".env"), Platform::host());
            assert_eq!(secret.class, ReadOnly, "{:?}", secret.reasons);
            assert!(secret.exclusions.secret_read);
            assert_eq!(auto(&secret), PolicyDecision::AskUser);
            let allow = rule_file("allow");
            let outside = f.outside.join("secret.txt").to_str().unwrap().to_owned();
            let a = diff_content(&f, "a.txt")[0].clone();
            let claude = edit(
                &f,
                json!({"file_path": abs(&f, "a.txt"), "old_string": "x", "new_string": "y"}),
            );
            let codex = codex_patch(&f, "a.txt");
            // Precondition: both shapes are approved with a diff of their location.
            for shape in [&codex, &claude] {
                let ok = run(
                    &f,
                    &with_content(shape.clone(), json!([a])),
                    Platform::host(),
                );
                assert!(
                    matches!(engine(&ok, &allow), PolicyDecision::Approve { .. }),
                    "{shape}"
                );
            }
            // A diff of another file counts only against Codex's shape (Claude's `rawInput` shows
            // the edit; that diff's path is still checked by the scope).
            for (name, content, shapes) in [
                ("outside", diff_at(&outside), vec![&codex, &claude]),
                ("empty", diff_at(""), vec![&codex, &claude]),
                ("another file", diff_content(&f, "README.md"), vec![&codex]),
                (
                    "location and outside",
                    json!([a, diff_at(&outside)[0]]),
                    vec![&codex, &claude],
                ),
                (
                    "location and empty",
                    json!([a, diff_at("")[0]]),
                    vec![&codex, &claude],
                ),
            ] {
                for shape in shapes {
                    let c = run(
                        &f,
                        &with_content(shape.clone(), content.clone()),
                        Platform::host(),
                    );
                    assert!(
                        !matches!(engine(&c, &allow), PolicyDecision::Approve { .. }),
                        "{name}: {shape}"
                    );
                }
            }
        }
    }
}
