import { invoke } from '@tauri-apps/api/core';
import { isTauri } from './commands';
import { DECLARATION_STATUSES, TIER_SIGNAL_KINDS, type DeclarationStatus, type TierSignalKind } from './contract';

// Project policy tier (P2-10b). The Rust `TierAssessmentView` in
// `src-tauri/src/commands/project_tier.rs` is the authority; the shape and the error codes are
// checked against `src-tauri/tests/fixtures/ipc/project_tier_view.json` by `projectTier.test.ts`.

export const TIER_ERROR_CODES = [
  'unknown_project', 'assessment_changed', 'lower_not_confirmed', 'tier_unchanged', 'not_found', 'trust_failed',
  'store_failed', 'bad_tier',
] as const;
export type TierErrorCode = typeof TIER_ERROR_CODES[number];

/** `path` and `detail` are repository text: render them as text only. */
export interface TierEvidenceView {
  rule_id: string;
  signal: TierSignalKind;
  tier: number;
  path?: string;
  detail?: string;
}

/** Absent optional fields are omitted by Rust (never `null`, CONVENTIONS §3). */
export interface TierAssessmentView {
  current: number;
  suggested: number;
  detector: number;
  /** The declaration is valid and looser than the detector; it is then not applied. */
  conflict: boolean;
  upgrade_suggested: boolean;
  rules_version: string;
  evidence: TierEvidenceView[];
  evidence_truncated: boolean;
  listing_truncated: boolean;
  declaration: { status: DeclarationStatus; tier?: number; sha256?: string };
  declaration_reason?: string;
  /** Sent back with the user's choice. */
  digest: string;
}

/** The user's choice after an assessment; `confirmLower` only after the second confirmation. */
export interface TierChoice {
  tier: number;
  shownDigest: string;
  confirmLower: boolean;
}

function isTier(v: unknown): v is number {
  return Number.isInteger(v) && (v as number) >= 0 && (v as number) <= 4;
}

function optional(v: unknown, is: (v: unknown) => boolean): boolean {
  return v === undefined || is(v);
}

const isString = (v: unknown): v is string => typeof v === 'string';

function isEvidence(v: unknown): v is TierEvidenceView {
  if (typeof v !== 'object' || v === null) return false;
  const o = v as Record<string, unknown>;
  return isString(o.rule_id) && (TIER_SIGNAL_KINDS as readonly unknown[]).includes(o.signal) &&
    isTier(o.tier) && optional(o.path, isString) && optional(o.detail, isString);
}

function isDeclaration(v: unknown): boolean {
  if (typeof v !== 'object' || v === null) return false;
  const o = v as Record<string, unknown>;
  return (DECLARATION_STATUSES as readonly unknown[]).includes(o.status) &&
    optional(o.tier, isTier) && optional(o.sha256, isString);
}

export function isTierAssessmentView(v: unknown): v is TierAssessmentView {
  if (typeof v !== 'object' || v === null) return false;
  const o = v as Record<string, unknown>;
  return isTier(o.current) && isTier(o.suggested) && isTier(o.detector) &&
    [o.conflict, o.upgrade_suggested, o.evidence_truncated, o.listing_truncated].every(b => typeof b === 'boolean') &&
    isString(o.rules_version) && isString(o.digest) && isDeclaration(o.declaration) &&
    Array.isArray(o.evidence) && o.evidence.every(isEvidence) && optional(o.declaration_reason, isString);
}

async function assessment(command: string, args: Record<string, unknown>): Promise<TierAssessmentView> {
  if (!isTauri()) throw new Error(`${command} unavailable: not running inside Tauri`);
  const result: unknown = await invoke(command, args);
  if (!isTierAssessmentView(result)) throw new Error(`${command} returned an unexpected shape`);
  return result;
}

/** Assesses a folder that is not registered yet; `path` is sent exactly as typed. Writes nothing. */
export async function projectTierPreview(path: string): Promise<TierAssessmentView> {
  return assessment('project_tier_preview', { path });
}

/** Assesses a registered project. Writes nothing. */
export async function projectTierAssess(projectId: string): Promise<TierAssessmentView> {
  return assessment('project_tier_assess', { projectId });
}

/** Records the tier the user confirmed. */
export async function projectTierSet(projectId: string, choice: TierChoice): Promise<void> {
  if (!isTauri()) throw new Error('project_tier_set unavailable: not running inside Tauri');
  await invoke('project_tier_set', { projectId, ...choice });
}
