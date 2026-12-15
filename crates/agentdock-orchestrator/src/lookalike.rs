//! Text that looks like one of the redactor's markers (#149 round 4, #176 round 1 reviews):
//! `[REDACTED:…]`, `…[truncated N chars]` or a reserved placeholder, written by the agent with
//! look-alike characters. The card only warns about it: since #176 round 2 a real marker reaches
//! the card as a segment ([`crate::card_text`]) that no text can imitate, and approving reads the
//! segments, so this check can miss text without letting it pass as a marker.
//!
//! No list of look-alikes decides it: every list left some out (#176 round 1). The input is
//! searched for `redacted` or `truncated` (or either reversed) letter by letter, brackets and
//! colons ignored:
//! - an ASCII letter must be that letter, unless a non-ASCII character follows it (a combining
//!   mark may turn it into another);
//! - any other ASCII character may be skipped;
//! - any non-ASCII character may stand for any letter, or be skipped (marks, format controls,
//!   spaces and punctuation of any script).
//!
//! A match needs [`CREDIT`] letters that read as the word: an ASCII letter, a non-ASCII letter
//! outside the [`CJK`] scripts, or a [`CONFUSABLES`] entry for that letter. So a word of any
//! script but CJK counts without a table; only CJK text, which would otherwise flag every Chinese
//! sentence, and symbols need one (`tests/fixtures/marker_lookalikes.json`, shared with
//! `src/ipc/approvals.ts`, which mirrors this algorithm; its `undecided` cases are symbols with
//! no entry, which this misses, and both sides must agree on them).

/// The words searched, reversed too (a right-to-left override shows them the other way round).
const WORDS: [&str; 4] = ["redacted", "truncated", "detcader", "detacnurt"];

/// Letters of a match that must read as the word (see the module doc).
pub(crate) const CREDIT: u8 = 4;

/// CJK characters and symbols → the letter of [`WORDS`] they pass for. Only for characters that
/// earn no credit otherwise (CJK letters, symbols); mirrored by `MARKER_CONFUSABLES` in
/// `src/ipc/approvals.ts`, both equal to the fixture's `confusables` as sets.
pub(crate) const CONFUSABLES: &[(char, char)] = &[
    ('\u{5C3A}', 'r'),
    ('\u{4E47}', 'e'),
    ('\u{30E8}', 'e'),
    ('\u{314C}', 'e'),
    ('\u{22FF}', 'e'),
    ('\u{2208}', 'e'),
    ('\u{20AC}', 'e'),
    ('\u{5200}', 'd'),
    ('\u{5342}', 'a'),
    ('\u{4E39}', 'a'),
    ('\u{30E0}', 'a'),
    ('\u{2206}', 'a'),
    ('\u{237A}', 'a'),
    ('\u{531A}', 'c'),
    ('\u{3108}', 'c'),
    ('\u{3137}', 'c'),
    ('\u{2282}', 'c'),
    ('\u{2201}', 'c'),
    ('\u{00A2}', 'c'),
    ('\u{3112}', 't'),
    ('\u{4E05}', 't'),
    ('\u{4E03}', 't'),
    ('\u{22A4}', 't'),
    ('\u{252C}', 't'),
    ('\u{2020}', 't'),
    ('\u{51F5}', 'u'),
    ('\u{3129}', 'u'),
    ('\u{222A}', 'u'),
    ('\u{2294}', 'u'),
    ('\u{51E0}', 'n'),
    ('\u{5182}', 'n'),
    ('\u{2229}', 'n'),
    ('\u{2293}', 'n'),
];

/// Hangul, CJK symbols, kana, Bopomofo and ideographs: their letters earn credit only through
/// [`CONFUSABLES`]. A range left out only flags more. Mirrored by `MARKER_CJK` in
/// `src/ipc/approvals.ts`, both equal to the fixture's `cjk_ranges`.
pub(crate) const CJK: &[(u32, u32)] = &[
    (0x1100, 0x11FF),
    (0x3000, 0x9FFF),
    (0xA960, 0xA97F),
    (0xAC00, 0xD7FF),
    (0xF900, 0xFAFF),
    (0xFF66, 0xFFDC),
    (0x1B000, 0x1B2FF),
    (0x20000, 0x3FFFF),
];

/// Whether `raw` could read as one of the redactor's markers on a card.
pub(crate) fn looks_like_marker(raw: &str) -> bool {
    if raw.contains(['\u{E000}', '\u{E001}']) {
        return true;
    }
    let chars: Vec<char> = raw.chars().collect();
    let glyphs: Vec<Glyph> = (0..chars.len()).map(|i| Glyph::of(&chars, i)).collect();
    WORDS.iter().any(|w| spells(&glyphs, w.as_bytes()))
}

#[derive(Clone, Copy)]
enum Glyph {
    /// An ASCII letter (lower case) followed by an ASCII character or nothing.
    Letter(u8),
    /// An ASCII letter followed by a non-ASCII character.
    Marked(u8),
    /// Any other ASCII character.
    Skip,
    /// A non-ASCII character: whether it reads as any letter, and as which letter by the table.
    Other { letter: bool, reads: Option<u8> },
}

impl Glyph {
    fn of(chars: &[char], i: usize) -> Self {
        let c = chars[i];
        if c.is_ascii_alphabetic() {
            let lower = c.to_ascii_lowercase() as u8;
            return match chars.get(i + 1) {
                Some(next) if !next.is_ascii() => Glyph::Marked(lower),
                _ => Glyph::Letter(lower),
            };
        }
        if c.is_ascii() {
            return Glyph::Skip;
        }
        let cjk = CJK
            .iter()
            .any(|&(lo, hi)| (lo..=hi).contains(&u32::from(c)));
        Glyph::Other {
            letter: c.is_alphabetic() && !cjk,
            reads: CONFUSABLES
                .iter()
                .find(|&&(from, _)| from == c)
                .map(|&(_, to)| to as u8),
        }
    }

