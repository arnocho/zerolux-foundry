use std::future::Future;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::pin::Pin;

use serde::{Deserialize, Serialize};

use crate::change::is_object_id;
use crate::checkouts::SharedWorktrees;
use crate::error::{Error, GitError, RefusalKind, Result};
use crate::git::{NETWORK, OPERATION, READ};
use crate::project::{Project, RemoteChoice};
use crate::worktree::{Checkout, RELEASE_LOCK_REASON, worktree_exists};

/// Days without a commit, and since its creation, after which the reference's sweep takes a
/// worktree for abandoned.
pub const DEFAULT_STALE_DAYS: u32 = 14;

const DAY_MS: i64 = 24 * 60 * 60 * 1000;
const HAS_UNCOMMITTED: &str = "has uncommitted changes";
const REMOVAL_INCOMPLETE: &str = "filesystem removal incomplete; the worktree is still recorded";
const NO_MERGE_REMOTE: &str = "repository has no origin remote, so merges cannot be judged";

/// What happens to the worktree a run created once the run is over, as stored on the run
/// (`worktree_disposition`): `{ "disposition": "release" }` or
/// `{ "disposition": "retained", "reason": ..., "detail": ... }`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "disposition", rename_all = "snake_case")]
pub enum WorktreeDisposition {
    /// The worktree holds no work and is removed.
    Release,
    /// The worktree stays.
    Retained {
        /// Why.
        reason: RetainedReason,
        /// What an operator needs to act on it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        detail: Option<String>,
    },
}

/// Why a worktree stays after its run. The engine sets `resumable` and `cancelled` itself
/// for runs that did not complete; this crate gives the others.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RetainedReason {
    /// The run failed and can be resumed in it.
    Resumable,
    /// The run was cancelled.
    Cancelled,
    /// The reference's reason for a chat surface that keeps its workspace; never given here.
    WorkspaceRetained,
    /// Another run, or the stage this run's end started, uses it.
    InUse,
    /// It holds changes no commit keeps.
    UncommittedChanges,
    /// It holds commits no remote has.
    UnpushedCommits,
    /// The reference's reason for a branch published elsewhere; never given here.
    PublishedBranch,
    /// It could not be checked.
    CheckFailed,
}

impl RetainedReason {
    /// The reason as it is stored.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Resumable => "resumable",
            Self::Cancelled => "cancelled",
            Self::WorkspaceRetained => "workspace_retained",
            Self::InUse => "in_use",
            Self::UncommittedChanges => "uncommitted_changes",
            Self::UnpushedCommits => "unpushed_commits",
            Self::PublishedBranch => "published_branch",
            Self::CheckFailed => "check_failed",
        }
    }
}

/// A worktree the engine recorded when it was created, presented again to remove it.
#[derive(Debug, Clone, Copy)]
pub struct OwnedWorktree<'a> {
    /// The project it belongs to.
    pub project: &'a Project,
    /// Where it is.
    pub path: &'a Path,
    /// The branch recorded for it.
    pub branch: &'a str,
    /// The creation id recorded when it was made: the proof a removal asks for. Without it
    /// nothing on disk is removed.
    pub creation_id: Option<&'a str>,
    /// Its creation also created the branch.
    pub branch_created: bool,
    /// The branch name was generated for the run that created it.
    pub generated: bool,
    /// The commit the branch was cut from, when its creation cut it.
    pub cut_from: Option<&'a str>,
}

impl<'a> OwnedWorktree<'a> {
    /// The worktree a [`crate::Checkouts::create`] or [`crate::Checkouts::resume`] call
    /// returned, for the run that received it.
    pub fn of(project: &'a Project, checkout: &'a Checkout) -> Self {
        Self {
            project,
            path: &checkout.path,
            branch: &checkout.branch,
            creation_id: checkout.creation_id.as_deref(),
            branch_created: checkout.branch_created,
            generated: checkout.generated,
            cut_from: checkout.cut_from.as_deref(),
        }
    }
}

/// The assessment of the worktree a completed run created.
#[derive(Debug, Clone, Copy)]
pub struct Assess<'a> {
    /// The worktree, as recorded for the run that created it.
    pub worktree: OwnedWorktree<'a>,
    /// Who else still uses it, when someone does: another run (`run <id> (<status>)`) or
    /// the stage this run's end started. The worktree is then kept, whatever it holds.
    pub in_use: Option<&'a str>,
}

/// A worktree that was released or reclaimed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Released {
    /// Where it was.
    pub path: PathBuf,
    /// Its branch.
    pub branch: String,
    /// This call removed it; `false` when it was already gone and nothing tracked it.
    pub worktree_removed: bool,
    /// The branch never left the commit it was cut from and went with the worktree.
    pub branch_deleted: bool,
    /// What went wrong without undoing the removal.
    pub warnings: Vec<String>,
}

/// How a worktree is removed outside a run's own release.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RemoveOptions {
    /// Remove it even when it holds changes no commit keeps.
    pub force: bool,
    /// Delete its local branch even when the worktree's creation did not create it. The
    /// sweep asks for this once the branch is proven merged.
    pub delete_branch: bool,
}

/// What a removal did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Removed {
    /// Git no longer tracks the worktree.
    pub worktree_removed: bool,
    /// The local branch was deleted; `None` when deleting it was not attempted.
    pub branch_deleted: Option<bool>,
    /// Why nothing, or not everything, was removed.
    pub skipped: Option<String>,
    /// What went wrong without stopping the removal.
    pub warnings: Vec<String>,
}

/// One cleanup pass over the worktrees recorded for a project.
#[derive(Clone, Copy)]
pub struct Sweep<'a> {
    /// The project.
    pub project: &'a Project,
    /// Every worktree recorded for it and not yet recorded as removed.
    pub worktrees: &'a [SweepCandidate<'a>],
    /// Where pull requests are looked up.
    pub pull_requests: &'a dyn PullRequests,
    /// The stale window ([`DEFAULT_STALE_DAYS`] in the reference).
    pub stale_days: u32,
    /// Also take a pull request closed without a merge as the end of its branch. The
    /// periodic sweep does not; an operator may ask for it.
    pub include_closed: bool,
    /// The current instant, in milliseconds since the Unix epoch.
    pub now_ms: i64,
}

/// A worktree the sweep looks at.
#[derive(Debug, Clone, Copy)]
pub struct SweepCandidate<'a> {
    /// The engine's name for it, used in the report.
    pub id: &'a str,
    /// Where it is, or was.
    pub path: &'a Path,
    /// Its branch.
    pub branch: &'a str,
    /// The creation id recorded when it was made.
    pub creation_id: Option<&'a str>,
    /// Its creation also created the branch.
    pub branch_created: bool,
    /// When it was created, in milliseconds since the Unix epoch.
    pub created_at_ms: i64,
    /// Who still uses it.
    pub in_use: Option<WorktreeUse<'a>>,
}

