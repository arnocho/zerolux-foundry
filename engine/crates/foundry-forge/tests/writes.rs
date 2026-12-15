//! The write operations against the fake GitHub, and how the client treats failures: writes
//! run once and are read back, reads are repeated on a temporary failure.

mod common;

use std::time::Duration;

use common::{REPO, bench, wire};
use foundry_forge::model::{CloseReason, MergeConditions, MergeMethod, ReviewComment};
use foundry_forge::testing::{FAKE_TOKEN, FileSeed, Injected};
use foundry_forge::{
    CredentialEnv, ForgeClient, ForgeRequest, ForgeTransport, GithubConfig, NewPullRequest, connect,
};
use serde_json::json;

fn client(config: GithubConfig) -> ForgeClient {
    ForgeClient::new(connect(ForgeTransport::Direct(config)).expect("the HTTP client builds"))
}

#[tokio::test]
async fn upserts_one_comment_per_marker() {
    let bench = bench().await;
    let number = bench.fake.issue(REPO, "octocat", "Order", "");
    let subject = bench.issue(number);
    let first = bench
        .forge
        .workitem_comment_upsert(&subject, "<!-- run-1 -->", "<!-- run-1 -->\nStarted.")
        .await
        .expect("the comment posts");
    assert!(first.changed);
    let same = bench
        .forge
        .workitem_comment_upsert(&subject, "<!-- run-1 -->", "<!-- run-1 -->\nStarted.")
        .await
        .expect("the replay answers");
    assert!(!same.changed, "the same body is already there");
    let edited = bench
        .forge
        .workitem_comment_upsert(&subject, "<!-- run-1 -->", "<!-- run-1 -->\nDone.")
        .await
        .expect("the edit posts");
    assert!(edited.changed);
    let other = bench
        .forge
        .workitem_comment_upsert(&subject, "<!-- run-2 -->", "<!-- run-2 -->\nStarted.")
        .await
        .expect("the comment posts");
    assert!(other.changed);
    let comments = bench.fake.comments_of(REPO, number);
    assert_eq!(comments.len(), 2, "one comment per marker");
    assert_eq!(comments[0]["body"], "<!-- run-1 -->\nDone.");
    // The marker is how the comment is found again, so a body without it is refused unsent.
    let unmarked = bench
        .forge
        .workitem_comment_upsert(&subject, "<!-- run-3 -->", "No marker.")
        .await
        .expect_err("the body lacks its marker");
    assert_eq!(unmarked.kind().as_str(), "invalid_request");

    // The engine's plain comment has no marker and is posted each time.
    bench
        .forge
        .comment_post(&bench.item(number), "A plain note.")
        .await
        .expect("the comment posts");
    assert_eq!(bench.fake.comments_of(REPO, number).len(), 3);
}

#[tokio::test]
async fn changes_labels_and_assignees_once() {
    let bench = bench().await;
    let number = bench.fake.issue(REPO, "octocat", "Order", "");
    let subject = bench.issue(number);
    bench.fake.label(REPO, "in-progress");
    assert!(
        bench
            .forge
            .workitem_label_add(&subject, "in-progress")
            .await
            .expect("the label is added")
            .changed
    );
    assert!(
        !bench
            .forge
            .workitem_label_add(&subject, "in-progress")
            .await
            .expect("the replay answers")
            .changed
    );
    assert_eq!(bench.fake.labels_of(REPO, number), vec!["in-progress"]);
    assert!(
        bench
            .forge
            .workitem_label_remove(&subject, "in-progress")
            .await
            .expect("the label is removed")
            .changed
    );
    assert!(
        !bench
            .forge
            .workitem_label_remove(&subject, "in-progress")
            .await
            .expect("the replay answers")
            .changed
    );
    assert!(bench.fake.labels_of(REPO, number).is_empty());

    bench.fake.assignable(REPO, "builder");
    let item = bench.item(number);
    assert!(
        bench
            .forge
            .workitem_assignee_add(&item, "builder")
            .await
            .expect("the login is assigned")
            .changed
    );
    assert!(
        !bench
            .forge
            .workitem_assignee_add(&item, "builder")
            .await
            .expect("the replay answers")
            .changed
    );
    let refused = bench
        .forge
        .workitem_assignee_add(&item, "stranger")
        .await
        .expect_err("GitHub cannot assign it");
    assert_eq!(wire(&refused.mutation)["outcome"], "refused");
    let assignees = bench
        .fake
        .issue_json(REPO, number)
        .expect("the issue exists")["assignees"]
        .clone();
    assert_eq!(assignees.as_array().map(Vec::len), Some(1));
}

