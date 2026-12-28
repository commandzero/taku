//! JSON5 plus Console-style triple strings. Only rewrite tokens outside strings and comments.
use json5::{Error, Position};
use serde_json::Value;
use std::ops::Range;

pub(crate) fn decode(input: &str) -> Result<Value, Error> {
    let mut normalized = Normalized::default();
    let mut chars = input.char_indices();
    while let Some((start, first)) = chars.next() {
        match first {
            '"' if chars.as_str().starts_with("\"\"") => {
                let body = triple_string(input, &mut chars)
                    .ok_or_else(|| at(input, start, "unterminated triple string"))?;
                normalized.replace(input, start..chars.offset(), body)?;
            }
            '"' | '\'' => skip_quoted(&mut chars, first),
            '/' if chars.as_str().starts_with('/') => {
                chars.find(|&(_, c)| json5::char::is_json5_line_terminator(c));
            }
            '/' if chars.as_str().starts_with('*') => {
                chars.next();
                while chars.any(|(_, c)| c == '*') {
                    if chars.as_str().starts_with('/') {
                        chars.next();
                        break;
                    }
                }
            }
            '0'..='9' | '-' | '+' | '.' => {
                while chars.as_str().starts_with(|c: char| {
                    c.is_ascii_alphanumeric() || matches!(c, '.' | '+' | '-')
                }) {
                    chars.next();
                }
                input
                    .get(start..chars.offset())
                    .and_then(check_number)
                    .ok_or_else(|| at(input, start, "JSON number out of range"))?;
            }
            c if json5::char::is_json5_identifier_start(c) => {
                while chars.as_str().starts_with(json5::char::is_json5_identifier) {
                    chars.next();
                }
            }
            _ => {}
        }
    }
    normalized.finish(input)
}

fn at(input: &str, offset: usize, message: &str) -> Error {
    Error::custom_at(Position::from_offset(offset, input), message)
}

// The first opening quote was consumed by the outer scanner.
fn triple_string<'a>(input: &'a str, chars: &mut std::str::CharIndices<'a>) -> Option<&'a str> {
    chars.next()?;
    chars.next()?;
    let start = chars.offset();
    loop {
        chars.find(|&(_, c)| c == '"')?;
        if chars.as_str().starts_with("\"\"") {
            chars.next()?;
            chars.next()?;
            // Legacy writers placed up to two final YAML quotes next to the delimiter.
            for _ in 0..2 {
                if !chars.as_str().starts_with('"') {
                    break;
                }
                chars.next()?;
            }
            return input.get(start..chars.offset())?.strip_suffix("\"\"\"");
        }
    }
}

fn skip_quoted(chars: &mut std::str::CharIndices<'_>, quote: char) {
    while let Some((_, c)) = chars.next() {
        if c == quote {
            break;
        }
        if c == '\\' {
            chars.next();
        }
    }
}

// Check integer bounds even for tokens overwritten by duplicate keys.
fn check_number(token: &str) -> Option<()> {
    let unsigned = token.trim_start_matches(['+', '-']);
    let (digits, radix) = match unsigned
        .strip_prefix("0x")
        .or_else(|| unsigned.strip_prefix("0X"))
    {
        Some(hex) => (hex, 16),
        None => (unsigned, 10),
    };
    if !digits.is_empty() && digits.chars().all(|c| c.is_digit(radix)) {
        let magnitude = u64::from_str_radix(digits, radix).ok()?;
        if token.starts_with('-') && magnitude > i64::MIN.unsigned_abs() {
            return None;
        }
    }
    Some(())
}

#[derive(Default)]
struct Normalized {
    text: String,
    copied: usize,
    edits: Vec<(Range<usize>, usize)>,
}

impl Normalized {
    fn replace(&mut self, input: &str, span: Range<usize>, body: &str) -> Result<(), Error> {
        let prefix = input
            .get(self.copied..span.start)
            .ok_or_else(|| at(input, span.start, "invalid triple string boundary"))?;
        self.text.push_str(prefix);
        let begin = self.text.len();
        self.text.push_str(
            &serde_json::to_string(body)
                .map_err(|_| at(input, span.start, "cannot encode triple string"))?,
        );
        self.copied = span.end;
        self.edits.push((begin..self.text.len(), self.copied));
        Ok(())
    }

    fn finish(mut self, input: &str) -> Result<Value, Error> {
        if self.edits.is_empty() {
            return json5::from_str(input);
        }
        self.text.push_str(
            input
                .get(self.copied..)
                .ok_or_else(|| at(input, input.len(), "invalid triple string boundary"))?,
        );
        json5::from_str(&self.text).map_err(|error| {
            let Some(pos) = error.position() else {
                return error;
            };
            let offset = source_offset(&self.text, pos);
            let Some((range, end)) = self.edits.iter().rev().find(|(r, _)| r.end <= offset) else {
                return error;
            };
            let Some(original) = offset
                .checked_sub(range.end)
                .and_then(|n| end.checked_add(n))
            else {
                return error;
            };
            at(input, original, "invalid extended JSON")
        })
    }
}

fn source_offset(text: &str, pos: Position) -> usize {
    let mut chars = text.char_indices();
    for _ in 0..pos.line {
        let Some((_, terminator)) = chars.find(|&(_, c)| json5::char::is_json5_line_terminator(c))
        else {
            return text.len();
        };
        if terminator == '\r' && chars.as_str().starts_with('\n') {
            chars.next();
        }
    }
    chars
        .nth(pos.column)
        .map_or(text.len(), |(offset, _)| offset)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn compatibility_corpus() {
        for text in [
            "{key:'value',}",
            "{/* ignored */ n:+0xFF, /* ok */}",
            "{ключ: 'é',amount:.5, other:1., list:[true,],}",
            "{negative:-0x8000000000000000,max:0xffffffffffffffff}",
            "{n:42e-2, huge:1e50, identifier123456789012345678901:0}",
        ] {
            let pinned: Value = json5::from_str(text).unwrap();
            assert_eq!(decode(text).unwrap(), pinned);
            assert!(serde_json::from_str::<Value>(text).is_err());
        }
        for bad in [
            "/* unterminated",
            "{value: -0x8000000000000001}",
            "{value: +18446744073709551616}",
            "{value: 18446744073709551616, value: 0}",
        ] {
            assert!(decode(bad).is_err());
        }
    }

    #[test]
    fn reports_original_positions_after_multiple_triple_strings() {
        let text = "{a:\"\"\"é\r\n雪\"\"\",\r\nb:\"\"\"tail\"\"\", c:}";
        let error = decode(text).unwrap_err();
        let invalid = text.find('}').unwrap();
        assert_eq!(error.position(), Some(Position::from_offset(invalid, text)));
    }

    #[test]
    fn preserves_script_data_and_ignores_comment_delimiters() {
        let text = r##"{/* """ */ url:'https://example', // """
           code:"""# yaml
  // text \n "hi" /* */""", key: 'it\'s', hex:0xff,}"##;
        let value = decode(text).unwrap();
        assert_eq!(value["code"], "# yaml\n  // text \\n \"hi\" /* */");
        assert_eq!(value["url"], "https://example");
        assert_eq!(value["hex"], 255);
        assert!(decode("{ unclosed: \"\"\"").is_err());
        assert_eq!(
            decode("{a:\"\"\"x\ny\"\"\",\nb:}")
                .unwrap_err()
                .position()
                .unwrap()
                .line,
            2
        );
    }
}
