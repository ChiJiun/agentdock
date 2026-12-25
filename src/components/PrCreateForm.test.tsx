import { describe, expect, it, vi } from 'vitest';

const tauri = vi.hoisted(() => ({ invoke: vi.fn(), listeners: [] as Array<(e: { payload: unknown }) => void> }));
vi.mock('@tauri-apps/api/core', () => ({ invoke: tauri.invoke }));
vi.mock('@tauri-apps/api/event', () => ({
  listen: (_name: string, handler: (e: { payload: unknown }) => void) => {
    tauri.listeners.push(handler);
    return Promise.resolve(() => { tauri.listeners.splice(tauri.listeners.indexOf(handler), 1); });
  },
}));
import { act } from 'react';
import publishFixture from '../../src-tauri/tests/fixtures/ipc/publish_view.json';
import source from './PrCreateForm.tsx?raw';
import { catalogs, t } from '../i18n/messages';
import type { PrCiStatusView } from '../ipc/ci';
import { PR_STATES, type PrPreview } from '../ipc/publish';
import { ID, deferred, prPanelHarness, prTask, refusal } from '../testing/prPanel';
import { PR_VIEW, PULL_REQUEST, PUSHED_SHA, ciView, operation } from '../testing/prStatus';

const h = prPanelHarness(tauri);
const PUSHED: PrCiStatusView = { ...PR_VIEW, pushed_sha: PUSHED_SHA };
const WITH_PR: PrCiStatusView = { ...PUSHED, pull_request: PULL_REQUEST };
const WAITING: PrCiStatusView = { ...PUSHED, task_state: 'awaiting_approval', open_operations: [operation('pr_create', 'recorded')] };
const SHOWN = publishFixture.views.preview as PrPreview;
const CREATED = publishFixture.views.pull_request;
const DIGEST = 'b'.repeat(64);
const preview = () => h.panel()!.querySelector<HTMLElement>('.pr-preview');
const primary = () => [...h.panel()!.querySelectorAll('.primary-button')].map(b => b.textContent);

/** A pushed branch without a pull request; the backend shows `answer`, or what it was given. */
async function ready(answer: Partial<PrPreview> = {}) {
  h.status = PUSHED;
  h.handlers.task_pr_preview = args => ({ ...SHOWN, title: args.title, body: args.body, base: args.base ?? 'main', draft: args.draft, digest: DIGEST, ...answer });
  await h.show(prTask());
}
async function previewed(answer: Partial<PrPreview> = {}) {
  await ready(answer);
  await h.click(h.button('Preview'));
  expect(preview()).not.toBeNull();
}

