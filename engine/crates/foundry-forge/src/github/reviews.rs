use reqwest::Method;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::digest::sha256_hex;
use crate::error::{ErrorKind, Fault, Stop};
use crate::github::api::{Api, Phase, shape};
use crate::github::outcome::{Mutation, Observed};
use crate::github::pulls::read_pull;
use crate::github::reads::pr_files;
use crate::github::wire::{
    GRAPHQL_ACTOR_FIELDS, GraphqlActor, Id, User, actor, graphql_actor, pr_record,
};
use crate::model::{
    Applied, ItemRef, PlacedComment, PrReviews, PrThreads, ReviewComment, ReviewItem,
    ReviewItemKind, ReviewRecord, ReviewThread, SubmittedReview, ThreadComment,
};
use crate::request::first_line;

/// The first-line marker that carries a review's key. the original spelling is kept so reviews
/// posted by either engine are recognized by both.
const MARKER_PREFIX: &str = "<!-- foundry-review-key: ";
const MARKER_SUFFIX: &str = " -->";

#[derive(Debug, Clone, Deserialize)]
struct ReviewRow {
    id: Id,
    html_url: String,
    body: Option<String>,
    user: Option<User>,
    #[serde(default)]
    commit_id: Option<String>,
    #[serde(default)]
    state: Option<String>,
    #[serde(default)]
    submitted_at: Option<String>,
    #[serde(default)]
    created_at: Option<String>,
    #[serde(default)]
    in_reply_to_id: Option<f64>,
    #[serde(default)]
    pull_request_review_id: Option<i64>,
    // A review comment's file and its line at the commit it was made on.
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    original_line: Option<i64>,
}

impl ReviewRow {
    fn body_text(&self) -> &str {
        self.body.as_deref().unwrap_or("")
    }
}

fn review_marker(key: &str) -> String {
    format!("{MARKER_PREFIX}{key}{MARKER_SUFFIX}")
}

fn is_review_key(text: &str) -> bool {
    (1..=128).contains(&text.len())
        && text
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b':' | b'-'))
}

/// The key on a body's first line, when that line is exactly a marker.
fn marker_key(body: &str) -> Option<&str> {
    first_line(body)
        .strip_prefix(MARKER_PREFIX)?
        .strip_suffix(MARKER_SUFFIX)
        .filter(|key| is_review_key(key))
}

fn pull_url(api: &Api, item: &ItemRef) -> Result<String, Fault> {
    Ok(format!(
        "{}/pulls/{}",
        api.loc(&item.repo)?.repo_url(),
        item.number
    ))
}

async fn read_reviews(api: &Api, item: &ItemRef) -> Result<Vec<ReviewRow>, Fault> {
    api.pages(&format!("{}/reviews", pull_url(api, item)?))
        .await
}

/// The pull request's root diff comments; thread replies are left out.
async fn read_diff_comments(api: &Api, item: &ItemRef) -> Result<Vec<ReviewRow>, Fault> {
    let comments: Vec<ReviewRow> = api
        .pages(&format!("{}/comments", pull_url(api, item)?))
        .await?;
    if comments.iter().any(|comment| comment.path.is_none()) {
        return Err(Fault::shape("missing field `path`"));
    }
    Ok(comments
        .into_iter()
        .filter(|comment| comment.in_reply_to_id.is_none())
        .collect())
}

/// `pr.reviews`: submitted reviews, then root review comments.
pub(crate) async fn reviews(api: &Api, item: &ItemRef) -> Result<PrReviews, Fault> {
    let rows = read_reviews(api, item).await?;
    let comments = read_diff_comments(api, item).await?;
    let host = &item.repo.host;
    let submitted: Vec<&ReviewRow> = rows
        .iter()
        .filter(|row| row.state.as_deref() != Some("PENDING"))
        .collect();
    let keys: Vec<(String, String)> = submitted
        .iter()
        .filter_map(|review| {
            marker_key(review.body_text()).map(|key| (review.id.to_string(), key.to_owned()))
        })
        .collect();
    let key_of = |id: &str| {
        keys.iter()
            .rev()
            .find(|(review, _)| review == id)
            .map(|(_, key)| key.clone())
    };
    let project = |row: &ReviewRow, kind: ReviewItemKind, submit_key: Option<String>| ReviewItem {
        kind,
        id: row.id.to_string(),
        author: actor(host, row.user.as_ref()),
        commit: row.commit_id.clone(),
        state: match kind {
            ReviewItemKind::Review => row.state.clone(),
            ReviewItemKind::ReviewComment => None,
        },
        created_at: match kind {
            ReviewItemKind::Review => row.submitted_at.clone(),
            ReviewItemKind::ReviewComment => row.created_at.clone(),
        },
        url: row.html_url.clone(),
        body: row.body_text().to_owned(),
        submit_key,
    };
    let mut items: Vec<ReviewItem> = submitted
        .iter()
        .map(|row| project(row, ReviewItemKind::Review, key_of(&row.id.to_string())))
        .collect();
    items.extend(comments.iter().map(|row| {
        let key = row
            .pull_request_review_id
            .and_then(|review| key_of(&review.to_string()));
        project(row, ReviewItemKind::ReviewComment, key)
    }));
    Ok(PrReviews {
        item: item.clone(),
        items,
    })
}

