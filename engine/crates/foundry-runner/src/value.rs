use std::fmt::Write as _;

use serde::de::{self, MapAccess, SeqAccess, Visitor};
use serde::ser::{SerializeMap, SerializeSeq};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// A JSON value whose objects keep their keys in the order they were written.
#[derive(Debug, Clone, PartialEq, Default)]
pub enum Json {
    /// `null`.
    #[default]
    Null,
    /// `true` or `false`.
    Bool(bool),
    /// A number, kept as it was parsed.
    Number(serde_json::Number),
    /// A string.
    String(String),
    /// An array.
    Array(Vec<Json>),
    /// An object: its members in written order, one per key.
    Object(Vec<(String, Json)>),
}

impl Json {
    /// Parse one JSON document. A key written twice keeps its first position and its last
    /// value, as `JSON.parse` does.
    pub fn parse(text: &str) -> Result<Json, serde_json::Error> {
        serde_json::from_str(text)
    }

    /// An object from its members, in the given order.
    pub fn object<K: Into<String>>(members: impl IntoIterator<Item = (K, Json)>) -> Json {
        let mut object = Vec::new();
        for (key, value) in members {
            insert_member(&mut object, key.into(), value);
        }
        Json::Object(object)
    }

    /// The compact JSON text `JSON.stringify` writes for this value.
    pub fn to_json_text(&self) -> String {
        let mut out = String::new();
        self.write_json(&mut out);
        out
    }

    /// The one text form of a workflow value: a string as it is, anything else as compact
    /// JSON (`canonicalValueText` in the workflow contract).
    pub fn canonical_text(&self) -> String {
        match self {
            Json::String(text) => text.clone(),
            other => other.to_json_text(),
        }
    }

    /// The same value as a `serde_json::Value`, for libraries that take one. Key order is
    /// whatever that type keeps.
    pub fn to_value(&self) -> serde_json::Value {
        match self {
            Json::Null => serde_json::Value::Null,
            Json::Bool(flag) => serde_json::Value::Bool(*flag),
            Json::Number(number) => serde_json::Value::Number(number.clone()),
            Json::String(text) => serde_json::Value::String(text.clone()),
            Json::Array(items) => {
                serde_json::Value::Array(items.iter().map(Json::to_value).collect())
            }
            Json::Object(members) => serde_json::Value::Object(
                members
                    .iter()
                    .map(|(key, value)| (key.clone(), value.to_value()))
                    .collect(),
            ),
        }
    }

    /// The member `key` of an object; `None` for another kind of value or a missing key.
    pub fn get(&self, key: &str) -> Option<&Json> {
        match self {
            Json::Object(members) => members
                .iter()
                .find(|(name, _)| name == key)
                .map(|(_, value)| value),
            _ => None,
        }
    }

    /// The members of an object, in order; `None` for another kind of value.
    pub fn as_object(&self) -> Option<&[(String, Json)]> {
        match self {
            Json::Object(members) => Some(members),
            _ => None,
        }
    }

    /// The items of an array; `None` for another kind of value.
    pub fn as_array(&self) -> Option<&[Json]> {
        match self {
            Json::Array(items) => Some(items),
            _ => None,
        }
    }

    /// The text of a string; `None` for another kind of value.
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Json::String(text) => Some(text),
            _ => None,
        }
    }

    /// The number as a double; `None` for another kind of value.
    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Json::Number(number) => number.as_f64(),
            _ => None,
        }
    }

    /// The flag of a boolean; `None` for another kind of value.
    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Json::Bool(flag) => Some(*flag),
            _ => None,
        }
    }

    /// True for `null`.
    pub fn is_null(&self) -> bool {
        matches!(self, Json::Null)
    }

    fn write_json(&self, out: &mut String) {
        match self {
            Json::Null => out.push_str("null"),
            Json::Bool(flag) => out.push_str(if *flag { "true" } else { "false" }),
            Json::Number(number) => out.push_str(&js_number_text(number)),
            Json::String(text) => write_json_string(text, out),
            Json::Array(items) => {
                out.push('[');
                for (index, item) in items.iter().enumerate() {
                    if index > 0 {
                        out.push(',');
                    }
                    item.write_json(out);
                }
                out.push(']');
            }
            Json::Object(members) => {
                out.push('{');
                for (index, (key, value)) in members.iter().enumerate() {
                    if index > 0 {
                        out.push(',');
                    }
                    write_json_string(key, out);
                    out.push(':');
                    value.write_json(out);
                }
                out.push('}');
            }
        }
    }
}

/// Keep one member per key: a repeated key keeps its first position and takes the new value.
fn insert_member(object: &mut Vec<(String, Json)>, key: String, value: Json) {
    match object.iter_mut().find(|(name, _)| *name == key) {
        Some(member) => member.1 = value,
        None => object.push((key, value)),
    }
}

