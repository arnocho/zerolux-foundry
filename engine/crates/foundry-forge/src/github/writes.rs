use reqwest::{Method, Url};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::b64;
use crate::digest::sha256_hex;
use crate::error::{ErrorKind, Fault, Stop};
use crate::github::api::{Api, Phase, encode_component, response_error, shape};
use crate::github::outcome::{Mutation, Observed};
use crate::github::reads::list_comments;
use crate::github::wire::{Issue, IssueComment, subject_record};
use crate::github::workitems::read_issue;
use crate::model::{
    Applied, AssigneeChange, Attachment, CommentRecord, ItemRef, PostedComment, RepoRef,
    StoredAttachment, SubjectKind, SubjectRecord, SubjectRef, UpsertedComment,
};
use crate::request::first_line;

/// The branch attachments are committed to. the original name is kept: a repository the running
/// factory already wrote to has this branch, and one attachments branch is enough.
pub(crate) const ATTACHMENT_BRANCH: &str = "foundry-attachments";

fn comment_record(item: &ItemRef, comment: &IssueComment) -> CommentRecord {
    CommentRecord {
        item: item.clone(),
        id: comment.id.to_string(),
        url: comment.html_url.clone(),
        body_digest: sha256_hex(comment.body_text()),
    }
}

/// A comment belongs to the item when its URL's path names the same repository and number.
/// The host is not part of that test: GitHub builds `issue_url` from its own configured public
/// URL, which says nothing about the address a client reached it on. The suffix, not the whole
/// path: an enterprise instance serves the API under a base path.
fn names_same_issue(issue_url: &str, repo_path: &str, number: u64) -> bool {
    let Ok(url) = Url::parse(issue_url) else {
        return false;
    };
    url.path().to_lowercase().ends_with(&format!(
        "/repos/{}/issues/{number}",
        repo_path.to_lowercase()
    ))
}

/// `workitem.comment.upsert`: write the one comment that carries `marker`, in place.
pub(crate) async fn upsert_comment(
    api: &Api,
    m: &Mutation,
    subject: &SubjectRef,
    marker: &str,
    body: &str,
    phase: &mut Phase,
) -> Result<Applied<UpsertedComment>, Stop> {
    // The marker is how the canonical comment is found again next round, so a body that does
    // not carry it would silently create a second report.
    if first_line(body) != marker {
        return Err(m.refused(
            ErrorKind::InvalidRequest,
            "Comment body must begin with the exact canonical marker",
        ));
    }
    let item = &subject.item;
    // GitHub serves issue and pull-request comments from one endpoint, so a subject's kind is
    // proved against the item before anything is written to it.
    let (loc, issue) = read_issue(api, item).await?;
    let workitem = subject_record(&loc, subject, &issue)?;
    let issue_url = format!("{}/issues/{}", loc.repo_url(), item.number);
    let comments = list_comments(api, item).await?;
    let marked: Vec<&IssueComment> = comments
        .iter()
        .filter(|comment| first_line(comment.body_text()) == marker)
        .collect();
    if marked.len() > 1 {
        return Err(m.refused(
            ErrorKind::Conflict,
            "Multiple comments on this item carry the canonical marker",
        ));
    }
    let previous = marked.first().copied();
    if let Some(comment) = previous {
        let viewer = crate::github::reads::actor_self(api, &item.repo).await?;
        if comment
            .user
            .as_ref()
            .is_none_or(|u| u.id.to_string() != viewer.actor.id)
        {
            return Err(m.refused(
                ErrorKind::Conflict,
                "Marked comment does not belong to the authenticated account",
            ));
        }
    }
    if let Some(previous) = previous
        && previous.body_text() == body
    {
        // The listing is the read-back: the canonical comment already carries this body.
        return Ok(m.applied(
            false,
            UpsertedComment {
                workitem,
                comment: comment_record(item, previous),
            },
        ));
    }
    let (method, url) = match previous {
        Some(previous) => (
            Method::PATCH,
            format!("{}/issues/comments/{}", loc.repo_url(), previous.id),
        ),
        None => (Method::POST, format!("{issue_url}/comments")),
    };
    let raw = api
        .write(method, &url, Some(&json!({ "body": body })), phase)
        .await?;
    let observed_item = |comment: Option<CommentRecord>| Observed {
        workitem: Some(workitem.clone()),
        comment,
        ..Observed::default()
    };
    let Ok(written) = shape::<IssueComment>(raw) else {
        return Err(m.unverified(
            "Comment write response was malformed",
            "a comment may have changed",
            observed_item(None),
        ));
    };
    let leave_behind = format!("comment {} may have changed", written.id);
    let read_back = api
        .get_as::<IssueComment>(&format!(
            "{}/issues/comments/{}",
            loc.repo_url(),
            written.id
        ))
        .await;
    let observed = match read_back {
        Ok(observed) => observed,
        Err(cause) => {
            return Err(m.unreadable(
                "Comment could not be read back",
                cause,
                &leave_behind,
                observed_item(None),
            ));
        }
    };
    let comment = comment_record(item, &observed);
    if observed.id.to_string() != written.id.to_string()
        || !names_same_issue(&observed.issue_url, &loc.path, item.number)
        || observed.body_text() != body
    {
        return Err(m.unverified(
            "Comment read-back did not match",
            &leave_behind,
            observed_item(Some(comment)),
        ));
    }
    Ok(m.applied(true, UpsertedComment { workitem, comment }))
}

