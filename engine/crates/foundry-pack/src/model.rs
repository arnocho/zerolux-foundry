//! The typed model of a pack: what the rest of the engine reads instead of YAML.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// A loaded pack: its identity, its settings, its wiring and its workflows.
#[derive(Debug, Clone, Serialize)]
pub struct Pack {
    /// The folder the pack was loaded from.
    pub dir: PathBuf,
    /// The manifest's `name`.
    pub name: String,
    /// The manifest's `owner`, when it has one.
    pub owner: Option<String>,
    /// The pack key Legacy uses for an installed pack: `<owner>.<name>`, or the name alone.
    pub key: String,
    /// The manifest's `description`.
    pub description: String,
    /// The pack's document, when it has one: the file the manifest names, or `how-it-works.md`.
    pub document: Option<crate::document::PackDocument>,
    /// The pack's metric views as the console receives them, when the pack declares any.
    pub metric_views: Option<Value>,
    /// The settings `.pack/pack.yaml` declares under `inputs:`, in file order.
    pub settings: Vec<Setting>,
    /// The bindings `.pack/pack.yaml` declares, in file order.
    pub bindings: Vec<Binding>,
    /// Every workflow of the manifest's `entrypoints`, in manifest order, blocks included.
    pub workflows: Vec<Workflow>,
    /// What the loader ignored and why, in the original words where Legacy warns too.
    pub warnings: Vec<String>,
}

impl Pack {
    /// The workflow of that name, given short (`plan`) or qualified (`owner/name:plan`).
    pub fn workflow(&self, name: &str) -> Option<&Workflow> {
        self.workflows
            .iter()
            .find(|w| w.name == name || w.qualified == name)
    }

    /// The qualified form of a workflow name a binding or an include wrote.
    pub fn qualify(&self, name: &str) -> String {
        if name.contains(':') {
            name.to_string()
        } else {
            format!("{}:{name}", self.prefix())
        }
    }

    /// What precedes the colon of a qualified workflow name: `<owner>/<name>`, or the name.
    pub fn prefix(&self) -> String {
        match &self.owner {
            Some(owner) => format!("{owner}/{}", self.name),
            None => self.name.clone(),
        }
    }

    /// The setting of that name.
    pub fn setting(&self, name: &str) -> Option<&Setting> {
        self.settings.iter().find(|s| s.name == name)
    }

    /// The binding of that id.
    pub fn binding(&self, id: &str) -> Option<&Binding> {
        self.bindings.iter().find(|b| b.id == id)
    }
}

/// The type of a pack setting.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SettingType {
    /// Any text.
    String,
    /// `true` or `false`.
    Bool,
    /// Comma-separated items, none empty.
    List,
    /// One of the declared `values`.
    Enum,
}

impl SettingType {
    /// The name the pack file and the console use.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::String => "string",
            Self::Bool => "bool",
            Self::List => "list",
            Self::Enum => "enum",
        }
    }
}

/// One setting of the pack: a named value every run of the pack can read as `$INPUTS.<name>`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Setting {
    /// The setting's name.
    pub name: String,
    /// What it is for.
    pub description: Option<String>,
    /// Its type; `string` when the pack names none.
    pub kind: SettingType,
    /// The values an `enum` setting accepts.
    pub values: Vec<String>,
    /// Whether a run is refused when nothing sets it.
    pub required: bool,
    /// The value it takes when nothing sets it.
    pub default: Option<String>,
    /// The console section it is listed under.
    pub section: Option<String>,
    /// Whether its value names a file that must exist when a workflow reads it.
    pub file: bool,
}

/// What a slot is counted against.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ResourceScope {
    /// One count per repository (the original default).
    Repo,
    /// One count per forge host.
    Host,
}

/// What happens to a start that finds its slot full.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Overlap {
    /// The start is dropped.
    Skip,
    /// The start waits for the slot.
    Queue,
}

/// A cap on how many times a binding starts its stage on one item.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Limit {
    /// How many starts the binding is allowed per item.
    pub starts: u32,
    /// The workflow whose run resets the count; none means the count never resets.
    pub reset_on: Option<String>,
}

/// How a start that has no ended run names its item: a field of the event or of the launch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ItemMapping {
    /// The field that holds the item's identity (`subject.number`, `key`).
    pub field: String,
    /// What is written before the field's value to make the item key (`issue-`).
    pub prefix: Option<String>,
}

/// One condition of an event selector.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Predicate {
    /// The event field read (`label.name`, `subject.kind`).
    pub field: String,
    /// The values that satisfy it: one for `equals`, several for `in`.
    pub any_of: Vec<Value>,
}

