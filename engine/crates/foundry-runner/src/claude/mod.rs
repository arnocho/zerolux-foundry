mod args;
mod codex;
mod spend;
mod stream;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio_util::sync::CancellationToken;

pub use spend::TokenUsage;
pub use stream::{ClaudeEvent, TurnResult};

use crate::failure::{FailureClass, ProviderFailure};
use crate::launcher::{ExitState, LaunchError, Launched, ProcessLauncher, ProcessSpec, TreeSignal};
use crate::redact::Redactor;
use crate::value::{Json, js_suffix};

/// How the prompt reaches the binary.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PromptDelivery {
    /// As the argument of `-p` up to 96 KiB (the form verified against the real binary),
    /// on stdin beyond (an argument that long is refused by the operating system).
    #[default]
    Auto,
    /// Always as the argument of `-p`.
    Argument,
    /// Always on stdin.
    Stdin,
}

/// What Legacy scopes a workflow node to, beyond its own options. Each switch can be turned
/// off if a version of the binary refuses its flag.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WorkflowScope {
    /// No ambient skill: Legacy sets `skills: []` for a node that names none
    /// (`--disable-slash-commands`).
    pub no_ambient_skills: bool,
    /// Only the MCP servers the node names (`--strict-mcp-config`).
    pub strict_mcp_config: bool,
    /// The system prompt is not recorded in the session, so a node that resumes another
    /// session brings its own (`--system-prompt-snapshot off`).
    pub per_request_system_prompt: bool,
    /// Hook lifecycle lines in the stream (`--include-hook-events`).
    pub hook_events: bool,
}

impl Default for WorkflowScope {
    fn default() -> Self {
        Self {
            no_ambient_skills: true,
            strict_mcp_config: true,
            per_request_system_prompt: true,
            hook_events: true,
        }
    }
}

/// How this installation runs the binary.
#[derive(Debug, Clone)]
pub struct ClaudeConfig {
    /// The path of the `claude` binary, from the installation's configuration.
    pub binary: PathBuf,
    /// The model of a node that names none; `None` leaves the choice to the binary.
    pub default_model: Option<String>,
    /// Which settings the binary loads (`--setting-sources`). the original default: project
    /// and user.
    pub setting_sources: Vec<String>,
    /// How the prompt reaches the binary.
    pub prompt_delivery: PromptDelivery,
    /// The scope of a workflow node.
    pub scope: WorkflowScope,
    /// How long the binary may take to write its first line (Legacy: 60 s).
    pub first_event_timeout: Duration,
    /// How long it may stay silent afterwards (the original `STEP_IDLE_TIMEOUT_MS`: 30 min).
    pub idle_timeout: Duration,
    /// How long the process may take to exit once its result is in.
    pub exit_grace: Duration,
    /// Arguments appended after every other.
    pub extra_args: Vec<String>,
}

impl ClaudeConfig {
    /// The reference defaults for the binary at `binary`.
    pub fn new(binary: impl Into<PathBuf>) -> Self {
        Self {
            binary: binary.into(),
            default_model: None,
            setting_sources: vec!["project".to_owned(), "user".to_owned()],
            prompt_delivery: PromptDelivery::Auto,
            scope: WorkflowScope::default(),
            first_event_timeout: Duration::from_secs(60),
            idle_timeout: Duration::from_secs(30 * 60),
            exit_grace: Duration::from_secs(10),
            extra_args: Vec::new(),
        }
    }
}

/// A session to continue.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resume {
    /// The session's id.
    pub session_id: String,
    /// True to branch a new session off it (`--fork-session`), leaving it as it was.
    pub fork: bool,
}

/// A system prompt for the turn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SystemPrompt {
    /// Appended to Claude Code's own (`--append-system-prompt`).
    Append(String),
    /// Used instead of Claude Code's own (`--system-prompt`).
    Replace(String),
}

/// Called with every event of a turn, as it is read.
pub type EventObserver = Arc<dyn Fn(&ClaudeEvent) + Send + Sync>;
/// A redacted provider record for an attempt's stream index.
pub type LineObserver = Arc<dyn Fn(&str) + Send + Sync>;

