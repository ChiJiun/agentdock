//! Splitting of command strings into words (P4-2, ADR-0002 APR-6/APR-7, TR-3).
//!
//! Round 8: a **character allowlist**. A command string is read only when the whole string is
//! words of safe characters separated by single spaces:
//!
//! * ASCII letters and digits, and the punctuation in [`SAFE_PUNCTUATION`]
//!   (`. _ / - = : @ + , %`);
//! * exactly one space between words, none at the start or the end.
//!
//! Anything else — `$`, `` ` ``, `<`, `>`, `|`, `;`, `&`, quotes, `\`, `( ) { } [ ]`, `*`, `?`,
//! `~`, `!`, `#`, `^`, newlines, tabs, other control characters and every non-ASCII character —
//! makes the **whole** string opaque, and the caller classifies it `unclassified` (user
//! approval only). Quoting, escapes, expansions, redirections, heredocs, here-strings, globs,
//! comments and command separators (`&&`, `|`, `;`, newline) therefore never reach the exact
//! tables: there is no code here that interprets them, so there is no interpretation that can
//! differ from the shell's. A command line is at most one command.
//!
//! Some safe characters still mean something at the start of a word, per dialect:
//!
//! * every dialect except cmd: a word starting with `=` (zsh runs `=cmd` as the path of `cmd`);
//! * [`Dialect::PowerShell`]: a word starting with `@` (splatting), any word with `,` (array
//!   or comma operator), the word `--%` (stop parsing), and (round 11, G4) a word that starts
//!   with one `-` and holds a `.`: PowerShell ends a parameter token at its first `.`, so
//!   `-ex./../o/s.txt` reaches the program as `-ex` and `./../o/s.txt` (measured with pwsh 7.7
//!   and Windows PowerShell 5.1, for native programs and cmdlets, also after `--`; `--x.y`,
//!   `-5.x` and `-.x` stay whole, and are refused anyway except `--x.y`);
//! * [`Dialect::Cmd`]: `%` (variable expansion), and `,` and `=`, which separate arguments.
//!
//! The scan is one pass over the characters: linear time, constant stack.

use std::fmt;

/// The punctuation a command word may contain (round 8), besides ASCII letters and digits.
pub const SAFE_PUNCTUATION: &str = "._/-=:@+,%";

/// `c` may appear in a command word (round 8 allowlist).
pub fn is_safe_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || SAFE_PUNCTUATION.contains(c)
}

/// The shell dialect a string is read as.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum Dialect {
    #[default]
    Posix,
    PowerShell,
    Cmd,
}

/// One command of a command line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Segment {
    Argv(Vec<String>),
    /// Could not be recovered (classified `unclassified`).
    Opaque(String),
}

/// Why a command could not be recovered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OpaqueReason {
    /// Round 8: a character outside the allowlist.
    Character,
    /// Round 8: empty, leading or trailing space, or more than one space between words.
    Spacing,
    /// PowerShell splatting (`@name`) or a cmd `%` expansion.
    Expansion,
    /// A PowerShell comma (array or comma operator), or a cmd `,` / `=` separator.
    ArrayOperator,
    /// PowerShell `--%`.
    StopParsing,
    /// Round 11: a PowerShell word that starts with one `-` and holds a `.` (split in two).
    ParameterSplit,
    /// Round 7: a word starting with `=` (zsh runs `=cmd` as the path of `cmd`).
    EqualsExpansion,
}

impl fmt::Display for OpaqueReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Character => "character outside the allowlist",
            Self::Spacing => "empty command or spacing other than single spaces",
            Self::Expansion => "splat or variable expansion",
            Self::ArrayOperator => "comma or cmd argument separator",
            Self::StopParsing => "PowerShell stop-parsing token",
            Self::ParameterSplit => "PowerShell would split a -name.value word at the dot",
            Self::EqualsExpansion => "word starting with = (zsh path expansion)",
        })
    }
}

/// A recovered command: its words.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct ParsedSegment {
    pub argv: Vec<String>,
}

/// Splits `command` as [`Dialect::Posix`]: one [`Segment::Argv`] when every character is on the
/// allowlist, otherwise one [`Segment::Opaque`]. Linear in input length.
pub fn split_segments(command: &str) -> Vec<Segment> {
    match parse(command, Dialect::Posix) {
        Ok(segments) => segments
            .into_iter()
            .map(|s| Segment::Argv(s.argv))
            .collect(),
        Err(_) => vec![Segment::Opaque(command.to_owned())],
    }
}

/// Reads `text` in `dialect`. `Err` means the command cannot be recovered. `Ok` has exactly one
/// segment with at least one word.
pub(crate) fn parse(text: &str, dialect: Dialect) -> Result<Vec<ParsedSegment>, OpaqueReason> {
    if !text.chars().all(|c| c == ' ' || is_safe_char(c)) {
        return Err(OpaqueReason::Character);
    }
    let argv: Vec<String> = text.split(' ').map(str::to_owned).collect();
    if argv.iter().any(String::is_empty) {
        return Err(OpaqueReason::Spacing);
    }
    for word in &argv {
        check_word(word, dialect)?;
    }
    Ok(vec![ParsedSegment { argv }])
}

