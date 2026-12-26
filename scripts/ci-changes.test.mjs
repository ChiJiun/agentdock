// node --test scripts/
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readdirSync, readFileSync, statSync, mkdtempSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join, dirname, relative } from 'node:path';
import { fileURLToPath } from 'node:url';
import { spawnSync } from 'node:child_process';

import { classify, areasForPath, DOCS_READ_BY_RUST } from './ci-changes.mjs';

const SCRIPT = join(dirname(fileURLToPath(import.meta.url)), 'ci-changes.mjs');
const REPO_ROOT = join(dirname(fileURLToPath(import.meta.url)), '..');

const ALL = ['frontend', 'rust', 'deny', 'packets'];
const on = (s) => Object.fromEntries(ALL.map((a) => [a, s.includes(a)]));
const pr = (...files) => classify('pull_request', files);

test('docs-only and root markdown changes skip every job', () => {
  assert.deepEqual(pr('docs/decisions/0004-rust-primary-backend.md', 'README.md', 'AGENTS.md'), on([]));
  assert.deepEqual(pr('docs/tasksx/a.md', 'docs/README.md'), on([]));
});

test('task packet changes run only the packet lint', () => {
  assert.deepEqual(pr('docs/tasks/P8-3-orchestrator-local-phases.md', 'README.md'), on(['packets']));
  assert.deepEqual(pr('docs/tasks/lint_packets.py'), on(['packets']));
  assert.deepEqual(pr('docs/tasks/README.md'), on(['packets']));
});

test('markdown inside a code area runs that area (it may be include_str!-ed or ?raw-imported)', () => {
  assert.deepEqual(pr('crates/agentdock-acp/README.md'), on(['rust']));
  assert.deepEqual(pr('src-tauri/NOTES.md'), on(['frontend', 'rust']));
  assert.deepEqual(pr('src/components/help.md'), on(['frontend']));
  assert.deepEqual(pr('examples/README.md'), on(ALL));
});

test('contract files and docs read by tests run the jobs that read them', () => {
  assert.deepEqual(pr('docs/contracts/schema/agentdock.schema.json'), on(['frontend', 'rust']));
  assert.deepEqual(pr('docs/contracts/fixtures/01-happy-path-pr.jsonl'), on(['frontend', 'rust']));
  assert.deepEqual(pr('docs/contracts/README.md'), on(['frontend', 'rust']));
  assert.deepEqual(pr('docs/tasks/P5-1-git-cli-wrapper.md'), on(['rust', 'packets']));
});

test('frontend-only changes run only the frontend check', () => {
  assert.deepEqual(pr('src/components/ApprovalCard.tsx'), on(['frontend']));
  assert.deepEqual(pr('vite.config.ts', 'tsconfig.json', 'index.html'), on(['frontend']));
  assert.deepEqual(pr('tsconfig.node.json'), on(['frontend']));
});

test('npm manifests also run the Rust jobs, which run npm ci and npm run build on Windows', () => {
  assert.deepEqual(pr('package-lock.json'), on(['frontend', 'rust']));
  assert.deepEqual(pr('package.json'), on(['frontend', 'rust']));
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
    assert.deepEqual(pr(f), on(ALL), f);
  }
});

test('one file needing a job is enough to run it', () => {
  assert.deepEqual(pr('docs/a.md', 'crates/agentdock-core/src/lib.rs', 'src/App.tsx'), on(['frontend', 'rust']));
});

test('events other than pull_request fail safe', () => {
  assert.deepEqual(classify('push', ['docs/a.md']), on(ALL));
  assert.deepEqual(classify('workflow_dispatch', []), on(ALL));
  assert.deepEqual(classify('', ['docs/a.md']), on(ALL));
  assert.deepEqual(classify('pull_request', []), on(ALL));
  assert.deepEqual(classify('pull_request', ['', '  ']), on(ALL));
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

// Guardrail: code or tests that read a file the classifier may skip (docs/**, root *.md) must make
// that file run the job that reads it. Literal `../docs/...` and `../X.md` paths are checked
// directly. Every other mention of a `docs` path segment (`join("docs")`, `"docs/`, `/docs"`)
// must be one of the reviewed lines below, keyed by file and trimmed line.
const KNOWN_DOCS_MENTIONS = {
  'crates/agentdock-integrations/src/git.rs': ['.join("docs")'],
  'crates/agentdock-policy/tests/classify_cases.rs': ['let deep = f.repo.join("docs").join("d1");'],
};
const KNOWN_DOCS_MENTION_TARGET = { 'crates/agentdock-integrations/src/git.rs': 'docs/tasks/P5-1-git-cli-wrapper.md' };

test('every docs file read by code or tests runs the job that reads it', () => {
  const problems = [];
  for (const root of ['crates', 'src-tauri', 'src']) {
    for (const file of walk(join(REPO_ROOT, root))) {
      const rel = relative(REPO_ROOT, file).replace(/\\/g, '/');
      const area = rel.startsWith('src/') ? 'frontend' : 'rust';
      const text = readFileSync(file, 'utf8');
      for (const m of text.matchAll(/(?:\.\.\/)+(docs\/[\w\-./]+|[\w\-.]+\.md)\b/g)) {
        const target = /\.[a-z]+$/.test(m[1]) ? m[1] : `${m[1].replace(/\/$/, '')}/_`;
        if (!areasForPath(target).includes(area)) problems.push(`${rel} reads ${m[1]}`);
      }
      for (const line of text.split(/\r?\n/)) {
        const t = line.trim();
        if (t.startsWith('//') || t.startsWith('*') || t.startsWith('/*')) continue;
        if (/(?:\.\.\/)+docs\//.test(t)) continue;
        if (!/join\(\s*"docs[\/"]|"docs\/|\/docs"|Path::new\(\s*"docs/.test(t)) continue;
        const known = KNOWN_DOCS_MENTIONS[rel] ?? [];
        if (!known.includes(t)) problems.push(`${rel}: ${t}`);
      }
      const target = KNOWN_DOCS_MENTION_TARGET[rel];
      if (target && !(areasForPath(target).includes(area) && DOCS_READ_BY_RUST.includes(target))) {
        problems.push(`${rel} reads ${target}`);
      }
    }
  }
  assert.deepEqual(problems, []);
});

test('the CLI writes every job output to GITHUB_OUTPUT', () => {
  const dir = mkdtempSync(join(tmpdir(), 'ci-changes-'));
  try {
    const out = join(dir, 'output');
    const r = spawnSync(process.execPath, [SCRIPT], {
      input: 'docs/a.md\nsrc/App.tsx\n',
      env: { ...process.env, GITHUB_EVENT_NAME: 'pull_request', GITHUB_OUTPUT: out },
      encoding: 'utf8',
    });
    assert.equal(r.status, 0, r.stderr);
    assert.equal(readFileSync(out, 'utf8'), 'frontend=true\nrust=false\ndeny=false\npackets=false\n');
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});
