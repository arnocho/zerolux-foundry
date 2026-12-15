use jsonschema::error::ValidationErrorKind;

use crate::value::Json;

/// A schema that could not be compiled. The message is the compiler's own.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct SchemaCompileError(pub String);

/// A compiled `output_format`.
pub struct OutputSchema {
    schema: Json,
    validator: jsonschema::Validator,
    declared_paths: Option<Vec<Vec<String>>>,
}

impl std::fmt::Debug for OutputSchema {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OutputSchema")
            .field("schema", &self.schema.to_json_text())
            .finish()
    }
}

impl OutputSchema {
    /// Compile a schema; a schema that does not compile cannot be enforced, so the node
    /// that declares it fails instead of running unchecked.
    pub fn compile(schema: &Json) -> Result<Self, SchemaCompileError> {
        let validator = jsonschema::validator_for(&schema.to_value())
            .map_err(|error| SchemaCompileError(error.to_string()))?;
        Ok(Self {
            schema: schema.clone(),
            validator,
            declared_paths: declared_output_paths(schema),
        })
    }

    /// The schema as written, key order kept: what `--json-schema` receives.
    pub fn schema(&self) -> &Json {
        &self.schema
    }

    /// Every object-field path the schema declares; `None` when it declares no object shape.
    pub fn declared_paths(&self) -> Option<&Vec<Vec<String>>> {
        self.declared_paths.as_ref()
    }

    /// The reasons `value` does not fit, one line each; empty when it fits. A value that
    /// fits the schema is then checked for the reserved `metrics` key.
    pub fn validate(&self, value: &Json) -> Vec<String> {
        let instance = value.to_value();
        let errors: Vec<String> = self
            .validator
            .iter_errors(&instance)
            .map(|error| self.describe(&error))
            .collect();
        if errors.is_empty() {
            validate_metric_records(value)
        } else {
            errors
        }
    }

    fn describe(&self, error: &jsonschema::ValidationError<'_>) -> String {
        let instance_path = error.instance_path().as_str();
        let path = if instance_path.is_empty() {
            "(root)"
        } else {
            instance_path
        };
        let schema_path = error.schema_path().as_str();
        let detail = match error.kind() {
            ValidationErrorKind::Required { property } => {
                let name = property
                    .as_str()
                    .map_or_else(|| property.to_string(), str::to_owned);
                format!("must have required property '{name}' ('{name}')")
            }
            ValidationErrorKind::AdditionalProperties { unexpected } => {
                let name = unexpected.first().map_or("", String::as_str);
                let description = parent_pointer(schema_path)
                    .and_then(|pointer| lookup(&self.schema, pointer))
                    .and_then(|parent| parent.get("description"))
                    .and_then(Json::as_str)
                    .map(|text| format!(": {text}"))
                    .unwrap_or_default();
                format!("must NOT have additional properties ('{name}'){description}")
            }
            ValidationErrorKind::Enum { options } => {
                let allowed = match options.as_array() {
                    Some(values) => values.iter().map(js_string).collect::<Vec<_>>().join(", "),
                    None => options.to_string(),
                };
                format!("must be equal to one of the allowed values ({allowed})")
            }
            ValidationErrorKind::Type { .. } => match lookup(&self.schema, schema_path) {
                Some(Json::String(name)) => format!("must be {name}"),
                Some(Json::Array(names)) => format!(
                    "must be {}",
                    names
                        .iter()
                        .map(Json::canonical_text)
                        .collect::<Vec<_>>()
                        .join(",")
                ),
                _ => error.to_string(),
            },
            _ => error.to_string(),
        };
        format!("{path}: {detail}")
    }
}

/// JavaScript's `String(value)` for an allowed value of an `enum`.
fn js_string(value: &serde_json::Value) -> String {
    match value {
        serde_json::Value::String(text) => text.clone(),
        other => Json::from(other.clone()).to_json_text(),
    }
}

