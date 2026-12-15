use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::checkouts::SharedWorktrees;
use crate::credentials::{Credentials, HttpUrl, scrub_urls, select};
use crate::error::{Error, RefusalKind, Result};
use crate::git::{CLONE, NETWORK, OPERATION, wait_out_locks, with_retry};
use crate::layout::{parse_owner_repo, project_identity, same_path};

/// A registered project, with the fields of the original codebase row so a stored record reads
/// the same.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Project {
    /// `owner/repository` when the remote reads as one, else the checkout's folder name.
    pub name: String,
    /// The URL of the remote the project fetches from; `None` for a repository without one.
    pub repository_url: Option<String>,
    /// The project's checkout: the clone under the workspaces, or the local path registered
    /// in place.
    pub default_cwd: PathBuf,
    /// The base branch chosen at registration. `None` follows the remote's default branch.
    pub default_branch: Option<String>,
}

/// A landing branch already advertised by the remote, or created at a specific commit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LandingBranch {
    /// Name of the selected remote.
    pub remote: String,
    /// Only present when this call created the branch.
    pub created: Option<String>,
}

/// A request to register a project.
#[derive(Debug, Clone, Copy)]
pub struct RegisterProject<'a> {
    /// A clone URL, or a local path (absolute, or starting with `~` or `.`).
    pub source: &'a str,
    /// The base branch to record, when the remote's default is not the one to use.
    pub base_branch: Option<&'a str>,
}

/// What registering a project did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Registration {
    /// The project to record.
    pub project: Project,
    /// This call cloned the repository. `false` for a local path, and for a clone that was
    /// already in place.
    pub cloned: bool,
}

/// The branches a remote advertises.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteBranches {
    /// The branch the remote's `HEAD` names, when it says so.
    pub default_branch: Option<String>,
    /// Every branch it has.
    pub branches: Vec<String>,
}

/// The commit of a base branch, read when a start is prepared. A worktree created with it is
/// cut from exactly this commit, whatever the branch has become since.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BaseCommit {
    /// The remote the branch was fetched from; `None` for a repository without a remote.
    pub remote: Option<String>,
    /// The base branch.
    pub branch: String,
    /// Its commit.
    pub commit: String,
}

/// The remote a repository's branches are fetched from.
pub(crate) enum RemoteChoice {
    /// The repository has no remote.
    None,
    /// `origin`, or the only remote there is.
    Named(String),
    /// Several remotes and none is `origin`.
    Ambiguous(Vec<String>),
}

/// What asking a remote for its branches gave.
pub(crate) enum Advertisement {
    Available(RemoteBranches),
    /// The remote did not answer; the text is git's.
    Unavailable(String),
}

impl SharedWorktrees {
    pub(crate) async fn register_project(
        &self,
        request: RegisterProject<'_>,
    ) -> Result<Registration> {
        let source = request.source.trim();
        if source.is_empty() || source.starts_with('-') {
            return Err(Error::refused(
                RefusalKind::InvalidSource,
                "A repository URL or a local path is required.",
            ));
        }
        let base_branch = match request.base_branch.map(str::trim) {
            Some(branch) if !branch.is_empty() => {
                self.validate_branch(branch).await?;
                Some(branch.to_owned())
            }
            _ => None,
        };
        match local_source(source) {
            Some(path) => self.register_local(&path, base_branch).await,
            None => self.register_clone(source, base_branch).await,
        }
    }

    /// Register a checkout where it is: it is never copied (`registerRepository`).
    async fn register_local(
        &self,
        path: &Path,
        base_branch: Option<String>,
    ) -> Result<Registration> {
        let not_a_repository = || {
            Error::refused(
                RefusalKind::NotARepository,
                format!("Path is not a git repository: {}", path.display()),
            )
        };
        let path = std::fs::canonicalize(path).map_err(|_| not_a_repository())?;
        let probe = self
            .git
            .cmd(["rev-parse", "--git-dir"])
            .dir(&path)
            .run()
            .await?;
        if !probe.ok() {
            return Err(not_a_repository());
        }
        let repository_url = match self.remote_choice(&path).await? {
            RemoteChoice::Named(remote) => self.remote_url(&path, &remote).await?,
            RemoteChoice::None | RemoteChoice::Ambiguous(_) => None,
        };
        let name = repository_url
            .as_deref()
            .and_then(remote_name)
            .unwrap_or_else(|| folder_name(&path));
        let (owner, repository) = project_identity(&name, &path);
        let root = self.layout.project_root(&owner, &repository);
        make_dir(&root.join("worktrees"))?;
        link_source(&self.layout.source(&owner, &repository), &path)?;
        Ok(Registration {
            project: Project {
                name,
                repository_url: repository_url.as_deref().map(scrub_urls),
                default_cwd: path,
                default_branch: base_branch,
            },
            cloned: false,
        })
    }

