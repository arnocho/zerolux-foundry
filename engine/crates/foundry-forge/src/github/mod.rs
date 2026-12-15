mod api;
mod checks;
mod outcome;
mod overview;
mod pulls;
mod reads;
mod reviews;
mod wire;
mod workitems;
mod writes;

use std::time::{Duration, Instant};

use uuid::Uuid;

use crate::credentials::{Credential, CredentialEnv, Secret};
use crate::error::{ErrorKind, Fault, ForgeError, ForgeFailure, Stop};
use crate::forge::{
    CallContext, CheckAnswer, CheckPassed, CheckRefusal, Forge, ForgeAnswer, ForgeFuture,
};
use crate::model::{
    Applied, AuditTarget, ForgeRequest, ForgeValue, MutationTarget, PluginIdentity, PrSelector,
    Resolution,
};
use crate::remote::{parse_remote, parse_subject_url, remote_host};
use crate::request::{CheckRequest, CheckTarget, OPERATIONS};

use api::{Api, Endpoints, Phase};
use outcome::{Mutation, Observed};

/// The host this engine serves.
pub const GITHUB_HOST: &str = "github.com";

/// GitHub's REST root.
const GITHUB_API: &str = "https://api.github.com";

/// How long one attempt of an operation may take, as Legacy gives its plugin process
/// (`FORGE_PLUGIN_TIMEOUT_MS`).
const ATTEMPT_TIMEOUT: Duration = Duration::from_secs(30);

/// How long the branch-policy read of `checks.state` may take (`POLICY_READ_TIMEOUT_MS`), so
/// a slow policy endpoint costs `required`, never the check facts.
const POLICY_TIMEOUT: Duration = Duration::from_secs(10);

/// The waits before each repeat of a read; their count is the number of repeats.
const READ_RETRY_DELAYS: [Duration; 3] = [
    Duration::from_secs(1),
    Duration::from_secs(2),
    Duration::from_secs(4),
];

/// A head no pull request uses: `forge check` asks for its pull request, which GitHub
/// answers with none when the credential may read the repository's pull requests. the original
/// name is kept so both engines make the same read.
const ACCESS_READ_HEAD: &str = "foundry-forge-check";

/// Capabilities the original GitHub plugin advertises beside its operations, which `forge check`
/// may be asked about.
const EXTRA_CAPABILITIES: [&str; 2] = ["resolve:subject", "pr.view:any-state"];

/// Where GitHub is and which token reaches it. Everything but the token has a default; a
/// test points the API at the fake server and shortens the waits.
#[derive(Debug, Clone)]
pub struct GithubConfig {
    host: String,
    endpoints: Endpoints,
    credentials: CredentialEnv,
    attempt_timeout: Duration,
    policy_timeout: Duration,
    retry_delays: Vec<Duration>,
}

impl GithubConfig {
    /// github.com with the given token environment.
    pub fn new(credentials: CredentialEnv) -> Self {
        Self {
            host: GITHUB_HOST.to_owned(),
            endpoints: Endpoints {
                rest: GITHUB_API.to_owned(),
                graphql: format!("{GITHUB_API}/graphql"),
            },
            credentials,
            attempt_timeout: ATTEMPT_TIMEOUT,
            policy_timeout: POLICY_TIMEOUT,
            retry_delays: READ_RETRY_DELAYS.to_vec(),
        }
    }

    /// github.com with the token variables of this process's environment.
    pub fn from_process() -> Self {
        let credentials = CredentialEnv::from_process();
        // Test children include the pack's own CLI shims. Use a loopback fixture
        // in place of a credential. Never forward a real secret to the fake.
        #[cfg(feature = "testing")]
        if let Credential::Selected { token, .. } = credentials.select()
            && let Some(local) = crate::testing::process_fake(token.expose())
        {
            return local;
        }
        Self::new(credentials)
    }

    /// Reach the API at `base` instead of `https://api.github.com`: REST under `base`,
    /// GraphQL at `base/graphql`. Requests still name `github.com` as their host. For the
    /// fake server of the tests.
    pub fn with_api_base(mut self, base: &str) -> Self {
        let base = base.trim_end_matches('/');
        self.endpoints = Endpoints {
            rest: base.to_owned(),
            graphql: format!("{base}/graphql"),
        };
        self
    }

