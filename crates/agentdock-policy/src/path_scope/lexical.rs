//! Pure string rules (P4-1 step 2). No filesystem access, so they run before any canonicalization
//! (which would hide names such as `secret.txt.` that Windows rewrites) and are unit-tested on
//! every OS: the Windows rules are selected by a parameter, not by `cfg!`.

use super::{AskReason, DenyReason};

/// Result of [`lexical_check`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LexicalResult {
    /// Normalized components without `.` or `..`. An absolute path starts with its drive
    /// (`C:`, Windows rules) or with `/` (Unix rules); a relative path has neither.
    Ok(Vec<String>),
    Ask(AskReason),
    Deny(DenyReason),
}

/// Longest accepted input in UTF-16 code units (the Windows extended-length path limit).
const MAX_UTF16_UNITS: usize = 32_767;

/// Detailed lexical analysis shared with [`super::WorkspaceScope::check`].
#[derive(Debug)]
pub(crate) struct Lexical {
    /// Same as [`LexicalResult::Ok`].
    pub(crate) components: Vec<String>,
    /// The components the operating system walks for the raw input: equal to `components` under
    /// the Windows rules (Win32 collapses `..` lexically), but with `..` kept under the Unix rules
    /// (the kernel resolves `..` after following symlinks).
    pub(crate) os_components: Vec<String>,
    pub(crate) absolute: bool,
    /// A component has the 8.3 short-name shape (`PROGRA~1`).
    pub(crate) short_name: bool,
    /// The raw input does not end with a plain name: it ends with a separator, or its last raw
    /// component is `.` or `..`. Tools then act through a final link (`rm -rf link/`,
    /// `rd /s /q link\`), so a delete must follow it.
    pub(crate) ends_with_non_name: bool,
}

/// See [`Lexical::ends_with_non_name`]; `last` is the last piece after splitting on separators.
fn non_name(last: Option<&str>) -> bool {
    matches!(last, None | Some("" | "." | ".."))
}

/// Pure lexical check. `windows` selects the Windows rules (a parameter, not `cfg!`, so Linux runs
/// the Windows rules too). The first matching rule decides; any deny wins over the 8.3 ask.
pub fn lexical_check(input: &str, windows: bool) -> LexicalResult {
    match analyze(input, windows) {
        Err(reason) => LexicalResult::Deny(reason),
        Ok(lex) if lex.short_name => LexicalResult::Ask(AskReason::ShortName83),
        Ok(lex) => LexicalResult::Ok(lex.components),
    }
}

pub(crate) fn analyze(input: &str, windows: bool) -> Result<Lexical, DenyReason> {
    if input.contains('\0') {
        return Err(DenyReason::NulByte);
    }
    if input.encode_utf16().count() > MAX_UTF16_UNITS {
        return Err(DenyReason::TooLong);
    }
    if windows {
        analyze_windows(input)
    } else {
        analyze_unix(input)
    }
}

fn is_sep(c: char) -> bool {
    c == '\\' || c == '/'
}