/// One turn to run.
#[derive(Clone)]
pub struct ClaudeRequest {
    /// The prompt.
    pub prompt: String,
    /// The working directory.
    pub cwd: PathBuf,
    /// The step's whole environment.
    pub env: BTreeMap<String, String>,
    /// The model (`--model`).
    pub model: Option<String>,
    /// The reasoning effort (`--effort`).
    pub effort: Option<String>,
    /// The JSON Schema the result must fit (`--json-schema`).
    pub output_schema: Option<Json>,
    /// The session to continue (`--resume`, `--fork-session`).
    pub resume: Option<Resume>,
    /// The node's whole built-in tool set (`--tools`); `None` leaves the default set.
    pub allowed_tools: Option<Vec<String>>,
    /// Tools the node may not use (`--disallowedTools`).
    pub denied_tools: Vec<String>,
    /// The system prompt.
    pub system_prompt: Option<SystemPrompt>,
    /// An MCP configuration file (`--mcp-config`).
    pub mcp_config: Option<PathBuf>,
    /// The spend limit of the turn (`--max-budget-usd`).
    pub max_budget_usd: Option<f64>,
    /// The model used when the first is overloaded (`--fallback-model`).
    pub fallback_model: Option<String>,
    /// Beta headers (`--betas`).
    pub betas: Vec<String>,
    /// Subagent definitions (`--agents`).
    pub agents: Option<Json>,
    /// Extra settings (`--settings`).
    pub settings: Option<Json>,
    /// The JSONL file every raw line is appended to.
    pub raw_sink: Option<PathBuf>,
    /// The node's own idle timeout, over the configured one.
    pub idle_timeout: Option<Duration>,
    /// A wall-clock limit for the whole turn.
    pub timeout: Option<Duration>,
    /// Cancelling it ends the turn at once.
    pub cancel: CancellationToken,
    /// Hides the step's secrets in what the turn leaves behind.
    pub redactor: Redactor,
    /// Called with every event.
    pub observer: Option<EventObserver>,
    /// Receive the original redacted lines, including records without typed events.
    pub lines: Option<LineObserver>,
}

impl ClaudeRequest {
    /// A turn with this prompt, working directory and environment, and nothing else set.
    pub fn new(
        prompt: impl Into<String>,
        cwd: impl Into<PathBuf>,
        env: BTreeMap<String, String>,
    ) -> Self {
        Self {
            prompt: prompt.into(),
            cwd: cwd.into(),
            env,
            model: None,
            effort: None,
            output_schema: None,
            resume: None,
            allowed_tools: None,
            denied_tools: Vec::new(),
            system_prompt: None,
            mcp_config: None,
            max_budget_usd: None,
            fallback_model: None,
            betas: Vec::new(),
            agents: None,
            settings: None,
            raw_sink: None,
            idle_timeout: None,
            timeout: None,
            cancel: CancellationToken::new(),
            redactor: Redactor::default(),
            observer: None,
            lines: None,
        }
    }
}

impl std::fmt::Debug for ClaudeRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // The environment holds the step's secrets: names only, and no prompt text.
        f.debug_struct("ClaudeRequest")
            .field("prompt_bytes", &self.prompt.len())
            .field("cwd", &self.cwd)
            .field("env", &self.env.keys().collect::<Vec<_>>())
            .field("model", &self.model)
            .field("resume", &self.resume)
            .field("allowed_tools", &self.allowed_tools)
            .field("denied_tools", &self.denied_tools)
            .finish_non_exhaustive()
    }
}

/// How a turn stopped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TurnEnding {
    /// The stream ended by itself (with or without a result).
    Completed,
    /// The turn was cancelled.
    Cancelled,
    /// The binary stayed silent longer than the idle timeout.
    IdleTimeout,
    /// The turn passed its wall-clock limit.
    Timeout,
}

