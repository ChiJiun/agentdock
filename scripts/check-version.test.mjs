// node --test scripts/
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { mkdtempSync, mkdirSync, writeFileSync, readFileSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join, dirname } from 'node:path';
import { fileURLToPath } from 'node:url';
import { spawnSync } from 'node:child_process';

import { readVersions, checkVersions } from './check-version.mjs';

const SCRIPT = join(dirname(fileURLToPath(import.meta.url)), 'check-version.mjs');
const REPO_ROOT = join(dirname(fileURLToPath(import.meta.url)), '..');

// Builds a fixture tree. `cargo` is the body of the `[package]` version line(s) in
// src-tauri/Cargo.toml; `skip` omits one of the files.
function fixture({
  pkg = '0.1.0-alpha.1',
  cargo = 'version = "0.1.0-alpha.1"',
  conf = '0.1.0-alpha.1',
  workspaceVersion = '0.1.0-alpha.1',
  skip = null,
} = {}) {
  const root = mkdtempSync(join(tmpdir(), 'check-version-'));
  mkdirSync(join(root, 'src-tauri'));
  if (skip !== 'package.json') {
    writeFileSync(join(root, 'package.json'), JSON.stringify({ name: 'x', version: pkg }));
  }
  if (skip !== 'src-tauri/tauri.conf.json') {
    writeFileSync(join(root, 'src-tauri', 'tauri.conf.json'), JSON.stringify({ version: conf }));
  }
  if (skip !== 'src-tauri/Cargo.toml') {
    writeFileSync(
      join(root, 'src-tauri', 'Cargo.toml'),
      [
        '[package]',
        'name = "agentdock-desktop"',
        'edition.workspace = true',
        cargo,
        '',
        '[dependencies]',
        'serde = { version = "1.0.0" }',
        '',
        '[dependencies.other]',
        'version = "0.1.0-alpha.1"',
        '',
      ].join('\n'),
    );
  }
  writeFileSync(
    join(root, 'Cargo.toml'),
    [
      '[workspace]',
      'members = ["src-tauri"]',
      '',
      '[workspace.package]',
      'edition = "2021"',
      `version = "${workspaceVersion}"`,
      '',
    ].join('\n'),
  );
  return root;
}

