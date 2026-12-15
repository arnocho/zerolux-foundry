use std::collections::HashMap;

use serde::Serialize;
use serde_json::Value;

use crate::client::ForgeClient;
use crate::digest::sha256_hex;
use crate::error::ForgeFailure;
use crate::model::{
    Actor, CheckState, ChecksState, ItemRef, LabelAdd, PrState, PrStatus, RepoRef, SubjectKind,
    SubjectRef, TimedComment,
};

/// The label of a `label.changed` event.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct EventLabel {
    /// The label's name.
    pub name: String,
    /// The label's own id; always `None` here, because a list does not carry it.
    pub id: Option<String>,
}

/// A label was added to an issue or a pull request. Serializes as the original `label.changed`
/// event, which is what the journal and a binding's inputs carry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LabelEvent {
    /// Always `label.changed`.
    pub kind: &'static str,
    /// Always `added`: only state is seen, so a removal is never observed.
    pub action: &'static str,
    /// The issue or pull request.
    pub subject: SubjectRef,
    /// The label.
    pub label: EventLabel,
    /// Who added it; `None` when GitHub's event names nobody.
    pub actor: Option<Actor>,
}

impl LabelEvent {
    /// The value of one event field, by the names a pack's `event:` bindings and predicates
    /// use: `label.name`, `label.actor.login`, `label.actor.id`, `subject.kind`,
    /// `subject.number`, `repository.host`, `repository.path`, `event.kind`, `event.action`.
    /// `None` for a field this event does not carry, `label.id` included. Follows
    /// `FIELD_READERS` in the workflow contract.
    pub fn field(&self, name: &str) -> Option<Value> {
        let text = |text: &str| Some(Value::String(text.to_owned()));
        match name {
            "event.kind" => text(self.kind),
            "event.action" => text(self.action),
            "repository.host" => text(&self.subject.item.repo.host),
            "repository.path" => text(&self.subject.item.repo.path),
            "subject.kind" => text(self.subject.kind.as_str()),
            "subject.number" => Some(Value::from(self.subject.item.number)),
            "label.name" => text(&self.label.name),
            "label.id" => self.label.id.as_deref().and_then(text),
            "label.actor.id" => self.actor.as_ref().and_then(|actor| text(&actor.id)),
            "label.actor.login" => self
                .actor
                .as_ref()
                .and_then(|actor| actor.login.as_deref())
                .and_then(text),
            _ => None,
        }
    }
}

/// Whether two logins name one GitHub account. GitHub treats `Octocat` and `octocat` as one,
/// so a `label.actor.login` predicate must not miss a labeller over spelling.
pub fn same_login(left: &str, right: &str) -> bool {
    left.to_lowercase() == right.to_lowercase()
}

/// One label a binding watches on one repository.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LabelWatch {
    /// The binding's id, part of every delivery id so two bindings on one label start apart.
    pub binding: String,
    /// The repository listed.
    pub repo: RepoRef,
    /// The label, matched exactly.
    pub label: String,
    /// Read only items of this kind, when the binding's selector names one. Each item costs
    /// one request, and a binding on pull requests rules out every issue.
    pub kind: Option<SubjectKind>,
    /// When this watch first saw GitHub (RFC 3339, this host's clock). `None` on its first
    /// pass: every label then on an item was there before the binding, and starts nothing.
    pub seen_since: Option<String>,
}

/// One observed label add, with the identity that makes a second sight of it a replay.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LabelDelivery {
    /// `observe:label:<host>/<path>#<number>:<event id>:<binding>`. A persisted contract: a
    /// remove and re-add has a new event id and is a new delivery; the same add read on a
    /// later pass is a replay and starts once.
    pub delivery_id: String,
    /// sha256 of the event's JSON.
    pub content_digest: String,
    /// When GitHub says the label was added.
    pub occurred_at: String,
    /// The event.
    pub event: LabelEvent,
    /// The label was on the item when the watch first observed, or was added before that
    /// first sight: record the delivery, start nothing. the original reason for it is
    /// [`PREEXISTING_REASON`].
    pub preexisting: bool,
}

/// Why a preexisting label starts nothing, in the original words.
pub const PREEXISTING_REASON: &str = "label was on the item when the binding was first observed";