/// The number after `+` in a hunk header `@@ -a[,b] +c[,d] @@`.
fn hunk_start(row: &str) -> Option<u64> {
    let rest = row.strip_prefix("@@ -")?;
    let digits = |text: &str| text.bytes().take_while(u8::is_ascii_digit).count();
    let old = digits(rest);
    if old == 0 {
        return None;
    }
    let mut rest = &rest[old..];
    if let Some(after) = rest.strip_prefix(',') {
        let count = digits(after);
        if count == 0 {
            return None;
        }
        rest = &after[count..];
    }
    let rest = rest.strip_prefix(" +")?;
    let new = digits(rest);
    if new == 0 {
        return None;
    }
    let start = rest[..new].parse().ok()?;
    let mut rest = &rest[new..];
    if let Some(after) = rest.strip_prefix(',') {
        let count = digits(after);
        if count == 0 {
            return None;
        }
        rest = &after[count..];
    }
    rest.starts_with(" @@").then_some(start)
}

/// The new-side lines a unified diff shows, added or context, which GitHub accepts a comment on.
fn commentable_lines(patch: &str) -> Vec<u64> {
    let mut lines = Vec::new();
    let mut next: Option<u64> = None;
    for row in patch.split('\n') {
        if let Some(start) = hunk_start(row) {
            next = Some(start);
            continue;
        }
        let Some(line) = next else { continue };
        if row.starts_with('-') || row.starts_with('\\') {
            continue;
        }
        lines.push(line);
        next = Some(line + 1);
    }
    lines
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Placed {
    Inline,
    Summary,
}

impl Placed {
    fn as_str(self) -> &'static str {
        match self {
            Placed::Inline => "inline",
            Placed::Summary => "summary",
        }
    }
}

fn compose_body(key: &str, summary: &str, comments: &[ReviewComment], placed: &[Placed]) -> String {
    let mut sections = vec![format!("{}\n{summary}", review_marker(key))];
    let elsewhere: Vec<&ReviewComment> = comments
        .iter()
        .zip(placed)
        .filter(|(_, where_)| **where_ == Placed::Summary)
        .map(|(comment, _)| comment)
        .collect();
    if !elsewhere.is_empty() {
        sections.push("### Findings not on a changed line".to_owned());
        for comment in elsewhere {
            sections.push(format!(
                "**`{}`, line {}**\n\n{}",
                comment.path, comment.line, comment.body
            ));
        }
    }
    sections.join("\n\n")
}

/// Where each request comment is, read back from the review's own diff comments. Each diff
/// comment answers at most one request comment, so a finding named twice needs two.
fn observed_placement(wanted: &[ReviewComment], comments: &[ReviewRow]) -> Vec<Placed> {
    let mut unmatched: Vec<&ReviewRow> = comments.iter().collect();
    wanted
        .iter()
        .map(|wanted| {
            let index = unmatched.iter().position(|comment| {
                comment.path.as_deref() == Some(wanted.path.as_str())
                    && comment
                        .original_line
                        .is_some_and(|line| u64::try_from(line).ok() == Some(wanted.line))
                    && comment.body.as_deref() == Some(wanted.body.as_str())
            });
            match index {
                Some(index) => {
                    unmatched.remove(index);
                    Placed::Inline
                }
                None => Placed::Summary,
            }
        })
        .collect()
}

/// Whether a review holds exactly this request: its body and one inline comment per inline
/// finding.
fn shows_request(
    review: &ReviewRow,
    comments: &[ReviewRow],
    body: &str,
    placed: &[Placed],
) -> bool {
    review.body_text() == body
        && comments.len()
            == placed
                .iter()
                .filter(|where_| **where_ == Placed::Inline)
                .count()
}

