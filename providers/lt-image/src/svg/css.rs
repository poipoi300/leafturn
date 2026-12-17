//! What simplecss 0.2.2 builds from a style sheet, counted before it runs.
//!
//! `StyleSheet::parse_more` gives every selector of a list its own copy of
//! the list's declarations, so a list of many selectors over many
//! declarations multiplies: kilobytes of CSS can ask for gigabytes. Its
//! selector tokenizer recurses once per comment written between selector
//! parts, and matching recurses once per compound selector, trying every
//! ancestor at each descendant combinator. usvg parses and matches each
//! `<style>` with it, and so does the survey.
//!
//! [`count`] walks a sheet statement by statement as `parse_more` does,
//! byte for byte, and counts what parsing would build without building it,
//! refusing selectors that would nest the tokenizer or matching too deep.
//! The survey counts matching work as it matches.
//!
//! Every error simplecss meets carries its row and column, which it finds
//! by scanning the text from its start, so text that errs at every value
//! makes it quadratic: a declaration of 16,000 unitless numbers, each of
//! which tries a unit and fails, took seconds. The walk counts the bytes
//! those scans read ([`Sheet::scanned`], [`declarations_scanned`]).

use lt_format_api::{Limit, ProviderError};

/// The most compound selectors one selector may hold, and the deepest the
/// tokenizer may recurse: both stay far inside the renderer's stack.
pub(super) const MAX_NESTING: u64 = 1024;

/// What parsing a style sheet builds.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Sheet {
    /// Rules, one per selector of a list, kept or dropped.
    pub rules: u64,
    /// Compound selectors and the tests they hold, over every rule.
    pub parts: u64,
    /// Declarations, counting each rule's own copy and the list's original.
    pub declarations: u64,
    /// Bytes simplecss scans to place the errors it meets.
    pub scanned: u64,
    /// Rules parsing keeps, those with declarations.
    #[cfg(test)]
    pub kept: u64,
    /// Declarations in the rules parsing keeps.
    #[cfg(test)]
    pub copies: u64,
}

impl Sheet {
    /// Bytes a rule holds: its entry, its selector's first allocation and
    /// its place in the specificity sort; 303 measured with one declaration.
    const RULE_BYTES: u64 = 512;
    /// Bytes a compound selector or test holds, growth included; 63
    /// measured per compound.
    const PART_BYTES: u64 = 192;
    /// Bytes a declaration holds in a rule's copy of the list.
    const DECLARATION_BYTES: u64 = 48;

    /// Bytes the parsed sheet holds.
    pub(super) fn bytes(self) -> u64 {
        self.rules
            .saturating_mul(Self::RULE_BYTES)
            .saturating_add(self.parts.saturating_mul(Self::PART_BYTES))
            .saturating_add(self.declarations.saturating_mul(Self::DECLARATION_BYTES))
    }
}

/// Counts what `StyleSheet::parse_more(text)` builds.
///
/// # Errors
///
/// [`Limit::Memory`] for a selector of more than [`MAX_NESTING`] compound
/// selectors, or one whose comments would nest the tokenizer deeper.
pub(super) fn count(text: &str, sheet: &mut Sheet) -> Result<(), ProviderError> {
    let mut stream = Stream::new(text);
    let counted = statements(&mut stream, sheet);
    sheet.scanned = sheet.scanned.saturating_add(stream.scanned);
    counted
}

fn statements(stream: &mut Stream, sheet: &mut Sheet) -> Result<(), ProviderError> {
    if stream.skip_spaces_and_comments().is_err() {
        return Ok(());
    }
    while !stream.at_end() {
        if stream.skip_spaces_and_comments().is_err() {
            break;
        }
        statement(stream, sheet)?;
    }
    Ok(())
}

/// The bytes simplecss's `DeclarationTokenizer` scans to place the errors
/// it meets in a `style` attribute: it reads declarations until one fails.
pub(super) fn declarations_scanned(text: &str) -> u64 {
    let mut stream = Stream::new(text);
    loop {
        let _ = stream.skip_spaces_and_comments();
        if stream.at_end() || declaration(&mut stream).is_err() {
            return stream.scanned;
        }
    }
}

