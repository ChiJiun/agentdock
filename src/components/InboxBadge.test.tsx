import { describe, expect, it } from 'vitest';
import { renderToStaticMarkup } from 'react-dom/server';
import { t, type MessageKey } from '../i18n/messages';
import type { Locale } from '../i18n/language';
import type { InboxCounts } from '../ipc/attention';
import { InboxBadge, badgeLabel } from './InboxBadge';

const counts = (needs_reply: number, needs_review: number, background: number): InboxCounts => ({ needs_reply, needs_review, background });
const label = (locale: Locale, c: InboxCounts | null) => badgeLabel((key: MessageKey, vars) => t(locale, key, vars), c);
function badge(c: InboxCounts) {
  const box = document.createElement('div');
  box.innerHTML = renderToStaticMarkup(<InboxBadge counts={c}/>);
  return { count: box.querySelector('.bell-count'), running: box.querySelector('.bell-running') };
}

describe('InboxBadge', () => {
  it('badge_hidden_when_nothing_waits', () => {
    const { count, running } = badge(counts(0, 0, 5));
    expect(count).toBeNull();
    expect(running).not.toBeNull();
    expect(label('en-US', counts(0, 0, 5))).toBe('Inbox: nothing needs you, 5 running in background');
    expect(badge(counts(0, 0, 0)).running).toBeNull();
  });

  it('badge_review_only_outlined', () => {
    const { count } = badge(counts(0, 2, 0));
    expect(count!.textContent).toBe('2');
    expect(count!.classList.contains('bell-count-review')).toBe(true);
    expect(count!.classList.contains('bell-count-reply')).toBe(false);
  });

  it('badge_reply_has_bang', () => {
    const { count } = badge(counts(1, 2, 7));
    expect(count!.textContent).toBe('!3');
    expect(count!.classList.contains('bell-count-reply')).toBe(true);
    expect(count!.getAttribute('aria-hidden')).toBe('true');
  });

  it('badge_caps_at_99_plus', () => {
    expect(badge(counts(100, 0, 0)).count!.textContent).toBe('!99+');
    expect(badge(counts(0, 99, 0)).count!.textContent).toBe('99');
  });

  it('badge_labels_en_and_zh', () => {
    expect(label('en-US', counts(1, 2, 3))).toBe('Inbox: 1 to answer, 2 to review, 3 running in background');
    expect(label('zh-TW', counts(1, 2, 3))).toBe('收件匣：1 個需要回覆、2 個待檢視、3 個背景執行中');
    expect(label('zh-TW', counts(0, 0, 3))).toBe('收件匣：沒有需要你處理的事、3 個背景執行中');
    expect(label('en-US', null)).toBe('Inbox: not read yet');
    expect(label('zh-TW', null)).toBe('收件匣：尚未讀取');
  });
});