async fn review_comments(
    api: &Api,
    item: &ItemRef,
    review: &ReviewRow,
) -> Result<Vec<ReviewRow>, Fault> {
    let review_id = match &review.id {
        Id::Number(number) => Some(*number),
        Id::Text(text) => text.parse().ok(),
    };
    Ok(read_diff_comments(api, item)
        .await?
        .into_iter()
        .filter(|comment| {
            comment.pull_request_review_id.is_some() && comment.pull_request_review_id == review_id
        })
        .collect())
}

/// `pr.review.submit`: a comment-kind review of the pull request at exactly `commit`, its
/// head. A comment whose line the diff does not show is written into the review's summary
/// instead of inline. A review already posted with the same key at the same commit answers in
/// place of a second one.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn submit(
    api: &Api,
    m: &Mutation,
    item: &ItemRef,
    commit: &str,
    key: &str,
    summary: &str,
    comments: &[ReviewComment],
    phase: &mut Phase,
) -> Result<Applied<SubmittedReview>, Stop> {
    let (_, pull) = read_pull(api, item).await?;
    let head_moved = |head: &str| {
        m.refused_observing(
            ErrorKind::Conflict,
            format!(
                "Pull request {}'s head is {head}, not the reviewed commit {commit}",
                item.number
            ),
            pr_record(&item.repo, &pull),
            None,
        )
    };
    if pull.head.sha != commit {
        return Err(head_moved(&pull.head.sha));
    }
    let result = |review: &ReviewRow, placed: &[Placed]| SubmittedReview {
        review: ReviewRecord {
            item: item.clone(),
            id: review.id.to_string(),
            url: review.html_url.clone(),
            commit: commit.to_owned(),
            key: key.to_owned(),
            body_digest: sha256_hex(review.body_text()),
        },
        comments: comments
            .iter()
            .zip(placed)
            .map(|(comment, where_)| PlacedComment {
                path: comment.path.clone(),
                line: comment.line,
                placed: where_.as_str().to_owned(),
            })
            .collect(),
    };
    let posted: Vec<ReviewRow> = read_reviews(api, item)
        .await?
        .into_iter()
        .filter(|review| {
            review.state.as_deref() != Some("PENDING")
                && review.commit_id.as_deref() == Some(commit)
                && marker_key(review.body_text()) == Some(key)
        })
        .collect();
    if posted.len() > 1 {
        return Err(m.refused(
            ErrorKind::Conflict,
            format!("More than one review on this pull request carries key {key} at {commit}"),
        ));
    }
    if let Some(previous) = posted.first() {
        let existing = review_comments(api, item, previous).await?;
        let placed = observed_placement(comments, &existing);
        // Only a review that shows exactly this request answers it; otherwise its findings
        // would be reported as placed in a review that does not hold them.
        let body = compose_body(key, summary, comments, &placed);
        if !shows_request(previous, &existing, &body, &placed) {
            return Err(m.refused(
                ErrorKind::Conflict,
                format!(
                    "Review {} already carries key {key} at {commit} with other content; submit under another key",
                    previous.id
                ),
            ));
        }
        return Ok(m.applied(false, result(previous, &placed)));
    }
    let files = pr_files(api, item).await?;
    if files.head_revision != commit {
        return Err(head_moved(&files.head_revision));
    }
    let placed: Vec<Placed> = comments
        .iter()
        .map(|comment| {
            let shown = files.files.iter().any(|file| {
                file.path == comment.path
                    && file
                        .patch
                        .as_deref()
                        .is_some_and(|patch| commentable_lines(patch).contains(&comment.line))
            });
            if shown {
                Placed::Inline
            } else {
                Placed::Summary
            }
        })
        .collect();
    let body = compose_body(key, summary, comments, &placed);
    let inline: Vec<Value> = comments
        .iter()
        .zip(&placed)
        .filter(|(_, where_)| **where_ == Placed::Inline)
        .map(|(comment, _)| {
            json!({ "path": comment.path, "line": comment.line, "side": "RIGHT", "body": comment.body })
        })
        .collect();
    let reviews_url = format!("{}/reviews", pull_url(api, item)?);
    let raw = api
        .write(
            Method::POST,
            &reviews_url,
            Some(&json!({ "commit_id": commit, "body": body, "event": "COMMENT", "comments": inline })),
            phase,
        )
        .await?;
    let Ok(written) = shape::<ReviewRow>(raw) else {
        return Err(m.unverified(
            "Review submit response was malformed",
            "a review may have been posted",
            Observed::default(),
        ));
    };
    let leave_behind = format!("review {} exists on the pull request", written.id);
    let read_back = async {
        let review: ReviewRow = api.get_as(&format!("{reviews_url}/{}", written.id)).await?;
        let comments = review_comments(api, item, &review).await?;
        Ok::<_, Fault>((review, comments))
    };
    let (review, observed) = match read_back.await {
        Ok(found) => found,
        Err(cause) => {
            return Err(m.unreadable(
                "Review could not be read back",
                cause,
                &leave_behind,
                Observed::default(),
            ));
        }
    };
    if review.id.to_string() != written.id.to_string()
        || review.commit_id.as_deref() != Some(commit)
        || observed_placement(comments, &observed) != placed
        || !shows_request(&review, &observed, &body, &placed)
    {
        return Err(m.unverified(
            "Review read-back did not match",
            &leave_behind,
            Observed::default(),
        ));
    }
    Ok(m.applied(true, result(&review, &placed)))
}

