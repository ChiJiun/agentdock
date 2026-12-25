import { useT } from '../i18n/context';
import type { MessageKey } from '../i18n/messages';

export const TIERS = [0, 1, 2, 3, 4] as const;

/** "Tier 2 · Team product". */
export function tierLabel(tr: ReturnType<typeof useT>, tier: number): string {
  return tr('tier.label', { tier, name: tr(`tier.name.${tier}` as MessageKey) });
}

/** The policy tier of a project (`ProjectView.policy_tier`); tier 4 adds the design review hint. `compact` shows the number only. */
export function PolicyTierBadge({ tier, compact = false }: { tier: number; compact?: boolean }) {
  const tr = useT();
  if (compact) {
    const full = tier === 4 ? `${tierLabel(tr, tier)}. ${tr('tier.designReview')}` : tierLabel(tr, tier);
    return <span className="tier-badge" data-tier-badge={tier} title={full}>
      <span aria-hidden="true">{tr('projects.list.tier', { tier })}</span><span className="visually-hidden">{full}</span>
    </span>;
  }
  return <span data-tier-badge={tier}>
    <span className="tier-badge">{tierLabel(tr, tier)}</span>
    {tier === 4 && <> <small>{tr('tier.designReview')}</small></>}
  </span>;
}
