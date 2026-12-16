import { invoke } from '@tauri-apps/api/core';
import { isTauri } from './commands';

// Project registry (P2-9b). The Rust `ProjectView` in `src-tauri/src/commands/projects.rs` is the
// authority; the shape and the error codes are checked against
// `src-tauri/tests/fixtures/ipc/project_view.json` by `projects.test.ts`.

export const PROJECT_ERROR_CODES = [
  'not_found', 'not_repo_root', 'already_registered', 'nested_path', 'unknown_project',
  'has_open_tasks', 'bad_name', 'untrusted_repo_config', 'git_failed', 'store_failed',
] as const;
export type ProjectErrorCode = typeof PROJECT_ERROR_CODES[number];

/** Absent optional fields are omitted by Rust (never `null`, CONVENTIONS §3). */
export interface ProjectView {
  project_id: string;
  name: string;
  local_path: string;
  remote_origin?: string;
  default_branch?: string;
  policy_tier: number;
  created_at: string;
}

function optionalString(v: unknown): boolean {
  return v === undefined || typeof v === 'string';
}

export function isProjectView(v: unknown): v is ProjectView {
  if (typeof v !== 'object' || v === null) return false;
  const o = v as Record<string, unknown>;
  return typeof o.project_id === 'string' && typeof o.name === 'string' &&
    typeof o.local_path === 'string' && optionalString(o.remote_origin) &&
    optionalString(o.default_branch) && Number.isInteger(o.policy_tier) &&
    typeof o.created_at === 'string';
}

function requireTauri(command: string) {
  if (!isTauri()) throw new Error(`${command} unavailable: not running inside Tauri`);
}

/** Live projects, ordered by name. */
export async function projectsList(): Promise<ProjectView[]> {
  requireTauri('projects_list');
  const result: unknown = await invoke('projects_list');
  if (!Array.isArray(result) || !result.every(isProjectView)) {
    throw new Error('projects_list returned an unexpected shape');
  }
  return result;
}

/** `path` is sent exactly as typed; the backend trims and canonicalizes it. */
export async function projectRegister(path: string, name?: string): Promise<ProjectView> {
  requireTauri('project_register');
  const result: unknown = await invoke('project_register', { path, name: name ?? null });
  if (!isProjectView(result)) throw new Error('project_register returned an unexpected shape');
  return result;
}

/** Forgets the project; files and Git data are not touched. */
export async function projectRemove(projectId: string): Promise<void> {
  requireTauri('project_remove');
  await invoke('project_remove', { projectId });
}
