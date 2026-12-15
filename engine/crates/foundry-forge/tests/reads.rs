//! The read operations against the fake GitHub: what they ask and what they answer.

mod common;

use common::{REPO, bench, wire};
use foundry_forge::ErrorKind;
use foundry_forge::model::{
    CheckState, CheckUnit, CheckUnitKind, CommitSelector, HeadState, ItemState, Mergeable,
    PrSelector, PrState, Resolution, SearchState, SubjectKind,
};
use foundry_forge::testing::FileSeed;
use serde_json::json;

#[tokio::test]
async fn resolve_reads_a_remote_without_a_token_or_a_request() {
    let bench = bench().await;
    for remote in [
        "git@github.com:acme/widgets.git",
        "https://github.com/acme/widgets",
        "ssh://git@github.com/acme/widgets.git",
    ] {
        let resolved = bench
            .forge
            .resolve(remote)
            .await
            .expect("a github remote resolves");
        assert_eq!(
            resolved.repo().map(|repo| repo.path.as_str()),
            Some(REPO),
            "{remote}"
        );
    }
    let none = bench
        .forge
        .resolve("https://gitlab.example/acme/widgets.git")
        .await
        .expect("another forge resolves to none");
    assert_eq!(none, Resolution::none());
    assert_eq!(wire(&none), json!({ "kind": "none", "forge": "none" }));
    let subject = bench
        .forge
        .resolve_url("https://github.com/acme/widgets/pull/7")
        .await
        .expect("a pull request URL resolves");
    assert_eq!(
        wire(&subject),
        json!({
            "kind": "resolved",
            "forge": "github",
            "repo": { "host": "github.com", "path": "acme/widgets" },
            "plugin": { "name": "github", "version": "1" },
            "subject": { "kind": "pr", "number": 7 },
        })
    );
    assert!(
        bench.fake.requests().is_empty(),
        "resolve reads nothing from GitHub"
    );
}

#[tokio::test]
async fn views_an_issue_with_its_labels_and_author() {
    let bench = bench().await;
    let number = bench
        .fake
        .issue(REPO, "octocat", "Crash on start", "It crashes.");
    bench.fake.add_label(REPO, number, "factory", "maintainer");
    let view = bench
        .forge
        .workitem_view(&bench.item(number))
        .await
        .expect("the issue reads");
    let seen = wire(&view);
    assert_eq!(
        seen["ref"],
        json!({ "repo": { "host": "github.com", "path": REPO }, "number": number })
    );
    assert_eq!(seen["kind"], "issue");
    assert_eq!(
        seen["url"],
        format!("https://github.com/{REPO}/issues/{number}")
    );
    assert_eq!(seen["state"], "open");
    assert_eq!(seen["title"], "Crash on start");
    assert_eq!(seen["body"], "It crashes.");
    assert_eq!(seen["labels"], json!(["factory"]));
    assert_eq!(seen["author"]["login"], "octocat");
    assert_eq!(seen["author"]["type"], "user");
    assert_eq!(seen["author"]["host"], "github.com");

    let missing = bench
        .forge
        .workitem_view(&bench.item(99))
        .await
        .expect_err("no such issue");
    assert_eq!(missing.kind(), ErrorKind::NotFound);
    assert_eq!(missing.error.status, Some(404));
    assert_eq!(
        missing.error.message,
        format!("GitHub API request failed with HTTP 404 (workitem.view on github.com/{REPO}#99)")
    );
}

