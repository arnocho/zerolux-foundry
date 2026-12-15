use serde::Deserialize;
use serde_json::{Map, Value, json};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

use crate::error::{ErrorKind, Fault};
use crate::github::api::{Api, encode_component, graphql_refusal, shape};
use crate::github::pulls::read_pull;
use crate::github::wire::{
    GRAPHQL_ACTOR_FIELDS, GraphqlActor, Id, IssueComment, actor, graphql_actor, pr_record,
};
use crate::model::{
    CommentsSince, ItemRef, ItemState, OverviewActor, OverviewItem, OverviewRelease, OverviewStat,
    OverviewStats, PrStatus, PrTimestamps, RepoFacts, RepoOverview, RepoRef, SubjectKind,
    TimedComment,
};
use crate::request::REPO_OVERVIEW_DEFAULT_LIMIT;

/// The label a repository marks its bugs with; one without it reports no bug count.
const BUG_LABEL: &str = "bug";

/// The stats, in the order the contract lists them.
const STATS: [&str; 9] = [
    "issues_open",
    "issues_unlabeled",
    "issues_bugs",
    "issues_assigned_to_actor",
    "prs_open",
    "prs_draft",
    "prs_review_requested_from_actor",
    "prs_merged_since",
    "issues_closed_since",
];

/// The stats counted for the account the token acts as, which not every token has.
const ACTOR_STATS: [&str; 2] = [
    "issues_assigned_to_actor",
    "prs_review_requested_from_actor",
];

/// One stat as GitHub search qualifiers, with the repository page that lists the matches.
/// `actor` is `@me` in the query that counts, and the account's login in the link, so the
/// link shows the counted list to whoever opens it.
fn stat_list(stat: &str, since: &str, actor: &str) -> (&'static str, String) {
    match stat {
        "issues_open" => ("issues", "is:issue is:open".to_owned()),
        "issues_unlabeled" => ("issues", "is:issue is:open no:label".to_owned()),
        "issues_bugs" => ("issues", format!("is:issue is:open label:{BUG_LABEL}")),
        "issues_assigned_to_actor" => ("issues", format!("is:issue is:open assignee:{actor}")),
        "prs_open" => ("pulls", "is:pr is:open".to_owned()),
        "prs_draft" => ("pulls", "is:pr is:open draft:true".to_owned()),
        "prs_review_requested_from_actor" => {
            ("pulls", format!("is:pr is:open review-requested:{actor}"))
        }
        "prs_merged_since" => ("pulls", format!("is:pr is:merged merged:>={since}")),
        _ => ("issues", format!("is:issue is:closed closed:>={since}")),
    }
}

fn query() -> String {
    let item_fields = format!(
        "number title url updatedAt author{{{GRAPHQL_ACTOR_FIELDS}}} labels(first:20){{nodes{{name}}}}"
    );
    let newest = "states:OPEN,first:$limit,orderBy:{field:UPDATED_AT,direction:DESC}";
    let variables: Vec<String> = STATS
        .iter()
        .map(|stat| format!("${stat}:String!"))
        .collect();
    let counts: Vec<String> = STATS
        .iter()
        .map(|stat| {
            let include = if ACTOR_STATS.contains(stat) {
                " @include(if:$actor)"
            } else {
                ""
            };
            format!("{stat}:search(query:${stat},type:ISSUE,first:1){include}{{issueCount}}")
        })
        .collect();
    format!(
        "query($owner:String!,$name:String!,$limit:Int!,$actor:Boolean!,{}){{\n  viewer @include(if:$actor){{login}}\n  repository(owner:$owner,name:$name){{\n    nameWithOwner description url stargazerCount forkCount\n    defaultBranchRef{{name}}\n    latestRelease{{tagName url}}\n    bugLabel:label(name:\"{BUG_LABEL}\"){{name}}\n    pullRequests({newest}){{nodes{{{item_fields} isDraft}}}}\n    issues({newest}){{nodes{{{item_fields}}}}}\n  }}\n  {}\n}}",
        variables.join(","),
        counts.join("\n  ")
    )
}

#[derive(Deserialize)]
struct Named {
    name: String,
}

#[derive(Deserialize)]
struct Labels {
    nodes: Vec<Named>,
}

