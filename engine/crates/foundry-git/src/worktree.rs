use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::checkouts::SharedWorktrees;
use crate::error::{Error, GitError, RefusalKind, Result};
use crate::git::{OPERATION, READ, wait_out_locks};
use crate::layout::same_path;
use crate::naming::task_branch;
use crate::project::{BaseCommit, Project};

/// The reason git shows on a worktree the engine is still setting up, followed by the id of
/// the attempt. The reference writes the same with its own name in front.
const SETUP_LOCK_PREFIX: &str = "foundry: worktree setup in progress";
/// The reason git shows on a worktree the engine is removing.
pub(crate) const RELEASE_LOCK_REASON: &str = "foundry: worktree release in progress";
/// The file in a worktree's git folder that holds the id of the creation that made it: the
/// proof a later removal asks for.
const CREATION_MARKER: &str = "foundry-creation-id";

/// A request for a fresh branch and worktree.
#[derive(Debug, Clone, Copy)]
pub struct NewCheckout<'a> {
    /// The project the run works on.
    pub project: &'a Project,
    /// What names the branch: see [`crate::run_identifier`].
    pub identifier: &'a str,
    /// The branch the item lands on (`land_on`), when the item records one: the worktree is
    /// cut from it instead of the project's base branch. Ignored when `start` is given.
    pub base: Option<&'a str>,
    /// The base commit read when the start was prepared ([`crate::Checkouts::fetch_base`]):
    /// the branch is cut from exactly that commit. Without it the base branch is fetched now
    /// and the branch is cut from its tip.
    pub start: Option<&'a BaseCommit>,
}

/// The checkout a run works in, and what the engine must record to find it and to remove it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Checkout {
    /// The working tree: the run's working path.
    pub path: PathBuf,
    /// The branch checked out there.
    pub branch: String,
    /// The branch the work was cut from. `None` when an existing branch was checked out
    /// again: its base is the one recorded when it was first cut.
    pub base_branch: Option<String>,
    /// The id of the creation that made the worktree, which a removal must present. `None`
    /// when the worktree was found without one.
    pub creation_id: Option<String>,
    /// This call created the branch, so the branch goes with the worktree when it holds no
    /// work.
    pub branch_created: bool,
    /// The commit a new branch was cut from: the `cutFromCommit` of the run's baseline, and
    /// the base its change is measured against. Only the call that cut the branch reports it.
    pub cut_from: Option<String>,
    /// The branch name was generated for the run ([`crate::task_branch`]) rather than given:
    /// only such a worktree is its run's to remove when the run completes.
    pub generated: bool,
    /// The worktree was already there and is used as it is. The run that finds it holds no
    /// proof of having created it, and neither assesses nor releases it.
    pub reused: bool,
    /// What went wrong without stopping the checkout from being usable.
    pub warnings: Vec<String>,
}

/// A worktree git registers for a repository.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Registered {
    pub path: PathBuf,
    /// The branch checked out; `None` for a detached or bare entry.
    pub branch: Option<String>,
    /// The lock reason; `Some("")` for a lock without one.
    pub locked: Option<String>,
}

impl SharedWorktrees {
    pub(crate) async fn create_checkout(&self, request: NewCheckout<'_>) -> Result<Checkout> {
        let project = request.project;
        let repo = self.checkout_of(project)?;
        let branch = task_branch(request.identifier);
        self.validate_branch(&branch).await?;
        let path = self.layout.worktree(project, &branch);
        if let Some(existing) = self.adopt_existing(repo, &path, &branch).await? {
            return Ok(Checkout {
                generated: true,
                ..existing
            });
        }
        self.refuse_occupied(&path)?;
        let creation_id = Uuid::new_v4().to_string();
        let cut = {
            let _held = self.hold(repo).await;
            self.cut(repo, &request, &branch, &path, &creation_id)
                .await?
        };
        let checkout = self
            .finish_setup(repo, path, branch, creation_id, cut)
            .await?;
        Ok(Checkout {
            generated: true,
            ..checkout
        })
    }

