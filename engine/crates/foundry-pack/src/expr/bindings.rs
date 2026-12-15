use serde_json::{Map, Value};

use super::output::{Reason, output_ref_error};
use super::scan::{find_similar, whole_inputs_ref, whole_output_ref};
use super::template::{Surface, substitute};
use super::{
    ExprError, ExprErrorKind, FieldResolution, NodeOutput, NodeState, Scope, input_value,
    resolve_output_field,
};
use crate::json::{canonical_text, js_trim};
use crate::model::{Node, NodeKind, Runtime};
use crate::read::input_env_key;

/// Whether a `with:` value is a `{ from, if_skipped? }` directive (`isBindingDirective`).
pub(crate) fn is_directive(value: &Value) -> bool {
    value
        .as_object()
        .is_some_and(|map| map.get("from").is_some_and(Value::is_string))
}

/// The logical value of a whole `$node.output[.field]` reference (`wholeRefLogicalValue`).
fn whole_ref_value(
    producer: &NodeOutput,
    id: &str,
    field: Option<&str>,
    reference: &str,
) -> Result<Value, ExprError> {
    let Some(field) = field else {
        if producer.state == NodeState::Failed {
            return Err(ExprError::new(
                ExprErrorKind::Binding,
                format!(
                    "Binding value '${id}.output' references node '{id}', but it failed ({}), so its output cannot be trusted. Fix the failure, or guard the referencing node with a 'when:' condition that excludes the failed branch.",
                    producer.error.as_deref().unwrap_or_default()
                ),
            ));
        }
        return Ok(producer
            .structured
            .clone()
            .unwrap_or_else(|| Value::String(producer.output.clone())));
    };
    Ok(
        match resolve_output_field(producer, id, field, reference)? {
            FieldResolution::Empty => Value::String(String::new()),
            FieldResolution::Value(value) => value,
        },
    )
}

/// Resolves one value of a `with:` map or of an include's inputs.
///
/// Anything but a string is itself. A string that is exactly `$INPUTS.<name>` or exactly one
/// `$node.output[.field]` is the logical value it names, so an object stays an object. Any
/// other string is a template. With `strict`, a whole reference to a node that has no output
/// yet is an error instead of empty text.
pub fn resolve_value(raw: &Value, scope: &dyn Scope, strict: bool) -> Result<Value, ExprError> {
    let Value::String(text) = raw else {
        return Ok(raw.clone());
    };
    if let Some(name) = whole_inputs_ref(text) {
        return input_value(name, scope.inputs()).cloned();
    }
    if let Some((id, field)) = whole_output_ref(text) {
        if let Some(producer) = scope.node(id) {
            return whole_ref_value(producer, id, field, js_trim(text));
        }
        let candidates = find_similar(id, &scope.node_ids());
        if let Some(field) = field {
            return Err(output_ref_error(
                id,
                field,
                Reason::UnknownNode,
                js_trim(text),
                None,
                &candidates,
            ));
        }
        if strict {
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
            return Err(ExprError::new(
                ExprErrorKind::Binding,
                format!(
                    "Binding value '${id}.output' references node '{id}', but no node with that id has produced output at this point — the id is either unknown (a typo) or belongs to a node that has not run before this reference.{hint} Fix the id, or add '{id}' to depends_on."
                ),
            ));
        }
    }
    Ok(Value::String(
        substitute(text, scope, Surface::Prompt)?.text,
    ))
}

/// Resolves a `{ from, if_skipped? }` directive (`resolveBindingDirective`).
fn resolve_directive(
    consumer: &str,
    name: &str,
    directive: &Map<String, Value>,
    scope: &dyn Scope,
) -> Result<Value, ExprError> {
    let from = directive
        .get("from")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let Some((id, field)) = whole_output_ref(from) else {
        return Err(ExprError::new(
            ExprErrorKind::Binding,
            format!(
                "Node '{consumer}' binding '{name}': 'from' must be exactly one whole '$node.output' or '$node.output.field' reference, got '{from}'."
            ),
        ));
    };
    let producer = scope
        .node(id)
        .filter(|p| !matches!(p.state, NodeState::Skipped | NodeState::Pending));
    let Some(producer) = producer else {
        return match directive.get("if_skipped") {
            Some(fallback) => Ok(fallback.clone()),
            None => Err(ExprError::new(
                ExprErrorKind::Binding,
                format!(
                    "Node '{consumer}' binding '{name}' reads '{from}', but node '{id}' did not run (skipped or pending), so it has no output to read. Declare 'if_skipped:' on the binding to supply a default for that branch, or guard '{consumer}' with a 'when:' condition."
                ),
            )),
        };
    };
    if producer.state == NodeState::Failed {
        return Err(ExprError::new(
            ExprErrorKind::Binding,
            format!(
                "Node '{consumer}' binding '{name}' reads '{from}', but node '{id}' failed ({}), so its output cannot be trusted. A binding never falls back to 'if_skipped' for a failed producer — fix the failure, or guard '{consumer}' with a 'when:' condition that excludes the failed branch.",
                producer.error.as_deref().unwrap_or_default()
            ),
        ));
    }
    whole_ref_value(producer, id, field, js_trim(from))
}

