import { useT } from '../i18n/context';

/**
 * Sticky banner shown while a pending approval card is off screen (UX-54). "Show" only moves
 * focus to the card heading (the caller does that); the banner never decides anything.
 *
 * The visually hidden `aria-live="assertive"` region is the only assertive region in the app
 * (UX-52). It is rendered even while the banner is hidden and written only through `announcement`,
 * which the caller sets when a new approval appears; a region that is inserted together with its
 * text is often not announced.
 */
export function ApprovalBanner({ count, summary, onShow, announcement = '', visible = true }: {
  count: number;
  summary: string;
  onShow: () => void;
  announcement?: string;
  visible?: boolean;
}) {
  const tr = useT();
  return <>
    <div className="visually-hidden" aria-live="assertive" aria-atomic="true">{announcement}</div>
    {visible && count > 0 && <div className="approval-banner" role="status">
      <span>{summary}</span>
      <button type="button" className="approval-show" onClick={onShow}>{tr('approval.show')}</button>
    </div>}
  </>;
}