    /// Add the worktree, on a new branch cut from the base or on the branch if it exists.
    async fn cut(
        &self,
        repo: &Path,
        request: &NewCheckout<'_>,
        branch: &str,
        path: &Path,
        creation_id: &str,
    ) -> Result<Cut> {
        if self.branch_tip(repo, branch).await?.is_some() {
            // The name is taken, by an earlier attempt of the same start: its branch is
            // continued exactly as it was left, without a fetch or a reset.
            self.refuse_checked_out(repo, branch, path).await?;
            self.add_locked(
                repo,
                path,
                creation_id,
                &[path.as_os_str(), OsStr::new(branch)],
            )
            .await?;
            return Ok(Cut::default());
        }
        let remote = self.start_remote(repo).await?;
        let preferred = Self::preferred_base(request.project, request.base);
        let (base_branch, start_point) = match (request.start, remote.as_deref()) {
            (Some(start), remote) => {
                self.ensure_start_commit(repo, start, remote).await?;
                (start.branch.clone(), start.commit.clone())
            }
            (None, Some(remote)) => {
                let base = match preferred {
                    Some(base) => {
                        self.validate_branch(base).await?;
                        base.to_owned()
                    }
                    None => self.default_branch_of(repo, remote).await?,
                };
                self.sync(repo, remote, &base, preferred.is_some()).await?;
                let start_point = format!("{remote}/{base}");
                (base, start_point)
            }
            (None, None) => {
                let base = self.local_base(repo, preferred).await?;
                let start_point = format!("refs/heads/{base}");
                (base, start_point)
            }
        };
        self.add_locked(
            repo,
            path,
            creation_id,
            &[
                OsStr::new("--no-track"),
                path.as_os_str(),
                OsStr::new("-b"),
                OsStr::new(branch),
                OsStr::new(&start_point),
            ],
        )
        .await?;
        let cut_from = match self.head_commit(path).await {
            Ok(commit) => commit,
            Err(error) => {
                self.roll_back(repo, path, creation_id, None).await;
                return Err(error.into());
            }
        };
        Ok(Cut {
            base_branch: Some(base_branch),
            branch_created: true,
            cut_from: Some(cut_from),
        })
    }

    /// Make sure the commit a start was prepared at is in the repository, fetching its branch
    /// when it is not (`ensureStartCommit`).
    async fn ensure_start_commit(
        &self,
        repo: &Path,
        start: &BaseCommit,
        remote: Option<&str>,
    ) -> Result<()> {
        if self.commit_exists(repo, &start.commit).await? {
            return Ok(());
        }
        let mut fetched = String::new();
        if let Some(remote) = remote {
            self.sync(repo, remote, &start.branch, true).await?;
            if self.commit_exists(repo, &start.commit).await? {
                return Ok(());
            }
            fetched = format!(" even after fetching {remote}/{}", start.branch);
        }
        Err(Error::refused(
            RefusalKind::StartCommitMissing,
            format!(
                "Commit {}, the base this start was prepared at, is not in {}{fetched}. Start the run again.",
                short(&start.commit),
                repo.display()
            ),
        ))
    }

    /// `git worktree add`, locked with this attempt's id until its setup is finished, so a
    /// half-made worktree is never taken for a usable one (`addLockedWorktree`).
    async fn add_locked(
        &self,
        repo: &Path,
        path: &Path,
        creation_id: &str,
        args: &[&OsStr],
    ) -> Result<()> {
        if self.registration_at(repo, path).await?.is_some() {
            return Err(Error::refused(
                RefusalKind::WorktreeRegistered,
                format!(
                    "Cannot create worktree at {}: Git still registers a worktree there. Run `git worktree prune` in {} once the old one is known to be gone, then retry.",
                    path.display(),
                    repo.display()
                ),
            ));
        }
        let reason = setup_lock(creation_id);
        let command = self
            .git
            .cmd(["worktree", "add", "--lock", "--reason", reason.as_str()])
            .dir(repo)
            .timeout(OPERATION)
            .writes();
        let output = args
            .iter()
            .fold(command, |command, arg| command.arg(arg))
            .run()
            .await?;
        if output.ok() {
            return Ok(());
        }
        self.roll_back(repo, path, creation_id, None).await;
        Err(output.failure("worktree add").into())
    }

