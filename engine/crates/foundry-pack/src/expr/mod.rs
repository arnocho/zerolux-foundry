//! Resolution of node templates, input references and predicates.
mod bindings;
mod output;
pub(crate) mod scan;
mod template;
mod when;

use std::collections::HashMap;

use serde_json::{Map, Value};

pub(crate) use bindings::is_directive;
pub use bindings::{agent_inputs, input_env_vars, resolve_bindings, resolve_value};
pub(crate) use output::assert_declared_path;
pub use output::{FieldResolution, declared_output_paths, resolve_output_field};
pub use scan::find_similar;
pub use template::{
    Rendered, Surface, assert_supported_output_refs, render_prompt, shell_quote, substitute,
};
pub(crate) use when::assert_supported as assert_supported_condition;
pub use when::{Atom, AtomRef, Condition, Operator, evaluate_condition, parse_condition};

/// How a node stands when another node reads its output.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NodeState {
    /// It ran and completed.
    Completed,
    /// It ran and failed.
    Failed,
    /// Its condition or trigger rule kept it from running.
    Skipped,
    /// It has not run yet.
    Pending,
}

/// What a node left for the nodes after it.
#[derive(Debug, Clone, PartialEq)]
pub struct NodeOutput {
    /// How the node stands.
    pub state: NodeState,
    /// The output as text: an agent's answer, a script's standard output.
    pub output: String,
    /// The output as a JSON value, when the node's `output_format` was enforced.
    pub structured: Option<Value>,
    /// The paths the node's `output_format` declares (see [`declared_output_paths`]).
    pub declared_paths: Option<Vec<Vec<String>>>,
    /// Why a failed node failed.
    pub error: Option<String>,
}

impl NodeOutput {
    /// A completed node that left this text.
    pub fn completed(output: impl Into<String>) -> Self {
        Self {
            state: NodeState::Completed,
            output: output.into(),
            structured: None,
            declared_paths: None,
            error: None,
        }
    }

    /// A node that has no output because of `state`.
    pub fn without_output(state: NodeState) -> Self {
        Self {
            state,
            output: String::new(),
            structured: None,
            declared_paths: None,
            error: None,
        }
    }

    /// A failed node and why it failed.
    pub fn failed(error: impl Into<String>) -> Self {
        Self {
            error: Some(error.into()),
            ..Self::without_output(NodeState::Failed)
        }
    }
}

/// What an expression can read.
pub trait Scope {
    /// The run's inputs, what `$INPUTS.<name>` reads.
    fn inputs(&self) -> &Map<String, Value>;

    /// What the node of that id left, when it has an entry at this point of the run.
    fn node(&self, id: &str) -> Option<&NodeOutput>;

    /// The ids of the nodes that have an entry, used to suggest a name for a mistyped one.
    fn node_ids(&self) -> Vec<String>;

    /// An engine variable by its name without the `$`: `WORKFLOW_ID` (the run id),
    /// `ARTIFACTS_DIR`, `STATE_DIR`, `ADOPTED_RUN_DIR`, `PACK_DIR`, `NODE_SCRATCH_DIR`,
    /// `TYPED_ARTIFACTS_FILE`, `NODE_OUTCOMES_FILE`, `BASE_BRANCH`, `DOCS_DIR`, and the text a
    /// prompt may splice: `USER_MESSAGE`, `LOOP_USER_INPUT`, `REJECTION_REASON`,
    /// `LOOP_PREV_OUTPUT`, `ISSUE_CONTEXT`.
    fn variable(&self, name: &str) -> Option<String>;

    /// Writes a value too long for a command line to a file and returns its path. Legacy does
    /// it for a node output over 32,768 UTF-16 units spliced into a `bash:` body; the default
    /// keeps every value inline.
    fn spill(&self, _node: &str, _field: Option<&str>, _value: &str) -> Option<String> {
        None
    }
}

/// A scope held in memory: enough for tests and for callers that already have everything.
#[derive(Debug, Clone, Default)]
pub struct MapScope {
    /// The run's inputs.
    pub inputs: Map<String, Value>,
    /// Node outputs in the order they were recorded.
    pub nodes: Vec<(String, NodeOutput)>,
    /// Engine variables by name.
    pub variables: HashMap<String, String>,
}

impl Scope for MapScope {
    fn inputs(&self) -> &Map<String, Value> {
        &self.inputs
    }

    fn node(&self, id: &str) -> Option<&NodeOutput> {
        self.nodes
            .iter()
            .find(|(name, _)| name == id)
            .map(|(_, output)| output)
    }

    fn node_ids(&self) -> Vec<String> {
        self.nodes.iter().map(|(name, _)| name.clone()).collect()
    }

    fn variable(&self, name: &str) -> Option<String> {
        self.variables.get(name).cloned()
    }
}

/// A scope whose inputs are replaced, every other answer taken from the scope it wraps. An
/// agent node reads its own `with:` values over the run's inputs this way.
pub struct WithInputs<'a> {
    base: &'a dyn Scope,
    inputs: Map<String, Value>,
}

impl<'a> WithInputs<'a> {
    /// Wraps `base` with these inputs.
    pub fn new(base: &'a dyn Scope, inputs: Map<String, Value>) -> Self {
        Self { base, inputs }
    }
}

impl Scope for WithInputs<'_> {
    fn inputs(&self) -> &Map<String, Value> {
        &self.inputs
    }

    fn node(&self, id: &str) -> Option<&NodeOutput> {
        self.base.node(id)
    }

    fn node_ids(&self) -> Vec<String> {
        self.base.node_ids()
    }

    fn variable(&self, name: &str) -> Option<String> {
        self.base.variable(name)
    }

    fn spill(&self, node: &str, field: Option<&str>, value: &str) -> Option<String> {
        self.base.spill(node, field, value)
    }
}

/// What kind of failure an expression ended with, for a caller that treats them differently.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExprErrorKind {
    /// `$INPUTS.<name>` names an input the run does not have.
    UnknownInput,
    /// A `$node.output...` reference could not be read.
    OutputRef,
    /// A reference uses syntax the grammar does not have.
    Unsupported,
    /// An engine variable has no value in this scope.
    Variable,
    /// A `with:` value is not usable.
    Binding,
}

/// An expression that could not be evaluated. The message is the original.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{message}")]
pub struct ExprError {
    /// What kind of failure it is.
    pub kind: ExprErrorKind,
    /// The message, as Legacy words it.
    pub message: String,
}

impl ExprError {
    pub(crate) fn new(kind: ExprErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }
}

/// The value of `$INPUTS.<name>`, or the original "Unknown input" error with its hint.
///
/// Follows `resolveInputValue` in the workflow contract.
pub fn input_value<'a>(name: &str, inputs: &'a Map<String, Value>) -> Result<&'a Value, ExprError> {
    if let Some(value) = inputs.get(name) {
        return Ok(value);
    }
    let known: Vec<String> = inputs.keys().cloned().collect();
    let hint = find_similar(name, &known);
    let list = |names: &[String]| {
        names
            .iter()
            .map(|n| format!("$INPUTS.{n}"))
            .collect::<Vec<_>>()
            .join(", ")
    };
    let suffix = if !hint.is_empty() {
        format!(" Did you mean {}?", list(&hint))
    } else if !known.is_empty() {
        format!(" Available inputs: {}.", list(&known))
    } else {
        " This run has no declared inputs.".to_string()
    };
    Err(ExprError::new(
        ExprErrorKind::UnknownInput,
        format!("Unknown input '$INPUTS.{name}'.{suffix}"),
    ))
}
