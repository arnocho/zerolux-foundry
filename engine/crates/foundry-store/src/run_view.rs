use serde_json::{Map, Value, json};

use crate::error::Result;
use crate::model::{Event, Run, RunStatus};
use crate::store::Reader;
use crate::streams::StreamQuery;

/// The fields every read of a run starts with:
/// `{ id, workflow, pack, status, outcome, startedAt, completedAt }`.
///
/// Follows `runFields` in the workflow contract.
pub(crate) fn run_fields(run: &Run) -> Map<String, Value> {
    let mut fields = Map::new();
    fields.insert("id".to_owned(), json!(run.id));
    fields.insert("workflow".to_owned(), json!(run.workflow));
    // A run names its pack only when it names the workflow inside it too.
    let pack = match (&run.pack, &run.pack_workflow) {
        (Some(key), Some(workflow)) => json!({ "key": key, "workflow": workflow }),
        _ => Value::Null,
    };
    fields.insert("pack".to_owned(), pack);
    fields.insert("status".to_owned(), json!(run.status.as_str()));
    fields.insert("outcome".to_owned(), json!(run.outcome));
    fields.insert("startedAt".to_owned(), json!(run.started_at));
    fields.insert("completedAt".to_owned(), json!(run.completed_at));
    fields
}

/// The value a completed run returned, read from its terminal record:
/// `{ kind: "result", value }`, or `{ kind: "none", reason }` saying why it has none.
///
/// Follows `readCompletedRunResult` in the workflow contract.
pub(crate) fn completed_result(run: &Run) -> Value {
    if run.status != RunStatus::Completed {
        return json!({ "kind": "none", "reason": format!("it is {}", run.status.as_str()) });
    }
    let Some(returns) = run.result.as_ref().map(|record| &record["returns"]) else {
        return json!({ "kind": "none", "reason": "it has no terminal record" });
    };
    match returns.get("availability").and_then(Value::as_str) {
        Some("available") => json!({ "kind": "result", "value": returns.get("value") }),
        Some("truncated") => json!({
            "kind": "none",
            "reason": format!(
                "its returns node '{}' output text past the output cap; declare output_format \
                 on it to make its result readable",
                returns.get("node_id").and_then(Value::as_str).unwrap_or("")
            ),
        }),
        _ => json!({
            "kind": "none",
            "reason": format!(
                "its result is unavailable ({})",
                returns.get("reason").and_then(Value::as_str).unwrap_or("no returns recorded")
            ),
        }),
    }
}

/// A journal event as a row of the original run detail:
/// `{ id, workflow_run_id, event_order, event_type, step_index, step_name, data, created_at }`.
fn event_json(event: &Event) -> Value {
    json!({
        "id": event.id,
        "workflow_run_id": event.run_id,
        "event_order": event.seq,
        "event_type": event.kind,
        "step_index": null,
        "step_name": event.node,
        "data": event.data,
        "created_at": event.at,
    })
}

/// What the store keeps of a run under the names the original `metadata` gives them. The
/// sealed start configuration Legacy keeps there has no counterpart here.
fn metadata_json(run: &Run) -> Value {
    let mut metadata = Map::new();
    if run.pack.is_some() || run.pack_workflow.is_some() || run.base_branch.is_some() {
        metadata.insert(
            "dispatch".to_owned(),
            json!({
                "pack": run.pack,
                "pack_workflow": run.pack_workflow,
                "base_branch": run.base_branch,
            }),
        );
    }
    if run.observer {
        metadata.insert("observes_item".to_owned(), json!(true));
    }
    let mut optional = |key: &str, value: Option<Value>| {
        if let Some(value) = value {
            metadata.insert(key.to_owned(), value);
        }
    };
    optional("item_stopped", run.stop.clone());
    optional("error", run.error.as_ref().map(|error| json!(error)));
    optional("wait", run.wait.clone());
    optional("change_size", run.change_size.clone());
    optional("total_cost_usd", run.usage.cost_usd.map(|cost| json!(cost)));
    optional(
        "total_tokens_in",
        run.usage.tokens_in.map(|tokens| json!(tokens)),
    );
    optional(
        "total_tokens_out",
        run.usage.tokens_out.map(|tokens| json!(tokens)),
    );
    optional(
        "total_cache_read_tokens",
        run.usage.cache_read_tokens.map(|tokens| json!(tokens)),
    );
    optional(
        "total_cache_write_tokens",
        run.usage.cache_write_tokens.map(|tokens| json!(tokens)),
    );
    Value::Object(metadata)
}

