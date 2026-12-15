use serde_json::{Map, Value};

use super::{ExprError, ExprErrorKind, NodeOutput, NodeState};
use crate::json::is_js_whitespace;

const COMPOSITION_KEYWORDS: [&str; 3] = ["allOf", "anyOf", "oneOf"];

/// The dotted paths an output schema declares, or `None` when the schema declares no object
/// shape. A reference to a path outside them is refused before the node even runs.
pub fn declared_output_paths(schema: Option<&Value>) -> Option<Vec<Vec<String>>> {
    let schema = schema?.as_object()?;
    let has_properties = schema.get("properties").is_some_and(Value::is_object);
    if !has_properties
        && !COMPOSITION_KEYWORDS
            .iter()
            .any(|k| schema.get(*k).is_some_and(Value::is_array))
    {
        return None;
    }
    let mut paths: Vec<Vec<String>> = Vec::new();
    visit(schema, &[], &mut paths);
    Some(paths)
}

fn visit(schema: &Map<String, Value>, prefix: &[String], paths: &mut Vec<Vec<String>>) {
    if !prefix.is_empty() {
        match schema.get("type") {
            None => {}
            Some(Value::String(kind)) if kind == "object" => {}
            Some(Value::Array(kinds)) if kinds.iter().any(|k| k.as_str() == Some("object")) => {}
            Some(_) => return,
        }
    }
    if let Some(properties) = schema.get("properties").and_then(Value::as_object) {
        for (key, raw) in properties {
            let mut path = prefix.to_vec();
            path.push(key.clone());
            if !paths.contains(&path) {
                paths.push(path.clone());
            }
            if let Some(child) = raw.as_object() {
                visit(child, &path, paths);
            }
        }
    }
    for keyword in COMPOSITION_KEYWORDS {
        for branch in schema
            .get(keyword)
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            if let Some(branch) = branch.as_object() {
                visit(branch, prefix, paths);
            }
        }
    }
}

/// What a field reference resolved to.
#[derive(Debug, Clone, PartialEq)]
pub enum FieldResolution {
    /// The field's value.
    Value(Value),
    /// The field is declared but absent or null, which reads as empty text.
    Empty,
}

#[derive(Clone, Copy)]
pub(crate) enum Reason {
    NotInSchema,
    Unparseable,
    ArrayAggregate,
    NonObjectIntermediate,
    MissingKey,
    ProducerNotRun,
    ProducerFailed,
    UnknownNode,
}

/// the original message for a reference that could not be read (`OutputRefError.messageFor`).
pub(crate) fn output_ref_error(
    node_id: &str,
    path_field: &str,
    reason: Reason,
    reference: &str,
    segment: Option<&str>,
    candidates: &[String],
) -> ExprError {
    let field = segment.unwrap_or(path_field);
    let is_path = segment.is_none() && path_field.contains('.');
    let noun = if is_path { "path" } else { "field" };
    let named = if is_path {
        format!("path '{path_field}'")
    } else {
        format!("'{field}'")
    };
    let subject = format!("{noun} '{field}'");
    let message = match reason {
        Reason::NotInSchema => format!(
            "'{reference}' references {subject}, which is not declared in node '{node_id}'s output_format schema. Add '{field}' to the schema (and mark it optional if it can be absent), or fix the reference."
        ),
        Reason::Unparseable => format!(
            "'{reference}' references {subject}, but node '{node_id}'s output is not a JSON object, so the {noun} cannot be read. Emit JSON containing {named}, or reference '${node_id}.output' (whole text) instead."
        ),
        Reason::ArrayAggregate => format!(
            "'{reference}' references {subject}, but node '{node_id}' is a fan-out and its output is a JSON ARRAY of per-child results (each element the child's result value, single-encoded — never a JSON string to parse again), not an object — there is no {named} on it and no producer prompt to change, because the array shape is fixed by the engine. Reference '${node_id}.output' (the whole array) and read it in a script node, which is also where a failed child's marker ({{ foundry_failed: true, error, status }}) can be handled. See the fan_out docs."
        ),
        Reason::NonObjectIntermediate => format!(
            "'{reference}' cannot read segment '{field}' because its parent is not an object. Dot paths cannot traverse scalars or arrays."
        ),
        Reason::MissingKey => format!(
            "'{reference}' references {subject}, but node '{node_id}'s JSON output has no such key. Emit '{field}' in the output, or fix the reference."
        ),
        Reason::ProducerNotRun => format!(
            "'{reference}' references {subject}, but node '{node_id}' did not run (skipped or pending), so it has no output to read. Guard this reference with a 'when:' condition, or fix the dependency."
        ),
        Reason::ProducerFailed => format!(
            "'{reference}' references {subject}, but node '{node_id}' failed, so its output cannot be trusted. Guard this reference with a 'when:' condition, or fix the failure."
        ),
        Reason::UnknownNode => {
            let hint = if candidates.is_empty() {
                String::new()
            } else {
                format!(
                    " Did you mean: {}?",
                    candidates
                        .iter()
                        .map(|c| format!("'{c}'"))
                        .collect::<Vec<_>>()
                        .join(", ")
                )
            };
            format!(
                "'{reference}' references node '{node_id}', but no node with that id has produced output at this point — the id is either unknown (a typo) or belongs to a node that has not run before this reference.{hint} Fix the id, or ensure '{node_id}' runs first (e.g. add it to depends_on)."
            )
        }
    };
    ExprError::new(ExprErrorKind::OutputRef, message)
}

