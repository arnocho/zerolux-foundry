//! The checkouts a run works in.
//!
//! One clone per project, one branch and worktree per item carried from stage to stage,
//! throwaway worktrees for the runs that only look, and what the engine reads from a
//! checkout: its baseline, the commit a run leaves, the size of a change, whether a node
//! left the tree as it found it. See `docs/architecture.md` (sections 6, 8 and 11) and this
//! crate's `README.md`.
//!
//! The crate shells out to the `git` binary through one function (the private `git`
//! module) and depends on no other crate of the engine. [`Checkouts`] is the seam the
//! engine programs against; [`SharedWorktrees`] is today's implementation.
//!
//! What is a decision rather than an action is a plain function, so the engine can apply
//! it to its own records: [`path_lock`], [`changed_paths`] and [`guard_violation`],
//! [`held_through_completion`], [`record_sample`].

#![forbid(unsafe_code)]

mod change;
mod checkouts;
mod cleanup;
mod credentials;
mod error;
mod git;
mod guard;
mod handoff;
mod layout;
mod naming;
mod observe;
mod path_lock;
mod project;
mod worktree;

pub use change::ChangeSize;
pub use checkouts::{CheckoutFuture, Checkouts, Delivery, SharedWorktrees};
pub use cleanup::{
    Assess, BranchPr, CommitPrs, DEFAULT_STALE_DAYS, LookupFuture, NoPullRequests, OwnedWorktree,
    PrState, PullRequest, PullRequests, Released, RemoveOptions, Removed, RetainedReason, Sweep,
    SweepCandidate, SweepNote, SweepReason, SweepReport, SweptWorktree, UseHold,
    WorktreeDisposition, WorktreeUse,
};
pub use credentials::{Credentials, GITHUB_TOKEN_ENV, Secret};
pub use error::{Error, GitError, RefusalKind, Result};
pub use guard::{Snapshot, changed_paths, guard_violation};
pub use handoff::{AskingRun, EndedCheckout, EndedRun, Handoff, HandoffState, ResumeCheckout};
pub use layout::{Layout, parse_owner_repo};
pub use naming::{TASK_BRANCH_PREFIX, is_task_branch, run_identifier, task_branch};
pub use observe::{
    ArtifactPointer, CheckoutManifest, CheckoutObservation, CheckoutPath, CheckoutSample,
    EntryContent, IncompleteReason, ManifestContent, ManifestEntry, ManifestRef, NotHeldReason,
    ObjectFormat, Observed, ResultCommit, ReturnsObservation, SampledWorktree, UnavailableReason,
    WorktreeState, end_commit, held_since_start, held_through_completion, record_sample,
    result_commit_from_sample,
};
pub use path_lock::{HolderStatus, PathClaim, STALE_PENDING_MS, path_in_use_error, path_lock};
pub use project::{
    BaseCommit, LandingBranch, Project, RegisterProject, Registration, RemoteBranches,
};
pub use worktree::{Checkout, NewCheckout};

/// Helpers for the unit tests of this crate.
#[cfg(test)]
pub(crate) mod testing {
    use std::path::{Path, PathBuf};

    /// A folder of its own under the system's temporary folder, removed when dropped.
    pub(crate) struct TempDir(PathBuf);

    impl TempDir {
        /// A new, empty folder. Its path has every link resolved, as git reports paths.
        pub(crate) fn new(label: &str) -> Self {
            let path =
                std::env::temp_dir().join(format!("foundry-git-{label}-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(&path).expect("a temporary folder");
            Self(std::fs::canonicalize(&path).expect("the folder just made"))
        }

        /// Where it is.
        pub(crate) fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
}
