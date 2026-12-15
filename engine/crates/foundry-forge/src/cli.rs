use std::io::Write;

use serde_json::{Map, Value};
use uuid::Uuid;

use crate::error::{ErrorKind, ForgeError};
use crate::forge::{
    CallContext, Forge, ForgeAnswer, ForgeFuture, ForgeResponse, ItemRecord, OperationAudit,
    ResponseResult,
};
use crate::help::forge_help;
use crate::model::{FailedOutcome, ForgeValue, PrState};
use crate::request::{NOT_PORTED, parse_check, parse_request};

/// The environment variable that names the run a step belongs to. When it is set, every
/// operation leaves its audit on that run. the original name, so a step's environment is the same
/// under both engines.
pub const RUN_ID_ENV: &str = "WORKFLOW_ID";

/// The environment variable that carries the forge operations the calling step declared, as
/// a comma-separated list. Unset: the step declared nothing and nothing is reported. Set: an
/// operation outside the list is flagged `undeclared` in its audit. A later broker refuses it.
pub const DECLARED_OPERATIONS_ENV: &str = "FOUNDRY_FORGE_OPERATIONS";

/// The merge a `pr.merge` answer reports, as the run's item records it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MergeFacts {
    /// The merged pull request's URL.
    pub change: String,
    /// The commit it landed as, when GitHub names one.
    pub commit: Option<String>,
    /// When GitHub says it merged. `None` when GitHub gave no time.
    pub at: Option<String>,
    /// The base branch the change landed on.
    pub branch: String,
}

/// What recording a merge on the run's item came to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MergeRecord {
    /// The merge and its landing branch were written.
    Recorded,
    /// The merge was written; the item kept the landing branch it had.
    LandingKept,
    /// The item already had its merge and landing, or a merge of another change.
    AlreadyRecorded,
    /// The run is on an item, but the facts carry no merge time: nothing is written rather
    /// than a time GitHub did not give.
    NoMergeTime,
    /// The run is on no item.
    NoItem,
}

/// Where a run-owned operation leaves its facts. The binary implements it over the engine's
/// journal; this crate does not know the store. Every method answers `Err(reason)` when the
/// write failed, and the CLI then exits 2 with the operation's outcome still on stdout.
pub trait RunRecorder: Send + Sync {
    /// Let the run owner verify approval before a merge is sent. The plain
    /// Legacy transport has no journal policy. Foundry supplies it in the engine.
    fn before_merge<'a>(
        &'a self,
        _run_id: &'a str,
        _pr: &'a crate::ItemRef,
        _head: &'a str,
        _forge: &'a dyn Forge,
    ) -> ForgeFuture<'a, Result<(), String>> {
        Box::pin(async { Ok(()) })
    }

    /// Record one operation's audit on the run, as an `integration_operation` event whose
    /// data is the audit beside `integration: "forge"`.
    fn record_audit<'a>(
        &'a self,
        run_id: &'a str,
        audit: &'a OperationAudit,
    ) -> ForgeFuture<'a, Result<(), String>>;

    /// Record the pull request an applied `pr.create` opened as the change of the run's item.
    /// A run on no item records nothing and answers `Ok`.
    fn record_change<'a>(
        &'a self,
        run_id: &'a str,
        change: &'a str,
    ) -> ForgeFuture<'a, Result<(), String>>;

    /// Record a merge and its landing branch on the run's item: an applied `pr.merge`, or a
    /// refused one whose pull request GitHub reports already merged.
    fn record_merge<'a>(
        &'a self,
        run_id: &'a str,
        facts: &'a MergeFacts,
    ) -> ForgeFuture<'a, Result<MergeRecord, String>>;
}

/// A recorder for a host with no journal: nothing is written and nothing fails.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoRecorder;