/// Where a run stands for whoever watches it: ended, waiting for the usage limit, or
/// nothing to say.
fn run_attention(run: &Run) -> Value {
    if run.status.is_terminal() {
        return json!({
            "kind": "terminal",
            "runId": run.id,
            "status": run.status.as_str(),
            "at": run.completed_at,
        });
    }
    match (&run.status, &run.wait) {
        (RunStatus::Paused, Some(wait)) => json!({
            "kind": "usage_limit",
            "runId": run.id,
            "nodeId": wait.get("node"),
            "resumeAt": wait.get("resumeAt"),
        }),
        _ => Value::Null,
    }
}

impl Reader {
    /// A run as a row of the API shows one, with what this store keeps of it. A run
    /// that is executing reads `reachable` unless its process was found gone.
    pub(crate) fn run_json(&self, run: &Run) -> Result<Value> {
        let nodes: Vec<Value> = match run
            .result
            .as_ref()
            .and_then(|record| record.get("nodes"))
            .and_then(Value::as_array)
        {
            Some(nodes) => nodes
                .iter()
                .map(|node| json!({ "node_id": node.get("node_id"), "state": node.get("state") }))
                .collect(),
            None => {
                // Before the terminal record exists, the latest invocation of each node says
                // where it stands.
                let mut latest: Vec<(String, String)> = Vec::new();
                for invocation in self.node_invocations(&run.id)? {
                    match latest
                        .iter_mut()
                        .find(|(node, _)| *node == invocation.node_id)
                    {
                        Some((_, state)) => *state = invocation.status,
                        None => latest.push((invocation.node_id, invocation.status)),
                    }
                }
                latest
                    .into_iter()
                    .map(|(node, state)| json!({ "node_id": node, "state": state }))
                    .collect()
            }
        };
        let owner = match run.status {
            RunStatus::Running | RunStatus::Paused => Some(if run.lost_at.is_some() {
                "unreachable"
            } else {
                "reachable"
            }),
            _ => None,
        };
        Ok(json!({
            "id": run.id,
            "origin": null,
            "conversation_id": null,
            "codebase_id": run.project_id,
            "workflow_name": run.workflow,
            "user_message": "",
            "status": run.status.as_str(),
            "outcome": run.outcome,
            "current_step_index": null,
            "metadata": metadata_json(run),
            "parent_conversation_id": null,
            "user_id": null,
            "parent_run_id": run.parent_run_id,
            "adopted_from_run_id": null,
            "started_at": run.started_at,
            "active_phase_started_at": null,
            "completed_at": run.completed_at,
            "last_activity_at": run.last_activity_at,
            "working_path": run.working_path,
            "output_root": null,
            "checkout_baseline": run.checkout.as_ref().map(|c|c.get("baseline").unwrap_or(c)),
            "item_id": run.item_id,
            "completed_outcome": if run.status == RunStatus::Completed { run.outcome.clone() } else { None },
            "files_retired_at": null,
            "supplied_inputs": run.inputs.as_object().into_iter().flatten().map(|(k,v)|(k.clone(),Value::String(v.as_str().map_or_else(||v.to_string(),str::to_owned)))).collect::<Map<_,_>>(),
            "attention": run_attention(run),
            "operator_pause": null,
            "platform_type": null,
            "conversation_platform_id": null,
            "owner_observation": owner,
            "terminal_record": run.result,
            "nodes": nodes,
        }))
    }