    /// Give one attempt of an operation this long instead of 30 seconds.
    pub fn with_attempt_timeout(mut self, timeout: Duration) -> Self {
        self.attempt_timeout = timeout;
        self
    }

    /// Give the branch-policy read of `checks.state` this long instead of 10 seconds.
    pub fn with_policy_timeout(mut self, timeout: Duration) -> Self {
        self.policy_timeout = timeout;
        self
    }

    /// Wait these delays before each repeat of a read instead of 1, 2 and 4 seconds. Their
    /// count is the number of repeats.
    pub fn with_retry_delays(mut self, delays: Vec<Duration>) -> Self {
        self.retry_delays = delays;
        self
    }

    /// The name of the variable the token is read from, when one is set. Never the token.
    pub fn credential_source(&self) -> Option<&'static str> {
        self.credentials.source()
    }
}

/// The forge, talking to GitHub from this process.
#[derive(Debug)]
pub struct GithubForge {
    config: GithubConfig,
    client: reqwest::Client,
    /// The same client with redirects left to the caller, for a job log's signed URL.
    bare: reqwest::Client,
}

struct Dispatched {
    outcome: Result<ForgeValue, ForgeFailure>,
    plugin: Option<PluginIdentity>,
    credential_source: Option<&'static str>,
    retries: u32,
}

impl Dispatched {
    fn unserved(outcome: Result<ForgeValue, ForgeFailure>) -> Self {
        Self {
            outcome,
            plugin: None,
            credential_source: None,
            retries: 0,
        }
    }
}

/// A failure of `request` decided before anything ran: for a write, evidence that nothing
/// was written.
fn refusal(request: &ForgeRequest, error: ForgeError) -> ForgeFailure {
    match Mutation::of(request) {
        Some(mutation) => mutation.refused_failure(error),
        None => ForgeFailure::read(error),
    }
}

/// What a handler's stop means for a write, by how far its one write had got. Follows the
/// catch of `handleGithubMutation` in the workflow contract.
fn settle<T>(
    mutation: &Mutation,
    phase: Phase,
    result: Result<Applied<T>, Stop>,
) -> Result<Applied<T>, ForgeFailure> {
    match result {
        Ok(applied) => Ok(applied),
        Err(Stop::Failure(failure)) => Err(failure),
        Err(Stop::Fault(fault)) => Err(match phase {
            // An acknowledged write whose read-back has no catch of its own lands here.
            Phase::Acknowledged => mutation.unreadable_failure(
                "The acknowledged write could not be confirmed",
                fault,
                "the acknowledged write may remain",
                Observed::default(),
            ),
            Phase::Submitted if !fault.definitive => mutation.unknown_failure(fault.error),
            _ => mutation.refused_failure(fault.error),
        }),
    }
}

fn read<T>(result: Result<T, Fault>) -> Result<T, ForgeFailure> {
    result.map_err(|fault| ForgeFailure::read(fault.error))
}

/// A failure names its operation and subject, so its reader knows what it was about.
fn named(request: &ForgeRequest, failure: &mut ForgeFailure, retries: u32) {
    let subject = match request.target() {
        Some(MutationTarget::Item(item)) => {
            format!(" on {}/{}#{}", item.repo.host, item.repo.path, item.number)
        }
        Some(MutationTarget::Repo(repo)) => format!(" on {}/{}", repo.host, repo.path),
        None => String::new(),
    };
    let repeated = if retries > 0 {
        format!(", retried {retries} times")
    } else {
        String::new()
    };
    failure.error.message = format!(
        "{} ({}{subject}{repeated})",
        failure.error.message,
        request.op()
    );
}

/// What a `resolve` answers from a remote, or with `web` from the web URL of an issue or
/// pull request. Reads nothing from GitHub and needs no credential.
fn resolve(remote: Option<&str>, web: bool) -> Result<Resolution, Fault> {
    let (repo, subject) = if web {
        match parse_subject_url(remote)? {
            Some((repo, subject)) => (Some(repo), Some(subject)),
            None => (None, None),
        }
    } else {
        (parse_remote(remote)?, None)
    };
    Ok(match repo {
        Some(repo) => Resolution::Resolved {
            forge: "github".to_owned(),
            repo,
            plugin: PluginIdentity::github(),
            subject,
        },
        None => Resolution::none(),
    })
}