/// Refuses a path that the declared paths do not hold, naming the first segment that is not
/// declared (`assertDeclaredOutputPath`).
pub(crate) fn assert_declared_path(
    paths: &[Vec<String>],
    node_id: &str,
    field: &str,
    reference: &str,
) -> Result<(), ExprError> {
    let segments: Vec<&str> = field.split('.').collect();
    for depth in 1..=segments.len() {
        let declared = paths
            .iter()
            .any(|path| path.len() == depth && path.iter().zip(&segments).all(|(a, b)| a == b));
        if !declared {
            return Err(output_ref_error(
                node_id,
                field,
                Reason::NotInSchema,
                reference,
                Some(segments[depth - 1]),
                &[],
            ));
        }
    }
    Ok(())
}

/// The JSON object a node's text output holds: the text itself, or the body of its first
/// fenced block when it has one (`parseOutputObject`).
pub(crate) fn parse_output_object(text: &str) -> Option<Map<String, Value>> {
    if text.is_empty() {
        return None;
    }
    let candidate = match fenced_body(text) {
        Some(body) if !body.is_empty() => body,
        _ => text,
    };
    match serde_json::from_str::<Value>(candidate) {
        Ok(Value::Object(map)) => Some(map),
        _ => None,
    }
}

/// The capture of `/^[\s\S]*?```(?:json)?\s*\n([\s\S]*?)\n\s*```[\s\S]*$/`.
fn fenced_body(text: &str) -> Option<&str> {
    let skip_space = |from: usize| {
        from + text[from..]
            .chars()
            .take_while(|c| is_js_whitespace(*c))
            .map(char::len_utf8)
            .sum::<usize>()
    };
    let mut search = 0;
    while let Some(found) = text[search..].find("```") {
        let open = search + found;
        let mut after = open + 3;
        if text[after..].starts_with("json") {
            after += 4;
        }
        let space_end = skip_space(after);
        // `\s*\n` is greedy, so the last newline of the whitespace run is tried first.
        let newlines: Vec<usize> = text[after..space_end]
            .match_indices('\n')
            .map(|(i, _)| after + i)
            .collect();
        for newline in newlines.into_iter().rev() {
            let start = newline + 1;
            let closing = text[start..]
                .match_indices('\n')
                .map(|(i, _)| start + i)
                .find(|at| text[skip_space(at + 1)..].starts_with("```"));
            if let Some(end) = closing {
                return Some(&text[start..end]);
            }
        }
        search = open + 1;
        while !text.is_char_boundary(search) {
            search += 1;
        }
    }
    None
}

