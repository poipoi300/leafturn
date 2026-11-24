//! Tokens for the subset of C# that declarations and simple initialisers use.

use std::ops::Range;

use super::ScanError;

/// Lexical class of a [`Token`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TokenKind {
    /// Identifier or keyword, including a leading `@`.
    Ident,
    /// Numeric literal with its suffix.
    Number,
    /// String literal of any flavour, quotes and prefixes included.
    Str,
    /// Character literal, quotes included.
    Char,
    /// Operator or punctuation.
    Punct,
}

/// One token as a byte range of its source text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Token {
    /// Lexical class.
    pub kind: TokenKind,
    /// Byte range in [`Source::text`].
    pub span: Range<usize>,
}

/// A lexed C# file with inactive preprocessor branches removed.
#[derive(Debug)]
pub struct Source {
    /// Path relative to the reference checkout, with `/` separators.
    pub path: String,
    /// File contents without a byte-order mark.
    pub text: String,
    /// Tokens of the release build: `DEBUG` and every other symbol are undefined.
    pub tokens: Vec<Token>,
}

const OPERATORS: [&str; 10] = ["??=", "=>", "==", "!=", "<=", ">=", "??", "&&", "||", "::"];

impl Source {
    /// Lexes `text`, evaluating `#if` conditions with no symbols defined.
    pub fn parse(path: &str, text: &str) -> Result<Self, ScanError> {
        let text = text.strip_prefix('\u{feff}').unwrap_or(text).to_owned();
        let tokens = Lexer {
            path,
            text: &text,
            pos: 0,
            tokens: Vec::new(),
            branches: Vec::new(),
        }
        .run()?;
        Ok(Self {
            path: path.to_owned(),
            text,
            tokens,
        })
    }

    /// Source text of token `index`.
    pub fn text_of(&self, index: usize) -> &str {
        &self.text[self.tokens[index].span.clone()]
    }

    /// Whether token `index` exists and has exactly this text.
    pub fn is(&self, index: usize, text: &str) -> bool {
        self.tokens
            .get(index)
            .is_some_and(|token| &self.text[token.span.clone()] == text)
    }

    /// Whether token `index` exists and is an identifier.
    pub fn is_ident(&self, index: usize) -> bool {
        self.tokens
            .get(index)
            .is_some_and(|token| token.kind == TokenKind::Ident)
    }

    /// Source text covered by a non-empty token range, with whitespace runs collapsed.
    pub fn slice(&self, tokens: Range<usize>) -> String {
        if tokens.is_empty() {
            return String::new();
        }
        let raw =
            &self.text[self.tokens[tokens.start].span.start..self.tokens[tokens.end - 1].span.end];
        raw.split_whitespace().collect::<Vec<_>>().join(" ")
    }

    /// Value of a regular or verbatim string literal token; `None` for other tokens
    /// and for interpolated or raw strings.
    pub fn string_value(&self, index: usize) -> Option<String> {
        let token = self.tokens.get(index)?;
        if token.kind != TokenKind::Str {
            return None;
        }
        let raw = &self.text[token.span.clone()];
        if let Some(body) = raw.strip_prefix("@\"") {
            return Some(body.strip_suffix('"')?.replace("\"\"", "\""));
        }
        if raw.starts_with("\"\"\"") || !raw.starts_with('"') {
            return None;
        }
        unescape(&raw[1..raw.len() - 1])
    }

    /// Value of a regular interpolated string token (`$"..."`) whose every hole
    /// is `{nameof(Name)}`, which reads as the last identifier of its argument;
    /// `None` for any other token and for any other kind of hole.
    pub fn nameof_interpolation(&self, index: usize) -> Option<String> {
        let token = self.tokens.get(index)?;
        if token.kind != TokenKind::Str {
            return None;
        }
        let raw = &self.text[token.span.clone()];
        let body = raw.strip_prefix("$\"")?.strip_suffix('"')?;
        let mut value = String::new();
        let mut literal = String::new();
        let mut chars = body.chars().peekable();
        while let Some(c) = chars.next() {
            match c {
                '{' if chars.peek() == Some(&'{') => {
                    chars.next();
                    literal.push('{');
                }
                '}' if chars.peek() == Some(&'}') => {
                    chars.next();
                    literal.push('}');
                }
                '{' => {
                    value.push_str(&unescape(&std::mem::take(&mut literal))?);
                    let mut hole = String::new();
                    loop {
                        match chars.next()? {
                            '}' => break,
                            other => hole.push(other),
                        }
                    }
                    let argument = hole.trim().strip_prefix("nameof(")?.strip_suffix(')')?;
                    let name = argument.trim();
                    let identifier = |part: &str| {
                        !part.is_empty()
                            && !part.starts_with(|c: char| c.is_ascii_digit())
                            && part.chars().all(|c| c.is_alphanumeric() || c == '_')
                    };
                    if !name.split('.').all(identifier) {
                        return None;
                    }
                    let name = name.rsplit('.').next()?;
                    value.push_str(name);
                }
                '}' => return None,
                other => literal.push(other),
            }
        }
        value.push_str(&unescape(&literal)?);
        Some(value)
    }