/// Something that still uses a worktree.
#[derive(Debug, Clone, Copy)]
pub struct WorktreeUse<'a> {
    /// What to show for it, such as `run 1a2b3c4d is running`.
    pub display: &'a str,
    /// How long the use lasts.
    pub hold: UseHold<'a>,
}

/// How long a use keeps a worktree from the sweep.
#[derive(Debug, Clone, Copy)]
pub enum UseHold<'a> {
    /// A run that is running, waiting to run or paused, or a start that was handed the
    /// checkout and has not begun: the sweep never removes the worktree.
    Live,
    /// A failed run that can still be resumed. It keeps the worktree until its work is
    /// merged, or until the run has done nothing for longer than the stale window.
    FailedRun {
        /// The run.
        run_id: &'a str,
        /// When it last did something, in milliseconds since the Unix epoch.
        last_activity_ms: Option<i64>,
    },
}

/// What a sweep did.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct SweepReport {
    /// The worktrees it removed. The engine records them as removed.
    pub removed: Vec<SweptWorktree>,
    /// The worktrees it kept for a reason worth showing.
    pub skipped: Vec<SweepNote>,
    /// The worktrees it could not judge or remove; they are looked at again next time.
    pub errors: Vec<SweepNote>,
    /// What went wrong beside a removal that happened.
    pub warnings: Vec<SweepNote>,
}

/// A worktree the sweep removed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SweptWorktree {
    /// The candidate's id.
    pub id: String,
    /// Why it was removed.
    pub reason: SweepReason,
    /// The local branch was deleted; `None` when deleting it was not attempted.
    pub branch_deleted: Option<bool>,
    /// The failed run that no longer holds it.
    pub released_run: Option<String>,
}

/// A line of a sweep report about one worktree.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SweepNote {
    /// The candidate's id.
    pub id: String,
    /// The reason, the error or the warning.
    pub text: String,
}

/// Why the sweep removed a worktree.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SweepReason {
    /// Its folder was gone.
    PathMissing,
    /// Its branch is merged, or its pull request is.
    Merged,
    /// Nothing touched it for longer than the stale window.
    Stale,
}

impl SweepReason {
    /// The reason in the reference's words.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::PathMissing => "path missing",
            Self::Merged => "merged",
            Self::Stale => "stale",
        }
    }
}

/// What a pull-request lookup returns: a boxed future, so [`PullRequests`] can be used as
/// `dyn PullRequests`.
pub type LookupFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Where the sweep looks pull requests up. The engine implements it with the forge; this
/// crate never talks to one.
pub trait PullRequests: Send + Sync {
    /// The most recent pull request whose head is `branch`.
    fn by_branch<'a>(&'a self, project: &'a Project, branch: &'a str)
    -> LookupFuture<'a, BranchPr>;

    /// The pull requests that contain `commit`.
    fn by_commit<'a>(
        &'a self,
        project: &'a Project,
        commit: &'a str,
    ) -> LookupFuture<'a, CommitPrs>;
}

/// A pull request as the sweep needs it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PullRequest {
    /// Where it stands.
    pub state: PrState,
    /// Its head commit. A branch name is no identity (names are reused), so the sweep
    /// checks the local work against this commit before it deletes anything.
    pub head_sha: String,
}

/// Where a pull request stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PrState {
    /// Open.
    Open,
    /// Closed without a merge.
    Closed,
    /// Merged.
    Merged,
}

/// The pull request of a branch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BranchPr {
    /// The branch has none, or the project has no forge.
    None,
    /// The forge could not be asked. Never read as "no pull request".
    Unavailable,
    /// The most recent one.
    Found(PullRequest),
}

/// The pull requests that contain a commit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommitPrs {
    /// The forge could not be asked.
    Unavailable,
    /// The forge does not know the commit: it was never pushed.
    UnknownCommit,
    /// No pull request contains it.
    None,
    /// These do.
    Found(Vec<PullRequest>),
}

/// A project without a forge: no branch has a pull request, so only git itself can prove a
/// merge.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoPullRequests;

impl PullRequests for NoPullRequests {
    fn by_branch<'a>(
        &'a self,
        _project: &'a Project,
        _branch: &'a str,
    ) -> LookupFuture<'a, BranchPr> {
        Box::pin(async { BranchPr::None })
    }

    fn by_commit<'a>(
        &'a self,
        _project: &'a Project,
        _commit: &'a str,
    ) -> LookupFuture<'a, CommitPrs> {
        Box::pin(async { CommitPrs::None })
    }
}

/// Whether a branch may go, as git and the forge show it (`MergeVerdict`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MergeVerdict {
    Merged,
    PrClosed,
    OpenPr,
    Unmerged,
    Unjudgeable,
    PrUnavailable,
    UnknownCommit,
}

impl MergeVerdict {
    /// The reason a kept worktree is worth reporting; `None` for ordinary unmerged work,
    /// which goes on to the stale check (`skipReasonFor`).
    fn skip_reason(self) -> Option<&'static str> {
        match self {
            Self::OpenPr => Some("PR is open (active review)"),
            Self::Unjudgeable => {
                Some("branch ref is gone and no PR was found \u{2014} merge state unverifiable")
            }
            Self::UnknownCommit => Some(
                "no pull request covers all local work \u{2014} a local commit was not found in the configured repository",
            ),
            Self::PrUnavailable => Some("PR state lookup failed \u{2014} merge state unverifiable"),
            Self::Merged | Self::PrClosed | Self::Unmerged => None,
        }
    }
}

/// Which local tips of a branch still exist; a removal deletes every one of them.
#[derive(Debug, Clone, Copy)]
struct Tips {
    ref_exists: bool,
    has_worktree: bool,
}

/// What settled a worktree's fate in the sweep.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Settlement {
    Merged,
    Stale,
}

enum RemovalCheck {
    Blocked(String),
    Free { released_run: Option<String> },
}

#[derive(Debug, PartialEq, Eq)]
enum BranchDeletion {
    Deleted,
    Moved,
    CheckedOut,
}

/// Why one worktree of a sweep could not be judged or removed. It becomes a line of the
/// report, never a failure of the sweep.
struct Failure(String);

impl From<Error> for Failure {
    fn from(error: Error) -> Self {
        Self(error.to_string())
    }
}

impl From<GitError> for Failure {
    fn from(error: GitError) -> Self {
        Self(error.to_string())
    }
}

/// What one sweep resolves once for all its worktrees.
#[derive(Default)]
struct SweepState {
    /// The remote base branch merges are judged against, or why it cannot be read.
    main: Option<std::result::Result<String, String>>,
}

