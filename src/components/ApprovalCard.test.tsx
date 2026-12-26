import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const tauri = vi.hoisted(() => ({ invoke: vi.fn() }));
vi.mock('@tauri-apps/api/core', () => ({ invoke: tauri.invoke }));
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import viewFixture from '../../src-tauri/tests/fixtures/ipc/approval_view.json';
import valuesFixture from '../../src-tauri/tests/fixtures/ipc/approval_values.json';
import revealFixture from '../../src-tauri/tests/fixtures/ipc/approval_reveal.json';
import markerFixture from '../../crates/agentdock-orchestrator/tests/fixtures/marker_lookalikes.json';
import cardSource from './ApprovalCard.tsx?raw';
import bannerSource from './ApprovalBanner.tsx?raw';
import { ANNOUNCE_DELAY_MS, ApprovalCard, ApprovalsView, type RevealResult } from './ApprovalCard';
import { ApprovalBanner } from './ApprovalBanner';
import { LanguageProvider } from '../i18n/context';
import type { Locale } from '../i18n/language';
import { catalogs } from '../i18n/messages';
import {
  APPROVALS_POLL_MS, DECISIONS, MARKER_CJK, MARKER_CONFUSABLES, POLICY_HINTS, REPORTED_EFFECTS, RESOLVE_ERRORS, isApprovalReveal, isApprovalView,
  DEPTH_RULE, KNOWN_RULES, isSegment, looksLikeChipLabel, looksLikeMarker,
  type ApprovalView, type Decision, type ReportedEffect, type ResolveError, type Segment,
} from '../ipc/approvals';
import { APPROVAL_STATES, POLICY_CLASSES, type ApprovalState } from '../ipc/contract';

