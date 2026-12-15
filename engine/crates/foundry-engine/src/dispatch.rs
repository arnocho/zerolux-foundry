//! core/src/workflows/{run-ended,item-answers,asks-settled}.ts, forge/src/bindings.ts.
use super::{
    Engine, Installation,
    admission::{refusal, request},
    invalid, required,
};
use foundry_dag::Completion;
use foundry_forge::poll::{LabelDelivery, PREEXISTING_REASON, same_login};
use foundry_pack::{InputSource, Settled, Start as Binding, StartTrigger, json::canonical_text};
use foundry_store::*;
use serde_json::{Map, Value, json};

pub(super) fn returned(run: &Run) -> Option<&Value> {
    let v = &run.result.as_ref()?["returns"];
    (v["availability"] == "available")
        .then(|| v.get("value"))
        .flatten()
}

fn entry(ask: &Ask, history: bool) -> Option<Value> {
    let (answer, kind, act) = match ask.closed.as_ref()? {
        AskClosure::Answered { answer, act } => (answer.clone(), "answered", act),
        AskClosure::Withdrawn { act } => (Value::Null, "withdrawn", act),
        _ => return None,
    };
    let option=answer["decision"].as_str().and_then(|id|{
        if id=="other"{return Some(json!({"id":"other","does":"None of these. The answer text says what to do instead."}))}
        ask.options.iter().find(|o|o.id==id).map(|o|json!({"id":o.id,"does":o.does}))
    });
    let mut v = json!({"question":ask.question,"closedAs":kind,"answer":answer,"option":option,"by":act.by.as_ref().map(Actor::to_json),"via":act.via,"at":act.at});
    if history {
        v["workflowName"] = json!(ask.workflow)
    }
    Some(v)
}
fn matches_set(set: &[Value], mode: Settled, option: Option<&str>) -> bool {
    let answered = set
        .iter()
        .filter(|v| v["closedAs"] == "answered")
        .collect::<Vec<_>>();
    match option {
        Some(id) => !answered.is_empty() && answered.iter().all(|v| v["option"]["id"] == id),
        None => mode == Settled::Any || (mode == Settled::Withdrawn) == answered.is_empty(),
    }
}
fn mapped(
    b: &Binding,
    run: &Run,
    key: Option<&str>,
    set: Option<&[Value]>,
    history: &[Value],
) -> std::result::Result<Value, String> {
    let mut inputs = Map::new();
    for (name, src) in &b.inputs {
        let value = match src {
            InputSource::Literal(s) => json!(s),
            InputSource::Input(i) => match run.inputs.get(i) {
                Some(v) => v.clone(),
                None => continue,
            },
            InputSource::ItemKey => json!(key.ok_or("there is no item key to read")?),
            InputSource::Answers => json!(set.ok_or("there are no answers to read")?),
            InputSource::ItemAnswers => json!(history),
            InputSource::Result(path) => returned(run)
                .and_then(|v| v.pointer(path))
                .ok_or_else(|| format!("result pointer '{path}' did not resolve"))?
                .clone(),
            _ => return Err(format!("cannot resolve input '{name}'")),
        };
        inputs.insert(name.clone(), value);
    }
    Ok(Value::Object(inputs))
}
fn reject(start: &mut NewStart, message: String) {
    let d = refusal("input", message);
    start.status = d.status;
    start.reason = d.reason;
    start.reason_code = d.reason_code;
    start.refusal = d.refusal;
}
impl Engine {
    /// Start a named workflow by hand. Apply its configured slot if the pack has one.
    pub fn start(&self, project: &str, workflow: &str, item: &str, inputs: Value) -> Result<Start> {
        let (p, e, w, key) = (
            self.project(project)?,
            self.clone(),
            self.workflow(workflow)?.qualified.clone(),
            item.to_owned(),
        );
        self.store.transact(move |tx| {
            let item = tx.ensure_item(&p.project.key, &key)?;
            let mut s = NewStart::new(&w, StartCause::Manual, StartStatus::Queued);
            s.project_id = Some(p.project.id.clone());
            s.item_id = Some(item.id);
            s.inputs = inputs;
            s.observer = e.workflow(&w)?.observes;
            if let Some(b) = p.wiring.starts.iter().find(|b| b.workflow == w) {
                s.resource = Some(b.resource.clone());
                s.overlap = Some(Overlap::Queue);
            }
            e.submit(tx, &p, s)
        })
    }
    /// Fire a fire-only trigger. Repeated manual requests still pass through overlap.
    pub fn fire(&self, project: &str, binding: &str, inputs: Value) -> Result<Start> {
        let (p, e) = (self.project(project)?, self.clone());
        let b = p.binding(binding)?.clone();
        if !matches!(b.trigger, StartTrigger::Fire) {
            return Err(invalid("binding is not fire-only"));
        }
        self.store.transact(move |tx| {
            let m = required(b.item.as_ref(), "item mapping")?;
            let key = format!(
                "{}{}",
                m.prefix.as_deref().unwrap_or(""),
                canonical_text(required(inputs.get(&m.field), "item key")?)
            );
            let item = tx.ensure_item(&p.project.key, &key)?;
            let mut s = request(&p, &b, &e.pack, StartCause::Manual, Some(&item));
            s.inputs = inputs;
            for (k, v) in &b.inputs {
                if let InputSource::Literal(text) = v {
                    s.inputs[k] = json!(text);
                }
            }
            e.submit(tx, &p, s)
        })
    }
    /// Record a label delivery once, including pre-existing labels. Reject cross-project deliveries.
    pub fn deliver(&self, project: &str, binding: &str, d: LabelDelivery) -> Result<Option<Start>> {
        let (p, e) = (self.project(project)?, self.clone());
        let b = p.binding(binding)?.clone();
        let StartTrigger::Event(selector) = &b.trigger else {
            return Err(invalid("binding is not an event"));
        };
        let event = &d.event;
        let repo = &event.subject.item.repo;
        if repo.host != p.wiring.project.host
            || !repo.path.eq_ignore_ascii_case(&p.wiring.project.path)
        {
            return Err(invalid("event repository mismatch"));
        }
        let matches = selector.kind == event.kind
            && (selector.actions.is_empty() || selector.actions.iter().any(|a| a == event.action))
            && selector.predicates.iter().all(|pred| {
                event.field(&pred.field).is_some_and(|v| {
                    pred.any_of.iter().any(|expected| {
                        if pred.field == "label.actor.login" {
                            v.as_str()
                                .zip(expected.as_str())
                                .is_some_and(|(a, b)| same_login(a, b))
                        } else {
                            v == *expected
                        }
                    })
                })
            });
        let allowed = event.field("label.actor.login").is_some_and(|v| {
            e.settings
                .owners
                .iter()
                .any(|login| v.as_str().is_some_and(|a| same_login(a, login)))
        });
        let m = required(b.item.as_ref(), "event item")?;
        let key = format!(
            "{}{}",
            m.prefix.as_deref().unwrap_or(""),
            canonical_text(&required(event.field(&m.field), "item field")?)
        );
        let reason = if d.preexisting {
            Some(PREEXISTING_REASON)
        } else if !matches || !allowed {
            Some("event did not match")
        } else {
            None
        };
        self.store.transact(move |tx| {
            let source = b.name.clone();
            let (receipt, new) = tx.record_receipt(NewReceipt {
                id: None,
                source: source.clone(),
                delivery_id: d.delivery_id,
                occurred_at: Some(d.occurred_at),
                outcome: if reason.is_some() {
                    "ignored"
                } else {
                    "matched"
                }
                .into(),
                reason: reason.map(str::to_string),
                item_key: Some(key.clone()),
            })?;
            if !new || reason.is_some() {
                return Ok(None);
            }
            let item = tx.ensure_item(&p.project.key, &key)?;
            let mut s = request(
                &p,
                &b,
                &e.pack,
                StartCause::Event {
                    receipt_id: receipt.id.clone(),
                    source,
                },
                Some(&item),
            );
            s.receipt_id = Some(receipt.id);
            for (key, v) in &b.inputs {
                match v {
                    InputSource::Event(field) => {
                        if let Some(value) = d.event.field(field) {
                            s.inputs[key] = json!(canonical_text(&value))
                        }
                    }
                    InputSource::Literal(value) => s.inputs[key] = json!(value),
                    _ => reject(&mut s, format!("Invalid event input '{key}'")),
                }
            }
            e.submit(tx, &p, s).map(Some)
        })
    }
    fn follow(
        &self,
        tx: &Tx<'_>,
        p: &Installation,
        run: &Run,
        set: Option<&[Value]>,
    ) -> Result<()> {
        let item = run
            .item_id
            .as_ref()
            .map(|id| tx.item(id))
            .transpose()?
            .flatten();
        let mut history = if let Some(i) = &item {
            tx.item_asks(&i.id)?
                .iter()
                .filter_map(|a| entry(a, true))
                .collect::<Vec<_>>()
        } else {
            vec![]
        };
        history.sort_by(|a, b| a["at"].as_str().cmp(&b["at"].as_str()));
        for (b, cause, checkout) in successors(p, run, set) {
            let mut s = request(p, b, &self.pack, cause, item.as_ref());
            if checkout {
                s.checkout = Some(
                    run.result
                        .as_ref()
                        .and_then(|r| r.get("endedCheckout"))
                        .filter(|v| !v.is_null())
                        .cloned()
                        .unwrap_or_else(
                            || json!({"refused":"No checkout was recorded for the earlier run"}),
                        ),
                )
            }
            match mapped(b, run, item.as_ref().map(|i| i.key.as_str()), set, &history) {
                Ok(inputs) => s.inputs = inputs,
                Err(e) => reject(&mut s, e),
            }
            self.submit(tx, p, s)?;
        }
        Ok(())
    }
    /// Complete a claimed run with its return, asks, item end, successors and queue decisions atomically.
    pub fn complete(
        &self,
        run: &Run,
        c: Completion,
        checkout: Option<foundry_git::EndedCheckout>,
        size: Option<Value>,
    ) -> Result<Run> {
        self.complete_from(run, c, checkout, size, self.workflow(&run.workflow)?)
    }
    pub(super) fn complete_from(
        &self,
        run: &Run,
        c: Completion,
        checkout: Option<foundry_git::EndedCheckout>,
        size: Option<Value>,
        workflow: &foundry_pack::Workflow,
    ) -> Result<Run> {
        let w = workflow.clone();
        let (e, id, claim) = (self.clone(), run.id.clone(), run.claim_seq);
        self.store.transact(move|tx|{
            let run=required(tx.run(&id)?,"run")?;
            if run.status!=RunStatus::Running || run.claim_seq!=claim || run.lost_at.is_some(){return Err(invalid("run claim lost"))}
            let p=e.project(required(run.project_id.as_deref(),"project")?)?;

            let node=w.returns.as_ref().map(|r|&r.node);
            let ending=w.returns.as_ref().zip(c.outcome.as_ref()).is_some_and(|(r,v)|r.ends.contains(v));
            let mut end=RunEnd::new(RunStatus::Completed);
            let returns=match c.result{Some(value)=>json!({"node_id":node,"availability":"available","value":value}),None=>json!({"node_id":node,"availability":"unavailable","reason":if node.is_none(){"no_returns_node"}else{"node_not_completed"}})};
            end.result=Some(json!({"returns":returns,"endedCheckout":checkout}));
            end.outcome=c.outcome.clone();end.change_size=size;
            if !w.observes && !ending && c.asks.is_empty(){end.stop=Some(json!({"summary":c.summary}))}
            let run=tx.end_run(&id,end)?;
            let asks=c.asks.into_iter().map(serde_json::from_value).collect::<std::result::Result<Vec<NewAsk>,_>>()?;
            let opened = tx.open_asks_for_run(&id,asks)?;
            if ending && !w.observes && run.item_id.is_some(){
                let mut reason=format!("Workflow '{}' ended the item with outcome '{}'",w.qualified,c.outcome.unwrap_or_default());
                if let Some(summary)=c.summary{reason.push_str(": ");reason.push_str(&summary)}
                tx.end_item_from_run(&id,&reason,required(node,"returns node")?)?;
            }
            e.drain(tx)?;
            e.follow(tx,&p,&run,None)?;
            if let [ask] = opened.as_slice() {
                e.return_dirty_review(tx, &p, &run, ask)?;
            }
            Ok(run)
        })
    }
    // A dirty review is a mechanical failure. Dispatch at most one repair per
    // item via the pack's own send-back binding. This path can never approve.
    fn return_dirty_review(
        &self,
        tx: &Tx<'_>,
        p: &Installation,
        gate: &Run,
        ask: &Ask,
    ) -> Result<()> {
        let (Some(item), Some(value), Some(checkout)) =
            (&gate.item_id, returned(gate), &gate.checkout)
        else {
            return Ok(());
        };
        let baseline = &checkout["baseline"];
        if gate.pack_workflow.as_deref() != Some("landgate")
            || gate.outcome.as_deref() != Some("ask")
            || gate.inputs["land_gate"] != "policy"
            || value["policy"] != "named"
            || value["shadow"] != false
            || !matches!(value["failed"].as_array().map(Vec::as_slice), Some([f]) if f["line"] == "Checks.")
            || baseline["worktree"]["status"] != "dirty"
            || !ask.options.iter().any(|o| o.id == "send-back")
            || !gate.inputs["change"].is_string()
            || !tx
                .item_change(item)?
                .is_some_and(|c| gate.inputs["change"] == c.change)
        {
            return Ok(());
        }
        let runs = tx.item_runs(item)?;
        let Some(review) = runs
            .iter()
            .rev()
            .find(|r| r.pack_workflow.as_deref() == Some("stage-check"))
        else {
            return Ok(());
        };
        if review.status != RunStatus::Completed
            || review.outcome.as_deref() != Some("approve")
            || review.inputs["change"] != gate.inputs["change"]
            || !review.checkout.as_ref().is_some_and(|c| {
                c["baseline"]["worktree"]["status"] == "dirty"
                    && c["baseline"]["commit"].is_string()
                    && c["baseline"]["commit"] == baseline["commit"]
            })
            || tx
                .item_asks(item)?
                .iter()
                .any(|a| a.workflow == gate.workflow && a.id != ask.id)
        {
            return Ok(());
        }

        let decision = json!({"decision":"send-back","text":concat!(
            "The review checkout was dirty. Inspect Git status. Move only your own temporary ",
            "files to node scratch and preserve all other work. Stop if ownership is unclear. ",
            "Verify the PR head, rerun checks and return a clean tree for independent review. ",
            "Do not reset, discard work or merge."
        )});
        let route = [json!({"closedAs":"answered","option":{"id":"send-back"}})];
        let destinations = successors(p, gate, Some(&route));
        if !matches!(destinations.as_slice(),[(b,_,true)]
            if b.binding == "stage-build-after-landgate-answers"
            && b.workflow.ends_with(":stage-build") && !b.rerouted)
        {
            return Ok(());
        }
        if let AskClose::Closed {
            settled: Some(_),
            ask,
        } = tx.answer_ask(
            &ask.id,
            decision,
            Act::via("engine").by_declared("checkout-review"),
        )? {
            let row = required(entry(&ask, false), "automatic repair answer")?;
            self.follow(tx, p, gate, Some(&[row]))?;
        }
        Ok(())
    }

