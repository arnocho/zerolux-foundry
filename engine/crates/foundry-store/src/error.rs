//! The errors the store returns.

use serde_json::Value;

/// What stands in the way of ending an item: the first work on it still active or waiting.
///
/// Follows `ItemEndBlocker` in the workflow contract.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EndBlocker {
    /// A run on the item, or below one of its runs, has not ended.
    Run {
        /// The run still live.
        run_id: String,
        /// Its status: `pending`, `running` or `paused`.
        status: String,
    },
    /// A start of a step waits on the item (queued or held).
    QueuedStart {
        /// The waiting start.
        start_id: String,
    },
    /// An ask on the item is still open.
    OpenAsk {
        /// The ask's ref, as the attention list names it (`ask:<id>`).
        ask_ref: String,
    },
}

impl EndBlocker {
    /// The blocker as the API's `ItemEndRefused.blocker` object.
    pub fn to_json(&self) -> Value {
        match self {
            EndBlocker::Run { run_id, status } => {
                serde_json::json!({ "kind": "run", "runId": run_id, "status": status })
            }
            EndBlocker::QueuedStart { start_id } => {
                serde_json::json!({ "kind": "queued_start", "requestId": start_id })
            }
            EndBlocker::OpenAsk { ask_ref } => {
                serde_json::json!({ "kind": "open_ask", "ref": ask_ref })
            }
        }
    }
}

/// Everything the store can fail with.
#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    /// SQLite refused a statement or could not be reached.
    #[error("sqlite: {0}")]
    Sqlite(#[from] rusqlite::Error),
    /// A stream file or the database folder could not be read or written.
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    /// A JSON column or a stream line does not parse.
    #[error("json: {0}")]
    Json(#[from] serde_json::Error),
    /// The caller gave something that cannot be recorded, or asked for a transition the
    /// current state does not allow.
    #[error("{0}")]
    Invalid(String),
    /// The row a transition names does not exist.
    #[error("not found: {0}")]
    NotFound(String),
    /// The item cannot be ended while work on it is active or waiting.
    #[error("item '{key}' cannot be ended while work on it is active or waiting")]
    EndRefused {
        /// The item's key.
        key: String,
        /// What stands in the way.
        blocker: EndBlocker,
    },
    /// The writer thread has stopped; the store must be reopened.
    #[error("the store's writer has stopped")]
    WriterGone,
    /// The database was written by a newer build.
    #[error("the database is at schema version {found}; this build knows up to {known}")]
    SchemaTooNew {
        /// The version found in the file.
        found: i64,
        /// The newest version this build can apply.
        known: i64,
    },
    /// the original database could not be imported.
    #[error("import: {0}")]
    Import(String),
    /// Where an item's change lands cannot be told: two items it is part of, equally near,
    /// record different branches. The message says which, in the operator's words.
    #[error("{0}")]
    LandingUnresolved(String),
}

/// The store's result type.
pub type Result<T> = std::result::Result<T, StoreError>;

impl StoreError {
    /// An [`StoreError::Invalid`] with this message.
    pub(crate) fn invalid(message: impl Into<String>) -> Self {
        StoreError::Invalid(message.into())
    }

    /// A [`StoreError::NotFound`] naming what was looked for.
    pub(crate) fn not_found(what: impl Into<String>) -> Self {
        StoreError::NotFound(what.into())
    }
}
