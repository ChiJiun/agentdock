import { invoke } from '@tauri-apps/api/core';
import { isTauri } from './commands';

// Adapter settings and connection test (P3-6, P3-11). The shapes mirror `AdapterConfig` /
// `AdapterFile` / `Candidate` in crates/agentdock-acp/src/adapters.rs and `AdapterReport` /
// `LaunchPreview` in crates/agentdock-acp/src/adapters/probe.rs; the shared fixtures
// src-tauri/tests/fixtures/ipc/adapter_report.json and launch_preview.json check them on both sides.

/** IPC-only: adapter_report.json `stages`. */
export const PROBE_STAGES = ['spawn', 'initialize', 'new_session', 'done'] as const;
/** IPC-only: adapter_report.json `mode_statuses`. */
export const MODE_STATUSES = ['not_set', 'available', 'unavailable', 'forbidden'] as const;
/** IPC-only: adapter_report.json `report_error_codes`. */
export const REPORT_ERROR_CODES = ['spawn_failed', 'init_timeout', 'protocol_error', 'auth_required', 'exited', 'session_failed', 'agent_version_unsupported', 'agent_requires_builtin_entry'] as const;
/** IPC-only: adapter_report.json `antigravity.terms_version`. The confirmation screen writes it as `terms_ack_version` (P3-12 PR 2). */
export const ANTIGRAVITY_TERMS_VERSION = 1;

export type ProbeStage = typeof PROBE_STAGES[number];
export type ModeStatus = typeof MODE_STATUSES[number];
export type ReportErrorCode = typeof REPORT_ERROR_CODES[number];

export type Launch =
  | { type: 'executable'; program: string }
  | { type: 'node_script'; node: string; script: string };

export interface AdapterConfig {
  id: string;
  label: string;
  launch: Launch;
  args: string[];
  auth_env_names: string[];
  extra_env: [string, string][];
  /** Omitted by Rust when unset; `null` is sent to clear it. */
  permission_mode?: string | null;
  client_fs: boolean;
  /** Version of the Antigravity terms the user confirmed; omitted by Rust when unset (P3-12). */
  terms_ack_version?: number | null;
}

export interface AdapterFile {
  version: number;
  adapters: AdapterConfig[];
}

export interface AdapterList extends AdapterFile {
  /** Adapter id → the `adapter_*` code of why AgentDock refuses to start it (P3-12). */
  issues: Record<string, string>;
}

export interface Candidate {
  suggested: AdapterConfig;
  source: string;
}

export interface AdapterReportView {
  adapter_id: string;
  stage: ProbeStage;
  error_code: ReportErrorCode | null;
  agent_name: string | null;
  agent_version: string | null;
  protocol_version: number | null;
  auth_methods: { id: string; name: string | null }[];
  modes: string[];
  current_mode: string | null;
  current_mode_forbidden: boolean;
  saved_mode: string | null;
  saved_mode_status: ModeStatus;
  /** Already redacted by the backend; display only, as text. */
  stderr_tail: string | null;
  /** The failure shows stderr but the backend withheld it: never "the agent printed nothing". */
  stderr_withheld: boolean;
}

export interface LaunchPreview {
  program: string;
  args: string[];
  cwd_rule: string;
  env_names: string[];
  digest: string;
}

type Obj = Record<string, unknown>;
const isObj = (v: unknown): v is Obj => typeof v === 'object' && v !== null;
const isString = (v: unknown): v is string => typeof v === 'string';
const isStrings = (v: unknown): v is string[] => Array.isArray(v) && v.every(isString);
const nullable = (v: unknown, check: (x: unknown) => boolean) => v === null || check(v);
const oneOf = (list: readonly string[]) => (v: unknown) => (list as readonly unknown[]).includes(v);

export function isAdapterReportView(v: unknown): v is AdapterReportView {
  return isObj(v) &&
    isString(v.adapter_id) && oneOf(PROBE_STAGES)(v.stage) && nullable(v.error_code, oneOf(REPORT_ERROR_CODES)) &&
    nullable(v.agent_name, isString) && nullable(v.agent_version, isString) &&
    nullable(v.protocol_version, x => typeof x === 'number' && Number.isInteger(x)) &&
    Array.isArray(v.auth_methods) && v.auth_methods.every(m => isObj(m) && isString(m.id) && nullable(m.name, isString)) &&
    isStrings(v.modes) && nullable(v.current_mode, isString) && typeof v.current_mode_forbidden === 'boolean' &&
    nullable(v.saved_mode, isString) && oneOf(MODE_STATUSES)(v.saved_mode_status) &&
    nullable(v.stderr_tail, isString) && typeof v.stderr_withheld === 'boolean';
}