/// `engine.comment.post`: one new conversation comment, read back. Not a legacy operation:
/// the engine's sync loop copies answers given elsewhere onto the issue, as the factory's
/// `forge-sync.py` does with `gh issue comment`.
pub(crate) async fn post_comment(
    api: &Api,
    m: &Mutation,
    item: &ItemRef,
    body: &str,
    phase: &mut Phase,
) -> Result<Applied<PostedComment>, Stop> {
    let loc = api.loc(&item.repo)?;
    let raw = api
        .write(
            Method::POST,
            &format!("{}/issues/{}/comments", loc.repo_url(), item.number),
            Some(&json!({ "body": body })),
            phase,
        )
        .await?;
    let Ok(written) = shape::<IssueComment>(raw) else {
        return Err(m.unverified(
            "Comment write response was malformed",
            "a comment may have been posted",
            Observed::default(),
        ));
    };
    let comment = comment_record(item, &written);
    if !names_same_issue(&written.issue_url, &loc.path, item.number) || written.body_text() != body
    {
        return Err(m.unverified(
            "Comment read-back did not match",
            &format!("comment {} may have been posted", written.id),
            Observed {
                comment: Some(comment),
                ..Observed::default()
            },
        ));
    }
    Ok(m.applied(true, PostedComment { comment }))
}

#[derive(Deserialize)]
struct AssigneeLogin {
    login: String,
}

/// The issue shape with the assignees the assignee writes read.
struct AssignedIssue {
    issue: Issue,
    assignees: Vec<AssigneeLogin>,
}

fn assigned(value: Value) -> Result<AssignedIssue, Fault> {
    #[derive(Deserialize)]
    struct Assignees {
        assignees: Vec<AssigneeLogin>,
    }
    let assignees = shape::<Assignees>(value.clone())?.assignees;
    Ok(AssignedIssue {
        issue: shape(value)?,
        assignees,
    })
}

impl AssignedIssue {
    fn logins(&self) -> Vec<String> {
        self.assignees
            .iter()
            .map(|assignee| assignee.login.clone())
            .collect()
    }

    /// GitHub logins are case-insensitive and read back in the case GitHub registered.
    fn has(&self, login: &str) -> bool {
        self.assignees
            .iter()
            .any(|assignee| assignee.login.to_lowercase() == login.to_lowercase())
    }
}