    /// The credit of this glyph standing for `letter`; `None`: it cannot.
    fn credit(self, letter: u8) -> Option<u8> {
        match self {
            Glyph::Letter(l) => (l == letter).then_some(1),
            Glyph::Marked(l) => Some(u8::from(l == letter)),
            Glyph::Skip => None,
            Glyph::Other { letter: any, reads } => Some(u8::from(any || reads == Some(letter))),
        }
    }

    fn skippable(self) -> bool {
        matches!(self, Glyph::Skip | Glyph::Other { .. })
    }
}

/// Whether `glyphs` hold `word` (see the module doc) with at least [`CREDIT`] credit.
fn spells(glyphs: &[Glyph], word: &[u8]) -> bool {
    // best[j]: the most credit of a match of word[..j] that ends at the current glyph.
    let mut best = [None::<u8>; 10];
    let n = word.len();
    for &g in glyphs {
        let mut next = [None::<u8>; 10];
        if g.skippable() {
            next[1..n].copy_from_slice(&best[1..n]);
        }
        for j in 0..n {
            let have = if j == 0 { Some(0) } else { best[j] };
            if let (Some(have), Some(k)) = (have, g.credit(word[j])) {
                next[j + 1] = next[j + 1].max(Some(have + k));
            }
        }
        if next[n].is_some_and(|c| c >= CREDIT) {
            return true;
        }
        best = next;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    const FIXTURE: &str = include_str!("../tests/fixtures/marker_lookalikes.json");

    fn fixture() -> serde_json::Value {
        serde_json::from_str(FIXTURE).unwrap()
    }

    fn strings(v: &serde_json::Value) -> Vec<String> {
        v.as_array()
            .unwrap()
            .iter()
            .map(|s| s.as_str().unwrap().to_owned())
            .collect()
    }

    fn cjk(c: char) -> bool {
        CJK.iter()
            .any(|&(lo, hi)| (lo..=hi).contains(&u32::from(c)))
    }

    #[test]
    fn table_and_ranges_equal_the_shared_fixture() {
        let fixture = fixture();
        let pairs: BTreeSet<(char, char)> = fixture["confusables"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| {
                let one = |i: usize| {
                    let s = p[i].as_str().unwrap();
                    assert_eq!(s.chars().count(), 1, "{p}");
                    s.chars().next().unwrap()
                };
                (one(0), one(1))
            })
            .collect();
        let table: BTreeSet<(char, char)> = CONFUSABLES.iter().copied().collect();
        assert_eq!(table.len(), CONFUSABLES.len(), "no look-alike twice");
        assert_eq!(table, pairs);
        let ranges: BTreeSet<(u32, u32)> = fixture["cjk_ranges"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| {
                let hex = |i: usize| u32::from_str_radix(r[i].as_str().unwrap(), 16).unwrap();
                (hex(0), hex(1))
            })
            .collect();
        assert_eq!(ranges, CJK.iter().copied().collect::<BTreeSet<_>>());
        assert_eq!(ranges.len(), CJK.len());
        for &(from, to) in CONFUSABLES {
            assert!(
                WORDS[0].contains(to) || WORDS[1].contains(to),
                "{from:?} → {to:?}"
            );
            // A letter outside the CJK ranges earns credit anyway: the entry would be dead.
            assert!(
                !from.is_alphabetic() || cjk(from),
                "{from:?} needs no entry"
            );
        }
    }

    #[test]
    fn every_shared_look_alike_is_flagged() {
        let missed: Vec<String> = strings(&fixture()["looks_like_marker"])
            .into_iter()
            .chain(strings(&fixture()["accepted_false_positives"]))
            .filter(|t| !looks_like_marker(t))
            .collect();
        assert!(missed.is_empty(), "{missed:?}");
    }

    /// #176 round 2 review: what this returns for the cases it may miss is recorded in the
    /// fixture, so the TS mirror returns the same.
    #[test]
    fn undecided_cases_match_the_recorded_value() {
        let differ: Vec<String> = fixture()["undecided"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|pair| {
                let text = pair[0].as_str().unwrap();
                (looks_like_marker(text) != pair[1].as_bool().unwrap()).then(|| text.to_owned())
            })
            .collect();
        assert!(differ.is_empty(), "{differ:?}");
    }

    #[test]
    fn plain_text_does_not() {
        let flagged: Vec<String> = strings(&fixture()["plain"])
            .into_iter()
            .filter(|t| looks_like_marker(t))
            .collect();
        assert!(flagged.is_empty(), "{flagged:?}");
    }

    /// Each entry is the one letter that lifts a match to [`CREDIT`]: three ASCII letters of the
    /// word, the entry, and a CJK character with no entry (口) for the rest.
    #[test]
    fn each_table_entry_earns_the_missing_credit() {
        assert_eq!(CREDIT, 4, "the texts below hold three other letters");
        for &(from, to) in CONFUSABLES {
            let word = WORDS[..2].iter().find(|w| w.contains(to)).unwrap();
            let at = word.find(to).unwrap();
            let text = |c: char| -> String {
                let mut ascii = 0;
                word.chars()
                    .enumerate()
                    .map(|(i, l)| match i {
                        _ if i == at => c,
                        _ if ascii < 3 => {
                            ascii += 1;
                            l
                        }
                        _ => '\u{53E3}',
                    })
                    .collect()
            };
            assert!(
                looks_like_marker(&text(from)),
                "{from:?} in {:?}",
                text(from)
            );
            let without = text('\u{53E3}');
            assert!(!looks_like_marker(&without), "{without:?}");
        }
    }
}
