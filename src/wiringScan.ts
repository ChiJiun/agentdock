import ts from 'typescript';

// Source scanners for src/wiring.test.ts. Everything goes through the TypeScript parser, so
// comments, strings and generics never hide code (review of #184 round 1: regex scans were
// bypassed). Keys of `Sources` are the `import.meta.glob` keys relative to src/ (`./ipc/x.ts`).

export type Sources = Record<string, string>;
export type CodeList = { source: string; module: string; qualifier: string; codes: string[] };

const TAURI_CORE = '@tauri-apps/api/core';
// The package root re-exports `core`; other subpaths (event, path, ...) have no invoke.
const TAURI_API = /^@tauri-apps\/api(\/core)?$/;

const parse = (file: string, text: string) => ts.createSourceFile(file, text, ts.ScriptTarget.Latest, true,
  file.endsWith('.tsx') ? ts.ScriptKind.TSX : ts.ScriptKind.TS);
const specifierOf = (n: ts.Node) => (n as { moduleSpecifier?: ts.Expression }).moduleSpecifier;
const textOf = (e: ts.Expression | undefined) => e && ts.isStringLiteralLike(e) ? e.text : undefined;
const at = (sf: ts.SourceFile, n: ts.Node) => `line ${sf.getLineAndCharacterOfPosition(n.getStart(sf)).line + 1}`;

function walk(node: ts.Node, visit: (n: ts.Node) => boolean | void): void {
  if (visit(node) === false) return;
  ts.forEachChild(node, c => walk(c, visit));
}

// ---- invoke --------------------------------------------------------------------------------------

/**
 * Commands invoked by `text`. Every binding of `invoke` from @tauri-apps/api/core (named, aliased
 * or `ns.invoke`) must be called directly with a literal first argument; any other use of it, of
 * the namespace, or an import of @tauri-apps/api from elsewhere is a problem (fail closed).
 */
export function scanInvokes(file: string, text: string): { commands: string[]; problems: string[] } {
  const sf = parse(file, text);
  const names = new Set<string>();
  const namespaces = new Set<string>();
  const problems: string[] = [];
  for (const st of sf.statements) {
    const spec = textOf(specifierOf(st));
    if (spec === undefined || !TAURI_API.test(spec)) continue;
    if (ts.isExportDeclaration(st)) { problems.push(`${at(sf, st)}: re-exports ${spec}; import invoke where it is called.`); continue; }
    if (!ts.isImportDeclaration(st) || st.importClause?.isTypeOnly) continue;
    if (spec !== TAURI_CORE) { problems.push(`${at(sf, st)}: imports ${spec}; import invoke from '${TAURI_CORE}'.`); continue; }
    const clause = st.importClause;
    if (clause?.name) namespaces.add(clause.name.text);
    const bindings = clause?.namedBindings;
    if (bindings && ts.isNamespaceImport(bindings)) namespaces.add(bindings.name.text);
    if (bindings && ts.isNamedImports(bindings)) {
      for (const el of bindings.elements) if (!el.isTypeOnly && (el.propertyName ?? el.name).text === 'invoke') names.add(el.name.text);
    }
  }
  const commands: string[] = [];
  const asCall = (callee: ts.Expression, what: string) => {
    const call = callee.parent;
    const arg = ts.isCallExpression(call) && call.expression === callee ? call.arguments[0] : undefined;
    const cmd = arg && (ts.isStringLiteral(arg) || ts.isNoSubstitutionTemplateLiteral(arg)) ? arg.text : undefined;
    if (cmd !== undefined) commands.push(cmd);
    else problems.push(`${at(sf, callee)}: ${what} is not called directly with a literal command; write invoke('<command>').`);
  };
  walk(sf, n => {
    if (ts.isImportDeclaration(n)) return false;
    if (ts.isCallExpression(n) && n.expression.kind === ts.SyntaxKind.ImportKeyword && TAURI_API.test(textOf(n.arguments[0]) ?? '')) {
      problems.push(`${at(sf, n)}: dynamic import of @tauri-apps/api; import invoke statically.`);
    }
    if (!ts.isIdentifier(n)) return;
    const p = n.parent;
    if (ts.isPropertyAccessExpression(p) && p.name === n) return;
    if ((ts.isPropertyAssignment(p) && p.name === n) || (ts.isBindingElement(p) && p.propertyName === n)) return;
    if (names.has(n.text)) asCall(n, 'invoke');
    else if (namespaces.has(n.text)) {
      if (ts.isPropertyAccessExpression(p) && p.expression === n) {
        if (p.name.text === 'invoke') asCall(p, `${n.text}.invoke`);
      } else problems.push(`${at(sf, n)}: the ${TAURI_CORE} namespace '${n.text}' is used other than as '${n.text}.member'.`);
    }
  });
  return { commands, problems };
}