impl SharedWorktrees {
    /// What should happen to the worktree a completed run created. `None` when the run
    /// holds no proof that it created the worktree, or when the worktree is on a branch the
    /// run was given rather than one generated for it: only the latter is the run's to
    /// remove. A check that fails is a retention, never an error.
    pub(crate) async fn assess_worktree(&self, request: Assess<'_>) -> Option<WorktreeDisposition> {
        let worktree = request.worktree;
        if worktree.creation_id.is_none() || !worktree.generated {
            return None;
        }
        if let Some(user) = request.in_use {
            return Some(WorktreeDisposition::Retained {
                reason: RetainedReason::InUse,
                detail: Some(user.to_owned()),
            });
        }
        let judged = async {
            let repo = self.checkout_of(worktree.project)?;
            let live_tips = self.live_remote_tips(repo, &worktree).await?;
            self.judge_local(repo, &worktree, &live_tips).await
        };
        Some(match judged.await {
            Ok(disposition) => disposition,
            Err(error) => {
                tracing::warn!(path = %worktree.path.display(), %error, "worktree assessment failed");
                WorktreeDisposition::Retained {
                    reason: RetainedReason::CheckFailed,
                    detail: Some(error.to_string()),
                }
            }
        })
    }

    /// The part of the judgment that needs no network (`judgeLocalCompletedWorktree`).
    async fn judge_local(
        &self,
        repo: &Path,
        worktree: &OwnedWorktree<'_>,
        live_tips: &[String],
    ) -> Result<WorktreeDisposition> {
        if worktree_exists(worktree.path) && self.has_uncommitted_changes(worktree.path).await? {
            return Ok(WorktreeDisposition::Retained {
                reason: RetainedReason::UncommittedChanges,
                detail: None,
            });
        }
        let commits = self
            .count_unpushed(repo, worktree.path, worktree.branch, live_tips)
            .await?;
        if commits > 0 {
            return Ok(WorktreeDisposition::Retained {
                reason: RetainedReason::UnpushedCommits,
                detail: Some(format!("{commits} commit(s) on no remote")),
            });
        }
        Ok(WorktreeDisposition::Release)
    }

    /// How many commits of the worktree's `HEAD` and of its branch are on no remote, by the
    /// tracking refs and, when given, by the tips the remote has right now: a push no
    /// tracking ref recorded still counts as pushed (`countUnpushedCommits`).
    async fn count_unpushed(
        &self,
        repo: &Path,
        path: &Path,
        branch: &str,
        live_tips: &[String],
    ) -> Result<u64> {
        let mut revs = Vec::new();
        let dir = if worktree_exists(path) {
            revs.push("HEAD".to_owned());
            path
        } else {
            repo
        };
        if self.branch_tip(repo, branch).await?.is_some() {
            revs.push(format!("refs/heads/{branch}"));
        }
        if revs.is_empty() {
            return Ok(0);
        }
        let tracked = self.git.cmd(["rev-list", "--count"]).dir(dir).timeout(READ);
        let tracked = revs
            .iter()
            .fold(tracked, |command, rev| command.arg(rev))
            .arg("--not")
            .arg("--remotes")
            .text()
            .await?;
        let tracked = parse_count(&tracked)?;
        if tracked == 0 || live_tips.is_empty() {
            return Ok(tracked);
        }
        // A tip this clone does not have covers nothing: `--ignore-missing` skips it.
        let mut input = revs.join("\n");
        input.push_str("\n--not\n--remotes\n");
        input.push_str(&live_tips.join("\n"));
        let counted = self
            .git
            .cmd(["rev-list", "--count", "--ignore-missing", "--stdin"])
            .dir(dir)
            .timeout(READ)
            .input(input.into_bytes())
            .text()
            .await?;
        parse_count(&counted)
    }

    /// The branch tips the remote has right now, read only when the tracking refs miss
    /// commits. This talks to the network, so it never runs while a worktree is locked
    /// (`readLiveRemoteTips`).
    async fn live_remote_tips(
        &self,
        repo: &Path,
        worktree: &OwnedWorktree<'_>,
    ) -> Result<Vec<String>> {
        if self
            .count_unpushed(repo, worktree.path, worktree.branch, &[])
            .await?
            == 0
        {
            return Ok(Vec::new());
        }
        // A repository with no remote, or several and none chosen, has no tips to read:
        // its commits stay counted and the worktree is kept for them.
        let RemoteChoice::Named(remote) = self.remote_choice(repo).await? else {
            return Ok(Vec::new());
        };
        let listed = self
            .git
            .cmd([
                "ls-remote",
                "--quiet",
                "--",
                remote.as_str(),
                "refs/heads/*",
            ])
            .dir(repo)
            .auth(self.auth_for(repo, &remote).await)
            .timeout(NETWORK)
            .text()
            .await?;
        Ok(listed
            .lines()
            .filter_map(|line| line.split('\t').next())
            .filter(|tip| is_object_id(tip))
            .map(str::to_owned)
            .collect())
    }

    /// Remove the worktree a completed run created, after judging once more, under the
    /// release lock, that it holds no work (`releaseCompletedRunWorktree`).
    pub(crate) async fn release_worktree(&self, worktree: OwnedWorktree<'_>) -> Result<Released> {
        self.reclaim_owned(worktree, true).await
    }

    /// Remove the worktree of an abandoned run or an ended item, discarding uncommitted
    /// work. Committed work stays reachable: a branch with commits of its own is kept
    /// (`reclaimRunWorktree`).
    pub(crate) async fn reclaim_worktree(&self, worktree: OwnedWorktree<'_>) -> Result<Released> {
        self.reclaim_owned(worktree, false).await
    }