impl RunRecorder for NoRecorder {
    fn record_audit<'a>(
        &'a self,
        _run_id: &'a str,
        _audit: &'a OperationAudit,
    ) -> ForgeFuture<'a, Result<(), String>> {
        Box::pin(async { Ok(()) })
    }

    fn record_change<'a>(
        &'a self,
        _run_id: &'a str,
        _change: &'a str,
    ) -> ForgeFuture<'a, Result<(), String>> {
        Box::pin(async { Ok(()) })
    }

    fn record_merge<'a>(
        &'a self,
        _run_id: &'a str,
        _facts: &'a MergeFacts,
    ) -> ForgeFuture<'a, Result<MergeRecord, String>> {
        Box::pin(async { Ok(MergeRecord::NoItem) })
    }
}

/// How the CLI reads one environment variable.
type EnvLookup<'a> = Box<dyn Fn(&str) -> Option<String> + Send + Sync + 'a>;

/// Everything `forge` needs from the process that hosts it.
pub struct CliHost<'a> {
    forge: &'a dyn Forge,
    recorder: &'a dyn RunRecorder,
    env: EnvLookup<'a>,
    program: String,
}

impl<'a> CliHost<'a> {
    /// A host over `forge` that reads the process environment, records nothing and calls
    /// itself `foundry`.
    pub fn new(forge: &'a dyn Forge) -> Self {
        Self {
            forge,
            recorder: &NoRecorder,
            env: Box::new(|name| std::env::var(name).ok()),
            program: "foundry".to_owned(),
        }
    }

    /// Leave run-owned facts with `recorder`.
    pub fn with_recorder(mut self, recorder: &'a dyn RunRecorder) -> Self {
        self.recorder = recorder;
        self
    }

    /// Read environment variables through `lookup` instead of the process environment.
    pub fn with_env(mut self, lookup: impl Fn(&str) -> Option<String> + Send + Sync + 'a) -> Self {
        self.env = Box::new(lookup);
        self
    }

    /// The name the caller ran: `foundry` under the alias a step sees. Help and error
    /// messages name it.
    pub fn with_program(mut self, program: impl Into<String>) -> Self {
        self.program = program.into();
        self
    }

    fn var(&self, name: &str) -> Option<String> {
        (self.env)(name).filter(|value| !value.is_empty())
    }
}

/// The options the original top-level parser knows that take a value. `forge` reads `data` and
/// `data-file`; the others are accepted and ignored, as Legacy accepts any of its options on
/// any command.
const STRING_OPTIONS: &[&str] = &[
    "chat-project-id",
    "cwd",
    "branch",
    "from",
    "from-branch",
    "base",
    "base-branch",
    "workflow-source",
    "adopt",
    "supersedes",
    "providers",
    "sources",
    "event",
    "resume-at",
    "interval",
    "run-id",
    "type",
    "data",
    "data-file",
    "comment",
    "reason",
    "text",
    "occurrence",
    "choose",
    "as",
    "label",
    "set",
    "unset",
    "sort",
    "count-by",
    "after",
    "port",
    "scope",
    "node",
    "conversation-id",
    "status",
    "limit",
    "if-revision",
    "prefix",
    "project",
    "since",
    "until",
    "subject",
    "compare",
    "by-model",
    "by-dimension",
    "pack",
    "timeout",
    "format",
    "effort",
    "out",
    "stubs",
    "stubs-init",
    "input",
    "input-file",
    "model",
    "config",
    "config-from-run",
    "host",
    "delivery-id",
    "item",
    "item-of",
    "project-of",
    "withdraw",
    "change",
    "at",
    "commit",
    "kind",
    "to",
    "end",
    "ref",
    "inputs",
    "owner",
    "repo",
    "run-as",
    "only",
    "labellers",
    "internal-detached-run-config",
    "internal-detached-run-id",
    "internal-detached-worktree-identifier",
];