// ---- error codes ---------------------------------------------------------------------------------

const LIST_NAME = /^(?:([A-Z0-9_]+?)_)?(?:ERROR_CODES|ERRORS)$/;
const FIXTURE_FIELD = /^(?:(\w+?)_)?(?:error_codes|errors)$/;
const norm = (s: string) => s.toLowerCase().replace(/_/g, '').replace(/s$/, '');
const camel = (snake: string) => snake.toLowerCase().replace(/_([a-z0-9])/g, (_, c: string) => c.toUpperCase());
const moduleName = (key: string) => key.replace(/^.*\/([^/]+)\.tsx?$/, '$1');

/** `''` when the list is named after its module (singular or plural: PROJECT / projects), else camelCase. */
export const qualifierOf = (module: string, prefix: string | undefined) =>
  prefix === undefined || norm(prefix) === norm(module) ? '' : camel(prefix);

function literalStrings(e: ts.Expression): string[] | undefined {
  while (ts.isAsExpression(e) || ts.isSatisfiesExpression(e) || ts.isParenthesizedExpression(e) || ts.isTypeAssertionExpression(e)) {
    e = e.expression;
  }
  if (ts.isCallExpression(e) && e.expression.getText() === 'Object.freeze' && e.arguments.length === 1) {
    return literalStrings(e.arguments[0]);
  }
  if (!ts.isArrayLiteralExpression(e)) return undefined;
  const out = e.elements.map(el => ts.isStringLiteralLike(el) ? el.text : undefined);
  return out.every(s => s !== undefined) ? out as string[] : undefined;
}

/** Error-code lists: `*_ERROR_CODES` / `*_ERRORS` consts of src/ipc and `*error_codes` / `*errors` fixture fields. */
export function errorCodeLists(sources: Sources, fixtures: Record<string, unknown>): { lists: CodeList[]; problems: string[] } {
  const lists: CodeList[] = [];
  const problems: string[] = [];
  const ipc = Object.keys(sources).filter(k => /^\.\/ipc\/[^/]+\.ts$/.test(k));
  for (const key of ipc) {
    const sf = parse(key, sources[key]);
    for (const st of sf.statements) {
      if (!ts.isVariableStatement(st)) continue;
      for (const d of st.declarationList.declarations) {
        const m = ts.isIdentifier(d.name) ? LIST_NAME.exec(d.name.text) : null;
        if (!m) continue;
        const codes = d.initializer && literalStrings(d.initializer);
        const source = `src/${key.slice(2)} ${(d.name as ts.Identifier).text}`;
        if (!codes) problems.push(`${source} is not an array of string literals; write it as ['code', ...] as const.`);
        else lists.push({ source, module: moduleName(key), qualifier: qualifierOf(moduleName(key), m[1]), codes });
      }
    }
  }
  for (const [path, json] of Object.entries(fixtures)) {
    const file = path.split('/').pop()!;
    for (const [field, value] of Object.entries(json as Record<string, unknown>)) {
      const m = FIXTURE_FIELD.exec(field);
      if (!m) continue;
      const owners = ipc.filter(k => sources[k].includes(file));
      if (!Array.isArray(value) || !value.every(v => typeof v === 'string')) {
        problems.push(`fixtures/ipc/${file} \`${field}\` is not an array of strings.`);
      } else if (owners.length !== 1) {
        problems.push(`fixtures/ipc/${file} \`${field}\` is mirrored by ${owners.length} src/ipc modules `
          + `(${owners.join(', ') || 'none'}); name the fixture in exactly one src/ipc module.`);
      } else {
        const module = moduleName(owners[0]);
        lists.push({ source: `fixtures/ipc/${file} ${field}`, module, qualifier: qualifierOf(module, m[1]), codes: value });
      }
    }
  }
  return { lists, problems };
}