#[tokio::test]
async fn lists_labelled_items_and_reads_who_labelled_them() {
    let bench = bench().await;
    let issue = bench.fake.issue(REPO, "octocat", "Order one", "");
    let pull = bench.fake.pull(REPO, "octocat", "feature", "Change", "");
    let other = bench.fake.issue(REPO, "octocat", "Not ordered", "");
    bench.fake.add_label(REPO, issue, "factory", "Maintainer");
    bench.fake.add_label(REPO, pull, "factory", "maintainer");
    bench.fake.add_label(REPO, other, "question", "maintainer");

    let listed = bench
        .forge
        .workitem_list(&bench.repo, "factory")
        .await
        .expect("the list reads");
    let mut kinds: Vec<(u64, SubjectKind)> = listed
        .items
        .iter()
        .map(|item| (item.item.number, item.kind))
        .collect();
    kinds.sort_by_key(|(number, _)| *number);
    assert_eq!(
        kinds,
        vec![(issue, SubjectKind::Issue), (pull, SubjectKind::Pr)]
    );
    assert!(
        listed
            .items
            .iter()
            .all(|item| item.state == ItemState::Open && !item.updated_at.is_empty())
    );

    let added = bench
        .forge
        .workitem_label_added(&bench.issue(issue), "factory")
        .await
        .expect("the label event reads");
    let first = added.added.expect("GitHub records the add");
    assert_eq!(
        first
            .actor
            .as_ref()
            .and_then(|actor| actor.login.as_deref()),
        Some("Maintainer")
    );

    // A remove and re-add is a new event with a new id; the latest add is the answer.
    bench
        .fake
        .remove_label(REPO, issue, "factory", "maintainer");
    bench.fake.add_label(REPO, issue, "factory", "someone-else");
    let again = bench
        .forge
        .workitem_label_added(&bench.issue(issue), "factory")
        .await
        .expect("the label event reads")
        .added
        .expect("GitHub records the second add");
    assert_ne!(again.id, first.id);
    assert_eq!(
        again.actor.and_then(|actor| actor.login).as_deref(),
        Some("someone-else")
    );

    // A label GitHub has no event for is not invented.
    bench.fake.forget_events(REPO, pull);
    let unknown = bench
        .forge
        .workitem_label_added(&bench.pr(pull), "factory")
        .await
        .expect("the label event reads");
    assert_eq!(unknown.added, None);

    let refused = bench
        .forge
        .workitem_list(&bench.repo, "a,b")
        .await
        .expect_err("a comma is refused");
    assert_eq!(refused.kind(), ErrorKind::InvalidRequest);
}

#[tokio::test]
async fn reads_every_page_of_a_long_conversation() {
    let bench = bench().await;
    let number = bench.fake.issue(REPO, "octocat", "Long talk", "");
    for index in 0..150 {
        bench
            .fake
            .comment(REPO, number, "octocat", &format!("comment {index}"));
    }
    let read = bench
        .forge
        .workitem_comments(&bench.issue(number))
        .await
        .expect("comments read");
    assert_eq!(read.comments.len(), 150);
    assert_eq!(read.comments[0].body, "comment 0");
    assert_eq!(read.comments[149].body, "comment 149");
    assert_eq!(
        read.comments[0]
            .author
            .as_ref()
            .and_then(|actor| actor.login.as_deref()),
        Some("octocat")
    );
    assert_eq!(bench.fake.count("GET", "/comments?per_page=100&page=1"), 1);
    assert_eq!(bench.fake.count("GET", "/comments?per_page=100&page=2"), 1);
    assert_eq!(
        bench.fake.count("GET", "/comments?per_page=100&page=3"),
        0,
        "a short page is the last"
    );

    // One endpoint serves issues and pull requests, so the kind is proved first.
    let wrong = bench
        .forge
        .workitem_comments(&bench.pr(number))
        .await
        .expect_err("it is an issue");
    assert_eq!(wrong.kind(), ErrorKind::InvalidRequest);
    assert!(wrong.error.message.starts_with(&format!(
        "GitHub item {number} is an issue, not a pull request"
    )));
}