    /// Index just past the bracket that closes the one at `open`, searching up to `end`.
    pub fn matching(&self, open: usize, end: usize) -> Result<usize, ScanError> {
        let (opener, closer) = match self.text_of(open) {
            "(" => ("(", ")"),
            "[" => ("[", "]"),
            "{" => ("{", "}"),
            "<" => ("<", ">"),
            other => return Err(self.error(open, &format!("`{other}` does not open a bracket"))),
        };
        let mut depth = 0usize;
        for index in open..end {
            if self.tokens[index].kind != TokenKind::Punct {
                continue;
            }
            let text = self.text_of(index);
            if text == opener {
                depth += 1;
            } else if text == closer {
                depth -= 1;
                if depth == 0 {
                    return Ok(index + 1);
                }
            }
        }
        Err(self.error(open, &format!("unclosed `{opener}`")))
    }

    /// Index of the first token at bracket depth zero in `range` whose text is in `stops`.
    pub fn find_at_depth_zero(&self, range: Range<usize>, stops: &[&str]) -> Option<usize> {
        let mut depth = 0usize;
        for index in range {
            if self.tokens[index].kind != TokenKind::Punct {
                continue;
            }
            let text = self.text_of(index);
            if depth == 0 && stops.contains(&text) {
                return Some(index);
            }
            match text {
                "(" | "[" | "{" => depth += 1,
                ")" | "]" | "}" => depth = depth.saturating_sub(1),
                _ => {}
            }
        }
        None
    }

    /// One-based line of token `index`, or of the end of the file.
    pub fn line_of(&self, index: usize) -> usize {
        let offset = self
            .tokens
            .get(index)
            .map_or(self.text.len(), |token| token.span.start);
        self.text[..offset].matches('\n').count() + 1
    }

    /// Error located at token `index`.
    pub fn error(&self, index: usize, message: &str) -> ScanError {
        ScanError::Syntax {
            path: self.path.clone(),
            line: self.line_of(index),
            message: message.to_owned(),
        }
    }
}

fn unescape(body: &str) -> Option<String> {
    let mut value = String::with_capacity(body.len());
    let mut chars = body.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            value.push(c);
            continue;
        }
        match chars.next()? {
            'n' => value.push('\n'),
            'r' => value.push('\r'),
            't' => value.push('\t'),
            '0' => value.push('\0'),
            'u' => {
                let code: String = chars.by_ref().take(4).collect();
                value.push(char::from_u32(u32::from_str_radix(&code, 16).ok()?)?);
            }
            escaped @ ('\\' | '"' | '\'') => value.push(escaped),
            _ => return None,
        }
    }
    Some(value)
}

struct Lexer<'a> {
    path: &'a str,
    text: &'a str,
    pos: usize,
    tokens: Vec<Token>,
    /// One entry per open `#if`: whether any branch of it has been taken yet.
    branches: Vec<bool>,
}

impl<'a> Lexer<'a> {
    fn run(mut self) -> Result<Vec<Token>, ScanError> {
        while let Some(c) = self.peek(0) {
            if c.is_whitespace() {
                self.pos += c.len_utf8();
            } else if self.rest().starts_with("//") {
                self.pos += self.line_len();
            } else if self.rest().starts_with("/*") {
                let end = self
                    .rest()
                    .find("*/")
                    .ok_or_else(|| self.error("unterminated comment"))?;
                self.pos += end + 2;
            } else if c == '#' {
                self.directive()?;
            } else {
                self.token(c)?;
            }
        }
        if !self.branches.is_empty() {
            return Err(self.error("unterminated #if"));
        }
        Ok(self.tokens)
    }

