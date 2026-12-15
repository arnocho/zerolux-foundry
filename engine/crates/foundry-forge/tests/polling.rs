//! Polling without webhooks: label events, new comments since a cursor, pull-request state.

mod common;

use common::{REPO, bench};
use foundry_forge::SubjectKind;
use foundry_forge::model::PrState;
use foundry_forge::poll::{
    CommentCursor, LabelMemo, LabelWatch, poll_comments, poll_labels, poll_pull_request,
};
use foundry_forge::testing::Injected;
use serde_json::json;

#[tokio::test]
async fn turns_a_label_into_one_event_with_who_added_it() {
    let bench = bench().await;
    let issue = bench.fake.issue(REPO, "octocat", "Order", "");
    let pull = bench.fake.pull(REPO, "octocat", "feature", "Change", "");
    bench.fake.add_label(REPO, issue, "foundry", "maintainer");
    bench.fake.add_label(REPO, pull, "foundry", "maintainer");
    let watch = |kind, seen_since: Option<&str>| LabelWatch {
        binding: "start".to_owned(),
        repo: bench.repo.clone(),
        label: "foundry".to_owned(),
        kind,
        seen_since: seen_since.map(str::to_owned),
    };

    // The first observation of a binding finds labels that were already there.
    let mut memo = LabelMemo::new();
    let first = poll_labels(
        &bench.forge,
        &watch(Some(SubjectKind::Issue), None),
        &mut memo,
    )
    .await;
    assert!(first.failures.is_empty() && !first.temporary);
    assert_eq!(
        first.deliveries.len(),
        1,
        "the binding listens to issues only"
    );
    assert!(first.deliveries[0].preexisting);

    // Observed since before the add, the label is an event.
    let poll = poll_labels(
        &bench.forge,
        &watch(None, Some("2020-01-01T00:00:00Z")),
        &mut memo,
    )
    .await;
    assert_eq!(poll.deliveries.len(), 2);
    let delivery = poll
        .deliveries
        .iter()
        .find(|delivery| delivery.event.subject.item.number == issue)
        .expect("the issue is delivered");
    assert!(!delivery.preexisting);
    assert!(
        delivery
            .delivery_id
            .starts_with(&format!("observe:label:github.com/{REPO}#{issue}:")),
        "{}",
        delivery.delivery_id
    );
    assert!(delivery.delivery_id.ends_with(":start"));
    assert_eq!(delivery.content_digest.len(), 64);
    let event = &delivery.event;
    assert_eq!(event.field("event.kind"), Some(json!("label.changed")));
    assert_eq!(event.field("label.name"), Some(json!("foundry")));
    assert_eq!(event.field("label.actor.login"), Some(json!("maintainer")));
    assert_eq!(event.field("subject.kind"), Some(json!("issue")));
    assert_eq!(event.field("subject.number"), Some(json!(issue)));
    assert_eq!(event.field("repository.path"), Some(json!(REPO)));

    // An item that did not change is not read again; the same delivery id comes back, so
    // the consumer can drop the repeat.
    let events = bench.fake.count("GET", "/events");
    let again = poll_labels(
        &bench.forge,
        &watch(None, Some("2020-01-01T00:00:00Z")),
        &mut memo,
    )
    .await;
    assert_eq!(bench.fake.count("GET", "/events"), events);
    let ids = |poll: &foundry_forge::poll::LabelPoll| -> Vec<String> {
        poll.deliveries
            .iter()
            .map(|delivery| delivery.delivery_id.clone())
            .collect()
    };
    assert_eq!(ids(&again), ids(&poll));

    // GitHub out for a moment: nothing is delivered and the poll says to pause.
    bench
        .fake
        .inject(Injected::status("GET", "/issues?", 503).times(4));
    let out = poll_labels(&bench.forge, &watch(None, None), &mut memo).await;
    assert!(out.temporary && out.deliveries.is_empty());
}

#[tokio::test]
async fn reads_only_the_comments_written_since_the_cursor() {
    let bench = bench().await;
    let number = bench.fake.issue(REPO, "octocat", "Order", "");
    let item = bench.item(number);
    let first = bench.fake.comment(REPO, number, "operator", "Go ahead.");
    let second = bench.fake.comment(REPO, number, "foundry-bot", "Started.");
    let start = CommentCursor {
        after: None,
        since: None,
    };
    let (comments, cursor) = poll_comments(&bench.forge, &item, &start)
        .await
        .expect("comments read");
    assert_eq!(
        comments
            .iter()
            .map(|comment| comment.id)
            .collect::<Vec<_>>(),
        vec![first, second]
    );
    assert_eq!(
        comments[0]
            .author
            .as_ref()
            .and_then(|actor| actor.login.as_deref()),
        Some("operator")
    );
    assert_eq!(comments[0].body, "Go ahead.");
    assert_eq!(cursor.after, Some(second));

    let (none, same) = poll_comments(&bench.forge, &item, &cursor)
        .await
        .expect("comments read");
    assert!(none.is_empty());
    assert_eq!(same.after, Some(second));
    let third = bench
        .fake
        .comment(REPO, number, "operator", "One more thing.");
    let (new, cursor) = poll_comments(&bench.forge, &item, &cursor)
        .await
        .expect("comments read");
    assert_eq!(
        new.iter().map(|comment| comment.id).collect::<Vec<_>>(),
        vec![third]
    );
    assert_eq!(cursor.after, Some(third));
    assert!(
        bench
            .fake
            .requests()
            .iter()
            .any(|request| request.query.contains("since=")),
        "later polls ask GitHub for recent comments only"
    );
}

#[tokio::test]
async fn follows_a_pull_request_from_open_to_merged() {
    let bench = bench().await;
    let number = bench.fake.pull(REPO, "octocat", "feature", "Change", "");
    let head = bench.fake.head_of(REPO, number);
    bench
        .fake
        .check_run(REPO, &head, "build", "in_progress", None, "ci", 1);
    let item = bench.item(number);

    let open = poll_pull_request(&bench.forge, &item)
        .await
        .expect("the pull request reads");
    assert_eq!(open.state(), PrState::Open);
    assert_eq!(open.head(), Some(head.as_str()));
    assert!(
        open.checks.is_some(),
        "an open pull request comes with its checks"
    );
    assert_eq!(open.settled(), None, "a check is still running");

    let commit = bench
        .fake
        .merge_by_hand(REPO, number, "operator")
        .expect("the fake merges");
    let merged = poll_pull_request(&bench.forge, &item)
        .await
        .expect("the pull request reads");
    assert_eq!(merged.state(), PrState::Merged);
    assert_eq!(merged.status.merge_commit.as_deref(), Some(commit.as_str()));
    assert_eq!(
        merged
            .status
            .merged_by
            .as_ref()
            .and_then(|actor| actor.login.as_deref()),
        Some("operator")
    );
    assert!(merged.status.timestamps.merged_at.is_some());
    assert!(merged.checks.is_none(), "checks are read while it is open");

    let other = bench
        .fake
        .pull(REPO, "octocat", "abandoned", "Never mind", "");
    bench.fake.close_by_hand(REPO, other);
    let closed = poll_pull_request(&bench.forge, &bench.item(other))
        .await
        .expect("the pull request reads");
    assert_eq!(closed.state(), PrState::Closed);
}
