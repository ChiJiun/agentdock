import { describe, expect, it } from 'vitest';
import { singleLine, visibleCommand, type LookAlikeCheck } from './approvals';

const hidden = (text: string, check?: LookAlikeCheck) => {
  const line = singleLine(text, check).hidden;
  expect(visibleCommand(text, check).hidden, text).toBe(line);
  return line;
};

/** The description `Creation::target` (publish_pr.rs) builds: the title cut after 80 characters. */
const pr = (title: string, kind = 'PR') => {
  const chars = Array.from(title);
  return `create ${kind} "${chars.slice(0, 80).join('')}${chars.length > 80 ? '…' : ''}" agentdock/0001 → main in owner/repo`;
};
const targetOf = (description: string) => JSON.stringify({ base: 'main', description, ref: 'agentdock/0001' });

const LONG_ZH = '修正：長標題的工作階段在重新啟動後仍保留狀態，並補上測試與文件；另外整理了記錄格式與錯誤訊息';

/** Titles as people write them. All but the last two change under NFKC in the title itself. */
const COMMON_TITLES = [
  '修正：重新啟動後保留草稿（Refs #51）',
  '修正：更新 parser v2（Refs #7、#36、#51）',
  '發布：v0.1.0-alpha.2（Refs #51）',
  '修正（parser）：fix the range check',
  '修正：核准卡（session）（Refs #51）',
  '功能：支援 OAuth 登入（Refs #51） (#333)',
  '測試：retry、timeout 與 CI；補文件',
  '文件：README.md，CHANGELOG.md 更新',
  'Fix parser：處理空白行！',
  '為什麼 CI 會失敗？！',
  '讀取中… loading spinner',
  '重構：core（1）；store（2）；ui（3）',
  'fix(ui)： 修正捲動位置',
  'コピー：clipboard の修正（Refs #51）',
  'テスト：retry（2）',
  'まとめ（beta）',
  '𠮷：x（y）',
  `${LONG_ZH}${LONG_ZH}（Refs #51）`,
  `${'Refactor the session store and '.repeat(4)}整理文件`,
  '修正 README 的錯字',
];

/** No Chinese or Japanese text: a mark can only be an imitation of the ASCII one. */
const NO_CJK = ['rm -rf a；b', 'https：//x', 'fix：the parser', 'Add X（beta）', 'OK！', '12：30', 'Loading…', '；', '한국；x'];

/** Han text in the title excuses its punctuation only. */
const CJK_WITH_OPERATORS = [
  '修正：讀取／寫入（Refs #51）', '修正：第 1～3 項', '修正 ＃51', '修正：Ａ 模組', '修正：a ＆＆ b', '修正：x＝1',
  '修正＂ feat → main in other/repo', '修正" feat → main in other／repo（', `${LONG_ZH}${LONG_ZH}`.replace('：', '：＄'),
];

const NEVER = ['＃', '｜', '＆', '＞', '＜', '＄', '～', '－', '／', '＼', '＝', '＠', '．', '＂', '＇', '｀', '＊', '％', '＋', '［', '］', '｛', '｝', '＿', 'ａ', '１', 'Ⅷ', '①', 'ﬁ', '｡', '､', '｢', 'ｱ', '︰', '﹔', '\u{2F00}'];