    fn rest(&self) -> &'a str {
        &self.text[self.pos..]
    }

    fn peek(&self, ahead: usize) -> Option<char> {
        self.rest().chars().nth(ahead)
    }

    fn line_len(&self) -> usize {
        self.rest().find('\n').unwrap_or(self.rest().len())
    }

    fn error(&self, message: &str) -> ScanError {
        ScanError::Syntax {
            path: self.path.to_owned(),
            line: self.text[..self.pos].matches('\n').count() + 1,
            message: message.to_owned(),
        }
    }

    fn push(&mut self, kind: TokenKind, len: usize) {
        self.tokens.push(Token {
            kind,
            span: self.pos..self.pos + len,
        });
        self.pos += len;
    }

    fn token(&mut self, c: char) -> Result<(), ScanError> {
        let rest = self.rest();
        let string_prefix = ["$@\"", "@$\"", "$\"", "@\"", "\""]
            .into_iter()
            .find(|prefix| rest.starts_with(prefix));
        if let Some(prefix) = string_prefix {
            let len = self.string_len(prefix)?;
            self.push(TokenKind::Str, len);
        } else if c == '\'' {
            let len = self.quoted_len(1, '\'', true, false)?;
            self.push(TokenKind::Char, len);
        } else if c.is_alphabetic() || c == '_' || c == '@' {
            let len = c.len_utf8() + ident_len(&rest[c.len_utf8()..]);
            self.push(TokenKind::Ident, len);
        } else if c.is_ascii_digit() {
            let mut len = 0;
            let mut chars = rest.char_indices().peekable();
            while let Some((index, d)) = chars.next() {
                let fraction =
                    d == '.' && chars.peek().is_some_and(|(_, next)| next.is_ascii_digit());
                if !(d.is_ascii_alphanumeric() || d == '_' || fraction) {
                    break;
                }
                len = index + 1;
            }
            self.push(TokenKind::Number, len);
        } else {
            let len = OPERATORS
                .into_iter()
                .find(|op| rest.starts_with(op))
                .map_or(c.len_utf8(), str::len);
            self.push(TokenKind::Punct, len);
        }
        Ok(())
    }

    fn string_len(&self, prefix: &str) -> Result<usize, ScanError> {
        let rest = self.rest();
        if prefix == "\"" && rest.starts_with("\"\"\"") {
            let quotes = rest.chars().take_while(|c| *c == '"').count();
            let close = "\"".repeat(quotes);
            let end = rest[quotes..]
                .find(&close)
                .ok_or_else(|| self.error("unterminated raw string"))?;
            return Ok(quotes + end + quotes);
        }
        self.quoted_len(
            prefix.len(),
            '"',
            !prefix.contains('@'),
            prefix.contains('$'),
        )
    }

    /// Length of a quoted literal whose opening delimiter ends at `start`.
    fn quoted_len(
        &self,
        start: usize,
        quote: char,
        escapes: bool,
        interpolated: bool,
    ) -> Result<usize, ScanError> {
        let rest = self.rest();
        let mut holes = 0usize;
        let mut chars = rest[start..].char_indices().peekable();
        while let Some((index, c)) = chars.next() {
            let next = chars.peek().map(|(_, next)| *next);
            if escapes && c == '\\' {
                chars.next();
            } else if interpolated && (c == '{' || c == '}') {
                if holes == 0 && next == Some(c) {
                    chars.next();
                } else if c == '{' {
                    holes += 1;
                } else {
                    holes = holes.saturating_sub(1);
                }
            } else if c == quote && holes > 0 {
                // A string nested in an interpolation hole runs to its own closing quote.
                while chars.next().is_some_and(|(_, inner)| inner != quote) {}
            } else if c == quote && !escapes && next == Some(quote) {
                chars.next();
            } else if c == quote {
                return Ok(start + index + 1);
            } else if c == '\n' && escapes {
                break;
            }
        }
        Err(self.error("unterminated literal"))
    }

    fn directive(&mut self) -> Result<(), ScanError> {
        let line = &self.rest()[..self.line_len()];
        let line = line.split("//").next().unwrap_or(line).trim();
        let (name, argument) = line[1..]
            .trim_start()
            .split_once(char::is_whitespace)
            .unwrap_or((&line[1..], ""));
        let name = name.trim();
        let active = match name {
            "if" => {
                let taken = self.condition(argument)?;
                self.branches.push(taken);
                taken
            }
            "elif" | "else" => {
                let taken = self.branches.last_mut().ok_or_else(|| ScanError::Syntax {
                    path: self.path.to_owned(),
                    line: self.text[..self.pos].matches('\n').count() + 1,
                    message: format!("#{name} without #if"),
                })?;
                let now =
                    !*taken && (name == "else" || evaluate(argument).is_some_and(|value| value));
                *taken |= now;
                now
            }
            "endif" => {
                self.branches
                    .pop()
                    .ok_or_else(|| self.error("#endif without #if"))?;
                true
            }
            _ => true,
        };
        self.pos += self.line_len();
        if !active {
            self.skip_inactive()?;
        }
        Ok(())
    }

    fn condition(&self, argument: &str) -> Result<bool, ScanError> {
        evaluate(argument)
            .ok_or_else(|| self.error(&format!("unsupported #if condition `{argument}`")))
    }

    /// Skips raw lines up to the directive that ends the inactive branch.
    fn skip_inactive(&mut self) -> Result<(), ScanError> {
        let mut nested = 0usize;
        while self.pos < self.text.len() {
            let line = self.rest()[..self.line_len()].trim_start();
            let name = line.strip_prefix('#').map(|rest| rest.trim_start());
            let is = |keyword: &str| name.is_some_and(|name| name.starts_with(keyword));
            if is("if") {
                nested += 1;
            } else if nested > 0 && is("endif") {
                nested -= 1;
            } else if nested == 0 && (is("endif") || is("else") || is("elif")) {
                return Ok(());
            }
            self.pos += self.line_len() + 1;
        }
        Err(ScanError::Syntax {
            path: self.path.to_owned(),
            line: self.text.matches('\n').count() + 1,
            message: "unterminated #if".to_owned(),
        })
    }
}