#[tokio::test]
async fn searches_issues_and_pull_requests_by_text() {
    let bench = bench().await;
    let crash = bench.fake.issue(REPO, "octocat", "Crash on start", "trace");
    let closed = bench.fake.issue(REPO, "octocat", "Crash on exit", "trace");
    bench.fake.close_by_hand(REPO, closed);
    let pull = bench.fake.pull(REPO, "octocat", "fix", "Fix the crash", "");
    bench.fake.issue(REPO, "octocat", "Typo", "");

    let open = bench
        .forge
        .workitem_search(&bench.repo, "crash", None, None, None)
        .await
        .expect("the search answers");
    let mut numbers: Vec<u64> = open.items.iter().map(|item| item.item.number).collect();
    numbers.sort();
    assert_eq!(numbers, vec![crash, pull]);
    assert!(!open.truncated);
    assert_eq!(open.text, "crash");
    // The most recently changed comes first.
    assert_eq!(open.items[0].item.number, pull);

    let issues = bench
        .forge
        .workitem_search(
            &bench.repo,
            "crash",
            Some(SubjectKind::Issue),
            Some(SearchState::Any),
            None,
        )
        .await
        .expect("the search answers");
    let mut numbers: Vec<u64> = issues.items.iter().map(|item| item.item.number).collect();
    numbers.sort();
    assert_eq!(numbers, vec![crash, closed]);

    let limited = bench
        .forge
        .workitem_search(&bench.repo, "crash", None, Some(SearchState::Any), Some(1))
        .await
        .expect("the search answers");
    assert_eq!(limited.items.len(), 1);
    assert!(limited.truncated, "more matched than were returned");

    let long = "word ".repeat(80);
    let refused = bench
        .forge
        .workitem_search(&bench.repo, long.trim(), None, None, None)
        .await
        .expect_err("GitHub refuses a long query");
    assert_eq!(refused.kind(), ErrorKind::InvalidRequest);
    assert!(
        refused
            .error
            .message
            .starts_with("GitHub search accepts 256 characters; this search is ")
    );
}

#[tokio::test]
async fn views_a_pull_request_by_number_and_by_head() {
    let bench = bench().await;
    let number = bench
        .fake
        .pull(REPO, "octocat", "feature", "Add a widget", "Closes #1");
    let head = bench.fake.head_of(REPO, number);

    let by_number = bench
        .forge
        .pr_view(PrSelector::Number {
            item: bench.item(number),
        })
        .await
        .expect("the pull request reads")
        .expect("a pull request by number is never null");
    let seen = wire(&by_number);
    assert_eq!(seen["pr"]["schemaVersion"], 1);
    assert_eq!(seen["pr"]["number"], number);
    assert_eq!(seen["pr"]["head"], "feature");
    assert_eq!(seen["pr"]["base"], "main");
    assert_eq!(seen["pr"]["state"], "open");
    assert_eq!(seen["pr"]["is_draft"], false);
    assert_eq!(seen["pr"]["head_revision"], head);
    assert_eq!(
        seen["pr"]["head_repo"],
        json!({ "host": "github.com", "path": REPO })
    );
    assert_eq!(seen["title"], "Add a widget");
    assert_eq!(seen["body"], "Closes #1");
    assert_eq!(seen["merge_commit"], json!(null));
    assert_eq!(seen["timestamps"]["merged_at"], json!(null));

    let by_head = |head: &str, state: Option<HeadState>| PrSelector::Head {
        repo: bench.repo.clone(),
        head_repo: bench.repo.clone(),
        head: head.to_owned(),
        base: None,
        state,
    };
    let found = bench
        .forge
        .pr_view(by_head("feature", None))
        .await
        .expect("the head reads");
    assert_eq!(found.map(|view| view.pr.number), Some(number));
    let none = bench
        .forge
        .pr_view(by_head("no-such-branch", None))
        .await
        .expect("the head reads");
    assert_eq!(
        none, None,
        "a head with no pull request is null, not an error"
    );
    assert!(
        bench
            .fake
            .requests()
            .iter()
            .any(|request| request.query.contains("head=acme%3Afeature")),
        "the head is qualified by its owner"
    );

    // Closed: an open-only read finds nothing, a read in any state finds it.
    bench.fake.close_by_hand(REPO, number);
    let open_only = bench
        .forge
        .pr_view(by_head("feature", None))
        .await
        .expect("the head reads");
    assert_eq!(open_only, None);
    let any = bench
        .forge
        .pr_view(by_head("feature", Some(HeadState::Any)))
        .await
        .expect("the head reads")
        .expect("the closed pull request is found");
    assert_eq!(any.pr.state, PrState::Closed);
}

