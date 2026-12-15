use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use tokio_util::sync::CancellationToken;

use crate::clock;
use crate::failure::{NodeFailure, NodeFailureKind};
use crate::host::{HostCaller, HostSession, HostSetup};
use crate::launcher::{
    Ending, LaunchError, ProcessSpec, RunLimits, describe_output_limit, run_captured,
};
use crate::node::{
    AttemptRecord, NodeEvent, NodeObserver, NodeRef, NodeReport, NodeStatus, RunContext, notify,
};
use crate::redact::Redactor;
use crate::retry::{RetryConfig, RetryPolicy, RetryState};
use crate::runner::Runner;
use crate::schema::OutputSchema;
use crate::step_env::StepEnv;
use crate::template::{
    Binding, Surface, TemplateError, resolve_bindings, substitute, whole_inputs_ref,
};
use crate::value::{Json, js_length, js_prefix, js_suffix, json_quote};

/// Characters of combined stdout and stderr kept in a failure message
/// (`SUBPROCESS_ERROR_MAX_CHARS`).
const SUBPROCESS_ERROR_MAX_CHARS: usize = 2000;
/// How much of an offending stdout a contract failure quotes (`EXEC_CONTRACT_STDOUT_PREVIEW`).
const EXEC_CONTRACT_STDOUT_PREVIEW: usize = 200;

/// What a script or bash node does when it passes its `timeout`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OnTimeout {
    /// The node fails with kind `timeout`.
    #[default]
    Fail,
    /// The node is skipped (`on_timeout: skip`).
    Skip,
}

/// The inputs of the workflow an included node was written in, as include expansion
/// resolved them against the including node's `with:`. They reach the node's process as
/// `INPUTS_<NAME>`, under the run's own inputs and over nothing else
/// (`ComposedNodeMeta` in the workflow contract).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ComposedInputs {
    /// Each input: a literal, a template, or a `{ from, if_skipped }` directive.
    pub inputs: Vec<(String, Binding)>,
    /// The names an include forwarded implicitly as the run's own pack setting
    /// (`<name>: $INPUTS.<name>`). One the run has no value for stays unset instead of
    /// failing the node.
    pub forwarded: Vec<String>,
}

/// What a script node and a bash node declare alike.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ExecOptions {
    /// `output_format`: the JSON Schema the node's stdout must satisfy.
    pub output_format: Option<Json>,
    /// `timeout`: the wall-clock limit. Legacy gives a script or bash node none by default.
    pub timeout: Option<Duration>,
    /// `on_timeout`.
    pub on_timeout: OnTimeout,
    /// `retry:`; without it the node runs once.
    pub retry: Option<RetryConfig>,
    /// The inputs composition gave the node, for a node that came through an `include:`.
    pub composed: Option<ComposedInputs>,
}

/// Which of the two a process is, for its messages.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ExecKind {
    Script,
    Bash,
}

impl ExecKind {
    /// `Script node '<id>'` or `Bash node '<id>'`.
    pub(crate) fn label(self, node_id: &str) -> String {
        match self {
            Self::Script => format!("Script node '{node_id}'"),
            Self::Bash => format!("Bash node '{node_id}'"),
        }
    }
}

/// The environment variable a named input travels in: `INPUTS_` and the name upper-cased,
/// hyphens as underscores (`inputEnvKey`).
pub fn input_env_key(name: &str) -> String {
    format!("INPUTS_{}", name.replace('-', "_").to_uppercase())
}

fn set(env: &mut Vec<(String, String)>, key: String, value: String) {
    match env.iter_mut().find(|(name, _)| *name == key) {
        Some(entry) => entry.1 = value,
        None => env.push((key, value)),
    }
}

