import { useT } from '../i18n/context';
import type { MessageKey } from '../i18n/messages';

export const TIERS = [0, 1, 2, 3, 4] as const;

/** "Tier 2 · Team product". */
export function tierLabel(tr: ReturnType<typeof useT>, tier: number): string {
  return tr('tier.label', { tier, name: tr(`tier.name.${tier}` as MessageKey) });
}

/** The policy tier of a project (`ProjectView.policy_tier`); tier 4 adds the design review hint. */
export function PolicyTierBadge({ tier }: { tier: number }) {
  const tr = useT();
  return <span data-tier-badge={tier}>
    <span className="tier-badge">{tierLabel(tr, tier)}</span>
    {tier === 4 && <> <small>{tr('tier.designReview')}</small></>}
  </span>;
}
