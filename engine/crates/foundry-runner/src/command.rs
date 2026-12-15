use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio_util::sync::CancellationToken;

use crate::claude::{
    ClaudeDriver, ClaudeEvent, ClaudeOutcome, ClaudeRequest, EventObserver, Resume, SystemPrompt,
    TokenUsage, TurnEnding,
};
use crate::exec::{failed_report, node_execution_value};
use crate::failure::{FailureClass, NodeFailure, NodeFailureKind, ProviderFailure};
use crate::model::{ModelRef, ResolvedModel};
use crate::node::{
    AttemptRecord, NodeEvent, NodeObserver, NodeRef, NodeReport, NodeStatus, RunContext, notify,
};
use crate::retry::{RetryConfig, RetryPolicy, RetryState};
use crate::runner::Runner;
use crate::schema::OutputSchema;
use crate::step_env::StepEnv;
use crate::template::{Binding, build_prompt, resolve_bindings};
use crate::value::{Json, js_float_text};

/// Where a command node's prompt comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PromptSource {
    /// `commands/<name>.md` in the directory of the workflow the node was written in.
    CommandFile {
        /// The workflow's own directory, such as `<pack>/judge`.
        workflow_dir: PathBuf,
        /// The command's name, without `.md`.
        name: String,
    },
    /// The text itself: an inline `prompt:`, or a command file include expansion already
    /// read.
    Inline(String),
}

/// A session a command node continues.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionToContinue {
    /// The session's id.
    pub session_id: String,
    /// True to branch a new session off it and leave it as it was: what Legacy does when
    /// a node continues the session before it in the run, or (`context: same`) the session
    /// the node last had on the item in an earlier run. False continues the session in
    /// place: the node's own session from an earlier round of the same run.
    pub fork: bool,
    /// The model the session's node resolved to when it ran ([`NodeReport::model`]); `None`
    /// when it resolved none. A session of another model is never continued.
    pub model: Option<String>,
}

/// A `command:` node.
#[derive(Debug, Clone, PartialEq)]
pub struct CommandSpec {
    /// The node.
    pub node: NodeRef,
    /// Its prompt.
    pub prompt: PromptSource,
    /// The node's `with:` bindings, in the order written.
    pub with: Vec<(String, Binding)>,
    /// The node's own `model`.
    pub model: Option<ModelRef>,
    /// Its workflow's `model`, used when the node names none.
    pub workflow_model: Option<ModelRef>,
    /// The node's `effort`; else the effort of the model preset it resolves to.
    pub effort: Option<String>,
    /// `allowed_tools`: the node's whole built-in tool set (`--tools`); an empty list
    /// gives it none; `None` leaves the default set.
    pub allowed_tools: Option<Vec<String>>,
    /// `denied_tools` (`--disallowedTools`).
    pub denied_tools: Vec<String>,
    /// `output_format`: the JSON Schema the node's result must fit.
    pub output_format: Option<Json>,
    /// The session to continue, as the engine chose it.
    pub session: Option<SessionToContinue>,
    /// `retry:`; without it an agent node gets two retries on transient failures.
    pub retry: Option<RetryConfig>,
    /// `idle_timeout`: how long the agent may stay silent; else the configured 30 minutes.
    pub idle_timeout: Option<Duration>,
    /// A wall-clock limit for one attempt. Legacy has none for an agent node; this engine
    /// offers it.
    pub timeout: Option<Duration>,
    /// A system prompt for the turn.
    pub system_prompt: Option<SystemPrompt>,
    /// The node's MCP configuration file.
    pub mcp_config: Option<PathBuf>,
    /// The spend limit of one attempt.
    pub max_budget_usd: Option<f64>,
    /// The model used when the first is overloaded.
    pub fallback_model: Option<String>,
    /// Beta headers.
    pub betas: Vec<String>,
}

impl CommandSpec {
    /// A node that runs `prompt` and declares nothing else.
    pub fn new(node: NodeRef, prompt: PromptSource) -> Self {
        Self {
            node,
            prompt,
            with: Vec::new(),
            model: None,
            workflow_model: None,
            effort: None,
            allowed_tools: None,
            denied_tools: Vec::new(),
            output_format: None,
            session: None,
            retry: None,
            idle_timeout: None,
            timeout: None,
            system_prompt: None,
            mcp_config: None,
            max_budget_usd: None,
            fallback_model: None,
            betas: Vec::new(),
        }
    }
}

/// True for a command name that cannot leave the commands directory
/// (`isValidCommandName`).
fn is_valid_command_name(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('.')
        && !name.contains('/')
        && !name.contains('\\')
        && !name.contains("..")
}

