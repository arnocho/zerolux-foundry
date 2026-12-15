use reqwest::Method;
use serde::Deserialize;
use serde_json::json;

use crate::error::{ErrorKind, Fault, Stop};
use crate::github::api::{Api, Loc, Phase, encode_component, shape};
use crate::github::outcome::{Mutation, Observed};
use crate::github::wire::{Pull, author_field, pr_record};
use crate::model::{
    Applied, AppliedPr, HeadState, ItemRef, Landed, MergeConditions, MergeMethod, MergeState,
    Mergeable, MergedPr, PrSelector, PrState, PrTimestamps, PrView, RepoRef,
};
use crate::remote::repository_path;

/// Read one pull request by number.
pub(crate) async fn read_pull(api: &Api, item: &ItemRef) -> Result<(Loc, Pull), Fault> {
    let loc = api.loc(&item.repo)?;
    let pull = api
        .get_as(&format!("{}/pulls/{}", loc.repo_url(), item.number))
        .await?;
    Ok((loc, pull))
}

#[derive(Deserialize)]
struct RepoName {
    full_name: String,
}

/// Prove a fork head repository exists and is the one that was named.
async fn verify_repository(api: &Api, repo: &RepoRef) -> Result<(), Fault> {
    let loc = api.loc(repo)?;
    let observed: RepoName = api.get_as(&loc.repo_url()).await?;
    if observed.full_name.to_lowercase() != repo.path.to_lowercase() {
        return Err(Fault::refusal(
            ErrorKind::InvalidResponse,
            "GitHub repository read-back did not match the qualified repository",
        ));
    }
    Ok(())
}

fn view_of(repo: &RepoRef, pull: &Pull) -> PrView {
    PrView {
        pr: pr_record(repo, pull),
        title: pull.title.clone(),
        body: pull.body_text().to_owned(),
        author: author_field(&repo.host, &pull.user),
        timestamps: PrTimestamps {
            created_at: pull.created_at.clone(),
            merged_at: pull.merged_at.clone(),
            closed_at: pull.closed_at.clone(),
        },
        // Before the merge GitHub's `merge_commit_sha` names a test merge, not a landing.
        merge_commit: if pull.is_merged() {
            pull.merge_commit_sha.clone()
        } else {
            None
        },
    }
}

/// `pr.view`: a pull request by number, or the pull request of a branch. A head selector
/// answers `None` when the branch has none.
pub(crate) async fn view(api: &Api, selector: &PrSelector) -> Result<Option<PrView>, Fault> {
    let (repo, head_repo, head, base, state) = match selector {
        PrSelector::Number { item } => {
            let (_, pull) = read_pull(api, item).await?;
            return Ok(Some(view_of(&item.repo, &pull)));
        }
        PrSelector::Head {
            repo,
            head_repo,
            head,
            base,
            state,
        } => (repo, head_repo, head, base, state),
    };
    if head_repo.host != repo.host {
        return Err(Fault::new(
            ErrorKind::InvalidRequest,
            "GitHub pull request head and base repositories must use the same host",
            true,
        ));
    }
    let Some((head_owner, _)) = repository_path(&head_repo.path) else {
        return Err(Fault::new(
            ErrorKind::InvalidRequest,
            format!("Invalid GitHub head repository path: {}", head_repo.path),
            true,
        ));
    };
    if head_repo.path != repo.path {
        verify_repository(api, head_repo).await?;
    }
    let loc = api.loc(repo)?;
    let any_state = *state == Some(HeadState::Any);
    // GitHub's default state is open, which is what a head selector means unless it asks for
    // any state: a branch closed long ago must not answer for the pull request this head has
    // now. For any state, GitHub lists the newest first.
    let mut query = format!("head={}", encode_component(&format!("{head_owner}:{head}")));
    if let Some(base) = base {
        query.push_str(&format!("&base={}", encode_component(base)));
    }
    if any_state {
        query.push_str("&state=all&sort=created&direction=desc&per_page=1");
    }
    let matches: Vec<Pull> = api
        .get_as(&format!("{}/pulls?{query}", loc.repo_url()))
        .await?;
    if !any_state && matches.len() > 1 {
        return Err(Fault::new(
            ErrorKind::Conflict,
            "Pull request head selector matched more than one pull request",
            true,
        ));
    }
    let Some(selected) = matches.first() else {
        return Ok(None);
    };
    // A listing does not say whether a pull request merged; the read by number does.
    let (_, pull) = read_pull(api, &ItemRef::new(repo.clone(), selected.number)).await?;
    let view = view_of(repo, &pull);
    // own pull request, open unless any state was asked, never one that closed between the
    // listing and the read.
    let answers = (any_state || view.pr.state == PrState::Open)
        && view.pr.head == *head
        && view
            .pr
            .head_repo
            .as_ref()
            .is_some_and(|observed| observed.same(head_repo))
        && base.as_ref().is_none_or(|base| view.pr.base == *base);
    if !answers {
        return Err(Fault::new(
            ErrorKind::InvalidResponse,
            "forge plugin returned an invalid response",
            false,
        ));
    }
    Ok(Some(view))
}

