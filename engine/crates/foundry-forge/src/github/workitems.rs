use reqwest::Method;
use serde::Deserialize;
use serde_json::json;

use crate::digest::sha256_hex;
use crate::error::{ErrorKind, Fault, Stop};
use crate::github::api::{Api, Loc, Phase, encode_component, shape};
use crate::github::outcome::{Mutation, Observed};
use crate::github::wire::{
    Issue, LabelName, User, actor, author_field, item_record, subject_record,
};
use crate::model::{
    Applied, CloseReason, ClosedWorkItem, CreatedWorkItem, ItemRef, LabelAdd, LabelAdded,
    LabelChange, ListedItem, RepoRef, SubjectKind, SubjectRecord, SubjectRef, WorkItemList,
    WorkItemView,
};
use crate::request::first_line;

/// Read one item from the issues endpoint, which serves pull requests too.
pub(crate) async fn read_issue(api: &Api, item: &ItemRef) -> Result<(Loc, Issue), Fault> {
    let loc = api.loc(&item.repo)?;
    let issue = api
        .get_as(&format!("{}/issues/{}", loc.repo_url(), item.number))
        .await?;
    Ok((loc, issue))
}

fn issue_record(
    loc: &Loc,
    repo: &RepoRef,
    item: &Issue,
    number: u64,
) -> Result<SubjectRecord, Fault> {
    let record = item_record(loc, repo, item.facts(), number)?;
    if record.kind != SubjectKind::Issue {
        return Err(Fault::refusal(
            ErrorKind::InvalidResponse,
            format!("GitHub item {number} is not an issue"),
        ));
    }
    Ok(record)
}

/// `workitem.view`.
pub(crate) async fn view(api: &Api, item: &ItemRef) -> Result<WorkItemView, Fault> {
    let (loc, issue) = read_issue(api, item).await?;
    let record = item_record(&loc, &item.repo, issue.facts(), item.number)?;
    Ok(WorkItemView {
        item: record.item,
        kind: record.kind,
        url: record.url,
        state: record.state,
        title: issue.title.clone(),
        body: issue.body_text().to_owned(),
        labels: issue.label_names(),
        author: author_field(&item.repo.host, &issue.user),
    })
}

/// `workitem.list`: the open issues and pull requests that carry `label`.
pub(crate) async fn list(api: &Api, repo: &RepoRef, label: &str) -> Result<WorkItemList, Fault> {
    // GitHub's `labels` filter splits on commas, so such a name cannot be asked for.
    if label.contains(',') {
        return Err(Fault::new(
            ErrorKind::InvalidRequest,
            "GitHub cannot list items by a label name that contains a comma",
            true,
        ));
    }
    let loc = api.loc(repo)?;
    let issues: Vec<Issue> = api
        .pages(&format!(
            "{}/issues?state=open&labels={}",
            loc.repo_url(),
            encode_component(label)
        ))
        .await?;
    let mut items = Vec::new();
    for issue in &issues {
        let Some(updated_at) = issue.updated_at.clone() else {
            return Err(Fault::shape("missing field `updated_at`"));
        };
        // GitHub matches label names case-insensitively; the seam's names are exact.
        if !issue.labels.iter().any(|candidate| candidate.name == label) {
            continue;
        }
        let record = item_record(&loc, repo, issue.facts(), issue.number)?;
        items.push(ListedItem {
            item: record.item,
            kind: record.kind,
            url: record.url,
            state: record.state,
            updated_at,
        });
    }
    Ok(WorkItemList {
        repo: repo.clone(),
        label: label.to_owned(),
        items,
    })
}

#[derive(Deserialize)]
struct IssueEvent {
    id: i64,
    event: String,
    created_at: String,
    #[serde(default, deserialize_with = "crate::github::wire::present")]
    actor: Option<Option<User>>,
    #[serde(default)]
    label: Option<LabelName>,
}

/// Milliseconds since the epoch of an RFC 3339 time, for ordering; `None` when unparseable.
pub(crate) fn epoch_millis(text: &str) -> Option<i128> {
    time::OffsetDateTime::parse(text, &time::format_description::well_known::Rfc3339)
        .ok()
        .map(|at| at.unix_timestamp_nanos() / 1_000_000)
}

/// `workitem.label.added`: the latest `labeled` event of `name` on the item.
pub(crate) async fn label_added(
    api: &Api,
    subject: &SubjectRef,
    name: &str,
) -> Result<LabelAdded, Fault> {
    let repo = &subject.item.repo;
    let loc = api.loc(repo)?;
    let events: Vec<IssueEvent> = api
        .pages(&format!(
            "{}/issues/{}/events",
            loc.repo_url(),
            subject.item.number
        ))
        .await?;
    // GitHub matches label names case-insensitively elsewhere; the seam's names are exact.
    let latest = events
        .iter()
        .filter(|event| {
            event.event == "labeled" && event.label.as_ref().is_some_and(|label| label.name == name)
        })
        .fold(None::<&IssueEvent>, |last, event| match last {
            None => Some(event),
            Some(last) => {
                let (at, last_at) = (
                    epoch_millis(&event.created_at),
                    epoch_millis(&last.created_at),
                );
                if at > last_at || (at == last_at && event.id > last.id) {
                    Some(event)
                } else {
                    Some(last)
                }
            }
        });
    Ok(LabelAdded {
        subject: subject.clone(),
        name: name.to_owned(),
        added: latest.map(|event| LabelAdd {
            id: event.id.to_string(),
            at: event.created_at.clone(),
            actor: event
                .actor
                .as_ref()
                .and_then(|user| actor(&repo.host, user.as_ref())),
        }),
    })
}

