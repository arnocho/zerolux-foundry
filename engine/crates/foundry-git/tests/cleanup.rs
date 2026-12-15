//! Releasing, removing and sweeping worktrees, against real repositories in temporary
//! folders.

mod support;

use std::collections::HashMap;
use std::time::{SystemTime, UNIX_EPOCH};

use foundry_git::{
    Assess, BranchPr, Checkout, Checkouts, CommitPrs, DEFAULT_STALE_DAYS, LookupFuture,
    NewCheckout, OwnedWorktree, PrState, Project, PullRequest, PullRequests, RefusalKind,
    RemoveOptions, RetainedReason, Sweep, SweepCandidate, SweepReason, UseHold,
    WorktreeDisposition, WorktreeUse,
};
use support::{Fixture, commit, git, has_branch, head, write};

const DAY_MS: i64 = 86_400_000;

fn now_ms() -> i64 {
    let elapsed = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("a clock after 1970");
    i64::try_from(elapsed.as_millis()).expect("a time that fits")
}

async fn create(fixture: &Fixture, identifier: &str) -> Checkout {
    fixture
        .checkouts
        .create(NewCheckout {
            project: &fixture.project,
            identifier,
            base: None,
            start: None,
        })
        .await
        .expect("a checkout")
}

async fn assess(
    fixture: &Fixture,
    checkout: &Checkout,
    in_use: Option<&str>,
) -> Option<WorktreeDisposition> {
    fixture
        .checkouts
        .assess(Assess {
            worktree: OwnedWorktree::of(&fixture.project, checkout),
            in_use,
        })
        .await
}

fn retained(reason: RetainedReason, detail: Option<&str>) -> Option<WorktreeDisposition> {
    Some(WorktreeDisposition::Retained {
        reason,
        detail: detail.map(str::to_owned),
    })
}

fn push(checkout: &Checkout) {
    git(
        &checkout.path,
        &["push", "--quiet", "origin", &checkout.branch],
    );
}

/// The forge, as the engine will answer for it: the pull request of a branch, if any.
#[derive(Default)]
struct Forge {
    by_branch: HashMap<String, PullRequest>,
}

impl PullRequests for Forge {
    fn by_branch<'a>(
        &'a self,
        _project: &'a Project,
        branch: &'a str,
    ) -> LookupFuture<'a, BranchPr> {
        let found = self
            .by_branch
            .get(branch)
            .cloned()
            .map_or(BranchPr::None, BranchPr::Found);
        Box::pin(async move { found })
    }

    fn by_commit<'a>(
        &'a self,
        _project: &'a Project,
        _commit: &'a str,
    ) -> LookupFuture<'a, CommitPrs> {
        Box::pin(async { CommitPrs::None })
    }
}

fn candidate<'a>(id: &'a str, checkout: &'a Checkout, created_at_ms: i64) -> SweepCandidate<'a> {
    SweepCandidate {
        id,
        path: &checkout.path,
        branch: &checkout.branch,
        creation_id: checkout.creation_id.as_deref(),
        branch_created: checkout.branch_created,
        created_at_ms,
        in_use: None,
    }
}

#[tokio::test]
async fn an_ended_run_releases_only_a_worktree_that_holds_no_work() {
    let fixture = Fixture::new("release").await;

    // A run that changed nothing: its worktree and the branch cut for it both go.
    let unused = create(&fixture, "triage-11111111").await;
    assert_eq!(
        assess(&fixture, &unused, None).await,
        Some(WorktreeDisposition::Release)
    );
    // Unless a later stage already started in it.
    let user = "the stage 'verify' its end started";
    assert_eq!(
        assess(&fixture, &unused, Some(user)).await,
        retained(RetainedReason::InUse, Some(user))
    );
    let released = fixture
        .checkouts
        .release(OwnedWorktree::of(&fixture.project, &unused))
        .await
        .expect("released");
    assert!(
        released.worktree_removed && released.branch_deleted,
        "{released:?}"
    );
    assert!(!unused.path.exists());
    assert!(!has_branch(fixture.source(), &unused.branch));
    assert!(
        !git(fixture.source(), &["worktree", "list", "--porcelain"]).contains("triage-11111111")
    );

    // Work that exists nowhere else keeps its worktree: first uncommitted, then unpushed.
    let kept = create(&fixture, "build-22222222").await;
    write(&kept.path.join("draft.txt"), "draft\n");
    assert_eq!(
        assess(&fixture, &kept, None).await,
        retained(RetainedReason::UncommittedChanges, None)
    );
    let refused = fixture
        .checkouts
        .release(OwnedWorktree::of(&fixture.project, &kept))
        .await;
    assert!(refused.map_or(true, |released| !released.worktree_removed));
    assert!(kept.path.join("draft.txt").is_file());

    let made = commit(&kept.path, "draft.txt", "draft\n", "work");
    assert_eq!(
        assess(&fixture, &kept, None).await,
        retained(
            RetainedReason::UnpushedCommits,
            Some("1 commit(s) on no remote")
        )
    );
    let refused = fixture
        .checkouts
        .release(OwnedWorktree::of(&fixture.project, &kept))
        .await;
    assert!(refused.map_or(true, |released| !released.worktree_removed));
    assert_eq!(head(&kept.path), made);

    // Once the remote has the commits the worktree may go; the branch holds work and stays.
    push(&kept);
    assert_eq!(
        assess(&fixture, &kept, None).await,
        Some(WorktreeDisposition::Release)
    );
    let released = fixture
        .checkouts
        .release(OwnedWorktree::of(&fixture.project, &kept))
        .await
        .expect("released");
    assert!(
        released.worktree_removed && !released.branch_deleted,
        "{released:?}"
    );
    assert!(!kept.path.exists());
    assert_eq!(
        git(
            fixture.source(),
            &["rev-parse", &format!("refs/heads/{}", kept.branch)]
        ),
        made
    );
}