#[derive(Deserialize)]
struct ItemNode {
    number: u64,
    title: String,
    url: String,
    #[serde(rename = "updatedAt")]
    updated_at: String,
    author: Option<GraphqlActor>,
    labels: Option<Labels>,
    #[serde(default, rename = "isDraft")]
    is_draft: Option<bool>,
}

#[derive(Deserialize)]
struct Nodes {
    nodes: Vec<ItemNode>,
}

#[derive(Deserialize)]
struct Release {
    #[serde(rename = "tagName")]
    tag_name: String,
    url: String,
}

#[derive(Deserialize)]
struct Repository {
    #[serde(rename = "nameWithOwner")]
    name_with_owner: String,
    description: Option<String>,
    url: String,
    #[serde(rename = "stargazerCount")]
    stargazer_count: u64,
    #[serde(rename = "forkCount")]
    fork_count: u64,
    #[serde(rename = "defaultBranchRef")]
    default_branch: Option<Named>,
    #[serde(rename = "latestRelease")]
    latest_release: Option<Release>,
    #[serde(rename = "bugLabel")]
    bug_label: Option<Named>,
    #[serde(rename = "pullRequests")]
    pull_requests: Nodes,
    issues: Nodes,
}

#[derive(Deserialize)]
struct Viewer {
    login: String,
}

#[derive(Deserialize)]
struct Count {
    #[serde(rename = "issueCount")]
    issue_count: u64,
}

struct Overview {
    viewer: Option<Viewer>,
    repository: Option<Repository>,
    counts: Vec<(&'static str, Option<u64>)>,
}

fn read_document(data: Value) -> Result<Overview, Fault> {
    #[derive(Deserialize)]
    struct Head {
        #[serde(default)]
        viewer: Option<Viewer>,
        repository: Option<Repository>,
    }
    let mut counts = Vec::new();
    for stat in STATS {
        let counted = match data.get(stat) {
            // Only the account's own counts may be missing: the query leaves them out for a
            // token with no user account.
            None if ACTOR_STATS.contains(&stat) => None,
            None => return Err(Fault::shape(format!("missing field `{stat}`"))),
            Some(value) => Some(shape::<Count>(value.clone())?.issue_count),
        };
        counts.push((stat, counted));
    }
    let head: Head = shape(data)?;
    Ok(Overview {
        viewer: head.viewer,
        repository: head.repository,
        counts,
    })
}

/// GitHub's search takes a time to the second; the request's offset becomes UTC. A fraction
/// of a second rounds up, so `>=` never counts an event from before `since`.
fn search_time(since: &str) -> String {
    let Ok(at) = OffsetDateTime::parse(since, &Rfc3339) else {
        return since.to_owned();
    };
    let millis = at.unix_timestamp_nanos().div_euclid(1_000_000);
    let seconds = millis.div_euclid(1000) + i128::from(millis.rem_euclid(1000) != 0);
    let rounded = i64::try_from(seconds)
        .ok()
        .and_then(|seconds| OffsetDateTime::from_unix_timestamp(seconds).ok());
    let Some(rounded) = rounded else {
        return since.to_owned();
    };
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z",
        rounded.year(),
        u8::from(rounded.month()),
        rounded.day(),
        rounded.hour(),
        rounded.minute(),
        rounded.second()
    )
}

/// The overview, without the account's own facts when the token has no user account to ask
/// them for (a GitHub App installation token). GitHub says so with an error on `viewer` or on
/// a search for `@me`, which fails the whole document, so the read is repeated once without
/// those fields. Any other error refuses the read.
async fn read_overview(
    api: &Api,
    repo: &RepoRef,
    since: &str,
    limit: u64,
) -> Result<Overview, Fault> {
    let loc = api.loc(repo)?;
    let document = query();
    let mut with_actor = true;
    loop {
        let mut variables = Map::new();
        variables.insert("owner".to_owned(), json!(loc.owner));
        variables.insert("name".to_owned(), json!(loc.name));
        variables.insert("limit".to_owned(), json!(limit));
        variables.insert("actor".to_owned(), json!(with_actor));
        for stat in STATS {
            let (_, qualifiers) = stat_list(stat, since, "@me");
            variables.insert(
                stat.to_owned(),
                json!(format!("repo:{}/{} {qualifiers}", loc.owner, loc.name)),
            );
        }
        let (data, errors) = api
            .graphql_document(&document, Value::Object(variables))
            .await?;
        if errors.is_empty() {
            return read_document(data);
        }
        let about_actor = errors.iter().all(|error| {
            error
                .path
                .as_ref()
                .and_then(|path| path.first())
                .and_then(Value::as_str)
                .is_some_and(|field| field == "viewer" || ACTOR_STATS.contains(&field))
        });
        if with_actor && about_actor {
            with_actor = false;
            continue;
        }
        return Err(graphql_refusal(&errors));
    }
}

