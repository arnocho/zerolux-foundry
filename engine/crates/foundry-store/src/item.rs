use std::cell::RefCell;
use std::collections::{HashMap, HashSet};

use serde_json::{Map, Value, json};

use crate::attention::{OTHER_OPTION_DOES, OTHER_OPTION_ID, QueueItem, compare_age};
use crate::clock;
use crate::error::{Result, StoreError};
use crate::facts::link_json;
use crate::model::{
    Ask, AskClosure, Hold, Item, ItemEnd, ItemLink, ItemMerge, LimitBinding, REASON_OVERLAP,
    REASON_RUN_CAP, Run, RunStatus, Start, StartCause, StartStatus,
};
use crate::run_view::{completed_result, run_fields};
use crate::store::Reader;

/// The one host of this engine, where Legacy names the host that queued a start.
pub(crate) const LOCAL_HOST: &str = "local";

/// What an item read takes from outside the store.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReadContext {
    /// The instant a window without `until` ends at; the clock when absent.
    pub now: Option<String>,
    /// The cap on runs at once. Without it `runLimit` reads null.
    pub run_limit: Option<u32>,
    /// The bindings of the installed packs that count under a start limit. Without them
    /// each limit's `bindings` reads null.
    pub limit_bindings: Option<Vec<LimitBinding>>,
    /// Whether the reader knows which runs lost their process. Without it a holder's
    /// `owner` reads null and a start that awaits execution reads `unknown`.
    pub owners_observed: bool,
}

/// What an item read takes from the installation as a whole, read once for any number of
/// items.
pub(crate) struct InstallFacts {
    holds: Vec<Hold>,
    held: Vec<Start>,
    queued: Vec<Start>,
    live: i64,
    queue: Vec<QueueItem>,
    /// Whether a linked item stands `done`, shared by every placement of one read.
    linked_done: RefCell<HashMap<String, bool>>,
}

/// Where an item stands, with the facts that decided it.
pub(crate) struct Placed {
    pub(crate) item: Item,
    pub(crate) state: &'static str,
    pub(crate) pack: Option<String>,
    /// The run the standing names.
    pub(crate) run: Option<Run>,
    cut: bool,
    own: Vec<Run>,
    questions: Vec<QueueItem>,
    queued: Vec<Start>,
    held: Vec<Start>,
    merge: Option<ItemMerge>,
    links: Vec<ItemLink>,
    end: Option<ItemEnd>,
}

/// A run holds its item for its workflow while it has not ended and has begun or was
/// admitted. Follows `holdsItem` in the workflow contract.
fn holds_item(run: &Run, starts: &HashMap<&str, &Start>) -> bool {
    !run.status.is_terminal() && (run.status != RunStatus::Pending || admitted(run, starts))
}

fn admitted(run: &Run, starts: &HashMap<&str, &Start>) -> bool {
    starts
        .get(run.id.as_str())
        .is_some_and(|start| start.status == StartStatus::Started)
}

/// The entries an item's asks add to its answers: one per answered or withdrawn ask, and
/// one `asks_settled` per set whose asks all closed that way, at its last close.
///
/// Follows `askAnswers` in the workflow contract.
fn ask_answers(asks: &[Ask]) -> Vec<Value> {
    let mut sets: Vec<(&str, Vec<&Ask>)> = Vec::new();
    for ask in asks {
        match sets.iter_mut().find(|(run, _)| *run == ask.run_id) {
            Some((_, set)) => set.push(ask),
            None => sets.push((&ask.run_id, vec![ask])),
        }
    }
    let mut answers = Vec::new();
    for (run_id, set) in sets {
        let mut closes: Vec<(String, bool)> = Vec::new();
        for ask in &set {
            let (answer, act) = match &ask.closed {
                Some(AskClosure::Answered { answer, act }) => (Some(answer), act),
                Some(AskClosure::Withdrawn { act }) => (None, act),
                Some(AskClosure::Replaced { .. }) | None => continue,
            };
            let chosen = answer
                .and_then(|answer| answer.get("decision"))
                .and_then(Value::as_str)
                .and_then(|decision| {
                    match ask.options.iter().find(|option| option.id == decision) {
                        Some(option) => Some(json!({ "id": option.id, "does": option.does })),
                        None if decision == OTHER_OPTION_ID => {
                            Some(json!({ "id": OTHER_OPTION_ID, "does": OTHER_OPTION_DOES }))
                        }
                        None => None,
                    }
                });
            let mut entry = act.fields_json();
            entry.insert("kind".to_owned(), json!("ask"));
            entry.insert("runId".to_owned(), json!(run_id));
            entry.insert("node".to_owned(), Value::Null);
            entry.insert("occurrence".to_owned(), Value::Null);
            entry.insert("ref".to_owned(), json!(ask.attention_ref()));
            entry.insert("question".to_owned(), json!(ask.question));
            entry.insert("answer".to_owned(), json!(answer));
            entry.insert("chosen".to_owned(), json!(chosen));
            entry.insert("withdrawn".to_owned(), json!(answer.is_none()));
            closes.push((act.at.clone().unwrap_or_default(), answer.is_none()));
            answers.push(Value::Object(entry));
        }
        if closes.is_empty() || closes.len() < set.len() {
            continue;
        }
        let mut last = closes[0].0.as_str();
        for (at, _) in &closes {
            if clock::to_unix_ms(at) > clock::to_unix_ms(last) {
                last = at;
            }
        }
        let withdrawn = closes.iter().filter(|(_, withdrawn)| *withdrawn).count();
        answers.push(json!({
            "kind": "asks_settled",
            "runId": run_id,
            "node": null,
            "occurrence": null,
            "at": last,
            "via": null,
            "answered": closes.len() - withdrawn,
            "withdrawn": withdrawn,
        }));
    }
    // Stable, so entries of one instant keep their order: a set's last answer, then its
    // settlement.
    answers.sort_by_key(|answer| answer["at"].as_str().and_then(clock::to_unix_ms));
    answers
}

