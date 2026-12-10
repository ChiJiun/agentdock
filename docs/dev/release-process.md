# Release process (owner only)

> **繁中摘要**：alpha release 的擁有者步驟：改版本、開 PR、合併、打 tag、等 workflow 產生**草稿** release、下載並驗證 checksum、在乾淨的使用者帳號安裝測試、補完 release notes 後由擁有者自己發布。推 tag 與發布都只有擁有者能做；workflow 永遠只建立草稿 pre-release，不發布、不標成 latest。

The `Release` workflow (`.github/workflows/release.yml`, P9-1) builds the Windows NSIS installer and creates a **draft pre-release**. It never publishes and never marks a release as latest. Pushing a tag and publishing are owner actions; agents and CI do neither.

## What the workflow does

- Runs on a push of a tag matching `v[0-9]+.[0-9]+.[0-9]+-alpha.[0-9]+`, or on a manual `workflow_dispatch` (dry run).
- Both: checks that `package.json`, `Cargo.toml` (`[workspace.package]`, inherited by `src-tauri`) and `src-tauri/tauri.conf.json` agree (`node scripts/check-version.mjs`), builds `AgentDock_<version>_x64-setup.exe` with `npm run tauri build -- --bundles nsis`, installs it silently into a temp directory, launches the installed app in smoke mode (`AGENTDOCK_SMOKE_REPORT`, requires `ok: true`), uninstalls it and checks the directory is gone, then writes `SHA256SUMS.txt` and uploads both files as a workflow artifact (14 days).
- Tag push only: the tag must equal the version, then the `draft-release` job (which first requires the tagged commit to be an ancestor of `origin/main`,; it is the only job with `contents: write`) creates a draft pre-release with the installer, `SHA256SUMS.txt` and the notes (`docs/release/v0.1.0-alpha.md` plus a generated "Build provenance" section).
- Dry run: no release is created, even if dispatched on a tag ref. Download the artifact from the run page to inspect it.

## Steps

1. **Bump the version** to the release version, for example `0.1.0-alpha.1`, in three places: `package.json` `version`, `Cargo.toml` `[workspace.package] version` (`src-tauri` inherits it with `version.workspace = true`) and `src-tauri/tauri.conf.json` `version`. Refresh `package-lock.json` and `Cargo.lock` if they change. Check: `node scripts/check-version.mjs v0.1.0-alpha.1`.
2. **Fill in the release notes** `docs/release/v0.1.0-alpha.md` (what works with evidence, requirements) and re-read `docs/release/known-limitations.md`. Do not claim a feature that was not verified for this build.
3. **Open a PR**, get it reviewed, let CI pass, merge (by the project's normal rules).
4. **Dry run (required before the first tag)**: after the PR is merged, run the workflow by hand on `main` (Actions, Release, Run workflow). GitHub only lets you dispatch a workflow that already exists on the default branch ([docs](https://docs.github.com/en/actions/how-tos/manage-workflow-runs/manually-run-a-workflow)), so this cannot be done before the merge. Do not push the first tag until this run is green and its artifact has the installer and `SHA256SUMS.txt`. The smoke step has never run on a real runner before this.
5. **Tag the merge commit** (annotated tag) and push it:

   ```sh
   git tag -a v0.1.0-alpha.1 <merge commit sha> -m "AgentDock v0.1.0-alpha.1"
   git push origin v0.1.0-alpha.1
   ```

   A wrong tag cannot be fixed by re-pushing it; delete the draft release and the tag, then bump to the next `-alpha.<n>`.
6. **Wait for the workflow** and open the draft release (Releases, Drafts). It must be marked pre-release and not latest.
7. **Verify the checksum** of the downloaded installer:

   ```powershell
   Get-FileHash .\AgentDock_0.1.0-alpha.1_x64-setup.exe -Algorithm SHA256
   ```

   The hash must equal the line in `SHA256SUMS.txt` (the file uses lowercase hex).
8. **Install on a clean Windows user account**: expect the SmartScreen warning (the installer is unsigned), start the app, close and reopen it, uninstall, and check that the data folder (`%LOCALAPPDATA%\dev.agentdock.desktop`, P1-4) is kept.
9. **Complete the draft notes** (replace every `<...>` placeholder, link evidence for each gate) and **publish by hand** in the GitHub UI. Do not tick "Set as the latest release".

## Failure notes

- Version check failure: the message names the file that differs or the tag format problem. Fix the version in the PR and use a new tag; do not move a tag.
- Smoke failure: read the `Installer smoke` step log. The install directory is under the runner temp directory.
- The installer is not byte-reproducible. "Reproducible" here means rebuildable from the tagged commit with the pinned Rust toolchain (`rust-toolchain.toml`) and the lockfiles.

## Out of scope

Code signing, auto-update, MSI, other platforms, winget/Scoop. These are separate owner decisions.
