//! What the three executors share: the run a node belongs to, the node's identity, and the
//! report of what it did.
//!
//! These are the crate's own input structs: the engine fills them from its pack model and
//! its store, and this crate depends on neither.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use crate::claude::{ClaudeEvent, TokenUsage};
use crate::failure::NodeFailure;
use crate::host::HostCli;
use crate::model::ResolvedModel;
use crate::retry::RetryScheduled;
use crate::template::{ENGINE_SUBDIR, NodeOutput, NodeOutputs, OutputState, TemplateContext};
use crate::value::Json;

/// The run a node executes in: what every node of the run receives alike.
#[derive(Clone)]
pub struct RunContext {
    /// The run's id (`$WORKFLOW_ID`).
    pub run_id: String,
    /// The working directory of the run's nodes: the item's checkout.
    pub cwd: PathBuf,
    /// The run's artifact directory (`$ARTIFACTS_DIR`).
    pub artifacts_dir: PathBuf,
    /// The project's state directory (`$STATE_DIR`), when the run has one.
    pub state_dir: Option<PathBuf>,
    /// The run's log directory (`$LOG_DIR`), when the run has one.
    pub log_dir: Option<PathBuf>,
    /// The project's base branch (`$BASE_BRANCH`); empty when unknown.
    pub base_branch: String,
    /// The project's documentation directory (`$DOCS_DIR`); `docs/` when empty.
    pub docs_dir: String,
    /// What the run was started with (`$USER_MESSAGE`, `$ARGUMENTS`).
    pub user_message: String,
    /// The issue the run is about, as text (`$CONTEXT`); appended to a prompt that does
    /// not place it.
    pub issue_context: Option<String>,
    /// Optional host evidence for command nodes only. Sent literally over stdin.
    pub agent_evidence: Option<String>,
    /// The repository the run acts on, as `foundry:script`'s `repository()` reads it:
    /// `null`, `{ "repo": { ... } }` or `{ "remote": "<url>" }`.
    pub repository: Json,
    /// The run's inputs (`$INPUTS.<name>`, `INPUTS_<NAME>`); `None` for a run without any.
    pub inputs: Option<BTreeMap<String, Json>>,
    /// What the nodes that already settled left: `$node.output` reads these.
    pub outputs: NodeOutputs,
    /// How a node's process reaches the engine (`foundry ...`, the `foundry:script` host
    /// calls).
    pub host: HostCli,
}

impl RunContext {
    /// A run with this id, working directory and artifact directory, and nothing else.
    pub fn new(
        run_id: impl Into<String>,
        cwd: impl Into<PathBuf>,
        artifacts_dir: impl Into<PathBuf>,
    ) -> Self {
        Self {
            run_id: run_id.into(),
            cwd: cwd.into(),
            artifacts_dir: artifacts_dir.into(),
            state_dir: None,
            log_dir: None,
            base_branch: String::new(),
            docs_dir: String::new(),
            user_message: String::new(),
            issue_context: None,
            agent_evidence: None,
            repository: Json::Null,
            inputs: None,
            outputs: NodeOutputs::new(),
            host: HostCli::None,
        }
    }

    /// The engine's own part of the run's artifact directory.
    pub fn engine_dir(&self) -> PathBuf {
        self.artifacts_dir.join(ENGINE_SUBDIR)
    }

    /// The scratch directory of one node invocation (`$NODE_SCRATCH_DIR`):
    /// `<artifacts>/.foundry/scratch/nodes/<invocation>`
    /// (`getNodeScratchDir` in the workflow contract).
    pub fn node_scratch_dir(&self, node: &NodeRef) -> PathBuf {
        self.engine_dir()
            .join("scratch")
            .join("nodes")
            .join(&node.invocation)
    }

