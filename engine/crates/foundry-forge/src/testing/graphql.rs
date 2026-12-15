//! The GraphQL queries and the one mutation the client sends, answered from the same state
//! as the REST endpoints.

use serde_json::{Map, Value, json};

use super::rest::Reply;
use super::search;
use super::state::{Repo, State};

/// The page size of a thread's comments, as the client asks for them.
const COMMENT_PAGE: usize = 100;

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value[key].as_str().unwrap_or_default()
}

fn data(value: Value) -> Reply {
    Reply::json(200, json!({ "data": value }))
}

fn repo_of<'a>(state: &'a State, variables: &Value) -> Option<&'a Repo> {
    let key = format!("{}/{}", text(variables, "owner"), text(variables, "name")).to_lowercase();
    state.repos.get(&key)
}

/// One page of a thread's comments, after the cursor, which is the index of the next one.
fn comment_page(comments: &[Value], after: Option<&str>) -> Value {
    let start = after
        .and_then(|after| after.parse::<usize>().ok())
        .unwrap_or(0);
    let end = (start + COMMENT_PAGE).min(comments.len());
    json!({
        "pageInfo": { "hasNextPage": end < comments.len(), "endCursor": end.to_string() },
        "nodes": comments.get(start..end).unwrap_or_default(),
    })
}

fn overview(state: &mut State, variables: &Value) -> Reply {
    let with_actor = variables["actor"] == true;
    if with_actor && state.viewer_hidden {
        // A token that cannot read its own account: GitHub answers the rest and names the
        // fields it refused.
        return Reply::json(
            200,
            json!({
                "data": null,
                "errors": [{ "type": "FORBIDDEN", "path": ["viewer"], "message": "Resource not accessible by integration" }],
            }),
        );
    }
    let mut answer = Map::new();
    if with_actor {
        answer.insert("viewer".to_owned(), json!({ "login": state.viewer }));
    }
    for (name, value) in variables.as_object().into_iter().flatten() {
        let Some(query) = value.as_str().filter(|query| query.starts_with("repo:")) else {
            continue;
        };
        // A field the query includes only for an actor is absent without one.
        if !with_actor && name.ends_with("_actor") {
            continue;
        }
        answer.insert(
            name.clone(),
            json!({ "issueCount": search::find(state, query).len() }),
        );
    }
    let key = format!("{}/{}", text(variables, "owner"), text(variables, "name")).to_lowercase();
    let limit = variables["limit"].as_u64().unwrap_or(5) as usize;
    let Some(repo) = state.repos.remove(&key) else {
        answer.insert("repository".to_owned(), Value::Null);
        return data(Value::Object(answer));
    };
    let newest = |pulls: bool, state: &mut State| -> Vec<Value> {
        let mut open: Vec<&Value> = repo
            .issues
            .iter()
            .filter(|(number, issue)| {
                repo.pulls.contains_key(number) == pulls && text(issue, "state") == "open"
            })
            .map(|(_, issue)| issue)
            .collect();
        open.sort_by(|left, right| text(right, "updated_at").cmp(text(left, "updated_at")));
        open.into_iter()
            .take(limit)
            .map(|issue| {
                let number = issue["number"].as_u64().unwrap_or_default();
                let mut node = json!({
                    "number": number,
                    "title": issue["title"],
                    "url": issue["html_url"],
                    "updatedAt": issue["updated_at"],
                    "author": state.actor(text(&issue["user"], "login")),
                    "labels": { "nodes": issue["labels"] },
                });
                if pulls {
                    node["isDraft"] = repo.pulls[&number]["draft"].clone();
                }
                node
            })
            .collect()
    };
    let pull_requests = newest(true, state);
    let issues = newest(false, state);
    answer.insert(
        "repository".to_owned(),
        json!({
            "nameWithOwner": repo.path,
            "description": repo.description,
            "url": repo.web(),
            "stargazerCount": repo.stars,
            "forkCount": repo.forks,
            "defaultBranchRef": repo.default_branch.as_ref().map(|name| json!({ "name": name })),
            "latestRelease": repo.latest_release.as_ref().map(|tag| {
                json!({ "tagName": tag, "url": format!("{}/releases/tag/{tag}", repo.web()) })
            }),
            "bugLabel": repo.labels.iter().find(|label| label.as_str() == "bug").map(|name| json!({ "name": name })),
            "pullRequests": { "nodes": pull_requests },
            "issues": { "nodes": issues },
        }),
    );
    state.repos.insert(key, repo);
    data(Value::Object(answer))
}

