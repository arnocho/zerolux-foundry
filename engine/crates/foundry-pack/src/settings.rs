use serde_json::{Map, Value};

use crate::error::LoadError;
use crate::model::{Setting, SettingType};
use crate::read::{self, At};

const SETTING_KEYS: [&str; 7] = [
    "description",
    "required",
    "default",
    "section",
    "file",
    "type",
    "values",
];

/// The value a setting takes from what a file or a caller wrote, as text, or why it is refused.
///
/// A setting's value is always text: a `bool` setting also accepts a YAML boolean, every other
/// value must be a string. The messages are the original (`packSettingValue`).
pub fn setting_value(setting: &Setting, raw: &Value) -> Result<String, String> {
    if let (Value::Bool(flag), SettingType::Bool) = (raw, setting.kind) {
        return Ok(flag.to_string());
    }
    let Value::String(text) = raw else {
        return Err(format!(
            "must be a string (quote it in YAML), got {}",
            inspect(raw)
        ));
    };
    match setting.kind {
        SettingType::String => Ok(text.clone()),
        SettingType::Bool => {
            if text == "true" || text == "false" {
                Ok(text.clone())
            } else {
                Err(format!("must be true or false, got '{text}'"))
            }
        }
        SettingType::Enum => {
            if setting.values.iter().any(|value| value == text) {
                Ok(text.clone())
            } else {
                Err(format!(
                    "must be one of {}, got '{text}'",
                    setting.values.join(", ")
                ))
            }
        }
        SettingType::List => {
            if text.is_empty()
                || text
                    .split(',')
                    .all(|item| !crate::json::js_trim(item).is_empty())
            {
                Ok(text.clone())
            } else {
                Err(format!(
                    "must be a comma-separated list with no empty items, got '{text}'"
                ))
            }
        }
    }
}

/// A value the way `Bun.inspect(value, { depth: 0 })` shows it, close enough for a message.
fn inspect(value: &Value) -> String {
    match value {
        Value::Array(items) if items.is_empty() => "[]".to_string(),
        Value::Array(_) => "[Array]".to_string(),
        Value::Object(map) if map.is_empty() => "{}".to_string(),
        Value::Object(_) => "[Object ...]".to_string(),
        other => crate::json::stringify(other),
    }
}

/// Reads the pack's settings declaration.
pub(crate) fn parse_settings(
    declared: Option<&Map<String, Value>>,
    at: &At,
    warnings: &mut Vec<String>,
) -> Result<Vec<Setting>, LoadError> {
    let mut settings = Vec::new();
    for (name, raw) in declared.into_iter().flatten() {
        let here = at.child(name);
        if !read::is_input_name(name) {
            return Err(here.error(format!(
                "input '{name}' is not a valid name: start with a letter or underscore, then letters, digits, underscores or hyphens"
            )));
        }
        let empty = Map::new();
        let spec = if raw.is_null() {
            &empty
        } else {
            read::object(raw, &here)?
        };
        for key in spec
            .keys()
            .filter(|key| !SETTING_KEYS.contains(&key.as_str()))
        {
            warnings.push(format!(
                "{}: input '{name}': unknown key '{key}' is ignored",
                at.file.display()
            ));
        }
        settings.push(parse_setting(name, spec, &here)?);
    }
    let mut owners: Vec<(String, &str)> = Vec::new();
    for setting in &settings {
        let env = read::input_env_key(&setting.name);
        if let Some((_, existing)) = owners.iter().find(|(key, _)| *key == env) {
            return Err(at.error(format!(
                "Inputs '{existing}' and '{}' both map to env var '{env}' — rename one so each input has a unique env key",
                setting.name
            )));
        }
        owners.push((env, &setting.name));
    }
    Ok(settings)
}