/// One attempt of one operation against GitHub.
async fn run(
    api: &Api,
    request: &ForgeRequest,
    phase: &mut Phase,
    policy_timeout: Duration,
) -> Result<ForgeValue, ForgeFailure> {
    use ForgeRequest as R;
    use ForgeValue as V;
    // A write's evidence starts from the request; a read has none.
    let Some(m) = Mutation::of(request) else {
        return match request {
            R::Resolve { remote, web } => read(resolve(remote.as_deref(), *web)).map(V::Resolve),
            R::ChecksState { item, revision } => {
                read(checks::state(api, item, revision.as_deref(), policy_timeout).await)
                    .map(V::ChecksState)
            }
            R::ChecksCommit { repo, at } => {
                read(checks::commit(api, repo, at).await).map(V::ChecksCommit)
            }
            R::ChecksLogs {
                repo,
                unit,
                max_bytes,
            } => read(checks::logs(api, repo, unit, *max_bytes).await).map(V::ChecksLogs),
            R::WorkItemView { item } => read(workitems::view(api, item).await).map(V::WorkItemView),
            R::PrView { selector } => read(pulls::view(api, selector).await).map(V::PrView),
            R::PrReviews { item } => read(reviews::reviews(api, item).await).map(V::PrReviews),
            R::PrThreads { item } => read(reviews::threads(api, item).await).map(V::PrThreads),
            R::WorkItemList { repo, label } => {
                read(workitems::list(api, repo, label).await).map(V::WorkItemList)
            }
            R::WorkItemLabelAdded { subject, name } => {
                read(workitems::label_added(api, subject, name).await).map(V::WorkItemLabelAdded)
            }
            R::WorkItemSearch {
                repo,
                text,
                kind,
                state,
                limit,
            } => read(reads::search(api, repo, text, *kind, *state, *limit).await)
                .map(V::WorkItemSearch),
            R::WorkItemComments { subject } => {
                read(reads::comments(api, subject).await).map(V::WorkItemComments)
            }
            R::PrMergeState { item } => {
                read(pulls::merge_state(api, item).await).map(V::PrMergeState)
            }
            R::PrFiles { item } => read(reads::pr_files(api, item).await).map(V::PrFiles),
            R::ActorSelf { repo } => read(reads::actor_self(api, repo).await).map(V::ActorSelf),
            R::RepoOverview { repo, since, limit } => {
                read(overview::overview(api, repo, since, *limit).await).map(V::RepoOverview)
            }
            R::EngineComments { item, after, since } => {
                read(overview::comments_since(api, item, *after, since.as_deref()).await)
                    .map(V::EngineComments)
            }
            R::EnginePr { item } => read(overview::pr_status(api, item).await).map(V::EnginePr),
            R::EngineRepo { repo } => {
                read(overview::repo_facts(api, repo).await).map(V::EngineRepo)
            }
            // Every write has evidence, so none reaches this arm.
            _ => Err(ForgeFailure::read(ForgeError::new(
                ErrorKind::ProcessFailed,
                "Forge dispatch failed; reconcile the operation before retrying it",
            ))),
        };
    };
    let m = &m;
    match request {
        R::PrMerge {
            item,
            method,
            conditions,
        } => {
            let result = pulls::merge(api, m, item, *method, conditions, phase).await;
            settle(m, *phase, result).map(V::PrMerge)
        }
        R::PrCreate {
            repo,
            head_repo,
            head,
            head_revision,
            base,
            title,
            body,
            draft,
        } => {
            let result = pulls::create(
                api,
                m,
                repo,
                head_repo,
                head,
                head_revision,
                base,
                title,
                body,
                *draft,
                phase,
            )
            .await;
            settle(m, *phase, result).map(V::PrCreate)
        }
        R::PrReady { item } => {
            let result = pulls::ready(api, m, item, phase).await;
            settle(m, *phase, result).map(V::PrReady)
        }
        R::PrClose { item } => {
            let result = pulls::close(api, m, item, phase).await;
            settle(m, *phase, result).map(V::PrClose)
        }
        R::WorkItemCommentUpsert {
            subject,
            marker,
            body,
        } => {
            let result = writes::upsert_comment(api, m, subject, marker, body, phase).await;
            settle(m, *phase, result).map(V::WorkItemCommentUpsert)
        }
        R::WorkItemCreate {
            repo,
            title,
            body,
            marker,
        } => {
            let result = workitems::create(api, m, repo, title, body, marker, phase).await;
            settle(m, *phase, result).map(V::WorkItemCreate)
        }
        R::WorkItemClose { item, reason } => {
            let result = workitems::close(api, m, item, *reason, phase).await;
            settle(m, *phase, result).map(V::WorkItemClose)
        }
        R::WorkItemLabelAdd { subject, name } => {
            let result = workitems::add_label(api, m, subject, name, phase).await;
            settle(m, *phase, result).map(V::WorkItemLabelAdd)
        }
        R::WorkItemLabelRemove { subject, name } => {
            let result = workitems::remove_label(api, m, subject, name, phase).await;
            settle(m, *phase, result).map(V::WorkItemLabelRemove)
        }
        R::WorkItemAssigneeAdd { item, login } => {
            let result = writes::add_assignee(api, m, item, login, phase).await;
            settle(m, *phase, result).map(V::WorkItemAssigneeAdd)
        }
        R::PrReviewSubmit {
            item,
            commit,
            key,
            summary,
            comments,
        } => {
            let result = reviews::submit(api, m, item, commit, key, summary, comments, phase).await;
            settle(m, *phase, result).map(V::PrReviewSubmit)
        }
        R::AttachmentPut {
            repo,
            content_type,
            content,
        } => {
            let result = writes::put_attachment(api, m, repo, content_type, content, phase).await;
            settle(m, *phase, result).map(V::AttachmentPut)
        }
        R::EngineCommentPost { item, body } => {
            let result = writes::post_comment(api, m, item, body, phase).await;
            settle(m, *phase, result).map(V::EngineCommentPost)
        }
        // Every read was answered above.
        _ => Err(m.unknown_failure(ForgeError::new(
            ErrorKind::ProcessFailed,
            "Forge dispatch failed; reconcile the operation before retrying it",
        ))),
    }
}

