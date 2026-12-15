//! Dependency scheduling and guard checks for a workflow run.
#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod execute;
mod gate;
mod terminal;
use foundry_pack::{
    Node, Pack, Workflow,
    expr::{self, NodeState},
};
use foundry_runner::{
    NodeFailure, NodeFailureKind, NodeObserver, NodeRef, NodeReport, NodeStatus, ProviderFailure,
    RunContext, Runner, SessionToContinue, StepEnv,
    launcher::BoxFuture,
    template::{NodeOutput, NodeOutputs, OutputState},
};
use futures_util::future::join_all;
use gate::{Decision, State};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use tokio_util::sync::CancellationToken;

/// A recorded run failure, cancellation or infrastructure failure.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The run was cancelled before it could complete.
    #[error("Run cancelled")]
    Cancelled,
    /// The workflow or the value it returned is invalid.
    #[error("{0}")]
    Contract(String),
    /// The engine could not prepare or durably record a step.
    #[error("{0}")]
    Host(String),
    /// Root failures exclude consequences of a failed dependency.
    #[error("{message}")]
    Nodes {
        /// The operator-facing message.
        message: String,
        /// Provider evidence for each root, including non-provider failures.
        roots: Vec<Option<ProviderFailure>>,
    },
}

/// Values to publish atomically when the run completes.
#[derive(Default, Debug)]
pub struct Completion {
    /// The selected returns node's logical value.
    pub result: Option<Value>,
    /// Boolean outcomes are named succeeded or failed.
    pub outcome: Option<String>,
    /// Normalized asks, including the workflow's declared options.
    pub asks: Vec<Value>,
    /// The nonblank summary, if declared.
    pub summary: Option<String>,
}

/// The per-invocation decisions made by the engine.
pub struct Step {
    /// Environment granted through the runner's step_env.
    pub env: StepEnv,
    /// The node's own session for context: same.
    pub session: Option<SessionToContinue>,
    /// Live attempt and provider events.
    pub observer: Option<NodeObserver>,
}

/// Engine boundary. Each callback uses the unique invocation id and the full node path.
pub trait Host: Sync {
    /// Checkout state obtained through Checkouts.
    type Snapshot: Send + Sync;
    /// Capture the working tree, excluding run-owned directories.
    fn snapshot<'a>(&'a self, run: &'a RunContext) -> BoxFuture<'a, Option<Self::Snapshot>>;
    /// Describe any forbidden change, naming concurrent protected nodes.
    fn violation(
        &self,
        before: &Self::Snapshot,
        after: &Self::Snapshot,
        id: &str,
        siblings: &[&str],
    ) -> Option<String>;
    /// Begin an invocation. The host can replace the generated invocation id with its own.
    fn start(&self, node: &Node, key: &mut NodeRef) -> Result<Step, Error>;
    /// Commit the final result after the checkout guard.
    fn finish(&self, node: &Node, key: &NodeRef, report: &NodeReport) -> Result<(), Error>;
    /// Record a conditional skip or reuse of an earlier successful result.
    fn skip(&self, key: &NodeRef, cause: &Value, prior: Option<&NodeOutput>) -> Result<(), Error>;
    /// Keep a fan-out's original inputs across passes.
    fn instances(&self, _path: &str, inputs: Vec<Value>) -> Result<Vec<Value>, Error> {
        Ok(inputs)
    }
}

/// A single run and its resume cache, scoped to one project.
pub struct Dag<'a, H> {
    /// Installed definitions, including the blocks needed for fan-out.
    pub pack: &'a Pack,
    /// The process launcher and model configuration.
    pub runner: &'a Runner,
    /// The engine adapter for this run.
    pub host: &'a H,
    /// Cancellation for the whole pass, including running peers.
    pub cancel: CancellationToken,
    /// Successful outputs by full path from an earlier pass of this run.
    pub prior: NodeOutputs,
}