#[tokio::test]
async fn creates_an_issue_once_per_marker_and_closes_it() {
    let bench = bench().await;
    let created = bench
        .forge
        .workitem_create(
            &bench.repo,
            "Follow-up",
            "<!-- followup-1 -->\nLater.",
            "<!-- followup-1 -->",
        )
        .await
        .expect("the issue opens");
    assert!(created.changed);
    let number = wire(&created)["workitem"]["ref"]["number"]
        .as_u64()
        .expect("the answer names the issue");
    let again = bench
        .forge
        .workitem_create(
            &bench.repo,
            "Follow-up",
            "<!-- followup-1 -->\nLater.",
            "<!-- followup-1 -->",
        )
        .await
        .expect("the replay answers");
    assert!(!again.changed, "the marker finds the issue already opened");
    assert_eq!(wire(&again)["workitem"]["ref"]["number"], number);
    assert_eq!(
        bench.fake.count("POST", &format!("/repos/{REPO}/issues?")),
        1
    );

    let closed = bench
        .forge
        .workitem_close(&bench.item(number), CloseReason::NotPlanned)
        .await
        .expect("the issue closes");
    assert!(closed.changed);
    let issue = bench
        .fake
        .issue_json(REPO, number)
        .expect("the issue exists");
    assert_eq!(issue["state"], "closed");
    assert_eq!(issue["state_reason"], "not_planned");
    assert!(
        !bench
            .forge
            .workitem_close(&bench.item(number), CloseReason::NotPlanned)
            .await
            .expect("the replay answers")
            .changed
    );
}

#[tokio::test]
async fn opens_readies_and_merges_a_pull_request() {
    let bench = bench().await;
    let head = bench.fake.branch(REPO, "feature");
    let request = || NewPullRequest {
        repo: bench.repo.clone(),
        head_repo: bench.repo.clone(),
        head: "feature".to_owned(),
        head_revision: head.clone(),
        base: "main".to_owned(),
        title: "Add a widget".to_owned(),
        body: "Closes #1".to_owned(),
        draft: true,
    };
    let opened = bench
        .forge
        .pr_create(request())
        .await
        .expect("the pull request opens");
    assert!(opened.changed);
    let number = wire(&opened)["pr"]["number"]
        .as_u64()
        .expect("the answer names the pull request");
    assert_eq!(wire(&opened)["pr"]["is_draft"], true);
    // GitHub refuses a second pull request for the same head, and the client says so: the
    // caller reads the existing one with `pr.view` by head.
    let again = bench
        .forge
        .pr_create(request())
        .await
        .expect_err("the head already has its pull request");
    assert_eq!(again.kind().as_str(), "conflict");
    assert_eq!(wire(&again.mutation)["outcome"], "refused");

    let item = bench.item(number);
    assert!(
        bench
            .forge
            .pr_ready(&item)
            .await
            .expect("the draft is readied")
            .changed
    );
    assert_eq!(
        bench
            .fake
            .pull_json(REPO, number)
            .expect("the pull request exists")["draft"],
        false
    );
    assert!(
        !bench
            .forge
            .pr_ready(&item)
            .await
            .expect("the replay answers")
            .changed
    );

    // A merge is conditioned on the head the caller approved.
    let stale = MergeConditions {
        head: Some("0".repeat(40)),
        ..MergeConditions::default()
    };
    let refused = bench
        .forge
        .pr_merge(&item, MergeMethod::Squash, stale)
        .await
        .expect_err("the head moved");
    assert_eq!(wire(&refused.mutation)["outcome"], "refused");
    assert_eq!(
        bench.fake.count("PUT", "/merge"),
        0,
        "a refused merge is never sent"
    );

    let approved = MergeConditions {
        head: Some(head.clone()),
        ..MergeConditions::default()
    };
    let merged = bench
        .forge
        .pr_merge(&item, MergeMethod::Squash, approved)
        .await
        .expect("the pull request merges");
    assert!(merged.changed);
    let seen = wire(&merged);
    let pull = bench
        .fake
        .pull_json(REPO, number)
        .expect("the pull request exists");
    assert_eq!(pull["merged"], true);
    assert_eq!(seen["pr"]["state"], "merged");
    assert_eq!(seen["landed"]["commit"], pull["merge_commit_sha"]);
    assert_eq!(seen["merged_at"], pull["merged_at"]);
    assert_eq!(bench.fake.count("PUT", "/merge"), 1);

    // Another pull request, closed without merging.
    let other = bench
        .fake
        .pull(REPO, "octocat", "abandoned", "Never mind", "");
    assert!(
        bench
            .forge
            .pr_close(&bench.item(other))
            .await
            .expect("the pull request closes")
            .changed
    );
    assert_eq!(
        bench
            .fake
            .pull_json(REPO, other)
            .expect("the pull request exists")["state"],
        "closed"
    );
}

