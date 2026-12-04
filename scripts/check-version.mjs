// Release version consistency check (P9-1). Dev tooling only; no dependencies beyond node:*.
//
// Usage: node scripts/check-version.mjs [tag]
// Exit 0 when package.json, src-tauri/Cargo.toml and src-tauri/tauri.conf.json agree (and, when a
// tag is given, equal the tag without the leading "v" and the tag has the alpha release format);
// otherwise print every problem to stderr and exit 1.
//
// `AGENTDOCK_ROOT` overrides the repository root (used by the tests only).
import { readFileSync } from 'node:fs';
import { join, dirname, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const PACKAGE_JSON = 'package.json';
const CARGO_TOML = 'src-tauri/Cargo.toml';
const ROOT_CARGO_TOML = 'Cargo.toml';
const TAURI_CONF = 'src-tauri/tauri.conf.json';

// Same pattern as the `on.push.tags` filter of .github/workflows/release.yml.
const ALPHA_TAG = /^v[0-9]+\.[0-9]+\.[0-9]+-alpha\.[0-9]+$/;

function readText(rootDir, rel, problems) {
  try {
    return readFileSync(join(rootDir, rel), 'utf8');
  } catch (e) {
    problems.push(`${rel}: cannot read file (${e.code ?? 'error'}: file missing or unreadable)`);
    return null;
  }
}

function readJsonVersion(rootDir, rel, problems) {
  const text = readText(rootDir, rel, problems);
  if (text === null) return null;
  let parsed;
  try {
    parsed = JSON.parse(text);
  } catch {
    problems.push(`${rel}: not valid JSON`);
    return null;
  }
  if (typeof parsed.version !== 'string' || parsed.version === '') {
    problems.push(`${rel}: no string "version" field`);
    return null;
  }
  return parsed.version;
}

// Returns the lines of one top-level TOML table (header excluded), or null if absent.
// Only `[name]` headers are recognised; that is enough for Cargo manifests we control.
function tomlTableLines(text, table) {
  const lines = text.split(/\r?\n/);
  const out = [];
  let inside = false;
  let found = false;
  for (const line of lines) {
    const header = /^\s*\[([^\[\]]+)\]\s*(#.*)?$/.exec(line);
    if (header) {
      inside = header[1].trim() === table;
      found = found || inside;
      continue;
    }
    if (/^\s*\[\[/.test(line)) {
      inside = false;
      continue;
    }
    if (inside) out.push(line);
  }
  return found ? out : null;
}

// Plain `version = "x"` -> "x"; `version.workspace = true` / `version = { workspace = true }`
// -> { workspace: true }; anything else -> null.
function tomlVersionEntry(lines) {
  for (const line of lines) {
    const plain = /^\s*version\s*=\s*"([^"]*)"\s*(#.*)?$/.exec(line);
    if (plain) return plain[1];
    if (
      /^\s*version\.workspace\s*=\s*true\s*(#.*)?$/.test(line) ||
      /^\s*version\s*=\s*\{\s*workspace\s*=\s*true\s*\}\s*(#.*)?$/.test(line)
    ) {
      return { workspace: true };
    }
  }
  return null;
}

function readCargoVersion(rootDir, problems) {
  const text = readText(rootDir, CARGO_TOML, problems);
  if (text === null) return null;
  const pkg = tomlTableLines(text, 'package');
  const entry = pkg === null ? null : tomlVersionEntry(pkg);
  if (entry === null) {
    problems.push(`${CARGO_TOML}: no version found in the [package] table`);
    return null;
  }
  if (typeof entry === 'string') return entry;
  // `version.workspace = true`: the value lives in the root manifest's [workspace.package].
  const rootText = readText(rootDir, ROOT_CARGO_TOML, problems);
  if (rootText === null) return null;
  const wsLines = tomlTableLines(rootText, 'workspace.package');
  const wsEntry = wsLines === null ? null : tomlVersionEntry(wsLines);
  if (typeof wsEntry !== 'string') {
    problems.push(
      `${CARGO_TOML}: version is inherited from the workspace but ${ROOT_CARGO_TOML} has no ` +
        '[workspace.package] version',
    );
    return null;
  }
  return wsEntry;
}

/** @returns {{ packageJson: string|null, cargoToml: string|null, tauriConf: string|null, problems: string[] }} */
export function readVersions(rootDir) {
  const problems = [];
  return {
    packageJson: readJsonVersion(rootDir, PACKAGE_JSON, problems),
    cargoToml: readCargoVersion(rootDir, problems),
    tauriConf: readJsonVersion(rootDir, TAURI_CONF, problems),
    problems,
  };
}

/** @returns {{ ok: boolean, problems: string[] }} */
export function checkVersions(versions, tag) {
  const problems = [...(versions.problems ?? [])];
  const entries = [
    [PACKAGE_JSON, versions.packageJson],
    [CARGO_TOML, versions.cargoToml],
    [TAURI_CONF, versions.tauriConf],
  ];
  const known = entries.filter(([, v]) => v !== null && v !== undefined);
  if (known.length > 0) {
    const reference = known[0][1];
    for (const [file, value] of known.slice(1)) {
      if (value !== reference) {
        problems.push(
          `${file}: version "${value}" differs from ${known[0][0]} version "${reference}"`,
        );
      }
    }
  }
  if (tag !== undefined) {
    if (!ALPHA_TAG.test(tag)) {
      problems.push(
        `tag "${tag}": does not match the alpha release tag format ` +
          'v<major>.<minor>.<patch>-alpha.<n> (for example v0.1.0-alpha.1)',
      );
    } else {
      const wanted = tag.slice(1);
      for (const [file, value] of known) {
        if (value !== wanted) {
          problems.push(`tag "${tag}": ${file} version "${value}" is not "${wanted}"`);
        }
      }
    }
  }
  return { ok: problems.length === 0, problems };
}

function main() {
  const here = dirname(fileURLToPath(import.meta.url));
  const rootDir = process.env.AGENTDOCK_ROOT ? resolve(process.env.AGENTDOCK_ROOT) : join(here, '..');
  const tag = process.argv[2];
  const result = checkVersions(readVersions(rootDir), tag);
  if (!result.ok) {
    for (const p of result.problems) console.error(`version check: ${p}`);
    process.exit(1);
  }
  console.log(`version check: ok${tag ? ` (${tag})` : ''}`);
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  main();
}