/// The `INPUTS_*` variables of a node (`inputEnvVars`): the run's inputs, then the inputs
/// composition gave the node, then, for a script node, its own `with:` bindings. The
/// nearest source wins. Values are text: a string as it is, anything else as JSON.
pub(crate) fn input_env_vars(
    run: &RunContext,
    node: &NodeRef,
    scratch: &Path,
    composed: Option<&ComposedInputs>,
    own_with: Option<&[(String, Binding)]>,
) -> Result<Vec<(String, String)>, TemplateError> {
    let context = run.template_context(node, Some(scratch), run.inputs.as_ref());
    let mut env = Vec::new();
    for (name, value) in run.inputs.iter().flatten() {
        set(&mut env, input_env_key(name), value.canonical_text());
    }
    let bound = |name: &str| own_with.is_some_and(|with| with.iter().any(|(own, _)| own == name));
    for (name, binding) in composed.iter().flat_map(|composed| &composed.inputs) {
        // The node's own binding overrides it, so it is never resolved: it could fail the
        // node for nothing.
        if bound(name) {
            continue;
        }
        let text = match binding {
            Binding::Value(Json::String(template)) => {
                let forwarded =
                    composed.is_some_and(|composed| composed.forwarded.iter().any(|f| f == name));
                let has_input = run
                    .inputs
                    .as_ref()
                    .is_some_and(|inputs| inputs.contains_key(name));
                if forwarded && whole_inputs_ref(template) == Some(name.as_str()) && !has_input {
                    continue;
                }
                // A value is delivered as data, never as shell source: no shell quoting.
                substitute(template, Surface::Prompt, &context)?.text
            }
            Binding::Value(literal) => literal.canonical_text(),
            directive @ Binding::From { .. } => {
                let resolved =
                    resolve_bindings(&node.id, &[(name.clone(), directive.clone())], &context)?;
                resolved
                    .first()
                    .map(|(_, value)| value.canonical_text())
                    .unwrap_or_default()
            }
        };
        set(&mut env, input_env_key(name), text);
    }
    if let Some(with) = own_with {
        for (name, value) in resolve_bindings(&node.id, with, &context)? {
            set(&mut env, input_env_key(&name), value.canonical_text());
        }
    }
    Ok(env)
}

/// The engine's own variables of a script or bash process, every one always set
/// (`buildExecNodeEnvironment`). The ones this engine has no value for are empty, as they
/// are in Legacy outside a loop, an approval or an adopted run.
fn engine_env(
    run: &RunContext,
    node: &NodeRef,
    scratch: &Path,
    attempt: u32,
    input_keys: &[String],
) -> Vec<(String, String)> {
    let path = |path: Option<&Path>| {
        path.map(|path| path.to_string_lossy().into_owned())
            .unwrap_or_default()
    };
    let issue = run.issue_context.clone().unwrap_or_default();
    let mut env: Vec<(String, String)> = vec![
        ("ARTIFACTS_DIR".to_owned(), path(Some(&run.artifacts_dir))),
        ("STATE_DIR".to_owned(), path(run.state_dir.as_deref())),
        ("LOG_DIR".to_owned(), path(run.log_dir.as_deref())),
        ("ADOPTED_RUN_DIR".to_owned(), String::new()),
        ("PACK_DIR".to_owned(), path(node.pack_dir.as_deref())),
        ("NODE_SCRATCH_DIR".to_owned(), path(Some(scratch))),
        ("WORKFLOW_ID".to_owned(), run.run_id.clone()),
        ("BASE_BRANCH".to_owned(), run.base_branch.clone()),
        ("USER_MESSAGE".to_owned(), run.user_message.clone()),
        ("ARGUMENTS".to_owned(), run.user_message.clone()),
        ("LOOP_USER_INPUT".to_owned(), String::new()),
        ("REJECTION_REASON".to_owned(), String::new()),
        ("LOOP_PREV_OUTPUT".to_owned(), String::new()),
        ("CONTEXT".to_owned(), issue.clone()),
        ("EXTERNAL_CONTEXT".to_owned(), issue.clone()),
        ("ISSUE_CONTEXT".to_owned(), issue),
        ("TYPED_ARTIFACTS_FILE".to_owned(), String::new()),
        ("NODE_OUTCOMES_FILE".to_owned(), String::new()),
        (
            "FOUNDRY_RUN_REPOSITORY".to_owned(),
            run.repository.to_json_text(),
        ),
        ("FOUNDRY_RUN_ENV_KEYS".to_owned(), String::new()),
        (
            "FOUNDRY_NODE_EXECUTION".to_owned(),
            node_execution_value(run, node, attempt),
        ),
    ];
    let names: Vec<Json> = env
        .iter()
        .map(|(key, _)| key.as_str())
        .chain(input_keys.iter().map(String::as_str))
        .map(Json::from)
        .collect();
    set(
        &mut env,
        "FOUNDRY_RUN_ENV_KEYS".to_owned(),
        Json::Array(names).to_json_text(),
    );
    env
}