/// Which forge events start a binding.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct EventSelector {
    /// The event kind (`label.changed`).
    pub kind: String,
    /// The actions of that kind that count (`added`).
    pub actions: Vec<String>,
    /// Conditions that must all hold.
    pub predicates: Vec<Predicate>,
    /// The selector as the pack wrote it, for anything the typed fields leave out.
    pub raw: Value,
}

/// How a linked start relates the ended run's item to the items it starts on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Linked {
    /// The link kind (`part_of`, `depends_on`).
    pub kind: String,
    /// Which end of the link the ended item is: `from` or `to`.
    pub holder: String,
    /// A JSON pointer into the ended run's result naming the items to start on, when the
    /// binding names them instead of following recorded links.
    pub items: Option<String>,
}

/// Which settled asks start a binding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Settled {
    /// Every ask was answered.
    Answered,
    /// Every ask was withdrawn.
    Withdrawn,
    /// Either.
    Any,
}

impl Settled {
    /// The name the pack file and the console use.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Answered => "answered",
            Self::Withdrawn => "withdrawn",
            Self::Any => "any",
        }
    }
}

/// What starts a binding.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Trigger {
    /// Nothing: the operator or a command fires it by name.
    Fire,
    /// A forge event.
    Event(EventSelector),
    /// A run of `workflow` that ended with one of `outcomes`.
    RunEnded {
        /// The workflow whose end is watched, as the pack wrote it.
        workflow: String,
        /// The outcomes that start the binding; each is one arrow.
        outcomes: Vec<String>,
        /// Whether the start continues in the ended run's checkout (`checkout: ended-run`).
        checkout: bool,
        /// Set when the start is on linked items instead of the ended run's item.
        linked: Option<Linked>,
    },
    /// The asks a run of `workflow` left were all settled.
    AsksSettled {
        /// The workflow whose asks are watched, as the pack wrote it.
        workflow: String,
        /// Which way of settling counts.
        settled: Settled,
        /// The answered options that start the binding; empty means any.
        options: Vec<String>,
        /// Whether the start continues in the asking run's checkout (`checkout: asking-run`).
        checkout: bool,
    },
}

/// Where a binding takes the value of one input of the workflow it starts.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum InputSource {
    /// The text written in the pack.
    Literal(String),
    /// A JSON pointer into the result of the run that ended or asked; empty is the whole result.
    Result(String),
    /// An input of the run that ended or asked.
    Input(String),
    /// The key of the item (`{ item: key }`).
    ItemKey,
    /// The answers the item accumulated (`{ item: answers }`).
    ItemAnswers,
    /// The answers that settled the asks (`{ answers: true }`).
    Answers,
    /// A field of the forge event.
    Event(String),
    /// A JSON pointer into the entry that names the started item (`{ entry }`).
    Entry(String),
    /// The project's repository: `host` or `path`.
    Repo(String),
}

/// One binding of the pack: what starts a workflow, in which slot, with which inputs.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Binding {
    /// The binding's id, its key in the pack file.
    pub id: String,
    /// The workflow it starts, as the pack wrote it.
    pub workflow: String,
    /// The slot it takes.
    pub resource: String,
    /// What the slot is counted against.
    pub resource_scope: ResourceScope,
    /// How many runs the slot holds.
    pub capacity: u32,
    /// What happens when the slot is full.
    pub overlap: Overlap,
    /// The started workflow's inputs and where each value comes from, in file order.
    pub inputs: Vec<(String, InputSource)>,
    /// The cap on starts per item, if any.
    pub limit: Option<Limit>,
    /// How an event or a fired start names its item.
    pub item: Option<ItemMapping>,
    /// What starts it.
    pub trigger: Trigger,
    /// The binding as the pack file holds it, after defaults: what an override patches.
    pub raw: Value,
}

impl Binding {
    /// The workflow whose end or settled asks start this binding, if a run starts it.
    pub fn from_workflow(&self) -> Option<&str> {
        match &self.trigger {
            Trigger::RunEnded { workflow, .. } | Trigger::AsksSettled { workflow, .. } => {
                Some(workflow)
            }
            Trigger::Fire | Trigger::Event(_) => None,
        }
    }

    /// The kind name Legacy gives the binding: `fire`, `event`, `run_ended` or `asks_settled`.
    pub fn kind(&self) -> &'static str {
        match self.trigger {
            Trigger::Fire => "fire",
            Trigger::Event(_) => "event",
            Trigger::RunEnded { .. } => "run_ended",
            Trigger::AsksSettled { .. } => "asks_settled",
        }
    }
}