    /// The values a template of `node` resolves against, with `inputs` as its `$INPUTS` bag.
    pub(crate) fn template_context<'a>(
        &'a self,
        node: &'a NodeRef,
        scratch: Option<&'a Path>,
        inputs: Option<&'a BTreeMap<String, Json>>,
    ) -> TemplateContext<'a> {
        TemplateContext {
            workflow_id: &self.run_id,
            artifacts_dir: &self.artifacts_dir,
            state_dir: self.state_dir.as_deref(),
            pack_dir: node.pack_dir.as_deref(),
            node_scratch_dir: scratch,
            base_branch: &self.base_branch,
            docs_dir: &self.docs_dir,
            user_message: &self.user_message,
            issue_context: self.issue_context.as_deref(),
            inputs,
            outputs: &self.outputs,
            output_aliases: &node.output_aliases,
        }
    }
}

impl std::fmt::Debug for RunContext {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Inputs and outputs can hold an issue's text: names only.
        f.debug_struct("RunContext")
            .field("run_id", &self.run_id)
            .field("cwd", &self.cwd)
            .field("artifacts_dir", &self.artifacts_dir)
            .field(
                "inputs",
                &self
                    .inputs
                    .as_ref()
                    .map(|inputs| inputs.keys().collect::<Vec<_>>()),
            )
            .field("outputs", &self.outputs.keys().collect::<Vec<_>>())
            .finish_non_exhaustive()
    }
}

/// The node being executed, as the run knows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeRef {
    /// The node's id in the run's graph, the one messages name (`Node '<id>'`).
    pub id: String,
    /// The node's path in the run, which the host records calls under.
    pub path: String,
    /// The id of this invocation of the node; names its scratch directory and its stream
    /// files. One invocation spans every attempt of a retry.
    pub invocation: String,
    /// The pack the node's workflow was loaded from (`$PACK_DIR`); for an included node,
    /// the pack of the workflow that wrote it.
    pub pack_dir: Option<PathBuf>,
    /// Node ids as the node's templates write them, mapped to the ids the run's outputs
    /// use: the renames include expansion made.
    pub output_aliases: BTreeMap<String, String>,
}

impl NodeRef {
    /// A node whose id, path and invocation are all `id`: enough outside an include.
    pub fn new(id: impl Into<String>) -> Self {
        let id = id.into();
        Self {
            path: id.clone(),
            invocation: id.clone(),
            id,
            pack_dir: None,
            output_aliases: BTreeMap::new(),
        }
    }
}

