// Static guards for .github/workflows/release.yml (P9-1). No YAML parser (no dependencies), so
// these are text checks; actionlint and a real run are the other layers.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { join, dirname } from 'node:path';
import { fileURLToPath } from 'node:url';

const ROOT = join(dirname(fileURLToPath(import.meta.url)), '..');
const WORKFLOW = join(ROOT, '.github', 'workflows', 'release.yml');

// Normalised to LF so the checks and mutations behave the same in a CRLF checkout
// (core.autocrlf=true on Windows).
const toLf = (text) => text.replace(/\r\n/g, '\n');
const readWorkflow = () => toLf(readFileSync(WORKFLOW, 'utf8'));

// Text with comments removed (whole-line and trailing), so a comment cannot satisfy or trip a check.
export function stripComments(text) {
  return text
    .split(/\r?\n/)
    .filter((l) => !/^\s*#/.test(l))
    .map((l) => l.replace(/\s+#.*$/, ''))
    .join('\n');
}

export function guardProblems(text) {
  const t = stripComments(toLf(text));
  const problems = [];

  // Trigger allow-list: `on:` in block form with only `push` (only `tags` inside) and
  // `workflow_dispatch`. Flow forms (`on: [push, pull_request]`) are rejected.
  const onMatch = /^on:(.*)\n((?:[ \t]+.*\n|\n)*)/m.exec(`${t}\n`);
  if (!onMatch) {
    problems.push('on: block missing');
  } else {
    if (onMatch[1].trim() !== '') problems.push(`on: must be a block, found inline value: ${onMatch[1].trim()}`);
    let inPush = false;
    for (const line of onMatch[2].split('\n')) {
      if (line.trim() === '') continue;
      const indent = /^ */.exec(line)[0].length;
      const key = /^\s*([A-Za-z_]+):/.exec(line)?.[1];
      if (indent === 2) {
        inPush = key === 'push';
        if (key !== 'push' && key !== 'workflow_dispatch') problems.push(`trigger not allowed: ${key ?? line.trim()}`);
      } else if (inPush && indent === 4 && key !== 'tags') {
        problems.push(`push trigger may only have tags, found: ${key ?? line.trim()}`);
      }
    }
  }

  // Triggers: only alpha tags (+ dispatch).
  const tagLine = /^\s*tags:\s*\[(.*)\]\s*$/m.exec(t);
  if (!tagLine || tagLine[1].trim() !== "'v[0-9]+.[0-9]+.[0-9]+-alpha.[0-9]+'") {
    problems.push('push trigger must be exactly the alpha tag pattern');
  }
  if (/^\s*branches:/m.test(t) || /^\s*pull_request/m.test(t) || /^\s*schedule:/m.test(t)) {
    problems.push('unexpected trigger (branches / pull_request / schedule)');
  }
  if (!/^\s*workflow_dispatch:/m.test(t)) problems.push('workflow_dispatch missing');

  // Every `uses:` is pinned to a 40-hex commit SHA.
  for (const m of t.matchAll(/^\s*-?\s*uses:\s*(\S+)/gm)) {
    if (!/@[0-9a-f]{40}$/.test(m[1])) problems.push(`action not pinned to a full SHA: ${m[1]}`);
  }

  // Permissions: top level read-only; contents: write exactly once, inside draft-release.
  const topPerm = /^permissions:\s*\n\s+contents:\s*(\w+)/m.exec(t);
  if (!topPerm || topPerm[1] !== 'read') problems.push('top-level permissions must be contents: read');
  const writes = [...t.matchAll(/contents:\s*write/g)];
  if (writes.length !== 1) problems.push(`contents: write must appear exactly once (found ${writes.length})`);
  const draftStart = t.indexOf('\n  draft-release:');
  const buildStart = t.indexOf('\n  build-windows:');
  if (draftStart < 0 || buildStart < 0 || draftStart < buildStart) {
    problems.push('jobs build-windows then draft-release expected');
  } else {
    const buildJob = t.slice(buildStart, draftStart);
    const draftJob = t.slice(draftStart);
    if (/permissions:/.test(buildJob)) problems.push('build-windows must not raise permissions');
    if (!/contents:\s*write/.test(draftJob)) problems.push('contents: write must be in draft-release');
    if (!/^\s*if:\s*github\.event_name == 'push' && startsWith\(github\.ref, 'refs\/tags\/'\)/m.test(draftJob)) {
      problems.push('draft-release must run only for tag pushes');
    }
    if (!/needs:\s*build-windows/.test(draftJob)) problems.push('draft-release must need build-windows');
  }

  // Release creation: draft + prerelease, verify-tag, never latest, never published.
  const create = /gh release create[\s\S]*?(?=\n\s*$|\n\S|$)/.exec(t);
  if (!create) {
    problems.push('gh release create missing');
  } else {
    if (!/--draft\b/.test(create[0])) problems.push('release must be created with --draft');
    if (!/--prerelease\b/.test(create[0])) problems.push('release must be --prerelease');
    if (!/--verify-tag\b/.test(create[0])) problems.push('release must use --verify-tag');
    if (!/--latest=false\b/.test(create[0])) problems.push('release must pass --latest=false');
  }
  if (/--latest(?!=false)\b/.test(t)) problems.push('--latest must never be enabled');
  if (/--draft=false/.test(t)) problems.push('--draft=false is forbidden');
  if (/gh release (edit|upload|delete)/.test(t)) problems.push('only `gh release create` is allowed');
  if (/gh api/.test(t)) problems.push('direct gh api calls are not allowed');

  // Secrets: none referenced; the only token is github.token in the release step.
  if (/secrets\./.test(t)) problems.push('workflow must not reference secrets.*');
  const tokenUses = [...t.matchAll(/github\.token|GITHUB_TOKEN/g)];
  if (tokenUses.length !== 1) problems.push(`github.token must be used exactly once (found ${tokenUses.length})`);

  // Untrusted expressions must not be interpolated into a script body: check the whole `run:`
  // value, including every line of a `run: |` / `run: >` block (bounded by indentation).
  const lines = t.split('\n');
  for (let i = 0; i < lines.length; i++) {
    const m = /^(\s*)(-\s+)?run:\s*(.*)$/.exec(lines[i]);
    if (!m) continue;
    const keyIndent = m[1].length + (m[2] ? m[2].length : 0);
    let body = m[3];
    if (/^[|>][+-]?\d*$/.test(body.trim())) {
      body = '';
      for (let j = i + 1; j < lines.length; j++) {
        if (lines[j].trim() === '') continue;
        if (/^ */.exec(lines[j])[0].length <= keyIndent) break;
        body += `${lines[j]}\n`;
      }
    }
    if (/\$\{\{/.test(body)) problems.push(`expression inside run script (line ${i + 1})`);
  }
  return problems;
}

test('workflow_passes_guards', () => {
  assert.deepEqual(guardProblems(readWorkflow()), []);
});

// Mutations: each broken variant must be caught.
const base = readWorkflow;
const mutations = {
  tag_pattern_widened: (s) => s.replace("'v[0-9]+.[0-9]+.[0-9]+-alpha.[0-9]+'", "'v*'"),
  pull_request_trigger: (s) => s.replace('  workflow_dispatch: {}', '  workflow_dispatch: {}\n  pull_request:'),
  unpinned_action: (s) => s.replace(/(actions\/setup-node)@[0-9a-f]{40} # v4/, '$1@v4'),
  top_level_write: (s) => s.replace(/^permissions:\n {2}contents: read/m, 'permissions:\n  contents: write'),
  write_in_build_job: (s) =>
    s.replace('    timeout-minutes: 60\n', '    timeout-minutes: 60\n    permissions:\n      contents: write\n'),
  draft_flag_removed: (s) => s.replace('--draft --prerelease', '--prerelease'),
  prerelease_removed: (s) => s.replace('--draft --prerelease', '--draft'),
  latest_enabled: (s) => s.replace('--latest=false', '--latest'),
  release_on_dispatch: (s) =>
    s.replace("if: github.event_name == 'push' && startsWith(github.ref, 'refs/tags/')", "if: startsWith(github.ref, 'refs/tags/')"),
  publish_step_added: (s) => s + '\n      - run: gh release edit "$TAG" --draft=false\n',
  secret_referenced: (s) => s.replace('GH_TOKEN: ${{ github.token }}', 'GH_TOKEN: ${{ secrets.PAT }}'),
  expression_in_run: (s) => s.replace('run: npm ci', 'run: echo ${{ github.ref_name }}'),
  expression_in_run_block: (s) =>
    s.replace('gh release create "$RELEASE_TAG" \\', 'gh release create "${{ github.ref_name }}" \\'),
  trigger_workflow_run: (s) => s.replace('  workflow_dispatch: {}', '  workflow_dispatch: {}\n  workflow_run:\n    workflows: [CI]'),
  trigger_issue_comment: (s) => s.replace('  workflow_dispatch: {}', '  workflow_dispatch: {}\n  issue_comment:'),
  trigger_flow_form: (s) => s.replace(/^on:\n(?: {2,}.*\n)+/m, 'on: [push, pull_request]\n'),
  push_branches_added: (s) => s.replace("    tags: ['v", "    branches: [main]\n    tags: ['v"),
};

for (const [name, mutate] of Object.entries(mutations)) {
  test(`mutation_${name}_is_caught`, () => {
    const mutated = mutate(base());
    assert.notEqual(mutated, base(), 'mutation did not change the workflow (stale test)');
    assert.notDeepEqual(guardProblems(mutated), []);
  });
}