impl Reader {
    /// Read what every item read of one pass shares.
    pub(crate) fn install_facts(&self) -> Result<InstallFacts> {
        Ok(InstallFacts {
            holds: self.active_holds()?,
            held: self.starts_in(StartStatus::Held)?,
            queued: self.starts_in(StartStatus::Queued)?,
            live: self.live_tree_count()?,
            // A holder whose process is gone is reported on the start held behind it, not
            // as a question.
            queue: self.attention_queue(false)?,
            linked_done: RefCell::new(HashMap::new()),
        })
    }

    /// Whether a linked item is done: its change merged, else it stands `done`. An item met
    /// again inside its own links is not done, so a cycle of links ends, and the read is
    /// `cut`.
    fn linked_done(
        &self,
        other: &Item,
        inside: &HashSet<String>,
        install: &InstallFacts,
        cut: &mut bool,
    ) -> Result<bool> {
        if self.item_merge(&other.id)?.is_some() {
            return Ok(true);
        }
        if inside.contains(&other.id) {
            *cut = true;
            return Ok(false);
        }
        let known = install.linked_done.borrow().get(&other.id).copied();
        if let Some(known) = known {
            return Ok(known);
        }
        let mut deeper = inside.clone();
        deeper.insert(other.id.clone());
        let placed = self.place_item(other, install, Some(&deeper))?;
        let done = placed.state == "done";
        if placed.cut {
            *cut = true;
        } else {
            // Only an answer no cycle cut is the same whichever path reaches the item.
            install
                .linked_done
                .borrow_mut()
                .insert(other.id.clone(), done);
        }
        Ok(done)
    }

    /// Where `item` stands. `visiting` is `None` for the item itself; for an item linked to
    /// it, placed only to ask whether it stands `done`, it holds the items whose links are
    /// being placed, and what the item depends on is not looked at.
    ///
    /// Follows `placeItem` in the workflow contract, `readLinked` in
    /// `item-parts.ts` and `itemStanding` in `item-standing.ts`.
    pub(crate) fn place_item(
        &self,
        item: &Item,
        install: &InstallFacts,
        visiting: Option<&HashSet<String>>,
    ) -> Result<Placed> {
        let on_item = |start: &&Start| start.item_id.as_deref() == Some(item.id.as_str());
        let held: Vec<Start> = install.held.iter().filter(on_item).cloned().collect();
        let own = self.item_runs(&item.id)?;
        let own_ids: Vec<String> = own.iter().map(|run| run.id.clone()).collect();
        let mut tree: HashSet<String> = own_ids.iter().cloned().collect();
        tree.extend(self.descendant_run_ids(&own_ids)?);
        // An item no run holds belongs to the item it is about.
        let mut questions: Vec<QueueItem> = install
            .queue
            .iter()
            .filter(|question| match &question.held_by_run {
                Some(run) => tree.contains(run),
                None => question.item_id.as_deref() == Some(item.id.as_str()),
            })
            .cloned()
            .collect();
        questions.sort_by(compare_age);
        let queued: Vec<Start> = install
            .queued
            .iter()
            .filter(|start| on_item(start) && !tree.contains(&start.id))
            .cloned()
            .collect();
        let merge = self.item_merge(&item.id)?;
        let links = self.item_links(&item.id)?;
        let end = self.holding_item_end(&item.id)?;

        let mut inside: HashSet<String> = visiting.cloned().unwrap_or_default();
        inside.insert(item.id.clone());
        let mut cut = false;
        let (mut parts, mut depends_on) = (Vec::new(), Vec::new());
        for link in links.iter().filter(|link| link.ended.is_none()) {
            if link.kind == "part_of" && link.to.id == item.id {
                // A part is also done when any end holds on it, as a work order counts it.
                let done = self.holding_item_end(&link.from.id)?.is_some()
                    || self.linked_done(&link.from, &inside, install, &mut cut)?;
                parts.push(done);
            } else if visiting.is_none() && link.kind == "depends_on" && link.from.id == item.id {
                depends_on.push(self.linked_done(&link.to, &inside, install, &mut cut)?);
            }
        }

        let steps: Vec<&Run> = own.iter().filter(|run| run.is_step()).collect();
        let any = |status: RunStatus| steps.iter().any(|run| run.status == status);
        let at = steps
            .iter()
            .rev()
            .find(|run| run.status.is_live())
            .or(steps.last())
            .copied();
        // A stop and a refused start take no answer: they need a decision, so the item
        // does not wait on them.
        let decision = |kind: &str| kind == "stopped" || kind == "refused_start";
        let stopped = questions.iter().any(|question| decision(question.kind));
        let asked = questions.iter().any(|question| !decision(question.kind));
        let parts_done = !parts.is_empty() && parts.iter().all(|done| *done);
        let state = if any(RunStatus::Running) {
            "running"
        } else if any(RunStatus::Paused) || asked {
            "waiting"
        } else if any(RunStatus::Pending) || !queued.is_empty() || !held.is_empty() {
            "queued"
        } else if merge.is_some() || parts_done {
            "done"
        } else if !parts.is_empty() {
            "resting"
        } else if let Some(end) = &end {
            // The engine's end records an outcome that finishes the item; an operator's
            // says nothing more happens there.
            if end.act.via == "engine" {
                "done"
            } else {
                "resting"
            }
        } else if at.is_some_and(|run| run.status == RunStatus::Failed) {
            "failed"
        } else if depends_on.iter().any(|done| !*done) {
            "waiting"
        } else if stopped {
            "stopped"
        } else {
            "resting"
        };
        let pack = at
            .and_then(|run| run.pack.clone())
            .or_else(|| own.iter().rev().find_map(|run| run.pack.clone()));
        Ok(Placed {
            item: item.clone(),
            state,
            pack,
            run: at.cloned(),
            cut,
            own,
            questions,
            queued,
            held,
            merge,
            links,
            end,
        })
    }