    /// A run's detail as `GET /api/workflows/runs/{runId}` serves it: `{ run, events }`,
    /// the events in journal order. Agent stream events are not among them; they are read
    /// with [`Reader::node_events_view`]. `None` when no run has this id.
    pub fn run_detail(&self, run_id: &str) -> Result<Option<Value>> {
        self.snapshot(|reader| {
            let Some(run) = reader.run(run_id)? else {
                return Ok(None);
            };
            let events: Vec<Value> = reader.run_events(run_id)?.iter().map(event_json).collect();
            Ok(Some(
                json!({ "run": reader.run_json(&run)?, "events": events }),
            ))
        })
    }

    /// A run's agent stream events as
    /// `GET /api/workflows/runs/{runId}/provider-events` serves them:
    /// `{ events: [{ runId, stepName, attemptId, seq, observedAt, event }] }`, one node's
    /// or the whole run's, from the start or after a cursor. `None` when no run has this id;
    /// a cursor that names an attempt the node never had is refused.
    pub fn node_events_view(&self, run_id: &str, query: &StreamQuery) -> Result<Option<Value>> {
        if self.run(run_id)?.is_none() {
            return Ok(None);
        }
        let events: Vec<Value> = self
            .node_events(run_id, query)?
            .iter()
            .map(|record| record.to_json())
            .collect();
        Ok(Some(json!({ "events": events })))
    }

    /// Another run's result as a script reads it with `runResult(id)`: the run's fields and
    /// `result`, the value its `returns` node gave or why it has none. `None` when no run
    /// has this id.
    pub fn run_result(&self, run_id: &str) -> Result<Option<Value>> {
        let Some(run) = self.run(run_id)? else {
            return Ok(None);
        };
        let mut fields = run_fields(&run);
        fields.insert("result".to_owned(), completed_result(&run));
        Ok(Some(Value::Object(fields)))
    }