/// `workitem.assignee.add`: assign one user to an issue, keeping its other assignees.
pub(crate) async fn add_assignee(
    api: &Api,
    m: &Mutation,
    item: &ItemRef,
    login: &str,
    phase: &mut Phase,
) -> Result<Applied<AssigneeChange>, Stop> {
    let loc = api.loc(&item.repo)?;
    let issue_url = format!("{}/issues/{}", loc.repo_url(), item.number);
    let subject = SubjectRef {
        kind: SubjectKind::Issue,
        item: item.clone(),
    };
    // The subject record refuses a pull request number before any write.
    let record = |issue: &AssignedIssue| -> Result<SubjectRecord, Fault> {
        subject_record(&loc, &subject, &issue.issue)
    };
    let before = assigned(api.get(&issue_url).await?)?;
    let workitem = record(&before)?;
    if before.has(login) {
        return Ok(m.applied(
            false,
            AssigneeChange {
                workitem,
                assignees: before.logins(),
            },
        ));
    }
    // GitHub accepts an assignee it would not assign and silently drops them, so whether the
    // user can be assigned on this issue is asked first: 204 yes, 404 no. The issue's own
    // check also admits users the repository's does not, such as a commenter.
    let check = api
        .send(
            Method::GET,
            &format!("{issue_url}/assignees/{}", encode_component(login)),
            None,
        )
        .await?;
    if !check.status().is_success() {
        if check.status().as_u16() == 404 {
            return Err(m.refused(
                ErrorKind::NotFound,
                format!(
                    "GitHub reports {login} cannot be assigned to issue {} in {}, and does not say why. Check that the login is spelled right and that the user has access to the repository or has taken part in the issue.",
                    item.number, item.repo.path
                ),
            ));
        }
        return Err(response_error(check.status().as_u16(), check.headers()).into());
    }
    // GitHub can answer an assignee write with success and leave the user as they were: it
    // ignores the change from a credential without push access, and an add past its limit of
    // ten assignees. A write response that shows the login unchanged is therefore a refusal
    // stating that observation. Any other acknowledged write, including one whose response
    // body could not be read, is decided by a separate read of the issue.
    let written = match api
        .write(
            Method::POST,
            &format!("{issue_url}/assignees"),
            Some(&json!({ "assignees": [login] })),
            phase,
        )
        .await
    {
        Ok(raw) => assigned(raw).ok(),
        Err(_) if *phase == Phase::Acknowledged => None,
        Err(fault) => return Err(fault.into()),
    };
    if written.is_some_and(|written| !written.has(login)) {
        return Err(m.refused(
            ErrorKind::Conflict,
            format!(
                "GitHub accepted the request but left {login} unassigned on issue {} in {}. GitHub ignores an assignee add from a credential without push access to the repository, and one beyond ten assignees; check which applies.",
                item.number, item.repo.path
            ),
        ));
    }
    let after = assigned(api.get(&issue_url).await?)?;
    let observed = record(&after)?;
    if !after.has(login) {
        return Err(m.unverified(
            "Assignee read-back did not include the assigned user",
            "the user may be assigned",
            Observed::workitem(observed),
        ));
    }
    Ok(m.applied(
        true,
        AssigneeChange {
            workitem: observed,
            assignees: after.logins(),
        },
    ))
}

#[derive(Deserialize)]
struct Permissions {
    push: bool,
}

#[derive(Deserialize)]
struct Repository {
    html_url: String,
    // Absent for some tokens; the ref write then answers for the permission.
    #[serde(default)]
    permissions: Option<Permissions>,
}

#[derive(Deserialize)]
struct Sha {
    sha: String,
}

#[derive(Deserialize)]
struct GitRef {
    object: Sha,
}

#[derive(Deserialize)]
struct Commit {
    sha: String,
    tree: Sha,
}

#[derive(Deserialize)]
struct TreeEntry {
    path: String,
}

#[derive(Deserialize)]
struct Tree {
    tree: Vec<TreeEntry>,
}

struct Branch {
    commit: String,
    tree: String,
    names: Vec<String>,
}

/// The attachment branch's head commit and its tree, or `None` before the first attachment.
async fn read_branch(api: &Api, repo_url: &str) -> Result<Option<Branch>, Fault> {
    let response = api
        .send(
            Method::GET,
            &format!("{repo_url}/git/ref/heads/{ATTACHMENT_BRANCH}"),
            None,
        )
        .await?;
    if response.status().as_u16() == 404 {
        return Ok(None);
    }
    if !response.status().is_success() {
        return Err(response_error(
            response.status().as_u16(),
            response.headers(),
        ));
    }
    let bytes = response
        .bytes()
        .await
        .map_err(|_| Fault::plain("GitHub API returned invalid JSON"))?;
    let value: Value = serde_json::from_slice(&bytes)
        .map_err(|_| Fault::plain("GitHub API returned invalid JSON"))?;
    let head = shape::<GitRef>(value)?.object.sha;
    let commit: Commit = api
        .get_as(&format!("{repo_url}/git/commits/{head}"))
        .await?;
    let tree: Tree = api
        .get_as(&format!("{repo_url}/git/trees/{}", commit.tree.sha))
        .await?;
    Ok(Some(Branch {
        commit: commit.sha,
        tree: commit.tree.sha,
        names: tree.tree.into_iter().map(|entry| entry.path).collect(),
    }))
}