    /// Close an ask, dispatching exactly once when its last sibling settles. None withdraws.
    pub fn answer(&self, id: &str, answer: Option<Value>, act: Act) -> Result<AskClose> {
        let (e, id) = (self.clone(), id.trim_start_matches("ask:").to_owned());
        self.store.transact(move |tx| {
            let Some(ask) = tx.ask(&id)? else {
                return Ok(AskClose::NotFound);
            };
            let close = if let Some(mut answer) = answer {
                if answer.get("accept") == Some(&Value::Bool(true)) {
                    let rec = ask
                        .recommendation
                        .ok_or_else(|| invalid("This ask has no recommendation"))?;
                    answer =
                        json!({"decision":rec.option,"text":answer["text"].as_str().unwrap_or("")});
                }
                let text = answer["text"].as_str().unwrap_or("").trim();
                match answer["decision"].as_str() {
                    Some("other") | None if text.is_empty() => {
                        return Err(invalid("An answer needs text or an offered decision"));
                    }
                    Some(d) if d != "other" && !ask.options.iter().any(|o| o.id == d) => {
                        return Err(invalid("Unknown option"));
                    }
                    _ => {}
                }
                tx.answer_ask(&id, answer, act)?
            } else {
                tx.withdraw_ask(&id, act)?
            };
            if let AskClose::Closed {
                settled: Some(_),
                ask,
            } = &close
            {
                let run = required(tx.run(&ask.run_id)?, "asking run")?;
                let p = e.project(required(run.project_id.as_deref(), "project")?)?;
                let rows = tx
                    .run_asks(&run.id)?
                    .iter()
                    .filter_map(|a| entry(a, false))
                    .collect::<Vec<_>>();
                e.follow(tx, &p, &run, Some(&rows))?;
            }
            Ok(close)
        })
    }
}