#[derive(Deserialize)]
struct Oid {
    oid: String,
}

#[derive(Deserialize)]
struct ThreadCommentNode {
    id: String,
    author: Option<GraphqlActor>,
    #[serde(rename = "createdAt")]
    created_at: String,
    #[serde(rename = "originalCommit")]
    original_commit: Option<Oid>,
    body: String,
    url: String,
}

#[derive(Deserialize)]
struct PageInfo {
    #[serde(rename = "hasNextPage")]
    has_next_page: bool,
    #[serde(rename = "endCursor")]
    end_cursor: Option<String>,
}

#[derive(Deserialize)]
struct CommentConnection {
    #[serde(rename = "pageInfo")]
    page_info: PageInfo,
    nodes: Vec<ThreadCommentNode>,
}

#[derive(Deserialize)]
struct ThreadNode {
    id: String,
    #[serde(rename = "isResolved")]
    is_resolved: bool,
    #[serde(rename = "isOutdated")]
    is_outdated: bool,
    path: Option<String>,
    line: Option<i64>,
    comments: CommentConnection,
}

#[derive(Deserialize)]
struct ThreadConnection {
    #[serde(rename = "pageInfo")]
    page_info: PageInfo,
    nodes: Vec<ThreadNode>,
}

fn comment_fields() -> String {
    format!(
        "pageInfo{{hasNextPage endCursor}} nodes{{id author{{{GRAPHQL_ACTOR_FIELDS}}} createdAt originalCommit{{oid}} body url}}"
    )
}

/// The remaining comments of one thread, after the first page the thread query returned.
async fn remaining_thread_comments(
    api: &Api,
    thread: &str,
    after: Option<String>,
) -> Result<Vec<ThreadCommentNode>, Fault> {
    #[derive(Deserialize)]
    struct Node {
        comments: CommentConnection,
    }
    #[derive(Deserialize)]
    struct Document {
        node: Option<Node>,
    }
    let query = format!(
        "query($id:ID!,$after:String){{node(id:$id){{... on PullRequestReviewThread{{comments(first:100,after:$after){{{}}}}}}}}}",
        comment_fields()
    );
    let mut comments = Vec::new();
    let mut cursor = after;
    loop {
        let data = api
            .graphql(&query, json!({ "id": thread, "after": cursor }))
            .await?;
        let Some(node) = shape::<Document>(data)?.node else {
            return Err(Fault::refusal(
                ErrorKind::NotFound,
                format!("Review thread {thread} was not found"),
            ));
        };
        comments.extend(node.comments.nodes);
        if !node.comments.page_info.has_next_page {
            return Ok(comments);
        }
        cursor = node.comments.page_info.end_cursor;
    }
}