/// What a node tells whoever watches it, as it happens.
#[derive(Debug)]
pub enum NodeEvent<'a> {
    /// An attempt is about to start its process.
    AttemptStarted {
        /// The attempt's number, from 1.
        attempt: u32,
        /// The JSONL file the attempt's raw agent lines go to, for an agent node.
        stream_file: Option<&'a Path>,
    },
    /// An agent's turn reported something.
    Claude(&'a ClaudeEvent),
    /// A redacted line, before the provider event is interpreted.
    ProviderLine(&'a str),
    /// Something the operator should see that is not a failure: a script's stderr, a
    /// session that could not be continued.
    Warning(&'a str),
    /// The attempt failed and the node will run again after a wait
    /// (the original `node_retry_scheduled`).
    RetryScheduled {
        /// The retry that was decided.
        retry: &'a RetryScheduled,
        /// The failure being retried.
        failure: &'a NodeFailure,
    },
}

/// Receives a node's events. It is called from the executor's task and must not block.
pub type NodeObserver = Arc<dyn Fn(&NodeEvent<'_>) + Send + Sync>;

/// How a node ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NodeStatus {
    /// It produced its result.
    Completed,
    /// It failed; [`NodeReport::failure`] says why.
    Failed,
    /// A script or bash node passed its `timeout` under `on_timeout: skip`.
    Skipped,
}

/// One attempt of a node.
#[derive(Debug, Clone, PartialEq)]
pub struct AttemptRecord {
    /// The attempt's number, from 1.
    pub attempt: u32,
    /// Why it failed; `None` for the attempt that completed.
    pub failure: Option<NodeFailure>,
    /// The agent session it ended in.
    pub session_id: Option<String>,
    /// The JSONL file holding its raw agent lines.
    pub stream_file: Option<PathBuf>,
    /// What it cost; `None` when unknown or not an agent attempt.
    pub cost_usd: Option<f64>,
    /// The tokens it used; `None` when unknown.
    pub tokens: Option<TokenUsage>,
    /// How many turns the agent took.
    pub num_turns: Option<u64>,
    /// The process's exit code, when it exited by itself.
    pub exit_code: Option<i32>,
    /// How long the attempt took.
    pub duration: Duration,
}

/// What a node did.
#[derive(Debug, Clone, PartialEq)]
pub struct NodeReport {
    /// How it ended.
    pub status: NodeStatus,
    /// The node's output text: what `$node.output` inserts downstream. For a failed
    /// script or bash node, the end of what it wrote to stdout.
    pub output: String,
    /// The node's result, when it declared an `output_format` and met it.
    pub structured_output: Option<Json>,
    /// Every field path the `output_format` declares, for the strict field rules of the
    /// nodes that read this one.
    pub declared_output_paths: Option<Vec<Vec<String>>>,
    /// Why the node failed.
    pub failure: Option<NodeFailure>,
    /// The agent session the node ended in: the one to continue for `context: same`.
    pub session_id: Option<String>,
    /// The model the node asked for, after aliases and tiers.
    pub model: Option<ResolvedModel>,
    /// The concrete model the provider reports having used.
    pub resolved_model: Option<String>,
    /// The cost of every attempt that reported one; `None` when none did.
    pub cost_usd: Option<f64>,
    /// The tokens of every attempt that reported them; `None` when none did.
    pub tokens: Option<TokenUsage>,
    /// The agent's turns, over every attempt.
    pub num_turns: Option<u64>,
    /// Every attempt, in order.
    pub attempts: Vec<AttemptRecord>,
    /// What the operator should see that is not a failure.
    pub warnings: Vec<String>,
    /// How long the node took, waits between attempts included.
    pub duration: Duration,
}

impl NodeReport {
    /// A synthetic report for a skipped node or a composed join.
    pub fn empty(status: NodeStatus) -> Self {
        Self {
            status,
            output: String::new(),
            structured_output: None,
            declared_output_paths: None,
            failure: None,
            session_id: None,
            model: None,
            resolved_model: None,
            cost_usd: None,
            tokens: None,
            num_turns: None,
            attempts: Vec::new(),
            warnings: Vec::new(),
            duration: Duration::ZERO,
        }
    }

    /// A failure during preparation, before a process could be started.
    pub fn failed(failure: NodeFailure) -> Self {
        let mut report = Self::empty(NodeStatus::Failed);
        report.failure = Some(failure);
        report
    }

    /// True when the node completed.
    pub fn completed(&self) -> bool {
        self.status == NodeStatus::Completed
    }

    /// What the nodes downstream read as this node's output.
    pub fn to_node_output(&self) -> NodeOutput {
        match self.status {
            NodeStatus::Completed => NodeOutput {
                state: OutputState::Completed,
                output: self.output.clone(),
                structured_output: self.structured_output.clone(),
                declared_output_paths: self.declared_output_paths.clone(),
                error: None,
            },
            NodeStatus::Skipped => NodeOutput::skipped(),
            NodeStatus::Failed => {
                let mut output = NodeOutput::failed(
                    self.failure
                        .as_ref()
                        .map_or_else(|| "no error recorded".to_owned(), |f| f.message.clone()),
                );
                // Kept for the record; a reader of a failed node never trusts it.
                output.output.clone_from(&self.output);
                output
            }
        }
    }

    /// Fold one attempt into the node's totals.
    pub(crate) fn add_attempt(&mut self, record: AttemptRecord) {
        if let Some(cost) = record.cost_usd {
            self.cost_usd = Some(self.cost_usd.unwrap_or(0.0) + cost);
        }
        if let Some(tokens) = record.tokens {
            self.tokens = Some(self.tokens.map_or(tokens, |total| total.plus(tokens)));
        }
        if let Some(turns) = record.num_turns {
            self.num_turns = Some(self.num_turns.unwrap_or(0) + turns);
        }
        if record.session_id.is_some() {
            self.session_id.clone_from(&record.session_id);
        }
        self.attempts.push(record);
    }
}

/// Tell the observer, when there is one.
pub(crate) fn notify(observer: Option<&NodeObserver>, event: &NodeEvent<'_>) {
    if let Some(observer) = observer {
        observer(event);
    }
}