function check(opts, tag) {
  const root = fixture(opts);
  try {
    return checkVersions(readVersions(root), tag);
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
}

test('all_equal_ok', () => {
  const r = check({}, 'v0.1.0-alpha.1');
  assert.deepEqual(r, { ok: true, problems: [] });
});

test('tag_mismatch', () => {
  const r = check({}, 'v0.1.0-alpha.2');
  assert.equal(r.ok, false);
  assert.match(r.problems.join('\n'), /v0\.1\.0-alpha\.2/);
});

test('tag_wrong_format_is_rejected_even_if_version_matches', () => {
  const r = check({ pkg: '1.2.3', cargo: 'version = "1.2.3"', conf: '1.2.3' }, 'v1.2.3');
  assert.equal(r.ok, false);
  assert.match(r.problems.join('\n'), /alpha/);
});

test('tag_without_leading_v_is_rejected', () => {
  const r = check({}, '0.1.0-alpha.1');
  assert.equal(r.ok, false);
  assert.match(r.problems.join('\n'), /0\.1\.0-alpha\.1/);
});

test('cargo_differs', () => {
  const r = check({ cargo: 'version = "0.1.0"' });
  assert.equal(r.ok, false);
  assert.match(r.problems.join('\n'), /src-tauri\/Cargo\.toml/);
});

test('package_json_differs', () => {
  const r = check({ pkg: '0.1.0' });
  assert.equal(r.ok, false);
  assert.match(r.problems.join('\n'), /package\.json/);
});

test('tauri_conf_differs', () => {
  const r = check({ conf: '0.1.0' });
  assert.equal(r.ok, false);
  assert.match(r.problems.join('\n'), /tauri\.conf\.json/);
});

test('workspace_version_ignored', () => {
  // The crate pins its own version; the [workspace.package] version in the root manifest
  // (and any other table) must not be used for it.
  const r = check({ cargo: 'version = "0.1.0-alpha.1"', workspaceVersion: '9.9.9' });
  assert.deepEqual(r, { ok: true, problems: [] });
});

test('workspace_inherited_version_resolves_from_root', () => {
  const ok = check({ cargo: 'version.workspace = true' });
  assert.deepEqual(ok, { ok: true, problems: [] });
  const inline = check({ cargo: 'version = { workspace = true }' });
  assert.deepEqual(inline, { ok: true, problems: [] });
});

test('workspace_inherited_version_mismatch_is_reported', () => {
  const r = check({ cargo: 'version.workspace = true', workspaceVersion: '0.1.0' });
  assert.equal(r.ok, false);
  assert.match(r.problems.join('\n'), /Cargo\.toml/);
});

test('version_in_other_table_is_not_the_package_version', () => {
  // No version in [package]; a `version` key in [dependencies] must not be picked up.
  const r = check({ cargo: '' });
  assert.equal(r.ok, false);
  assert.match(r.problems.join('\n'), /src-tauri\/Cargo\.toml/);
});

test('missing_file', () => {
  const r = check({ skip: 'src-tauri/tauri.conf.json' });
  assert.equal(r.ok, false);
  assert.match(r.problems.join('\n'), /tauri\.conf\.json/);
  assert.match(r.problems.join('\n'), /(missing|cannot read|not found)/i);
});

test('missing_cargo_toml', () => {
  const r = check({ skip: 'src-tauri/Cargo.toml' });
  assert.equal(r.ok, false);
  assert.match(r.problems.join('\n'), /src-tauri\/Cargo\.toml/);
});

test('no_tag_argument', () => {
  const r = check({});
  assert.deepEqual(r, { ok: true, problems: [] });
});

test('cli_exit_codes', () => {
  const run = (root, ...args) =>
    spawnSync(process.execPath, [SCRIPT, ...args], {
      encoding: 'utf8',
      env: { ...process.env, AGENTDOCK_ROOT: root },
    });
  const good = fixture();
  const bad = fixture({ conf: '0.1.0' });
  try {
    assert.equal(run(good).status, 0);
    assert.equal(run(good, 'v0.1.0-alpha.1').status, 0);
    assert.equal(run(good, 'v0.1.0-alpha.2').status, 1);
    const r = run(bad);
    assert.equal(r.status, 1);
    assert.match(r.stderr, /tauri\.conf\.json/);
  } finally {
    rmSync(good, { recursive: true, force: true });
    rmSync(bad, { recursive: true, force: true });
  }
});

test('crlf_files_are_parsed', () => {
  // A checkout with core.autocrlf=true has CRLF in every file.
  const toCrlf = (file) => writeFileSync(file, readFileSync(file, 'utf8').replace(/\r?\n/g, '\r\n'));
  const root = fixture({ cargo: 'version.workspace = true' });
  try {
    for (const f of ['package.json', 'Cargo.toml', 'src-tauri/Cargo.toml', 'src-tauri/tauri.conf.json']) {
      toCrlf(join(root, f));
    }
    assert.deepEqual(checkVersions(readVersions(root), 'v0.1.0-alpha.1'), { ok: true, problems: [] });
    writeFileSync(join(root, 'src-tauri', 'Cargo.toml'), '[package]\r\nname = "x"\r\nversion = "0.1.0"\r\n');
    const r = checkVersions(readVersions(root));
    assert.equal(r.ok, false);
    assert.match(r.problems.join('\n'), /src-tauri\/Cargo\.toml/);
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
});

test('current_tree_is_consistent', () => {
  const r = checkVersions(readVersions(REPO_ROOT));
  assert.deepEqual(r, { ok: true, problems: [] });
});
