//! Quote-aware tokenizing and segmenting of command strings (P4-2, ADR-0002 APR-6/APR-7, TR-3).
//!
//! One pass over the characters with an explicit state (normal, single quote, double quote,
//! escape); nothing recurses on input content, so hostile input costs linear time and constant
//! stack. Anything whose words cannot be recovered without running something (command or process
//! substitution, variable expansion, unterminated quotes, a redirection without a target) makes
//! the **whole** command opaque; the caller classifies it `unclassified` (user approval only).
//!
//! Three dialects, because the shell that runs a string is not always known:
//!
//! * [`Dialect::Posix`]: `'...'`, `"..."` and `\` escapes (bash, sh, zsh); `#` at the start of
//!   a word begins a comment; every `$` expansion, brace expansion (`{a,b}`, `{1..3}`) and
//!   arithmetic (`((...))`) is opaque.
//! * [`Dialect::PowerShell`]: `\` is an ordinary character; `` ` `` is PowerShell's escape and
//!   is treated as opaque; `@name` splatting is opaque; `{ }` script blocks separate commands;
//!   `( )` subexpressions are opaque; `‘ ’ ‚ ‛` and `“ ” „` quote like `'` and `"`; `– — ―`
//!   start a parameter like `-`; `#` and `<# #>` are comments; `--%` is opaque.
//! * [`Dialect::Cmd`]: only `"` quotes, `^` escapes, `%NAME%` is an expansion, `;` and `,`
//!   separate arguments, `'`, `$` and `` ` `` are ordinary characters.
//!
//! Heredoc bodies (`<<MARK` ... `MARK`) are data, not commands, in every dialect. An unquoted
//! marker still lets the shell run `$(...)` and backticks inside the body, so those make the
//! command opaque. The end marker must match exactly, carriage returns included, as in bash.

use std::fmt;

/// The shell dialect a string is parsed as.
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
    CommandSubstitution,
    ProcessSubstitution,
    Backtick,
    Expansion,
    SpecialQuote,
    UnterminatedQuote,
    Redirection,
    HeredocMarker,
    BraceExpansion,
    Arithmetic,
    Subexpression,
    StopParsing,
    UnterminatedComment,
}

impl fmt::Display for OpaqueReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::CommandSubstitution => "command substitution",
            Self::ProcessSubstitution => "process substitution",
            Self::Backtick => "backtick",
            Self::Expansion => "variable, tilde or splat expansion",
            Self::BraceExpansion => "brace expansion",
            Self::Arithmetic => "arithmetic expression",
            Self::Subexpression => "PowerShell subexpression",
            Self::StopParsing => "PowerShell stop-parsing token",
            Self::UnterminatedComment => "unterminated block comment",
            Self::SpecialQuote => "$'...' or $\"...\" quoting",
            Self::UnterminatedQuote => "unterminated quote",
            Self::Redirection => "redirection without a target",
            Self::HeredocMarker => "heredoc without a marker",
        })
    }
}

/// A redirection target of a segment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Redirect {
    pub target: String,
    /// `target` with POSIX backslash escapes kept (see [`ParsedSegment::literal`]).
    pub literal: String,
    /// `>`, `>>`, `&>`, `<>`: the target is written. Otherwise read (`<`).
    pub write: bool,
}

/// A recovered command: its words, its file redirections, and whether its standard input comes
/// from something other than the terminal (a pipe, `<`, a heredoc or a here-string).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct ParsedSegment {
    pub argv: Vec<String>,
    /// `argv` with POSIX backslash escapes kept (`C:\x\git.exe` stays as typed, where `argv`
    /// has `C:xgit.exe`). Equal to `argv` outside the POSIX dialect.
    pub literal: Vec<String>,
    pub redirects: Vec<Redirect>,
    pub stdin: bool,
}

