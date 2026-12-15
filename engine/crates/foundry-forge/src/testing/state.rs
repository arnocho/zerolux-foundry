//! What the fake GitHub holds: repositories with their issues, pull requests, comments, label
//! events, reviews, checks and git objects, kept as the JSON GitHub would serve.

use std::collections::BTreeMap;
use std::time::Duration;

use serde_json::{Value, json};

/// One request the fake received.
#[derive(Debug, Clone, PartialEq)]
pub struct Recorded {
    /// The HTTP method.
    pub method: String,
    /// The path, percent-decoding not applied.
    pub path: String,
    /// The raw query string, empty when there is none.
    pub query: String,
    /// The request headers, lower-case names, without `authorization`.
    pub headers: Vec<(String, String)>,
    /// Whether an `authorization` header was sent at all.
    pub sent_authorization: bool,
    /// Whether it carried the fake's token.
    pub authorized: bool,
    /// The JSON body, when there was one.
    pub body: Option<Value>,
}

/// A failure or a delay the fake applies to the next matching requests.
#[derive(Debug, Clone)]
pub struct Injected {
    pub(super) method: Option<String>,
    pub(super) path: String,
    pub(super) remaining: usize,
    pub(super) status: Option<u16>,
    pub(super) headers: Vec<(String, String)>,
    pub(super) body: Option<String>,
    pub(super) delay: Option<Duration>,
    pub(super) after_effect: bool,
}

impl Injected {
    /// Answer the next request whose method is `method` and whose path and query contain
    /// `path` with `status` and GitHub's usual `{ "message": ... }` body.
    pub fn status(method: &str, path: &str, status: u16) -> Self {
        Self {
            method: Some(method.to_owned()),
            path: path.to_owned(),
            remaining: 1,
            status: Some(status),
            headers: Vec::new(),
            body: None,
            delay: None,
            after_effect: false,
        }
    }

    /// Hold the next matching request for `delay`, then answer it normally.
    pub fn delay(method: &str, path: &str, delay: Duration) -> Self {
        Self {
            status: None,
            delay: Some(delay),
            ..Self::status(method, path, 200)
        }
    }

    /// Apply to the next `times` matching requests instead of one.
    pub fn times(mut self, times: usize) -> Self {
        self.remaining = times;
        self
    }

    /// Add a response header, such as `retry-after` or `x-ratelimit-remaining`.
    pub fn header(mut self, name: &str, value: &str) -> Self {
        self.headers.push((name.to_owned(), value.to_owned()));
        self
    }

    /// Answer with this exact body, for a response that is not the JSON a client expects.
    pub fn body(mut self, body: &str) -> Self {
        self.body = Some(body.to_owned());
        self
    }

    /// Let the request take effect, then answer with the failure: a write whose answer is lost.
    pub fn after_effect(mut self) -> Self {
        self.after_effect = true;
        self
    }

    /// Also hold the request for `delay` before the injected answer.
    pub fn held(mut self, delay: Duration) -> Self {
        self.delay = Some(delay);
        self
    }
}

/// One repository.
#[derive(Debug, Default)]
pub(super) struct Repo {
    pub path: String,
    pub default_branch: Option<String>,
    pub private: bool,
    pub push: bool,
    pub description: Option<String>,
    pub stars: u64,
    pub forks: u64,
    pub latest_release: Option<String>,
    pub labels: Vec<String>,
    pub assignable: Vec<String>,
    pub next_number: u64,
    pub issues: BTreeMap<u64, Value>,
    pub pulls: BTreeMap<u64, Value>,
    pub comments: BTreeMap<u64, Value>,
    pub events: BTreeMap<u64, Vec<Value>>,
    pub reviews: BTreeMap<u64, Vec<Value>>,
    pub review_comments: BTreeMap<u64, Vec<Value>>,
    pub files: BTreeMap<u64, Vec<Value>>,
    /// A `changed_files` that disagrees with the listed files, to play a truncated list.
    pub changed_files: BTreeMap<u64, u64>,
    pub check_runs: Vec<Value>,
    /// Commit statuses, newest first, each with the `sha` it is on.
    pub statuses: Vec<Value>,
    pub workflow_runs: Vec<Value>,
    pub rules: BTreeMap<String, Vec<Value>>,
    pub protection: BTreeMap<String, Value>,
    pub branches: BTreeMap<String, String>,
    pub commits: BTreeMap<String, Value>,
    pub trees: BTreeMap<String, Vec<String>>,
    pub threads: BTreeMap<u64, Vec<Value>>,
    /// `mergeable` and `behindBy` of a pull request, as GraphQL reports them.
    pub merge_facts: BTreeMap<u64, (String, u64)>,
    pub logs: BTreeMap<String, Vec<u8>>,
}

impl Repo {
    pub(super) fn web(&self) -> String {
        format!("https://github.com/{}", self.path)
    }
}