/// The options the original top-level parser knows that take no value.
const BOOLEAN_OPTIONS: &[&str] = &[
    "help",
    "no-worktree",
    "folder",
    "container",
    "open",
    "spawn",
    "quiet",
    "verbose",
    "json",
    "throughput",
    "events",
    "watch",
    "recommended",
    "protocol",
    "notices",
    "download-only",
    "yes",
    "orphans",
    "retention",
    "force",
    "merged",
    "move",
    "include-closed",
    "detach",
    "no-wait",
    "no-item",
    "priority",
    "clear",
    "all",
    "lost",
    "install",
    "raw",
    "values",
    "lease",
    "release-lease",
    "held",
    "follow",
    "full",
    "dry-run",
    "check",
    "default-stubs",
    "exec-code",
    "pause-at-gates",
    "all-runs",
];

/// The one-letter forms.
const SHORT_OPTIONS: &[(char, &str)] = &[
    ('h', "help"),
    ('b', "branch"),
    ('q', "quiet"),
    ('v', "verbose"),
];

fn long_for(short: char) -> String {
    SHORT_OPTIONS
        .iter()
        .find(|(letter, _)| *letter == short)
        .map(|(_, long)| (*long).to_owned())
        .unwrap_or_else(|| short.to_string())
}

fn short_for(long: &str) -> Option<char> {
    SHORT_OPTIONS
        .iter()
        .find(|(_, name)| *name == long)
        .map(|(letter, _)| *letter)
}

fn takes_value(long: &str) -> bool {
    STRING_OPTIONS.contains(&long)
}

/// What the arguments after `forge` came to.
#[derive(Debug, Default, PartialEq, Eq)]
struct Parsed {
    positionals: Vec<String>,
    data: Option<String>,
    data_file: Option<String>,
    help: bool,
}

/// One option as the arguments spelled it.
struct OptionToken {
    name: String,
    raw: String,
    value: Option<String>,
    inline: bool,
}

