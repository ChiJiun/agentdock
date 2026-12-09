//! P4-6 §6 (P4-6b): `fs_guard` tables. Paths are workspace-relative, as `ClientFsService`
//! passes them after `WorkspaceScope` allowed the absolute path.

use agentdock_policy::{is_protected_write, is_secret_read};

/// A user trust rule (P3-9) that names a directory of agent configuration.
fn agent_config() -> Vec<String> {
    vec!["custom/agent-rules".to_owned(), "AGENT_SETUP.md".to_owned()]
}

#[test]
fn secret_reads() {
    let mut cases = vec![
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
        // Windows resolves these to the names above.
        ".env.",
        ".env ",
        ".env::$DATA",
        ".env:secret",
        "config\\.env.local",
        // 8.3 short names may name any of the above.
        "ENV~1",
        "SSH~1/known_hosts",
    ];
    if cfg!(windows) {
        cases.extend([
            ".SSH/known_hosts",
            ".ENV",
            "Certs/Server.PEM",
            ".Git/Config",
        ]);
    }
    for rel in cases {
        assert!(is_secret_read(rel), "{rel} must be a secret read");
    }
}

#[test]
fn example_env_not_secret() {
    for rel in [
        ".env.example",
        ".env.sample",
        "config/.env.example",
        "src/main.rs",
        "docs/env.md",
        ".environment/notes.md",
        "keys/README.md",
        ".git/HEAD",
        "config/settings.json",
        "id_notes.txt",
    ] {
        assert!(!is_secret_read(rel), "{rel} is not a secret read");
    }
}

#[test]
fn protected_writes() {
    let mut cases = vec![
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
        "docs/HEAD",
        "tools/policy.json",
        "src/.GitHub/x.yml",
        ".vscode/tasks.json",
        // Windows resolves these to the names above.
        ".claude./settings.json",
        ".gitmodules::$DATA",
        ".claude\\settings.json",
        // 8.3 short names may name any of the above.
        "CLAUDE~1/settings.json",
        "GEMINI~1/x.json",
        // User trust rules (P3-9): a directory covers its tree, a file itself.
        "custom/agent-rules",
        "custom/agent-rules/review.md",
        "AGENT_SETUP.md",
    ];
    if cfg!(windows) {
        cases.extend([
            ".GIT/hooks/x",
            "Sub/.Git/config",
            ".Claude/agents/a.md",
            "Custom/Agent-Rules/x.md",
        ]);
    }
    for rel in cases {
        assert!(
            is_protected_write(rel, &agent_config()),
            "{rel} must be a protected write"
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
        "docs/.github-notes.md",
        "docs/.claude-notes.md",
        "src/.gemini.ts",
        "custom/agent-rules-notes.md",
        "docs/AGENT_SETUP.md.bak",
        "notes/backup~old.txt",
    ] {
        assert!(
            !is_protected_write(rel, &agent_config()),
            "{rel} is not a protected write"
        );
    }
}