export function isLaunchPreview(v: unknown): v is LaunchPreview {
  return isObj(v) && isString(v.program) && isStrings(v.args) && isString(v.cwd_rule) &&
    isStrings(v.env_names) && isString(v.digest);
}

function isLaunch(v: unknown): v is Launch {
  if (!isObj(v)) return false;
  if (v.type === 'executable') return isString(v.program);
  return v.type === 'node_script' && isString(v.node) && isString(v.script);
}

function isAdapterConfig(v: unknown): v is AdapterConfig {
  return isObj(v) && isString(v.id) && isString(v.label) && isLaunch(v.launch) && isStrings(v.args) &&
    isStrings(v.auth_env_names) &&
    Array.isArray(v.extra_env) && v.extra_env.every(p => Array.isArray(p) && p.length === 2 && p.every(isString)) &&
    (v.permission_mode === undefined || nullable(v.permission_mode, isString)) && typeof v.client_fs === 'boolean' &&
    (v.terms_ack_version === undefined || nullable(v.terms_ack_version, x => typeof x === 'number'));
}

function requireTauri(command: string) {
  if (!isTauri()) throw new Error(`${command} unavailable: not running inside Tauri`);
}

export async function adaptersList(): Promise<AdapterList> {
  requireTauri('adapters_list');
  const result: unknown = await invoke('adapters_list');
  if (!isObj(result) || typeof result.version !== 'number' || !Array.isArray(result.adapters) || !result.adapters.every(isAdapterConfig)) {
    throw new Error('adapters_list returned an unexpected shape');
  }
  const issues = isObj(result.issues) ? Object.entries(result.issues).filter((e): e is [string, string] => isString(e[1])) : [];
  return { version: result.version, adapters: result.adapters as AdapterConfig[], issues: Object.fromEntries(issues) };
}

/** Suggestions only; nothing is written until the user confirms a save. Invalid items are dropped. */
export async function adaptersDiscover(): Promise<Candidate[]> {
  requireTauri('adapters_discover');
  const result: unknown = await invoke('adapters_discover');
  if (!Array.isArray(result)) throw new Error('adapters_discover returned an unexpected shape');
  return result.filter((c): c is Candidate => isObj(c) && isAdapterConfig(c.suggested) && isString(c.source));
}

/** What a launch of `config` would run. Pure on the backend: nothing is started or written. */
export async function adapterLaunchPreview(config: AdapterConfig): Promise<LaunchPreview> {
  requireTauri('adapter_launch_preview');
  const result: unknown = await invoke('adapter_launch_preview', { config });
  if (!isLaunchPreview(result)) throw new Error('adapter_launch_preview returned an unexpected shape');
  return result;
}

/** `shownDigests`: adapter id → digest of the preview the user confirmed, for every new or changed adapter. */
export async function adaptersSave(file: AdapterFile, shownDigests: Record<string, string>): Promise<void> {
  requireTauri('adapters_save');
  await invoke('adapters_save', { file, shownDigests });
}

const reports = new Map<string, AdapterReportView>();

/** Connection test of a saved adapter; the report is also kept by {@link lastAdapterReports}. */
export async function adapterTest(adapterId: string): Promise<AdapterReportView> {
  requireTauri('adapter_test');
  const result: unknown = await invoke('adapter_test', { adapterId });
  if (!isAdapterReportView(result)) throw new Error('adapter_test returned an unexpected shape');
  reports.set(result.adapter_id, result);
  return result;
}

/** In memory only (re-test after a restart): the last report per adapter id. */
export function lastAdapterReports(): ReadonlyMap<string, AdapterReportView> {
  return reports;
}

/** Drops the reports of adapters whose saved launch changed or that were removed. */
export function forgetAdapterReports(ids: readonly string[]): void {
  for (const id of ids) reports.delete(id);
}