    /// The projects as `GET /api/codebases` lists them, each with the packs that have a run
    /// on one of its items (`item_packs`), which is what the console reads to decide which
    /// pack graphs to draw.
    pub fn codebases(&self) -> Result<Value> {
        self.snapshot(|reader| {
            let packs = reader.item_packs()?;
            let codebases: Vec<Value> = reader
                .projects()?
                .iter()
                .map(|project| {
                    let item_packs = packs
                        .iter()
                        .find(|(key, _)| *key == project.key)
                        .map(|(_, packs)| packs.clone())
                        .unwrap_or_default();
                    json!({
                        "id": project.id,
                        "name": project.name,
                        "repository_url": project.repository_url,
                        "default_cwd": project.default_cwd,
                        "default_branch": project.default_branch,
                        "ai_assistant_type": null,
                        "kind": "repo",
                        "commands": {},
                        "created_at": project.created_at,
                        "updated_at": project.updated_at,
                        "item_packs": item_packs,
                    })
                })
                .collect();
            Ok(Value::Array(codebases))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{NewProject, NewRun, RunEnd};
    use crate::store::testing::TempStore;
    use crate::streams::{StreamCursor, StreamLine};

    fn terminal_record(returns: Value) -> Value {
        json!({
            "status": "completed",
            "nodes": [{ "node_id": "plan", "state": "completed" }],
            "returns": returns,
        })
    }

    #[test]
    fn a_run_reads_as_a_detail_with_its_events_and_nodes() {
        let temp = TempStore::new();
        let store = temp.store();
        let run_id = store
            .transact(|tx| {
                let project = tx.upsert_project(NewProject {
                    key: "acme/widgets".to_owned(),
                    name: "acme/widgets".to_owned(),
                    default_cwd: "/work/source".to_owned(),
                    ..NewProject::default()
                })?;
                let item = tx.ensure_item("acme/widgets", "issue-1")?;
                let run = tx.create_run(NewRun {
                    project_id: Some(project.id),
                    item_id: Some(item.id),
                    workflow: "pack:plan".to_owned(),
                    pack: Some("pack".to_owned()),
                    pack_workflow: Some("plan".to_owned()),
                    inputs: json!({ "issue": 1 }),
                    ..NewRun::default()
                })?;
                tx.claim_run(&run.id, json!({}))?;
                let node = tx.start_node(&run.id, "plan", Some("command"), json!({}))?;
                let attempt = tx.start_attempt(&node.id)?;
                tx.append_stream(
                    &run.id,
                    "plan",
                    &attempt.id,
                    vec![
                        StreamLine::new(json!({ "type": "assistant" })),
                        StreamLine::new(json!({ "type": "result" })),
                    ],
                )?;
                Ok((run.id, attempt.id))
            })
            .expect("commits");
        let (run_id, attempt_id) = run_id;
        let reader = store.reader().expect("opens");

        let live = reader.run_detail(&run_id).expect("reads").expect("exists");
        assert_eq!(live["run"]["status"], json!("running"));
        assert_eq!(live["run"]["workflow_name"], json!("pack:plan"));
        assert_eq!(live["run"]["supplied_inputs"], json!({ "issue": "1" }));
        assert_eq!(live["run"]["owner_observation"], json!("reachable"));
        assert_eq!(live["run"]["attention"], Value::Null);
        assert_eq!(
            live["run"]["metadata"]["dispatch"]["pack_workflow"],
            json!("plan")
        );
        assert_eq!(
            live["run"]["nodes"],
            json!([{ "node_id": "plan", "state": "running" }]),
            "a running run names its nodes from their invocations"
        );
        let kinds: Vec<&str> = live["events"]
            .as_array()
            .expect("is a list")
            .iter()
            .filter_map(|event| event["event_type"].as_str())
            .collect();
        assert!(kinds.contains(&"workflow_started") && kinds.contains(&"node_started"));
        let first = &live["events"][0];
        assert_eq!(first["workflow_run_id"], json!(run_id));
        assert!(first["event_order"].is_i64() && first["created_at"].is_string());

        // The node's stream reads whole, and after a cursor.
        let stream = reader
            .node_events_view(&run_id, &StreamQuery::default())
            .expect("reads")
            .expect("exists");
        assert_eq!(stream["events"].as_array().map(Vec::len), Some(2));
        assert_eq!(stream["events"][0]["stepName"], json!("plan"));
        assert_eq!(stream["events"][1]["seq"], json!(1));
        let later = reader
            .node_events_view(
                &run_id,
                &StreamQuery {
                    step: Some("plan".to_owned()),
                    after: Some(StreamCursor { attempt_id, seq: 0 }),
                },
            )
            .expect("reads")
            .expect("exists");
        assert_eq!(later["events"].as_array().map(Vec::len), Some(1));
        assert_eq!(later["events"][0]["event"], json!({ "type": "result" }));

        let run = run_id.clone();
        store
            .transact(move |tx| {
                tx.end_run(
                    &run,
                    RunEnd {
                        outcome: Some("planned".to_owned()),
                        result: Some(terminal_record(
                            json!({ "availability": "available", "node_id": "plan", "value": { "ok": true } }),
                        )),
                        ..RunEnd::new(RunStatus::Completed)
                    },
                )
            })
            .expect("commits");
        let ended = reader.run_detail(&run_id).expect("reads").expect("exists");
        assert_eq!(ended["run"]["completed_outcome"], json!("planned"));
        assert_eq!(ended["run"]["attention"]["kind"], json!("terminal"));
        assert_eq!(ended["run"]["owner_observation"], Value::Null);
        assert_eq!(
            ended["run"]["nodes"],
            json!([{ "node_id": "plan", "state": "completed" }])
        );

        assert_eq!(reader.run_detail("no-such-run").expect("reads"), None);
        assert_eq!(
            reader
                .node_events_view("no-such-run", &StreamQuery::default())
                .expect("reads"),
            None
        );
    }

    #[test]
    fn a_run_result_is_the_returned_value_or_says_why_there_is_none() {
        let temp = TempStore::new();
        let store = temp.store();
        let ids = store
            .transact(|tx| {
                let mut ids = Vec::new();
                for (returns, status) in [
                    (
                        Some(
                            json!({ "availability": "available", "node_id": "n", "value": [1, 2] }),
                        ),
                        RunStatus::Completed,
                    ),
                    (
                        Some(json!({ "availability": "truncated", "node_id": "n" })),
                        RunStatus::Completed,
                    ),
                    (
                        Some(json!({ "availability": "unavailable", "reason": "no_returns_node" })),
                        RunStatus::Completed,
                    ),
                    (None, RunStatus::Completed),
                    (None, RunStatus::Failed),
                ] {
                    let run = tx.create_run(NewRun {
                        workflow: "pack:plan".to_owned(),
                        ..NewRun::default()
                    })?;
                    tx.end_run(
                        &run.id,
                        RunEnd {
                            result: returns.map(terminal_record),
                            ..RunEnd::new(status)
                        },
                    )?;
                    ids.push(run.id);
                }
                let live = tx.create_run(NewRun {
                    workflow: "pack:plan".to_owned(),
                    ..NewRun::default()
                })?;
                ids.push(live.id);
                Ok(ids)
            })
            .expect("commits");
        let reader = store.reader().expect("opens");
        let result = |index: usize| {
            reader
                .run_result(&ids[index])
                .expect("reads")
                .expect("exists")["result"]
                .clone()
        };
        assert_eq!(result(0), json!({ "kind": "result", "value": [1, 2] }));
        assert_eq!(
            result(1),
            json!({
                "kind": "none",
                "reason": "its returns node 'n' output text past the output cap; declare \
                           output_format on it to make its result readable",
            })
        );
        assert_eq!(
            result(2),
            json!({ "kind": "none", "reason": "its result is unavailable (no_returns_node)" })
        );
        assert_eq!(
            result(3),
            json!({ "kind": "none", "reason": "it has no terminal record" })
        );
        assert_eq!(
            result(4),
            json!({ "kind": "none", "reason": "it is failed" })
        );
        assert_eq!(
            result(5),
            json!({ "kind": "none", "reason": "it is pending" })
        );
        let read = reader.run_result(&ids[0]).expect("reads").expect("exists");
        assert_eq!(read["workflow"], json!("pack:plan"));
        assert_eq!(read["pack"], Value::Null);
        assert_eq!(reader.run_result("no-such-run").expect("reads"), None);
    }

    #[test]
    fn the_projects_list_names_the_packs_with_runs_on_their_items() {
        let temp = TempStore::new();
        let store = temp.store();
        store
            .transact(|tx| {
                let project = tx.upsert_project(NewProject {
                    id: Some("p1".to_owned()),
                    key: "acme/widgets".to_owned(),
                    name: "acme/widgets".to_owned(),
                    repository_url: Some("https://example.test/acme/widgets.git".to_owned()),
                    default_cwd: "/work/source".to_owned(),
                    default_branch: None,
                })?;
                tx.upsert_project(NewProject {
                    id: Some("p2".to_owned()),
                    key: "acme/gears".to_owned(),
                    name: "acme/gears".to_owned(),
                    default_cwd: "/work/gears".to_owned(),
                    ..NewProject::default()
                })?;
                let item = tx.ensure_item("acme/widgets", "issue-1")?;
                tx.create_run(NewRun {
                    project_id: Some(project.id),
                    item_id: Some(item.id),
                    workflow: "pack:plan".to_owned(),
                    pack: Some("pack".to_owned()),
                    pack_workflow: Some("plan".to_owned()),
                    ..NewRun::default()
                })?;
                Ok(())
            })
            .expect("commits");
        let reader = store.reader().expect("opens");
        let codebases = reader.codebases().expect("reads");
        let list = codebases.as_array().expect("is a list");
        assert_eq!(list.len(), 2);
        let widgets = list
            .iter()
            .find(|project| project["id"] == json!("p1"))
            .expect("listed");
        assert_eq!(widgets["item_packs"], json!(["pack"]));
        assert_eq!(widgets["kind"], json!("repo"));
        assert_eq!(widgets["commands"], json!({}));
        assert_eq!(
            widgets["repository_url"],
            json!("https://example.test/acme/widgets.git")
        );
        let gears = list
            .iter()
            .find(|project| project["id"] == json!("p2"))
            .expect("listed");
        assert_eq!(gears["item_packs"], json!([]));
    }
}