/// A model reference: one model or tier, or role aliases ending with a tier or a model.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ModelRef {
    /// A tier (`large`) or a model id.
    Name(String),
    /// Role aliases in order of preference, then the tier or model that always resolves.
    Preference(Vec<String>),
}

impl ModelRef {
    /// The role aliases of a preference list (`@builder`), empty for a single name.
    pub fn roles(&self) -> &[String] {
        match self {
            Self::Name(_) => &[],
            Self::Preference(list) => &list[..list.len().saturating_sub(1)],
        }
    }

    /// The tier or model the reference falls back to.
    pub fn fallback(&self) -> &str {
        match self {
            Self::Name(name) => name,
            Self::Preference(list) => list.last().map_or("", String::as_str),
        }
    }

    /// The reference as JSON, the way the pack wrote it.
    pub fn to_json(&self) -> Value {
        match self {
            Self::Name(name) => Value::String(name.clone()),
            Self::Preference(list) => {
                Value::Array(list.iter().cloned().map(Value::String).collect())
            }
        }
    }
}

/// One declared input of a workflow.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Input {
    /// The input's name.
    pub name: String,
    /// What it is for.
    pub description: Option<String>,
    /// The value it takes when a start supplies none.
    pub default: Option<Value>,
    /// Whether a start that supplies none is refused.
    pub required: bool,
    /// The workflow whose latest completed result on the item fills it, qualified.
    pub result_of: Option<String>,
}

/// One option a workflow declares for every ask it leaves.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AskOption {
    /// The option's id; an `asks_settled` binding selects on it.
    pub id: String,
    /// The short label the console shows.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// What choosing it does.
    pub does: String,
    /// What it costs.
    pub cost: String,
}

/// What a workflow returns: the node whose output is the run's result, and the fields of that
/// output the engine reads.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Returns {
    /// The id of the returns node in the expanded DAG.
    pub node: String,
    /// The field that holds the outcome.
    pub outcome: Option<String>,
    /// The field that holds the asks the run leaves.
    pub asks: Option<String>,
    /// The field that holds the waits the run leaves.
    pub waits: Option<String>,
    /// The field that holds the one-line summary.
    pub summary: Option<String>,
    /// The outcomes that end the item.
    pub ends: Vec<String>,
    /// The options every ask of this workflow offers; none when each ask writes its own.
    pub options: Option<Vec<AskOption>>,
}

/// The outcomes a workflow can complete with.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DeclaredOutcome {
    /// The field of the returns node's output that holds the outcome.
    pub field: String,
    /// Whether the field is a string enum; otherwise a boolean read as succeeded or failed.
    pub is_enum: bool,
    /// Every value the outcome can take.
    pub values: Vec<String>,
}

/// When a node runs given how its dependencies ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TriggerRule {
    /// Every dependency completed (the original default).
    AllSuccess,
    /// At least one dependency completed.
    OneSuccess,
    /// No dependency failed and at least one completed.
    NoneFailedMinOneSuccess,
    /// Every dependency ended, however it ended.
    AllDone,
}

impl TriggerRule {
    /// The name the pack file uses.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::AllSuccess => "all_success",
            Self::OneSuccess => "one_success",
            Self::NoneFailedMinOneSuccess => "none_failed_min_one_success",
            Self::AllDone => "all_done",
        }
    }
}

/// Which session an agent node continues.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum NodeContext {
    /// A new session.
    Fresh,
    /// The session of the previous sequential node.
    Shared,
    /// The session this node itself last had on the item.
    Same,
    /// The session of the named node.
    Resume(String),
}

/// Which failures give a node another attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RetryOn {
    /// Transient provider failures (the original default).
    Transient,
    /// Those, and an answer that does not fit `output_format`.
    SchemaUnmet,
    /// Every failure.
    All,
}

/// A node's retry declaration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Retry {
    /// Attempts in all, between 1 and 5.
    pub max_attempts: u32,
    /// The pause before another attempt, in milliseconds.
    pub delay_ms: Option<u64>,
    /// Which failures are retried.
    pub on_error: Option<RetryOn>,
}

/// What runs a script node.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Runtime {
    /// `bash:` bodies.
    Sh,
    /// TypeScript or JavaScript.
    Bun,
    /// Python.
    Uv,
}

impl Runtime {
    /// The name the pack file uses.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Sh => "sh",
            Self::Bun => "bun",
            Self::Uv => "uv",
        }
    }
}