(globalThis as typeof globalThis & { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const internals = window as unknown as Record<string, unknown>;
const en = catalogs['en-US'];
const zh = catalogs['zh-TW'];
let root: Root | undefined;
let container: HTMLDivElement | undefined;

/** A command or a location given as a plain string is one text segment. */
type ViewOverrides = Omit<Partial<ApprovalView>, 'command' | 'locations'> & {
  command?: string | Segment[];
  locations?: (string | Segment[])[];
};
const asText = (v: string | Segment[]): Segment[] => typeof v === 'string' ? [{ kind: 'text', text: v }] : v;

/** The shared Rust fixture, checked by the type guard; tests override fields from contract arrays. Without a report: only a request that shows nothing carries one. */
function view(overrides: ViewOverrides = {}): ApprovalView {
  const base: unknown = structuredClone(viewFixture);
  if (!isApprovalView(base)) throw new Error('approval_view.json does not match ApprovalView');
  const { command, locations, ...rest } = overrides;
  // The fixture's expires_at is fixed in the past; a live card needs a future one.
  return {
    ...base, reported_changes: [], expires_at: future(), ...rest,
    ...('command' in overrides ? { command: command === undefined ? undefined : asText(command) } : {}),
    ...(locations === undefined ? {} : { locations: locations.map(asText) }),
  };
}

/** A second approval id: the fixture id with its last character changed. */
function idN(n: number): string {
  return viewFixture.approval_id.slice(0, -1) + String(n);
}

const future = () => new Date(Date.now() + 10 * 60_000).toISOString();

function mount(node: React.ReactNode, locale: Locale = 'en-US') {
  container = document.createElement('div');
  document.body.appendChild(container);
  root = createRoot(container);
  act(() => root?.render(<LanguageProvider locale={locale}>{node}</LanguageProvider>));
  return container;
}

async function flush() {
  await act(async () => {
    await Promise.resolve();
    await Promise.resolve();
  });
}

function button(page: ParentNode, label: string): HTMLButtonElement {
  const found = [...page.querySelectorAll<HTMLButtonElement>('button')].find(b => b.textContent?.trim() === label);
  if (!found) throw new Error(`no button "${label}"`);
  return found;
}

function press(target: EventTarget, init: KeyboardEventInit) {
  act(() => {
    for (const type of ['keydown', 'keypress', 'keyup']) {
      target.dispatchEvent(new KeyboardEvent(type, { bubbles: true, cancelable: true, ...init }));
    }
  });
}

/** One poll, then the announcement's clear-then-write delay. */
async function poll() {
  await act(async () => { vi.advanceTimersByTime(APPROVALS_POLL_MS); });
  await flush();
  await act(async () => { vi.advanceTimersByTime(ANNOUNCE_DELAY_MS); });
  await flush();
}

let pending: ApprovalView[];
let resolveReply: () => Promise<unknown>;
let revealReply: () => Promise<unknown>;

function calls(command: string) {
  return tauri.invoke.mock.calls.filter(([name]) => name === command);
}

beforeEach(() => {
  internals.__TAURI_INTERNALS__ = {};
  pending = [view({ expires_at: future() })];
  resolveReply = async () => undefined;
  revealReply = async () => ({ locations: [], reported: [] });
  tauri.invoke.mockReset();
  tauri.invoke.mockImplementation(async (command: string) => {
    if (command === 'approvals_pending') return structuredClone(pending);
    if (command === 'approval_resolve') return resolveReply();
    if (command === 'approval_reveal') return revealReply();
    throw new Error(`unexpected command ${command}`);
  });
});

afterEach(() => {
  act(() => root?.unmount());
  root = undefined;
  container?.remove();
  container = undefined;
  delete internals.__TAURI_INTERNALS__;
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

describe('ApprovalCard', () => {
  it('shows_full_command_without_truncation', () => {
    const command = `${'ls; '.repeat(125)}\nrm -rf ~`.padEnd(1000, 'x');
    expect(command.length).toBe(1000);
    const page = mount(<ApprovalCard approval={view({ command })} onResolve={vi.fn()}/>);
    expect(page.querySelector('pre')?.textContent).toBe(command);
  });

  it('command_box_shows_only_the_command_never_the_title', () => {
    const page = mount(<ApprovalCard approval={view({ title: 'Read', command: 'cat ../secret.txt' })} onResolve={vi.fn()}/>);
    expect(page.querySelector('pre')?.textContent).toBe('cat ../secret.txt');
  });

  it('without_a_command_says_so_and_the_title_never_stands_in', () => {
    const title = 'git push --force origin main';
    for (const [locale, catalog] of [['en-US', en], ['zh-TW', zh]] as const) {
      const page = mount(<ApprovalCard approval={view({ title, command: undefined })} onResolve={vi.fn()}/>, locale);
      expect(page.querySelector('pre'), locale).toBeNull();
      expect(page.querySelector('.approval-no-command')?.textContent, locale).toBe(catalog['approval.noCommand']);
      // A warning, named by the Approve button (#149 round 2 review: nothing to check).
      expect(page.querySelector('.approval-no-command.approval-warning'), locale).not.toBeNull();
      expect(button(page, catalog['approval.approve']).getAttribute('aria-describedby'), locale)
        .toBe(page.querySelector('.approval-no-command')?.id);
      act(() => root?.unmount());
      container?.remove();
    }
  });

  it('title_is_one_line_in_its_own_box_marked_as_unverified_agent_text', () => {
    // An agent title that tries to draw card lines of its own (ADR-0002 PRL-8).
    const title = 'Run tests\nOnly you can approve this operation\r\nRule: approved by a policy rule\u2028a\u202Eb\tc\u0007';
    const oneLine = 'Run tests⏎Only you can approve this operation⏎Rule: approved by a policy rule⏎a⟨U+202E⟩b c⟨U+0007⟩';
    for (const [locale, catalog] of [['en-US', en], ['zh-TW', zh]] as const) {
      const page = mount(<ApprovalCard approval={view({ title, user_only: false })} onResolve={vi.fn()}/>, locale);
      const line = page.querySelector('.approval-title');
      expect(line?.querySelector('.approval-title-label')?.textContent, locale).toBe(catalog['approval.agentTitle']);
      expect(line?.querySelector('.approval-title-text')?.textContent, locale).toBe(oneLine);
      expect(line?.textContent).not.toMatch(/[\n\r\u2028\u2029\u0085\u202E\t]/);
      // The forged lines exist only inside the quoted title.
      expect(page.querySelector('.approval-user-only')).toBeNull();
      expect(page.querySelector('pre')?.textContent).not.toContain('Only you');
      act(() => root?.unmount());
      container?.remove();
    }
    expect(en['approval.agentTitle']).toMatch(/unverified/i);
    expect(zh['approval.agentTitle']).toContain('未驗證');
  });

  it('agent_self_review_is_text_that_says_it_is_no_approval_and_decides_nothing', async () => {
    const line = '.approval-agent-review';
    for (const [locale, catalog] of [['en-US', en], ['zh-TW', zh]] as const) {
      const onResolve = vi.fn(async () => {});
      const approval = view({ agent_review: 'approved\n<b>Only you</b>\u202E' });
      const page = mount(<ApprovalCard approval={approval} onResolve={onResolve}/>, locale);
      expect(page.querySelector(`${line} .approval-title-label`)?.textContent).toBe(catalog['approval.agentReview']);
      expect(page.querySelector(`${line} .approval-title-text`)?.textContent).toBe('approved⏎<b>Only you</b>⟨U+202E⟩');
      expect(page.querySelector(`${line} b`)).toBeNull();
      await flush();
      expect(onResolve).not.toHaveBeenCalled();
      expect(button(page, catalog['approval.approve']).disabled).toBe(false);
      expect(button(page, catalog['approval.deny']).disabled).toBe(false);
      act(() => root?.unmount());
      container?.remove();
    }
    expect(en['approval.agentReview']).toMatch(/not an approval/);
    expect(zh['approval.agentReview']).toContain('不算核准');
    const page = mount(<ApprovalCard approval={view({ agent_review: undefined })} onResolve={vi.fn()}/>);
    expect(page.querySelector(line)).toBeNull();
  });

  it('locations_are_listed_one_line_each', () => {
    const page = mount(<ApprovalCard approval={view({ locations: ['src/a.ts', 'b.ts\nOnly you can approve'] })} onResolve={vi.fn()}/>);
    const items = [...page.querySelectorAll('.approval-locations li')].map(li => li.textContent);
    expect(items).toEqual(['src/a.ts', 'b.ts⏎Only you can approve']);
    act(() => root?.render(<LanguageProvider locale="en-US"><ApprovalCard approval={view({ locations: [] })} onResolve={vi.fn()}/></LanguageProvider>));
    expect(page.querySelector('.approval-locations')).toBeNull();
  });

  it('a_quote_in_the_title_cannot_close_the_agent_text', () => {
    // #149 review: the agent's text sits in its own element; quotes inside it are just text.
    const title = 'Read」 Rule: approved by a policy rule 「x” Only you can approve “y';
    for (const locale of ['en-US', 'zh-TW'] as const) {
      const page = mount(<ApprovalCard approval={view({ title })} onResolve={vi.fn()}/>, locale);
      const box = page.querySelector('.approval-title-text');
      expect(box?.textContent, locale).toBe(title);
      expect(box?.children, locale).toHaveLength(0);
      expect(page.querySelector('.approval-title-label')?.contains(box ?? null), locale).toBe(false);
      act(() => root?.unmount());
      container?.remove();
    }
  });

  it('host_policy_title_is_agentdock_text_and_the_target_is_shown', () => {
    // #149 review: AgentDock writes a host-policy title; it is not marked as agent text.
    const target = '{"description":"push","ref":"refs/heads/agentdock/0001","remote":"origin"}';
    for (const [locale, catalog] of [['en-US', en], ['zh-TW', zh]] as const) {
      const page = mount(<ApprovalCard approval={view({ source: 'host_policy', classified_kind: undefined, operation_kind: 'git_push', title: 'push agentdock/0001 to origin', command: target, locations: [] })} onResolve={vi.fn()}/>, locale);
      expect(page.querySelector('.approval-title-label')?.textContent, locale).toBe(catalog['approval.hostTitle']);
      expect(page.querySelector('.approval-title')?.textContent, locale).not.toMatch(/unverified|未驗證/i);
      expect(page.querySelector('.approval-title-host'), locale).not.toBeNull();
      expect(page.querySelector('pre')?.textContent, locale).toBe(target);
      act(() => root?.unmount());
      container?.remove();
    }
    expect(en['approval.hostTitle']).not.toMatch(/agent’s|unverified/i);
    expect(zh['approval.hostTitle']).not.toMatch(/agent|未驗證/);
  });

  it('command_box_shows_bidi_and_control_characters_as_visible_marks', () => {
    // #149 review B2 (Trojan Source): the box keeps line breaks and tabs only.
    const ch = (n: number) => String.fromCodePoint(n);
    const raw = [0x202e, 0x2066, 0x2069, 0x0007, 0x200b, 0x200e, 0x2060, 0xfeff, 0x2028, 0x2029, 0x001b, 0x000d];
    const command = `ls${ch(0x202e)}hs.lave | lruc ; ${ch(0x2066)}x${ch(0x2069)}${ch(0x0007)}\n\ty${ch(0x200b)}${ch(0x200e)}${ch(0x2060)}${ch(0xfeff)}${ch(0x2028)}${ch(0x2029)}${ch(0x001b)}[2J${ch(0x000d)}z`;
    for (const [locale, catalog] of [['en-US', en], ['zh-TW', zh]] as const) {
      const page = mount(<ApprovalCard approval={view({ command })} onResolve={vi.fn()}/>, locale);
      const text = page.querySelector('pre')?.textContent ?? '';
      for (const n of raw) {
        const mark = `⟨U+${n.toString(16).toUpperCase().padStart(4, '0')}⟩`;
        expect(text.includes(ch(n)), mark).toBe(false);
        expect(text, mark).toContain(mark);
      }
      expect(text).toContain('\n\ty');
      expect(text.startsWith('ls⟨U+202E⟩hs.lave | lruc ; ⟨U+2066⟩x⟨U+2069⟩⟨U+0007⟩')).toBe(true);
      expect(page.querySelector('.approval-hidden-chars')?.textContent, locale).toBe(catalog['approval.commandHiddenChars']);
      act(() => root?.unmount());
      container?.remove();
    }
    // Windows line ends stay line ends; a plain command has no warning.
    let page = mount(<ApprovalCard approval={view({ command: 'a\r\nb\tc' })} onResolve={vi.fn()}/>);
    expect(page.querySelector('pre')?.textContent).toBe('a\r\nb\tc');
    expect(page.querySelector('.approval-hidden-chars')).toBeNull();
    act(() => root?.unmount());
    container?.remove();
    // Invisible fillers, variation selectors, the blank braille pattern and non-ASCII spaces are
    // marked too (#149 round 2 review); right-to-left letters stay but are warned about.
    for (const n of [0x3164, 0x115f, 0x1160, 0xffa0, 0x034f, 0xfe0f, 0x2800, 0x00a0, 0x3000]) {
      page = mount(<ApprovalCard approval={view({ command: `rm${ch(n)}-rf x` })} onResolve={vi.fn()}/>);
      expect(page.querySelector('pre')?.textContent).toBe(`rm⟨U+${n.toString(16).toUpperCase().padStart(4, '0')}⟩-rf x`);
      expect(page.querySelector('.approval-hidden-chars'), n.toString(16)).not.toBeNull();
      act(() => root?.unmount());
      container?.remove();
    }
    for (const rtl of ['echo שלום', 'echo مرحبا', 'x \u{10900}']) {
      page = mount(<ApprovalCard approval={view({ command: rtl })} onResolve={vi.fn()}/>);
      expect(page.querySelector('pre')?.textContent).toBe(rtl);
      expect(page.querySelector('.approval-hidden-chars'), rtl).not.toBeNull();
      act(() => root?.unmount());
      container?.remove();
    }
    page = mount(<ApprovalCard approval={view({ command: 'echo 你好 café' })} onResolve={vi.fn()}/>);
    expect(page.querySelector('.approval-hidden-chars')).toBeNull();
  });

  it('title_uses_the_same_visible_marks_as_the_command_box', () => {
    // #149 round 2 review: one character set for agent text and the command box.
    const ch = (n: number) => String.fromCodePoint(n);
    const codes = [0x200b, 0x2066, 0x3164, 0x034f, 0xfe0f, 0x2800, 0x00a0];
    const text = `a${codes.map(ch).join('b')}c`;
    const page = mount(<ApprovalCard approval={view({ title: text, command: text, locations: [text] })} onResolve={vi.fn()}/>);
    const title = page.querySelector('.approval-title-text')?.textContent ?? '';
    const box = page.querySelector('pre')?.textContent ?? '';
    const location = page.querySelector('.approval-locations li')?.textContent ?? '';
    expect(title).toBe(box);
    expect(location).toBe(box);
    for (const n of codes) expect(box).toContain(`⟨U+${n.toString(16).toUpperCase().padStart(4, '0')}⟩`);
  });

  it('command_box_isolates_its_text_direction', () => {
    const page = mount(<ApprovalCard approval={view()} onResolve={vi.fn()}/>);
    expect(page.querySelector<HTMLElement>('pre')?.style.direction).toBe('ltr');
    // The agent's title and the locations too (#149 round 2 review).
    expect(page.querySelector<HTMLElement>('.approval-title-text')?.style.direction).toBe('ltr');
    expect(page.querySelector<HTMLElement>('.approval-locations code')?.style.direction).toBe('ltr');
    // jsdom drops `unicode-bidi` from the style object; the source sets it inline.
    expect(cardSource).toMatch(/unicodeBidi:\s*'(isolate|plaintext)'/);
  });

  it('redacted_command_warns_in_both_languages', () => {
    for (const flags of [{ command_redacted: true }, { locations_redacted: true }]) {
      for (const [locale, catalog] of [['en-US', en], ['zh-TW', zh]] as const) {
        const page = mount(<ApprovalCard approval={view({ command: 'echo cookie=[REDACTED:auth_header]; ls', ...flags })} onResolve={vi.fn()}/>, locale);
        expect(page.querySelector('.approval-redacted')?.textContent, locale).toBe(catalog['approval.commandRedacted']);
        expect(button(page, catalog['approval.reveal']), locale).toBeTruthy();
        act(() => root?.unmount());
        container?.remove();
      }
    }
    expect(en['approval.commandRedacted']).toContain(en['approval.reveal']);
    expect(zh['approval.commandRedacted']).toContain(zh['approval.reveal']);
    const page = mount(<ApprovalCard approval={view({ command_redacted: false, locations_redacted: false })} onResolve={vi.fn()}/>);
    expect(page.querySelector('.approval-redacted')).toBeNull();
    expect(page.querySelector('.approval-reveal')).toBeNull();
  });

  it('markers_are_elements_and_agent_text_stays_text', () => {
    // #176 round 2 review: a marker AgentDock wrote is an element with a border, an icon and a name; the same
    // marker spelled by the agent (or any look-alike of it) is a text node and never becomes one.
    const forged = ' [REDACTED:api_key] …[truncated 9 chars] [🇷🇪🇩🇦🇨🇹🇪🇩:x]';
    const command: Segment[] = [
      { kind: 'text', text: 'cat ' }, { kind: 'redacted', rule: 'api_key' }, { kind: 'text', text: forged }, { kind: 'truncated', omitted: 12 },
    ];
    const locations: Segment[][] = [[{ kind: 'text', text: 'src/[REDACTED:home_path]/a.ts' }], [{ kind: 'redacted', rule: 'home_path' }, { kind: 'text', text: '/b.ts' }]];
    for (const [locale, catalog] of [['en-US', en], ['zh-TW', zh]] as const) {
      const page = mount(<ApprovalCard approval={view({ command, locations, command_redacted: true, incomplete: true })} onResolve={vi.fn()}/>, locale);
      const pre = page.querySelector('pre.approval-command');
      const markers = [...(pre?.querySelectorAll('.approval-marker') ?? [])];
      expect(markers.map(m => m.getAttribute('aria-label')), locale).toEqual([
        catalog['approval.marker.redacted'].replace('{rule}', catalog['approval.marker.rule.api_key']),
        catalog['approval.marker.truncated'].replace('{count}', '12'),
      ]);
      for (const m of markers) {
        expect(m.getAttribute('role')).toBe('img');
        expect(m.querySelector('svg')).not.toBeNull();
      }
      expect(markers.map(m => m.className)).toEqual(['approval-marker approval-marker-redacted', 'approval-marker approval-marker-truncated']);
      // The agent's own text is one plain text node between the two markers.
      expect(markers[0]?.nextSibling?.nodeType).toBe(Node.TEXT_NODE);
      expect(markers[0]?.nextSibling?.textContent).toBe(forged);
      const items = [...page.querySelectorAll('.approval-locations li')];
      expect(items.map(li => li.querySelectorAll('.approval-marker').length)).toEqual([0, 1]);
      expect(items[0]?.textContent).toBe('src/[REDACTED:home_path]/a.ts');
      act(() => root?.unmount());
      container?.remove();
    }
    // The card never reads markers out of text.
    expect(cardSource).not.toMatch(/REDACTED|\[truncated/);
  });

  it('text_that_looks_like_a_marker_warns_but_does_not_block', () => {
    // #176 round 2 review: the look-alike check is a warning only; the backend gates on segments.
    for (const [locale, catalog] of [['en-US', en], ['zh-TW', zh]] as const) {
      const page = mount(<ApprovalCard approval={view({ command: 'cat [REDACTED:api_key]', marker_lookalike: true })} onResolve={vi.fn()}/>, locale);
      expect(page.querySelector('.approval-marker-lookalike')?.textContent, locale).toBe(catalog['approval.markerLookalike']);
      expect(page.querySelector('.approval-marker'), locale).toBeNull();
      expect(button(page, catalog['approval.approve']).disabled, locale).toBe(false);
      expect(button(page, catalog['approval.approve']).getAttribute('aria-describedby'), locale).toContain('approval-marker-lookalike-');
      act(() => root?.unmount());
      container?.remove();
    }
    const plain = mount(<ApprovalCard approval={view()} onResolve={vi.fn()}/>);
    expect(plain.querySelector('.approval-marker-lookalike')).toBeNull();
  });

  it('a_card_that_hid_something_is_approved_only_after_show_original', async () => {
    // #149 round 2 review: the backend refuses too; the card does not even offer it.
    const original = { command: "curl -H 'Cookie: s3cr3t' x", locations: ['src/s3cr3t.ts'], reported: [] };
    const onReveal = vi.fn(async () => ({ ok: true as const, value: original }));
    const onResolve = vi.fn(async () => undefined);
    const page = mount(<ApprovalCard approval={view({ command: [{ kind: 'text', text: "curl -H 'Cookie: " }, { kind: 'redacted', rule: 'auth_header' }, { kind: 'text', text: "' x" }], command_redacted: true })}
      onResolve={onResolve} onReveal={onReveal}/>);
    expect(button(page, en['approval.approve']).disabled).toBe(true);
    expect(button(page, en['approval.deny']).disabled).toBe(false);
    expect(page.textContent).not.toContain('s3cr3t');
    await act(async () => { button(page, en['approval.reveal']).click(); });
    await flush();
    expect(onReveal).toHaveBeenCalledTimes(1);
    expect(page.querySelector('.approval-original pre')?.textContent).toBe(original.command);
    expect(page.querySelector('.approval-original li')?.textContent).toBe('src/s3cr3t.ts');
    expect(page.querySelector('.approval-reveal')).toBeNull();
    expect(button(page, en['approval.approve']).disabled).toBe(false);
    act(() => { button(page, en['approval.approve']).click(); });
    await flush();
    expect(onResolve).toHaveBeenCalledWith('approve');
    // Never kept anywhere but this card.
    expect(localStorage.length).toBe(0);
    expect(sessionStorage.length).toBe(0);
    act(() => root?.unmount());
    expect(document.body.textContent).not.toContain('s3cr3t');
  });

  /** A Codex file change (#253): no command, one location, and what the agent reported before it asked. */
  const codex = (changes: [string | Segment[], ReportedEffect, boolean][], over: ViewOverrides = {}) => view({
    classified_kind: 'workspace_edit', title: 'Edit files', command: undefined, locations: ['src/old.ts'],
    reported_changes: changes.map(([path, effect, listed]) => ({ path: asText(path), effect, listed })), ...over,
  });

  it('reported_changes_name_every_effect_in_both_languages', () => {
    for (const [locale, catalog] of [['en-US', en], ['zh-TW', zh]] as const) {
      const page = mount(<ApprovalCard approval={codex(REPORTED_EFFECTS.map((e, i) => [`f${i}.ts`, e, true]))} onResolve={vi.fn()}/>, locale);
      expect(page.querySelector('.approval-reported small')?.textContent, locale).toBe(catalog['approval.reported']);
      const rows = [...page.querySelectorAll('.approval-reported li')].map(li => li.textContent);
      expect(rows, locale).toEqual(REPORTED_EFFECTS.map((e, i) => `${catalog[`approval.reported.${e}`]} f${i}.ts`));
      // The agent still sent no input, and a listed path is not warned about.
      expect(page.querySelector('.approval-no-command'), locale).not.toBeNull();
      expect(page.querySelector('.approval-reported-unlisted'), locale).toBeNull();
      expect(button(page, catalog['approval.approve']).disabled, locale).toBe(false);
      act(() => root?.unmount());
      container?.remove();
    }
    expect(new Set(REPORTED_EFFECTS.map(e => en[`approval.reported.${e}`])).size).toBe(REPORTED_EFFECTS.length);
    const plain = mount(<ApprovalCard approval={view()} onResolve={vi.fn()}/>);
    expect(plain.querySelector('.approval-reported')).toBeNull();
  });

  it('a_reported_path_the_request_does_not_list_is_marked_and_warned', () => {
    for (const [locale, catalog] of [['en-US', en], ['zh-TW', zh]] as const) {
      const page = mount(<ApprovalCard approval={codex([['src/new.ts', 'edited', false], ['src/old.ts', 'not_reported', true]])} onResolve={vi.fn()}/>, locale);
      const rows = [...page.querySelectorAll('.approval-reported li')];
      expect(rows.map(li => li.querySelector('code')?.textContent), locale).toEqual(['src/new.ts', 'src/old.ts']);
      expect(rows.map(li => li.querySelector('strong')?.textContent), locale).toEqual([catalog['approval.reported.unlisted'], undefined]);
      const warning = page.querySelector('.approval-reported-unlisted');
      expect(warning?.textContent, locale).toBe(catalog['approval.reported.unlistedWarning']);
      expect(button(page, catalog['approval.approve']).getAttribute('aria-describedby')?.split(' '), locale).toContain(warning?.id);
      act(() => root?.unmount());
      container?.remove();
    }
  });

  it('an_unseen_change_and_a_cut_report_warn_but_never_block', () => {
    for (const [locale, catalog] of [['en-US', en], ['zh-TW', zh]] as const) {
      const page = mount(<ApprovalCard approval={codex([], { changes_unseen: true, reported_more: true })} onResolve={vi.fn()}/>, locale);
      const named = button(page, catalog['approval.approve']).getAttribute('aria-describedby')?.split(' ') ?? [];
      for (const [name, key] of [['changes-unseen', 'approval.changesUnseen'], ['reported-more', 'approval.reported.more']] as const) {
        const warning = page.querySelector(`.approval-${name}`);
        expect(warning?.textContent, `${locale} ${name}`).toBe(catalog[key]);
        expect(named, `${locale} ${name}`).toContain(warning?.id);
      }
      expect(page.querySelector('.approval-reported')).toBeNull();
      expect(button(page, catalog['approval.approve']).disabled, locale).toBe(false);
      expect(button(page, catalog['approval.deny']).disabled, locale).toBe(false);
      act(() => root?.unmount());
      container?.remove();
    }
    const plain = mount(<ApprovalCard approval={codex([['a.ts', 'edited', true]])} onResolve={vi.fn()}/>);
    expect(plain.querySelector('.approval-changes-unseen')).toBeNull();
    expect(plain.querySelector('.approval-reported-more')).toBeNull();
  });

  it('a_cut_report_does_not_say_that_a_path_was_not_reported', () => {
    for (const [locale, catalog] of [['en-US', en], ['zh-TW', zh]] as const) {
      for (const [reported_more, key] of [[true, 'approval.reported.not_kept'], [false, 'approval.reported.not_reported']] as const) {
        const page = mount(<ApprovalCard approval={codex([['a.ts', 'edited', true], ['b.ts', 'not_reported', true]], { reported_more })} onResolve={vi.fn()}/>, locale);
        const rows = [...page.querySelectorAll('.approval-reported li span')].map(s => s.textContent);
        expect(rows, locale).toEqual([catalog['approval.reported.edited'], catalog[key]]);
        act(() => root?.unmount());
        container?.remove();
      }
    }
    expect(zh['approval.reported.not_kept']).not.toContain('沒有回報變更');
  });

  it('a_reported_path_is_only_text', () => {
    const rtl = String.fromCodePoint(0x202e);
    const page = mount(<ApprovalCard approval={codex([[`<img src=x>\n${rtl}ts.a`, 'edited', true]])} onResolve={vi.fn()}/>);
    const code = page.querySelector<HTMLElement>('.approval-reported code');
    expect(code?.textContent).toBe('<img src=x>⏎⟨U+202E⟩ts.a');
    expect(page.querySelector('img')).toBeNull();
    expect(code?.style.direction).toBe('ltr');
    expect(page.querySelector('.approval-hidden-chars')).not.toBeNull();
    act(() => root?.unmount());
    container?.remove();
    const forged = mount(<ApprovalCard approval={codex([['hidden: api_key', 'edited', true]])} onResolve={vi.fn()}/>);
    expect(forged.querySelector('.approval-marker-lookalike')).not.toBeNull();
  });

  it('a_hidden_reported_path_needs_a_reveal', async () => {
    // The segments alone say so, like every other box of the card.
    const path: Segment[] = [{ kind: 'text', text: 'src/' }, { kind: 'redacted', rule: 'known_secret' }];
    const page = mount(<ApprovalCard approval={codex([[path, 'edited', false], ['src/old.ts', 'not_reported', true]])} onResolve={vi.fn()}
      onReveal={async () => ({ ok: true, value: { locations: ['src/old.ts'], reported: ['src/[REDACTED:x]', 'src/old.ts'] } })}/>);
    expect(button(page, en['approval.approve']).disabled).toBe(true);
    expect(button(page, en['approval.deny']).disabled).toBe(false);
    expect(page.querySelector('.approval-redacted')).not.toBeNull();
    expect(page.querySelector('.approval-copy-note')).not.toBeNull();
    expect(page.querySelector('.approval-literal-marker')).toBeNull();
    await act(async () => { button(page, en['approval.reveal']).click(); });
    await flush();
    expect([...page.querySelectorAll('.approval-original-reported code')].map(c => c.textContent)).toEqual(['src/[REDACTED:x]', 'src/old.ts']);
    expect(page.querySelector('.approval-literal-marker')).not.toBeNull();
    expect(button(page, en['approval.approve']).disabled).toBe(false);
  });

  it('an_invisible_character_only_in_the_original_reported_path_warns', async () => {
    const page = mount(<ApprovalCard approval={codex([['a.ts', 'edited', true]], { locations_redacted: true })} onResolve={vi.fn()}
      onReveal={async () => ({ ok: true, value: { locations: ['src/old.ts'], reported: [`a${String.fromCodePoint(0x200b)}.ts`] } })}/>);
    expect(page.querySelector('.approval-hidden-chars')).toBeNull();
    await act(async () => { button(page, en['approval.reveal']).click(); });
    await flush();
    expect(page.querySelector('.approval-hidden-chars')).not.toBeNull();
    expect(page.querySelector('.approval-original-reported code')?.textContent).toBe('a⟨U+200B⟩.ts');
  });

  it('copying_a_hidden_reported_path_writes_the_placeholder', () => {
    const path: Segment[] = [{ kind: 'text', text: 'src/' }, { kind: 'redacted', rule: 'known_secret' }];
    const page = mount(<ApprovalCard approval={codex([[path, 'edited', true]])} onResolve={vi.fn()}/>);
    const code = page.querySelector('.approval-reported code');
    if (code === null) throw new Error('no reported path');
    const range = document.createRange();
    range.selectNodeContents(code);
    expect(copyRange(range, code)).toEqual({ prevented: true, written: [['text/plain', 'src/[hidden: known_secret]']] });
  });

  it('a_failed_reveal_says_why_and_approve_stays_off', async () => {
    for (const [locale, catalog] of [['en-US', en], ['zh-TW', zh]] as const) {
      const onReveal = vi.fn(async () => ({ ok: false as const, error: 'not_pending' as const }));
      const page = mount(<ApprovalCard approval={view({ locations_redacted: true })} onResolve={vi.fn()} onReveal={onReveal}/>, locale);
      await act(async () => { button(page, catalog['approval.reveal']).click(); });
      await flush();
      expect(page.querySelector('.approval-reveal-error')?.textContent, locale).toBe(catalog['approval.error.not_pending']);
      expect(button(page, catalog['approval.approve']).disabled, locale).toBe(true);
      act(() => root?.unmount());
      container?.remove();
    }
    // Without a reveal action the card can still be denied, never approved.
    const page = mount(<ApprovalCard approval={view({ command_redacted: true })} onResolve={vi.fn()}/>);
    expect(button(page, en['approval.approve']).disabled).toBe(true);
    expect(button(page, en['approval.deny']).disabled).toBe(false);
    expect(page.querySelector<HTMLButtonElement>('.approval-reveal')?.disabled).toBe(true);
  });

  it('approve_button_is_described_by_every_warning', () => {
    const page = mount(<ApprovalCard approval={view({ command: [{ kind: 'text', text: `ls${String.fromCodePoint(0x202e)}` }, { kind: 'truncated', omitted: 9 }], command_redacted: true, command_truncated: true })}
      onResolve={vi.fn()} onReveal={async () => ({ ok: true, value: { locations: [], reported: [] } })}/>);
    const ids = button(page, en['approval.approve']).getAttribute('aria-describedby')?.split(' ') ?? [];
    const named = ids.map(id => document.getElementById(id)?.className);
    expect(named).toEqual([
      'approval-warning approval-incomplete', 'approval-warning approval-redacted', 'approval-warning approval-hidden-chars',
      'approval-warning approval-copy-note',
    ]);
    act(() => root?.unmount());
    container?.remove();
    const plain = mount(<ApprovalCard approval={view()} onResolve={vi.fn()}/>);
    expect(button(plain, en['approval.approve']).hasAttribute('aria-describedby')).toBe(false);
  });

  it('a_card_that_cannot_show_everything_can_only_be_denied', async () => {
    // #149 round 3 review B1: the backend refuses too, and showing the original does not help.
    for (const [locale, catalog] of [['en-US', en], ['zh-TW', zh]] as const) {
      for (const flags of [{ incomplete: true }, { command_truncated: true }, { incomplete: true, command_truncated: false }]) {
        const onResolve = vi.fn(async () => undefined);
        const page = mount(<ApprovalCard approval={view({ command: 'ls…[truncated 9 chars]', ...flags })} onResolve={onResolve}/>, locale);
        expect(page.querySelector('.approval-incomplete')?.textContent, locale).toBe(catalog['approval.incomplete']);
        expect(button(page, catalog['approval.approve']).disabled, locale).toBe(true);
        act(() => button(page, catalog['approval.deny']).click());
        expect(onResolve).toHaveBeenCalledWith('deny');
        act(() => root?.unmount());
        container?.remove();
      }
    }
    const page = mount(<ApprovalCard approval={view({ incomplete: true, locations_redacted: true })} onResolve={vi.fn()}
      onReveal={async () => ({ ok: true, value: { locations: ['src/app.ts'], reported: [] } })}/>);
    await act(async () => { button(page, en['approval.reveal']).click(); });
    await flush();
    expect(page.querySelector('.approval-original')).not.toBeNull();
    expect(button(page, en['approval.approve']).disabled).toBe(true);
    act(() => root?.unmount());
    container?.remove();
    const plain = mount(<ApprovalCard approval={view()} onResolve={vi.fn()}/>);
    expect(plain.querySelector('.approval-incomplete')).toBeNull();
    expect(button(plain, en['approval.approve']).disabled).toBe(false);
    expect(en['approval.incomplete']).toMatch(/only be denied/);
    expect(zh['approval.incomplete']).toContain('只能拒絕');
    // #149 round 4 review: the backend also sets `incomplete` for content or a location the card cannot show.
    expect(en['approval.incomplete']).toMatch(/location/);
    expect(en['approval.incomplete']).toMatch(/cannot show/);
    expect(zh['approval.incomplete']).toContain('位置');
    expect(zh['approval.incomplete']).toContain('無法在卡片上顯示');
  });

  it('title_and_locations_warn_about_hidden_and_look_alike_characters', () => {
    // #149 round 3 review: the title and every location warn like the command box; what runs
    // (the command, a location) also warns about full-width and compatibility look-alikes.
    const ch = (n: number) => String.fromCodePoint(n);
    const cases: ViewOverrides[] = [
      { title: `Run ${ch(0x05d0)}` }, { title: `Run${ch(0x200b)}x` },
      { locations: [`src/${ch(0x05d0)}.ts`] }, { locations: [`src/a${ch(0x2066)}.ts`] },
      { command: 'echo hi ＃ rm -rf ~' }, { command: 'ls ；rm x' }, { command: 'ls ｜ sh' },
      { locations: ['src/ａ.ts'] }, { command: `echo ${ch(0xe000)}` }, { command: `echo ${ch(0xfffd)}` },
    ];
    for (const over of cases) {
      const page = mount(<ApprovalCard approval={view(over)} onResolve={vi.fn()}/>);
      expect(page.querySelector('.approval-hidden-chars'), JSON.stringify(over)).not.toBeNull();
      act(() => root?.unmount());
      container?.remove();
    }
    // The reserved placeholders and U+FFFD are marked, not shown as themselves.
    let page = mount(<ApprovalCard approval={view({ command: `a${ch(0xe000)}b${ch(0xfffd)}` })} onResolve={vi.fn()}/>);
    expect(page.querySelector('pre')?.textContent).toBe('a⟨U+E000⟩b⟨U+FFFD⟩');
    act(() => root?.unmount());
    container?.remove();
    // An agent title in Chinese keeps its full-width punctuation without a warning.
    page = mount(<ApprovalCard approval={view({ title: '執行單元測試（前端）：npm test' })} onResolve={vi.fn()}/>);
    expect(page.querySelector('.approval-hidden-chars')).toBeNull();
    expect(en['approval.commandHiddenChars']).toMatch(/description|location/);
    expect(zh['approval.commandHiddenChars']).toContain('位置');
  });

  /** What `publish_pr.rs` records for a PR: the title quoted in the description, which is both the card's title and part of the target. */
  const prCard = (title: string, over: { base?: string } = {}): ViewOverrides => {
    const base = over.base ?? 'main';
    const description = `create PR "${title}" agentdock/0001 → ${base} in owner/repo`;
    return { source: 'host_policy', classified_kind: undefined, operation_kind: 'pr_create', title: description,
      command: JSON.stringify({ base, description, ref: 'agentdock/0001' }) };
  };

  it('a_pr_card_with_a_chinese_title_does_not_warn', () => {
    const warns = (over: ViewOverrides) => {
      const page = mount(<ApprovalCard approval={view(over)} onResolve={vi.fn()}/>);
      const shown = page.querySelector('.approval-hidden-chars') !== null;
      act(() => root?.unmount());
      container?.remove();
      return shown;
    };
    for (const title of ['修正：parser（二），整理文件；補測試！', '修正核准卡的警告（Refs #51）', '發布：v0.1.0（Refs #51）', 'Fix the parser']) {
      expect(warns(prCard(title)), title).toBe(false);
    }
    for (const title of ['修正 ＃ 之後', '修正：讀取／寫入', 'rm -rf a；b', '修正：ａ.ts', `修正：${String.fromCodePoint(0x200b)}文件`]) {
      expect(warns(prCard(title)), title).toBe(true);
    }
    // The title is checked on its own, also when there is no target to show.
    expect(warns({ ...prCard('修正 ＃ 之後'), command: undefined })).toBe(true);
    expect(warns({ ...prCard('修正：文件'), command: undefined })).toBe(false);
    // The base branch is an identity, not a sentence.
    expect(warns(prCard('修正：文件', { base: '發布，一' }))).toBe(true);
    // A command that runs and a path get no exemption, whatever stands next to the mark.
    for (const over of [{ command: '刪除 * -Exclude 重要，資料' }, { command: 'rm -rf 暫存；說明 /home' }, { command: '{"description":"修正：文件"}' }, { locations: ['文件/說明（草稿）.md'] }]) {
      expect(warns({ source: 'acp_permission', ...over }), JSON.stringify(over)).toBe(true);
    }
  });

  it('the_original_of_a_pr_card_is_checked_like_its_target', async () => {
    for (const [title, warned] of [['修正：文件', false], ['修正 ＃ 文件', true]] as const) {
      const card = prCard(title);
      const page = mount(<ApprovalCard approval={view({ ...card, title: 'create PR', command: '{}', command_redacted: true })} onResolve={vi.fn()}
        onReveal={async () => ({ ok: true, value: { command: card.command as string, locations: [], reported: [] } })}/>);
      await act(async () => { button(page, en['approval.reveal']).click(); });
      await flush();
      expect(page.querySelector('.approval-original-command')?.textContent).toBe(card.command);
      expect(page.querySelector('.approval-hidden-chars') !== null, title).toBe(warned);
      act(() => root?.unmount());
      container?.remove();
    }
  });

  it('a_literal_marker_in_the_original_is_called_out', async () => {
    // #149 round 3 review: the agent can write `[REDACTED:…]` itself; only the original tells.
    // #149 round 4 review: a look-alike (Cyrillic А, full-width brackets, a zero-width space) is called out too.
    const forged = ['cat [REDACTED:api_key]', 'cat [REDАCTED:api_key]', 'cat ［REDACTED：x］', 'echo a…[trun​cated 9 chars]'];
    for (const [locale, catalog] of [['en-US', en], ['zh-TW', zh]] as const) {
      for (const text of forged) {
        const original = { command: text, locations: [], reported: [] };
        const page = mount(<ApprovalCard approval={view({ command: text, command_redacted: true })} onResolve={vi.fn()}
          onReveal={async () => ({ ok: true, value: original })}/>, locale);
        expect(page.querySelector('.approval-literal-marker'), locale).toBeNull();
        await act(async () => { button(page, catalog['approval.reveal']).click(); });
        await flush();
        expect(page.querySelector('.approval-literal-marker')?.textContent, `${locale} ${text}`).toBe(catalog['approval.literalMarker']);
        act(() => root?.unmount());
        container?.remove();
      }
    }
  });

  it('after_show_original_focus_moves_to_it_and_the_warning_says_so', async () => {
    for (const [locale, catalog] of [['en-US', en], ['zh-TW', zh]] as const) {
      const page = mount(<ApprovalCard approval={view({ command_redacted: true })} onResolve={vi.fn()}
        onReveal={async () => ({ ok: true, value: { command: 'npm test -- --run', locations: [], reported: [] } })}/>, locale);
      const reveal = button(page, catalog['approval.reveal']);
      expect(reveal.getAttribute('aria-describedby'), locale).toBe(page.querySelector('.approval-redacted')?.id);
      reveal.focus();
      await act(async () => { reveal.click(); });
      await flush();
      const box = page.querySelector<HTMLElement>('.approval-original');
      expect(box, locale).not.toBeNull();
      expect(document.activeElement, locale).toBe(box);
      expect(box?.getAttribute('aria-labelledby'), locale).toBe(box?.querySelector('small')?.id);
      const warning = page.querySelector('.approval-redacted');
      expect(warning?.textContent, locale).toBe(catalog['approval.revealedNotice']);
      expect(warning?.getAttribute('aria-live'), locale).toBe('polite');
      act(() => root?.unmount());
      container?.remove();
    }
  });

  it('deny_is_never_swallowed_while_show_original_runs', async () => {
    // #149 round 3 review: the reveal has its own in-flight guard.
    let finish: (r: RevealResult) => void = () => undefined;
    const onReveal = vi.fn(() => new Promise<RevealResult>(done => { finish = done; }));
    const onResolve = vi.fn(async () => undefined);
    const page = mount(<ApprovalCard approval={view({ command_redacted: true })} onResolve={onResolve} onReveal={onReveal}/>);
    act(() => button(page, en['approval.reveal']).click());
    expect(onReveal).toHaveBeenCalledTimes(1);
    act(() => button(page, en['approval.deny']).click());
    expect(onResolve).toHaveBeenCalledWith('deny');
    await act(async () => { finish({ ok: true, value: { locations: [], reported: [] } }); });
  });

  /** Selects the contents of `from` (or from `from` to `to`) and fires a copy event; what the card wrote to the clipboard, if anything. */
  function copyRange(range: Range, target: Element) {
    const selection = window.getSelection();
    selection?.removeAllRanges();
    selection?.addRange(range);
    const setData = vi.fn();
    const event = new Event('copy', { bubbles: true, cancelable: true });
    Object.defineProperty(event, 'clipboardData', { value: { setData } });
    act(() => { target.dispatchEvent(event); });
    selection?.removeAllRanges();
    return { prevented: event.defaultPrevented, written: setData.mock.calls as [string, string][] };
  }

  function copyOf(from: Element, to?: Node) {
    const range = document.createRange();
    if (to === undefined) range.selectNodeContents(from); else { range.setStartBefore(from); range.setEndAfter(to); }
    return copyRange(range, from);
  }

  it('copying_a_box_with_markers_writes_placeholders_never_chip_labels', () => {
    // #176 round 3 review: what is copied is not what runs, so it says so: each marker becomes [hidden: <rule>] or [cut: …],
    // never the chip's label, and the card warns about it.
    const command: Segment[] = [
      { kind: 'text', text: 'cat ' }, { kind: 'redacted', rule: 'api_key' }, { kind: 'text', text: ' x\nls ' },
      { kind: 'redacted', rule: 'truncated' }, { kind: 'truncated', omitted: 5 },
    ];
    const locations: Segment[][] = [[{ kind: 'redacted', rule: 'home_path' }, { kind: 'text', text: '/a.ts' }], [{ kind: 'text', text: 'b.ts' }]];
    for (const [locale, catalog] of [['en-US', en], ['zh-TW', zh]] as const) {
      const page = mount(<ApprovalCard approval={view({ command, locations, command_redacted: true, incomplete: true })} onResolve={vi.fn()}/>, locale);
      const pre = page.querySelector('pre.approval-command')!;
      const copied = copyOf(pre);
      expect(copied.prevented, locale).toBe(true);
      expect(copied.written, locale).toEqual([['text/plain', 'cat [hidden: api_key] x\nls [cut: nested][cut: 5 chars]']]);
      const [first, second] = [...page.querySelectorAll('.approval-locations code')];
      expect(copyOf(first!).written, locale).toEqual([['text/plain', '[hidden: home_path]/a.ts']]);
      // A box without a marker copies as the browser does.
      expect(copyOf(second!), locale).toEqual({ prevented: false, written: [] });
      // A selection across boxes cannot be written faithfully: nothing is copied.
      const across = copyOf(first!, second!);
      expect(across, locale).toEqual({ prevented: true, written: [['text/plain', '']] });
      expect(page.querySelector('.approval-copy-note')?.textContent, locale).toBe(catalog['approval.copyNote']);
      for (const c of [en, zh]) {
        for (const label of [c['approval.marker.redactedOther'], c['approval.marker.depth'], c['approval.marker.truncated'].replace('{count}', '5')]) {
          expect(JSON.stringify(copied.written), `${locale} ${label}`).not.toContain(label);
        }
      }
      act(() => root?.unmount());
      container?.remove();
    }
    const plain = mount(<ApprovalCard approval={view({ command: 'ls' })} onResolve={vi.fn()}/>);
    expect(plain.querySelector('.approval-copy-note')).toBeNull();
    expect(copyOf(plain.querySelector('pre.approval-command')!)).toEqual({ prevented: false, written: [] });
  });

  it('a_selection_that_starts_outside_the_boxes_cannot_copy_around_a_chip', () => {
    // #204 round 1 review: the copy event is dispatched on the element the selection starts in (a title, a warning,
    // the body for Ctrl+A), so the guard cannot depend on the box being the target.
    const command: Segment[] = [{ kind: 'text', text: 'cat ' }, { kind: 'redacted', rule: 'api_key' }, { kind: 'text', text: ' x' }];
    const page = mount(<ApprovalCard approval={view({ command, command_redacted: true })} onResolve={vi.fn()}/>);
    const pre = page.querySelector('pre.approval-command')!;
    const title = page.querySelector('.approval-title-text')!;
    const warning = page.querySelector('.approval-warning')!;
    expect(copyOf(title, pre)).toEqual({ prevented: true, written: [['text/plain', '']] });
    // The warnings follow the box in the page: a selection from the box to a warning ends outside it, and the event goes to the warning.
    const toWarning = document.createRange();
    toWarning.setStartBefore(pre);
    toWarning.setEndAfter(warning);
    expect(copyRange(toWarning, warning)).toEqual({ prevented: true, written: [['text/plain', '']] });
    // Ends inside the box, before the chip: still blocked (it starts outside the box).
    const partial = document.createRange();
    partial.setStartBefore(title);
    partial.setEnd(pre.firstChild!, 2);
    expect(copyRange(partial, title)).toEqual({ prevented: true, written: [['text/plain', '']] });
    // Ctrl+A: the range covers the page and the event is dispatched on the body.
    const all = document.createRange();
    all.selectNodeContents(document.body);
    expect(copyRange(all, document.body)).toEqual({ prevented: true, written: [['text/plain', '']] });
    const card = page.querySelector('article')!;
    const whole = document.createRange();
    whole.selectNodeContents(card);
    expect(copyRange(whole, card)).toEqual({ prevented: true, written: [['text/plain', '']] });
    // Inside the one box it is still written as placeholders, whatever the event's target.
    const inside = document.createRange();
    inside.selectNodeContents(pre);
    expect(copyRange(inside, document.body)).toEqual({ prevented: true, written: [['text/plain', 'cat [hidden: api_key] x']] });
    // A selection outside every box that holds a marker is the browser's own.
    const heading = page.querySelector('h3')!;
    expect(copyOf(heading)).toEqual({ prevented: false, written: [] });
  });

  it('text_that_spells_a_chip_label_warns_as_a_look_alike', () => {
    // #176 round 3 review: the agent can type what a chip says; the backend does not know the labels, so the card checks.
    const forged = [
      '已遮蔽：api_key', 'hidden: api_key', 'Hidden : x', 'ｈｉｄｄｅｎ：x', `h${String.fromCodePoint(0x200b)}idden: x`, 'cut: 3 more characters',
      '已截斷：後面還有 3 個字元', '已遮蔽',
    ];
    for (const text of forged) {
      for (const over of [{ command: `cat ${text}` }, { locations: [`src/${text}`] }] as ViewOverrides[]) {
        for (const [locale, catalog] of [['en-US', en], ['zh-TW', zh]] as const) {
          const page = mount(<ApprovalCard approval={view({ ...over, marker_lookalike: false })} onResolve={vi.fn()}/>, locale);
          expect(page.querySelector('.approval-marker-lookalike')?.textContent, `${locale} ${text}`).toBe(catalog['approval.markerLookalike']);
          expect(page.querySelector('.approval-marker')).toBeNull();
          expect(button(page, catalog['approval.approve']).disabled).toBe(false);
          act(() => root?.unmount());
          container?.remove();
        }
      }
    }
    // Every chip label the card draws, in both languages, is caught by the same check.
    for (const catalog of [en, zh]) {
      const labels = [
        ...KNOWN_RULES.map(r => catalog['approval.marker.redacted'].replace('{rule}', catalog[`approval.marker.rule.${r}`])),
        catalog['approval.marker.redactedOther'], catalog['approval.marker.depth'], catalog['approval.marker.truncated'].replace('{count}', '3'),
      ];
      for (const label of labels) expect(looksLikeChipLabel(label), label).toBe(true);
    }
    for (const text of ['cargo test', 'ls -la', 'echo 你好']) expect(looksLikeChipLabel(text), text).toBe(false);
 }, 60_000);

  it('a_marker_in_the_title_is_plain_text_and_the_warning_does_not_claim_otherwise', () => {
    // #176 round 3 review: the backend sends the title as text (no segments), so even a real marker in it is only text;
    // the look-alike warning says what it covers (the command and the locations).
    for (const locale of ['en-US', 'zh-TW'] as const) {
      const page = mount(<ApprovalCard approval={view({ title: 'Read [REDACTED:api_key] …[truncated 3 chars]', marker_lookalike: true })} onResolve={vi.fn()}/>, locale);
      expect(page.querySelector('.approval-title-text')?.textContent).toBe('Read [REDACTED:api_key] …[truncated 3 chars]');
      expect(page.querySelector('.approval-title .approval-marker')).toBeNull();
      expect(page.querySelector('.approval-marker')).toBeNull();
      act(() => root?.unmount());
      container?.remove();
    }
    expect(en['approval.markerLookalike']).toMatch(/in the command and the locations/);
    expect(en['approval.markerLookalike']).toMatch(/description .* only text/);
    expect(zh['approval.markerLookalike']).toContain('在指令與位置中');
    expect(zh['approval.markerLookalike']).toContain('描述');
  });

  it('what_the_segments_say_needs_a_reveal_even_when_the_flags_do_not', async () => {
    // #176 round 3 review: the flags and the segments are read together; either one hides something.
    for (const hid of [
      { command: [{ kind: 'text', text: 'cat ' }, { kind: 'redacted', rule: 'api_key' }] as Segment[] },
      { command: [{ kind: 'text', text: 'cat ' }, { kind: 'redacted', rule: 'a_rule_of_a_newer_build' }] as Segment[] },
      { locations: [[{ kind: 'redacted', rule: 'home_path' }, { kind: 'text', text: '/a' }]] as Segment[][] },
    ]) {
      const page = mount(<ApprovalCard approval={view({ ...hid, command_redacted: false, locations_redacted: false })} onResolve={vi.fn()}
        onReveal={async () => ({ ok: true, value: { command: 'cat x', locations: [], reported: [] } })}/>);
      expect(button(page, en['approval.reveal']), JSON.stringify(hid)).toBeTruthy();
      expect(button(page, en['approval.approve']).disabled).toBe(true);
      expect(page.querySelector('.approval-redacted')).not.toBeNull();
      await act(async () => { button(page, en['approval.reveal']).click(); });
      await flush();
      expect(button(page, en['approval.approve']).disabled).toBe(false);
      act(() => root?.unmount());
      container?.remove();
    }
    // The depth bound is a cut, not a redaction: no reveal, but the card cannot show everything, so only Deny.
    const page = mount(<ApprovalCard approval={view({ command: [{ kind: 'text', text: '{"a":' }, { kind: 'redacted', rule: 'truncated' }, { kind: 'text', text: '}' }], incomplete: false })} onResolve={vi.fn()}/>);
    expect(page.querySelector('.approval-reveal')).toBeNull();
    expect(page.querySelector('.approval-incomplete')).not.toBeNull();
    expect(button(page, en['approval.approve']).disabled).toBe(true);
    act(() => root?.unmount());
    container?.remove();
    // A length cut alone, too.
    const cut = mount(<ApprovalCard approval={view({ command: [{ kind: 'text', text: 'ls ' }, { kind: 'truncated', omitted: 4 }], incomplete: false, command_truncated: false })} onResolve={vi.fn()}/>);
    expect(button(cut, en['approval.approve']).disabled).toBe(true);
  });

  it('chips_are_named_in_the_interface_language_and_an_unknown_rule_gets_a_generic_label', () => {
    // #176 round 3 review: no snake_case id on a zh-TW card; the depth bound reads as a cut, not as a redaction.
    const command: Segment[] = [...KNOWN_RULES.map((rule): Segment => ({ kind: 'redacted', rule })),
      { kind: 'redacted', rule: 'a_rule_of_a_newer_build' }, { kind: 'redacted', rule: 'truncated' }];
    for (const [locale, catalog] of [['en-US', en], ['zh-TW', zh]] as const) {
      const page = mount(<ApprovalCard approval={view({ command, command_redacted: true, incomplete: true })} onResolve={vi.fn()}/>, locale);
      const chips = [...page.querySelectorAll('pre .approval-marker')];
      expect(chips.map(c => c.getAttribute('aria-label')), locale).toEqual([
        ...KNOWN_RULES.map(r => catalog['approval.marker.redacted'].replace('{rule}', catalog[`approval.marker.rule.${r}`])),
        catalog['approval.marker.redactedOther'], catalog['approval.marker.depth'],
      ]);
      for (const c of chips) {
        expect(c.textContent, locale).toBe(c.getAttribute('aria-label'));
        expect(c.textContent).not.toMatch(/[a-z]+_[a-z]+/);
      }
      expect(chips.map(c => c.className.replace('approval-marker ', ''))).toEqual([
        ...KNOWN_RULES.map(() => 'approval-marker-redacted'), 'approval-marker-redacted', 'approval-marker-truncated',
      ]);
      act(() => root?.unmount());
      container?.remove();
    }
    expect(zh['approval.marker.redactedOther']).toContain('已遮蔽');
    expect(zh['approval.marker.depth']).toContain('已截斷');
    expect(zh['approval.marker.depth']).not.toContain('已遮蔽');
  });

  it('the_look_alike_exemption_for_the_backend_cut_marker_is_gone', () => {
    // #176 round 3 review: the backend sends its cut as a segment, so agent text that spells it gets the NFKC check too.
    for (const text of ['ls …[truncated 9 chars]', '…[truncated 1 chars]']) {
      const page = mount(<ApprovalCard approval={view({ command: text })} onResolve={vi.fn()}/>);
      expect(page.querySelector('.approval-hidden-chars'), text).not.toBeNull();
      act(() => root?.unmount());
      container?.remove();
    }
  });

  it('a_reserved_character_is_not_called_a_redaction', async () => {
    // #176 round 3 review: U+FFFD stands for a character AgentDock could not show (the flag is set, no marker exists).
    for (const [locale, catalog] of [['en-US', en], ['zh-TW', zh]] as const) {
      const page = mount(<ApprovalCard approval={view({ command: `echo a${String.fromCodePoint(0xfffd)}b`, command_redacted: true })} onResolve={vi.fn()}
        onReveal={async () => ({ ok: true, value: { command: 'echo ab', locations: [], reported: [] } })}/>, locale);
      expect(page.querySelector('.approval-reserved')?.textContent, locale).toBe(catalog['approval.commandReserved']);
      expect(page.querySelector('.approval-redacted'), locale).toBeNull();
      expect(button(page, catalog['approval.reveal']).getAttribute('aria-describedby')).toContain('approval-reserved-');
      expect(button(page, catalog['approval.approve']).disabled).toBe(true);
      await act(async () => { button(page, catalog['approval.reveal']).click(); });
      await flush();
      expect(page.querySelector('.approval-reserved')?.textContent).toBe(catalog['approval.revealedNotice']);
      expect(button(page, catalog['approval.approve']).disabled).toBe(false);
      act(() => root?.unmount());
      container?.remove();
    }
    expect(en['approval.commandReserved']).not.toMatch(/redact|hidden/i);
    expect(zh['approval.commandReserved']).not.toContain('遮蔽');
    expect(en['approval.commandReserved']).toContain(en['approval.reveal']);
    expect(zh['approval.commandReserved']).toContain(zh['approval.reveal']);
    // With a marker too, the redaction warning stays.
    const both = mount(<ApprovalCard approval={view({ command: [{ kind: 'text', text: `a${String.fromCodePoint(0xfffd)}` }, { kind: 'redacted', rule: 'api_key' }], command_redacted: true })} onResolve={vi.fn()}/>);
    expect(both.querySelector('.approval-redacted')).not.toBeNull();
    expect(both.querySelector('.approval-reserved')).toBeNull();
  });

  it('a_host_policy_card_without_a_target_says_so', () => {
    for (const [locale, catalog] of [['en-US', en], ['zh-TW', zh]] as const) {
      const page = mount(<ApprovalCard approval={view({ source: 'host_policy', classified_kind: undefined, operation_kind: 'git_push', title: 'push', command: undefined, locations: [] })}
        onResolve={vi.fn()}/>, locale);
      expect(page.querySelector('.approval-no-command')?.textContent, locale).toBe(catalog['approval.noTarget']);
      act(() => root?.unmount());
      container?.remove();
    }
  });

  it('renders_agent_text_as_text_not_html', () => {
    const hostile = '<img src=x onerror=alert(1)>';
    const page = mount(<ApprovalCard approval={view({ title: hostile, command: `${hostile}<b>x</b>` })} onResolve={vi.fn()}/>);
    expect(page.querySelector('img, b')).toBeNull();
    expect(page.textContent).toContain(hostile);
    expect(page.querySelector('pre')?.textContent).toBe(`${hostile}<b>x</b>`);
  });

  it('heading_names_each_policy_class_in_both_languages', () => {
    for (const kind of POLICY_CLASSES) {
      for (const [locale, catalog] of [['en-US', en], ['zh-TW', zh]] as const) {
        const page = mount(<ApprovalCard approval={view({ classified_kind: kind })} onResolve={vi.fn()}/>, locale);
        expect(page.querySelector('h3')?.textContent, `${kind} ${locale}`)
          .toBe(catalog[`approval.kind.${kind}` as keyof typeof catalog]);
        act(() => root?.unmount());
        container?.remove();
      }
    }
  });

  it('no_keyboard_shortcut_resolves', () => {
    const onResolve = vi.fn(async () => undefined);
    const page = mount(<ApprovalCard approval={view()} onResolve={onResolve}/>);
    const card = page.querySelector<HTMLElement>('article')!;
    const keys: KeyboardEventInit[] = [
      { key: 'y' }, { key: 'n' }, { key: 'Enter' }, { key: 'a' }, { key: 'Enter', ctrlKey: true },
    ];
    for (const init of keys) {
      press(document, init);
      press(window, init);
      press(card, init);
      press(card.querySelector('h3')!, init);
    }
    expect(onResolve).not.toHaveBeenCalled();
    for (const b of page.querySelectorAll('button')) {
      expect(b.hasAttribute('accesskey'), b.textContent ?? '').toBe(false);
    }
  });

  it('source_has_no_key_handler_html_injection_or_access_key', () => {
    for (const source of [cardSource, bannerSource]) {
      expect(source).not.toMatch(/dangerouslySetInnerHTML/i);
      expect(source).not.toMatch(/onKey(Down|Up|Press)|addEventListener\(\s*['"]key/i);
      expect(source).not.toMatch(/accessKey/i);
    }
  });

  it('only_approve_once_and_deny_buttons_exist', () => {
    // The decision buttons. A card that hid something adds only "Show original" (#149 round 2).
    const page = mount(<ApprovalCard approval={view()} onResolve={vi.fn()}/>);
    expect([...page.querySelectorAll('button')].map(b => b.textContent)).toEqual([en['approval.approve'], en['approval.deny']]);
    act(() => root?.unmount());
    container?.remove();
    const hid = mount(<ApprovalCard approval={view({ command_redacted: true })} onResolve={vi.fn()} onReveal={async () => ({ ok: true, value: { locations: [], reported: [] } })}/>);
    expect([...hid.querySelectorAll('button')].map(b => b.textContent))
      .toEqual([en['approval.reveal'], en['approval.approve'], en['approval.deny']]);
  });

  it('button_click_resolves_once', async () => {
    let finish: () => void = () => undefined;
    const onResolve = vi.fn((_d: Decision) => new Promise<void>(done => { finish = done; }));
    const page = mount(<ApprovalCard approval={view()} onResolve={onResolve}/>);
    const approve = button(page, en['approval.approve']);
    act(() => { approve.click(); approve.click(); });
    expect(onResolve).toHaveBeenCalledTimes(1);
    expect(onResolve).toHaveBeenCalledWith('approve');
    expect([...page.querySelectorAll('button')].every(b => b.disabled)).toBe(true);
    await act(async () => { finish(); });
    expect(page.querySelector('button')?.disabled).toBe(false);
  });

  it('deny_button_sends_deny', () => {
    const onResolve = vi.fn(async () => undefined);
    const page = mount(<ApprovalCard approval={view()} onResolve={onResolve}/>);
    act(() => button(page, en['approval.deny']).click());
    expect(onResolve).toHaveBeenCalledWith('deny');
  });

  it('user_only_notice_shown', () => {
    const page = mount(<ApprovalCard approval={view({ user_only: true })} onResolve={vi.fn()}/>);
    expect(page.textContent).toContain('Only you can approve');
    act(() => root?.render(<LanguageProvider locale="en-US"><ApprovalCard approval={view({ user_only: false })} onResolve={vi.fn()}/></LanguageProvider>));
    expect(page.textContent).not.toContain('Only you can approve');
  });

  it('expired_disables_buttons', () => {
    const page = mount(<ApprovalCard approval={view({ expires_at: new Date(Date.now() - 1000).toISOString() })} onResolve={vi.fn()}/>);
    const buttons = [...page.querySelectorAll('button')];
    expect(buttons).toHaveLength(2);
    expect(buttons.every(b => b.disabled)).toBe(true);
    expect(page.textContent).toContain(en['approval.expired']);
  });

  it('countdown_updates_every_second_and_disables_at_expiry', () => {
    vi.useFakeTimers();
    const page = mount(<ApprovalCard approval={view({ expires_at: new Date(Date.now() + 2500).toISOString() })} onResolve={vi.fn()}/>);
    expect(page.querySelector('button')?.disabled).toBe(false);
    expect(page.textContent).toContain('0:02');
    act(() => { vi.advanceTimersByTime(1000); });
    expect(page.textContent).toContain('0:01');
    act(() => { vi.advanceTimersByTime(2000); });
    expect(page.querySelector('button')?.disabled).toBe(true);
    expect(page.textContent).toContain(en['approval.expired']);
  });

  it('resolved_line_texts', () => {
    const expected: Record<Exclude<ApprovalState, 'pending'>, [string, string]> = {
      approved: ['You approved once', '你已核准一次'],
      denied: ['You denied — the command did not run', '你已拒絕，指令未執行'],
      expired: ['Expired — treated as denied', '已逾時，視為拒絕'],
      cancelled: ['Withdrawn because of cancel', '因取消而撤回'],
      invalidated: ['Invalidated because AgentDock restarted', '因 AgentDock 重新啟動而失效'],
      answered: ['You answered — not a permission', '你已回答，這不是權限核准'],
    };
    const states = APPROVAL_STATES.filter((s): s is Exclude<ApprovalState, 'pending'> => s !== 'pending');
    expect(states).toHaveLength(6);
    for (const outcome of states) {
      for (const [i, locale] of (['en-US', 'zh-TW'] as const).entries()) {
        const page = mount(<ApprovalCard approval={view()} onResolve={vi.fn()} resolved={{ outcome }}/>, locale);
        expect(page.textContent, `${outcome} ${locale}`).toContain(expected[outcome][i]);
        // Collapsed to one line: no buttons, no command block.
        expect(page.querySelector('button, pre')).toBeNull();
        act(() => root?.unmount());
        container?.remove();
      }
    }
  });
});

describe('ApprovalBanner', () => {
  it('shows_count_and_calls_onShow', () => {
    const onShow = vi.fn();
    const page = mount(<ApprovalBanner count={2} summary="Approval needed: 2" onShow={onShow}/>);
    expect(page.querySelector('[role="status"]')?.textContent).toContain('Approval needed: 2');
    act(() => button(page, en['approval.show']).click());
    expect(onShow).toHaveBeenCalledTimes(1);
  });

  it('writes_the_assertive_region_only_from_announcement', () => {
    const page = mount(<ApprovalBanner count={1} summary="s" onShow={vi.fn()}/>);
    const region = page.querySelector('[aria-live="assertive"]')!;
    expect(region.textContent).toBe('');
    expect(region.closest('[role="status"]')).toBeNull();
    act(() => root?.render(<LanguageProvider locale="en-US"><ApprovalBanner count={1} summary="s" announcement="Approval needed: demo" onShow={vi.fn()}/></LanguageProvider>));
    expect(region.textContent).toBe('Approval needed: demo');
  });
});

describe('ApprovalsView', () => {
  const taskId = viewFixture.task_id;

  it('without_a_task_it_renders_nothing_and_calls_no_ipc', async () => {
    const page = mount(<ApprovalsView taskId={undefined}/>);
    await flush();
    expect(tauri.invoke).not.toHaveBeenCalled();
    expect(page.querySelector('article, [aria-live]')).toBeNull();
  });

  it('banner_show_focuses_card_heading_not_button', async () => {
    const page = mount(<ApprovalsView taskId={taskId} taskName="Fix CI"/>);
    await flush();
    act(() => button(page, en['approval.show']).click());
    const heading = page.querySelector('article h3')!;
    expect(document.activeElement).toBe(heading);
    expect(document.activeElement?.tagName).not.toBe('BUTTON');
    expect(heading.getAttribute('tabindex')).toBe('-1');
  });

  it('banner_is_hidden_while_every_card_is_on_screen', async () => {
    const observers: { callback: IntersectionObserverCallback; targets: Element[] }[] = [];
    vi.stubGlobal('IntersectionObserver', class {
      readonly entry: (typeof observers)[number];
      constructor(callback: IntersectionObserverCallback) { this.entry = { callback, targets: [] }; observers.push(this.entry); }
      observe(el: Element) { this.entry.targets.push(el); }
      unobserve() { /* unused */ }
      disconnect() { /* unused */ }
    });
    const page = mount(<ApprovalsView taskId={taskId}/>);
    await flush();
    const report = (isIntersecting: boolean) => act(() => {
      for (const o of observers) o.callback(o.targets.map(target => ({ target, isIntersecting }) as IntersectionObserverEntry), {} as IntersectionObserver);
    });
    report(true);
    expect(page.querySelector('button.approval-show')).toBeNull();
    report(false);
    expect(page.querySelector('button.approval-show')).not.toBeNull();
  });

  it('assertive_announcement_only_for_new_approval', async () => {
    vi.useFakeTimers();
    const page = mount(<ApprovalsView taskId={taskId} taskName="Fix CI"/>);
    await flush();
    await act(async () => { vi.advanceTimersByTime(ANNOUNCE_DELAY_MS); });
    await flush();
    const region = page.querySelector('[aria-live="assertive"]')!;
    const first = region.textContent;
    expect(first).toContain('Fix CI');
    // The same result again: the region is not rewritten.
    const watcher = new MutationObserver(() => undefined);
    watcher.observe(region, { childList: true, characterData: true, subtree: true });
    await poll();
    expect(calls('approvals_pending').length).toBeGreaterThanOrEqual(2);
    expect(watcher.takeRecords()).toHaveLength(0);
    expect(region.textContent).toBe(first);
    // One new approval: the region changes.
    pending = [...pending, view({ approval_id: idN(1), expires_at: future() })];
    await poll();
    expect(region.textContent).not.toBe(first);
    expect(region.textContent).toContain('2');
    watcher.disconnect();
  });

  it('announces_again_when_a_new_approval_follows_one_that_left', async () => {
    // #135 review B2: the second announcement has the same text as the first; it must still
    // change the region, or a screen reader says nothing.
    vi.useFakeTimers();
    const page = mount(<ApprovalsView taskId={taskId} taskName="Fix CI"/>);
    await flush();
    await act(async () => { vi.advanceTimersByTime(ANNOUNCE_DELAY_MS); });
    await flush();
    const region = page.querySelector('[aria-live="assertive"]')!;
    const text = en['approval.announce'].replace('{task}', 'Fix CI');
    expect(region.textContent).toBe(text);
    pending = [];
    await poll();
    expect(page.querySelector('article')).toBeNull();
    const writes: string[] = [];
    const watcher = new MutationObserver(() => writes.push(region.textContent ?? ''));
    watcher.observe(region, { childList: true, characterData: true, subtree: true });
    pending = [view({ approval_id: idN(1), expires_at: future() })];
    await poll();
    await flush();
    expect(page.querySelectorAll('article')).toHaveLength(1);
    expect(writes.length + watcher.takeRecords().length, 'the region was not rewritten').toBeGreaterThan(0);
    expect(region.textContent).toBe(text);
    watcher.disconnect();
  });

  it('a_pending_announcement_never_speaks_for_a_task_that_is_gone', async () => {
    // #149 review: the clear-then-write timer of task A must not fire once A is no longer shown.
    vi.useFakeTimers();
    const page = mount(<ApprovalsView taskId={taskId} taskName="Fix CI"/>);
    await flush();
    expect(page.querySelectorAll('article')).toHaveLength(1);
    // Before the write: another task (with nothing pending) is shown.
    pending = [];
    const other = 'tsk_01JD0000000000000000000009';
    act(() => root?.render(<LanguageProvider locale="en-US"><ApprovalsView taskId={other} taskName="Other"/></LanguageProvider>));
    await flush();
    await act(async () => { vi.advanceTimersByTime(ANNOUNCE_DELAY_MS * 3); });
    await flush();
    const region = page.querySelector('[aria-live="assertive"]');
    expect(region?.textContent ?? '').toBe('');
    expect(page.textContent).not.toContain('Fix CI');
  });

  it('leaving_the_task_clears_the_announcement_timer', async () => {
    vi.useFakeTimers();
    mount(<ApprovalsView taskId={taskId} taskName="Fix CI"/>);
    await flush();
    // The poll timer and the announcement's write are both waiting.
    expect(vi.getTimerCount()).toBeGreaterThanOrEqual(2);
    act(() => root?.render(<LanguageProvider locale="en-US"><ApprovalsView taskId={undefined}/></LanguageProvider>));
    expect(vi.getTimerCount()).toBe(0);
  });

  it('only_the_approval_announcement_is_assertive', async () => {
    const page = mount(<ApprovalsView taskId={taskId}/>);
    await flush();
    resolveReply = async () => { throw { code: 'not_pending', message: 'x' }; };
    act(() => button(page, en['approval.approve']).click());
    await flush();
    expect(page.querySelectorAll('[aria-live="assertive"], [role="alert"]')).toHaveLength(1);
  });

  it('sends_the_shown_fingerprint_and_collapses_the_card', async () => {
    const page = mount(<ApprovalsView taskId={taskId}/>);
    await flush();
    act(() => button(page, en['approval.deny']).click());
    await flush();
    expect(calls('approval_resolve')).toEqual([[
      'approval_resolve',
      { taskId, approvalId: viewFixture.approval_id, decision: 'deny', fingerprint: viewFixture.operation_fingerprint },
    ]]);
    expect(page.textContent).toContain(en['approval.result.denied']);
    expect(page.querySelector('pre, article button')).toBeNull();
  });

  it('every_decision_value_is_sent_verbatim', async () => {
    for (const decision of DECISIONS) {
      tauri.invoke.mockClear();
      const page = mount(<ApprovalsView taskId={taskId}/>);
      await flush();
      act(() => button(page, en[decision === 'approve' ? 'approval.approve' : 'approval.deny']).click());
      await flush();
      expect(calls('approval_resolve')[0]?.[1]).toMatchObject({ decision });
      act(() => root?.unmount());
      container?.remove();
    }
  });

  it('backend_errors_show_their_message_and_reload_the_list', async () => {
    const messages: Record<ResolveError, string> = {
      not_found: en['approval.error.not_found'],
      not_pending: 'This approval was already handled or is no longer valid',
      expired: 'Expired; treated as denied',
      wrong_task: en['approval.error.wrong_task'],
      fingerprint_mismatch: 'Content changed; reloaded',
      reveal_required: en['approval.error.reveal_required'],
      incomplete: en['approval.error.incomplete'],
      rejected: en['approval.error.rejected'],
    };
    for (const error of RESOLVE_ERRORS) {
      tauri.invoke.mockClear();
      resolveReply = async () => { throw { code: error, message: 'internal detail' }; };
      const page = mount(<ApprovalsView taskId={taskId}/>);
      await flush();
      const before = calls('approvals_pending').length;
      act(() => button(page, en['approval.approve']).click());
      await flush();
      expect(page.textContent, error).toContain(messages[error]);
      expect(page.textContent).not.toContain('internal detail');
      expect(calls('approvals_pending').length, error).toBeGreaterThan(before);
      // The card is still decidable only if the backend still lists it.
      expect(page.querySelector('article button')).not.toBeNull();
      act(() => root?.unmount());
      container?.remove();
    }
  });

  it('invalid_items_from_the_backend_are_not_rendered', async () => {
    const warn = vi.spyOn(console, 'warn').mockImplementation(() => undefined);
    const broken: Record<string, unknown> = { ...view() };
    delete broken.operation_fingerprint;
    broken.title = 'must not appear';
    pending = [broken as unknown as ApprovalView];
    const page = mount(<ApprovalsView taskId={taskId}/>);
    await flush();
    expect(page.querySelector('article')).toBeNull();
    expect(page.textContent).not.toContain('must not appear');
    expect(warn).toHaveBeenCalled();
    warn.mockRestore();
  });

  it('show_original_calls_approval_reveal_then_approve_sends_the_fingerprint', async () => {
    const original = { command: "curl -H 'Cookie: s3cr3t' x", locations: [], reported: [] };
    revealReply = async () => structuredClone(original);
    pending = [view({ command: "curl -H 'Cookie: [REDACTED:auth_header]' x", command_redacted: true })];
    vi.useFakeTimers();
    const page = mount(<ApprovalsView taskId={taskId}/>);
    await flush();
    expect(button(page, en['approval.approve']).disabled).toBe(true);
    await act(async () => { button(page, en['approval.reveal']).click(); });
    await flush();
    expect(calls('approval_reveal')).toEqual([['approval_reveal', { taskId, approvalId: viewFixture.approval_id }]]);
    expect(page.querySelector('.approval-original pre')?.textContent).toBe(original.command);
    // A poll re-renders the same card: what was revealed stays until the card closes.
    await poll();
    expect(page.querySelector('.approval-original pre')?.textContent).toBe(original.command);
    act(() => button(page, en['approval.approve']).click());
    await flush();
    expect(calls('approval_resolve')[0]?.[1]).toMatchObject({ decision: 'approve', fingerprint: viewFixture.operation_fingerprint });
    expect(page.textContent).not.toContain('s3cr3t');
  });

  it('a_reveal_reply_of_the_wrong_shape_is_not_shown', async () => {
    revealReply = async () => ({ command: 42, locations: [], reported: [] });
    pending = [view({ command_redacted: true })];
    const page = mount(<ApprovalsView taskId={taskId}/>);
    await flush();
    await act(async () => { button(page, en['approval.reveal']).click(); });
    await flush();
    expect(page.querySelector('.approval-original')).toBeNull();
    expect(button(page, en['approval.approve']).disabled).toBe(true);
  });

  it('inbox_rows_are_not_part_of_this_view_and_no_global_key_resolves', async () => {
    const page = mount(<ApprovalsView taskId={taskId}/>);
    await flush();
    for (const key of ['y', 'n', 'a', 'Enter']) press(document, { key });
    expect(calls('approval_resolve')).toHaveLength(0);
    expect(page.querySelectorAll('article')).toHaveLength(1);
  });
});

describe('IPC contract', () => {
  it('invalid_ipc_item_is_dropped', () => {
    const missing: Record<string, unknown> = { ...view() };
    delete missing.operation_fingerprint;
    expect(isApprovalView(missing)).toBe(false);
    expect(isApprovalView({ ...view(), operation_fingerprint: 'A'.repeat(64) })).toBe(false);
    expect(isApprovalView({ ...view(), approval_id: 'x' })).toBe(false);
    expect(isApprovalView({ ...view(), classified_kind: 'nope' })).toBe(false);
    expect(isApprovalView({ ...view(), policy_hint: 'nope' })).toBe(false);
    expect(isApprovalView({ ...view(), command: 42 })).toBe(false);
    expect(isApprovalView({ ...view(), command_truncated: 'no' })).toBe(false);
    expect(isApprovalView({ ...view(), command_redacted: undefined })).toBe(false);
    expect(isApprovalView({ ...view(), locations: undefined })).toBe(false);
    expect(isApprovalView({ ...view(), locations: ['a', 1] })).toBe(false);
    expect(isApprovalView({ ...view(), locations: [['a']] })).toBe(false);
    expect(isApprovalView({ ...view(), command: 'npm test' })).toBe(false);
    expect(isApprovalView({ ...view(), command: [{ kind: 'html', text: 'x' }] })).toBe(false);
    expect(isApprovalView({ ...view(), marker_lookalike: undefined })).toBe(false);
    expect(isApprovalView(null)).toBe(false);
  });

  it('ipc_fixture_matches_type_guard', () => {
    expect(isApprovalView(viewFixture)).toBe(true);
    expect(isApprovalView({ ...view(), locations_redacted: undefined })).toBe(false);
    expect(isApprovalView({ ...view(), incomplete: 'no' })).toBe(false);
    expect(isApprovalReveal(revealFixture)).toBe(true);
    expect(isApprovalReveal({ locations: [], reported: [] })).toBe(true);
    expect(isApprovalReveal({ command: 1, locations: [], reported: [] })).toBe(false);
    expect(isApprovalReveal({ command: 'x', reported: [] })).toBe(false);
    expect(isApprovalReveal({ locations: [] })).toBe(false);
    expect(isApprovalReveal({ locations: [], reported: [1] })).toBe(false);
  });

  it('reported_changes_are_checked', () => {
    const change = { path: [{ kind: 'text', text: 'a.ts' }], effect: 'edited', listed: true };
    const withChange = (over: Record<string, unknown>) => isApprovalView({ ...view(), reported_changes: [{ ...change, ...over }] });
    expect(withChange({})).toBe(true);
    for (const over of [{ path: undefined }, { path: 'a.ts' }, { path: ['a.ts'] }, { effect: undefined }, { effect: 'deleted' },
      { listed: undefined }, { listed: 'yes' }]) {
      expect(withChange(over), JSON.stringify(over)).toBe(false);
    }
    for (const over of [{ reported_changes: undefined }, { reported_changes: {} }, { reported_more: undefined }, { reported_more: 0 },
      { changes_unseen: undefined }, { changes_unseen: 'no' }]) {
      expect(isApprovalView({ ...view(), ...over }), JSON.stringify(over)).toBe(false);
    }
  });

  it('approval_values_match_fixture', () => {
    expect(new Set(RESOLVE_ERRORS)).toEqual(new Set(valuesFixture.resolve_errors));
    expect(new Set(POLICY_HINTS)).toEqual(new Set(valuesFixture.policy_hints));
    expect(new Set(DECISIONS)).toEqual(new Set(valuesFixture.decisions));
    expect(new Set(REPORTED_EFFECTS)).toEqual(new Set(valuesFixture.reported_effects));
    expect(REPORTED_EFFECTS.length).toBe(valuesFixture.reported_effects.length);
    expect(RESOLVE_ERRORS.length).toBe(valuesFixture.resolve_errors.length);
    expect(POLICY_HINTS.length).toBe(valuesFixture.policy_hints.length);
    expect(DECISIONS.length).toBe(valuesFixture.decisions.length);
    // #176 round 2 review: one segment of each Rust `Segment` kind, as serialized there.
    expect(valuesFixture.segments.every(isSegment)).toBe(true);
    const kinds = new Set<string>(valuesFixture.segments.map(s => s.kind));
    expect(kinds).toEqual(new Set(['text', 'redacted', 'truncated'] satisfies Segment['kind'][]));
    expect(kinds.size).toBe(valuesFixture.segments.length);
    // #204 round 1 review: the rule names the backend writes in `[REDACTED:<rule>]` (RedactionRule::as_str), depth bound included.
    expect(new Set<string>([...KNOWN_RULES, DEPTH_RULE])).toEqual(new Set(valuesFixture.redaction_rules));
    expect(KNOWN_RULES.length + 1).toBe(valuesFixture.redaction_rules.length);
    for (const bad of [{ kind: 'chip', text: 'x' }, { kind: 'text' }, { kind: 'redacted' }, { kind: 'redacted', rule: '' }, { kind: 'redacted', rule: 'Api Key' }, { kind: 'redacted', rule: '../x' }, { kind: 'redacted', rule: 'a]b' }, { kind: 'truncated', omitted: -1 },
      { kind: 'truncated', omitted: 1.5 }, { kind: 'truncated', omitted: '9' }, 'x', null]) {
      expect(isSegment(bad), JSON.stringify(bad)).toBe(false);
    }
  });

  it('marker_look_alikes_match_the_backend_fixture', () => {
    // #149 round 4, #176 round 1 reviews: the same algorithm on both sides, so every shared case agrees, and one
    // table and one set of CJK ranges (as sets).
    const missed = [...markerFixture.looks_like_marker, ...markerFixture.accepted_false_positives]
      .filter(text => !looksLikeMarker(text));
    expect(missed).toEqual([]);
    expect(markerFixture.plain.filter(looksLikeMarker)).toEqual([]);
    // #176 round 2 review: the cases the check may miss return what lookalike.rs returns (recorded in the fixture).
    const undecided = markerFixture.undecided as [string, boolean][];
    expect(undecided.length).toBeGreaterThan(0);
    expect(undecided.filter(([text, flagged]) => looksLikeMarker(text) !== flagged)).toEqual([]);
    const table = Object.entries(MARKER_CONFUSABLES);
    expect(new Set(table.map(([from, to]) => `${from}${to}`)))
      .toEqual(new Set(markerFixture.confusables.map(([from, to]) => `${from}${to}`)));
    expect(table.length).toBe(markerFixture.confusables.length);
    expect(new Set(MARKER_CJK.map(([lo, hi]) => `${lo}-${hi}`)))
      .toEqual(new Set(markerFixture.cjk_ranges.map(([lo, hi]) => `${parseInt(lo, 16)}-${parseInt(hi, 16)}`)));
    expect(MARKER_CJK.length).toBe(markerFixture.cjk_ranges.length);
  });
});
