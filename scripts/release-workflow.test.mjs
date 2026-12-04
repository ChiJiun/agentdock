// Static guards for .github/workflows/release.yml (P9-1). No YAML parser (no dependencies), so
// these are text checks; actionlint and a real run are the other layers.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { join, dirname } from 'node:path';
import { fileURLToPath } from 'node:url';

const ROOT = join(dirname(fileURLToPath(import.meta.url)), '..');
const WORKFLOW = join(ROOT, '.github', 'workflows', 'release.yml');

// Text with comments removed (whole-line and trailing), so a comment cannot satisfy or trip a check.
export function stripComments(text) {
  return text
    .split(/\r?\n/)
    .filter((l) => !/^\s*#/.test(l))
    .map((l) => l.replace(/\s+#.*$/, ''))
    .join('\n');
}

export function guardProblems(text) {
  const t = stripComments(text);
  const problems = [];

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

  // Untrusted expressions must not be interpolated into a script body.
  for (const m of t.matchAll(/^\s*(?:-\s*)?run:\s*(.*)$/gm)) {
    if (/\$\{\{/.test(m[1])) problems.push(`expression inside run line: ${m[1]}`);
  }
  return problems;
}

test('workflow_passes_guards', () => {
  assert.deepEqual(guardProblems(readFileSync(WORKFLOW, 'utf8')), []);
});

// Mutations: each broken variant must be caught.
const base = () => readFileSync(WORKFLOW, 'utf8');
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
};

for (const [name, mutate] of Object.entries(mutations)) {
  test(`mutation_${name}_is_caught`, () => {
    const mutated = mutate(base());
    assert.notEqual(mutated, base(), 'mutation did not change the workflow (stale test)');
    assert.notDeepEqual(guardProblems(mutated), []);
  });
}