    /// Clone `source` under the workspaces, or find the clone already there
    /// (`cloneRepository` in the reference's handler).
    async fn register_clone(
        &self,
        source: &str,
        base_branch: Option<String>,
    ) -> Result<Registration> {
        let url = validate_clone_url(source)?;
        let url = url.trim_end_matches('/').to_owned();
        let (owner, repository) = clone_identity(&url)?;
        let target = self.layout.source(&owner, &repository);
        let project = Project {
            name: format!("{owner}/{repository}"),
            repository_url: Some(url.clone()),
            default_cwd: target.clone(),
            default_branch: base_branch,
        };
        if std::fs::symlink_metadata(&target).is_ok() {
            if self.is_clone_of(&target, &url).await {
                make_dir(
                    &self
                        .layout
                        .project_root(&owner, &repository)
                        .join("worktrees"),
                )?;
                return Ok(Registration {
                    project,
                    cloned: false,
                });
            }
            return Err(Error::refused(
                RefusalKind::PathExists,
                format!(
                    "Directory already exists: {}\n\nIt does not hold a clone of {url}. Remove the directory and register the project again.",
                    target.display()
                ),
            ));
        }
        make_dir(
            &self
                .layout
                .project_root(&owner, &repository)
                .join("worktrees"),
        )?;
        let output = self
            .git
            .cmd(["clone", "--"])
            .arg(&url)
            .arg(&target)
            .auth(select(&self.credentials, &url))
            .timeout(CLONE)
            .writes()
            .run()
            .await;
        let failure = match output {
            Ok(output) if output.ok() => {
                return Ok(Registration {
                    project,
                    cloned: true,
                });
            }
            Ok(output) => clone_failure(&output.stderr),
            Err(error) => error.to_string(),
        };
        // Whatever a failed clone left is this call's own: nothing was there before it.
        let _ = std::fs::remove_dir_all(&target);
        Err(Error::refused(
            RefusalKind::CloneFailed,
            format!("Failed to clone repository: {failure}"),
        ))
    }

    pub(crate) async fn verify_registered_origin(&self, project: &Project) -> Result<()> {
        let path = self.checkout_of(project)?;
        let valid = match (
            project.repository_url.as_deref(),
            self.remote_choice(path).await?,
        ) {
            (None, RemoteChoice::None) => true,
            (Some(expected), RemoteChoice::Named(remote)) => {
                let fetch = self
                    .git
                    .cmd(["remote", "get-url", "--all", "--", &remote])
                    .dir(path)
                    .text()
                    .await?;
                let push = self
                    .git
                    .cmd(["remote", "get-url", "--push", "--all", "--", &remote])
                    .dir(path)
                    .text()
                    .await?;
                [fetch, push].iter().all(|list| {
                    !list.trim().is_empty() && list.lines().all(|url| same_remote(url, expected))
                })
            }
            _ => false,
        };
        if !valid {
            return Err(Error::refused(
                RefusalKind::InvalidSource,
                "Repository origin differs from the registered project",
            ));
        }
        Ok(())
    }

    /// Whether `path` is a checkout whose remote is `url`.
    async fn is_clone_of(&self, path: &Path, url: &str) -> bool {
        let Ok(RemoteChoice::Named(remote)) = self.remote_choice(path).await else {
            return false;
        };
        match self.remote_url(path, &remote).await {
            Ok(Some(existing)) => same_remote(&existing, url),
            _ => false,
        }
    }

    /// The remote to use: `origin` when present, else the only one (`getDefaultRemote`).
    pub(crate) async fn remote_choice(&self, repo: &Path) -> Result<RemoteChoice> {
        let listed = self.git.cmd(["remote"]).dir(repo).text().await?;
        let mut names: Vec<String> = listed
            .lines()
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .map(str::to_owned)
            .collect();
        if names.iter().any(|name| name == "origin") {
            return Ok(RemoteChoice::Named("origin".to_owned()));
        }
        Ok(match names.len() {
            0 => RemoteChoice::None,
            1 => RemoteChoice::Named(names.remove(0)),
            _ => RemoteChoice::Ambiguous(names),
        })
    }

