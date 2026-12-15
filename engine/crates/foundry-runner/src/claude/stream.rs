use crate::claude::spend::{ModelTokens, SpendBaseline, TokenUsage, spend_since};
use crate::failure::{FailureClass, ProviderFailure};
use crate::value::Json;

/// One thing a turn reported, read from one `stream-json` line.
#[derive(Debug, Clone, PartialEq)]
pub enum ClaudeEvent {
    /// The session was opened; its id is the one to resume later.
    SessionStarted {
        /// The session's id.
        session_id: String,
        /// The model the binary resolved, when it says.
        model: Option<String>,
    },
    /// Text the agent wrote.
    AssistantText {
        /// The text of one content block.
        text: String,
    },
    /// Reasoning the agent shared.
    Thinking {
        /// The reasoning text.
        text: String,
    },
    /// The agent called a tool.
    ToolUse {
        /// The call's id.
        id: String,
        /// The tool's name.
        name: String,
        /// The call's input.
        input: Json,
    },
    /// A tool call returned.
    ToolResult {
        /// The id of the call it answers.
        tool_use_id: String,
        /// True when the tool reported an error.
        is_error: bool,
    },
    /// The subscription window's state changed.
    RateLimit {
        /// `allowed`, `allowed_warning` or `rejected`.
        status: Option<String>,
        /// When the window reopens, when the binary says.
        resets_at: Option<String>,
    },
    /// The binary is retrying an API call by itself.
    ApiRetry {
        /// The error it is retrying past.
        detail: String,
    },
    /// The binary reported an API failure as a synthetic assistant message. Its text is
    /// withheld from the output; the turn's `result` confirms it.
    ApiError {
        /// The typed error code.
        code: String,
        /// The error's text.
        text: String,
    },
    /// Another `system` line (`status`, `compact_boundary`, `hook_started`, ...).
    System {
        /// Its subtype.
        subtype: String,
    },
    /// The turn's result.
    Result(Box<TurnResult>),
    /// A line of a type this crate does not interpret.
    Other {
        /// Its `type`.
        kind: String,
    },
    /// A line that is not a JSON object.
    Unparsed,
}

/// The result a turn ended with, already judged.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct TurnResult {
    /// The session the turn ran in (a new id when the turn forked another session).
    pub session_id: Option<String>,
    /// The turn's final text; absent when the turn failed.
    pub text: Option<String>,
    /// The structured output, when the turn was given a schema and produced one.
    pub structured_output: Option<Json>,
    /// Why the turn failed, when it did.
    pub failure: Option<ProviderFailure>,
    /// The binary's own result subtype, for a failed result that has one.
    pub error_subtype: Option<String>,
    /// The binary's error lines, or the failure's evidence.
    pub errors: Vec<String>,
    /// This turn's share of the session's cost; `None` when it cannot be known.
    pub cost_usd: Option<f64>,
    /// This turn's tokens; `None` when they cannot be known.
    pub tokens: Option<TokenUsage>,
    /// Why the turn stopped, in ACP's names (`end_turn`, `max_tokens`, `refusal`,
    /// `max_turn_requests`).
    pub stop_reason: Option<String>,
    /// How many turns the agent took.
    pub num_turns: Option<u64>,
    /// The concrete model that did the bulk of the work.
    pub resolved_model: Option<String>,
}

/// The last `rate_limit_event` of a turn.
#[derive(Debug, Clone, PartialEq)]
struct RateLimit {
    status: Option<String>,
    /// Epoch seconds.
    resets_at: Option<f64>,
}

/// What reading a turn's lines has established so far.
#[derive(Debug)]
pub(crate) struct Turn {
    /// The session id, from the first line that carries one.
    pub session_id: Option<String>,
    session_announced: bool,
    /// Every assistant text block so far, concatenated.
    pub text: String,
    /// An API error reported as a synthetic assistant message, awaiting the result.
    pending_error: Option<(String, String)>,
    last_rate_limit: Option<RateLimit>,
    /// The turn's result, once seen.
    pub result: Option<TurnResult>,
    baseline: SpendBaseline,
    tokens_unknown: bool,
}

