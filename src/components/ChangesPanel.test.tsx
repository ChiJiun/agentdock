import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const tauri = vi.hoisted(() => ({ invoke: vi.fn() }));
vi.mock('@tauri-apps/api/core', () => ({ invoke: tauri.invoke }));
import { StrictMode, act, type ReactElement } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import fixture from '../../src-tauri/tests/fixtures/ipc/changes_summary.json';
import { ChangesView } from './ChangesPanel';
import { LanguageProvider } from '../i18n/context';
import type { Locale } from '../i18n/language';
import { catalogs } from '../i18n/messages';
import {
  CHANGE_KINDS, CHANGES_ERROR_CODES, CHANGES_POLL_MS, UPSTREAM_KINDS,
  isChangesSummary, isFileDiff, type ChangesErrorCode, type ChangesSummary, type FileDiff, type StartupCode,
  type UpstreamState,
} from '../ipc/changes';

/** Codes are type-checked against the fixture-mirrored union (no free-typed string). */
const code = (c: ChangesErrorCode | StartupCode) => c;

(globalThis as typeof globalThis & { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const internals = window as unknown as Record<string, unknown>;
const en = catalogs['en-US'];
const zh = catalogs['zh-TW'];
let root: Root | undefined;
let container: HTMLDivElement | undefined;

/** The shared Rust fixture, checked by the type guard before any test uses it. */
function summary(): ChangesSummary {
  const value: unknown = structuredClone(fixture.summary);
  if (!isChangesSummary(value)) throw new Error('changes_summary.json does not match ChangesSummary');
  return value;
}

const [sensitiveFile, scriptFile, binaryFile, renamedFile] = summary().changes.files.map(f => f.path) as [string, string, string, string];

type Reply = { ok: unknown } | { err: unknown };
let summaryReply: () => Promise<unknown>;
let diffReplies: Record<string, Reply>;

function calls(command: string) {
  return tauri.invoke.mock.calls.filter(([name]) => name === command);
}

async function flush() {
  await act(async () => {
    await Promise.resolve();
  });
}

/** `null` renders without a task (a default parameter would turn `undefined` into 'tsk_1'). */
async function render(taskId: string | null = 'tsk_1', locale: Locale = 'en-US') {
  container = document.createElement('div');
  document.body.appendChild(container);
  root = createRoot(container);
  await act(async () => {
    root?.render(<LanguageProvider locale={locale}><ChangesView taskId={taskId ?? undefined}/></LanguageProvider>);
  });
  await flush();
  return container;
}

async function rerender(taskId: string | undefined, locale: Locale = 'en-US') {
  await act(async () => {
    root?.render(<LanguageProvider locale={locale}><ChangesView taskId={taskId}/></LanguageProvider>);
  });
  await flush();
}

function fileButton(page: HTMLElement, path: string): HTMLButtonElement {
  const button = [...page.querySelectorAll<HTMLButtonElement>('[data-path]')].find(b => b.dataset.path === path);
  if (!button) throw new Error(`no file row for ${path}`);
  return button;
}

async function open(page: HTMLElement, path: string) {
  await act(async () => {
    fileButton(page, path).click();
  });
  await flush();
}

function diffFor(path: string, hunks_text: string, truncated = false): FileDiff {
  return { path, hunks_text, truncated };
}

beforeEach(() => {
  internals.__TAURI_INTERNALS__ = {};
  summaryReply = async () => summary();
  diffReplies = {};
  tauri.invoke.mockReset();
  tauri.invoke.mockImplementation(async (command: string, args: { path?: string }) => {
    if (command === 'changes_summary') return summaryReply();
    if (command === 'changes_file_diff') {
      const reply = diffReplies[args.path ?? ''];
      if (!reply) throw new Error(`unexpected diff of ${args.path}`);
      if ('err' in reply) throw reply.err;
      return reply.ok;
    }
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
});

describe('ChangesPanel', () => {
  it('ipc_fixture_matches_type_guard', () => {
    expect(isChangesSummary(fixture.summary)).toBe(true);
    expect(new Set(UPSTREAM_KINDS)).toEqual(new Set(fixture.values.upstream_kinds));
    expect(UPSTREAM_KINDS.length).toBe(fixture.values.upstream_kinds.length);
    expect(new Set(CHANGE_KINDS)).toEqual(new Set(fixture.values.change_kinds));
    expect(CHANGE_KINDS.length).toBe(fixture.values.change_kinds.length);
    expect(new Set(CHANGES_ERROR_CODES)).toEqual(new Set(fixture.error_codes));
    expect(CHANGES_ERROR_CODES.length).toBe(fixture.error_codes.length);
    // The guard rejects what the backend never sends.
    const bad = structuredClone(fixture.summary) as unknown as { changes: { files: { kind: string }[] } };
    bad.changes.files[0]!.kind = 'copied';
    expect(isChangesSummary(bad)).toBe(false);
    const nulled = structuredClone(fixture.summary) as unknown as { changes: { base_sha: unknown } };
    nulled.changes.base_sha = null;
    expect(isChangesSummary(nulled)).toBe(false);
    expect(isFileDiff(diffFor('a', '@@ -1 +1 @@\n'))).toBe(true);
    expect(isFileDiff({ path: 'a', hunks_text: '' })).toBe(false);
  });

  it('header_with_and_without_base', async () => {
    const page = await render();
    expect(page.textContent).toContain('Since task start: 4 files');
    expect(page.textContent).toContain('+4');
    expect(page.textContent).toContain('−1');
    expect(page.textContent).not.toContain(en['changes.noBase']);
    act(() => root?.unmount());

    const { base_sha: _base, ...changes } = summary().changes;
    summaryReply = async () => ({ ...summary(), changes });
    const noBase = await render();
    expect(noBase.textContent).toContain(en['changes.noBase']);
    expect(noBase.textContent).not.toContain('Since task start');
    act(() => root?.unmount());
    const zhPage = await render('tsk_1', 'zh-TW');
    expect(zhPage.textContent).toContain(zh['changes.noBase']);
  });

  it('upstream_four_states_text', async () => {
    const states: Record<(typeof UPSTREAM_KINDS)[number], [UpstreamState, string, string]> = {
      no_remote: [{ kind: UPSTREAM_KINDS[0] }, 'No remote', '沒有 remote'],
      no_upstream: [{ kind: UPSTREAM_KINDS[1] }, 'No upstream', '沒有 upstream'],
      tracking: [{ kind: UPSTREAM_KINDS[2], upstream: 'origin/x', ahead: 2, behind: 5 }, 'Ahead 2, behind 5', '領先 2、落後 5'],
      gone: [{ kind: UPSTREAM_KINDS[3], upstream: 'origin/x' }, 'Upstream no longer exists', 'upstream 已不存在'],
    };
    const seen = new Set<string>();
    for (const [state, english, chinese] of Object.values(states)) {
      summaryReply = async () => ({ ...summary(), status: { ...summary().status, upstream: state } });
      const page = await render();
      const text = page.querySelector('[data-upstream]')?.textContent ?? '';
      expect(text).toContain(english);
      seen.add(text);
      act(() => root?.unmount());
      const zhPage = await render('tsk_1', 'zh-TW');
      expect(zhPage.querySelector('[data-upstream]')?.textContent).toContain(chinese);
      act(() => root?.unmount());
    }
    expect(seen.size).toBe(4);
  });

  it('status_letters_have_text_labels', async () => {
    const files = CHANGE_KINDS.map((kind, i) => ({ path: `f${i}.txt`, kind, added: 1, removed: 0, binary: false, sensitive: false }));
    summaryReply = async () => ({ ...summary(), changes: { ...summary().changes, files } });
    const page = await render();
    const letters = [...page.querySelectorAll<HTMLElement>('.change-letter')];
    expect(letters).toHaveLength(CHANGE_KINDS.length);
    const labels = new Set<string>();
    for (const letter of letters) {
      const label = letter.getAttribute('aria-label') ?? '';
      expect(label.length).toBeGreaterThan(1);
      expect(letter.getAttribute('title')).toBe(label);
      labels.add(label);
    }
    expect(labels.size).toBe(CHANGE_KINDS.length);
    expect(letters.map(l => l.textContent).join('')).toBe('AMDR?TU');
    // Renamed rows show the old path, binary rows say so instead of counts.
    expect(fileButton(await rerenderWithFixture(), renamedFile).textContent).toContain('src/old name.ts → src/新 名稱.ts');
    expect(fileButton(container!, binaryFile).textContent).toContain(en['changes.binary']);
  });

  it('diff_sign_column_rendered', async () => {
    diffReplies[scriptFile] = { ok: diffFor(scriptFile, '@@ -1,2 +1,2 @@\n+x\n-y\n z\n\\ No newline at end of file\n') };
    const page = await render();
    await open(page, scriptFile);
    const lines = [...page.querySelectorAll<HTMLElement>('.diff-line')];
    expect(lines.map(l => l.querySelector('.diff-sign')?.textContent)).toEqual(['', '+', '−', '', '']);
    expect(lines.map(l => l.querySelector('.diff-text')?.textContent)).toEqual(['@@ -1,2 +1,2 @@', 'x', 'y', 'z', '\\ No newline at end of file']);
    expect(lines.map(l => l.className)).toEqual(['diff-line hunk', 'diff-line added', 'diff-line removed', 'diff-line context', 'diff-line meta']);
    expect(calls('changes_file_diff')).toEqual([['changes_file_diff', { taskId: 'tsk_1', path: scriptFile }]]);
  });

  it('diff_rendered_as_text', async () => {
    diffReplies[scriptFile] = { ok: diffFor(scriptFile, '@@ -0,0 +1 @@\n+<script>alert(1)</script><img src=x onerror=alert(2)>\n') };
    const page = await render();
    expect(page.querySelector('script')).toBeNull();
    expect(fileButton(page, scriptFile).textContent).toContain('<script>alert(1)</script>.md');
    await open(page, scriptFile);
    expect(page.querySelector('script')).toBeNull();
    expect(page.querySelector('img')).toBeNull();
    expect(page.textContent).toContain('<script>alert(1)</script><img src=x onerror=alert(2)>');
  });

  it('sensitive_and_binary_messages', async () => {
    const page = await render();
    // Files the backend flags are never asked for.
    await open(page, sensitiveFile);
    expect(page.textContent).toContain(en['changes.sensitive']);
    expect(fileButton(page, sensitiveFile).textContent).toContain(en['changes.sensitiveTag']);
    await open(page, binaryFile);
    expect(page.textContent).toContain(en['changes.binaryFile']);
    expect(calls('changes_file_diff')).toHaveLength(0);
    // The backend's own refusals show the same texts.
    diffReplies[scriptFile] = { err: { code: code('sensitive_file'), message: 'x' } };
    await open(page, scriptFile);
    expect(page.querySelector('[data-diff-state]')?.textContent).toBe(en['changes.sensitive']);
    diffReplies[scriptFile] = { err: { code: code('binary_file'), message: 'x' } };
    await open(page, scriptFile);
    expect(page.querySelector('[data-diff-state]')?.textContent).toBe(en['changes.binaryFile']);
    expect(page.querySelector('.diff-line')).toBeNull();
  });

  it('error_codes_have_texts', async () => {
    const shown = new Set<string>();
    for (const code of CHANGES_ERROR_CODES) {
      diffReplies[scriptFile] = { err: { code, message: 'redacted detail' } };
      const page = await render();
      await open(page, scriptFile);
      const text = page.querySelector('[data-diff-state]')?.textContent ?? '';
      expect(text, code).not.toBe('');
      expect(text, code).not.toContain(en['changes.error.unknown'].replace(' {message}', ''));
      shown.add(text);
      act(() => root?.unmount());
    }
    // Every code has its own text.
    expect(shown.size).toBe(CHANGES_ERROR_CODES.length);
    diffReplies[scriptFile] = { err: { code: code('file_not_readable'), message: '' } };
    const page = await render('tsk_1', 'zh-TW');
    await open(page, scriptFile);
    expect(page.querySelector('[data-diff-state]')?.textContent).toBe(zh['changes.error.file_not_readable']);
    // Summary errors use the same table; an unknown code still shows its message as text.
    act(() => root?.unmount());
    summaryReply = async () => { throw { code: code('worktree_not_ready'), message: 'x' }; };
    expect((await render()).textContent).toContain(en['changes.error.worktree_not_ready']);
    act(() => root?.unmount());
    summaryReply = async () => { throw new Error('<b>boom</b>'); };
    const unknown = await render();
    expect(unknown.textContent).toContain('Could not load changes: <b>boom</b>');
    expect(unknown.querySelector('b')).toBeNull();
  });

  it('truncated_and_capped_notices', async () => {
    summaryReply = async () => ({
      ...summary(),
      status: { ...summary().status, ignored: 10000, ignored_capped: true },
      changes: { ...summary().changes, files_capped: true },
    });
    diffReplies[scriptFile] = { ok: diffFor(scriptFile, '@@ -1 +1 @@\n+a\n', true) };
    const page = await render();
    expect(page.textContent).toContain('Only the first 4 files are listed.');
    expect(page.textContent).toContain('Ignored 10000+');
    await open(page, scriptFile);
    expect(page.textContent).toContain(en['changes.truncated']);
    diffReplies[scriptFile] = { ok: diffFor(scriptFile, '@@ -1 +1 @@\n+a\n') };
    await open(page, scriptFile);
    expect(page.textContent).not.toContain(en['changes.truncated']);
    // An empty diff body (for example a submodule) is said, not shown as a blank box.
    diffReplies[scriptFile] = { ok: diffFor(scriptFile, '') };
    await open(page, scriptFile);
    expect(page.textContent).toContain(en['changes.emptyDiff']);
  });

  it('empty_change_set', async () => {
    summaryReply = async () => ({ ...summary(), changes: { ...summary().changes, files: [], added: 0, removed: 0 } });
    const page = await render();
    expect(page.textContent).toContain(en['changes.empty.base']);
    expect(page.querySelectorAll('[data-path]')).toHaveLength(0);
    act(() => root?.unmount());
    const { base_sha: _base, ...rest } = summary().changes;
    summaryReply = async () => ({ ...summary(), changes: { ...rest, files: [], added: 0, removed: 0 } });
    expect((await render('tsk_1', 'zh-TW')).textContent).toContain(zh['changes.empty.noBase']);
  });

  it('no_task_shows_not_linked_and_calls_nothing', async () => {
    const page = await render(null);
    expect(page.textContent).toContain(en['changes.notLinked']);
    expect(tauri.invoke).not.toHaveBeenCalled();
  });

  it('polls_every_3s_without_overlap_and_stops_on_unmount', async () => {
    expect(CHANGES_POLL_MS).toBe(3000);
    vi.useFakeTimers();
    await render();
    expect(calls('changes_summary')).toHaveLength(1);
    await act(async () => { await vi.advanceTimersByTimeAsync(CHANGES_POLL_MS - 1); });
    expect(calls('changes_summary')).toHaveLength(1);
    await act(async () => { await vi.advanceTimersByTimeAsync(1); });
    expect(calls('changes_summary')).toHaveLength(2);
    // A slow answer delays the next poll instead of stacking requests.
    let release: (v: unknown) => void = () => undefined;
    summaryReply = () => new Promise(resolve => { release = resolve; });
    await act(async () => { await vi.advanceTimersByTimeAsync(CHANGES_POLL_MS); });
    expect(calls('changes_summary')).toHaveLength(3);
    await act(async () => { await vi.advanceTimersByTimeAsync(CHANGES_POLL_MS * 3); });
    expect(calls('changes_summary')).toHaveLength(3);
    summaryReply = async () => summary();
    await act(async () => { release(summary()); await vi.advanceTimersByTimeAsync(CHANGES_POLL_MS); });
    expect(calls('changes_summary')).toHaveLength(4);
    // Errors keep polling (the worktree may become ready); unmount stops it.
    summaryReply = async () => { throw { code: code('starting'), message: '' }; };
    await act(async () => { await vi.advanceTimersByTimeAsync(CHANGES_POLL_MS); });
    expect(container!.textContent).toContain(en['changes.error.starting']);
    await act(async () => { await vi.advanceTimersByTimeAsync(CHANGES_POLL_MS); });
    expect(calls('changes_summary')).toHaveLength(6);
    act(() => root?.unmount());
    root = undefined;
    await act(async () => { await vi.advanceTimersByTimeAsync(CHANGES_POLL_MS * 5); });
    expect(calls('changes_summary')).toHaveLength(6);
  });

  it('late_answers_after_cancel_are_ignored', async () => {
    vi.useFakeTimers();
    let releaseSummary: (v: unknown) => void = () => undefined;
    summaryReply = () => new Promise(resolve => { releaseSummary = resolve; });
    const page = await render('tsk_1');
    // Switching task cancels the old poll; the old answer must not appear under the new task.
    summaryReply = async () => { throw { code: code('not_found'), message: '' }; };
    await rerender('tsk_2');
    await act(async () => { releaseSummary(summary()); await vi.advanceTimersByTimeAsync(0); });
    expect(page.textContent).toContain(en['changes.error.not_found']);
    expect(page.querySelectorAll('[data-path]')).toHaveLength(0);
    expect(calls('changes_summary').map(([, args]) => args)).toEqual([{ taskId: 'tsk_1' }, { taskId: 'tsk_2' }]);

    // A diff answer that arrives after another file was picked is dropped.
    summaryReply = async () => summary();
    await rerender('tsk_1');
    let releaseDiff: (v: unknown) => void = () => undefined;
    tauri.invoke.mockImplementationOnce(() => new Promise(resolve => { releaseDiff = resolve; }));
    await open(page, scriptFile);
    await open(page, sensitiveFile);
    await act(async () => { releaseDiff(diffFor(scriptFile, '@@ -0,0 +1 @@\n+late\n')); await vi.advanceTimersByTimeAsync(0); });
    expect(page.textContent).not.toContain('late');
    expect(page.textContent).toContain(en['changes.sensitive']);
  });

  it('selected_file_follows_new_summaries', async () => {
    vi.useFakeTimers();
    diffReplies[scriptFile] = { ok: diffFor(scriptFile, '@@ -0,0 +1 @@\n+one\n') };
    const page = await render();
    await open(page, scriptFile);
    expect(page.textContent).toContain('one');
    // Same stats: no new diff request.
    await act(async () => { await vi.advanceTimersByTimeAsync(CHANGES_POLL_MS); });
    expect(calls('changes_file_diff')).toHaveLength(1);
    // The file changed: its diff is read again.
    diffReplies[scriptFile] = { ok: diffFor(scriptFile, '@@ -0,0 +1,2 @@\n+one\n+two\n') };
    summaryReply = async () => {
      const s = summary();
      s.changes.files = s.changes.files.map(f => f.path === scriptFile ? { ...f, added: 4 } : f);
      return s;
    };
    await act(async () => { await vi.advanceTimersByTimeAsync(CHANGES_POLL_MS); });
    await flush();
    expect(calls('changes_file_diff')).toHaveLength(2);
    expect(page.textContent).toContain('two');
    // The file left the change set: its diff is no longer shown.
    summaryReply = async () => {
      const s = summary();
      s.changes.files = s.changes.files.filter(f => f.path !== scriptFile);
      return s;
    };
    await act(async () => { await vi.advanceTimersByTimeAsync(CHANGES_POLL_MS); });
    expect(page.querySelector('.diff-line')).toBeNull();
  });
});

describe('ChangesPanel refreshKey', () => {
  const view = (key: string, taskId = 'tsk_1', locale: Locale = 'en-US') =>
    <LanguageProvider locale={locale}><ChangesView taskId={taskId} refreshKey={key}/></LanguageProvider>;
  async function show(element: ReactElement) {
    if (!root) {
      container = document.createElement('div');
      document.body.appendChild(container);
      root = createRoot(container);
    }
    await act(async () => { root?.render(element); });
    await flush();
    return container!;
  }
  const advance = (ms: number) => act(async () => { await vi.advanceTimersByTimeAsync(ms); });
  const count = () => calls('changes_summary').length;
  const withReadme = () => {
    const s = summary();
    s.changes.files = [...s.changes.files, { path: 'README.md', kind: 'modified', added: 1, removed: 0, binary: false, sensitive: false }];
    return s;
  };
  const cleanSummary = () => {
    const s = summary();
    s.changes.files = [];
    return s;
  };
  function pending() {
    let settle: { resolve: (v: unknown) => void; reject: (e: unknown) => void } | undefined;
    summaryReply = () => new Promise((resolve, reject) => { settle = { resolve, reject }; });
    return {
      resolve: (v: unknown) => act(async () => { settle!.resolve(v); }),
      reject: (e: unknown) => act(async () => { settle!.reject(e); }),
    };
  }

  it('reads at once when the key changes and restarts the timer', async () => {
    vi.useFakeTimers();
    await show(view('a'));
    await advance(CHANGES_POLL_MS - 1);
    expect(count()).toBe(1);
    await show(view('b'));
    expect(count()).toBe(2);
    await advance(CHANGES_POLL_MS - 1);
    expect(count()).toBe(2);
    await advance(1);
    expect(count()).toBe(3);
  });

  it('drops an answer requested before the key changed and reads again, one at a time', async () => {
    vi.useFakeTimers();
    const page = await show(view('a'));
    // Control: with an unchanged key the same answer is shown.
    summaryReply = async () => withReadme();
    await advance(CHANGES_POLL_MS);
    expect(page.textContent).toContain('README.md');
    summaryReply = async () => summary();
    await advance(CHANGES_POLL_MS);
    expect(page.textContent).not.toContain('README.md');
    const old = pending();
    await advance(CHANGES_POLL_MS);
    expect(count()).toBe(4);
    await show(view('b'));
    expect(count()).toBe(4);
    const next = pending();
    await old.resolve(withReadme());
    expect(page.textContent).not.toContain('README.md');
    expect(count()).toBe(5);
    await next.resolve(cleanSummary());
    expect(page.textContent).toContain(en['changes.empty.base']);
  });

  it('drops an error requested before the key changed', async () => {
    vi.useFakeTimers();
    const old = pending();
    const page = await show(view('a'));
    await show(view('b'));
    summaryReply = async () => summary();
    await old.reject({ code: code('git_failed'), message: '' });
    await flush();
    expect(page.textContent).not.toContain(en['changes.error.git_failed']);
    expect(count()).toBe(2);
  });

  it('reads once when the task and the key change together, and not for an unchanged key', async () => {
    vi.useFakeTimers();
    await show(view('a'));
    await show(view('a', 'tsk_1', 'zh-TW'));
    expect(count()).toBe(1);
    await show(view('b', 'tsk_2'));
    expect(calls('changes_summary').map(([, args]) => args)).toEqual([{ taskId: 'tsk_1' }, { taskId: 'tsk_2' }]);
  });

  it('adds one read per key change under StrictMode', async () => {
    vi.useFakeTimers();
    await show(<StrictMode>{view('a')}</StrictMode>);
    await flush();
    const before = count();
    await show(<StrictMode>{view('b')}</StrictMode>);
    expect(count()).toBe(before + 1);
  });
});

async function rerenderWithFixture() {
  act(() => root?.unmount());
  summaryReply = async () => summary();
  return render();
}