/// Parse as Node's `util.parseArgs({ strict: true, allowPositionals: true })` does, with its
/// error messages. A later value of an option replaces an earlier one.
fn parse_args(args: &[String]) -> Result<Parsed, String> {
    let mut remaining: std::collections::VecDeque<String> = args.iter().cloned().collect();
    let mut parsed = Parsed::default();
    let mut options: Vec<OptionToken> = Vec::new();
    // Positionals and options are checked in the order they were written, so the first
    // mistake is the one reported.
    enum Token {
        Option(OptionToken),
        Positional(String),
    }
    let mut tokens: Vec<Token> = Vec::new();
    while let Some(arg) = remaining.pop_front() {
        if arg == "--" {
            tokens.extend(remaining.drain(..).map(Token::Positional));
            break;
        }
        let chars: Vec<char> = arg.chars().collect();
        let short_form = chars.len() >= 2 && chars[0] == '-' && chars[1] != '-';
        if short_form && chars.len() == 2 {
            let name = long_for(chars[1]);
            let value = if takes_value(&name) {
                remaining.pop_front()
            } else {
                None
            };
            tokens.push(Token::Option(OptionToken {
                name,
                raw: arg,
                value,
                inline: false,
            }));
            continue;
        }
        if short_form {
            if takes_value(&long_for(chars[1])) {
                // `-bVALUE`.
                tokens.push(Token::Option(OptionToken {
                    name: long_for(chars[1]),
                    raw: format!("-{}", chars[1]),
                    value: Some(chars[2..].iter().collect()),
                    inline: true,
                }));
                continue;
            }
            // `-qv` is `-q -v`; a value option in the middle takes the rest as its value.
            let mut expanded = Vec::new();
            for (index, letter) in chars.iter().enumerate().skip(1) {
                if !takes_value(&long_for(*letter)) || index == chars.len() - 1 {
                    expanded.push(format!("-{letter}"));
                } else {
                    expanded.push(format!("-{}", chars[index..].iter().collect::<String>()));
                    break;
                }
            }
            for entry in expanded.into_iter().rev() {
                remaining.push_front(entry);
            }
            continue;
        }
        if chars.len() > 2 && arg.starts_with("--") {
            // An `=` right after the dashes belongs to the name, as in Node.
            let equals = arg
                .char_indices()
                .skip(3)
                .find(|(_, letter)| *letter == '=')
                .map(|(index, _)| index);
            match equals {
                Some(index) => {
                    let name = arg[2..index].to_owned();
                    tokens.push(Token::Option(OptionToken {
                        raw: format!("--{name}"),
                        name,
                        value: Some(arg[index + 1..].to_owned()),
                        inline: true,
                    }));
                }
                None => {
                    let name = arg[2..].to_owned();
                    let value = if takes_value(&name) {
                        remaining.pop_front()
                    } else {
                        None
                    };
                    tokens.push(Token::Option(OptionToken {
                        name,
                        raw: arg,
                        value,
                        inline: false,
                    }));
                }
            }
            continue;
        }
        tokens.push(Token::Positional(arg));
    }
    for token in tokens {
        let option = match token {
            Token::Positional(value) => {
                parsed.positionals.push(value);
                continue;
            }
            Token::Option(option) => option,
        };
        let string = takes_value(&option.name);
        if !string && !BOOLEAN_OPTIONS.contains(&option.name.as_str()) {
            return Err(format!(
                "Unknown option '{raw}'. To specify a positional argument starting with a '-', place it at the end of the command after '--', as in '-- {quoted}",
                raw = option.raw,
                quoted = Value::String(option.raw.clone()),
            ));
        }
        let short_and_long = match short_for(&option.name) {
            Some(short) => format!("-{short}, --{}", option.name),
            None => format!("--{}", option.name),
        };
        if string && option.value.is_none() {
            return Err(format!(
                "Option '{short_and_long} <value>' argument missing"
            ));
        }
        if !string && option.value.is_some() {
            return Err(format!(
                "Option '{short_and_long}' does not take an argument"
            ));
        }
        if let Some(value) = &option.value
            && !option.inline
            && value.len() > 1
            && value.starts_with('-')
        {
            let example = if option.raw.starts_with("--") {
                format!("'{}=-XYZ'", option.raw)
            } else {
                format!("'--{}=-XYZ' or '{}-XYZ'", option.name, option.raw)
            };
            return Err(format!(
                "Option '{raw}' argument is ambiguous.\nDid you forget to specify the option argument for '{raw}'?\nTo specify an option argument starting with a dash use {example}.",
                raw = option.raw,
            ));
        }
        options.push(option);
    }
    for option in options {
        match option.name.as_str() {
            "help" => parsed.help = true,
            "data" => parsed.data = option.value,
            "data-file" => parsed.data_file = option.value,
            _ => {}
        }
    }
    Ok(parsed)
}

/// What one invocation wrote and how it exits.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct CliOutput {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
}

impl CliOutput {
    fn json(&mut self, value: &impl serde::Serialize) {
        // `JSON.stringify(value, null, 2)` and a newline, which serde's pretty printer
        // matches byte for byte.
        match serde_json::to_string_pretty(value) {
            Ok(text) => {
                self.stdout.push_str(&text);
                self.stdout.push('\n');
            }
            Err(_) => {
                self.stderr
                    .push_str("The forge response could not be written as JSON.\n");
                self.code = 2;
            }
        }
    }
}

/// A request refused before anything was dispatched. The message never echoes the supplied
/// value: authored content stays out of logs.
enum Refusal {
    /// The JSON does not parse.
    Syntax,
    /// The input is not a request: two sources, an unreadable file, a non-object.
    Input,
    /// The schema refuses fields, named as Legacy names them.
    Fields(String),
}

impl Refusal {
    fn message(&self, program: &str) -> String {
        match self {
            Refusal::Syntax => "Invalid JSON input or configuration".to_owned(),
            Refusal::Input => {
                format!("Invalid forge request or configuration; see {program} forge --help")
            }
            Refusal::Fields(fields) => format!(
                "Invalid forge request or configuration: {fields}; see {program} forge --help"
            ),
        }
    }
}