impl Turn {
    pub(crate) fn new(baseline: SpendBaseline) -> Self {
        Self {
            session_id: None,
            session_announced: false,
            text: String::new(),
            pending_error: None,
            last_rate_limit: None,
            result: None,
            baseline,
            tokens_unknown: false,
        }
    }

    /// Read one line. A line that is not a JSON object is reported and otherwise ignored.
    pub(crate) fn accept(&mut self, line: &str) -> Vec<ClaudeEvent> {
        let Ok(message) = Json::parse(line) else {
            return vec![ClaudeEvent::Unparsed];
        };
        let Some(kind) = message.get("type").and_then(Json::as_str) else {
            return vec![ClaudeEvent::Unparsed];
        };
        match kind {
            "assistant" => self.accept_assistant(&message),
            "user" => tool_results(&message),
            "system" => self.accept_system(&message),
            "rate_limit_event" => {
                let info = message.get("rate_limit_info");
                let rate_limit = RateLimit {
                    status: info
                        .and_then(|i| i.get("status"))
                        .and_then(Json::as_str)
                        .map(str::to_owned),
                    resets_at: info.and_then(|i| i.get("resetsAt")).and_then(Json::as_f64),
                };
                let event = ClaudeEvent::RateLimit {
                    status: rate_limit.status.clone(),
                    resets_at: rate_limit.resets_at.and_then(iso_from_epoch_seconds),
                };
                self.last_rate_limit = Some(rate_limit);
                vec![event]
            }
            "result" => {
                let result = self.accept_result(&message);
                let event = ClaudeEvent::Result(Box::new(result.clone()));
                self.result = Some(result);
                vec![event]
            }
            other => vec![ClaudeEvent::Other {
                kind: other.to_owned(),
            }],
        }
    }

    fn accept_system(&mut self, message: &Json) -> Vec<ClaudeEvent> {
        let subtype = message.get("subtype").and_then(Json::as_str).unwrap_or("");
        match subtype {
            "init" => {
                let Some(session_id) = message.get("session_id").and_then(Json::as_str) else {
                    return vec![ClaudeEvent::System {
                        subtype: subtype.to_owned(),
                    }];
                };
                self.session_id = Some(session_id.to_owned());
                if self.session_announced {
                    return Vec::new();
                }
                self.session_announced = true;
                vec![ClaudeEvent::SessionStarted {
                    session_id: session_id.to_owned(),
                    model: message
                        .get("model")
                        .and_then(Json::as_str)
                        .map(str::to_owned),
                }]
            }
            "api_retry" => {
                let error = message
                    .get("error")
                    .map(Json::canonical_text)
                    .unwrap_or_default();
                let detail = match message.get("error_status") {
                    Some(Json::Number(status)) => format!("HTTP {status} {error}"),
                    _ => error,
                };
                vec![ClaudeEvent::ApiRetry { detail }]
            }
            other => vec![ClaudeEvent::System {
                subtype: other.to_owned(),
            }],
        }
    }

    fn accept_assistant(&mut self, message: &Json) -> Vec<ClaudeEvent> {
        let inner = message.get("message");
        let content = inner
            .and_then(|m| m.get("content"))
            .and_then(Json::as_array)
            .unwrap_or(&[]);
        let model = inner.and_then(|m| m.get("model")).and_then(Json::as_str);
        // An API failure surfaced as text: the binary writes the error prose into a
        // synthesized assistant message. Both signals are required: a real model message can
        // carry an error code too, and its content must flow through untouched.
        if let Some(code) = message.get("error").filter(|error| !error.is_null())
            && model == Some("<synthetic>")
        {
            let text = content
                .iter()
                .filter(|block| block.get("type").and_then(Json::as_str) == Some("text"))
                .filter_map(|block| block.get("text").and_then(Json::as_str))
                .filter(|text| !text.is_empty())
                .collect::<Vec<_>>()
                .join("\n");
            let code = code.canonical_text();
            self.pending_error = Some((code.clone(), text.clone()));
            return vec![ClaudeEvent::ApiError { code, text }];
        }
        let mut events = Vec::new();
        for block in content {
            match block.get("type").and_then(Json::as_str) {
                Some("text") => {
                    if let Some(text) = block
                        .get("text")
                        .and_then(Json::as_str)
                        .filter(|t| !t.is_empty())
                    {
                        self.text.push_str(text);
                        events.push(ClaudeEvent::AssistantText {
                            text: text.to_owned(),
                        });
                    }
                }
                Some("thinking") => {
                    if let Some(text) = block
                        .get("thinking")
                        .and_then(Json::as_str)
                        .filter(|t| !t.is_empty())
                    {
                        events.push(ClaudeEvent::Thinking {
                            text: text.to_owned(),
                        });
                    }
                }
                Some("tool_use") => {
                    let id = block
                        .get("id")
                        .and_then(Json::as_str)
                        .filter(|id| !id.is_empty());
                    let name = block
                        .get("name")
                        .and_then(Json::as_str)
                        .filter(|name| !name.is_empty());
                    if let (Some(id), Some(name)) = (id, name) {
                        events.push(ClaudeEvent::ToolUse {
                            id: id.to_owned(),
                            name: name.to_owned(),
                            input: block
                                .get("input")
                                .cloned()
                                .unwrap_or(Json::Object(Vec::new())),
                        });
                    }
                }
                _ => {}
            }
        }
        events
    }