/// Answer one GraphQL request.
pub(super) fn route(state: &mut State, body: &Value) -> Reply {
    let query = text(body, "query");
    let variables = &body["variables"];
    if query.contains("markPullRequestReadyForReview") {
        let id = text(variables, "id").to_owned();
        for repo in state.repos.values_mut() {
            if let Some(pull) = repo
                .pulls
                .values_mut()
                .find(|pull| pull["node_id"] == id.as_str())
            {
                pull["draft"] = json!(false);
                return data(
                    json!({ "markPullRequestReadyForReview": { "pullRequest": { "id": id } } }),
                );
            }
        }
        return Reply::json(
            200,
            json!({
                "data": { "markPullRequestReadyForReview": null },
                "errors": [{ "type": "NOT_FOUND", "message": format!("Could not resolve to a node with the global id of '{id}'") }],
            }),
        );
    }
    if query.contains("nameWithOwner") {
        return overview(state, variables);
    }
    if query.contains("PullRequestReviewThread") {
        let id = text(variables, "id");
        let thread = state
            .repos
            .values()
            .flat_map(|repo| repo.threads.values().flatten())
            .find(|thread| thread["id"] == id);
        return data(json!({
            "node": thread.map(|thread| {
                json!({
                    "comments": comment_page(
                        thread["comments"].as_array().map_or(&[][..], Vec::as_slice),
                        variables["after"].as_str(),
                    ),
                })
            }),
        }));
    }
    let Some(repo) = repo_of(state, variables) else {
        return data(json!({ "repository": null }));
    };
    if query.contains("defaultBranchRef") {
        let branch = repo.default_branch.as_ref().and_then(|name| {
            repo.branches
                .get(name)
                .map(|commit| json!({ "name": name, "target": { "oid": commit } }))
        });
        return data(json!({ "repository": { "defaultBranchRef": branch } }));
    }
    let number = variables["number"].as_u64().unwrap_or_default();
    let Some(pull) = repo.pulls.get(&number) else {
        return data(json!({ "repository": { "pullRequest": null } }));
    };
    let (mergeable, behind) = repo
        .merge_facts
        .get(&number)
        .cloned()
        .unwrap_or_else(|| ("MERGEABLE".to_owned(), 0));
    if query.contains("reviewThreads") {
        let threads = repo.threads.get(&number).cloned().unwrap_or_default();
        let start = variables["after"]
            .as_str()
            .and_then(|after| after.parse::<usize>().ok())
            .unwrap_or(0);
        let end = (start + 100).min(threads.len());
        let nodes: Vec<Value> = threads
            .get(start..end)
            .unwrap_or_default()
            .iter()
            .map(|thread| {
                let mut node = thread.clone();
                node["comments"] = comment_page(
                    thread["comments"].as_array().map_or(&[][..], Vec::as_slice),
                    None,
                );
                node
            })
            .collect();
        return data(json!({
            "repository": { "pullRequest": { "reviewThreads": {
                "pageInfo": { "hasNextPage": end < threads.len(), "endCursor": end.to_string() },
                "nodes": nodes,
            } } },
        }));
    }
    if query.contains("headRefOid") {
        return data(json!({
            "repository": { "pullRequest": {
                "headRefOid": pull["head"]["sha"],
                "mergeable": mergeable,
                "mergeCommit": pull["merge_commit_sha"].as_str().map(|commit| json!({ "oid": commit })),
            } },
        }));
    }
    if query.contains("baseRefName") {
        let base = text(&pull["base"], "ref");
        let branch = repo.branches.get(base).map(|commit| {
            json!({ "name": base, "target": { "oid": commit }, "compare": { "behindBy": behind } })
        });
        return data(json!({
            "repository": { "pullRequest": { "baseRefName": base, "baseRef": branch } },
        }));
    }
    Reply::json(
        200,
        json!({ "data": null, "errors": [{ "message": "the fake GitHub does not know this query" }] }),
    )
}
