# P9-4: In-app update check (the user's `gh` finds the newest alpha release; download, SHA-256 check, run the NSIS installer)

> **繁中摘要**：App 內「檢查更新」。擁有者 2026-12-16 決定**不用 Tauri 官方 updater**：它要簽章金鑰、要改 CI，而且私人 repo 加 draft release 時 App 拿不到檔案。改成呼叫使用者電腦上已登入的 `gh`：`gh release list` 找最新的 `vX.Y.Z-alpha.N` release（含 draft），用 semver 比較（alpha.2 < alpha.10 < 正式版），有新版就提示；使用者按「立即更新」並確認後，`gh release download` 下載 NSIS 安裝檔與 `SHA256SUMS.txt`，比對 SHA-256，一致才以 `/P /UPDATE /R /ARGS` 脫離式啟動安裝檔，然後 App 正常結束，安裝完成後由安裝檔重新開啟。Repo 固定為常數，前端不能傳 repo、路徑或程式；有進行中的 task 或 live session 時後端拒絕（`update_tasks_active`）。設定頁有「更新」區塊與「自動檢查更新」開關（預設開，啟動約 10 秒後檢查一次，之後每 24 小時），有新版時主畫面顯示可關閉的提示列。分兩個 PR：PR 1 後端與 IPC，PR 2 前端。模型等級：標準模型（安裝檔驗證與程序啟動屬安全邊界，review 用強模型）。

Issues: #51 | Gate (#51): G9 (installer checksum is verified before it runs) | Model tier: **standard model**, security review by the strongest model

Size (CONVENTIONS §0 rule 5): actual PR 1 after review round 1, counted with `git diff origin/main --numstat`: about 2,590 added lines, of which production code about 1,130 (integrations `update.rs` 579, desktop `update.rs` 334, request shapes and `Gh` about 60, env list 15, TS IPC and i18n 90, registration about 20), tests and test support about 1,340 (unit tests in both `update.rs`, `tests/update.rs`, fake-gh keys, fixture, TS test), this packet and indexes about 150. That is far over the ~400 lines of rule 5. It is not split further because the pieces that make a download-and-run command safe (tag rule, idle check twice, scope-checked download folder, hash check, second hash at launch, installer environment) have to be reviewed and tested together: an earlier cut would merge a command that runs a downloaded file without one of its checks. PR 2 (UI) is the separate slice; after three review rounds it is about 1,200 added lines against `main` (three-dot diff), of which tests about 800 (every protection of the confirm dialog, the startup read and the modal exclusion has a test that fails when it is removed). It is not split because the dialog's behaviour (focus, `inert`, Escape, the install flag, exclusion with the other modals) is one unit and a cut would hide whether the protections are complete. Decided 2026-12-16 (owner); designed by the coordinator.

Line numbers refer to main `80ba59f` (2026-12-16).

## 1. Goal and non-goals

Why not the Tauri updater (owner decision, 2026-12-16): `tauri-plugin-updater` verifies a signature, so it needs a signing key pair, a public key in `tauri.conf.json` and signing in `release.yml` (CI changes). It also downloads from a URL, and a draft release of a private repository gives the app nothing to download. The user's own `gh` is already signed in with access to that repository (P7-3 uses it for the PR phase).

Goals:

