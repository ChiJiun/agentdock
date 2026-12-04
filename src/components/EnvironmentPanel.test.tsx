import { afterEach, describe, expect, it, vi } from 'vitest';

const tauri = vi.hoisted(() => ({ invoke: vi.fn() }));
vi.mock('@tauri-apps/api/core', () => ({ invoke: tauri.invoke }));
import { act, type ReactNode } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import fixture from '../../src-tauri/tests/fixtures/ipc/env_report.json';
import { EnvironmentPanel } from './EnvironmentPanel';
import { EnvironmentWarning } from './EnvironmentWarning';
import { LanguageProvider } from '../i18n/context';
import type { Locale } from '../i18n/language';
import {
  ENV_REASONS, PROBES, PROBE_STATUSES, SEVERITIES, isEnvReport, type EnvReport,
} from '../ipc/environment';

(globalThis as typeof globalThis & { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

let root: Root | undefined;
let container: HTMLDivElement | undefined;

function render(node: ReactNode, locale: Locale = 'en-US') {
  container = document.createElement('div');
  document.body.appendChild(container);
  root = createRoot(container);
  act(() => root?.render(<LanguageProvider locale={locale}>{node}</LanguageProvider>));
  return container;
}

function report(): EnvReport {
  if (!isEnvReport(fixture.report)) throw new Error('fixture report does not match the TS types');
  return structuredClone(fixture.report);
}

const [found, missing] = PROBE_STATUSES;
const [, advisory, info] = SEVERITIES;
const noop = () => undefined;

afterEach(() => {
  act(() => root?.unmount());
  root = undefined;
  container?.remove();
  container = undefined;
  vi.restoreAllMocks();
});

describe('EnvironmentPanel', () => {
  it('blocking_shown_first', () => {
    const page = render(<EnvironmentPanel report={report()} loading={false} onRefresh={noop} onClose={noop}/>);
    const order = [...page.querySelectorAll('[data-probe]')].map(el => el.getAttribute('data-probe'));
    expect(order[0]).toBe('git');
    expect(order).toEqual(['git', 'git_bash', 'node']);
    expect(page.textContent).toContain('Blocking');
  });

  it('install_links_are_plain_links_no_auto_open', () => {
    const open = vi.spyOn(window, 'open').mockImplementation(() => null);
    const refresh = vi.fn();
    const page = render(<>
      <EnvironmentPanel report={report()} loading={false} onRefresh={refresh} onClose={noop}/>
      <EnvironmentWarning report={report()}/>
    </>);
    // The app cannot open the system browser (no opener, Tauri drops target=_blank): the
    // address is shown as selectable text in the panel and in the warning, never as a link.
    expect(page.querySelectorAll('a')).toHaveLength(0);
    const urls = [...page.querySelectorAll('[data-install-url]')].map(el => el.textContent);
    expect(urls.length).toBeGreaterThan(0);
    for (const url of urls) expect(url).toMatch(/^https:\/\//);
    // Found probes get no install address; failed ones do, in the panel and in the warning.
    expect(page.querySelector('[data-probe="node"] [data-install-url]')).toBeNull();
    expect(page.querySelector('[data-probe="git"] [data-install-url]')?.textContent).toBe('https://git-scm.com/install/windows');
    expect(page.querySelector('[data-env-warning] [data-install-url]')?.textContent).toBe('https://git-scm.com/install/windows');
    act(() => page.querySelector<HTMLButtonElement>('[data-env-refresh]')?.click());
    expect(refresh).toHaveBeenCalledTimes(1);
    expect(open).not.toHaveBeenCalled();
    expect(tauri.invoke).not.toHaveBeenCalled();
  });

  it('zh_tw_labels', () => {
    const page = render(<EnvironmentPanel report={report()} loading={false} onRefresh={noop} onClose={noop}/>, 'zh-TW');
    expect(page.textContent).toContain('環境');
    expect(page.textContent).toContain('阻擋');
    expect(page.textContent).toContain('無法使用');
    expect(page.textContent).toContain('在此平台不執行的檢查');
    expect(page.textContent).toContain('重新檢查');
  });

  it('warning_only_for_blocking_or_adapter_advisory', () => {
    // Fixture: git (blocking) is unusable -> warned.
    let page = render(<EnvironmentWarning report={report()}/>);
    expect(page.querySelector('[data-env-warning]')?.textContent).toContain('Git');
    act(() => root?.unmount());

    // Git found: only the advisory Git Bash probe (used by "claude") is left.
    const advisoryOnly = report();
    advisoryOnly.probes = advisoryOnly.probes.map(p => p.probe === 'git' ? { ...p, status: found, reason: undefined } : p);
    page = render(<EnvironmentWarning report={advisoryOnly} adapterId="claude"/>);
    expect(page.querySelector('[data-env-warning]')?.textContent).toContain('Git Bash');
    act(() => root?.unmount());
    page = render(<EnvironmentWarning report={advisoryOnly} adapterId="codex"/>);
    expect(page.querySelector('[data-env-warning]')).toBeNull();
    act(() => root?.unmount());

    // Only an `info` probe failed: no warning.
    const infoOnly = report();
    infoOnly.probes = infoOnly.probes.map(p => ({ ...p, status: p.severity === info ? missing : found }));
    page = render(<EnvironmentWarning report={infoOnly}/>);
    expect(page.querySelector('[data-env-warning]')).toBeNull();
    act(() => root?.unmount());

    // Advisory with no adapter using it: no warning.
    const unused = report();
    unused.probes = unused.probes.map(p => p.severity === advisory ? { ...p, used_by: [] } : { ...p, status: found });
    page = render(<EnvironmentWarning report={unused}/>);
    expect(page.querySelector('[data-env-warning]')).toBeNull();
    act(() => root?.unmount());
    page = render(<EnvironmentWarning report={null}/>);
    expect(page.querySelector('[data-env-warning]')).toBeNull();
  });

  it('ipc_fixture_matches_types', () => {
    expect(new Set(PROBES)).toEqual(new Set(fixture.probes));
    expect(new Set(PROBE_STATUSES)).toEqual(new Set(fixture.statuses));
    expect(new Set(SEVERITIES)).toEqual(new Set(fixture.severities));
    expect(new Set(ENV_REASONS)).toEqual(new Set(fixture.reasons));
    expect(isEnvReport(fixture.report)).toBe(true);
    expect(isEnvReport({ ...fixture.report, probes: [{ ...fixture.report.probes[0], path: null }] })).toBe(false);
    const page = render(<EnvironmentPanel report={report()} loading={false} onRefresh={noop} onClose={noop}/>);
    expect(page.textContent).toContain('linux verifier');
    expect(page.textContent).toContain('2.20.0');
    expect(page.querySelector('[data-env-unreadable]')?.textContent).toContain('checks.json');
    act(() => root?.unmount());
    // Two projects may each have a check with the same name: both rows are shown.
    const twice = { ...report(), platform_skipped_checks: ['lint', 'lint'] };
    const errors = vi.spyOn(console, 'error').mockImplementation(() => undefined);
    const again = render(<EnvironmentPanel report={twice} loading={false} onRefresh={noop} onClose={noop}/>);
    expect(again.querySelectorAll('[data-env-skipped] li')).toHaveLength(2);
    expect(errors).not.toHaveBeenCalled();
  });
});
