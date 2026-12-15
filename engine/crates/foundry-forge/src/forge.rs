//! The seam between the engine and GitHub (architecture section 8).
//!
//! A caller depends on the [`Forge`] trait and on a [`ForgeTransport`] value, and on nothing
//! else: no caller reads a token or knows where one lives. Today the only transport is
//! `Direct`, which talks to GitHub from this process with the token of its environment. A
//! later broker forwards the same [`ForgeRequest`] over a socket and holds the token itself.
//!
//! Every call carries a [`CallContext`]: the operations the step declared it would use. The
//! direct transport only reports an undeclared operation, on the answer and in its audit; a
//! broker can refuse it, with no change to a caller.

use std::collections::BTreeSet;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use serde::Serialize;
use serde_json::{Value, json};

use crate::digest::sha256_hex;
use crate::error::{ErrorKind, ForgeError, ForgeFailure};
use crate::github::{GithubConfig, GithubForge};
use crate::model::{AuditTarget, ForgeRequest, ForgeValue, MutationFailure, PluginIdentity};
use crate::request::CheckRequest;

/// A boxed future, so [`Forge`] stays usable as `dyn Forge`.
pub type ForgeFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// What travels with one forge call besides the request.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CallContext {
    /// The id the answer and the audit carry. A new UUID v4 when absent, as the original CLI
    /// draws one per invocation.
    pub operation_id: Option<String>,
    /// The forge operations the calling step declared. `None` when the caller declares
    /// nothing, such as the engine's own polling.
    pub declared: Option<BTreeSet<String>>,
}

impl CallContext {
    /// A context that declares nothing and lets the transport draw the operation id.
    pub fn new() -> Self {
        Self::default()
    }

    /// A context for a step that declared `operations`.
    pub fn declaring<I, S>(operations: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        Self {
            operation_id: None,
            declared: Some(operations.into_iter().map(Into::into).collect()),
        }
    }

    /// The same context with a fixed operation id.
    pub fn with_operation_id(mut self, operation_id: impl Into<String>) -> Self {
        self.operation_id = Some(operation_id.into());
        self
    }

    /// Whether `operation` is within what the step declared. A context that declares nothing
    /// allows everything.
    pub fn allows(&self, operation: &str) -> bool {
        self.declared
            .as_ref()
            .is_none_or(|declared| declared.contains(operation))
    }
}

/// What one forge call answered, with the facts its audit record needs.
#[derive(Debug, Clone, PartialEq)]
pub struct ForgeAnswer {
    /// The call's id.
    pub operation_id: String,
    /// The operation's name, as the CLI and the audit spell it.
    pub operation: &'static str,
    /// The value, or how the operation failed.
    pub outcome: Result<ForgeValue, ForgeFailure>,
    /// The name of the environment variable the token came from, never the token. `None` for
    /// a `resolve`, which needs none, and when no token was found.
    pub credential_source: Option<String>,
    /// Who served the call; `None` when the host is not GitHub.
    pub plugin: Option<PluginIdentity>,
    /// What the operation addressed; for a `resolve`, the repository it resolved to.
    pub target: AuditTarget,
    /// How many times a read was repeated after a temporary failure.
    pub retries: u32,
    /// How long the call took.
    pub duration_ms: u64,
    /// Whether the operation is outside what the step declared. Reported, not refused.
    pub undeclared: bool,
}

/// The CLI's record of what the host wrote on the run's item for a `pr.merge`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct ItemRecord {
    /// Whether the merge was recorded.
    pub recorded: bool,
    /// `recorded`, or `kept` when the item already had a landing branch.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub landing: Option<&'static str>,
    /// `no_merge_time`, `already_recorded` or `write_failed`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<&'static str>,
}

impl ItemRecord {
    /// The merge and its landing branch were written.
    pub fn recorded() -> Self {
        Self {
            recorded: true,
            landing: Some("recorded"),
            reason: None,
        }
    }

    /// The merge was written; the item kept the landing branch it already had.
    pub fn landing_kept() -> Self {
        Self {
            recorded: true,
            landing: Some("kept"),
            reason: None,
        }
    }