/// The `--data` object: the JSON of `--data` or of the file `--data-file` names, or an empty
/// object when neither is given. Authored content (a pull-request body, a review comment)
/// reaches an operation through a file so it never appears in the process's arguments.
fn read_input(parsed: &Parsed) -> Result<Map<String, Value>, Refusal> {
    if parsed.data.is_some() && parsed.data_file.is_some() {
        return Err(Refusal::Input);
    }
    let source = match &parsed.data_file {
        Some(path) => {
            let bytes = std::fs::read(path).map_err(|_| Refusal::Input)?;
            Some(String::from_utf8_lossy(&bytes).into_owned())
        }
        None => parsed.data.clone(),
    };
    let supplied = match source {
        Some(text) => serde_json::from_str::<Value>(&text).map_err(|_| Refusal::Syntax)?,
        None => Value::Object(Map::new()),
    };
    match supplied {
        Value::Object(map) => Ok(map),
        _ => Err(Refusal::Input),
    }
}

/// The merge a `pr.merge` answer reports, if any: the applied merge, or the earlier merge a
/// refusal observed (by hand, or by a run that died after merging). Any other refusal,
/// including one of a closed and unmerged pull request, reports none.
fn merge_facts(answer: &ForgeAnswer) -> Option<(MergeFacts, &'static str)> {
    match &answer.outcome {
        Ok(ForgeValue::PrMerge(applied)) => {
            let merged = &applied.detail;
            Some((
                MergeFacts {
                    change: merged.pr.url.clone(),
                    commit: merged.landed.commit.clone(),
                    at: merged.merged_at.clone(),
                    branch: merged.pr.base.clone(),
                },
                "merged",
            ))
        }
        Ok(_) => None,
        Err(failure) => {
            let mutation = failure.mutation.as_deref()?;
            let observed = mutation.observed.as_ref()?;
            if mutation.op != "pr.merge"
                || mutation.outcome != FailedOutcome::Refused
                || observed.state != PrState::Merged
            {
                return None;
            }
            let merge = mutation.merge.as_ref();
            Some((
                MergeFacts {
                    change: observed.url.clone(),
                    commit: merge
                        .and_then(|merge| merge.landed.as_ref())
                        .and_then(|landed| landed.commit.clone()),
                    at: merge.and_then(|merge| merge.merged_at.clone()),
                    branch: observed.base.clone(),
                },
                "found already merged",
            ))
        }
    }
}

/// What a run-owned operation left on the run, and what the caller is told about it.
#[derive(Default)]
struct RunRecord {
    stderr: Vec<String>,
    failed: bool,
    item_record: Option<ItemRecord>,
}