/// POSIX-ish quoting (`'...'`, `"..."`, backslash), plus detection of `$( )`, backticks, `<( )`
/// and heredoc bodies. Splits on `&&`, `||`, `;`, `|`, `&`, newline, `( )` and `{ }` groups.
/// Linear in input length; never recursive on input content. Redirection targets are not part
/// of the returned words.
pub fn split_segments(command: &str) -> Vec<Segment> {
    match parse(command, Dialect::Posix) {
        Ok(segments) => segments
            .into_iter()
            .map(|s| Segment::Argv(s.argv))
            .collect(),
        Err(_) => vec![Segment::Opaque(command.to_owned())],
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Pending {
    None,
    Write,
    Read,
    /// Here-string: the next word is data.
    Data,
}

struct Heredoc {
    marker: String,
    strip_tabs: bool,
    quoted: bool,
}

struct Parser<'a> {
    chars: &'a [char],
    i: usize,
    dialect: Dialect,
    segments: Vec<ParsedSegment>,
    seg: ParsedSegment,
    word: String,
    /// The word with POSIX backslash escapes kept.
    lit: String,
    in_word: bool,
    word_quoted: bool,
    pending: Pending,
    heredocs: Vec<Heredoc>,
    brace_depth: usize,
    /// A `{` before this index was already scanned and does not start a brace expansion; any
    /// later `{` before it would scan the same characters (keeps the scan linear).
    brace_clear_until: usize,
    /// The next segment reads a pipe.
    piped: bool,
}

/// Parses `text` in `dialect`. `Err` means the command cannot be recovered.
pub(crate) fn parse(text: &str, dialect: Dialect) -> Result<Vec<ParsedSegment>, OpaqueReason> {
    let chars: Vec<char> = text.chars().collect();
    let mut p = Parser {
        chars: &chars,
        i: 0,
        dialect,
        segments: Vec::new(),
        seg: ParsedSegment::default(),
        word: String::new(),
        lit: String::new(),
        in_word: false,
        word_quoted: false,
        pending: Pending::None,
        heredocs: Vec::new(),
        brace_depth: 0,
        brace_clear_until: 0,
        piped: false,
    };
    p.run()?;
    Ok(p.segments)
}

fn is_name_start(c: char) -> bool {
    c.is_ascii_alphabetic() || c == '_'
}

fn is_name_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

impl Parser<'_> {
    fn peek(&self, k: usize) -> Option<char> {
        self.chars.get(self.i + k).copied()
    }

    fn push_char(&mut self, c: char) {
        self.word.push(c);
        self.lit.push(c);
        self.in_word = true;
    }

    /// A POSIX backslash escape: the shell sees `c`; the literal form keeps `\c`.
    fn push_escaped(&mut self, c: char) {
        self.word.push(c);
        self.lit.push('\\');
        self.lit.push(c);
        self.in_word = true;
    }

    fn word_is_empty(&self) -> bool {
        !self.in_word && self.word.is_empty()
    }

    fn finish_word(&mut self) {
        if !self.in_word {
            return;
        }
        let word = std::mem::take(&mut self.word);
        let literal = std::mem::take(&mut self.lit);
        match self.pending {
            Pending::None => {
                self.seg.argv.push(word);
                self.seg.literal.push(literal);
            }
            Pending::Write | Pending::Read => self.seg.redirects.push(Redirect {
                target: word,
                literal,
                write: self.pending == Pending::Write,
            }),
            Pending::Data => {}
        }
        self.pending = Pending::None;
        self.in_word = false;
        self.word_quoted = false;
    }

    /// Ends the current segment; `piped` says whether the next one reads this one's output.
    fn end_segment(&mut self, piped: bool) -> Result<(), OpaqueReason> {
        self.finish_word();
        if self.pending != Pending::None {
            return Err(OpaqueReason::Redirection);
        }
        let mut seg = std::mem::take(&mut self.seg);
        if self.piped {
            seg.stdin = true;
        }
        if !seg.argv.is_empty() || !seg.redirects.is_empty() || seg.stdin {
            self.segments.push(seg);
        }
        self.piped = piped;
        Ok(())
    }

    fn run(&mut self) -> Result<(), OpaqueReason> {
        while let Some(c) = self.peek(0) {
            self.normal(c)?;
        }
        self.end_segment(false)?;
        // `--%`: PowerShell passes the rest verbatim and expands cmd-style `%NAME%` in it.
        if self.dialect == Dialect::PowerShell
            && self
                .segments
                .iter()
                .any(|s| s.argv.iter().any(|a| a == "--%"))
        {
            return Err(OpaqueReason::StopParsing);
        }
        Ok(())
    }

    /// `#` at the start of a word begins a comment (POSIX, PowerShell). A word that starts
    /// right after a carriage return is not at a word start for bash (`\r` is an ordinary
    /// character there), so `#` stays literal.
    fn comment_starts(&self) -> bool {
        self.dialect != Dialect::Cmd
            && self.word_is_empty()
            && !(self.i > 0 && self.chars[self.i - 1] == '\r')
    }

    /// Skips a comment up to (not including) the newline.
    fn skip_line_comment(&mut self) {
        while self.peek(0).is_some_and(|c| c != '\n') {
            self.i += 1;
        }
    }

    /// PowerShell `<# ... #>`.
    fn skip_block_comment(&mut self) -> Result<(), OpaqueReason> {
        self.i += 2;
        loop {
            match (self.peek(0), self.peek(1)) {
                (None, _) => return Err(OpaqueReason::UnterminatedComment),
                (Some('#'), Some('>')) => {
                    self.i += 2;
                    return Ok(());
                }
                _ => self.i += 1,
            }
        }
    }

    /// POSIX: whether the unquoted `{` at `self.i` starts a brace expansion (`{a,b}`, `{1..3}`).
    /// Scans to the next unquoted `}` or word end and looks for an unquoted `,` or `..`.
    fn brace_expands(&mut self) -> bool {
        if self.i < self.brace_clear_until {
            return false;
        }
        let mut j = self.i + 1;
        let mut prev = '{';
        loop {
            let Some(&c) = self.chars.get(j) else { break };
            match c {
                '}' | ' ' | '\t' | '\r' | '\n' | ';' | '&' | '|' | '(' | ')' | '<' | '>' => break,
                ',' => return true,
                '.' if prev == '.' => return true,
                '\\' => j += 1,
                '\'' => {
                    j += 1;
                    while self.chars.get(j).is_some_and(|&q| q != '\'') {
                        j += 1;
                    }
                }
                '"' => {
                    j += 1;
                    while let Some(&q) = self.chars.get(j) {
                        if q == '"' {
                            break;
                        }
                        if q == '\\' {
                            j += 1;
                        }
                        j += 1;
                    }
                }
                _ => {}
            }
            prev = c;
            j += 1;
        }
        self.brace_clear_until = j;
        false
    }

    /// One step in the normal (unquoted) state.
    fn normal(&mut self, c: char) -> Result<(), OpaqueReason> {
        let d = self.dialect;
        match c {
            ' ' | '\t' | '\r' => {
                self.finish_word();
                self.i += 1;
            }
            ';' | ',' if d == Dialect::Cmd => {
                self.finish_word();
                self.i += 1;
            }
            '\n' => {
                self.i += 1;
                self.end_segment(false)?;
                self.read_heredoc_bodies()?;
            }
            ';' => {
                self.i += 1;
                self.end_segment(false)?;
            }
            '&' => {
                if self.peek(1) == Some('&') {
                    self.i += 2;
                    self.end_segment(false)?;
                } else if d != Dialect::Cmd && self.peek(1) == Some('>') {
                    // `&>file` / `&>>file`: stdout and stderr to a file.
                    self.finish_word();
                    self.i += 2;
                    if self.peek(0) == Some('>') {
                        self.i += 1;
                    }
                    self.pending = Pending::Write;
                } else {
                    self.i += 1;
                    self.end_segment(false)?;
                }
            }
            '|' => {
                if self.peek(1) == Some('|') {
                    self.i += 2;
                    self.end_segment(false)?;
                } else {
                    self.i += if self.peek(1) == Some('&') { 2 } else { 1 };
                    self.end_segment(true)?;
                }
            }
            // PowerShell `( )` is a subexpression whose value becomes an argument (or the
            // command, after `&` / `.`): not recoverable.
            '(' if d == Dialect::PowerShell => return Err(OpaqueReason::Subexpression),
            // `((...))` is bash arithmetic, which can run commands through array subscripts.
            '(' if d == Dialect::Posix && self.peek(1) == Some('(') && self.word_is_empty() => {
                return Err(OpaqueReason::Arithmetic)
            }
            '(' | ')' => {
                self.i += 1;
                self.end_segment(false)?;
            }
            '#' if self.comment_starts() => self.skip_line_comment(),
            '<' if d == Dialect::PowerShell && self.peek(1) == Some('#') => {
                self.skip_block_comment()?
            }
            // PowerShell script blocks: the commands inside are classified as their own
            // segments wherever the brace is.
            '{' | '}' if d == Dialect::PowerShell => {
                self.i += 1;
                self.end_segment(false)?;
            }
            '{' if d == Dialect::Posix => {
                let next = self.peek(1);
                if self.word_is_empty() && next == Some('}') {
                    // `{}`: the find/xargs placeholder, a word.
                    self.push_char('{');
                    self.push_char('}');
                    self.i += 2;
                } else if self.word_is_empty()
                    && next.is_none_or(|c| matches!(c, ' ' | '\t' | '\r' | '\n'))
                {
                    // `{ cmd; }` group.
                    self.brace_depth += 1;
                    self.i += 1;
                    self.end_segment(false)?;
                } else if self.brace_expands() {
                    return Err(OpaqueReason::BraceExpansion);
                } else {
                    self.push_char('{');
                    self.i += 1;
                }
            }
            '}' if d == Dialect::Posix && self.brace_depth > 0 && self.word_is_empty() => {
                self.brace_depth -= 1;
                self.i += 1;
                self.end_segment(false)?;
            }
            '>' => self.redirect_out()?,
            '<' => self.redirect_in()?,
            '\'' if d != Dialect::Cmd => {
                self.i += 1;
                self.single_quoted()?;
            }
            '\u{2018}' | '\u{2019}' | '\u{201a}' | '\u{201b}' if d == Dialect::PowerShell => {
                self.i += 1;
                self.single_quoted()?;
            }
            '"' => {
                self.i += 1;
                self.double_quoted()?;
            }
            '\u{201c}' | '\u{201d}' | '\u{201e}' if d == Dialect::PowerShell => {
                self.i += 1;
                self.double_quoted()?;
            }
            '\u{2013}' | '\u{2014}' | '\u{2015}' if d == Dialect::PowerShell => {
                // PowerShell reads these dashes as `-` (`Remove-Item –Recurse`).
                self.push_char('-');
                self.i += 1;
            }
            '\\' if d == Dialect::Posix => {
                match self.peek(1) {
                    Some('\n') => {} // line continuation
                    Some(next) => {
                        self.push_escaped(next);
                        self.word_quoted = true;
                    }
                    None => self.push_char('\\'),
                }
                self.i += 2;
            }
            '^' if d == Dialect::Cmd => {
                match self.peek(1) {
                    Some('\n') | None => {}
                    Some(next) => {
                        self.push_char(next);
                        self.word_quoted = true;
                    }
                }
                self.i += 2;
            }
            '`' if d != Dialect::Cmd => return Err(OpaqueReason::Backtick),
            '$' if d != Dialect::Cmd => self.dollar(false)?,
            '%' if d == Dialect::Cmd => self.percent()?,
            '~' if d != Dialect::Cmd && self.word_is_empty() => {
                return Err(OpaqueReason::Expansion)
            }
            '@' if d == Dialect::PowerShell && self.word_is_empty() => self.at_sign()?,
            other => {
                self.push_char(other);
                self.i += 1;
            }
        }
        Ok(())
    }

    /// Drops a pure file-descriptor prefix (`2>`, PowerShell `*>`) or ends the current word.
    fn take_fd_prefix(&mut self) {
        let fd = !self.word_quoted
            && self.in_word
            && (self.word.chars().all(|c| c.is_ascii_digit())
                || (self.dialect == Dialect::PowerShell && self.word == "*"));
        if fd {
            self.word.clear();
            self.lit.clear();
            self.in_word = false;
        } else {
            self.finish_word();
        }
    }

    fn redirect_out(&mut self) -> Result<(), OpaqueReason> {
        if self.peek(1) == Some('(') && self.dialect != Dialect::Cmd {
            return Err(OpaqueReason::ProcessSubstitution);
        }
        if self.pending != Pending::None {
            return Err(OpaqueReason::Redirection);
        }
        self.take_fd_prefix();
        self.i += 1;
        match self.peek(0) {
            Some('>') | Some('|') => self.i += 1,
            Some('&') => {
                // `>&2`, `>&-`: duplicate a descriptor; `>&file` (bash) writes a file.
                self.i += 1;
                let start = self.i;
                while self.peek(0).is_some_and(|c| c.is_ascii_digit()) {
                    self.i += 1;
                }
                if self.i > start || self.peek(0) == Some('-') {
                    if self.peek(0) == Some('-') {
                        self.i += 1;
                    }
                    return Ok(());
                }
            }
            _ => {}
        }
        self.pending = Pending::Write;
        Ok(())
    }

    fn redirect_in(&mut self) -> Result<(), OpaqueReason> {
        if self.peek(1) == Some('(') && self.dialect != Dialect::Cmd {
            return Err(OpaqueReason::ProcessSubstitution);
        }
        if self.pending != Pending::None {
            return Err(OpaqueReason::Redirection);
        }
        self.take_fd_prefix();
        self.seg.stdin = true;
        self.i += 1;
        match self.peek(0) {
            Some('<') if self.peek(1) == Some('<') => {
                self.i += 2;
                self.pending = Pending::Data;
            }
            Some('<') => {
                self.i += 1;
                let strip_tabs = self.peek(0) == Some('-');
                if strip_tabs {
                    self.i += 1;
                }
                self.heredoc_marker(strip_tabs)?;
            }
            Some('>') => {
                self.i += 1;
                self.pending = Pending::Write;
            }
            Some('&') => {
                self.i += 1;
                while self.peek(0).is_some_and(|c| c.is_ascii_digit() || c == '-') {
                    self.i += 1;
                }
            }
            _ => self.pending = Pending::Read,
        }
        Ok(())
    }

    /// Reads the marker word after `<<` / `<<-`.
    fn heredoc_marker(&mut self, strip_tabs: bool) -> Result<(), OpaqueReason> {
        while matches!(self.peek(0), Some(' ' | '\t')) {
            self.i += 1;
        }
        let mut marker = String::new();
        let mut quoted = false;
        while let Some(c) = self.peek(0) {
            match c {
                // `\r` is part of the marker, as in bash.
                ' ' | '\t' | '\n' | ';' | '&' | '|' | '<' | '>' | '(' | ')' => break,
                '\'' | '"' => {
                    quoted = true;
                    self.i += 1;
                    loop {
                        match self.peek(0) {
                            None => return Err(OpaqueReason::UnterminatedQuote),
                            Some(q) if q == c => break,
                            Some(other) => marker.push(other),
                        }
                        self.i += 1;
                    }
                    self.i += 1;
                }
                '\\' => {
                    quoted = true;
                    if let Some(next) = self.peek(1) {
                        marker.push(next);
                    }
                    self.i += 2;
                }
                other => {
                    marker.push(other);
                    self.i += 1;
                }
            }
        }
        if marker.is_empty() {
            return Err(OpaqueReason::HeredocMarker);
        }
        self.heredocs.push(Heredoc {
            marker,
            strip_tabs,
            quoted,
        });
        Ok(())
    }

    /// After an unquoted newline: skips the bodies of pending heredocs (data, not commands).
    /// A body without its end marker runs to the end of the input, as in bash.
    fn read_heredoc_bodies(&mut self) -> Result<(), OpaqueReason> {
        let heredocs = std::mem::take(&mut self.heredocs);
        for h in heredocs {
            while self.i < self.chars.len() {
                let start = self.i;
                let mut end = start;
                while end < self.chars.len() && self.chars[end] != '\n' {
                    end += 1;
                }
                // No carriage-return stripping: bash compares the line with the marker exactly.
                let mut line = &self.chars[start..end];
                self.i = (end + 1).min(self.chars.len());
                if h.strip_tabs {
                    while let ['\t', rest @ ..] = line {
                        line = rest;
                    }
                }
                if line.len() == h.marker.chars().count()
                    && line.iter().copied().eq(h.marker.chars())
                {
                    break;
                }
                if !h.quoted {
                    // An unquoted marker lets the shell run substitutions inside the body.
                    let has_sub = line.contains(&'`') || line.windows(2).any(|w| w == ['$', '(']);
                    if has_sub && self.dialect != Dialect::Cmd {
                        return Err(OpaqueReason::CommandSubstitution);
                    }
                }
            }
        }
        Ok(())
    }

    /// Whether `c` closes a quote of the kind opened (PowerShell accepts typographic quotes).
    fn closes(&self, c: char, double: bool) -> bool {
        if self.dialect != Dialect::PowerShell {
            return c == if double { '"' } else { '\'' };
        }
        if double {
            matches!(c, '"' | '\u{201c}' | '\u{201d}' | '\u{201e}')
        } else {
            matches!(c, '\'' | '\u{2018}' | '\u{2019}' | '\u{201a}' | '\u{201b}')
        }
    }

    /// After the opening quote. PowerShell: a doubled quote is a literal quote.
    fn single_quoted(&mut self) -> Result<(), OpaqueReason> {
        self.in_word = true;
        self.word_quoted = true;
        loop {
            match self.peek(0) {
                None => return Err(OpaqueReason::UnterminatedQuote),
                Some(c) if self.closes(c, false) => {
                    if self.dialect == Dialect::PowerShell
                        && self.peek(1).is_some_and(|n| self.closes(n, false))
                    {
                        self.push_char('\'');
                        self.i += 2;
                        continue;
                    }
                    self.i += 1;
                    return Ok(());
                }
                Some(c) => {
                    self.push_char(c);
                    self.i += 1;
                }
            }
        }
    }

    fn double_quoted(&mut self) -> Result<(), OpaqueReason> {
        self.in_word = true;
        self.word_quoted = true;
        let d = self.dialect;
        loop {
            match self.peek(0) {
                None => return Err(OpaqueReason::UnterminatedQuote),
                Some(c) if self.closes(c, true) => {
                    if d == Dialect::PowerShell
                        && self.peek(1).is_some_and(|n| self.closes(n, true))
                    {
                        self.push_char('"');
                        self.i += 2;
                        continue;
                    }
                    self.i += 1;
                    return Ok(());
                }
                Some('\\') if d == Dialect::Posix => {
                    match self.peek(1) {
                        Some('\n') => {}
                        Some(next @ ('$' | '`' | '"' | '\\')) => self.push_escaped(next),
                        Some(next) => {
                            self.push_char('\\');
                            self.push_char(next);
                        }
                        None => return Err(OpaqueReason::UnterminatedQuote),
                    }
                    self.i += 2;
                }
                Some('`') if d != Dialect::Cmd => return Err(OpaqueReason::Backtick),
                Some('$') if d != Dialect::Cmd => self.dollar(true)?,
                Some('%') if d == Dialect::Cmd => self.percent()?,
                Some(c) => {
                    self.push_char(c);
                    self.i += 1;
                }
            }
        }
    }

    /// `$` in the POSIX and PowerShell dialects. POSIX: every expansion is opaque (bash expands
    /// `$null` to an empty string, so `$null-f` is `-f`); only a `$` that starts no expansion is
    /// literal. PowerShell: `$null`, `$true`, `$false`, `$LASTEXITCODE` and `$?` stay literal
    /// when they are a whole word (their value cannot be a flag or a path); every other
    /// expansion makes the command opaque.
    fn dollar(&mut self, in_double: bool) -> Result<(), OpaqueReason> {
        let ps = self.dialect == Dialect::PowerShell;
        match self.peek(1) {
            Some('(') => Err(OpaqueReason::CommandSubstitution),
            Some('{') => Err(OpaqueReason::Expansion),
            Some('\'' | '"') if !in_double => Err(OpaqueReason::SpecialQuote),
            Some(c) if c.is_ascii_digit() || matches!(c, '@' | '*' | '$' | '#' | '!' | '-') => {
                Err(OpaqueReason::Expansion)
            }
            Some('?') if !ps || !self.ends_word(self.i + 2, in_double) => {
                Err(OpaqueReason::Expansion)
            }
            Some('?') => {
                self.push_char('$');
                self.push_char('?');
                self.i += 2;
                Ok(())
            }
            Some(c) if is_name_start(c) => {
                if !ps {
                    return Err(OpaqueReason::Expansion);
                }
                let mut j = self.i + 1;
                let mut name = String::new();
                while let Some(&c) = self.chars.get(j) {
                    if !is_name_char(c) {
                        break;
                    }
                    name.push(c);
                    j += 1;
                }
                let harmless = ["null", "true", "false", "lastexitcode"]
                    .contains(&name.to_ascii_lowercase().as_str())
                    && self.ends_word(j, in_double);
                if !harmless {
                    return Err(OpaqueReason::Expansion);
                }
                self.push_char('$');
                for c in name.chars() {
                    self.push_char(c);
                }
                self.i = j;
                Ok(())
            }
            _ => {
                self.push_char('$');
                self.i += 1;
                Ok(())
            }
        }
    }

    /// Whether index `j` ends the word (or, inside double quotes, the quoted string).
    fn ends_word(&self, j: usize, in_double: bool) -> bool {
        match self.chars.get(j) {
            None => true,
            Some(&c) if in_double => self.closes(c, true),
            Some(&c) => c.is_whitespace() || ";|&)}".contains(c),
        }
    }

    /// `%NAME%` in the cmd dialect is an environment expansion.
    fn percent(&mut self) -> Result<(), OpaqueReason> {
        let mut j = self.i + 1;
        while let Some(&c) = self.chars.get(j) {
            if c == '%' {
                if j > self.i + 1 {
                    return Err(OpaqueReason::Expansion);
                }
                break;
            }
            if c.is_whitespace() || c == '"' {
                break;
            }
            j += 1;
        }
        self.push_char('%');
        self.i += 1;
        Ok(())
    }

    /// PowerShell splatting: a word that is exactly `@name`.
    fn at_sign(&mut self) -> Result<(), OpaqueReason> {
        let mut j = self.i + 1;
        while self.chars.get(j).is_some_and(|&c| is_name_char(c)) {
            j += 1;
        }
        let ends_word = match self.chars.get(j) {
            None => true,
            Some(&c) => c.is_whitespace() || ";|&()}<>".contains(c),
        };
        if j > self.i + 1 && ends_word {
            return Err(OpaqueReason::Expansion);
        }
        self.push_char('@');
        self.i += 1;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn argv(text: &str, d: Dialect) -> Vec<Vec<String>> {
        parse(text, d)
            .unwrap()
            .into_iter()
            .map(|s| s.argv)
            .collect()
    }

    #[test]
    fn classify_tokenize_posix_quotes_and_escapes() {
        assert_eq!(
            argv("a 'b c' \"d $ e\" f\\ g", Dialect::Posix),
            vec![vec!["a", "b c", "d $ e", "f g"]]
        );
        assert_eq!(
            parse("echo $?", Dialect::Posix),
            Err(OpaqueReason::Expansion)
        );
        assert_eq!(
            argv("echo $?", Dialect::PowerShell),
            vec![vec!["echo", "$?"]]
        );
        assert_eq!(argv("a && b || c; d | e & f\ng", Dialect::Posix).len(), 7);
        assert_eq!(
            split_segments("echo $(x)"),
            vec![Segment::Opaque("echo $(x)".into())]
        );
    }

    #[test]
    fn classify_tokenize_redirects() {
        let segs = parse("cmd 2>&1 > out.txt < in.txt 2>err", Dialect::Posix).unwrap();
        assert_eq!(segs[0].argv, vec!["cmd"]);
        assert_eq!(
            segs[0].redirects,
            vec![
                Redirect {
                    target: "out.txt".into(),
                    literal: "out.txt".into(),
                    write: true
                },
                Redirect {
                    target: "in.txt".into(),
                    literal: "in.txt".into(),
                    write: false
                },
                Redirect {
                    target: "err".into(),
                    literal: "err".into(),
                    write: true
                },
            ]
        );
        assert!(segs[0].stdin);
        assert_eq!(
            parse("echo >", Dialect::Posix),
            Err(OpaqueReason::Redirection)
        );
    }

    #[test]
    fn classify_tokenize_dialects() {
        assert_eq!(
            argv("C:\\x\\git.exe push", Dialect::PowerShell),
            vec![vec!["C:\\x\\git.exe", "push"]]
        );
        assert_eq!(
            argv("C:\\x\\git.exe push", Dialect::Posix),
            vec![vec!["C:xgit.exe", "push"]]
        );
        let posix = parse("C:\\x\\git.exe \"a\\$b\" \\-f", Dialect::Posix).unwrap();
        assert_eq!(posix[0].argv, vec!["C:xgit.exe", "a$b", "-f"]);
        assert_eq!(posix[0].literal, vec!["C:\\x\\git.exe", "a\\$b", "\\-f"]);
        assert_eq!(
            argv("echo 'a & b'", Dialect::Cmd),
            vec![vec!["echo", "'a"], vec!["b'"]]
        );
        assert_eq!(
            argv("git push ^-^-force;x", Dialect::Cmd),
            vec![vec!["git", "push", "--force", "x"]]
        );
        assert_eq!(
            parse("echo %PATH%", Dialect::Cmd),
            Err(OpaqueReason::Expansion)
        );
        assert_eq!(
            parse("git push @args", Dialect::PowerShell),
            Err(OpaqueReason::Expansion)
        );
        assert_eq!(
            argv("npm i @types/node", Dialect::PowerShell),
            vec![vec!["npm", "i", "@types/node"]]
        );
    }

    #[test]
    fn classify_tokenize_heredoc_body_is_skipped() {
        assert_eq!(
            argv("cat <<EOF > x\nrm -rf /\nEOF\nls", Dialect::Posix),
            vec![vec!["cat"], vec!["ls"]]
        );
    }
}
