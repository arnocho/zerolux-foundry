//! The seam between the engine and the checkouts its runs work in, and today's
//! implementation of it.
//!
//! `docs/architecture.md` section 8 keeps three seams for the credential broker. This is the
//! third: nothing outside [`Checkouts`] may assume where a checkout lives or how the commits
//! a step makes reach the forge. Today every run of a project works in a worktree of one
//! shared clone and the step pushes its own branch ([`SharedWorktrees`]); later the engine
//! owns the repository and a step's commits leave as a bundle. A caller therefore takes the
//! working path from the [`Checkout`] it is given, asks [`Checkouts::delivery`] before it
//! gives a step anything to push with, and never builds a path or a `git` command itself.

use std::collections::HashMap;
use std::fmt;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};

use tokio::sync::OwnedMutexGuard;

use crate::change::ChangeSize;
use crate::cleanup::{
    Assess, OwnedWorktree, Released, RemoveOptions, Removed, Sweep, SweepReport,
    WorktreeDisposition,
};
use crate::credentials::Credentials;
use crate::error::{Error, Result};
use crate::git::Git;
use crate::guard::Snapshot;
use crate::handoff::{EndedCheckout, EndedRun, HandoffState, ResumeCheckout};
use crate::layout::{Layout, resolved};
use crate::observe::CheckoutSample;
use crate::project::{
    BaseCommit, LandingBranch, Project, RegisterProject, Registration, RemoteBranches,
};
use crate::worktree::{Checkout, NewCheckout};

/// What a [`Checkouts`] call returns: a boxed future, so the trait can be used as
/// `dyn Checkouts`.
pub type CheckoutFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// How the commits a step makes in its checkout reach the forge.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Delivery {
    /// The step pushes its branch itself from the worktree, with a token in its environment.
    StepPushes,
    /// The engine takes the step's commits as a bundle and pushes them; the step holds no
    /// token. No implementation gives this yet.
    EngineBundles,
}

/// The checkouts runs work in: project repositories, one branch and worktree per item
/// carried from stage to stage, throwaway checkouts, and what the engine reads from them.
///
/// Every method that can refuse returns [`Error::Refused`] with the sentence to show the
/// operator. The reads at the end never fail: a checkout that cannot be read is reported as
/// such in the value.
pub trait Checkouts: Send + Sync {
    /// How a step's commits reach the forge. The code that builds a step's environment asks
    /// this instead of assuming the step can push.
    fn delivery(&self) -> Delivery;