/// What one turn produced.
#[derive(Debug, Clone, PartialEq)]
pub struct ClaudeOutcome {
    /// How the turn stopped.
    pub ending: TurnEnding,
    /// The session the turn ran in.
    pub session_id: Option<String>,
    /// The final text: the result's, else every assistant text block so far.
    pub text: String,
    /// The structured output, when the result carried one.
    pub structured_output: Option<Json>,
    /// Why the turn failed, when the provider or the process said so.
    pub failure: Option<ProviderFailure>,
    /// The binary's own result subtype for a failed result
    /// (`stream_ended_without_result` when it wrote none).
    pub error_subtype: Option<String>,
    /// The binary's error lines.
    pub errors: Vec<String>,
    /// True when a result line was read.
    pub saw_result: bool,
    /// The turn's cost; `None` when it cannot be known.
    pub cost_usd: Option<f64>,
    /// The turn's tokens; `None` when they cannot be known.
    pub tokens: Option<TokenUsage>,
    /// How many turns the agent took.
    pub num_turns: Option<u64>,
    /// Why the agent stopped.
    pub stop_reason: Option<String>,
    /// The concrete model that did the work.
    pub resolved_model: Option<String>,
    /// True when the session to resume no longer exists; the caller may start afresh.
    pub session_not_found: bool,
    /// How the process exited, when it was waited for.
    pub exit: Option<ExitState>,
    /// The end of the binary's stderr, secrets hidden.
    pub stderr_tail: String,
    /// How many lines the binary wrote.
    pub lines: u64,
    /// How long the turn took.
    pub duration: Duration,
}

impl ClaudeOutcome {
    fn empty(started: Instant) -> Self {
        Self {
            ending: TurnEnding::Completed,
            session_id: None,
            text: String::new(),
            structured_output: None,
            failure: None,
            error_subtype: None,
            errors: Vec::new(),
            saw_result: false,
            cost_usd: None,
            tokens: None,
            num_turns: None,
            stop_reason: None,
            resolved_model: None,
            session_not_found: false,
            exit: None,
            stderr_tail: String::new(),
            lines: 0,
            duration: started.elapsed(),
        }
    }

    fn failed(started: Instant, failure: ProviderFailure) -> Self {
        let mut outcome = Self::empty(started);
        outcome.errors = vec![failure.evidence.clone()];
        outcome.failure = Some(failure);
        outcome
    }
}

/// Runs turns of the `claude` binary.
#[derive(Clone)]
pub struct ClaudeDriver {
    codex: bool,
    config: ClaudeConfig,
    launcher: Arc<dyn ProcessLauncher>,
}

/// How much of stderr is kept for a failure's evidence.
const STDERR_TAIL_CHARS: usize = 2000;

/// Why the read loop stopped.
enum LoopEnd {
    StreamEnded,
    FailedResult,
    Cancelled,
    FirstEventTimeout,
    IdleTimeout,
    Timeout,
    ExitGraceOver,
}

impl ClaudeDriver {
    /// A driver for `config` that starts processes through `launcher`.
    pub fn new(config: ClaudeConfig, launcher: Arc<dyn ProcessLauncher>) -> Self {
        Self {
            config,
            launcher,
            codex: false,
        }
    }

    /// Reuse process supervision and the node result contract for Codex CLI turns.
    pub(crate) fn codex(config: ClaudeConfig, launcher: Arc<dyn ProcessLauncher>) -> Self {
        Self {
            config,
            launcher,
            codex: true,
        }
    }

    /// The configuration this driver runs with.
    pub fn config(&self) -> &ClaudeConfig {
        &self.config
    }

    /// The arguments the binary would be started with for `request`: for the console, and
    /// for the journal. A prompt given as an argument is replaced by its length.
    pub fn describe_args(&self, request: &ClaudeRequest) -> Vec<String> {
        let mut described = args::build_args(&self.config, request);
        if args::prompt_as_argument(&self.config, request)
            && let Some(prompt) = described.get_mut(1)
        {
            *prompt = format!("<prompt: {} bytes>", request.prompt.len());
        }
        described
    }