    /// Judge the turn's `result` line (`streamResult`, `judgeResult`, `resultChunk`).
    fn accept_result(&mut self, message: &Json) -> TurnResult {
        let usage = self.result_usage(message);
        let synthetic = self.pending_error.take();
        let is_error = message
            .get("is_error")
            .and_then(Json::as_bool)
            .unwrap_or(false);
        let subtype = message.get("subtype").and_then(Json::as_str).unwrap_or("");
        let errors: Vec<String> = message
            .get("errors")
            .and_then(Json::as_array)
            .map(|errors| errors.iter().map(Json::canonical_text).collect())
            .unwrap_or_default();
        let result_text = message.get("result").and_then(Json::as_str);
        let api_status = message.get("api_error_status").and_then(Json::as_f64);

        // `is_error: true` with `subtype: 'success'` is both the binary's stop-sequence
        // encoding (a success) and its API-failure-as-text encoding. A preceding synthetic
        // error, or the typed `terminal_reason: 'api_error'`, marks the failure.
        let success_with_error_flag = is_error && subtype == "success";
        let is_api_failure = success_with_error_flag
            && (synthetic.is_some()
                || message.get("terminal_reason").and_then(Json::as_str) == Some("api_error"));
        let is_real_error = is_error && !success_with_error_flag;

        let mut failure = None;
        if is_api_failure || (is_real_error && synthetic.is_some()) {
            let synthetic_text = synthetic
                .as_ref()
                .map(|(_, text)| text.as_str())
                .filter(|t| !t.is_empty());
            let joined = errors.join("; ");
            let evidence = synthetic_text
                .or(result_text.filter(|text| !text.is_empty()))
                .or(Some(joined.as_str()).filter(|text| !text.is_empty()))
                .unwrap_or("API error result with no error text");
            let code = synthetic
                .as_ref()
                .map_or("unknown", |(code, _)| code.as_str());
            failure = Some(classify_api_error(
                code,
                api_status,
                self.last_rate_limit.as_ref(),
                evidence,
            ));
        } else if is_real_error {
            let startup = message.get("startup_failure_reason").and_then(Json::as_str);
            let label = match startup {
                Some(reason) => format!("{subtype} ({reason})"),
                None => subtype.to_owned(),
            };
            let evidence = if errors.is_empty() {
                label
            } else {
                format!("{label}: {}", errors.join("; "))
            };
            failure = Some(classify_error_result(
                subtype, api_status, startup, &evidence,
            ));
        }

        let mut result = TurnResult {
            session_id: message
                .get("session_id")
                .and_then(Json::as_str)
                .map(str::to_owned),
            cost_usd: usage.cost_usd,
            tokens: if self.tokens_unknown {
                None
            } else {
                usage.tokens
            },
            resolved_model: usage.resolved_model,
            num_turns: message
                .get("num_turns")
                .and_then(Json::as_f64)
                .map(|turns| turns as u64),
            stop_reason: stop_reason(message, subtype).map(str::to_owned),
            // A key that is present counts, `null` included: the schema then judges it.
            structured_output: message.get("structured_output").cloned(),
            ..TurnResult::default()
        };
        if result.session_id.is_some() {
            self.session_id.clone_from(&result.session_id);
        }
        match failure {
            None => result.text = result_text.map(str::to_owned),
            Some(failure) => {
                // The binary's own subtype stays for readers that act on it; an API failure
                // encoded as `success` carries none.
                if is_real_error {
                    result.error_subtype = Some(subtype.to_owned());
                }
                result.errors = if is_real_error && !errors.is_empty() {
                    errors
                } else {
                    vec![failure.evidence.clone()]
                };
                result.failure = Some(failure);
            }
        }
        result
    }

