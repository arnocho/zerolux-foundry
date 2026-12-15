//! Small readers over parsed YAML that turn a wrong shape into a [`LoadError`] naming the file
//! and the key.

use std::path::Path;

use serde_json::{Map, Value};

use crate::error::LoadError;

/// Where a value sits: the file and the dotted key path inside it.
#[derive(Clone)]
pub(crate) struct At<'a> {
    pub file: &'a Path,
    pub key: String,
}

impl<'a> At<'a> {
    pub fn new(file: &'a Path, key: impl Into<String>) -> Self {
        Self {
            file,
            key: key.into(),
        }
    }

    /// The position of a child key.
    pub fn child(&self, name: &str) -> At<'a> {
        let key = if self.key.is_empty() {
            name.to_string()
        } else {
            format!("{}.{name}", self.key)
        };
        At {
            file: self.file,
            key,
        }
    }

    /// The position of a list element.
    pub fn index(&self, index: usize) -> At<'a> {
        At {
            file: self.file,
            key: format!("{}[{index}]", self.key),
        }
    }

    pub fn error(&self, message: impl Into<String>) -> LoadError {
        if self.key.is_empty() {
            LoadError::file(self.file, message)
        } else {
            LoadError::key(self.file, self.key.clone(), message)
        }
    }
}

/// A short description of a value's type for an error message.
pub(crate) fn describe(value: &Value) -> String {
    match value {
        Value::Null => "null".to_string(),
        Value::Bool(_) | Value::Number(_) => crate::json::stringify(value),
        Value::String(text) => format!("'{text}'"),
        Value::Array(_) => "a list".to_string(),
        Value::Object(_) => "a mapping".to_string(),
    }
}

pub(crate) fn object<'v>(value: &'v Value, at: &At) -> Result<&'v Map<String, Value>, LoadError> {
    value
        .as_object()
        .ok_or_else(|| at.error(format!("must be a mapping, got {}", describe(value))))
}

pub(crate) fn string(value: &Value, at: &At) -> Result<String, LoadError> {
    value
        .as_str()
        .map(str::to_string)
        .ok_or_else(|| at.error(format!("must be a string, got {}", describe(value))))
}

pub(crate) fn non_empty(value: &Value, at: &At) -> Result<String, LoadError> {
    let text = string(value, at)?;
    if text.is_empty() {
        Err(at.error("must not be empty"))
    } else {
        Ok(text)
    }
}

pub(crate) fn boolean(value: &Value, at: &At) -> Result<bool, LoadError> {
    value
        .as_bool()
        .ok_or_else(|| at.error(format!("must be true or false, got {}", describe(value))))
}

pub(crate) fn positive(value: &Value, at: &At) -> Result<u32, LoadError> {
    value
        .as_u64()
        .filter(|n| *n > 0)
        .and_then(|n| u32::try_from(n).ok())
        .ok_or_else(|| {
            at.error(format!(
                "must be a positive whole number, got {}",
                describe(value)
            ))
        })
}

pub(crate) fn list<'v>(value: &'v Value, at: &At) -> Result<&'v Vec<Value>, LoadError> {
    value
        .as_array()
        .ok_or_else(|| at.error(format!("must be a list, got {}", describe(value))))
}

pub(crate) fn string_list(value: &Value, at: &At) -> Result<Vec<String>, LoadError> {
    list(value, at)?
        .iter()
        .enumerate()
        .map(|(index, item)| string(item, &at.index(index)))
        .collect()
}

/// The value of a key, absent and `null` alike read as absent where the original schemas use
/// `optional()` over a YAML document (a key written with no value is `null`).
pub(crate) fn get<'v>(map: &'v Map<String, Value>, name: &str) -> Option<&'v Value> {
    map.get(name).filter(|value| !value.is_null())
}

/// The first key of `map` that is not one of `allowed`.
pub(crate) fn unknown_key<'v>(map: &'v Map<String, Value>, allowed: &[&str]) -> Option<&'v String> {
    map.keys().find(|key| !allowed.contains(&key.as_str()))
}

/// Refuses a mapping that holds a key outside `allowed`.
pub(crate) fn only_keys(
    map: &Map<String, Value>,
    allowed: &[&str],
    at: &At,
) -> Result<(), LoadError> {
    match unknown_key(map, allowed) {
        Some(key) => Err(at.child(key).error(format!(
            "unknown key; this mapping holds only {}",
            allowed
                .iter()
                .map(|k| format!("'{k}'"))
                .collect::<Vec<_>>()
                .join(", ")
        ))),
        None => Ok(()),
    }
}

/// Whether `text` matches `^[a-zA-Z_][a-zA-Z0-9_-]*$`, the original input and node name shape.
pub(crate) fn is_input_name(text: &str) -> bool {
    let mut chars = text.chars();
    matches!(chars.next(), Some(c) if c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

/// Whether `text` matches `^[a-z0-9][a-z0-9-]*$`, the shape of a binding id and a resource.
pub(crate) fn is_binding_name(text: &str) -> bool {
    let mut chars = text.chars();
    matches!(chars.next(), Some(c) if c.is_ascii_lowercase() || c.is_ascii_digit())
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

/// Whether `text` matches `^[a-z0-9]+(?:-[a-z0-9]+)*$`: a plugin name, an option id.
pub(crate) fn is_kebab(text: &str) -> bool {
    !text.is_empty()
        && text.split('-').all(|part| {
            !part.is_empty()
                && part
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        })
}

/// `INPUTS_<NAME>`: the environment variable an input is delivered as.
///
/// Follows `inputEnvKey` in the workflow contract.
pub fn input_env_key(name: &str) -> String {
    format!("INPUTS_{}", name.replace('-', "_").to_uppercase())
}

/// Whether text is a JSON Pointer: empty, or `/`-led with `~` only as `~0` or `~1`.
pub(crate) fn is_json_pointer(text: &str) -> bool {
    if text.is_empty() {
        return true;
    }
    if !text.starts_with('/') {
        return false;
    }
    let bytes = text.as_bytes();
    bytes.iter().enumerate().all(|(index, byte)| {
        *byte != b'~' || matches!(bytes.get(index + 1), Some(b'0') | Some(b'1'))
    })
}