    /// The remote a worktree starts from; `None` for a repository without a remote
    /// (`resolveRemote` in the workflow contract).
    pub(crate) async fn start_remote(&self, repo: &Path) -> Result<Option<String>> {
        match self.remote_choice(repo).await? {
            RemoteChoice::None => Ok(None),
            RemoteChoice::Named(remote) => Ok(Some(remote)),
            RemoteChoice::Ambiguous(names) => Err(Error::refused(
                RefusalKind::RemoteAmbiguous,
                format!(
                    "Cannot determine git remote for {}: no 'origin' remote found and multiple remotes exist ({}). Name one of them 'origin'.",
                    repo.display(),
                    names.join(", ")
                ),
            )),
        }
    }

    /// The URL `remote` is fetched from, with `insteadOf` rewrites applied.
    pub(crate) async fn remote_url(&self, repo: &Path, remote: &str) -> Result<Option<String>> {
        let output = self
            .git
            .cmd(["remote", "get-url", "--", remote])
            .dir(repo)
            .run()
            .await?;
        Ok(output
            .ok()
            .then(|| output.text())
            .filter(|url| !url.is_empty()))
    }

    /// The credentials to offer when talking to `remote`: only those whose origin is the one
    /// the remote's URL names. A remote of any other kind gets none, so the secret is not
    /// even in the environment of that `git`.
    pub(crate) async fn auth_for(&self, repo: &Path, remote: &str) -> Option<&Credentials> {
        let url = self.remote_url(repo, remote).await.ok()??;
        select(&self.credentials, &url)
    }

    /// Ask `remote` for its branches and its default one. The answer comes from the remote
    /// itself, so a renamed default never depends on a cached `HEAD` (`inspectRemoteBranches`).
    pub(crate) async fn inspect_remote(&self, repo: &Path, remote: &str) -> Result<Advertisement> {
        let output = self
            .git
            .cmd([
                "ls-remote",
                "--symref",
                "--quiet",
                "--",
                remote,
                "HEAD",
                "refs/heads/*",
            ])
            .dir(repo)
            .auth(self.auth_for(repo, remote).await)
            .run()
            .await;
        Ok(match output {
            Ok(output) if output.ok() => {
                Advertisement::Available(parse_advertisement(&output.text()))
            }
            Ok(output) => Advertisement::Unavailable(output.stderr),
            Err(error) => Advertisement::Unavailable(error.to_string()),
        })
    }

    pub(crate) async fn list_remote_branches(&self, project: &Project) -> Result<RemoteBranches> {
        let repo = self.checkout_of(project)?;
        let Some(remote) = self.start_remote(repo).await? else {
            return self.local_branches(repo).await;
        };
        match self.inspect_remote(repo, &remote).await? {
            Advertisement::Available(branches) => Ok(branches),
            Advertisement::Unavailable(evidence) => Err(Error::refused(
                RefusalKind::DefaultBranchMissing,
                format!("Cannot read the branches of remote '{remote}': {evidence}"),
            )),
        }
    }

    /// A repository without a remote is its own: its branches and the one it is on.
    async fn local_branches(&self, repo: &Path) -> Result<RemoteBranches> {
        let listed = self
            .git
            .cmd(["for-each-ref", "--format=%(refname:strip=2)", "refs/heads"])
            .dir(repo)
            .text()
            .await?;
        let current = self
            .git
            .cmd(["symbolic-ref", "--quiet", "--short", "HEAD"])
            .dir(repo)
            .run()
            .await?;
        Ok(RemoteBranches {
            default_branch: current
                .ok()
                .then(|| current.text())
                .filter(|b| !b.is_empty()),
            branches: listed.lines().map(str::to_owned).collect(),
        })
    }

    pub(crate) async fn read_remote_repository(&self, project: &Project) -> Result<Option<String>> {
        let repo = self.checkout_of(project)?;
        let RemoteChoice::Named(remote) = self.remote_choice(repo).await? else {
            return Ok(None);
        };
        Ok(self
            .remote_url(repo, &remote)
            .await?
            .as_deref()
            .and_then(remote_name)
            .filter(|name| parse_owner_repo(name).is_some()))
    }

