//! Execution of admitted starts. Git work and provider calls never hold SQLite transactions.
use super::{Engine, Installation, host::Journal, invalid, required};
use foundry_dag::{Dag, Error};
use foundry_git as git;
use foundry_runner::{
    FailureClass, HostCli, ProviderFailure, RunContext, Runner, step_env::StepSecrets,
    template::NodeOutput,
};
use foundry_store::*;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::Arc,
};
use tokio_util::sync::CancellationToken;

// An automated PR reconciliation or a command from a step cannot grant an identity.
// The sync service records validated owner comments under the github-issue actor.
pub(super) fn operator_answer(act: &Act) -> bool {
    act.from_run.is_none()
        && matches!(act.via.as_str(), "cli" | "api")
        && !matches!(&act.by,Some(Actor::Declared(by)) if by=="forge-sync")
}

fn registered(p: &Installation) -> git::Project {
    git::Project {
        name: p.project.name.clone(),
        repository_url: p.project.repository_url.clone(),
        default_cwd: p.project.default_cwd.clone().into(),
        default_branch: p.project.default_branch.clone(),
    }
}

/// Services injected by the executable. No process environment is inherited implicitly.
pub struct Runtime {
    /// Data root.
    pub home: PathBuf,
    /// Checkout provider.
    pub git: Arc<dyn git::Checkouts>,
    /// Configured launcher.
    pub runner: Runner,
    /// How a step calls the host.
    pub cli: HostCli,
    /// Allowlisted non-secret variables.
    pub base: BTreeMap<String, String>,
    /// Credentials to consider in step_env.
    pub secrets: StepSecrets,
}
struct Owner<'a>(&'a Engine, String);
impl Drop for Owner<'_> {
    fn drop(&mut self) {
        if let Ok(mut a) = self.0.active.lock() {
            a.remove(&self.1);
        }
    }
}

