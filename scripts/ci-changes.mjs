// Decides which CI jobs a change needs. Used by the `changes` job of rust.yml and frontend.yml.
// Fails safe: any path not listed below, an empty file list, or an event other than
// pull_request / schedule runs every job. Only paths known to be read by no test may skip.
import { readFileSync, appendFileSync, realpathSync } from 'node:fs';
import { fileURLToPath } from 'node:url';

// `packets` runs docs/tasks/lint_packets.py (frontend.yml); only the packet files feed it, and it
// compares them with origin/main, so code changes do not change its result.
export const AREAS = ['frontend', 'rust', 'deny', 'packets'];
const PACKETS_DIR = 'docs/tasks/';

// Files outside docs/contracts that tests read; keep in sync with ci-changes.test.mjs.
export const DOCS_READ_BY_RUST = ['docs/tasks/P5-1-git-cli-wrapper.md'];

const FRONTEND_ROOT_FILES = ['index.html', 'vite.config.ts'];
// The Rust jobs run `npm ci` and `npm run build` (generate_context! embeds dist), on Windows too.
const NPM_FILES = ['package.json', 'package-lock.json'];
const DEPENDENCY_FILES = ['Cargo.lock', 'deny.toml'];
const RUST_ROOT_FILES = ['rust-toolchain.toml', 'clippy.toml'];

export function areasForPath(path) {
  const p = path.replace(/\\/g, '/');
  const base = p.split('/').pop();
  if (base === 'Cargo.toml' || DEPENDENCY_FILES.includes(p)) {
    return p.startsWith('src-tauri/') ? ['frontend', 'rust', 'deny'] : ['rust', 'deny'];
  }
  if (p.startsWith('docs/contracts/')) return ['frontend', 'rust'];
  if (DOCS_READ_BY_RUST.includes(p)) return p.startsWith(PACKETS_DIR) ? ['rust', 'packets'] : ['rust'];
  if (p.startsWith(PACKETS_DIR)) return ['packets'];
  if (p.startsWith('docs/') || (p.endsWith('.md') && !p.includes('/'))) return [];
  if (p.startsWith('src-tauri/')) return ['frontend', 'rust'];
  if (p.startsWith('crates/')) return ['rust'];
  if (NPM_FILES.includes(p)) return ['frontend', 'rust'];
  if (p.startsWith('src/') || FRONTEND_ROOT_FILES.includes(p) || /^tsconfig(\.[^/]+)?\.json$/.test(p)) {
    return ['frontend'];
  }
  if (RUST_ROOT_FILES.includes(p)) return ['rust'];
  return [...AREAS];
}

export function classify(eventName, files) {
  const out = Object.fromEntries(AREAS.map((a) => [a, false]));
  if (eventName === 'schedule') return { ...out, deny: true };
  const list = files.map((f) => f.trim()).filter(Boolean);
  if (eventName !== 'pull_request' || list.length === 0) {
    return Object.fromEntries(AREAS.map((a) => [a, true]));
  }
  for (const f of list) for (const a of areasForPath(f)) out[a] = true;
  return out;
}

const isMain = () => {
  try {
    return realpathSync(process.argv[1]) === realpathSync(fileURLToPath(import.meta.url));
  } catch {
    return false;
  }
};

if (isMain()) {
  const files = readFileSync(0, 'utf8').split('\n');
  const result = classify(process.env.GITHUB_EVENT_NAME ?? '', files);
  const lines = AREAS.map((a) => `${a}=${result[a]}`);
  console.log(`event=${process.env.GITHUB_EVENT_NAME ?? ''} files=${files.filter((f) => f.trim()).length}`);
  console.log(lines.join('\n'));
  if (process.env.GITHUB_OUTPUT) appendFileSync(process.env.GITHUB_OUTPUT, `${lines.join('\n')}\n`);
}