/// Read a command file (`readPackagedCommandFile`). The error is the node's failure
/// message.
pub fn load_command_prompt(workflow_dir: &Path, name: &str) -> Result<String, String> {
    if !is_valid_command_name(name) {
        return Err(format!(
            "Invalid command name (potential path traversal): {name}"
        ));
    }
    let path = workflow_dir.join("commands").join(format!("{name}.md"));
    match std::fs::read_to_string(&path) {
        Ok(content) if content.trim().is_empty() => {
            Err(format!("Command file is empty: {}", path.display()))
        }
        Ok(content) => Ok(content),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            Err(format!("Packaged command not found: {}", path.display()))
        }
        Err(error) => Err(format!(
            "Error reading packaged command {}: {error}",
            path.display()
        )),
    }
}

/// The prompt a command node's agent receives (`loadAgentPrompt`): the node's `with:`
/// bindings resolve against upstream outputs and merge over the run's inputs, nearest
/// wins, then the text is substituted on the prompt surface.
pub fn build_command_prompt(
    run: &RunContext,
    node: &NodeRef,
    scratch: Option<&Path>,
    raw: &str,
    with: &[(String, Binding)],
) -> Result<String, String> {
    let bound = resolve_bindings(
        &node.id,
        with,
        &run.template_context(node, scratch, run.inputs.as_ref()),
    )
    .map_err(|error| error.0)?;
    let merged: Option<BTreeMap<String, Json>> = if with.is_empty() {
        None
    } else {
        let mut inputs = run.inputs.clone().unwrap_or_default();
        inputs.extend(bound);
        Some(inputs)
    };
    let inputs = merged.as_ref().or(run.inputs.as_ref());
    let mut prompt =
        build_prompt(raw, &run.template_context(node, scratch, inputs)).map_err(|error| error.0)?;
    if let Some(evidence) = &run.agent_evidence {
        prompt.push_str("\n\n");
        prompt.push_str(evidence);
    }
    Ok(prompt)
}

/// A provider's typed failure as a node failure, worded for the operator
/// (`providerReportedFailure`). The kind comes from the class; the evidence text is only
/// shown.
fn provider_reported_failure(
    node_id: &str,
    failure: &ProviderFailure,
    max_budget_usd: Option<f64>,
) -> NodeFailure {
    let subject = format!("Node '{node_id}'");
    let message = match failure.class {
        FailureClass::BudgetExceeded => {
            let cap = max_budget_usd
                .map(|usd| format!(" of ${usd:.2}"))
                .unwrap_or_default();
            format!("{subject} exceeded cost cap{cap}.")
        }
        FailureClass::Misconfigured => format!(
            "{subject} failed: the provider's configuration must be fixed before it can run; retrying will not help: {}",
            failure.evidence
        ),
        // With a reset time the run can wait for it, so the text gives no resume advice.
        FailureClass::QuotaExhausted => match &failure.reset_at {
            Some(reset_at) => format!(
                "{subject} failed: the provider's usage or credit limit is used up until {reset_at}: {}",
                failure.evidence
            ),
            None => format!(
                "{subject} failed: the provider's usage or credit limit is used up. Resume the run once it reopens: {}",
                failure.evidence
            ),
        },
        class => format!(
            "{subject} failed: provider reported {}: {}",
            class.as_str(),
            failure.evidence
        ),
    };
    let mut node_failure = NodeFailure::new(NodeFailureKind::Provider(failure.class), message);
    node_failure.provider = Some(failure.clone());
    node_failure
}

/// A duration as Legacy prints an idle timeout: minutes, as JavaScript prints a number.
fn minutes(duration: Duration) -> String {
    js_float_text(duration.as_millis() as f64 / 60_000.0)
}

/// How one attempt settled.
struct Settled {
    output: String,
    structured_output: Option<Json>,
    failure: Option<NodeFailure>,
}

impl Settled {
    fn failed(failure: NodeFailure, output: &str) -> Self {
        Self {
            output: output.to_owned(),
            structured_output: None,
            failure: Some(failure),
        }
    }
}