/// The identity a node's process carries, which a host command reads to know who calls
/// (`nodeExecutionEnvValue`; the host reads `runId` and `path`).
pub(crate) fn node_execution_value(run: &RunContext, node: &NodeRef, attempt: u32) -> String {
    let started_at = clock::iso_now();
    Json::object([
        ("runId", Json::from(run.run_id.as_str())),
        ("path", Json::from(node.path.as_str())),
        (
            "invocation",
            Json::object([
                ("id", Json::from(node.invocation.as_str())),
                ("startedAt", Json::from(started_at.as_str())),
                ("loopPath", Json::Array(Vec::new())),
            ]),
        ),
        (
            "attempt",
            Json::object([
                ("id", Json::from(format!("{}.{attempt}", node.invocation))),
                ("startedAt", Json::from(started_at.as_str())),
            ]),
        ),
    ])
    .to_json_text()
}

/// The caller a host call of this attempt is answered as.
pub(crate) fn host_caller(run: &RunContext, node: &NodeRef, attempt: u32) -> HostCaller {
    HostCaller {
        run_id: run.run_id.clone(),
        node_id: node.id.clone(),
        node_path: node.path.clone(),
        invocation: node.invocation.clone(),
        attempt,
    }
}

/// The retained copy of one stream: trimmed, and its last 2000 characters when longer,
/// marked so a reader can tell a cut from an absence (`retainStreamTail`).
pub(crate) fn retain_stream_tail(text: &str) -> Option<String> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }
    if js_length(trimmed) <= SUBPROCESS_ERROR_MAX_CHARS {
        return Some(trimmed.to_owned());
    }
    Some(format!(
        "…[truncated to last {SUBPROCESS_ERROR_MAX_CHARS} chars]\n{}",
        js_suffix(trimmed, SUBPROCESS_ERROR_MAX_CHARS)
    ))
}

/// The diagnostic of a failed process: stderr first, stdout with what is left of one
/// shared budget, each labelled only when both are present (`formatSubprocessFailure`).
fn subprocess_diagnostic(stdout: &str, stderr: &str) -> String {
    const STDERR_LABEL: &str = "[stderr]\n";
    const STDOUT_LABEL: &str = "\n[stdout]\n";
    let (stderr, stdout) = (stderr.trim(), stdout.trim());
    let both = !stderr.is_empty() && !stdout.is_empty();
    let labels = if both {
        STDERR_LABEL.len() + STDOUT_LABEL.len()
    } else {
        0
    };
    let stderr_tail = js_suffix(
        stderr,
        if both {
            SUBPROCESS_ERROR_MAX_CHARS / 2
        } else {
            SUBPROCESS_ERROR_MAX_CHARS
        },
    );
    let stdout_budget = SUBPROCESS_ERROR_MAX_CHARS.saturating_sub(labels + js_length(stderr_tail));
    let stdout_tail = js_suffix(stdout, stdout_budget);
    let diagnostic = match (stderr_tail.is_empty(), stdout_tail.is_empty()) {
        (false, false) => format!("{STDERR_LABEL}{stderr_tail}{STDOUT_LABEL}{stdout_tail}"),
        (false, true) => stderr_tail.to_owned(),
        (true, false) => stdout_tail.to_owned(),
        (true, true) => "no diagnostic output".to_owned(),
    };
    if js_length(&diagnostic) > SUBPROCESS_ERROR_MAX_CHARS {
        format!(
            "{}\n…[truncated]",
            js_suffix(&diagnostic, SUBPROCESS_ERROR_MAX_CHARS)
        )
    } else {
        diagnostic
    }
}

/// A node's certified output.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Certified {
    pub(crate) output: String,
    pub(crate) structured_output: Option<Json>,
    pub(crate) declared_output_paths: Option<Vec<Vec<String>>>,
}

