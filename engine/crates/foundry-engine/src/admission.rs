//! workflows/src/{resource-start-store,item-hold,start-limit}.ts and core/src/db/start-limits.ts.
//! Counting and recording must be in the same writer transaction, including held releases.
use super::{Engine, Installation, invalid, pack, required};
use foundry_store::*;
use serde_json::{Value, json};
use std::collections::BTreeSet;

pub(super) fn refusal(code: &str, reason: String) -> StartDecision {
    let mut d = StartDecision::new(StartStatus::Refused).because(code, &reason);
    d.refusal = Some(json!({"reason":reason}));
    d
}
fn blocked(tx: &Tx<'_>, s: &NewStart, cap: u32, omit: Option<&str>) -> Result<Option<String>> {
    let live = tx.live_runs()?;
    let branch = s
        .checkout
        .as_ref()
        .and_then(|v| v["handoff"]["branch"].as_str());
    for r in &live {
        if Some(r.id.as_str()) == omit {
            continue;
        }
        if (s.item_id.is_some() && s.item_id == r.item_id && s.workflow == r.workflow)
            || (branch.is_some()
                && s.project_id == r.project_id
                && (branch == r.branch.as_deref()
                    || branch
                        == r.checkout
                            .as_ref()
                            .and_then(|v| v["handoff"]["branch"].as_str())))
        {
            return Ok(Some(r.id.clone()));
        }
    }
    if let Some(slot) = &s.resource {
        let holders = tx
            .runs_on_resource(slot)?
            .into_iter()
            .filter(|r| Some(r.id.as_str()) != omit)
            .collect::<Vec<_>>();
        if holders.len() >= cap as usize {
            return Ok(holders.first().map(|r| r.id.clone()));
        }
    }
    Ok(None)
}
impl Engine {
    fn decision(
        &self,
        tx: &Tx<'_>,
        p: &Installation,
        s: &NewStart,
        queued: bool,
        older: bool,
    ) -> Result<StartDecision> {
        use StartStatus::*;
        let item = s
            .item_id
            .as_ref()
            .map(|id| tx.item(id))
            .transpose()?
            .flatten();
        if tx.is_held(
            s.project_id.as_deref(),
            item.as_ref().map(|i| i.key.as_str()),
        )? {
            return Ok(StartDecision::new(Held));
        }
        let cap = match s.binding.as_deref() {
            Some(b) => match p.binding(b) {
                Ok(b) => b.capacity,
                Err(e) => return Ok(refusal("binding", e.to_string())),
            },
            None => p
                .wiring
                .starts
                .iter()
                .find(|b| b.workflow == s.workflow)
                .map_or(1, |b| b.capacity),
        };
        let holder = blocked(tx, s, cap, None)?;
        let mut d = if holder.is_some() || older {
            let mut d = StartDecision::new(if !queued && s.overlap == Some(Overlap::Skip) {
                Dropped
            } else {
                Queued
            })
            .because(REASON_OVERLAP, "Resource busy");
            d.blocker_run_id = holder;
            d
        } else if tx.live_tree_count()? >= i64::from(self.settings.run_limit) {
            StartDecision::new(if !queued && s.overlap == Some(Overlap::Skip) {
                Dropped
            } else {
                Queued
            })
            .because(REASON_RUN_CAP, "Run limit reached")
        } else {
            StartDecision::new(Started)
        };
        if d.status == Dropped {
            return Ok(d);
        }
        // A queued request already owns its place in the count. Held starts own none.
        if !queued && let Some(l) = &s.limit {
            let Some(i) = item else {
                return Ok(refusal(
                    REASON_LIMIT,
                    format!(
                        "Start limit '{}' counts starts per item, and this start names no item.",
                        l.name
                    ),
                ));
            };
            let v = tx.limit_standing(&i.id, l)?;
            if v.left == 0 {
                let since = v
                    .since
                    .as_ref()
                    .map(|at| {
                        format!(
                            " since '{}' last completed at {at}",
                            v.reset_on.as_deref().unwrap_or("the reset")
                        )
                    })
                    .unwrap_or_default();
                let reason = format!(
                    "Start limit '{}' reached on item '{}': {} of {} starts used{since}. An asks-settled binding that grants '{}' allows one more.",
                    v.name,
                    i.key,
                    v.used,
                    v.starts + v.granted,
                    v.name
                );
                d = refusal(REASON_LIMIT, reason);
                if let Some(value) = &mut d.refusal {
                    value["limit"] = json!({"name":v.name,"starts":v.starts,"granted":v.granted,"used":v.used,"resetOn":v.reset_on,"since":v.since});
                }
            }
        }
        if let Some(reason) = s.checkout.as_ref().and_then(|v| v["refused"].as_str()) {
            return Ok(refusal("checkout", reason.to_owned()));
        }
        Ok(d)
    }
    pub(super) fn submit(&self, tx: &Tx<'_>, p: &Installation, mut s: NewStart) -> Result<Start> {
        let older = s.resource.is_some()
            && tx
                .starts_in(StartStatus::Queued)?
                .iter()
                .any(|q| q.resource == s.resource);
        if s.status != StartStatus::Refused {
            let d = self.decision(tx, p, &s, false, older)?;
            s.status = d.status;
            s.reason_code = d.reason_code;
            s.reason = d.reason;
            s.refusal = d.refusal;
            s.blocker_run_id = d.blocker_run_id;
        }
        let row = tx.record_start(s)?;
        self.admit(tx, p, &row)?;
        Ok(row)
    }
    fn admit(&self, tx: &Tx<'_>, p: &Installation, s: &Start) -> Result<()> {
        if s.status != StartStatus::Started {
            return Ok(());
        }
        let w = self.workflow(&s.workflow)?;
        let mut inputs = p.wiring.run_settings();
        for field in w.inputs.iter().flatten() {
            if let Some(value) = &field.default {
                inputs.insert(field.name.clone(), value.clone());
            }
        }
        for setting in &p.wiring.settings {
            if let Some(v) = &setting.value {
                inputs.insert(setting.name.clone(), json!(v));
            }
        }
        inputs.extend(s.inputs.as_object().cloned().unwrap_or_default());
        let mut history = None;
        for field in w.inputs.iter().flatten() {
            if let Some(source) = &field.result_of
                && !inputs.contains_key(&field.name)
            {
                if history.is_none() {
                    history = Some(match &s.item_id {
                        Some(id) => tx.item_runs(id)?,
                        None => vec![],
                    })
                }
                let value = history
                    .iter()
                    .flatten()
                    .filter(|r| r.workflow == *source && r.status == RunStatus::Completed)
                    .max_by_key(|r| (&r.completed_at, r.seq))
                    .and_then(super::dispatch::returned)
                    .cloned()
                    .unwrap_or(Value::Null);
                inputs.insert(field.name.clone(), value);
            }
        }
        tx.create_run(NewRun {
            id: Some(s.id.clone()),
            project_id: s.project_id.clone(),
            item_id: s.item_id.clone(),
            parent_run_id: None,
            workflow: w.qualified.clone(),
            pack: Some(self.pack.key.clone()),
            pack_workflow: Some(w.name.clone()),
            observer: w.observes,
            inputs: Value::Object(inputs),
            checkout: s.checkout.clone(),
            working_path: None,
            branch: None,
            base_branch: None,
            started_at: None,
        })?;
        Ok(())
    }
    pub(super) fn drain(&self, tx: &Tx<'_>) -> Result<Vec<Start>> {
        let mut changed = vec![];
        let mut busy = BTreeSet::new();
        for s in tx.waiting_starts()? {
            let p = self.project(required(s.project_id.as_deref(), "start project")?)?;
            let mut request = NewStart::new(&s.workflow, s.cause.clone(), s.status);
            request.item_id = s.item_id.clone();
            request.project_id = s.project_id.clone();
            request.binding = s.binding.clone();
            request.resource = s.resource.clone();
            request.overlap = s.overlap;
            request.limit = s.limit.clone();
            request.checkout = s.checkout.clone();
            let older = s.resource.as_ref().is_some_and(|r| busy.contains(r));
            let d = self.decision(tx, &p, &request, s.status == StartStatus::Queued, older)?;
            if d.status == StartStatus::Queued
                && let Some(r) = &s.resource
            {
                busy.insert(r.clone());
            }
            if s.status == d.status {
                continue;
            }
            let row = tx.decide_start(&s.id, d)?;
            self.admit(tx, &p, &row)?;
            changed.push(row);
        }
        Ok(changed)
    }
    /// Re-evaluate the FIFO queue, allowing independent resources to proceed.
    pub fn pump(&self) -> Result<Vec<Start>> {
        let e = self.clone();
        self.store.transact(move |tx| e.drain(tx))
    }
    /// Stop new starts without cancelling any active run.
    pub fn hold(&self, h: NewHold) -> Result<Hold> {
        if let HoldScope::Project { project_id } | HoldScope::Item { project_id, .. } = &h.scope {
            self.project(project_id)?;
        }
        self.store.transact(move |tx| tx.set_hold(h))
    }
    /// Release a named operator hold only. Remaining holds are evaluated inside the write.
    pub fn lift(&self, id: &str, by: &str) -> Result<(Hold, usize)> {
        let (e, id, by) = (self.clone(), id.to_owned(), by.to_owned());
        self.store.transact(move |tx| {
            let h = required(tx.hold(&id)?, "hold")?;
            if h.kind != HoldKind::Operator {
                return Err(invalid("usage hold is released at reset"));
            }
            tx.lift_hold(&id, &by)?;
            let held = tx.starts_in(StartStatus::Held)?;
            let changed = e.drain(tx)?;
            let count = changed
                .iter()
                .filter(|s| s.status != StartStatus::Held && held.iter().any(|a| a.id == s.id))
                .count();
            Ok((required(tx.hold(&id)?, "hold")?, count))
        })
    }
    /// Resume a failed, lost or paused run after checking slot, working path and global cap.
    pub fn resume(&self, id: &str) -> Result<Run> {
        let (e, id) = (self.clone(), id.to_owned());
        self.store.transact(move |tx| e.resume_in(tx, &id))
    }
    pub(super) fn resume_in(&self, tx: &Tx<'_>, id: &str) -> Result<Run> {
        let r = required(tx.run(id)?, "run")?;
        let p = self.project(required(r.project_id.as_deref(), "project")?)?;
        if !matches!(r.status, RunStatus::Failed | RunStatus::Paused)
            && !(r.status == RunStatus::Running && r.lost_at.is_some())
        {
            return Err(invalid(format!(
                "Cannot resume run with status '{}'",
                r.status.as_str()
            )));
        }
        if r.working_path.as_deref().is_none_or(str::is_empty) {
            return Err(invalid("Run has no prepared checkout to resume"));
        }
        if let Some(wait) = &r.wait
            && wait["resumeAt"].as_str().is_some_and(|v| v > tx.now())
        {
            return Err(invalid("provider reset still pending"));
        }
        if !r.status.is_live() && tx.live_tree_count()? >= i64::from(self.settings.run_limit) {
            return Err(invalid("Run limit reached"));
        }
        if let Some(s) = tx.start(id)? {
            let mut n = NewStart::new(&r.workflow, s.cause, s.status);
            n.resource = s.resource;
            n.item_id = r.item_id.clone();
            n.project_id = r.project_id.clone();
            let cap = s
                .binding
                .as_ref()
                .map(|b| p.binding(b).map(|b| b.capacity))
                .transpose()?
                .unwrap_or(1);
            if let Some(holder) = blocked(tx, &n, cap, Some(id))? {
                return Err(invalid(format!("Slot held by run {holder}")));
            }
            if !r.status.is_live()
                && n.resource.is_some()
                && tx
                    .starts_in(StartStatus::Queued)?
                    .iter()
                    .any(|q| q.resource == n.resource)
            {
                return Err(invalid("Earlier start queued"));
            }
        }
        if let Some(path) = &r.working_path
            && tx
                .live_runs()?
                .iter()
                .any(|x| x.id != id && x.working_path.as_ref() == Some(path))
        {
            return Err(invalid("Checkout in use"));
        }
        tx.resume_run(id, json!({}))
    }
    /// Signal a running process and fence out any late completion.
    pub fn cancel(&self, id: &str) -> Result<Run> {
        if let Some(t) = self
            .active
            .lock()
            .map_err(|_| invalid("cancellation registry unavailable"))?
            .get(id)
        {
            t.cancel()
        }
        let id = id.to_owned();
        self.store.transact(move |tx| {
            let run = required(tx.run(&id)?, "run")?;
            if run.status.is_terminal() {
                return Ok(run);
            }
            tx.end_run(&id, RunEnd::new(RunStatus::Cancelled))
        })
    }
    /// End an item by hand, honoring the store's blockers.
    pub fn end_item(&self, project: &str, key: &str, reason: &str, act: Act) -> Result<ItemEnd> {
        let (p, key, reason) = (self.project(project)?, key.to_owned(), reason.to_owned());
        self.store.transact(move |tx| {
            let i = required(tx.find_item(&p.project.key, &key)?, "item")?;
            tx.end_item(&i.id, &reason, act)
        })
    }
}
pub(super) fn request(
    p: &Installation,
    b: &pack::Start,
    pack: &pack::Pack,
    cause: StartCause,
    item: Option<&Item>,
) -> NewStart {
    let mut s = NewStart::new(&b.workflow, cause, StartStatus::Queued);
    s.project_id = Some(p.project.id.clone());
    s.item_id = item.map(|i| i.id.clone());
    s.binding = Some(b.name.clone());
    s.resource = Some(b.resource.clone());
    s.observer = pack.workflow(&b.workflow).is_some_and(|w| w.observes);
    s.overlap = Some(match b.overlap {
        pack::Overlap::Queue => Overlap::Queue,
        pack::Overlap::Skip => Overlap::Skip,
    });
    if !matches!(s.cause, StartCause::AsksSettled { .. }) {
        s.limit = b.limit.as_ref().map(|l| StartLimit {
            name: pack::start_name(&pack.key, &p.wiring.project, &b.binding, None),
            starts: l.starts.into(),
            reset_on: l.reset_on.clone(),
        });
    }
    s
}
