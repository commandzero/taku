//! JSON5 plus Console-style triple strings. Only rewrite tokens outside strings and comments.
use json5::{Error, Position};
use serde_json::Value;
use std::ops::Range;

pub(crate) fn decode(input: &str) -> Result<Value, Error> {
    let mut normalized = Normalized::default();
    let mut cursor = 0;
    while cursor < input.len() {
        let rest = &input[cursor..];
        if let Some(body) = rest.strip_prefix("\"\"\"") {
            let end = body
                .find("\"\"\"")
                .ok_or_else(|| at(input, cursor, "unterminated triple string"))?;
            // Legacy writers placed up to two final YAML quotes next to the delimiter.
            let trailing = body[end + 3..]
                .bytes()
                .take(2)
                .take_while(|&b| b == b'"')
                .count();
            let end = end + trailing;
            normalized.replace(input, cursor, &body[..end]);
            cursor += end + 6;
        } else {
            cursor += token_length(input, cursor)?;
        }
    }
    normalized.finish(input)
}

fn at(input: &str, offset: usize, message: &str) -> Error {
    Error::custom_at(Position::from_offset(offset, input), message)
}

fn token_length(input: &str, offset: usize) -> Result<usize, Error> {
    let s = &input[offset..];
    let n = match s.as_bytes()[0] {
        b'/' if s.starts_with("//") => s
            .find(json5::char::is_json5_line_terminator)
            .unwrap_or(s.len()),
        b'/' if s.starts_with("/*") => s[2..].find("*/").map_or(s.len(), |i| i + 4),
        b'"' | b'\'' => quoted_length(s),
        b'0'..=b'9' | b'-' | b'+' | b'.' => {
            number_length(s).ok_or_else(|| at(input, offset, "JSON number out of range"))?
        }
        _ if s.starts_with(json5::char::is_json5_identifier_start) => s
            .find(|c| !json5::char::is_json5_identifier(c))
            .unwrap_or(s.len()),
        _ => s.chars().next().unwrap().len_utf8(),
    };
    Ok(n)
}

fn quoted_length(s: &str) -> usize {
    let mut chars = s.char_indices();
    let quote = chars.next().unwrap().1;
    while let Some((i, c)) = chars.next() {
        if c == quote {
            return i + 1;
        }
        if c == '\\' {
            chars.next();
        }
    }
    s.len()
}

// Enforce the integer domain before
// deserialization, including tokens that would otherwise be overwritten by duplicate keys.
fn number_length(s: &str) -> Option<usize> {
    let len = s
        .bytes()
        .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'+' | b'-'))
        .count();
    let token = &s[..len];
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
    Some(len)
}

#[derive(Default)]
struct Normalized {
    text: String,
    copied: usize,
    edits: Vec<(Range<usize>, usize)>,
}

impl Normalized {
    fn replace(&mut self, input: &str, start: usize, body: &str) {
        self.text.push_str(&input[self.copied..start]);
        let begin = self.text.len();
        self.text.push_str(&serde_json::to_string(body).unwrap());
        self.copied = start + body.len() + 6;
        self.edits.push((begin..self.text.len(), self.copied));
    }

    fn finish(mut self, input: &str) -> Result<Value, Error> {
        if self.edits.is_empty() {
            return json5::from_str(input);
        }
        self.text.push_str(&input[self.copied..]);
        json5::from_str(&self.text).map_err(|error| {
            let Some(pos) = error.position() else {
                return error;
            };
            let offset = source_offset(&self.text, pos);
            let Some((range, end)) = self.edits.iter().rev().find(|(r, _)| r.end <= offset) else {
                return error;
            };
            at(input, end + (offset - range.end), "invalid extended JSON")
        })
    }
}

fn source_offset(text: &str, pos: Position) -> usize {
    let mut line = 0;
    let mut column = 0;
    let mut cr = false;
    for (i, c) in text.char_indices() {
        if cr && c == '\n' {
            cr = false;
            continue;
        }
        if (line, column) == (pos.line, pos.column) {
            return i;
        }
        cr = c == '\r';
        if json5::char::is_json5_line_terminator(c) {
            line += 1;
            column = 0;
        } else {
            column += 1;
        }
    }
    text.len()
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
    fn preserves_script_data_and_ignores_comment_delimiters() {
        let text = r####"{/* """ */ url:'https://example', // """
           code:"""# yaml
  // text \n "hi" /* */""", key: 'it\'s', hex:0xff,}"####;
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
