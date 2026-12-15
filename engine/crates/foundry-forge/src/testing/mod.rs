//! An in-process fake GitHub for tests: REST and GraphQL on `127.0.0.1:0`, serving every
//! endpoint the client calls (issues, comments, labels and their events, assignees, pull
//! requests, files, reviews, review threads, checks, statuses, workflow runs, job logs, branch
//! rules, merge, search, git objects) from state a test seeds.
//!
//! Behind the `testing` feature so other crates can use it in their own tests:
//!
//! ```toml
//! [dev-dependencies]
//! foundry-forge = { workspace = true, features = ["testing"] }
//! ```
//!
//! A test starts a [`FakeGithub`], seeds a repository, and talks to it through
//! [`FakeGithub::forge`] or [`FakeGithub::client`]. Requests still name `github.com` as the
//! forge host; only the API address changes. The fake accepts one token, which is not a
//! secret, and no test ever needs a real one.

mod graphql;
mod rest;
mod search;
mod state;

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::State as AxumState;
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, Uri};
use axum::response::Response;
use serde_json::{Value, json};

use crate::client::ForgeClient;
use crate::credentials::CredentialEnv;
use crate::error::ForgeError;
use crate::forge::{Forge, ForgeTransport, connect};
use crate::github::{GITHUB_HOST, GithubConfig};
use crate::model::RepoRef;

use rest::{Query, Reply};
use state::{Repo, State};

pub use state::{Injected, Recorded};

/// The token the fake accepts. Not a secret: it opens nothing but the fake.
pub const FAKE_TOKEN: &str = "fake-github-token";

type Shared = Arc<Mutex<State>>;

fn lock(shared: &Shared) -> MutexGuard<'_, State> {
    // A test that panicked while holding the lock must not hide its own failure behind a
    // poisoned one.
    shared.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Percent-decode one path segment or query value.
