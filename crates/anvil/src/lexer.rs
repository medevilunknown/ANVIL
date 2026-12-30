//! Convert source text to tokens with spans.

use crate::source::{Diagnostic, Span};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Kind {
    Name(String),
    /// At most 2^63. The parser accepts 2^63 only directly after a minus sign.
    Int(u64),
    /// A number with a fraction, as the bits of an f64.
    Float(u64),
    Str(String),
    /// A keyword or punctuation, identified by its spelling.
    Fixed(&'static str),
    End,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Token {
    pub kind: Kind,
    pub span: Span,
}

pub const KEYWORDS: [&str; 17] = [
    "fn", "let", "mut", "print", "if", "else", "while", "return", "true", "false", "struct", "new", "move", "import",
    "pub", "enum", "match",
];
/// Two-character symbols first, so the longest spelling wins.
const SYMBOLS: [&str; 26] = [
    "->", "==", "!=", "<=", ">=", "&&", "||", "-", "+", "*", "/", "%", "<", ">", "!", "=", "(", ")",
    "{", "}", "[", "]", ",", ":", ".", "@",
];

/// The tokens from an offset to the end of the text.
pub fn tokenize(text: &str, from: usize) -> Result<Vec<Token>, Box<Diagnostic>> {
    let bytes = text.as_bytes();
    let mut tokens = Vec::new();
    let mut at = from;
    while at < bytes.len() {
        let start = at;
        let kind = match bytes[at] {
            b' ' | b'\t' | b'\r' | b'\n' => {
                at += 1;
                continue;
            }
            b'/' if bytes.get(at + 1) == Some(&b'/') => {
                at = text[at..].find('\n').map_or(bytes.len(), |n| at + n);
                continue;
            }
            b'A'..=b'Z' | b'a'..=b'z' | b'_' => {
                let word = word(text, &mut at);
                match KEYWORDS.iter().find(|&&k| k == word) {
                    Some(keyword) => Kind::Fixed(keyword),
                    None => Kind::Name(word.to_string()),
                }
            }
            b'0'..=b'9' => {
                word(text, &mut at);
                let digit = |at: usize| bytes.get(at).is_some_and(u8::is_ascii_digit);
                if bytes.get(at) == Some(&b'.') && digit(at + 1) {
                    at += 1;
                    word(text, &mut at);
                    if matches!(bytes[at - 1], b'e' | b'E') && matches!(bytes.get(at), Some(b'+' | b'-')) && digit(at + 1) {
                        at += 1;
                        word(text, &mut at);
                    }
                    Kind::Float(fraction(&text[start..at], Span::new(start, at))?)
                } else {
                    Kind::Int(integer(&text[start..at], Span::new(start, at))?)
                }
            }
            b'"' => Kind::Str(string(text, &mut at)?),
            _ => match SYMBOLS.iter().find(|s| text[at..].starts_with(**s)) {
                Some(symbol) => {
                    at += symbol.len();
                    Kind::Fixed(symbol)
                }
                None => {
                    let width = text[at..].chars().next().map_or(0, char::len_utf8);
                    let span = Span::new(at, at + width);
                    let message = match bytes[at] {
                        b';' => "Mend has no semicolons, remove it",
                        _ => "unexpected character",
                    };
                    return Err(Diagnostic::new("E0001", span, message));
                }
            },
        };
        tokens.push(Token { kind, span: Span::new(start, at) });
    }
    tokens.push(Token { kind: Kind::End, span: Span::new(at, at) });
    Ok(tokens)
}

fn word<'a>(text: &'a str, at: &mut usize) -> &'a str {
    let start = *at;
    let rest = &text.as_bytes()[start..];
    *at += rest.iter().take_while(|b| b.is_ascii_alphanumeric() || **b == b'_').count();
    &text[start..*at]
}