/// `repo.overview`.
pub(crate) async fn overview(
    api: &Api,
    repo: &RepoRef,
    since: &str,
    limit: Option<u64>,
) -> Result<RepoOverview, Fault> {
    let since_time = search_time(since);
    let overview = read_overview(
        api,
        repo,
        &since_time,
        limit.unwrap_or(REPO_OVERVIEW_DEFAULT_LIMIT),
    )
    .await?;
    let Some(repository) = overview.repository else {
        return Err(Fault::refusal(
            ErrorKind::NotFound,
            format!("GitHub has no repository {}", repo.path),
        ));
    };
    let login = overview.viewer.map(|viewer| viewer.login);
    let stat = |name: &str| -> Option<OverviewStat> {
        let (_, counted) = overview.counts.iter().find(|(stat, _)| *stat == name)?;
        let count = (*counted)?;
        if name == "issues_bugs" && repository.bug_label.is_none() {
            return None;
        }
        let (page, qualifiers) = stat_list(name, &since_time, login.as_deref().unwrap_or("@me"));
        Some(OverviewStat {
            count,
            url: format!(
                "{}/{page}?q={}",
                repository.url,
                encode_component(&qualifiers)
            ),
        })
    };
    let stats = OverviewStats {
        issues_open: stat("issues_open"),
        issues_unlabeled: stat("issues_unlabeled"),
        issues_bugs: stat("issues_bugs"),
        issues_assigned_to_actor: stat("issues_assigned_to_actor"),
        prs_open: stat("prs_open"),
        prs_draft: stat("prs_draft"),
        prs_review_requested_from_actor: stat("prs_review_requested_from_actor"),
        prs_merged_since: stat("prs_merged_since"),
        issues_closed_since: stat("issues_closed_since"),
    };
    let item = |kind: SubjectKind, node: &ItemNode| OverviewItem {
        item: ItemRef::new(repo.clone(), node.number),
        kind,
        url: node.url.clone(),
        state: ItemState::Open,
        title: node.title.clone(),
        updated_at: node.updated_at.clone(),
        author: graphql_actor(&repo.host, node.author.as_ref()),
        labels: node
            .labels
            .as_ref()
            .map(|labels| {
                labels
                    .nodes
                    .iter()
                    .map(|label| label.name.clone())
                    .collect()
            })
            .unwrap_or_default(),
        is_draft: match kind {
            SubjectKind::Pr => Some(node.is_draft.unwrap_or(false)),
            SubjectKind::Issue => None,
        },
    };
    if repository
        .pull_requests
        .nodes
        .iter()
        .any(|node| node.is_draft.is_none())
    {
        return Err(Fault::shape("missing field `isDraft`"));
    }
    Ok(RepoOverview {
        repo: repo.clone(),
        since: since.to_owned(),
        url: repository.url.clone(),
        name: repository.name_with_owner.clone(),
        description: repository.description.clone(),
        stars: repository.stargazer_count,
        forks: repository.fork_count,
        default_branch: repository
            .default_branch
            .as_ref()
            .map(|branch| branch.name.clone()),
        latest_release: repository
            .latest_release
            .as_ref()
            .map(|release| OverviewRelease {
                name: release.tag_name.clone(),
                url: release.url.clone(),
            }),
        actor: login.clone().map(|login| OverviewActor { login }),
        stats,
        pull_requests: repository
            .pull_requests
            .nodes
            .iter()
            .map(|node| item(SubjectKind::Pr, node))
            .collect(),
        issues: repository
            .issues
            .nodes
            .iter()
            .map(|node| item(SubjectKind::Issue, node))
            .collect(),
    })
}

fn comment_id(id: &Id) -> Option<u64> {
    match id {
        Id::Number(number) => u64::try_from(*number).ok(),
        Id::Text(text) => text.parse().ok(),
    }
}