/// Resolves a node's `with:` map into logical values, in the map's order.
pub fn resolve_bindings(
    consumer: &str,
    with: &Map<String, Value>,
    scope: &dyn Scope,
) -> Result<Map<String, Value>, ExprError> {
    let mut resolved = Map::new();
    for (name, raw) in with {
        let value = if is_directive(raw) {
            resolve_directive(
                consumer,
                name,
                raw.as_object().unwrap_or(&Map::new()),
                scope,
            )?
        } else if raw.is_object() {
            return Err(ExprError::new(
                ExprErrorKind::Binding,
                format!(
                    "Node '{consumer}' binding '{name}': an object value must be a binding directive {{ from: '$node.output[.field]', if_skipped?: <value> }}. Use a string, number, boolean, null, or array for a literal value."
                ),
            ));
        } else {
            resolve_value(raw, scope, true)?
        };
        resolved.insert(name.clone(), value);
    }
    Ok(resolved)
}

/// Whether an include forwarded a pack setting the run does not have: such a value names
/// nothing and is left out (`isAbsentInputForward`).
fn is_absent_forward(
    name: &str,
    value: &Value,
    run_inputs: &Map<String, Value>,
    forwarded: &[String],
) -> bool {
    forwarded.iter().any(|f| f == name)
        && value.as_str().and_then(whole_inputs_ref) == Some(name)
        && !run_inputs.contains_key(name)
}

/// The inputs an agent node's prompt reads as `$INPUTS.<name>`: the run's inputs, with the
/// node's own bindings over them.
///
/// For an included node the own bindings are the ones it had as a command node of its block;
/// for a command node of the workflow itself they are its `with:`.
pub fn agent_inputs(node: &Node, scope: &dyn Scope) -> Result<Map<String, Value>, ExprError> {
    let own = match &node.composed {
        Some(composed) => &composed.bindings,
        None => &node.with,
    };
    let mut inputs = scope.inputs().clone();
    for (name, value) in resolve_bindings(&node.id, own, scope)? {
        inputs.insert(name, value);
    }
    Ok(inputs)
}