#[tokio::test]
async fn reads_reviews_threads_files_and_merge_state() {
    let bench = bench().await;
    let number = bench
        .fake
        .pull(REPO, "octocat", "feature", "Add a widget", "");
    let head = bench.fake.head_of(REPO, number);
    let item = bench.item(number);

    let review = bench.fake.review(
        REPO,
        number,
        "reviewer",
        &head,
        "CHANGES_REQUESTED",
        "Please fix.",
    );
    bench
        .fake
        .review(REPO, number, "reviewer", &head, "PENDING", "draft");
    let root = bench.fake.review_comment(
        REPO,
        number,
        Some(review),
        "reviewer",
        "src/lib.rs",
        3,
        "Why?",
        None,
    );
    bench.fake.review_comment(
        REPO,
        number,
        Some(review),
        "octocat",
        "src/lib.rs",
        3,
        "Because.",
        Some(root),
    );
    let reviews = bench.forge.pr_reviews(&item).await.expect("reviews read");
    let seen = wire(&reviews);
    let items = seen["items"].as_array().expect("items is a list");
    assert_eq!(items.len(), 2, "a pending review and a reply are left out");
    assert_eq!(items[0]["kind"], "review");
    assert_eq!(items[0]["state"], "CHANGES_REQUESTED");
    assert_eq!(items[0]["commit"], head);
    assert_eq!(items[0]["body"], "Please fix.");
    assert_eq!(items[1]["kind"], "review_comment");
    assert_eq!(items[1]["body"], "Why?");

    let thread = bench.fake.thread(
        REPO,
        number,
        "src/lib.rs",
        Some(3),
        false,
        &[("reviewer", "Why?"), ("octocat", "Because.")],
    );
    let many: Vec<(&str, &str)> = (0..130).map(|_| ("reviewer", "again")).collect();
    bench
        .fake
        .thread(REPO, number, "src/main.rs", None, true, &many);
    let threads = bench.forge.pr_threads(&item).await.expect("threads read");
    assert_eq!(threads.threads.len(), 2);
    assert_eq!(threads.threads[0].id, thread);
    assert!(!threads.threads[0].resolved);
    assert_eq!(threads.threads[0].line, Some(3));
    assert_eq!(threads.threads[0].comments.len(), 2);
    assert_eq!(threads.threads[0].comments[1].body, "Because.");
    assert!(threads.threads[1].resolved);
    assert_eq!(
        threads.threads[1].comments.len(),
        130,
        "a long thread is read to its end"
    );

    bench.fake.set_files(
        REPO,
        number,
        &[FileSeed::modified(
            "src/lib.rs",
            "@@ -1,2 +1,3 @@\n a\n+b\n c",
        )],
    );
    let files = bench.forge.pr_files(&item).await.expect("files read");
    assert_eq!(files.head_revision, head);
    assert_eq!(files.files.len(), 1);
    assert_eq!(files.files[0].path, "src/lib.rs");
    assert_eq!(files.files[0].status, "modified");
    // A list GitHub truncated fails rather than answers.
    bench.fake.set_changed_files(REPO, number, 3001);
    let truncated = bench
        .forge
        .pr_files(&item)
        .await
        .expect_err("a truncated list is refused");
    assert!(
        truncated
            .error
            .message
            .starts_with("GitHub listed 1 of the 3001 files pull request")
    );

    bench.fake.set_merge_state(REPO, number, "CONFLICTING", 4);
    let merge = bench
        .forge
        .pr_merge_state(&item)
        .await
        .expect("merge state reads");
    assert_eq!(merge.head_revision, head);
    assert_eq!(merge.base_branch, "main");
    assert_eq!(
        Some(merge.base_revision.clone()),
        bench.fake.branch_head(REPO, "main")
    );
    assert_eq!(merge.behind, 4);
    assert_eq!(merge.mergeable, Mergeable::Conflict);
    assert_eq!(merge.merge_commit, None);
    let missing = bench
        .forge
        .pr_merge_state(&bench.item(99))
        .await
        .expect_err("no such pull request");
    assert_eq!(missing.kind(), ErrorKind::NotFound);
    assert!(
        missing
            .error
            .message
            .starts_with(&format!("{REPO} has no pull request 99"))
    );
}