    /// Nothing was written, for `reason`.
    pub fn not_recorded(reason: &'static str) -> Self {
        Self {
            recorded: false,
            landing: None,
            reason: Some(reason),
        }
    }
}

/// What a passed `forge check` reports.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CheckPassed {
    /// The forge's host.
    pub host: String,
    /// Who serves it.
    pub plugin: PluginIdentity,
    /// The operations that were asked about. Filled by the CLI from the request.
    pub operations: Vec<String>,
    /// Where the credential was found, never the credential.
    #[serde(rename = "credentialSource", skip_serializing_if = "Option::is_none")]
    pub credential_source: Option<String>,
}

/// Why a `forge check` refuses, with the operator's next step when there is one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckRefusal {
    /// The refusal.
    pub error: ForgeError,
    /// The named operations this engine does not serve.
    pub unsupported: Option<Vec<String>>,
    /// What the operator can do about it.
    pub remedy: Option<String>,
}

/// The answer of a `forge check`.
pub type CheckAnswer = Result<CheckPassed, CheckRefusal>;

/// The body of a successful response: an operation's `{ op, value }`, or the check's.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(untagged)]
// A response is built once and written; boxing the large variant buys nothing.
#[allow(clippy::large_enum_variant)]
pub enum ResponseResult {
    /// An operation's value.
    Operation(ForgeValue),
    /// The value of `forge check`.
    Check {
        /// Always `check`.
        op: &'static str,
        /// What the check found.
        value: CheckPassed,
    },
}

/// One response as `foundry forge` writes it on stdout, key for key and in the same order.
/// Follows `cliForgeResponseSchema` in the workflow contract.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(untagged)]
// As above: built once and written.
#[allow(clippy::large_enum_variant)]
pub enum ForgeResponse {
    /// The operation answered.
    Ok {
        /// The call's id.
        #[serde(rename = "operationId")]
        operation_id: String,
        /// Always `true`.
        ok: bool,
        /// The value.
        result: ResponseResult,
        /// Where the credential was found.
        #[serde(rename = "credentialSource", skip_serializing_if = "Option::is_none")]
        credential_source: Option<String>,
        /// What was recorded on the run's item, for a merge from a run on an item.
        #[serde(rename = "itemRecord", skip_serializing_if = "Option::is_none")]
        item_record: Option<ItemRecord>,
    },
    /// The operation failed.
    Failed {
        /// The call's id.
        #[serde(rename = "operationId")]
        operation_id: String,
        /// Always `false`.
        ok: bool,
        /// The error.
        error: ForgeError,
        /// For a write: how far it got.
        #[serde(skip_serializing_if = "Option::is_none")]
        mutation: Option<Box<MutationFailure>>,
        /// Where the credential was found.
        #[serde(rename = "credentialSource", skip_serializing_if = "Option::is_none")]
        credential_source: Option<String>,
        /// What was recorded on the run's item, for a refused merge of a pull request the
        /// forge reports already merged.
        #[serde(rename = "itemRecord", skip_serializing_if = "Option::is_none")]
        item_record: Option<ItemRecord>,
        /// `forge check` only: the named operations this engine does not serve.
        #[serde(skip_serializing_if = "Option::is_none")]
        unsupported: Option<Vec<String>>,
        /// `forge check` only: the operator's next step.
        #[serde(skip_serializing_if = "Option::is_none")]
        remedy: Option<String>,
    },
}

impl ForgeResponse {
    /// A failure that carries only an error, as a request refused before dispatch does.
    pub fn failure(operation_id: impl Into<String>, error: ForgeError) -> Self {
        ForgeResponse::Failed {
            operation_id: operation_id.into(),
            ok: false,
            error,
            mutation: None,
            credential_source: None,
            item_record: None,
            unsupported: None,
            remedy: None,
        }
    }

    /// Whether the operation answered.
    pub fn is_ok(&self) -> bool {
        matches!(self, ForgeResponse::Ok { .. })
    }

    /// The same response with what the host recorded on the run's item.
    pub fn with_item_record(mut self, record: ItemRecord) -> Self {
        match &mut self {
            ForgeResponse::Ok { item_record, .. } | ForgeResponse::Failed { item_record, .. } => {
                *item_record = Some(record);
            }
        }
        self
    }
}