/// The pointer of the schema object that holds the keyword `pointer` names.
fn parent_pointer(pointer: &str) -> Option<&str> {
    pointer.rfind('/').map(|at| &pointer[..at])
}

/// Follow a JSON pointer through a schema.
fn lookup<'a>(root: &'a Json, pointer: &str) -> Option<&'a Json> {
    let mut value = root;
    for segment in pointer.split('/').skip(1) {
        let key = segment.replace("~1", "/").replace("~0", "~");
        value = match value {
            Json::Object(_) => value.get(&key)?,
            Json::Array(items) => items.get(key.parse::<usize>().ok()?)?,
            _ => return None,
        };
    }
    Some(value)
}

const COMPOSITION_KEYWORDS: [&str; 3] = ["allOf", "anyOf", "oneOf"];

/// Every object-field path `schema` declares, through nested `properties` and through
/// `allOf`, `anyOf` and `oneOf` branches. `None` when the schema declares no object shape
/// at its root: such an output is read without a contract.
pub fn declared_output_paths(schema: &Json) -> Option<Vec<Vec<String>>> {
    let has_shape = schema
        .get("properties")
        .is_some_and(|value| value.as_object().is_some())
        || COMPOSITION_KEYWORDS
            .iter()
            .any(|keyword| schema.get(keyword).is_some_and(|v| v.as_array().is_some()));
    if !has_shape {
        return None;
    }
    let mut paths = Vec::new();
    collect_paths(schema, &mut Vec::new(), &mut paths);
    Some(paths)
}

fn collect_paths(schema: &Json, prefix: &mut Vec<String>, paths: &mut Vec<Vec<String>>) {
    // Below the root, only an object-typed (or untyped) schema can hold fields.
    if !prefix.is_empty() {
        match schema.get("type") {
            None => {}
            Some(Json::String(name)) if name == "object" => {}
            Some(Json::Array(names))
                if names.iter().any(|name| name.as_str() == Some("object")) => {}
            Some(_) => return,
        }
    }
    if let Some(properties) = schema.get("properties").and_then(Json::as_object) {
        for (key, child) in properties {
            prefix.push(key.clone());
            if !paths.contains(prefix) {
                paths.push(prefix.clone());
            }
            if child.as_object().is_some() {
                collect_paths(child, prefix, paths);
            }
            prefix.pop();
        }
    }
    for keyword in COMPOSITION_KEYWORDS {
        if let Some(branches) = schema.get(keyword).and_then(Json::as_array) {
            for branch in branches {
                if branch.as_object().is_some() {
                    collect_paths(branch, prefix, paths);
                }
            }
        }
    }
}

/// Check the reserved top-level `metrics` key of a result: when present it must be a list
/// of well-formed metric records, with `metric_dimensions` holding one entry per record
/// (`metricOutputSchema` in the workflow contract). Returns
/// one `/<path>: <message>` line per fault; empty when there is no `metrics` key or it is
/// well formed. The rules are the reference's; the wording of the generic faults is close
/// to, not copied from, the library the reference uses.
pub fn validate_metric_records(value: &Json) -> Vec<String> {
    let Some(metrics) = value.get("metrics") else {
        return Vec::new();
    };
    let mut faults = Vec::new();
    let mut record_count = None;
    match metrics.as_array() {
        Some(records) => {
            record_count = Some(records.len());
            for (index, record) in records.iter().enumerate() {
                check_metric_record(record, &format!("metrics/{index}"), &mut faults);
            }
        }
        None => faults.push(expected("metrics", "array", metrics)),
    }
    if let Some(dimensions) = value.get("metric_dimensions") {
        match dimensions.as_array() {
            Some(entries) => {
                for (index, entry) in entries.iter().enumerate() {
                    check_metric_dimensions(
                        entry,
                        &format!("metric_dimensions/{index}"),
                        &mut faults,
                    );
                }
                if record_count.is_some_and(|count| count != entries.len()) {
                    faults.push(
                        "/metric_dimensions: must hold one entry per record in metrics".to_owned(),
                    );
                }
            }
            None => faults.push(expected("metric_dimensions", "array", dimensions)),
        }
    }
    faults
}

