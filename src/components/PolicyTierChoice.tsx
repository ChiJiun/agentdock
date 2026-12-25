import { useEffect, useId, useRef, useState } from 'react';
import rules from '../../crates/agentdock-policy/src/tier/builtin_tier_rules.json';
import { useLocale, useT } from '../i18n/context';
import type { Locale } from '../i18n/language';
import type { MessageKey } from '../i18n/messages';
import type { DeclarationStatus } from '../ipc/contract';
import type { TierAssessmentView, TierEvidenceView } from '../ipc/projectTier';
import { TIERS, tierLabel } from './PolicyTierBadge';

/** A new `DeclarationStatus` without a text fails `npm run typecheck` here. */
export const DECLARATION_KEYS: Record<DeclarationStatus, MessageKey> = {
  absent: 'tier.declaration.absent',
  not_read_untrusted: 'tier.declaration.not_read_untrusted',
  valid: 'tier.declaration.valid',
  invalid: 'tier.declaration.invalid',
  too_large: 'tier.declaration.too_large',
};

/** The text of a built-in rule comes from the rule table itself, the detector's own file. */
function ruleText(ruleId: string, locale: Locale): string | undefined {
  const message = rules.rules.find(r => r.id === ruleId)?.message;
  return locale === 'zh-TW' ? message?.zh_tw : message?.en_us;
}

export interface PolicyTierChoiceProps {
  assessment: TierAssessmentView;
  /** A refusal of the last attempt; it gets the focus. */
  notice?: string;
  busy: boolean;
  /** For a folder that is not a project yet: `current` is then the tier it would start from. */
  registering?: boolean;
  onConfirm: (tier: number, confirmLower: boolean) => void;
  onBack: () => void;
}

/**
 * The assessment and the user's choice (P2-10 §5): never preselects a tier below the current one, and a lower tier is
 * sent only after a second confirmation. Repository text is rendered as text. There is no `<form>`, so Enter in the
 * list submits nothing, and no button that saves gets the focus on its own.
 */
export function PolicyTierChoice({ assessment, notice, busy, registering = false, onConfirm, onBack }: PolicyTierChoiceProps) {
  const tr = useT();
  const locale = useLocale();
  const group = useId();
  const { current, suggested, detector, declaration } = assessment;
  // The backend also lists a declaration it ignored, with the detector's tier; the declaration line below says why.
  const evidence = assessment.evidence.filter(entry => entry.signal !== 'declaration' || declaration.status === 'valid');
  const [tier, setTier] = useState(Math.max(current, suggested));
  const [lowering, setLowering] = useState(false);
  const noticeText = useRef<HTMLParagraphElement>(null);
  const warning = useRef<HTMLParagraphElement>(null);
  const options = useRef<HTMLFieldSetElement>(null);
  const wasLowering = useRef(false);

  useEffect(() => {
    if (notice !== undefined && !busy) noticeText.current?.focus();
  }, [notice, busy]);
  useEffect(() => {
    if (lowering) warning.current?.focus();
    else if (wasLowering.current) options.current?.querySelector<HTMLElement>('input:checked')?.focus();
    wasLowering.current = lowering;
  }, [lowering]);

  const currentKey: MessageKey = !registering ? 'tier.current' : current > 2 ? 'tier.currentPrevious' : 'tier.currentNew';
  return <>
    {notice !== undefined && <p className="adapter-error" role="alert" tabIndex={-1} ref={noticeText}>{notice}</p>}
    <p>{tr(currentKey, { tier: tierLabel(tr, current) })}<br/>{tr('tier.suggested', { tier: tierLabel(tr, suggested) })}</p>
    {assessment.conflict && <p className="adapter-warning" data-tier-conflict>{tr('tier.conflict', { declared: declaration.tier ?? '', detector })}</p>}
    <div>
      <strong>{tr('tier.evidence')}</strong>
      {evidence.length === 0
        ? <p>{tr('tier.evidenceNone')}</p>
        : <ul className="tier-evidence">{evidence.map((entry, i) => <Evidence key={i} entry={entry} locale={locale}/>)}</ul>}
      {assessment.evidence_truncated && <p>{tr('tier.evidenceTruncated')}</p>}
      {assessment.listing_truncated && <p>{tr('tier.listingTruncated')}</p>}
      <p data-tier-declaration={declaration.status}>{tr(DECLARATION_KEYS[declaration.status], { tier: declaration.tier ?? '' })}
        {assessment.declaration_reason !== undefined && <> <q>{assessment.declaration_reason}</q></>}</p>
    </div>
    <fieldset className="tier-options" ref={options}>
      <legend>{tr('tier.choose')}</legend>
      {TIERS.map(t => <label key={t}>
        <input type="radio" name={group} value={t} checked={tier === t} disabled={busy || lowering} onChange={() => setTier(t)}/>
        {tierLabel(tr, t)}
      </label>)}
      <small>{tr('tier.effect')}</small>
      {tier === 4 && <small>{tr('tier.designReview')}</small>}
    </fieldset>
    {lowering && <p className="adapter-warning" role="alert" tabIndex={-1} ref={warning}>{tr(current > 3 ? 'tier.lower.warning' : 'tier.lower.same')}</p>}
    <div className="composer-buttons dialog-actions" aria-busy={busy}>
      {lowering ? <>
        <button key="lower" type="button" className="secondary-button" disabled={busy} onClick={() => onConfirm(tier, true)}>{tr(busy ? 'tier.saving' : 'tier.lower.confirm', { tier })}</button>
        <button key="keep" type="button" className="secondary-button" disabled={busy} onClick={() => setLowering(false)}>{tr('tier.lower.back')}</button>
      </> : <>
        <button key="save" type="button" className="primary-button" disabled={busy || (!registering && tier === current)}
          onClick={() => { if (tier < current) setLowering(true); else onConfirm(tier, false); }}>
          {tr(registering ? (busy ? 'projects.add.adding' : 'projects.add.submit') : busy ? 'tier.saving' : 'tier.save')}
        </button>
        <button key="back" type="button" className="secondary-button" disabled={busy} onClick={onBack}>{tr(registering ? 'tier.back' : 'projects.cancel')}</button>
      </>}
    </div>
  </>;
}

function Evidence({ entry, locale }: { entry: TierEvidenceView; locale: Locale }) {
  const tr = useT();
  const text = entry.signal === 'declaration' ? tr('tier.evidenceDeclaration') : ruleText(entry.rule_id, locale) ?? entry.rule_id;
  return <li>
    {tr('projects.list.tier', { tier: entry.tier })} · {text}
    {entry.path !== undefined && <> <code>{entry.path}</code></>}
    {entry.detail !== undefined && <> <code>{entry.detail}</code></>}
  </li>;
}
