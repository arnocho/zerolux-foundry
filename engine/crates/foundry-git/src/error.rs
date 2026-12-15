//! What this crate reports when it cannot do what it was asked.

use std::io;

/// The result of every fallible call in this crate.
pub type Result<T> = std::result::Result<T, Error>;

/// Why a checkout operation did not happen.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The request is refused as things stand. The message is written for the operator and
    /// follows the reference's wording wherever the reference has one.
    #[error("{message}")]
    Refused {
        /// Which rule refused it, for a caller that branches on the reason.
        kind: RefusalKind,
        /// The sentence to show.
        message: String,
    },
    /// A `git` invocation failed where no failure was expected.
    #[error(transparent)]
    Git(#[from] GitError),
    /// A file operation outside `git` failed.
    #[error("{context}: {source}")]
    Io {
        /// What was being done.
        context: String,
        /// The operating system's answer.
        #[source]
        source: io::Error,
    },
}

impl Error {
    pub(crate) fn refused(kind: RefusalKind, message: impl Into<String>) -> Self {
        Self::Refused {
            kind,
            message: message.into(),
        }
    }

    pub(crate) fn io(context: impl Into<String>, source: io::Error) -> Self {
        Self::Io {
            context: context.into(),
            source,
        }
    }

    /// The rule that refused the request, when the error is a refusal.
    pub fn refusal(&self) -> Option<RefusalKind> {
        match self {
            Self::Refused { kind, .. } => Some(*kind),
            Self::Git(_) | Self::Io { .. } => None,
        }
    }
}

/// The rules that refuse a request. Where the reference names a failure kind, [`as_str`]
/// gives that name.
///
/// [`as_str`]: RefusalKind::as_str
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefusalKind {
    /// The clone URL or local path cannot be used.
    InvalidSource,
    /// The path does not hold a git repository.
    NotARepository,
    /// The clone failed.
    CloneFailed,
    /// A directory that is not the engine's occupies the path.
    PathExists,
    /// The repository has several remotes and none is `origin`.
    RemoteAmbiguous,
    /// The base branch could not be fetched or does not exist.
    BaseBranchMissing,
    /// A repository without a remote offers no branch to start from.
    NoLocalBase,
    /// The remote does not say which branch is its default.
    DefaultBranchMissing,
    /// The commit a start was prepared at is not in the repository.
    StartCommitMissing,
    /// The name is not one git accepts for a branch.
    InvalidBranch,
    /// Another worktree has the branch checked out.
    BranchCheckedOut,
    /// Git already registers a worktree at the path.
    WorktreeRegistered,
    /// A worktree at the path is still being set up or removed by another start.
    SetupUnfinished,
    /// A worktree at the path is not the one expected.
    AdoptionRefused,
    /// The checkout handed on is gone, or its branch left the recorded commit.
    HandoffRefused,
    /// Nothing proves the engine created the worktree it is asked to remove.
    OwnershipUnverified,
    /// The worktree holds changes no commit keeps.
    UncommittedChanges,
    /// The worktree can no longer be released: it holds work again.
    NotReleasable,
    /// The removal left files or a registration behind.
    RemovalIncomplete,
}

impl RefusalKind {
    /// A stable snake_case name, the reference's own where it has one.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::InvalidSource => "invalid_source",
            Self::NotARepository => "not_repository",
            Self::CloneFailed => "clone_failed",
            Self::PathExists => "path_exists",
            Self::RemoteAmbiguous => "remote_ambiguous",
            Self::BaseBranchMissing => "configured_branch_missing",
            Self::NoLocalBase => "no_local_base",
            Self::DefaultBranchMissing => "default_branch_missing",
            Self::StartCommitMissing => "start_commit_missing",
            Self::InvalidBranch => "invalid_branch",
            Self::BranchCheckedOut => "branch_checked_out",
            Self::WorktreeRegistered => "worktree_registered",
            Self::SetupUnfinished => "setup_unfinished",
            Self::AdoptionRefused => "adoption_refused",
            Self::HandoffRefused => "handoff_refused",
            Self::OwnershipUnverified => "ownership_unverified",
            Self::UncommittedChanges => "uncommitted_changes",
            Self::NotReleasable => "not_releasable",
            Self::RemovalIncomplete => "removal_incomplete",
        }
    }
}

/// A `git` invocation that did not give an answer. The command is named by its subcommand
/// only, and the captured text has passed through the redaction of [`crate::Credentials`].
#[derive(Debug, thiserror::Error)]
pub enum GitError {
    /// The `git` program could not be started.
    #[error("git could not be started: {0}")]
    Start(#[source] io::Error),
    /// Its output could not be read.
    #[error("git {command}: reading its output failed: {source}")]
    Io {
        /// The subcommand.
        command: String,
        /// The operating system's answer.
        #[source]
        source: io::Error,
    },
    /// It ran longer than it was allowed to and was killed.
    #[error("git {command} timed out after {seconds}s")]
    Timeout {
        /// The subcommand.
        command: String,
        /// The limit it ran into.
        seconds: u64,
    },
    /// It exited with a status that is a failure for this call.
    #[error("git {command} failed (exit {code}): {stderr}")]
    Failed {
        /// The subcommand.
        command: String,
        /// Its exit status.
        code: i32,
        /// What it wrote on standard error, trimmed and redacted.
        stderr: String,
    },
    /// A signal ended it.
    #[error("git {command} was stopped by a signal")]
    Signal {
        /// The subcommand.
        command: String,
    },
}
