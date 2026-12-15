//! JSON representation used for pack inputs and outputs.
use serde_json::{Number, Value};

/// The text a value takes when it is spliced into a template or compared in a condition:
/// a string as it is, anything else as JSON text.
///
/// Follows `canonicalValueText` in the workflow contract.
pub fn canonical_text(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        other => stringify(other),
    }
}

/// `JSON.stringify(value)`: compact, keys in the order the value holds them.
pub fn stringify(value: &Value) -> String {
    let mut out = String::new();
    write_value(value, &mut out);
    out
}

fn write_value(value: &Value, out: &mut String) {
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(true) => out.push_str("true"),
        Value::Bool(false) => out.push_str("false"),
        Value::Number(number) => out.push_str(&number_text(number)),
        Value::String(text) => write_string(text, out),
        Value::Array(items) => {
            out.push('[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                write_value(item, out);
            }
            out.push(']');
        }
        Value::Object(map) => {
            out.push('{');
            for (index, (key, item)) in map.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                write_string(key, out);
                out.push(':');
                write_value(item, out);
            }
            out.push('}');
        }
    }
}

fn write_string(text: &str, out: &mut String) {
    // serde_json escapes a string exactly as JSON.stringify does: quotes, backslashes, the
    // short escapes, and other control characters as \u00XX in lower case.
    match serde_json::to_string(text) {
        Ok(quoted) => out.push_str(&quoted),
        Err(_) => out.push_str("\"\""),
    }
}

/// A number as JavaScript prints it (`String(number)`): `1.0` is `1`, `1e21` is `1e+21`.
pub fn number_text(number: &Number) -> String {
    if let Some(value) = number.as_i64() {
        return value.to_string();
    }
    if let Some(value) = number.as_u64() {
        return value.to_string();
    }
    match number.as_f64() {
        Some(value) => float_text(value),
        None => number.to_string(),
    }
}

/// `Number.prototype.toString` for a double, from its shortest round-trip digits.
pub fn float_text(value: f64) -> String {
    if value.is_nan() {
        return "NaN".to_string();
    }
    if value.is_infinite() {
        return if value > 0.0 { "Infinity" } else { "-Infinity" }.to_string();
    }
    if value == 0.0 {
        return "0".to_string();
    }
    let sign = if value < 0.0 { "-" } else { "" };
    // `{:e}` gives the shortest digits that read back as the same double: "d.ddde±x".
    let scientific = format!("{:e}", value.abs());
    let (mantissa, exponent) = match scientific.split_once('e') {
        Some((mantissa, exponent)) => (mantissa, exponent.parse::<i32>().unwrap_or(0)),
        None => (scientific.as_str(), 0),
    };
    let digits: String = mantissa.chars().filter(|c| *c != '.').collect();
    let count = digits.len() as i32;
    // ECMAScript names the decimal point's position n: the value is 0.digits × 10^n.
    let point = exponent + 1;
    let body = if count <= point && point <= 21 {
        format!("{digits}{}", "0".repeat((point - count) as usize))
    } else if 0 < point && point <= 21 {
        let (whole, fraction) = digits.split_at(point as usize);
        format!("{whole}.{fraction}")
    } else if -6 < point && point <= 0 {
        format!("0.{}{digits}", "0".repeat((-point) as usize))
    } else {
        let exponent = point - 1;
        let exponent_sign = if exponent < 0 { '-' } else { '+' };
        let (first, rest) = digits.split_at(1);
        if rest.is_empty() {
            format!("{first}e{exponent_sign}{}", exponent.abs())
        } else {
            format!("{first}.{rest}e{exponent_sign}{}", exponent.abs())
        }
    };
    format!("{sign}{body}")
}