fn decode(text: &str, plus_is_space: bool) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        let hex = |at: usize| bytes.get(at).and_then(|byte| (*byte as char).to_digit(16));
        match bytes[index] {
            b'%' => match (hex(index + 1), hex(index + 2)) {
                (Some(high), Some(low)) => {
                    out.push(u8::try_from(high * 16 + low).unwrap_or(b'?'));
                    index += 3;
                    continue;
                }
                _ => out.push(b'%'),
            },
            b'+' if plus_is_space => out.push(b' '),
            byte => out.push(byte),
        }
        index += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn response(reply: Reply) -> Response {
    let mut response = Response::new(Body::from(reply.body));
    *response.status_mut() =
        StatusCode::from_u16(reply.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    for (name, value) in reply.headers {
        if let (Ok(name), Ok(value)) = (
            HeaderName::from_bytes(name.as_bytes()),
            HeaderValue::from_str(&value),
        ) {
            response.headers_mut().insert(name, value);
        }
    }
    response
}

/// Serve one request: record it, apply an injected failure or delay, then route it.
async fn handle(
    AxumState(shared): AxumState<Shared>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let (delay, reply) = {
        let mut state = lock(&shared);
        let path = uri.path().to_owned();
        let raw_query = uri.query().unwrap_or_default().to_owned();
        let authorization = headers
            .get("authorization")
            .and_then(|value| value.to_str().ok());
        let authorized = authorization == Some(format!("Bearer {}", state.token).as_str());
        let sent_authorization = authorization.is_some();
        let json_body: Option<Value> = serde_json::from_slice(&body).ok();
        state.requests.push(Recorded {
            method: method.as_str().to_owned(),
            path: path.clone(),
            query: raw_query.clone(),
            headers: headers
                .iter()
                .filter(|(name, _)| name.as_str() != "authorization")
                .map(|(name, value)| {
                    (
                        name.as_str().to_owned(),
                        value.to_str().unwrap_or_default().to_owned(),
                    )
                })
                .collect(),
            sent_authorization,
            authorized,
            body: json_body.clone(),
        });
        let target = if raw_query.is_empty() {
            path.clone()
        } else {
            format!("{path}?{raw_query}")
        };
        let injected = state
            .injected
            .iter_mut()
            .find(|rule| {
                rule.remaining > 0
                    && rule
                        .method
                        .as_deref()
                        .is_none_or(|wanted| wanted == method.as_str())
                    && target.contains(&rule.path)
            })
            .map(|rule| {
                rule.remaining -= 1;
                rule.clone()
            });
        let segments: Vec<String> = path
            .split('/')
            .filter(|segment| !segment.is_empty())
            .map(|segment| decode(segment, false))
            .collect();
        let query = Query(
            raw_query
                .split('&')
                .filter(|pair| !pair.is_empty())
                .map(|pair| {
                    let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
                    (decode(name, true), decode(value, true))
                })
                .collect(),
        );
        let route = |state: &mut State| -> Reply {
            let parts: Vec<&str> = segments.iter().map(String::as_str).collect();
            if let ["_signed", "logs", owner, name, id] = parts.as_slice() {
                // A signed URL carries its own authority: the token must not travel to it.
                if sent_authorization {
                    return Reply::message(400, "A signed URL must be fetched without a token");
                }
                let key = format!("{owner}/{name}").to_lowercase();
                return match state.repos.get(&key).and_then(|repo| repo.logs.get(*id)) {
                    Some(log) => Reply {
                        status: 200,
                        headers: vec![("content-type".to_owned(), "text/plain".to_owned())],
                        body: log.clone(),
                    },
                    None => Reply::message(404, "Not Found"),
                };
            }
            if !authorized {
                return Reply::message(401, "Bad credentials");
            }
            if method == Method::POST && parts.as_slice() == ["graphql"] {
                return graphql::route(state, json_body.as_ref().unwrap_or(&Value::Null));
            }
            rest::route(
                state,
                method.as_str(),
                &segments,
                &query,
                json_body.as_ref().unwrap_or(&Value::Null),
            )
        };
        match injected {
            Some(rule) => {
                if rule.after_effect || rule.status.is_none() {
                    let served = route(&mut state);
                    match rule.status {
                        None => (rule.delay, served),
                        Some(status) => (rule.delay, injected_reply(status, &rule)),
                    }
                } else {
                    (
                        rule.delay,
                        injected_reply(rule.status.unwrap_or(500), &rule),
                    )
                }
            }
            None => (None, route(&mut state)),
        }
    };
    if let Some(delay) = delay {
        tokio::time::sleep(delay).await;
    }
    response(reply)
}

fn injected_reply(status: u16, rule: &Injected) -> Reply {
    let mut reply = match &rule.body {
        Some(body) => Reply {
            status,
            headers: vec![("content-type".to_owned(), "application/json".to_owned())],
            body: body.clone().into_bytes(),
        },
        None => Reply::message(status, "injected by the test"),
    };
    reply.headers.extend(rule.headers.iter().cloned());
    reply
}

/// One file a pull request changes, as a test seeds it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileSeed {
    /// The path.
    pub path: String,
    /// GitHub's status word: `added`, `modified`, `removed`, `renamed`, ...
    pub status: String,
    /// The unified diff, when GitHub gives one.
    pub patch: Option<String>,
}

impl FileSeed {
    /// A modified file with its patch.
    pub fn modified(path: &str, patch: &str) -> Self {
        Self {
            path: path.to_owned(),
            status: "modified".to_owned(),
            patch: Some(patch.to_owned()),
        }
    }
}

/// A running fake GitHub. Dropping it stops the server.
pub struct FakeGithub {
    shared: Shared,
    url: String,
    server: tokio::task::JoinHandle<()>,
}

impl std::fmt::Debug for FakeGithub {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FakeGithub")
            .field("url", &self.url)
            .finish_non_exhaustive()
    }
}

impl Drop for FakeGithub {
    fn drop(&mut self) {
        self.server.abort();
    }
}

