//! Adapt the expanded definition once. Retry and process lifetime belong to the runner.
use crate::{Dag, Error, Host, Step, gate::State};
use foundry_pack::{MaxParallel, Node, NodeContext, NodeKind, RetryOn, Runtime, expr};
use foundry_runner::{
    BashSpec, CommandSpec, ComposedInputs, ExecOptions, NodeRef, NodeReport, NodeStatus,
    PromptSource, RunContext, ScriptSpec,
    model::ModelRef,
    retry::{OnError, RetryConfig},
    template::Binding,
};
use futures_util::{StreamExt, stream};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

fn bindings(map: &Map<String, Value>) -> Vec<(String, Binding)> {
    map.iter()
        .map(|(k, v)| (k.clone(), Binding::from_json(v.clone().into())))
        .collect()
}
impl<H: Host> Dag<'_, H> {
    pub(super) async fn execute(
        &self,
        n: &Node,
        key: &NodeRef,
        run: &RunContext,
        step: Step,
        state: &State,
    ) -> Result<NodeReport, Error> {
        let retry = n.retry.as_ref().map(|r| RetryConfig {
            max_attempts: r.max_attempts,
            delay_ms: r.delay_ms,
            on_error: r.on_error.map(|o| match o {
                RetryOn::All => OnError::All,
                RetryOn::Transient => OnError::Transient,
                RetryOn::SchemaUnmet => OnError::SchemaUnmet,
            }),
        });
        let output_format = n.output_format.clone().map(Into::into);
        let observer = step.observer.as_ref();
        Ok(match &n.kind {
            NodeKind::Agent { prompt, .. } => {
                let mut spec = CommandSpec::new(key.clone(), PromptSource::Inline(prompt.clone()));
                spec.with = bindings(n.composed.as_ref().map_or(&n.with, |c| &c.bindings));
                spec.model = n
                    .model
                    .as_ref()
                    .and_then(|m| ModelRef::from_json(&m.to_json().into()));
                spec.allowed_tools = n.allowed_tools.clone();
                spec.denied_tools = n.denied_tools.clone().unwrap_or_default();
                if n.context == Some(NodeContext::Same) {
                    spec.session = step.session;
                }
                spec.retry = retry;
                spec.output_format = output_format;
                self.runner
                    .run_command(run, &spec, &step.env, &self.cancel, observer)
                    .await
            }
            NodeKind::Exec {
                runtime,
                script,
                named,
            } => {
                let options = ExecOptions {
                    output_format,
                    retry,
                    composed: n.composed.as_ref().map(|c| ComposedInputs {
                        inputs: bindings(&c.inputs),
                        forwarded: c.forwarded.clone(),
                    }),
                    ..Default::default()
                };
                if *runtime == Runtime::Sh {
                    let mut spec = BashSpec::new(key.clone(), script);
                    spec.options = options;
                    self.runner
                        .run_bash(run, &spec, &step.env, &self.cancel, observer)
                        .await
                } else {
                    let mut spec = ScriptSpec::new(key.clone(), script);
                    spec.options = options;
                    spec.with = bindings(&n.with);
                    if let Some(dir) = named.as_ref().and_then(|x| x.path.parent()) {
                        spec.script_dirs.push(self.pack.dir.join(dir));
                    }
                    self.runner
                        .run_script(run, &spec, &step.env, &self.cancel, observer)
                        .await
                }
            }
            NodeKind::ComposeFanOut { .. } => self.fan_out(n, key, run, state).await?,
        })
    }

    // workflows/src/{fan-out-identity,dag/nodes/compose-fan-out/*}.ts
    async fn fan_out(
        &self,
        n: &Node,
        key: &NodeRef,
        run: &RunContext,
        state: &State,
    ) -> Result<NodeReport, Error> {
        let NodeKind::ComposeFanOut {
            include,
            items,
            each_as,
            max_parallel,
            join,
        } = &n.kind
        else {
            unreachable!()
        };
        let block = self
            .pack
            .workflow(include)
            .ok_or_else(|| Error::Contract(format!("Unknown workflow '{include}'")))?;
        if join == "first_success" {
            return Err(Error::Contract(
                "Unsupported fan_out join: first_success".into(),
            ));
        }
        let value = expr::resolve_value(&Value::String(items.clone()), &state.scope, true)
            .map_err(|e| Error::Contract(e.to_string()))?;
        let values = match value {
            Value::Array(a) => a,
            Value::String(s) => {
                serde_json::from_str(&s).map_err(|e| Error::Contract(e.to_string()))?
            }
            _ => {
                return Err(Error::Contract(format!(
                    "'{items}' must yield a JSON array"
                )));
            }
        };
        let mut defaults = Map::new();
        for input in block.inputs.iter().flatten() {
            if let Some(v) = state
                .scope
                .inputs
                .get(&input.name)
                .filter(|_| self.pack.setting(&input.name).is_some())
                .or(input.default.as_ref())
            {
                defaults.insert(input.name.clone(), v.clone());
            }
        }
        defaults.extend(
            expr::resolve_bindings(&n.id, &n.with, &state.scope)
                .map_err(|e| Error::Contract(e.to_string()))?,
        );
        let name = each_as.as_deref().unwrap_or("item");
        let inputs = values
            .into_iter()
            .map(|v| {
                let mut map = defaults.clone();
                map.insert(name.to_string(), v);
                Value::Object(map)
            })
            .collect();
        let inputs = self.host.instances(&key.path, inputs)?;
        let limit = match max_parallel {
            MaxParallel::All => inputs.len(),
            MaxParallel::Count(n) => *n as usize,
        }
        .max(1);
        let mut seen = BTreeMap::<_, usize>::new();
        let mut jobs = vec![];
        for input in inputs {
            let text = foundry_pack::json::canonical_text(&input[name]);
            let count = seen.entry(text.clone()).or_default();
            let mut id =
                Sha256::digest(text.as_bytes())[..8]
                    .iter()
                    .fold(String::new(), |mut s, b| {
                        use std::fmt::Write;
                        let _ = write!(s, "{b:02x}");
                        s
                    });
            if *count > 0 {
                id.push_str(&format!("-{count}"))
            }
            *count += 1;
            let mut child = run.clone();
            child.outputs.clear();
            child.inputs = Some(
                input
                    .as_object()
                    .into_iter()
                    .flatten()
                    .map(|(k, v)| (k.clone(), v.clone().into()))
                    .collect(),
            );
            let path = format!("{}__{id}__", key.path);
            jobs.push(async move { (id, self.walk(block, child, &path).await) });
        }
        let results = stream::iter(jobs).buffered(limit).collect::<Vec<_>>().await;
        let mut values = Vec::new();
        for (id, result) in results {
            match result {
                Ok(end) => values.push(end.result.unwrap_or_else(|| json!(""))),
                Err(e @ (Error::Host(_) | Error::Cancelled)) => return Err(e),
                Err(e) if join == "all_success" => {
                    return Err(Error::Contract(format!(
                        "composed fan_out node '{}' (join: all_success): instance {id} failed: {e}",
                        n.id
                    )));
                }
                Err(e) => values
                    .push(json!({"foundry_failed":true,"error":e.to_string(),"status":"failed"})),
            }
        }
        let mut report = NodeReport::empty(NodeStatus::Completed);
        let value = Value::Array(values);
        report.output = foundry_pack::json::stringify(&value);
        report.structured_output = Some(value.into());
        Ok(report)
    }
}