/// What a run-owned operation leaves on the run: its audit; for a `pr.merge` the merge and
/// landing branch on the run's item; for an applied `pr.create` the pull request as the item's
/// change. Nothing here stops the command: the operation has already reached GitHub.
async fn record_run_facts(host: &CliHost<'_>, run_id: &str, answer: &ForgeAnswer) -> RunRecord {
    let mut record = RunRecord::default();
    let id = &answer.operation_id;
    if host
        .recorder
        .record_audit(run_id, &answer.audit())
        .await
        .is_err()
    {
        record.failed = true;
        record.stderr.push(format!(
            "Forge operation {id} completed but its run audit could not be persisted."
        ));
    }
    if let Ok(ForgeValue::PrCreate(applied)) = &answer.outcome {
        let url = &applied.detail.pr.url;
        if let Err(reason) = host.recorder.record_change(run_id, url).await {
            record.failed = true;
            record.stderr.push(format!(
                "Forge operation {id} opened {url} but it could not be recorded as the item's change: {reason}"
            ));
        }
        return record;
    }
    let Some((facts, merged)) = merge_facts(answer) else {
        return record;
    };
    match host.recorder.record_merge(run_id, &facts).await {
        Ok(MergeRecord::Recorded) => record.item_record = Some(ItemRecord::recorded()),
        Ok(MergeRecord::LandingKept) => record.item_record = Some(ItemRecord::landing_kept()),
        Ok(MergeRecord::AlreadyRecorded) => {
            record.item_record = Some(ItemRecord::not_recorded("already_recorded"));
        }
        Ok(MergeRecord::NoMergeTime) => {
            // The merge happened, so this is no failure: the caller is told, and the exit
            // is unchanged.
            record.item_record = Some(ItemRecord::not_recorded("no_merge_time"));
            record.stderr.push(format!(
                "Forge operation {id} {merged} {}, but the forge reported no merge time, so the merge and its landing branch were not recorded on the run's item.",
                facts.change
            ));
        }
        Ok(MergeRecord::NoItem) => {}
        Err(reason) => {
            record.failed = true;
            record.item_record = Some(ItemRecord::not_recorded("write_failed"));
            record.stderr.push(format!(
                "Forge operation {id} {merged} {} but the item record could not be written: {reason}",
                facts.change
            ));
        }
    }
    record
}

/// `forge check`: the preflight of a workflow about to spend. Not audited: a check runs
/// before the run it guards exists.
async fn answer_check(
    host: &CliHost<'_>,
    operation_id: String,
    supplied: &Map<String, Value>,
    output: &mut CliOutput,
) {
    let request = match parse_check(supplied) {
        Ok(request) => request,
        Err(invalid) => {
            let message = Refusal::Fields(invalid.fields()).message(&host.program);
            output.json(&ForgeResponse::failure(
                operation_id,
                ForgeError::new(ErrorKind::InvalidRequest, message),
            ));
            output.code = 1;
            return;
        }
    };
    match host.forge.check(&request).await {
        Ok(mut passed) => {
            passed.operations = request.operations.clone();
            output.json(&ForgeResponse::Ok {
                operation_id,
                ok: true,
                result: ResponseResult::Check {
                    op: "check",
                    value: passed,
                },
                credential_source: None,
                item_record: None,
            });
        }
        Err(refusal) => {
            output.json(&ForgeResponse::Failed {
                operation_id,
                ok: false,
                error: refusal.error,
                mutation: None,
                credential_source: None,
                item_record: None,
                unsupported: refusal.unsupported,
                remedy: refusal.remedy,
            });
            output.code = 1;
        }
    }
}