/// Decide what a finished turn means for its node (`runWorkload`, `finishTurnOutput`,
/// `acceptStructuredOutput`, `structuredOutputFailure`, `emptyOutputFailure`).
fn settle(
    node_id: &str,
    provider: &str,
    outcome: &ClaudeOutcome,
    schema: Option<&OutputSchema>,
    idle_timeout: Duration,
    timeout: Option<Duration>,
    max_budget_usd: Option<f64>,
) -> Settled {
    let schema_unmet = |message: String| {
        NodeFailure::new(
            NodeFailureKind::Provider(FailureClass::SchemaUnmet),
            message,
        )
    };
    let timed_out = |message: String| NodeFailure::new(NodeFailureKind::Timeout, message);
    match outcome.ending {
        // A cancellation wins over whatever error the kill caused.
        TurnEnding::Cancelled => {
            return Settled::failed(
                NodeFailure::new(NodeFailureKind::Cancelled, "Cancelled by user"),
                &outcome.text,
            );
        }
        TurnEnding::Timeout => {
            let millis = timeout.map_or(0, |timeout| timeout.as_millis());
            return Settled::failed(
                timed_out(format!("Node '{node_id}' timed out after {millis}ms")),
                &outcome.text,
            );
        }
        TurnEnding::IdleTimeout => {
            let idle = minutes(idle_timeout);
            let message = if schema.is_some() {
                // Reporting "the model replied with prose" for a silence would mislead.
                format!(
                    "Node '{node_id}': timed out (no output for {idle} min) before producing the required structured output."
                )
            } else if outcome.text.trim().is_empty() {
                format!(
                    "Node '{node_id}' timed out with no output (idle for {idle} min). Consider increasing idle_timeout or reducing prompt size."
                )
            } else {
                format!(
                    "Node '{node_id}' failed: timed out after {idle} min without an event while waiting for result from provider '{provider}', before the provider signalled that its turn settled. Its work may be incomplete."
                )
            };
            return Settled::failed(timed_out(message), "");
        }
        TurnEnding::Completed => {}
    }
    if let Some(failure) = &outcome.failure {
        return Settled::failed(
            provider_reported_failure(node_id, failure, max_budget_usd),
            "",
        );
    }
    let Some(schema) = schema else {
        if outcome.text.trim().is_empty() {
            let message = format!(
                "Node '{node_id}' produced no assistant output. The provider stream closed without yielding content — likely a silent provider rejection or stream interruption."
            );
            return Settled::failed(
                NodeFailure::new(NodeFailureKind::Provider(FailureClass::Transient), message),
                "",
            );
        }
        return Settled {
            output: outcome.text.clone(),
            structured_output: None,
            failure: None,
        };
    };
    // Validated for every result: the binary constrains the answer to the schema, yet a
    // refusal or a cut-off answer still gets past it. Claude Code already retried inside the
    // turn, so a miss here is not asked again in the same attempt.
    let Some(value) = &outcome.structured_output else {
        return Settled::failed(
            schema_unmet(format!(
                "Node '{node_id}': output_format declared but the provider returned no schema-valid structured output. The model likely replied with prose, refused, or emitted unparseable JSON."
            )),
            "",
        );
    };
    let errors = schema.validate(value);
    if !errors.is_empty() {
        return Settled::failed(
            schema_unmet(format!(
                "Node '{node_id}': output_format declared but the provider's structured output failed schema validation: {}",
                errors.join("; ")
            )),
            "",
        );
    }
    Settled {
        output: value.canonical_text(),
        structured_output: Some(value.clone()),
        failure: None,
    }
}

/// One path component made of `text`: letters, digits, `.`, `-` and `_` are kept, anything
/// else becomes `_`, and a leading dot is covered so the name is never `.` or `..`.
fn file_safe(text: &str) -> String {
    let name: String = text
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect();
    if name.is_empty() || name.starts_with('.') {
        format!("_{name}")
    } else {
        name
    }
}

/// The usage of an attempt that ran more than one turn (a stale resume, then a fresh one).
#[derive(Default)]
struct AttemptUsage {
    cost_usd: Option<f64>,
    tokens: Option<TokenUsage>,
    num_turns: Option<u64>,
}

impl AttemptUsage {
    fn add(&mut self, outcome: &ClaudeOutcome) {
        if let Some(cost) = outcome.cost_usd {
            self.cost_usd = Some(self.cost_usd.unwrap_or(0.0) + cost);
        }
        if let Some(tokens) = outcome.tokens {
            self.tokens = Some(self.tokens.map_or(tokens, |total| total.plus(tokens)));
        }
        if let Some(turns) = outcome.num_turns {
            self.num_turns = Some(self.num_turns.unwrap_or(0) + turns);
        }
    }
}

/// What every attempt of one command node shares.
struct CommandRun<'a> {
    run: &'a RunContext,
    spec: &'a CommandSpec,
    step_env: &'a StepEnv,
    cancel: &'a CancellationToken,
    observer: Option<&'a NodeObserver>,
    prompt: String,
    model: Option<ResolvedModel>,
    schema: Option<OutputSchema>,
}