    /// Finish a worktree this call added: refresh its index, write the creation marker, and
    /// drop the setup lock. A failure removes what this call made.
    pub(crate) async fn finish_setup(
        &self,
        repo: &Path,
        path: PathBuf,
        branch: String,
        creation_id: String,
        cut: Cut,
    ) -> Result<Checkout> {
        self.refresh_index(&path).await;
        if let Err(error) = self.write_marker(&path, &creation_id).await {
            let created = cut
                .cut_from
                .as_deref()
                .filter(|_| cut.branch_created)
                .map(|commit| (branch.as_str(), commit));
            self.roll_back(repo, &path, &creation_id, created).await;
            return Err(error);
        }
        let mut warnings = Vec::new();
        let unlocked = self
            .git
            .cmd(["worktree", "unlock"])
            .arg(&path)
            .dir(repo)
            .writes()
            .ok()
            .await;
        if let Err(error) = unlocked {
            // The worktree serves this run, but a later start would refuse to reuse it.
            warnings.push(format!(
                "The worktree at {} is set up but is still marked as unfinished ({error}); run `git worktree unlock {}` or a later run will refuse to reuse it.",
                path.display(),
                path.display()
            ));
        }
        Ok(Checkout {
            path,
            branch,
            base_branch: cut.base_branch,
            creation_id: Some(creation_id),
            branch_created: cut.branch_created,
            cut_from: cut.cut_from,
            generated: false,
            reused: false,
            warnings,
        })
    }

    /// Check out an existing branch again at its usual place, for a hand-off whose worktree
    /// is gone (`createFromExistingBranch`). The branch is taken exactly as it was left.
    pub(crate) async fn readd_branch(&self, project: &Project, branch: &str) -> Result<Checkout> {
        let repo = self.checkout_of(project)?;
        self.validate_branch(branch).await?;
        let path = self.layout.worktree(project, branch);
        if let Some(existing) = self.adopt_existing(repo, &path, branch).await? {
            return Ok(existing);
        }
        self.refuse_occupied(&path)?;
        let creation_id = Uuid::new_v4().to_string();
        {
            let _held = self.hold(repo).await;
            self.refuse_checked_out(repo, branch, &path).await?;
            self.add_locked(
                repo,
                &path,
                &creation_id,
                &[path.as_os_str(), OsStr::new(branch)],
            )
            .await?;
        }
        self.finish_setup(repo, path, branch.to_owned(), creation_id, Cut::default())
            .await
    }

    /// The worktree already at `path`, when it is this repository's, on `branch`, and fully
    /// set up (`findExisting` and `adopt.ts`). `None` when nothing git knows is there.
    pub(crate) async fn adopt_existing(
        &self,
        repo: &Path,
        path: &Path,
        branch: &str,
    ) -> Result<Option<Checkout>> {
        if !worktree_exists(path) {
            return Ok(None);
        }
        let refuse = |kind, message: String| Err(Error::refused(kind, message));
        if path.join(".git").is_dir() {
            return refuse(
                RefusalKind::AdoptionRefused,
                format!(
                    "Cannot adopt {}: it is a repository of its own, not a worktree of {}.",
                    path.display(),
                    repo.display()
                ),
            );
        }
        if !self.same_repository(repo, path).await? {
            return refuse(
                RefusalKind::AdoptionRefused,
                format!(
                    "Cannot adopt the worktree at {}: it belongs to another clone than {}.",
                    path.display(),
                    repo.display()
                ),
            );
        }
        match self
            .registration_at(repo, path)
            .await?
            .and_then(|registered| registered.locked)
        {
            Some(reason) if reason == RELEASE_LOCK_REASON => {
                return refuse(
                    RefusalKind::AdoptionRefused,
                    format!(
                        "Cannot adopt the worktree at {}: an abandoned run is removing it. Retry once the removal finishes.",
                        path.display()
                    ),
                );
            }
            Some(reason) if reason.starts_with(SETUP_LOCK_PREFIX) => {
                let attempt = reason
                    .strip_prefix(SETUP_LOCK_PREFIX)
                    .map(|rest| rest.trim_start_matches(':').trim())
                    .filter(|id| !id.is_empty())
                    .unwrap_or("unknown");
                return refuse(
                    RefusalKind::SetupUnfinished,
                    format!(
                        "The workspace at {} carries the setup lock of another start (setup attempt {attempt}, the id in that worktree's Git lock), which is either still creating it or stopped partway. It is not this start's, and this start left it untouched. Start this run again.",
                        path.display()
                    ),
                );
            }
            _ => {}
        }
        let actual = self.current_branch(path).await?;
        if actual.as_deref() != Some(branch) {
            return refuse(
                RefusalKind::AdoptionRefused,
                format!(
                    "Cannot adopt worktree at '{}': expected branch '{branch}', found '{}'.",
                    path.display(),
                    actual.as_deref().unwrap_or("detached HEAD")
                ),
            );
        }
        Ok(Some(Checkout {
            path: path.to_path_buf(),
            branch: branch.to_owned(),
            base_branch: None,
            creation_id: self.read_marker(path).await,
            branch_created: false,
            cut_from: None,
            generated: false,
            reused: true,
            warnings: Vec::new(),
        }))
    }