/// The record one operation leaves in the journal: who was asked what, what it addressed and
/// what came back, with every authored text replaced by its digest. Serializes as the original
/// `forgeOperationAuditSchema`; the CLI stores it as the data of an `integration_operation`
/// event, beside `integration: "forge"`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct OperationAudit {
    /// The call's id.
    #[serde(rename = "operationId")]
    pub operation_id: String,
    /// The operation.
    pub operation: String,
    /// What it addressed.
    pub target: AuditTarget,
    /// Who served it.
    pub plugin: Option<PluginIdentity>,
    /// The response, with titles, bodies, patches and logs as `{ digest, bytes }`.
    pub result: Value,
    /// How many times a read was repeated.
    pub retries: u32,
    /// How long the call took.
    #[serde(rename = "durationMs")]
    pub duration_ms: u64,
    /// Present and `true` when the step had not declared the operation. Not a legacy field:
    /// it is what a later broker enforces.
    #[serde(skip_serializing_if = "is_false")]
    pub undeclared: bool,
}

fn is_false(value: &bool) -> bool {
    !*value
}

impl ForgeAnswer {
    /// Whether the operation answered.
    pub fn is_ok(&self) -> bool {
        self.outcome.is_ok()
    }

    /// The value, or the failure.
    pub fn into_result(self) -> Result<ForgeValue, ForgeFailure> {
        self.outcome
    }

    /// The answer as the CLI writes it.
    pub fn response(&self) -> ForgeResponse {
        match &self.outcome {
            Ok(value) => ForgeResponse::Ok {
                operation_id: self.operation_id.clone(),
                ok: true,
                result: ResponseResult::Operation(value.clone()),
                credential_source: self.credential_source.clone(),
                item_record: None,
            },
            Err(failure) => ForgeResponse::Failed {
                operation_id: self.operation_id.clone(),
                ok: false,
                error: failure.error.clone(),
                mutation: failure.mutation.clone(),
                credential_source: self.credential_source.clone(),
                item_record: None,
                unsupported: None,
                remedy: None,
            },
        }
    }

    /// The journal's record of this call.
    pub fn audit(&self) -> OperationAudit {
        // The audit holds the forge's own response, without the host's additions.
        let response = match self.response() {
            ForgeResponse::Ok {
                operation_id,
                ok,
                result,
                ..
            } => json!({ "operationId": operation_id, "ok": ok, "result": result }),
            ForgeResponse::Failed {
                operation_id,
                ok,
                error,
                mutation,
                ..
            } => {
                let mut value = json!({ "operationId": operation_id, "ok": ok, "error": error });
                if let (Some(mutation), Some(map)) = (mutation, value.as_object_mut()) {
                    map.insert("mutation".to_owned(), json!(mutation));
                }
                value
            }
        };
        OperationAudit {
            operation_id: self.operation_id.clone(),
            operation: self.operation.to_owned(),
            target: self.target.clone(),
            plugin: self.plugin.clone(),
            result: audit_projection(response),
            retries: self.retries,
            duration_ms: self.duration_ms,
            undeclared: self.undeclared,
        }
    }
}

/// `{ digest, bytes }` of one authored text: what the journal keeps of it.
fn body_audit(text: &str) -> Value {
    json!({ "digest": sha256_hex(text), "bytes": text.len() })
}

/// Replace `from` in `object` by its audit under `to`. A null stays null when `keep_null`.
fn digest_key(object: &mut Value, from: &str, to: &str, keep_null: bool) {
    let Some(map) = object.as_object_mut() else {
        return;
    };
    match map.remove(from) {
        Some(Value::String(text)) => {
            map.insert(to.to_owned(), body_audit(&text));
        }
        Some(Value::Null) if keep_null => {
            map.insert(to.to_owned(), Value::Null);
        }
        Some(other) => {
            map.insert(from.to_owned(), other);
        }
        None => {}
    }
}

fn each<'a>(value: &'a mut Value, key: &str) -> impl Iterator<Item = &'a mut Value> {
    value
        .get_mut(key)
        .and_then(Value::as_array_mut)
        .into_iter()
        .flatten()
}