/// The `INPUTS_<NAME>` variables a node's process receives, in the order Legacy sets them: the
/// run's inputs, then what an include passed to the node's block, then the `with:` of a script
/// node, the nearest winning.
pub fn input_env_vars(node: &Node, scope: &dyn Scope) -> Result<Vec<(String, String)>, ExprError> {
    let mut env: Vec<(String, String)> = Vec::new();
    let mut set =
        |key: String, value: String| match env.iter_mut().find(|(existing, _)| *existing == key) {
            Some(entry) => entry.1 = value,
            None => env.push((key, value)),
        };
    let run_inputs = scope.inputs();
    for (name, value) in run_inputs {
        set(input_env_key(name), canonical_text(value));
    }
    let own_with = match &node.kind {
        NodeKind::Exec { runtime, .. } if *runtime != Runtime::Sh && !node.with.is_empty() => {
            Some(&node.with)
        }
        _ => None,
    };
    if let Some(composed) = &node.composed {
        for (name, value) in &composed.inputs {
            if own_with.is_some_and(|with| with.contains_key(name))
                || is_absent_forward(name, value, run_inputs, &composed.forwarded)
            {
                continue;
            }
            let text = match value {
                Value::String(template) => substitute(template, scope, Surface::Prompt)?.text,
                directive if is_directive(directive) => canonical_text(&resolve_directive(
                    &node.id,
                    name,
                    directive.as_object().unwrap_or(&Map::new()),
                    scope,
                )?),
                other => canonical_text(other),
            };
            set(input_env_key(name), text);
        }
    }
    if let Some(with) = own_with {
        for (name, value) in resolve_bindings(&node.id, with, scope)? {
            set(input_env_key(&name), canonical_text(&value));
        }
    }
    Ok(env)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::expr::MapScope;
    use serde_json::json;

    fn scope() -> MapScope {
        let mut scope = MapScope::default();
        scope
            .inputs
            .insert("change".to_string(), json!("https://example.test/pull/7"));
        scope.inputs.insert("land-on".to_string(), json!("main"));
        scope.nodes.push((
            "limit".to_string(),
            NodeOutput::completed(r#"{"state":"ok","rounds":2}"#),
        ));
        scope.nodes.push((
            "verdict".to_string(),
            NodeOutput {
                structured: Some(json!({"outcome": "approve", "findings": []})),
                ..NodeOutput::completed(r#"{"outcome":"approve","findings":[]}"#)
            },
        ));
        scope.nodes.push((
            "exhausted".to_string(),
            NodeOutput::without_output(NodeState::Skipped),
        ));
        scope
            .nodes
            .push(("broken".to_string(), NodeOutput::failed("exit 2")));
        scope
            .variables
            .insert("WORKFLOW_ID".to_string(), "run-9".to_string());
        scope
    }

    fn with(value: Value) -> Map<String, Value> {
        value.as_object().cloned().unwrap_or_default()
    }

    #[test]
    fn whole_references_keep_their_logical_value_and_templates_become_text() {
        let resolved = resolve_bindings(
            "end",
            &with(json!({
                "stage": "stage-check",
                "last": "$verdict.output",
                "limit": " $limit.output ",
                "rounds": "$limit.output.rounds",
                "change": "$INPUTS.change",
                "returned": "At $INPUTS.change: $verdict.output.outcome ($limit.output.rounds)",
                "exhausted": {"from": "$exhausted.output", "if_skipped": ""},
                "n": 3
            })),
            &scope(),
        );
        assert_eq!(
            resolved.map(Value::Object),
            Ok(json!({
                "stage": "stage-check",
                "last": {"outcome": "approve", "findings": []},
                "limit": "{\"state\":\"ok\",\"rounds\":2}",
                "rounds": 2,
                "change": "https://example.test/pull/7",
                "returned": "At https://example.test/pull/7: approve (2)",
                "exhausted": "",
                "n": 3
            }))
        );
    }

    // Messages from `dag/references.ts`.
    #[test]
    fn binding_failures_carry_foundrys_messages() {
        let error = |value: Value| {
            resolve_bindings("end", &with(value), &scope())
                .unwrap_err()
                .message
        };
        assert_eq!(
            error(json!({"x": {"from": "$exhausted.output"}})),
            "Node 'end' binding 'x' reads '$exhausted.output', but node 'exhausted' did not run (skipped or pending), so it has no output to read. Declare 'if_skipped:' on the binding to supply a default for that branch, or guard 'end' with a 'when:' condition."
        );
        assert_eq!(
            error(json!({"x": {"from": "$broken.output", "if_skipped": ""}})),
            "Node 'end' binding 'x' reads '$broken.output', but node 'broken' failed (exit 2), so its output cannot be trusted. A binding never falls back to 'if_skipped' for a failed producer — fix the failure, or guard 'end' with a 'when:' condition that excludes the failed branch."
        );
        assert_eq!(
            error(json!({"x": {"from": "see $limit.output"}})),
            "Node 'end' binding 'x': 'from' must be exactly one whole '$node.output' or '$node.output.field' reference, got 'see $limit.output'."
        );
        assert_eq!(
            error(json!({"x": {"a": 1}})),
            "Node 'end' binding 'x': an object value must be a binding directive { from: '$node.output[.field]', if_skipped?: <value> }. Use a string, number, boolean, null, or array for a literal value."
        );
        assert_eq!(
            error(json!({"x": "$limt.output"})),
            "Binding value '$limt.output' references node 'limt', but no node with that id has produced output at this point — the id is either unknown (a typo) or belongs to a node that has not run before this reference. Did you mean: 'limit'? Fix the id, or add 'limt' to depends_on."
        );
        assert_eq!(
            error(json!({"x": "$broken.output"})),
            "Binding value '$broken.output' references node 'broken', but it failed (exit 2), so its output cannot be trusted. Fix the failure, or guard the referencing node with a 'when:' condition that excludes the failed branch."
        );
    }
}