fn analyze_windows(input: &str) -> Result<Lexical, DenyReason> {
    let head: Vec<char> = input.chars().take(4).collect();
    let at = |i: usize| head.get(i).copied();
    let sep_at = |i: usize| at(i).is_some_and(is_sep);
    // `\\?\`, `\\.\` (and any mix of `/` and `\`), `\\.` alone, and the NT form `\??\`.
    if sep_at(0) && sep_at(1) {
        let device = matches!(at(2), Some('?' | '.')) && (head.len() == 3 || sep_at(3));
        return Err(if device {
            DenyReason::DevicePath
        } else {
            DenyReason::UncPath
        });
    }
    if sep_at(0) && at(1) == Some('?') && at(2) == Some('?') && sep_at(3) {
        return Err(DenyReason::DevicePath);
    }

    let normalized = input.replace('/', "\\");
    let bytes = normalized.as_bytes();
    let (drive, rest) = if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        // `C:` alone and `C:foo` are relative to the drive's current directory.
        if bytes.get(2) != Some(&b'\\') {
            return Err(DenyReason::NotAbsolute);
        }
        (Some(&normalized[..2]), &normalized[3..])
    } else if bytes.first() == Some(&b'\\') {
        // Root of the current drive: depends on process state.
        return Err(DenyReason::NotAbsolute);
    } else {
        (None, normalized.as_str())
    };

    let mut stack: Vec<String> = Vec::new();
    let mut short_name = false;
    for comp in rest.split('\\') {
        match comp {
            "" | "." => continue,
            ".." => {
                if stack.pop().is_none() {
                    return Err(DenyReason::ParentEscapesRoot);
                }
                continue;
            }
            _ => {}
        }
        if comp.contains(':') {
            return Err(DenyReason::AlternateDataStream);
        }
        if comp.ends_with('.') || comp.ends_with(' ') {
            return Err(DenyReason::TrailingDotOrSpace);
        }
        if is_reserved_device_name(comp) {
            return Err(DenyReason::ReservedDeviceName);
        }
        short_name |= is_short_name_83(comp);
        stack.push(comp.to_owned());
    }

    let mut components = Vec::with_capacity(stack.len() + 1);
    components.extend(drive.map(str::to_owned));
    components.extend(stack);
    Ok(Lexical {
        os_components: components.clone(),
        components,
        absolute: drive.is_some(),
        short_name,
        ends_with_non_name: non_name(normalized.rsplit('\\').next()),
    })
}

fn analyze_unix(input: &str) -> Result<Lexical, DenyReason> {
    let absolute = input.starts_with('/');
    let mut stack: Vec<String> = Vec::new();
    let mut raw: Vec<String> = Vec::new();
    for comp in input.split('/') {
        match comp {
            "" | "." => {}
            ".." => {
                if stack.pop().is_none() {
                    return Err(DenyReason::ParentEscapesRoot);
                }
                raw.push(comp.to_owned());
            }
            _ => {
                stack.push(comp.to_owned());
                raw.push(comp.to_owned());
            }
        }
    }
    let with_root = |v: Vec<String>| {
        if absolute {
            std::iter::once("/".to_owned()).chain(v).collect()
        } else {
            v
        }
    };
    Ok(Lexical {
        components: with_root(stack),
        os_components: with_root(raw),
        absolute,
        short_name: false,
        ends_with_non_name: non_name(input.rsplit('/').next()),
    })
}

/// `raw` relative to the root it names as written (before any link is followed),
/// `/`-separated: P4-1's lexical components minus those of `cwd` or of a canonical root (the
/// longest that matches; case-folded under the Windows rules). `None` when `raw` does not parse
/// or is below no root as written (it reaches the scope through a link outside it). `windows`
/// selects the rules, like [`lexical_check`].
pub fn lexical_relative(
    raw: &str,
    cwd: &std::path::Path,
    roots: &[std::path::PathBuf],
    windows: bool,
) -> Option<String> {
    let LexicalResult::Ok(input) = lexical_check(raw, windows) else {
        return None;
    };
    let fold = |c: &String| {
        if windows {
            c.to_uppercase().to_lowercase()
        } else {
            c.clone()
        }
    };
    let keys: Vec<String> = input.iter().map(fold).collect();
    let skip = std::iter::once(cwd)
        .chain(roots.iter().map(std::path::PathBuf::as_path))
        .filter_map(|root| match lexical_check(root.to_str()?, windows) {
            LexicalResult::Ok(c) => Some(c.iter().map(fold).collect::<Vec<_>>()),
            _ => None,
        })
        .filter(|root| keys.starts_with(root))
        .map(|root| root.len())
        .max()?;
    Some(input.get(skip..)?.join("/"))
}

