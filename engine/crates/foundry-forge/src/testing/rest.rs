//! The REST endpoints of the fake GitHub: every one the client calls, with GitHub's shapes,
//! status codes and side effects.

use serde_json::{Value, json};

use super::search;
use super::state::{Repo, State};

/// What a route answers.
pub(super) struct Reply {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Reply {
    pub(super) fn json(status: u16, value: Value) -> Self {
        Self {
            status,
            headers: vec![("content-type".to_owned(), "application/json".to_owned())],
            body: value.to_string().into_bytes(),
        }
    }

    pub(super) fn message(status: u16, message: &str) -> Self {
        Self::json(status, json!({ "message": message }))
    }

    pub(super) fn empty(status: u16) -> Self {
        Self {
            status,
            headers: Vec::new(),
            body: Vec::new(),
        }
    }
}

fn not_found() -> Reply {
    Reply::message(404, "Not Found")
}

/// The decoded query parameters of a request.
pub(super) struct Query(pub Vec<(String, String)>);

impl Query {
    pub(super) fn get(&self, name: &str) -> Option<&str> {
        self.0
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    }

    fn number(&self, name: &str, default: usize) -> usize {
        self.get(name)
            .and_then(|value| value.parse().ok())
            .unwrap_or(default)
    }

    /// One page of `rows`, as GitHub pages a list: `per_page` (30 by default, 100 at most)
    /// and `page` (1 by default).
    pub(super) fn page(&self, rows: Vec<Value>) -> Vec<Value> {
        let per_page = self.number("per_page", 30).clamp(1, 100);
        let page = self.number("page", 1).max(1);
        rows.into_iter()
            .skip((page - 1) * per_page)
            .take(per_page)
            .collect()
    }
}

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value[key].as_str().unwrap_or_default()
}

/// A pull request as the single-pull endpoint serves it.
fn pull_view(repo: &Repo, number: u64) -> Option<Value> {
    let mut pull = repo.pulls.get(&number)?.clone();
    let listed = repo
        .files
        .get(&number)
        .map_or(0, |files| files.len() as u64);
    pull["changed_files"] = json!(repo.changed_files.get(&number).copied().unwrap_or(listed));
    Some(pull)
}

/// A pull request as a listing serves it: without the fields only a single read carries.
fn pull_listed(pull: &Value) -> Value {
    let mut listed = pull.clone();
    if let Some(map) = listed.as_object_mut() {
        map.remove("merged");
        map.remove("merged_by");
    }
    listed
}

/// The commit a ref names: a branch's head, or the ref itself.
fn commit_of(repo: &Repo, reference: &str) -> String {
    repo.branches
        .get(reference)
        .cloned()
        .unwrap_or_else(|| reference.to_owned())
}

fn repository(state: &State, repo: &Repo) -> Value {
    json!({
        "full_name": repo.path,
        "html_url": repo.web(),
        "url": state.repo_url(&repo.path),
        "private": repo.private,
        "visibility": if repo.private { "private" } else { "public" },
        "default_branch": repo.default_branch,
        "description": repo.description,
        "permissions": { "pull": true, "push": repo.push },
    })
}

fn issues(repo: &Repo, query: &Query) -> Vec<Value> {
    let state = query.get("state").unwrap_or("open");
    let labels: Vec<&str> = query
        .get("labels")
        .map(|labels| labels.split(',').collect())
        .unwrap_or_default();
    let mut rows: Vec<Value> = repo
        .issues
        .values()
        .filter(|issue| state == "all" || text(issue, "state") == state)
        .filter(|issue| {
            // GitHub matches label names without regard to case.
            labels.iter().all(|label| {
                issue["labels"].as_array().is_some_and(|known| {
                    known
                        .iter()
                        .any(|known| text(known, "name").to_lowercase() == label.to_lowercase())
                })
            })
        })
        .cloned()
        .collect();
    let key = match query.get("sort") {
        Some("updated") => "updated_at",
        _ => "created_at",
    };
    rows.sort_by(|left, right| {
        (text(left, key), left["number"].as_u64())
            .cmp(&(text(right, key), right["number"].as_u64()))
    });
    if query.get("direction") != Some("asc") {
        rows.reverse();
    }
    rows
}

