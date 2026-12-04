import { invoke } from '@tauri-apps/api/core';
import { isTauri } from './commands';

// IPC-only value lists (P5-4), each checked against src-tauri/tests/fixtures/ipc/env_report.json
// by EnvironmentPanel.test.tsx; the Rust side is `agentdock_integrations::env_check`.
export const PROBES = ['git', 'git_bash', 'claude_git_bash_path', 'pwsh', 'windows_powershell', 'node', 'wsl'] as const; // probes
export const PROBE_STATUSES = ['found', 'missing', 'unusable'] as const; // statuses
export const SEVERITIES = ['blocking', 'advisory', 'info'] as const; // severities
export const ENV_REASONS = [
  'not_found', 'git_not_found', 'git_root_unknown', 'path_not_found', 'not_bash_exe', 'version_unreadable', 'version_too_old',
] as const; // reasons; messages.ts has one `env.reason.<key>` per value
export type Probe = typeof PROBES[number];
export type ProbeStatus = typeof PROBE_STATUSES[number];
export type Severity = typeof SEVERITIES[number];
export type EnvReason = typeof ENV_REASONS[number];

/** Rust omits empty optional fields (CONVENTIONS §3: never `null`). */
export interface ProbeResult {
  probe: Probe;
  status: ProbeStatus;
  severity: Severity;
  path?: string;
  version?: string;
  distribution?: string;
  reason?: EnvReason;
  used_by: string[];
}
/** `unreadable_files`: AgentDock's own settings files that exist but could not be read (counted as empty). */
export interface EnvReport { os: string; probes: ProbeResult[]; platform_skipped_checks: string[]; unreadable_files: string[]; }

const isOneOf = <T extends string>(list: readonly T[], v: unknown): v is T => typeof v === 'string' && (list as readonly string[]).includes(v);
const optString = (v: unknown) => v === undefined || typeof v === 'string';
const strings = (v: unknown) => Array.isArray(v) && v.every(s => typeof s === 'string');

export function isEnvReport(v: unknown): v is EnvReport {
  if (typeof v !== 'object' || v === null) return false;
  const o = v as Record<string, unknown>;
  return typeof o.os === 'string' && strings(o.platform_skipped_checks) && strings(o.unreadable_files) && Array.isArray(o.probes) && o.probes.every(p => {
    if (typeof p !== 'object' || p === null) return false;
    const r = p as Record<string, unknown>;
    return isOneOf(PROBES, r.probe) && isOneOf(PROBE_STATUSES, r.status) && isOneOf(SEVERITIES, r.severity) &&
      optString(r.path) && optString(r.version) && optString(r.distribution) &&
      (r.reason === undefined || isOneOf(ENV_REASONS, r.reason)) && strings(r.used_by);
  });
}

/** Tauri command `environment_report`: read-only, installs nothing. */
export async function environmentReport(): Promise<EnvReport> {
  if (!isTauri()) {
    throw new Error('environment_report unavailable: not running inside Tauri');
  }
  const result: unknown = await invoke('environment_report');
  if (!isEnvReport(result)) {
    throw new Error('environment_report returned an unexpected shape');
  }
  return result;
}

/**
 * Vendor install pages (docs/dev/windows-environment.md). Shown as selectable text, not links:
 * the app has no way to open the system browser yet (Tauri drops `target="_blank"` without a
 * new-window handler, and the opener plugin is not allowed), so the user copies the address.
 */
export const INSTALL_LINKS: Partial<Record<Probe, string>> = {
  git: 'https://git-scm.com/install/windows',
  git_bash: 'https://code.claude.com/docs/en/setup',
  claude_git_bash_path: 'https://code.claude.com/docs/en/setup',
  pwsh: 'https://learn.microsoft.com/en-us/powershell/scripting/install/install-powershell-on-windows',
  node: 'https://nodejs.org/en/download',
};

/** A probe that is not `found`. */
export const failed = (p: ProbeResult) => p.status !== 'found';

/**
 * The probes the composer warns about: a failed `blocking` probe, or a failed `advisory` probe
 * used by the chosen adapter (by any configured adapter while no adapter is chosen). Blocking
 * probes come first.
 */
export function warnedProbes(report: EnvReport, adapterId?: string): ProbeResult[] {
  return report.probes.filter(p => failed(p) && (p.severity === 'blocking' ||
    (p.severity === 'advisory' && (adapterId === undefined ? p.used_by.length > 0 : p.used_by.includes(adapterId)))))
    .sort((a, b) => SEVERITIES.indexOf(a.severity) - SEVERITIES.indexOf(b.severity));
}
