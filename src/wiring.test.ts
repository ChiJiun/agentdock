import { describe, expect, it } from 'vitest';
import registration from '../src-tauri/tests/command_registration.rs?raw';
import { catalogs } from './i18n/messages';

// Static wiring checks (review pattern 2 "UI wiring broken" and 5 "cross-layer contract drift").
// Every set below is scanned from the source; the hand-written tables only hold exceptions, each
// with its reason, and an exception that no longer applies fails as stale.

const SOURCES = import.meta.glob<string>(['./**/*.{ts,tsx}', '!./**/*.test.{ts,tsx}'], {
  query: '?raw', import: 'default', eager: true,
});
const FIXTURES = import.meta.glob<unknown>('../src-tauri/tests/fixtures/ipc/*.json', { import: 'default', eager: true });

const REGISTRATION = 'src-tauri/tests/command_registration.rs';
const show = (key: string) => `src/${key.slice(2)}`;
const ipcModules = () => Object.keys(SOURCES).filter(k => /^\.\/ipc\/[^/]+\.ts$/.test(k));
const moduleName = (key: string) => key.replace(/^.*\/([^/]+)\.tsx?$/, '$1');
const stripComments = (s: string) => s.replace(/\/\*[\s\S]*?\*\//g, '').replace(/(^|\s)\/\/.*$/gm, '$1');

// ---- (a) invoke('<cmd>') <-> COMMANDS ------------------------------------------------------------

/** Registered commands that no frontend module invokes yet. Each entry: why, and who wires it. */
const NOT_YET_INVOKED: Record<string, string> = {
  attention_list: 'P8-1 backend command; the inbox switches from demo data to it in P8-2 (ui-mount-map: MonitorInbox).',
  workspace_trust_revoke: 'P3-9 backend command; no packet has a "revoke trust" UI yet (deferred, ui-mount-map has no entry).',
};

function backendCommands(): string[] {
  const body = /const COMMANDS: &\[&str\] = &\[([\s\S]*?)\];/.exec(stripComments(registration));
  if (!body) throw new Error(`const COMMANDS not found in ${REGISTRATION}`);
  return [...body[1].matchAll(/"([^"]+)"/g)].map(m => m[1]);
}

const INVOKE_CALL = /\binvoke\s*(?:<[^>()]*>)?\s*\(/g;
const INVOKE_LITERAL = /\binvoke\s*(?:<[^>()]*>)?\s*\(\s*(['"])([^'"]+)\1/g;

function frontendInvokes() {
  const invoked = new Map<string, string[]>();
  const problems: string[] = [];
  for (const [key, raw] of Object.entries(SOURCES)) {
    const src = stripComments(raw);
    const imports = /import\s*{[^}]*\binvoke\b[^}]*}\s*from\s*['"]@tauri-apps\/api\/core['"]/.exec(src);
    if (imports && /\binvoke\s+as\b/.test(imports[0])) {
      problems.push(`${show(key)} renames invoke; import it as \`invoke\` so this check can see its calls.`);
    }
    const calls = [...src.matchAll(INVOKE_CALL)].length;
    const literals = [...src.matchAll(INVOKE_LITERAL)].map(m => m[2]);
    if (calls !== literals.length) {
      problems.push(`${show(key)} calls invoke() with a non-literal command name; write invoke('<command>') so this check can see it.`);
    }
    if (imports && calls === 0) problems.push(`${show(key)} imports invoke but this check found no invoke('<command>') call.`);
    for (const cmd of literals) invoked.set(cmd, [...(invoked.get(cmd) ?? []), show(key)]);
  }
  return { invoked, problems };
}

describe('frontend invoke() and backend COMMANDS', () => {
  const commands = backendCommands();
  const { invoked, problems } = frontendInvokes();

  it('scans a non-empty source on both sides', () => {
    expect(commands.length).toBeGreaterThan(10);
    expect(invoked.size).toBeGreaterThan(10);
    expect(new Set(commands).size).toBe(commands.length);
  });

  it('every invoke() names a literal command', () => {
    expect(problems).toEqual([]);
  });

  it('every invoked command is registered', () => {
    const missing = [...invoked].filter(([cmd]) => !commands.includes(cmd)).map(([cmd, files]) =>
      `${files.join(', ')} invokes '${cmd}', which is not in COMMANDS of ${REGISTRATION}. Fix the name, or add the `
      + '#[tauri::command] and register it in all four places (CONVENTIONS §0 rule 8: build.rs, capabilities/default.json, '
      + 'generate_handler! in src-tauri/src/lib.rs, COMMANDS).');
    expect(missing).toEqual([]);
  });

  it('every registered command is invoked, or listed in NOT_YET_INVOKED with a reason', () => {
    const unused = commands.filter(c => !invoked.has(c) && !(c in NOT_YET_INVOKED)).map(c =>
      `'${c}' is registered in ${REGISTRATION} but no src/ module calls invoke('${c}'). Add the src/ipc wrapper and `
      + 'mount the UI that calls it, or add it to NOT_YET_INVOKED in src/wiring.test.ts with the packet that will.');
    const stale = Object.keys(NOT_YET_INVOKED).filter(c => invoked.has(c) || !commands.includes(c)).map(c =>
      `NOT_YET_INVOKED lists '${c}', which is ${invoked.has(c) ? 'now invoked' : 'not registered'}: remove the entry.`);
    expect([...unused, ...stale]).toEqual([]);
  });
});

// ---- (b) IPC error codes -> message keys ---------------------------------------------------------

/**
 * Key prefix of an error-code list whose keys do not follow `<module>.[<qualifier>.]error.<code>`
 * (module = the src/ipc file, qualifier = the list name minus the module name and `ERROR_CODES` /
 * `ERRORS`). Keyed by `<module>:<qualifier>`.
 */
const PREFIX_EXCEPTIONS: Record<string, string> = {
  'adapters:report': 'adapters.failure.', // P3-11: connection-test failures, shown as "failure" text
  'approvals:resolve': 'approval.error.', // P4-4: the approval.* namespace is singular
};

/** A code whose text lives under another key, which its component shows for that code. */
const KEY_ALIASES: Record<string, string> = {
  'changes.error.sensitive_file': 'changes.sensitive', // ChangesPanel ERRORS
  'changes.error.binary_file': 'changes.binaryFile', // ChangesPanel ERRORS
  'acceptance.error.acceptance_stale': 'acceptance.stale', // AcceptanceChecklist define/confirm
  'trust.error.trust_required': 'trust.stillRequired', // WorkspaceTrustDialog confirm
  'trust.error.trust_digest_mismatch': 'trust.digestMismatch', // WorkspaceTrustDialog confirm
  'trust.error.trust_store_unavailable': 'trust.storeUnavailable', // WorkspaceTrustDialog load/confirm
};

/** Codes that have no text of their own on main. Each entry: why, and who adds the text. */
const KNOWN_MISSING_TEXT: Record<string, { codes: string[]; why: string }> = {
  'acceptance.error.': {
    codes: ['not_found', 'acceptance_wrong_state', 'acceptance_invalid', 'acceptance_unknown_check',
      'acceptance_no_such_item', 'acceptance_store_error'],
    why: 'existing on main (P6-3): AcceptanceChecklist shows the generic acceptance.error with the raw message',
  },
  'sessionConfig.error.': {
    codes: ['starting', 'startup_failed', 'internal', 'invalid_session_id', 'session_not_found', 'store_error'],
    why: 'existing on main (P3-10b): no component calls session_config yet; its caller (P8-6b TaskSessionTabs) adds the texts',
  },
};

type CodeList = { source: string; module: string; qualifier: string; codes: string[] };

const norm = (s: string) => s.toLowerCase().replace(/_/g, '');
const camel = (snake: string) => snake.toLowerCase().replace(/_([a-z0-9])/g, (_, c: string) => c.toUpperCase());
const qualifierOf = (module: string, prefix: string | undefined) =>
  prefix === undefined || norm(prefix) === norm(module) ? '' : camel(prefix);

function errorCodeLists(): { lists: CodeList[]; problems: string[] } {
  const lists: CodeList[] = [];
  const problems: string[] = [];
  for (const key of ipcModules()) {
    const module = moduleName(key);
    const src = stripComments(SOURCES[key]);
    for (const m of src.matchAll(/export const (?:(\w+?)_)?(?:ERROR_CODES|ERRORS)\s*=\s*\[([^\]]*)\]/g)) {
      const codes = [...m[2].matchAll(/['"]([^'"]+)['"]/g)].map(c => c[1]);
      lists.push({ source: `${show(key)} ${m[0].split('=')[0].replace('export const ', '').trim()}`,
        module, qualifier: qualifierOf(module, m[1]), codes });
    }
  }
  for (const [path, json] of Object.entries(FIXTURES)) {
    const file = path.split('/').pop()!;
    for (const [field, value] of Object.entries(json as Record<string, unknown>)) {
      const m = /^(?:(\w+?)_)?(?:error_codes|errors)$/.exec(field);
      if (!m || !Array.isArray(value)) continue;
      const owners = ipcModules().filter(k => SOURCES[k].includes(file));
      if (owners.length !== 1) {
        problems.push(`src-tauri/tests/fixtures/ipc/${file} \`${field}\` is mirrored by ${owners.length} src/ipc modules `
          + `(${owners.map(show).join(', ') || 'none'}); name the fixture in exactly one src/ipc module.`);
        continue;
      }
      const module = moduleName(owners[0]);
      lists.push({ source: `fixtures/ipc/${file} ${field}`, module, qualifier: qualifierOf(module, m[1]),
        codes: (value as unknown[]).map(String) });
    }
  }
  return { lists, problems };
}

const prefixOf = (l: CodeList) =>
  PREFIX_EXCEPTIONS[`${l.module}:${l.qualifier}`] ?? `${l.module}.${l.qualifier ? `${l.qualifier}.` : ''}error.`;

describe('every IPC error code has text in en-US and zh-TW', () => {
  const { lists, problems } = errorCodeLists();
  const expected = new Map<string, string[]>();
  for (const l of lists) for (const code of l.codes) {
    const key = prefixOf(l) + code;
    expected.set(key, [...(expected.get(key) ?? []), l.source]);
  }
  const knownMissing = new Set(Object.entries(KNOWN_MISSING_TEXT).flatMap(([p, e]) => e.codes.map(c => p + c)));

  it('finds the error-code lists of the IPC modules and fixtures', () => {
    expect(problems).toEqual([]);
    expect(lists.length).toBeGreaterThan(8);
    expect(lists.every(l => l.codes.length > 0)).toBe(true);
  });

  it('each code has a message key in both catalogs', () => {
    const missing: string[] = [];
    for (const [key, sources] of expected) {
      if (knownMissing.has(key)) continue;
      const shown = KEY_ALIASES[key] ?? key;
      for (const locale of ['en-US', 'zh-TW'] as const) {
        if (!Object.hasOwn(catalogs[locale], shown)) {
          missing.push(`${locale} has no '${shown}' for the code in ${sources.join(', ')}. Add '${shown}' to both en and zh `
            + 'in src/i18n/messages.ts and show it for that code (or, for text kept under another key, add KEY_ALIASES / '
            + 'PREFIX_EXCEPTIONS in src/wiring.test.ts with the component that shows it).');
        }
      }
    }
    expect(missing).toEqual([]);
  });

  it('the exception tables hold no stale entry', () => {
    const stale = [
      ...[...knownMissing].filter(k => !expected.has(k) || (Object.hasOwn(catalogs['en-US'], k) && Object.hasOwn(catalogs['zh-TW'], k)))
        .map(k => `KNOWN_MISSING_TEXT lists '${k}', which ${expected.has(k) ? 'now has text' : 'is no longer an IPC code'}: remove it.`),
      ...Object.keys(KEY_ALIASES).filter(k => !expected.has(k)).map(k => `KEY_ALIASES lists '${k}', which is no longer an IPC code.`),
      ...Object.keys(PREFIX_EXCEPTIONS).filter(k => !lists.some(l => `${l.module}:${l.qualifier}` === k))
        .map(k => `PREFIX_EXCEPTIONS lists '${k}', which matches no error-code list.`),
    ];
    expect(stale).toEqual([]);
  });
});

// ---- (c) components are mounted from src/main.tsx -------------------------------------------------

/** Components no file reachable from src/main.tsx renders. Each entry: why, and who mounts it. */
const NOT_MOUNTED: Record<string, string> = {
  AcceptanceChecklist: 'existing on main (P6-3); P8-5c mounts it in the Inspector "Acceptance" tab (ui-mount-map).',
  SessionConfigBadge: 'existing on main (P3-10b); P8-6b mounts it inside TaskSessionTabs (ui-mount-map).',
  WorkspaceTrustDialog: 'existing on main (P3-9); P8-3a opens it from InterruptedTaskNotice (ui-mount-map).',
};

function resolveImport(from: string, spec: string): string | undefined {
  const parts = from.split('/').slice(0, -1);
  for (const seg of spec.split('/')) {
    if (seg === '..') parts.pop();
    else if (seg !== '.') parts.push(seg);
  }
  const base = parts.join('/').replace(/\.(tsx?|jsx?)$/, '');
  return [`${base}.ts`, `${base}.tsx`, `${base}/index.ts`, `${base}/index.tsx`].find(k => k in SOURCES);
}

function reachableFromMain(): Set<string> {
  const seen = new Set<string>();
  const queue = ['./main.tsx'];
  while (queue.length > 0) {
    const file = queue.pop()!;
    if (seen.has(file)) continue;
    seen.add(file);
    const src = stripComments(SOURCES[file]);
    const specs = [
      ...[...src.matchAll(/\b(?:import|export)\s+([^'";]*?)\s*from\s*['"](\.[^'"]+)['"]/g)]
        .filter(m => !/^type\s/.test(m[1])).map(m => m[2]),
      ...[...src.matchAll(/\bimport\(\s*['"](\.[^'"]+)['"]\s*\)/g)].map(m => m[1]),
    ];
    for (const spec of specs) {
      const target = resolveImport(file, spec);
      if (target) queue.push(target);
    }
  }
  return seen;
}

const exportedComponents = (src: string) =>
  [...src.matchAll(/export\s+(?:default\s+)?(?:function|const)\s+([A-Z]\w*)/g)].map(m => m[1]);

describe('every component is mounted in the App tree', () => {
  const reachable = reachableFromMain();
  const components = Object.keys(SOURCES).filter(k => /^\.\/components\/.+\.tsx$/.test(k));

  it('scans the App tree', () => {
    expect(reachable.has('./App.tsx')).toBe(true);
    expect(components.length).toBeGreaterThan(10);
  });

  it('each component is rendered by a file reachable from src/main.tsx, or listed in NOT_MOUNTED', () => {
    const unmounted = components.filter(file => {
      const names = exportedComponents(SOURCES[file]);
      return !names.some(name => [...reachable].some(r => r !== file
        && new RegExp(`<${name}[\\s/>]`).test(stripComments(SOURCES[r]))));
    });
    const problems = [
      ...unmounted.filter(f => !(moduleName(f) in NOT_MOUNTED)).map(f =>
        `${show(f)} is not mounted: no file reachable from src/main.tsx imports it and renders one of its exported components. `
        + 'Mount it (and record the mount point in docs/tasks/ui-mount-map.md), or add it to NOT_MOUNTED in '
        + 'src/wiring.test.ts with the packet that will mount it.'),
      ...Object.keys(NOT_MOUNTED).filter(n => !unmounted.some(f => moduleName(f) === n)).map(n =>
        `NOT_MOUNTED lists '${n}', which is ${components.some(f => moduleName(f) === n) ? 'now mounted' : 'not a component file'}: remove it.`),
    ];
    expect(problems).toEqual([]);
  });
});