const LOCAL_FIXTURE: &str = "foundry-test-loopback:";
pub(crate) fn process_fake(marker: &str) -> Option<GithubConfig> {
    let port = marker
        .strip_prefix(LOCAL_FIXTURE)?
        .parse::<u16>()
        .unwrap_or(0);
    Some(
        GithubConfig::new(CredentialEnv::with("GH_TOKEN", FAKE_TOKEN))
            .with_api_base(&format!("http://127.0.0.1:{port}"))
            .with_retry_delays(vec![Duration::from_millis(5); 3]),
    )
}

impl FakeGithub {
    /// Point a clean child command and its step shims at this test server.
    pub fn configure_child(&self, command: &mut std::process::Command) {
        let port = self.url.rsplit_once(':').expect("loopback port").1;
        for name in crate::TOKEN_ENV {
            command.env_remove(name);
        }
        command.env("GH_TOKEN", format!("{LOCAL_FIXTURE}{port}"));
    }
    /// Start a fake on a free port of `127.0.0.1`.
    pub async fn start() -> std::io::Result<Self> {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let url = format!("http://{}", listener.local_addr()?);
        let shared: Shared = Arc::new(Mutex::new(State::new(url.clone(), FAKE_TOKEN.to_owned())));
        let router = Router::new()
            .fallback(handle)
            .with_state(Arc::clone(&shared));
        let server = tokio::spawn(async move {
            // The server ends when the fake is dropped; its error then has no reader.
            let _ = axum::serve(listener, router).await;
        });
        Ok(Self {
            shared,
            url,
            server,
        })
    }

    /// The fake's address, `http://127.0.0.1:<port>`.
    pub fn url(&self) -> &str {
        &self.url
    }

    /// A configuration that reaches this fake with its token, and waits 5 ms between the
    /// repeats of a read instead of seconds.
    pub fn config(&self) -> GithubConfig {
        GithubConfig::new(CredentialEnv::with("GH_TOKEN", FAKE_TOKEN))
            .with_api_base(&self.url)
            .with_retry_delays(vec![Duration::from_millis(5); 3])
    }

    /// A forge that talks to this fake.
    pub fn forge(&self) -> Result<Arc<dyn Forge>, ForgeError> {
        connect(ForgeTransport::Direct(self.config()))
    }

    /// A typed client on this fake.
    pub fn client(&self) -> Result<ForgeClient, ForgeError> {
        Ok(ForgeClient::new(self.forge()?))
    }

    fn with<T>(&self, repo: &str, change: impl FnOnce(&mut State, &mut Repo) -> T) -> T {
        let mut state = lock(&self.shared);
        let key = repo.to_lowercase();
        let mut held = state.repos.remove(&key).unwrap_or_else(|| Repo {
            path: repo.to_owned(),
            push: true,
            ..Repo::default()
        });
        let result = change(&mut state, &mut held);
        state.repos.insert(key, held);
        result
    }

    /// Create a public repository `owner/name` with a `main` default branch, and answer how
    /// requests name it. Every other seeding method creates the repository it names when it
    /// does not exist, without a branch.
    pub fn repo(&self, path: &str) -> RepoRef {
        self.with(path, |state, repo| {
            if repo.default_branch.is_none() {
                repo.default_branch = Some("main".to_owned());
                let commit = state.sha();
                repo.branches.insert("main".to_owned(), commit);
            }
        });
        RepoRef::new(GITHUB_HOST, path)
    }

    /// The account the fake's token acts as. `foundry-bot` by default.
    pub fn set_viewer(&self, login: &str) {
        lock(&self.shared).viewer = login.to_owned();
    }

    /// Make the GraphQL `viewer` unreadable, as for a token that cannot read its own account.
    pub fn hide_viewer(&self, hidden: bool) {
        lock(&self.shared).viewer_hidden = hidden;
    }

    /// Make every search answer `incomplete_results`.
    pub fn set_search_incomplete(&self, incomplete: bool) {
        lock(&self.shared).search_incomplete = incomplete;
    }