- **Repository is a constant** (`ChiJiun/agentdock`, `agentdock_integrations::update::RELEASE_OWNER` / `RELEASE_NAME`). No command argument names a repository, path or program.
- `update_check() -> UpdateStatus { current, latest?, tag?, available }`: `gh release list --repo github.com/ChiJiun/agentdock --limit 30 --json tagName,isDraft,isPrerelease,createdAt` (new closed `GhRequest::ReleaseList`), 30 s timeout. Only tags matching `^v\d+\.\d+\.\d+-alpha\.\d+$` count (the rule of `release.yml` and `scripts/check-version.mjs`), drafts included. Versions are compared by semver (a small hand-written comparison in `agentdock-integrations`, no new dependency, tested against the semver.org §11 chain): `alpha.2 < alpha.10 < release`. `current` is `app.package_info().version`.
- Error codes (stable strings, en and zh-TW text, `update.json` `error_codes`): `gh_not_found`, `gh_not_authenticated` (exit status 4 of `gh`, `gh help exit-codes`; stderr is never returned), `update_check_failed` (anything else), plus `update_download_failed`, `update_verify_failed`, `update_launch_failed`, `update_bad_tag`, `update_not_latest`, `update_tasks_active`, `update_in_progress`.
- `update_install(tag)`: (1) `tag` matches the rule, else `update_bad_tag`; (2) **refuse while any task is queued or in flight (`preparing` to `ci`) or any session is live** (`update_tasks_active`; `interrupted`, `failed`, `completed` and `cancelled` tasks without a live session do not block); (3) run the check again and require `tag` **equal** to the newest accepted tag and newer than the running version, else `update_not_latest`; (4) empty and create `<app data>/updates/<tag>/` (scope-checked), `gh release download <tag> --repo github.com/ChiJiun/agentdock --pattern AgentDock_*_x64-setup.exe --pattern SHA256SUMS.txt --dir <that folder>` (new closed `GhRequest::ReleaseDownload`, 300 s); (5) parse `SHA256SUMS.txt`, find the entry whose name equals the installer's file name, compute SHA-256 of the file (the `sha2` crate `agentdock-integrations` already has), compare; on a mismatch, a missing entry or a malformed file delete the installer and answer `update_verify_failed`; (6) check the task rule again (a task may have started during the download); (7) start the installer **detached, no shell**, with `/P /UPDATE /R /ARGS`, then `app.exit(0)`.
- Installer arguments, from source (tauri-cli 2.12.6 `installer.nsi`, https://github.com/tauri-apps/tauri/blob/tauri-cli-v2.12.6/crates/tauri-bundler/src/bundle/windows/nsis/installer.nsi): `/P` passive (progress bar, no questions; `.onInit` line 511), `/UPDATE` update mode (skips the reinstall page and WebView2 install; lines 521, 336, 606), `/R` restart the app after install, honoured **only** with `/P` or `/S` (`.onInstSuccess`, lines 788 to 800, which then reads `/ARGS` and runs `RunAsUser "$INSTDIR\<app>.exe" "$R0"`). `/ARGS` with no value is what `tauri-plugin-updater` sends (https://github.com/tauri-apps/plugins-workspace/blob/v2/plugins/updater/src/updater.rs `updater_parameters` and `config.rs` `nsis_args` / `nsis_restart_after_install_args` for `Passive`), so the app restarts with no extra arguments. The installer is `currentUser` mode (`tauri.conf.json`), so no elevation prompt is needed and `CreateProcess` is enough (the plugin uses `ShellExecuteW` to cover elevation).
- `update_settings_get` / `update_settings_set(update_auto_check)`: `<app data>/update-settings.json` `{"update_auto_check": true}`, default on; a missing or damaged file reads as the default.
- **PR 2 (UI)**: Settings → "Updates" section (current version, "Check for updates" with the three results, auto-check switch); automatic check about 10 s after start when the switch is on, then every 24 h, failures silent (logged only); a dismissible bar "AgentDock <version> is available" with an "Update" button on the main screen, dismissed per version for the rest of the run; "Update now" asks first (it downloads, verifies, closes AgentDock and installs), shows progress and disables the button, shows the `update_tasks_active` text.

Non-goals: code signing and Tauri's updater; MSI; silent (`/S`) updates; stable-channel (non-alpha) tags; downgrades; update of the agents; telemetry; a download progress bar (the call returns when AgentDock exits); installing without the owner clicking.

## 2. Prerequisites and parallel work

- Prerequisites: P7-3 (the `Gh` wrapper and its closed request enum, ADR-0002 PRL-10), P8-3a (`TaskService`, the task and session states the "idle" rule reads), P9-1 (the asset names and `SHA256SUMS.txt` format), P3-11 (`SettingsView`, PR 2), P8-5a (`DesktopWorkspace`, PR 2).
- Parallel: P8-7, P9-2b.
- Dependant: none.

## 3. Files

PR 1 (backend and IPC) new:

- `crates/agentdock-integrations/src/update.rs`, `crates/agentdock-integrations/tests/update.rs`
- `src-tauri/src/commands/update.rs`, `src-tauri/tests/fixtures/ipc/update.json`
- `src/ipc/update.ts`, `src/ipc/update.test.ts`
- `docs/tasks/P9-4-in-app-update-check.md` (this file)

PR 1 modified: `crates/agentdock-integrations/src/lib.rs`, `crates/agentdock-integrations/src/github/shapes.rs` (`ReleaseList`, `ReleaseDownload`), `crates/agentdock-integrations/src/github/mod.rs` (`Gh::request_with_status`), `crates/agentdock-integrations/src/bin/agentdock-test-fake-gh.rs` (`write_files`, a download stand-in; `copy_self`, which copies the fake itself as a stand-in installer so `launch_installer` can be run for real), `crates/agentdock-process/src/env.rs` (`is_retargeting_env_name`, the base list the installer environment builds on), `docs/tasks/CONVENTIONS.md` (§6 rule 5: the installer exception, owner decision 2026-12-16), `src-tauri/build.rs`, `src-tauri/capabilities/default.json`, `src-tauri/src/lib.rs`, `src-tauri/src/commands.rs`, `src-tauri/tests/command_registration.rs` (CONVENTIONS §0 rule 8), `src/i18n/messages.ts` (`update.error.*`), `docs/tasks/README.md`, `docs/tasks/ui-mount-map.md`.

PR 2 (UI) new: `src/components/UpdateSettings.tsx`, `src/components/UpdateSettings.test.tsx`, `src/components/UpdateBanner.tsx`, `src/components/UpdateBanner.test.tsx` (it also covers `src/hooks/useUpdateCheck.ts` with fake timers), `src/components/UpdateInstallDialog.tsx` (the shared confirm dialog and `updateErrorKey`), `src/hooks/useUpdateCheck.ts`, `src/hooks/useUpdateInstalling.ts` (shared "an install request is running" counter, one token per dialog that sent, so a dialog that unmounts idle cannot clear another's flag; it also tracks whether an update dialog is open). Modified: `src/components/SettingsView.tsx` and `SettingsView.test.tsx` (the "Updates" section; its section buttons and close button are disabled while installing), `src/ipc/update.test.ts` (the failure-copy test), `src/App.desktop.test.tsx` (the bar is mounted inside `main.main`), `src/DesktopApp.tsx` (mount the bar; the bar's Update waits while the New task, Add project or commit dialog is open, and New task, Add project and the commit dialog do not open while the update dialog is; Settings is not guarded because it cannot be reached under the update dialog's `inert`), `src/i18n/messages.ts`, `src/styles.css`, `docs/tasks/ui-mount-map.md`.

Search (CONVENTIONS §0 rule 6): `rg -n "GhRequest::" crates src-tauri` (a new variant: every `match` over `GhRequest` is in `shapes.rs`; no other hits on 2026-12-16), `rg -n "transcript_page" src-tauri/build.rs src-tauri/capabilities src-tauri/src/lib.rs src-tauri/tests/command_registration.rs` (the four places a command is registered).

Crate deps used: agentdock-process: thiserror; agentdock-integrations: agentdock-core, agentdock-policy, agentdock-process, serde, serde_json, sha2, thiserror, tokio; src-tauri: agentdock-integrations, agentdock-core, agentdock-store, serde, tauri

## 4. Public types and signatures

```rust
// crates/agentdock-integrations/src/update.rs
pub const RELEASE_OWNER: &str = "ChiJiun"; pub const RELEASE_NAME: &str = "agentdock";
pub const INSTALLER_ARGS: [&str; 4] = ["/P", "/UPDATE", "/R", "/ARGS"];
pub fn release_tag_version(tag: &str) -> Option<Semver>;          // ^v\d+\.\d+\.\d+-alpha\.\d+$ only
pub fn latest_release(list_json: &[u8]) -> Result<Option<(String, Semver)>, UpdateError>;
pub fn parse_sha256sums(text: &str) -> Option<Vec<(String, String)>>;
pub async fn check_for_update(data_dir: &Path, host: &Host<'_>, current: &Semver) -> Result<Option<String>, UpdateError>;
pub async fn prepare_installer(data_dir: &Path, host: &Host<'_>, current: &Semver, tag: &str) -> Result<VerifiedInstaller, PrepareError>;
pub fn installer_env(host_env: &[(String, String)]) -> Vec<(OsString, OsString)>;   // full environment minus retargeting names
pub fn launch_installer(installer: &VerifiedInstaller, host_env: &[(String, String)]) -> Result<(), UpdateError>;   // hashes again, then starts
// src-tauri/src/commands/update.rs (IPC-only, update.json)
pub struct UpdateStatus { pub current: String, pub latest: Option<String>, pub tag: Option<String>, pub available: bool }
pub struct UpdateSettings { pub update_auto_check: bool }
```

```ts
// src/ipc/update.ts
export const UPDATE_ERROR_CODES: readonly [...];   // = update.json error_codes
export function updateCheck(): Promise<UpdateStatus>;
export function updateInstall(tag: string): Promise<void>;   // resolves only if AgentDock did not exit
export function updateSettingsGet(): Promise<UpdateSettings>;
export function updateSettingsSet(updateAutoCheck: boolean): Promise<UpdateSettings>;
```

## 5. Implementation steps

1. Write the §6 tests.
2. `update.rs` (integrations): semver, tag rule, list parsing, sums parsing, hash check, download folder, `check_for_update`, `prepare_installer`, `launch_installer`.
3. `GhRequest::ReleaseList` / `ReleaseDownload` and `Gh::request_with_status`; `write_files` in the fake gh.
4. `commands/update.rs`: the four commands, the idle rule, the one-install-at-a-time guard, settings file; register them (rule 8); fixture, `src/ipc/update.ts`, messages.
5. PR 2: hook, settings section, bar, confirm dialog, `ui-mount-map.md`.

## 6. Tests to write first (security-relevant)

Rust, `update::tests` and `tests/update.rs` (fake `gh`): semver chain of semver.org §11 plus `alpha.2 < alpha.10 < release`; tag filter (leading zeros, `+build`, `-beta`, trailing space and newline, 60-digit numbers, `1.0.0` rejected); draft rows count; sums parsing (several lines, CRLF, `*name`, short hash, name with a path, malformed line, empty); hash match, mismatch, name mismatch, missing entry; known SHA-256 of `abc`; exit status 4 gives `gh_not_authenticated` and a stderr that holds a fake token never appears in the error; exit 1 and an unmatched fake rule give `update_check_failed`; no `gh` on PATH gives `gh_not_found`; argument vectors of `ReleaseList` and `ReleaseDownload` are exactly the ones in §1 (and a bad tag or a relative folder is `BadArgument`); `prepare_installer` refuses an older, a newer and a malformed tag, and a latest that is not newer than the running version, and downloads nothing then; a mismatching installer is deleted. Desktop `commands::update::tests`: the fixture equals `UPDATE_ERROR_CODES` and the serialized shapes; refused while starting; bad tag refused before anything else; **a queued task gives `update_tasks_active` before `gh` is looked up** (the same call without a task stops at `gh_not_found`, which proves the order); the idle rule for every task state and for live and closed sessions; settings default on, round trip, damaged file; one install at a time. `src/ipc/update.test.ts`: codes equal the fixture, every code has en and zh-TW text, shape guards, argument names.

**Mutations that must fail a test** (run by hand, each reverted afterwards; the PR 1 description has the table with the test that fails for each): reverse the comparison in `Semver::cmp`; make `verify_installer` return `true`; remove the first `ensure_idle`; remove the second `ensure_idle` (`a_task_started_during_the_download_stops_the_install`); make `installer_env` an allowlist (the keep tests fail), drop the removal step (the drop test fails), stop keeping `GH_CONFIG_DIR` (the keep test fails), stop removing the two enterprise tokens (the drop test fails); drop the second hash in `launch_installer`; accept two `SHA256SUMS.txt` entries for one name; remove the `is_plain_dir` check of `updates/` or of a tag folder (the two junction tests); remove the `in_scope` check before `remove_dir_all` of a tag folder (`updates_swapped_for_a_junction_after_listing_does_not_delete_outside`); remove the `in_scope` check of `updates/` before it is listed (`updates_swapped_for_a_junction_after_the_plain_check_is_refused`); skip an entry in `update_errors!` when `ALL` is generated, or add a variant without updating the expected list (`all_lists_exactly_the_known_errors_with_distinct_codes`). PR 2 adds its own list.

## 7. Acceptance commands and expected results

```bash
cargo fmt --all -- --check
cargo clippy -p agentdock-integrations -p agentdock-desktop --all-targets -- -D warnings
cargo test -p agentdock-integrations --test update
cargo test -p agentdock-integrations --lib update::
cargo test -p agentdock-integrations --lib github::shapes
cargo test -p agentdock-desktop --lib update
cargo test -p agentdock-desktop --test command_registration
npm run typecheck && npx vitest run --testTimeout=40000 && npm run build
python -B -I docs/tasks/lint_packets.py --base origin/main    # 0 violations
```

Manual, real `gh` (owner machine, read-only): `update_check` against the real repository with the owner's `0.1.0-alpha.0` installed answers "up to date". **Never run `update_install` for the real installer in the acceptance run.** Windows-only (CI `windows-latest`): the Windows `launch_installer` flags; no test starts a real installer.

## 8. Spec references and porting sources

- ADR-0002 PRL-10 (closed `gh` shapes), CONVENTIONS §0 rule 8 and 10, §6 invariants 5 and 6, §7 (no shell, `CREATE_NO_WINDOW`).
- The tauri-cli 2.12.6 `installer.nsi` and `tauri-plugin-updater` sources named in §1 (read, not copied: only the argument set is used).
- `scripts/check-version.mjs` line 19 and `.github/workflows/release.yml` (tag rule, asset names, `SHA256SUMS.txt` format).

## 9. Dependencies

None new. `sha2` is already used by `agentdock-integrations` and `agentdock-core` (same version in `Cargo.lock`).

## 10. Model tier

Standard model for the code; the strongest model reviews the installer start and the idle rule.

## 11. Common mistakes and pitfalls

- Trusting the `tag` the UI passes: `update_install` re-runs the check and compares.
- Returning or logging `gh` stderr (it can hold tokens and paths): only exit status 4 is read.
- Starting the installer when the hash line is missing or the sums file is malformed: that is a failure, not "skip".
- Passing `/R` without `/P` (the installer then ignores it and the app does not come back).
- Running `gh` through `cmd.exe` or a `.cmd` shim (`Gh::discover` accepts only `gh.exe` on Windows).
- Counting `interrupted` tasks as active: the user is told to pause, and a paused task is `interrupted`.
- **Installer environment (owner decision 2026-12-16: "installer exception: inherit the full environment")**. The installer is not an agent; it is AgentDock's own continuation, and NSIS `/R` relaunches the app from the installer (`.onInstSuccess` in `installer.nsi` calls `RunAsUser`; `nsis_tauri_utils` goes through `ShellExecuteW` when the installer is not elevated), so the restarted AgentDock gets the installer's environment. The goal is that the restarted app is the same as a normal start: the P3-2 allowlist would have dropped API keys, proxy settings, `GH_TOKEN` and `GH_CONFIG_DIR` (which AgentDock itself hands to `gh`, see `GH_EXTRA_ENV`, so without it the restarted app cannot find the user's `gh` login). `installer_env` passes the whole host environment and removes only the names that point Git or `gh` at another repository or host: `GIT_*`, `GH_HOST`, `GH_REPO`, `GH_ENTERPRISE_HOST`, `GH_ENTERPRISE_TOKEN`, `GITHUB_ENTERPRISE_TOKEN` (any case), the same set as `gh_env`'s `BLOCKED_ENV` plus `GIT_*` and `GH_ENTERPRISE_HOST`. Not one shared list: `child_env` uses the base `is_retargeting_env_name` (which also contains `GH_CONFIG_DIR` and not the two enterprise tokens); the installer takes that base, leaves `GH_CONFIG_DIR` out and adds the two tokens, in `installer_drops`. `child_env` behaviour is unchanged. **The exception covers this one process.** Agents, checks, git and `gh` keep the allowlist.
- Time of check to time of use: the installer is hashed after the download and **hashed again immediately before it is started** (`VerifiedInstaller` carries the first hash; `launch_installer` refuses and deletes on a difference). Chosen over holding a read-share-only handle until the spawn because `CreateProcess` needs to open the file itself. Residual risk: a process running as the same user can still replace the file in the microseconds between the second hash and `CreateProcessW`; that process could already write to the user's own files and to the install folder, so this does not widen what it can do.
- Race window after the second idle check: a task started between that check and `app.exit(0)` is not blocked. Not closed on purpose: blocking `task_create`, `task_prompt`, `task_resume`, `task_retry` and the automatic resume paths on a global "updating" flag touches the orchestrator in many places for a window of a few milliseconds, and exiting AgentDock already makes a running task `interrupted` on the next start (it is resumable). Accepted; revisit if the window ever gets longer (for example a confirmation step between the check and the start).
- Deleting inside `updates/`: create `updates/` first and check that it is a plain directory (not a symlink or junction). `is_plain_dir` looks only at the last path segment, so it does not notice `updates/` being swapped for a junction afterwards; the scope check (`PathIntent::Delete`, which resolves the whole path) therefore runs again on `updates/` right before it is listed and on every old tag folder right before `remove_dir_all`, as CONVENTIONS §6 rule 4 and `path_scope.rs` ask. Only folders directly inside `updates/` whose names are accepted tags are removed; a junction named like a tag is refused, never followed. The Windows tests put junction targets **inside** the data directory where they test the plain-directory check, and swap the path through a test hook (`prepare_download_dir_with`) where they test the scope check. **Accepted residual risk** (like the installer TOCTOU above): between a check and the removal right after it, a process of the same user can still swap the path. Closing that completely needs handle-based deletion (open the directory, delete relative to the handle). That process can already write the user's own files, so this does not widen what it can do.
- Starting the installer from a path the user can influence: the folder is `<app data>/updates/<tag>/` and the tag passed the rule.

## 12. Reviewer checklist

- [ ] Can any frontend value reach a repository name, a path or a program? (Only `tag`, and only after the rule and the equality check.)
- [ ] Is the installer started only after the hash of the very file that is started equals the sums entry of its own name?
- [ ] Can the check order be changed so the idle rule runs after a download or after the installer starts? (It runs before the download and again before the start.)
- [ ] Is `gh` stderr dropped everywhere, in errors, logs and IPC?
- [ ] Do the installer arguments match the `installer.nsi` lines named in §1?
- [ ] Is the full-environment exception limited to `installer_env` (no other child process uses it)? Its removal list is `installer_drops`: the base list of `is_retargeting_env_name` without `GH_CONFIG_DIR`, plus `GH_ENTERPRISE_TOKEN` and `GITHUB_ENTERPRISE_TOKEN`; it is not the same list as `child_env` uses.
- [ ] Does every mutation in §6 fail a test?