    async fn reclaim_owned(
        &self,
        worktree: OwnedWorktree<'_>,
        completed: bool,
    ) -> Result<Released> {
        let repo = self.checkout_of(worktree.project)?;
        let path = worktree.path;
        let Some(creation_id) = worktree.creation_id else {
            return Err(Error::refused(
                RefusalKind::OwnershipUnverified,
                format!(
                    "Retained checkout {}: no valid proof the engine created it. Inspect it and remove it by hand if appropriate.",
                    path.display()
                ),
            ));
        };
        let done = |worktree_removed, branch_deleted, warnings| Released {
            path: path.to_path_buf(),
            branch: worktree.branch.to_owned(),
            worktree_removed,
            branch_deleted,
            warnings,
        };
        if std::fs::symlink_metadata(path).is_err() {
            if self.registration_at(repo, path).await?.is_some() {
                return Err(Error::refused(
                    RefusalKind::NotReleasable,
                    "checkout is absent but still registered with Git",
                ));
            }
            return Ok(done(false, false, Vec::new()));
        }
        // The remote's tips are read before the lock; the local checks run again under it,
        // against those tips.
        let live_tips = if completed {
            Some(self.live_remote_tips(repo, &worktree).await?)
        } else {
            None
        };
        self.verify_creation(repo, path, creation_id).await?;
        let _held = self.hold(repo).await;
        // `lock` fails on a worktree that is already locked, so an operator's lock or an
        // unfinished setup refuses the release; and a start refuses to adopt a worktree
        // under this lock, so no run can pick it up while it is being judged.
        self.git
            .cmd(["worktree", "lock", "--reason", RELEASE_LOCK_REASON])
            .arg(path)
            .dir(repo)
            .timeout(OPERATION)
            .writes()
            .ok()
            .await?;
        if let Some(live_tips) = &live_tips {
            let refusal = match self.judge_local(repo, &worktree, live_tips).await {
                Ok(WorktreeDisposition::Release) => None,
                Ok(WorktreeDisposition::Retained { reason, .. }) => Some(format!(
                    "worktree is no longer releasable: {}",
                    reason.as_str()
                )),
                Err(error) => Some(error.to_string()),
            };
            if let Some(mut message) = refusal {
                if let Err(error) = self.unlock_worktree(repo, path).await {
                    message.push_str(&format!(
                        "; the release lock on {} could not be removed: {error}",
                        path.display()
                    ));
                }
                return Err(Error::refused(RefusalKind::NotReleasable, message));
            }
        }
        // Forced: uncommitted work and initialized submodules go, and the second `--force`
        // passes the lock taken above.
        let removed = self
            .git
            .cmd(["worktree", "remove", "--force", "--force", "--"])
            .arg(path)
            .dir(repo)
            .timeout(OPERATION)
            .writes()
            .ok()
            .await;
        if let Err(error) = removed {
            self.finish_failed_release(repo, path, error).await?;
        }
        if path.is_dir() {
            return Err(Error::refused(
                RefusalKind::RemovalIncomplete,
                format!(
                    "filesystem removal incomplete: {} is still there",
                    path.display()
                ),
            ));
        }
        let mut warnings = Vec::new();
        let mut branch_deleted = false;
        // The branch goes only when the engine generated it, this creation made it, and the
        // commit it was cut from is on record: a kept branch costs one `git branch -d`, a
        // deleted one may cost work (`unusedBranch`).
        if worktree.generated
            && worktree.branch_created
            && let Some(cut_from) = worktree.cut_from
        {
            match self.delete_branch_at(repo, worktree.branch, cut_from).await {
                Ok(outcome) => branch_deleted = outcome == BranchDeletion::Deleted,
                // The worktree is gone already: a failed delete is a warning.
                Err(error) => warnings.push(format!("Kept branch {}: {error}", worktree.branch)),
            }
        }
        Ok(done(true, branch_deleted, warnings))
    }

    /// Prove the checkout at `path` is the one the engine created: a worktree of this
    /// repository that still carries the creation id (`verifyCreation`).
    async fn verify_creation(&self, repo: &Path, path: &Path, creation_id: &str) -> Result<()> {
        let problem = match self.same_repository(repo, path).await {
            Err(error) => error.to_string(),
            Ok(false) => "it is not a worktree of the expected repository".to_owned(),
            Ok(true) => match self.read_marker(path).await {
                Some(marker) if marker == creation_id => return Ok(()),
                _ => "Worktree creation identity changed".to_owned(),
            },
        };
        Err(Error::refused(
            RefusalKind::OwnershipUnverified,
            format!(
                "Cannot verify worktree ownership at {}: {problem}",
                path.display()
            ),
        ))
    }

    async fn unlock_worktree(&self, repo: &Path, path: &Path) -> std::result::Result<(), GitError> {
        self.git
            .cmd(["worktree", "unlock"])
            .arg(path)
            .dir(repo)
            .writes()
            .ok()
            .await
            .map(|_| ())
    }

