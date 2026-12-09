//! Text an approval card could not tell from one of the redactor's markers (#149 round 4 review):
//! `[REDACTED:…]`, `…[truncated N chars]` or a reserved placeholder, written by the agent with
//! look-alike characters. A card whose input holds such text needs a reveal before approving.
//!
//! The comparison form is a simplified NFKC plus a small confusables table (no Unicode
//! normalization crate is in `Cargo.lock`): default-ignorable characters and combining marks are
//! removed, the compatibility ranges that can spell the marker letters (full-width forms,
//! mathematical alphanumerics, circled and squared letters, spaces) are folded to ASCII, then
//! [`CONFUSABLES`] maps Latin, Cyrillic, Greek, Armenian, Cherokee and Lisu look-alikes. A
//! bracket followed by a word that mixes ASCII and other letters counts too, so a look-alike
//! missing from the table still needs a reveal. Flagging too much costs one click; missing one
//! would let a forged marker pass as AgentDock's (`tests/fixtures/marker_lookalikes.json`, shared
//! with `src/ipc/approvals.ts`).

use std::collections::HashMap;
use std::sync::LazyLock;

/// Look-alike → the ASCII character it passes for (lower case). Mirrored by `MARKER_CONFUSABLES`
/// in `src/ipc/approvals.ts`; both equal the fixture's `confusables` as sets.
pub(crate) const CONFUSABLES: &[(char, char)] = &[
    // Latin small capitals, IPA and dotless i
    ('\u{0131}', 'i'),
    ('\u{0251}', 'a'),
    ('\u{0261}', 'g'),
    ('\u{0274}', 'n'),
    ('\u{0280}', 'r'),
    ('\u{1D00}', 'a'),
    ('\u{1D04}', 'c'),
    ('\u{1D05}', 'd'),
    ('\u{1D07}', 'e'),
    ('\u{1D1B}', 't'),
    ('\u{1D1C}', 'u'),
    // modifier and subscript letters
    ('\u{1D2C}', 'a'),
    ('\u{1D30}', 'd'),
    ('\u{1D31}', 'e'),
    ('\u{1D3A}', 'n'),
    ('\u{1D3F}', 'r'),
    ('\u{1D40}', 't'),
    ('\u{1D41}', 'u'),
    ('\u{1D43}', 'a'),
    ('\u{1D48}', 'd'),
    ('\u{1D49}', 'e'),
    ('\u{1D57}', 't'),
    ('\u{1D58}', 'u'),
    ('\u{207F}', 'n'),
    ('\u{02B3}', 'r'),
    ('\u{1D9C}', 'c'),
    ('\u{2090}', 'a'),
    ('\u{2091}', 'e'),
    ('\u{209C}', 't'),
    ('\u{2099}', 'n'),
    ('\u{1D63}', 'r'),
    ('\u{1D64}', 'u'),
    // letterlike symbols and Roman numerals
    ('\u{2102}', 'c'),
    ('\u{212D}', 'c'),
    ('\u{2145}', 'd'),
    ('\u{2146}', 'd'),
    ('\u{2147}', 'e'),
    ('\u{212F}', 'e'),
    ('\u{2130}', 'e'),
    ('\u{211B}', 'r'),
    ('\u{211C}', 'r'),
    ('\u{211D}', 'r'),
    ('\u{2115}', 'n'),
    ('\u{2148}', 'i'),
    ('\u{2110}', 'i'),
    ('\u{2111}', 'i'),
    ('\u{2160}', 'i'),
    ('\u{2170}', 'i'),
    ('\u{216D}', 'c'),
    ('\u{217D}', 'c'),
    ('\u{216E}', 'd'),
    ('\u{217E}', 'd'),
    ('\u{216F}', 'm'),
    ('\u{217F}', 'm'),
    // Cyrillic
    ('\u{0410}', 'a'),
    ('\u{0430}', 'a'),
    ('\u{0412}', 'b'),
    ('\u{0432}', 'b'),
    ('\u{0415}', 'e'),
    ('\u{0435}', 'e'),
    ('\u{0401}', 'e'),
    ('\u{0451}', 'e'),
    ('\u{041A}', 'k'),
    ('\u{043A}', 'k'),
    ('\u{041C}', 'm'),
    ('\u{043C}', 'm'),
    ('\u{041D}', 'h'),
    ('\u{043D}', 'h'),
    ('\u{041E}', 'o'),
    ('\u{043E}', 'o'),
    ('\u{0420}', 'p'),
    ('\u{0440}', 'p'),
    ('\u{0421}', 'c'),
    ('\u{0441}', 'c'),
    ('\u{0422}', 't'),
    ('\u{0442}', 't'),
    ('\u{0423}', 'y'),
    ('\u{0443}', 'y'),
    ('\u{0425}', 'x'),
    ('\u{0445}', 'x'),
    ('\u{0405}', 's'),
    ('\u{0455}', 's'),
    ('\u{0406}', 'i'),
    ('\u{0456}', 'i'),
    ('\u{0408}', 'j'),
    ('\u{0458}', 'j'),
    ('\u{0500}', 'd'),
    ('\u{0501}', 'd'),
    ('\u{043F}', 'n'),
    ('\u{04BA}', 'h'),
    ('\u{04BB}', 'h'),
    ('\u{0433}', 'r'),
    ('\u{051B}', 'q'),
    ('\u{051D}', 'w'),
    // Greek
    ('\u{0391}', 'a'),
    ('\u{03B1}', 'a'),
    ('\u{0392}', 'b'),
    ('\u{0395}', 'e'),
    ('\u{03B5}', 'e'),
    ('\u{0396}', 'z'),
    ('\u{0397}', 'h'),
    ('\u{0399}', 'i'),
    ('\u{03B9}', 'i'),
    ('\u{039A}', 'k'),
    ('\u{03BA}', 'k'),
    ('\u{039C}', 'm'),
    ('\u{039D}', 'n'),
    ('\u{03BD}', 'v'),
    ('\u{039F}', 'o'),
    ('\u{03BF}', 'o'),
    ('\u{03A1}', 'p'),
    ('\u{03C1}', 'p'),
    ('\u{03A4}', 't'),
    ('\u{03C4}', 't'),
    ('\u{03A5}', 'y'),
    ('\u{03C5}', 'u'),
    ('\u{03A7}', 'x'),
    ('\u{03C7}', 'x'),
    ('\u{03F2}', 'c'),
    ('\u{03F9}', 'c'),
    ('\u{03F3}', 'j'),
    // Armenian
    ('\u{0555}', 'o'),
    ('\u{0585}', 'o'),
    ('\u{0578}', 'n'),
    ('\u{054D}', 'u'),
    ('\u{057D}', 'u'),
    ('\u{0570}', 'h'),
    // Cherokee
    ('\u{13AA}', 'a'),
    ('\u{13DF}', 'c'),
    ('\u{13A0}', 'd'),
    ('\u{13AC}', 'e'),
    ('\u{13A1}', 'r'),
    ('\u{13A2}', 't'),
    ('\u{13BB}', 'h'),
    ('\u{13E6}', 'k'),
    ('\u{13B7}', 'm'),
    ('\u{13E2}', 'p'),
    ('\u{13DA}', 's'),
    ('\u{13D9}', 'v'),
    ('\u{13B3}', 'w'),
    ('\u{13C3}', 'z'),
    // Lisu
    ('\u{A4EE}', 'a'),
    ('\u{A4DA}', 'c'),
    ('\u{A4D3}', 'd'),
    ('\u{A4F0}', 'e'),
    ('\u{A4E3}', 'r'),
    ('\u{A4D4}', 't'),
    ('\u{A4F4}', 'u'),
    ('\u{A4E0}', 'n'),
    // left square bracket look-alikes
    ('\u{2045}', '['),
    ('\u{2772}', '['),
    ('\u{27E6}', '['),
    ('\u{3010}', '['),
    ('\u{3014}', '['),
    ('\u{3016}', '['),
    ('\u{3018}', '['),
    ('\u{301A}', '['),
    ('\u{FE47}', '['),
    ('\u{FE5D}', '['),
    ('\u{298B}', '['),
    // colon look-alikes
    ('\u{2236}', ':'),
    ('\u{02D0}', ':'),
    ('\u{A789}', ':'),
    ('\u{02F8}', ':'),
    ('\u{05C3}', ':'),
    ('\u{0589}', ':'),
    ('\u{16EC}', ':'),
    ('\u{FE30}', ':'),
    ('\u{FE55}', ':'),
    ('\u{FE13}', ':'),
    ('\u{0703}', ':'),
    ('\u{0704}', ':'),
];