fn integer(word: &str, span: Span) -> Result<u64, Box<Diagnostic>> {
    let fail = |message: &str| Err(Diagnostic::new("E0003", span, message));
    if !word.bytes().all(|b| b.is_ascii_digit()) {
        return fail("invalid integer literal");
    }
    if word.len() > 1 && word.starts_with('0') {
        return fail("integer literal has a leading zero");
    }
    match word.parse::<u64>() {
        Ok(value) if value <= 1 << 63 => Ok(value),
        _ => fail("integer literal does not fit in i64"),
    }
}

fn fraction(word: &str, span: Span) -> Result<u64, Box<Diagnostic>> {
    let fail = |message: &str| Err(Diagnostic::new("E0003", span, message));
    let digits = |text: &str| !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit());
    let (whole, rest) = word.split_once('.').expect("the caller found a point");
    let (part, power) = rest.split_once(['e', 'E']).unwrap_or((rest, "0"));
    let power = power.strip_prefix(['+', '-']).unwrap_or(power);
    let zeros = whole.len() > 1 && whole.starts_with('0');
    if zeros || !digits(whole) || !digits(part) || !digits(power) {
        return fail("invalid number literal, write it like 0.5 or 1.5e-7");
    }
    match word.parse::<f64>() {
        Ok(value) if value.is_finite() => Ok(value.to_bits()),
        _ => fail("number literal does not fit in f64"),
    }
}

fn string(text: &str, at: &mut usize) -> Result<String, Box<Diagnostic>> {
    let bytes = text.as_bytes();
    let open = *at;
    let mut out = String::new();
    let mut here = open + 1;
    let fail = |start: usize, end: usize, message: &str| {
        // Clamp to the text, and never split a character.
        let mut end = end.min(text.len());
        while !text.is_char_boundary(end) {
            end += 1;
        }
        Err(Diagnostic::new("E0002", Span::new(start, end), message))
    };
    loop {
        let run = bytes[here..].iter().take_while(|&&b| b != b'"' && b != b'\\' && b >= 0x20).count();
        out.push_str(&text[here..here + run]);
        here += run;
        match bytes.get(here) {
            None | Some(b'\n') => return fail(open, open + 1, "unterminated string literal"),
            Some(b'"') => {
                *at = here + 1;
                return Ok(out);
            }
            Some(b'\\') => {}
            Some(_) => {
                return fail(here, here + 1, "control character in string literal, use an escape")
            }
        }
        let simple = match bytes.get(here + 1) {
            Some(&c @ (b'"' | b'\\' | b'/')) => char::from(c),
            Some(b'b') => '\u{8}',
            Some(b'f') => '\u{c}',
            Some(b'n') => '\n',
            Some(b'r') => '\r',
            Some(b't') => '\t',
            Some(b'u') => {
                let begin = here;
                let Some(mut code) = unit(bytes, here) else {
                    return fail(begin, begin + 2, "expected four hexadecimal digits after \\u");
                };
                here += 6;
                if (0xD800..0xDC00).contains(&code) && text[here..].starts_with("\\u") {
                    let Some(low) = unit(bytes, here) else {
                        return fail(here, here + 2, "expected four hexadecimal digits after \\u");
                    };
                    if (0xDC00..0xE000).contains(&low) {
                        code = 0x10000 + ((code - 0xD800) << 10) + low - 0xDC00;
                        here += 6;
                    }
                }
                match char::from_u32(code) {
                    Some(c) => out.push(c),
                    None => return fail(begin, begin + 6, "unpaired surrogate escape"),
                }
                continue;
            }
            _ => return fail(here, here + 1, "unknown escape sequence"),
        };
        out.push(simple);
        here += 2;
    }
}

/// The value of a \uXXXX escape starting at a backslash.
fn unit(bytes: &[u8], at: usize) -> Option<u32> {
    let digits = bytes.get(at + 2..at + 6)?;
    digits.iter().try_fold(0, |value, &b| Some(value * 16 + char::from(b).to_digit(16)?))
}