/// One read of a pass that failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LabelFailure {
    /// The item whose label event could not be read; `None` when the list itself failed.
    pub number: Option<u64>,
    /// GitHub's reason.
    pub reason: String,
}

/// What one pass over one watch found.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LabelPoll {
    /// The label adds, oldest listing first.
    pub deliveries: Vec<LabelDelivery>,
    /// The reads that failed.
    pub failures: Vec<LabelFailure>,
    /// A read failed with an outage or a rate limit and the pass stopped there: back off
    /// before the next one.
    pub temporary: bool,
}

/// GitHub's last answers naming when a label was added to an item, with the item's
/// `updatedAt` from the list each was read for. A later label add changes `updatedAt`, so an
/// unchanged value means the answer is unchanged and the item is not read again. Only this
/// process remembers, so its first pass reads every listed item.
#[derive(Debug, Clone, Default)]
pub struct LabelMemo {
    /// Keyed by repository, label, kind and number.
    answers: HashMap<String, (String, LabelAdd)>,
}

impl LabelMemo {
    /// An empty memo.
    pub fn new() -> Self {
        Self::default()
    }

    /// How many answers are remembered.
    pub fn len(&self) -> usize {
        self.answers.len()
    }

    /// Whether nothing is remembered.
    pub fn is_empty(&self) -> bool {
        self.answers.is_empty()
    }
}

fn millis(text: &str) -> Option<i128> {
    time::OffsetDateTime::parse(text, &time::format_description::well_known::Rfc3339)
        .ok()
        .map(|at| at.unix_timestamp_nanos() / 1_000_000)
}

/// The delivery one label add makes for one watch.
fn delivery(watch: &LabelWatch, subject: &SubjectRef, added: &LabelAdd) -> LabelDelivery {
    let event = LabelEvent {
        kind: "label.changed",
        action: "added",
        subject: subject.clone(),
        label: EventLabel {
            name: watch.label.clone(),
            id: None,
        },
        actor: added.actor.clone(),
    };
    let repo = &subject.item.repo;
    // The two clocks are GitHub's and this host's, so an add within their skew of the first
    // sight can fall on either side of it.
    let preexisting = match &watch.seen_since {
        None => true,
        Some(seen) => match (millis(&added.at), millis(seen)) {
            (Some(at), Some(seen)) => at < seen,
            // A time that cannot be read cannot show the add is new.
            _ => true,
        },
    };
    LabelDelivery {
        delivery_id: format!(
            "observe:label:{}/{}#{}:{}:{}",
            repo.host, repo.path, subject.item.number, added.id, watch.binding
        ),
        content_digest: sha256_hex(serde_json::to_string(&event).unwrap_or_default()),
        occurred_at: added.at.clone(),
        event,
        preexisting,
    }
}

/// One pass over one watch: the open issues and pull requests that carry the label, and for
/// each the `label.changed` event a webhook would have carried. Two forge operations serve
/// it, `workitem.list` and `workitem.label.added`, the same two the original observer calls.
pub async fn poll_labels(
    forge: &ForgeClient,
    watch: &LabelWatch,
    memo: &mut LabelMemo,
) -> LabelPoll {
    let mut poll = LabelPoll::default();
    let listed = match forge.workitem_list(&watch.repo, &watch.label).await {
        Ok(listed) => listed,
        Err(failure) => {
            poll.temporary = failure.kind().is_temporary();
            poll.failures.push(LabelFailure {
                number: None,
                reason: failure.error.message,
            });
            return poll;
        }
    };
    let prefix = format!(
        "{}/{}\n{}\n",
        watch.repo.host.to_lowercase(),
        watch.repo.path.to_lowercase(),
        watch.label
    );
    let key = |kind: SubjectKind, number: u64| format!("{prefix}{} {number}", kind.as_str());
    // An entry leaves when its item leaves the list or changes.
    memo.answers.retain(|entry, (updated_at, _)| {
        !entry.starts_with(&prefix)
            || listed.items.iter().any(|item| {
                key(item.kind, item.item.number) == *entry && item.updated_at == *updated_at
            })
    });
    for item in &listed.items {
        if watch.kind.is_some_and(|kind| kind != item.kind) {
            continue;
        }
        let subject = SubjectRef {
            kind: item.kind,
            item: item.item.clone(),
        };
        let entry = key(item.kind, item.item.number);
        let added = match memo.answers.get(&entry) {
            Some((_, added)) => added.clone(),
            None => match forge.workitem_label_added(&subject, &watch.label).await {
                // Without GitHub's event there is no identity for this add; never invent
                // one. Such an answer is not kept either: the event can become readable
                // after the label shows in the list, with no change to `updatedAt`.
                Ok(answer) => match answer.added {
                    Some(added) => {
                        memo.answers
                            .insert(entry, (item.updated_at.clone(), added.clone()));
                        added
                    }
                    None => {
                        poll.failures.push(LabelFailure {
                            number: Some(item.item.number),
                            reason: "the forge records no add".to_owned(),
                        });
                        continue;
                    }
                },
                Err(failure) => {
                    let temporary = failure.kind().is_temporary();
                    poll.failures.push(LabelFailure {
                        number: Some(item.item.number),
                        reason: failure.error.message,
                    });
                    if temporary {
                        // Reads pause after a temporary failure: the rest would fail alike.
                        poll.temporary = true;
                        return poll;
                    }
                    continue;
                }
            },
        };
        poll.deliveries.push(delivery(watch, &subject, &added));
    }
    poll
}