    /// Recover from a guarded removal that failed (`finishFailedRelease`). Still registered:
    /// drop the release lock so a retry can take it, and report the failure. No longer
    /// registered: git dropped its record before it failed to delete every file (a
    /// read-only folder does this); the folder was proven the engine's under the lock just
    /// before, so the deletion is finished here.
    async fn finish_failed_release(
        &self,
        repo: &Path,
        path: &Path,
        failure: GitError,
    ) -> Result<()> {
        let incomplete =
            |message: String| Err(Error::refused(RefusalKind::RemovalIncomplete, message));
        let registered = match self.registration_at(repo, path).await {
            Ok(registration) => registration.is_some(),
            Err(check) => {
                let mut message = format!(
                    "Could not check whether Git still tracks {} after its removal failed: {check}",
                    path.display()
                );
                if let Err(error) = self.unlock_worktree(repo, path).await {
                    message.push_str(&format!("; the release lock could not be removed: {error}"));
                }
                return incomplete(message);
            }
        };
        if registered {
            let mut message = failure.to_string();
            if let Err(error) = self.unlock_worktree(repo, path).await {
                message.push_str(&format!(
                    "; the release lock on {} could not be removed: {error}",
                    path.display()
                ));
            }
            return incomplete(message);
        }
        if !self.layout.manages(path) {
            return incomplete(format!(
                "Git no longer tracks the worktree at {} but its folder is still there ({failure}); it is outside the workspaces, so delete it by hand.",
                path.display()
            ));
        }
        match make_tree_writable(path).and_then(|()| std::fs::remove_dir_all(path)) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => incomplete(format!(
                "Git no longer tracks the worktree at {} but its folder could not be deleted ({error}); delete it by hand.",
                path.display()
            )),
        }
    }

    /// Delete a local branch only while its tip is exactly `expected`: `update-ref -d <ref>
    /// <old>` makes git itself refuse when the branch moved, so a commit that lands between
    /// the read and the delete is never lost. `update-ref` would delete a checked-out
    /// branch, so that is refused first (`deleteBranchAt`).
    async fn delete_branch_at(
        &self,
        repo: &Path,
        branch: &str,
        expected: &str,
    ) -> Result<BranchDeletion> {
        let checked_out = self
            .list_worktrees(repo)
            .await?
            .iter()
            .any(|registered| registered.branch.as_deref() == Some(branch));
        if checked_out {
            return Ok(BranchDeletion::CheckedOut);
        }
        match self.branch_tip(repo, branch).await? {
            None => return Ok(BranchDeletion::Deleted),
            Some(tip) if tip != expected => return Ok(BranchDeletion::Moved),
            Some(_) => {}
        }
        let deleted = self
            .git
            .cmd(["update-ref", "-d"])
            .arg(format!("refs/heads/{branch}"))
            .arg(expected)
            .dir(repo)
            .writes()
            .run()
            .await?;
        if deleted.ok() {
            return Ok(BranchDeletion::Deleted);
        }
        match self.branch_tip(repo, branch).await? {
            None => Ok(BranchDeletion::Deleted),
            Some(tip) if tip != expected => Ok(BranchDeletion::Moved),
            Some(_) => Err(deleted.failure("update-ref").into()),
        }
    }

    /// Remove a worktree outside a run's own release: the sweep's removal, and an
    /// operator's (`removeEnvironment` and the unguarded `destroyWorktree`). A worktree
    /// that is still on disk must be proven the engine's; one with uncommitted changes is
    /// left unless forced.
    pub(crate) async fn remove_worktree(
        &self,
        worktree: OwnedWorktree<'_>,
        options: RemoveOptions,
    ) -> Result<Removed> {
        let repo = self.checkout_of(worktree.project)?;
        let path = worktree.path;
        if worktree_exists(path) && !options.force && self.has_uncommitted_changes(path).await? {
            return Ok(Removed {
                worktree_removed: false,
                branch_deleted: Some(false),
                skipped: Some(HAS_UNCOMMITTED.to_owned()),
                warnings: Vec::new(),
            });
        }
        let present = std::fs::symlink_metadata(path).is_ok();
        if present {
            let unverified = |why: &str| {
                Error::refused(
                    RefusalKind::OwnershipUnverified,
                    format!(
                        "Cannot verify worktree ownership at {}: {why}",
                        path.display()
                    ),
                )
            };
            let Some(creation_id) = worktree.creation_id else {
                return Err(unverified(
                    "the creation proof is required; retained for operator inspection",
                ));
            };
            self.verify_creation(repo, path, creation_id).await?;
            if self.registration_at(repo, path).await?.is_none() {
                return Err(unverified("not registered with the expected repository"));
            }
        }
        let _held = self.hold(repo).await;
        let mut warnings = Vec::new();
        let mut worktree_removed = true;
        let mut directory_clean = true;
        if present {
            if !options.force && self.has_uncommitted_changes(path).await? {
                return Err(Error::refused(
                    RefusalKind::UncommittedChanges,
                    format!(
                        "Cannot remove the worktree at {}: it has uncommitted changes.",
                        path.display()
                    ),
                ));
            }
            let mut command = self.git.cmd(["worktree", "remove"]);
            if options.force {
                command = command.arg("--force");
            }
            command
                .arg("--")
                .arg(path)
                .dir(repo)
                .timeout(OPERATION)
                .writes()
                .ok()
                .await?;
            directory_clean = std::fs::symlink_metadata(path).is_err();
            if !directory_clean {
                warnings.push(format!(
                    "Retained directory at {}: Git removal left a path on disk; inspect it before removing it manually",
                    path.display()
                ));
            }
        }
        // Git may still hold a record for a worktree whose folder was deleted by hand.
        let _ = self
            .git
            .cmd(["worktree", "prune"])
            .dir(repo)
            .timeout(15)
            .writes()
            .run()
            .await;
        // A list that fails is no evidence of removal.
        match self.registration_at(repo, path).await {
            Ok(None) => {}
            Ok(Some(_)) => {
                worktree_removed = false;
                warnings.push(format!(
                    "Worktree at {} was reported removed but is still registered in git",
                    path.display()
                ));
            }
            Err(error) => {
                worktree_removed = false;
                warnings.push(format!(
                    "Could not confirm the worktree at {} was removed: {error}",
                    path.display()
                ));
            }
        }
        if !worktree_removed || !directory_clean {
            return Ok(Removed {
                worktree_removed,
                branch_deleted: None,
                skipped: Some(REMOVAL_INCOMPLETE.to_owned()),
                warnings,
            });
        }
        // A branch this worktree did not create may hold the only copy of someone's
        // commits: it goes only on the caller's explicit word.
        let branch_deleted = if worktree.branch_created || options.delete_branch {
            Some(
                self.delete_branch(repo, worktree.branch, &mut warnings)
                    .await,
            )
        } else {
            None
        };
        Ok(Removed {
            worktree_removed,
            branch_deleted,
            skipped: None,
            warnings,
        })
    }

    /// `git branch -D`, best effort: a failure is a warning (`deleteBranchTracked`).
    async fn delete_branch(&self, repo: &Path, branch: &str, warnings: &mut Vec<String>) -> bool {
        let deleted = self
            .git
            .cmd(["branch", "-D", "--", branch])
            .dir(repo)
            .timeout(OPERATION)
            .writes()
            .ok()
            .await;
        let Err(error) = deleted else {
            return true;
        };
        if let Ok(None) = self.branch_tip(repo, branch).await {
            return true;
        }
        let checked_out = self.list_worktrees(repo).await.is_ok_and(|listed| {
            listed
                .iter()
                .any(|registered| registered.branch.as_deref() == Some(branch))
        });
        warnings.push(if checked_out {
            format!("Cannot delete branch '{branch}': branch is checked out elsewhere")
        } else {
            format!("Unexpected error deleting branch '{branch}': {error}")
        });
        false
    }

    /// One pass over a project's worktrees (`sweepScheduledEnvironment` for each). A
    /// worktree that cannot be judged is reported and left for the next pass; it never
    /// falls through to the stale check, where an unresolved merge would read as
    /// confirmed-unmerged work and lose its branch to age.
    pub(crate) async fn sweep_worktrees(&self, sweep: Sweep<'_>) -> SweepReport {
        let mut report = SweepReport::default();
        let mut state = SweepState::default();
        for candidate in sweep.worktrees {
            if let Err(Failure(text)) = self
                .sweep_one(&sweep, candidate, &mut state, &mut report)
                .await
            {
                report.errors.push(SweepNote {
                    id: candidate.id.to_owned(),
                    text,
                });
            }
        }
        report
    }

    async fn sweep_one(
        &self,
        sweep: &Sweep<'_>,
        candidate: &SweepCandidate<'_>,
        state: &mut SweepState,
        report: &mut SweepReport,
    ) -> std::result::Result<(), Failure> {
        let repo = self.checkout_of(sweep.project)?;
        let path_exists = worktree_exists(candidate.path);
        if !path_exists
            && self
                .sweep_missing_path(sweep, candidate, repo, report)
                .await?
        {
            return Ok(());
        }
        let skip = |report: &mut SweepReport, reason: &str| {
            report.skipped.push(SweepNote {
                id: candidate.id.to_owned(),
                text: reason.to_owned(),
            });
        };
        // Merges are judged against `origin` only. A sole remote of another name is not
        // picked: the judgment trusts local tracking refs, so widening it to a remote
        // nobody named would widen deletion with it.
        let remote = match self.remote_choice(repo).await? {
            RemoteChoice::Named(remote) if remote == "origin" => remote,
            _ => {
                skip(report, NO_MERGE_REMOTE);
                return Ok(());
            }
        };
        let verdict = self
            .judge_branch(sweep, candidate, repo, &remote, state)
            .await?;
        if matches!(verdict, MergeVerdict::Merged | MergeVerdict::PrClosed) {
            return self.sweep_merged(sweep, candidate, repo, report).await;
        }
        // The stale check deletes a branch on age alone, so only work git or the forge
        // settled as unmerged may reach it. The exception is a worktree whose folder and
        // branch are both gone: nothing local is left to lose.
        let nothing_local_left = !path_exists && verdict == MergeVerdict::Unjudgeable;
        if !nothing_local_left && let Some(reason) = verdict.skip_reason() {
            skip(report, reason);
            return Ok(());
        }
        self.sweep_stale(sweep, candidate, repo, report).await
    }

    /// The folder is gone. `true` when this settled the worktree; `false` hands the
    /// worktree of a failed run on to the merged and stale checks, which settle its hold.
    async fn sweep_missing_path(
        &self,
        sweep: &Sweep<'_>,
        candidate: &SweepCandidate<'_>,
        repo: &Path,
        report: &mut SweepReport,
    ) -> std::result::Result<bool, Failure> {
        match candidate.in_use {
            // Even with the folder gone, recording the worktree as removed would take the
            // run's resume handle away.
            Some(WorktreeUse {
                display,
                hold: UseHold::Live,
            }) => {
                report.skipped.push(SweepNote {
                    id: candidate.id.to_owned(),
                    text: format!("path missing but {display}"),
                });
                return Ok(true);
            }
            Some(WorktreeUse {
                hold: UseHold::FailedRun { .. },
                ..
            }) => return Ok(false),
            None => {}
        }
        // The removal deletes a branch this worktree created, so a branch that holds
        // commits on no remote stays.
        let commits = if candidate.branch_created {
            self.count_unpushed(repo, candidate.path, candidate.branch, &[])
                .await?
        } else {
            0
        };
        if commits > 0 {
            report.skipped.push(SweepNote {
                id: candidate.id.to_owned(),
                text: format!("path missing but {}", unpushed_display(None, commits)),
            });
            return Ok(true);
        }
        let removal = self
            .remove_worktree(owned(sweep, candidate), RemoveOptions::default())
            .await?;
        record_removal(report, candidate, removal, SweepReason::PathMissing, None);
        Ok(true)
    }

    async fn sweep_merged(
        &self,
        sweep: &Sweep<'_>,
        candidate: &SweepCandidate<'_>,
        repo: &Path,
        report: &mut SweepReport,
    ) -> std::result::Result<(), Failure> {
        let released_run = match self
            .check_removal(sweep, candidate, repo, Settlement::Merged)
            .await?
        {
            RemovalCheck::Blocked(why) => {
                report.skipped.push(SweepNote {
                    id: candidate.id.to_owned(),
                    text: format!("merged but {why}"),
                });
                return Ok(());
            }
            RemovalCheck::Free { released_run } => released_run,
        };
        let options = RemoveOptions {
            force: false,
            delete_branch: true,
        };
        let removal = self
            .remove_worktree(owned(sweep, candidate), options)
            .await?;
        record_removal(
            report,
            candidate,
            removal,
            SweepReason::Merged,
            released_run,
        );
        Ok(())
    }

    async fn sweep_stale(
        &self,
        sweep: &Sweep<'_>,
        candidate: &SweepCandidate<'_>,
        repo: &Path,
        report: &mut SweepReport,
    ) -> std::result::Result<(), Failure> {
        if !self.is_stale(sweep, candidate).await? {
            return Ok(());
        }
        let released_run = match self
            .check_removal(sweep, candidate, repo, Settlement::Stale)
            .await?
        {
            RemovalCheck::Blocked(why) => {
                report.skipped.push(SweepNote {
                    id: candidate.id.to_owned(),
                    text: format!("stale but {why}"),
                });
                return Ok(());
            }
            RemovalCheck::Free { released_run } => released_run,
        };
        let removal = self
            .remove_worktree(owned(sweep, candidate), RemoveOptions::default())
            .await?;
        record_removal(report, candidate, removal, SweepReason::Stale, released_run);
        Ok(())
    }

    /// Whether the sweep may remove the worktree (`checkRemoval` and `getCleanupRunLock`).
    /// Age alone never removes a worktree whose `HEAD` or branch holds a commit on no
    /// remote; a merge already proved both tips covered.
    async fn check_removal(
        &self,
        sweep: &Sweep<'_>,
        candidate: &SweepCandidate<'_>,
        repo: &Path,
        settlement: Settlement,
    ) -> std::result::Result<RemovalCheck, Failure> {
        if worktree_exists(candidate.path) && self.has_uncommitted_changes(candidate.path).await? {
            return Ok(RemovalCheck::Blocked(HAS_UNCOMMITTED.to_owned()));
        }
        let released_run = match candidate.in_use {
            None => None,
            Some(WorktreeUse {
                display,
                hold: UseHold::Live,
            }) => return Ok(RemovalCheck::Blocked(display.to_owned())),
            Some(WorktreeUse {
                display,
                hold:
                    UseHold::FailedRun {
                        run_id,
                        last_activity_ms,
                    },
            }) => {
                let released = match settlement {
                    Settlement::Merged => true,
                    Settlement::Stale => {
                        last_activity_ms.is_some_and(|at| at < sweep.now_ms - stale_ms(sweep))
                    }
                };
                if !released {
                    return Ok(RemovalCheck::Blocked(display.to_owned()));
                }
                Some(run_id.to_owned())
            }
        };
        if settlement == Settlement::Stale {
            let commits = self
                .count_unpushed(repo, candidate.path, candidate.branch, &[])
                .await?;
            if commits > 0 {
                return Ok(RemovalCheck::Blocked(unpushed_display(
                    released_run.as_deref(),
                    commits,
                )));
            }
        }
        Ok(RemovalCheck::Free { released_run })
    }

    /// Stale: no commit in the worktree within the window, and created before it
    /// (`isEnvironmentStale`).
    async fn is_stale(
        &self,
        sweep: &Sweep<'_>,
        candidate: &SweepCandidate<'_>,
    ) -> std::result::Result<bool, Failure> {
        let window = stale_ms(sweep);
        if let Some(last_commit) = self.last_commit_ms(candidate.path).await?
            && sweep.now_ms - last_commit < window
        {
            return Ok(false);
        }
        Ok(sweep.now_ms - candidate.created_at_ms >= window)
    }

    /// When the checkout's `HEAD` commit was made; `None` without a checkout or a commit
    /// (`getLastCommitDate`).
    async fn last_commit_ms(&self, path: &Path) -> std::result::Result<Option<i64>, GitError> {
        if !worktree_exists(path) {
            return Ok(None);
        }
        let output = self
            .git
            .cmd(["log", "-1", "--format=%ct"])
            .dir(path)
            .run()
            .await?;
        if output.ok() {
            return Ok(output
                .text()
                .parse::<i64>()
                .ok()
                .map(|seconds| seconds.saturating_mul(1000)));
        }
        let head = self
            .git
            .cmd(["rev-parse", "--verify", "--quiet", "HEAD"])
            .dir(path)
            .run()
            .await?;
        if head.code == 1 {
            // A branch with no commit yet.
            return Ok(None);
        }
        Err(output.failure("log"))
    }

    /// Whether the branch may go: git proves it merged, or one eligible pull request head
    /// covers every local tip that still exists (`judgeBranchForRemoval`).
    async fn judge_branch(
        &self,
        sweep: &Sweep<'_>,
        candidate: &SweepCandidate<'_>,
        repo: &Path,
        remote: &str,
        state: &mut SweepState,
    ) -> std::result::Result<MergeVerdict, Failure> {
        let tips = Tips {
            ref_exists: self.branch_tip(repo, candidate.branch).await?.is_some(),
            has_worktree: worktree_exists(candidate.path),
        };
        match self
            .git_proves_merged(sweep, candidate, repo, remote, tips, state)
            .await
        {
            Ok(true) => return Ok(MergeVerdict::Merged),
            Ok(false) => {}
            Err(Failure(cause)) => {
                tracing::warn!(
                    branch = candidate.branch,
                    cause,
                    "git integration check failed"
                );
                return Err(Failure("Git integration check failed".to_owned()));
            }
        }
        let by_branch = sweep
            .pull_requests
            .by_branch(sweep.project, candidate.branch)
            .await;
        let (mut has_open, mut has_closed) = (false, false);
        match &by_branch {
            BranchPr::Unavailable => return Ok(MergeVerdict::PrUnavailable),
            BranchPr::None => {}
            BranchPr::Found(pr) => {
                if let Some(verdict) = self
                    .candidate_verdict(sweep, candidate, repo, remote, tips, pr)
                    .await?
                {
                    return Ok(verdict);
                }
                has_open = pr.state == PrState::Open;
                has_closed = pr.state == PrState::Closed;
            }
        }
        let mut unknown_commit = false;
        for commit in self.local_tips(candidate, repo, tips).await? {
            match sweep.pull_requests.by_commit(sweep.project, &commit).await {
                CommitPrs::Unavailable => return Ok(MergeVerdict::PrUnavailable),
                CommitPrs::UnknownCommit => unknown_commit = true,
                CommitPrs::None => {}
                CommitPrs::Found(prs) => {
                    for pr in &prs {
                        if let Some(verdict) = self
                            .candidate_verdict(sweep, candidate, repo, remote, tips, pr)
                            .await?
                        {
                            return Ok(verdict);
                        }
                        has_open |= pr.state == PrState::Open;
                        has_closed |= pr.state == PrState::Closed;
                    }
                }
            }
        }
        Ok(if unknown_commit {
            MergeVerdict::UnknownCommit
        } else if has_open {
            MergeVerdict::OpenPr
        } else if has_closed || by_branch != BranchPr::None || tips.ref_exists {
            MergeVerdict::Unmerged
        } else {
            MergeVerdict::Unjudgeable
        })
    }

    /// Git alone proves the branch merged: its tip is reachable from the remote base
    /// branch, or every commit it adds has an equal patch there (a squash or a rebase),
    /// and the same holds for what the worktree has checked out (`gitProvesMerged`).
    ///
    /// The reference asks `git branch --merged <base>`; `merge-base --is-ancestor` asks the
    /// same of one branch, without reading a list in which a branch checked out in another
    /// worktree carries a `+` in front of its name.
    async fn git_proves_merged(
        &self,
        sweep: &Sweep<'_>,
        candidate: &SweepCandidate<'_>,
        repo: &Path,
        remote: &str,
        tips: Tips,
        state: &mut SweepState,
    ) -> std::result::Result<bool, Failure> {
        if !tips.ref_exists {
            return Ok(false);
        }
        let main = self.main_ref(sweep.project, repo, remote, state).await?;
        let branch = format!("refs/heads/{}", candidate.branch);
        let merged = self.is_ancestor(repo, &branch, &main).await?
            || self.is_patch_equivalent(repo, &branch, &main).await?;
        if !merged {
            return Ok(false);
        }
        Ok(!tips.has_worktree
            || self
                .is_patch_equivalent(candidate.path, "HEAD", &main)
                .await?)
    }

    /// The remote base branch merges are judged against: the project's recorded branch,
    /// else the default branch the remote advertises. Resolved once per sweep, from the
    /// tracking ref as it is: the sweep does not fetch (`remoteBaseRef`).
    async fn main_ref(
        &self,
        project: &Project,
        repo: &Path,
        remote: &str,
        state: &mut SweepState,
    ) -> std::result::Result<String, Failure> {
        if state.main.is_none() {
            let branch = match Self::preferred_base(project, None) {
                Some(branch) => Ok(branch.to_owned()),
                None => self.default_branch_of(repo, remote).await,
            };
            state.main = Some(
                branch
                    .map(|branch| format!("refs/remotes/{remote}/{branch}"))
                    .map_err(|error| error.to_string()),
            );
        }
        match &state.main {
            Some(Ok(main)) => Ok(main.clone()),
            Some(Err(why)) => Err(Failure(why.clone())),
            None => Err(Failure("the base branch is not resolved".to_owned())),
        }
    }

    async fn is_ancestor(
        &self,
        dir: &Path,
        rev: &str,
        of: &str,
    ) -> std::result::Result<bool, GitError> {
        let output = self
            .git
            .cmd(["merge-base", "--is-ancestor", rev, of])
            .dir(dir)
            .timeout(15)
            .run()
            .await?;
        match output.code {
            0 => Ok(true),
            1 => Ok(false),
            _ => Err(output.failure("merge-base")),
        }
    }

    /// Every commit `rev` adds over `base` has an equal patch in `base`, and none of them
    /// is a merge, which `git cherry` cannot compare (`isPatchEquivalent`).
    async fn is_patch_equivalent(
        &self,
        dir: &Path,
        rev: &str,
        base: &str,
    ) -> std::result::Result<bool, GitError> {
        let cherry = self
            .git
            .cmd(["cherry", base, rev])
            .dir(dir)
            .timeout(15)
            .text()
            .await?;
        if cherry
            .lines()
            .filter(|line| !line.trim().is_empty())
            .any(|line| !line.starts_with('-'))
        {
            return Ok(false);
        }
        let merges = self
            .git
            .cmd(["rev-list", "--merges", "--max-count=1", rev])
            .arg(format!("^{base}"))
            .dir(dir)
            .timeout(15)
            .text()
            .await?;
        Ok(merges.is_empty())
    }

    /// The commits the local tips are on, each once.
    async fn local_tips(
        &self,
        candidate: &SweepCandidate<'_>,
        repo: &Path,
        tips: Tips,
    ) -> std::result::Result<Vec<String>, GitError> {
        let mut commits = Vec::new();
        if tips.has_worktree {
            commits.push(self.head_commit(candidate.path).await?);
        }
        if tips.ref_exists
            && let Some(tip) = self.branch_tip(repo, candidate.branch).await?
            && !commits.contains(&tip)
        {
            commits.push(tip);
        }
        Ok(commits)
    }

    /// A merged pull request (or a closed one, when asked) ends the branch only when its
    /// head covers every local tip: the worktree's `HEAD` and the branch.
    async fn candidate_verdict(
        &self,
        sweep: &Sweep<'_>,
        candidate: &SweepCandidate<'_>,
        repo: &Path,
        remote: &str,
        tips: Tips,
        pr: &PullRequest,
    ) -> std::result::Result<Option<MergeVerdict>, Failure> {
        let verdict = match pr.state {
            PrState::Merged => MergeVerdict::Merged,
            PrState::Closed if sweep.include_closed => MergeVerdict::PrClosed,
            PrState::Closed | PrState::Open => return Ok(None),
        };
        if tips.has_worktree
            && !self
                .is_rev_covered_by(repo, candidate.path, "HEAD", &pr.head_sha, remote)
                .await?
        {
            return Ok(None);
        }
        let branch = format!("refs/heads/{}", candidate.branch);
        if tips.ref_exists
            && !self
                .is_rev_covered_by(repo, repo, &branch, &pr.head_sha, remote)
                .await?
        {
            return Ok(None);
        }
        Ok(Some(verdict))
    }

    /// Whether `rev` is contained in the pull request head `head_sha`, fetching that commit
    /// when the clone does not have it (`isRevCoveredBy`).
    async fn is_rev_covered_by(
        &self,
        repo: &Path,
        dir: &Path,
        rev: &str,
        head_sha: &str,
        remote: &str,
    ) -> std::result::Result<bool, Failure> {
        // The id comes from the forge: nothing but an object id may reach `git`.
        if !is_object_id(head_sha) {
            return Err(Failure("PR coverage check failed".to_owned()));
        }
        let failed = |stage: &str, error: GitError| {
            let code = match &error {
                GitError::Failed { code, .. } => format!(" (exit code {code})"),
                _ => String::new(),
            };
            Failure(format!("PR coverage check failed during {stage}{code}"))
        };
        let present = self
            .git
            .cmd(["cat-file", "-e"])
            .arg(format!("{head_sha}^{{commit}}"))
            .dir(dir)
            .run()
            .await
            .map_err(|error| failed("fetch", error))?;
        if !present.ok() {
            self.git
                .cmd(["fetch", "--no-tags", "--", remote, head_sha])
                .dir(dir)
                .auth(self.auth_for(repo, remote).await)
                .timeout(NETWORK)
                .writes()
                .ok()
                .await
                .map_err(|error| failed("fetch", error))?;
        }
        self.is_ancestor(dir, rev, head_sha)
            .await
            .map_err(|error| failed("ancestry inspection", error))
    }
}