impl Runner {
    /// Run a command node to its end: build its prompt, resolve its model, run the agent
    /// (continuing a session when the engine names one), validate its structured output,
    /// and retry as its `retry:` says, or twice on transient failures when it says nothing.
    pub async fn run_command(
        &self,
        run: &RunContext,
        spec: &CommandSpec,
        step_env: &StepEnv,
        cancel: &CancellationToken,
        observer: Option<&NodeObserver>,
    ) -> NodeReport {
        let started = Instant::now();
        let node = &spec.node;
        if let Err(failure) = step_env.require_needs(&node.id) {
            return failed_report(failure, started);
        }
        let raw = match &spec.prompt {
            PromptSource::Inline(text) => Ok(text.clone()),
            PromptSource::CommandFile { workflow_dir, name } => {
                load_command_prompt(workflow_dir, name)
            }
        };
        let raw = match raw {
            Ok(raw) => raw,
            Err(message) => return failed_report(NodeFailure::config(message), started),
        };
        let scratch = run.node_scratch_dir(node);
        if let Err(error) = std::fs::create_dir_all(&scratch) {
            let message = format!(
                "Node '{}' could not be prepared: its scratch directory {} cannot be created: {error}",
                node.id,
                scratch.display()
            );
            return failed_report(NodeFailure::config(message), started);
        }
        let prompt = match build_command_prompt(run, node, Some(&scratch), &raw, &spec.with) {
            Ok(prompt) => prompt,
            Err(message) => return failed_report(NodeFailure::config(message), started),
        };
        let model = match self
            .config
            .models
            .resolve_for_node(spec.model.as_ref(), spec.workflow_model.as_ref())
        {
            Ok(model) => model,
            Err(error) => return failed_report(NodeFailure::config(error.0), started),
        };
        // Compiled before the turn: an uncompilable schema cannot be enforced, and finding
        // that out afterwards would be finding it out after paying for the turn.
        let schema = match spec
            .output_format
            .as_ref()
            .map(OutputSchema::compile)
            .transpose()
        {
            Ok(schema) => schema,
            Err(error) => {
                let message = format!(
                    "Node '{}': its output_format schema cannot be compiled ({}), so its declared contract cannot be enforced. Fix the schema.",
                    node.id, error.0
                );
                return failed_report(NodeFailure::config(message), started);
            }
        };

        let mut report = NodeReport::empty(NodeStatus::Failed);
        report.model.clone_from(&model);
        report.declared_output_paths = schema
            .as_ref()
            .and_then(|schema| schema.declared_paths().cloned());

        // A session from another model is never continued, and the run says so.
        let node_model = model.as_ref().map(|model| model.model.clone());
        let mut resume = match &spec.session {
            Some(session) if session.model != node_model => {
                let provider = model
                    .as_ref()
                    .map_or(crate::model::CLAUDE_PROVIDER, |m| m.provider.as_str());
                let pair = |model: &Option<String>| match model {
                    Some(model) => format!("`{provider}` / `{model}`"),
                    None => format!("`{provider}`"),
                };
                let warning = format!(
                    "Node `{}`: started fresh instead of continuing its last session, which ran on {}; the node now resolves to {}.",
                    node.id,
                    pair(&session.model),
                    pair(&node_model)
                );
                notify(observer, &NodeEvent::Warning(&warning));
                report.warnings.push(warning);
                None
            }
            Some(session) => Some(Resume {
                session_id: session.session_id.clone(),
                fork: session.fork,
            }),
            None => None,
        };

        let command = CommandRun {
            run,
            spec,
            step_env,
            cancel,
            observer,
            prompt,
            model,
            schema,
        };
        let policy = RetryPolicy::for_agent(spec.retry.as_ref());
        let mut retries = RetryState::default();
        let mut attempt: u32 = 1;
        loop {
            let settled = self
                .run_command_attempt(&command, attempt, &mut resume, &mut report)
                .await;
            report.output = settled.output;
            report.structured_output = settled.structured_output;
            report.failure = settled.failure;
            let Some(failure) = report.failure.clone() else {
                report.status = NodeStatus::Completed;
                break;
            };
            let retry = (self.config.retries && !cancel.is_cancelled())
                .then(|| retries.next(&policy, &self.config.retry_timing, &failure))
                .flatten();
            let Some(retry) = retry else { break };
            notify(
                observer,
                &NodeEvent::RetryScheduled {
                    retry: &retry,
                    failure: &failure,
                },
            );
            tokio::select! {
                () = tokio::time::sleep(retry.delay) => {}
                () = cancel.cancelled() => {
                    report.failure = Some(NodeFailure::new(NodeFailureKind::Cancelled, "Cancelled by user"));
                    break;
                }
            }
            attempt += 1;
        }
        if report.status != NodeStatus::Completed {
            report.declared_output_paths = None;
        }
        report.duration = started.elapsed();
        report
    }