/// Where a comment poll resumes.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CommentCursor {
    /// The greatest comment id already seen. GitHub's ids grow with creation.
    pub after: Option<u64>,
    /// Ask GitHub only for comments changed since this time, so a long conversation is not
    /// re-read page by page. Kept a little behind the newest comment seen.
    pub since: Option<String>,
}

/// How far behind the newest comment `since` stays, so a comment GitHub timestamped slightly
/// out of id order is still listed.
const SINCE_MARGIN_SECONDS: i64 = 300;

fn behind(created_at: &str) -> Option<String> {
    let at =
        time::OffsetDateTime::parse(created_at, &time::format_description::well_known::Rfc3339)
            .ok()?
            .checked_sub(time::Duration::seconds(SINCE_MARGIN_SECONDS))?;
    at.to_offset(time::UtcOffset::UTC)
        .format(&time::format_description::well_known::Rfc3339)
        .ok()
}

/// The conversation comments of an issue or pull request written after `cursor`, oldest
/// first, each with its id, author, times and body, and the cursor for the next poll. What a
/// comment means (an operator's reply, the factory's own marker) is the caller's to decide.
pub async fn poll_comments(
    forge: &ForgeClient,
    item: &ItemRef,
    cursor: &CommentCursor,
) -> Result<(Vec<TimedComment>, CommentCursor), ForgeFailure> {
    let read = forge
        .comments_since(item, cursor.after, cursor.since.as_deref())
        .await?;
    let newest = read.comments.last();
    let next = CommentCursor {
        after: newest.map(|comment| comment.id).or(cursor.after),
        since: newest
            .and_then(|comment| behind(&comment.created_at))
            .or_else(|| cursor.since.clone()),
    };
    Ok((read.comments, next))
}

/// What a pull request's checks came to, or `None` while they have not settled: while a check
/// is pending, a required check of the base has not reported, or a CI run has not finished or
/// waits for approval to run. An unknown required set gives no evidence of settling, so
/// nothing settles. No checks at all is not settled either: right after a push none may be
/// registered yet. Follows `settledChecks` in the workflow contract.
pub fn settled_checks(checks: &ChecksState) -> Option<CheckState> {
    if checks.summary.counts.pending > 0 || checks.runs_pending {
        return None;
    }
    let required = checks.required.as_ref()?;
    if required.summary.counts.pending > 0 {
        return None;
    }
    match checks.summary.state {
        CheckState::None | CheckState::Pending => None,
        state => Some(state),
    }
}

/// A pull request as one poll saw it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PullRequestSnapshot {
    /// Identity, branches, head commit, state, merge facts and who merged it.
    pub status: PrStatus,
    /// The checks at the head commit; `None` once the pull request is merged or closed, when
    /// they no longer decide anything.
    pub checks: Option<ChecksState>,
}

impl PullRequestSnapshot {
    /// Open, merged or closed.
    pub fn state(&self) -> PrState {
        self.status.pr.state
    }

    /// The head commit.
    pub fn head(&self) -> Option<&str> {
        self.status.pr.head_revision.as_deref()
    }