/// `pr.create`: open a pull request and verify it by reading it back.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn create(
    api: &Api,
    m: &Mutation,
    repo: &RepoRef,
    head_repo: &RepoRef,
    head: &str,
    head_revision: &str,
    base: &str,
    title: &str,
    body: &str,
    draft: bool,
    phase: &mut Phase,
) -> Result<Applied<AppliedPr>, Stop> {
    if head_repo.host != repo.host {
        return Err(m.refused(
            ErrorKind::InvalidRequest,
            "GitHub pull request head and base repositories must use the same host",
        ));
    }
    let Some((head_owner, head_name)) = repository_path(&head_repo.path) else {
        return Err(m.refused(
            ErrorKind::InvalidRequest,
            format!("Invalid GitHub head repository path: {}", head_repo.path),
        ));
    };
    let same_repository = head_repo.path == repo.path;
    if !same_repository {
        verify_repository(api, head_repo).await?;
    }
    let loc = api.loc(repo)?;
    let mut payload = json!({
        "head": if same_repository { head.to_owned() } else { format!("{head_owner}:{head}") },
        "base": base,
        "title": title,
        "body": body,
        "draft": draft,
    });
    if !same_repository && let Some(map) = payload.as_object_mut() {
        map.insert("head_repo".to_owned(), json!(head_name));
    }
    let raw = api
        .write(
            Method::POST,
            &format!("{}/pulls", loc.repo_url()),
            Some(&payload),
            phase,
        )
        .await?;
    let Ok(created) = shape::<Pull>(raw) else {
        return Err(m.unverified(
            "Created pull request response was malformed",
            "a pull request may exist",
            Observed::default(),
        ));
    };
    let leave_behind = format!("pull request {} may exist", created.number);
    let observed = match read_pull(api, &ItemRef::new(repo.clone(), created.number)).await {
        Ok((_, pull)) => pull,
        Err(cause) => {
            return Err(m.unreadable(
                "Created pull request could not be read back",
                cause,
                &leave_behind,
                Observed::default(),
            ));
        }
    };
    let pr = pr_record(repo, &observed);
    let head_repo_matches = pr
        .head_repo
        .as_ref()
        .is_some_and(|observed| observed.same(head_repo));
    if observed.title != title
        || observed.body_text() != body
        || pr.head != head
        || pr.head_revision.as_deref() != Some(head_revision)
        || !head_repo_matches
        || pr.base != base
        || pr.is_draft != draft
        || pr.state != PrState::Open
    {
        return Err(m.unverified(
            "Created pull request did not match requested fields",
            &leave_behind,
            Observed::pr(pr),
        ));
    }
    Ok(m.applied(true, AppliedPr { pr }))
}