/// Reads a dotted field of a node's output.
///
/// The reference is the text as it was written (`$node.output.a.b`), quoted in the error. A
/// node that did not run or failed is an error; a node with declared paths refuses a path
/// outside them and reads an absent or null value as empty.
pub fn resolve_output_field(
    output: &NodeOutput,
    node_id: &str,
    field: &str,
    reference: &str,
) -> Result<FieldResolution, ExprError> {
    match output.state {
        NodeState::Skipped | NodeState::Pending => {
            return Err(output_ref_error(
                node_id,
                field,
                Reason::ProducerNotRun,
                reference,
                None,
                &[],
            ));
        }
        NodeState::Failed => {
            return Err(output_ref_error(
                node_id,
                field,
                Reason::ProducerFailed,
                reference,
                None,
                &[],
            ));
        }
        NodeState::Completed => {}
    }
    if let Some(paths) = &output.declared_paths {
        assert_declared_path(paths, node_id, field, reference)?;
    }
    let structured = output.structured.as_ref().and_then(Value::as_object);
    let parsed;
    let root = match structured {
        Some(root) => root,
        None => match parse_output_object(&output.output) {
            Some(map) => {
                parsed = map;
                &parsed
            }
            None => {
                let reason = match serde_json::from_str::<Value>(&output.output) {
                    Ok(Value::Array(_)) => Reason::ArrayAggregate,
                    _ => Reason::Unparseable,
                };
                return Err(output_ref_error(
                    node_id,
                    field,
                    reason,
                    reference,
                    None,
                    &[],
                ));
            }
        },
    };
    let segments: Vec<&str> = field.split('.').collect();
    let declared = output.declared_paths.is_some();
    let absent_is_empty = declared || (structured.is_some() && segments.len() == 1);
    let mut object = Some(root);
    let mut value = &Value::Null;
    for segment in segments {
        let Some(current) = object else {
            return Err(output_ref_error(
                node_id,
                field,
                Reason::NonObjectIntermediate,
                reference,
                Some(segment),
                &[],
            ));
        };
        match current.get(segment) {
            None if absent_is_empty => return Ok(FieldResolution::Empty),
            None => {
                return Err(output_ref_error(
                    node_id,
                    field,
                    Reason::MissingKey,
                    reference,
                    Some(segment),
                    &[],
                ));
            }
            Some(found) => value = found,
        }
        if declared && value.is_null() {
            return Ok(FieldResolution::Empty);
        }
        object = value.as_object();
    }
    Ok(FieldResolution::Value(value.clone()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn declared_paths_follow_object_properties_and_compositions() {
        let schema = json!({
            "type": "object",
            "properties": {
                "outcome": {"type": "string"},
                "limit": {"type": "object", "properties": {"state": {"type": "string"}}},
                "list": {"type": "array", "items": {"properties": {"x": {}}}},
                "loose": {"properties": {"inner": {}}}
            },
            "anyOf": [{"properties": {"extra": {"type": "string"}}}]
        });
        let paths = declared_output_paths(Some(&schema)).unwrap_or_default();
        let joined: Vec<String> = paths.iter().map(|p| p.join(".")).collect();
        assert_eq!(
            joined,
            [
                "outcome",
                "limit",
                "limit.state",
                "list",
                "loose",
                "loose.inner",
                "extra"
            ]
        );
        assert_eq!(
            declared_output_paths(Some(&json!({"type": "string"}))),
            None
        );
        assert_eq!(declared_output_paths(None), None);
    }

    #[test]
    fn a_field_is_read_from_text_or_from_a_fenced_block() {
        let plain = NodeOutput::completed(r#"{"state":"used_up","n":2,"deep":{"a":null}}"#);
        assert_eq!(
            resolve_output_field(&plain, "limit", "state", "$limit.output.state"),
            Ok(FieldResolution::Value(json!("used_up")))
        );
        assert_eq!(
            resolve_output_field(&plain, "limit", "deep.a", "$limit.output.deep.a"),
            Ok(FieldResolution::Value(Value::Null))
        );
        let fenced = NodeOutput::completed("Here it is:\n```json\n{\"ok\": true}\n```\nDone.");
        assert_eq!(
            resolve_output_field(&fenced, "n", "ok", "$n.output.ok"),
            Ok(FieldResolution::Value(json!(true)))
        );
    }

    // Messages from `OutputRefError.messageFor` in `output-ref.ts`.
    #[test]
    fn failures_carry_foundrys_messages() {
        let text = NodeOutput::completed("not json");
        let error = resolve_output_field(&text, "n", "a", "$n.output.a").unwrap_err();
        assert_eq!(
            error.message,
            "'$n.output.a' references field 'a', but node 'n's output is not a JSON object, so the field cannot be read. Emit JSON containing 'a', or reference '$n.output' (whole text) instead."
        );
        let object = NodeOutput::completed(r#"{"a":1}"#);
        let error = resolve_output_field(&object, "n", "b", "$n.output.b").unwrap_err();
        assert_eq!(
            error.message,
            "'$n.output.b' references field 'b', but node 'n's JSON output has no such key. Emit 'b' in the output, or fix the reference."
        );
        let error = resolve_output_field(&object, "n", "a.b", "$n.output.a.b").unwrap_err();
        assert_eq!(
            error.message,
            "'$n.output.a.b' cannot read segment 'b' because its parent is not an object. Dot paths cannot traverse scalars or arrays."
        );
        let skipped = NodeOutput::without_output(NodeState::Skipped);
        let error = resolve_output_field(&skipped, "n", "a.b", "$n.output.a.b").unwrap_err();
        assert_eq!(
            error.message,
            "'$n.output.a.b' references path 'a.b', but node 'n' did not run (skipped or pending), so it has no output to read. Guard this reference with a 'when:' condition, or fix the dependency."
        );
    }

    #[test]
    fn declared_paths_refuse_unknown_fields_and_read_absent_ones_as_empty() {
        let mut output = NodeOutput::completed(r#"{"a":null}"#);
        output.declared_paths = Some(vec![vec!["a".to_string()], vec!["b".to_string()]]);
        assert_eq!(
            resolve_output_field(&output, "n", "a", "$n.output.a"),
            Ok(FieldResolution::Empty)
        );
        assert_eq!(
            resolve_output_field(&output, "n", "b", "$n.output.b"),
            Ok(FieldResolution::Empty)
        );
        let error = resolve_output_field(&output, "n", "c", "$n.output.c").unwrap_err();
        assert_eq!(
            error.message,
            "'$n.output.c' references field 'c', which is not declared in node 'n's output_format schema. Add 'c' to the schema (and mark it optional if it can be absent), or fix the reference."
        );
    }
}
