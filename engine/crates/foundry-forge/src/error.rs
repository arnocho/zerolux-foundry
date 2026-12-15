use serde::Serialize;

use crate::model::MutationFailure;

/// Why an operation failed, as the wire names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorKind {
    /// GitHub did not answer, or answered with a server error. Temporary.
    Unavailable,
    /// GitHub's rate limit. Temporary.
    RateLimited,
    /// The host is not GitHub, so nothing serves it.
    NoPluginForHost,
    /// The operation is not one this engine serves, or it asks for more than GitHub enforces.
    UnsupportedOp,
    /// No token in the environment.
    NoCredential,
    /// GitHub rejected the token for this request.
    Authorization,
    /// GitHub knows no such repository, item or object, or hides it from the token.
    NotFound,
    /// The forge's state forbids the request as written.
    Conflict,
    /// Any other GitHub refusal or malformed answer.
    ForgeError,
    /// The request itself is wrong.
    InvalidRequest,
    /// A read-back disagreed with what was asked.
    InvalidResponse,
    /// Two plugins claim one host. Kept for the wire; this engine has one implementation.
    DuplicateHost,
    /// The dispatch itself failed.
    ProcessFailed,
    /// The operation did not answer within its deadline.
    Timeout,
}

impl ErrorKind {
    /// The kind as the wire spells it.
    pub fn as_str(self) -> &'static str {
        match self {
            ErrorKind::Unavailable => "unavailable",
            ErrorKind::RateLimited => "rate_limited",
            ErrorKind::NoPluginForHost => "no_plugin_for_host",
            ErrorKind::UnsupportedOp => "unsupported_op",
            ErrorKind::NoCredential => "no_credential",
            ErrorKind::Authorization => "authorization",
            ErrorKind::NotFound => "not_found",
            ErrorKind::Conflict => "conflict",
            ErrorKind::ForgeError => "forge_error",
            ErrorKind::InvalidRequest => "invalid_request",
            ErrorKind::InvalidResponse => "invalid_response",
            ErrorKind::DuplicateHost => "duplicate_host",
            ErrorKind::ProcessFailed => "process_failed",
            ErrorKind::Timeout => "timeout",
        }
    }

    /// Whether a read that failed this way is worth repeating: an outage or a rate limit.
    pub fn is_temporary(self) -> bool {
        matches!(self, ErrorKind::Unavailable | ErrorKind::RateLimited)
    }
}

impl std::fmt::Display for ErrorKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The error of a failed operation, as the wire carries it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, thiserror::Error)]
#[error("{message}")]
pub struct ForgeError {
    /// What a caller branches on.
    pub kind: ErrorKind,
    /// What an operator reads. It names the operation and its subject once dispatched.
    pub message: String,
    /// GitHub's HTTP status, when the failure is GitHub's own answer.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<u16>,
}

impl ForgeError {
    /// An error of `kind` with no HTTP status.
    pub fn new(kind: ErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
            status: None,
        }
    }
}

/// A failed operation: the error, and for a write what the caller must know before retrying.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{error}")]
pub struct ForgeFailure {
    /// The error.
    pub error: ForgeError,
    /// For a write: whether it was refused, could not be verified, or has an unknown outcome.
    /// Boxed so that a failure stays small in every `Result` that carries one.
    pub mutation: Option<Box<MutationFailure>>,
}

impl ForgeFailure {
    /// A failure with no write evidence, as a read fails.
    pub fn read(error: ForgeError) -> Self {
        Self {
            error,
            mutation: None,
        }
    }

    /// The error's kind.
    pub fn kind(&self) -> ErrorKind {
        self.error.kind
    }
}

/// A cause raised while talking to GitHub, before the driver decides what it means for a write.
#[derive(Debug, Clone)]
pub(crate) struct Fault {
    /// The wire error.
    pub error: ForgeError,
    /// Whether GitHub decided against the request rather than losing it: a 4xx is GitHub's own
    /// answer, so nothing was written; anything else leaves a submitted write's fate unknown.
    pub definitive: bool,
}

impl Fault {
    /// A cause of `kind`; `definitive` says GitHub itself refused.
    pub(crate) fn new(kind: ErrorKind, message: impl Into<String>, definitive: bool) -> Self {
        Self {
            error: ForgeError::new(kind, message),
            definitive,
        }
    }

    /// A refusal decided before anything was sent, such as a malformed repository path.
    pub(crate) fn refusal(kind: ErrorKind, message: impl Into<String>) -> Self {
        Self::new(kind, message, true)
    }

    /// A plain failure with a message, the way a thrown `Error` maps to `forge_error`.
    pub(crate) fn plain(message: impl Into<String>) -> Self {
        Self::new(ErrorKind::ForgeError, message, false)
    }

    /// GitHub answered a shape other than its documented one.
    pub(crate) fn shape(detail: impl std::fmt::Display) -> Self {
        Self::plain(format!(
            "GitHub API response did not match its documented shape: {detail}"
        ))
    }
}

/// How a handler stops: on a cause the driver classifies, or on a failure it already decided.
#[derive(Debug, Clone)]
pub(crate) enum Stop {
    /// A cause; a write's outcome depends on how far it had got.
    Fault(Fault),
    /// A decided failure with its evidence.
    Failure(ForgeFailure),
}

impl From<Fault> for Stop {
    fn from(fault: Fault) -> Self {
        Stop::Fault(fault)
    }
}

impl From<ForgeFailure> for Stop {
    fn from(failure: ForgeFailure) -> Self {
        Stop::Failure(failure)
    }
}