/// A response with every authored text replaced by its digest and size, so a title, a body,
/// a patch, a search or a log never enters the journal. Follows `forgeAuditResponse` in
/// the workflow contract; the engine-only reads follow the same rule.
pub(crate) fn audit_projection(mut response: Value) -> Value {
    if response.get("ok").and_then(Value::as_bool) != Some(true) {
        return response;
    }
    let Some(result) = response.get_mut("result") else {
        return response;
    };
    let op = result
        .get("op")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let Some(value) = result.get_mut("value") else {
        return response;
    };
    match op.as_str() {
        "workitem.search" => {
            digest_key(value, "text", "query", false);
            for item in each(value, "items") {
                digest_key(item, "title", "content", false);
            }
        }
        "repo.overview" => {
            digest_key(value, "description", "description", true);
            for list in ["pull_requests", "issues"] {
                for item in each(value, list) {
                    digest_key(item, "title", "content", false);
                }
            }
        }
        "checks.logs" => {
            if let Some(log) = value.get_mut("log") {
                digest_key(log, "text", "content", false);
            }
        }
        "pr.reviews" => {
            for item in each(value, "items") {
                digest_key(item, "body", "content", false);
            }
        }
        "pr.files" => {
            for file in each(value, "files") {
                digest_key(file, "patch", "patch", true);
            }
        }
        "workitem.comments" | "engine.comments" => {
            for comment in each(value, "comments") {
                digest_key(comment, "body", "content", false);
            }
        }
        "pr.threads" => {
            for thread in each(value, "threads") {
                for comment in each(thread, "comments") {
                    digest_key(comment, "body", "content", false);
                }
            }
        }
        "workitem.view" | "pr.view" => {
            if let Some(map) = value.as_object_mut() {
                let title = map.remove("title");
                let body = map.remove("body");
                // The digest is of the two together, as JavaScript serializes them.
                let source = format!(
                    "{{\"title\":{},\"body\":{}}}",
                    title.unwrap_or(Value::Null),
                    body.unwrap_or(Value::Null)
                );
                map.insert("content".to_owned(), body_audit(&source));
            }
        }
        "engine.pr" => digest_key(value, "title", "content", false),
        _ => {}
    }
    response
}

/// Everything that talks to a forge. One method serves every operation, so a transport that
/// forwards calls to a broker forwards exactly one thing.
pub trait Forge: Send + Sync {
    /// Run one operation. Never panics and never returns early: a failure is an answer.
    fn call<'a>(
        &'a self,
        request: ForgeRequest,
        context: &'a CallContext,
    ) -> ForgeFuture<'a, ForgeAnswer>;

    /// `forge check`: before a run spends, whether the forge is served, the named operations
    /// are supported and a credential is accepted. Not audited: a check runs before the run
    /// it guards exists.
    fn check<'a>(&'a self, request: &'a CheckRequest) -> ForgeFuture<'a, CheckAnswer>;
}

/// How a [`Forge`] reaches GitHub. Callers hold this value and the trait, and nothing else
/// assumes where the token lives.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub enum ForgeTransport {
    /// From this process, with the token of its environment.
    Direct(GithubConfig),
}

impl ForgeTransport {
    /// The direct transport, reading the token variables of this process's environment.
    pub fn direct_from_env() -> Self {
        ForgeTransport::Direct(GithubConfig::from_process())
    }

    /// The transport's name, for logs and the rights view.
    pub fn name(&self) -> &'static str {
        match self {
            ForgeTransport::Direct(_) => "direct",
        }
    }
}

/// Open a forge over `transport`.
pub fn connect(transport: ForgeTransport) -> Result<Arc<dyn Forge>, ForgeError> {
    match transport {
        ForgeTransport::Direct(config) => Ok(Arc::new(GithubForge::new(config)?)),
    }
}