/// Run one `forge` invocation and collect what it writes.
pub(crate) async fn forge_cli(args: &[String], host: &CliHost<'_>) -> CliOutput {
    let mut output = CliOutput::default();
    let program = host.program.as_str();
    let parsed = match parse_args(args) {
        Ok(parsed) => parsed,
        Err(message) => {
            let message = format!("Error parsing arguments: {message}");
            // The parser failed before `--json` was read, so the flag is taken from the raw
            // arguments: stdout stays one machine-readable document.
            if args.iter().any(|arg| arg == "--json") {
                output.json(&serde_json::json!({ "ok": false, "error": message }));
            } else {
                output.stderr.push_str(&message);
                output.stderr.push('\n');
                output.stdout.push_str(&forge_help(program, None));
                output.stdout.push('\n');
            }
            output.code = 1;
            return output;
        }
    };
    let subcommand = parsed.positionals.first().map(String::as_str);
    if parsed.help {
        output.stdout.push_str(&forge_help(program, subcommand));
        output.stdout.push('\n');
        return output;
    }
    let operation_id = Uuid::new_v4().to_string();
    let op = match subcommand {
        Some("checks") => "checks.state",
        Some(other) => other,
        // No operation is refused as an unknown one is.
        None => "",
    };
    let refuse = |output: &mut CliOutput, operation_id: String, refusal: Refusal| {
        output.json(&ForgeResponse::failure(
            operation_id,
            ForgeError::new(ErrorKind::InvalidRequest, refusal.message(program)),
        ));
        output.code = 1;
    };
    let supplied = match read_input(&parsed) {
        Ok(supplied) => supplied,
        Err(refusal) => {
            refuse(&mut output, operation_id, refusal);
            return output;
        }
    };
    if op == "check" {
        answer_check(host, operation_id, &supplied, &mut output).await;
        return output;
    }
    if NOT_PORTED.contains(&op) {
        // Legacy has the operation; nothing the factory runs calls it, so it is not served.
        output.json(&ForgeResponse::failure(
            operation_id,
            ForgeError::new(
                ErrorKind::UnsupportedOp,
                format!("plugin github does not support {op} ({op})"),
            ),
        ));
        output.code = 1;
        return output;
    }
    let request = match parse_request(op, &supplied) {
        Ok(request) => request,
        Err(invalid) => {
            refuse(&mut output, operation_id, Refusal::Fields(invalid.fields()));
            return output;
        }
    };
    if let crate::ForgeRequest::PrMerge {
        item, conditions, ..
    } = &request
        && let Some(run) = host.var(RUN_ID_ENV)
        && let Err(reason) = host
            .recorder
            .before_merge(
                &run,
                item,
                conditions.head.as_deref().unwrap_or_default(),
                host.forge,
            )
            .await
    {
        output.json(&ForgeResponse::failure(
            operation_id,
            ForgeError::new(ErrorKind::Conflict, reason),
        ));
        output.code = 1;
        return output;
    }
    let mut context = CallContext::new().with_operation_id(operation_id);
    if let Some(declared) = host.var(DECLARED_OPERATIONS_ENV) {
        context.declared = Some(
            declared
                .split(',')
                .map(str::trim)
                .filter(|operation| !operation.is_empty())
                .map(str::to_owned)
                .collect(),
        );
    }
    let answer = host.forge.call(request, &context).await;
    let mut response = answer.response();
    let mut failed = false;
    if let Some(run_id) = host.var(RUN_ID_ENV) {
        let record = record_run_facts(host, &run_id, &answer).await;
        if let Some(item_record) = record.item_record {
            response = response.with_item_record(item_record);
        }
        for line in record.stderr {
            output.stderr.push_str(&line);
            output.stderr.push('\n');
        }
        failed = record.failed;
    }
    // A failure to record never rewrites an observed result: the operation's own outcome
    // stays on stdout, and the exit code says the record is missing.
    output.code = if failed {
        2
    } else if response.is_ok() {
        0
    } else {
        1
    };
    output.json(&response);
    output
}