    /// The project's checkout, which must be there.
    pub(crate) fn checkout_of<'p>(&self, project: &'p Project) -> Result<&'p Path> {
        if project.default_cwd.is_dir() {
            Ok(&project.default_cwd)
        } else {
            Err(Error::refused(
                RefusalKind::NotARepository,
                format!(
                    "The checkout of project '{}' is not at {}.",
                    project.name,
                    project.default_cwd.display()
                ),
            ))
        }
    }

    /// Refuse a name git would not take as a branch (`validateBranchName`).
    pub(crate) async fn validate_branch(&self, branch: &str) -> Result<()> {
        let invalid = || {
            Error::refused(
                RefusalKind::InvalidBranch,
                format!("Invalid base branch '{branch}'"),
            )
        };
        if branch.trim().is_empty() || branch != branch.trim() || branch.starts_with('-') {
            return Err(invalid());
        }
        let output = self
            .git
            .cmd(["check-ref-format", "--branch", branch])
            .run()
            .await?;
        if output.ok() && output.text() == branch {
            Ok(())
        } else {
            Err(invalid())
        }
    }

    // core/src/workflows/item-landing.ts. An empty lease never moves an existing ref.
    pub(crate) async fn landing_branch(
        &self,
        project: &Project,
        branch: &str,
        from: Option<&str>,
    ) -> Result<Option<LandingBranch>> {
        self.validate_branch(branch).await?;
        let Some(start) = from else { return Ok(None) };
        let repo = self.checkout_of(project)?;
        let _lock = self.hold(repo).await;
        let remote = self.start_remote(repo).await?.ok_or_else(|| {
            Error::refused(RefusalKind::BaseBranchMissing, "The project has no remote")
        })?;
        let exists = || async {
            self.list_remote_branches(project)
                .await
                .map(|r| r.branches.iter().any(|b| b == branch))
        };
        if exists().await? {
            return Ok(Some(LandingBranch {
                remote,
                created: None,
            }));
        }
        let auth = self.auth_for(repo, &remote).await;
        let fetched = with_retry(|| {
            self.git
                .cmd(["fetch", "--no-tags", "--", &remote])
                .dir(repo)
                .auth(auth)
                .timeout(NETWORK)
                .writes()
        })
        .await?;
        if !fetched.ok() {
            return Err(fetched.failure("fetch").into());
        }
        let commit = self
            .git
            .cmd([
                "rev-parse",
                "--verify",
                "--end-of-options",
                &format!("{start}^{{commit}}"),
            ])
            .dir(repo)
            .text()
            .await?;
        let name = format!("refs/heads/{branch}");
        let result = self
            .git
            .cmd([
                "push",
                "--porcelain",
                &format!("--force-with-lease={name}:"),
                "--",
                &remote,
                &format!("{commit}:{name}"),
            ])
            .dir(repo)
            .auth(auth)
            .timeout(NETWORK)
            .writes()
            .run()
            .await?;
        if result.ok() {
            return Ok(Some(LandingBranch {
                remote,
                created: Some(commit),
            }));
        }
        if exists().await? {
            return Ok(Some(LandingBranch {
                remote,
                created: None,
            }));
        }
        Err(result.failure("push").into())
    }

    /// Fetch one branch of `remote` into its tracking ref.
    pub(crate) async fn fetch_branch(&self, repo: &Path, remote: &str, branch: &str) -> Result<()> {
        let refspec = format!("+refs/heads/{branch}:refs/remotes/{remote}/{branch}");
        let auth = self.auth_for(repo, remote).await;
        let output = with_retry(|| {
            self.git
                .cmd(["fetch", "--", remote, refspec.as_str()])
                .dir(repo)
                .auth(auth)
                .timeout(NETWORK)
                .writes()
        })
        .await?;
        if output.ok() {
            Ok(())
        } else {
            Err(output.failure("fetch").into())
        }
    }

    /// Fetch the base branch into its tracking ref, naming a failure as the reference does:
    /// a configured branch the remote does not have is told apart from a remote that cannot
    /// be reached (`ConfiguredBaseBranchNotFoundError`, `syncWorkspaceBeforeCreate`).
    pub(crate) async fn fetch_base_branch(
        &self,
        repo: &Path,
        remote: &str,
        branch: &str,
        configured: bool,
    ) -> Result<()> {
        let Err(error) = self.fetch_branch(repo, remote, branch).await else {
            return Ok(());
        };
        if configured
            && let Advertisement::Available(advertised) = self.inspect_remote(repo, remote).await?
            && !advertised.branches.iter().any(|name| name == branch)
        {
            return Err(Error::refused(
                RefusalKind::BaseBranchMissing,
                format!(
                    "Configured base branch '{branch}' not found on remote '{remote}'. Create the branch, or change the base branch of the project or of the item."
                ),
            ));
        }
        Err(Error::refused(
            RefusalKind::BaseBranchMissing,
            format!(
                "Failed to fetch base branch from '{remote}': {error}. Check your network connection and remote configuration."
            ),
        ))
    }

    /// Bring the checkout up to `remote`'s `branch`: fetch it, and for a clone the engine
    /// manages, reset the clone onto it. A checkout registered in place is only fetched
    /// (`syncWorkspace` and `syncWorkspaceBeforeCreate`). The caller holds the repository.
    pub(crate) async fn sync(
        &self,
        repo: &Path,
        remote: &str,
        branch: &str,
        configured: bool,
    ) -> Result<()> {
        self.fetch_base_branch(repo, remote, branch, configured)
            .await?;
        if !self.layout.manages(repo) {
            return Ok(());
        }
        let target = format!("{remote}/{branch}");
        let output = wait_out_locks(|| {
            self.git
                .cmd(["reset", "--hard", target.as_str()])
                .dir(repo)
                .timeout(OPERATION)
                .writes()
        })
        .await?;
        if output.ok() {
            Ok(())
        } else {
            Err(output.failure("reset").into())
        }
    }

    /// The branch a start is based on, when nothing else names one: `base`, else the
    /// project's recorded default.
    pub(crate) fn preferred_base<'b>(
        project: &'b Project,
        base: Option<&'b str>,
    ) -> Option<&'b str> {
        base.or(project.default_branch.as_deref())
            .map(str::trim)
            .filter(|branch| !branch.is_empty())
    }

    /// The default branch `remote` advertises (`getDefaultBranch`).
    pub(crate) async fn default_branch_of(&self, repo: &Path, remote: &str) -> Result<String> {
        let reason = match self.inspect_remote(repo, remote).await? {
            Advertisement::Available(RemoteBranches {
                default_branch: Some(branch),
                ..
            }) => return Ok(branch),
            Advertisement::Available(_) => format!("{remote}/HEAD is not known"),
            Advertisement::Unavailable(evidence) => evidence,
        };
        Err(Error::refused(
            RefusalKind::DefaultBranchMissing,
            format!(
                "Cannot detect default branch for {}: {reason}. Record a base branch on the project.",
                repo.display()
            ),
        ))
    }

    /// The base of a repository with no remote: the configured branch when one is set, else
    /// the branch the checkout is on. Nothing is fetched (`resolveLocalBase`).
    pub(crate) async fn local_base(&self, repo: &Path, preferred: Option<&str>) -> Result<String> {
        if let Some(branch) = preferred {
            if self.branch_tip(repo, branch).await?.is_none() {
                return Err(Error::refused(
                    RefusalKind::BaseBranchMissing,
                    format!(
                        "Base branch '{branch}' does not exist in {}, which has no git remote. Create the branch, or change the base branch of the project.",
                        repo.display()
                    ),
                ));
            }
            return Ok(branch.to_owned());
        }
        let current = self
            .git
            .cmd(["symbolic-ref", "--quiet", "--short", "HEAD"])
            .dir(repo)
            .run()
            .await?;
        let current = if current.ok() {
            current.text()
        } else {
            String::new()
        };
        if current.is_empty() {
            return Err(Error::refused(
                RefusalKind::NoLocalBase,
                format!(
                    "Cannot choose a base for a worktree of {}: it has no git remote and HEAD is detached. Check out a branch, or record a base branch on the project.",
                    repo.display()
                ),
            ));
        }
        if self.branch_tip(repo, &current).await?.is_none() {
            return Err(Error::refused(
                RefusalKind::NoLocalBase,
                format!(
                    "Cannot create a worktree for {}: the current branch '{current}' has no commit yet. Commit once, or record a base branch on the project.",
                    repo.display()
                ),
            ));
        }
        Ok(current)
    }

    /// Fetch the base branch and read its commit, as the reference does when it prepares a
    /// start (`fetchBase`). The base is `base` (the branch the item lands on) when given, else
    /// the project's recorded branch, else the remote's default branch; without a remote, the
    /// recorded branch, else the branch the checkout is on.
    pub(crate) async fn fetch_base_commit(
        &self,
        project: &Project,
        base: Option<&str>,
    ) -> Result<BaseCommit> {
        let repo = self.checkout_of(project)?;
        let preferred = Self::preferred_base(project, base);
        if let Some(branch) = preferred {
            self.validate_branch(branch).await?;
        }
        let Some(remote) = self.start_remote(repo).await? else {
            let branch = self.local_base(repo, preferred).await?;
            let commit = self
                .read_base(repo, &format!("refs/heads/{branch}"))
                .await?;
            return Ok(BaseCommit {
                remote: None,
                branch,
                commit,
            });
        };
        let branch = match preferred {
            Some(branch) => branch.to_owned(),
            None => self.default_branch_of(repo, &remote).await?,
        };
        let _held = self.hold(repo).await;
        self.fetch_base_branch(repo, &remote, &branch, preferred.is_some())
            .await?;
        let commit = self
            .read_base(repo, &format!("refs/remotes/{remote}/{branch}"))
            .await?;
        Ok(BaseCommit {
            remote: Some(remote),
            branch,
            commit,
        })
    }

    async fn read_base(&self, repo: &Path, reference: &str) -> Result<String> {
        let output = self
            .git
            .cmd(["rev-parse", "--verify", "--quiet"])
            .arg(format!("{reference}^{{commit}}"))
            .dir(repo)
            .run()
            .await?;
        if output.ok() {
            Ok(output.text())
        } else {
            Err(Error::refused(
                RefusalKind::BaseBranchMissing,
                format!(
                    "Cannot read {reference}, the base branch of this start: it names no commit."
                ),
            ))
        }
    }
}