/// Certify a script or bash node's stdout against the schema it declared
/// (`certifyExecOutput`). Without one, stdout is the output byte for byte. With one,
/// stdout must be one JSON document that satisfies it: no fence stripping, no repair and no
/// second try, because stdout that breaks the script's own declaration is a bug in the
/// script. A failure is `output_contract` and never retried.
pub(crate) fn certify_exec_output(
    label: &str,
    output_format: Option<&Json>,
    stdout: &str,
    redactor: &Redactor,
) -> Result<Certified, NodeFailure> {
    let Some(schema) = output_format else {
        return Ok(Certified {
            output: stdout.to_owned(),
            structured_output: None,
            declared_output_paths: None,
        });
    };
    let contract = |message: String| {
        let mut failure = NodeFailure::new(NodeFailureKind::OutputContract, message);
        failure.retryable = false;
        failure
    };
    // Redact before cutting: a credential that straddles the cut would leak its head.
    let preview = || {
        let redacted = redactor.redact(stdout);
        let head = js_prefix(&redacted, EXEC_CONTRACT_STDOUT_PREVIEW);
        format!(
            "{}{}",
            json_quote(head),
            if redacted.len() > head.len() {
                " …[truncated]"
            } else {
                ""
            }
        )
    };
    let value = Json::parse(stdout).map_err(|error| {
        contract(format!(
            "{label} declares an output_format, so its stdout must be a single JSON document, but it did not parse: {}. stdout began: {}",
            redactor.redact(&error.to_string()),
            preview()
        ))
    })?;
    let compiled = OutputSchema::compile(schema).map_err(|error| {
        contract(format!(
            "{label}: its output_format schema cannot be compiled ({}), so its declared contract cannot be enforced. Fix the schema.",
            error.0
        ))
    })?;
    let errors = compiled.validate(&value);
    if !errors.is_empty() {
        return Err(contract(format!(
            "{label}: stdout did not satisfy its declared output_format: {}. stdout began: {}",
            redactor.redact(&errors.join("; ")),
            preview()
        )));
    }
    Ok(Certified {
        output: value.canonical_text(),
        declared_output_paths: compiled.declared_paths().cloned(),
        structured_output: Some(value),
    })
}

/// One process of a script or bash node, ready to start.
pub(crate) struct ExecCommand {
    pub(crate) kind: ExecKind,
    pub(crate) program: PathBuf,
    pub(crate) args: Vec<String>,
    pub(crate) stdin: Option<Vec<u8>>,
    /// The `INPUTS_*` variables.
    pub(crate) input_env: Vec<(String, String)>,
    /// Variables of the node kind, set over the engine's own.
    pub(crate) extra_env: Vec<(String, String)>,
}

/// What one attempt of a script or bash node produced.
struct ExecAttempt {
    status: NodeStatus,
    output: String,
    certified: Option<Certified>,
    failure: Option<NodeFailure>,
    warning: Option<String>,
    exit_code: Option<i32>,
}

impl ExecAttempt {
    fn failed(failure: NodeFailure) -> Self {
        Self {
            status: NodeStatus::Failed,
            output: String::new(),
            certified: None,
            failure: Some(failure),
            warning: None,
            exit_code: None,
        }
    }
}

/// Stdout kept as a failed node's output: untrimmed, its last 2000 characters
/// (`capturedStdout`).
fn captured_stdout(stdout: &str) -> String {
    js_suffix(stdout, SUBPROCESS_ERROR_MAX_CHARS).to_owned()
}

/// Everything one script or bash node needs to run.
pub(crate) struct ExecRun<'a> {
    pub(crate) run: &'a RunContext,
    pub(crate) node: &'a NodeRef,
    pub(crate) step_env: &'a StepEnv,
    pub(crate) command: ExecCommand,
    pub(crate) options: &'a ExecOptions,
    pub(crate) scratch: PathBuf,
    pub(crate) cancel: &'a CancellationToken,
    pub(crate) observer: Option<&'a NodeObserver>,
}