#[tokio::test]
async fn observes_the_checks_of_a_pull_request_and_what_its_base_requires() {
    let bench = bench().await;
    let number = bench
        .fake
        .pull(REPO, "octocat", "feature", "Add a widget", "");
    let head = bench.fake.head_of(REPO, number);
    let item = bench.item(number);

    // Right after a push nothing has reported: no checks, and nothing has settled.
    let empty = bench
        .forge
        .checks_state(&item, None)
        .await
        .expect("checks read");
    assert_eq!(empty.summary.state, CheckState::None);
    assert_eq!(empty.revision, head);
    assert!(!empty.runs_pending);
    assert_eq!(foundry_forge::poll::settled_checks(&empty), None);

    let workflow = bench
        .fake
        .workflow_run(REPO, &head, 70, 9, "completed", Some("success"));
    let build = bench.fake.check_run(
        REPO,
        &head,
        "build",
        "completed",
        Some("success"),
        "github-actions",
        70,
    );
    bench.fake.check_run(
        REPO,
        &head,
        "lint",
        "completed",
        Some("failure"),
        "github-actions",
        70,
    );
    bench.fake.status(REPO, &head, "deploy/preview", "pending");
    bench
        .fake
        .require_checks(REPO, "main", &["build", "security"]);
    bench.fake.protect(REPO, "main", &["build", "lint"]);

    let state = bench
        .forge
        .checks_state(&item, None)
        .await
        .expect("checks read");
    let seen = wire(&state);
    assert_eq!(
        seen["summary"]["state"], "red",
        "one failure makes the set red while others run"
    );
    assert_eq!(
        seen["summary"]["counts"],
        json!({ "total": 3, "green": 1, "red": 1, "pending": 1, "gated": 0, "unknown": 0 })
    );
    assert_eq!(seen["ref"]["number"], number);
    assert_eq!(seen["approvalPending"], false);
    assert_eq!(seen["runsPending"], false);
    let units = seen["units"].as_array().expect("units is a list");
    assert_eq!(
        units[0]["unit"],
        json!({ "kind": "check", "id": build.to_string(), "name": "build" })
    );
    assert_eq!(units[0]["nativeState"], "completed");
    assert_eq!(units[0]["phase"], "completed");
    assert_eq!(units[0]["result"], "success");
    assert_eq!(units[0]["state"], "green");
    assert_eq!(
        units[0]["rerun"],
        json!({ "id": workflow.to_string(), "attempt": 1 })
    );
    assert_eq!(units[2]["unit"]["kind"], "commit_status");
    assert_eq!(units[2]["unit"]["name"], "deploy/preview");
    assert_eq!(units[2]["state"], "pending");
    // What the base requires: rulesets and classic protection together, and a context that
    // has not reported yet is a pending unit.
    let required = seen["required"]["units"]
        .as_array()
        .expect("required units is a list");
    let names: Vec<&str> = required
        .iter()
        .filter_map(|unit| unit["unit"]["name"].as_str())
        .collect();
    assert_eq!(names, vec!["build", "security", "lint"]);
    assert_eq!(seen["required"]["summary"]["counts"]["pending"], 1);
    assert_eq!(
        foundry_forge::poll::settled_checks(&state),
        None,
        "a required check has not reported"
    );

    // The same commit read as a commit, and the default branch's head.
    let commit = bench
        .forge
        .checks_commit(
            &bench.repo,
            CommitSelector::Revision {
                revision: head.clone(),
            },
        )
        .await
        .expect("commit checks read");
    assert_eq!(commit.summary.counts.total, 3);
    assert_eq!(commit.branch, None);
    let main = bench
        .forge
        .checks_commit(&bench.repo, CommitSelector::DefaultBranch)
        .await
        .expect("default branch reads");
    assert_eq!(main.branch.as_deref(), Some("main"));
    assert_eq!(Some(main.revision), bench.fake.branch_head(REPO, "main"));
    assert_eq!(main.summary.state, CheckState::None);
}

#[tokio::test]
async fn a_slow_branch_policy_costs_the_required_set_not_the_checks() {
    let bench = bench().await;
    let number = bench
        .fake
        .pull(REPO, "octocat", "feature", "Add a widget", "");
    let head = bench.fake.head_of(REPO, number);
    bench
        .fake
        .check_run(REPO, &head, "build", "completed", Some("success"), "ci", 1);
    let slow = foundry_forge::connect(foundry_forge::ForgeTransport::Direct(
        bench
            .fake
            .config()
            .with_policy_timeout(std::time::Duration::from_millis(50)),
    ))
    .expect("the HTTP client builds");
    let forge = foundry_forge::ForgeClient::new(slow);
    bench.fake.inject(foundry_forge::testing::Injected::delay(
        "GET",
        "/rules/branches/main",
        std::time::Duration::from_millis(400),
    ));
    let state = forge
        .checks_state(&bench.item(number), None)
        .await
        .expect("checks still read");
    assert_eq!(state.summary.state, CheckState::Green);
    assert_eq!(state.required, None);
    assert_eq!(
        state.required_unknown_reason.as_deref(),
        Some("the branch policy read did not answer within 50 ms")
    );
    assert_eq!(
        foundry_forge::poll::settled_checks(&state),
        None,
        "an unknown required set settles nothing"
    );
}