impl GithubForge {
    /// A forge over `config`. Fails only when the HTTP client cannot be built.
    pub fn new(config: GithubConfig) -> Result<Self, ForgeError> {
        let build = |builder: reqwest::ClientBuilder| {
            builder.build().map_err(|_| {
                ForgeError::new(
                    ErrorKind::ProcessFailed,
                    "the HTTP client for GitHub could not be built",
                )
            })
        };
        Ok(Self {
            client: build(reqwest::Client::builder())?,
            bare: build(reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()))?,
            config,
        })
    }

    fn api(&self, token: Secret) -> Api {
        Api::new(
            self.client.clone(),
            self.bare.clone(),
            token,
            self.config.endpoints.clone(),
        )
    }

    /// One attempt under the deadline. A write that runs out of time may have reached GitHub,
    /// so its outcome is unknown, never refused.
    async fn attempt(&self, api: &Api, request: &ForgeRequest) -> Result<ForgeValue, ForgeFailure> {
        let mut phase = Phase::NotSubmitted;
        let attempt = run(api, request, &mut phase, self.config.policy_timeout);
        match tokio::time::timeout(self.config.attempt_timeout, attempt).await {
            Ok(outcome) => outcome,
            Err(_) => {
                let error = ForgeError::new(ErrorKind::Timeout, "forge plugin timed out");
                Err(match Mutation::of(request) {
                    Some(mutation) => mutation.unknown_failure(error),
                    None => ForgeFailure::read(error),
                })
            }
        }
    }

    /// Which forge serves the request, what is refused before anything runs, the credential,
    /// and the operation itself: once for a write, repeated on a temporary failure for a read.
    async fn dispatch(&self, request: &ForgeRequest) -> Dispatched {
        let host = match request {
            ForgeRequest::Resolve { remote, .. } => remote_host(remote.as_deref()),
            other => other.repo().map(|repo| repo.host.trim().to_lowercase()),
        };
        let resolving = matches!(request, ForgeRequest::Resolve { .. });
        let host = host.unwrap_or_default();
        if host != self.config.host {
            // A remote of another forge, a local path, or no remote at all names no forge
            // this engine serves; that is an answer for a `resolve` and a refusal otherwise.
            return Dispatched::unserved(if resolving {
                Ok(ForgeValue::Resolve(Resolution::none()))
            } else {
                Err(refusal(
                    request,
                    ForgeError::new(
                        ErrorKind::NoPluginForHost,
                        format!("no forge plugin claims {host}"),
                    ),
                ))
            });
        }
        let plugin = Some(PluginIdentity::github());
        let refused = |error: ForgeError| Dispatched {
            outcome: Err(refusal(request, error)),
            plugin: Some(PluginIdentity::github()),
            credential_source: None,
            retries: 0,
        };
        if let ForgeRequest::PrMerge { conditions, .. } = request
            && conditions.names().iter().any(|name| *name != "head")
        {
            return refused(ForgeError::new(
                ErrorKind::UnsupportedOp,
                "Plugin does not enforce the requested merge conditions",
            ));
        }
        if let ForgeRequest::Resolve { remote, web } = request {
            return Dispatched {
                outcome: read(resolve(remote.as_deref(), *web)).map(ForgeValue::Resolve),
                plugin,
                credential_source: None,
                retries: 0,
            };
        }
        let (token, source) = match self.config.credentials.select() {
            Credential::Selected { token, source } => (token, source),
            Credential::Missing(message) => {
                return refused(ForgeError::new(ErrorKind::NoCredential, message));
            }
        };
        let api = self.api(token);
        let mut retries = 0u32;
        let outcome = loop {
            let outcome = self.attempt(&api, request).await;
            // A write runs once: a temporary failure can arrive after GitHub applied it.
            if request.is_mutation() {
                break outcome;
            }
            let delay = usize::try_from(retries)
                .ok()
                .and_then(|index| self.config.retry_delays.get(index));
            match (&outcome, delay) {
                (Err(failure), Some(delay)) if failure.kind().is_temporary() => {
                    tokio::time::sleep(*delay).await;
                    retries += 1;
                }
                _ => break outcome,
            }
        };
        Dispatched {
            outcome,
            plugin,
            credential_source: Some(source),
            retries,
        }
    }

    /// The check's one read: a `pr.view` by head of the repository, which a remote names
    /// through a `resolve`. The forge's own read path runs it, so its retries are those of
    /// every read.
    async fn check_access(&self, request: &CheckRequest) -> CheckAnswer {
        let own = match &request.target {
            CheckTarget::Remote(remote) => remote_host(Some(remote)),
            CheckTarget::Repo(repo) => Some(repo.host.trim().to_lowercase()),
            CheckTarget::Host(host) => Some(host.trim().to_lowercase()),
        }
        .filter(|host| !host.is_empty());
        let Some(own) = own else {
            // The remote is not echoed: its URL can carry a credential in its userinfo.
            return Err(refused_check(
                ErrorKind::NoPluginForHost,
                "the remote names no forge host".to_owned(),
            ));
        };
        if own != self.config.host {
            return Err(refused_check(
                ErrorKind::NoPluginForHost,
                format!("no forge plugin claims {own}"),
            ));
        }
        let plugin = PluginIdentity::github();
        let unsupported: Vec<String> = request
            .operations
            .iter()
            .filter(|operation| {
                !OPERATIONS.contains(&operation.as_str())
                    && !EXTRA_CAPABILITIES.contains(&operation.as_str())
            })
            .cloned()
            .collect();
        if !unsupported.is_empty() {
            let mut refusal = refused_check(
                ErrorKind::UnsupportedOp,
                format!(
                    "plugin {} {} does not support {}",
                    plugin.name,
                    plugin.version,
                    unsupported.join(", ")
                ),
            );
            refusal.unsupported = Some(unsupported);
            return Err(refusal);
        }
        let source = match self.config.credentials.select() {
            Credential::Selected { source, .. } => source,
            Credential::Missing(message) => {
                return Err(refused_check(ErrorKind::NoCredential, message));
            }
        };
        let passed = CheckPassed {
            host: own,
            plugin,
            operations: request.operations.clone(),
            credential_source: Some(source.to_owned()),
        };
        // A host check names no repository, so it stops at the credential.
        let repo = match &request.target {
            CheckTarget::Host(_) => return Ok(passed),
            CheckTarget::Repo(repo) => repo.clone(),
            CheckTarget::Remote(remote) => {
                let resolving = ForgeRequest::Resolve {
                    remote: Some(remote.clone()),
                    web: false,
                };
                match self.dispatch(&resolving).await.outcome {
                    Ok(ForgeValue::Resolve(Resolution::Resolved { repo, .. })) => repo,
                    Ok(_) => {
                        return Err(refused_check(
                            ErrorKind::NoPluginForHost,
                            "the remote names no forge repository".to_owned(),
                        ));
                    }
                    Err(failure) => {
                        return Err(CheckRefusal {
                            error: failure.error,
                            unsupported: None,
                            remedy: None,
                        });
                    }
                }
            }
        };
        let reading = ForgeRequest::PrView {
            selector: PrSelector::Head {
                repo: repo.clone(),
                head_repo: repo.clone(),
                head: ACCESS_READ_HEAD.to_owned(),
                base: None,
                state: None,
            },
        };
        let dispatched = self.dispatch(&reading).await;
        let mut failure = match dispatched.outcome {
            Ok(_) => return Ok(passed),
            Err(failure) => failure,
        };
        named(&reading, &mut failure, dispatched.retries);
        let remedy = match failure.error.kind {
            ErrorKind::Authorization => Some(format!(
                "The forge rejected the credential from {source} for the check's pull-request read: give it read access to the repository's pull requests, or replace or refresh it."
            )),
            ErrorKind::NotFound => Some(format!(
                "The credential cannot see {}/{}, or the repository does not exist: check the repository and the credential's access to it.",
                repo.host, repo.path
            )),
            _ => None,
        };
        Err(CheckRefusal {
            error: failure.error,
            unsupported: None,
            remedy,
        })
    }
}

