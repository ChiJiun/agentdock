import { describe, expect, it } from 'vitest';
import registration from '../src-tauri/tests/command_registration.rs?raw';
import { catalogs } from './i18n/messages';
import {
  componentExports, errorCodeLists, expectedTextKeys, reachedDeclarations, scanInvokes, type Sources,
} from './wiringScan';

// Static wiring checks (review pattern 2 "UI wiring broken" and 5 "cross-layer contract drift").
// Every set below is scanned from the source with the TypeScript parser (src/wiringScan.ts); the
// hand-written tables only hold exceptions, each with its reason, and an exception that no longer
// applies fails as stale. Any package may edit these tables (CONVENTIONS §0 rule 12).

const SOURCES: Sources = import.meta.glob<string>(['./**/*.{ts,tsx}', '!./**/*.test.{ts,tsx}'], {
  query: '?raw', import: 'default', eager: true,
});
const FIXTURES = import.meta.glob<unknown>('../src-tauri/tests/fixtures/ipc/*.json', { import: 'default', eager: true });

const REGISTRATION = 'src-tauri/tests/command_registration.rs';
const show = (key: string) => `src/${key.slice(2)}`;
const RULE = 'Any package may edit this table (CONVENTIONS §0 rule 12).';

// ---- (a) invoke('<cmd>') <-> COMMANDS ------------------------------------------------------------

/** Registered commands that no frontend module invokes yet. Each entry: why, and who wires it. */
const NOT_YET_INVOKED: Record<string, string> = {
  attention_list: 'P8-1 backend command; the inbox switches from demo data to it in P8-2 (ui-mount-map: MonitorInbox).',
  workspace_trust_revoke: 'P3-9 backend command; no packet plans a "revoke trust" UI and no deferral is recorded (owner to decide).',
};

function backendCommands(): string[] {
  const body = /const COMMANDS: &\[&str\] = &\[([\s\S]*?)\];/.exec(registration);
  if (!body) throw new Error(`const COMMANDS not found in ${REGISTRATION}`);
  return [...body[1].matchAll(/^\s*"([^"]+)",/gm)].map(m => m[1]);
}

function frontendInvokes() {
  const invoked = new Map<string, string[]>();
  const problems: string[] = [];
  for (const [key, text] of Object.entries(SOURCES)) {
    const scan = scanInvokes(key, text);
    problems.push(...scan.problems.map(p => `${show(key)}: ${p}`));
    for (const cmd of scan.commands) invoked.set(cmd, [...(invoked.get(cmd) ?? []), show(key)]);
  }
  return { invoked, problems };
}

describe('scanInvokes (negative cases from review round 1)', () => {
  const head = "import { invoke } from '@tauri-apps/api/core';\n";
  const cases: [string, string, string[]][] = [
    ['nested generic', `${head}invoke<Record<string, string>>('nested');`, ['nested']],
    ['generic with parentheses', `${head}invoke<() => void>('fn_type');`, ['fn_type']],
    ['"/*" inside a string', `${head}const G = 'docs/*.md';\ninvoke('glob');\n/** doc */`, ['glob']],
    ['" //" inside a string', `${head}const x = [' //', invoke('slashes')];`, ['slashes']],
    ['multi-line call', `${head}invoke(\n  'multi',\n  {},\n);`, ['multi']],
    ['aliased import', "import { invoke as call } from '@tauri-apps/api/core';\ncall('aliased');", ['aliased']],
    ['namespace call', "import * as core from '@tauri-apps/api/core';\ncore.invoke('ns_call');", ['ns_call']],
    ['other @tauri-apps/api subpath', "import { listen } from '@tauri-apps/api/event';\nlisten('x', () => {});", []],
  ];
  for (const [name, text, want] of cases) {
    it(`finds the command: ${name}`, () => expect(scanInvokes('x.ts', text)).toEqual({ commands: want, problems: [] }));
  }
  const failClosed: [string, string][] = [
    ['namespace member assigned to a variable', "import * as core from '@tauri-apps/api/core';\nconst call = core.invoke;\ncall('ns');"],
    ['invoke assigned to a variable', `${head}const call = invoke;\ncall('v');`],
    ['non-literal command', `${head}const n = 'app_info';\ninvoke(n);`],
    ['template with substitution', `${head}const n = 'x';\ninvoke(\`a_\${n}\`);`],
    ['element access on the namespace', "import * as core from '@tauri-apps/api/core';\ncore['invoke']('x');"],
    ['destructured namespace', "import * as core from '@tauri-apps/api/core';\nconst { invoke: c } = core;\nc('x');"],
    ['re-export', "export { invoke } from '@tauri-apps/api/core';"],
    ['import from @tauri-apps/api', "import { core } from '@tauri-apps/api';\ncore.invoke('x');"],
    ['dynamic import', "const m = await import('@tauri-apps/api/core');\nm.invoke('x');"],
  ];
  for (const [name, text] of failClosed) {
    it(`reports a problem: ${name}`, () => expect(scanInvokes('x.ts', text).problems).not.toEqual([]));
  }
});