/** Message key per code (`<module>.[<qualifier>.]error.<code>` unless `exceptions` names the prefix) → its lists. */
export function expectedTextKeys(lists: CodeList[], exceptions: Record<string, string>): Map<string, string[]> {
  const out = new Map<string, string[]>();
  for (const l of lists) {
    const prefix = exceptions[`${l.module}:${l.qualifier}`] ?? `${l.module}.${l.qualifier ? `${l.qualifier}.` : ''}error.`;
    for (const code of l.codes) out.set(prefix + code, [...(out.get(prefix + code) ?? []), l.source]);
  }
  return out;
}

// ---- mounting ------------------------------------------------------------------------------------

type FileInfo = {
  decls: Map<string, ts.Node[]>; // top-level declaration name → nodes (function, variable, class)
  exports: Map<string, string>; // exported name → local declaration name ('default' included)
  imports: Map<string, [string, string] | '*'>; // local name → [file, exported name], or a namespace of a file
  namespaces: Map<string, string>; // local namespace name → file
  reexports: [string, string, string][]; // [exported name, file, imported name]; name '*' for `export *`
  top: ts.Node[]; // other top-level statements
};

function resolve(from: string, spec: string, sources: Sources): string | undefined {
  if (!spec.startsWith('.')) return undefined;
  const parts = from.split('/').slice(0, -1);
  for (const seg of spec.split('/')) {
    if (seg === '..') parts.pop();
    else if (seg !== '.') parts.push(seg);
  }
  const base = parts.join('/').replace(/\.(tsx?|jsx?)$/, '');
  return [`${base}.ts`, `${base}.tsx`, `${base}/index.ts`, `${base}/index.tsx`].find(k => k in sources);
}

function fileInfo(file: string, sources: Sources): FileInfo {
  const sf = parse(file, sources[file]);
  const info: FileInfo = { decls: new Map(), exports: new Map(), imports: new Map(), namespaces: new Map(), reexports: [], top: [] };
  const isExported = (n: ts.Node) => ts.canHaveModifiers(n) && (ts.getModifiers(n) ?? []).some(m => m.kind === ts.SyntaxKind.ExportKeyword);
  const isDefault = (n: ts.Node) => ts.canHaveModifiers(n) && (ts.getModifiers(n) ?? []).some(m => m.kind === ts.SyntaxKind.DefaultKeyword);
  const declare = (name: string, node: ts.Node, exported: boolean, dflt: boolean) => {
    info.decls.set(name, [...(info.decls.get(name) ?? []), node]);
    if (exported) info.exports.set(dflt ? 'default' : name, name);
  };
  for (const st of sf.statements) {
    const target = textOf(specifierOf(st)) !== undefined ? resolve(file, textOf(specifierOf(st))!, sources) : undefined;
    if (ts.isImportDeclaration(st)) {
      const c = st.importClause;
      if (!target || !c || c.isTypeOnly) continue;
      if (c.name) info.imports.set(c.name.text, [target, 'default']);
      const b = c.namedBindings;
      if (b && ts.isNamespaceImport(b)) info.namespaces.set(b.name.text, target);
      if (b && ts.isNamedImports(b)) for (const el of b.elements) {
        if (!el.isTypeOnly) info.imports.set(el.name.text, [target, (el.propertyName ?? el.name).text]);
      }
    } else if (ts.isExportDeclaration(st)) {
      if (st.isTypeOnly) continue;
      const clause = st.exportClause;
      if (target && !clause) info.reexports.push(['*', target, '*']);
      if (clause && ts.isNamedExports(clause)) for (const el of clause.elements) {
        const local = (el.propertyName ?? el.name).text;
        if (target) info.reexports.push([el.name.text, target, local]);
        else info.exports.set(el.name.text, local);
      }
    } else if (ts.isExportAssignment(st) && ts.isIdentifier(st.expression)) {
      info.exports.set('default', st.expression.text);
    } else if ((ts.isFunctionDeclaration(st) || ts.isClassDeclaration(st)) && st.name) {
      declare(st.name.text, st, isExported(st), isDefault(st));
    } else if (ts.isVariableStatement(st)) {
      for (const d of st.declarationList.declarations) if (ts.isIdentifier(d.name)) declare(d.name.text, d, isExported(st), false);
    } else if (!ts.isInterfaceDeclaration(st) && !ts.isTypeAliasDeclaration(st)) {
      info.top.push(st);
    }
  }
  return info;
}