/// A source that is a path on this machine: absolute, or starting with `~` or `.`
/// (`localCloneSource`).
fn local_source(source: &str) -> Option<PathBuf> {
    if let Some(rest) = source.strip_prefix('~') {
        let home = std::env::var_os("HOME").map(PathBuf::from)?;
        return Some(home.join(rest.trim_start_matches('/')));
    }
    let path = Path::new(source);
    if path.is_absolute() {
        return Some(path.to_path_buf());
    }
    if source.starts_with('.') {
        return Some(std::env::current_dir().ok()?.join(path));
    }
    None
}

/// `git@host:path` and a bare `host/path` read as HTTPS URLs; anything else is kept
/// (`normalizeCloneSource`).
fn normalize_clone_source(source: &str) -> String {
    if source.starts_with(['/', '~', '.']) {
        return source.to_owned();
    }
    if let Some(rest) = source.strip_prefix("git@")
        && let Some((host, path)) = rest.split_once(':')
        && !host.is_empty()
        && !path.is_empty()
    {
        return format!("https://{host}/{path}");
    }
    let Some(first_slash) = source.find('/') else {
        return source.to_owned();
    };
    if source.contains("://") {
        return source.to_owned();
    }
    let authority = &source[..first_slash];
    if is_bare_host(authority) {
        format!("https://{source}")
    } else {
        source.to_owned()
    }
}