fn too_deep() -> ProviderError {
    ProviderError::LimitExceeded(Limit::Memory)
}

/// `consume_statement`; a statement that fails stops where it failed.
fn statement(s: &mut Stream, sheet: &mut Sheet) -> Result<(), ProviderError> {
    if s.curr() == Ok(b'@') {
        s.advance(1);
        let _ = at_rule(s);
        Ok(())
    } else {
        rule_set(s, sheet)
    }
}

/// `consume_at_rule`: skipped whole.
fn at_rule(s: &mut Stream) -> Result<(), ()> {
    s.consume_ident()?;
    s.skip_bytes(|byte| byte != b';' && byte != b'{');
    match s.curr()? {
        b';' => s.advance(1),
        b'{' => {
            s.try_consume_byte(b'{');
            until_block_end(s);
        }
        _ => {}
    }
    Ok(())
}

/// `consume_rule_set`: a rule per selector, each with its own copy of the
/// declarations.
fn rule_set(s: &mut Stream, sheet: &mut Sheet) -> Result<(), ProviderError> {
    let mut selectors = Vec::new();
    let listed = (|| -> Result<Result<(), ()>, ProviderError> {
        loop {
            let Ok(byte) = s.curr() else {
                return Ok(Err(()));
            };
            if byte != b',' && !selectors.is_empty() {
                return Ok(Ok(()));
            }
            if byte == b',' {
                s.advance(1);
            }
            let (parsed, offset) = selector(s.tail(), &mut s.scanned)?;
            s.advance(offset);
            s.skip_spaces();
            if let Some(parsed) = parsed {
                selectors.push(parsed);
            }
            match s.curr() {
                Ok(b'{') => return Ok(Ok(())),
                Ok(b',') => {}
                Ok(_) => {
                    s.skip_bytes(|byte| byte != b'{');
                    return Ok(Ok(()));
                }
                Err(()) => return Ok(Err(())),
            }
        }
    })()?;
    let count = selectors.len() as u64;
    sheet.rules = sheet.rules.saturating_add(count);
    sheet.parts = sheet.parts.saturating_add(selectors.iter().sum::<u64>());
    if listed.is_err() {
        // The rules stay, without declarations, until parsing drops them.
        return Ok(());
    }
    s.try_consume_byte(b'{');
    let declarations = declarations(s);
    sheet.declarations = sheet
        .declarations
        .saturating_add(count.saturating_add(1).saturating_mul(declarations));
    #[cfg(test)]
    if declarations > 0 {
        sheet.kept += count;
        sheet.copies += count * declarations;
    }
    s.try_consume_byte(b'}');
    Ok(())
}

/// `consume_until_block_end`: braces counted, strings not.
fn until_block_end(s: &mut Stream) {
    let mut braces = 0u64;
    while let Ok(byte) = s.curr() {
        match byte {
            b'{' => braces += 1,
            b'}' if braces == 0 => break,
            b'}' => braces -= 1,
            _ => {}
        }
        s.advance(1);
    }
    s.try_consume_byte(b'}');
}

/// `consume_declarations`: how many it keeps.
fn declarations(s: &mut Stream) -> u64 {
    let mut count = 0u64;
    while !s.at_end() && s.curr() != Ok(b'}') {
        if declaration(s).is_ok() {
            count += 1;
        } else {
            until_block_end(s);
            break;
        }
    }
    count
}

/// `consume_declaration`.
fn declaration(s: &mut Stream) -> Result<(), ()> {
    s.skip_spaces_and_comments()?;
    if s.curr() == Ok(b'*') {
        s.advance(1);
    }
    s.consume_ident()?;
    s.skip_spaces_and_comments()?;
    s.consume_byte(b':')?;
    s.skip_spaces_and_comments()?;
    let start = s.pos;
    let mut end = s.pos;
    while term(s).is_ok() {
        end = s.pos;
        s.skip_spaces_and_comments()?;
    }
    let empty = s.text[start..end].trim().is_empty();
    s.skip_spaces_and_comments()?;
    if s.curr() == Ok(b'!') {
        s.advance(1);
        s.skip_spaces_and_comments()?;
        if s.tail().starts_with("important") {
            s.advance(9);
        }
    }
    s.skip_spaces_and_comments()?;
    while s.curr() == Ok(b';') {
        s.advance(1);
        s.skip_spaces_and_comments()?;
    }
    s.skip_spaces_and_comments()?;
    if empty {
        s.failed(start);
        return Err(());
    }
    Ok(())
}

