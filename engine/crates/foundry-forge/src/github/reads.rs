use serde::Deserialize;

use crate::error::{ErrorKind, Fault};
use crate::github::api::{Api, encode_component};
use crate::github::wire::{
    IssueComment, ItemFacts, User, actor, exists, item_record, subject_record,
};
use crate::github::workitems::{epoch_millis, read_issue};
use crate::model::{
    ActorSelf, Comment, ItemRef, ItemState, PrFile, PrFiles, RepoRef, SearchItem, SearchResult,
    SearchState, SubjectKind, SubjectRef, WorkItemComments,
};
use crate::request::WORKITEM_SEARCH_DEFAULT_LIMIT;

#[derive(Deserialize)]
struct HeadSha {
    sha: String,
}

#[derive(Deserialize)]
struct PullFileCount {
    changed_files: u64,
    head: HeadSha,
}

#[derive(Deserialize)]
struct PullFile {
    filename: String,
    #[serde(default)]
    previous_filename: Option<String>,
    status: String,
    #[serde(default)]
    patch: Option<String>,
}

const FILE_STATUSES: [&str; 7] = [
    "added",
    "removed",
    "modified",
    "renamed",
    "copied",
    "changed",
    "unchanged",
];

/// `pr.files`: every file a pull request changes, with the head the list belongs to. A list
/// GitHub truncated, or one read while the head moved, fails rather than answers.
pub(crate) async fn pr_files(api: &Api, item: &ItemRef) -> Result<PrFiles, Fault> {
    let loc = api.loc(&item.repo)?;
    let base = format!("{}/pulls/{}", loc.repo_url(), item.number);
    let pull: PullFileCount = api.get_as(&base).await?;
    let rows: Vec<PullFile> = api.pages(&format!("{base}/files")).await?;
    if let Some(row) = rows
        .iter()
        .find(|row| !FILE_STATUSES.contains(&row.status.as_str()))
    {
        return Err(Fault::shape(format!(
            "unknown file status `{}`",
            row.status
        )));
    }
    // GitHub stops listing a pull request's files at 3,000, so a shorter list is a truncated
    // one, not the pull request's change.
    let listed = u64::try_from(rows.len()).unwrap_or(u64::MAX);
    if listed != pull.changed_files {
        return Err(Fault::plain(format!(
            "GitHub listed {listed} of the {} files pull request {} changes",
            pull.changed_files, item.number
        )));
    }
    // The files endpoint lists the head as it is when each page is read, not a revision, so
    // the list belongs to `head.sha` only if the head did not move.
    let after: PullFileCount = api.get_as(&base).await?;
    if after.head.sha != pull.head.sha {
        return Err(Fault::plain(format!(
            "Pull request {}'s head moved from {} to {} while its files were read",
            item.number, pull.head.sha, after.head.sha
        )));
    }
    Ok(PrFiles {
        item: item.clone(),
        head_revision: pull.head.sha,
        files: rows
            .into_iter()
            .map(|row| PrFile {
                path: row.filename,
                previous_path: row.previous_filename,
                status: row.status,
                patch: row.patch,
            })
            .collect(),
    })
}

#[derive(Deserialize)]
struct SearchHit {
    number: u64,
    repository_url: String,
    html_url: String,
    title: String,
    state: ItemState,
    #[serde(default, deserialize_with = "exists")]
    pull_request: bool,
    updated_at: String,
}

#[derive(Deserialize)]
struct SearchPage {
    total_count: i64,
    incomplete_results: bool,
    items: Vec<SearchHit>,
}

/// GitHub refuses a search query longer than 256 characters.
const QUERY_CHARS: usize = 256;