fn type_name(value: &Json) -> &'static str {
    match value {
        Json::Null => "null",
        Json::Bool(_) => "boolean",
        Json::Number(_) => "number",
        Json::String(_) => "string",
        Json::Array(_) => "array",
        Json::Object(_) => "object",
    }
}

fn expected(path: &str, wanted: &str, got: &Json) -> String {
    format!(
        "/{path}: Invalid input: expected {wanted}, received {}",
        type_name(got)
    )
}

fn chars_in(text: &str, allowed: impl Fn(char) -> bool, min: usize, max: usize) -> bool {
    let count = text.chars().count();
    count >= min && count <= max && text.chars().all(allowed)
}

fn is_metric_name(text: &str) -> bool {
    !text.is_empty()
        && text.split('.').all(|segment| {
            !segment.is_empty()
                && segment
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
        })
}

fn is_run_id(text: &str) -> bool {
    let hex = |part: &str| {
        part.chars()
            .all(|c| c.is_ascii_digit() || ('a'..='f').contains(&c))
    };
    if text.len() == 32 {
        return hex(text);
    }
    let parts: Vec<&str> = text.split('-').collect();
    parts.len() == 5
        && parts
            .iter()
            .zip([8, 4, 4, 4, 12])
            .all(|(part, length)| part.len() == length && hex(part))
}

/// An ISO 8601 date-time with a zone: `YYYY-MM-DDTHH:MM[:SS[.fff]]` then `Z` or `±HH:MM`.
fn is_offset_time(text: &str) -> bool {
    let bytes = text.as_bytes();
    let digits = |from: usize, to: usize| {
        bytes
            .get(from..to)
            .is_some_and(|part| part.iter().all(u8::is_ascii_digit))
    };
    let is = |at: usize, byte: u8| bytes.get(at) == Some(&byte);
    if !(digits(0, 4)
        && is(4, b'-')
        && digits(5, 7)
        && is(7, b'-')
        && digits(8, 10)
        && is(10, b'T'))
    {
        return false;
    }
    if !(digits(11, 13) && is(13, b':') && digits(14, 16)) {
        return false;
    }
    let mut at = 16;
    if is(at, b':') {
        if !digits(at + 1, at + 3) {
            return false;
        }
        at += 3;
        if is(at, b'.') {
            let start = at + 1;
            at = start;
            while bytes.get(at).is_some_and(u8::is_ascii_digit) {
                at += 1;
            }
            if at == start {
                return false;
            }
        }
    }
    match bytes.get(at) {
        Some(b'Z') => at + 1 == bytes.len(),
        Some(b'+' | b'-') => {
            digits(at + 1, at + 3)
                && is(at + 3, b':')
                && digits(at + 4, at + 6)
                && at + 6 == bytes.len()
        }
        _ => false,
    }
}