    /// This result's share of the session's cumulative spend (`resultUsage`).
    fn result_usage(&mut self, message: &Json) -> ResultUsage {
        let model_usage = message.get("modelUsage").and_then(Json::as_object);
        let cumulative: Vec<(String, ModelTokens)> = model_usage
            .unwrap_or(&[])
            .iter()
            .map(|(model, usage)| (model.clone(), ModelTokens::from_json(usage)))
            .collect();
        let total_cost = message.get("total_cost_usd").and_then(Json::as_f64);
        let spend = spend_since(&self.baseline, total_cost, &cumulative);
        if let Some(cost_usd) = total_cost {
            // A later result of the same process reports against this one.
            self.baseline = SpendBaseline::Known {
                cost_usd,
                model_usage: cumulative
                    .iter()
                    .map(|(model, tokens)| {
                        let known = |value: f64| value.is_finite().then_some(value);
                        (
                            model.clone(),
                            crate::claude::spend::BaselineTokens {
                                output: if tokens.output.is_finite() {
                                    tokens.output
                                } else {
                                    0.0
                                },
                                input: known(tokens.input),
                                cache_read: known(tokens.cache_read),
                                cache_write: known(tokens.cache_write),
                            },
                        )
                    })
                    .collect(),
            };
        }
        // Results without per-model totals keep the binary's main-agent usage.
        let tokens = if model_usage.is_none() {
            plain_usage(message.get("usage"))
        } else {
            spend.tokens
        };
        // A later share cannot recover an earlier unknown one.
        self.tokens_unknown |= tokens.is_none();
        ResultUsage {
            cost_usd: spend.cost_usd,
            tokens,
            resolved_model: resolved_model(&spend.models),
        }
    }

    /// The failure of a stream that ended with no result line (`settleStream`): a dangling
    /// synthetic error is that error; otherwise the caller decides from how the process
    /// ended.
    pub(crate) fn dangling_error(&self) -> Option<ProviderFailure> {
        let (code, text) = self.pending_error.as_ref()?;
        let evidence = if text.is_empty() {
            "API error with no error text"
        } else {
            text.as_str()
        };
        Some(classify_api_error(
            code,
            None,
            self.last_rate_limit.as_ref(),
            evidence,
        ))
    }
}

struct ResultUsage {
    cost_usd: Option<f64>,
    tokens: Option<TokenUsage>,
    resolved_model: Option<String>,
}

fn tool_results(message: &Json) -> Vec<ClaudeEvent> {
    let content = message
        .get("message")
        .and_then(|m| m.get("content"))
        .and_then(Json::as_array)
        .unwrap_or(&[]);
    content
        .iter()
        .filter(|block| block.get("type").and_then(Json::as_str) == Some("tool_result"))
        .filter_map(|block| {
            Some(ClaudeEvent::ToolResult {
                tool_use_id: block.get("tool_use_id").and_then(Json::as_str)?.to_owned(),
                is_error: block
                    .get("is_error")
                    .and_then(Json::as_bool)
                    .unwrap_or(false),
            })
        })
        .collect()
}

/// The binary's query-scoped usage, when a result has no per-model totals
/// (`normalizeClaudeUsage`).
fn plain_usage(usage: Option<&Json>) -> Option<TokenUsage> {
    let usage = usage?;
    let number = |key: &str| {
        usage
            .get(key)
            .and_then(Json::as_f64)
            .filter(|n| n.is_finite() && *n >= 0.0)
    };
    let input = number("input_tokens")?;
    let output = number("output_tokens")?;
    let cache_read = number("cache_read_input_tokens");
    let cache_write = number("cache_creation_input_tokens");
    Some(TokenUsage {
        input: (input + cache_read.unwrap_or(0.0) + cache_write.unwrap_or(0.0)) as u64,
        output: output as u64,
        cache_read: cache_read.map(|n| n as u64),
        cache_write: cache_write.map(|n| n as u64),
        total: number("total_tokens").map(|n| n as u64),
    })
}