static TABLE: LazyLock<HashMap<char, char>> =
    LazyLock::new(|| CONFUSABLES.iter().copied().collect());

/// Whether `raw` could read as one of the redactor's markers on a card.
pub(crate) fn looks_like_marker(raw: &str) -> bool {
    if raw.contains(['\u{E000}', '\u{E001}']) {
        return true;
    }
    let folded: String = raw.chars().filter(|&c| !ignored(c)).map(compat).collect();
    if mixed_word_after_bracket(&folded) {
        return true;
    }
    let skeleton: String = folded
        .chars()
        .map(|c| confusable(c).unwrap_or(c).to_ascii_lowercase())
        .collect();
    skeleton.contains("[redacted")
        || skeleton.contains("[truncated")
        || skeleton.contains("redacted:")
        || skeleton.match_indices("truncated").any(|(i, w)| {
            skeleton[i + w.len()..]
                .trim_start_matches(' ')
                .starts_with(|c: char| c.is_ascii_digit())
        })
}

fn confusable(c: char) -> Option<char> {
    if c.is_ascii() {
        None
    } else {
        TABLE.get(&c).copied()
    }
}

/// Default-ignorable code points (zero-width, bidi and other format controls, variation
/// selectors, fillers, tags) and combining marks: invisible, or only a mark on a letter.
fn ignored(c: char) -> bool {
    matches!(
        u32::from(c),
        0x00AD
            | 0x034F
            | 0x061C
            | 0x115F..=0x1160
            | 0x17B4..=0x17B5
            | 0x180B..=0x180F
            | 0x200B..=0x200F
            | 0x202A..=0x202E
            | 0x2060..=0x206F
            | 0x3164
            | 0xFE00..=0xFE0F
            | 0xFEFF
            | 0xFFA0
            | 0xFFF0..=0xFFF8
            | 0x1BCA0..=0x1BCA3
            | 0x1D173..=0x1D17A
            | 0xE0000..=0xE0FFF
            | 0x0300..=0x036F
            | 0x0483..=0x0489
            | 0x1AB0..=0x1AFF
            | 0x1DC0..=0x1DFF
            | 0x20D0..=0x20FF
            | 0xFE20..=0xFE2F
    )
}

