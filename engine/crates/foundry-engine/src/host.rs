//! DAG journal adapter. Only selected facts cross into persistent events.
use crate::{Engine, Installation, Runtime, invalid, required};
use db::{AttemptEnd, NewEvent, NodeEnd, Run, StreamLine, Usage};
use foundry_dag::{Error, Host, Step};
use foundry_git::{Snapshot, changed_paths, guard_violation};
use foundry_pack::{Node, NodeContext, NodeKind, Runtime as Language};
use foundry_runner::{
    NodeEvent, NodeObserver, NodeRef, NodeReport, NodeStatus, RunContext, SessionToContinue,
    StepEnvRequest, StepKind, launcher::BoxFuture, step_env, step_env::GrantKind,
    template::NodeOutput,
};
use foundry_store as db;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

pub(super) struct Journal<'a> {
    pub engine: &'a Engine,
    pub runtime: &'a Runtime,
    pub project: &'a Installation,
    pub run: &'a Run,
    pub answered: bool,
    pub errors: Arc<Mutex<Option<String>>>,
}
fn host(e: db::StoreError) -> Error {
    Error::Host(e.to_string())
}
fn ensure(tx: &db::Tx<'_>, id: &str, claim: Option<i64>) -> db::Result<()> {
    let r = required(tx.run(id)?, "run")?;
    if r.status != db::RunStatus::Running || r.lost_at.is_some() || r.claim_seq != claim {
        return Err(invalid("run claim lost"));
    }
    Ok(())
}
impl Journal<'_> {
    fn observer(&self, key: &NodeRef) -> NodeObserver {
        let (writer, run, node, id, errors) = (
            self.engine.store.writer(),
            self.run.id.clone(),
            key.path.clone(),
            key.invocation.clone(),
            self.errors.clone(),
        );
        let current = Mutex::new(None::<String>);
        Arc::new(move |event| {
            let record = || -> db::Result<()> {
                let (r, n) = (run.clone(), node.clone());
                match event {
                    NodeEvent::AttemptStarted { .. } => {
                        let key = id.clone();
                        let a = writer.transact(move |tx| tx.start_attempt(&key))?;
                        *current.lock().map_err(|_| invalid("attempt unavailable"))? = Some(a.id);
                    }
                    NodeEvent::ProviderLine(line) => {
                        let attempt = required(
                            current
                                .lock()
                                .map_err(|_| invalid("attempt unavailable"))?
                                .clone(),
                            "attempt",
                        )?;
                        let value = serde_json::from_str(line)
                            .unwrap_or_else(|_| json!({"type":"foundry_unparsed","line":line}));
                        writer.transact(move |tx| {
                            tx.append_stream(&r, &n, &attempt, vec![StreamLine::new(value)])
                        })?;
                    }
                    NodeEvent::RetryScheduled { retry, .. } => {
                        let e=NewEvent::new("node_retry_scheduled").run(r).node(n).data(json!({"retry_class":retry.retry_class.as_str(),"retry_attempt":retry.retry_attempt,"max_retries":retry.max_retries,"delay_ms":retry.delay.as_millis()}));
                        writer.transact(move |tx| tx.append_event(e))?;
                    }
                    _ => {}
                }
                Ok(())
            };
            if let Err(e) = record()
                && let Ok(mut error) = errors.lock()
            {
                *error = Some(e.to_string())
            }
        })
    }
}
impl Host for Journal<'_> {
    type Snapshot = Snapshot;
    fn snapshot<'a>(&'a self, run: &'a RunContext) -> BoxFuture<'a, Option<Snapshot>> {
        Box::pin(async move {
            let dirs = std::iter::once(&run.artifacts_dir)
                .chain(run.state_dir.iter())
                .chain(run.log_dir.iter())
                .cloned()
                .collect::<Vec<_>>();
            self.runtime.git.snapshot(&run.cwd, &dirs).await
        })
    }
    fn violation(&self, b: &Snapshot, a: &Snapshot, id: &str, s: &[&str]) -> Option<String> {
        guard_violation(id, &changed_paths(b, a), s)
    }
    fn start(&self, node: &Node, key: &mut NodeRef) -> Result<Step, Error> {
        let kind = match node.kind {
            NodeKind::Agent { .. } => StepKind::Agent,
            NodeKind::Exec {
                runtime: Language::Sh,
                ..
            } => StepKind::Bash,
            _ => StepKind::Script,
        };
        let ops = self
            .project
            .settings
            .forge_operations
            .get(&format!(
                "{}/{}",
                self.run.pack_workflow.as_deref().unwrap_or_default(),
                key.path
            ))
            .cloned()
            .unwrap_or_default();
        let mut base = self.runtime.base.clone();
        base.insert(
            "FOUNDRY_HOME".into(),
            self.runtime.home.display().to_string(),
        );
        base.insert(foundry_forge::DECLARED_OPERATIONS_ENV.into(), ops.join(","));
        let env = step_env(&StepEnvRequest {
            kind,
            base_env: &base,
            project_env: &BTreeMap::new(),
            secrets: &self.runtime.secrets,
            needs: &node.needs,
            identities: &self.project.settings.identities(&node.needs),
            operator_answered: self.answered,
        });
        let grants = env
            .granted
            .iter()
            .filter(|g| g.kind == GrantKind::Identity && env.withheld.is_empty())
            .map(|g| g.name.clone())
            .collect::<Vec<_>>();
        let (r, path, p, kind, same) = (
            self.run.clone(),
            key.path.clone(),
            self.project.project.id.clone(),
            node.kind_name(),
            node.context == Some(NodeContext::Same),
        );
        let data = json!({"allowedTools":node.allowed_tools,"deniedTools":node.denied_tools,"needs":node.needs,"forgeOperations":ops});
        let (id, session) = self
            .engine
            .store
            .transact(move |tx| {
                ensure(tx, &r.id, r.claim_seq)?;
                let inv = tx.start_node(&r.id, &path, Some(kind), data)?;
                for name in grants {
                    tx.record_identity_use(&p, &name, &r.id, &path)?;
                }
                let session = if same && let Some(item) = &r.item_id {
                    tx.node_session(item, &r.workflow, &path)?
                        .map(|s| SessionToContinue {
                            session_id: s.session_id,
                            fork: s.last_run_id.as_ref() != Some(&r.id),
                            model: s.model,
                        })
                } else {
                    None
                };
                Ok((inv.id, session))
            })
            .map_err(host)?;
        key.invocation = id;
        Ok(Step {
            env,
            session,
            observer: Some(self.observer(key)),
        })
    }
    fn finish(&self, node: &Node, key: &NodeRef, report: &NodeReport) -> Result<(), Error> {
        if let Some(message) = self
            .errors
            .lock()
            .map_err(|_| Error::Host("observer unavailable".into()))?
            .take()
        {
            return Err(Error::Host(message));
        }
        let (r, id, path, same, report) = (
            self.run.clone(),
            key.invocation.clone(),
            key.path.clone(),
            node.context == Some(NodeContext::Same),
            report.clone(),
        );
        self.engine
            .store
            .transact(move |tx| {
                let attempts = tx
                    .node_attempts(&r.id)?
                    .into_iter()
                    .filter(|a| a.invocation_id == id)
                    .collect::<Vec<_>>();
                let model = report.model.as_ref().map(|m| m.model.clone());
                if attempts.len() != report.attempts.len() {
                    return Err(invalid("Attempt journal mismatch"));
                }
                for (row, a) in attempts.iter().zip(&report.attempts) {
                    let usage = Usage {
                        cost_usd: a.cost_usd,
                        tokens_in: a.tokens.map(|v| v.input as i64),
                        tokens_out: a.tokens.map(|v| v.output as i64),
                        cache_read_tokens: a.tokens.and_then(|v| v.cache_read).map(|v| v as i64),
                        cache_write_tokens: a.tokens.and_then(|v| v.cache_write).map(|v| v as i64),
                    };
                    tx.end_attempt(
                        &row.id,
                        AttemptEnd {
                            failed: a.failure.is_some(),
                            usage,
                            model: model.clone(),
                            session_id: a.session_id.clone(),
                            num_turns: a.num_turns.map(|n| n as i64),
                            duration_ms: Some(a.duration.as_millis() as i64),
                            error: a.failure.as_ref().map(|f| f.message.clone()),
                            failure_kind: a.failure.as_ref().map(|f| f.kind.as_str().into()),
                            ..Default::default()
                        },
                    )?;
                }
                if same
                    && report.completed()
                    && let (Some(item), Some(session)) = (&r.item_id, &report.session_id)
                    && ensure(tx, &r.id, r.claim_seq).is_ok()
                {
                    tx.put_node_session(
                        item,
                        &r.workflow,
                        &path,
                        session,
                        model.as_deref(),
                        Some(&r.id),
                    )?;
                }
                let end = match report.status {
                    NodeStatus::Completed => NodeEnd::Completed {
                        result: Some(report.output),
                        structured_output: report.structured_output.map(|v| v.to_value()),
                    },
                    NodeStatus::Skipped => NodeEnd::Skipped {
                        reason: "timeout".into(),
                        cause: Some(json!({"kind":"timeout"})),
                    },
                    NodeStatus::Failed => NodeEnd::Failed {
                        error: report
                            .failure
                            .as_ref()
                            .map_or_else(|| "unknown".into(), |f| f.message.clone()),
                        failure_kind: report.failure.as_ref().map(|f| f.kind.as_str().into()),
                    },
                };
                tx.end_node(
                    &id,
                    end,
                    json!({"model":model,"cost_usd":report.cost_usd,"num_turns":report.num_turns}),
                )?;
                Ok(())
            })
            .map_err(host)
    }
    fn skip(&self, key: &NodeRef, cause: &Value, prior: Option<&NodeOutput>) -> Result<(), Error> {
        let (r, path, c, prior) = (
            self.run.clone(),
            key.path.clone(),
            cause.clone(),
            prior.cloned(),
        );
        self.engine.store.transact(move|tx|{
            ensure(tx,&r.id,r.claim_seq)?;
            if let Some(o)=prior{
                tx.append_event(NewEvent::new("node_skipped_prior_success").run(&r.id).node(path).data(json!({"node_output":o.output,"structured_output":o.structured_output})))?;
            }else{
                let reason=match c["kind"].as_str(){Some("condition")=>"when_condition",Some("condition_parse_error")=>"when_condition_parse_error",_=>"trigger_rule"};
                tx.skip_node(&r.id,&path,reason,Some(c))?;
            }
            Ok(())
        }).map_err(host)
    }
    fn instances(&self, path: &str, inputs: Vec<Value>) -> Result<Vec<Value>, Error> {
        let (id, path) = (self.run.id.clone(), path.to_owned());
        self.engine
            .store
            .transact(move |tx| {
                if let Some(e) = tx
                    .run_events_of(&id, &["fan_out_expanded"])?
                    .iter()
                    .find(|e| e.node.as_ref() == Some(&path))
                {
                    return Ok(serde_json::from_value(e.data["inputs"].clone())?);
                }
                tx.append_event(
                    NewEvent::new("fan_out_expanded")
                        .run(id)
                        .node(path)
                        .data(json!({"inputs":inputs})),
                )?;
                Ok(inputs)
            })
            .map_err(host)
    }
}