/// The model that did the bulk of a turn's work: the one with the most output tokens, the
/// first on a tie (`selectResolvedModelId`).
fn resolved_model(models: &[(String, f64)]) -> Option<String> {
    let mut selected = models.first()?;
    for entry in &models[1..] {
        let output = |tokens: f64| if tokens.is_finite() { tokens } else { 0.0 };
        if output(entry.1) > output(selected.1) {
            selected = entry;
        }
    }
    Some(selected.0.clone())
}

fn stop_reason<'a>(message: &'a Json, subtype: &str) -> Option<&'a str> {
    if subtype == "error_max_turns" {
        return Some("max_turn_requests");
    }
    match message.get("stop_reason").and_then(Json::as_str) {
        Some("end_turn" | "stop_sequence") => Some("end_turn"),
        Some("max_tokens") => Some("max_tokens"),
        Some("refusal") => Some("refusal"),
        _ => None,
    }
}

/// Epoch seconds as JavaScript's `new Date(seconds * 1000).toISOString()`.
fn iso_from_epoch_seconds(seconds: f64) -> Option<String> {
    let millis = (seconds * 1000.0).trunc();
    if !millis.is_finite() {
        return None;
    }
    crate::clock::iso_from_unix_millis(millis as i128)
}

/// The class an HTTP status alone can justify.
fn class_of_http_status(status: Option<f64>) -> FailureClass {
    let Some(status) = status else {
        return FailureClass::Unknown;
    };
    if status == 429.0 {
        FailureClass::RateLimited
    } else if status == 401.0 || status == 403.0 {
        FailureClass::Auth
    } else if status >= 500.0 {
        FailureClass::Transient
    } else {
        FailureClass::Unknown
    }
}

/// Classify an API failure reported as a synthetic assistant message
/// (`classifyClaudeApiError`). A `rejected` subscription window turns a `rate_limit` code
/// into an exhausted quota that reopens at the window's reset time.
fn classify_api_error(
    code: &str,
    http_status: Option<f64>,
    rate_limit: Option<&RateLimit>,
    evidence: &str,
) -> ProviderFailure {
    match code {
        // Each blocks requests until the operator acts; a new attempt cannot clear it.
        "authentication_failed"
        | "oauth_org_not_allowed"
        | "account_on_hold"
        | "verification_required"
        | "cloud_credential_error" => ProviderFailure::new(FailureClass::Auth, evidence),
        "billing_error" => ProviderFailure::new(FailureClass::QuotaExhausted, evidence),
        // The model id comes from the node or the configuration; another attempt asks again.
        "model_not_found" => ProviderFailure::new(FailureClass::Misconfigured, evidence),
        "rate_limit" => {
            let rejected = rate_limit.filter(|limit| limit.status.as_deref() == Some("rejected"));
            match rejected {
                None => ProviderFailure::new(FailureClass::RateLimited, evidence),
                Some(limit) => {
                    let mut failure = ProviderFailure::new(FailureClass::QuotaExhausted, evidence);
                    failure.reset_at = limit.resets_at.and_then(iso_from_epoch_seconds);
                    failure
                }
            }
        }
        "overloaded" => ProviderFailure::new(FailureClass::Overloaded, evidence),
        "server_error" => ProviderFailure::new(FailureClass::Transient, evidence),
        // No class of their own; the status may still say more.
        "invalid_request" | "max_output_tokens" | "unknown" => {
            ProviderFailure::new(class_of_http_status(http_status), evidence)
        }
        // A code newer than this mapping. Unclassified is honest; it keeps the evidence.
        other => ProviderFailure::new(FailureClass::Unknown, &format!("{other}: {evidence}")),
    }
}

