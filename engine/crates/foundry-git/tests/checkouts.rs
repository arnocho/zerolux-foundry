//! Projects, item checkouts, hand-offs, baselines, the guard and the size of a change,
//! against real repositories in temporary folders.

mod support;

use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use foundry_git::{
    AskingRun, ChangeSize, Checkout, CheckoutSample, Checkouts, Delivery, EndedCheckout, EndedRun,
    Handoff, HandoffState, NewCheckout, NotHeldReason, Observed, OwnedWorktree, Project,
    RefusalKind, RegisterProject, ResultCommit, ResumeCheckout, ReturnsObservation,
    SampledWorktree, SharedWorktrees, changed_paths, end_commit, guard_violation,
    held_through_completion, record_sample, result_commit_from_sample, run_identifier,
};
use sha2::{Digest, Sha256};
use support::{Fixture, Remote, commit, git, has_branch, head, try_git, write};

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

async fn handed_on(fixture: &Fixture, run_id: &str, checkout: &Checkout) -> Handoff {
    let ended = fixture
        .checkouts
        .ended(EndedRun {
            run_id,
            path: &checkout.path,
            branch: Some(&checkout.branch),
        })
        .await;
    match ended {
        EndedCheckout::Handoff(handoff) => handoff,
        EndedCheckout::Refused(why) => panic!("the run left no checkout: {why}"),
    }
}