/**
 * `file:declaration` of every top-level declaration reached from `entry`: the entry's statements
 * are roots, and a reached declaration reaches every declaration it references by identifier (a
 * JSX tag is one), resolved through its own file's declarations and imports. Type positions,
 * strings and comments reach nothing. Run-time conditions are not evaluated.
 */
export function reachedDeclarations(sources: Sources, entry: string): Set<string> {
  const infos = new Map<string, FileInfo>();
  const info = (f: string) => infos.get(f) ?? (infos.set(f, fileInfo(f, sources)), infos.get(f)!);
  const reached = new Set<string>();
  const topDone = new Set<string>();
  const queue: [string, ts.Node][] = [];
  const reachFile = (f: string) => {
    if (topDone.has(f)) return;
    topDone.add(f);
    for (const n of info(f).top) queue.push([f, n]);
  };
  const reachDecl = (f: string, name: string) => {
    if (reached.has(`${f}:${name}`)) return;
    reached.add(`${f}:${name}`);
    reachFile(f);
    for (const n of info(f).decls.get(name) ?? []) queue.push([f, n]);
  };
  const reachExport = (f: string, name: string, depth = 0): void => {
    const i = info(f);
    reachFile(f);
    const local = i.exports.get(name);
    if (local !== undefined) return reachLocal(f, local, depth);
    for (const [as, target, imported] of i.reexports) {
      if (depth < 20 && (as === name || as === '*')) reachExport(target, as === '*' ? name : imported, depth + 1);
    }
  };
  const reachLocal = (f: string, name: string, depth = 0) => {
    const i = info(f);
    const imp = i.imports.get(name);
    if (i.decls.has(name)) reachDecl(f, name);
    else if (Array.isArray(imp)) reachExport(imp[0], imp[1], depth + 1);
  };
  for (const name of info(entry).decls.keys()) reachDecl(entry, name);
  reachFile(entry);
  while (queue.length > 0) {
    const [f, node] = queue.pop()!;
    walk(node, n => {
      if (ts.isTypeNode(n) || ts.isImportTypeNode(n)) return false;
      if (!ts.isIdentifier(n)) return;
      const p = n.parent;
      if (ts.isPropertyAccessExpression(p) && p.name === n) return;
      if ((ts.isPropertyAssignment(p) || ts.isMethodDeclaration(p) || ts.isPropertyDeclaration(p)) && p.name === n) return;
      if ((ts.isBindingElement(p) && p.propertyName === n) || ts.isJsxAttribute(p)) return;
      const ns = info(f).namespaces.get(n.text);
      if (ns && ts.isPropertyAccessExpression(p) && p.expression === n) reachExport(ns, p.name.text);
      else if (ns) for (const name of info(ns).exports.keys()) reachExport(ns, name);
      else reachLocal(f, n.text);
    });
  }
  return reached;
}

/** Local names of the exported components (PascalCase functions, consts and classes) of a file. */
export function componentExports(file: string, text: string): string[] {
  const i = fileInfo(file, { [file]: text });
  return [...new Set(i.exports.values())].filter(local => /^[A-Z][a-z]/.test(local) && i.decls.has(local));
}
