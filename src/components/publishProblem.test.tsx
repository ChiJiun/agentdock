import { describe, expect, it } from 'vitest';
import { renderToStaticMarkup } from 'react-dom/server';
import fixture from '../../src-tauri/tests/fixtures/ipc/publish_view.json';
import { PublishDetails, problemText } from './publishProblem';
import { LanguageProvider } from '../i18n/context';
import { SUPPORTED_LOCALES } from '../i18n/language';
import { catalogs, t, type MessageKey } from '../i18n/messages';
import { PUBLISH_ERROR_CODES, publishFailureOf, type PublishFailure } from '../ipc/publish';
import { TASK_ERROR_CODES } from '../ipc/tasks';

const en = (key: MessageKey, vars?: Record<string, string | number>) => t('en-US', key, vars);
const RAW = 'raw backend text';

function details(failure: PublishFailure): HTMLElement {
  const box = document.createElement('div');
  box.innerHTML = renderToStaticMarkup(<LanguageProvider locale="en-US"><PublishDetails failure={failure}/></LanguageProvider>);
  return box;
}

describe('publishProblem', () => {
  it('every_publish_code_gives_its_error_and_its_fix', () => {
    for (const locale of SUPPORTED_LOCALES) {
      for (const code of PUBLISH_ERROR_CODES) {
        const text = problemText((key, vars) => t(locale, key, vars), { code, message: RAW }, 'publish');
        expect(text).toContain(catalogs[locale][`publish.error.${code}`]);
        expect(text).toContain(catalogs[locale][`publish.fix.${code}`]);
        expect(text).not.toContain(RAW);
      }
    }
  });

  it('an_unknown_publish_error_never_shows_the_raw_message', () => {
    for (const err of [{ code: 'brand_new', message: RAW }, new Error(RAW), RAW, null, undefined]) {
      expect(problemText(en, err, 'publish')).toBe(en('publish.error.unknown'));
    }
  });

  it('task_codes_use_the_task_texts_first_then_the_publish_texts', () => {
    const own: Record<string, string> = { transition_refused: en('pr.error.changed'), ci_not_accepted: en('ci.notAccepted') };
    for (const code of TASK_ERROR_CODES) {
      expect(problemText(en, { code, message: RAW }, 'task'), code).toBe(own[code] ?? en(`tasks.error.${code}`, { message: RAW }));
    }
    for (const [code, text] of Object.entries(own)) expect(problemText(en, { code, message: RAW }, 'task'), code).toBe(text);
    expect(problemText(en, { code: 'starting' }, 'task')).toBe(en('tasks.error.starting'));
    expect(problemText(en, { code: 'gh_failed' }, 'task')).toBe(`${en('publish.error.gh_failed')} ${en('publish.fix.gh_failed')}`);
    expect(problemText(en, { code: 'brand_new', message: RAW }, 'task')).toBe(en('tasks.error.unknown', { message: RAW }));
    expect(problemText(en, undefined, 'task')).toBe(en('tasks.error.unknown', { message: 'undefined' }));
  });

  it('details_are_text_and_name_every_field', () => {
    const evil = '<img src=x onerror="alert(1)">.env';
    const commit = 'b'.repeat(40);
    const box = details({ code: 'sensitive_files_in_range', files: [{ path: evil, commit }, { path: 'key.pem' }], filesOmitted: 4 });
    expect(box.querySelector('img')).toBeNull();
    expect([...box.querySelectorAll('li')].map(li => li.textContent)).toEqual([`${evil} ${'b'.repeat(12)}`, 'key.pem', 'and 4 more']);
    const committed = details(publishFailureOf(fixture.errors.committed)!);
    expect(committed.textContent).toContain('Branch: agentdock/task-1');
    expect(committed.textContent).toContain(`Commit: ${'d'.repeat(12)}`);
    expect(committed.querySelector('ul')).toBeNull();
    expect(details({ code: 'gh_failed' }).childElementCount).toBe(0);
  });
});