#[tokio::test]
async fn reads_the_end_of_a_job_log_without_sending_the_token_to_the_signed_url() {
    let bench = bench().await;
    let number = bench
        .fake
        .pull(REPO, "octocat", "feature", "Add a widget", "");
    let head = bench.fake.head_of(REPO, number);
    let job = bench.fake.check_run(
        REPO,
        &head,
        "build",
        "completed",
        Some("failure"),
        "github-actions",
        1,
    );
    let other = bench.fake.check_run(
        REPO,
        &head,
        "scan",
        "completed",
        Some("failure"),
        "some-app",
        2,
    );
    let log = format!("{}\nerror: it broke\n", "noise ".repeat(100));
    bench.fake.set_log(REPO, job, log.as_bytes());
    let unit = |id: u64, name: &str| CheckUnit {
        kind: CheckUnitKind::Check,
        id: id.to_string(),
        name: name.to_owned(),
    };

    let whole = bench
        .forge
        .checks_logs(&bench.repo, &unit(job, "build"), None)
        .await
        .expect("the log reads");
    assert_eq!(
        wire(&whole.log),
        json!({ "kind": "text", "text": log, "truncated": false, "totalBytes": log.len() })
    );
    let tail = bench
        .forge
        .checks_logs(&bench.repo, &unit(job, "build"), Some(20))
        .await
        .expect("the log reads");
    assert_eq!(
        wire(&tail.log),
        json!({ "kind": "text", "text": &log[log.len() - 20..], "truncated": true, "totalBytes": log.len() })
    );
    let signed: Vec<_> = bench
        .fake
        .requests()
        .into_iter()
        .filter(|request| request.path.starts_with("/_signed/"))
        .collect();
    assert_eq!(signed.len(), 2);
    assert!(
        signed.iter().all(|request| !request.sent_authorization),
        "the token stays with the API"
    );

    // Only a workflow job has a log; another app's check and a commit status have none.
    let none = bench
        .forge
        .checks_logs(&bench.repo, &unit(other, "scan"), None)
        .await
        .expect("the unit reads");
    assert_eq!(
        wire(&none.log),
        json!({ "kind": "none", "reason": "unit_has_no_log" })
    );
    let status = CheckUnit {
        kind: CheckUnitKind::CommitStatus,
        id: "1".to_owned(),
        name: "x".to_owned(),
    };
    let none = bench
        .forge
        .checks_logs(&bench.repo, &status, None)
        .await
        .expect("the unit reads");
    assert_eq!(
        wire(&none.log),
        json!({ "kind": "none", "reason": "unit_has_no_log" })
    );
    // A job whose log GitHub no longer has.
    let gone = bench.fake.check_run(
        REPO,
        &head,
        "old",
        "completed",
        Some("failure"),
        "github-actions",
        3,
    );
    let none = bench
        .forge
        .checks_logs(&bench.repo, &unit(gone, "old"), None)
        .await
        .expect("the unit reads");
    assert_eq!(
        wire(&none.log),
        json!({ "kind": "none", "reason": "log_unavailable" })
    );
}