    /// A directory the engine did not make is left alone (`path_exists` in the reference).
    fn refuse_occupied(&self, path: &Path) -> Result<()> {
        if std::fs::symlink_metadata(path).is_err() {
            return Ok(());
        }
        Err(Error::refused(
            RefusalKind::PathExists,
            format!(
                "Cannot create worktree at {}: a pre-existing directory occupies this path. It is not a worktree the engine created, so the engine leaves it intact; remove or move it, then retry.",
                path.display()
            ),
        ))
    }

    /// Git refuses to check one branch out twice; say where it is (`branchHolderFailure`).
    /// A registration at `path` itself is not another holder: the leftover of a worktree
    /// whose folder is gone is reported as such when the worktree is added.
    async fn refuse_checked_out(&self, repo: &Path, branch: &str, path: &Path) -> Result<()> {
        let holder = self
            .list_worktrees(repo)
            .await?
            .into_iter()
            .find(|registered| {
                registered.branch.as_deref() == Some(branch) && !same_path(&registered.path, path)
            });
        match holder {
            None => Ok(()),
            Some(holder) => Err(Error::refused(
                RefusalKind::BranchCheckedOut,
                format!(
                    "Branch '{branch}' is checked out at {}. One branch cannot be checked out in two worktrees.",
                    holder.path.display()
                ),
            )),
        }
    }

