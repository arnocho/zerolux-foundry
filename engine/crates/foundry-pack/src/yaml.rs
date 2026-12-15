//! YAML reader for workflow documents and configuration.
use serde_json::Value;
use serde_saphyr::options::DuplicateKeyPolicy;

/// Parses one YAML document into JSON. The error is the parser's own message.
pub fn parse(text: &str) -> Result<Value, String> {
    let text = text.replace("\r\n", "\n");
    if is_blank_document(&text) {
        return Ok(Value::Null);
    }
    let options = serde_saphyr::options! {
        strict_booleans: true,
        allow_numeric_underscores: false,
        duplicate_keys: DuplicateKeyPolicy::LastWins,
    };
    serde_saphyr::from_str_with_options::<Value>(&text, options)
        .map(normalize)
        .map_err(|error| error.to_string())
}

/// Whether the document holds nothing but blank lines and comments, which Bun reads as `null`.
fn is_blank_document(text: &str) -> bool {
    text.lines().all(|line| {
        let line = line.trim();
        line.is_empty() || line.starts_with('#')
    })
}

/// A float with an integral value becomes an integer, so `1.0` and `1e3` print as JavaScript
/// prints them and compare equal to the integer a JSON reader would produce.
fn normalize(value: Value) -> Value {
    match value {
        Value::Number(number) => match number.as_f64() {
            Some(float)
                if number.is_f64()
                    && float.is_finite()
                    && float.fract() == 0.0
                    && float.abs() < 9_007_199_254_740_992.0 =>
            {
                Value::from(float as i64)
            }
            _ => Value::Number(number),
        },
        Value::Array(items) => Value::Array(items.into_iter().map(normalize).collect()),
        Value::Object(map) => Value::Object(
            map.into_iter()
                .map(|(key, item)| (key, normalize(item)))
                .collect(),
        ),
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    // Each expectation was read from `Bun.YAML.parse` in Bun 1.4.5.
    #[test]
    fn scalars_read_as_bun_reads_them() {
        let parsed = parse(
            "a: off\nb: yes\nc: On\nd: true\ne: FALSE\nf: 010\ng: 1e3\nh: 1_000\ni: ~\nj:\nk: 1.0\nl: '5'\n",
        )
        .unwrap_or(Value::Null);
        assert_eq!(
            parsed,
            json!({"a": "off", "b": "yes", "c": "On", "d": true, "e": false, "f": 10, "g": 1000,
                   "h": "1_000", "i": null, "j": null, "k": 1, "l": "5"})
        );
    }

    #[test]
    fn a_repeated_key_keeps_its_last_value() {
        assert_eq!(parse("a: 1\na: 2\n"), Ok(json!({"a": 2})));
    }

    #[test]
    fn an_empty_document_is_null() {
        assert_eq!(parse(""), Ok(Value::Null));
        assert_eq!(parse("# only a comment\n\n"), Ok(Value::Null));
    }

    #[test]
    fn key_order_and_block_scalars_are_kept() {
        let parsed = parse("z: |\n  one\n  two\na: [x, y]\n").unwrap_or(Value::Null);
        assert_eq!(
            crate::json::stringify(&parsed),
            r#"{"z":"one\ntwo\n","a":["x","y"]}"#
        );
    }

    #[test]
    fn invalid_yaml_is_an_error() {
        assert!(parse("a: [1, 2\nb: 3\n").is_err());
    }
}