impl<'a, H: Host> Dag<'a, H> {
    /// Start without cached successes.
    pub fn new(pack: &'a Pack, runner: &'a Runner, host: &'a H) -> Self {
        Self {
            pack,
            runner,
            host,
            cancel: CancellationToken::new(),
            prior: BTreeMap::new(),
        }
    }
    /// Run in layer order, serializing only layers mixing guarded and unguarded nodes.
    pub async fn run(&self, workflow: &Workflow, run: RunContext) -> Result<Completion, Error> {
        self.walk(workflow, run, "").await
    }
    fn walk<'b>(
        &'b self,
        w: &'b Workflow,
        mut run: RunContext,
        prefix: &'b str,
    ) -> BoxFuture<'b, Result<Completion, Error>> {
        Box::pin(async move {
            if !w.problems.is_empty() {
                return Err(Error::Contract(w.problems.join("\n")));
            }
            let mut s = State::default();
            s.scope.inputs = run
                .inputs
                .iter()
                .flatten()
                .map(|(k, v)| (k.clone(), v.to_value()))
                .collect();
            let mut reports = Vec::new();
            for layer in &w.layers {
                if self.cancel.is_cancelled() {
                    return Err(Error::Cancelled);
                }
                let nodes = layer
                    .iter()
                    .map(|id| {
                        w.node(id)
                            .ok_or_else(|| Error::Contract(format!("Unknown node '{id}'")))
                    })
                    .collect::<Result<Vec<_>, _>>()?;
                let count = nodes
                    .iter()
                    .filter(|n| n.mutates_checkout == Some(false))
                    .count();
                let mixed = count > 0 && count < nodes.len();
                let jobs = nodes
                    .iter()
                    .map(|n| (*n, gate::decide(n, &s, &self.prior, prefix)))
                    .collect::<Vec<_>>();
                let siblings = jobs
                    .iter()
                    .filter(|(n, d)| {
                        !mixed
                            && n.mutates_checkout == Some(false)
                            && matches!(d, Ok(Decision::Run))
                    })
                    .map(|(n, _)| n.id.as_str())
                    .collect::<Vec<_>>();
                let futures = jobs
                    .into_iter()
                    .map(|(n, d)| self.visit(n, d, &run, &s, prefix, &siblings));
                let results = if mixed {
                    let mut done = Vec::new();
                    for f in futures {
                        done.push(f.await?);
                    }
                    done
                } else {
                    join_all(futures)
                        .await
                        .into_iter()
                        .collect::<Result<Vec<_>, _>>()?
                };
                for (n, (report, cause)) in nodes.iter().zip(results) {
                    let out = report.to_node_output();
                    if let Some(cause) = cause {
                        s.skips.insert(n.id.clone(), cause);
                    }
                    s.scope.nodes.push((n.id.clone(), expr_output(&out)));
                    run.outputs.insert(n.id.clone(), out);
                    reports.push((n.id.clone(), report));
                }
            }
            if self.cancel.is_cancelled() {
                return Err(Error::Cancelled);
            }
            terminal::finish(w, &s, &reports)
        })
    }

    async fn visit(
        &self,
        n: &Node,
        d: Result<Decision, String>,
        run: &RunContext,
        state: &State,
        prefix: &str,
        siblings: &[&str],
    ) -> Result<(NodeReport, Option<Value>), Error> {
        if self.cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        let mut key = NodeRef::new(&n.id);
        key.path = format!("{prefix}{}", n.id);
        key.invocation = uuid::Uuid::new_v4().to_string();
        key.pack_dir = Some(self.pack.dir.clone());
        match d {
            Ok(Decision::Skip(c)) => {
                self.host.skip(&key, &c, None)?;
                return Ok((NodeReport::empty(NodeStatus::Skipped), Some(c)));
            }
            Ok(Decision::Cached) => {
                let old = &self.prior[&key.path];
                self.host
                    .skip(&key, &json!({"kind":"prior_success"}), Some(old))?;
                let mut r = NodeReport::empty(NodeStatus::Completed);
                r.output.clone_from(&old.output);
                r.structured_output.clone_from(&old.structured_output);
                r.declared_output_paths
                    .clone_from(&old.declared_output_paths);
                return Ok((r, None));
            }
            _ => {}
        }
        let step = self.host.start(n, &mut key)?;
        let before = if n.mutates_checkout == Some(false) {
            self.host.snapshot(run).await
        } else {
            None
        };
        let mut report = match d {
            Err(e) => NodeReport::failed(NodeFailure::config(e)),
            Ok(_) => match self.execute(n, &key, run, step, state).await {
                Err(Error::Contract(e)) => NodeReport::failed(NodeFailure::config(e)),
                x => x?,
            },
        };
        if report.completed()
            && let Some(before) = before
            && let Some(after) = self.host.snapshot(run).await
            && let Some(msg) = self.host.violation(&before, &after, &n.id, siblings)
        {
            report.status = NodeStatus::Failed;
            report.failure = Some(NodeFailure::new(NodeFailureKind::OutputContract, msg));
            report.output.clear();
            report.structured_output = None;
        }
        self.host.finish(n, &key, &report)?;
        let cause = (report.status == NodeStatus::Skipped).then(|| json!({"kind":"timeout"}));
        Ok((report, cause))
    }
}
fn expr_output(o: &NodeOutput) -> expr::NodeOutput {
    expr::NodeOutput {
        state: match o.state {
            OutputState::Completed => NodeState::Completed,
            OutputState::Skipped => NodeState::Skipped,
            OutputState::Failed => NodeState::Failed,
            OutputState::Pending => NodeState::Pending,
        },
        output: o.output.clone(),
        structured: o.structured_output.as_ref().map(|v| v.to_value()),
        declared_paths: o.declared_output_paths.clone(),
        error: o.error.clone(),
    }
}