    /// Change a repository's facts: its JSON has `private`, `push`, `description`, `stars`,
    /// `forks`, `default_branch` and `latest_release`; absent keys keep their value.
    pub fn set_repo(&self, repo: &str, facts: Value) {
        self.with(repo, |_, repo| {
            if let Some(private) = facts["private"].as_bool() {
                repo.private = private;
            }
            if let Some(push) = facts["push"].as_bool() {
                repo.push = push;
            }
            if let Some(stars) = facts["stars"].as_u64() {
                repo.stars = stars;
            }
            if let Some(forks) = facts["forks"].as_u64() {
                repo.forks = forks;
            }
            if let Some(description) = facts.get("description") {
                repo.description = description.as_str().map(str::to_owned);
            }
            if let Some(branch) = facts.get("default_branch") {
                repo.default_branch = branch.as_str().map(str::to_owned);
            }
            if let Some(release) = facts.get("latest_release") {
                repo.latest_release = release.as_str().map(str::to_owned);
            }
        });
    }

    /// Create a branch at a new commit, or move it to one, and answer the commit.
    pub fn branch(&self, repo: &str, name: &str) -> String {
        self.with(repo, |state, repo| {
            let commit = state.sha();
            repo.branches.insert(name.to_owned(), commit.clone());
            commit
        })
    }

    /// Model publication of a commit from a temporary repository without a push.
    pub fn branch_at(&self, repo: &str, name: &str, head: &str) {
        assert!(head.len() == 40 && head.bytes().all(|b| b.is_ascii_hexdigit()));
        self.with(repo, |_, repo| {
            repo.branches.insert(name.to_owned(), head.to_owned());
        });
    }
    /// Delete a branch.
    pub fn delete_branch(&self, repo: &str, name: &str) {
        self.with(repo, |_, repo| {
            repo.branches.remove(name);
        });
    }

    /// Where a branch points.
    pub fn branch_head(&self, repo: &str, name: &str) -> Option<String> {
        self.with(repo, |_, repo| repo.branches.get(name).cloned())
    }

    /// Open an issue written by `author` and answer its number.
    pub fn issue(&self, repo: &str, author: &str, title: &str, body: &str) -> u64 {
        self.with(repo, |state, repo| {
            state.new_issue(repo, title, body, author, false)
        })
    }

    /// Open a ready pull request from branch `head` of the same repository into its default
    /// branch, and answer its number. The branch is created when it does not exist.
    pub fn pull(&self, repo: &str, author: &str, head: &str, title: &str, body: &str) -> u64 {
        self.pull_from(repo, repo, author, head, title, body)
    }

    /// Open a ready pull request whose branch lives in `head_repo`, a fork.
    pub fn pull_from(
        &self,
        repo: &str,
        head_repo: &str,
        author: &str,
        head: &str,
        title: &str,
        body: &str,
    ) -> u64 {
        let same = head_repo.to_lowercase() == repo.to_lowercase();
        let fork_head = (!same).then(|| {
            self.with(head_repo, |state, fork| {
                fork.branches
                    .entry(head.to_owned())
                    .or_insert_with(|| state.sha())
                    .clone()
            })
        });
        self.with(repo, |state, repo| {
            let head_sha = match fork_head {
                Some(commit) => commit,
                None => repo
                    .branches
                    .entry(head.to_owned())
                    .or_insert_with(|| state.sha())
                    .clone(),
            };
            let base = repo
                .default_branch
                .clone()
                .unwrap_or_else(|| "main".to_owned());
            state.new_pull(
                repo, title, body, author, head, &head_sha, head_repo, &base, false,
            )
        })
    }

    /// Change a pull request's JSON as GitHub serves it, for a state no seeding method
    /// builds: a draft, a head that moved, a missing field.
    pub fn edit_pull(&self, repo: &str, number: u64, change: impl FnOnce(&mut Value)) {
        self.with(repo, |_, repo| {
            if let Some(pull) = repo.pulls.get_mut(&number) {
                change(pull);
            }
        });
    }

    /// Change an issue's JSON as GitHub serves it.
    pub fn edit_issue(&self, repo: &str, number: u64, change: impl FnOnce(&mut Value)) {
        self.with(repo, |_, repo| {
            if let Some(issue) = repo.issues.get_mut(&number) {
                change(issue);
            }
        });
    }