/// The class a reason the binary gave for refusing to start can justify
/// (`classOfStartupFailure`).
fn class_of_startup_failure(reason: &str) -> FailureClass {
    match reason {
        "org_pin_api_key_conflict"
        | "org_pin_mismatch"
        | "gateway_signin_required"
        | "gateway_access_denied"
        | "org_config_refused" => FailureClass::Auth,
        "provider_not_allowed"
        | "managed_settings_invalid"
        | "proxy_invalid"
        | "temp_dir_unusable"
        | "cwd_unavailable"
        | "shell_tool_missing"
        | "cli_version_too_old"
        | "bypass_root"
        | "sandbox_required_unavailable"
        | "config_file_invalid"
        | "initialize_not_first"
        | "managed_settings_not_delivered"
        | "initialize_fields_not_delivered" => FailureClass::Misconfigured,
        "worktree_unverified" | "org_config_required_unavailable" => FailureClass::Transient,
        _ => FailureClass::Unknown,
    }
}

/// Classify an error result when no API error preceded it (`classifyClaudeErrorResult`).
fn classify_error_result(
    subtype: &str,
    http_status: Option<f64>,
    startup_failure_reason: Option<&str>,
    evidence: &str,
) -> ProviderFailure {
    let class = match (subtype, startup_failure_reason) {
        ("error_max_budget_usd", _) => FailureClass::BudgetExceeded,
        // The binary's own structured-output retries ran out; a fresh attempt may pass.
        ("error_max_structured_output_retries", _) => FailureClass::SchemaUnmet,
        (_, Some(reason)) => class_of_startup_failure(reason),
        _ => class_of_http_status(http_status),
    };
    ProviderFailure::new(class, evidence)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn turn() -> Turn {
        Turn::new(SpendBaseline::Fresh)
    }

    fn result_of(turn: &mut Turn, line: &str) -> TurnResult {
        match turn.accept(line).pop() {
            Some(ClaudeEvent::Result(result)) => *result,
            other => panic!("expected a result, got {other:?}"),
        }
    }

    #[test]
    fn a_successful_turn_reports_text_session_cost_and_tokens() {
        let mut turn = turn();
        let events = turn.accept(
            r#"{"type":"system","subtype":"init","session_id":"s-1","model":"claude-sonnet"}"#,
        );
        assert_eq!(
            events,
            vec![ClaudeEvent::SessionStarted {
                session_id: "s-1".to_owned(),
                model: Some("claude-sonnet".to_owned())
            }]
        );
        let events = turn.accept(
            r#"{"type":"assistant","message":{"model":"claude-sonnet","content":[{"type":"thinking","thinking":"hm"},{"type":"text","text":"Working. "},{"type":"tool_use","id":"t1","name":"Bash","input":{"command":"ls"}}]}}"#,
        );
        assert_eq!(events.len(), 3);
        let events = turn.accept(r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"t1","is_error":false}]}}"#);
        assert_eq!(
            events,
            vec![ClaudeEvent::ToolResult {
                tool_use_id: "t1".to_owned(),
                is_error: false
            }]
        );
        let result = result_of(
            &mut turn,
            r#"{"type":"result","subtype":"success","is_error":false,"result":"Done.","session_id":"s-1","total_cost_usd":0.25,"num_turns":3,"stop_reason":"end_turn","structured_output":{"outcome":"approve"},"modelUsage":{"claude-sonnet":{"inputTokens":10,"outputTokens":20,"cacheReadInputTokens":5,"cacheCreationInputTokens":1},"claude-haiku":{"inputTokens":1,"outputTokens":2,"cacheReadInputTokens":0,"cacheCreationInputTokens":0}}}"#,
        );
        assert_eq!(result.text.as_deref(), Some("Done."));
        assert_eq!(result.failure, None);
        assert_eq!(result.cost_usd, Some(0.25));
        assert_eq!(result.num_turns, Some(3));
        assert_eq!(result.stop_reason.as_deref(), Some("end_turn"));
        assert_eq!(result.resolved_model.as_deref(), Some("claude-sonnet"));
        assert_eq!(
            result
                .structured_output
                .map(|value| value.to_json_text())
                .as_deref(),
            Some(r#"{"outcome":"approve"}"#)
        );
        assert_eq!(
            result.tokens,
            Some(TokenUsage {
                input: 17,
                output: 22,
                cache_read: Some(5),
                cache_write: Some(1),
                total: None
            })
        );
        assert_eq!(turn.text, "Working. ");
    }

    #[test]
    fn a_rejected_usage_window_is_an_exhausted_quota_with_its_reset_time() {
        let mut turn = turn();
        let events = turn.accept(r#"{"type":"rate_limit_event","rate_limit_info":{"status":"rejected","resetsAt":1797246000,"rateLimitType":"five_hour"}}"#);
        assert_eq!(
            events,
            vec![ClaudeEvent::RateLimit {
                status: Some("rejected".to_owned()),
                resets_at: Some("2026-12-14T11:00:00.000Z".to_owned())
            }]
        );
        let events = turn.accept(
            r#"{"type":"assistant","error":"rate_limit","message":{"model":"<synthetic>","content":[{"type":"text","text":"You've hit your limit"}]}}"#,
        );
        assert!(
            matches!(events.as_slice(), [ClaudeEvent::ApiError { code, .. }] if code == "rate_limit")
        );
        assert_eq!(turn.text, "", "the error prose never becomes output");
        let result = result_of(
            &mut turn,
            r#"{"type":"result","subtype":"success","is_error":true,"result":"You've hit your limit","session_id":"s-1","total_cost_usd":0}"#,
        );
        let failure = result.failure.unwrap_or_else(|| panic!("a failure"));
        assert_eq!(failure.class, FailureClass::QuotaExhausted);
        assert_eq!(
            failure.reset_at.as_deref(),
            Some("2026-12-14T11:00:00.000Z")
        );
        assert_eq!(failure.evidence, "You've hit your limit");
        assert_eq!(result.text, None);
        assert_eq!(result.error_subtype, None);
    }

    #[test]
    fn api_error_codes_map_to_their_classes() {
        let class =
            |code: &str, status: Option<f64>| classify_api_error(code, status, None, "x").class;
        assert_eq!(class("rate_limit", None), FailureClass::RateLimited);
        assert_eq!(class("overloaded", None), FailureClass::Overloaded);
        assert_eq!(class("server_error", None), FailureClass::Transient);
        assert_eq!(class("authentication_failed", None), FailureClass::Auth);
        assert_eq!(class("billing_error", None), FailureClass::QuotaExhausted);
        assert_eq!(class("model_not_found", None), FailureClass::Misconfigured);
        assert_eq!(class("unknown", Some(429.0)), FailureClass::RateLimited);
        assert_eq!(
            class("invalid_request", Some(529.0)),
            FailureClass::Transient
        );
        assert_eq!(class("max_output_tokens", Some(403.0)), FailureClass::Auth);
        assert_eq!(class("unknown", None), FailureClass::Unknown);
        let newer = classify_api_error("brand_new", None, None, "words");
        assert_eq!(
            (newer.class, newer.evidence.as_str()),
            (FailureClass::Unknown, "brand_new: words")
        );
    }

    #[test]
    fn an_overloaded_error_is_confirmed_by_its_result() {
        let mut turn = turn();
        turn.accept(r#"{"type":"assistant","error":"overloaded","message":{"model":"<synthetic>","content":[{"type":"text","text":"Overloaded"}]}}"#);
        let result = result_of(
            &mut turn,
            r#"{"type":"result","subtype":"error_during_execution","is_error":true,"session_id":"s-1","errors":["529 overloaded"]}"#,
        );
        assert_eq!(
            result.failure.as_ref().map(|f| f.class),
            Some(FailureClass::Overloaded)
        );
        assert_eq!(
            result.error_subtype.as_deref(),
            Some("error_during_execution")
        );
        assert_eq!(result.errors, vec!["529 overloaded"]);
    }

    #[test]
    fn error_results_are_classified_by_subtype_startup_reason_and_status() {
        let class = |line: &str| {
            result_of(&mut turn(), line)
                .failure
                .map(|failure| (failure.class, failure.evidence))
        };
        assert_eq!(
            class(r#"{"type":"result","subtype":"error_max_budget_usd","is_error":true}"#),
            Some((
                FailureClass::BudgetExceeded,
                "error_max_budget_usd".to_owned()
            ))
        );
        assert_eq!(
            class(
                r#"{"type":"result","subtype":"error_max_structured_output_retries","is_error":true,"errors":["no"]}"#
            ),
            Some((
                FailureClass::SchemaUnmet,
                "error_max_structured_output_retries: no".to_owned()
            ))
        );
        assert_eq!(
            class(
                r#"{"type":"result","subtype":"error_during_execution","is_error":true,"startup_failure_reason":"bypass_root"}"#
            ),
            Some((
                FailureClass::Misconfigured,
                "error_during_execution (bypass_root)".to_owned()
            ))
        );
        assert_eq!(
            class(
                r#"{"type":"result","subtype":"error_during_execution","is_error":true,"api_error_status":503}"#
            ),
            Some((FailureClass::Transient, "error_during_execution".to_owned()))
        );
        assert_eq!(
            class(r#"{"type":"result","subtype":"error_max_turns","is_error":true}"#),
            Some((FailureClass::Unknown, "error_max_turns".to_owned()))
        );
    }

    #[test]
    fn a_stop_sequence_success_is_not_a_failure() {
        let result = result_of(
            &mut turn(),
            r#"{"type":"result","subtype":"success","is_error":true,"result":"ok","stop_reason":"stop_sequence"}"#,
        );
        assert_eq!(result.failure, None);
        assert_eq!(result.text.as_deref(), Some("ok"));
        // The same pair with the typed terminal reason is an API failure.
        let result = result_of(
            &mut turn(),
            r#"{"type":"result","subtype":"success","is_error":true,"result":"Invalid API key","terminal_reason":"api_error","api_error_status":401}"#,
        );
        assert_eq!(
            result.failure.map(|failure| failure.class),
            Some(FailureClass::Auth)
        );
    }

    #[test]
    fn a_resumed_session_reports_its_share_and_a_missing_baseline_reports_none() {
        let line = r#"{"type":"result","subtype":"success","is_error":false,"result":"ok","total_cost_usd":1.0,"modelUsage":{"m":{"inputTokens":10,"outputTokens":30,"cacheReadInputTokens":0,"cacheCreationInputTokens":0}}}"#;
        let mut resumed = Turn::new(SpendBaseline::Known {
            cost_usd: 0.4,
            model_usage: vec![(
                "m".to_owned(),
                crate::claude::spend::BaselineTokens {
                    output: 10.0,
                    input: Some(4.0),
                    cache_read: Some(0.0),
                    cache_write: Some(0.0),
                },
            )],
        });
        let result = result_of(&mut resumed, line);
        assert_eq!(result.cost_usd, Some(0.6));
        assert_eq!(
            result.tokens.map(|tokens| (tokens.input, tokens.output)),
            Some((6, 20))
        );
        let mut unknown = Turn::new(SpendBaseline::Unknown);
        let result = result_of(&mut unknown, line);
        assert_eq!((result.cost_usd, result.tokens), (None, None));
    }

    #[test]
    fn other_lines_are_typed_or_reported() {
        let mut turn = turn();
        assert_eq!(turn.accept("not json"), vec![ClaudeEvent::Unparsed]);
        assert_eq!(turn.accept("[1]"), vec![ClaudeEvent::Unparsed]);
        assert_eq!(
            turn.accept(r#"{"type":"stream_event"}"#),
            vec![ClaudeEvent::Other {
                kind: "stream_event".to_owned()
            }]
        );
        assert_eq!(
            turn.accept(
                r#"{"type":"system","subtype":"api_retry","error":"overloaded","error_status":529}"#
            ),
            vec![ClaudeEvent::ApiRetry {
                detail: "HTTP 529 overloaded".to_owned()
            }]
        );
        assert_eq!(
            turn.accept(r#"{"type":"system","subtype":"compact_boundary"}"#),
            vec![ClaudeEvent::System {
                subtype: "compact_boundary".to_owned()
            }]
        );
        turn.accept(r#"{"type":"assistant","error":"server_error","message":{"model":"<synthetic>","content":[]}}"#);
        let dangling = turn
            .dangling_error()
            .unwrap_or_else(|| panic!("a dangling error"));
        assert_eq!(
            (dangling.class, dangling.evidence.as_str()),
            (FailureClass::Transient, "API error with no error text")
        );
    }
}