    /// One attempt: one turn, or two when the session to continue no longer exists.
    async fn run_command_attempt(
        &self,
        command: &CommandRun<'_>,
        attempt: u32,
        resume: &mut Option<Resume>,
        report: &mut NodeReport,
    ) -> Settled {
        let CommandRun {
            run,
            spec,
            step_env,
            cancel,
            observer,
            ..
        } = *command;
        let node = &spec.node;
        let attempt_started = Instant::now();
        let stream_file = self.config.stream_dir.as_ref().map(|dir| {
            dir.join(file_safe(&run.run_id))
                .join(format!("{}.{attempt}.jsonl", file_safe(&node.invocation)))
        });
        notify(
            observer,
            &NodeEvent::AttemptStarted {
                attempt,
                stream_file: stream_file.as_deref(),
            },
        );

        let record = |failure: Option<NodeFailure>,
                      usage: AttemptUsage,
                      outcome: Option<&ClaudeOutcome>| AttemptRecord {
            attempt,
            failure,
            session_id: outcome.and_then(|outcome| outcome.session_id.clone()),
            stream_file: stream_file.clone(),
            cost_usd: usage.cost_usd,
            tokens: usage.tokens,
            num_turns: usage.num_turns,
            exit_code: outcome
                .and_then(|outcome| outcome.exit)
                .and_then(|exit| exit.code),
            duration: attempt_started.elapsed(),
        };

        let session = match self.open_host(run, node, attempt, step_env) {
            Ok(session) => session,
            Err(message) => {
                let failure = NodeFailure::config(format!(
                    "Node '{}' could not be prepared: {message}",
                    node.id
                ));
                report.add_attempt(record(Some(failure.clone()), AttemptUsage::default(), None));
                return Settled::failed(failure, "");
            }
        };
        // An agent gets the run's id, its own identity for the host command, and the host
        // command; what a prompt needs besides is substituted into its text.
        let mut env = step_env.vars.clone();
        env.insert("WORKFLOW_ID".to_owned(), run.run_id.clone());
        env.insert(
            "FOUNDRY_NODE_EXECUTION".to_owned(),
            node_execution_value(run, node, attempt),
        );
        env.extend(session.env.iter().cloned());

        let mut request = ClaudeRequest::new(command.prompt.clone(), run.cwd.clone(), env);
        request.model = command.model.as_ref().map(|model| model.model.clone());
        request.effort = spec.effort.clone().or_else(|| {
            command
                .model
                .as_ref()
                .and_then(|model| model.effort.clone())
        });
        request.output_schema.clone_from(&spec.output_format);
        request.allowed_tools.clone_from(&spec.allowed_tools);
        request.denied_tools.clone_from(&spec.denied_tools);
        request.system_prompt.clone_from(&spec.system_prompt);
        request.mcp_config.clone_from(&spec.mcp_config);
        request.max_budget_usd = spec.max_budget_usd;
        request.fallback_model.clone_from(&spec.fallback_model);
        request.betas.clone_from(&spec.betas);
        request.raw_sink.clone_from(&stream_file);
        request.idle_timeout = spec.idle_timeout;
        request.timeout = spec.timeout;
        request.cancel = cancel.clone();
        request.redactor = step_env.redactor();
        request.lines = observer.cloned().map(|o| {
            Arc::new(move |line: &str| o(&NodeEvent::ProviderLine(line)))
                as crate::claude::LineObserver
        });
        request.observer = observer.cloned().map(|observer| {
            Arc::new(move |event: &ClaudeEvent| observer(&NodeEvent::Claude(event)))
                as EventObserver
        });

        let mut config = self.config.claude.clone();
        if run.agent_evidence.is_some() {
            config.prompt_delivery = crate::claude::PromptDelivery::Stdin;
        }
        let driver = if command
            .model
            .as_ref()
            .is_some_and(|m| m.provider == crate::model::CODEX_PROVIDER)
        {
            config.binary.clone_from(&self.config.codex);
            ClaudeDriver::codex(config, self.launcher.clone())
        } else {
            ClaudeDriver::new(config, self.launcher.clone())
        };
        let mut usage = AttemptUsage::default();
        request.resume.clone_from(resume);
        let mut outcome = driver.run(request.clone()).await;
        usage.add(&outcome);
        // A session that no longer exists fails the resume before any work: start afresh,
        // once, and say that the earlier context is gone (`withStaleResumeRetry`).
        if outcome.session_not_found && request.resume.is_some() && outcome.text.trim().is_empty() {
            let warning = format!(
                "Node `{}`: could not resume the prior session — continued with a fresh session, so the earlier context was not restored.",
                node.id
            );
            notify(observer, &NodeEvent::Warning(&warning));
            report.warnings.push(warning);
            // Later attempts must not try the lost session again.
            *resume = None;
            request.resume = None;
            outcome = driver.run(request).await;
            usage.add(&outcome);
        }
        drop(session);

        let idle_timeout = spec.idle_timeout.unwrap_or(self.config.claude.idle_timeout);
        let settled = settle(
            &node.id,
            command
                .model
                .as_ref()
                .map_or(crate::model::CLAUDE_PROVIDER, |m| m.provider.as_str()),
            &outcome,
            command.schema.as_ref(),
            idle_timeout,
            spec.timeout,
            spec.max_budget_usd,
        );
        if outcome.resolved_model.is_some() {
            report.resolved_model.clone_from(&outcome.resolved_model);
        }
        report.add_attempt(record(settled.failure.clone(), usage, Some(&outcome)));
        settled
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::launcher::ExitState;
    use crate::template::NodeOutput;

    fn outcome(ending: TurnEnding) -> ClaudeOutcome {
        ClaudeOutcome {
            ending,
            session_id: Some("s-1".to_owned()),
            text: String::new(),
            structured_output: None,
            failure: None,
            error_subtype: None,
            errors: Vec::new(),
            saw_result: true,
            cost_usd: None,
            tokens: None,
            num_turns: None,
            stop_reason: None,
            resolved_model: None,
            session_not_found: false,
            exit: Some(ExitState {
                code: Some(0),
                signal: None,
            }),
            stderr_tail: String::new(),
            lines: 3,
            duration: Duration::ZERO,
        }
    }

    fn verdict_schema() -> OutputSchema {
        let schema = Json::parse(
            r#"{"type":"object","properties":{"outcome":{"type":"string","enum":["approve","return"]}},"required":["outcome"]}"#,
        )
        .unwrap_or(Json::Null);
        OutputSchema::compile(&schema).unwrap_or_else(|error| panic!("{}", error.0))
    }

    const IDLE: Duration = Duration::from_secs(30 * 60);

    #[test]
    fn a_command_file_is_read_from_the_workflows_own_commands() {
        let dir = std::env::temp_dir().join(format!("foundry-command-{}", uuid::Uuid::new_v4()));
        let commands = dir.join("commands");
        std::fs::create_dir_all(&commands).unwrap_or_else(|error| panic!("{error}"));
        std::fs::write(commands.join("judge.md"), "Judge $ARGUMENTS\n")
            .unwrap_or_else(|error| panic!("{error}"));
        std::fs::write(commands.join("blank.md"), " \n").unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(
            load_command_prompt(&dir, "judge").as_deref(),
            Ok("Judge $ARGUMENTS\n")
        );
        assert_eq!(
            load_command_prompt(&dir, "missing"),
            Err(format!(
                "Packaged command not found: {}",
                commands.join("missing.md").display()
            ))
        );
        assert_eq!(
            load_command_prompt(&dir, "blank"),
            Err(format!(
                "Command file is empty: {}",
                commands.join("blank.md").display()
            ))
        );
        for name in ["../judge", "a/b", ".hidden", "", "a\\b"] {
            assert_eq!(
                load_command_prompt(&dir, name),
                Err(format!(
                    "Invalid command name (potential path traversal): {name}"
                ))
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn host_evidence_is_literal_and_absent_from_template_context_and_debug() {
        let mut run = RunContext::new("run-1", "/work", "/artifacts");
        run.agent_evidence = Some("private-evidence $WORKFLOW_ID".into());
        let node = NodeRef::new("build");
        let text = build_command_prompt(&run, &node, None, "Act $WORKFLOW_ID", &[]);
        assert_eq!(
            text.as_deref(),
            Ok("Act run-1\n\nprivate-evidence $WORKFLOW_ID")
        );
        assert!(
            run.template_context(&node, None, None)
                .issue_context
                .is_none()
        );
        assert!(!format!("{run:?}").contains("private-evidence"));
    }

    #[test]
    fn the_prompt_binds_with_over_the_run_inputs_and_appends_the_issue() {
        let mut run = RunContext::new("run-1", "/work", "/runs/run-1");
        run.user_message = "issue 7".to_owned();
        run.issue_context = Some("The issue body with $ARGUMENTS in it.".to_owned());
        run.inputs = Some(
            [
                ("item".to_owned(), Json::from("issue-7")),
                ("plan".to_owned(), Json::from("the run's plan")),
            ]
            .into_iter()
            .collect(),
        );
        run.outputs.insert(
            "plan".to_owned(),
            NodeOutput::structured(
                Json::object([("summary", Json::from("the node's plan"))]),
                None,
            ),
        );
        let node = NodeRef::new("build");
        let with = vec![(
            "plan".to_owned(),
            Binding::Value(Json::from("$plan.output.summary")),
        )];
        let raw = "Build $INPUTS.item for $ARGUMENTS.\nPlan: $INPUTS.plan\nRun $WORKFLOW_ID in $ARTIFACTS_DIR";
        let prompt = build_command_prompt(&run, &node, None, raw, &with);
        assert_eq!(
            prompt.as_deref(),
            Ok(
                "Build issue-7 for issue 7.\nPlan: the node's plan\nRun run-1 in /runs/run-1\n\n---\n\nThe issue body with $ARGUMENTS in it."
            )
        );
        // Without a binding the run's own input answers, and a placed context is not repeated.
        let placed = build_command_prompt(&run, &node, None, "Plan: $INPUTS.plan\n$CONTEXT", &[]);
        assert_eq!(
            placed.as_deref(),
            Ok("Plan: the run's plan\nThe issue body with $ARGUMENTS in it.")
        );
        let unknown = build_command_prompt(&run, &node, None, "$INPUTS.nope", &[]);
        assert!(unknown.is_err());
    }

    #[test]
    fn provider_failures_are_worded_for_the_operator() {
        let mut quota = ProviderFailure::new(FailureClass::QuotaExhausted, "You've hit your limit");
        let without = provider_reported_failure("judge", &quota, None);
        assert_eq!(
            without.message,
            "Node 'judge' failed: the provider's usage or credit limit is used up. Resume the run once it reopens: You've hit your limit"
        );
        quota.reset_at = Some("2026-12-14T11:00:00.000Z".to_owned());
        let with = provider_reported_failure("judge", &quota, None);
        assert_eq!(
            with.message,
            "Node 'judge' failed: the provider's usage or credit limit is used up until 2026-12-14T11:00:00.000Z: You've hit your limit"
        );
        assert_eq!(
            (with.kind.as_str(), with.reset_at()),
            ("fatal", Some("2026-12-14T11:00:00.000Z"))
        );
        let budget = ProviderFailure::new(FailureClass::BudgetExceeded, "error_max_budget_usd");
        assert_eq!(
            provider_reported_failure("n", &budget, Some(2.5)).message,
            "Node 'n' exceeded cost cap of $2.50."
        );
        assert_eq!(
            provider_reported_failure("n", &budget, None).message,
            "Node 'n' exceeded cost cap."
        );
        let setup = ProviderFailure::new(FailureClass::Misconfigured, "no such model");
        assert_eq!(
            provider_reported_failure("n", &setup, None).message,
            "Node 'n' failed: the provider's configuration must be fixed before it can run; retrying will not help: no such model"
        );
        let overloaded = ProviderFailure::new(FailureClass::Overloaded, "Overloaded");
        let failure = provider_reported_failure("n", &overloaded, None);
        assert_eq!(
            failure.message,
            "Node 'n' failed: provider reported overloaded: Overloaded"
        );
        assert_eq!(
            failure.kind,
            NodeFailureKind::Provider(FailureClass::Overloaded)
        );
    }

    #[test]
    fn a_result_is_the_text_or_the_validated_structured_output() {
        let mut prose = outcome(TurnEnding::Completed);
        prose.text = "Done.".to_owned();
        let settled = settle("n", "claude", &prose, None, IDLE, None, None);
        assert_eq!((settled.output.as_str(), settled.failure), ("Done.", None));

        let schema = verdict_schema();
        let mut fits = outcome(TurnEnding::Completed);
        fits.text = "prose around it".to_owned();
        fits.structured_output = Json::parse(r#"{"outcome":"approve"}"#).ok();
        let settled = settle("n", "claude", &fits, Some(&schema), IDLE, None, None);
        assert_eq!(settled.output, r#"{"outcome":"approve"}"#);
        assert!(settled.structured_output.is_some() && settled.failure.is_none());

        let missing = settle("n", "claude", &prose, Some(&schema), IDLE, None, None);
        let failure = missing
            .failure
            .unwrap_or_else(|| panic!("a prose answer misses the schema"));
        assert_eq!(
            failure.kind,
            NodeFailureKind::Provider(FailureClass::SchemaUnmet)
        );
        assert_eq!(
            failure.message,
            "Node 'n': output_format declared but the provider returned no schema-valid structured output. The model likely replied with prose, refused, or emitted unparseable JSON."
        );

        let mut wrong = outcome(TurnEnding::Completed);
        wrong.structured_output = Json::parse(r#"{"outcome":"maybe"}"#).ok();
        let failure = settle("n", "claude", &wrong, Some(&schema), IDLE, None, None)
            .failure
            .unwrap_or_else(|| panic!("invalid"));
        assert_eq!(
            failure.message,
            "Node 'n': output_format declared but the provider's structured output failed schema validation: /outcome: must be equal to one of the allowed values (approve, return)"
        );

        let empty = settle(
            "n",
            "claude",
            &outcome(TurnEnding::Completed),
            None,
            IDLE,
            None,
            None,
        );
        let failure = empty
            .failure
            .unwrap_or_else(|| panic!("no output is a failure"));
        assert_eq!(
            failure.kind,
            NodeFailureKind::Provider(FailureClass::Transient)
        );
        assert!(
            failure
                .message
                .starts_with("Node 'n' produced no assistant output.")
        );
    }

    #[test]
    fn a_turn_that_was_stopped_fails_with_its_cause() {
        let mut cancelled = outcome(TurnEnding::Cancelled);
        cancelled.text = "partial".to_owned();
        // The kill makes the process fail; the cancellation still names the cause.
        cancelled.failure = Some(ProviderFailure::new(FailureClass::Transient, "killed"));
        let settled = settle("n", "claude", &cancelled, None, IDLE, None, None);
        assert_eq!(settled.output, "partial");
        assert_eq!(
            settled
                .failure
                .map(|failure| (failure.kind, failure.message)),
            Some((NodeFailureKind::Cancelled, "Cancelled by user".to_owned()))
        );

        let silent = settle(
            "n",
            "claude",
            &outcome(TurnEnding::IdleTimeout),
            None,
            IDLE,
            None,
            None,
        );
        assert_eq!(
            silent.failure.map(|failure| (failure.kind, failure.message)),
            Some((
                NodeFailureKind::Timeout,
                "Node 'n' timed out with no output (idle for 30 min). Consider increasing idle_timeout or reducing prompt size."
                    .to_owned()
            ))
        );
        let schema = verdict_schema();
        let short = settle(
            "n",
            "claude",
            &outcome(TurnEnding::IdleTimeout),
            Some(&schema),
            Duration::from_secs(90),
            None,
            None,
        );
        assert_eq!(
            short.failure.map(|failure| failure.message).as_deref(),
            Some(
                "Node 'n': timed out (no output for 1.5 min) before producing the required structured output."
            )
        );
        let mut talking = outcome(TurnEnding::IdleTimeout);
        talking.text = "Working on it".to_owned();
        let message = settle("n", "claude", &talking, None, IDLE, None, None)
            .failure
            .map(|failure| failure.message);
        assert_eq!(
            message.as_deref(),
            Some(
                "Node 'n' failed: timed out after 30 min without an event while waiting for result from provider 'claude', before the provider signalled that its turn settled. Its work may be incomplete."
            )
        );

        let codex = settle("n", "codex", &talking, None, IDLE, None, None);
        assert!(codex.failure.unwrap().message.contains("provider 'codex'"));

        let late = settle(
            "n",
            "claude",
            &outcome(TurnEnding::Timeout),
            None,
            IDLE,
            Some(Duration::from_millis(1500)),
            None,
        );
        assert_eq!(
            late.failure.map(|failure| (failure.kind, failure.message)),
            Some((
                NodeFailureKind::Timeout,
                "Node 'n' timed out after 1500ms".to_owned()
            ))
        );
    }

    #[test]
    fn stream_file_names_are_safe() {
        assert_eq!(file_safe("run/../1"), "run_.._1");
        assert_eq!(
            file_safe("rounds.verdict__verdict-2"),
            "rounds.verdict__verdict-2"
        );
        assert_eq!(file_safe(".."), "_..");
        assert_eq!(file_safe(""), "_");
    }
}