    /// Push a new commit to a pull request's branch and answer it.
    pub fn move_head(&self, repo: &str, number: u64) -> String {
        self.with(repo, |state, repo| {
            let commit = state.sha();
            if let Some(pull) = repo.pulls.get_mut(&number) {
                let branch = pull["head"]["ref"].as_str().unwrap_or_default().to_owned();
                pull["head"]["sha"] = json!(commit);
                repo.branches.insert(branch, commit.clone());
            }
            commit
        })
    }

    /// Merge a pull request outside the forge client, as an operator does on github.com, and
    /// answer the merge commit.
    pub fn merge_by_hand(&self, repo: &str, number: u64, by: &str) -> Option<String> {
        self.with(repo, |state, repo| state.merge(repo, number, false, by))
    }

    /// Close a pull request or an issue outside the forge client.
    pub fn close_by_hand(&self, repo: &str, number: u64) {
        self.with(repo, |state, repo| {
            let at = state.now();
            for item in [repo.pulls.get_mut(&number), repo.issues.get_mut(&number)]
                .into_iter()
                .flatten()
            {
                item["state"] = json!("closed");
                item["closed_at"] = json!(at);
            }
            state.touch(repo, number);
        });
    }

    /// Create a repository label.
    pub fn label(&self, repo: &str, name: &str) {
        self.with(repo, |_, repo| {
            if !repo.labels.iter().any(|known| known == name) {
                repo.labels.push(name.to_owned());
            }
        });
    }

    /// Put a label on an issue or pull request as `actor`, with GitHub's `labeled` event.
    pub fn add_label(&self, repo: &str, number: u64, label: &str, actor: &str) {
        self.with(repo, |state, repo| {
            state.put_label(repo, number, label, actor)
        });
    }

    /// Take a label off an item as `actor`.
    pub fn remove_label(&self, repo: &str, number: u64, label: &str, actor: &str) {
        self.with(repo, |state, repo| {
            state.drop_label(repo, number, label, actor);
        });
    }

    /// Forget an item's label events, as for an item whose events GitHub does not serve.
    pub fn forget_events(&self, repo: &str, number: u64) {
        self.with(repo, |_, repo| {
            repo.events.remove(&number);
        });
    }

    /// The labels on an item.
    pub fn labels_of(&self, repo: &str, number: u64) -> Vec<String> {
        self.with(repo, |_, repo| {
            repo.issues
                .get(&number)
                .and_then(|issue| issue["labels"].as_array())
                .into_iter()
                .flatten()
                .filter_map(|label| label["name"].as_str().map(str::to_owned))
                .collect()
        })
    }

    /// Let `login` be assigned to the repository's issues.
    pub fn assignable(&self, repo: &str, login: &str) {
        self.with(repo, |_, repo| repo.assignable.push(login.to_owned()));
    }

    /// Write a conversation comment as `author` and answer its id.
    pub fn comment(&self, repo: &str, number: u64, author: &str, body: &str) -> u64 {
        self.with(repo, |state, repo| {
            state.new_comment(repo, number, author, body)
        })
    }

    /// The conversation comments of an item, oldest first, as GitHub serves them.
    pub fn comments_of(&self, repo: &str, number: u64) -> Vec<Value> {
        let suffix = format!("/issues/{number}");
        self.with(repo, |_, repo| {
            repo.comments
                .values()
                .filter(|comment| {
                    comment["issue_url"]
                        .as_str()
                        .is_some_and(|url| url.ends_with(&suffix))
                })
                .cloned()
                .collect()
        })
    }

    /// An issue as GitHub serves it.
    pub fn issue_json(&self, repo: &str, number: u64) -> Option<Value> {
        self.with(repo, |_, repo| repo.issues.get(&number).cloned())
    }

    /// A pull request as GitHub serves it.
    pub fn pull_json(&self, repo: &str, number: u64) -> Option<Value> {
        self.with(repo, |_, repo| repo.pulls.get(&number).cloned())
    }