/// `CON`, `PRN`, `AUX`, `NUL`, `COM0`-`COM9`, `LPT0`-`LPT9` (also with superscript 1-3),
/// `CONIN$`, `CONOUT$`; case-insensitive, with any extension and trailing spaces before it.
fn is_reserved_device_name(comp: &str) -> bool {
    let stem = comp.find('.').map_or(comp, |i| &comp[..i]);
    let upper = stem.trim_end_matches(' ').to_ascii_uppercase();
    if matches!(
        upper.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) {
        return true;
    }
    let Some(tail) = upper
        .strip_prefix("COM")
        .or_else(|| upper.strip_prefix("LPT"))
    else {
        return false;
    };
    let mut chars = tail.chars();
    matches!(
        (chars.next(), chars.next()),
        (Some('0'..='9' | '¹' | '²' | '³'), None)
    )
}

/// `^[^~]{1,6}~[0-9]+(\.[^.]{0,3})?$`, by hand (no regex in the policy path, APR-3).
fn is_short_name_83(comp: &str) -> bool {
    let Some(tilde) = comp.find('~') else {
        return false;
    };
    if !(1..=6).contains(&comp[..tilde].chars().count()) {
        return false;
    }
    let rest = &comp[tilde + 1..];
    let digits = rest
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(rest.len());
    if digits == 0 {
        return false;
    }
    match rest[digits..].strip_prefix('.') {
        None => rest[digits..].is_empty(),
        Some(ext) => !ext.contains('.') && ext.chars().count() <= 3,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn deny(s: &str) -> DenyReason {
        match lexical_check(s, true) {
            LexicalResult::Deny(r) => r,
            _ => panic!("expected deny for {s:?}"),
        }
    }
    fn ask(s: &str) -> AskReason {
        match lexical_check(s, true) {
            LexicalResult::Ask(r) => r,
            _ => panic!("expected ask for {s:?}"),
        }
    }
    fn ok(s: &str) -> Vec<String> {
        match lexical_check(s, true) {
            LexicalResult::Ok(v) => v,
            _ => panic!("expected ok for {s:?}"),
        }
    }

    #[test]
    fn device_and_unc_paths_denied() {
        assert_eq!(deny(r"\\?\C:\repo\a"), DenyReason::DevicePath);
        assert_eq!(deny(r"\\.\PhysicalDrive0"), DenyReason::DevicePath);
        assert_eq!(deny(r"\\server\share\a"), DenyReason::UncPath);
        assert_eq!(deny(r"\\wsl$\Ubuntu\home\u"), DenyReason::UncPath);
        assert_eq!(deny(r"//wsl.localhost/Ubuntu/x"), DenyReason::UncPath);
    }
    #[test]
    fn ads_and_trailing_dot_space_denied() {
        assert_eq!(
            deny(r"C:\repo\a.txt::$DATA"),
            DenyReason::AlternateDataStream
        );
        assert_eq!(
            deny(r"C:\repo\a.txt:hidden"),
            DenyReason::AlternateDataStream
        );
        assert_eq!(deny(r"C:\repo\secret.txt."), DenyReason::TrailingDotOrSpace);
        assert_eq!(deny(r"C:\repo\dir \a"), DenyReason::TrailingDotOrSpace);
    }
    #[test]
    fn reserved_names_denied_case_insensitive_with_extension() {
        assert_eq!(deny(r"C:\repo\nul"), DenyReason::ReservedDeviceName);
        assert_eq!(deny(r"C:\repo\Con.txt"), DenyReason::ReservedDeviceName);
        assert_eq!(deny(r"C:\repo\com1.log"), DenyReason::ReservedDeviceName);
    }
    #[test]
    fn short_names_ask() {
        assert_eq!(ask(r"C:\PROGRA~1\x"), AskReason::ShortName83);
        assert_eq!(ask(r"C:\repo\GITHUB~1"), AskReason::ShortName83);
    }
    #[test]
    fn dotdot_cannot_escape_drive_root() {
        assert_eq!(deny(r"C:\..\..\Windows"), DenyReason::ParentEscapesRoot);
    }
    #[test]
    fn mixed_separators_normalized() {
        assert_eq!(
            ok(r"C:/repo//src\.\a\..\b.rs"),
            vec!["C:", "repo", "src", "b.rs"]
        );
    }
    #[test]
    fn drive_relative_and_rooted_without_drive_denied() {
        assert_eq!(deny(r"C:repo\a"), DenyReason::NotAbsolute);
        assert_eq!(deny(r"\repo\a"), DenyReason::NotAbsolute);
    }
    #[test]
    fn nul_denied() {
        assert_eq!(deny("C:\\repo\\a\0b"), DenyReason::NulByte);
    }
    #[test]
    fn cjk_and_spaces_are_fine() {
        assert_eq!(ok(r"C:\agent dock 測試\a b.rs").len(), 3);
    }
    #[test]
    fn unix_rules_do_not_apply_windows_names() {
        // windows=false: "nul" and "a.txt:x" are ordinary names on Linux; only '..' escape is denied.
        assert!(matches!(
            lexical_check("/repo/nul", false),
            LexicalResult::Ok(_)
        ));
        assert!(matches!(
            lexical_check("/../../etc", false),
            LexicalResult::Deny(DenyReason::ParentEscapesRoot)
        ));
    }

    // Additional adversarial cases beyond the packet's minimum.

    #[test]
    fn device_prefix_variants_denied() {
        for s in [
            r"//?/C:/repo",
            r"//./pipe/x",
            r"\??\C:\repo",
            r"/??/C:/repo",
            r"\/?\C:\repo",
            r"\\?\UNC\server\share",
            r"\\.",
        ] {
            assert_eq!(deny(s), DenyReason::DevicePath, "{s:?}");
        }
    }
    #[test]
    fn unc_variants_denied() {
        for s in [
            r"\/server/share",
            r"\\wsl.localhost\Ubuntu",
            r"\\..\x",
            r"//",
        ] {
            assert_eq!(deny(s), DenyReason::UncPath, "{s:?}");
        }
    }
    #[test]
    fn too_long_denied() {
        let long = format!(r"C:\{}", "a".repeat(32_765));
        assert_eq!(deny(&long), DenyReason::TooLong);
        let ok_len = format!(r"C:\{}", "a".repeat(32_764));
        assert!(matches!(lexical_check(&ok_len, true), LexicalResult::Ok(_)));
        // UTF-16 units, not bytes or chars: U+1F600 is two units.
        let emoji = format!(r"C:\{}", "\u{1F600}".repeat(16_383));
        assert_eq!(deny(&emoji), DenyReason::TooLong);
    }
    #[test]
    fn more_trailing_and_ads_shapes() {
        assert_eq!(deny(r"C:\repo\..."), DenyReason::TrailingDotOrSpace);
        assert_eq!(deny(r"C:\repo\a. \b"), DenyReason::TrailingDotOrSpace);
        assert_eq!(deny(r"C:\repo\ "), DenyReason::TrailingDotOrSpace);
        assert_eq!(
            deny(r"C:\repo\dir:$I30:$INDEX_ALLOCATION\x"),
            DenyReason::AlternateDataStream
        );
        assert_eq!(deny(r"src\a.rs:x"), DenyReason::AlternateDataStream);
        assert_eq!(deny(r"src\C:\x"), DenyReason::AlternateDataStream);
        assert_eq!(deny(r"1:\x"), DenyReason::AlternateDataStream);
    }
    #[test]
    fn more_reserved_names() {
        for s in [
            r"C:\repo\PRN",
            r"C:\repo\aux.tar.gz",
            r"C:\repo\LPT9",
            r"C:\repo\com0",
            r"C:\repo\CONIN$",
            r"C:\repo\conout$.txt",
            r"C:\repo\COM¹",
            r"C:\repo\lpt³.txt",
            r"C:\repo\CON .txt",
            r"C:\repo\nul\x",
            r"src\nul",
        ] {
            assert_eq!(deny(s), DenyReason::ReservedDeviceName, "{s:?}");
        }
        for s in [
            r"C:\repo\console",
            r"C:\repo\com10",
            r"C:\repo\nully.txt",
            r"C:\repo\xcon",
        ] {
            assert!(
                matches!(lexical_check(s, true), LexicalResult::Ok(_)),
                "{s:?}"
            );
        }
    }
    #[test]
    fn short_name_shapes() {
        assert_eq!(ask(r"C:\repo\ABCDEF~12.TXT"), AskReason::ShortName83);
        assert_eq!(ask(r"C:\repo\a.b~1.c"), AskReason::ShortName83);
        // Trailing-dot rule decides first.
        assert_eq!(deny(r"C:\repo\a~1."), DenyReason::TrailingDotOrSpace);
        assert_eq!(ask(r"src\GITHUB~1\x"), AskReason::ShortName83);
        // Not the 8.3 shape: prefix too long, no digits, extension too long, second '~'.
        for s in [
            r"C:\repo\ABCDEFG~1",
            r"C:\repo\ABC~X",
            r"C:\repo\ABC~1.TEXT",
            r"C:\repo\~1",
            r"C:\repo\a~1~2",
            r"C:\repo\file~",
        ] {
            assert!(
                matches!(lexical_check(s, true), LexicalResult::Ok(_)),
                "{s:?}"
            );
        }
    }
    #[test]
    fn deny_wins_over_short_name_ask() {
        assert_eq!(
            deny(r"C:\PROGRA~1\a.txt:s"),
            DenyReason::AlternateDataStream
        );
        assert_eq!(deny(r"C:\PROGRA~1\..\.."), DenyReason::ParentEscapesRoot);
    }
    #[test]
    fn relative_paths_and_dotdot() {
        assert_eq!(ok(r"src\.\a.rs"), vec!["src", "a.rs"]);
        assert_eq!(ok(r"src/x/../a.rs"), vec!["src", "a.rs"]);
        assert_eq!(deny(r"..\x"), DenyReason::ParentEscapesRoot);
        assert_eq!(deny(r"src\..\..\x"), DenyReason::ParentEscapesRoot);
        assert_eq!(ok(r"C:\"), vec!["C:"]);
        assert_eq!(ok(r"c:\repo\"), vec!["c:", "repo"]);
    }
    #[test]
    fn unix_rules() {
        let ok_unix = |s: &str| match lexical_check(s, false) {
            LexicalResult::Ok(v) => v,
            _ => panic!("expected ok for {s:?}"),
        };
        assert_eq!(ok_unix("/repo//a/./b/../c"), vec!["/", "repo", "a", "c"]);
        assert_eq!(ok_unix("/"), vec!["/"]);
        assert_eq!(ok_unix("src/a.txt:x"), vec!["src", "a.txt:x"]);
        // A backslash is an ordinary character on Unix.
        assert_eq!(ok_unix(r"/repo/a\..\b"), vec!["/", "repo", r"a\..\b"]);
        assert_eq!(
            ok_unix("/repo/GITHUB~1/x. "),
            vec!["/", "repo", "GITHUB~1", "x. "]
        );
        assert!(matches!(
            lexical_check("//server/share", false),
            LexicalResult::Ok(_)
        ));
        assert!(matches!(
            lexical_check("../x", false),
            LexicalResult::Deny(DenyReason::ParentEscapesRoot)
        ));
        assert!(matches!(
            lexical_check("/a\0", false),
            LexicalResult::Deny(DenyReason::NulByte)
        ));
    }
    /// Moved from `agentdock-orchestrator` `client_fs.rs` (P4-7 PR 3b), assertions unchanged.
    #[test]
    fn lexical_relative_strips_the_root_as_written() {
        use std::path::{Path, PathBuf};
        let (cwd, canonical, sep) = if cfg!(windows) {
            (r"C:\link\ws", r"D:\real\ws", '\\')
        } else {
            ("/link/ws", "/real/ws", '/')
        };
        let roots = [PathBuf::from(canonical)];
        let rel = |raw: String| lexical_relative(&raw, Path::new(cwd), &roots, cfg!(windows));
        let below =
            |root: &str, rest: &str| format!("{root}{sep}{}", rest.replace('/', &sep.to_string()));
        assert_eq!(rel(below(cwd, ".ssh/x")).as_deref(), Some(".ssh/x"));
        assert_eq!(rel(below(canonical, "a/b")).as_deref(), Some("a/b"));
        assert_eq!(rel(below(cwd, "a/../.env")).as_deref(), Some(".env"));
        // Below no root as written (reached through a link outside the scope): refused.
        let other = if cfg!(windows) { r"E:\other" } else { "/other" };
        assert_eq!(rel(below(other, ".ssh/x")), None);
        // The root itself is "", which the guards refuse.
        assert_eq!(rel(cwd.to_owned()).as_deref(), Some(""));
        assert_eq!(rel("a\0b".to_owned()), None);
        if cfg!(windows) {
            assert_eq!(
                rel(r"c:\LINK\WS\.SSH\x".to_owned()).as_deref(),
                Some(".SSH/x")
            );
        }
    }

    /// The rules come from the parameter, so every host runs both.
    #[test]
    fn lexical_relative_follows_the_platform_flag() {
        use std::path::{Path, PathBuf};
        let roots = [PathBuf::from(r"D:\real\ws")];
        let win = |raw: &str| lexical_relative(raw, Path::new(r"C:\link\ws"), &roots, true);
        assert_eq!(win(r"c:\LINK\WS\.SSH\x").as_deref(), Some(".SSH/x"));
        assert_eq!(win(r"d:/Real/ws/sub/.env").as_deref(), Some("sub/.env"));
        assert_eq!(win(r"D:\real\ws\.env::$DATA"), None);
        assert_eq!(win(r"D:\real\ws\.env."), None);
        assert_eq!(win(r"D:\real\ws\ENV~1"), None);
        assert_eq!(win(r"D:\real\ws\..\x\.env"), None);
        let roots = [PathBuf::from("/real/ws")];
        let unix = |raw: &str| lexical_relative(raw, Path::new("/link/ws"), &roots, false);
        assert_eq!(unix("/link/ws/.ssh/x").as_deref(), Some(".ssh/x"));
        assert_eq!(unix("/REAL/ws/.env"), None);
        assert_eq!(unix(r"/real/ws/a\b").as_deref(), Some(r"a\b"));
    }

    #[test]
    fn unix_keeps_dotdot_for_the_os_walk() {
        let lex = analyze("/repo/link/../x", false).unwrap();
        assert_eq!(lex.components, vec!["/", "repo", "x"]);
        assert_eq!(lex.os_components, vec!["/", "repo", "link", "..", "x"]);
        let win = analyze(r"C:\repo\j\..\x", true).unwrap();
        assert_eq!(win.os_components, win.components);
    }
    #[test]
    fn trailing_separator_dot_and_dotdot_are_flagged() {
        let flag = |s: &str, w: bool| analyze(s, w).unwrap().ends_with_non_name;
        for s in [
            r"C:\repo\j\",
            r"C:\repo\j/",
            r"C:\repo\j\\",
            r"C:\repo\j\.",
            r"C:\repo\j\x\..",
            r"C:\",
            r"j\",
        ] {
            assert!(flag(s, true), "{s:?}");
        }
        for s in [r"C:\repo\j", r"C:\repo\.\j", r"j"] {
            assert!(!flag(s, true), "{s:?}");
        }
        for s in ["/repo/j/", "/repo/j/.", "/repo/j/x/..", "/", "j//"] {
            assert!(flag(s, false), "{s:?}");
        }
        for s in ["/repo/j", "/repo/./j", r"/repo/j\"] {
            assert!(!flag(s, false), "{s:?}");
        }
    }
}