fn check_metric_record(record: &Json, path: &str, faults: &mut Vec<String>) {
    let Some(members) = record.as_object() else {
        faults.push(expected(path, "object", record));
        return;
    };
    let kind = record.get("kind").and_then(Json::as_str);
    if !matches!(kind, Some("count" | "score")) {
        faults.push(format!("/{path}/kind: Invalid input"));
        return;
    }
    let is_score = kind == Some("score");
    for (key, _) in members {
        let known = matches!(
            key.as_str(),
            "name"
                | "unit"
                | "subject"
                | "kind"
                | "value"
                | "at"
                | "runs"
                | "instrument"
                | "instrument_node"
        ) || (is_score && key == "calibrates");
        if !known {
            faults.push(format!("/{path}: Unrecognized key: \"{key}\""));
        }
    }
    let name_rule = "must be dot-separated lowercase segments of [a-z0-9_]";
    let check_name = |key: &str, required: bool, faults: &mut Vec<String>| match record.get(key) {
        Some(Json::String(text)) => {
            if text.chars().count() > 128 {
                faults.push(format!(
                    "/{path}/{key}: Too big: expected string to have <=128 characters"
                ));
            }
            if !is_metric_name(text) {
                faults.push(format!("/{path}/{key}: {name_rule}"));
            }
        }
        Some(other) => faults.push(expected(&format!("{path}/{key}"), "string", other)),
        None if required => faults.push(expected(&format!("{path}/{key}"), "string", &Json::Null)),
        None => {}
    };
    check_name("name", true, faults);
    if is_score {
        check_name("calibrates", false, faults);
    }
    match record.get("unit") {
        Some(Json::String(text)) => {
            let allowed = |c: char| {
                c.is_ascii_lowercase()
                    || c.is_ascii_digit()
                    || matches!(c, '_' | '%' | '/' | '.' | '-')
            };
            if !chars_in(text, allowed, 1, 32) {
                faults.push(format!(
                    "/{path}/unit: must be 1-32 characters of [a-z0-9_%/.-]"
                ));
            }
        }
        Some(other) => faults.push(expected(&format!("{path}/unit"), "string", other)),
        None => faults.push(expected(&format!("{path}/unit"), "string", &Json::Null)),
    }
    match record.get("subject") {
        Some(Json::Null) => {}
        Some(Json::String(text)) => {
            if text.chars().count() > 256 {
                faults.push(format!(
                    "/{path}/subject: Too big: expected string to have <=256 characters"
                ));
            }
        }
        Some(other) => faults.push(expected(&format!("{path}/subject"), "string", other)),
        None => faults.push(format!(
            "/{path}/subject: Invalid input: expected string, received undefined"
        )),
    }
    match record.get("value") {
        Some(Json::Number(number)) => {
            if !is_score && number.as_f64().is_some_and(|value| value < 0.0) {
                faults.push(format!(
                    "/{path}/value: Too small: expected number to be >=0"
                ));
            }
        }
        Some(other) => faults.push(expected(&format!("{path}/value"), "number", other)),
        None => faults.push(format!(
            "/{path}/value: Invalid input: expected number, received undefined"
        )),
    }
    match record.get("at") {
        None => {}
        Some(Json::String(text)) if is_offset_time(text) => {}
        Some(Json::String(_)) => {
            faults.push(format!("/{path}/at: must be an ISO time with an offset"))
        }
        Some(other) => faults.push(expected(&format!("{path}/at"), "string", other)),
    }
    match record.get("runs") {
        None => {}
        Some(Json::Array(ids)) => {
            if ids.is_empty() {
                faults.push(format!(
                    "/{path}/runs: Too small: expected array to have >=1 items"
                ));
            }
            if ids.len() > 20 {
                faults.push(format!(
                    "/{path}/runs: Too big: expected array to have <=20 items"
                ));
            }
            for (index, id) in ids.iter().enumerate() {
                match id.as_str() {
                    Some(text) if is_run_id(text) => {}
                    Some(_) => faults.push(format!("/{path}/runs/{index}: must be a run id")),
                    None => faults.push(expected(&format!("{path}/runs/{index}"), "string", id)),
                }
            }
            let repeated = ids
                .iter()
                .enumerate()
                .any(|(index, id)| ids[..index].contains(id));
            if repeated {
                faults.push(format!("/{path}/runs: must not repeat a run id"));
            }
        }
        Some(other) => faults.push(expected(&format!("{path}/runs"), "array", other)),
    }
    match record.get("instrument") {
        None => {}
        Some(Json::String(text)) => {
            let allowed = |c: char| {
                c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | ':' | '@' | '/' | '-')
            };
            if !chars_in(text, allowed, 1, 128) {
                faults.push(format!(
                    "/{path}/instrument: must be 1-128 characters of [A-Za-z0-9_.:@/-]"
                ));
            }
        }
        Some(other) => faults.push(expected(&format!("{path}/instrument"), "string", other)),
    }
    match record.get("instrument_node") {
        None => {}
        Some(Json::String(text)) => {
            let count = text.chars().count();
            if count < 1 {
                faults.push(format!(
                    "/{path}/instrument_node: Too small: expected string to have >=1 characters"
                ));
            }
            if count > 255 {
                faults.push(format!(
                    "/{path}/instrument_node: Too big: expected string to have <=255 characters"
                ));
            }
        }
        Some(other) => faults.push(expected(
            &format!("{path}/instrument_node"),
            "string",
            other,
        )),
    }
}