    /// The commit a pull request's branch is at.
    pub fn head_of(&self, repo: &str, number: u64) -> String {
        self.pull_json(repo, number)
            .and_then(|pull| pull["head"]["sha"].as_str().map(str::to_owned))
            .unwrap_or_default()
    }

    /// The files a pull request changes.
    pub fn set_files(&self, repo: &str, number: u64, files: &[FileSeed]) {
        self.with(repo, |_, repo| {
            repo.files.insert(
                number,
                files
                    .iter()
                    .map(|file| json!({ "filename": file.path, "status": file.status, "patch": file.patch }))
                    .collect(),
            );
        });
    }

    /// Report a `changed_files` that disagrees with the files listed, as GitHub does for a
    /// pull request past its listing limit.
    pub fn set_changed_files(&self, repo: &str, number: u64, count: u64) {
        self.with(repo, |_, repo| {
            repo.changed_files.insert(number, count);
        });
    }

    /// Add a check run on a commit and answer its id. `app` is the slug of the app that
    /// reported it (`github-actions` for a workflow job); `suite` groups the runs of one
    /// attempt.
    #[allow(clippy::too_many_arguments)]
    pub fn check_run(
        &self,
        repo: &str,
        commit: &str,
        name: &str,
        status: &str,
        conclusion: Option<&str>,
        app: &str,
        suite: u64,
    ) -> u64 {
        self.with(repo, |state, repo| {
            let id = state.next_id();
            repo.check_runs.push(json!({
                "id": id,
                "name": name,
                "status": status,
                "conclusion": conclusion,
                "head_sha": commit,
                "check_suite": { "id": suite },
                "app": { "slug": app },
            }));
            id
        })
    }

    /// Add a commit status, newer than those already there, and answer its id.
    pub fn status(&self, repo: &str, commit: &str, context: &str, state_word: &str) -> u64 {
        self.with(repo, |state, repo| {
            let id = state.next_id();
            repo.statuses.insert(
                0,
                json!({ "id": id, "context": context, "state": state_word, "sha": commit }),
            );
            id
        })
    }

    /// Add a workflow run on a commit and answer its id.
    pub fn workflow_run(
        &self,
        repo: &str,
        commit: &str,
        suite: u64,
        workflow: u64,
        status: &str,
        conclusion: Option<&str>,
    ) -> u64 {
        self.with(repo, |state, repo| {
            let id = state.next_id();
            repo.workflow_runs.push(json!({
                "id": id,
                "head_sha": commit,
                "check_suite_id": suite,
                "run_attempt": 1,
                "status": status,
                "conclusion": conclusion,
                "workflow_id": workflow,
            }));
            id
        })
    }

    /// Require status checks on a branch through a ruleset.
    pub fn require_checks(&self, repo: &str, branch: &str, contexts: &[&str]) {
        self.with(repo, |_, repo| {
            repo.rules.entry(branch.to_owned()).or_default().push(json!({
                "type": "required_status_checks",
                "parameters": {
                    "required_status_checks": contexts.iter().map(|context| json!({ "context": context })).collect::<Vec<_>>(),
                },
            }));
        });
    }

    /// Require status checks on a branch through classic branch protection.
    pub fn protect(&self, repo: &str, branch: &str, contexts: &[&str]) {
        self.with(repo, |_, repo| {
            repo.protection.insert(
                branch.to_owned(),
                json!({
                    "enabled": true,
                    "required_status_checks": { "enforcement_level": "non_admins", "contexts": contexts, "checks": [] },
                }),
            );
        });
    }

    /// The log of a workflow job, by the id of its check run.
    pub fn set_log(&self, repo: &str, check_run: u64, log: &[u8]) {
        self.with(repo, |_, repo| {
            repo.logs.insert(check_run.to_string(), log.to_vec());
        });
    }

