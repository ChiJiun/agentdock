import { describe, expect, it } from 'vitest';
import schema from '../../docs/contracts/schema/agentdock.schema.json';
import * as contract from './contract';

/**
 * Every `as const` mirror of `contract.ts` and the schema node it mirrors (JSON pointer): an
 * `enum`, or a `oneOf` of objects tagged by a `kind` const.
 */
const MIRRORS: Record<string, string> = {
  CONFIG_VALUE_STATUSES: '/$defs/ConfigValue/properties/status',
  CONFIG_VALUE_SOURCES: '/$defs/ConfigValue/properties/source',
  ACCEPTANCE_STATUSES: '/$defs/AcceptanceItem/properties/status',
  VERIFICATION_KINDS: '/$defs/AcceptanceItem/properties/verification',
  POLICY_CLASSES: '/$defs/PolicyClass',
  APPROVAL_SOURCES: '/$defs/ApprovalSource',
  APPROVAL_STATES: '/$defs/ApprovalState',
  CHECK_STATES: '/$defs/CheckState',
  CHECK_ORIGINS: '/$defs/CheckOrigin',
  TASK_STATES: '/$defs/TaskState',
  RESUME_PHASES: '/$defs/ResumePhase',
  INTERRUPTION_REASONS: '/$defs/InterruptionReason',
  ATTENTION_KINDS: '/$defs/AttentionKind',
  ATTENTION_REASONS: '/$defs/AttentionReason',
  SESSION_ROLES: '/$defs/SessionRole',
  SESSION_STATES: '/$defs/SessionState',
  REVIEW_VERDICTS: '/$defs/SessionReviewVerdictRecordedPayload/properties/verdict',
  REVIEW_VERDICT_ERRORS: '/$defs/SessionReviewVerdictRecordedPayload/properties/error',
  RECONCILE_FINDINGS: '/$defs/OperationReconciledPayload/properties/finding',
  OPERATION_KINDS: '/$defs/OperationKind',
  DECLARATION_STATUSES: '/$defs/DeclarationState/properties/status',
  TIER_SIGNAL_KINDS: '/$defs/TierEvidence/properties/signal',
};

function at(pointer: string): unknown {
  return pointer
    .split('/')
    .slice(1)
    .reduce<unknown>((node, key) => (node as Record<string, unknown>)[key.replace(/~1/g, '/').replace(/~0/g, '~')], schema);
}

type SchemaNode = { enum?: string[]; oneOf?: { properties: { kind: { const: string } } }[] };

function values(pointer: string): string[] {
  const node = at(pointer) as SchemaNode;
  if (node.enum) return node.enum;
  if (node.oneOf) return node.oneOf.map(branch => branch.properties.kind.const);
  throw new Error(`${pointer} has neither enum nor oneOf`);
}

describe('contract mirrors (CONVENTIONS §0 rule 10 (a))', () => {
  it('mirrors_equal_schema_enums', () => {
    for (const [name, pointer] of Object.entries(MIRRORS)) {
      const mirrored = (contract as Record<string, unknown>)[name];
      expect(Array.isArray(mirrored), name).toBe(true);
      const want = values(pointer);
      expect(new Set(mirrored as string[]), name).toEqual(new Set(want));
      expect((mirrored as string[]).length, `${name} has duplicates`).toBe(want.length);
    }
  });

  it('every_exported_array_is_checked', () => {
    const exported = Object.entries(contract)
      .filter(([, value]) => Array.isArray(value))
      .map(([name]) => name)
      .sort();
    expect(exported).toEqual(Object.keys(MIRRORS).sort());
  });
});