#[tokio::test]
async fn reads_the_account_and_the_repository_at_a_glance() {
    let bench = bench().await;
    bench.fake.set_viewer("factory-bot");
    let actor = bench
        .forge
        .actor_self(&bench.repo)
        .await
        .expect("the account reads");
    assert_eq!(actor.actor.login.as_deref(), Some("factory-bot"));

    bench.fake.set_repo(
        REPO,
        json!({ "description": "Widgets.", "stars": 12, "forks": 3, "latest_release": "v1.2.0" }),
    );
    bench.fake.label(REPO, "bug");
    let bug = bench.fake.issue(REPO, "octocat", "Crash", "");
    bench.fake.add_label(REPO, bug, "bug", "maintainer");
    bench.fake.issue(REPO, "octocat", "Question", "");
    let pull = bench
        .fake
        .pull(REPO, "octocat", "feature", "Add a widget", "");
    bench
        .fake
        .edit_pull(REPO, pull, |pull| pull["draft"] = json!(true));

    let overview = bench
        .forge
        .repo_overview(&bench.repo, "2026-01-01T00:00:00.500Z", Some(1))
        .await
        .expect("the overview reads");
    let seen = wire(&overview);
    assert_eq!(seen["name"], REPO);
    assert_eq!(seen["url"], format!("https://github.com/{REPO}"));
    assert_eq!(seen["description"], "Widgets.");
    assert_eq!(seen["stars"], 12);
    assert_eq!(seen["forks"], 3);
    assert_eq!(seen["default_branch"], "main");
    assert_eq!(seen["latest_release"]["name"], "v1.2.0");
    assert_eq!(seen["actor"], json!({ "login": "factory-bot" }));
    assert_eq!(seen["since"], "2026-01-01T00:00:00.500Z");
    assert_eq!(seen["stats"]["issues_open"]["count"], 2);
    assert_eq!(
        seen["stats"]["issues_open"]["url"],
        format!("https://github.com/{REPO}/issues?q=is%3Aissue%20is%3Aopen")
    );
    assert_eq!(seen["stats"]["issues_unlabeled"]["count"], 1);
    assert_eq!(seen["stats"]["issues_bugs"]["count"], 1);
    assert_eq!(seen["stats"]["prs_open"]["count"], 1);
    assert_eq!(seen["stats"]["prs_draft"]["count"], 1);
    assert_eq!(seen["stats"]["prs_merged_since"]["count"], 0);
    // The time GitHub's search takes is to the second, rounded up.
    assert_eq!(
        seen["stats"]["prs_merged_since"]["url"],
        format!(
            "https://github.com/{REPO}/pulls?q=is%3Apr%20is%3Amerged%20merged%3A%3E%3D2026-01-01T00%3A00%3A01Z"
        )
    );
    assert_eq!(
        seen["issues"].as_array().map(Vec::len),
        Some(1),
        "each list holds at most the limit"
    );
    assert_eq!(seen["issues"][0]["title"], "Question");
    assert_eq!(seen["pull_requests"][0]["is_draft"], true);
    assert_eq!(seen["pull_requests"][0]["author"]["login"], "octocat");

    // A token that cannot read its own account still gets the repository, without the actor.
    bench.fake.hide_viewer(true);
    let anonymous = bench
        .forge
        .repo_overview(&bench.repo, "2026-01-01T00:00:00Z", None)
        .await
        .expect("the overview reads");
    let seen = wire(&anonymous);
    assert_eq!(seen.get("actor"), None);
    assert_eq!(seen["stats"].get("issues_assigned_to_actor"), None);
    assert_eq!(seen["stats"]["issues_open"]["count"], 2);

    let missing = bench
        .forge
        .repo_overview(
            &foundry_forge::RepoRef::new("github.com", "acme/nothing"),
            "2026-01-01T00:00:00Z",
            None,
        )
        .await
        .expect_err("no such repository");
    assert_eq!(missing.kind(), ErrorKind::NotFound);
    assert!(
        missing
            .error
            .message
            .starts_with("GitHub has no repository acme/nothing")
    );
}

#[tokio::test]
async fn plan_denial_requires_explicitly_unprotected_branch() {
    use foundry_forge::testing::Injected;
    let b = bench().await;
    let n = b.fake.pull(REPO, "reviewer", "feature", "Change", "");
    let denied = || {
        Injected::status("GET","/rules/branches/main",403)
        .body(r#"{"message":"Upgrade to GitHub Pro or make this repository public to enable this feature."}"#)
    };
    b.fake.inject(denied());
    let state = b.forge.checks_state(&b.item(n), None).await.unwrap();
    assert!(state.required.unwrap().units.is_empty());
    b.fake
        .inject(Injected::status("GET", "/rules/branches/main", 403));
    assert!(
        b.forge
            .checks_state(&b.item(n), None)
            .await
            .unwrap()
            .required
            .is_none()
    );
    b.fake.protect(REPO, "main", &["security"]);
    b.fake.inject(denied());
    assert!(
        b.forge
            .checks_state(&b.item(n), None)
            .await
            .unwrap()
            .required
            .is_none()
    );
}