impl Runner {
    /// Run a prepared script or bash node to its end, retries included. Without a
    /// `retry:` block it runs once (`runDeterministicNodeWithRetry`).
    pub(crate) async fn run_exec_node(&self, exec: &ExecRun<'_>) -> NodeReport {
        let started = Instant::now();
        let policy = RetryPolicy::for_exec(exec.options.retry.as_ref());
        let mut retries = RetryState::default();
        let mut report = NodeReport::empty(NodeStatus::Failed);
        let mut attempt: u32 = 1;
        loop {
            let attempt_started = Instant::now();
            notify(
                exec.observer,
                &NodeEvent::AttemptStarted {
                    attempt,
                    stream_file: None,
                },
            );
            let outcome = self.run_exec_attempt(exec, attempt).await;
            if let Some(warning) = &outcome.warning {
                notify(exec.observer, &NodeEvent::Warning(warning));
                report.warnings.push(warning.clone());
            }
            report.add_attempt(AttemptRecord {
                attempt,
                failure: outcome.failure.clone(),
                session_id: None,
                stream_file: None,
                cost_usd: None,
                tokens: None,
                num_turns: None,
                exit_code: outcome.exit_code,
                duration: attempt_started.elapsed(),
            });
            let retry = match (&outcome.failure, &policy) {
                (Some(failure), Some(policy))
                    if self.config.retries && !exec.cancel.is_cancelled() =>
                {
                    retries
                        .next(policy, &self.config.retry_timing, failure)
                        .map(|retry| (retry, failure.clone()))
                }
                _ => None,
            };
            report.status = outcome.status;
            report.output = outcome.output;
            report.failure = outcome.failure;
            let Some((retry, failure)) = retry else {
                if let Some(certified) = outcome.certified {
                    report.structured_output = certified.structured_output;
                    report.declared_output_paths = certified.declared_output_paths;
                }
                break;
            };
            notify(
                exec.observer,
                &NodeEvent::RetryScheduled {
                    retry: &retry,
                    failure: &failure,
                },
            );
            tokio::select! {
                () = tokio::time::sleep(retry.delay) => {}
                () = exec.cancel.cancelled() => {
                    let label = exec.command.kind.label(&exec.node.id);
                    report.failure = Some(NodeFailure::new(NodeFailureKind::Cancelled, format!("{label} cancelled")));
                    break;
                }
            }
            attempt += 1;
        }
        report.duration = started.elapsed();
        report
    }

    async fn run_exec_attempt(&self, exec: &ExecRun<'_>, attempt: u32) -> ExecAttempt {
        let ExecRun {
            run,
            node,
            step_env,
            command,
            options,
            ..
        } = exec;
        let label = command.kind.label(&node.id);
        let redactor = step_env.redactor();
        let session = match self.open_host(run, node, attempt, step_env) {
            Ok(session) => session,
            Err(message) => {
                return ExecAttempt::failed(NodeFailure::config(format!(
                    "{label} could not be prepared: {message}"
                )));
            }
        };
        // Project and step variables first, then the inputs, the engine's own keys and the
        // host command: none of the later ones can be shadowed by an earlier one.
        let mut env: BTreeMap<String, String> = step_env.vars.clone();
        let input_keys: Vec<String> = command
            .input_env
            .iter()
            .map(|(key, _)| key.clone())
            .collect();
        env.extend(command.input_env.iter().cloned());
        env.extend(engine_env(run, node, &exec.scratch, attempt, &input_keys));
        env.extend(command.extra_env.iter().cloned());
        env.extend(session.env.iter().cloned());

        let spec = ProcessSpec {
            program: command.program.clone(),
            args: command.args.clone(),
            cwd: run.cwd.clone(),
            env,
            stdin: command.stdin.clone(),
        };
        let mut limits = RunLimits::new(exec.cancel.clone()).with_timeout(options.timeout);
        limits.max_output_bytes = self.config.max_output_bytes;
        let captured = run_captured(self.launcher.as_ref(), spec, &limits).await;
        // The host stays reachable for as long as the process runs, and no longer.
        drop(session);

        let exec_failed = |message: String| NodeFailure::new(NodeFailureKind::ExecFailed, message);
        let captured = match captured {
            Ok(captured) => captured,
            Err(error) => {
                let program = command.program.display();
                let message = match (&error, command.kind) {
                    (LaunchError::NotFound { .. }, ExecKind::Bash) => {
                        format!("{label} failed: bash executable not found at '{program}'.")
                    }
                    (LaunchError::NotFound { .. }, ExecKind::Script) => {
                        format!("{label} failed: '{program}' executable not found in PATH")
                    }
                    (LaunchError::PermissionDenied { .. }, _) => {
                        format!("{label} failed: permission denied (check cwd permissions)")
                    }
                    (other, _) => format!("{label} failed: {other}"),
                };
                return ExecAttempt::failed(exec_failed(message));
            }
        };

        let failure = match captured.ending {
            Ending::TimedOut => {
                if options.on_timeout == OnTimeout::Skip {
                    return ExecAttempt {
                        status: NodeStatus::Skipped,
                        output: String::new(),
                        certified: None,
                        failure: None,
                        warning: None,
                        exit_code: None,
                    };
                }
                let millis = options.timeout.map_or(0, |timeout| timeout.as_millis());
                Some(NodeFailure::new(
                    NodeFailureKind::Timeout,
                    format!("{label} timed out after {millis}ms"),
                ))
            }
            Ending::Cancelled => Some(NodeFailure::new(
                NodeFailureKind::Cancelled,
                format!("{label} cancelled"),
            )),
            // The message names the limit and the size reached; a slice of the cut-short
            // output would explain nothing.
            Ending::OutputLimit { stream, received } => Some(exec_failed(format!(
                "{label} failed: {}",
                describe_output_limit(stream, self.config.max_output_bytes, received)
            ))),
            Ending::Exited if captured.exit.success() => None,
            Ending::Exited => {
                let code = captured
                    .exit
                    .code
                    .map(|code| format!(" [exit {code}]"))
                    .unwrap_or_default();
                // A failed process's streams are diagnostics, and diagnostics carry no secret.
                let diagnostic = subprocess_diagnostic(
                    &redactor.redact(&captured.stdout),
                    &redactor.redact(&captured.stderr),
                );
                let mut failure = exec_failed(format!("{label} failed{code}: {diagnostic}"));
                // Only here: a killed process can still exit with a number, and that
                // number describes the kill.
                failure.exit_code = captured.exit.code;
                Some(failure)
            }
        };
        if let Some(failure) = failure {
            return ExecAttempt {
                status: NodeStatus::Failed,
                output: captured_stdout(&redactor.redact(&captured.stdout)),
                certified: None,
                exit_code: failure.exit_code,
                failure: Some(failure),
                warning: None,
            };
        }

        // One trailing line break is the shell's, not the node's.
        let stdout = captured
            .stdout
            .strip_suffix('\n')
            .unwrap_or(&captured.stdout);
        // Only the bounded tail of stderr is relayed, so a verbose success floods nothing.
        let warning = retain_stream_tail(&redactor.redact(&captured.stderr))
            .map(|tail| format!("{label} stderr:\n```\n{tail}\n```"));
        match certify_exec_output(
            &label,
            options.output_format.as_ref(),
            &redactor.redact_line(stdout),
            &redactor,
        ) {
            Ok(certified) => ExecAttempt {
                status: NodeStatus::Completed,
                output: certified.output.clone(),
                certified: Some(certified),
                failure: None,
                warning,
                exit_code: captured.exit.code,
            },
            // The failure quotes the start of the offending stdout; the node keeps none of
            // it as output, as in the reference (the contract error carries no stream).
            Err(failure) => ExecAttempt {
                status: NodeStatus::Failed,
                output: String::new(),
                certified: None,
                failure: Some(failure),
                warning,
                exit_code: None,
            },
        }
    }

