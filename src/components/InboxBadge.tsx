import type { useT } from '../i18n/context';
import type { InboxCounts } from '../ipc/attention';

const waiting = (counts: InboxCounts) => counts.needs_reply + counts.needs_review;

/** The accessible name of the bell; null: the inbox has not been read yet. */
export function badgeLabel(tr: ReturnType<typeof useT>, counts: InboxCounts | null): string {
  if (counts === null) return tr('inbox.label.unread');
  return waiting(counts) === 0
    ? tr('inbox.label.nothing', { background: counts.background })
    : tr('inbox.label.waiting', { reply: counts.needs_reply, review: counts.needs_review, background: counts.background });
}

/** On the bell, hidden from assistive technology: `badgeLabel` says it. Background work is shown but never counted. */
export function InboxBadge({ counts }: { counts: InboxCounts }) {
  const count = waiting(counts);
  const reply = counts.needs_reply > 0;
  return <>
    {count > 0 && <span className={`bell-count ${reply ? 'bell-count-reply' : 'bell-count-review'}`} aria-hidden="true">{reply ? '!' : ''}{count > 99 ? '99+' : count}</span>}
    {counts.background > 0 && <span className="bell-running" aria-hidden="true"/>}
  </>;
}