    /// Run one turn to its end.
    pub async fn run(&self, request: ClaudeRequest) -> ClaudeOutcome {
        let started = Instant::now();
        // Claude Code refuses `bypassPermissions` as root unless told it is sandboxed; say so
        // before spending a start (`provider.ts`).
        if !self.codex
            && nix::unistd::Uid::effective().is_root()
            && request.env.get("IS_SANDBOX").map(String::as_str) != Some("1")
        {
            return ClaudeOutcome::failed(
                started,
                ProviderFailure::new(
                    FailureClass::Misconfigured,
                    "Claude Code does not support bypassPermissions when running as root (UID 0). \
                     Run the engine as a non-root user, or set IS_SANDBOX=1 when the container is the sandbox.",
                ),
            );
        }

        let resume_id = request
            .resume
            .as_ref()
            .map(|resume| resume.session_id.clone());
        let baseline = if self.codex {
            spend::SpendBaseline::Unknown
        } else {
            let (cwd, env, resume_id) =
                (request.cwd.clone(), request.env.clone(), resume_id.clone());
            tokio::task::spawn_blocking(move || {
                spend::read_baseline(resume_id.as_deref(), &cwd, &env)
            })
            .await
            .unwrap_or(spend::SpendBaseline::Unknown)
        };

        let mut sink = match &request.raw_sink {
            None => None,
            Some(path) => match open_sink(path).await {
                Ok(file) => Some(file),
                Err(error) => {
                    return ClaudeOutcome::failed(
                        started,
                        ProviderFailure::new(
                            FailureClass::Misconfigured,
                            &format!(
                                "the raw stream file {} cannot be written: {error}",
                                path.display()
                            ),
                        ),
                    );
                }
            },
        };

        let mut adapter = self.codex.then(codex::Adapter::default);
        let spec = if let Some(adapter) = &mut adapter {
            match adapter.prepare(&self.config.binary, &request) {
                Ok(spec) => spec,
                Err(failure) => return ClaudeOutcome::failed(started, failure),
            }
        } else {
            let as_argument = args::prompt_as_argument(&self.config, &request);
            let mut env = request.env.clone();
            // A refusal to start arrives as a result line the driver can classify, and session
            // state changes are reported as lines (`provider.ts`).
            env.insert(
                "CLAUDE_CODE_STARTUP_FAILURE_RESULTS".to_owned(),
                "1".to_owned(),
            );
            env.insert(
                "CLAUDE_CODE_EMIT_SESSION_STATE_EVENTS".to_owned(),
                "1".to_owned(),
            );
            ProcessSpec {
                program: self.config.binary.clone(),
                args: args::build_args(&self.config, &request),
                cwd: request.cwd.clone(),
                env,
                stdin: (!as_argument).then(|| request.prompt.clone().into_bytes()),
            }
        };
        let Launched {
            stdout,
            mut stderr,
            mut process,
        } = match self.launcher.launch(spec) {
            Ok(launched) => launched,
            Err(error) if self.codex => {
                return ClaudeOutcome::failed(
                    started,
                    ProviderFailure::new(
                        FailureClass::Misconfigured,
                        &format!("Cannot launch Codex: {error}"),
                    ),
                );
            }
            Err(error) => return ClaudeOutcome::failed(started, launch_failure(&error)),
        };

        let stderr_tail = Arc::new(Mutex::new(String::new()));
        let stderr_task = {
            let tail = stderr_tail.clone();
            tokio::spawn(async move {
                let mut chunk = vec![0_u8; 8192];
                while let Ok(read) = stderr.read(&mut chunk).await {
                    if read == 0 {
                        break;
                    }
                    if let Ok(mut tail) = tail.lock() {
                        tail.push_str(&String::from_utf8_lossy(&chunk[..read]));
                        if tail.len() > 4 * STDERR_TAIL_CHARS {
                            let keep = js_suffix(&tail, 2 * STDERR_TAIL_CHARS).to_owned();
                            *tail = keep;
                        }
                    }
                }
            })
        };

        let mut turn = stream::Turn::new(baseline);
        let mut reader = BufReader::new(stdout);
        let mut line = Vec::new();
        let mut lines: u64 = 0;
        let idle_timeout = request.idle_timeout.unwrap_or(self.config.idle_timeout);
        let hard_deadline = request
            .timeout
            .map(|timeout| tokio::time::Instant::now() + timeout);
        let mut silence_deadline = tokio::time::Instant::now() + self.config.first_event_timeout;
        let mut exit_deadline: Option<tokio::time::Instant> = None;

        let end = loop {
            // The earliest of: silence (first line, then idle), the wall clock, and the
            // time the process gets to exit after its result.
            let (deadline, reason) = [
                exit_deadline.map(|at| (at, LoopEnd::ExitGraceOver)),
                Some((
                    silence_deadline,
                    if lines == 0 {
                        LoopEnd::FirstEventTimeout
                    } else {
                        LoopEnd::IdleTimeout
                    },
                )),
                hard_deadline.map(|at| (at, LoopEnd::Timeout)),
            ]
            .into_iter()
            .flatten()
            .min_by_key(|(at, _)| *at)
            .unwrap_or((silence_deadline, LoopEnd::IdleTimeout));
            tokio::select! {
                read = reader.read_until(b'\n', &mut line) => {
                    match read {
                        Ok(0) | Err(_) => break LoopEnd::StreamEnded,
                        Ok(_) => {}
                    }
                    let text = String::from_utf8_lossy(&line).trim_end_matches(['\n', '\r']).to_owned();
                    line.clear();
                    if text.trim().is_empty() {
                        continue;
                    }
                    lines += 1;
                    silence_deadline = tokio::time::Instant::now() + idle_timeout;
                    let text = request.redactor.redact_line(&text);
                    let (text, events) = if let Some(adapter) = &mut adapter {
                        let Some(record) = adapter.accept(&text, &request, &mut turn) else { continue };
                        record
                    } else {
                        let events = turn.accept(&text);
                        (text, events)
                    };
                    if let Some(lines)=&request.lines{lines(&text)}
                    if let Some(file) = sink.as_mut() {
                        write_raw_line(file, &text, &events, &request.redactor).await;
                    }
                    if let Some(observer) = &request.observer {
                        for event in &events {
                            observer(event);
                        }
                    }
                    if let Some(result) = &turn.result && exit_deadline.is_none() {
                        // A failed turn is over: nothing after it belongs to this turn.
                        if result.failure.is_some() {
                            break LoopEnd::FailedResult;
                        }
                        exit_deadline = Some(tokio::time::Instant::now() + self.config.exit_grace);
                    }
                }
                () = request.cancel.cancelled() => break LoopEnd::Cancelled,
                () = tokio::time::sleep_until(deadline) => break reason,
            }
        };

        // Whatever stopped the loop, the process tree is ended unless it is already gone.
        let exit = match end {
            LoopEnd::StreamEnded => {
                match tokio::time::timeout(self.config.exit_grace, process.wait()).await {
                    Ok(status) => status.ok(),
                    Err(_) => {
                        process.signal_tree(TreeSignal::Kill);
                        process.wait().await.ok()
                    }
                }
            }
            _ => {
                process.signal_tree(TreeSignal::Kill);
                tokio::time::timeout(Duration::from_secs(5), process.wait())
                    .await
                    .ok()
                    .and_then(Result::ok)
            }
        };
        // A child the binary left behind may still hold stderr; what was read is enough.
        let _ = tokio::time::timeout(Duration::from_millis(500), stderr_task).await;
        if let Some(mut file) = sink {
            let _ = file.flush().await;
        }
        let stderr_text = stderr_tail
            .lock()
            .map(|tail| tail.trim().to_owned())
            .unwrap_or_default();
        let stderr_text = request
            .redactor
            .redact(js_suffix(&stderr_text, STDERR_TAIL_CHARS));

        let mut outcome = ClaudeOutcome::empty(started);
        outcome.exit = exit;
        outcome.lines = lines;
        outcome.session_id.clone_from(&turn.session_id);
        outcome.text.clone_from(&turn.text);
        if !self.codex {
            outcome.stderr_tail = stderr_text.clone();
        }
        outcome.ending = match end {
            LoopEnd::Cancelled => TurnEnding::Cancelled,
            LoopEnd::IdleTimeout => TurnEnding::IdleTimeout,
            LoopEnd::Timeout => TurnEnding::Timeout,
            _ => TurnEnding::Completed,
        };
        if let Some(result) = turn.result.take() {
            outcome.saw_result = true;
            if let Some(text) = result.text {
                outcome.text = text;
            }
            outcome.structured_output = result.structured_output;
            outcome.failure = result.failure;
            outcome.error_subtype = result.error_subtype;
            outcome.errors = result.errors;
            outcome.cost_usd = result.cost_usd;
            outcome.tokens = result.tokens;
            outcome.num_turns = result.num_turns;
            outcome.stop_reason = result.stop_reason;
            outcome.resolved_model = result.resolved_model;
        } else if outcome.ending == TurnEnding::Completed {
            let failure = match end {
                _ if self.codex => ProviderFailure::new(
                    FailureClass::Transient,
                    "Codex stopped before a complete turn",
                ),
                LoopEnd::FirstEventTimeout => ProviderFailure::new(
                    FailureClass::Transient,
                    &format!(
                        "Claude Code subprocess produced no output within {}ms.",
                        self.config.first_event_timeout.as_millis()
                    ),
                ),
                _ => turn
                    .dangling_error()
                    .unwrap_or_else(|| no_result_failure(exit, &stderr_text)),
            };
            outcome.error_subtype = Some("stream_ended_without_result".to_owned());
            outcome.errors = vec![failure.evidence.clone()];
            outcome.failure = Some(failure);
        }

        // A session that no longer exists fails the resume before any work: the caller may
        // start afresh once (`stale-resume.ts`). The reference reads this from a failed
        // `error_during_execution` result of class `unknown`; a binary that exits with an
        // error and no result line when the session is gone is the same condition.
        let stale_candidate = outcome.failure.as_ref().is_some_and(|failure| {
            if outcome.saw_result {
                failure.class == FailureClass::Unknown
                    && outcome.error_subtype.as_deref() == Some("error_during_execution")
            } else {
                outcome.ending == TurnEnding::Completed && exit.is_some_and(|exit| !exit.success())
            }
        });
        if let Some(adapter) = adapter {
            outcome.session_not_found = adapter.stale;
            if outcome.ending == TurnEnding::Completed
                && outcome.failure.is_none()
                && !exit.is_some_and(|state| state.success())
            {
                outcome.failure = Some(ProviderFailure::new(
                    FailureClass::Unknown,
                    "Codex exited unsuccessfully",
                ));
                outcome.structured_output = None;
            }
        } else if let Some(session_id) = resume_id.filter(|_| stale_candidate) {
            let (cwd, env) = (request.cwd.clone(), request.env.clone());
            let missing = tokio::task::spawn_blocking(move || {
                spend::transcript_missing(&session_id, &cwd, &env)
            })
            .await
            .ok()
            .flatten();
            outcome.session_not_found = missing == Some(true);
        }
        outcome.duration = started.elapsed();
        outcome
    }
}