/// `engine.comments`: the conversation comments of an issue or pull request whose id is
/// greater than `after`, oldest first. `since` narrows what GitHub lists to comments changed
/// since that time, so a long conversation is not re-read page by page on every poll.
pub(crate) async fn comments_since(
    api: &Api,
    item: &ItemRef,
    after: Option<u64>,
    since: Option<&str>,
) -> Result<CommentsSince, Fault> {
    let loc = api.loc(&item.repo)?;
    let mut url = format!("{}/issues/{}/comments", loc.repo_url(), item.number);
    if let Some(since) = since {
        url.push_str(&format!("?since={}", encode_component(since)));
    }
    let rows: Vec<IssueComment> = api.pages(&url).await?;
    let mut comments = Vec::new();
    for row in &rows {
        let Some(id) = comment_id(&row.id) else {
            return Err(Fault::shape("comment id is not a number"));
        };
        if after.is_some_and(|after| id <= after) {
            continue;
        }
        let (Some(created_at), Some(updated_at)) = (row.created_at.clone(), row.updated_at.clone())
        else {
            return Err(Fault::shape("missing field `created_at` or `updated_at`"));
        };
        comments.push(TimedComment {
            id,
            author: actor(&item.repo.host, row.user.as_ref()),
            created_at,
            updated_at,
            url: row.html_url.clone(),
            body: row.body_text().to_owned(),
        });
    }
    // Ids grow with creation, so this is the order the comments were written in.
    comments.sort_by_key(|comment| comment.id);
    Ok(CommentsSince {
        item: item.clone(),
        comments,
    })
}

/// `engine.pr`: a pull request's state with who merged it.
pub(crate) async fn pr_status(api: &Api, item: &ItemRef) -> Result<PrStatus, Fault> {
    let (_, pull) = read_pull(api, item).await?;
    Ok(PrStatus {
        pr: pr_record(&item.repo, &pull),
        title: pull.title.clone(),
        timestamps: PrTimestamps {
            created_at: pull.created_at.clone(),
            merged_at: pull.merged_at.clone(),
            closed_at: pull.closed_at.clone(),
        },
        merge_commit: if pull.is_merged() {
            pull.merge_commit_sha.clone()
        } else {
            None
        },
        merged_by: actor(&item.repo.host, pull.merged_by.as_ref()),
    })
}

/// `engine.repo`: a repository's visibility and default branch.
pub(crate) async fn repo_facts(api: &Api, repo: &RepoRef) -> Result<RepoFacts, Fault> {
    #[derive(Deserialize)]
    struct Facts {
        html_url: String,
        #[serde(default)]
        visibility: Option<String>,
        #[serde(default)]
        private: Option<bool>,
        #[serde(default)]
        default_branch: Option<String>,
    }
    let facts: Facts = api.get_as(&api.loc(repo)?.repo_url()).await?;
    Ok(RepoFacts {
        repo: repo.clone(),
        url: facts.html_url,
        // Older API versions carry only `private`.
        visibility: facts.visibility.unwrap_or_else(|| {
            if facts.private == Some(true) {
                "private".to_owned()
            } else {
                "public".to_owned()
            }
        }),
        default_branch: facts.default_branch,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_search_time_is_utc_to_the_second_rounded_up() {
        assert_eq!(search_time("2026-03-01T10:00:00Z"), "2026-03-01T10:00:00Z");
        assert_eq!(
            search_time("2026-03-01T10:00:00.250Z"),
            "2026-03-01T10:00:01Z"
        );
        assert_eq!(
            search_time("2026-03-01T12:00:00+02:00"),
            "2026-03-01T10:00:00Z"
        );
        assert_eq!(search_time("not a time"), "not a time");
    }

    #[test]
    fn the_query_asks_the_account_counts_only_for_an_account() {
        let query = query();
        assert!(query.starts_with(
            "query($owner:String!,$name:String!,$limit:Int!,$actor:Boolean!,$issues_open:String!,"
        ));
        assert!(query.contains("viewer @include(if:$actor){login}"));
        assert!(query.contains(
            "issues_assigned_to_actor:search(query:$issues_assigned_to_actor,type:ISSUE,first:1) @include(if:$actor){issueCount}"
        ));
        assert!(query.contains("prs_open:search(query:$prs_open,type:ISSUE,first:1){issueCount}"));
        assert!(query.contains("bugLabel:label(name:\"bug\"){name}"));
    }
}