fn check_metric_dimensions(entry: &Json, path: &str, faults: &mut Vec<String>) {
    let Some(members) = entry.as_object() else {
        faults.push(expected(path, "object", entry));
        return;
    };
    for (key, value) in members {
        let mut letters = key.chars();
        let key_fits = letters.next().is_some_and(|c| c.is_ascii_lowercase())
            && letters.clone().count() <= 31
            && letters.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_');
        if !key_fits {
            faults.push(format!(
                "/{path}/{key}: must be a lowercase letter, then up to 31 lowercase letters, digits or underscores"
            ));
        }
        match value.as_str() {
            Some(text) => {
                let allowed = |c: char| {
                    c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | ':' | '@' | '/' | '-')
                };
                if !chars_in(text, allowed, 1, 64) {
                    faults.push(format!(
                        "/{path}/{key}: must be 1-64 characters of [A-Za-z0-9_.:@/-]"
                    ));
                }
            }
            None => faults.push(expected(&format!("{path}/{key}"), "string", value)),
        }
    }
    if members.len() > 8 {
        faults.push(format!("/{path}: must hold at most 8 dimensions"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn json(text: &str) -> Json {
        Json::parse(text).unwrap_or_else(|error| panic!("{text}: {error}"))
    }

    fn compiled(text: &str) -> OutputSchema {
        OutputSchema::compile(&json(text)).unwrap_or_else(|error| panic!("{text}: {error}"))
    }

    const VERDICT: &str = r#"{
        "type": "object",
        "description": "the verdict",
        "properties": {
            "outcome": { "type": "string", "enum": ["approve", "return"] },
            "round": { "type": "integer" },
            "note": { "type": ["string", "null"] },
            "nested": { "type": "object", "properties": { "deep": { "type": "string" } } },
            "list": { "type": "array", "items": { "type": "object", "properties": { "inner": {} } } }
        },
        "required": ["outcome", "round"],
        "additionalProperties": false
    }"#;

    #[test]
    fn a_fitting_value_has_no_errors() {
        let schema = compiled(VERDICT);
        assert!(
            schema
                .validate(&json(r#"{"outcome":"approve","round":1,"note":null}"#))
                .is_empty()
        );
    }

    #[test]
    fn errors_use_the_reference_wording_for_the_common_keywords() {
        let schema = compiled(VERDICT);
        let mut errors = schema.validate(&json(r#"{"outcome":"maybe","note":4,"extra":true}"#));
        errors.sort();
        assert_eq!(
            errors,
            vec![
                "(root): must NOT have additional properties ('extra'): the verdict",
                "(root): must have required property 'round' ('round')",
                "/note: must be string,null",
                "/outcome: must be equal to one of the allowed values (approve, return)",
            ]
        );
        assert_eq!(schema.validate(&json("[]")), vec!["(root): must be object"]);
        assert_eq!(
            schema.validate(&json(r#"{"outcome":"approve","round":"two"}"#)),
            vec!["/round: must be integer"]
        );
    }

    #[test]
    fn a_schema_that_does_not_compile_is_reported() {
        let error = OutputSchema::compile(&json(r#"{"type":"nonsense"}"#));
        assert!(error.is_err());
    }

    #[test]
    fn declared_paths_walk_objects_and_compositions_only() {
        let paths = compiled(VERDICT)
            .declared_paths()
            .cloned()
            .unwrap_or_default();
        let dotted: Vec<String> = paths.iter().map(|path| path.join(".")).collect();
        assert_eq!(
            dotted,
            vec!["outcome", "round", "note", "nested", "nested.deep", "list"]
        );
        let composed = json(
            r#"{"anyOf":[{"properties":{"a":{"type":"string"}}},{"properties":{"b":{"properties":{"c":{}}}}}]}"#,
        );
        let dotted: Vec<String> = declared_output_paths(&composed)
            .unwrap_or_default()
            .iter()
            .map(|path| path.join("."))
            .collect();
        assert_eq!(dotted, vec!["a", "b", "b.c"]);
        assert_eq!(declared_output_paths(&json(r#"{"type":"string"}"#)), None);
        assert_eq!(declared_output_paths(&json(r#"{"type":"object"}"#)), None);
    }

    #[test]
    fn well_formed_metrics_pass_the_gate() {
        let value = json(
            r#"{"metrics":[
                {"name":"stage.rounds","unit":"round","subject":"issue-4","kind":"count","value":2},
                {"name":"check.score","unit":"%","subject":null,"kind":"score","value":-0.5,
                 "calibrates":"stage.rounds","at":"2026-12-14T10:00:00.000Z",
                 "runs":["0123456789abcdef0123456789abcdef"],"instrument":"judge@v1"}
            ],"metric_dimensions":[{"stage":"check"},{}]}"#,
        );
        assert_eq!(validate_metric_records(&value), Vec::<String>::new());
        assert!(validate_metric_records(&json(r#"{"other":1}"#)).is_empty());
    }

    #[test]
    fn malformed_metrics_are_named_by_path() {
        let value = json(
            r#"{"metrics":[
                {"name":"Bad Name","unit":"","subject":"x","kind":"count","value":-1,"surprise":1},
                {"name":"ok","unit":"n","subject":"x","kind":"gauge","value":1},
                {"name":"ok","unit":"n","kind":"count","value":"1","at":"yesterday","runs":["x","x"]}
            ],"metric_dimensions":[{"Bad":"v"}]}"#,
        );
        let faults = validate_metric_records(&value);
        for wanted in [
            "/metrics/0: Unrecognized key: \"surprise\"",
            "/metrics/0/name: must be dot-separated lowercase segments of [a-z0-9_]",
            "/metrics/0/unit: must be 1-32 characters of [a-z0-9_%/.-]",
            "/metrics/0/value: Too small: expected number to be >=0",
            "/metrics/1/kind: Invalid input",
            "/metrics/2/subject: Invalid input: expected string, received undefined",
            "/metrics/2/value: Invalid input: expected number, received string",
            "/metrics/2/at: must be an ISO time with an offset",
            "/metrics/2/runs/0: must be a run id",
            "/metrics/2/runs: must not repeat a run id",
            "/metric_dimensions/0/Bad: must be a lowercase letter, then up to 31 lowercase letters, digits or underscores",
            "/metric_dimensions: must hold one entry per record in metrics",
        ] {
            assert!(
                faults.iter().any(|fault| fault == wanted),
                "missing {wanted} in {faults:#?}"
            );
        }
        assert_eq!(
            validate_metric_records(&json(r#"{"metrics":{}}"#)),
            vec!["/metrics: Invalid input: expected array, received object"]
        );
    }

    #[test]
    fn the_metrics_gate_runs_after_the_schema() {
        let schema = compiled(r#"{"type":"object","properties":{"metrics":{"type":"array"}}}"#);
        let faults = schema.validate(&json(r#"{"metrics":[{"kind":"nope"}]}"#));
        assert_eq!(faults, vec!["/metrics/0/kind: Invalid input"]);
    }

    #[test]
    fn offset_times_are_recognised() {
        for good in [
            "2026-12-14T10:00Z",
            "2026-12-14T10:00:00Z",
            "2026-12-14T10:00:00.123+02:00",
        ] {
            assert!(is_offset_time(good), "{good}");
        }
        for bad in [
            "2026-12-14",
            "2026-12-14T10:00:00",
            "2026-12-14T10:00:00.Z",
            "2026-12-14 10:00:00Z",
        ] {
            assert!(!is_offset_time(bad), "{bad}");
        }
    }
}
