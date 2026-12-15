//! The land policy at the last reversible point. Reads may repeat. The
//! mutation itself is still sent exactly once, with the reviewed SHA.
use super::{Recorder, invalid, required};
use foundry_forge::{
    CallContext, Forge, ForgeRequest, ForgeValue, ItemRef,
    model::{CheckState, ChecksState, Mergeable},
};
use foundry_store::{self as db, RunStatus, Tx};
use serde_json::json;
use std::time::Duration;

#[derive(Debug, PartialEq)]
struct Approval {
    branch: String,
    round: String,
    gate: String,
    claim: Option<i64>,
}

fn proof(tx: &Tx<'_>, id: &str, pr: &ItemRef, head: &str) -> db::Result<Approval> {
    let run = required(tx.run(id)?, "land run")?;
    if run.pack_workflow.as_deref() != Some("land")
        || run.status != RunStatus::Running
        || run.lost_at.is_some()
    {
        return Err(invalid("Only an active land stage can merge"));
    }
    let item = required(run.item_id.as_deref(), "landing item")?;
    let project = required(
        tx.project(required(run.project_id.as_deref(), "project")?)?,
        "registration",
    )?;
    let target = format!("https://github.com/{}/pull/{}", pr.repo.path, pr.number);
    if pr.repo.host != "github.com"
        || !project.name.eq_ignore_ascii_case(&pr.repo.path)
        || !required(tx.item_change(item)?, "recorded pull request")?
            .change
            .eq_ignore_ascii_case(&target)
        || !run.inputs["change"]
            .as_str()
            .is_some_and(|s| s.eq_ignore_ascii_case(&target))
    {
        return Err(invalid(
            "The pull request is not the change recorded for this run",
        ));
    }
    let runs = tx.item_runs(item)?;
    let latest = |name: &str| {
        runs.iter()
            .rev()
            .find(|r| r.pack_workflow.as_deref() == Some(name))
    };
    let check = required(latest("stage-check"), "review round")?;
    let gate = required(latest("landgate"), "land gate")?;
    let baseline = &required(check.checkout.as_ref(), "review checkout")?["baseline"];
    let matches_target = |r: &db::Run| {
        r.inputs["change"]
            .as_str()
            .is_some_and(|s| s.eq_ignore_ascii_case(&target))
    };
    if !matches_target(check)
        || check.status != RunStatus::Completed
        || check.outcome.as_deref() != Some("approve")
        || baseline["worktree"]["status"] != "clean"
        || head.len() != 40
        || !head.bytes().all(|c| c.is_ascii_hexdigit())
        || baseline["commit"] != head
        || latest("stage-build").is_some_and(|r| r.seq > check.seq)
    {
        return Err(invalid(
            "The latest clean review must approve this exact head",
        ));
    }
    if gate.seq <= check.seq
        || gate.seq >= run.seq
        || gate.status != RunStatus::Completed
        || !matches_target(gate)
        || [gate, &run].iter().any(|r| {
            r.checkout.as_ref().is_none_or(|c| {
                c["baseline"]["worktree"]["status"] != "clean" || c["baseline"]["commit"] != head
            })
        })
    {
        return Err(invalid(
            "The land decision is stale or addresses another change",
        ));
    }
    let asks = tx.run_asks(&gate.id)?;
    let approved = if asks.is_empty() {
        gate.outcome.as_deref() == Some("land")
    } else {
        asks.iter().all(|a| {
            matches!(
                &a.closed,
                Some(db::AskClosure::Answered { answer, act })
                    if answer["decision"] == "land" && crate::runtime::operator_answer(act)
            )
        })
    };
    if !approved {
        return Err(invalid("The land gate has not approved this change"));
    }
    let branch = required(run.base_branch, "landing branch")?;
    if tx.item_landing(item)?.is_some_and(|l| l.branch != branch) {
        return Err(invalid("The landing branch changed"));
    }
    Ok(Approval {
        branch,
        round: check.id.clone(),
        gate: gate.id.clone(),
        claim: run.claim_seq,
    })
}

