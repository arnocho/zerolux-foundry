use serde::{Deserialize, Serialize};

/// Why a provider turn failed, as classified from the CLI's structured signals.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FailureClass {
    /// Credentials missing, rejected or expired. Never retried.
    Auth,
    /// A usage or credit window is used up. Never retried; `reset_at` says when it reopens.
    QuotaExhausted,
    /// The spend limit stopped the turn. Never retried.
    BudgetExceeded,
    /// The operator's setup must change first. Never retried.
    Misconfigured,
    /// The vendor is limiting requests. Retried with the patient rate-limit budget.
    RateLimited,
    /// Provider capacity exhausted. Retried with capped exponential backoff.
    Overloaded,
    /// Network or process failure that a new attempt may clear.
    Transient,
    /// The provider's own structured-output attempts ended without output meeting the schema.
    SchemaUnmet,
    /// The provider knows the turn failed but not why.
    Unknown,
}

impl FailureClass {
    /// the original name for the class, as stored and shown.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auth => "auth",
            Self::QuotaExhausted => "quota_exhausted",
            Self::BudgetExceeded => "budget_exceeded",
            Self::Misconfigured => "misconfigured",
            Self::RateLimited => "rate_limited",
            Self::Overloaded => "overloaded",
            Self::Transient => "transient",
            Self::SchemaUnmet => "schema_unmet",
            Self::Unknown => "unknown",
        }
    }
}

/// A provider failure: its class, when the vendor says to come back, and the vendor's words.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderFailure {
    /// The class the engine decides retry from.
    pub class: FailureClass,
    /// Vendor-advised wait before the next attempt, in milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_after_ms: Option<u64>,
    /// When an exhausted quota window reopens or a rate limit clears: UTC, ISO 8601 with
    /// milliseconds, the form JavaScript's `toISOString` gives.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reset_at: Option<String>,
    /// The vendor's own words or code. Diagnostic only: nothing may branch on it.
    pub evidence: String,
}

impl ProviderFailure {
    /// A failure of `class` whose evidence is `evidence`, or the class name when that is blank
    /// (`failureOf` in the workflow contract).
    pub fn new(class: FailureClass, evidence: &str) -> Self {
        let trimmed = evidence.trim();
        Self {
            class,
            retry_after_ms: None,
            reset_at: None,
            evidence: if trimmed.is_empty() {
                class.as_str().to_owned()
            } else {
                trimmed.to_owned()
            },
        }
    }
}

/// The kind recorded where a node failed. Serialized as the original `failureKind`
/// ([`Self::as_str`], `nodeFailureKindSchema` in
/// the workflow contract).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NodeFailureKind {
    /// The node could not be prepared: a missing command file, an unknown input, a schema
    /// that does not compile, a model that does not resolve. Never retried.
    Config,
    /// The node was cancelled. Never retried.
    Cancelled,
    /// The node ran out of time (an idle or a wall-clock deadline).
    Timeout,
    /// A `bash:` or `script:` process exited with a non-zero code.
    ExecFailed,
    /// A `bash:` or `script:` node's stdout did not satisfy the `output_format` it declared.
    OutputContract,
    /// A provider failure of this class.
    Provider(FailureClass),
}

impl NodeFailureKind {
    /// the original name for the kind. The provider classes no retry may run again (`auth`,
    /// `quota_exhausted`, `budget_exceeded`, `misconfigured`) are all recorded as `fatal`
    /// (`nodeFailureKindOf`); the class itself stays on [`NodeFailure::provider`].
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Config => "config",
            Self::Cancelled => "cancelled",
            Self::Timeout => "timeout",
            Self::ExecFailed => "exec_failed",
            Self::OutputContract => "output_contract",
            Self::Provider(
                FailureClass::Auth
                | FailureClass::QuotaExhausted
                | FailureClass::BudgetExceeded
                | FailureClass::Misconfigured,
            ) => "fatal",
            Self::Provider(class) => class.as_str(),
        }
    }

    /// How retry treats this kind (`retryClassOf` and `nodeFailureKindOf` in
    /// the workflow contract).
    pub fn retry_class(self) -> RetryClass {
        match self {
            Self::Config | Self::Cancelled => RetryClass::Fatal,
            Self::Timeout => RetryClass::Transient,
            Self::ExecFailed | Self::OutputContract => RetryClass::Unknown,
            Self::Provider(class) => match class {
                FailureClass::Auth
                | FailureClass::QuotaExhausted
                | FailureClass::BudgetExceeded
                | FailureClass::Misconfigured => RetryClass::Fatal,
                FailureClass::RateLimited => RetryClass::RateLimited,
                FailureClass::Overloaded => RetryClass::Overloaded,
                FailureClass::Transient => RetryClass::Transient,
                FailureClass::SchemaUnmet => RetryClass::SchemaUnmet,
                FailureClass::Unknown => RetryClass::Unknown,
            },
        }
    }
}

