use std::time::Instant;

use tokio_util::sync::CancellationToken;

use crate::exec::{
    ExecCommand, ExecKind, ExecOptions, ExecRun, failed_report, input_env_vars, prepare_scratch,
};
use crate::failure::{FailureClass, NodeFailure, NodeFailureKind};
use crate::node::{NodeObserver, NodeRef, NodeReport, RunContext};
use crate::runner::Runner;
use crate::step_env::StepEnv;
use crate::template::{Surface, substitute};

/// The program bash is given. It reads the whole body from stdin and evaluates it, so the
/// body keeps the identity of a `-c` script (`$0`, `BASH_SOURCE`) without passing through
/// an argument, whose size the operating system limits. The subshell keeps the loader's
/// variable out of the body's scope, and `%q` keeps the body's trailing line breaks
/// through the command substitution.
const EVALUATOR: &str = r#"eval "$(IFS= read -r -d '' __foundry_bash_body || :; printf 'eval -- %q' "$__foundry_bash_body")""#;

/// A `bash:` node.
#[derive(Debug, Clone, PartialEq)]
pub struct BashSpec {
    /// The node.
    pub node: NodeRef,
    /// The body as the workflow file has it, after include expansion.
    pub body: String,
    /// What the node declares besides its body.
    pub options: ExecOptions,
}

impl BashSpec {
    /// A node that runs `body` and declares nothing else.
    pub fn new(node: NodeRef, body: impl Into<String>) -> Self {
        Self {
            node,
            body: body.into(),
            options: ExecOptions::default(),
        }
    }
}

/// A failure of the body's preparation. Legacy has started the node's record by then, so
/// it records the kind `unknown`, and nothing runs the node again by itself.
fn preparation_failure(message: String) -> NodeFailure {
    let mut failure = NodeFailure::new(NodeFailureKind::Provider(FailureClass::Unknown), message);
    failure.retryable = false;
    failure
}

impl Runner {
    /// Run a bash node to its end: substitute its body, give it its environment
    /// (`INPUTS_*`, the engine's variables, the host command), run it under its timeout,
    /// certify its stdout against its `output_format`, and retry as its `retry:` says.
    pub async fn run_bash(
        &self,
        run: &RunContext,
        spec: &BashSpec,
        step_env: &StepEnv,
        cancel: &CancellationToken,
        observer: Option<&NodeObserver>,
    ) -> NodeReport {
        let started = Instant::now();
        let node = &spec.node;
        let label = ExecKind::Bash.label(&node.id);
        if let Err(failure) = step_env.require_needs(&node.id) {
            return failed_report(failure, started);
        }
        let scratch = match prepare_scratch(run, node, &label) {
            Ok(scratch) => scratch,
            Err(failure) => return failed_report(failure, started),
        };
        let context = run.template_context(node, Some(&scratch), run.inputs.as_ref());
        let body = match substitute(&spec.body, Surface::Shell, &context) {
            Ok(substituted) => substituted.text,
            Err(error) => return failed_report(preparation_failure(error.0), started),
        };
        let input_env =
            match input_env_vars(run, node, &scratch, spec.options.composed.as_ref(), None) {
                Ok(env) => env,
                Err(error) => return failed_report(preparation_failure(error.0), started),
            };
        if body.contains('\0') {
            let message = format!("{label} failed: Bash source cannot contain NUL bytes");
            return failed_report(
                NodeFailure::new(NodeFailureKind::ExecFailed, message),
                started,
            );
        }
        let command = ExecCommand {
            kind: ExecKind::Bash,
            program: self.config.bash.clone(),
            args: vec!["-c".to_owned(), EVALUATOR.to_owned()],
            stdin: Some(body.into_bytes()),
            input_env,
            extra_env: Vec::new(),
        };
        self.run_exec_node(&ExecRun {
            run,
            node,
            step_env,
            command,
            options: &spec.options,
            scratch,
            cancel,
            observer,
        })
        .await
    }
}
