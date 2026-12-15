//! Gate order and failure propagation from workflows/src/dag/{trigger-rule,run-layers,stale-dependencies}.ts.
use foundry_pack::{
    Node, TriggerRule,
    expr::{self, MapScope, NodeState, Scope},
};
use foundry_runner::template::NodeOutputs;
use serde_json::{Value, json};
use std::collections::BTreeMap;

#[derive(Default)]
pub(crate) struct State {
    pub scope: MapScope,
    pub skips: BTreeMap<String, Value>,
}

fn rule(deps: &[String], rule: TriggerRule, s: &State) -> Option<Value> {
    use TriggerRule::*;
    if deps.is_empty() || rule == AllDone {
        return None;
    }
    let mut skipped = None;
    let mut failed = None;
    let mut success = false;
    for id in deps {
        let cause = s.skips.get(id);
        let origin = cause.and_then(|c| c["origin"].as_str()).unwrap_or(id);
        match s.scope.node(id).map(|v| v.state) {
            Some(NodeState::Completed) => success = true,
            Some(NodeState::Skipped) if cause.is_none_or(|c| c["kind"] != "upstream_failed") => {
                skipped.get_or_insert(origin);
            }
            _ => {
                failed.get_or_insert(origin);
            }
        }
    }
    if success && (rule == OneSuccess || rule == NoneFailedMinOneSuccess && failed.is_none()) {
        return None;
    }
    failed
        .map(|origin| json!({"kind":"upstream_failed","origin":origin}))
        .or_else(|| skipped.map(|origin| json!({"kind":"upstream_skipped","origin":origin})))
}
fn condition(expr: &str, s: &State) -> Result<Option<Value>, String> {
    let c = expr::evaluate_condition(expr, &s.scope).map_err(|e| e.to_string())?;
    Ok((!c.result).then(
        || json!({"kind":if c.parsed {"condition"}else{"condition_parse_error"},"expr":expr}),
    ))
}
pub(crate) enum Decision {
    Run,
    Skip(Value),
    Cached,
}
pub(crate) fn decide(
    n: &Node,
    s: &State,
    prior: &NodeOutputs,
    prefix: &str,
) -> Result<Decision, String> {
    if let Some(c) = &n.composed {
        for b in &c.boundaries {
            let rules = if b.is_entry {
                b.entry_trigger_rule.as_slice()
            } else {
                &b.entry_trigger_rules
            };
            let mut denied = rules.iter().map(|r| rule(&b.depends_on, *r, s));
            let mut cause = denied
                .next()
                .flatten()
                .filter(|_| denied.all(|c| c.is_some()));
            if cause.is_none()
                && let Some(expr) = &b.when
            {
                cause = match condition(expr, s) {
                    Ok(c) => c,
                    Err(e) if b.is_entry => {
                        return Err(format!(
                            "Include '{}' (workflow '{}'): cannot evaluate when: \"{}\": {e}",
                            b.include_id, b.workflow, expr
                        ));
                    }
                    Err(_) => Some(json!({"kind":"condition_parse_error","expr":expr})),
                };
            }
            if let Some(mut cause) = cause {
                cause["boundary"] = json!({"includeId":b.include_id,"workflow":b.workflow});
                return Ok(Decision::Skip(cause));
            }
        }
    }
    let trigger = n.trigger_rule.unwrap_or(TriggerRule::AllSuccess);
    let blocked = rule(&n.depends_on, trigger, s);
    if prior.contains_key(&format!("{prefix}{}", n.id))
        && (trigger != TriggerRule::NoneFailedMinOneSuccess || blocked.is_none())
        && n.depends_on.iter().all(|id| {
            let old = prior.get(&format!("{prefix}{id}"));
            let now = s.scope.node(id);
            match (now, old) {
                (Some(v), _) if v.state == NodeState::Failed => false,
                (Some(v), Some(o)) => {
                    o.output == v.output
                        && o.structured_output.as_ref().map(|j| j.to_value()) == v.structured
                }
                (Some(v), None) => v.state != NodeState::Completed,
                (None, o) => o.is_none(),
            }
        })
    {
        return Ok(Decision::Cached);
    }
    if let Some(c) = blocked {
        return Ok(Decision::Skip(c));
    }
    if let Some(expr) = &n.when
        && let Some(c) = condition(expr, s)?
    {
        return Ok(Decision::Skip(c));
    }
    Ok(Decision::Run)
}