/// A stream that ended with no result line and no pending API error: a process that died
/// is worth a new attempt; one that exited cleanly without a result is unexplained
/// (`classifyClaudeThrownError`, `settleStream`).
fn no_result_failure(exit: Option<ExitState>, stderr: &str) -> ProviderFailure {
    let with_stderr = |message: String| {
        if stderr.is_empty() {
            message
        } else {
            format!("{message} (stderr: {stderr})")
        }
    };
    match exit {
        Some(ExitState { code: Some(0), .. }) | None => ProviderFailure::new(
            FailureClass::Unknown,
            "Claude Code ended the turn without a result",
        ),
        Some(ExitState {
            code: Some(code), ..
        }) => ProviderFailure::new(
            FailureClass::Transient,
            &with_stderr(format!("Claude Code process exited with code {code}")),
        ),
        Some(ExitState { signal, .. }) => ProviderFailure::new(
            FailureClass::Transient,
            &with_stderr(format!(
                "Claude Code process terminated by signal {}",
                signal.map_or_else(|| "unknown".to_owned(), |signal| signal.to_string())
            )),
        ),
    }
}

/// A binary that cannot be started is a setup fault, not bad luck.
fn launch_failure(error: &LaunchError) -> ProviderFailure {
    let class = match error {
        LaunchError::Other { .. } => FailureClass::Unknown,
        _ => FailureClass::Misconfigured,
    };
    let evidence = match error {
        LaunchError::WorkingDirectory { cwd } => format!(
            "Claude Code could not be started: its working directory \"{cwd}\" does not exist or is not a directory. \
             If this was an item's worktree, recreate it or point this run at a directory that exists."
        ),
        other => format!("Claude Code could not be started: {other}"),
    };
    ProviderFailure::new(class, &evidence)
}

async fn open_sink(path: &Path) -> std::io::Result<tokio::fs::File> {
    if let Some(parent) = path.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    tokio::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .await
}

/// Append one raw line to the sink. A line that is not JSON is wrapped so the file stays
/// JSON Lines. A failed write must not fail the turn: the turn is paid for either way.
async fn write_raw_line(
    file: &mut tokio::fs::File,
    raw: &str,
    events: &[ClaudeEvent],
    redactor: &Redactor,
) {
    let mut record = if events == [ClaudeEvent::Unparsed] {
        Json::object([
            ("type", Json::from("foundry_unparsed")),
            ("line", Json::from(redactor.redact(raw))),
        ])
        .to_json_text()
    } else {
        redactor.redact(raw)
    };
    record.push('\n');
    let _ = file.write_all(record.as_bytes()).await;
    let _ = file.flush().await;
}