describe('form and preview', () => {
  it('create_needs_a_preview', async () => {
    await ready();
    expect(h.steps()).toEqual(['Done', 'Needs you', 'Not started']);
    expect(h.field('Title')!.value).toBe('Fix the parser');
    expect(h.button('Create pull request')).toBeUndefined();
    expect(primary()).toEqual(['Preview']);
    await h.click(h.button('Preview'));
    expect(h.calls('task_pr_preview')).toStrictEqual([{ taskId: ID, title: 'Fix the parser', body: '', draft: false }]);
    expect(primary()).toEqual(['Create pull request']);
    expect(h.calls('task_create_pr')).toHaveLength(0);
  });

  it('edit_after_preview_needs_a_new_preview', async () => {
    await ready();
    await h.type('Description', 'first');
    await h.click(h.button('Preview'));
    await h.click(h.button('Back to editing'));
    expect(document.activeElement).toBe(h.field('Title'));
    expect(h.field('Description')!.value).toBe('first');
    expect(h.button('Create pull request')).toBeUndefined();
    await h.type('Description', 'second');
    await h.click(h.button('Preview'));
    expect(preview()!.querySelector('pre')!.textContent).toBe('second');
  });

  it('create_sends_the_snapshot_and_its_digest', async () => {
    await ready();
    await h.type('Title', '修正 parser');
    await h.type('Description', 'Line one\n\n- 第二行\n');
    await h.type('Target branch', ' develop ');
    await h.click(h.field('Create as a draft')!);
    await h.click(h.button('Preview'));
    const sent = { taskId: ID, title: '修正 parser', body: 'Line one\n\n- 第二行\n', base: 'develop', draft: true };
    expect(h.calls('task_pr_preview')).toStrictEqual([sent]);
    expect(h.text()).toContain('It will be a draft');
    h.works.get(ID)!.form = { title: 'never previewed', body: '', base: '', draft: false };
    await h.storeChanged();
    h.handlers.task_create_pr = () => { h.status = WITH_PR; return CREATED; };
    await h.click(h.button('Create pull request'));
    expect(h.calls('task_create_pr')).toStrictEqual([{ ...sent, shownDigest: DIGEST }]);
    expect(h.steps()).toEqual(['Done', 'Done', 'Needs you']);
  });

  it('preview_shows_the_returned_text_in_full', async () => {
    const start = '<script>alert(1)</script> \u202Eabc\u200B\r\n# not Markdown\n';
    const body = start + '字'.repeat(65_536 - start.length);
    await ready({ title: 'returned\u2066 title', body, base: 'release', draft: true });
    await h.type('Title', 'typed title');
    await h.click(h.button('Preview'));
    const box = preview()!;
    expect(box.querySelector('pre')!.textContent).toBe(body.replace('\u202E', '⟨U+202E⟩').replace('\u200B', '⟨U+200B⟩'));
    expect(box.querySelector('.pr-preview-title')!.textContent).toBe('returned⟨U+2066⟩ title');
    expect(box.textContent).toContain('agentdock/task-1 → release');
    expect(box.textContent).toContain('o/r');
    expect(box.textContent).toContain('It will be a draft');
    expect(box.textContent).not.toContain('typed title');
    expect(box.textContent).toContain('contains invisible or right-to-left characters');
    expect(box.querySelector('script, a, h1')).toBeNull();
    // jsdom drops `unicode-bidi` from the style object.
    expect(source).toMatch(/unicodeBidi: 'isolate'/);
    // The box scrolls: the keyboard must reach it.
    expect(box.querySelector('pre')!.tabIndex).toBe(0);
    expect(document.activeElement).toBe(box);
  });

  it('ordinary_text_has_no_warning_and_an_empty_description_is_named', async () => {
    await previewed({ title: '修正：parser（二）' });
    expect(preview()!.textContent).toContain('No description.');
    expect(preview()!.textContent).toContain('It will be ready for review');
    expect(preview()!.textContent).not.toContain('invisible');
  });

  it('limits_count_characters_not_utf16_units', async () => {
    await ready();
    for (const [label, value, good] of [
      ['Title', '😀'.repeat(256), true], ['Title', '😀'.repeat(257), false], ['Title', '  ', false], ['Title', 'x', true],
      ['Description', '😀'.repeat(65_536), true], ['Description', '😀'.repeat(65_537), false],
    ] as const) {
      await h.type(label, value);
      expect(h.button('Preview')!.disabled, `${label} ${value.length}`).toBe(!good);
      expect(h.field(label)!.getAttribute('aria-invalid')).toBe(String(!good));
      expect(h.text().includes('256 characters'), `${label} ${value.length}`).toBe(!good);
    }
    await act(async () => { h.panel()!.querySelector('form')!.dispatchEvent(new Event('submit', { bubbles: true, cancelable: true })); });
    expect(h.calls('task_pr_preview')).toHaveLength(0);
  });

  it('a_title_with_a_line_break_is_refused', async () => {
    h.status = PUSHED;
    await h.show(prTask('pr', { title: 'one\ntwo' }));
    expect(h.button('Preview')!.disabled).toBe(true);
  });

  it('a_refused_preview_keeps_the_form', async () => {
    await ready();
    const wait = deferred();
    h.handlers.task_pr_preview = () => wait.promise;
    await h.type('Description', 'has a secret');
    await h.click(h.button('Preview'));
    expect(h.text()).toContain('Preparing the preview…');
    expect(h.button('Preview')!.disabled).toBe(true);
    expect((h.field('Description') as HTMLTextAreaElement).readOnly).toBe(true);
    await act(async () => wait.reject(refusal('secret_in_text')));
    await h.settle();
    expect(h.alertText()).toContain('looks like a secret');
    expect(h.buttons()).toEqual(['Preview']);
    expect(h.field('Description')!.value).toBe('has a secret');
    expect((h.field('Description') as HTMLTextAreaElement).readOnly).toBe(false);
    expect(h.button('Preview')!.disabled).toBe(false);
  });

  it('nothing_can_be_sent_while_the_status_is_unknown', async () => {
    await previewed();
    h.status = () => { throw refusal('internal'); };
    await h.storeChanged();
    expect(h.button('Create pull request')!.disabled).toBe(true);
    await h.click(h.button('Back to editing'));
    expect(h.button('Preview')!.disabled).toBe(true);
    await h.type('Description', 'still editable');
    expect(h.field('Description')!.value).toBe('still editable');
  });

  it('every_control_has_a_name_in_both_languages', async () => {
    for (const locale of ['en-US', 'zh-TW'] as const) {
      h.works = new Map();
      h.status = PUSHED;
      h.handlers.task_pr_preview = () => SHOWN;
      await h.show(prTask('pr', { task_id: `task_${locale}` }), [], locale);
      const controls = [...h.panel()!.querySelectorAll<HTMLInputElement>('input, textarea')];
      expect(controls).toHaveLength(4);
      for (const control of controls) expect(control.labels?.[0]?.textContent?.trim(), locale).toBeTruthy();
      await h.click(h.button(t(locale, 'pr.preview')));
      expect(document.getElementById(preview()!.getAttribute('aria-labelledby')!)!.textContent).toBe(t(locale, 'pr.preview.heading'));
      expect(h.button(t(locale, 'pr.create'))).toBeTruthy();
    }
    for (const key of Object.keys(catalogs['en-US']).filter(k => k.startsWith('pr.'))) {
      expect((catalogs['zh-TW'] as Record<string, string>)[key], key).toBeTruthy();
    }
  });
});