fn approved(rec: &Recorder, id: &str, pr: &ItemRef, head: &str) -> Result<Approval, String> {
    let (id, pr, head) = (id.to_owned(), pr.clone(), head.to_owned());
    rec.writer
        .transact(move |tx| proof(tx, &id, &pr, &head))
        .map_err(|e| e.to_string())
}

#[derive(Debug, PartialEq)]
enum Verdict {
    Ready,
    Wait,
    Block,
}
fn checks(c: &ChecksState) -> Verdict {
    if c.approval_pending
        || matches!(c.summary.state, CheckState::Gated | CheckState::Red)
        || c.required
            .as_ref()
            .is_some_and(|r| matches!(r.summary.state, CheckState::Red | CheckState::Gated))
    {
        return Verdict::Block;
    }
    if c.runs_pending
        || c.summary.state != CheckState::Green
        || c.required
            .as_ref()
            .is_none_or(|r| !matches!(r.summary.state, CheckState::Green | CheckState::None))
        || !c
            .units
            .iter()
            .any(|u| u.native_result.as_deref() == Some("success"))
    {
        return Verdict::Wait;
    }
    Verdict::Ready
}
fn terraform(path: &str) -> bool {
    let name = path.to_ascii_lowercase();
    [
        ".tf",
        ".tf.json",
        ".tfvars",
        ".tfvars.json",
        ".hcl",
        ".tftpl",
        ".tftest.json",
        ".tfmock.json",
    ]
    .iter()
    .any(|extension| name.ends_with(extension))
}