/// Everything the fake holds.
#[derive(Debug)]
pub(super) struct State {
    pub base: String,
    pub token: String,
    pub repos: BTreeMap<String, Repo>,
    pub viewer: String,
    users: BTreeMap<String, u64>,
    next: u64,
    ticks: i64,
    pub requests: Vec<Recorded>,
    pub injected: Vec<Injected>,
    pub search_incomplete: bool,
    pub viewer_hidden: bool,
}

/// The fake's clock starts here and moves one second per event.
const EPOCH: i64 = 1_772_323_200; // 2026-03-01T00:00:00Z

pub(super) fn rfc3339(seconds: i64) -> String {
    match time::OffsetDateTime::from_unix_timestamp(seconds) {
        Ok(at) => format!(
            "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z",
            at.year(),
            u8::from(at.month()),
            at.day(),
            at.hour(),
            at.minute(),
            at.second()
        ),
        Err(_) => "1970-01-01T00:00:00Z".to_owned(),
    }
}

impl State {
    pub(super) fn new(base: String, token: String) -> Self {
        Self {
            base,
            token,
            repos: BTreeMap::new(),
            viewer: "foundry-bot".to_owned(),
            users: BTreeMap::new(),
            next: 1000,
            ticks: 0,
            requests: Vec::new(),
            injected: Vec::new(),
            search_incomplete: false,
            viewer_hidden: false,
        }
    }

    pub(super) fn next_id(&mut self) -> u64 {
        self.next += 1;
        self.next
    }

    /// A new 40-character object id.
    pub(super) fn sha(&mut self) -> String {
        format!("{:040x}", self.next_id())
    }

    /// The time now; each call is one second later than the last.
    pub(super) fn now(&mut self) -> String {
        self.ticks += 1;
        rfc3339(EPOCH + self.ticks)
    }

    fn user_id(&mut self, login: &str) -> u64 {
        let key = login.to_lowercase();
        if let Some(id) = self.users.get(&key) {
            return *id;
        }
        let id = self.next_id();
        self.users.insert(key, id);
        id
    }

