use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::checkouts::SharedWorktrees;
use crate::error::{Error, RefusalKind, Result};
use crate::project::Project;
use crate::worktree::{Checkout, short};

/// The branch and commit a run ended on, handed to the stage that follows (`checkout:
/// ended-run` or `asking-run`). Stored as the reference stores it: `{ runId, branch, commit }`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Handoff {
    /// The run that handed its checkout on.
    #[serde(rename = "runId")]
    pub run_id: String,
    /// The branch its worktree was on.
    pub branch: String,
    /// The commit it ended on.
    pub commit: String,
}

/// What a run left when it ended: a checkout to hand on, or why there is none. Stored as
/// the reference stores it: `{ "handoff": {...} }` or `{ "refused": "..." }`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EndedCheckout {
    /// The checkout the next stage takes.
    Handoff(Handoff),
    /// Why the run left no checkout to take.
    Refused(String),
}

/// A run that just ended, for reading what it left.
#[derive(Debug, Clone, Copy)]
pub struct EndedRun<'a> {
    /// The run's id.
    pub run_id: &'a str,
    /// The working tree it ran in.
    pub path: &'a Path,
    /// The branch recorded for that working tree.
    pub branch: Option<&'a str>,
}

/// A start that takes the checkout another run handed on.
#[derive(Debug, Clone, Copy)]
pub struct ResumeCheckout<'a> {
    /// The project both runs work on.
    pub project: &'a Project,
    /// What the earlier run handed on.
    pub handoff: &'a Handoff,
    /// The working tree recorded for that run. `None` when no record survives: the branch's
    /// usual place is looked at instead.
    pub worktree: Option<&'a Path>,
    /// Set when the start follows settled asks (`checkout: asking-run`): the worktree itself
    /// must still be there, and is never made again from the branch.
    pub asking: Option<AskingRun<'a>>,
}

/// The run whose asks, once answered, caused a start.
#[derive(Debug, Clone, Copy)]
pub struct AskingRun<'a> {
    /// The run that left the asks.
    pub run_id: &'a str,
    /// Its workflow, named in the refusal so the operator knows what to run again.
    pub workflow: &'a str,
}

/// Whether a recorded hand-off can still be taken.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HandoffState {
    /// The branch is on the recorded commit. `worktree` is the working tree to reuse; `None`
    /// means it is gone and the branch will be checked out again at its usual place.
    Holds {
        /// The worktree still in place.
        worktree: Option<PathBuf>,
    },
    /// The start must be refused, with this reason.
    Refused(String),
}

impl SharedWorktrees {
    /// What the run left: its worktree's branch and the commit it ended on. Read when the
    /// run completes, before anything else can move the checkout. Never an error: a checkout
    /// that cannot be handed on is a refusal the engine records on the start that wanted it.
    pub(crate) async fn ended_checkout(&self, run: EndedRun<'_>) -> EndedCheckout {
        let id = run.run_id;
        let path = run.path.display();
        if !run.path.exists() {
            return EndedCheckout::Refused(format!(
                "the worktree run '{id}' worked in at '{path}' is gone"
            ));
        }
        let Some(branch) = run.branch else {
            return EndedCheckout::Refused(format!(
                "the worktree of run '{id}' at '{path}' has no recorded branch"
            ));
        };
        let unreadable = |error: crate::error::GitError| {
            EndedCheckout::Refused(format!(
                "the checkout of run '{id}' at '{path}' could not be read: {error}"
            ))
        };
        let current = match self.current_branch(run.path).await {
            Ok(current) => current,
            Err(error) => return unreadable(error),
        };
        let commit = match self.head_commit(run.path).await {
            Ok(commit) => commit,
            Err(error) => return unreadable(error),
        };
        if current.as_deref() != Some(branch) {
            let on = match &current {
                Some(other) => format!("'{other}'"),
                None => "a detached HEAD".to_owned(),
            };
            return EndedCheckout::Refused(format!(
                "the worktree of run '{id}' at '{path}' is on {on}, not its branch '{branch}'"
            ));
        }
        EndedCheckout::Handoff(Handoff {
            run_id: id.to_owned(),
            branch: branch.to_owned(),
            commit,
        })
    }