/// `consume_term`.
fn term(s: &mut Stream) -> Result<(), ()> {
    let digits = |s: &mut Stream| s.skip_bytes(|byte| byte.is_ascii_digit());
    match s.curr()? {
        b'#' => {
            s.advance(1);
            if s.consume_ident().is_err() {
                s.skip_bytes(|byte| byte.is_ascii_hexdigit());
            }
        }
        b'+' | b'-' | b'0'..=b'9' | b'.' => {
            s.advance(1);
            digits(s);
            if s.curr() == Ok(b'.') {
                s.advance(1);
                digits(s);
            }
            if s.curr() == Ok(b'%') {
                s.advance(1);
            } else {
                let _ = s.consume_ident();
            }
        }
        b'\'' | b'"' => s.consume_string()?,
        b',' => s.advance(1),
        _ => {
            s.consume_ident()?;
            if s.curr() == Ok(b'(') {
                s.skip_bytes(|byte| byte != b')');
                s.consume_byte(b')')?;
            }
        }
    }
    Ok(())
}

/// A token of `SelectorTokenizer`, as far as parsing tells them apart.
enum Token {
    /// `*` or a type: a new compound selector.
    Compound,
    /// A class, id, attribute or `:lang()` test.
    Test,
    /// A pseudo-class, which parsing accepts only from a short list.
    Pseudo(bool),
    Combinator,
}

/// `selector::parse`: the parts of the parsed selector, if any, and the
/// bytes consumed. Adds the bytes it scans to place errors to `scanned`.
fn selector(text: &str, scanned: &mut u64) -> Result<(Option<u64>, usize), ProviderError> {
    let mut tokens = Tokenizer {
        s: Stream::new(text),
        after_combinator: true,
        finished: false,
    };
    let parsed = parse_selector(&mut tokens);
    *scanned = scanned.saturating_add(tokens.s.scanned);
    parsed
}

fn parse_selector(tokens: &mut Tokenizer) -> Result<(Option<u64>, usize), ProviderError> {
    let mut compounds = 0u64;
    let mut tests = 0u64;
    let mut combined = false;
    let mut first_combined = false;
    while let Some(token) = tokens.next()? {
        let Ok(token) = token else {
            return Ok((None, tokens.s.pos));
        };
        match token {
            Token::Compound => {
                first_combined |= compounds == 0 && combined;
                compounds += 1;
                combined = false;
            }
            Token::Pseudo(false) => return Ok((None, tokens.s.pos)),
            Token::Test | Token::Pseudo(true) => {
                tests += 1;
                // A test after a combinator, or first, starts a compound.
                if combined || compounds == 0 {
                    first_combined |= compounds == 0 && combined;
                    compounds += 1;
                    combined = false;
                }
            }
            Token::Combinator => combined = true,
        }
        if compounds > MAX_NESTING {
            return Err(too_deep());
        }
    }
    let parts = (compounds > 0 && !first_combined).then_some(compounds + tests);
    Ok((parts, tokens.s.pos))
}

/// `SelectorTokenizer`, its recursion unrolled and counted.
struct Tokenizer<'a> {
    s: Stream<'a>,
    after_combinator: bool,
    finished: bool,
}

