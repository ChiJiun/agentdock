//! P4-6 §6 (P4-6b): `fs_guard` tables. Paths are workspace-relative, as `ClientFsService`
//! passes them after `WorkspaceScope` allowed the absolute path. Every case runs on every
//! platform: the guards compare the same way everywhere, except that `\` separates only on
//! Windows (both rules are also tested on every platform in `fs_guard`'s unit tests).

use agentdock_policy::{is_protected_write, is_secret_read};

/// A user trust rule (P3-9) that names a directory of agent configuration.
fn agent_config() -> Vec<String> {
    vec!["custom/agent-rules".to_owned(), "AGENT_SETUP.md".to_owned()]
}

/// Inputs no caller should pass (not a canonical relative form): both guards refuse them.
const NOT_RELATIVE_FORMS: &[&str] = &["", ".", "/", "..", "/etc/x", "\\x", "C:/x", "c:x", " /x"];

#[test]
fn secret_reads() {
    for rel in [
        ".env",
        "config/.env.local",
        ".env.production",
        "keys/id_rsa.pub",
        "keys/id_ed25519",
        "deploy/id_ecdsa_ci",
        "certs/server.pem",
        "certs/server.key",
        "certs/client.p12",
        "certs/client.pfx",
        ".ssh/known_hosts",
        "home/.ssh/config.d/x",
        ".aws/credentials",
        ".azure/accessTokens.json",
        ".config/gh/hosts.yml",
        ".npmrc",
        "web/.npmrc",
        ".pypirc",
        ".netrc",
        ".git-credentials",
        ".git/config",
        "vendor/lib/.git/config",
        ".docker/config.json",
        ".kube/config",
        // Any `config` / `config.worktree` below a `.git` directory.
        ".git/config.worktree",
        ".git/modules/sub/config",
        ".git/worktrees/w/config",
        "vendor/.git/modules/a/b/config.worktree",
        ".git/config.lock",
        ".git/config.worktree.lock",
        "mirror.git/config",
        // Case is ignored on every platform, with full case folding.
        ".SSH/known_hosts",
        ".ENV",
        "Certs/Server.PEM",
        ".Git/Config",
        ".\u{17f}sh/known_hosts",
        ".\u{212a}ube/config",
        "keys/\u{131}d_rsa",
        // Windows resolves these to the names above.
        ".env.",
        ".env ",
        ".env::$DATA",
        ".env:secret",
        "config\\.env.local",
        // Elsewhere ':' and a trailing dot or space are ordinary name characters: the names as
        // they are must still be judged (normalizing never allows more).
        "certs/a:b.pem",
        "certs/Apple Development: X.p12",
        "keys/prod:server.pem",
        ".env.sample:prod",
        ".env.example.",
        ".env.example ",
        // The exemption holds for the exact lowercase names only: elsewhere these are other
        // files matching `.env.*` (on Windows, a known false refusal).
        ".ENV.Example",
        ".env.EXAMPLE",
        ".env.Sample",
        ".env.\u{17f}ample",
        // Names with an ASCII control character.
        "certs/a.pem\u{0}",
        "notes\u{7f}.txt",
        // 8.3 short names may name any of the above.
        "ENV~1",
        "SSH~1/known_hosts",
        "AGENT~~1/x",
        "A~B~1.DIR/x",
        // Known false refusal (fail closed): any 8.3-shaped name, also an ordinary one.
        "notes/ab~1.txt",
        // `..` is never resolved here.
        ".git/x/../config",
        "a/../.env",
        "x/...",
    ]
    .into_iter()
    .chain(NOT_RELATIVE_FORMS.iter().copied())
    {
        assert!(is_secret_read(rel), "{rel:?} must be a secret read");
    }
    // Outside Windows `\` is a name character: `id_rsa\backup` is an `id_rsa*` file. On Windows
    // the same strings are a directory `id_rsa` holding `backup`, which is not a secret.
    for rel in [
        "keys/id_rsa\\backup",
        ".env.local\\x",
        "keys/id_ed25519\\old",
    ] {
        assert_eq!(is_secret_read(rel), !cfg!(windows), "{rel:?}");
    }
}

#[test]
fn example_env_not_secret() {
    for rel in [
        ".env.example",
        ".env.sample",
        "config/.env.example",
        "src/main.rs",
        "notes/env.md",
        ".environment/notes.md",
        "keys/README.md",
        ".git/HEAD",
        ".git/description",
        "config/settings.json",
        "src/config.rs",
        "id_notes.txt",
        "notes/backup~old.txt",
        "./src/main.rs",
    ] {
        assert!(!is_secret_read(rel), "{rel:?} is not a secret read");
    }
}

#[test]
fn protected_writes() {
    for rel in [
        ".git",
        ".git/hooks/pre-commit",
        "sub/.git",
        "vendor/lib/.git/hooks/post-checkout",
        ".github/workflows/ci.yml",
        ".claude/settings.json",
        ".claude/skills/x/SKILL.md",
        ".claude/commands/y.md",
        ".gemini/settings.json",
        ".gemini/extensions/z/gemini-extension.json",
        ".codex/config.toml",
        ".grok/config.toml",
        ".grok/plugins/p/plugin.json",
        "pkg/.claude/agents/a.md",
        ".mcp.json",
        ".gitmodules",
        // Known false refusals (P4-6 §11): P4-2's `is_policy_file` refuses these names anywhere.
        "src/config",
        "notes/HEAD",
        "tools/policy.json",
        "src/.GitHub/x.yml",
        ".vscode/tasks.json",
        // Case is ignored on every platform.
        ".GIT/hooks/x",
        "Sub/.Git/config",
        ".Claude/agents/a.md",
        "Custom/Agent-Rules/x.md",
        // Windows resolves these to the names above.
        ".claude./settings.json",
        ".gitmodules::$DATA",
        ".claude\\settings.json",
        ".claude:x/settings.json",
        // 8.3 short names may name any of the above.
        "CLAUDE~1/settings.json",
        "GEMINI~1/x.json",
        "AGENT~~1/x",
        "A~B~1.DIR/x",
        // Known false refusal (fail closed): any 8.3-shaped name, also an ordinary one.
        "notes/ab~1.txt",
        // User trust rules (P3-9): a directory covers its tree, a file itself.
        "custom/agent-rules",
        "custom/agent-rules/review.md",
        "AGENT_SETUP.md",
        // `..` is never resolved here.
        "custom/x/../agent-rules/a.md",
        "src/../.git/hooks/x",
        "x/...",
    ]
    .into_iter()
    .chain(NOT_RELATIVE_FORMS.iter().copied())
    {
        assert!(
            is_protected_write(rel, &agent_config()),
            "{rel:?} must be a protected write"
        );
    }
    // Without any trust rule the fixed lists still protect (the safe default).
    for rel in [
        ".claude/settings.json",
        ".git/hooks/x",
        ".gitmodules",
        ".grok/x",
    ] {
        assert!(is_protected_write(rel, &[]), "{rel} must be protected");
    }
}

#[test]
fn ordinary_paths_not_protected() {
    for rel in [
        "src/main.rs",
        "AGENTS.md",
        ".gitignore",
        ".gitattributes",
        "my.git/notes.txt",
        "notes/.github-notes.md",
        "notes/.claude-notes.md",
        "src/.gemini.ts",
        "custom/agent-rules-notes.md",
        "notes/AGENT_SETUP.md.bak",
        "notes/backup~old.txt",
        "notes/a~b.txt",
        "./src/main.rs",
    ] {
        assert!(
            !is_protected_write(rel, &agent_config()),
            "{rel:?} is not a protected write"
        );
    }
}