fn is_bare_host(authority: &str) -> bool {
    if authority == "localhost" || authority.contains('.') {
        return true;
    }
    let numeric = |port: &str| !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit());
    if let Some(rest) = authority.strip_prefix('[') {
        return match rest.split_once(']') {
            Some((inside, "")) => !inside.is_empty(),
            Some((inside, after)) => {
                !inside.is_empty() && after.strip_prefix(':').is_some_and(numeric)
            }
            None => false,
        };
    }
    match authority.split_once(':') {
        Some((host, port)) => !host.is_empty() && !host.contains(':') && numeric(port),
        None => false,
    }
}

/// The URL to clone, or why it is refused (`validateCloneUrl`). An HTTP(S) URL must be well
/// formed, without a query or fragment, and must not carry credentials. Any other source
/// goes to git as written.
fn validate_clone_url(source: &str) -> Result<String> {
    let url = normalize_clone_source(source);
    let lower = url.to_ascii_lowercase();
    if !(lower.starts_with("http:") || lower.starts_with("https:")) {
        return Ok(url);
    }
    let invalid = |message: &str| Error::refused(RefusalKind::InvalidSource, message);
    let Some(parsed) = HttpUrl::parse(&url) else {
        return Err(invalid("Invalid HTTP(S) repository URL"));
    };
    if parsed.userinfo {
        return Err(invalid("Repository URL must not include credentials"));
    }
    if parsed.extra {
        return Err(invalid("Invalid HTTP(S) repository URL"));
    }
    Ok(url)
}

/// The owner and repository a clone is filed under: the last two segments of its URL, with
/// `.git` dropped (`deriveRepoCloneTarget`). The reference takes any two segments; this
/// refuses ones that would not be plain folder names.
fn clone_identity(url: &str) -> Result<(String, String)> {
    let name = remote_name(url).unwrap_or_default();
    match parse_owner_repo(&name) {
        Some((owner, repository)) => Ok((owner.to_owned(), repository.to_owned())),
        None => Err(Error::refused(
            RefusalKind::InvalidSource,
            format!(
                "Cannot read an owner and a repository name from '{}'.",
                scrub_urls(url)
            ),
        )),
    }
}