/// A script kept as a file of the pack.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct NamedScript {
    /// The name the node wrote.
    pub name: String,
    /// The file, relative to the pack folder.
    pub path: PathBuf,
}

/// How many instances of a fan-out run side by side.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum MaxParallel {
    /// At most this many.
    Count(u32),
    /// All at once.
    All,
}

/// What a node does.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum NodeKind {
    /// An agent: `command:` or `prompt:`.
    Agent {
        /// The prompt before run-time substitution. For an included node the block's inputs
        /// are already spliced in, as the original include expansion does.
        prompt: String,
        /// The command file the prompt was read from, when the node is a `command:` node of
        /// this workflow itself.
        command: Option<String>,
    },
    /// A script: `bash:` or `script:`.
    Exec {
        /// What runs it.
        runtime: Runtime,
        /// The body, or the name of a named script.
        script: String,
        /// The file of a named script.
        named: Option<NamedScript>,
    },
    /// An included block run once per item of a list (`include:` with `fan_out:`).
    ComposeFanOut {
        /// The block, qualified.
        include: String,
        /// The reference that produces the list.
        items: String,
        /// The input name each instance receives its item under.
        each_as: Option<String>,
        /// How many instances run side by side.
        max_parallel: MaxParallel,
        /// the original `join`: `all_success`, `all_done` or `first_success`.
        join: String,
    },
}

/// The gate an include put in front of the nodes it brought in.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Boundary {
    /// The include's id, encoded as Legacy encodes it, outermost first joined by `__`.
    pub include_id: String,
    /// The included block, qualified.
    pub workflow: String,
    /// The include's own `depends_on`.
    pub depends_on: Vec<String>,
    /// The trigger rule of each entry node of the block, in order.
    pub entry_trigger_rules: Vec<TriggerRule>,
    /// The include's own `when`.
    pub when: Option<String>,
    /// Whether this node is an entry node of the block.
    pub is_entry: bool,
    /// The trigger rule this entry node takes at the boundary.
    pub entry_trigger_rule: Option<TriggerRule>,
}

/// What an included node keeps of where it came from.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Composed {
    /// The block it was written in, qualified.
    pub origin: String,
    /// Its id inside that block.
    pub node_id: String,
    /// The include nodes that brought it in, outermost first.
    pub includes: Vec<String>,
    /// The values the include passed to the block, defaults included.
    pub inputs: Map<String, Value>,
    /// The pack settings the include forwarded without the caller writing them.
    pub forwarded: Vec<String>,
    /// The `with:` the node had as a command node of its block.
    pub bindings: Map<String, Value>,
    /// The gates of the includes around it, outermost first; empty when an include has neither
    /// `depends_on` nor `when`.
    pub boundaries: Vec<Boundary>,
    /// Whether no agent of the block runs before this node: an agent that starts its block
    /// starts a new session instead of continuing the including workflow's, unless it says
    /// `context: shared`.
    pub block_session_start: bool,
}

/// One node of a workflow's expanded DAG.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Node {
    /// The node's id; an included node is `<include id>__<id in the block>`.
    pub id: String,
    /// What it does.
    pub kind: NodeKind,
    /// The nodes that must end before it starts.
    pub depends_on: Vec<String>,
    /// The condition it runs under.
    pub when: Option<String>,
    /// When it runs given how its dependencies ended.
    pub trigger_rule: Option<TriggerRule>,
    /// Its model reference, the workflow's when the node names none.
    pub model: Option<ModelRef>,
    /// Which session it continues.
    pub context: Option<NodeContext>,
    /// The JSON Schema its output must fit. On a returns node it also holds the engine's own
    /// schema for asks, as Legacy adds it.
    pub output_format: Option<Value>,
    /// Its retry declaration.
    pub retry: Option<Retry>,
    /// `false` asserts the node leaves the working tree as it found it.
    pub mutates_checkout: Option<bool>,
    /// The tools an agent node may use; none means every tool.
    pub allowed_tools: Option<Vec<String>>,
    /// The tools an agent node may not use.
    pub denied_tools: Option<Vec<String>>,
    /// The project identities the node receives in its environment.
    pub needs: Vec<String>,
    /// The node's own `with:` values, in file order.
    pub with: Map<String, Value>,
    /// What the console shows for it (`{ label, text? }`).
    pub display: Option<Value>,
    /// Where an included node came from.
    pub composed: Option<Composed>,
}