describe('creating', () => {
  it('waits_for_the_approval_with_the_text_in_view_and_sends_once', async () => {
    const wait = deferred();
    await previewed({ body: 'the whole body' });
    h.handlers.task_create_pr = () => wait.promise;
    const create = h.button('Create pull request')!;
    // Enter held down since "Preview" must not send.
    expect(create.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', repeat: true, bubbles: true, cancelable: true }))).toBe(false);
    await act(async () => { create.click(); create.click(); });
    expect(h.calls('task_create_pr')).toHaveLength(1);
    expect(h.text()).toContain('Creating the pull request…');
    expect(h.steps()[1]).toBe('In progress');
    h.status = WAITING;
    await h.show(prTask('awaiting_approval'));
    expect(h.text()).toContain('Waiting for your approval below.');
    expect(h.steps()).toEqual(['Done', 'Needs you', 'Not started']);
    expect(preview()!.textContent).toContain('the whole body');
    expect(h.buttons()).toEqual([]);
    await h.settle();
    expect(document.activeElement).toBe(h.panel());
    h.status = PUSHED;
    await act(async () => wait.reject(refusal('approval_denied')));
    await h.show(prTask('pr'));
    expect(h.alertText()).toContain('You denied the approval.');
    await h.settle();
    expect(document.activeElement).toBe(h.panel()!.querySelector('[role="alert"]'));
    expect(h.button('Create pull request')!.disabled).toBe(false);
  });

  it('preview_changed_refetches_and_does_not_create', async () => {
    await previewed({ base: 'main' });
    h.handlers.task_pr_preview = () => ({ ...SHOWN, base: 'trunk', digest: 'c'.repeat(64) });
    h.handlers.task_create_pr = () => { throw refusal('pr_preview_changed'); };
    await h.click(h.button('Create pull request'));
    expect(h.calls('task_create_pr')).toHaveLength(1);
    expect(h.calls('task_pr_preview')).toHaveLength(2);
    expect(h.calls('task_pr_preview')[1]).toStrictEqual(h.calls('task_pr_preview')[0]);
    expect(h.alertText()).toContain('no longer the one you were shown');
    expect(preview()!.textContent).toContain('trunk');
    h.handlers.task_create_pr = () => { h.status = WITH_PR; return CREATED; };
    await h.click(h.button('Create pull request'));
    expect(h.calls('task_create_pr')[1]!.shownDigest).toBe('c'.repeat(64));
  });

  it('an_outdated_preview_goes_away_when_no_new_one_can_be_read', async () => {
    await previewed();
    h.handlers.task_pr_preview = () => { throw refusal('gh_timeout'); };
    h.handlers.task_create_pr = () => { throw refusal('pr_preview_changed'); };
    await h.click(h.button('Create pull request'));
    expect(preview()).toBeNull();
    expect(h.alertText()).toContain('no longer the one you were shown');
    expect(h.button('Preview')!.disabled).toBe(false);
  });

  it('base_locked_offers_the_locked_base', async () => {
    for (const command of ['task_pr_preview', 'task_create_pr']) {
      h.works = new Map();
      await h.show(prTask('running'));
      await ready();
      await h.type('Target branch', 'develop');
      await h.type('Description', 'kept');
      if (command === 'task_create_pr') await h.click(h.button('Preview'));
      h.handlers[command] = () => { throw refusal('pr_base_locked', publishFixture.errors.base_locked.data); };
      await h.click(h.button(command === 'task_create_pr' ? 'Create pull request' : 'Preview'));
      expect(h.alertText(), command).toContain('another base branch cannot be used');
      await h.click(h.button('Use main'));
      expect(h.field('Target branch')!.value, command).toBe('main');
      expect(h.field('Description')!.value).toBe('kept');
      expect(document.activeElement).toBe(h.field('Target branch'));
      expect(h.alertText()).toBe('');
      expect(h.button('Create pull request')).toBeUndefined();
    }
  });

  it('draft_survives_task_switch_and_is_dropped_after_success', async () => {
    const other = prTask('running', { task_id: 'task_other' });
    await ready();
    await h.type('Description', 'half written');
    await h.show(other, [prTask()]);
    expect(h.panel()).toBeNull();
    await h.show(prTask(), [other]);
    expect(h.field('Description')!.value).toBe('half written');
    await h.click(h.button('Preview'));
    await h.show(other, [prTask()]);
    await h.show(prTask(), [other]);
    expect(preview()!.textContent).toContain('half written');
    h.handlers.task_create_pr = () => { h.status = WITH_PR; return CREATED; };
    await h.click(h.button('Create pull request'));
    expect(preview()).toBeNull();
    expect(h.works.get(ID)!.form).toBeUndefined();
    expect(h.works.get(ID)!.preview).toBeUndefined();
  });

  it('created_reused_and_every_state_are_named', async () => {
    const own = { open: 'open', draft: 'draft', closed: 'closed', merged: 'merged', unread: 'could not be read' };
    for (const state of [...PR_STATES, undefined]) {
      for (const reused_existing of [false, true]) {
        h.works = new Map();
        await h.show(prTask('running'));
        await previewed();
        h.handlers.task_create_pr = () => { h.status = WITH_PR; return { ...PULL_REQUEST, reused_existing, ...(state && { state }) }; };
        await h.click(h.button('Create pull request'));
        expect(h.text()).toContain(`Its state on GitHub at that time: ${own[state ?? 'unread']}.`);
        expect(h.text().includes('The title and description entered now were not used.')).toBe(reused_existing);
        expect(h.text().includes('The pull request was created.')).toBe(!reused_existing);
      }
    }
  });

  it('the_result_is_still_named_after_the_step_to_ci', async () => {
    await previewed();
    h.handlers.task_create_pr = () => { h.status = ciView({ kind: 'pending' }); return { ...CREATED, reused_existing: true }; };
    await h.click(h.button('Create pull request'));
    await h.show(prTask('ci'));
    expect(h.text()).toContain('An existing pull request is used.');
    expect(h.text()).toContain('CI is running.');
    await h.show(prTask('interrupted', { interruption: { reason: 'user_paused', phase: 'ci' } }));
    await h.show(prTask('ci'));
    expect(h.text()).not.toContain('An existing pull request is used.');
  });

  it('an_unknown_result_offers_only_the_lookup', async () => {
    await previewed();
    h.handlers.task_create_pr = () => { h.status = { ...PUSHED, open_operations: [operation('pr_create', 'outcome_unknown')] }; throw refusal('outcome_unknown'); };
    await h.click(h.button('Create pull request'));
    expect(h.buttons()).toEqual(['Check result']);
  });
});