    /// Remove what a failed creation left, when its lock still proves it is this attempt's
    /// (`rollBackIncompleteWorktree`). The reference leaves a branch the attempt cut; here it
    /// goes too, while it still points at the commit it was cut from.
    async fn roll_back(
        &self,
        repo: &Path,
        path: &Path,
        creation_id: &str,
        created: Option<(&str, &str)>,
    ) {
        let own = setup_lock(creation_id);
        let registered = match self.registration_at(repo, path).await {
            Ok(registered) => registered,
            Err(error) => {
                tracing::warn!(path = %path.display(), %error, "an incomplete worktree was left in place");
                return;
            }
        };
        if let Some(registered) = registered {
            if registered.locked.as_deref() != Some(own.as_str()) {
                tracing::warn!(path = %path.display(), "an incomplete worktree is not this attempt's and was left in place");
                return;
            }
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
                tracing::warn!(path = %path.display(), %error, "an incomplete worktree could not be removed");
                return;
            }
        }
        if let Some((branch, cut_from)) = created {
            let _ = self
                .git
                .cmd(["update-ref", "-d"])
                .arg(format!("refs/heads/{branch}"))
                .arg(cut_from)
                .dir(repo)
                .writes()
                .run()
                .await;
        }
    }

    /// Make the index of a new worktree settle, so later reads that may not refresh it stay
    /// cheap: files written in the same second as the index look modified until the index is
    /// refreshed after that second has passed (`refreshWorktreeIndex`). Best effort.
    async fn refresh_index(&self, path: &Path) {
        let into_second = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|since| u64::from(since.subsec_millis()))
            .unwrap_or(0);
        tokio::time::sleep(Duration::from_millis(1000 - into_second)).await;
        let refreshed = self
            .git
            .cmd(["update-index", "-q", "--refresh"])
            .dir(path)
            .timeout(READ)
            .writes()
            .run()
            .await;
        match refreshed {
            Ok(output) if output.ok() => {}
            Ok(output) => {
                tracing::debug!(path = %path.display(), stderr = %output.stderr, "index refresh failed");
            }
            Err(error) => tracing::debug!(path = %path.display(), %error, "index refresh failed"),
        }
    }

    async fn write_marker(&self, path: &Path, creation_id: &str) -> Result<()> {
        let (git_dir, _) = self.git_dirs(path).await?;
        let marker = git_dir.join(CREATION_MARKER);
        std::fs::write(&marker, creation_id)
            .map_err(|source| Error::io(format!("Cannot write {}", marker.display()), source))
    }

    /// The creation id a worktree carries, when it has one.
    pub(crate) async fn read_marker(&self, path: &Path) -> Option<String> {
        let (git_dir, _) = self.git_dirs(path).await.ok()?;
        let text = std::fs::read_to_string(git_dir.join(CREATION_MARKER)).ok()?;
        Some(text.trim().to_owned()).filter(|id| !id.is_empty())
    }

    /// The git folder of the checkout at `path` and the one its repository shares
    /// (`getGitCheckoutIdentity`).
    pub(crate) async fn git_dirs(&self, path: &Path) -> Result<(PathBuf, PathBuf)> {
        let text = self
            .git
            .cmd([
                "rev-parse",
                "--path-format=absolute",
                "--git-dir",
                "--git-common-dir",
            ])
            .dir(path)
            .text()
            .await?;
        let mut lines = text.lines();
        match (lines.next(), lines.next()) {
            (Some(git_dir), Some(common)) => Ok((PathBuf::from(git_dir), PathBuf::from(common))),
            _ => Err(GitError::Failed {
                command: "rev-parse".to_owned(),
                code: 0,
                stderr: "git did not name its folders".to_owned(),
            }
            .into()),
        }
    }

    /// Whether the checkout at `path` is a worktree of the repository at `repo`.
    pub(crate) async fn same_repository(&self, repo: &Path, path: &Path) -> Result<bool> {
        let (_, of_repo) = self.git_dirs(repo).await?;
        let (_, of_path) = self.git_dirs(path).await?;
        Ok(same_path(&of_repo, &of_path))
    }

    /// The worktrees git registers for `repo`. A list read while another process is adding a
    /// worktree can fail, so it is read again (the reference waits out the same race).
    pub(crate) async fn list_worktrees(&self, repo: &Path) -> Result<Vec<Registered>> {
        let output = wait_out_locks(|| {
            self.git
                .cmd(["worktree", "list", "--porcelain", "-z"])
                .dir(repo)
        })
        .await?;
        if !output.ok() {
            return Err(output.failure("worktree list").into());
        }
        Ok(parse_worktree_list(&output.stdout))
    }

    /// What git registers at `path`, if anything (`readWorktreeRegistration`).
    pub(crate) async fn registration_at(
        &self,
        repo: &Path,
        path: &Path,
    ) -> Result<Option<Registered>> {
        Ok(self
            .list_worktrees(repo)
            .await?
            .into_iter()
            .find(|registered| same_path(&registered.path, path)))
    }

    /// The branch the checkout is on; `None` for a detached `HEAD` (`getCurrentBranchStrict`).
    pub(crate) async fn current_branch(
        &self,
        path: &Path,
    ) -> std::result::Result<Option<String>, GitError> {
        let output = self
            .git
            .cmd(["symbolic-ref", "--quiet", "HEAD"])
            .dir(path)
            .run()
            .await?;
        match output.code {
            0 => {
                let reference = output.text();
                Ok(Some(
                    reference
                        .strip_prefix("refs/heads/")
                        .unwrap_or(&reference)
                        .to_owned(),
                ))
            }
            1 => Ok(None),
            _ => Err(output.failure("symbolic-ref")),
        }
    }

    /// The commit a local branch points at; `None` when there is no such branch.
    pub(crate) async fn branch_tip(
        &self,
        repo: &Path,
        branch: &str,
    ) -> std::result::Result<Option<String>, GitError> {
        let output = self
            .git
            .cmd(["rev-parse", "--verify", "--quiet"])
            .arg(format!("refs/heads/{branch}^{{commit}}"))
            .dir(repo)
            .run()
            .await?;
        match output.code {
            0 => Ok(Some(output.text())),
            1 => Ok(None),
            _ => Err(output.failure("rev-parse")),
        }
    }

    /// The commit the checkout's `HEAD` is on.
    pub(crate) async fn head_commit(&self, path: &Path) -> std::result::Result<String, GitError> {
        self.git
            .cmd(["rev-parse", "--verify", "HEAD^{commit}"])
            .dir(path)
            .text()
            .await
    }

    /// Whether the repository has the commit.
    pub(crate) async fn commit_exists(
        &self,
        repo: &Path,
        commit: &str,
    ) -> std::result::Result<bool, GitError> {
        let output = self
            .git
            .cmd(["rev-parse", "--verify", "--quiet"])
            .arg(format!("{commit}^{{commit}}"))
            .dir(repo)
            .run()
            .await?;
        Ok(output.ok())
    }

    /// Whether the working tree holds anything no commit keeps, untracked files included
    /// (`hasUncommittedChangesStrict`).
    pub(crate) async fn has_uncommitted_changes(
        &self,
        path: &Path,
    ) -> std::result::Result<bool, GitError> {
        let output = self
            .git
            .cmd([
                "status",
                "--porcelain=v1",
                "-z",
                "--untracked-files=all",
                "--ignore-submodules=none",
            ])
            .dir(path)
            .timeout(OPERATION)
            .ok()
            .await?;
        Ok(!output.stdout.is_empty())
    }
}

