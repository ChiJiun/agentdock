// node --test scripts/
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readdirSync, readFileSync, statSync } from 'node:fs';
import { join, dirname, relative } from 'node:path';
import { fileURLToPath } from 'node:url';
import { spawnSync } from 'node:child_process';

import { classify, areasForPath, DOCS_READ_BY_RUST } from './ci-changes.mjs';

const SCRIPT = join(dirname(fileURLToPath(import.meta.url)), 'ci-changes.mjs');
const REPO_ROOT = join(dirname(fileURLToPath(import.meta.url)), '..');

const on = (s) => Object.fromEntries(['frontend', 'rust', 'deny'].map((a) => [a, s.includes(a)]));
const pr = (...files) => classify('pull_request', files);

test('docs-only and markdown-only changes skip every job', () => {
  assert.deepEqual(pr('docs/tasks/P8-3-orchestrator-local-phases.md', 'README.md'), on([]));
  assert.deepEqual(pr('crates/agentdock-acp/README.md', 'src-tauri/NOTES.md'), on([]));
  assert.deepEqual(pr('docs/tasks/lint_packets.py'), on([]));
});

test('contract files and docs read by tests run the jobs that read them', () => {
  assert.deepEqual(pr('docs/contracts/schema/agentdock.schema.json'), on(['frontend', 'rust']));
  assert.deepEqual(pr('docs/contracts/fixtures/01-happy-path-pr.jsonl'), on(['frontend', 'rust']));
  assert.deepEqual(pr('docs/contracts/README.md'), on(['frontend', 'rust']));
  assert.deepEqual(pr('docs/tasks/P5-1-git-cli-wrapper.md'), on(['rust']));
});

test('frontend-only changes run only the frontend check', () => {
  assert.deepEqual(pr('src/components/ApprovalCard.tsx'), on(['frontend']));
  assert.deepEqual(pr('package-lock.json', 'vite.config.ts', 'tsconfig.json', 'index.html'), on(['frontend']));
  assert.deepEqual(pr('tsconfig.node.json'), on(['frontend']));
});

test('rust changes run rust; src-tauri also runs the frontend check', () => {
  assert.deepEqual(pr('crates/agentdock-policy/src/fs_guard.rs'), on(['rust']));
  assert.deepEqual(pr('src-tauri/src/commands/trust.rs'), on(['frontend', 'rust']));
  assert.deepEqual(pr('src-tauri/tests/fixtures/ipc/trust_view.json'), on(['frontend', 'rust']));
  assert.deepEqual(pr('rust-toolchain.toml'), on(['rust']));
  assert.deepEqual(pr('clippy.toml'), on(['rust']));
});

test('dependency files also run cargo-deny', () => {
  assert.deepEqual(pr('Cargo.lock'), on(['rust', 'deny']));
  assert.deepEqual(pr('Cargo.toml'), on(['rust', 'deny']));
  assert.deepEqual(pr('deny.toml'), on(['rust', 'deny']));
  assert.deepEqual(pr('crates/agentdock-acp/Cargo.toml'), on(['rust', 'deny']));
  assert.deepEqual(pr('src-tauri/Cargo.toml'), on(['frontend', 'rust', 'deny']));
});

test('unknown paths, CI files and scripts run everything', () => {
  for (const f of ['.github/workflows/rust.yml', 'scripts/ci-changes.mjs', 'examples/language-profiles/zh-TW.json',
    'prototypes/x.html', '.gitignore', 'crates', 'docsx/a.txt', 'srcx/a.ts']) {
    assert.deepEqual(pr(f), on(['frontend', 'rust', 'deny']), f);
  }
});

test('one file needing a job is enough to run it', () => {
  assert.deepEqual(pr('docs/a.md', 'crates/agentdock-core/src/lib.rs', 'src/App.tsx'), on(['frontend', 'rust']));
});

test('events other than pull_request fail safe', () => {
  assert.deepEqual(classify('push', ['docs/a.md']), on(['frontend', 'rust', 'deny']));
  assert.deepEqual(classify('workflow_dispatch', []), on(['frontend', 'rust', 'deny']));
  assert.deepEqual(classify('', ['docs/a.md']), on(['frontend', 'rust', 'deny']));
  assert.deepEqual(classify('pull_request', []), on(['frontend', 'rust', 'deny']));
  assert.deepEqual(classify('pull_request', ['', '  ']), on(['frontend', 'rust', 'deny']));
  assert.deepEqual(classify('schedule', ['crates/a.rs']), on(['deny']));
});

test('backslash paths are normalised', () => {
  assert.deepEqual(areasForPath('docs\\contracts\\transitions.json'), ['frontend', 'rust']);
});

function walk(dir, out = []) {
  for (const name of readdirSync(dir)) {
    if (name === 'node_modules' || name === 'target' || name === 'dist') continue;
    const p = join(dir, name);
    if (statSync(p).isDirectory()) walk(p, out);
    else if (/\.(rs|ts|tsx)$/.test(name)) out.push(p);
  }
  return out;
}

// Guardrail: a new test that reads a file under docs/ must make that file run the job that
// reads it. Literal paths are checked directly; a `.join("docs")` chain must be listed in
// DOCS_READ_BY_RUST and named in KNOWN_JOIN_SITES.
const KNOWN_JOIN_SITES = { 'crates/agentdock-integrations/src/git.rs': 'docs/tasks/P5-1-git-cli-wrapper.md' };

test('every docs file read by code or tests runs the job that reads it', () => {
  const problems = [];
  for (const root of ['crates', 'src-tauri', 'src']) {
    for (const file of walk(join(REPO_ROOT, root))) {
      const rel = relative(REPO_ROOT, file).replace(/\\/g, '/');
      const area = rel.startsWith('src/') ? 'frontend' : 'rust';
      const text = readFileSync(file, 'utf8');
      for (const m of text.matchAll(/(?:\.\.\/)+(docs\/[\w\-./]+)/g)) {
        const target = /\.[a-z]+$/.test(m[1]) ? m[1] : `${m[1].replace(/\/$/, '')}/_`;
        if (!areasForPath(target).includes(area)) problems.push(`${rel} reads ${m[1]}`);
      }
      if (/join\("docs"\)/.test(text) && !/\.join\("docs"\)\s*\.join\("d1"\)/.test(text)) {
        const known = KNOWN_JOIN_SITES[rel];
        if (!known || !DOCS_READ_BY_RUST.includes(known)) problems.push(`${rel} joins "docs"`);
      }
    }
  }
  assert.deepEqual(problems, []);
});

test('the CLI writes job outputs', () => {
  const r = spawnSync(process.execPath, [SCRIPT], {
    input: 'docs/a.md\nsrc/App.tsx\n',
    env: { ...process.env, GITHUB_EVENT_NAME: 'pull_request', GITHUB_OUTPUT: '' },
    encoding: 'utf8',
  });
  assert.equal(r.status, 0, r.stderr);
  assert.match(r.stdout, /^frontend=true$/m);
  assert.match(r.stdout, /^rust=false$/m);
  assert.match(r.stdout, /^deny=false$/m);
});