impl Node {
    /// The kind name Legacy and the console use: `agent`, `exec` or `compose_fan_out`.
    pub fn kind_name(&self) -> &'static str {
        match self.kind {
            NodeKind::Agent { .. } => "agent",
            NodeKind::Exec { .. } => "exec",
            NodeKind::ComposeFanOut { .. } => "compose_fan_out",
        }
    }
}

/// An `include:` node as the workflow file wrote it: a block brought into the DAG in its place.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Include {
    /// The include node's id; the block's nodes are named `<id>__<their id>`.
    pub id: String,
    /// The block, qualified.
    pub block: String,
    /// The nodes the block's entry nodes wait for.
    pub depends_on: Vec<String>,
    /// The condition the block's entry nodes run under.
    pub when: Option<String>,
    /// The trigger rule the block's entry nodes take when they name none.
    pub trigger_rule: Option<TriggerRule>,
    /// The values passed to the block's inputs, in file order.
    pub with: Map<String, Value>,
}

/// A node as the workflow file wrote it, before includes are expanded.
// A workflow holds a handful of these: boxing the larger variant would only add an indirection.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Authored {
    /// A node that stays a node.
    Node(Node),
    /// An include that expansion replaces with the block's nodes.
    Include(Include),
}

impl Authored {
    /// The id the workflow file gave the node.
    pub fn id(&self) -> &str {
        match self {
            Self::Node(node) => &node.id,
            Self::Include(include) => &include.id,
        }
    }
}

/// One workflow of the pack: a stage, or a block that stages include.
#[derive(Debug, Clone, Serialize)]
pub struct Workflow {
    /// The short name (`stage-check`).
    pub name: String,
    /// The name Legacy gives it in an installed pack (`owner/name:stage-check`).
    pub qualified: String,
    /// The workflow file, relative to the pack folder.
    pub file: PathBuf,
    /// The workflow's description.
    pub description: String,
    /// The model reference its nodes take when they name none.
    pub model: Option<ModelRef>,
    /// Whether it only observes its item (`observes: true`).
    pub observes: bool,
    /// Its declared inputs in file order; `None` when the file has no `inputs:` key.
    pub inputs: Option<Vec<Input>>,
    /// What it returns.
    pub returns: Option<Returns>,
    /// What the console draws for it, as the file wrote it.
    pub display: Option<Value>,
    /// Its nodes as written.
    pub authored: Vec<Authored>,
    /// Its DAG after include expansion, in the original order.
    pub nodes: Vec<Node>,
    /// The nodes in the layers Legacy plans them in.
    pub layers: Vec<Vec<String>>,
    /// The nodes nothing depends on.
    pub sinks: Vec<String>,
    /// The `file: true` settings its nodes read, sorted.
    pub file_setting_reads: Vec<String>,
    /// Why its DAG could not be built or is not valid; empty for a sound workflow.
    pub problems: Vec<String>,
}

impl Workflow {
    /// The node of that id in the expanded DAG.
    pub fn node(&self, id: &str) -> Option<&Node> {
        self.nodes.iter().find(|n| n.id == id)
    }

    /// The declared input of that name.
    pub fn input(&self, name: &str) -> Option<&Input> {
        self.inputs
            .as_ref()
            .and_then(|inputs| inputs.iter().find(|i| i.name == name))
    }

    /// The outcomes it can complete with, when it declares `returns.outcome`.
    ///
    /// Follows `declaredOutcome` in the workflow contract: a
    /// string field with a non-empty enum gives the enum's values, anything else is read as a
    /// boolean whose outcomes are `succeeded` and `failed`.
    pub fn declared_outcome(&self) -> Option<DeclaredOutcome> {
        let returns = self.returns.as_ref()?;
        let field = returns.outcome.as_ref()?;
        let values = self
            .node(&returns.node)
            .and_then(|node| node.output_format.as_ref())
            .and_then(|schema| string_enum_values(schema, field));
        Some(match values {
            Some(values) => DeclaredOutcome {
                field: field.clone(),
                is_enum: true,
                values,
            },
            None => DeclaredOutcome {
                field: field.clone(),
                is_enum: false,
                values: vec!["succeeded".to_string(), "failed".to_string()],
            },
        })
    }
}

/// The enum of a root string property of an output schema, when it is one.
pub(crate) fn string_enum_values(schema: &Value, field: &str) -> Option<Vec<String>> {
    let property = schema.get("properties")?.get(field)?;
    if property.get("type")?.as_str()? != "string" {
        return None;
    }
    let values = property.get("enum")?.as_array()?;
    if values.is_empty() {
        return None;
    }
    values
        .iter()
        .map(|v| v.as_str().map(str::to_string))
        .collect()
}