    /// The whole read of a placed item, as JSON.
    pub(crate) fn read_placed(
        &self,
        placed: &Placed,
        install: &InstallFacts,
        ctx: &ReadContext,
    ) -> Result<Value> {
        let item = &placed.item;
        let starts = self.item_starts(&item.id)?;
        let by_id: HashMap<&str, &Start> = starts
            .iter()
            .map(|start| (start.id.as_str(), start))
            .collect();
        // A start refused because a run held the item records that run on its cancellation.
        let mut refused_by: HashMap<&str, String> = HashMap::new();
        for run in placed
            .own
            .iter()
            .filter(|run| run.status == RunStatus::Cancelled)
        {
            let holder = self
                .run_events_of(&run.id, &["workflow_cancelled"])?
                .iter()
                .find_map(|event| event.data.get("held_by_run_id").cloned());
            if let Some(Value::String(holder)) = holder {
                refused_by.insert(&run.id, holder);
            }
        }
        let describe = |run: &Run| {
            let owner = match run.status {
                RunStatus::Running | RunStatus::Paused if ctx.owners_observed => {
                    Some(if run.lost_at.is_some() {
                        "unreachable"
                    } else {
                        "reachable"
                    })
                }
                _ => None,
            };
            json!({
                "runId": run.id,
                "workflow": run.workflow,
                "status": run.status.as_str(),
                "owner": owner,
            })
        };
        // The oldest run of the workflow that holds the item, the start's own run left out.
        let holder_of = |id: &str, workflow: &str| {
            placed
                .own
                .iter()
                .find(|run| run.id != id && run.workflow == workflow && holds_item(run, &by_id))
                .map(describe)
        };
        let own_run = |id: &str, workflow: &str| {
            placed
                .own
                .iter()
                .find(|run| run.id == id && run.workflow == workflow)
                .map(describe)
        };
        let limits = self.item_limits(&item.id)?;

        let mut runs = Vec::with_capacity(placed.own.len());
        for run in &placed.own {
            let start = by_id.get(run.id.as_str());
            let held_behind = match refused_by.get(run.id.as_str()) {
                Some(holder) => own_run(holder, &run.workflow),
                None if run.status == RunStatus::Pending => holder_of(&run.id, &run.workflow),
                None => None,
            };
            // Admitted, not begun, and not started by hand: nothing executes it yet.
            let awaiting = (run.status == RunStatus::Pending
                && admitted(run, &by_id)
                && start.is_some_and(|start| start.cause != StartCause::Manual))
            .then(|| {
                let state = match (ctx.owners_observed, run.lost_at.is_some()) {
                    (false, _) => "unknown",
                    (true, true) => "unowned",
                    (true, false) => "starting",
                };
                json!({ "requestId": run.id, "hostId": LOCAL_HOST, "state": state, "executor": null })
            });
            let completed = run.status == RunStatus::Completed;
            let commit = run
                .result
                .as_ref()
                .map(|record| &record["result_commit"])
                .filter(|held| completed && held["held"] == json!(true))
                .map(|held| held["commit"].clone());
            let sized = completed || run.status == RunStatus::Failed;
            let mut fields = run_fields(run);
            fields.insert(
                "cause".to_owned(),
                json!(start.and_then(|start| start.cause.to_json())),
            );
            fields.insert("awaitingExecution".to_owned(), json!(awaiting));
            fields.insert(
                "startLimit".to_owned(),
                json!(limits.counted_under.get(&run.id)),
            );
            fields.insert(
                "spend".to_owned(),
                json!({
                    "usd": run.usage.cost_usd,
                    "inputTokens": run.usage.tokens_in,
                    "outputTokens": run.usage.tokens_out,
                }),
            );
            fields.insert("heldBehind".to_owned(), json!(held_behind));
            fields.insert("operatorPause".to_owned(), Value::Null);
            fields.insert(
                "hasResult".to_owned(),
                json!(completed_result(run)["kind"] == json!("result")),
            );
            fields.insert("resultCommit".to_owned(), json!(commit));
            fields.insert(
                "changeSize".to_owned(),
                json!(run.change_size.as_ref().filter(|_| sized)),
            );
            runs.push(Value::Object(fields));
        }

        let queued: Vec<Value> = placed
            .queued
            .iter()
            .map(|start| {
                let ahead = install
                    .queued
                    .iter()
                    .filter(|other| {
                        other.resource == start.resource && other.position < start.position
                    })
                    .count();
                json!({
                    "requestId": start.id,
                    "workflow": start.workflow,
                    "resource": start.resource.as_deref().unwrap_or(""),
                    "hostId": LOCAL_HOST,
                    "queuedAt": start.created_at,
                    "ahead": ahead,
                    "blockedBy": null,
                    "heldBehind": holder_of(&start.id, &start.workflow),
                    "waitsForRunLimit": start.reason_code.as_deref() == Some(REASON_RUN_CAP),
                })
            })
            .collect();
        let skipped: Vec<Value> = starts
            .iter()
            .filter(|start| {
                start.status == StartStatus::Dropped
                    && start.reason_code.as_deref() == Some(REASON_OVERLAP)
            })
            .map(|start| {
                json!({
                    "requestId": start.id,
                    "workflow": start.workflow,
                    "resource": start.resource.as_deref().unwrap_or(""),
                    "heldBehind": start
                        .blocker_run_id
                        .as_deref()
                        .and_then(|blocker| own_run(blocker, &start.workflow)),
                })
            })
            .collect();
        let held: Vec<Value> = placed
            .held
            .iter()
            .map(|start| {
                json!({
                    "receiptId": start.receipt_id.as_deref().unwrap_or(&start.id),
                    "bindingId": start.binding.as_deref().unwrap_or(""),
                    "hostId": null,
                    "workflow": start.workflow,
                    "receivedAt": start.created_at,
                })
            })
            .collect();
        let project = self.project_by_key(&item.project_key)?;
        let hold = install
            .holds
            .iter()
            .find(|hold| {
                hold.covers(
                    project.as_ref().map(|project| project.id.as_str()),
                    Some(&item.key),
                )
            })
            .map(|hold| json!({ "setBy": hold.by, "setAt": hold.set_at }));
        let start_limits: Vec<Value> = limits
            .limits
            .iter()
            .map(|limit| {
                let bindings = ctx.limit_bindings.as_ref().map(|bindings| {
                    bindings
                        .iter()
                        .filter(|binding| binding.limit == limit.name)
                        .map(|binding| {
                            json!({
                                "bindingId": binding.binding_id,
                                "workflow": binding.workflow,
                                "runEnded": binding.run_ended.as_ref().map(|trigger| json!({
                                    "workflowName": trigger.workflow_name,
                                    "outcome": trigger.outcome,
                                })),
                            })
                        })
                        .collect::<Vec<Value>>()
                });
                json!({
                    "name": limit.name,
                    "starts": limit.starts,
                    "resetOn": limit.reset_on,
                    "since": limit.since,
                    "granted": limit.granted,
                    "used": limit.used,
                    "left": limit.left,
                    "bindings": bindings,
                })
            })
            .collect();
        // Where the item lands, through the resolver a run uses; a resolution error is
        // reported, not thrown.
        let (landing, degraded) = match self.resolve_landing(item) {
            Ok(landing) => (landing.map(|landing| landing.to_json()), Vec::new()),
            Err(StoreError::LandingUnresolved(message)) => (
                None,
                vec![
                    json!({ "type": "degraded", "reason": "landing_unresolved", "message": message }),
                ],
            ),
            Err(error) => return Err(error),
        };
        let depends_on: Vec<Value> = self
            .depends_on(&item.id, &placed.links)?
            .iter()
            .map(|(other, state)| json!({ "item": other.to_json(), "state": state }))
            .collect();

        let mut read = Map::new();
        let mut put = |key: &str, value: Value| read.insert(key.to_owned(), value);
        put("item", item.to_json());
        put(
            "standing",
            json!({
                "runId": placed.run.as_ref().map(|run| run.id.as_str()),
                "state": placed.state,
                "pack": placed.pack,
            }),
        );
        put("runs", Value::Array(runs));
        put("queued", Value::Array(queued));
        put("skipped", Value::Array(skipped));
        put("hold", json!(hold));
        put("held", Value::Array(held));
        put(
            "runLimit",
            json!(
                ctx.run_limit
                    .map(|limit| json!({ "limit": limit, "live": install.live }))
            ),
        );
        put("startLimits", Value::Array(start_limits));
        put("waits", json!([]));
        put(
            "questions",
            placed
                .questions
                .iter()
                .map(|question| question.json.clone())
                .collect(),
        );
        put(
            "answers",
            Value::Array(ask_answers(&self.item_asks(&item.id)?)),
        );
        put(
            "links",
            placed
                .links
                .iter()
                .map(|link| link_json(link, &item.id))
                .collect(),
        );
        put(
            "merged",
            json!(placed.merge.as_ref().map(ItemMerge::to_json)),
        );
        put("landing", json!(landing));
        put("priority", Value::Null);
        put("ended", json!(placed.end.as_ref().map(ItemEnd::to_json)));
        put(
            "workOrder",
            json!(
                self.work_order(item, &placed.links)?
                    .map(|order| order.to_json())
            ),
        );
        put("dependsOn", Value::Array(depends_on));
        put("degraded", Value::Array(degraded));
        Ok(Value::Object(read))
    }