/// A refusal the operator can fix, with their next step. the original remedies name its plugin
/// installer and its env file, which this engine does not have; these say what holds here.
fn refused_check(kind: ErrorKind, message: String) -> CheckRefusal {
    let remedy = match kind {
        ErrorKind::NoPluginForHost => Some(format!(
            "This engine serves {GITHUB_HOST} only: name a repository or a remote on {GITHUB_HOST}."
        )),
        ErrorKind::UnsupportedOp => Some(
            "This engine serves the forge operations its pack uses; `foundry forge --help` lists them."
                .to_owned(),
        ),
        ErrorKind::NoCredential => Some(
            "Set `GH_TOKEN` or `GITHUB_TOKEN` in the environment the engine and its steps run in."
                .to_owned(),
        ),
        _ => None,
    };
    CheckRefusal {
        error: ForgeError::new(kind, message),
        unsupported: None,
        remedy,
    }
}

/// What the audit names as the call's target: the request's own, and for a `resolve` the
/// repository it resolved to.
fn audit_target(request: &ForgeRequest, outcome: &Result<ForgeValue, ForgeFailure>) -> AuditTarget {
    match (request, outcome) {
        (ForgeRequest::Resolve { .. }, Ok(ForgeValue::Resolve(resolution))) => resolution
            .repo()
            .map(|repo| MutationTarget::Repo(repo.clone())),
        _ => request.target(),
    }
}