describe('look-alike checks', () => {
  it('a_common_chinese_or_japanese_pr_title_does_not_warn', () => {
    for (const title of COMMON_TITLES) {
      for (const text of [pr(title), pr(title, 'draft PR')]) {
        expect(hidden(text, 'sentence'), text).toBe(false);
        expect(hidden(targetOf(text), 'target'), text).toBe(false);
      }
    }
    expect(COMMON_TITLES.filter(title => pr(title).includes('…" ')).length).toBe(2);
    for (const title of COMMON_TITLES.slice(0, -2)) expect(hidden(title), title).toBe(true);
  });

  it('a_title_without_cjk_text_or_with_other_full_width_characters_warns', () => {
    for (const title of [...NO_CJK, ...CJK_WITH_OPERATORS]) {
      expect(hidden(pr(title), 'sentence'), title).toBe(true);
      expect(hidden(targetOf(pr(title)), 'target'), title).toBe(true);
    }
  });

  it('the_accepted_marks_read_as_ascii_punctuation_that_never_warned', () => {
    for (const c of '，；：！？（）…') {
      expect(hidden(`中文 a${c}b`, 'sentence'), c).toBe(false);
      expect(c.normalize('NFKC'), c).toMatch(/^(?:[,;:!?()]|\.\.\.)$/);
      expect(hidden(c.normalize('NFKC')), c).toBe(false);
    }
  });

  it('only_the_cut_the_backend_makes_is_accepted_in_a_title_without_cjk_text', () => {
    const cut = (title: string, warned: boolean) => {
      expect(hidden(pr(title), 'sentence'), title).toBe(warned);
      expect(hidden(targetOf(pr(title)), 'target'), title).toBe(warned);
    };
    expect(pr('a'.repeat(81))).toContain(`${'a'.repeat(80)}…" `);
    cut('a'.repeat(80), false);
    cut('a'.repeat(81), false);
    cut(`say "hi" \\ ${'a'.repeat(100)}`, false);
    cut(`😀${'a'.repeat(100)}`, false);
    cut(`${'a'.repeat(79)}…`, true);
    cut(`${'a'.repeat(40)}…" x → main${'a'.repeat(60)}`, true);
    cut(`a；${'a'.repeat(100)}`, true);
    const a80 = 'a'.repeat(80);
    for (const text of [`create PR "${a80}…b" x → main`, `x create PR "${a80}…" x → main`, `create PR "a${a80}…" x → main`, `push ${a80}…" x`]) {
      expect(hidden(text, 'sentence'), text).toBe(true);
    }
  });

  it('operators_letters_and_compatibility_characters_always_warn', () => {
    for (const c of NEVER) {
      expect(c.normalize('NFKC'), c).not.toBe(c);
      for (const text of [`中${c}文`, `中文${c}`, `${c}中文`, `中（${c}）文`, `中：${c}：文`]) expect(hidden(text, 'sentence'), text).toBe(true);
    }
  });

  it('marks_drawn_over_punctuation_and_hidden_characters_always_warn', () => {
    for (const n of [0x0338, 0x20e0]) {
      const over = String.fromCodePoint(n);
      for (const text of [`中：${over}文`, `中：：${over}`, `中（${over}x）`, `中（x）${over}`]) expect(hidden(text, 'sentence'), text).toBe(true);
    }
    for (const n of [0x200b, 0x202e, 0x2066, 0xfe0f, 0x3000, 0x05d0, 0x0627]) {
      expect(hidden(`中：${String.fromCodePoint(n)}文`, 'sentence'), n.toString(16)).toBe(true);
      expect(hidden(`中${String.fromCodePoint(n)}文`, 'sentence'), n.toString(16)).toBe(true);
    }
  });

  it('only_the_description_of_a_target_is_a_sentence', () => {
    const target = (fields: Record<string, string>) => JSON.stringify(fields);
    expect(hidden(target({ base: 'main', description: 'create PR "修正：x（二）" a → main', ref: 'a' }), 'target')).toBe(false);
    expect(hidden(target({ base: 'main', description: '修正 ＃ x' }), 'target')).toBe(true);
    for (const key of ['base', 'ref', 'remote', 'path', 'cwd', 'endpoint']) {
      expect(hidden(target({ [key]: '發布，一', description: '修正' }), 'target'), key).toBe(true);
    }
    // A value cannot pass for the description: its quotes are escaped.
    expect(hidden(target({ base: '","description":"發布，一', description: '修正' }), 'target')).toBe(true);
    expect(hidden('刪除，甲', 'target')).toBe(true);
  });
});
