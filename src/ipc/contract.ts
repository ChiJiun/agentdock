/**
 * Schema enums the frontend needs as literal types, mirrored once (CONVENTIONS §0 rule 10 (a)).
 * Authority: `docs/contracts/schema/agentdock.schema.json`; `contract.test.ts` checks every array
 * here against its JSON pointer, and that no array is left unchecked.
 */

/** `/$defs/AcceptanceItem/properties/status` (P2-8c). */
export const ACCEPTANCE_STATUSES = ['failing', 'claimed', 'passed'] as const;
export type AcceptanceStatus = typeof ACCEPTANCE_STATUSES[number];

/** The `kind` consts of `/$defs/AcceptanceItem/properties/verification/oneOf` (P2-8c). */
export const VERIFICATION_KINDS = ['check', 'manual'] as const;
export type VerificationKind = typeof VERIFICATION_KINDS[number];