impl Forge for GithubForge {
    fn call<'a>(
        &'a self,
        request: ForgeRequest,
        context: &'a CallContext,
    ) -> ForgeFuture<'a, ForgeAnswer> {
        Box::pin(async move {
            let started = Instant::now();
            let operation = request.op();
            let operation_id = context
                .operation_id
                .clone()
                .unwrap_or_else(|| Uuid::new_v4().to_string());
            let undeclared = !context.allows(operation);
            if undeclared {
                // Reported only: the step's declaration is what a later broker enforces.
                tracing::warn!(
                    operation,
                    operation_id = %operation_id,
                    "forge operation was not declared by its step"
                );
            }
            let Dispatched {
                mut outcome,
                plugin,
                credential_source,
                retries,
            } = self.dispatch(&request).await;
            if let Err(failure) = &mut outcome {
                named(&request, failure, retries);
                tracing::debug!(
                    operation,
                    operation_id = %operation_id,
                    kind = failure.error.kind.as_str(),
                    retries,
                    "forge operation failed"
                );
            }
            let target = audit_target(&request, &outcome);
            ForgeAnswer {
                operation_id,
                operation,
                outcome,
                credential_source: credential_source.map(str::to_owned),
                plugin,
                target,
                retries,
                duration_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
                undeclared,
            }
        })
    }

    fn check<'a>(&'a self, request: &'a CheckRequest) -> ForgeFuture<'a, CheckAnswer> {
        Box::pin(self.check_access(request))
    }
}
