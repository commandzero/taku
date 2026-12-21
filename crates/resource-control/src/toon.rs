use crate::canonical::sort_value;
use anyhow::{Context, Result, bail};
use serde_json::Value;

pub(crate) fn decode(text: &str) -> Result<Value> {
    for (line_no, line) in text.lines().enumerate() {
        check_line(line).with_context(|| format!("TOON line {}", line_no + 1))?;
    }
    toon_format::decode_strict(text).context("invalid TOON structure")
}

// The codec can fall back to a string for an oversized bare number. Check
// unquoted cells before decoding, including list entries and tabular rows.
fn check_line(line: &str) -> Result<()> {
    let mut quoted = false;
    let mut escaped = false;
    let fields = line.split(|c| {
        if escaped {
            escaped = false;
            return false;
        }
        match c {
            '\\' if quoted => escaped = true,
            '"' => quoted = !quoted,
            _ => {}
        }
        !quoted && matches!(c, ',' | ':' | '|' | '\t')
    });
    for field in fields {
        check_integer(field)?;
    }
    Ok(())
}

fn check_integer(field: &str) -> Result<()> {
    let field = field.trim();
    let token = field.strip_prefix("- ").unwrap_or(field).trim();
    let digits = token.strip_prefix('-').unwrap_or(token);
    if digits.len() < 19 || digits.starts_with('0') || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return Ok(());
    }
    if token.parse::<i64>().is_err() && token.parse::<u64>().is_err() {
        bail!("TOON number out of range");
    }
    Ok(())
}

pub(crate) fn encode(value: &Value) -> Result<String> {
    let mut text = toon_format::encode_default(&sort_value(value))?;
    text.push('\n');
    if decode(&text)? != *value {
        bail!("TOON conversion would change the Resource value");
    }
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn stable_rows() {
        let mut value = json!({"rules":[{"name":"audit","enabled":true},{"enabled":false,"name":"metrics"}],"id":"routes"});
        let original = encode(&value).unwrap();
        assert_eq!(
            original,
            "id: routes\nrules[2]{enabled,name}:\n  true,audit\n  false,metrics\n"
        );
        value["rules"][0]["enabled"] = json!(false);
        assert_eq!(
            encode(&value).unwrap(),
            original.replace("true,audit", "false,audit")
        );
        value["rules"]
            .as_array_mut()
            .unwrap()
            .push(json!({"name":"logs","enabled":false}));
        assert_eq!(encode(&value).unwrap().lines().count(), 5);
    }

    #[test]
    fn numeric_normalization_never_silently_changes_a_value() {
        for number in [-0.0, 1.0, 1.25, 1e100] {
            let value = json!({"n":number});
            if let Ok(encoded) = encode(&value) {
                assert_eq!(decode(&encoded).unwrap(), value);
            }
        }
        let quoted = json!({"key":"18446744073709551616"});
        assert_eq!(decode(&encode(&quoted).unwrap()).unwrap(), quoted);
    }
    #[test]
    fn strict_values() {
        let value = json!({"a.b":["001","true","ü",{},[],true,null,i64::MIN,u64::MAX,"x\n// comment\n",1.25]});
        assert_eq!(decode(&encode(&value).unwrap()).unwrap(), value);
        for text in [
            "a: 18446744073709551616",
            "a: -9223372036854775809",
            "a[2]{x}:\n  1",
        ] {
            assert!(decode(text).is_err(), "{text}");
        }
    }
}