fn owned<'a>(sweep: &Sweep<'a>, candidate: &SweepCandidate<'a>) -> OwnedWorktree<'a> {
    OwnedWorktree {
        project: sweep.project,
        path: candidate.path,
        branch: candidate.branch,
        creation_id: candidate.creation_id,
        branch_created: candidate.branch_created,
        generated: false,
        cut_from: None,
    }
}

fn stale_ms(sweep: &Sweep<'_>) -> i64 {
    i64::from(sweep.stale_days) * DAY_MS
}

/// What the report says of commits no remote has. The reference names its own command for
/// removing the worktree by hand; this engine names none.
fn unpushed_display(failed_run: Option<&str>, commits: u64) -> String {
    match failed_run {
        Some(run_id) => format!(
            "failed run {} has {commits} unpushed commit(s)",
            run_id.get(..8).unwrap_or(run_id)
        ),
        None => {
            format!("{commits} unpushed commit(s); push them, or remove the worktree explicitly")
        }
    }
}

fn record_removal(
    report: &mut SweepReport,
    candidate: &SweepCandidate<'_>,
    removal: Removed,
    reason: SweepReason,
    released_run: Option<String>,
) {
    let id = candidate.id.to_owned();
    report
        .warnings
        .extend(removal.warnings.into_iter().map(|text| SweepNote {
            id: id.clone(),
            text,
        }));
    match removal.skipped {
        Some(text) if text == REMOVAL_INCOMPLETE => report.errors.push(SweepNote { id, text }),
        Some(text) => report.skipped.push(SweepNote { id, text }),
        None => report.removed.push(SweptWorktree {
            id,
            reason,
            branch_deleted: removal.branch_deleted,
            released_run,
        }),
    }
}