fn pulls(repo: &Repo, query: &Query) -> Vec<Value> {
    let state = query.get("state").unwrap_or("open");
    let mut rows: Vec<Value> = repo
        .pulls
        .values()
        .filter(|pull| state == "all" || text(pull, "state") == state)
        .filter(|pull| {
            query.get("head").is_none_or(|head| {
                let owner = text(&pull["head"]["repo"], "full_name")
                    .split('/')
                    .next()
                    .unwrap_or_default();
                format!("{owner}:{}", text(&pull["head"], "ref")).to_lowercase()
                    == head.to_lowercase()
            })
        })
        .filter(|pull| {
            query
                .get("base")
                .is_none_or(|base| text(&pull["base"], "ref") == base)
        })
        .map(pull_listed)
        .collect();
    rows.sort_by_key(|pull| pull["number"].as_u64());
    if query.get("direction") != Some("asc") {
        rows.reverse();
    }
    rows
}

/// The REST API outside any repository.
pub(super) fn route(
    state: &mut State,
    method: &str,
    path: &[String],
    query: &Query,
    body: &Value,
) -> Reply {
    let segments: Vec<&str> = path.iter().map(String::as_str).collect();
    match (method, segments.as_slice()) {
        ("GET", ["user"]) => {
            let viewer = state.viewer.clone();
            Reply::json(200, state.user(&viewer))
        }
        ("GET", ["search", "issues"]) => {
            let mut hits = search::find(state, query.get("q").unwrap_or_default());
            hits.sort_by(|left, right| text(right, "updated_at").cmp(text(left, "updated_at")));
            let total = hits.len();
            Reply::json(
                200,
                json!({
                    "total_count": total,
                    "incomplete_results": state.search_incomplete,
                    "items": query.page(hits),
                }),
            )
        }
        (_, ["repos", owner, name, rest @ ..]) => {
            let key = format!("{owner}/{name}").to_lowercase();
            // The repository leaves the map while a route changes it, so the route can also
            // draw ids and times from the state.
            let Some(mut repo) = state.repos.remove(&key) else {
                return not_found();
            };
            let reply = in_repo(state, &mut repo, method, rest, query, body);
            state.repos.insert(key, repo);
            reply
        }
        _ => not_found(),
    }
}