/// `pr.ready`: take a pull request out of draft. GitHub exposes the transition through
/// GraphQL, not REST.
pub(crate) async fn ready(
    api: &Api,
    m: &Mutation,
    item: &ItemRef,
    phase: &mut Phase,
) -> Result<Applied<AppliedPr>, Stop> {
    let (_, before) = read_pull(api, item).await?;
    let before_record = pr_record(&item.repo, &before);
    match before_record.state {
        PrState::Merged => {
            return Err(m.refused_observing(
                ErrorKind::Conflict,
                "A merged pull request cannot be marked ready",
                before_record,
                None,
            ));
        }
        PrState::Closed => {
            return Err(m.refused_observing(
                ErrorKind::Conflict,
                "A closed pull request cannot be marked ready",
                before_record,
                None,
            ));
        }
        PrState::Open => {}
    }
    if !before_record.is_draft {
        return Ok(m.applied(false, AppliedPr { pr: before_record }));
    }
    *phase = Phase::Submitted;
    let raw = api
        .post(
            Method::POST,
            api.graphql_url(),
            &json!({
                "query": "mutation($id:ID!){markPullRequestReadyForReview(input:{pullRequestId:$id}){pullRequest{id}}}",
                "variables": { "id": before.node_id },
            }),
        )
        .await?;
    // GraphQL answers 200 with an errors document, so an unacknowledged mutation is a
    // submitted write whose effect this call never learned.
    let acknowledged = raw
        .pointer("/data/markPullRequestReadyForReview/pullRequest/id")
        .and_then(|id| id.as_str())
        == Some(before.node_id.as_str());
    if !acknowledged {
        return Err(m.unknown(
            ErrorKind::InvalidResponse,
            "GitHub did not acknowledge pr.ready",
        ));
    }
    *phase = Phase::Acknowledged;
    let leave_behind = "the pull request draft state may have changed";
    let after = match read_pull(api, item).await {
        Ok((_, pull)) => pull,
        Err(cause) => {
            return Err(m.unreadable(
                "pr.ready pull request could not be read back",
                cause,
                leave_behind,
                Observed::default(),
            ));
        }
    };
    let pr = pr_record(&item.repo, &after);
    if pr.state != PrState::Open || pr.is_draft {
        return Err(m.unverified(
            "pr.ready read-back did not match",
            leave_behind,
            Observed::pr(pr),
        ));
    }
    Ok(m.applied(true, AppliedPr { pr }))
}

/// `pr.close`: close without merging. The REST update never touches the head branch.
pub(crate) async fn close(
    api: &Api,
    m: &Mutation,
    item: &ItemRef,
    phase: &mut Phase,
) -> Result<Applied<AppliedPr>, Stop> {
    let (loc, before) = read_pull(api, item).await?;
    let before = pr_record(&item.repo, &before);
    match before.state {
        PrState::Merged => {
            return Err(m.refused_observing(
                ErrorKind::Conflict,
                "A merged pull request cannot be closed",
                before,
                None,
            ));
        }
        PrState::Closed => return Ok(m.applied(false, AppliedPr { pr: before })),
        PrState::Open => {}
    }
    api.write(
        Method::PATCH,
        &format!("{}/pulls/{}", loc.repo_url(), item.number),
        Some(&json!({ "state": "closed" })),
        phase,
    )
    .await?;
    let leave_behind = "the pull request may be closed";
    let after = match read_pull(api, item).await {
        Ok((_, pull)) => pull,
        Err(cause) => {
            return Err(m.unreadable(
                "Closed pull request could not be read back",
                cause,
                leave_behind,
                Observed::default(),
            ));
        }
    };
    // A merged pull request reads as merged, so a merge that raced the close cannot pass as
    // closed.
    let pr = pr_record(&item.repo, &after);
    if pr.state != PrState::Closed {
        return Err(m.unverified(
            "Pull request close read-back did not match",
            leave_behind,
            Observed::pr(pr),
        ));
    }
    Ok(m.applied(true, AppliedPr { pr }))
}

#[derive(Deserialize)]
struct MergeAnswer {
    merged: bool,
    #[serde(default)]
    sha: Option<String>,
}

#[derive(Deserialize)]
struct ShaOnly {
    sha: String,
}

#[derive(Deserialize)]
struct GitCommit {
    sha: String,
    #[serde(default)]
    tree: Option<ShaOnly>,
    #[serde(default)]
    parents: Option<Vec<ShaOnly>>,
}