/// `owner/repository` as the last two segments of a remote URL (`registrationName`).
pub(crate) fn remote_name(url: &str) -> Option<String> {
    let cleaned = url.trim().trim_end_matches('/');
    let cleaned = cleaned.strip_suffix(".git").unwrap_or(cleaned);
    let working = match cleaned
        .strip_prefix("git@")
        .and_then(|rest| rest.split_once(':'))
    {
        Some((host, path)) => format!("https://{host}/{path}"),
        None => cleaned.to_owned(),
    };
    let mut parts = working.rsplit('/');
    let repository = parts.next().filter(|part| !part.is_empty())?;
    let owner = parts.next().filter(|part| !part.is_empty())?;
    Some(format!("{owner}/{repository}"))
}

/// Whether two remote URLs name the same repository, a trailing `/` or `.git` aside.
fn same_remote(a: &str, b: &str) -> bool {
    let clean = |url: &str| {
        let url = url.trim().trim_end_matches('/');
        url.strip_suffix(".git").unwrap_or(url).to_owned()
    };
    clean(a) == clean(b)
}

fn folder_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "repository".to_owned())
}

/// Why a clone failed, in the reference's words. Git reports these causes only as lines on
/// standard error; whole lines are matched so a URL or a path cannot change the answer.
fn clone_failure(stderr: &str) -> String {
    let lines = || stderr.lines().map(str::trim_end);
    let not_found = lines().any(|line| {
        (line.starts_with("fatal: repository '") && line.ends_with("' not found"))
            || line == "ERROR: Repository not found."
    });
    if not_found {
        return "Repository not found or unavailable. Check the URL and repository access."
            .to_owned();
    }
    let denied = lines().any(|line| {
        line.starts_with("fatal: Authentication failed for '")
            || line.starts_with("fatal: could not read Username for '")
            || line.starts_with("fatal: could not read Password for '")
            || line == "fatal: Could not read from remote repository."
            || (line.starts_with("fatal: ")
                && line.ends_with("The requested URL returned error: 403"))
    });
    if denied {
        return "Authentication failed. Check the configured forge token and repository access."
            .to_owned();
    }
    if lines().any(|line| line.ends_with(": No space left on device")) {
        return "No space left at the clone destination.".to_owned();
    }
    stderr.to_owned()
}

/// Read `ls-remote --symref` output: the branch `HEAD` names, and every branch
/// (`parseRemoteAdvertisement`). A default branch is reported only when `HEAD` also resolves
/// to a commit: an empty repository names a branch that does not exist yet.
fn parse_advertisement(stdout: &str) -> RemoteBranches {
    let is_object_id = |text: &str| !text.is_empty() && text.bytes().all(|b| b.is_ascii_hexdigit());
    let mut head = None;
    let mut head_has_commit = false;
    let mut branches = Vec::new();
    for line in stdout.lines() {
        let Some((value, reference)) = line.split_once('\t') else {
            continue;
        };
        if reference == "HEAD" {
            if let Some(branch) = value.strip_prefix("ref: refs/heads/") {
                head = Some(branch.to_owned());
            } else if is_object_id(value) {
                head_has_commit = true;
            }
        } else if let Some(branch) = reference.strip_prefix("refs/heads/")
            && is_object_id(value)
        {
            branches.push(branch.to_owned());
        }
    }
    RemoteBranches {
        default_branch: head.filter(|_| head_has_commit),
        branches,
    }
}

fn make_dir(path: &Path) -> Result<()> {
    std::fs::create_dir_all(path)
        .map_err(|source| Error::io(format!("Cannot create {}", path.display()), source))
}