/// Checks one argument of the argv form (round 8): the same allowlist, no spaces, not empty,
/// and the per-dialect rules of [`parse`].
pub(crate) fn check_argv_word(word: &str, dialect: Dialect) -> Result<(), OpaqueReason> {
    if word.is_empty() {
        return Err(OpaqueReason::Spacing);
    }
    if !word.chars().all(is_safe_char) {
        return Err(OpaqueReason::Character);
    }
    check_word(word, dialect)
}

fn check_word(word: &str, dialect: Dialect) -> Result<(), OpaqueReason> {
    match dialect {
        Dialect::Posix => {}
        Dialect::PowerShell => {
            if word.starts_with('@') {
                return Err(OpaqueReason::Expansion);
            }
            if word.contains(',') {
                return Err(OpaqueReason::ArrayOperator);
            }
            if word == "--%" {
                return Err(OpaqueReason::StopParsing);
            }
            if word.starts_with('-') && !word.starts_with("--") && word.contains('.') {
                return Err(OpaqueReason::ParameterSplit);
            }
        }
        Dialect::Cmd => {
            if word.contains('%') {
                return Err(OpaqueReason::Expansion);
            }
            if word.contains([',', '=']) {
                return Err(OpaqueReason::ArrayOperator);
            }
            return Ok(());
        }
    }
    if word.starts_with('=') {
        return Err(OpaqueReason::EqualsExpansion);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL: [Dialect; 3] = [Dialect::Posix, Dialect::PowerShell, Dialect::Cmd];

    fn argv(text: &str, d: Dialect) -> Vec<String> {
        let mut segs = parse(text, d).unwrap();
        assert_eq!(segs.len(), 1);
        segs.remove(0).argv
    }

    #[test]
    fn classify_tokenize_allowlist_words() {
        for d in ALL {
            assert_eq!(argv("git status", d), vec!["git", "status"]);
            assert_eq!(argv("ls src/a.rs", d), vec!["ls", "src/a.rs"]);
            assert_eq!(
                argv("cargo +stable test -p x_y.z:1", d),
                vec!["cargo", "+stable", "test", "-p", "x_y.z:1"]
            );
        }
        assert_eq!(argv("echo a,b user@h 50%", Dialect::Posix).len(), 4);
        assert_eq!(
            split_segments("git status"),
            vec![Segment::Argv(vec!["git".into(), "status".into()])]
        );
        assert_eq!(
            split_segments("echo $(x)"),
            vec![Segment::Opaque("echo $(x)".into())]
        );
    }

    #[test]
    fn classify_tokenize_characters_outside_the_allowlist() {
        let extra = ['\u{a0}', '\u{e9}', '\u{6e2c}'];
        for c in (0u8..=127).map(char::from).chain(extra) {
            let text = format!("ls a{c}b");
            let want = if c == ' ' {
                Ok(())
            } else if is_safe_char(c) {
                assert!(
                    c.is_ascii_alphanumeric() || "._/-=:@+,%".contains(c),
                    "{c:?}"
                );
                Ok(())
            } else {
                Err(OpaqueReason::Character)
            };
            assert_eq!(parse(&text, Dialect::Posix).map(|_| ()), want, "{c:?}");
        }
        for bad in ["", " ", "ls  a", " ls", "ls ", "ls\ta", "ls\na"] {
            for d in ALL {
                assert!(parse(bad, d).is_err(), "{bad:?} {d:?}");
            }
        }
    }

    #[test]
    fn classify_tokenize_dialect_word_rules() {
        let ps = Dialect::PowerShell;
        assert_eq!(parse("echo @x", ps), Err(OpaqueReason::Expansion));
        assert_eq!(argv("echo a@x", ps), vec!["echo", "a@x"]);
        assert_eq!(parse("ls a,b", ps), Err(OpaqueReason::ArrayOperator));
        assert_eq!(parse("git --% x", ps), Err(OpaqueReason::StopParsing));
        for split in [
            "grep -ex./../o",
            "rg -- -x./../o",
            "ls -x:-y.z",
            "cat -e/../o",
            "x -5.1",
        ] {
            assert_eq!(
                parse(split, ps),
                Err(OpaqueReason::ParameterSplit),
                "{split}"
            );
            assert!(parse(split, Dialect::Posix).is_ok(), "{split}");
        }
        assert!(parse("git log --since=2.weeks -5", ps).is_ok());
        assert_eq!(
            parse("echo %PATH%", Dialect::Cmd),
            Err(OpaqueReason::Expansion)
        );
        assert_eq!(
            parse("set A=1", Dialect::Cmd),
            Err(OpaqueReason::ArrayOperator)
        );
        for d in [Dialect::Posix, ps] {
            assert_eq!(parse("echo =ls", d), Err(OpaqueReason::EqualsExpansion));
            assert!(parse("git log --format=%H", d).is_ok());
        }
        assert_eq!(
            check_argv_word("a b", Dialect::Posix),
            Err(OpaqueReason::Character)
        );
        assert_eq!(
            check_argv_word("", Dialect::Posix),
            Err(OpaqueReason::Spacing)
        );
        assert_eq!(check_argv_word("@x", ps), Err(OpaqueReason::Expansion));
        assert_eq!(check_argv_word("src/a.rs", ps), Ok(()));
    }
}