/// A pull request merged earlier, by hand or by another run: the facts of that merge, so a run
/// on an item can record it. None without GitHub's merge time.
fn earlier_merge(pull: &Pull) -> Option<(Landed, Option<String>)> {
    if !pull.is_merged() {
        return None;
    }
    let merged_at = pull.merged_at.clone()?;
    Some((
        Landed {
            commit: pull.merge_commit_sha.clone(),
            tree: None,
            parents: None,
        },
        Some(merged_at),
    ))
}

/// `pr.merge`: merge a pull request pinned to its approved head, with the landed commit as
/// evidence.
pub(crate) async fn merge(
    api: &Api,
    m: &Mutation,
    item: &ItemRef,
    method: MergeMethod,
    conditions: &MergeConditions,
    phase: &mut Phase,
) -> Result<Applied<MergedPr>, Stop> {
    let Some(head) = conditions.head.as_deref().filter(|head| !head.is_empty()) else {
        return Err(m.refused(
            ErrorKind::InvalidRequest,
            "A merge requires the approved head condition",
        ));
    };
    if conditions.names().iter().any(|name| *name != "head") {
        return Err(m.refused(
            ErrorKind::UnsupportedOp,
            "GitHub enforces only the head merge condition",
        ));
    }
    let (loc, before) = read_pull(api, item).await?;
    if before.number != item.number
        || before.head.sha != head
        || before.state != crate::model::ItemState::Open
        || before.is_merged()
        || before.draft
    {
        return Err(m.refused_observing(
            ErrorKind::Conflict,
            "Pull request is not open and ready at the requested head",
            pr_record(&item.repo, &before),
            earlier_merge(&before),
        ));
    }
    let raw = api
        .write(
            Method::PUT,
            &format!("{}/pulls/{}/merge", loc.repo_url(), item.number),
            Some(&json!({ "sha": head, "merge_method": method.as_str() })),
            phase,
        )
        .await?;
    let result: MergeAnswer = shape(raw)?;
    if !result.merged {
        return Err(m.refused(ErrorKind::Conflict, "GitHub declined the merge"));
    }
    let (_, observed) = read_pull(api, item).await?;
    let pr = pr_record(&item.repo, &observed);
    let commit = observed
        .merge_commit_sha
        .clone()
        .filter(|sha| !sha.is_empty());
    let landed_without_tree = || Landed {
        commit: commit.clone(),
        tree: None,
        parents: None,
    };
    let Some(sha) = commit.clone().filter(|commit| {
        pr.number == item.number
            && pr.state == PrState::Merged
            && pr.head_revision.as_deref() == Some(head)
            && result.sha.as_deref() == Some(commit.as_str())
    }) else {
        return Err(m.unverified(
            "Merged pull request read-back did not match",
            "the pull request may be merged",
            Observed {
                pr: Some(pr),
                landed: Some(landed_without_tree()),
                ..Observed::default()
            },
        ));
    };
    let merged = |tree: Option<String>, parents: Option<Vec<String>>, pr| {
        m.applied(
            true,
            MergedPr {
                pr,
                method,
                conditions: conditions.clone(),
                enforced_conditions: vec!["head".to_owned()],
                landed: Landed {
                    commit: Some(sha.clone()),
                    tree,
                    parents,
                },
                merged_at: observed.merged_at.clone().filter(|at| !at.is_empty()),
            },
        )
    };
    // The merge is proven; the commit's tree and parents are extra evidence, and a failure to
    // read them does not undo it.
    let Ok(raw) = api
        .get(&format!(
            "{}/git/commits/{}",
            loc.repo_url(),
            encode_component(&sha)
        ))
        .await
    else {
        return Ok(merged(None, None, pr));
    };
    let object = shape::<GitCommit>(raw)
        .ok()
        .filter(|object| object.sha == sha);
    let Some(object) = object else {
        return Err(m.unverified(
            "Landed commit identity did not match",
            "the pull request is merged",
            Observed {
                pr: Some(pr),
                landed: Some(landed_without_tree()),
                ..Observed::default()
            },
        ));
    };
    Ok(merged(
        object.tree.map(|tree| tree.sha),
        object
            .parents
            .map(|parents| parents.into_iter().map(|parent| parent.sha).collect()),
        pr,
    ))
}