/// What cutting a branch established.
#[derive(Debug, Default)]
pub(crate) struct Cut {
    base_branch: Option<String>,
    branch_created: bool,
    cut_from: Option<String>,
}

fn setup_lock(creation_id: &str) -> String {
    format!("{SETUP_LOCK_PREFIX}: {creation_id}")
}

/// The first twelve characters of a commit id, as the reference shortens one in a message.
pub(crate) fn short(commit: &str) -> &str {
    commit.get(..12).unwrap_or(commit)
}

/// Whether `path` is a checkout: a directory with a `.git` entry (`worktreeExists`).
pub(crate) fn worktree_exists(path: &Path) -> bool {
    path.is_dir() && std::fs::symlink_metadata(path.join(".git")).is_ok()
}

/// Read `git worktree list --porcelain -z`: attributes end with NUL, and an empty one ends
/// a worktree's record.
fn parse_worktree_list(stdout: &[u8]) -> Vec<Registered> {
    let mut all = Vec::new();
    let mut current: Option<Registered> = None;
    for field in stdout.split(|byte| *byte == 0) {
        let field = String::from_utf8_lossy(field);
        if field.is_empty() {
            all.extend(current.take());
            continue;
        }
        let (key, value) = field.split_once(' ').unwrap_or((&*field, ""));
        match key {
            "worktree" => {
                all.extend(current.take());
                current = Some(Registered {
                    path: PathBuf::from(value),
                    branch: None,
                    locked: None,
                });
            }
            "branch" => {
                if let Some(entry) = current.as_mut() {
                    entry.branch = Some(
                        value
                            .strip_prefix("refs/heads/")
                            .unwrap_or(value)
                            .to_owned(),
                    );
                }
            }
            "locked" => {
                if let Some(entry) = current.as_mut() {
                    entry.locked = Some(value.to_owned());
                }
            }
            _ => {}
        }
    }
    all.extend(current);
    all
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_worktree_list_is_read_by_records() {
        let stdout = b"worktree /srv/source\0HEAD 1111\0branch refs/heads/main\0\0\
worktree /srv/worktrees/foundry/task-a\0HEAD 2222\0branch refs/heads/foundry/task-a\0locked foundry: worktree setup in progress: abc\0\0\
worktree /srv/worktrees/detached\0HEAD 3333\0detached\0locked\0\0";
        let listed = parse_worktree_list(stdout);
        assert_eq!(listed.len(), 3);
        assert_eq!(listed[0].branch.as_deref(), Some("main"));
        assert_eq!(listed[0].locked, None);
        assert_eq!(
            listed[1].path,
            PathBuf::from("/srv/worktrees/foundry/task-a")
        );
        assert_eq!(listed[1].branch.as_deref(), Some("foundry/task-a"));
        assert_eq!(
            listed[1].locked.as_deref(),
            Some("foundry: worktree setup in progress: abc")
        );
        assert_eq!(listed[2].branch, None);
        assert_eq!(listed[2].locked.as_deref(), Some(""));
    }

    #[test]
    fn a_commit_is_shortened_to_twelve_characters() {
        assert_eq!(short("0123456789abcdef0123"), "0123456789ab");
        assert_eq!(short("0123"), "0123");
    }
}
