import { afterEach, describe, expect, it } from 'vitest';
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import fixture from '../../src-tauri/tests/fixtures/ipc/session_config_view.json';
import { SessionConfigBadge } from './SessionConfigBadge';
import { LanguageProvider } from '../i18n/context';
import type { Locale } from '../i18n/language';
import { CONFIG_VALUE_SOURCES, CONFIG_VALUE_STATUSES } from '../ipc/contract';
import { SESSION_CONFIG_ERROR_CODES, isSessionConfigView, type ConfigValue, type SessionConfigView } from '../ipc/sessionConfig';

(globalThis as typeof globalThis & { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

let root: Root | undefined;
let container: HTMLDivElement | undefined;

/** The shared Rust fixture's view, checked by the type guard before any test uses it. */
function base(): SessionConfigView {
  const view: unknown = structuredClone(fixture.view);
  if (!isSessionConfigView(view)) throw new Error('fixture view does not match SessionConfigView');
  return view;
}

const [REPORTED, UNKNOWN] = CONFIG_VALUE_STATUSES;
const unknownValue = { status: UNKNOWN } as ConfigValue;

function render(view: SessionConfigView, locale: Locale = 'en-US') {
  container = document.createElement('div');
  document.body.appendChild(container);
  root = createRoot(container);
  act(() => root?.render(<LanguageProvider locale={locale}><SessionConfigBadge view={view}/></LanguageProvider>));
  return container;
}

afterEach(() => {
  act(() => root?.unmount());
  root = undefined;
  container?.remove();
  container = undefined;
});

describe('SessionConfigBadge', () => {
  it('unknown_values_say_unknown', () => {
    const view = { ...base(), permission_mode: unknownValue, model: unknownValue, effort: unknownValue, agent_version: unknownValue };
    const text = render(view).textContent ?? '';
    expect(text).toContain('Mode: Unknown');
    expect(text).toContain('Model: Unknown');
    expect(text).toContain('Effort: Unknown');
    expect(text).toContain('Agent version: Unknown');
    act(() => root?.unmount());
    const zh = render(view, 'zh-TW').textContent ?? '';
    expect(zh).toContain('未知');
    expect(zh).not.toContain('Unknown');
  });

  it('mode_not_set_notice', () => {
    const { requested_permission_mode: _requested, ...rest } = base();
    const view: SessionConfigView = { ...rest, mode_drifted: false, edits_without_permission: false };
    const page = render(view).textContent;
    expect(page).toContain('Mode not set by AgentDock');
    expect(page).toContain('AgentDock cannot see or stop what the agent does without asking');
    act(() => root?.unmount());
    expect(render(view, 'zh-TW').textContent).toContain('它不詢問就做的事，AgentDock 看不到也擋不了');
    act(() => root?.unmount());
    const set = render(base());
    expect(set.textContent).not.toContain('Mode not set by AgentDock');
  });

  it('drift_and_bypass_warnings_are_text', () => {
    const model = { status: REPORTED, value: '<b>model</b>', source: CONFIG_VALUE_SOURCES[1] } as ConfigValue;
    const page = render({ ...base(), model, mode_drifted: true, edits_without_permission: true });
    expect(page.querySelector('b')).toBeNull();
    expect(page.textContent).toContain('Model: <b>model</b>');
    expect(page.textContent).toContain('Mode: code');
    expect(page.textContent).toContain('The agent changed its mode');
    expect(page.textContent).toContain('This session edited files without ever asking for permission. The agent may be running in its own auto or bypass mode; AgentDock cannot see or enforce that.');
    act(() => root?.unmount());
    const quiet = render({ ...base(), mode_drifted: false, edits_without_permission: false });
    expect(quiet.textContent).not.toContain('changed its mode');
    expect(quiet.textContent).not.toContain('without ever asking');
    act(() => root?.unmount());
    const zh = render({ ...base(), mode_drifted: true, edits_without_permission: true }, 'zh-TW');
    expect(zh.textContent).toContain('agent 自行變更了模式');
    expect(zh.textContent).toContain('AgentDock 看不到也無法強制');
  });

  it('ipc_fixture_matches_types', () => {
    expect(isSessionConfigView(fixture.view)).toBe(true);
    expect(new Set(SESSION_CONFIG_ERROR_CODES)).toEqual(new Set(fixture.error_codes));
    expect(SESSION_CONFIG_ERROR_CODES.length).toBe(fixture.error_codes.length);
    expect(isSessionConfigView({ ...fixture.view, model: { status: REPORTED } })).toBe(false);
    expect(isSessionConfigView({ ...fixture.view, model: { status: UNKNOWN, value: 'x' } })).toBe(false);
    expect(isSessionConfigView({ ...fixture.view, permission_requests_received: -1 })).toBe(false);
    expect(isSessionConfigView(null)).toBe(false);
  });
});