/// The NFKC mapping of the compatibility ranges that spell ASCII letters, digits, brackets and
/// colons: full-width forms, mathematical alphanumerics, circled and squared letters, spaces.
fn compat(c: char) -> char {
    let cp = u32::from(c);
    let letter = |i: u32| if i < 26 { 0x41 + i } else { 0x61 + i - 26 };
    let mapped = match cp {
        0xFF01..=0xFF5E => cp - 0xFEE0,
        0x1D400..=0x1D6A3 => letter((cp - 0x1D400) % 52),
        0x1D7CE..=0x1D7FF => 0x30 + (cp - 0x1D7CE) % 10,
        0x24B6..=0x24CF => 0x41 + cp - 0x24B6,
        0x24D0..=0x24E9 => 0x61 + cp - 0x24D0,
        0x1F130..=0x1F149 => 0x41 + cp - 0x1F130,
        0x00A0 | 0x1680 | 0x2000..=0x200A | 0x202F | 0x205F | 0x3000 => 0x20,
        _ => cp,
    };
    char::from_u32(mapped).unwrap_or(c)
}

/// A bracket (or a look-alike of one) followed by a word mixing ASCII and other letters: a
/// look-alike the table does not know.
fn mixed_word_after_bracket(text: &str) -> bool {
    text.split(|c: char| c == '[' || confusable(c) == Some('['))
        .skip(1)
        .any(|rest| {
            let (mut ascii, mut other) = (false, false);
            for c in rest.chars().take_while(|c| c.is_alphabetic()) {
                if c.is_ascii() {
                    ascii = true;
                } else {
                    other = true;
                }
            }
            ascii && other
        })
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

    #[test]
    fn confusables_equal_the_shared_fixture() {
        let fixture: BTreeSet<(char, char)> = fixture()["confusables"]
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
        assert_eq!(table, fixture);
        for &(from, to) in CONFUSABLES {
            assert!(!from.is_ascii() && to.is_ascii(), "{from:?} → {to:?}");
            assert!(!to.is_ascii_uppercase(), "{from:?} maps to lower case");
        }
    }

    #[test]
    fn every_shared_look_alike_needs_a_reveal() {
        for text in strings(&fixture()["looks_like_marker"]) {
            assert!(looks_like_marker(&text), "{text:?}");
        }
    }

    #[test]
    fn plain_text_does_not() {
        for text in strings(&fixture()["plain"]) {
            assert!(!looks_like_marker(&text), "{text:?}");
        }
    }

    /// Every entry of the table on its own spells a marker: no entry is dead.
    #[test]
    fn each_table_entry_is_used() {
        for &(from, to) in CONFUSABLES {
            let text = match to {
                '[' => format!("{from}REDACTED x"),
                ':' => format!("REDACTED{from} x"),
                letter => {
                    let word = ["redacted", "truncated"]
                        .into_iter()
                        .find(|w| w.contains(letter));
                    match word {
                        Some(w) => format!("[{}", w.replacen(letter, &from.to_string(), 1)),
                        // A letter of neither word: only the mixed-word rule sees it.
                        None => format!("[RE{from}DACTED"),
                    }
                }
            };
            assert!(looks_like_marker(&text), "{from:?} in {text:?}");
        }
    }
}