/// The failure of a transport that answered one operation with another's value. The direct
/// transport cannot; a broker's answer crosses a process boundary.
pub(crate) fn mismatched(operation: &str) -> ForgeFailure {
    ForgeFailure::read(ForgeError::new(
        ErrorKind::InvalidResponse,
        format!("the forge answered {operation} with another operation's value"),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_context_that_declares_nothing_allows_everything() {
        assert!(CallContext::new().allows("pr.merge"));
        let declared = CallContext::declaring(["pr.view", "checks.state"]);
        assert!(declared.allows("pr.view"));
        assert!(!declared.allows("pr.merge"));
    }

    #[test]
    fn the_audit_keeps_digests_never_text() {
        let response = json!({
            "operationId": "id",
            "ok": true,
            "result": { "op": "workitem.view", "value": {
                "ref": { "repo": { "host": "github.com", "path": "acme/widgets" }, "number": 7 },
                "kind": "issue",
                "title": "A \"quoted\" title",
                "body": "line one\nline two",
                "labels": ["factory"],
            } },
        });
        let audit = audit_projection(response);
        let value = &audit["result"]["value"];
        assert!(value.get("title").is_none() && value.get("body").is_none());
        let source = "{\"title\":\"A \\\"quoted\\\" title\",\"body\":\"line one\\nline two\"}";
        assert_eq!(value["content"]["digest"], json!(sha256_hex(source)));
        assert_eq!(value["content"]["bytes"], json!(source.len()));
        assert_eq!(value["labels"], json!(["factory"]));
    }

    #[test]
    fn the_audit_projects_each_reads_authored_text() {
        let project = |op: &str, value: Value| {
            audit_projection(
                json!({ "operationId": "id", "ok": true, "result": { "op": op, "value": value } }),
            )["result"]["value"]
                .clone()
        };
        let searched = project(
            "workitem.search",
            json!({ "text": "crash on start", "items": [{ "title": "Crash", "url": "u" }] }),
        );
        assert_eq!(searched["query"], body_audit("crash on start"));
        assert_eq!(searched["items"][0]["content"], body_audit("Crash"));
        assert!(searched.get("text").is_none());

        let files = project(
            "pr.files",
            json!({ "files": [{ "path": "a", "patch": "@@" }, { "path": "b", "patch": null }] }),
        );
        assert_eq!(files["files"][0]["patch"], body_audit("@@"));
        assert_eq!(files["files"][1]["patch"], Value::Null);

        let log = project(
            "checks.logs",
            json!({ "log": { "kind": "text", "text": "boom", "truncated": false, "totalBytes": 4 } }),
        );
        assert_eq!(log["log"]["content"], body_audit("boom"));
        assert!(log["log"].get("text").is_none());
        let none = project(
            "checks.logs",
            json!({ "log": { "kind": "none", "reason": "log_unavailable" } }),
        );
        assert_eq!(none["log"]["reason"], json!("log_unavailable"));

        let threads = project(
            "pr.threads",
            json!({ "threads": [{ "id": "t", "comments": [{ "id": "c", "body": "why" }] }] }),
        );
        assert_eq!(
            threads["threads"][0]["comments"][0]["content"],
            body_audit("why")
        );

        let overview = project(
            "repo.overview",
            json!({ "description": null, "issues": [{ "title": "t" }], "pull_requests": [] }),
        );
        assert_eq!(overview["description"], Value::Null);
        assert_eq!(overview["issues"][0]["content"], body_audit("t"));

        assert_eq!(project("pr.view", Value::Null), Value::Null);
        // A failure and a write carry no authored text and pass through.
        let failed = json!({ "operationId": "id", "ok": false, "error": { "kind": "not_found", "message": "m" } });
        assert_eq!(audit_projection(failed.clone()), failed);
    }

    #[test]
    fn an_item_record_serializes_as_the_cli_writes_it() {
        let text = |record: ItemRecord| serde_json::to_string(&record).unwrap_or_default();
        assert_eq!(
            text(ItemRecord::recorded()),
            r#"{"recorded":true,"landing":"recorded"}"#
        );
        assert_eq!(
            text(ItemRecord::landing_kept()),
            r#"{"recorded":true,"landing":"kept"}"#
        );
        assert_eq!(
            text(ItemRecord::not_recorded("no_merge_time")),
            r#"{"recorded":false,"reason":"no_merge_time"}"#
        );
    }
}
