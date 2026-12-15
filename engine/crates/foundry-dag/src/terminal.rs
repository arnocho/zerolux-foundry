//! workflows/src/{completed-outcome,completed-asks,dag/run-terminal,executor-shared}.ts
use crate::{Completion, Error, gate::State};
use foundry_pack::{
    Returns, Workflow,
    expr::{self, FieldResolution, NodeState, Scope},
};
use foundry_runner::{Json, NodeReport, NodeStatus, ProviderFailure, schema::OutputSchema};
use serde_json::{Value, json};
use std::collections::HashSet;

fn asks(r: &Returns, value: Value) -> Result<Vec<Value>, String> {
    if value.is_null() {
        return Ok(vec![]);
    }
    let schema = OutputSchema::compile(&foundry_pack::asks_schema(r.options.as_deref()).into())
        .map_err(|e| e.to_string())?;
    if let Some(e) = schema.validate(&Json::from(value.clone())).first() {
        return Err(e.clone());
    }
    let Value::Array(mut list) = value else {
        return Err("is not a list of asks".into());
    };
    for (i, ask) in list.iter_mut().enumerate() {
        if let Some(opts) = &r.options {
            ask["options"] = json!(opts)
        }
        let mut ids = HashSet::new();
        for (j, opt) in ask["options"].as_array().into_iter().flatten().enumerate() {
            let id = opt["id"].as_str().unwrap_or_default();
            if id == "other" {
                return Err(format!(
                    "[{i}].options[{j}].id 'other' is reserved: every ask offers it"
                ));
            }
            if !ids.insert(id) {
                return Err(format!(
                    "[{i}].options[{j}].id '{id}' is declared more than once"
                ));
            }
        }
        let rec = &ask["recommendation"];
        if let Some(id) = rec["option"].as_str() {
            if !ids.contains(id) {
                return Err(format!("[{i}].recommendation.option '{id}' is not offered"));
            }
        } else if !rec.is_null() {
            ask["no_recommendation"] = rec["why"].clone();
            ask["recommendation"] = Value::Null;
        }
    }
    Ok(list)
}

pub(crate) fn finish(
    w: &Workflow,
    s: &State,
    reports: &[(String, NodeReport)],
) -> Result<Completion, Error> {
    let mut blocked = HashSet::new();
    let mut failures = Vec::new();
    let mut roots: Vec<Option<ProviderFailure>> = vec![];
    let mut completed = 0;
    for (id, r) in reports {
        let inherited = w
            .node(id)
            .is_some_and(|n| n.depends_on.iter().any(|d| blocked.contains(d)));
        if inherited || r.status == NodeStatus::Failed {
            blocked.insert(id.clone());
        }
        if r.completed() {
            completed += 1
        }
        if let Some(f) = &r.failure {
            failures.push((id, f.kind.as_str(), &f.message));
            if !inherited {
                roots.push(f.provider.clone());
            }
        }
    }
    let name = &w.name;
    if completed == 0 || !failures.is_empty() {
        let message = if failures.is_empty() {
            format!(
                "DAG workflow '{name}' completed with no successful nodes. Check node conditions, trigger rules, and upstream failures."
            )
        } else if completed == 0 {
            let nodes = failures
                .iter()
                .map(|(id, k, _)| format!("{id} ({k})"))
                .collect::<Vec<_>>()
                .join(", ");
            let skipped = s.skips.len();
            format!(
                "DAG workflow '{name}' failed: node{} {nodes} failed. {skipped} downstream node{} skipped.",
                if failures.len() > 1 { "s" } else { "" },
                if skipped == 1 { " was" } else { "s were" }
            )
        } else {
            let detail = failures
                .iter()
                .map(|(id, k, e)| format!("'{id}' ({k}): {e}"))
                .collect::<Vec<_>>()
                .join("; ");
            format!("DAG workflow '{name}' completed with failures: {detail}")
        };
        return Err(Error::Nodes { message, roots });
    }
    let mut end = Completion::default();
    let Some(r) = &w.returns else { return Ok(end) };
    let Some(o) = s
        .scope
        .node(&r.node)
        .filter(|o| o.state == NodeState::Completed)
    else {
        return Ok(end);
    };
    let field = |key: &str, what: &str| {
        let subject = format!(
            "Workflow '{name}' returns.{what} '{key}' on node '{}'",
            r.node
        );
        let v = expr::resolve_output_field(o, &r.node, key, &format!("${}.output.{key}", r.node))
            .map_err(|e| Error::Contract(format!("{subject} could not be read: {e}")))?;
        Ok::<_, Error>((
            subject,
            match v {
                FieldResolution::Value(v) => v,
                FieldResolution::Empty => Value::Null,
            },
        ))
    };
    if let Some(d) = w.declared_outcome() {
        let (subject, v) = field(&d.field, "outcome")?;
        end.outcome = Some(if d.is_enum {
            v.as_str()
                .filter(|v| d.values.iter().any(|s| s == v))
                .ok_or_else(|| {
                    Error::Contract(format!(
                        "{subject} is not one of '{}'",
                        d.values.join("', '")
                    ))
                })?
                .to_owned()
        } else if v
            .as_bool()
            .ok_or_else(|| Error::Contract(format!("{subject} is not a boolean")))?
        {
            "succeeded".into()
        } else {
            "failed".into()
        });
    }
    if let Some(key) = &r.asks {
        let (subject, v) = field(key, "asks")?;
        end.asks = asks(r, v).map_err(|e| Error::Contract(format!("{subject}: {e}")))?;
    }
    let result = o
        .structured
        .clone()
        .unwrap_or_else(|| Value::String(o.output.clone()));
    end.summary = r
        .summary
        .as_ref()
        .and_then(|k| result.get(k))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    end.result = Some(result);
    Ok(end)
}