fn not_found(message: String) -> Fault {
    Fault::refusal(ErrorKind::NotFound, message)
}

/// `pr.merge-state`: how far a pull request's head is behind its base branch, and whether it
/// merges into it. GraphQL's `compare(headRef:)` takes a commit from any fork of the
/// repository, which REST compare by SHA does not promise.
pub(crate) async fn merge_state(api: &Api, item: &ItemRef) -> Result<MergeState, Fault> {
    let repo = &item.repo;
    let loc = api.loc(repo)?;
    let number = item.number;
    let missing = || not_found(format!("{} has no pull request {number}", repo.path));
    let data = api
        .graphql(
            "query($owner:String!,$name:String!,$number:Int!){repository(owner:$owner,name:$name){pullRequest(number:$number){headRefOid mergeable mergeCommit{oid}}}}",
            json!({ "owner": loc.owner, "name": loc.name, "number": number }),
        )
        .await?;
    #[derive(Deserialize)]
    struct Oid {
        oid: String,
    }
    #[derive(Deserialize)]
    struct PullFacts {
        #[serde(rename = "headRefOid")]
        head: String,
        mergeable: String,
        #[serde(rename = "mergeCommit")]
        merge_commit: Option<Oid>,
    }
    #[derive(Deserialize)]
    struct Repository<T> {
        #[serde(rename = "pullRequest")]
        pull_request: Option<T>,
    }
    #[derive(Deserialize)]
    struct Document<T> {
        repository: Option<Repository<T>>,
    }
    let pull = shape::<Document<PullFacts>>(data)?
        .repository
        .and_then(|repository| repository.pull_request)
        .ok_or_else(missing)?;
    // The base is read through the pull request, so the comparison is always against the
    // branch it targets and no branch name has to be resolved to a ref.
    let data = api
        .graphql(
            "query($owner:String!,$name:String!,$number:Int!,$head:String!){repository(owner:$owner,name:$name){pullRequest(number:$number){baseRefName baseRef{name target{oid} compare(headRef:$head){behindBy}}}}}",
            json!({ "owner": loc.owner, "name": loc.name, "number": number, "head": pull.head }),
        )
        .await?;
    #[derive(Deserialize)]
    struct Compare {
        #[serde(rename = "behindBy")]
        behind_by: u64,
    }
    #[derive(Deserialize)]
    struct BaseRef {
        name: String,
        target: Oid,
        compare: Option<Compare>,
    }
    #[derive(Deserialize)]
    struct BaseFacts {
        #[serde(rename = "baseRefName")]
        base_ref_name: String,
        #[serde(rename = "baseRef")]
        base_ref: Option<BaseRef>,
    }
    let base = shape::<Document<BaseFacts>>(data)?
        .repository
        .and_then(|repository| repository.pull_request)
        .ok_or_else(missing)?;
    let Some(branch) = base.base_ref else {
        return Err(not_found(format!(
            "{} pull request {number}'s base {} no longer exists",
            repo.path, base.base_ref_name
        )));
    };
    let Some(compare) = branch.compare else {
        return Err(not_found(format!(
            "{} cannot compare {} with {}",
            repo.path, pull.head, branch.name
        )));
    };
    Ok(MergeState {
        item: item.clone(),
        head_revision: pull.head,
        base_branch: branch.name,
        base_revision: branch.target.oid,
        behind: compare.behind_by,
        // GitHub computes mergeability lazily, so a first read may be UNKNOWN.
        mergeable: match pull.mergeable.as_str() {
            "MERGEABLE" => Mergeable::Clean,
            "CONFLICTING" => Mergeable::Conflict,
            _ => Mergeable::Unknown,
        },
        merge_commit: pull.merge_commit.map(|commit| commit.oid),
    })
}