fn parse_setting(name: &str, spec: &Map<String, Value>, at: &At) -> Result<Setting, LoadError> {
    let kind = match read::get(spec, "type") {
        None => SettingType::String,
        Some(value) => match read::string(value, &at.child("type"))?.as_str() {
            "string" => SettingType::String,
            "bool" => SettingType::Bool,
            "list" => SettingType::List,
            "enum" => SettingType::Enum,
            other => {
                return Err(at.child("type").error(format!(
                    "input '{name}' is invalid: type must be string, bool, list or enum, got '{other}'"
                )));
            }
        },
    };
    let values = match (kind, read::get(spec, "values")) {
        (SettingType::Enum, Some(value)) => {
            let values = read::string_list(value, &at.child("values"))?;
            if values.is_empty() || values.iter().any(String::is_empty) {
                return Err(at.child("values").error(format!(
                    "input '{name}' is invalid: an enum needs at least one value, none empty"
                )));
            }
            values
        }
        (SettingType::Enum, None) => {
            return Err(at.child("values").error(format!(
                "input '{name}' is invalid: an enum setting lists its 'values'"
            )));
        }
        (_, Some(_)) => {
            return Err(at.child("values").error(format!(
                "input '{name}' is invalid at 'values': 'values' belongs to an 'enum' setting only"
            )));
        }
        (_, None) => Vec::new(),
    };
    let description = read::get(spec, "description")
        .map(|v| read::string(v, &at.child("description")))
        .transpose()?;
    let section = read::get(spec, "section")
        .map(|v| read::non_empty(v, &at.child("section")))
        .transpose()?;
    let required = read::get(spec, "required")
        .map(|v| read::boolean(v, &at.child("required")))
        .transpose()?;
    let file = read::get(spec, "file")
        .map(|v| read::boolean(v, &at.child("file")))
        .transpose()?
        == Some(true);
    if file && kind != SettingType::String {
        return Err(at.child("file").error(format!(
            "input '{name}' sets 'file' but is type '{}'; only a string setting names a file",
            kind.as_str()
        )));
    }
    let mut setting = Setting {
        name: name.to_string(),
        description,
        kind,
        values,
        required: required == Some(true),
        default: None,
        section,
        file,
    };
    if let Some(raw) = spec.get("default").filter(|value| !value.is_null()) {
        if !raw.is_string() && !raw.is_boolean() {
            return Err(at.child("default").error(format!(
                "input '{name}' is invalid at 'default': must be a string or a boolean, got {}",
                read::describe(raw)
            )));
        }
        if setting.required {
            return Err(at.error(format!(
                "input '{name}' sets both 'required' and 'default'; a default makes it optional"
            )));
        }
        let value = setting_value(&setting, raw).map_err(|error| {
            at.child("default")
                .error(format!("input '{name}' default {error}"))
        })?;
        setting.default = Some(value);
    }
    Ok(setting)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn setting(kind: SettingType, values: &[&str]) -> Setting {
        Setting {
            name: "s".to_string(),
            description: None,
            kind,
            values: values.iter().map(|v| v.to_string()).collect(),
            required: false,
            default: None,
            section: None,
            file: false,
        }
    }

    #[test]
    fn values_are_checked_against_the_setting_type() {
        assert_eq!(
            setting_value(&setting(SettingType::String, &[]), &json!("x")),
            Ok("x".to_string())
        );
        assert_eq!(
            setting_value(&setting(SettingType::Bool, &[]), &json!(true)),
            Ok("true".to_string())
        );
        assert_eq!(
            setting_value(&setting(SettingType::Bool, &[]), &json!("yes")),
            Err("must be true or false, got 'yes'".to_string())
        );
        assert_eq!(
            setting_value(&setting(SettingType::Enum, &["off", "on"]), &json!("maybe")),
            Err("must be one of off, on, got 'maybe'".to_string())
        );
        assert_eq!(
            setting_value(&setting(SettingType::String, &[]), &json!(3)),
            Err("must be a string (quote it in YAML), got 3".to_string())
        );
        assert_eq!(
            setting_value(&setting(SettingType::List, &[]), &json!("a,,b")),
            Err("must be a comma-separated list with no empty items, got 'a,,b'".to_string())
        );
        assert_eq!(
            setting_value(&setting(SettingType::List, &[]), &json!("")),
            Ok(String::new())
        );
    }
}