fn parse_count(text: &str) -> Result<u64> {
    text.trim().parse().map_err(|_| {
        Error::Git(GitError::Failed {
            command: "rev-list".to_owned(),
            code: 0,
            stderr: "the commit count is not a number".to_owned(),
        })
    })
}

/// Give the owner write access to every folder below `path`, without following links: a
/// read-only folder cannot be emptied.
fn make_tree_writable(path: &Path) -> std::io::Result<()> {
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))?;
    for entry in std::fs::read_dir(path)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            make_tree_writable(&entry.path())?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dispositions_are_stored_as_the_reference_stores_them() {
        assert_eq!(
            serde_json::to_string(&WorktreeDisposition::Release).expect("json"),
            r#"{"disposition":"release"}"#
        );
        let in_use = WorktreeDisposition::Retained {
            reason: RetainedReason::InUse,
            detail: Some("the stage 'verify' its end started".to_owned()),
        };
        assert_eq!(
            serde_json::to_string(&in_use).expect("json"),
            r#"{"disposition":"retained","reason":"in_use","detail":"the stage 'verify' its end started"}"#
        );
        let dirty = WorktreeDisposition::Retained {
            reason: RetainedReason::UncommittedChanges,
            detail: None,
        };
        let json = serde_json::to_string(&dirty).expect("json");
        assert_eq!(
            json,
            r#"{"disposition":"retained","reason":"uncommitted_changes"}"#
        );
        let back: WorktreeDisposition = serde_json::from_str(&json).expect("a disposition");
        assert_eq!(back, dirty);
        for reason in [
            RetainedReason::Resumable,
            RetainedReason::Cancelled,
            RetainedReason::WorkspaceRetained,
            RetainedReason::InUse,
            RetainedReason::UncommittedChanges,
            RetainedReason::UnpushedCommits,
            RetainedReason::PublishedBranch,
            RetainedReason::CheckFailed,
        ] {
            assert_eq!(
                serde_json::to_string(&reason).expect("json"),
                format!("\"{}\"", reason.as_str())
            );
        }
    }

    #[test]
    fn unpushed_commits_are_told_with_their_run() {
        assert_eq!(
            unpushed_display(Some("0123456789abcdef"), 2),
            "failed run 01234567 has 2 unpushed commit(s)"
        );
        assert_eq!(
            unpushed_display(None, 1),
            "1 unpushed commit(s); push them, or remove the worktree explicitly"
        );
    }
}