impl Serialize for NodeFailureKind {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

/// How the retry loop treats a failure.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RetryClass {
    /// Never retried.
    Fatal,
    /// Retried under every `on_error`.
    Transient,
    /// Retried under every `on_error`, with the flat rate-limit delay and the wider budget.
    RateLimited,
    /// Retried under every `on_error`, with the capped exponential overload delay.
    Overloaded,
    /// Retried when `on_error` is `schema_unmet` or `all`.
    SchemaUnmet,
    /// Retried only when `on_error` is `all`.
    Unknown,
}

impl RetryClass {
    /// the original name for the class.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Fatal => "fatal",
            Self::Transient => "transient",
            Self::RateLimited => "rate_limited",
            Self::Overloaded => "overloaded",
            Self::SchemaUnmet => "schema_unmet",
            Self::Unknown => "unknown",
        }
    }
}

/// A node's failure, ready to be recorded and shown.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NodeFailure {
    /// The kind retry and the engine decide from.
    pub kind: NodeFailureKind,
    /// The message for the operator, worded as Legacy words it where it has a wording.
    pub message: String,
    /// The provider's own failure, when the kind is a provider class.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider: Option<ProviderFailure>,
    /// The process's exit code, for `exec_failed`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    /// False when no retry policy may run the node again, whatever its class: a
    /// deterministic producer that broke its own contract would break it again.
    pub retryable: bool,
}

impl NodeFailure {
    /// A failure of `kind` with `message`, retryable when its class allows it.
    pub fn new(kind: NodeFailureKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
            provider: None,
            exit_code: None,
            retryable: true,
        }
    }

    /// A `config` failure: the node could not be prepared.
    pub fn config(message: impl Into<String>) -> Self {
        Self::new(NodeFailureKind::Config, message)
    }

    /// When a used-up window reopens or a rate limit clears, if the provider said so.
    pub fn reset_at(&self) -> Option<&str> {
        self.provider.as_ref()?.reset_at.as_deref()
    }
}

impl std::fmt::Display for NodeFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds_map_to_the_reference_retry_classes() {
        assert_eq!(
            NodeFailureKind::Timeout.retry_class(),
            RetryClass::Transient
        );
        assert_eq!(
            NodeFailureKind::ExecFailed.retry_class(),
            RetryClass::Unknown
        );
        assert_eq!(NodeFailureKind::Config.retry_class(), RetryClass::Fatal);
        assert_eq!(
            NodeFailureKind::Provider(FailureClass::QuotaExhausted).retry_class(),
            RetryClass::Fatal
        );
        assert_eq!(
            NodeFailureKind::Provider(FailureClass::SchemaUnmet).retry_class(),
            RetryClass::SchemaUnmet
        );
    }

    #[test]
    fn blank_evidence_falls_back_to_the_class_name() {
        assert_eq!(
            ProviderFailure::new(FailureClass::Overloaded, "  ").evidence,
            "overloaded"
        );
        assert_eq!(
            ProviderFailure::new(FailureClass::Auth, " no key ").evidence,
            "no key"
        );
    }

    #[test]
    fn names_are_foundrys() {
        assert_eq!(
            serde_json::to_string(&FailureClass::QuotaExhausted)
                .ok()
                .as_deref(),
            Some("\"quota_exhausted\"")
        );
        assert_eq!(
            NodeFailureKind::Provider(FailureClass::RateLimited).as_str(),
            "rate_limited"
        );
        assert_eq!(
            NodeFailureKind::Provider(FailureClass::QuotaExhausted).as_str(),
            "fatal"
        );
        assert_eq!(
            NodeFailureKind::Provider(FailureClass::SchemaUnmet).as_str(),
            "schema_unmet"
        );
        assert_eq!(NodeFailureKind::OutputContract.as_str(), "output_contract");
    }
}