/// Run `forge <args>` as `foundry forge <args>` runs: the arguments after `forge`, the JSON
/// response on `stdout`, diagnostics on `stderr`, and the exit code as the result (0 the
/// operation answered, 1 it failed or was refused, 2 it completed but its run record could
/// not be written). Nothing is read from standard input: a request comes from `--data` or
/// `--data-file`, as in Legacy.
pub async fn run_forge_cli<Out, Err>(
    args: &[String],
    host: &CliHost<'_>,
    stdout: &mut Out,
    stderr: &mut Err,
) -> i32
where
    Out: Write + Send,
    Err: Write + Send,
{
    let output = forge_cli(args, host).await;
    // Diagnostics first: a reader of the response already has everything said about it.
    let wrote_errors = stderr.write_all(output.stderr.as_bytes()).is_ok();
    let wrote = stdout
        .write_all(output.stdout.as_bytes())
        .and_then(|()| stdout.flush())
        .is_ok();
    if !wrote && output.code == 0 {
        // A response nobody received is not a success.
        return 1;
    }
    let _ = (wrote_errors, stderr.flush());
    output.code
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|arg| (*arg).to_owned()).collect()
    }

    #[test]
    fn reads_the_options_forge_uses() {
        let parsed = parse_args(&args(&["pr.view", "--data", "{}", "--json", "-q"]));
        assert_eq!(
            parsed,
            Ok(Parsed {
                positionals: vec!["pr.view".to_owned()],
                data: Some("{}".to_owned()),
                data_file: None,
                help: false,
            })
        );
        let parsed = parse_args(&args(&[
            "--data-file=/tmp/x.json",
            "resolve",
            "extra",
            "-h",
        ]));
        assert_eq!(
            parsed,
            Ok(Parsed {
                positionals: vec!["resolve".to_owned(), "extra".to_owned()],
                data: None,
                data_file: Some("/tmp/x.json".to_owned()),
                help: true,
            })
        );
        // Everything after `--` is positional; a later value replaces an earlier one.
        let parsed = parse_args(&args(&["--data", "1", "--data", "2", "--", "--json"]));
        assert_eq!(
            parsed.map(|parsed| (parsed.data, parsed.positionals)),
            Ok((Some("2".to_owned()), vec!["--json".to_owned()]))
        );
        // A short group, and any other option Legacy knows.
        assert!(parse_args(&args(&["-qv", "--cwd", "/work", "--watch", "-bmain"])).is_ok());
    }

    #[test]
    fn refuses_arguments_as_node_does() {
        let error = |list: &[&str]| parse_args(&args(list)).err().unwrap_or_default();
        assert_eq!(
            error(&["resolve", "--dataa", "{}"]),
            "Unknown option '--dataa'. To specify a positional argument starting with a '-', place it at the end of the command after '--', as in '-- \"--dataa\""
        );
        assert_eq!(
            error(&["-x"]),
            "Unknown option '-x'. To specify a positional argument starting with a '-', place it at the end of the command after '--', as in '-- \"-x\""
        );
        assert_eq!(
            error(&["resolve", "--data"]),
            "Option '--data <value>' argument missing"
        );
        assert_eq!(
            error(&["-b"]),
            "Option '-b, --branch <value>' argument missing"
        );
        assert_eq!(
            error(&["--json=1"]),
            "Option '--json' does not take an argument"
        );
        assert_eq!(
            error(&["--data", "--json"]),
            "Option '--data' argument is ambiguous.\nDid you forget to specify the option argument for '--data'?\nTo specify an option argument starting with a dash use '--data=-XYZ'."
        );
        assert_eq!(
            error(&["-b", "-x"]),
            "Option '-b' argument is ambiguous.\nDid you forget to specify the option argument for '-b'?\nTo specify an option argument starting with a dash use '--branch=-XYZ' or '-b-XYZ'."
        );
        // An inline value may start with a dash.
        assert!(parse_args(&args(&["--data=-1"])).is_ok());
    }

    #[test]
    fn reads_the_request_from_exactly_one_source() {
        let parsed = |data: Option<&str>, file: Option<&str>| Parsed {
            positionals: Vec::new(),
            data: data.map(str::to_owned),
            data_file: file.map(str::to_owned),
            help: false,
        };
        assert!(read_input(&parsed(None, None)).is_ok_and(|map| map.is_empty()));
        assert!(read_input(&parsed(Some("{\"a\":1}"), None)).is_ok_and(|map| map.len() == 1));
        assert!(matches!(
            read_input(&parsed(Some("{"), None)),
            Err(Refusal::Syntax)
        ));
        assert!(matches!(
            read_input(&parsed(Some("[]"), None)),
            Err(Refusal::Input)
        ));
        assert!(matches!(
            read_input(&parsed(Some("null"), None)),
            Err(Refusal::Input)
        ));
        assert!(matches!(
            read_input(&parsed(Some("{}"), Some("/nonexistent/request.json"))),
            Err(Refusal::Input)
        ));
        assert!(matches!(
            read_input(&parsed(None, Some("/nonexistent/request.json"))),
            Err(Refusal::Input)
        ));
    }
}