/// Reference workflows/src/executor-shared.ts and dag/run-terminal.ts. Only a group
/// consisting entirely of provider limits can wait. Sample jitter once per failure.
fn deadline(roots: &[Option<ProviderFailure>], now: &str) -> Option<String> {
    let now = clock::to_unix_ms(now)?;
    let mut latest = now;
    for root in roots {
        let f = root.as_ref()?;
        let reported = f.reset_at.as_deref().and_then(clock::to_unix_ms);
        let reset = match f.class {
            FailureClass::QuotaExhausted => reported?,
            FailureClass::RateLimited => reported.filter(|at| *at > now).unwrap_or_else(|| {
                now + 300_000 + (uuid::Uuid::new_v4().as_u128() % 600_001) as i64
            }),
            _ => return None,
        };
        latest = latest.max(reset);
    }
    (latest > now)
        .then(|| clock::from_unix_ms(latest))
        .flatten()
}
impl Engine {
    /// Recover abandoned work on process startup. A lost run can only run after resume.
    pub fn recover(&self) -> Result<Vec<Run>> {
        self.store.transact(|tx| tx.mark_running_runs_lost())
    }
    /// Release elapsed usage holds only and re-claim the paused runs whose resets passed.
    pub fn wake(&self) -> Result<Vec<Run>> {
        let e = self.clone();
        self.store.transact(move |tx| {
            for h in tx.active_holds()? {
                if h.kind == HoldKind::Usage
                    && h.lifts_at.as_deref().is_some_and(|at| at <= tx.now())
                {
                    tx.lift_hold(&h.id, "engine")?;
                }
            }
            if !tx.active_holds()?.iter().any(|h| h.kind == HoldKind::Usage) {
                for r in tx.live_runs()? {
                    if r.status == RunStatus::Paused
                        && r.wait
                            .as_ref()
                            .and_then(|w| w["resumeAt"].as_str())
                            .is_some_and(|at| at <= tx.now())
                    {
                        e.resume_in(tx, &r.id)?;
                    }
                }
            }
            e.drain(tx)?;
            Ok(tx
                .live_runs()?
                .into_iter()
                .filter(|r| {
                    matches!(r.status, RunStatus::Pending | RunStatus::Running)
                        && r.lost_at.is_none()
                })
                .collect())
        })
    }
    /// True while the scheduler has a local owner for the run.
    pub fn executing(&self, id: &str) -> bool {
        self.active.lock().is_ok_and(|a| a.contains_key(id))
    }
    /// Prepare a pending worktree or continue an explicitly resumed run, and execute one pass.
    pub async fn execute(&self, rt: &Runtime, id: &str) -> Result<Run> {
        let token = CancellationToken::new();
        {
            let mut active = self
                .active
                .lock()
                .map_err(|_| invalid("registry unavailable"))?;
            if active.contains_key(id) {
                return Err(invalid("run already active"));
            }
            active.insert(id.into(), token.clone());
        }
        let _owner = Owner(self, id.into());
        let run = required(self.store.reader()?.run(id)?, "run")?;
        if run.lost_at.is_some() || !matches!(run.status, RunStatus::Pending | RunStatus::Running) {
            return Err(invalid("run needs explicit resume"));
        }
        let p = self.project(required(run.project_id.as_deref(), "project")?)?;
        let run = if run.status == RunStatus::Pending {
            match self.prepare(rt, &p, &run).await {
                Ok(r) => r,
                Err(e) => {
                    let id = id.to_owned();
                    let reason = e.to_string();
                    return self.store.transact(move |tx| {
                        let current = required(tx.run(&id)?, "run")?;
                        if current.status != RunStatus::Pending {
                            return Ok(current);
                        }
                        tx.refuse_pending(&id, "preparation", &reason, json!({"reason":reason}))
                    });
                }
            }
        } else {
            run
        };
        let result = self.pass(rt, &p, &run, token).await;
        match result {
            Ok(r) => Ok(r),
            Err(err) => self.fail(rt, &run, Error::Host(err.to_string())),
        }
    }
    async fn prepare(&self, rt: &Runtime, p: &Installation, r: &Run) -> Result<Run> {
        let project = registered(p);
        rt.git
            .verify_origin(&project)
            .await
            .map_err(|_| invalid("Cannot verify the registered repository origin"))?;
        let w = self.workflow(&r.workflow)?;
        for input in w.inputs.iter().flatten() {
            if input.required
                && !r
                    .inputs
                    .as_object()
                    .is_some_and(|o| o.contains_key(&input.name))
            {
                return Err(invalid(format!("Missing required input '{}'", input.name)));
            }
        }
        let mut base = None;
        let mut cut = None;
        let checkout = if let Some(h) = r.checkout.as_ref().and_then(|v| v.get("handoff")) {
            let handoff: git::Handoff = serde_json::from_value(h.clone())?;
            let src = required(self.store.reader()?.run(&handoff.run_id)?, "earlier run")?;
            if src.project_id != r.project_id || src.item_id != r.item_id {
                return Err(invalid("checkout belongs to another item"));
            }
            let asking = self
                .store
                .reader()?
                .start(&r.id)?
                .is_some_and(|s| matches!(s.cause, StartCause::AsksSettled { .. }))
                .then_some(git::AskingRun {
                    run_id: &src.id,
                    workflow: &src.workflow,
                });
            base = src.base_branch;
            cut = src
                .checkout
                .as_ref()
                .and_then(|v| v["cut_from"].as_str())
                .map(str::to_string);
            rt.git
                .resume(git::ResumeCheckout {
                    project: &project,
                    handoff: &handoff,
                    worktree: src.working_path.as_deref().map(Path::new),
                    asking,
                })
                .await
        } else {
            let landing = {
                let reader = self.store.reader()?;
                if let Some(id) = &r.item_id
                    && let Some(i) = reader.item(id)?
                {
                    reader.resolve_landing(&i)?.map(|l| l.branch)
                } else {
                    None
                }
            };
            let identifier = git::run_identifier(&w.name, &r.id);
            let branch = landing
                .as_deref()
                .or_else(|| r.inputs["land_on"].as_str().filter(|s| !s.is_empty()));
            rt.git
                .create(git::NewCheckout {
                    project: &project,
                    identifier: &identifier,
                    base: branch,
                    start: None,
                })
                .await
        }
        .map_err(|e| invalid(e.to_string()))?;
        for key in &w.file_setting_reads {
            if let Some(path) = r
                .inputs
                .get(key)
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                && !checkout.path.join(path).is_file()
            {
                return Err(invalid(format!(
                    "setting '{key}' names file '{path}', which is missing"
                )));
            }
        }
        let mut data = json!(checkout);
        if cut.is_some() {
            data["cut_from"] = json!(cut)
        }
        let id = r.id.clone();
        let dir = rt.home.join("runs").join(&id).join("artifacts");
        tokio::fs::create_dir_all(&dir).await?;
        let (installed, run_dir, expected) = (
            self.pack.dir.clone(),
            rt.home.join("runs").join(&id),
            self.source_digest.clone(),
        );
        tokio::task::spawn_blocking(move || {
            super::source::capture(&installed, &run_dir, &expected)
        })
        .await
        .map_err(|_| invalid("Workflow capture stopped"))??;
        data["sourceSha256"] = json!(self.source_digest);
        let sample = rt.git.sample(&checkout.path).await;
        data["baseline"] = json!(
            git::record_sample(sample, &id, &dir, data["cut_from"].as_str())
                .map_err(|e| invalid(e.to_string()))?
        );
        self.store.transact(move |tx| {
            tx.claim_checkout(
                &id,
                &checkout.path.to_string_lossy(),
                &checkout.branch,
                checkout.base_branch.as_deref().or(base.as_deref()),
                data,
            )
        })
    }
    async fn pass(
        &self,
        rt: &Runtime,
        p: &Installation,
        r: &Run,
        cancel: CancellationToken,
    ) -> Result<Run> {
        let expected = required(
            r.checkout.as_ref().and_then(|v| v["sourceSha256"].as_str()),
            "workflow capture digest",
        )?
        .to_owned();
        let run_dir = rt.home.join("runs").join(&r.id);
        let staged =
            tokio::task::spawn_blocking(move || super::source::restore(&run_dir, &expected))
                .await
                .map_err(|_| invalid("Workflow restore stopped"))??;
        let w = required(staged.workflow(&r.workflow), "captured workflow")?;
        rt.git
            .verify_origin(&registered(p))
            .await
            .map_err(|_| invalid("Cannot verify the registered repository origin"))?;
        let cwd = Path::new(required(r.working_path.as_deref(), "working path")?);
        if !cwd.is_dir() {
            return Err(invalid("Recorded worktree is gone"));
        }
        let path = rt.home.join("runs").join(&r.id);
        let mut ctx = RunContext::new(&r.id, cwd, path.join("artifacts"));
        ctx.state_dir = Some(path.join("state"));
        ctx.log_dir = Some(path.join("logs"));
        for dir in [&ctx.state_dir, &ctx.log_dir].into_iter().flatten() {
            tokio::fs::create_dir_all(dir).await?;
        }
        ctx.host = rt.cli.clone();
        ctx.base_branch = r.base_branch.clone().unwrap_or_default();
        ctx.repository =
            json!({"repo":{"host":p.wiring.project.host,"path":p.wiring.project.path}}).into();
        ctx.inputs = Some(
            r.inputs
                .as_object()
                .into_iter()
                .flatten()
                .map(|(k, v)| (k.clone(), v.clone().into()))
                .collect(),
        );
        let answered = if let Some(Start {
            cause: StartCause::AsksSettled { run_id },
            ..
        }) = self.store.reader()?.start(&r.id)?
        {
            self.store
                .reader()?
                .run_asks(&run_id)?
                .iter()
                .any(|a| matches!(&a.closed, Some(AskClosure::Answered { act,.. }) if operator_answer(act)))
        } else {
            false
        };
        let host = Journal {
            engine: self,
            runtime: rt,
            project: p,
            run: r,
            answered,
            errors: Default::default(),
        };
        let mut dag = Dag::new(&staged, &rt.runner, &host);
        dag.cancel = cancel;
        for node in self.store.reader()?.node_invocations(&r.id)? {
            if node.status == "completed" {
                let mut out = NodeOutput::text(node.result.unwrap_or_default());
                out.structured_output = node.structured_output.map(Into::into);
                out.declared_output_paths = foundry_pack::expr::declared_output_paths(
                    w.node(&node.node_id).and_then(|n| n.output_format.as_ref()),
                );
                dag.prior.insert(node.node_id, out);
            } else {
                dag.prior.remove(&node.node_id);
            }
        }
        match dag.run(w, ctx).await {
            Ok(result) => {
                let end = rt
                    .git
                    .ended(git::EndedRun {
                        run_id: &r.id,
                        path: cwd,
                        branch: r.branch.as_deref(),
                    })
                    .await;
                let sample = rt.git.sample(cwd).await;
                let size = if let (Some(base), Some(to)) = (
                    r.checkout.as_ref().and_then(|v| v["cut_from"].as_str()),
                    git::end_commit(&sample),
                ) {
                    rt.git.change_size(cwd, base, &to).await.map(|s| json!(s))
                } else {
                    None
                };
                self.complete_from(r, result, Some(end), size, w)
            }
            Err(err) => self.fail(rt, r, err),
        }
    }
    fn fail(&self, rt: &Runtime, r: &Run, err: Error) -> Result<Run> {
        let provider = rt.runner.config().models.default_provider().to_owned();
        let (id, claim) = (r.id.clone(), r.claim_seq);
        self.store.transact(move|tx|{
            let current=required(tx.run(&id)?,"run")?;
            if current.status!=RunStatus::Running || current.claim_seq!=claim || current.lost_at.is_some(){return Ok(current)}
            if let Error::Nodes{roots,..}=&err && let Some(at)=deadline(roots,tx.now()){
                let h=tx.set_hold(NewHold{scope:HoldScope::Installation,kind:HoldKind::Usage,reason:"Provider usage limit".into(),by:"engine".into(),lifts_at:Some(at.clone())})?;
                let node=tx.node_invocations(&id)?.iter().rev().find(|n|n.status=="failed").map(|n|n.node_id.clone());
                return tx.pause_run(&id,json!({"kind":"usage_limit","since":tx.now(),"resumeAt":at,"provider":provider,"holdId":h.id,"node":node}))
            }
            let mut end=RunEnd::new(if matches!(err,Error::Cancelled){RunStatus::Cancelled}else{RunStatus::Failed});
            end.error=Some(err.to_string());
            tx.end_run(&id,end)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_a_future_limit_of_all_roots_can_pause_a_run() {
        let now = "2026-01-01T00:00:00.000Z";
        let later = "2026-01-01T02:00:00.000Z";
        let mut f = ProviderFailure::new(FailureClass::QuotaExhausted, "quota");
        assert!(deadline(&[Some(f.clone())], now).is_none());
        f.reset_at = Some(later.into());
        assert_eq!(deadline(&[Some(f.clone())], now).as_deref(), Some(later));
        assert!(deadline(&[Some(f.clone()), None], now).is_none());
        assert!(deadline(&[Some(f.clone())], later).is_none());
        f.class = FailureClass::RateLimited;
        let reset = deadline(&[Some(f)], later).unwrap();
        let delta = clock::to_unix_ms(&reset).unwrap() - clock::to_unix_ms(later).unwrap();
        assert!((300000..=900000).contains(&delta));
    }
}

#[test]
fn automatic_and_step_answers_cannot_grant_identities() {
    assert!(!operator_answer(&Act::via("cli").by_declared("forge-sync")));
    assert!(!operator_answer(&Act::via("cli").from_run("r", "node")));
    assert!(!operator_answer(&Act::via("engine")));
    assert!(operator_answer(&Act::via("api")));
    assert!(operator_answer(&Act::via("cli")));
    assert!(operator_answer(
        &Act::via("cli").by_declared("github-issue")
    ));
}