#[tokio::test]
async fn submits_a_review_once_per_key() {
    let bench = bench().await;
    let number = bench
        .fake
        .pull(REPO, "octocat", "feature", "Add a widget", "");
    let head = bench.fake.head_of(REPO, number);
    bench.fake.set_files(
        REPO,
        number,
        &[FileSeed::modified(
            "src/lib.rs",
            "@@ -1,2 +1,3 @@\n a\n+b\n c",
        )],
    );
    let comments = || {
        vec![
            ReviewComment {
                path: "src/lib.rs".to_owned(),
                line: 2,
                body: "Name this.".to_owned(),
            },
            ReviewComment {
                path: "src/lib.rs".to_owned(),
                line: 40,
                body: "Far from the change.".to_owned(),
            },
        ]
    };
    let item = bench.item(number);
    let submitted = bench
        .forge
        .pr_review_submit(&item, &head, "review-1", "Two findings.", comments())
        .await
        .expect("the review posts");
    assert!(submitted.changed);
    let posted = bench
        .fake
        .requests()
        .into_iter()
        .find(|request| request.method == "POST" && request.path.ends_with("/reviews"))
        .expect("one review was posted");
    let body = posted.body.expect("the review has a body");
    assert_eq!(body["event"], "COMMENT");
    assert_eq!(body["commit_id"], head);
    assert_eq!(
        body["comments"],
        json!([{ "path": "src/lib.rs", "line": 2, "side": "RIGHT", "body": "Name this." }])
    );
    let text = body["body"].as_str().expect("the review has a summary");
    assert!(text.starts_with("<!-- foundry-review-key: review-1 -->\nTwo findings."));
    assert!(
        text.contains("### Findings not on a changed line")
            && text.contains("**`src/lib.rs`, line 40**")
    );

    let again = bench
        .forge
        .pr_review_submit(&item, &head, "review-1", "Two findings.", comments())
        .await
        .expect("the replay answers");
    assert!(!again.changed, "the key finds the review already posted");
    assert_eq!(bench.fake.count("POST", "/reviews"), 1);
}

#[tokio::test]
async fn stores_an_attachment_on_its_own_branch() {
    let bench = bench().await;
    let stored = bench
        .forge
        .attachment_put(&bench.repo, "image/png", "aGVsbG8=")
        .await
        .expect("the image is stored");
    assert!(stored.changed);
    let url = wire(&stored)["attachment"]["url"]
        .as_str()
        .expect("the answer links the image")
        .to_owned();
    assert!(
        url.contains(REPO) && url.ends_with(".png?raw=true"),
        "{url}"
    );
    assert!(
        bench
            .fake
            .branch_head(REPO, "foundry-attachments")
            .is_some()
    );
    let again = bench
        .forge
        .attachment_put(&bench.repo, "image/png", "aGVsbG8=")
        .await
        .expect("the replay answers");
    assert!(!again.changed, "the same content is already stored");
    assert_eq!(wire(&again)["attachment"]["url"], url);
    assert_eq!(bench.fake.count("POST", "/git/blobs"), 1);
}

#[tokio::test]
async fn repeats_a_read_on_a_temporary_failure_and_never_a_write() {
    let bench = bench().await;
    let number = bench.fake.issue(REPO, "octocat", "Order", "");
    let path = format!("/issues/{number}");
    let view = || ForgeRequest::WorkItemView {
        item: bench.item(number),
    };

    bench
        .fake
        .inject(Injected::status("GET", &path, 503).times(2));
    let answer = bench.forge.call(view()).await;
    assert!(answer.is_ok());
    assert_eq!(answer.retries, 2);

    // A rate limit that outlasts the repeats is the answer, and says how often it was tried.
    bench.fake.inject(
        Injected::status("GET", &path, 403)
            .header("x-ratelimit-remaining", "0")
            .times(4),
    );
    let limited = bench
        .forge
        .workitem_view(&bench.item(number))
        .await
        .expect_err("the limit holds");
    assert_eq!(limited.kind().as_str(), "rate_limited");
    assert_eq!(
        limited.error.message,
        format!(
            "GitHub API request failed with HTTP 403 (workitem.view on github.com/{REPO}#{number}, retried 3 times)"
        )
    );

    // A refusal is definitive: one request.
    bench.fake.clear_requests();
    bench.fake.inject(Injected::status("GET", &path, 403));
    let refused = bench
        .forge
        .workitem_view(&bench.item(number))
        .await
        .expect_err("GitHub refuses");
    assert_eq!(refused.kind().as_str(), "authorization");
    assert_eq!(bench.fake.count("GET", &path), 1);

    // A write whose answer is lost is not sent again.
    bench.fake.clear_requests();
    bench
        .fake
        .inject(Injected::status("POST", "/comments", 502).after_effect());
    let _ = bench.forge.comment_post(&bench.item(number), "Once.").await;
    assert_eq!(bench.fake.count("POST", "/comments"), 1);
    assert_eq!(bench.fake.comments_of(REPO, number).len(), 1);
}