    /// Add a submitted review and answer its id. `state_word` is GitHub's: `APPROVED`,
    /// `CHANGES_REQUESTED`, `COMMENTED`, `PENDING`.
    pub fn review(
        &self,
        repo: &str,
        number: u64,
        author: &str,
        commit: &str,
        state_word: &str,
        body: &str,
    ) -> u64 {
        self.with(repo, |state, repo| {
            let id = state.next_id();
            let review = json!({
                "id": id,
                "html_url": format!("{}/pull/{number}#pullrequestreview-{id}", repo.web()),
                "body": body,
                "user": state.user(author),
                "commit_id": commit,
                "state": state_word,
                "submitted_at": state.now(),
            });
            repo.reviews.entry(number).or_default().push(review);
            id
        })
    }

    /// Add a review comment on a line of a file and answer its id. `reply_to` makes it a
    /// reply in an existing thread.
    #[allow(clippy::too_many_arguments)]
    pub fn review_comment(
        &self,
        repo: &str,
        number: u64,
        review: Option<u64>,
        author: &str,
        path: &str,
        line: u64,
        body: &str,
        reply_to: Option<u64>,
    ) -> u64 {
        self.with(repo, |state, repo| {
            let id = state.next_id();
            let commit = repo
                .pulls
                .get(&number)
                .map(|pull| pull["head"]["sha"].clone())
                .unwrap_or(Value::Null);
            let mut row = json!({
                "id": id,
                "html_url": format!("{}/pull/{number}#discussion_r{id}", repo.web()),
                "body": body,
                "user": state.user(author),
                "commit_id": commit,
                "created_at": state.now(),
                "pull_request_review_id": review,
                "path": path,
                "original_line": line,
            });
            if let Some(reply_to) = reply_to {
                row["in_reply_to_id"] = json!(reply_to);
            }
            repo.review_comments.entry(number).or_default().push(row);
            id
        })
    }

    /// Add a review thread with its comments, each an author and a body, and answer its id.
    pub fn thread(
        &self,
        repo: &str,
        number: u64,
        path: &str,
        line: Option<u64>,
        resolved: bool,
        comments: &[(&str, &str)],
    ) -> String {
        self.with(repo, |state, repo| {
            let id = format!("PRRT_{}", state.next_id());
            let commit = repo
                .pulls
                .get(&number)
                .map(|pull| pull["head"]["sha"].clone())
                .unwrap_or(Value::Null);
            let nodes: Vec<Value> = comments
                .iter()
                .map(|(author, body)| {
                    let comment = state.next_id();
                    json!({
                        "id": format!("PRRC_{comment}"),
                        "author": state.actor(author),
                        "createdAt": state.now(),
                        "originalCommit": { "oid": commit },
                        "body": body,
                        "url": format!("{}/pull/{number}#discussion_r{comment}", repo.web()),
                    })
                })
                .collect();
            repo.threads.entry(number).or_default().push(json!({
                "id": id,
                "isResolved": resolved,
                "isOutdated": false,
                "path": path,
                "line": line,
                "comments": nodes,
            }));
            id
        })
    }

    /// What GraphQL reports of a pull request's merge: `MERGEABLE`, `CONFLICTING` or
    /// `UNKNOWN`, and how many commits it is behind its base.
    pub fn set_merge_state(&self, repo: &str, number: u64, mergeable: &str, behind: u64) {
        self.with(repo, |_, repo| {
            repo.merge_facts
                .insert(number, (mergeable.to_owned(), behind));
        });
    }

    /// Apply a failure or a delay to the next matching requests.
    pub fn inject(&self, rule: Injected) {
        lock(&self.shared).injected.push(rule);
    }

    /// Every request received so far, oldest first.
    pub fn requests(&self) -> Vec<Recorded> {
        lock(&self.shared).requests.clone()
    }

    /// How many requests of `method` had a path and query containing `path`.
    pub fn count(&self, method: &str, path: &str) -> usize {
        lock(&self.shared)
            .requests
            .iter()
            .filter(|request| {
                request.method == method
                    && format!("{}?{}", request.path, request.query).contains(path)
            })
            .count()
    }

    /// Forget the requests received so far.
    pub fn clear_requests(&self) {
        lock(&self.shared).requests.clear();
    }
}
