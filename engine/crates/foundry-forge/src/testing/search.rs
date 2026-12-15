//! GitHub's issue search, as much of it as the client asks: the qualifiers of
//! `workitem.search`, of the marker search of `workitem.create` and of the counts of
//! `repo.overview`.

use serde_json::Value;

use super::state::State;

/// Milliseconds since the epoch of an RFC 3339 time; `None` when it does not parse.
pub(super) fn time_of(text: &str) -> Option<i128> {
    time::OffsetDateTime::parse(text, &time::format_description::well_known::Rfc3339)
        .ok()
        .map(|at| at.unix_timestamp_nanos() / 1_000_000)
}

/// The terms of a query: words, and phrases kept whole between double quotes.
fn terms(query: &str) -> Vec<String> {
    let mut terms = Vec::new();
    let mut current = String::new();
    let mut quoted = false;
    for letter in query.chars() {
        match letter {
            '"' => {
                quoted = !quoted;
                if !quoted && !current.is_empty() {
                    terms.push(std::mem::take(&mut current));
                }
            }
            letter if letter.is_whitespace() && !quoted => {
                if !current.is_empty() {
                    terms.push(std::mem::take(&mut current));
                }
            }
            letter => current.push(letter),
        }
    }
    if !current.is_empty() {
        terms.push(current);
    }
    terms
}

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value[key].as_str().unwrap_or_default()
}

/// Every issue and pull request, as the issues endpoint serves them, that matches `query`.
pub(super) fn find(state: &State, query: &str) -> Vec<Value> {
    let terms = terms(query);
    let mut hits = Vec::new();
    for repo in state.repos.values() {
        'items: for (number, issue) in &repo.issues {
            let pull = repo.pulls.get(number);
            let mut words: Vec<String> = Vec::new();
            let mut body_only = false;
            for term in &terms {
                let (qualifier, value) = match term.split_once(':') {
                    Some((qualifier, value)) if !term.contains(' ') => (qualifier, value),
                    _ => {
                        words.push(term.to_lowercase());
                        continue;
                    }
                };
                let labels: Vec<String> = issue["labels"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|label| text(label, "name").to_lowercase())
                    .collect();
                let since = |field: &Value| {
                    let bound = value.trim_start_matches(">=");
                    field
                        .as_str()
                        .is_some_and(|at| time_of(at).is_some() && time_of(at) >= time_of(bound))
                };
                let matched = match (qualifier, value) {
                    ("repo", path) => repo.path.to_lowercase() == path.to_lowercase(),
                    ("is", "issue") => pull.is_none(),
                    ("is", "pr") => pull.is_some(),
                    ("is", "open") => text(issue, "state") == "open",
                    ("is", "closed") => text(issue, "state") == "closed",
                    ("is", "merged") => pull.is_some_and(|pull| pull["merged"] == true),
                    ("in", "body") => {
                        body_only = true;
                        true
                    }
                    ("no", "label") => labels.is_empty(),
                    ("label", label) => labels.contains(&label.to_lowercase()),
                    ("assignee", login) => {
                        let login = if login == "@me" {
                            state.viewer.as_str()
                        } else {
                            login
                        };
                        issue["assignees"].as_array().is_some_and(|assignees| {
                            assignees.iter().any(|assignee| {
                                text(assignee, "login").to_lowercase() == login.to_lowercase()
                            })
                        })
                    }
                    ("draft", "true") => pull.is_some_and(|pull| pull["draft"] == true),
                    ("review-requested", login) => {
                        let login = if login == "@me" {
                            state.viewer.as_str()
                        } else {
                            login
                        };
                        pull.is_some_and(|pull| {
                            pull["requested_reviewers"]
                                .as_array()
                                .is_some_and(|reviewers| {
                                    reviewers.iter().any(|reviewer| {
                                        text(reviewer, "login").to_lowercase()
                                            == login.to_lowercase()
                                    })
                                })
                        })
                    }
                    ("merged", _) => pull.is_some_and(|pull| since(&pull["merged_at"])),
                    ("closed", _) => since(&issue["closed_at"]),
                    // A term with a colon that is no qualifier is a word like any other.
                    _ => {
                        words.push(term.to_lowercase());
                        true
                    }
                };
                if !matched {
                    continue 'items;
                }
            }
            let title = text(issue, "title").to_lowercase();
            let body = text(issue, "body").to_lowercase();
            let found = words
                .iter()
                .all(|word| body.contains(word) || (!body_only && title.contains(word)));
            if found {
                hits.push(issue.clone());
            }
        }
    }
    hits
}