/// Match the same trigger files for a live completion and an offline comparison.
fn successors<'a>(
    p: &'a Installation,
    run: &Run,
    set: Option<&[Value]>,
) -> Vec<(&'a Binding, StartCause, bool)> {
    let mut starts = Vec::new();
    if run.status != RunStatus::Completed || run.item_id.is_none() {
        return starts;
    }
    for b in &p.wiring.starts {
        let (cause, checkout) = match (&b.trigger, set) {
            (
                StartTrigger::RunEnded {
                    workflow,
                    outcome,
                    checkout,
                    linked: None,
                },
                None,
            ) if workflow == &run.workflow && run.outcome.as_ref() == Some(outcome) => (
                StartCause::RunEnded {
                    run_id: run.id.clone(),
                    source: b.name.clone(),
                },
                *checkout,
            ),
            (
                StartTrigger::AsksSettled {
                    workflow,
                    settled,
                    option,
                    checkout,
                },
                Some(set),
            ) if workflow == &run.workflow && matches_set(set, *settled, option.as_deref()) => (
                StartCause::AsksSettled {
                    run_id: run.id.clone(),
                },
                *checkout,
            ),
            _ => continue,
        };

        starts.push((b, cause, checkout));
    }
    // readOnBindings reads <bindingName>.json in filename order.
    starts.sort_by(|a, b| a.0.name.cmp(&b.0.name));
    starts
}