/// A JSON string literal. serde_json escapes exactly what `JSON.stringify` escapes: the
/// quote, the backslash and the control characters below U+0020.
fn write_json_string(text: &str, out: &mut String) {
    match serde_json::to_string(text) {
        Ok(literal) => out.push_str(&literal),
        // Writing a string to a string cannot fail; keep the value readable if it ever does.
        Err(_) => {
            out.push('"');
            out.push_str(&text.replace('\\', "\\\\").replace('"', "\\\""));
            out.push('"');
        }
    }
}

/// A number the way JavaScript prints it. Every JSON number is a double there, so an
/// integer past 2^53 is rounded and `1.0` prints as `1`.
fn js_number_text(number: &serde_json::Number) -> String {
    let Some(value) = number.as_f64() else {
        return number.to_string();
    };
    if value == 0.0 || !value.is_finite() {
        return "0".to_owned();
    }
    let magnitude = value.abs();
    if (1e-6..1e21).contains(&magnitude) {
        // Rust prints the shortest digits that read back as the same double, without an
        // exponent, which is JavaScript's rule in this range.
        return format!("{value}");
    }
    let scientific = format!("{value:e}");
    match scientific.split_once('e') {
        Some((mantissa, exponent)) if !exponent.starts_with('-') => {
            format!("{mantissa}e+{exponent}")
        }
        _ => scientific,
    }
}

impl Serialize for Json {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Json::Null => serializer.serialize_unit(),
            Json::Bool(flag) => serializer.serialize_bool(*flag),
            Json::Number(number) => number.serialize(serializer),
            Json::String(text) => serializer.serialize_str(text),
            Json::Array(items) => {
                let mut seq = serializer.serialize_seq(Some(items.len()))?;
                for item in items {
                    seq.serialize_element(item)?;
                }
                seq.end()
            }
            Json::Object(members) => {
                let mut map = serializer.serialize_map(Some(members.len()))?;
                for (key, value) in members {
                    map.serialize_entry(key, value)?;
                }
                map.end()
            }
        }
    }
}

impl<'de> Deserialize<'de> for Json {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Json, D::Error> {
        struct JsonVisitor;

        impl<'de> Visitor<'de> for JsonVisitor {
            type Value = Json;

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("a JSON value")
            }

            fn visit_unit<E>(self) -> Result<Json, E> {
                Ok(Json::Null)
            }

            fn visit_none<E>(self) -> Result<Json, E> {
                Ok(Json::Null)
            }

            fn visit_some<D2: Deserializer<'de>>(
                self,
                deserializer: D2,
            ) -> Result<Json, D2::Error> {
                Json::deserialize(deserializer)
            }

            fn visit_bool<E>(self, flag: bool) -> Result<Json, E> {
                Ok(Json::Bool(flag))
            }

            fn visit_i64<E>(self, value: i64) -> Result<Json, E> {
                Ok(Json::Number(value.into()))
            }

            fn visit_u64<E>(self, value: u64) -> Result<Json, E> {
                Ok(Json::Number(value.into()))
            }

            fn visit_f64<E: de::Error>(self, value: f64) -> Result<Json, E> {
                serde_json::Number::from_f64(value)
                    .map(Json::Number)
                    .ok_or_else(|| E::custom("a JSON number must be finite"))
            }

            fn visit_str<E>(self, text: &str) -> Result<Json, E> {
                Ok(Json::String(text.to_owned()))
            }

            fn visit_string<E>(self, text: String) -> Result<Json, E> {
                Ok(Json::String(text))
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Json, A::Error> {
                let mut items = Vec::with_capacity(seq.size_hint().unwrap_or(0).min(1024));
                while let Some(item) = seq.next_element()? {
                    items.push(item);
                }
                Ok(Json::Array(items))
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Json, A::Error> {
                let mut members = Vec::with_capacity(map.size_hint().unwrap_or(0).min(1024));
                while let Some((key, value)) = map.next_entry::<String, Json>()? {
                    insert_member(&mut members, key, value);
                }
                Ok(Json::Object(members))
            }
        }

        deserializer.deserialize_any(JsonVisitor)
    }
}

impl From<serde_json::Value> for Json {
    fn from(value: serde_json::Value) -> Json {
        match value {
            serde_json::Value::Null => Json::Null,
            serde_json::Value::Bool(flag) => Json::Bool(flag),
            serde_json::Value::Number(number) => Json::Number(number),
            serde_json::Value::String(text) => Json::String(text),
            serde_json::Value::Array(items) => {
                Json::Array(items.into_iter().map(Json::from).collect())
            }
            serde_json::Value::Object(members) => Json::Object(
                members
                    .into_iter()
                    .map(|(key, value)| (key, Json::from(value)))
                    .collect(),
            ),
        }
    }
}

impl From<&str> for Json {
    fn from(text: &str) -> Json {
        Json::String(text.to_owned())
    }
}