describe('frontend invoke() and backend COMMANDS', () => {
  const commands = backendCommands();
  const { invoked, problems } = frontendInvokes();

  it('scans a non-empty source on both sides', () => {
    expect(commands.length).toBeGreaterThan(10);
    expect(invoked.size).toBeGreaterThan(10);
    expect(new Set(commands).size).toBe(commands.length);
  });

  it('every use of invoke is a direct call with a literal command', () => {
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
      + `mount the UI that calls it, or add it to NOT_YET_INVOKED in src/wiring.test.ts with the packet that will. ${RULE}`);
    const stale = Object.keys(NOT_YET_INVOKED).filter(c => invoked.has(c) || !commands.includes(c)).map(c =>
      `NOT_YET_INVOKED lists '${c}', which is ${invoked.has(c) ? 'now invoked' : 'not registered'}: remove the entry.`);
    expect([...unused, ...stale]).toEqual([]);
  });
});

// ---- (b) IPC error codes -> message keys ---------------------------------------------------------

/** Prefix of a list whose keys do not follow `<module>.[<qualifier>.]error.<code>`; key `<module>:<qualifier>`. */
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
    why: 'existing on main (P6-3): AcceptanceChecklist shows the generic acceptance.error with the raw message; no packet owns the texts',
  },
  'sessionConfig.error.': {
    codes: ['starting', 'startup_failed', 'internal', 'invalid_session_id', 'session_not_found', 'store_error'],
    why: 'existing on main (P3-10b): no component calls session_config yet and no packet owns these texts (owner to assign)',
  },
};

function missingText(expected: Map<string, string[]>, locales: Record<string, Readonly<Record<string, string>>>,
  knownMissing: Set<string>): string[] {
  const missing: string[] = [];
  for (const [key, sources] of expected) {
    if (knownMissing.has(key)) continue;
    const shown = KEY_ALIASES[key] ?? key;
    for (const [locale, catalog] of Object.entries(locales)) {
      if (!Object.hasOwn(catalog, shown)) {
        missing.push(`${locale} has no '${shown}' for the code in ${sources.join(', ')}. Add '${shown}' to both en and zh `
          + 'in src/i18n/messages.ts and show it for that code (or, for text kept under another key, add KEY_ALIASES / '
          + `PREFIX_EXCEPTIONS in src/wiring.test.ts with the component that shows it). ${RULE}`);
      }
    }
  }
  return missing;
}

describe('error-code key derivation', () => {
  it('a plural module with a singular list name asks only for <module>.error.<code> (P2-9b, P8-3a)', () => {
    const { lists, problems } = errorCodeLists(
      { './ipc/projects.ts': "// project_view.json\nexport const PROJECT_ERROR_CODES = ['duplicate_path'] as const;" },
      { '../src-tauri/tests/fixtures/ipc/project_view.json': { error_codes: ['duplicate_path'] } });
    expect(problems).toEqual([]);
    const expected = expectedTextKeys(lists, PREFIX_EXCEPTIONS);
    expect([...expected.keys()]).toEqual(['projects.error.duplicate_path']);
    expect(missingText(expected, { 'en-US': {}, 'zh-TW': {} }, new Set())).toHaveLength(2);
  });

  it('reads annotated, frozen and parenthesised lists, and fails closed on anything else', () => {
    const { lists, problems } = errorCodeLists({
      './ipc/tasks.ts': [
        "export const TASK_ERROR_CODES: readonly string[] = ['a'];",
        "export const RUN_ERRORS = Object.freeze(['b'] as const);",
        "export const LATE_ERROR_CODES = (['c']) satisfies readonly string[];",
        'export const BAD_ERROR_CODES = [...TASK_ERROR_CODES];',
        "const COMPUTED_ERRORS = ['d', String(1)];",
      ].join('\n'),
    }, {});
    expect([...expectedTextKeys(lists, {}).keys()]).toEqual(['tasks.error.a', 'tasks.run.error.b', 'tasks.late.error.c']);
    expect(problems).toHaveLength(2);
  });
});

describe('every IPC error code has text in en-US and zh-TW', () => {
  const { lists, problems } = errorCodeLists(SOURCES, FIXTURES as Record<string, unknown>);
  const expected = expectedTextKeys(lists, PREFIX_EXCEPTIONS);
  const knownMissing = new Set(Object.entries(KNOWN_MISSING_TEXT).flatMap(([p, e]) => e.codes.map(c => p + c)));

  it('finds the error-code lists of the IPC modules and fixtures', () => {
    expect(problems).toEqual([]);
    expect(lists.length).toBeGreaterThan(8);
    expect(lists.every(l => l.codes.length > 0)).toBe(true);
  });

  it('each code has a message key in both catalogs', () => {
    expect(missingText(expected, catalogs, knownMissing)).toEqual([]);
  });

  it('the exception tables hold no stale entry', () => {
    const hasText = (k: string) => Object.hasOwn(catalogs['en-US'], k) && Object.hasOwn(catalogs['zh-TW'], k);
    const stale = [
      ...[...knownMissing].filter(k => !expected.has(k) || hasText(k))
        .map(k => `KNOWN_MISSING_TEXT lists '${k}', which ${expected.has(k) ? 'now has text' : 'is no longer an IPC code'}: remove it.`),
      ...Object.keys(KEY_ALIASES).filter(k => !expected.has(k)).map(k => `KEY_ALIASES lists '${k}', which is no longer an IPC code.`),
      ...Object.keys(PREFIX_EXCEPTIONS).filter(k => !lists.some(l => `${l.module}:${l.qualifier}` === k))
        .map(k => `PREFIX_EXCEPTIONS lists '${k}', which matches no error-code list.`),
    ];
    expect(stale).toEqual([]);
  });
});