    /// Validate a landing branch and, only with a start point, create it if absent.
    fn landing<'a>(
        &'a self,
        project: &'a Project,
        branch: &'a str,
        from: Option<&'a str>,
    ) -> CheckoutFuture<'a, Result<Option<LandingBranch>>>;

    /// Register a project from a clone URL or a local path. A URL is cloned under the
    /// workspaces, or found there when it was cloned before; a local path is used in place.
    fn register<'a>(
        &'a self,
        request: RegisterProject<'a>,
    ) -> CheckoutFuture<'a, Result<Registration>>;

    /// Check the current fetch and push locations against the registration without networking.
    fn verify_origin<'a>(&'a self, project: &'a Project) -> CheckoutFuture<'a, Result<()>>;

    /// The branches the project's remote advertises, and its default branch. Asked of the
    /// remote itself: the engine checks a `land_on` branch against it.
    fn remote_branches<'a>(
        &'a self,
        project: &'a Project,
    ) -> CheckoutFuture<'a, Result<RemoteBranches>>;

    /// The project's remote as `owner/name`; `None` when it has no remote, or one that does
    /// not read that way.
    fn remote_repository<'a>(
        &'a self,
        project: &'a Project,
    ) -> CheckoutFuture<'a, Result<Option<String>>>;

    /// Fetch the base branch and read its commit, when a start is prepared. `base` is the
    /// branch the item lands on (`land_on`), when it records one; otherwise the project's
    /// base branch, else the remote's default branch.
    fn fetch_base<'a>(
        &'a self,
        project: &'a Project,
        base: Option<&'a str>,
    ) -> CheckoutFuture<'a, Result<BaseCommit>>;

    /// Create a fresh branch and worktree for a run, or find the one an earlier attempt of
    /// the same start made.
    fn create<'a>(&'a self, request: NewCheckout<'a>) -> CheckoutFuture<'a, Result<Checkout>>;

    /// Whether a recorded hand-off still holds, without changing anything.
    fn handoff_state<'a>(
        &'a self,
        request: ResumeCheckout<'a>,
    ) -> CheckoutFuture<'a, Result<HandoffState>>;

    /// Lay out the checkout a hand-off names for the stage that follows: the worktree the
    /// earlier run left, or its branch checked out again. Refused when the hand-off no
    /// longer holds.
    fn resume<'a>(&'a self, request: ResumeCheckout<'a>) -> CheckoutFuture<'a, Result<Checkout>>;

    /// What a run that just ended leaves for the stage that follows: its branch and the
    /// commit it ended on, or why it leaves nothing.
    fn ended<'a>(&'a self, run: EndedRun<'a>) -> CheckoutFuture<'a, EndedCheckout>;

    /// What should happen to the worktree a completed run created: released, or kept and
    /// why. `None` when the worktree is not that run's to remove.
    fn assess<'a>(&'a self, request: Assess<'a>)
    -> CheckoutFuture<'a, Option<WorktreeDisposition>>;

    /// Remove the worktree a completed run created, after checking again that it holds no
    /// work. Its branch goes too when it never left the commit it was cut from.
    fn release<'a>(&'a self, worktree: OwnedWorktree<'a>) -> CheckoutFuture<'a, Result<Released>>;

    /// Remove the worktree of an abandoned run or an ended item, discarding what is not
    /// committed. A branch with commits of its own is kept.
    fn reclaim<'a>(&'a self, worktree: OwnedWorktree<'a>) -> CheckoutFuture<'a, Result<Released>>;

    /// Remove a worktree on the operator's or the sweep's word, without the release lock.
    fn remove<'a>(
        &'a self,
        worktree: OwnedWorktree<'a>,
        options: RemoveOptions,
    ) -> CheckoutFuture<'a, Result<Removed>>;

    /// One cleanup pass over a project's worktrees: those whose folder is gone, whose
    /// branch is merged, or that nothing touched for a long time.
    fn sweep<'a>(&'a self, sweep: Sweep<'a>) -> CheckoutFuture<'a, SweepReport>;

    /// Sample a checkout: its commit, its tree, and whether the working tree equals it.
    fn sample<'a>(&'a self, path: &'a Path) -> CheckoutFuture<'a, CheckoutSample>;

    /// A fingerprint of every move `HEAD` made in a checkout; `None` when the moves cannot
    /// be seen.
    fn mark<'a>(&'a self, path: &'a Path) -> CheckoutFuture<'a, Option<String>>;

    /// The size of the change between `base` and `commit`; `None`, never zeros, when it
    /// cannot be measured.
    fn change_size<'a>(
        &'a self,
        path: &'a Path,
        base: &'a str,
        commit: &'a str,
    ) -> CheckoutFuture<'a, Option<ChangeSize>>;

    /// What differs from the commit in a working tree, outside the `exclude` folders, for
    /// the `mutates_checkout: false` guard; `None` when it cannot be read.
    fn snapshot<'a>(
        &'a self,
        path: &'a Path,
        exclude: &'a [PathBuf],
    ) -> CheckoutFuture<'a, Option<Snapshot>>;
}

/// Today's checkouts: one clone per project under the workspaces folder, one worktree of
/// that clone per branch, and steps that push their own branch.
pub struct SharedWorktrees {
    pub(crate) git: Git,
    pub(crate) layout: Layout,
    pub(crate) credentials: Vec<Credentials>,
    /// One lock per repository, so two starts never add, remove or fetch in the same clone
    /// at once. Git's own locks would make one of them fail instead of wait.
    locks: Mutex<HashMap<PathBuf, Arc<tokio::sync::Mutex<()>>>>,
}

impl fmt::Debug for SharedWorktrees {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SharedWorktrees")
            .field("workspaces", &self.layout.workspaces())
            .field("credentials", &self.credentials)
            .finish()
    }
}

impl SharedWorktrees {
    /// Checkouts under `workspaces` (`$FOUNDRY_HOME/workspaces`), which is created when
    /// missing. No credentials: add them with [`SharedWorktrees::with_credentials`].
    pub fn open(workspaces: impl AsRef<Path>) -> Result<Self> {
        let workspaces = workspaces.as_ref();
        std::fs::create_dir_all(workspaces).map_err(|source| {
            Error::io(format!("Cannot create {}", workspaces.display()), source)
        })?;
        // Git reports real paths; resolving the root once keeps every comparison exact.
        let workspaces = std::fs::canonicalize(workspaces).map_err(|source| {
            Error::io(format!("Cannot resolve {}", workspaces.display()), source)
        })?;
        Ok(Self {
            git: Git::new(),
            layout: Layout::new(workspaces),
            credentials: Vec::new(),
            locks: Mutex::new(HashMap::new()),
        })
    }

    /// Offer these credentials to `git` when it talks to a remote of their origin. The
    /// engine builds them from its own environment ([`Credentials::github_from_env`]); they
    /// reach `git` through the environment of its process only.
    pub fn with_credentials(mut self, credentials: impl IntoIterator<Item = Credentials>) -> Self {
        self.credentials.extend(credentials);
        self
    }