    /// Everything recorded about the item `key` names in the project `project_key`, as
    /// JSON of the shape a script gets from `item()`: `{ item, standing, runs, queued,
    /// skipped, hold, held, runLimit, startLimits, waits, questions, answers, links, merged,
    /// landing, priority, ended, workOrder, dependsOn, degraded }`. `None` when there is no
    /// such item.
    pub fn item_read(
        &self,
        project_key: &str,
        key: &str,
        ctx: &ReadContext,
    ) -> Result<Option<Value>> {
        self.snapshot(|reader| {
            let Some(item) = reader.find_item(project_key, key)? else {
                return Ok(None);
            };
            let install = reader.install_facts()?;
            let placed = reader.place_item(&item, &install, None)?;
            Ok(Some(reader.read_placed(&placed, &install, ctx)?))
        })
    }

    /// The read of the item the run `run_id` belongs to: the item of its root run, since a
    /// sub-run carries no item of its own. `None` when the run is unknown or its root names
    /// no item.
    pub fn item_read_of_run(&self, run_id: &str, ctx: &ReadContext) -> Result<Option<Value>> {
        self.snapshot(|reader| {
            let mut run = reader.run(run_id)?;
            while let Some(parent) = run.as_ref().and_then(|run| run.parent_run_id.clone()) {
                run = reader.run(&parent)?;
            }
            let Some(item_id) = run.and_then(|run| run.item_id) else {
                return Ok(None);
            };
            match reader.item(&item_id)? {
                Some(item) => reader.item_read(&item.project_key, &item.key, ctx),
                None => Ok(None),
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{
        Act, AskOption, HoldKind, HoldScope, NewAsk, NewHold, NewProject, NewRun, NewStart,
        REASON_LIMIT, RunEnd, StartLimit,
    };
    use crate::store::Tx;
    use crate::store::testing::TempStore;
    use crate::window::WindowQuery;

    const PROJECT: &str = "acme/widgets";

    fn run(tx: &Tx<'_>, key: &str, workflow: &str) -> Result<Run> {
        let item = tx.ensure_item(PROJECT, key)?;
        let run = tx.create_run(NewRun {
            project_id: Some("p1".to_owned()),
            item_id: Some(item.id),
            workflow: format!("pack:{workflow}"),
            pack: Some("pack".to_owned()),
            pack_workflow: Some(workflow.to_owned()),
            ..NewRun::default()
        })?;
        tx.claim_run(&run.id, json!({}))
    }

    fn start(
        tx: &Tx<'_>,
        key: &str,
        workflow: &str,
        cause: StartCause,
        status: StartStatus,
    ) -> Result<NewStart> {
        let item = tx.ensure_item(PROJECT, key)?;
        Ok(NewStart {
            project_id: Some("p1".to_owned()),
            item_id: Some(item.id),
            binding: Some(format!("on-{workflow}")),
            resource: Some(format!("{PROJECT}#{key}")),
            ..NewStart::new(format!("pack:{workflow}"), cause, status)
        })
    }

    /// Six items, one per way an item can stand outside the plain cases. Returns the ids of
    /// the runs and of the ask the assertions name.
    fn scenario(tx: &Tx<'_>) -> Result<HashMap<&'static str, String>> {
        let mut ids = HashMap::new();
        tx.upsert_project(NewProject {
            id: Some("p1".to_owned()),
            key: PROJECT.to_owned(),
            name: PROJECT.to_owned(),
            default_cwd: "/work/source".to_owned(),
            ..NewProject::default()
        })?;
        // issue-1: a build whose end fired a check that its limit refused.
        let build = run(tx, "issue-1", "build")?;
        tx.end_run(
            &build.id,
            RunEnd {
                outcome: Some("built".to_owned()),
                ..RunEnd::new(RunStatus::Completed)
            },
        )?;
        let fired = StartCause::RunEnded {
            run_id: build.id.clone(),
            source: "built".to_owned(),
        };
        tx.record_start(NewStart {
            reason_code: Some(REASON_LIMIT.to_owned()),
            limit: Some(StartLimit {
                name: "checks".to_owned(),
                starts: 1,
                reset_on: None,
            }),
            ..start(tx, "issue-1", "check", fired, StartStatus::Refused)?
        })?;
        ids.insert("build", build.id);
        // issue-2: a plan paused at the usage limit, a second plan queued behind it, a third
        // dropped for it, and a build held by a hold on the project.
        let plan = run(tx, "issue-2", "plan")?;
        tx.pause_run(
            &plan.id,
            json!({ "kind": "usage_limit", "node": "draft", "since": "2026-01-01T00:00:00.000Z",
                    "resumeAt": "2026-01-01T05:00:00.000Z" }),
        )?;
        tx.record_start(start(
            tx,
            "issue-2",
            "plan",
            StartCause::Manual,
            StartStatus::Queued,
        )?)?;
        tx.record_start(NewStart {
            reason_code: Some(REASON_OVERLAP.to_owned()),
            blocker_run_id: Some(plan.id.clone()),
            ..start(
                tx,
                "issue-2",
                "plan",
                StartCause::Manual,
                StartStatus::Dropped,
            )?
        })?;
        tx.record_start(start(
            tx,
            "issue-2",
            "build",
            StartCause::Manual,
            StartStatus::Held,
        )?)?;
        tx.set_hold(NewHold {
            scope: HoldScope::Project {
                project_id: "p1".to_owned(),
            },
            kind: HoldKind::Operator,
            reason: "release freeze".to_owned(),
            by: "operator".to_owned(),
            lifts_at: None,
        })?;
        ids.insert("plan", plan.id);
        // issue-3: an event's start, refused before any run.
        let event = StartCause::Event {
            receipt_id: "r1".to_owned(),
            source: "forge".to_owned(),
        };
        tx.record_start(NewStart {
            receipt_id: Some("r1".to_owned()),
            refusal: Some(json!({ "reason": "checkout_refused" })),
            ..start(tx, "issue-3", "plan", event, StartStatus::Refused)?
        })?;
        // issue-4: a completed run that left an ask.
        let asking = run(tx, "issue-4", "plan")?;
        tx.end_run(
            &asking.id,
            RunEnd {
                outcome: Some("asks".to_owned()),
                ..RunEnd::new(RunStatus::Completed)
            },
        )?;
        let asks = tx.open_asks_for_run(
            &asking.id,
            vec![NewAsk {
                question: "Keep the old endpoint?".to_owned(),
                context: "Two clients still call it.".to_owned(),
                options: vec![AskOption {
                    id: "keep".to_owned(),
                    label: None,
                    does: "Keeps it for one release.".to_owned(),
                    cost: "One more release to maintain.".to_owned(),
                }],
                recommendation: None,
                no_recommendation: Some("Depends on the clients.".to_owned()),
                artifacts: Vec::new(),
            }],
        )?;
        ids.insert("ask", asks[0].id.clone());
        ids.insert("asking", asking.id);
        // issue-5: a running run whose process is gone.
        let lost = run(tx, "issue-5", "build")?;
        tx.mark_run_lost(&lost.id)?;
        ids.insert("lost", lost.id);
        // issue-6: a run that failed in a node, an hour after everything else moved, so a
        // read that orders items by their last move has no tie to break.
        let failed = run(tx, "issue-6", "build")?;
        let later =
            clock::to_unix_ms(tx.now()).and_then(|now| clock::from_unix_ms(now + 3_600_000));
        tx.end_run(
            &failed.id,
            RunEnd {
                at: later,
                result: Some(json!({
                    "status": "failed",
                    "first_failed_node": "compile",
                    "nodes": [{ "node_id": "compile", "state": "failed", "failure_kind": "agent",
                                "error": "\n  cannot find crate\nmore detail" }],
                })),
                ..RunEnd::new(RunStatus::Failed)
            },
        )?;
        ids.insert("failed", failed.id);
        Ok(ids)
    }

    fn states(window: &Value) -> Vec<(String, String)> {
        window["items"]
            .as_array()
            .expect("lists items")
            .iter()
            .map(|read| {
                let text = |value: &Value| value.as_str().unwrap_or_default().to_owned();
                (text(&read["item"]["key"]), text(&read["standing"]["state"]))
            })
            .collect()
    }

    #[test]
    fn each_item_stands_where_its_facts_put_it_and_attention_lists_what_needs_someone() {
        let temp = TempStore::new();
        let store = temp.store();
        let ids = store.transact(scenario).expect("commits");
        let reader = store.reader().expect("opens");
        let ctx = ReadContext {
            run_limit: Some(2),
            owners_observed: true,
            ..ReadContext::default()
        };
        let read = |key: &str| {
            reader
                .item_read(PROJECT, key, &ctx)
                .expect("reads")
                .expect("exists")
        };

        // A refusal at a limit stops the item at the run whose end fired the start.
        let stopped = read("issue-1");
        assert_eq!(
            stopped["standing"],
            json!({ "runId": ids["build"], "state": "stopped", "pack": "pack" })
        );
        let question = &stopped["questions"][0];
        assert_eq!(question["ref"], json!(format!("stopped:{}", ids["build"])));
        assert_eq!(question["stoppedIn"]["outcome"], json!("built"));
        assert_eq!(
            question["limit"],
            json!({ "name": "checks", "starts": 1, "granted": 0, "used": 0,
                    "bindingId": "on-check", "workflow": "pack:check" })
        );
        assert_eq!(question["checkout"], json!("/work/source"));
        assert_eq!(stopped["runLimit"], json!({ "limit": 2, "live": 2 }));

        // A paused run makes its item wait; what queues behind it names it.
        let waiting = read("issue-2");
        assert_eq!(waiting["standing"]["state"], json!("waiting"));
        assert_eq!(waiting["questions"][0]["kind"], json!("usage_limit"));
        assert_eq!(
            waiting["questions"][0]["resetAt"],
            json!("2026-01-01T05:00:00.000Z")
        );
        assert_eq!(waiting["questions"][0]["run"]["node"], json!("draft"));
        let behind = json!({ "runId": ids["plan"], "workflow": "pack:plan", "status": "paused", "owner": "reachable" });
        assert_eq!(waiting["queued"][0]["heldBehind"], behind);
        assert_eq!(waiting["queued"][0]["ahead"], json!(0));
        assert_eq!(waiting["queued"][0]["hostId"], json!("local"));
        assert_eq!(waiting["skipped"][0]["heldBehind"], behind);
        assert_eq!(waiting["held"][0]["bindingId"], json!("on-build"));
        assert_eq!(waiting["hold"]["setBy"], json!("operator"));
        assert_eq!(waiting["runs"][0]["cause"], Value::Null);

        // A start refused before any run stops its item too, with no run to name.
        let refused = read("issue-3");
        assert_eq!(
            refused["standing"],
            json!({ "runId": null, "state": "stopped", "pack": null })
        );
        assert_eq!(refused["questions"][0]["ref"], json!("refused:r1:on-plan"));
        assert_eq!(
            refused["questions"][0]["start"]["reason"],
            json!("checkout_refused")
        );

        // An open ask makes the item wait and offers the reserved option beside its own.
        let asked = read("issue-4");
        assert_eq!(asked["standing"]["state"], json!("waiting"));
        let ask = &asked["questions"][0];
        assert_eq!(ask["ref"], json!(format!("ask:{}", ids["ask"])));
        assert_eq!(ask["options"].as_array().map(Vec::len), Some(2));
        assert_eq!(ask["options"][1]["id"], json!("other"));
        assert_eq!(ask["noRecommendation"], json!("Depends on the clients."));
        assert_eq!(asked["answers"], json!([]));

        // A lost run still runs for its item; only the attention list names it.
        let lost = read("issue-5");
        assert_eq!(lost["standing"]["state"], json!("running"));
        assert_eq!(lost["questions"], json!([]));

        let failed = read("issue-6");
        assert_eq!(failed["standing"]["state"], json!("failed"));
        assert_eq!(
            failed["questions"][0]["failed"],
            json!({ "error": "(agent) cannot find crate" })
        );
        assert_eq!(failed["questions"][0]["summary"], Value::Null);

        // The attention list: every kind, oldest first, the undated one last.
        let attention = reader.attention(Some("p1")).expect("reads");
        let kinds: Vec<&str> = attention["items"]
            .as_array()
            .expect("lists items")
            .iter()
            .filter_map(|item| item["kind"].as_str())
            .collect();
        assert_eq!(kinds.len(), 6);
        assert_eq!(kinds[0], "usage_limit", "its wait is the oldest instant");
        assert_eq!(kinds[5], "owner_lost", "an item with no time comes last");
        for kind in ["stopped", "refused_start", "attention"] {
            assert!(kinds.contains(&kind), "{kind} is listed");
        }
        let owner_lost = &attention["items"][5];
        assert_eq!(owner_lost["ref"], json!(ids["lost"]));
        assert_eq!(owner_lost["observedStatus"], json!("running"));
        assert_eq!(attention["runs"][0]["id"], json!(ids["plan"]));
        assert_eq!(attention["answerRefusals"], json!({}));
        assert_eq!(
            reader.attention(Some("other")).expect("reads")["items"],
            json!([])
        );
        assert_eq!(
            reader
                .item_read_of_run(&ids["failed"], &ctx)
                .expect("reads")
                .expect("exists")["item"]["key"],
            json!("issue-6")
        );
        assert_eq!(
            reader.item_read(PROJECT, "issue-99", &ctx).expect("reads"),
            None
        );

        // Answering the ask settles its set: the answer, then the settlement, and the stop
        // of the run that asked shows no more than before (it recorded none).
        let ask_id = ids["ask"].clone();
        store
            .transact(move |tx| {
                tx.answer_ask(
                    &ask_id,
                    json!({ "decision": "keep", "text": "for now" }),
                    Act::via("api"),
                )
            })
            .expect("commits");
        let answered = read("issue-4");
        assert_eq!(answered["questions"], json!([]));
        assert_eq!(answered["standing"]["state"], json!("resting"));
        let answers = answered["answers"].as_array().expect("lists answers");
        assert_eq!(answers.len(), 2);
        assert_eq!(answers[0]["kind"], json!("ask"));
        assert_eq!(
            answers[0]["chosen"],
            json!({ "id": "keep", "does": "Keeps it for one release." })
        );
        assert_eq!(answers[0]["withdrawn"], json!(false));
        assert_eq!(answers[1]["kind"], json!("asks_settled"));
        assert_eq!(
            (&answers[1]["answered"], &answers[1]["withdrawn"]),
            (&json!(1), &json!(0))
        );
        assert_eq!(answers[1]["at"], answers[0]["at"]);
    }

    #[test]
    fn the_window_pages_by_id_filters_by_state_and_refuses_what_does_not_read() {
        let temp = TempStore::new();
        let store = temp.store();
        store.transact(scenario).expect("commits");
        let reader = store.reader().expect("opens");
        let ctx = ReadContext::default();
        let window = |query: WindowQuery| reader.items_window(PROJECT, &query, &ctx);

        // issue-3 has no run, so no window holds it.
        let all = window(WindowQuery {
            since: Some("1d".to_owned()),
            ..WindowQuery::default()
        })
        .expect("reads");
        assert_eq!(states(&all).len(), 5);
        assert_eq!((&all["next"], &all["totals"]), (&Value::Null, &Value::Null));

        // Pages come by item id and the cursor carries the window.
        let first = window(WindowQuery {
            limit: Some(2),
            ..WindowQuery::default()
        })
        .expect("reads");
        let mut seen = states(&first);
        let mut next = first["next"].as_str().map(str::to_owned);
        while let Some(after) = next {
            let page = window(WindowQuery {
                limit: Some(2),
                after: Some(after),
                ..WindowQuery::default()
            })
            .expect("reads");
            assert_eq!(page["window"], first["window"]);
            seen.extend(states(&page));
            next = page["next"].as_str().map(str::to_owned);
        }
        assert_eq!(seen, states(&all));

        // A filter counts every item of the window by state and keeps the ones asked for.
        let filtered = window(WindowQuery {
            states: Some(vec!["failed".to_owned(), "stopped".to_owned()]),
            limit: Some(1),
            ..WindowQuery::default()
        })
        .expect("reads");
        assert_eq!(
            filtered["totals"],
            json!({ "running": 1, "waiting": 2, "queued": 0, "failed": 1, "stopped": 1, "done": 0, "resting": 0 })
        );
        assert_eq!(
            states(&filtered),
            vec![("issue-6".to_owned(), "failed".to_owned())]
        );
        let rest = window(WindowQuery {
            states: Some(vec!["failed".to_owned(), "stopped".to_owned()]),
            limit: Some(1),
            after: filtered["next"].as_str().map(str::to_owned),
            ..WindowQuery::default()
        })
        .expect("reads");
        assert_eq!(
            states(&rest),
            vec![("issue-1".to_owned(), "stopped".to_owned())]
        );
        assert_eq!(rest["next"], Value::Null);
        let none = window(WindowQuery {
            pack: Some("other".to_owned()),
            ..WindowQuery::default()
        })
        .expect("reads");
        assert_eq!(states(&none), Vec::new());

        let refused = |query: WindowQuery| match window(query) {
            Err(StoreError::Invalid(message)) => message,
            other => panic!("expected a refusal, got {other:?}"),
        };
        assert_eq!(
            refused(WindowQuery {
                limit: Some(0),
                ..WindowQuery::default()
            }),
            "limit must be a whole number from 1 to 100"
        );
        assert_eq!(
            refused(WindowQuery {
                since: Some("soon".to_owned()),
                ..WindowQuery::default()
            }),
            "since must be a duration such as 40m, 24h, 7d or 2w, or an ISO date or a time with an \
             offset, such as 2026-10-01 or 2026-10-01T12:00:00Z; got \"soon\""
        );
        assert_eq!(
            refused(WindowQuery {
                until: Some("2026-10-01 12:00:00".to_owned()),
                ..WindowQuery::default()
            }),
            "until must be an ISO date or a time with an offset, such as 2026-10-01 or \
             2026-10-01T12:00:00Z; got \"2026-10-01 12:00:00\""
        );
        assert_eq!(
            refused(WindowQuery {
                since: Some("2026-10-02".to_owned()),
                until: Some("2026-10-01T00:00:00+02:00".to_owned()),
                ..WindowQuery::default()
            }),
            "since must be before until"
        );
        assert_eq!(
            refused(WindowQuery {
                since: Some("1d".to_owned()),
                after: first["next"].as_str().map(str::to_owned),
                ..WindowQuery::default()
            }),
            "after carries its window; do not pass since or until with it"
        );
        assert_eq!(
            refused(WindowQuery {
                after: Some("nonsense".to_owned()),
                ..WindowQuery::default()
            }),
            "after is not a cursor this read returned"
        );
    }
}