    /// Whether the hand-off still holds: the worktree is there (or, for a hand-off that does
    /// not follow asks, its branch at least), on the recorded branch, and the branch is on
    /// the recorded commit. Nothing is changed.
    pub(crate) async fn check_handoff(&self, request: ResumeCheckout<'_>) -> Result<HandoffState> {
        let project = request.project;
        let repo = self.checkout_of(project)?;
        let handoff = request.handoff;
        let id = &handoff.run_id;
        let branch = &handoff.branch;
        let recorded = match request.worktree {
            Some(path) => path.to_path_buf(),
            None => self.layout.worktree(project, branch),
        };
        let refused = |reason: String| Ok(HandoffState::Refused(reason));

        if let Some(asking) = request.asking
            && !recorded.exists()
        {
            return refused(format!(
                "the worktree at '{}' that holds the checkout run '{}' left is gone, so it cannot be handed over; its hand-off is refused. Run '{}' again on the item.",
                recorded.display(),
                asking.run_id,
                asking.workflow
            ));
        }

        let worktree = if recorded.exists() {
            let actual = match self.current_branch(&recorded).await {
                Ok(actual) => actual,
                Err(error) => {
                    return refused(format!(
                        "Cannot adopt run '{id}': its worktree at '{}' could not be read: {error}",
                        recorded.display()
                    ));
                }
            };
            if actual.as_deref() != Some(branch.as_str()) {
                return refused(format!(
                    "Cannot adopt run '{id}': its worktree at '{}' was recorded on branch '{branch}' but is now on '{}'. Restore the recorded branch or start a fresh run.",
                    recorded.display(),
                    actual.as_deref().unwrap_or("detached HEAD")
                ));
            }
            Some(recorded)
        } else {
            None
        };

        // Every worktree of a repository shares its branches, so the tip read in the
        // repository is the one a reused worktree has checked out.
        let tip = match self.branch_tip(repo, branch).await {
            Ok(Some(tip)) => tip,
            Ok(None) if worktree.is_none() => {
                return refused(format!(
                    "Cannot adopt run '{id}': neither its worktree nor its branch '{branch}' still exists. There is nothing left to continue \u{2014} start a fresh run."
                ));
            }
            Ok(None) => {
                return refused(format!(
                    "Branch '{branch}' that run '{id}' handed on could not be read: it names no commit; its hand-off is refused."
                ));
            }
            Err(error) => {
                return refused(format!(
                    "Branch '{branch}' that run '{id}' handed on could not be read: {error}; its hand-off is refused."
                ));
            }
        };
        if tip != handoff.commit {
            return refused(format!(
                "Branch '{branch}' is at {} but run '{id}' ended at {}; its hand-off is refused.",
                short(&tip),
                short(&handoff.commit)
            ));
        }
        Ok(HandoffState::Holds { worktree })
    }

    /// Lay out the checkout a hand-off names: the worktree the earlier run left, or its
    /// branch checked out again when that worktree is gone. Refused when the hand-off no
    /// longer holds, so a start never runs on work it was not handed and never falls back
    /// to the base branch.
    pub(crate) async fn resume_checkout(&self, request: ResumeCheckout<'_>) -> Result<Checkout> {
        let branch = &request.handoff.branch;
        match self.check_handoff(request).await? {
            HandoffState::Refused(reason) => {
                Err(Error::refused(RefusalKind::HandoffRefused, reason))
            }
            HandoffState::Holds {
                worktree: Some(path),
            } => {
                let repo = self.checkout_of(request.project)?;
                match self.adopt_existing(repo, &path, branch).await? {
                    Some(checkout) => Ok(checkout),
                    None => Err(Error::refused(
                        RefusalKind::HandoffRefused,
                        format!(
                            "Cannot adopt run '{}': '{}' is no longer a worktree.",
                            request.handoff.run_id,
                            path.display()
                        ),
                    )),
                }
            }
            HandoffState::Holds { worktree: None } => {
                self.readd_branch(request.project, branch).await
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hand_offs_are_stored_as_the_reference_stores_them() {
        let handoff = Handoff {
            run_id: "run-1".to_owned(),
            branch: "foundry/task-a".to_owned(),
            commit: "a".repeat(40),
        };
        let json = serde_json::to_string(&EndedCheckout::Handoff(handoff.clone())).expect("json");
        assert_eq!(
            json,
            format!(
                r#"{{"handoff":{{"runId":"run-1","branch":"foundry/task-a","commit":"{}"}}}}"#,
                "a".repeat(40)
            )
        );
        let refused =
            serde_json::to_string(&EndedCheckout::Refused("gone".to_owned())).expect("json");
        assert_eq!(refused, r#"{"refused":"gone"}"#);
        let back: EndedCheckout = serde_json::from_str(&json).expect("a hand-off");
        assert_eq!(back, EndedCheckout::Handoff(handoff));
    }
}