    /// Prepare the host for one attempt of a node.
    pub(crate) fn open_host(
        &self,
        run: &RunContext,
        node: &NodeRef,
        attempt: u32,
        step_env: &StepEnv,
    ) -> Result<HostSession, String> {
        let engine_dir = run.engine_dir();
        HostSession::open(
            &run.host,
            host_caller(run, node, attempt),
            &HostSetup {
                engine_dir: &engine_dir,
                bun: &self.config.bun,
                socket_dir: self.config.socket_dir.as_deref(),
                base_path: step_env.vars.get("PATH").map(String::as_str),
            },
        )
    }
}

/// Create the node invocation's scratch directory: the engine makes it before the node
/// runs (`getNodeScratchDir`).
pub(crate) fn prepare_scratch(
    run: &RunContext,
    node: &NodeRef,
    label: &str,
) -> Result<PathBuf, NodeFailure> {
    let scratch = run.node_scratch_dir(node);
    std::fs::create_dir_all(&scratch).map_err(|error| {
        NodeFailure::config(format!(
            "{label} could not be prepared: its scratch directory {} cannot be created: {error}",
            scratch.display()
        ))
    })?;
    Ok(scratch)
}

/// The report of a node that failed before any process started.
pub(crate) fn failed_report(failure: NodeFailure, started: Instant) -> NodeReport {
    let mut report = NodeReport::failed(failure);
    report.duration = started.elapsed();
    report
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn input_names_become_environment_keys() {
        assert_eq!(input_env_key("ends_as"), "INPUTS_ENDS_AS");
        assert_eq!(input_env_key("base-branch"), "INPUTS_BASE_BRANCH");
    }

    #[test]
    fn a_stream_tail_is_trimmed_and_marked_when_cut() {
        assert_eq!(retain_stream_tail("  \n "), None);
        assert_eq!(retain_stream_tail(" warn \n").as_deref(), Some("warn"));
        let long = format!("head{}", "x".repeat(2000));
        let tail = retain_stream_tail(&long).unwrap_or_default();
        assert!(tail.starts_with("…[truncated to last 2000 chars]\n"));
        assert!(tail.ends_with(&"x".repeat(2000)) && !tail.contains("head"));
    }

    #[test]
    fn a_diagnostic_shares_one_budget_between_the_streams() {
        assert_eq!(subprocess_diagnostic("", " boom \n"), "boom");
        assert_eq!(subprocess_diagnostic("context\n", ""), "context");
        assert_eq!(subprocess_diagnostic("", ""), "no diagnostic output");
        assert_eq!(
            subprocess_diagnostic("out", "err"),
            "[stderr]\nerr\n[stdout]\nout"
        );
        let both = subprocess_diagnostic(&"o".repeat(5000), &"e".repeat(5000));
        assert_eq!(js_length(&both), 2000);
        assert!(both.starts_with(&format!("[stderr]\n{}\n[stdout]\n", "e".repeat(1000))));
        let only = subprocess_diagnostic("", &"e".repeat(5000));
        assert_eq!(only, "e".repeat(2000));
    }

    #[test]
    fn stdout_without_a_declared_format_is_the_output() {
        let certified =
            certify_exec_output("Bash node 'n'", None, "plain text", &Redactor::default());
        assert_eq!(
            certified.map(|c| (c.output, c.structured_output)),
            Ok(("plain text".to_owned(), None))
        );
    }

    #[test]
    fn a_declared_format_makes_stdout_a_contract() {
        let schema = Json::parse(
            r#"{"type":"object","properties":{"round":{"type":"integer"},"state":{"type":"string","enum":["open","used_up"]}},"required":["round","state"]}"#,
        )
        .ok();
        let redactor = Redactor::new(["s3cret-value".to_owned()]);
        let label = "Script node 'limit'";
        let ok = certify_exec_output(
            label,
            schema.as_ref(),
            " {\"state\":\"open\",\"round\":2}\n",
            &redactor,
        );
        let ok = ok.unwrap_or_else(|failure| panic!("{failure}"));
        assert_eq!(ok.output, r#"{"state":"open","round":2}"#);
        assert_eq!(
            ok.declared_output_paths,
            Some(vec![vec!["round".to_owned()], vec!["state".to_owned()]])
        );

        let prose = certify_exec_output(label, schema.as_ref(), "done s3cret-value", &redactor);
        let prose = prose.err().unwrap_or_else(|| panic!("prose is not JSON"));
        assert_eq!(
            (prose.kind, prose.retryable),
            (NodeFailureKind::OutputContract, false)
        );
        assert!(prose.message.starts_with(
            "Script node 'limit' declares an output_format, so its stdout must be a single JSON document, but it did not parse: "
        ));
        assert!(
            prose.message.ends_with("stdout began: \"done [REDACTED]\""),
            "{}",
            prose.message
        );

        let wrong = certify_exec_output(
            label,
            schema.as_ref(),
            r#"{"round":"two","state":"open"}"#,
            &redactor,
        );
        let wrong = wrong
            .err()
            .unwrap_or_else(|| panic!("the round is not an integer"));
        assert_eq!(
            wrong.message,
            "Script node 'limit': stdout did not satisfy its declared output_format: /round: must be integer. stdout began: \"{\\\"round\\\":\\\"two\\\",\\\"state\\\":\\\"open\\\"}\""
        );

        let long = certify_exec_output(label, schema.as_ref(), &"x".repeat(300), &redactor);
        let long = long.err().unwrap_or_else(|| panic!("not JSON"));
        assert!(
            long.message
                .ends_with(&format!("\"{}\" …[truncated]", "x".repeat(200)))
        );

        let broken = Json::parse(r#"{"type":"no-such-type"}"#).ok();
        let uncompilable = certify_exec_output(label, broken.as_ref(), "{}", &redactor);
        let message = uncompilable
            .err()
            .map(|failure| failure.message)
            .unwrap_or_default();
        assert!(
            message
                .starts_with("Script node 'limit': its output_format schema cannot be compiled ("),
            "{message}"
        );
        assert!(
            message.ends_with("), so its declared contract cannot be enforced. Fix the schema.")
        );
    }

    #[test]
    fn the_engine_variables_are_all_set() {
        let mut run = RunContext::new("run-1", "/work/item", "/runs/run-1");
        run.base_branch = "main".to_owned();
        run.user_message = "do it".to_owned();
        run.repository = Json::object([("remote", Json::from("https://example.test/o/r"))]);
        let mut node = NodeRef::new("limit");
        node.pack_dir = Some("/packs/software".into());
        let env: BTreeMap<String, String> = engine_env(
            &run,
            &node,
            Path::new("/runs/run-1/.foundry/scratch/nodes/limit"),
            2,
            &["INPUTS_STAGE".to_owned()],
        )
        .into_iter()
        .collect();
        assert_eq!(env["ARTIFACTS_DIR"], "/runs/run-1");
        assert_eq!(env["STATE_DIR"], "");
        assert_eq!(env["PACK_DIR"], "/packs/software");
        assert_eq!(env["WORKFLOW_ID"], "run-1");
        assert_eq!(env["ARGUMENTS"], "do it");
        assert_eq!(
            env["FOUNDRY_RUN_REPOSITORY"],
            r#"{"remote":"https://example.test/o/r"}"#
        );
        let keys = Json::parse(&env["FOUNDRY_RUN_ENV_KEYS"])
            .ok()
            .and_then(|keys| keys.as_array().map(<[Json]>::len));
        assert_eq!(keys, Some(22), "the 21 engine keys and the input key");
        let execution = Json::parse(&env["FOUNDRY_NODE_EXECUTION"]).unwrap_or(Json::Null);
        assert_eq!(execution.get("runId").and_then(Json::as_str), Some("run-1"));
        assert_eq!(execution.get("path").and_then(Json::as_str), Some("limit"));
        assert_eq!(
            execution
                .get("attempt")
                .and_then(|a| a.get("id"))
                .and_then(Json::as_str),
            Some("limit.2")
        );
    }

    #[test]
    fn inputs_come_from_the_run_the_composition_and_the_node() {
        use crate::template::NodeOutput;
        let mut run = RunContext::new("run-1", "/work/item", "/runs/run-1");
        run.inputs = Some(
            [
                ("stage".to_owned(), Json::from("stage-check")),
                ("round".to_owned(), Json::from(2_i64)),
            ]
            .into_iter()
            .collect(),
        );
        run.outputs.insert(
            "verdict".to_owned(),
            NodeOutput::structured(Json::object([("outcome", Json::from("return"))]), None),
        );
        let node = NodeRef::new("end");
        let composed = ComposedInputs {
            inputs: vec![
                ("stage".to_owned(), Binding::Value(Json::from("composed"))),
                (
                    "policy".to_owned(),
                    Binding::Value(Json::from("$INPUTS.policy")),
                ),
                (
                    "last".to_owned(),
                    Binding::Value(Json::from("was $verdict.output.outcome")),
                ),
                ("flag".to_owned(), Binding::Value(Json::Bool(true))),
                (
                    "missing".to_owned(),
                    Binding::From {
                        from: "$absent.output".to_owned(),
                        if_skipped: Some(Json::from("")),
                    },
                ),
            ],
            forwarded: vec!["policy".to_owned()],
        };
        let with = vec![(
            "last".to_owned(),
            Binding::Value(Json::from("$verdict.output")),
        )];
        let scratch = Path::new("/runs/run-1/.foundry/scratch/nodes/end");
        let env = input_env_vars(&run, &node, scratch, Some(&composed), Some(&with))
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            env,
            [
                ("INPUTS_ROUND", "2"),
                // The composed value is nearer than the run's own.
                ("INPUTS_STAGE", "composed"),
                // `policy` is a forwarded setting the run has no value for: left unset.
                ("INPUTS_FLAG", "true"),
                ("INPUTS_MISSING", ""),
                // The node's own binding wins, and keeps the whole value.
                ("INPUTS_LAST", r#"{"outcome":"return"}"#),
            ]
            .map(|(key, value)| (key.to_owned(), value.to_owned()))
        );
        // A bash node has no `with:` of its own, so the composed template applies.
        let env = input_env_vars(&run, &node, scratch, Some(&composed), None)
            .unwrap_or_else(|e| panic!("{e}"));
        assert!(env.contains(&("INPUTS_LAST".to_owned(), "was return".to_owned())));
    }
}