async fn create_object(api: &Api, url: &str, body: Value) -> Result<String, Fault> {
    Ok(shape::<Sha>(api.post(Method::POST, url, &body).await?)?.sha)
}

fn extension(content_type: &str) -> &'static str {
    match content_type {
        "image/jpeg" => "jpg",
        "image/gif" => "gif",
        "image/webp" => "webp",
        _ => "png",
    }
}

/// `attachment.put`: an image stored in the repository, so a comment can embed it.
///
/// GitHub's API takes no image upload into a comment, so the file is committed to an orphan
/// branch of the target repository. Its tree holds only attachments, so a push to it runs no
/// workflow, and the file is exactly as visible as the repository. The link is pinned to the
/// commit that holds the file, so a later push to the branch cannot change what it shows.
///
/// The blob, tree and commit are unreachable until the branch moves, so the ref update is the
/// one write that decides the outcome. A refused ref write, such as a 422 when another writer
/// moved the branch first, is reported as GitHub's own refusal; a caller sends the same bytes
/// again, which is safe.
pub(crate) async fn put_attachment(
    api: &Api,
    m: &Mutation,
    repo: &RepoRef,
    content_type: &str,
    content: &str,
    phase: &mut Phase,
) -> Result<Applied<StoredAttachment>, Stop> {
    let loc = api.loc(repo)?;
    let repo_url = loc.repo_url();
    let repository: Repository = api.get_as(&repo_url).await?;
    if repository
        .permissions
        .as_ref()
        .is_some_and(|permissions| !permissions.push)
    {
        return Err(m.refused(
            ErrorKind::Authorization,
            format!(
                "the token cannot push to {}; an attachment is stored in the repository the change is proposed to",
                repo.path
            ),
        ));
    }
    let Some(bytes) = b64::decode(content) else {
        return Err(m.refused(ErrorKind::InvalidRequest, "content must be base64"));
    };
    let digest = sha256_hex(&bytes);
    let name = format!("{digest}.{}", extension(content_type));
    let stored = |changed: bool, commit: &str| {
        m.applied(
            changed,
            StoredAttachment {
                attachment: Attachment {
                    url: format!("{}/blob/{commit}/{name}?raw=true", repository.html_url),
                    digest: digest.clone(),
                    bytes: u64::try_from(bytes.len()).unwrap_or(u64::MAX),
                    content_type: content_type.to_owned(),
                },
            },
        )
    };
    let parent = read_branch(api, &repo_url).await?;
    if let Some(parent) = &parent
        && parent.names.contains(&name)
    {
        return Ok(stored(false, &parent.commit));
    }
    let blob = create_object(
        api,
        &format!("{repo_url}/git/blobs"),
        json!({ "content": content, "encoding": "base64" }),
    )
    .await?;
    let mut tree_body = json!({
        "tree": [{ "path": name, "mode": "100644", "type": "blob", "sha": blob }],
    });
    if let (Some(parent), Some(map)) = (&parent, tree_body.as_object_mut()) {
        map.insert("base_tree".to_owned(), json!(parent.tree));
    }
    let tree = create_object(api, &format!("{repo_url}/git/trees"), tree_body).await?;
    let parents: Vec<&str> = parent.iter().map(|parent| parent.commit.as_str()).collect();
    let commit = create_object(
        api,
        &format!("{repo_url}/git/commits"),
        json!({ "message": format!("Add attachment {name}"), "tree": tree, "parents": parents }),
    )
    .await?;
    let answer = match &parent {
        Some(_) => {
            api.write(
                Method::PATCH,
                &format!("{repo_url}/git/refs/heads/{ATTACHMENT_BRANCH}"),
                Some(&json!({ "sha": commit, "force": false })),
                phase,
            )
            .await?
        }
        None => {
            api.write(
                Method::POST,
                &format!("{repo_url}/git/refs"),
                Some(&json!({ "ref": format!("refs/heads/{ATTACHMENT_BRANCH}"), "sha": commit })),
                phase,
            )
            .await?
        }
    };
    // The ref write answers with where the branch now points, which is the read-back.
    let moved = shape::<GitRef>(answer)
        .ok()
        .is_some_and(|moved| moved.object.sha == commit);
    if !moved {
        return Err(m.unverified(
            "The attachment branch did not answer with the new commit",
            &format!("branch {ATTACHMENT_BRANCH} may point at commit {commit}"),
            Observed::default(),
        ));
    }
    Ok(stored(true, &commit))
}
