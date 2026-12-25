import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const tauri = vi.hoisted(() => ({ invoke: vi.fn() }));
vi.mock('@tauri-apps/api/core', () => ({ invoke: tauri.invoke }));
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import rules from '../../crates/agentdock-policy/src/tier/builtin_tier_rules.json';
import fixture from '../../src-tauri/tests/fixtures/ipc/project_tier_view.json';
import { PolicyTierDialog, tierErrorText } from './PolicyTierDialog';
import { DECLARATION_KEYS } from './PolicyTierChoice';
import { PolicyTierBadge } from './PolicyTierBadge';
import { LanguageProvider } from '../i18n/context';
import type { Locale } from '../i18n/language';
import { t } from '../i18n/messages';
import { DECLARATION_STATUSES } from '../ipc/contract';
import { TIER_ERROR_CODES, isTierAssessmentView, type TierAssessmentView } from '../ipc/projectTier';

(globalThis as typeof globalThis & { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
const internals = window as unknown as Record<string, unknown>;

function view(overrides: Partial<TierAssessmentView> = {}): TierAssessmentView {
  const value: unknown = { ...structuredClone(fixture.view), ...overrides };
  if (!isTierAssessmentView(value)) throw new Error('not a TierAssessmentView');
  return value;
}

let assess: () => unknown;
let set: () => unknown;
let root: Root | undefined;
let container: HTMLDivElement | undefined;

async function render(locale: Locale = 'en-US') {
  container = document.createElement('div');
  document.body.appendChild(container);
  root = createRoot(container);
  const onChanged = vi.fn();
  const onClose = vi.fn();
  await act(async () => {
    root?.render(<LanguageProvider locale={locale}><PolicyTierDialog projectId="prj_1" projectName="<i>Repo</i>" onChanged={onChanged} onClose={onClose}/></LanguageProvider>);
  });
  return { page: container, onChanged, onClose };
}
const button = (page: HTMLElement, name: string) => [...page.querySelectorAll<HTMLButtonElement>('button')].find(b => b.textContent === name)!;
const press = (page: HTMLElement, name: string) => act(async () => { button(page, name).click(); });
const pick = (page: HTMLElement, tier: number) => act(async () => { page.querySelector<HTMLInputElement>(`input[value="${tier}"]`)!.click(); });
const picked = (page: HTMLElement) => page.querySelector<HTMLInputElement>('input:checked')!.value;
const sets = () => tauri.invoke.mock.calls.filter(c => c[0] === 'project_tier_set').map(c => c[1]);

beforeEach(() => {
  internals.__TAURI_INTERNALS__ = {};
  assess = () => view();
  set = () => 3;
  tauri.invoke.mockReset();
  tauri.invoke.mockImplementation(async (command: string) => command === 'project_tier_assess' ? assess() : set());
});
afterEach(() => {
  act(() => root?.unmount());
  root = undefined;
  container?.remove();
  container = undefined;
  delete internals.__TAURI_INTERNALS__;
});

describe('PolicyTierDialog', () => {
  it('shows both tiers, the evidence with the rule text, and the declaration, all as text', async () => {
    assess = () => view({ evidence: [{ ...fixture.view.evidence[0]!, path: '<img src=x onerror=alert(1)>' } as TierAssessmentView['evidence'][number]] });
    for (const locale of ['en-US', 'zh-TW'] as const) {
      const { page } = await render(locale);
      const text = page.textContent!;
      const rule = rules.rules.find(r => r.id === 'builtin.payments_auth')!.message;
      expect(text).toContain(locale === 'zh-TW' ? rule.zh_tw : rule.en_us);
      expect(text).toContain('<img src=x onerror=alert(1)>');
      expect(text).toContain('npm: stripe');
      expect(text).toContain('只有文件 <b>docs</b>');
      expect(text).toContain('<i>Repo</i>');
      expect(page.querySelector('img, b, i')).toBeNull();
      expect(text).toContain(t(locale, 'tier.listingTruncated'));
      act(() => root?.unmount());
      page.remove();
    }
  });

  it('shows a looser declaration as a conflict with both tiers and does not preselect it', async () => {
    assess = () => view({ current: 3, upgrade_suggested: false });
    const { page } = await render();
    expect(page.querySelector('[data-tier-conflict]')!.textContent).toBe('The repository\'s declaration asks for tier 0, looser than the detector\'s 3. It is not applied.');
    expect(page.querySelector('.tier-evidence')!.textContent).toContain(t('en-US', 'tier.evidenceDeclaration'));
    expect(picked(page)).toBe('3');
  });

  it.each([[2, 3, 3], [4, 2, 4], [2, 0, 2], [2, 2, 2]])('with current %i and suggested %i preselects %i', async (current, suggested, want) => {
    assess = () => view({ current, suggested, detector: suggested, conflict: false, upgrade_suggested: suggested > current });
    const { page } = await render();
    expect(picked(page)).toBe(String(want));
    expect(button(page, 'Save tier').disabled).toBe(want === current);
  });

  it('records a stricter tier with the digest that was shown, then closes', async () => {
    const { page, onChanged, onClose } = await render();
    expect(sets()).toEqual([]);
    await press(page, 'Save tier');
    expect(sets()).toEqual([{ projectId: 'prj_1', tier: 3, shownDigest: fixture.view.digest, confirmLower: false }]);
    expect(onChanged).toHaveBeenCalledTimes(1);
    expect(onClose).toHaveBeenCalledTimes(1);
  });

  it('lowering asks a second time, without focusing the button that lowers, and can be taken back', async () => {
    assess = () => view({ current: 4, upgrade_suggested: false });
    const { page } = await render();
    await pick(page, 2);
    await press(page, 'Save tier');
    expect(sets()).toEqual([]);
    const warning = page.querySelector<HTMLElement>('[role="alert"]')!;
    expect(warning.textContent).toBe('Lowering the tier lets policy rules approve more without asking you.');
    expect(document.activeElement).toBe(warning);
    await press(page, 'Choose again');
    expect(page.querySelector('[role="alert"]')).toBeNull();
    expect(picked(page)).toBe('2');
    expect(sets()).toEqual([]);

    await press(page, 'Save tier');
    await press(page, 'Lower to tier 2');
    expect(sets()).toEqual([{ projectId: 'prj_1', tier: 2, shownDigest: fixture.view.digest, confirmLower: true }]);
  });

  it.each([[3, 2], [2, 1]])('does not claim that lowering from %i to %i changes approvals', async (current, lower) => {
    assess = () => view({ current, upgrade_suggested: false });
    const { page } = await render();
    await pick(page, lower);
    await press(page, 'Save tier');
    expect(page.querySelector('[role="alert"]')!.textContent).toMatch(/behave the same in this version/);
    expect(sets()).toEqual([]);
  });

  it('says in both languages that only tier 4 changes approvals, with the name the approval settings use', () => {
    for (const locale of ['en-US', 'zh-TW'] as const) {
      const effect = t(locale, 'tier.effect');
      expect(effect).toMatch(/Tiers 0 to 3 behave the same|等級 0 到 3 在這個版本的行為相同/);
      expect(effect).toContain(t(locale, 'approvals.class.command'));
      expect(t(locale, 'tier.lower.same')).toMatch(/Tiers 0 to 3|等級 0 到 3/);
    }
  });

  it.each(['invalid', 'too_large'] as const)('an ignored declaration (%s) is not listed as a reason for the suggestion', async status => {
    const declared = fixture.view.evidence.find(e => e.signal === 'declaration')! as TierAssessmentView['evidence'][number];
    assess = () => view({ evidence: [{ ...declared, tier: 3 }], declaration: { status }, declaration_reason: undefined, conflict: false });
    const { page } = await render();
    expect(page.querySelector('.tier-evidence')).toBeNull();
    expect(page.querySelector(`[data-tier-declaration="${status}"]`)!.textContent).toContain('ignored');
  });

  it('Enter in the list of tiers saves nothing', async () => {
    const { page } = await render();
    const radio = page.querySelector<HTMLInputElement>('input:checked')!;
    expect(radio.form).toBeNull();
    await act(async () => { radio.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true })); });
    expect(sets()).toEqual([]);
  });

  it.each(['assessment_changed', 'lower_not_confirmed', 'tier_unchanged'])('%s assesses again and shows why', async code => {
    const { page, onClose } = await render();
    set = () => { throw { code, message: 'x' }; };
    assess = () => view({ suggested: 4, detector: 4, digest: 'new' });
    await press(page, 'Save tier');
    const alert = page.querySelector<HTMLElement>('[role="alert"]')!;
    expect(alert.textContent).toBe(tierErrorText((key, vars) => t('en-US', key, vars), { code, message: 'x' }));
    expect(document.activeElement).toBe(alert);
    expect(picked(page)).toBe('4');
    expect(onClose).not.toHaveBeenCalled();
    set = () => 4;
    await press(page, 'Save tier');
    expect(sets().at(-1)).toMatchObject({ tier: 4, shownDigest: 'new' });
  });

  it('another refusal keeps the choice and its message, and a failed assessment can be tried again', async () => {
    const { page, onChanged } = await render();
    await pick(page, 4);
    set = () => { throw { code: 'store_failed', message: 'x' }; };
    await press(page, 'Save tier');
    expect(picked(page)).toBe('4');
    expect(page.querySelector('[role="alert"]')!.textContent).toBe(t('en-US', 'projects.error.store_failed'));
    expect(onChanged).not.toHaveBeenCalled();
    act(() => root?.unmount());
    page.remove();

    assess = () => { throw { code: 'not_found', message: 'x' }; };
    const second = await render();
    expect(second.page.querySelector('[role="alert"]')!.textContent).toBe('The project\'s folder does not exist or cannot be read.');
    assess = () => view();
    await press(second.page, 'Try again');
    expect(button(second.page, 'Save tier')).toBeDefined();
  });

  it('cannot be closed while the tier is being saved', async () => {
    let finish: (() => void) | undefined;
    const { page, onClose } = await render();
    set = () => new Promise<number>(resolve => { finish = () => resolve(3); });
    await press(page, 'Save tier');
    const dialog = page.querySelector('[role="dialog"]')!;
    await act(async () => { dialog.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true })); });
    expect(button(page, 'Cancel').disabled).toBe(true);
    expect(onClose).not.toHaveBeenCalled();
    await act(async () => { finish?.(); });
    expect(onClose).toHaveBeenCalledTimes(1);
  });

  it('has a text for every declaration status, error code and rule, in both languages', () => {
    for (const locale of ['en-US', 'zh-TW'] as const) {
      expect(new Set(DECLARATION_STATUSES.map(s => t(locale, DECLARATION_KEYS[s]))).size).toBe(DECLARATION_STATUSES.length);
      for (const code of TIER_ERROR_CODES) {
        const text = tierErrorText((key, vars) => t(locale, key, vars), { code, message: 'detail' });
        expect(text, `${locale} ${code}`).not.toBe(t(locale, 'projects.error.other', { detail: 'detail' }));
      }
    }
  });

  it('only the tier 4 badge asks for a design review', async () => {
    container = document.createElement('div');
    root = createRoot(container);
    for (const tier of [0, 1, 2, 3, 4]) {
      act(() => root?.render(<LanguageProvider locale="en-US"><PolicyTierBadge tier={tier}/></LanguageProvider>));
      expect(container.textContent!.includes('get a design review before merging'), String(tier)).toBe(tier === 4);
    }
  });
});