#[tokio::test]
async fn a_worktree_is_removed_only_by_the_run_that_made_it() {
    let fixture = Fixture::new("remove").await;

    // A run that holds another creation id proves nothing about this worktree.
    let other = create(&fixture, "plan-33333333").await;
    let forged = OwnedWorktree {
        creation_id: Some("not-the-id-this-worktree-was-made-with"),
        ..OwnedWorktree::of(&fixture.project, &other)
    };
    let error = fixture
        .checkouts
        .release(forged)
        .await
        .expect_err("not its worktree");
    assert_eq!(error.refusal(), Some(RefusalKind::OwnershipUnverified));
    assert!(other.path.is_dir());

    // A start that failed before its run began takes back what it made.
    let reclaimed = fixture
        .checkouts
        .reclaim(OwnedWorktree::of(&fixture.project, &other))
        .await
        .expect("reclaimed");
    assert!(
        reclaimed.worktree_removed && reclaimed.branch_deleted,
        "{reclaimed:?}"
    );
    assert!(!other.path.exists());

    // An item ends: its worktree is removed, but never over uncommitted work unless told.
    let ended = create(&fixture, "build-44444444").await;
    commit(&ended.path, "work.txt", "work\n", "work");
    write(&ended.path.join("draft.txt"), "draft\n");
    let owned = OwnedWorktree::of(&fixture.project, &ended);
    let skipped = fixture
        .checkouts
        .remove(owned, RemoveOptions::default())
        .await
        .expect("judged");
    assert!(
        !skipped.worktree_removed && skipped.skipped.is_some(),
        "{skipped:?}"
    );
    assert!(ended.path.join("draft.txt").is_file());
    let removed = fixture
        .checkouts
        .remove(
            owned,
            RemoveOptions {
                force: true,
                delete_branch: true,
            },
        )
        .await
        .expect("removed");
    assert!(removed.worktree_removed, "{removed:?}");
    assert_eq!(removed.branch_deleted, Some(true));
    assert!(!ended.path.exists());
    assert!(!has_branch(fixture.source(), &ended.branch));
}

