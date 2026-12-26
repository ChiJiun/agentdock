# Local checks (`checks.json`)

> **繁中摘要**：AgentDock 只執行你自己寫在 app data 目錄 `checks.json` 的 check（例如 `cargo test`、`npm test`），**不會**從 repo 或 worktree 讀設定（agent 可以改 worktree 裡的任何檔案）。每個 check 是「絕對路徑的執行檔＋參數陣列」，不經 shell；結果只看 exit code 與 runner 自己的觀察（逾時、取消、執行期間 HEAD 被改）。Windows 上的 `npm` 是 `npm.cmd`，會被拒絕，請改寫成 `node.exe` 加 `npm-cli.js`。從 `v0.1.0-alpha.2` 起可以在「設定 → 檢查」編輯；`cwd` 與 `extra_env` 仍要在這個檔案裡改。檢查失敗而退回給 agent 時，會附上這次執行的指令與 `cwd`（先遮蔽），也就是會送到 agent 的模型供應商；遮蔽只是盡力而為，**不要把機密寫進 `args` 或 `cwd`**。

The controlled check runner (P6-1, issue #10) runs only the checks **you** configured. Agent output such as "all tests passed" is never a check result (UX-67).

## Where the file lives

`checks.json` sits in AgentDock's app data directory, next to `adapters.json`. It is never read from a repository or a worktree: the agent can change any file there, so a config in the worktree would let the agent decide what runs (ADR-0002 APR-9). A missing file means "no checks". A file with any invalid entry is rejected **as a whole**; nothing from it is used, and the error names the project and the entry's position, never the file content.

## Format

```json
{
  "version": 1,
  "projects": {
    "prj_01JD0000000000000000000000": [
      {
        "name": "unit tests",
        "program": "/home/you/.cargo/bin/cargo",
        "args": ["test", "--workspace"],
        "timeout_secs": 1200,
        "extra_env": [["CI", "1"]]
      },
      {
        "name": "web tests",
        "program": "/usr/bin/node",
        "args": ["/usr/lib/node_modules/npm/bin/npm-cli.js", "test"],
        "cwd": "web",
        "platforms": ["linux", "macos"]
      }
    ]
  }
}
```

| Field | Rules |
| --- | --- |
| `version` | Must be `1`. |
| `projects` | Key: the project id (`prj_` + 26 characters). At most 16 checks per project. |
| `name` | 1 to 256 characters, no control characters, unique within the project. |
| `program` | **Absolute** path of a real executable. The file does not expand `~` or environment variables. On Windows `.cmd`, `.bat` and `.ps1` are rejected. |
| `args` | At most 64 items, each at most 4096 characters, no NUL. Passed as an argument vector, never through a shell: quotes, `&&`, `;` or `|` are plain text. |
| `cwd` | Optional, default `"."`. Relative to the task's worktree root, `/` separators, no `..`, not absolute. A symlink or junction that leads out of the worktree is refused when the check runs. |
| `timeout_secs` | Optional, 1 to 3600, default 900. |
| `extra_env` | Optional list of `[name, value]` pairs for **non-secret** variables. Names must match `^[A-Z_][A-Z0-9_]{0,63}$`. Refused: `PATH`, `PATHEXT`, `COMSPEC`, `NODE_OPTIONS`, `LD_PRELOAD`, `LD_LIBRARY_PATH`, `DYLD_INSERT_LIBRARIES`, every `GIT_*` name, `GH_HOST`, `GH_REPO`, `GH_TOKEN`, `GH_CONFIG_DIR`, `GH_ENTERPRISE_HOST`, `GITHUB_TOKEN`, and any name containing `TOKEN`, `SECRET`, `PASSWORD` or `API_KEY`. |
| `platforms` | Optional: 1 to 3 of `"linux"`, `"windows"`, `"macos"`, no repeats. On another platform the check is not run (and is listed as such). |

## What the check sees

- Its environment starts empty. Only the basic host variables of the process allow-list (`PATH`, `HOME`/`USERPROFILE`, `TEMP`, `SystemRoot`, ...), your `extra_env` and `NO_COLOR=1` are passed. **No credential variables** are forwarded, so a check cannot use your GitHub or model API tokens.
- stdin is closed immediately; a test that waits for input ends instead of hanging.
- The whole process tree runs in a Job Object (Windows) or its own process group (Linux/macOS) and is killed when the check ends, also after a normal exit, so leftover watchers and dev servers do not keep ports or file locks.
- The last 1 MiB of stdout and the last 64 KiB of stderr are kept and redacted before they are stored.

## Results

| Result | When |
| --- | --- |
| passed | exit code 0 |
| failed | any other exit code |
| errored | the program could not start, the run timed out, the process ended without an exit code, HEAD changed during the run (someone committed, so the result belongs to no single commit), the cwd is outside the worktree, or HEAD could not be read |
| cancelled | you cancelled it |

`errored` does not mean the code is wrong; the UI shows it as BLOCKED, not FAIL.

## What a failed check sends to the agent

When AgentDock sends a task back to the agent because checks failed, the message has, for each failed check: its name, its exit code, the command and the `cwd` of that run, and the end of its log. The command and `cwd` are the ones recorded when the run started, not what `checks.json` says now. They are there because the agent cannot find them in the repository.

- The command is shown as a JSON array on one line, without a shell. Hidden characters are removed, secrets are redacted, and each of the two lines is cut after 4096 characters, so the shown command may differ from the one that ran. After a header name such as `--authorization` or `cookie` the rest of the line is redacted.
- `extra_env`, the timeout and the environment allow-list are not sent. What the agent gets when it runs the command itself can differ, and is never a check result.
- **Do not put a secret in `args` or `cwd`.** What is sent to the agent goes to its model provider, and redaction is best effort: it knows common token formats and the credentials in AgentDock's own environment, not a value such as `--password hunter2`.

A CI check has no recorded command, so a task sent back from CI names only the checks and their links.

## Finding the absolute path

Linux / macOS:

```bash
command -v cargo   # e.g. /home/you/.cargo/bin/cargo
command -v node    # e.g. /usr/bin/node
command -v npm     # a script with a shebang is fine, e.g. /usr/bin/npm
```

Windows (PowerShell):

```powershell
(Get-Command cargo).Source   # e.g. C:\Users\you\.cargo\bin\cargo.exe
(Get-Command node).Source    # e.g. C:\Program Files\nodejs\node.exe
```

## `npm` on Windows

`npm` on Windows is `npm.cmd`, a batch shim. Shims need `cmd.exe`, whose argument parsing is an injection risk, so they are refused. Start Node directly with npm's own script:

```json
{
  "name": "npm test",
  "program": "C:\\Program Files\\nodejs\\node.exe",
  "args": ["C:\\Program Files\\nodejs\\node_modules\\npm\\bin\\npm-cli.js", "test"]
}
```

`npm test` itself still runs the `test` script of the worktree's `package.json` through npm's script shell. That is the project's own test command, which an agent can change like any other file in the worktree: AgentDock guarantees that **your** configured command runs and how its result is read, not what the project's scripts do.

`cargo` on Windows is a real executable; write the expanded path of `%USERPROFILE%\.cargo\bin\cargo.exe`.