    fn user_kind(login: &str) -> &'static str {
        if login.ends_with("[bot]") {
            "Bot"
        } else {
            "User"
        }
    }

    /// A REST user.
    pub(super) fn user(&mut self, login: &str) -> Value {
        json!({ "id": self.user_id(login), "login": login, "type": Self::user_kind(login) })
    }

    /// A GraphQL actor.
    pub(super) fn actor(&mut self, login: &str) -> Value {
        let id = self.user_id(login);
        json!({
            "__typename": Self::user_kind(login),
            "login": login,
            "id": format!("U_node_{id}"),
            "databaseId": id,
        })
    }

    pub(super) fn repo_url(&self, path: &str) -> String {
        format!("{}/repos/{path}", self.base)
    }

    /// Create an issue, or the issue side of a pull request.
    pub(super) fn new_issue(
        &mut self,
        repo: &mut Repo,
        title: &str,
        body: &str,
        author: &str,
        pull: bool,
    ) -> u64 {
        repo.next_number += 1;
        let number = repo.next_number;
        let at = self.now();
        let kind = if pull { "pull" } else { "issues" };
        let mut issue = json!({
            "id": self.next_id(),
            "number": number,
            "repository_url": self.repo_url(&repo.path),
            "html_url": format!("{}/{kind}/{number}", repo.web()),
            "title": title,
            "body": body,
            "state": "open",
            "state_reason": null,
            "labels": [],
            "assignees": [],
            "user": self.user(author),
            "created_at": at,
            "updated_at": at,
            "closed_at": null,
        });
        if pull && let Some(map) = issue.as_object_mut() {
            map.insert(
                "pull_request".to_owned(),
                json!({ "url": format!("{}/pulls/{number}", self.repo_url(&repo.path)) }),
            );
        }
        repo.issues.insert(number, issue);
        number
    }

    /// Create a pull request and its issue side. `head_repo` is the path of the repository the
    /// branch lives in.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn new_pull(
        &mut self,
        repo: &mut Repo,
        title: &str,
        body: &str,
        author: &str,
        head: &str,
        head_sha: &str,
        head_repo: &str,
        base: &str,
        draft: bool,
    ) -> u64 {
        let number = self.new_issue(repo, title, body, author, true);
        let id = self.next_id();
        let base_sha = repo
            .branches
            .get(base)
            .cloned()
            .unwrap_or_else(|| "0".repeat(40));
        let created = repo.issues[&number]["created_at"].clone();
        let pull = json!({
            "id": id,
            "number": number,
            "node_id": format!("PR_node_{id}"),
            "html_url": format!("{}/pull/{number}", repo.web()),
            "title": title,
            "body": body,
            "state": "open",
            "draft": draft,
            "merged": false,
            "merge_commit_sha": null,
            "maintainer_can_modify": false,
            "user": self.user(author),
            "created_at": created,
            "merged_at": null,
            "closed_at": null,
            "merged_by": null,
            "head": { "ref": head, "sha": head_sha, "repo": { "full_name": head_repo } },
            "base": { "ref": base, "sha": base_sha, "repo": { "full_name": repo.path } },
        });
        repo.pulls.insert(number, pull);
        number
    }

    /// Add a conversation comment.
    pub(super) fn new_comment(
        &mut self,
        repo: &mut Repo,
        number: u64,
        author: &str,
        body: &str,
    ) -> u64 {
        let id = self.next_id();
        let at = self.now();
        let kind = if repo.pulls.contains_key(&number) {
            "pull"
        } else {
            "issues"
        };
        repo.comments.insert(
            id,
            json!({
                "id": id,
                "html_url": format!("{}/{kind}/{number}#issuecomment-{id}", repo.web()),
                "issue_url": format!("{}/issues/{number}", self.repo_url(&repo.path)),
                "body": body,
                "user": self.user(author),
                "created_at": at,
                "updated_at": at,
            }),
        );
        self.touch(repo, number);
        id
    }

    /// Mark an item changed now.
    pub(super) fn touch(&mut self, repo: &mut Repo, number: u64) {
        let at = self.now();
        if let Some(issue) = repo.issues.get_mut(&number) {
            issue["updated_at"] = json!(at);
        }
    }

    /// Put a label on an item and record GitHub's `labeled` event. The label becomes a
    /// repository label, as GitHub creates one that does not exist.
    pub(super) fn put_label(&mut self, repo: &mut Repo, number: u64, label: &str, actor: &str) {
        if !repo.labels.iter().any(|known| known == label) {
            repo.labels.push(label.to_owned());
        }
        let Some(issue) = repo.issues.get_mut(&number) else {
            return;
        };
        let Some(labels) = issue["labels"].as_array_mut() else {
            return;
        };
        if labels.iter().any(|known| known["name"] == label) {
            return;
        }
        labels.push(json!({ "name": label }));
        let event = json!({
            "id": self.next_id(),
            "event": "labeled",
            "created_at": self.now(),
            "actor": self.user(actor),
            "label": { "name": label },
        });
        repo.events.entry(number).or_default().push(event);
        self.touch(repo, number);
    }

    /// Take a label off an item; `false` when it was not on it.
    pub(super) fn drop_label(
        &mut self,
        repo: &mut Repo,
        number: u64,
        label: &str,
        actor: &str,
    ) -> bool {
        let Some(labels) = repo
            .issues
            .get_mut(&number)
            .and_then(|issue| issue["labels"].as_array_mut())
        else {
            return false;
        };
        let before = labels.len();
        labels.retain(|known| known["name"] != label);
        if labels.len() == before {
            return false;
        }
        let event = json!({
            "id": self.next_id(),
            "event": "unlabeled",
            "created_at": self.now(),
            "actor": self.user(actor),
            "label": { "name": label },
        });
        repo.events.entry(number).or_default().push(event);
        self.touch(repo, number);
        true
    }

    /// Merge a pull request as GitHub does: a new commit on the base branch, the pull request
    /// merged and closed, its issue side closed. Answers the merge commit.
    pub(super) fn merge(
        &mut self,
        repo: &mut Repo,
        number: u64,
        squash: bool,
        by: &str,
    ) -> Option<String> {
        let pull = repo.pulls.get(&number)?;
        let head = pull["head"]["sha"].as_str()?.to_owned();
        let base = pull["base"]["ref"].as_str()?.to_owned();
        let base_sha = repo
            .branches
            .get(&base)
            .cloned()
            .unwrap_or_else(|| pull["base"]["sha"].as_str().unwrap_or_default().to_owned());
        let commit = self.sha();
        let tree = self.sha();
        let parents = if squash {
            vec![base_sha]
        } else {
            vec![base_sha, head]
        };
        repo.commits.insert(
            commit.clone(),
            json!({
                "sha": commit,
                "tree": { "sha": tree },
                "parents": parents.iter().map(|sha| json!({ "sha": sha })).collect::<Vec<_>>(),
            }),
        );
        repo.branches.insert(base, commit.clone());
        let at = self.now();
        let merged_by = self.user(by);
        if let Some(pull) = repo.pulls.get_mut(&number) {
            pull["merged"] = json!(true);
            pull["state"] = json!("closed");
            pull["merged_at"] = json!(at);
            pull["closed_at"] = json!(at);
            pull["merge_commit_sha"] = json!(commit);
            pull["merged_by"] = merged_by;
        }
        if let Some(issue) = repo.issues.get_mut(&number) {
            issue["state"] = json!("closed");
            issue["closed_at"] = json!(at);
        }
        self.touch(repo, number);
        Some(commit)
    }
}