/// `workitem.search`: issues and pull requests in one repository that match free text. The
/// text is passed to GitHub's search as written, so its matching, qualifiers included, is
/// GitHub's; a qualifier that reaches another repository fails the read.
pub(crate) async fn search(
    api: &Api,
    repo: &RepoRef,
    text: &str,
    kind: Option<SubjectKind>,
    state: Option<SearchState>,
    limit: Option<u64>,
) -> Result<SearchResult, Fault> {
    let loc = api.loc(repo)?;
    let limit = usize::try_from(limit.unwrap_or(WORKITEM_SEARCH_DEFAULT_LIMIT)).unwrap_or(100);
    let state = state.unwrap_or(SearchState::Open);
    // GitHub's issue search wants one kind per query, so a search of both asks twice. Each
    // answer holds that kind's most recently updated matches, so the newest `limit` of the
    // two together are the newest overall.
    let kinds = match kind {
        Some(kind) => vec![kind],
        None => vec![SubjectKind::Issue, SubjectKind::Pr],
    };
    let mut queries = Vec::new();
    for kind in &kinds {
        let mut parts = vec![
            format!("repo:{}/{}", loc.owner, loc.name),
            format!("is:{}", kind.as_str()),
        ];
        if state != SearchState::Any {
            parts.push(format!("is:{}", state.as_str()));
        }
        parts.push(text.to_owned());
        let query = parts.join(" ");
        let length = query.encode_utf16().count();
        if length > QUERY_CHARS {
            return Err(Fault::refusal(
                ErrorKind::InvalidRequest,
                format!(
                    "GitHub search accepts {QUERY_CHARS} characters; this search is {length}. Search for fewer words."
                ),
            ));
        }
        queries.push(query);
    }
    let mut found = Vec::new();
    let mut partial = false;
    for query in &queries {
        let page: SearchPage = api
            .get_as(&format!(
                "{}/search/issues?q={}&sort=updated&order=desc&per_page={limit}",
                loc.root,
                encode_component(query)
            ))
            .await?;
        let listed = i64::try_from(page.items.len()).unwrap_or(i64::MAX);
        partial = partial || page.incomplete_results || page.total_count > listed;
        for hit in page.items {
            let record = item_record(
                &loc,
                repo,
                ItemFacts {
                    number: hit.number,
                    repository_url: &hit.repository_url,
                    html_url: &hit.html_url,
                    state: hit.state,
                    pull_request: hit.pull_request,
                },
                hit.number,
            )?;
            found.push(SearchItem {
                item: record.item,
                kind: record.kind,
                url: record.url,
                state: record.state,
                title: hit.title,
                updated_at: hit.updated_at,
            });
        }
    }
    found.sort_by(|left, right| {
        epoch_millis(&right.updated_at).cmp(&epoch_millis(&left.updated_at))
    });
    let truncated = found.len() > limit || partial;
    found.truncate(limit);
    Ok(SearchResult {
        repo: repo.clone(),
        text: text.to_owned(),
        items: found,
        truncated,
    })
}

/// Every conversation comment of an item, oldest first, as GitHub lists them.
pub(crate) async fn list_comments(api: &Api, item: &ItemRef) -> Result<Vec<IssueComment>, Fault> {
    let loc = api.loc(&item.repo)?;
    api.pages(&format!(
        "{}/issues/{}/comments",
        loc.repo_url(),
        item.number
    ))
    .await
}

/// `workitem.comments`: every conversation comment on an issue or pull request. One endpoint
/// serves both, so the kind is proved first.
pub(crate) async fn comments(api: &Api, subject: &SubjectRef) -> Result<WorkItemComments, Fault> {
    let (loc, issue) = read_issue(api, &subject.item).await?;
    let workitem = subject_record(&loc, subject, &issue)?;
    let host = &subject.item.repo.host;
    let comments = list_comments(api, &subject.item)
        .await?
        .into_iter()
        .map(|comment| Comment {
            id: comment.id.to_string(),
            author: actor(host, comment.user.as_ref()),
            url: comment.html_url.clone(),
            body: comment.body_text().to_owned(),
        })
        .collect();
    Ok(WorkItemComments { workitem, comments })
}

/// `actor.self`: the account the token acts as. A GitHub App installation token has no user,
/// and GitHub answers 403, which reaches the caller as `authorization`.
pub(crate) async fn actor_self(api: &Api, repo: &RepoRef) -> Result<ActorSelf, Fault> {
    // The repository is validated even though the endpoint belongs to none.
    api.loc(repo)?;
    let user: Option<User> = api.get_as(&format!("{}/user", api.root())).await?;
    let found = actor(&repo.host, user.as_ref()).filter(|actor| {
        actor
            .login
            .as_deref()
            .is_some_and(|login| !login.is_empty())
    });
    let Some(actor) = found else {
        return Err(Fault::new(
            ErrorKind::InvalidResponse,
            "GitHub reported no login for the authenticated user",
            false,
        ));
    };
    Ok(ActorSelf {
        repo: repo.clone(),
        actor,
    })
}