#[derive(Deserialize)]
struct IssueSearch {
    total_count: i64,
    incomplete_results: bool,
    items: Vec<Issue>,
}

/// GitHub refuses a search query longer than 256 characters.
const SEARCH_TERM_CHARS: usize = 200;

/// The issues that may already carry `marker`, read in two bounded calls rather than by
/// listing every issue the repository has ever had. Search finds an issue of any age by the
/// marker's words; its index lags new issues by up to a minute, so the newest hundred issues
/// are read too, which covers an issue a lost create response left moments ago. Callers match
/// the marker exactly against each body's first line.
async fn marked_candidates(api: &Api, loc: &Loc, marker: &str) -> Result<Vec<Issue>, Fault> {
    // The marker's words as one quoted phrase: quotes dropped so the marker cannot add
    // qualifiers, and cut to a length GitHub accepts. Whole words only: a cut inside a word
    // changes the term search matches.
    let cleaned = marker
        .replace("<!--", " ")
        .replace("-->", " ")
        .replace('"', " ");
    let mut words = String::new();
    for word in cleaned.split_whitespace() {
        let next = if words.is_empty() {
            word.to_owned()
        } else {
            format!("{words} {word}")
        };
        if next.encode_utf16().count() <= SEARCH_TERM_CHARS {
            words = next;
        }
    }
    let query = encode_component(&format!("repo:{} is:issue in:body \"{words}\"", loc.path));
    let search: IssueSearch = api
        .get_as(&format!(
            "{}/search/issues?q={query}&per_page=100",
            loc.root
        ))
        .await?;
    // A partial result cannot show that no issue carries the marker, or that only one does.
    let found = i64::try_from(search.items.len()).unwrap_or(i64::MAX);
    if search.incomplete_results || search.total_count > found {
        return Err(Fault::plain(format!(
            "marker search returned {found} of {} results{}",
            search.total_count,
            if search.incomplete_results {
                ", incomplete"
            } else {
                ""
            }
        )));
    }
    let newest: Vec<Issue> = api
        .get_as(&format!(
            "{}/issues?state=all&sort=created&direction=desc&per_page=100",
            loc.repo_url()
        ))
        .await?;
    Ok(search.items.into_iter().chain(newest).collect())
}

/// `workitem.create`: create an issue, or recover the one that already carries the marker.
pub(crate) async fn create(
    api: &Api,
    m: &Mutation,
    repo: &RepoRef,
    title: &str,
    body: &str,
    marker: &str,
    phase: &mut Phase,
) -> Result<Applied<CreatedWorkItem>, Stop> {
    let loc = api.loc(repo)?;
    let issues = marked_candidates(api, &loc, marker).await?;
    let mut matches: Vec<u64> = Vec::new();
    for issue in &issues {
        if !issue.pull_request
            && first_line(issue.body_text()) == marker
            && !matches.contains(&issue.number)
        {
            let viewer = crate::github::reads::actor_self(api, repo).await?;
            if issue
                .user
                .as_ref()
                .and_then(Option::as_ref)
                .is_none_or(|u| u.id.to_string() != viewer.actor.id)
            {
                return Err(m.refused(
                    ErrorKind::Conflict,
                    "Marked issue does not belong to the authenticated account",
                ));
            }
            matches.push(issue.number);
        }
    }
    if matches.len() > 1 {
        return Err(m.refused(
            ErrorKind::Conflict,
            "Multiple issues carry the canonical marker",
        ));
    }
    let changed = matches.is_empty();
    let number = match matches.first() {
        Some(number) => *number,
        None => {
            let raw = api
                .write(
                    Method::POST,
                    &format!("{}/issues", loc.repo_url()),
                    Some(&json!({ "title": title, "body": body })),
                    phase,
                )
                .await?;
            shape::<Issue>(raw)?.number
        }
    };
    let (_, after) = read_issue(api, &ItemRef::new(repo.clone(), number)).await?;
    let workitem = issue_record(&loc, repo, &after, number)?;
    if first_line(after.body_text()) != marker
        || (changed
            && (after.title != title
                || after.body.as_deref() != Some(body)
                || after.state != crate::model::ItemState::Open))
    {
        return Err(if changed {
            m.unverified(
                "Created issue read-back did not match",
                &format!("issue {number} may exist"),
                Observed::workitem(workitem),
            )
        } else {
            m.refused(
                ErrorKind::Conflict,
                "Recovered issue no longer carries the marker",
            )
        });
    }
    Ok(m.applied(
        changed,
        CreatedWorkItem {
            workitem,
            marker_digest: sha256_hex(first_line(after.body_text())),
            title_digest: sha256_hex(&after.title),
            body_digest: sha256_hex(after.body_text()),
        },
    ))
}