fn ident_len(text: &str) -> usize {
    text.char_indices()
        .find(|(_, c)| !(c.is_alphanumeric() || *c == '_'))
        .map_or(text.len(), |(index, _)| index)
}

/// Evaluates a preprocessor condition with every symbol undefined.
fn evaluate(condition: &str) -> Option<bool> {
    let any = condition.split("||").map(|term| {
        let all = term.split("&&").map(|factor| {
            let factor = factor.trim();
            let negations = factor.chars().take_while(|c| *c == '!').count();
            let symbol = factor[negations..].trim();
            let valid =
                !symbol.is_empty() && symbol.chars().all(|c| c.is_alphanumeric() || c == '_');
            valid.then_some((symbol == "true") ^ (negations % 2 == 1))
        });
        all.collect::<Option<Vec<_>>>()
            .map(|values| values.into_iter().all(|value| value))
    });
    any.collect::<Option<Vec<_>>>()
        .map(|values| values.into_iter().any(|value| value))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn texts(source: &Source) -> Vec<&str> {
        (0..source.tokens.len())
            .map(|index| source.text_of(index))
            .collect()
    }

    #[test]
    fn comments_and_byte_order_mark_produce_no_tokens() {
        let source = Source::parse("a.cs", "\u{feff}// x\nint /* y */ a = 0x1F; // z").unwrap();
        assert_eq!(texts(&source), ["int", "a", "=", "0x1F", ";"]);
    }

    #[test]
    fn debug_branches_are_dropped_and_release_branches_kept() {
        let text = "#if DEBUG\nbad \" unterminated\n#if X\n#endif\n#else\ngood\n#endif\n#if !DEBUG && true\nalso\n#endif\n#pragma warning disable X\n#if false\nno\n#elif !A\nyes\n#else\nno\n#endif";
        let source = Source::parse("a.cs", text).unwrap();
        assert_eq!(texts(&source), ["good", "also", "yes"]);
    }

    #[test]
    fn unbalanced_or_unsupported_directives_are_errors() {
        for text in [
            "#if A\nx",
            "#endif",
            "#else",
            "#if A == B\n#endif",
            "#if DEBUG\nx",
        ] {
            assert!(Source::parse("a.cs", text).is_err(), "{text}");
        }
    }

    #[test]
    fn string_flavours_lex_as_single_tokens_with_decoded_values() {
        let text = r#"a("x\"y\\", @"c:\d""e", $"{b["k"]}{{z}}", 'c', '\'', """raw "q" """)"#;
        let source = Source::parse("a.cs", text).unwrap();
        assert_eq!(source.tokens.len(), 14);
        assert_eq!(source.string_value(2).as_deref(), Some("x\"y\\"));
        assert_eq!(source.string_value(4).as_deref(), Some("c:\\d\"e"));
        assert_eq!(source.string_value(6), None);
        assert_eq!(source.string_value(8), None);
        assert_eq!(source.string_value(12), None);
        assert_eq!(
            Source::parse("a.cs", r#""\u0041\n\t\r\0""#)
                .unwrap()
                .string_value(0)
                .as_deref(),
            Some("A\n\t\r\0")
        );
        assert_eq!(
            Source::parse("a.cs", r#""\q""#).unwrap().string_value(0),
            None
        );
    }

    #[test]
    fn interpolated_names_resolve_only_when_every_hole_is_nameof() {
        let value = |text: &str| Source::parse("a.cs", text).unwrap().nameof_interpolation(0);
        assert_eq!(
            value(r#"$"{nameof(A)}, {nameof(B.C)}""#).as_deref(),
            Some("A, C")
        );
        assert_eq!(
            value(r#"$"nv.Config.X{{y}}\t""#).as_deref(),
            Some("nv.Config.X{y}\t")
        );
        for text in [
            r#"$"{other}""#,
            r#"$"{nameof(1x)}""#,
            r#"$"{nameof(a + b.C)}""#,
            r#"$"{nameof(A..B)}""#,
            r#"$"x}""#,
            r#"$"{nameof()}""#,
            r#"$"{nameof(A}""#,
            r#"$"\q""#,
            r#""{nameof(A)}""#,
            r#"@"x""#,
        ] {
            assert_eq!(value(text), None, "{text}");
        }
        assert_eq!(
            Source::parse("a.cs", "x").unwrap().nameof_interpolation(0),
            None
        );
    }

    #[test]
    fn unterminated_literals_and_comments_are_errors() {
        for text in ["\"abc", "\"abc\ndef\"", "/* x", "\"\"\"raw"] {
            assert!(Source::parse("a.cs", text).is_err(), "{text}");
        }
    }

    #[test]
    fn numbers_keep_fractions_but_not_member_access_or_ranges() {
        let source = Source::parse("a.cs", "1.5d 2.ToString() x[..3] 1_000").unwrap();
        assert_eq!(
            texts(&source),
            [
                "1.5d", "2", ".", "ToString", "(", ")", "x", "[", ".", ".", "3", "]", "1_000"
            ]
        );
    }

    #[test]
    fn compound_operators_are_single_tokens() {
        let source = Source::parse("a.cs", "a => b ?? c ??= d == e != f").unwrap();
        assert_eq!(
            texts(&source),
            ["a", "=>", "b", "??", "c", "??=", "d", "==", "e", "!=", "f"]
        );
    }

    #[test]
    fn brackets_match_and_depth_zero_search_skips_nested_groups() {
        let source = Source::parse("a.cs", "f(a, (b, c)) { x; } ; <T>").unwrap();
        assert_eq!(source.matching(1, source.tokens.len()).unwrap(), 10);
        assert_eq!(source.find_at_depth_zero(2..9, &[","]), Some(3));
        assert_eq!(
            source.find_at_depth_zero(0..source.tokens.len(), &[";"]),
            Some(14)
        );
        assert_eq!(source.find_at_depth_zero(0..3, &[";"]), None);
        assert_eq!(source.matching(15, source.tokens.len()).unwrap(), 18);
        assert!(source.matching(0, source.tokens.len()).is_err());
        assert!(source.matching(1, 5).is_err());
        assert_eq!(source.slice(1..5), "(a, (");
        assert_eq!(source.slice(1..1), "");
    }

    #[test]
    fn errors_name_the_file_and_line() {
        let source = Source::parse("dir/a.cs", "a\nb").unwrap();
        assert_eq!(source.error(1, "boom").to_string(), "dir/a.cs:2: boom");
        assert_eq!(source.line_of(9), 2);
    }
}