// ---- (c) components are reached from src/main.tsx -------------------------------------------------

/**
 * Exported components (`File:Name`) that no declaration reached from src/main.tsx uses. Each entry:
 * why, and who mounts it. The check follows imports and references, not run-time conditions: a
 * component rendered only in the browser-preview branch of App.tsx counts as reached.
 */
const NOT_MOUNTED: Record<string, string> = {
  'AcceptanceChecklist:AcceptanceChecklist': 'existing on main (P6-3); P8-5c mounts it in the Inspector "Acceptance" tab (ui-mount-map).',
  'SessionConfigBadge:SessionConfigBadge': 'existing on main (P3-10b); P8-6b mounts it inside TaskSessionTabs (ui-mount-map).',
  'WorkspaceTrustDialog:WorkspaceTrustDialog': 'existing on main (P3-9); P8-3a opens it from InterruptedTaskNotice (ui-mount-map).',
};

describe('reachedDeclarations (negative cases from review round 1)', () => {
  const app = "import { Shown } from './components/Shown';\nexport default function App() { return <Shown/>; }";
  const run = (extra: Sources) => {
    const sources: Sources = { './main.tsx': "import App from './App';\nrender(<App/>);", './App.tsx': app,
      './components/Shown.tsx': 'export function Shown() { return <div/>; }', ...extra };
    const reached = reachedDeclarations(sources, './main.tsx');
    return Object.keys(sources).flatMap(f => componentExports(f, sources[f]).map(n => `${f}:${n}`)).filter(k => !reached.has(k));
  };
  it('reaches what is rendered', () => expect(run({})).toEqual([]));
  it('a second, unrendered export of a mounted file', () =>
    expect(run({ './components/Shown.tsx': 'export function Shown() { return <div/>; }\nexport function Ghost() { return null; }' }))
      .toEqual(['./components/Shown.tsx:Ghost']));
  it('a name that only appears in a string', () =>
    expect(run({ './components/Ghost.tsx': 'export function Ghost() { return null; }',
      './App.tsx': `${app}\nconst note = 'render <Ghost /> later';` })).toEqual(['./components/Ghost.tsx:Ghost']));
  it('a local component with the same name', () =>
    expect(run({ './components/Inspector.tsx': 'export function Inspector() { return null; }',
      './App.tsx': `${app}\nfunction Inspector() { return null; }\nexport const X = () => <Inspector/>;` }))
      .toEqual(['./components/Inspector.tsx:Inspector']));
  it('`export { A, B as C }`, aliased imports and helpers reached through a mounted component', () =>
    expect(run({ './components/Braces.tsx': 'function Braces() { return <Row/>; }\nfunction Row() { return null; }\nexport { Braces, Row as Line };',
      './App.tsx': "import { Braces as B } from './components/Braces';\nexport default function App() { return <B/>; }",
      './components/Shown.tsx': '' })).toEqual([]));
});

describe('every component is mounted in the App tree', () => {
  const reached = reachedDeclarations(SOURCES, './main.tsx');
  const components = Object.keys(SOURCES).filter(k => /^\.\/components\/.+\.tsx$/.test(k))
    .flatMap(f => componentExports(f, SOURCES[f]).map(n => ({ file: f, name: n, id: `${f.slice(13, -4)}:${n}` })));

  it('scans the App tree', () => {
    expect(reached.has('./App.tsx:App')).toBe(true);
    expect(components.length).toBeGreaterThan(15);
  });

  it('each exported component is used by a declaration reached from src/main.tsx, or listed in NOT_MOUNTED', () => {
    const unmounted = components.filter(c => !reached.has(`${c.file}:${c.name}`));
    const problems = [
      ...unmounted.filter(c => !(c.id in NOT_MOUNTED)).map(c =>
        `${show(c.file)} exports ${c.name}, which nothing reached from src/main.tsx renders or uses. Mount it (and record `
        + `the mount point in docs/tasks/ui-mount-map.md), or add '${c.id}' to NOT_MOUNTED in src/wiring.test.ts with `
        + `the packet that will mount it. ${RULE}`),
      ...Object.keys(NOT_MOUNTED).filter(id => !unmounted.some(c => c.id === id)).map(id =>
        `NOT_MOUNTED lists '${id}', which is ${components.some(c => c.id === id) ? 'now mounted' : 'not an exported component'}: remove it.`),
    ];
    expect(problems).toEqual([]);
  });
});