/// Read-only comparison of archived outputs with the installed bindings.
/// Compare binding identities separately from route overrides and missing launch records.
#[derive(Default, Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HistoryComparison {
    /// Top-level runs on items.
    pub compared: usize,
    /// Runs with the same trigger kinds, generated binding ids and multiplicity.
    pub bindings_matched: usize,
    /// Runs with the same bindings and all of their target workflows verified.
    pub targets_matched: usize,
    /// Archived requests using the original pack target instead of a current override.
    pub changed_routes: std::collections::BTreeMap<String, usize>,
    /// Refusals with a known binding and no saved launch intent.
    pub refused_without_target: usize,
    /// Requests following a completion or an ask settlement, including refusals.
    pub recorded_starts: usize,
    /// Requests the installed pack would make.
    pub predicted_starts: usize,
    /// Number of completed sets of asks.
    pub settled_sets: usize,
    /// Differences grouped by pack workflow without item data.
    pub differences: std::collections::BTreeMap<String, usize>,
}

impl Engine {
    /// Apply only the pure dispatch rules. Never submit work, open a checkout or
    /// execute a node. Read all targets from recorded requests, including refused ones.
    pub fn compare_history(&self) -> Result<HistoryComparison> {
        let reader = self.store.reader()?;
        let mut report = HistoryComparison::default();
        for p in self.installations()? {
            for item in reader.project_items(&p.project.key)? {
                let starts = reader.item_starts(&item.id)?;
                for run in reader.item_runs(&item.id)? {
                    if run.parent_run_id.is_some() {
                        continue;
                    }
                    let mut recorded = Vec::new();
                    for start in &starts {
                        match &start.cause {
                            StartCause::RunEnded { run_id, .. } if run_id == &run.id => {
                                recorded.push((false, start))
                            }
                            StartCause::AsksSettled { run_id } if run_id == &run.id => {
                                recorded.push((true, start))
                            }
                            _ => {}
                        }
                    }
                    let mut predicted: Vec<_> = successors(&p, &run, None)
                        .into_iter()
                        .map(|(b, _, _)| (false, b))
                        .collect();
                    let asks = reader.run_asks(&run.id)?;
                    if !asks.is_empty()
                        && let Some(set) = asks
                            .iter()
                            .map(|a| entry(a, false))
                            .collect::<Option<Vec<_>>>()
                    {
                        report.settled_sets += 1;
                        predicted.extend(
                            successors(&p, &run, Some(&set))
                                .into_iter()
                                .map(|(b, _, _)| (true, b)),
                        );
                    }
                    report.compared += 1;
                    report.recorded_starts += recorded.len();
                    report.predicted_starts += predicted.len();
                    recorded.sort_by_key(|(settled, s)| (*settled, s.binding.as_deref()));
                    predicted.sort_by_key(|(settled, b)| (*settled, b.name.as_str()));
                    let name = self
                        .pack
                        .workflow(&run.workflow)
                        .map_or("unknown", |w| w.name.as_str());
                    if recorded.len() != predicted.len()
                        || recorded
                            .iter()
                            .zip(&predicted)
                            .any(|((kind, s), (trigger, b))| {
                                kind != trigger || s.binding.as_deref() != Some(&b.name)
                            })
                    {
                        *report.differences.entry(name.into()).or_default() += 1;
                        continue;
                    }
                    report.bindings_matched += 1;
                    let mut same = true;
                    for ((_, start), (_, b)) in recorded.iter().zip(&predicted) {
                        if start.workflow == b.workflow {
                            continue;
                        }
                        same = false;
                        if start.workflow.is_empty() && start.status == StartStatus::Refused {
                            report.refused_without_target += 1;
                        } else if b.rerouted
                            && p.wiring.bindings.iter().any(|original| {
                                original.id == b.binding
                                    && self.pack.qualify(&original.workflow) == start.workflow
                            })
                        {
                            *report.changed_routes.entry(name.into()).or_default() += 1;
                        } else {
                            *report.differences.entry(name.into()).or_default() += 1;
                        }
                    }
                    report.targets_matched += usize::from(same);
                }
            }
        }
        Ok(report)
    }
}