/// `workitem.label.add`: add one label, keeping the rest.
pub(crate) async fn add_label(
    api: &Api,
    m: &Mutation,
    subject: &SubjectRef,
    name: &str,
    phase: &mut Phase,
) -> Result<Applied<LabelChange>, Stop> {
    let (loc, before) = read_issue(api, &subject.item).await?;
    let workitem = subject_record(&loc, subject, &before)?;
    if before.label_names().iter().any(|label| label == name) {
        return Ok(m.applied(
            false,
            LabelChange {
                workitem,
                labels: before.label_names(),
            },
        ));
    }
    // GitHub creates a label it does not know rather than refusing, and matches names
    // case-insensitively; adding never creates or renames a repository label.
    let label: LabelName = api
        .get_as(&format!(
            "{}/labels/{}",
            loc.repo_url(),
            encode_component(name)
        ))
        .await?;
    if label.name != name {
        return Err(m.refused(
            ErrorKind::NotFound,
            "The requested repository label does not exist",
        ));
    }
    api.write(
        Method::POST,
        &format!("{}/issues/{}/labels", loc.repo_url(), subject.item.number),
        Some(&json!({ "labels": [name] })),
        phase,
    )
    .await?;
    let (_, after) = read_issue(api, &subject.item).await?;
    let observed = subject_record(&loc, subject, &after)?;
    if !after.label_names().iter().any(|label| label == name) {
        return Err(m.unverified(
            "Label read-back did not include the added label",
            "the label may be on the item",
            Observed::workitem(observed),
        ));
    }
    Ok(m.applied(
        true,
        LabelChange {
            workitem: observed,
            labels: after.label_names(),
        },
    ))
}

/// `workitem.label.remove`: remove one label, keeping the rest.
pub(crate) async fn remove_label(
    api: &Api,
    m: &Mutation,
    subject: &SubjectRef,
    name: &str,
    phase: &mut Phase,
) -> Result<Applied<LabelChange>, Stop> {
    let (loc, before) = read_issue(api, &subject.item).await?;
    let workitem = subject_record(&loc, subject, &before)?;
    if !before.label_names().iter().any(|label| label == name) {
        return Ok(m.applied(
            false,
            LabelChange {
                workitem,
                labels: before.label_names(),
            },
        ));
    }
    let url = format!(
        "{}/issues/{}/labels/{}",
        loc.repo_url(),
        subject.item.number,
        encode_component(name)
    );
    let changed = match api.write_empty(Method::DELETE, &url, phase).await {
        Ok(()) => true,
        // A concurrent writer removed the label first. The read-back below decides, and this
        // call changed nothing.
        Err(fault) if fault.error.status == Some(404) => false,
        Err(fault) => return Err(fault.into()),
    };
    let (_, after) = read_issue(api, &subject.item).await?;
    let observed = subject_record(&loc, subject, &after)?;
    if after.label_names().iter().any(|label| label == name) {
        return Err(m.unverified(
            "Label read-back still included the removed label",
            "the label may have been removed",
            Observed::workitem(observed),
        ));
    }
    Ok(m.applied(
        changed,
        LabelChange {
            workitem: observed,
            labels: after.label_names(),
        },
    ))
}

/// `workitem.close`: close an issue with a reason.
pub(crate) async fn close(
    api: &Api,
    m: &Mutation,
    item: &ItemRef,
    reason: CloseReason,
    phase: &mut Phase,
) -> Result<Applied<ClosedWorkItem>, Stop> {
    let subject = SubjectRef {
        kind: SubjectKind::Issue,
        item: item.clone(),
    };
    let (loc, before) = read_issue(api, item).await?;
    let workitem = subject_record(&loc, &subject, &before)?;
    if before.state == crate::model::ItemState::Closed {
        // GitHub ignores a new reason on an issue that is already closed.
        return if before.state_reason.as_deref() == Some(reason.as_str()) {
            Ok(m.applied(false, ClosedWorkItem { workitem, reason }))
        } else {
            Err(m.refused(
                ErrorKind::Conflict,
                format!(
                    "The issue is already closed as {}",
                    before.state_reason.as_deref().unwrap_or("unspecified")
                ),
            ))
        };
    }
    api.write(
        Method::PATCH,
        &format!("{}/issues/{}", loc.repo_url(), item.number),
        Some(&json!({ "state": "closed", "state_reason": reason.as_str() })),
        phase,
    )
    .await?;
    let (_, after) = read_issue(api, item).await?;
    let observed = subject_record(&loc, &subject, &after)?;
    if observed.state != crate::model::ItemState::Closed
        || after.state_reason.as_deref() != Some(reason.as_str())
    {
        return Err(m.unverified(
            "Issue close read-back did not match",
            "the issue may be closed",
            Observed::workitem(observed),
        ));
    }
    Ok(m.applied(
        true,
        ClosedWorkItem {
            workitem: observed,
            reason,
        },
    ))
}