#[tokio::test]
async fn gives_up_on_an_attempt_that_does_not_answer() {
    let bench = bench().await;
    let number = bench.fake.issue(REPO, "octocat", "Order", "");
    let forge = client(
        bench
            .fake
            .config()
            .with_attempt_timeout(Duration::from_millis(80)),
    );
    bench.fake.inject(
        Injected::delay(
            "GET",
            &format!("/issues/{number}"),
            Duration::from_millis(600),
        )
        .times(4),
    );
    let late = forge
        .workitem_view(&bench.item(number))
        .await
        .expect_err("the attempt times out");
    assert_eq!(late.kind().as_str(), "timeout");
    assert!(
        late.error.message.starts_with("forge plugin timed out"),
        "{}",
        late.error.message
    );
}

#[tokio::test]
async fn reads_the_token_from_the_environment_in_order_and_never_shows_it() {
    let bench = bench().await;
    let number = bench.fake.issue(REPO, "octocat", "Order", "");

    // GH_TOKEN wins over GITHUB_TOKEN; GITHUB_TOKEN alone is used.
    let both = CredentialEnv::from_lookup(|name| match name {
        "GH_TOKEN" => Some(FAKE_TOKEN.to_owned()),
        "GITHUB_TOKEN" => Some("another-token".to_owned()),
        _ => None,
    });
    assert_eq!(both.source(), Some("GH_TOKEN"));
    let second =
        CredentialEnv::from_lookup(|name| (name == "GITHUB_TOKEN").then(|| FAKE_TOKEN.to_owned()));
    assert_eq!(second.source(), Some("GITHUB_TOKEN"));
    let config = GithubConfig::new(second).with_api_base(bench.fake.url());
    assert!(
        !format!("{config:?}").contains(FAKE_TOKEN),
        "a configuration never prints its token"
    );
    let answer = client(config)
        .call(ForgeRequest::WorkItemView {
            item: bench.item(number),
        })
        .await;
    assert!(answer.is_ok());
    assert_eq!(answer.credential_source.as_deref(), Some("GITHUB_TOKEN"));
    assert!(
        bench
            .fake
            .requests()
            .iter()
            .all(|request| request.authorized)
    );

    // No token: the operation is refused before any request.
    bench.fake.clear_requests();
    let none = client(GithubConfig::new(CredentialEnv::none()).with_api_base(bench.fake.url()));
    let refused = none
        .workitem_view(&bench.item(number))
        .await
        .expect_err("no credential");
    assert_eq!(refused.kind().as_str(), "no_credential");
    assert!(
        refused
            .error
            .message
            .contains("GH_TOKEN or GITHUB_TOKEN is not set"),
        "{}",
        refused.error.message
    );
    assert!(bench.fake.requests().is_empty());

    // A token GitHub refuses is not echoed in the failure.
    let wrong = client(
        GithubConfig::new(CredentialEnv::with("GH_TOKEN", "a-wrong-token"))
            .with_api_base(bench.fake.url()),
    );
    let refused = wrong
        .workitem_view(&bench.item(number))
        .await
        .expect_err("a bad credential");
    assert_eq!(refused.kind().as_str(), "authorization");
    assert!(!format!("{refused:?}").contains("a-wrong-token"));
}
#[tokio::test]
async fn refuses_foreign_markers_before_editing_or_adopting() {
    let b = bench().await;
    b.fake.set_viewer("owner");
    let mark = "<!-- fixture -->";
    let n = b.fake.issue(REPO, "guest", "foreign", mark);
    b.fake.comment(REPO, n, "guest", mark);
    assert_eq!(
        b.forge
            .workitem_comment_upsert(&b.issue(n), mark, "<!-- fixture -->\nUpdate")
            .await
            .unwrap_err()
            .kind()
            .as_str(),
        "conflict"
    );
    assert_eq!(
        b.forge
            .workitem_create(&b.repo, "new", "<!-- fixture -->\nAnother", mark)
            .await
            .unwrap_err()
            .kind()
            .as_str(),
        "conflict"
    );
    assert!(b.fake.requests().iter().all(|r| r.method == "GET"));
}