/// `pr.threads`: every review thread with its comments, read in full, because a partial list
/// could hide an open one. Threads exist only in GitHub's GraphQL API.
pub(crate) async fn threads(api: &Api, item: &ItemRef) -> Result<PrThreads, Fault> {
    #[derive(Deserialize)]
    struct PullRequest {
        #[serde(rename = "reviewThreads")]
        review_threads: ThreadConnection,
    }
    #[derive(Deserialize)]
    struct Repository {
        #[serde(rename = "pullRequest")]
        pull_request: Option<PullRequest>,
    }
    #[derive(Deserialize)]
    struct Document {
        repository: Option<Repository>,
    }
    let loc = api.loc(&item.repo)?;
    let host = &item.repo.host;
    let query = format!(
        "query($owner:String!,$name:String!,$number:Int!,$after:String){{repository(owner:$owner,name:$name){{pullRequest(number:$number){{reviewThreads(first:100,after:$after){{pageInfo{{hasNextPage endCursor}} nodes{{id isResolved isOutdated path line comments(first:100){{{}}}}}}}}}}}}}",
        comment_fields()
    );
    let mut threads = Vec::new();
    let mut after: Option<String> = None;
    loop {
        let data = api
            .graphql(
                &query,
                json!({ "owner": loc.owner, "name": loc.name, "number": item.number, "after": after }),
            )
            .await?;
        let connection = shape::<Document>(data)?
            .repository
            .and_then(|repository| repository.pull_request)
            .map(|pull| pull.review_threads);
        let Some(connection) = connection else {
            return Err(Fault::new(
                ErrorKind::NotFound,
                format!("Pull request {} was not found", item.number),
                true,
            ));
        };
        for node in connection.nodes {
            let mut comments = node.comments.nodes;
            if node.comments.page_info.has_next_page {
                comments.extend(
                    remaining_thread_comments(api, &node.id, node.comments.page_info.end_cursor)
                        .await?,
                );
            }
            let Some(opening) = comments.first() else {
                return Err(Fault::new(
                    ErrorKind::InvalidResponse,
                    format!(
                        "GitHub returned review thread {} without its opening comment",
                        node.id
                    ),
                    true,
                ));
            };
            threads.push(ReviewThread {
                id: node.id.clone(),
                created_at: opening.created_at.clone(),
                commit: opening
                    .original_commit
                    .as_ref()
                    .map(|commit| commit.oid.clone()),
                resolved: node.is_resolved,
                outdated: node.is_outdated,
                path: node.path,
                line: node.line,
                comments: comments
                    .iter()
                    .map(|comment| ThreadComment {
                        id: comment.id.clone(),
                        author: graphql_actor(host, comment.author.as_ref()),
                        created_at: comment.created_at.clone(),
                        commit: comment
                            .original_commit
                            .as_ref()
                            .map(|commit| commit.oid.clone()),
                        body: comment.body.clone(),
                        url: comment.url.clone(),
                    })
                    .collect(),
            });
        }
        if !connection.page_info.has_next_page {
            break;
        }
        after = connection.page_info.end_cursor;
    }
    Ok(PrThreads {
        item: item.clone(),
        threads,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_new_side_lines_of_a_patch() {
        let patch = "@@ -1,3 +1,4 @@\n context\n-removed\n+added\n+added too\n context\n\\ No newline at end of file\n@@ -20 +30,2 @@ fn x()\n+a\n+b";
        assert_eq!(commentable_lines(patch), vec![1, 2, 3, 4, 30, 31]);
        assert_eq!(commentable_lines("no hunk here"), Vec::<u64>::new());
        assert_eq!(hunk_start("@@ -1 +2 @@"), Some(2));
        assert_eq!(hunk_start("@@ -1,2 +3,4 @@ tail"), Some(3));
        assert_eq!(hunk_start("@@ -1,2 +3,4"), None);
        assert_eq!(hunk_start("@@@ -1 -1 +1 @@@"), None);
    }

    #[test]
    fn reads_a_review_key_only_from_an_exact_marker_line() {
        assert_eq!(
            marker_key("<!-- foundry-review-key: run-1 -->\nsummary"),
            Some("run-1")
        );
        assert_eq!(
            marker_key("<!-- foundry-review-key: run-1 -->\r\nsummary"),
            Some("run-1")
        );
        assert_eq!(
            marker_key("summary\n<!-- foundry-review-key: run-1 -->"),
            None
        );
        assert_eq!(marker_key("<!-- foundry-review-key: run 1 -->"), None);
        assert_eq!(marker_key(""), None);
    }

    #[test]
    fn writes_findings_off_the_diff_into_the_summary() {
        let comments = vec![
            ReviewComment {
                path: "src/a.rs".to_owned(),
                line: 3,
                body: "inline one".to_owned(),
            },
            ReviewComment {
                path: "src/b.rs".to_owned(),
                line: 90,
                body: "elsewhere".to_owned(),
            },
        ];
        let body = compose_body(
            "run-1",
            "Summary.",
            &comments,
            &[Placed::Inline, Placed::Summary],
        );
        assert_eq!(
            body,
            "<!-- foundry-review-key: run-1 -->\nSummary.\n\n### Findings not on a changed line\n\n**`src/b.rs`, line 90**\n\nelsewhere"
        );
        assert_eq!(
            compose_body("run-1", "Summary.", &comments[..1], &[Placed::Inline]),
            "<!-- foundry-review-key: run-1 -->\nSummary."
        );
    }
}