/// Point the project's `source` at a checkout registered in place, so the project folder
/// has the same shape as a cloned one (`createProjectSourceSymlink`). A link already there
/// and pointing at the checkout is kept; anything else in its place is refused.
fn link_source(link: &Path, checkout: &Path) -> Result<()> {
    if same_path(link, checkout) {
        return Ok(());
    }
    if std::fs::symlink_metadata(link).is_ok() {
        return Err(Error::refused(
            RefusalKind::PathExists,
            format!(
                "{} is occupied and does not point at {}. Inspect it before registering the project again.",
                link.display(),
                checkout.display()
            ),
        ));
    }
    std::os::unix::fs::symlink(checkout, link)
        .map_err(|source| Error::io(format!("Cannot link {}", link.display()), source))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clone_sources_are_normalized_like_the_reference() {
        let cases = [
            (
                "git@github.com:acme/widgets.git",
                "https://github.com/acme/widgets.git",
            ),
            ("github.com/acme/widgets", "https://github.com/acme/widgets"),
            ("localhost/acme/widgets", "https://localhost/acme/widgets"),
            ("gitea:3000/acme/widgets", "https://gitea:3000/acme/widgets"),
            ("[::1]:3000/acme/widgets", "https://[::1]:3000/acme/widgets"),
            (
                "https://github.com/acme/widgets",
                "https://github.com/acme/widgets",
            ),
            (
                "file:///srv/git/acme/widgets.git",
                "file:///srv/git/acme/widgets.git",
            ),
            ("acme/widgets", "acme/widgets"),
            ("ssh://git@host/acme/widgets", "ssh://git@host/acme/widgets"),
        ];
        for (source, normalized) in cases {
            assert_eq!(normalize_clone_source(source), normalized, "{source}");
        }
    }

    #[test]
    fn http_urls_are_checked_and_others_pass() {
        let refusal = |source: &str| match validate_clone_url(source) {
            Err(Error::Refused { message, .. }) => message,
            other => panic!("{source} should be refused, got {other:?}"),
        };
        assert_eq!(
            refusal("https://me:secret@github.com/acme/widgets"),
            "Repository URL must not include credentials"
        );
        assert_eq!(
            refusal("https://github.com/acme/widgets?x=1"),
            "Invalid HTTP(S) repository URL"
        );
        assert_eq!(
            refusal("https://github.com/acme/widgets#main"),
            "Invalid HTTP(S) repository URL"
        );
        assert_eq!(
            refusal("https://github.com\\acme"),
            "Invalid HTTP(S) repository URL"
        );
        assert_eq!(
            refusal("https:github.com/acme"),
            "Invalid HTTP(S) repository URL"
        );
        assert_eq!(
            validate_clone_url("file:///srv/git/acme/widgets.git")
                .ok()
                .as_deref(),
            Some("file:///srv/git/acme/widgets.git")
        );
    }

    #[test]
    fn a_remote_reads_as_owner_and_repository() {
        let cases = [
            (
                "https://github.com/acme/palette-lab.git",
                Some("acme/palette-lab"),
            ),
            ("https://github.com/acme/widgets/", Some("acme/widgets")),
            ("git@github.com:acme/widgets.git", Some("acme/widgets")),
            ("file:///srv/git/acme/widgets.git", Some("acme/widgets")),
            ("/srv/git/acme/widgets", Some("acme/widgets")),
            ("widgets", None),
        ];
        for (url, name) in cases {
            assert_eq!(remote_name(url).as_deref(), name, "{url}");
        }
        assert!(clone_identity("https://example.test/../widgets").is_err());
        assert!(clone_identity("https://example.test/acme/wid gets").is_err());
        assert!(same_remote(
            "https://example.test/a/b.git",
            "https://example.test/a/b/"
        ));
    }

    #[test]
    fn clone_failures_are_named_like_the_reference() {
        assert_eq!(
            clone_failure(
                "Cloning into 'x'...\nfatal: repository 'https://example.test/a/b/' not found"
            ),
            "Repository not found or unavailable. Check the URL and repository access."
        );
        assert_eq!(
            clone_failure(
                "fatal: could not read Username for 'https://example.test': terminal prompts disabled"
            ),
            "Authentication failed. Check the configured forge token and repository access."
        );
        assert_eq!(
            clone_failure(
                "fatal: unable to access 'https://example.test/a/': The requested URL returned error: 403"
            ),
            "Authentication failed. Check the configured forge token and repository access."
        );
        assert_eq!(
            clone_failure("fatal: write error: No space left on device"),
            "No space left at the clone destination."
        );
        assert_eq!(
            clone_failure("fatal: something else"),
            "fatal: something else"
        );
    }

    #[test]
    fn the_default_branch_needs_a_commit_behind_head() {
        let advertised = parse_advertisement(
            "ref: refs/heads/main\tHEAD\n0123abcd\tHEAD\n0123abcd\trefs/heads/main\n4567cdef\trefs/heads/feature/x\n",
        );
        assert_eq!(advertised.default_branch.as_deref(), Some("main"));
        assert_eq!(advertised.branches, ["main", "feature/x"]);
        let empty = parse_advertisement("ref: refs/heads/main\tHEAD\n");
        assert_eq!(empty.default_branch, None);
        assert!(empty.branches.is_empty());
    }
}