async fn remote(
    forge: &dyn Forge,
    pr: &ItemRef,
    head: &str,
    branch: &str,
) -> Result<Verdict, String> {
    let ctx = CallContext::new();
    let result = forge
        .call(
            ForgeRequest::ChecksState {
                item: pr.clone(),
                revision: Some(head.into()),
            },
            &ctx,
        )
        .await;
    let Ok(ForgeValue::ChecksState(c)) = result.outcome else {
        return Ok(Verdict::Wait);
    };
    if c.item != *pr || c.revision != head {
        return Err("Check evidence changed revision".into());
    }
    match checks(&c) {
        Verdict::Block => return Err("Project checks failed or require approval".into()),
        Verdict::Wait => return Ok(Verdict::Wait),
        Verdict::Ready => {}
    }
    let files = forge
        .call(ForgeRequest::PrFiles { item: pr.clone() }, &ctx)
        .await;
    let Ok(ForgeValue::PrFiles(files)) = files.outcome else {
        return Ok(Verdict::Wait);
    };
    if files.item != *pr || files.head_revision != head {
        return Err("File list changed revision".into());
    }
    if files
        .files
        .iter()
        .any(|f| terraform(&f.path) || f.previous_path.as_deref().is_some_and(terraform))
        && !c.units.iter().any(|u| {
            u.unit.name == "foundry/terraform" && u.native_result.as_deref() == Some("success")
        })
    {
        return Err("Terraform changes need a passing foundry/terraform check on this head".into());
    }
    let reply = forge
        .call(ForgeRequest::PrMergeState { item: pr.clone() }, &ctx)
        .await;
    let Ok(ForgeValue::PrMergeState(m)) = reply.outcome else {
        return Ok(Verdict::Wait);
    };
    if m.item != *pr
        || m.head_revision != head
        || m.base_branch != branch
        || m.behind != 0
        || m.mergeable == Mergeable::Conflict
    {
        return Err("Head or base changed, or the branch needs a fresh review".into());
    }
    Ok(if m.mergeable == Mergeable::Clean {
        Verdict::Ready
    } else {
        Verdict::Wait
    })
}
pub(super) async fn authorize(
    rec: &Recorder,
    id: &str,
    pr: &ItemRef,
    head: &str,
    forge: &dyn Forge,
) -> Result<(), String> {
    let result = async {
        let first = approved(rec, id, pr, head)?;
        for delay in [0, 3, 10] {
            if delay > 0 {
                tokio::time::sleep(Duration::from_secs(delay)).await
            }
            if remote(forge, pr, head, &first.branch).await? == Verdict::Ready {
                if approved(rec, id, pr, head)? != first {
                    return Err("Landing claim or approval changed during checks".to_owned());
                }
                return Ok(first);
            }
        }
        Err(
            "Missing, pending or unreadable project checks or merge state after three reads"
                .to_owned(),
        )
    }
    .await;
    let data = match &result {
        Ok(p) => json!({
            "ready": true, "head": head, "reviewRun": p.round,
            "gateRun": p.gate, "branch": p.branch
        }),
        Err(reason) => json!({"ready": false, "reason": reason}),
    };
    let event = db::NewEvent::new("merge_preflight")
        .run(id)
        .node(&rec.node)
        .data(data);
    rec.writer
        .transact(move |tx| tx.append_event(event).map(|_| ()))
        .map_err(|_| "Cannot record merge preflight".to_owned())?;
    result.map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;
    use foundry_forge::testing::FakeGithub;
    #[tokio::test]
    async fn terraform_requires_the_dedicated_success_on_this_revision() {
        use foundry_forge::testing::FileSeed;
        let gh = FakeGithub::start().await.unwrap();
        let name = "acme/demo";
        let pr = ItemRef::new(
            gh.repo(name),
            gh.pull(name, "reviewer", "feature", "change", ""),
        );
        let head = gh.head_of(name, pr.number);
        gh.set_files(
            name,
            pr.number,
            &[FileSeed::modified("network/main.tf", "+change")],
        );
        gh.status(name, &head, "lint", "success");
        let forge = gh.forge().unwrap();
        let read = || remote(forge.as_ref(), &pr, &head, "main");
        assert!(read().await.unwrap_err().contains("foundry/terraform"));
        gh.status(name, &head, "foundry/terraform", "success");
        assert_eq!(read().await.unwrap(), Verdict::Ready);
        for name in [
            "main.tf.json",
            "x.tfvars",
            "Y.TFVARS.JSON",
            ".terraform.lock.hcl",
            "test.tftest.hcl",
        ] {
            assert!(terraform(name));
        }
        assert!(!terraform("main.tf.md"));
    }
    #[tokio::test]
    async fn only_completed_checks_with_an_actual_success_count() {
        let gh = FakeGithub::start().await.unwrap();
        let name = "acme/demo";
        let repo = gh.repo(name);
        let pr = ItemRef::new(repo, gh.pull(name, "reviewer", "feature", "change", ""));
        let head = gh.head_of(name, pr.number);
        let client = gh.client().unwrap();
        let state = || async { client.checks_state(&pr, None).await.unwrap() };
        assert_eq!(checks(&state().await), Verdict::Wait);
        gh.check_run(
            name,
            &head,
            "optional",
            "completed",
            Some("skipped"),
            "ci",
            1,
        );
        assert_eq!(checks(&state().await), Verdict::Wait);
        gh.status(name, &head, "suite", "success");
        assert_eq!(checks(&state().await), Verdict::Ready);
        gh.require_checks(name, "main", &["integration"]);
        assert_eq!(checks(&state().await), Verdict::Wait);
        gh.status(name, &head, "integration", "success");
        let mut good = state().await;
        assert_eq!(checks(&good), Verdict::Ready);
        good.runs_pending = true;
        assert_eq!(checks(&good), Verdict::Wait);
        good.runs_pending = false;
        good.approval_pending = true;
        assert_eq!(checks(&good), Verdict::Block);
        good.approval_pending = false;
        good.required = None;
        assert_eq!(checks(&good), Verdict::Wait);
        gh.status(name, &head, "suite", "failure");
        assert_eq!(checks(&state().await), Verdict::Block);
    }
}