impl Tokenizer<'_> {
    /// The next token: `Ok(None)` at the end, `Ok(Some(Err(())))` where the
    /// tokenizer reports an error.
    fn next(&mut self) -> Result<Option<Result<Token, ()>>, ProviderError> {
        let mut depth = 0u64;
        loop {
            depth += 1;
            if depth > MAX_NESTING {
                return Err(too_deep());
            }
            match self.step() {
                Step::Again => {}
                Step::Done(token) => return Ok(token),
            }
        }
    }

    fn fail(&mut self) -> Step {
        self.finished = true;
        Step::Done(Some(Err(())))
    }

    /// One call of `SelectorTokenizer::next`, up to where it calls itself.
    fn step(&mut self) -> Step {
        if self.finished || self.s.at_end() {
            if self.after_combinator {
                self.after_combinator = false;
                return Step::Done(Some(Err(())));
            }
            return Step::Done(None);
        }
        let s = &mut self.s;
        match s.text.as_bytes()[s.pos] {
            b'*' => {
                if !self.after_combinator {
                    return self.fail();
                }
                self.after_combinator = false;
                s.advance(1);
                Step::Done(Some(Ok(Token::Compound)))
            }
            b'#' | b'.' => {
                self.after_combinator = false;
                s.advance(1);
                if s.consume_ident().is_err() {
                    return self.fail();
                }
                Step::Done(Some(Ok(Token::Test)))
            }
            b'[' => {
                self.after_combinator = false;
                s.advance(1);
                if attribute(s).is_err() {
                    return self.fail();
                }
                Step::Done(Some(Ok(Token::Test)))
            }
            b':' => {
                self.after_combinator = false;
                s.advance(1);
                let start = s.pos;
                if s.consume_ident().is_err() {
                    return self.fail();
                }
                if &s.text[start..s.pos] != "lang" {
                    let supported = matches!(
                        &s.text[start..s.pos],
                        "first-child" | "link" | "visited" | "hover" | "active" | "focus"
                    );
                    return Step::Done(Some(Ok(Token::Pseudo(supported))));
                }
                if lang(s).is_err() {
                    return self.fail();
                }
                Step::Done(Some(Ok(Token::Test)))
            }
            b'>' | b'+' => {
                if self.after_combinator {
                    self.after_combinator = false;
                    return self.fail();
                }
                s.advance(1);
                self.after_combinator = true;
                Step::Done(Some(Ok(Token::Combinator)))
            }
            b' ' | b'\t' | b'\n' | b'\r' | b'\x0C' => {
                s.skip_spaces();
                if self.after_combinator {
                    return Step::Again;
                }
                while s.curr() == Ok(b'/') {
                    if s.skip_comment().is_err() {
                        return self.fail();
                    }
                    s.skip_spaces();
                }
                match s.curr() {
                    Ok(b'>' | b'+' | b',' | b'{') | Err(()) => Step::Again,
                    Ok(_) => {
                        self.after_combinator = true;
                        Step::Done(Some(Ok(Token::Combinator)))
                    }
                }
            }
            b'/' => {
                if s.next_byte() == Ok(b'*') {
                    if s.skip_comment().is_err() {
                        return self.fail();
                    }
                } else {
                    self.finished = true;
                }
                Step::Again
            }
            b',' | b'{' => {
                self.finished = true;
                Step::Again
            }
            _ => {
                if s.consume_ident().is_err() || !self.after_combinator {
                    return self.fail();
                }
                self.after_combinator = false;
                Step::Done(Some(Ok(Token::Compound)))
            }
        }
    }
}

/// Where a [`Tokenizer::step`] leaves the tokenizer.
enum Step {
    /// It calls itself again.
    Again,
    Done(Option<Result<Token, ()>>),
}

/// An attribute test after its `[`.
fn attribute(s: &mut Stream) -> Result<(), ()> {
    s.consume_ident()?;
    match s.curr()? {
        b']' => {}
        b'=' => {
            s.advance(1);
            s.consume_string()?;
        }
        b'~' | b'|' => {
            s.advance(1);
            s.consume_byte(b'=')?;
            s.consume_string()?;
        }
        _ => return Err(()),
    }
    s.consume_byte(b']')
}

/// The argument of `:lang`.
fn lang(s: &mut Stream) -> Result<(), ()> {
    s.consume_byte(b'(')?;
    let start = s.pos;
    s.skip_bytes(|byte| byte != b')');
    let empty = s.text[start..s.pos].trim().is_empty();
    s.consume_byte(b')')?;
    if empty { Err(()) } else { Ok(()) }
}