fn in_repo(
    state: &mut State,
    repo: &mut Repo,
    method: &str,
    path: &[&str],
    query: &Query,
    body: &Value,
) -> Reply {
    let number = |text: &str| text.parse::<u64>().ok();
    let viewer = state.viewer.clone();
    match (method, path) {
        ("GET", []) => Reply::json(200, repository(state, repo)),

        // Issues, which GitHub also serves pull requests as.
        ("GET", ["issues"]) => Reply::json(200, json!(query.page(issues(repo, query)))),
        ("POST", ["issues"]) => {
            let created = state.new_issue(
                repo,
                text(body, "title"),
                text(body, "body"),
                &viewer,
                false,
            );
            Reply::json(201, repo.issues[&created].clone())
        }
        ("GET", ["issues", item]) => match number(item).and_then(|item| repo.issues.get(&item)) {
            Some(issue) => Reply::json(200, issue.clone()),
            None => not_found(),
        },
        ("PATCH", ["issues", item]) => {
            let Some(item) = number(item).filter(|item| repo.issues.contains_key(item)) else {
                return not_found();
            };
            let at = state.now();
            if let Some(issue) = repo.issues.get_mut(&item) {
                if let Some(wanted) = body["state"].as_str() {
                    issue["state"] = json!(wanted);
                    issue["closed_at"] = if wanted == "closed" {
                        json!(at)
                    } else {
                        Value::Null
                    };
                    issue["state_reason"] = body["state_reason"].clone();
                }
                for field in ["title", "body"] {
                    if let Some(value) = body[field].as_str() {
                        issue[field] = json!(value);
                    }
                }
            }
            state.touch(repo, item);
            Reply::json(200, repo.issues[&item].clone())
        }

        // Conversation comments.
        ("GET", ["issues", item, "comments"]) => {
            let Some(item) = number(item).filter(|item| repo.issues.contains_key(item)) else {
                return not_found();
            };
            let issue_url = format!("{}/issues/{item}", state.repo_url(&repo.path));
            let rows: Vec<Value> = repo
                .comments
                .values()
                .filter(|comment| text(comment, "issue_url") == issue_url)
                .filter(|comment| {
                    query.get("since").is_none_or(|since| {
                        search::time_of(text(comment, "updated_at")) >= search::time_of(since)
                    })
                })
                .cloned()
                .collect();
            Reply::json(200, json!(query.page(rows)))
        }
        ("POST", ["issues", item, "comments"]) => {
            let Some(item) = number(item).filter(|item| repo.issues.contains_key(item)) else {
                return not_found();
            };
            let id = state.new_comment(repo, item, &viewer, text(body, "body"));
            Reply::json(201, repo.comments[&id].clone())
        }
        ("GET", ["issues", "comments", id]) => {
            match number(id).and_then(|id| repo.comments.get(&id)) {
                Some(comment) => Reply::json(200, comment.clone()),
                None => not_found(),
            }
        }
        ("PATCH", ["issues", "comments", id]) => {
            let at = state.now();
            match number(id).and_then(|id| repo.comments.get_mut(&id)) {
                Some(comment) => {
                    comment["body"] = json!(text(body, "body"));
                    comment["updated_at"] = json!(at);
                    Reply::json(200, comment.clone())
                }
                None => not_found(),
            }
        }

        // Labels and the events that say who added them.
        ("GET", ["issues", item, "events"]) => {
            let Some(item) = number(item).filter(|item| repo.issues.contains_key(item)) else {
                return not_found();
            };
            let rows = repo.events.get(&item).cloned().unwrap_or_default();
            Reply::json(200, json!(query.page(rows)))
        }
        ("POST", ["issues", item, "labels"]) => {
            let Some(item) = number(item).filter(|item| repo.issues.contains_key(item)) else {
                return not_found();
            };
            let labels: Vec<String> = body["labels"]
                .as_array()
                .map(|labels| {
                    labels
                        .iter()
                        .filter_map(|label| label.as_str().map(str::to_owned))
                        .collect()
                })
                .unwrap_or_default();
            for label in labels {
                state.put_label(repo, item, &label, &viewer);
            }
            Reply::json(200, repo.issues[&item]["labels"].clone())
        }
        ("DELETE", ["issues", item, "labels", label]) => {
            let Some(item) = number(item).filter(|item| repo.issues.contains_key(item)) else {
                return not_found();
            };
            if !state.drop_label(repo, item, label, &viewer) {
                return Reply::message(404, "Label does not exist");
            }
            Reply::json(200, repo.issues[&item]["labels"].clone())
        }
        ("GET", ["labels", label]) => {
            // GitHub finds a label whatever its case and answers its own spelling.
            match repo
                .labels
                .iter()
                .find(|known| known.to_lowercase() == label.to_lowercase())
            {
                Some(known) => Reply::json(200, json!({ "name": known })),
                None => not_found(),
            }
        }

        // Assignees.
        ("GET", ["issues", item, "assignees", login]) => {
            if number(item).is_none_or(|item| !repo.issues.contains_key(&item)) {
                return not_found();
            }
            if repo
                .assignable
                .iter()
                .any(|known| known.to_lowercase() == login.to_lowercase())
            {
                Reply::empty(204)
            } else {
                not_found()
            }
        }
        ("POST", ["issues", item, "assignees"]) => {
            let Some(item) = number(item).filter(|item| repo.issues.contains_key(item)) else {
                return not_found();
            };
            let wanted: Vec<String> = body["assignees"]
                .as_array()
                .map(|logins| {
                    logins
                        .iter()
                        .filter_map(|login| login.as_str().map(str::to_owned))
                        .collect()
                })
                .unwrap_or_default();
            for login in wanted {
                // GitHub silently ignores a login it cannot assign.
                let Some(known) = repo
                    .assignable
                    .iter()
                    .find(|known| known.to_lowercase() == login.to_lowercase())
                    .cloned()
                else {
                    continue;
                };
                let user = state.user(&known);
                if let Some(assignees) = repo
                    .issues
                    .get_mut(&item)
                    .and_then(|issue| issue["assignees"].as_array_mut())
                    && !assignees
                        .iter()
                        .any(|assignee| assignee["login"] == known.as_str())
                {
                    assignees.push(user);
                }
            }
            state.touch(repo, item);
            Reply::json(201, repo.issues[&item].clone())
        }

        // Pull requests.
        ("GET", ["pulls"]) => Reply::json(200, json!(query.page(pulls(repo, query)))),
        ("POST", ["pulls"]) => create_pull(state, repo, body, &viewer),
        ("GET", ["pulls", item]) => match number(item).and_then(|item| pull_view(repo, item)) {
            Some(pull) => Reply::json(200, pull),
            None => not_found(),
        },
        ("PATCH", ["pulls", item]) => {
            let Some(item) = number(item).filter(|item| repo.pulls.contains_key(item)) else {
                return not_found();
            };
            let at = state.now();
            if body["state"] == "closed" {
                if let Some(pull) = repo.pulls.get_mut(&item) {
                    pull["state"] = json!("closed");
                    pull["closed_at"] = json!(at);
                }
                if let Some(issue) = repo.issues.get_mut(&item) {
                    issue["state"] = json!("closed");
                    issue["closed_at"] = json!(at);
                }
            }
            state.touch(repo, item);
            match pull_view(repo, item) {
                Some(pull) => Reply::json(200, pull),
                None => not_found(),
            }
        }
        ("PUT", ["pulls", item, "merge"]) => {
            let Some(item) = number(item).filter(|item| repo.pulls.contains_key(item)) else {
                return not_found();
            };
            let pull = &repo.pulls[&item];
            if text(pull, "state") != "open" || pull["draft"] == true {
                return Reply::message(405, "Pull Request is not mergeable");
            }
            if body["sha"].as_str() != pull["head"]["sha"].as_str() {
                return Reply::message(
                    409,
                    "Head branch was modified. Review and try the merge again.",
                );
            }
            let squash = body["merge_method"] == "squash";
            match state.merge(repo, item, squash, &viewer) {
                Some(commit) => Reply::json(
                    200,
                    json!({ "sha": commit, "merged": true, "message": "Pull Request successfully merged" }),
                ),
                None => Reply::message(405, "Pull Request is not mergeable"),
            }
        }
        ("GET", ["pulls", item, "files"]) => {
            match number(item).filter(|item| repo.pulls.contains_key(item)) {
                Some(item) => {
                    let rows = repo.files.get(&item).cloned().unwrap_or_default();
                    Reply::json(200, json!(query.page(rows)))
                }
                None => not_found(),
            }
        }
        ("GET", ["pulls", item, "reviews"]) => {
            match number(item).filter(|item| repo.pulls.contains_key(item)) {
                Some(item) => {
                    let rows = repo.reviews.get(&item).cloned().unwrap_or_default();
                    Reply::json(200, json!(query.page(rows)))
                }
                None => not_found(),
            }
        }
        ("POST", ["pulls", item, "reviews"]) => {
            let Some(item) = number(item).filter(|item| repo.pulls.contains_key(item)) else {
                return not_found();
            };
            submit_review(state, repo, item, body, &viewer)
        }
        ("GET", ["pulls", item, "reviews", review]) => {
            let found = number(item)
                .and_then(|item| repo.reviews.get(&item))
                .and_then(|reviews| {
                    reviews
                        .iter()
                        .find(|known| known["id"].as_u64() == number(review))
                });
            match found {
                Some(review) => Reply::json(200, review.clone()),
                None => not_found(),
            }
        }
        ("GET", ["pulls", item, "comments"]) => {
            match number(item).filter(|item| repo.pulls.contains_key(item)) {
                Some(item) => {
                    let rows = repo.review_comments.get(&item).cloned().unwrap_or_default();
                    Reply::json(200, json!(query.page(rows)))
                }
                None => not_found(),
            }
        }

        // Checks, statuses and the workflow runs behind them.
        ("GET", ["commits", reference, "check-runs"]) => {
            let commit = commit_of(repo, reference);
            let rows: Vec<Value> = repo
                .check_runs
                .iter()
                .filter(|run| text(run, "head_sha") == commit)
                .cloned()
                .collect();
            let total = rows.len();
            Reply::json(
                200,
                json!({ "total_count": total, "check_runs": query.page(rows) }),
            )
        }
        ("GET", ["commits", reference, "statuses"]) => {
            let commit = commit_of(repo, reference);
            let rows: Vec<Value> = repo
                .statuses
                .iter()
                .filter(|status| text(status, "sha") == commit)
                .cloned()
                .collect();
            Reply::json(200, json!(query.page(rows)))
        }
        ("GET", ["actions", "runs"]) => {
            let rows: Vec<Value> = repo
                .workflow_runs
                .iter()
                .filter(|run| {
                    query
                        .get("head_sha")
                        .is_none_or(|sha| text(run, "head_sha") == sha)
                })
                .cloned()
                .collect();
            let total = rows.len();
            Reply::json(
                200,
                json!({ "total_count": total, "workflow_runs": query.page(rows) }),
            )
        }
        ("GET", ["check-runs", id]) => {
            match repo
                .check_runs
                .iter()
                .find(|run| run["id"].as_u64() == number(id))
            {
                Some(run) => Reply::json(200, run.clone()),
                None => not_found(),
            }
        }
        ("GET", ["actions", "jobs", id, "logs"]) => {
            if !repo.logs.contains_key(*id) {
                return not_found();
            }
            // GitHub answers with a short-lived signed URL on another host, to be fetched
            // without the token.
            Reply {
                status: 302,
                headers: vec![(
                    "location".to_owned(),
                    format!("{}/_signed/logs/{}/{id}", state.base, repo.path),
                )],
                body: Vec::new(),
            }
        }

        // What the base branch requires.
        ("GET", ["rules", "branches", branch]) => {
            let rows = repo.rules.get(*branch).cloned().unwrap_or_default();
            Reply::json(200, json!(query.page(rows)))
        }
        ("GET", ["branches", branch]) => match repo.branches.get(*branch) {
            Some(commit) => {
                let protection = repo.protection.get(*branch);
                Reply::json(
                    200,
                    json!({
                        "name": branch,
                        "commit": { "sha": commit },
                        "protected": protection.is_some(),
                        "protection": protection.cloned().unwrap_or_else(|| json!({ "enabled": false })),
                    }),
                )
            }
            None => Reply::message(404, "Branch not found"),
        },

        // Git objects, which `attachment.put` writes.
        ("GET", ["git", "ref", "heads", branch]) => match repo.branches.get(*branch) {
            Some(commit) => Reply::json(
                200,
                json!({ "ref": format!("refs/heads/{branch}"), "object": { "sha": commit, "type": "commit" } }),
            ),
            None => not_found(),
        },
        ("GET", ["git", "commits", commit]) => match repo.commits.get(*commit) {
            Some(object) => Reply::json(200, object.clone()),
            None => not_found(),
        },
        ("GET", ["git", "trees", tree]) => match repo.trees.get(*tree) {
            Some(names) => Reply::json(
                200,
                json!({
                    "sha": tree,
                    "tree": names.iter().map(|name| json!({ "path": name })).collect::<Vec<_>>(),
                }),
            ),
            None => not_found(),
        },
        ("POST", ["git", "blobs"]) => Reply::json(201, json!({ "sha": state.sha() })),
        ("POST", ["git", "trees"]) => {
            let mut names = body["base_tree"]
                .as_str()
                .and_then(|base| repo.trees.get(base))
                .cloned()
                .unwrap_or_default();
            for entry in body["tree"].as_array().into_iter().flatten() {
                names.push(text(entry, "path").to_owned());
            }
            let tree = state.sha();
            repo.trees.insert(tree.clone(), names);
            Reply::json(201, json!({ "sha": tree }))
        }
        ("POST", ["git", "commits"]) => {
            let commit = state.sha();
            let parents: Vec<Value> = body["parents"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|parent| json!({ "sha": parent }))
                .collect();
            repo.commits.insert(
                commit.clone(),
                json!({ "sha": commit, "tree": { "sha": body["tree"] }, "parents": parents }),
            );
            Reply::json(
                201,
                json!({ "sha": commit, "tree": { "sha": body["tree"] } }),
            )
        }
        ("POST", ["git", "refs"]) => {
            let name = text(body, "ref")
                .trim_start_matches("refs/heads/")
                .to_owned();
            if repo.branches.contains_key(&name) {
                return Reply::message(422, "Reference already exists");
            }
            repo.branches
                .insert(name.clone(), text(body, "sha").to_owned());
            Reply::json(
                201,
                json!({ "ref": format!("refs/heads/{name}"), "object": { "sha": body["sha"], "type": "commit" } }),
            )
        }
        ("PATCH", ["git", "refs", "heads", branch]) => {
            if !repo.branches.contains_key(*branch) {
                return Reply::message(422, "Reference does not exist");
            }
            repo.branches
                .insert((*branch).to_owned(), text(body, "sha").to_owned());
            Reply::json(
                200,
                json!({ "ref": format!("refs/heads/{branch}"), "object": { "sha": body["sha"], "type": "commit" } }),
            )
        }
        _ => not_found(),
    }
}