    /// What the checks came to, or `None` while they have not settled or were not read.
    pub fn settled(&self) -> Option<CheckState> {
        self.checks.as_ref().and_then(settled_checks)
    }
}

/// A pull request's state, head commit and merge facts, and while it is open the checks at its
/// head.
pub async fn poll_pull_request(
    forge: &ForgeClient,
    item: &ItemRef,
) -> Result<PullRequestSnapshot, ForgeFailure> {
    let status = forge.pr_status(item).await?;
    let checks = match (status.pr.state, status.pr.head_revision.as_deref()) {
        // The checks are read at the head this poll saw, so the two facts belong together
        // even when the branch moves between the reads.
        (PrState::Open, Some(head)) => Some(forge.checks_state(item, Some(head)).await?),
        _ => None,
    };
    Ok(PullRequestSnapshot { status, checks })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::AccountType;

    fn watch(seen_since: Option<&str>) -> LabelWatch {
        LabelWatch {
            binding: "order-on-label".to_owned(),
            repo: RepoRef::new("github.com", "acme/widgets"),
            label: "foundry".to_owned(),
            kind: Some(SubjectKind::Issue),
            seen_since: seen_since.map(str::to_owned),
        }
    }

    fn added(at: &str) -> LabelAdd {
        LabelAdd {
            id: "9001".to_owned(),
            at: at.to_owned(),
            actor: Some(Actor {
                host: "github.com".to_owned(),
                id: "42".to_owned(),
                login: Some("Octocat".to_owned()),
                account_type: Some(AccountType::User),
            }),
        }
    }

    #[test]
    fn an_event_answers_the_fields_a_binding_reads() {
        let subject = SubjectRef::issue(RepoRef::new("github.com", "acme/widgets"), 7);
        let made = delivery(&watch(None), &subject, &added("2026-03-01T10:00:00Z"));
        let event = &made.event;
        assert_eq!(event.field("label.name"), Some(Value::from("foundry")));
        assert_eq!(
            event.field("label.actor.login"),
            Some(Value::from("Octocat"))
        );
        assert_eq!(event.field("label.actor.id"), Some(Value::from("42")));
        assert_eq!(event.field("subject.kind"), Some(Value::from("issue")));
        assert_eq!(event.field("subject.number"), Some(Value::from(7)));
        assert_eq!(
            event.field("repository.path"),
            Some(Value::from("acme/widgets"))
        );
        assert_eq!(
            event.field("event.kind"),
            Some(Value::from("label.changed"))
        );
        assert_eq!(event.field("label.id"), None);
        assert_eq!(event.field("pr.state"), None);
        assert_eq!(
            made.delivery_id,
            "observe:label:github.com/acme/widgets#7:9001:order-on-label"
        );
        assert_eq!(
            serde_json::to_string(event).unwrap_or_default(),
            r#"{"kind":"label.changed","action":"added","subject":{"kind":"issue","ref":{"repo":{"host":"github.com","path":"acme/widgets"},"number":7}},"label":{"name":"foundry","id":null},"actor":{"host":"github.com","id":"42","login":"Octocat","type":"user"}}"#
        );
        assert!(same_login("Octocat", "octocat"));
    }

    #[test]
    fn a_label_older_than_the_first_sight_starts_nothing() {
        let subject = SubjectRef::issue(RepoRef::new("github.com", "acme/widgets"), 7);
        let at = "2026-03-01T10:00:00Z";
        assert!(delivery(&watch(None), &subject, &added(at)).preexisting);
        assert!(delivery(&watch(Some("2026-03-01T10:00:01Z")), &subject, &added(at)).preexisting);
        assert!(!delivery(&watch(Some("2026-03-01T09:59:59Z")), &subject, &added(at)).preexisting);
        // The same instant is not before the first sight.
        assert!(
            !delivery(
                &watch(Some("2026-03-01T11:00:00+01:00")),
                &subject,
                &added(at)
            )
            .preexisting
        );
    }

    #[test]
    fn a_comment_cursor_stays_a_little_behind() {
        assert_eq!(
            behind("2026-03-01T10:00:00Z").as_deref(),
            Some("2026-03-01T09:55:00Z")
        );
        assert_eq!(behind("yesterday"), None);
    }
}