/// JavaScript's `parseFloat`: the longest leading decimal literal, after leading whitespace.
/// `NaN` when the text starts with none.
pub fn parse_float(text: &str) -> f64 {
    let text = text.trim_start_matches(is_js_whitespace);
    let bytes = text.as_bytes();
    let mut at = 0;
    if at < bytes.len() && (bytes[at] == b'+' || bytes[at] == b'-') {
        at += 1;
    }
    if text[at..].starts_with("Infinity") {
        return if bytes.first() == Some(&b'-') {
            f64::NEG_INFINITY
        } else {
            f64::INFINITY
        };
    }
    let digits_start = at;
    while at < bytes.len() && bytes[at].is_ascii_digit() {
        at += 1;
    }
    let whole = at - digits_start;
    let mut fraction = 0;
    if at < bytes.len() && bytes[at] == b'.' {
        let mut next = at + 1;
        while next < bytes.len() && bytes[next].is_ascii_digit() {
            next += 1;
        }
        fraction = next - at - 1;
        // "5." reads as 5, and "." alone as nothing.
        if whole > 0 || fraction > 0 {
            at = next;
        }
    }
    if whole == 0 && fraction == 0 {
        return f64::NAN;
    }
    if at < bytes.len() && (bytes[at] == b'e' || bytes[at] == b'E') {
        let mut next = at + 1;
        if next < bytes.len() && (bytes[next] == b'+' || bytes[next] == b'-') {
            next += 1;
        }
        let exponent_digits = next;
        while next < bytes.len() && bytes[next].is_ascii_digit() {
            next += 1;
        }
        if next > exponent_digits {
            at = next;
        }
    }
    text[..at].parse::<f64>().unwrap_or(f64::NAN)
}

/// Whether JavaScript counts the character as whitespace (`\s`, `String.prototype.trim`).
pub fn is_js_whitespace(c: char) -> bool {
    matches!(
        c,
        '\t' | '\n' | '\u{000B}' | '\u{000C}' | '\r' | ' ' | '\u{00A0}' | '\u{1680}' | '\u{2000}'
            ..='\u{200A}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202F}'
                | '\u{205F}'
                | '\u{3000}'
                | '\u{FEFF}'
    )
}

/// `String.prototype.trim`.
pub fn js_trim(text: &str) -> &str {
    text.trim_matches(is_js_whitespace)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn numbers_print_as_javascript_prints_them() {
        assert_eq!(float_text(1.0), "1");
        assert_eq!(float_text(1000.0), "1000");
        assert_eq!(float_text(0.5), "0.5");
        assert_eq!(float_text(-2.25), "-2.25");
        assert_eq!(float_text(1e21), "1e+21");
        assert_eq!(float_text(1.5e-7), "1.5e-7");
        assert_eq!(float_text(0.000001), "0.000001");
        assert_eq!(float_text(123456789012345680000.0), "123456789012345680000");
        assert_eq!(float_text(1e-7), "1e-7");
    }

    #[test]
    fn canonical_text_keeps_strings_raw_and_writes_the_rest_as_json() {
        assert_eq!(canonical_text(&json!("a \"b\"")), "a \"b\"");
        assert_eq!(canonical_text(&json!(null)), "null");
        assert_eq!(canonical_text(&json!(true)), "true");
        assert_eq!(canonical_text(&json!(3)), "3");
        assert_eq!(canonical_text(&json!(1.0)), "1");
        assert_eq!(
            canonical_text(&json!({"b": [1, "x\ny"], "a": null})),
            "{\"b\":[1,\"x\\ny\"],\"a\":null}"
        );
    }

    #[test]
    fn parse_float_reads_the_leading_number() {
        assert_eq!(parse_float("80"), 80.0);
        assert_eq!(parse_float("  3.5abc"), 3.5);
        assert_eq!(parse_float("-.5"), -0.5);
        assert_eq!(parse_float("5."), 5.0);
        assert_eq!(parse_float("1e3"), 1000.0);
        assert_eq!(parse_float("1e"), 1.0);
        assert!(parse_float("abc").is_nan());
        assert!(parse_float("").is_nan());
        assert!(parse_float(".").is_nan());
        assert!(parse_float("Infinity").is_infinite());
    }
}