/// simplecss's `Stream`, over bytes; it stops only on ASCII bytes, so its
/// position stays on a character boundary.
struct Stream<'a> {
    text: &'a str,
    pos: usize,
    /// Bytes simplecss scans to place the errors met so far.
    scanned: u64,
}

impl<'a> Stream<'a> {
    const fn new(text: &'a str) -> Self {
        Self {
            text,
            pos: 0,
            scanned: 0,
        }
    }

    /// Counts the error simplecss places at `at`: it counts the lines
    /// before `at` and walks back to the line's start, at most twice `at`
    /// bytes.
    fn failed(&mut self, at: usize) {
        self.scanned = self.scanned.saturating_add(2 * at as u64);
    }

    fn at_end(&self) -> bool {
        self.pos >= self.text.len()
    }

    fn curr(&self) -> Result<u8, ()> {
        self.text.as_bytes().get(self.pos).copied().ok_or(())
    }

    fn next_byte(&self) -> Result<u8, ()> {
        self.text.as_bytes().get(self.pos + 1).copied().ok_or(())
    }

    fn tail(&self) -> &'a str {
        &self.text[self.pos..]
    }

    fn advance(&mut self, count: usize) {
        self.pos += count;
    }

    fn consume_byte(&mut self, byte: u8) -> Result<(), ()> {
        if self.curr()? != byte {
            self.failed(self.pos);
            return Err(());
        }
        self.advance(1);
        Ok(())
    }

    fn try_consume_byte(&mut self, byte: u8) {
        if self.curr() == Ok(byte) {
            self.advance(1);
        }
    }

    fn skip_bytes(&mut self, keep: impl Fn(u8) -> bool) {
        while self.curr().is_ok_and(&keep) {
            self.advance(1);
        }
    }

    fn skip_spaces(&mut self) {
        self.skip_bytes(|byte| matches!(byte, b' ' | b'\t' | b'\n' | b'\r' | b'\x0C'));
    }

    fn skip_spaces_and_comments(&mut self) -> Result<(), ()> {
        self.skip_spaces();
        while self.curr() == Ok(b'/') && self.next_byte() == Ok(b'*') {
            self.skip_comment()?;
            self.skip_spaces();
        }
        Ok(())
    }

    fn skip_comment(&mut self) -> Result<(), ()> {
        let start = self.pos;
        let skipped = self.skip_comment_body();
        if skipped.is_err() {
            self.failed(start);
        }
        skipped
    }

    fn skip_comment_body(&mut self) -> Result<(), ()> {
        self.consume_byte(b'/')?;
        self.consume_byte(b'*')?;
        while !self.at_end() {
            if self.curr() == Ok(b'*') && self.next_byte() == Ok(b'/') {
                break;
            }
            self.advance(1);
        }
        self.consume_byte(b'*')?;
        self.consume_byte(b'/')
    }

    fn consume_ident(&mut self) -> Result<(), ()> {
        let start = self.pos;
        if self.curr() == Ok(b'-') {
            self.advance(1);
        }
        let mut chars = self.tail().chars();
        if let Some(first) = chars.next() {
            if !name_start(first) {
                self.failed(start);
                return Err(());
            }
            self.advance(first.len_utf8());
        }
        for next in chars {
            if !name_char(next) {
                break;
            }
            self.advance(next.len_utf8());
        }
        if start == self.pos {
            self.failed(start);
            return Err(());
        }
        Ok(())
    }

    fn consume_string(&mut self) -> Result<(), ()> {
        let quote = self.curr()?;
        if quote != b'\'' && quote != b'"' {
            return self.consume_ident();
        }
        let mut previous = quote;
        self.advance(1);
        while let Ok(byte) = self.curr() {
            if byte == quote && previous != b'\\' {
                break;
            }
            previous = byte;
            self.advance(1);
        }
        self.consume_byte(quote)
    }
}

/// simplecss's `is_name_start`, its non-ASCII test included.
fn name_start(c: char) -> bool {
    c == '_' || c.is_ascii_alphabetic() || u32::from(c) > 237
}

/// simplecss's `is_name_char`.
fn name_char(c: char) -> bool {
    name_start(c) || c.is_ascii_digit() || c == '-'
}

#[cfg(test)]
mod tests;