fn create_pull(state: &mut State, repo: &mut Repo, body: &Value, viewer: &str) -> Reply {
    let invalid = || Reply::message(422, "Validation Failed");
    let (owner, branch) = match text(body, "head").split_once(':') {
        Some((owner, branch)) => (Some(owner.to_owned()), branch.to_owned()),
        None => (None, text(body, "head").to_owned()),
    };
    let base = text(body, "base").to_owned();
    // The head of a fork is named by its owner and, for a repository of another name, by
    // `head_repo`.
    let head_repo = match owner {
        Some(owner) => {
            let name = body["head_repo"]
                .as_str()
                .or_else(|| repo.path.split('/').nth(1))
                .unwrap_or_default();
            format!("{owner}/{name}")
        }
        None => repo.path.clone(),
    };
    let head_sha = if head_repo.to_lowercase() == repo.path.to_lowercase() {
        repo.branches.get(&branch).cloned()
    } else {
        state
            .repos
            .get(&head_repo.to_lowercase())
            .and_then(|fork| fork.branches.get(&branch).cloned())
    };
    let Some(head_sha) = head_sha else {
        return invalid();
    };
    if !repo.branches.contains_key(&base) {
        return invalid();
    }
    let duplicate = repo.pulls.values().any(|pull| {
        text(pull, "state") == "open"
            && text(&pull["head"], "ref") == branch
            && text(&pull["head"]["repo"], "full_name").to_lowercase() == head_repo.to_lowercase()
            && text(&pull["base"], "ref") == base
    });
    if duplicate {
        return invalid();
    }
    let head_repo = if head_repo.to_lowercase() == repo.path.to_lowercase() {
        repo.path.clone()
    } else {
        state
            .repos
            .get(&head_repo.to_lowercase())
            .map_or(head_repo, |fork| fork.path.clone())
    };
    let created = state.new_pull(
        repo,
        text(body, "title"),
        text(body, "body"),
        viewer,
        &branch,
        &head_sha,
        &head_repo,
        &base,
        body["draft"] == true,
    );
    match pull_view(repo, created) {
        Some(pull) => Reply::json(201, pull),
        None => not_found(),
    }
}

fn submit_review(
    state: &mut State,
    repo: &mut Repo,
    item: u64,
    body: &Value,
    viewer: &str,
) -> Reply {
    let id = state.next_id();
    let at = state.now();
    let commit = body["commit_id"].clone();
    let review = json!({
        "id": id,
        "html_url": format!("{}/pull/{item}#pullrequestreview-{id}", repo.web()),
        "body": text(body, "body"),
        "user": state.user(viewer),
        "commit_id": commit,
        "state": "COMMENTED",
        "submitted_at": at,
    });
    repo.reviews.entry(item).or_default().push(review.clone());
    for comment in body["comments"].as_array().into_iter().flatten() {
        let comment_id = state.next_id();
        let row = json!({
            "id": comment_id,
            "html_url": format!("{}/pull/{item}#discussion_r{comment_id}", repo.web()),
            "body": text(comment, "body"),
            "user": state.user(viewer),
            "commit_id": commit,
            "created_at": at,
            "pull_request_review_id": id,
            "path": text(comment, "path"),
            "original_line": comment["line"],
        });
        repo.review_comments.entry(item).or_default().push(row);
    }
    state.touch(repo, item);
    Reply::json(200, review)
}