    /// Where clones and worktrees are kept.
    pub fn layout(&self) -> &Layout {
        &self.layout
    }

    /// Wait for the repository at `repo` to be free of this engine's other writes. Not
    /// reentrant: a function that holds it calls only functions that do not take it.
    pub(crate) async fn hold(&self, repo: &Path) -> OwnedMutexGuard<()> {
        let lock = {
            let mut locks = self.locks.lock().unwrap_or_else(PoisonError::into_inner);
            Arc::clone(locks.entry(resolved(repo)).or_default())
        };
        lock.lock_owned().await
    }
}

impl Checkouts for SharedWorktrees {
    fn delivery(&self) -> Delivery {
        Delivery::StepPushes
    }

    fn landing<'a>(
        &'a self,
        project: &'a Project,
        branch: &'a str,
        from: Option<&'a str>,
    ) -> CheckoutFuture<'a, Result<Option<LandingBranch>>> {
        Box::pin(self.landing_branch(project, branch, from))
    }

    fn register<'a>(
        &'a self,
        request: RegisterProject<'a>,
    ) -> CheckoutFuture<'a, Result<Registration>> {
        Box::pin(self.register_project(request))
    }

    fn verify_origin<'a>(&'a self, project: &'a Project) -> CheckoutFuture<'a, Result<()>> {
        Box::pin(self.verify_registered_origin(project))
    }

    fn remote_branches<'a>(
        &'a self,
        project: &'a Project,
    ) -> CheckoutFuture<'a, Result<RemoteBranches>> {
        Box::pin(self.list_remote_branches(project))
    }

    fn remote_repository<'a>(
        &'a self,
        project: &'a Project,
    ) -> CheckoutFuture<'a, Result<Option<String>>> {
        Box::pin(self.read_remote_repository(project))
    }

    fn fetch_base<'a>(
        &'a self,
        project: &'a Project,
        base: Option<&'a str>,
    ) -> CheckoutFuture<'a, Result<BaseCommit>> {
        Box::pin(self.fetch_base_commit(project, base))
    }

    fn create<'a>(&'a self, request: NewCheckout<'a>) -> CheckoutFuture<'a, Result<Checkout>> {
        Box::pin(self.create_checkout(request))
    }

    fn handoff_state<'a>(
        &'a self,
        request: ResumeCheckout<'a>,
    ) -> CheckoutFuture<'a, Result<HandoffState>> {
        Box::pin(self.check_handoff(request))
    }

    fn resume<'a>(&'a self, request: ResumeCheckout<'a>) -> CheckoutFuture<'a, Result<Checkout>> {
        Box::pin(self.resume_checkout(request))
    }

    fn ended<'a>(&'a self, run: EndedRun<'a>) -> CheckoutFuture<'a, EndedCheckout> {
        Box::pin(self.ended_checkout(run))
    }

    fn assess<'a>(
        &'a self,
        request: Assess<'a>,
    ) -> CheckoutFuture<'a, Option<WorktreeDisposition>> {
        Box::pin(self.assess_worktree(request))
    }

    fn release<'a>(&'a self, worktree: OwnedWorktree<'a>) -> CheckoutFuture<'a, Result<Released>> {
        Box::pin(self.release_worktree(worktree))
    }

    fn reclaim<'a>(&'a self, worktree: OwnedWorktree<'a>) -> CheckoutFuture<'a, Result<Released>> {
        Box::pin(self.reclaim_worktree(worktree))
    }

    fn remove<'a>(
        &'a self,
        worktree: OwnedWorktree<'a>,
        options: RemoveOptions,
    ) -> CheckoutFuture<'a, Result<Removed>> {
        Box::pin(self.remove_worktree(worktree, options))
    }

    fn sweep<'a>(&'a self, sweep: Sweep<'a>) -> CheckoutFuture<'a, SweepReport> {
        Box::pin(self.sweep_worktrees(sweep))
    }

    fn sample<'a>(&'a self, path: &'a Path) -> CheckoutFuture<'a, CheckoutSample> {
        Box::pin(self.sample_checkout(path))
    }

    fn mark<'a>(&'a self, path: &'a Path) -> CheckoutFuture<'a, Option<String>> {
        Box::pin(self.checkout_mark(path))
    }

    fn change_size<'a>(
        &'a self,
        path: &'a Path,
        base: &'a str,
        commit: &'a str,
    ) -> CheckoutFuture<'a, Option<ChangeSize>> {
        Box::pin(self.measure_change(path, base, commit))
    }

    fn snapshot<'a>(
        &'a self,
        path: &'a Path,
        exclude: &'a [PathBuf],
    ) -> CheckoutFuture<'a, Option<Snapshot>> {
        Box::pin(self.snapshot_checkout(path, exclude))
    }
}