#[tokio::test]
async fn the_sweep_removes_what_is_merged_gone_or_stale_and_keeps_work() {
    let fixture = Fixture::new("sweep").await;
    let now = now_ms();

    // Merged on the remote with a merge commit: git alone proves it.
    let merged = create(&fixture, "build-aaaaaaaa").await;
    commit(&merged.path, "merged.txt", "merged\n", "merged");
    push(&merged);
    fixture.merge_into_main(&merged.branch);
    // Squashed on the remote: git cannot prove it, the forge's pull request does.
    let squashed = create(&fixture, "build-bbbbbbbb").await;
    commit(&squashed.path, "one.txt", "1\n", "one");
    let squashed_tip = commit(&squashed.path, "two.txt", "2\n", "two");
    push(&squashed);
    fixture.squash_into_main(&squashed.branch);
    // Pushed, its pull request still open.
    let open = create(&fixture, "build-cccccccc").await;
    let open_tip = commit(&open.path, "open.txt", "open\n", "open");
    push(&open);
    // Committed and never pushed.
    let unpushed = create(&fixture, "build-dddddddd").await;
    commit(&unpushed.path, "local.txt", "local\n", "local");
    // Its folder deleted by hand, nothing committed.
    let missing = create(&fixture, "build-eeeeeeee").await;
    std::fs::remove_dir_all(&missing.path).expect("the folder goes");
    // Nothing committed, so nothing to merge, but a file nobody committed.
    let dirty = create(&fixture, "build-ffffffff").await;
    write(&dirty.path.join("draft.txt"), "draft\n");
    // Nothing committed, and a run that is still working there.
    let held = create(&fixture, "build-99999999").await;

    // Merges are judged on what the clone last fetched.
    fixture
        .checkouts
        .fetch_base(&fixture.project, None)
        .await
        .expect("fetched");
    let pull_request = |state, head_sha: &str| PullRequest {
        state,
        head_sha: head_sha.to_owned(),
    };
    let forge = Forge {
        by_branch: HashMap::from([
            (
                squashed.branch.clone(),
                pull_request(PrState::Merged, &squashed_tip),
            ),
            (open.branch.clone(), pull_request(PrState::Open, &open_tip)),
        ]),
    };
    let held_by = "run 'run-9' is still running";
    let candidates = [
        candidate("merged", &merged, now),
        candidate("squashed", &squashed, now),
        candidate("open", &open, now),
        candidate("unpushed", &unpushed, now),
        candidate("missing", &missing, now),
        candidate("dirty", &dirty, now),
        SweepCandidate {
            in_use: Some(WorktreeUse {
                display: held_by,
                hold: UseHold::Live,
            }),
            ..candidate("held", &held, now)
        },
    ];
    let report = fixture
        .checkouts
        .sweep(Sweep {
            project: &fixture.project,
            worktrees: &candidates,
            pull_requests: &forge,
            stale_days: DEFAULT_STALE_DAYS,
            include_closed: false,
            now_ms: now,
        })
        .await;
    assert!(report.errors.is_empty(), "{report:?}");
    let removed: Vec<_> = report
        .removed
        .iter()
        .map(|swept| (swept.id.as_str(), swept.reason, swept.branch_deleted))
        .collect();
    assert_eq!(
        removed,
        [
            ("merged", SweepReason::Merged, Some(true)),
            ("squashed", SweepReason::Merged, Some(true)),
            ("missing", SweepReason::PathMissing, Some(true)),
        ],
        "{report:?}"
    );
    for gone in [&merged, &squashed, &missing] {
        assert!(!gone.path.exists());
        assert!(!has_branch(fixture.source(), &gone.branch));
    }
    let skipped: HashMap<_, _> = report
        .skipped
        .iter()
        .map(|note| (note.id.as_str(), note.text.as_str()))
        .collect();
    assert_eq!(skipped.len(), 3, "{report:?}");
    assert!(skipped.contains_key("open"), "{report:?}");
    assert!(skipped["dirty"].starts_with("merged but "), "{report:?}");
    assert_eq!(skipped["held"], format!("merged but {held_by}"));
    for kept in [&open, &unpushed, &dirty, &held] {
        assert!(kept.path.is_dir());
        assert!(has_branch(fixture.source(), &kept.branch));
    }

    // A month later nobody touched the two that hold work. The pull request was closed
    // without a word from the forge: age removes what the remote has, and only that.
    let later = now + 30 * DAY_MS;
    let aged = [
        candidate("open", &open, now),
        candidate("unpushed", &unpushed, now),
    ];
    let report = fixture
        .checkouts
        .sweep(Sweep {
            project: &fixture.project,
            worktrees: &aged,
            pull_requests: &Forge::default(),
            stale_days: DEFAULT_STALE_DAYS,
            include_closed: false,
            now_ms: later,
        })
        .await;
    assert!(report.errors.is_empty(), "{report:?}");
    assert_eq!(report.removed.len(), 1, "{report:?}");
    assert_eq!(
        (report.removed[0].id.as_str(), report.removed[0].reason),
        ("open", SweepReason::Stale)
    );
    assert!(!open.path.exists());
    assert_eq!(report.skipped.len(), 1, "{report:?}");
    assert_eq!(report.skipped[0].id, "unpushed");
    assert_eq!(
        report.skipped[0].text,
        "stale but 1 unpushed commit(s); push them, or remove the worktree explicitly"
    );
    assert!(unpushed.path.join("local.txt").is_file());
    assert!(has_branch(fixture.source(), &unpushed.branch));
}