impl From<String> for Json {
    fn from(text: String) -> Json {
        Json::String(text)
    }
}

impl From<bool> for Json {
    fn from(flag: bool) -> Json {
        Json::Bool(flag)
    }
}

impl From<i64> for Json {
    fn from(value: i64) -> Json {
        Json::Number(value.into())
    }
}

impl From<u64> for Json {
    fn from(value: u64) -> Json {
        Json::Number(value.into())
    }
}

/// The length JavaScript reports for a string: UTF-16 code units. Size thresholds ported
/// from Legacy count these.
pub(crate) fn js_length(text: &str) -> usize {
    text.encode_utf16().count()
}

/// The first `limit` UTF-16 code units of `text`, cut on a character boundary.
pub(crate) fn js_prefix(text: &str, limit: usize) -> &str {
    let mut units = 0;
    for (index, character) in text.char_indices() {
        units += character.len_utf16();
        if units > limit {
            return &text[..index];
        }
    }
    text
}

/// The last `limit` UTF-16 code units of `text`, cut on a character boundary.
pub(crate) fn js_suffix(text: &str, limit: usize) -> &str {
    let mut units = 0;
    for (index, character) in text.char_indices().rev() {
        units += character.len_utf16();
        if units > limit {
            return &text[index + character.len_utf8()..];
        }
    }
    text
}

/// `JSON.stringify(text)`: a string as a JSON literal, for quoting it in a message.
pub(crate) fn json_quote(text: &str) -> String {
    let mut out = String::new();
    write_json_string(text, &mut out);
    out
}

/// A float as JavaScript prints it in a template string, for messages that carry one.
pub(crate) fn js_float_text(value: f64) -> String {
    let mut out = String::new();
    match serde_json::Number::from_f64(value) {
        Some(number) => out.push_str(&js_number_text(&number)),
        None => {
            let _ = write!(out, "{value}");
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parsed(text: &str) -> Json {
        Json::parse(text).unwrap_or_else(|error| panic!("{text} should parse: {error}"))
    }

    #[test]
    fn key_order_survives_a_round_trip() {
        let text = r#"{"zebra":1,"alpha":{"y":true,"x":null},"list":[{"b":1,"a":2}]}"#;
        assert_eq!(parsed(text).to_json_text(), text);
    }

    #[test]
    fn a_repeated_key_keeps_its_place_and_takes_the_last_value() {
        assert_eq!(
            parsed(r#"{"a":1,"b":2,"a":3}"#).to_json_text(),
            r#"{"a":3,"b":2}"#
        );
    }

    #[test]
    fn whitespace_is_dropped_and_strings_are_escaped_as_javascript_does() {
        let value = parsed("{ \"text\" : \"line\\nbreak \\u00e9 \\/ \\u0001 \\\"q\\\"\" }");
        assert_eq!(
            value.to_json_text(),
            "{\"text\":\"line\\nbreak é / \\u0001 \\\"q\\\"\"}"
        );
    }

    #[test]
    fn numbers_print_as_javascript_prints_them() {
        for (written, printed) in [
            ("1.0", "1"),
            ("1e3", "1000"),
            ("0.5", "0.5"),
            ("-0.0", "0"),
            ("1e21", "1e+21"),
            ("1.5e-7", "1.5e-7"),
            ("0.000001", "0.000001"),
            ("42", "42"),
            ("-7", "-7"),
            ("9007199254740993", "9007199254740992"),
            ("100000000000000000000", "100000000000000000000"),
        ] {
            assert_eq!(parsed(written).to_json_text(), printed, "{written}");
        }
    }

    #[test]
    fn canonical_text_is_raw_for_strings_and_json_for_the_rest() {
        assert_eq!(
            Json::from("plain \"text\"").canonical_text(),
            "plain \"text\""
        );
        assert_eq!(Json::Null.canonical_text(), "null");
        assert_eq!(Json::from(true).canonical_text(), "true");
        assert_eq!(parsed("[1, 2]").canonical_text(), "[1,2]");
    }

    #[test]
    fn javascript_lengths_count_utf16_units() {
        assert_eq!(js_length("aé😀"), 4);
        assert_eq!(js_prefix("aé😀b", 2), "aé");
        assert_eq!(js_prefix("aé😀b", 3), "aé");
        assert_eq!(js_suffix("aé😀b", 1), "b");
        assert_eq!(js_suffix("aé😀b", 3), "😀b");
        assert_eq!(js_suffix("ab", 10), "ab");
    }

    #[test]
    fn serde_round_trip_keeps_order() {
        let value = parsed(r#"{"b":[1,{"z":0,"a":0}],"a":"x"}"#);
        let text = serde_json::to_string(&value).unwrap_or_default();
        assert_eq!(text, r#"{"b":[1,{"z":0,"a":0}],"a":"x"}"#);
    }
}