fn resume_of<'a>(
    project: &'a Project,
    handoff: &'a Handoff,
    worktree: &'a Path,
) -> ResumeCheckout<'a> {
    ResumeCheckout {
        project,
        handoff,
        worktree: Some(worktree),
        asking: None,
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

#[tokio::test]
async fn a_project_registers_from_its_clone_url() {
    let fixture = Fixture::new("register-url").await;
    let url = format!("file://{}", fixture.remote.display());
    let project = &fixture.project;
    assert_eq!(fixture.checkouts.delivery(), Delivery::StepPushes);
    assert_eq!(project.name, "acme/widgets");
    assert_eq!(project.repository_url.as_deref(), Some(url.as_str()));
    assert_eq!(project.default_branch, None);
    assert_eq!(
        project.default_cwd,
        fixture
            .root()
            .join("foundry/workspaces/acme/widgets/source")
    );
    assert_eq!(
        project.default_cwd,
        fixture.checkouts.layout().source("acme", "widgets")
    );
    assert!(project.default_cwd.join("README.md").is_file());

    // Registering it again finds the clone instead of cloning over it.
    let again = fixture
        .checkouts
        .register(RegisterProject {
            source: &url,
            base_branch: Some("main"),
        })
        .await
        .expect("registered again");
    assert!(!again.cloned);
    assert_eq!(again.project.default_cwd, project.default_cwd);
    assert_eq!(again.project.default_branch.as_deref(), Some("main"));

    assert_eq!(
        fixture
            .checkouts
            .remote_repository(project)
            .await
            .expect("the remote reads")
            .as_deref(),
        Some("acme/widgets")
    );
    let advertised = fixture
        .checkouts
        .remote_branches(project)
        .await
        .expect("the remote answers");
    assert_eq!(advertised.default_branch.as_deref(), Some("main"));
    assert_eq!(advertised.branches, ["main"]);

    // Nothing about credentials is written into the clone.
    let config = std::fs::read_to_string(project.default_cwd.join(".git/config"))
        .expect("the clone's config");
    assert!(!config.contains("credential"), "{config}");

    // A URL that carries credentials is refused before git sees it.
    let error = fixture
        .checkouts
        .register(RegisterProject {
            source: "https://someone:secret@example.invalid/acme/widgets",
            base_branch: None,
        })
        .await
        .expect_err("credentials in a URL");
    assert_eq!(error.refusal(), Some(RefusalKind::InvalidSource));
    assert_eq!(
        error.to_string(),
        "Repository URL must not include credentials"
    );
}

#[tokio::test]
async fn a_local_checkout_is_registered_in_place() {
    let remote = Remote::new("register-local");
    let local = remote.tmp.path().join("work").join("widgets");
    git(
        remote.tmp.path(),
        &[
            "clone",
            "--quiet",
            &remote.remote.to_string_lossy(),
            &local.to_string_lossy(),
        ],
    );
    let checkouts = SharedWorktrees::open(remote.workspaces()).expect("the workspaces");
    let registration = checkouts
        .register(RegisterProject {
            source: &local.to_string_lossy(),
            base_branch: None,
        })
        .await
        .expect("the local checkout registers");
    assert!(!registration.cloned);
    let project = registration.project;
    assert_eq!(project.default_cwd, local);
    assert_eq!(project.name, "acme/widgets");
    // The project folder has the shape of a cloned one: `source` points at the checkout.
    let link = checkouts.layout().source("acme", "widgets");
    assert_eq!(std::fs::read_link(&link).expect("a link"), local);

    // The developer's checkout is theirs: a start fetches into it and never resets it.
    write(&local.join("scratch.txt"), "mine\n");
    write(&local.join("README.md"), "# edited by hand\n");
    let checkout = checkouts
        .create(NewCheckout {
            project: &project,
            identifier: "plan-0a1b2c3d",
            base: None,
            start: None,
        })
        .await
        .expect("a checkout");
    assert_eq!(
        std::fs::read_to_string(local.join("README.md")).expect("the edited file"),
        "# edited by hand\n"
    );
    assert!(local.join("scratch.txt").is_file());
    assert_eq!(
        checkout.path,
        remote
            .workspaces()
            .join("acme/widgets/worktrees/foundry/task-plan-0a1b2c3d")
    );
    assert_eq!(
        std::fs::read_to_string(checkout.path.join("README.md")).expect("the committed file"),
        "# widgets\n"
    );

    // Registering it again keeps the link.
    let again = checkouts
        .register(RegisterProject {
            source: &local.to_string_lossy(),
            base_branch: None,
        })
        .await
        .expect("registered again");
    assert_eq!(again.project, project);

    // A folder that is no repository is refused.
    let error = checkouts
        .register(RegisterProject {
            source: &remote.tmp.path().join("work").to_string_lossy(),
            base_branch: None,
        })
        .await
        .expect_err("not a repository");
    assert_eq!(error.refusal(), Some(RefusalKind::NotARepository));
}

#[tokio::test]
async fn two_items_work_side_by_side() {
    let fixture = Fixture::new("parallel").await;
    let base = fixture
        .checkouts
        .fetch_base(&fixture.project, None)
        .await
        .expect("the base");
    assert_eq!(base.remote.as_deref(), Some("origin"));
    assert_eq!(base.branch, "main");
    assert_eq!(base.commit, head(&fixture.seed));

    let first_id = run_identifier("build", "11111111-aaaa-4bbb-8ccc-000000000001");
    let second_id = run_identifier("build", "22222222-aaaa-4bbb-8ccc-000000000002");
    let new = |identifier| NewCheckout {
        project: &fixture.project,
        identifier,
        base: None,
        start: Some(&base),
    };
    let (first, second) = tokio::join!(
        fixture.checkouts.create(new(&first_id)),
        fixture.checkouts.create(new(&second_id)),
    );
    let (first, second) = (
        first.expect("the first item"),
        second.expect("the second item"),
    );

    assert_eq!(first.branch, "foundry/task-build-11111111");
    assert_eq!(second.branch, "foundry/task-build-22222222");
    let worktrees = fixture
        .root()
        .join("foundry/workspaces/acme/widgets/worktrees");
    assert_eq!(first.path, worktrees.join("foundry/task-build-11111111"));
    assert_eq!(second.path, worktrees.join("foundry/task-build-22222222"));
    for checkout in [&first, &second] {
        assert!(checkout.branch_created && checkout.generated && !checkout.reused);
        assert_eq!(checkout.cut_from.as_deref(), Some(base.commit.as_str()));
        assert_eq!(checkout.base_branch.as_deref(), Some("main"));
        assert!(checkout.creation_id.is_some());
        assert!(checkout.warnings.is_empty(), "{:?}", checkout.warnings);
        assert_eq!(head(&checkout.path), base.commit);
    }
    assert_ne!(first.creation_id, second.creation_id);

    // Each item's work stays in its own worktree, on its own branch.
    let one = commit(&first.path, "one.txt", "1\n", "one");
    let two = commit(&second.path, "two.txt", "2\n", "two");
    assert!(!second.path.join("one.txt").exists());
    assert!(!first.path.join("two.txt").exists());
    let tip = |branch: &str| {
        git(
            fixture.source(),
            &["rev-parse", &format!("refs/heads/{branch}")],
        )
    };
    assert_eq!(tip(&first.branch), one);
    assert_eq!(tip(&second.branch), two);
    assert_eq!(head(fixture.source()), base.commit);

    // Setup is finished: no worktree is left locked.
    let listed = git(fixture.source(), &["worktree", "list", "--porcelain"]);
    assert!(!listed.contains("locked"), "{listed}");

    // The same start asking again finds its worktree instead of failing on it.
    let again = fixture
        .checkouts
        .create(new(&first_id))
        .await
        .expect("the first item again");
    assert!(again.reused && again.generated && !again.branch_created);
    assert_eq!(again.path, first.path);
    assert_eq!(again.creation_id, first.creation_id);
    assert_eq!(head(&again.path), one);
}

#[tokio::test]
async fn a_new_branch_is_cut_from_the_base_its_start_was_prepared_at() {
    let fixture = Fixture::new("base").await;
    let prepared = fixture
        .checkouts
        .fetch_base(&fixture.project, None)
        .await
        .expect("the base");

    // The remote moves between the preparation of the start and its worktree.
    let moved = fixture.advance_main("later.txt", "later\n");
    assert_ne!(moved, prepared.commit);
    let pinned = fixture
        .checkouts
        .create(NewCheckout {
            project: &fixture.project,
            identifier: "plan-aaaaaaaa",
            base: None,
            start: Some(&prepared),
        })
        .await
        .expect("a checkout at the prepared base");
    assert_eq!(pinned.cut_from.as_deref(), Some(prepared.commit.as_str()));
    assert!(!pinned.path.join("later.txt").exists());

    // Without a prepared base the branch is cut from the base branch as the remote has it.
    let fresh = create(&fixture, "plan-bbbbbbbb").await;
    assert_eq!(fresh.cut_from.as_deref(), Some(moved.as_str()));
    assert_eq!(fresh.base_branch.as_deref(), Some("main"));
    assert!(fresh.path.join("later.txt").is_file());
    // The clone the engine manages follows its base branch.
    assert_eq!(head(fixture.source()), moved);

    // A path someone else occupies is left alone.
    let occupied = fixture
        .checkouts
        .layout()
        .worktree(&fixture.project, "foundry/task-plan-cccccccc");
    write(&occupied.join("keep.txt"), "not the engine's\n");
    let error = fixture
        .checkouts
        .create(NewCheckout {
            project: &fixture.project,
            identifier: "plan-cccccccc",
            base: None,
            start: Some(&prepared),
        })
        .await
        .expect_err("an occupied path");
    assert_eq!(error.refusal(), Some(RefusalKind::PathExists));
    assert!(occupied.join("keep.txt").is_file());
    assert!(!has_branch(fixture.source(), "foundry/task-plan-cccccccc"));
}

#[tokio::test]
async fn an_item_that_lands_on_another_branch_is_cut_from_it() {
    let fixture = Fixture::new("land-on").await;
    git(&fixture.seed, &["checkout", "--quiet", "-b", "release/1.x"]);
    let release = commit(&fixture.seed, "RELEASE.md", "1.x\n", "the release line");
    git(&fixture.seed, &["push", "--quiet", "origin", "release/1.x"]);
    git(&fixture.seed, &["checkout", "--quiet", "main"]);

    // The engine checks the landing branch against what the remote advertises.
    let advertised = fixture
        .checkouts
        .remote_branches(&fixture.project)
        .await
        .expect("the remote answers");
    assert_eq!(advertised.default_branch.as_deref(), Some("main"));
    assert!(
        advertised
            .branches
            .iter()
            .any(|branch| branch == "release/1.x")
    );

    let base = fixture
        .checkouts
        .fetch_base(&fixture.project, Some("release/1.x"))
        .await
        .expect("the landing branch");
    assert_eq!(base.branch, "release/1.x");
    assert_eq!(base.commit, release);
    let prepared = fixture
        .checkouts
        .create(NewCheckout {
            project: &fixture.project,
            identifier: "build-cccccccc",
            base: Some("release/1.x"),
            start: Some(&base),
        })
        .await
        .expect("a checkout on the landing branch");
    assert_eq!(prepared.base_branch.as_deref(), Some("release/1.x"));
    assert_eq!(prepared.cut_from.as_deref(), Some(release.as_str()));
    assert!(prepared.path.join("RELEASE.md").is_file());

    // The same holds when the start was not prepared: the landing branch is the base.
    let direct = fixture
        .checkouts
        .create(NewCheckout {
            project: &fixture.project,
            identifier: "build-dddddddd",
            base: Some("release/1.x"),
            start: None,
        })
        .await
        .expect("a checkout on the landing branch");
    assert_eq!(direct.base_branch.as_deref(), Some("release/1.x"));
    assert_eq!(direct.cut_from.as_deref(), Some(release.as_str()));

    // A landing branch the remote does not have refuses the start; nothing is created.
    let error = fixture
        .checkouts
        .fetch_base(&fixture.project, Some("release/9.x"))
        .await
        .expect_err("no such branch");
    assert_eq!(error.refusal(), Some(RefusalKind::BaseBranchMissing));
    assert_eq!(
        error.to_string(),
        "Configured base branch 'release/9.x' not found on remote 'origin'. Create the branch, or change the base branch of the project or of the item."
    );
    assert!(!has_branch(fixture.source(), "release/9.x"));
}

#[tokio::test]
async fn a_checkout_is_carried_from_stage_to_stage() {
    let fixture = Fixture::new("chain").await;
    let build = create(&fixture, "build-11111111").await;
    let built = commit(&build.path, "feature.txt", "built\n", "build");

    // The build ends: what it leaves is what the next stage takes.
    let handoff = handed_on(&fixture, "run-build", &build).await;
    assert_eq!(
        handoff,
        Handoff {
            run_id: "run-build".to_owned(),
            branch: build.branch.clone(),
            commit: built.clone(),
        }
    );
    let request = resume_of(&fixture.project, &handoff, &build.path);
    assert_eq!(
        fixture
            .checkouts
            .handoff_state(request)
            .await
            .expect("a state"),
        HandoffState::Holds {
            worktree: Some(build.path.clone())
        }
    );
    let verify = fixture
        .checkouts
        .resume(request)
        .await
        .expect("the second stage");
    assert!(verify.reused && !verify.branch_created && !verify.generated);
    assert_eq!(verify.path, build.path);
    assert_eq!(verify.branch, build.branch);
    assert_eq!(verify.creation_id, build.creation_id);
    assert_eq!(verify.cut_from, None);
    assert!(verify.path.join("feature.txt").is_file());

    // The second stage adds its commit and hands on in turn.
    let verified = commit(&verify.path, "verified.txt", "ok\n", "verify");
    let second = handed_on(&fixture, "run-verify", &verify).await;
    assert_eq!(second.commit, verified);
    let land = fixture
        .checkouts
        .resume(resume_of(&fixture.project, &second, &verify.path))
        .await
        .expect("the third stage");
    assert_eq!(land.path, build.path);
    assert_eq!(head(&land.path), verified);

    // The first hand-off is history: the branch left the commit it recorded.
    assert_eq!(
        fixture
            .checkouts
            .handoff_state(request)
            .await
            .expect("a state"),
        HandoffState::Refused(format!(
            "Branch '{}' is at {} but run 'run-build' ended at {}; its hand-off is refused.",
            build.branch,
            &verified[..12],
            &built[..12]
        ))
    );
}

#[tokio::test]
async fn a_handoff_is_refused_once_the_branch_moved() {
    let fixture = Fixture::new("moved").await;
    let build = create(&fixture, "build-22222222").await;
    let built = commit(&build.path, "feature.txt", "built\n", "build");
    let handoff = handed_on(&fixture, "run-build", &build).await;
    let request = resume_of(&fixture.project, &handoff, &build.path);

    // Something commits on the branch after the run ended.
    let moved = commit(&build.path, "late.txt", "late\n", "after the end");
    let refusal = format!(
        "Branch '{}' is at {} but run 'run-build' ended at {}; its hand-off is refused.",
        build.branch,
        &moved[..12],
        &built[..12]
    );
    assert_eq!(
        fixture
            .checkouts
            .handoff_state(request)
            .await
            .expect("a state"),
        HandoffState::Refused(refusal.clone())
    );
    let error = fixture
        .checkouts
        .resume(request)
        .await
        .expect_err("a moved branch");
    assert_eq!(error.refusal(), Some(RefusalKind::HandoffRefused));
    assert_eq!(error.to_string(), refusal);

    // Back on the recorded commit, the hand-off holds again.
    git(&build.path, &["reset", "--quiet", "--hard", &built]);
    assert!(matches!(
        fixture
            .checkouts
            .handoff_state(request)
            .await
            .expect("a state"),
        HandoffState::Holds { worktree: Some(_) }
    ));

    // A worktree switched to another branch is not the checkout that was handed on.
    git(&build.path, &["checkout", "--quiet", "-b", "side"]);
    assert_eq!(
        fixture
            .checkouts
            .handoff_state(request)
            .await
            .expect("a state"),
        HandoffState::Refused(format!(
            "Cannot adopt run 'run-build': its worktree at '{}' was recorded on branch '{}' but is now on 'side'. Restore the recorded branch or start a fresh run.",
            build.path.display(),
            build.branch
        ))
    );
    // And a run that ends there leaves nothing to hand on.
    let side = fixture
        .checkouts
        .ended(EndedRun {
            run_id: "run-build",
            path: &build.path,
            branch: Some(&build.branch),
        })
        .await;
    assert_eq!(
        side,
        EndedCheckout::Refused(format!(
            "the worktree of run 'run-build' at '{}' is on 'side', not its branch '{}'",
            build.path.display(),
            build.branch
        ))
    );
    git(&build.path, &["checkout", "--quiet", "--detach"]);
    let detached = fixture
        .checkouts
        .ended(EndedRun {
            run_id: "run-build",
            path: &build.path,
            branch: Some(&build.branch),
        })
        .await;
    assert_eq!(
        detached,
        EndedCheckout::Refused(format!(
            "the worktree of run 'run-build' at '{}' is on a detached HEAD, not its branch '{}'",
            build.path.display(),
            build.branch
        ))
    );
    let unrecorded = fixture
        .checkouts
        .ended(EndedRun {
            run_id: "run-build",
            path: &build.path,
            branch: None,
        })
        .await;
    assert_eq!(
        unrecorded,
        EndedCheckout::Refused(format!(
            "the worktree of run 'run-build' at '{}' has no recorded branch",
            build.path.display()
        ))
    );
}

#[tokio::test]
async fn a_handoff_whose_worktree_is_gone() {
    let fixture = Fixture::new("gone").await;
    let build = create(&fixture, "build-33333333").await;
    let built = commit(&build.path, "feature.txt", "built\n", "build");
    let handoff = handed_on(&fixture, "run-build", &build).await;
    let request = resume_of(&fixture.project, &handoff, &build.path);

    // The worktree was removed; its branch stays, with the run's commit.
    let path = build.path.to_string_lossy().into_owned();
    git(fixture.source(), &["worktree", "remove", "--force", &path]);
    assert!(!build.path.exists());
    let gone = fixture
        .checkouts
        .ended(EndedRun {
            run_id: "run-build",
            path: &build.path,
            branch: Some(&build.branch),
        })
        .await;
    assert_eq!(
        gone,
        EndedCheckout::Refused(format!(
            "the worktree run 'run-build' worked in at '{}' is gone",
            build.path.display()
        ))
    );

    // A start that follows answered asks needs the worktree itself: it is never rebuilt
    // from the branch.
    let asking = ResumeCheckout {
        asking: Some(AskingRun {
            run_id: "run-plan",
            workflow: "plan",
        }),
        ..request
    };
    let refusal = format!(
        "the worktree at '{}' that holds the checkout run 'run-plan' left is gone, so it cannot be handed over; its hand-off is refused. Run 'plan' again on the item.",
        build.path.display()
    );
    assert_eq!(
        fixture
            .checkouts
            .handoff_state(asking)
            .await
            .expect("a state"),
        HandoffState::Refused(refusal.clone())
    );
    let error = fixture
        .checkouts
        .resume(asking)
        .await
        .expect_err("a missing worktree");
    assert_eq!(error.refusal(), Some(RefusalKind::HandoffRefused));
    assert_eq!(error.to_string(), refusal);
    assert!(!build.path.exists());

    // A stage that follows an ended run takes the branch again, at the recorded commit.
    assert_eq!(
        fixture
            .checkouts
            .handoff_state(request)
            .await
            .expect("a state"),
        HandoffState::Holds { worktree: None }
    );
    let resumed = fixture
        .checkouts
        .resume(request)
        .await
        .expect("the branch again");
    assert_eq!(resumed.path, build.path);
    assert_eq!(resumed.branch, build.branch);
    assert!(!resumed.reused && !resumed.branch_created && !resumed.generated);
    assert!(resumed.creation_id.is_some());
    assert_ne!(resumed.creation_id, build.creation_id);
    assert_eq!(
        (resumed.cut_from.as_deref(), resumed.base_branch.as_deref()),
        (None, None)
    );
    assert_eq!(head(&resumed.path), built);
    // Such a worktree is on a branch the run was given: it is not the run's to remove.
    let disposition = fixture
        .checkouts
        .assess(foundry_git::Assess {
            worktree: OwnedWorktree::of(&fixture.project, &resumed),
            in_use: None,
        })
        .await;
    assert_eq!(disposition, None);

    // With the branch gone as well, nothing is left to continue.
    git(fixture.source(), &["worktree", "remove", "--force", &path]);
    git(
        fixture.source(),
        &["branch", "--quiet", "-D", &build.branch],
    );
    let nothing = format!(
        "Cannot adopt run 'run-build': neither its worktree nor its branch '{}' still exists. There is nothing left to continue \u{2014} start a fresh run.",
        build.branch
    );
    assert_eq!(
        fixture
            .checkouts
            .handoff_state(request)
            .await
            .expect("a state"),
        HandoffState::Refused(nothing.clone())
    );
    let error = fixture
        .checkouts
        .resume(request)
        .await
        .expect_err("nothing left");
    assert_eq!(error.to_string(), nothing);
}

#[tokio::test]
async fn a_worktree_deleted_by_hand_is_not_silently_replaced() {
    let fixture = Fixture::new("by-hand").await;
    let build = create(&fixture, "build-44444444").await;
    let built = commit(&build.path, "feature.txt", "built\n", "build");
    let handoff = handed_on(&fixture, "run-build", &build).await;
    let request = resume_of(&fixture.project, &handoff, &build.path);

    // The folder is deleted without telling git, which still registers a worktree there.
    std::fs::remove_dir_all(&build.path).expect("the folder goes");
    let error = fixture
        .checkouts
        .resume(request)
        .await
        .expect_err("a stale registration");
    assert_eq!(error.refusal(), Some(RefusalKind::WorktreeRegistered));
    assert!(!build.path.exists());

    git(fixture.source(), &["worktree", "prune"]);
    let resumed = fixture
        .checkouts
        .resume(request)
        .await
        .expect("after the prune");
    assert_eq!(head(&resumed.path), built);
}

#[tokio::test]
async fn a_baseline_records_the_commit_the_tree_and_what_differs() {
    let fixture = Fixture::new("baseline").await;
    let checkout = create(&fixture, "build-55555555").await;
    let path = &checkout.path;
    let base = checkout.cut_from.clone().expect("a new branch");
    let tree = git(path, &["rev-parse", "HEAD^{tree}"]);
    let artifacts = fixture.root().join("foundry/runs/run-1");

    let clean = fixture.checkouts.sample(path).await;
    let CheckoutSample::Git {
        commit: sampled_commit,
        tree: sampled_tree,
        worktree,
        ..
    } = &clean
    else {
        panic!("not a git checkout: {clean:?}");
    };
    assert_eq!(sampled_commit.as_deref(), Some(base.as_str()));
    assert_eq!(sampled_tree.as_deref(), Some(tree.as_str()));
    assert_eq!(*worktree, SampledWorktree::Clean);
    assert_eq!(
        result_commit_from_sample(&clean),
        ResultCommit::Held {
            commit: base.clone()
        }
    );
    assert_eq!(end_commit(&clean), Some(base.clone()));

    // The baseline of the run that cut the branch names the commit it was cut from.
    let baseline = record_sample(clean, "run-1", &artifacts, Some(&base)).expect("a baseline");
    let json = serde_json::to_value(&baseline).expect("json");
    assert_eq!(json["kind"], "git");
    assert_eq!(json["commit"], base.as_str());
    assert_eq!(json["tree"], tree.as_str());
    assert_eq!(json["cutFromCommit"], base.as_str());
    assert_eq!(json["worktree"], serde_json::json!({ "status": "clean" }));
    assert!(
        json["sampledAt"]
            .as_str()
            .is_some_and(|at| at.ends_with('Z'))
    );
    assert!(!artifacts.exists(), "a clean baseline writes no manifest");

    // One path of each kind differs from the commit.
    write(&path.join("README.md"), "# widgets\nedited\n");
    std::fs::remove_file(path.join("docs/guide.md")).expect("a tracked file goes");
    write(&path.join("notes/new.txt"), "new\n");
    write(&path.join("staged.txt"), "staged\n");
    git(path, &["add", "staged.txt"]);
    std::os::unix::fs::symlink("README.md", path.join("link")).expect("a link");

    let dirty = fixture.checkouts.sample(path).await;
    assert_eq!(
        result_commit_from_sample(&dirty),
        ResultCommit::NotHeld {
            reason: NotHeldReason::Dirty
        }
    );
    assert_eq!(end_commit(&dirty), None);
    let observation = record_sample(dirty, "run-1", &artifacts, None).expect("a dirty baseline");
    let json = serde_json::to_value(&observation).expect("json");
    assert!(json.get("cutFromCommit").is_none());
    let state = &json["worktree"];
    assert_eq!(state["status"], "dirty");
    assert_eq!(state["content"], "complete");
    assert_eq!(
        (&state["staged"], &state["unstaged"], &state["untracked"]),
        (
            &serde_json::json!(1),
            &serde_json::json!(2),
            &serde_json::json!(2)
        )
    );
    let sha256 = state["manifest"]["sha256"]
        .as_str()
        .expect("a digest")
        .to_owned();
    assert_eq!(
        state["manifest"],
        serde_json::json!({
            "pointer": {
                "type": "foundry_artifact",
                "run_id": "run-1",
                "path": format!(".foundry/checkout/{sha256}.json"),
            },
            "sha256": sha256,
            "entries": 5,
        })
    );

    // The manifest is the file the pointer names, and its name is its own digest.
    let manifest = std::fs::read(
        artifacts
            .join(".foundry/checkout")
            .join(format!("{sha256}.json")),
    )
    .expect("the manifest file");
    assert_eq!(sha256_hex(&manifest), sha256);
    let blob = |file: &str| git(path, &["hash-object", "--", file]);
    let target = fixture.root().join("link-target");
    write(&target, "README.md");
    let link_blob = git(
        fixture.root(),
        &["hash-object", "--no-filters", &target.to_string_lossy()],
    );
    let expected = serde_json::json!({
        "version": 1,
        "objectFormat": "sha1",
        "commit": base,
        "entries": [
            { "path": "README.md", "kind": "file", "mode": "100644", "blob": blob("README.md") },
            { "path": "docs/guide.md", "kind": "absent" },
            { "path": "link", "kind": "symlink", "mode": "120000", "blob": link_blob },
            { "path": "notes/new.txt", "kind": "file", "mode": "100644", "blob": blob("notes/new.txt") },
            { "path": "staged.txt", "kind": "file", "mode": "100644", "blob": blob("staged.txt") },
        ],
    });
    let written: serde_json::Value = serde_json::from_slice(&manifest).expect("json");
    assert_eq!(written, expected);
    // Key order is part of the stored form: the digest is over the exact bytes.
    let text = String::from_utf8(manifest).expect("text");
    assert!(
        text.starts_with(&format!(
            r#"{{"version":1,"objectFormat":"sha1","commit":"{base}","entries":[{{"path":"README.md","kind":"file","mode":"100644","blob":""#
        )),
        "{text}"
    );

    // A folder outside any repository is told apart from a checkout that cannot be read.
    assert!(matches!(
        fixture.checkouts.sample(fixture.root()).await,
        CheckoutSample::NotGit { .. }
    ));
}

#[tokio::test]
async fn a_result_holds_at_a_commit_only_while_head_never_moved() {
    let fixture = Fixture::new("result").await;
    let checkout = create(&fixture, "check-66666666").await;
    let path = &checkout.path;
    let judged = commit(path, "a.txt", "a\n", "a");
    // The mark is read before the sample when the result is given, and after it at the end.
    let at_returns = Observed {
        mark: fixture.checkouts.mark(path).await,
        sample: fixture.checkouts.sample(path).await,
    };
    assert!(at_returns.mark.is_some());
    let given = ReturnsObservation::Observed(at_returns.clone());
    let observe = || async {
        Observed {
            sample: fixture.checkouts.sample(path).await,
            mark: fixture.checkouts.mark(path).await,
        }
    };
    let moved = ResultCommit::NotHeld {
        reason: NotHeldReason::Moved,
    };

    // Nothing moved: the result holds at the commit it was judged on.
    assert_eq!(
        held_through_completion(Some(&given), &observe().await),
        ResultCommit::Held {
            commit: judged.clone()
        }
    );

    // A later node commits: the checkout left the commit that was judged.
    commit(path, "b.txt", "b\n", "b");
    assert_eq!(
        held_through_completion(Some(&given), &observe().await),
        moved
    );

    // Moved away and back: the commits read equal, the marks do not.
    git(path, &["reset", "--quiet", "--hard", &judged]);
    let back = observe().await;
    assert_eq!(end_commit(&back.sample), Some(judged.clone()));
    assert_ne!(back.mark, at_returns.mark);
    assert_eq!(held_through_completion(Some(&given), &back), moved);

    // A file no commit keeps: the result holds at no commit.
    write(&path.join("left.txt"), "left behind\n");
    let now = ReturnsObservation::Observed(observe().await);
    assert_eq!(
        held_through_completion(Some(&now), &observe().await),
        ResultCommit::NotHeld {
            reason: NotHeldReason::Dirty
        }
    );

    // Outside a repository there is nothing to mark.
    assert_eq!(fixture.checkouts.mark(fixture.root()).await, None);
}

#[tokio::test]
async fn the_guard_names_what_a_node_changed_and_ignores_engine_folders() {
    let fixture = Fixture::new("guard").await;
    let checkout = create(&fixture, "review-77777777").await;
    let path = &checkout.path;
    // One engine folder inside the checkout, one outside it.
    let inside = path.join(".foundry");
    let run_dir = fixture.root().join("foundry/runs/run-1");
    let exclude = vec![inside.clone(), run_dir.clone()];

    // The node starts on a tree that is already dirty.
    write(&path.join("notes.txt"), "before\n");
    write(&inside.join("state.json"), "{}\n");
    let before = fixture
        .checkouts
        .snapshot(path, &exclude)
        .await
        .expect("a snapshot");
    assert_eq!(before.paths().collect::<Vec<_>>(), ["notes.txt"]);

    // A node that only reads leaves the same snapshot, whatever the engine wrote meanwhile.
    write(&inside.join("log.jsonl"), "{}\n");
    write(&run_dir.join("artifact.md"), "report\n");
    let untouched = fixture
        .checkouts
        .snapshot(path, &exclude)
        .await
        .expect("a snapshot");
    assert!(changed_paths(&before, &untouched).is_empty());
    assert_eq!(
        guard_violation("review", &changed_paths(&before, &untouched), &[]),
        None
    );

    // A node that writes: a changed file, an added one, a deleted one, and a file that was
    // dirty already and is dirtied further.
    write(&path.join("README.md"), "# widgets\nchanged\n");
    write(&path.join("added.txt"), "added\n");
    std::fs::remove_file(path.join("docs/guide.md")).expect("a tracked file goes");
    write(&path.join("notes.txt"), "after\n");
    let after = fixture
        .checkouts
        .snapshot(path, &exclude)
        .await
        .expect("a snapshot");
    let changed = changed_paths(&before, &after);
    assert_eq!(
        changed,
        ["README.md", "added.txt", "docs/guide.md", "notes.txt"]
    );
    assert_eq!(
        guard_violation("review", &changed, &["review"]).as_deref(),
        Some(
            "Node `review` declared `mutates_checkout: false` but modified the working tree: README.md, added.txt, docs/guide.md, notes.txt"
        )
    );

    // Without the exclusion the engine's own folder would count against the node.
    let unfiltered = fixture
        .checkouts
        .snapshot(path, &[])
        .await
        .expect("a snapshot");
    assert!(
        unfiltered
            .paths()
            .any(|listed| listed == ".foundry/state.json")
    );

    // Putting everything back leaves no trace.
    git(
        path,
        &["checkout", "--quiet", "--", "README.md", "docs/guide.md"],
    );
    std::fs::remove_file(path.join("added.txt")).expect("the added file goes");
    write(&path.join("notes.txt"), "before\n");
    let restored = fixture
        .checkouts
        .snapshot(path, &exclude)
        .await
        .expect("a snapshot");
    assert!(changed_paths(&before, &restored).is_empty());

    // A folder that is no checkout cannot be judged; the check is skipped, not passed.
    assert!(
        fixture
            .checkouts
            .snapshot(fixture.root(), &[])
            .await
            .is_none()
    );
}

#[tokio::test]
async fn the_size_of_a_change_counts_files_and_lines() {
    let fixture = Fixture::new("size").await;
    let checkout = create(&fixture, "build-88888888").await;
    let path = &checkout.path;
    let base = checkout.cut_from.clone().expect("a new branch");

    write(&path.join("README.md"), "# widgets\nmore\nand more\n");
    write(
        &path.join("src/extra.rs"),
        "//! Extra.\nconst A: u8 = 1;\nconst B: u8 = 2;\n",
    );
    git(path, &["mv", "docs/guide.md", "docs/manual.md"]);
    write(&path.join("logo.bin"), [0u8, 159, 146, 150, 0, 1, 2, 3]);
    std::fs::remove_file(path.join("src/lib.rs")).expect("a tracked file goes");
    git(path, &["add", "-A"]);
    git(path, &["commit", "--quiet", "-m", "the change"]);
    let made = head(path);

    // Five files: one edited (+2), one new (+3), one renamed (no line), one binary (no
    // line), one deleted (-3).
    let size = fixture
        .checkouts
        .change_size(path, &base, &made)
        .await
        .expect("a size");
    assert_eq!(
        size,
        ChangeSize {
            base: base.clone(),
            commit: made.clone(),
            files: 5,
            added: 5,
            removed: 3,
        }
    );
    // The project's clone measures the same, so a size survives its worktree.
    assert_eq!(
        fixture
            .checkouts
            .change_size(fixture.source(), &base, &made)
            .await,
        Some(size)
    );
    // No change is a size of nothing; a change that cannot be read is no size at all.
    assert_eq!(
        fixture.checkouts.change_size(path, &base, &base).await,
        Some(ChangeSize {
            base: base.clone(),
            commit: base.clone(),
            files: 0,
            added: 0,
            removed: 0,
        })
    );
    assert_eq!(
        fixture
            .checkouts
            .change_size(path, &base, &"0".repeat(40))
            .await,
        None
    );
    assert_eq!(
        fixture.checkouts.change_size(path, "main", &made).await,
        None
    );
}

#[tokio::test]
async fn no_hook_of_the_repository_runs_for_the_engine() {
    let fixture = Fixture::new("hooks").await;
    let marker = fixture.root().join("hook-ran");
    let hooks = fixture.source().join(".git/hooks");
    for hook in [
        "post-checkout",
        "reference-transaction",
        "post-index-change",
        "pre-auto-gc",
        "post-merge",
    ] {
        let script = hooks.join(hook);
        write(
            &script,
            format!("#!/bin/sh\necho {hook} >> '{}'\n", marker.display()),
        );
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755))
            .expect("executable");
    }

    // The engine fetches, cuts a branch, adds a worktree, reads it and removes it.
    fixture.advance_main("later.txt", "later\n");
    let base = fixture
        .checkouts
        .fetch_base(&fixture.project, None)
        .await
        .expect("the base");
    let prepared = fixture
        .checkouts
        .create(NewCheckout {
            project: &fixture.project,
            identifier: "plan-99999999",
            base: None,
            start: Some(&base),
        })
        .await
        .expect("a checkout");
    let synced = create(&fixture, "plan-aaaa9999").await;
    let _ = fixture.checkouts.sample(&prepared.path).await;
    let _ = fixture.checkouts.snapshot(&prepared.path, &[]).await;
    for checkout in [&prepared, &synced] {
        fixture
            .checkouts
            .release(OwnedWorktree::of(&fixture.project, checkout))
            .await
            .expect("released");
    }
    assert!(
        !marker.exists(),
        "a hook ran for the engine: {}",
        std::fs::read_to_string(&marker).unwrap_or_default()
    );

    // The same hooks do run for a developer's git, so the check above is not vacuous.
    let by_hand = fixture.root().join("by-hand");
    git(
        fixture.source(),
        &[
            "worktree",
            "add",
            "--quiet",
            &by_hand.to_string_lossy(),
            "-b",
            "by-hand",
        ],
    );
    let ran = std::fs::read_to_string(&marker).expect("the hooks ran for a developer");
    assert!(ran.contains("post-checkout"), "{ran}");
    assert!(try_git(&by_hand, &["status", "--short"]).is_ok());
}

#[tokio::test]
async fn registered_origin_must_still_match_both_directions() {
    let f = Fixture::new("origin-check").await;
    let p = &f.project;
    f.checkouts.verify_origin(p).await.unwrap();
    git(
        &p.default_cwd,
        &["remote", "set-url", "--push", "origin", "file:///different"],
    );
    assert!(f.checkouts.verify_origin(p).await.is_err());
    git(&p.default_cwd, &["remote", "remove", "origin"]);
    assert!(f.checkouts.verify_origin(p).await.is_err());
}
