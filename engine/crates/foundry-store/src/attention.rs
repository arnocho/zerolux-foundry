use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};

use rusqlite::params;
use serde_json::{Map, Value, json};

use crate::clock;
use crate::error::Result;
use crate::model::{Ask, Item, Project, REASON_LIMIT, Run, RunStatus, Start};
use crate::runs::run_row;
use crate::starts::start_row;
use crate::store::Reader;

/// The id of the option every ask offers beside its own: an answer that chooses it says
/// what to do in its text.
///
/// Follows `OTHER_ATTENTION_OPTION` in the workflow contract.
pub(crate) const OTHER_OPTION_ID: &str = "other";
/// What the reserved option does, in the words every surface shows.
pub(crate) const OTHER_OPTION_DOES: &str =
    "None of these. The answer text says what to do instead.";

/// The longest reason line a stopped item shows for a failed run.
const REASON_LINE_LENGTH: usize = 200;

/// One open item of the attention queue.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct QueueItem {
    /// `usage_limit`, `owner_lost`, `attention`, `stopped` or `refused_start`.
    pub(crate) kind: &'static str,
    /// The ref that names it: a run id for an item a run holds, `ask:`, `stopped:` or
    /// `refused:` followed by ids otherwise.
    pub(crate) reference: String,
    /// Since when it is open; `None` when nothing records it.
    pub(crate) paused_at: Option<String>,
    /// The run that holds it, for an item a run holds.
    pub(crate) held_by_run: Option<String>,
    /// The item it is about.
    pub(crate) item_id: Option<String>,
    /// The project it is in.
    pub(crate) project_id: Option<String>,
    /// The item as the API serves it.
    pub(crate) json: Value,
}

/// Oldest first; an item that records no time after every timed one, and the ref decides
/// among items of the same instant.
///
/// Follows `compareAge` in the workflow contract.
pub(crate) fn compare_age(a: &QueueItem, b: &QueueItem) -> Ordering {
    if a.paused_at != b.paused_at {
        return match (&a.paused_at, &b.paused_at) {
            (None, _) => Ordering::Greater,
            (_, None) => Ordering::Less,
            (Some(a), Some(b)) => clock::to_unix_ms(a).cmp(&clock::to_unix_ms(b)),
        };
    }
    a.reference.cmp(&b.reference)
}

/// The project as a queue item names it: `{ key, codebaseId, name }`.
fn project_ref(project: &Project) -> Value {
    json!({ "key": project.key, "codebaseId": project.id, "name": project.name })
}

/// A project no row describes, named by its key alone.
fn key_project_ref(key: &str) -> Value {
    let name = key.rsplit('/').next().unwrap_or(key);
    json!({ "key": key, "codebaseId": null, "name": name })
}

/// The fields every queue item starts with.
fn base(
    kind: &str,
    reference: &str,
    project: Value,
    item: Option<&Item>,
    paused_at: Option<&str>,
) -> Map<String, Value> {
    let mut fields = Map::new();
    fields.insert("kind".to_owned(), json!(kind));
    fields.insert("ref".to_owned(), json!(reference));
    fields.insert("project".to_owned(), project);
    if let Some(item) = item {
        fields.insert("item".to_owned(), item.to_json());
    }
    // Priorities are not ported: no item has one.
    fields.insert("priority".to_owned(), json!(false));
    fields.insert("revision".to_owned(), json!(1));
    fields.insert("labels".to_owned(), json!({}));
    fields.insert("pausedAt".to_owned(), json!(paused_at));
    fields
}

/// The run that holds an item, as the item names it. The run's artifacts folder and
/// transcript are the engine's to place; the store knows neither.
fn held_run(run: &Run) -> Map<String, Value> {
    let mut held = Map::new();
    held.insert("id".to_owned(), json!(run.id));
    held.insert("workflow".to_owned(), json!(run.workflow));
    held.insert("parentRunId".to_owned(), json!(run.parent_run_id));
    held.insert("fanOut".to_owned(), Value::Null);
    held.insert(
        "context".to_owned(),
        json!({
            "artifactsDir": null,
            "transcript": null,
            "workingPath": run.working_path,
            "branch": run.branch,
        }),
    );
    held
}

/// The first line of `text` that says anything.
fn first_line(text: &str) -> Option<&str> {
    text.lines().map(str::trim).find(|line| !line.is_empty())
}

/// `line` cut to the length a reason line may have, as JavaScript counts it.
fn bounded(line: &str) -> String {
    if line.encode_utf16().count() <= REASON_LINE_LENGTH {
        return line.to_owned();
    }
    let mut kept = String::new();
    let mut units = 0;
    for character in line.chars() {
        units += character.len_utf16();
        if units > REASON_LINE_LENGTH - 1 {
            break;
        }
        kept.push(character);
    }
    kept.push('…');
    kept
}

/// Why a failed run failed, as one line: the first failed node's error from its terminal
/// record, led by that node's failure kind, else the error the run recorded.
///
/// Follows `failedStop` in the workflow contract and
/// `terminalReason` in `terminal-record.ts`.
fn failure_reason(run: &Run) -> Option<String> {
    let from_record = run.result.as_ref().and_then(|record| {
        if record.get("status").and_then(Value::as_str) != Some("failed") {
            return None;
        }
        let first = record.get("first_failed_node").and_then(Value::as_str);
        let failed = record
            .get("nodes")
            .and_then(Value::as_array)
            .and_then(|nodes| {
                nodes.iter().find(|node| {
                    first.is_some() && node.get("node_id").and_then(Value::as_str) == first
                })
            });
        let error = failed
            .and_then(|node| node.get("error"))
            .and_then(Value::as_str)
            .or_else(|| record.get("error").and_then(Value::as_str))
            .unwrap_or("");
        let line = bounded(first_line(error)?);
        Some(
            match failed
                .and_then(|node| node.get("failure_kind"))
                .and_then(Value::as_str)
            {
                Some(kind) => format!("({kind}) {line}"),
                None => line,
            },
        )
    });
    from_record
        .filter(|reason| !reason.trim().is_empty())
        .or_else(|| run.error.clone().filter(|error| !error.trim().is_empty()))
}

/// What stopped an item at the end of a run: the summary the run gave, and the starts its
/// end or its settled asks caused that were refused.
#[derive(Debug, Clone, PartialEq)]
struct Stop {
    summary: Value,
    limit: Option<Value>,
    refused: Vec<Value>,
}

/// What a queue build looks up more than once.
struct Lookup<'a> {
    reader: &'a Reader,
    projects: HashMap<String, Project>,
    items: HashMap<String, Option<Item>>,
    ends: HashMap<String, bool>,
    starts: HashMap<String, Vec<Start>>,
}

impl<'a> Lookup<'a> {
    fn new(reader: &'a Reader) -> Result<Lookup<'a>> {
        Ok(Lookup {
            reader,
            projects: reader
                .projects()?
                .into_iter()
                .map(|project| (project.id.clone(), project))
                .collect(),
            items: HashMap::new(),
            ends: HashMap::new(),
            starts: HashMap::new(),
        })
    }

    fn item(&mut self, item_id: Option<&str>) -> Result<Option<Item>> {
        let Some(item_id) = item_id else {
            return Ok(None);
        };
        if let Some(known) = self.items.get(item_id) {
            return Ok(known.clone());
        }
        let item = self.reader.item(item_id)?;
        self.items.insert(item_id.to_owned(), item.clone());
        Ok(item)
    }

    /// Whether the item's end holds: an item at rest asks nothing.
    fn end_holds(&mut self, item_id: &str) -> Result<bool> {
        if let Some(known) = self.ends.get(item_id) {
            return Ok(*known);
        }
        let holds = self.reader.holding_item_end(item_id)?.is_some();
        self.ends.insert(item_id.to_owned(), holds);
        Ok(holds)
    }

    fn item_starts(&mut self, item_id: &str) -> Result<&[Start]> {
        if !self.starts.contains_key(item_id) {
            let starts = self.reader.item_starts(item_id)?;
            self.starts.insert(item_id.to_owned(), starts);
        }
        Ok(self
            .starts
            .get(item_id)
            .map(Vec::as_slice)
            .unwrap_or_default())
    }

    /// The project of a queue item: the run's when it names one, else the one the item's
    /// project key names. Returns the ref and the project's id.
    fn project(&self, project_id: Option<&str>, item: Option<&Item>) -> (Value, Option<String>) {
        if let Some(project) = project_id.and_then(|id| self.projects.get(id)) {
            return (project_ref(project), Some(project.id.clone()));
        }
        let Some(item) = item else {
            return (Value::Null, None);
        };
        match self
            .projects
            .values()
            .find(|project| project.key == item.project_key)
        {
            Some(project) => (project_ref(project), Some(project.id.clone())),
            None => (key_project_ref(&item.project_key), None),
        }
    }

    fn default_cwd(&self, project_id: Option<&str>) -> Option<&str> {
        project_id
            .and_then(|id| self.projects.get(id))
            .map(|project| project.default_cwd.as_str())
    }
}

/// The refusal of a start as a stop lists it:
/// `{ receiptId, bindingId, workflow, reason, refusedAt, fileSetting? }`.
fn stopped_refusal(start: &Start) -> Value {
    let mut refusal = Map::new();
    refusal.insert("receiptId".to_owned(), json!(receipt_id_of(start)));
    refusal.insert(
        "bindingId".to_owned(),
        json!(start.binding.as_deref().unwrap_or("")),
    );
    refusal.insert("workflow".to_owned(), json!(start.workflow));
    refusal.insert("reason".to_owned(), json!(refusal_reason(start)));
    refusal.insert("refusedAt".to_owned(), json!(refused_at(start)));
    if let Some(setting) = start
        .refusal
        .as_ref()
        .and_then(|refusal| refusal.get("fileSetting"))
    {
        refusal.insert("fileSetting".to_owned(), setting.clone());
    }
    Value::Object(refusal)
}

/// The receipt a start is known by: the receipt of the event behind it, else its own id.
fn receipt_id_of(start: &Start) -> &str {
    start.receipt_id.as_deref().unwrap_or(&start.id)
}

fn refusal_reason(start: &Start) -> String {
    start
        .refusal
        .as_ref()
        .and_then(|refusal| refusal.get("reason"))
        .and_then(Value::as_str)
        .or(start.reason_code.as_deref())
        .unwrap_or("refused")
        .to_owned()
}

fn refused_at(start: &Start) -> &str {
    start.decided_at.as_deref().unwrap_or(&start.created_at)
}

/// SQL: a refused start the end of run `r`, or its settled asks, caused. A refusal at a
/// limit stops the item only when the start was on the run's own item.
const CAUSED_REFUSAL: &str = "s.status = 'refused'
           AND json_extract(s.cause, '$.kind') IN ('run_ended', 'asks_settled')
           AND json_extract(s.cause, '$.runId') = r.id
           AND (s.reason_code IS NOT 'limit' OR s.item_id IS r.item_id)";

impl Reader {
    /// The runs paused now, most recently started first: the order Legacy lists the items
    /// they hold in.
    pub(crate) fn paused_runs(&self) -> Result<Vec<Run>> {
        let mut statement = self.conn.prepare_cached(
            "SELECT r.* FROM runs r WHERE r.status = 'paused'
              ORDER BY r.started_at DESC, r.seq DESC",
        )?;
        let rows = statement.query_map([], run_row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// The top-level runs that have not ended and whose process was found gone, oldest
    /// first.
    fn lost_runs(&self) -> Result<Vec<Run>> {
        let mut statement = self.conn.prepare_cached(
            "SELECT r.* FROM runs r
              WHERE r.status IN ('pending', 'running', 'paused')
                AND r.parent_run_id IS NULL AND r.lost_at IS NOT NULL
              ORDER BY r.started_at, r.seq",
        )?;
        let rows = statement.query_map([], run_row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// The steps that stopped their item and are still its last step: a completed run that
    /// recorded a stop or whose end caused a refused start, or a failed top-level run. A
    /// run that only observes its item is no step: it is never listed and ends no stop. Any
    /// step after this one, in any status, ends the stop. A run that still has an open ask
    /// is not listed: the ask is what needs someone, and the stop shows once it closes.
    ///
    /// Follows `listStoppedItemRuns` in the workflow contract.
    /// Legacy writes a refusal onto the run that caused the start; here the refused start is
    /// the record, and the read joins it.
    fn stopped_runs(&self) -> Result<Vec<Run>> {
        let mut statement = self.conn.prepare_cached(&format!(
            "SELECT r.* FROM runs r
              WHERE r.item_id IS NOT NULL AND r.observer = 0
                AND ((r.status = 'completed'
                      AND (r.stop IS NOT NULL
                           OR EXISTS (SELECT 1 FROM starts s WHERE {CAUSED_REFUSAL})))
                  OR (r.status = 'failed' AND r.parent_run_id IS NULL))
                AND NOT EXISTS (
                  SELECT 1 FROM runs n
                   WHERE n.item_id = r.item_id AND n.id <> r.id AND n.observer = 0
                     AND (n.started_at > r.started_at
                          OR (n.started_at = r.started_at AND n.seq > r.seq)))
                AND NOT EXISTS (
                  SELECT 1 FROM asks a WHERE a.run_id = r.id AND a.closed_as IS NULL)
              ORDER BY r.started_at, r.seq"
        ))?;
        let rows = statement.query_map([], run_row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// The refused starts the end of `run`, or its settled asks, caused, in the order they
    /// were refused.
    fn refusals_caused_by(&self, run: &Run) -> Result<Vec<Start>> {
        let mut statement = self.conn.prepare_cached(&format!(
            "SELECT s.* FROM starts s JOIN runs r ON r.id = ?1
              WHERE {CAUSED_REFUSAL}
              ORDER BY COALESCE(s.decided_at, s.created_at), s.position"
        ))?;
        let rows = statement.query_map(params![run.id], start_row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// What stopped the item at the end of `run`; `None` for a completed run that recorded
    /// no stop and caused no refused start.
    fn stop_of(&self, run: &Run) -> Result<Option<Stop>> {
        if run.status == RunStatus::Failed {
            // A failed run stopped its item by failing: nothing moves it on by itself.
            return Ok(Some(Stop {
                summary: Value::Null,
                limit: None,
                refused: Vec::new(),
            }));
        }
        let recorded = run.stop.as_ref().filter(|stop| stop.is_object());
        let mut stop = Stop {
            summary: recorded
                .and_then(|stop| stop.get("summary"))
                .filter(|summary| summary.is_string())
                .cloned()
                .unwrap_or(Value::Null),
            limit: recorded
                .and_then(|stop| stop.get("limit"))
                .filter(|limit| limit.is_object())
                .cloned(),
            refused: recorded
                .and_then(|stop| stop.get("refused"))
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default(),
        };
        let caused = self.refusals_caused_by(run)?;
        for start in &caused {
            if start.reason_code.as_deref() == Some(REASON_LIMIT) {
                // The latest refusal at a limit is the one that stands.
                if recorded.and_then(|stop| stop.get("limit")).is_none() {
                    stop.limit = Some(self.stopped_limit(start)?);
                }
                continue;
            }
            let (receipt, binding) = (receipt_id_of(start), start.binding.as_deref().unwrap_or(""));
            let known = stop.refused.iter().any(|refusal| {
                refusal.get("receiptId").and_then(Value::as_str) == Some(receipt)
                    && refusal.get("bindingId").and_then(Value::as_str) == Some(binding)
            });
            if !known {
                stop.refused.push(stopped_refusal(start));
            }
        }
        if recorded.is_none() && caused.is_empty() {
            return Ok(None);
        }
        Ok(Some(stop))
    }

    /// The limit a refused start stood at, as a stop shows it:
    /// `{ name, starts, granted, used, bindingId, workflow }`. The engine records it in the
    /// start's refusal; a refusal without one is read from where the limit stands now.
    fn stopped_limit(&self, start: &Start) -> Result<Value> {
        if let Some(limit) = start
            .refusal
            .as_ref()
            .and_then(|refusal| refusal.get("limit"))
            .filter(|limit| limit.is_object())
        {
            return Ok(limit.clone());
        }
        let binding = start.binding.as_deref().unwrap_or("");
        Ok(match (&start.limit, &start.item_id) {
            (Some(limit), Some(item_id)) => {
                let standing = self.limit_standing(item_id, limit)?;
                json!({
                    "name": standing.name,
                    "starts": standing.starts,
                    "granted": standing.granted,
                    "used": standing.used,
                    "bindingId": binding,
                    "workflow": start.workflow,
                })
            }
            _ => json!({ "bindingId": binding, "workflow": start.workflow }),
        })
    }

    /// The refused starts no run's end caused that are still their item's newest step: a
    /// start an event, a node or a hand caused, or one whose causing run is gone. A later
    /// start of the same binding on the item, or a step started on the item since, closes
    /// it. A refused start that names no item has nothing to be listed on.
    ///
    /// Follows `listStoredRefusedStarts` and `itemRanSince` in
    /// the workflow contract.
    fn refused_starts(&self) -> Result<Vec<Start>> {
        let mut statement = self.conn.prepare_cached(
            "SELECT s.* FROM starts s
              WHERE s.status = 'refused' AND s.item_id IS NOT NULL
                AND NOT (json_extract(s.cause, '$.kind') IS NOT NULL
                         AND json_extract(s.cause, '$.kind') IN ('run_ended', 'asks_settled')
                         AND EXISTS (SELECT 1 FROM runs c
                                      WHERE c.id = json_extract(s.cause, '$.runId')))
                AND NOT EXISTS (
                  SELECT 1 FROM starts l
                   WHERE l.binding IS s.binding AND s.binding IS NOT NULL
                     AND l.item_id = s.item_id AND l.observer = 0
                     AND l.status IN ('queued', 'started', 'dropped')
                     AND l.position > s.position)
                AND NOT EXISTS (
                  SELECT 1 FROM runs w
                   WHERE w.item_id = s.item_id AND w.parent_run_id IS NULL AND w.observer = 0
                     AND w.started_at > COALESCE(s.decided_at, s.created_at))
              ORDER BY COALESCE(s.decided_at, s.created_at), s.binding, s.position",
        )?;
        let rows = statement.query_map([], start_row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Every open item of the installation, in the original listing order: the items paused
    /// runs hold (most recently started run first), then the runs whose process is gone
    /// (oldest first), then the items no run holds: open asks, stopped items, refused
    /// starts. Without `lost_owners` the second group is left out, as an item read wants it:
    /// a holder whose process is gone is reported on the start held behind it.
    ///
    /// Follows `listAttentionQueue` in the workflow contract.
    pub(crate) fn attention_queue(&self, lost_owners: bool) -> Result<Vec<QueueItem>> {
        let mut lookup = Lookup::new(self)?;
        let mut queue = Vec::new();
        for run in self.paused_runs()? {
            queue.push(usage_limit_item(&mut lookup, &run)?);
        }
        if lost_owners {
            for run in self.lost_runs()? {
                queue.push(owner_lost_item(&mut lookup, &run)?);
            }
        }
        for ask in self.open_asks()? {
            if lookup.end_holds(&ask.item_id)? {
                continue;
            }
            queue.push(ask_item(&mut lookup, &ask)?);
        }
        for run in self.stopped_runs()? {
            if let Some(item) = self.stopped_item(&mut lookup, &run)? {
                queue.push(item);
            }
        }
        for start in self.refused_starts()? {
            queue.push(refused_start_item(&mut lookup, &start)?);
        }
        Ok(queue)
    }

    /// The queue item of an item `run` stopped, or `None` when the stop does not show: a
    /// start the run caused still waits on the item, the item is done (merged, or its end
    /// holds), or the run stopped quietly while the item waits on an open dependency.
    ///
    /// Follows `listStoppedItemRuns` in the workflow contract
    /// and `stoppedItems` in the workflow contract.
    fn stopped_item(&self, lookup: &mut Lookup<'_>, run: &Run) -> Result<Option<QueueItem>> {
        let Some(item_id) = run.item_id.as_deref() else {
            return Ok(None);
        };
        // A step the run's end started is the item's next step once its run exists; while
        // it waits, whether anything followed is not decided yet.
        let held_back = lookup.item_starts(item_id)?.iter().any(|start| {
            start.status.is_waiting()
                && !start.observer
                && start.cause.run_id() == Some(run.id.as_str())
        });
        if held_back || self.own_close(item_id)?.is_some() {
            return Ok(None);
        }
        let Some(stop) = self.stop_of(run)? else {
            return Ok(None);
        };
        let failed = run.status == RunStatus::Failed;
        if !failed && stop.limit.is_none() && stop.refused.is_empty() {
            let links = self.item_links(item_id)?;
            let waits = self
                .depends_on(item_id, &links)?
                .iter()
                .any(|(_, state)| *state == "open");
            if waits {
                return Ok(None);
            }
        }
        let item = lookup.item(Some(item_id))?;
        let (project, project_id) = lookup.project(run.project_id.as_deref(), item.as_ref());
        let reference = format!("stopped:{}", run.id);
        let paused_at = stop
            .refused
            .last()
            .and_then(|refusal| refusal.get("refusedAt"))
            .and_then(Value::as_str)
            .map(str::to_owned)
            .or_else(|| run.completed_at.clone());
        let mut fields = base(
            "stopped",
            &reference,
            project,
            item.as_ref(),
            paused_at.as_deref(),
        );
        fields.insert(
            "stoppedIn".to_owned(),
            json!({ "runId": run.id, "workflow": run.workflow, "outcome": run.outcome }),
        );
        fields.insert("summary".to_owned(), stop.summary.clone());
        if let Some(limit) = &stop.limit {
            fields.insert("limit".to_owned(), limit.clone());
        }
        if !stop.refused.is_empty() {
            fields.insert("refused".to_owned(), Value::Array(stop.refused.clone()));
        }
        if failed {
            fields.insert("failed".to_owned(), json!({ "error": failure_reason(run) }));
        }
        fields.insert(
            "checkout".to_owned(),
            json!(lookup.default_cwd(project_id.as_deref())),
        );
        Ok(Some(QueueItem {
            kind: "stopped",
            reference,
            paused_at,
            held_by_run: None,
            item_id: Some(item_id.to_owned()),
            project_id,
            json: Value::Object(fields),
        }))
    }

    /// The attention list the API serves: `{ runs, items, answerRefusals }`. `items` are
    /// the open items, oldest first, of the whole installation or of one project; `runs`
    /// are the paused runs that hold listed items, as run rows. `answerRefusals` is empty:
    /// who may answer is the caller's to decide.
    ///
    /// Follows `GET /api/runs/attention` in
    /// the workflow contract.
    pub fn attention(&self, project_id: Option<&str>) -> Result<Value> {
        self.snapshot(|reader| {
            let mut selected: Vec<QueueItem> = reader
                .attention_queue(true)?
                .into_iter()
                .filter(|item| project_id.is_none_or(|id| item.project_id.as_deref() == Some(id)))
                .collect();
            selected.sort_by(compare_age);
            let holders: HashSet<&str> = selected
                .iter()
                .filter_map(|item| item.held_by_run.as_deref())
                .collect();
            let mut runs = Vec::new();
            for run in reader.paused_runs()? {
                if holders.contains(run.id.as_str()) {
                    runs.push(reader.run_json(&run)?);
                }
            }
            let items: Vec<Value> = selected.into_iter().map(|item| item.json).collect();
            Ok(json!({ "runs": runs, "items": items, "answerRefusals": {} }))
        })
    }
}

/// A run paused at the usage limit: it tries again by itself at `resetAt` and needs no
/// answer.
fn usage_limit_item(lookup: &mut Lookup<'_>, run: &Run) -> Result<QueueItem> {
    let item = lookup.item(run.item_id.as_deref())?;
    let (project, project_id) = lookup.project(run.project_id.as_deref(), item.as_ref());
    let wait = run.wait.as_ref();
    let text = |key: &str| wait.and_then(|wait| wait.get(key)).and_then(Value::as_str);
    let paused_at = text("since").map(str::to_owned);
    let mut fields = base(
        "usage_limit",
        &run.id,
        project,
        item.as_ref(),
        paused_at.as_deref(),
    );
    let mut held = held_run(run);
    held.insert("node".to_owned(), json!(text("node")));
    fields.insert("run".to_owned(), Value::Object(held));
    fields.insert("resetAt".to_owned(), json!(text("resumeAt")));
    if let Some(provider) = text("provider") {
        fields.insert("provider".to_owned(), json!(provider));
    }
    Ok(QueueItem {
        kind: "usage_limit",
        reference: run.id.clone(),
        paused_at,
        held_by_run: Some(run.id.clone()),
        item_id: run.item_id.clone(),
        project_id,
        json: Value::Object(fields),
    })
}

/// A top-level run that needs a process to move and whose process is gone. It still holds
/// whatever it held; resuming or cancelling it moves it.
fn owner_lost_item(lookup: &mut Lookup<'_>, run: &Run) -> Result<QueueItem> {
    let item = lookup.item(run.item_id.as_deref())?;
    let (project, project_id) = lookup.project(run.project_id.as_deref(), item.as_ref());
    let mut fields = base("owner_lost", &run.id, project, item.as_ref(), None);
    fields.insert("run".to_owned(), Value::Object(held_run(run)));
    fields.insert("observedStatus".to_owned(), json!(run.status.as_str()));
    if run.status == RunStatus::Pending {
        // A start that was admitted and that nothing executes: its request is its run.
        fields.insert(
            "start".to_owned(),
            json!({ "requestId": run.id, "hostId": crate::item::LOCAL_HOST }),
        );
    }
    Ok(QueueItem {
        kind: "owner_lost",
        reference: run.id.clone(),
        paused_at: None,
        held_by_run: Some(run.id.clone()),
        item_id: run.item_id.clone(),
        project_id,
        json: Value::Object(fields),
    })
}

/// An ask a completed run left: a question with the reserved `other` option, held by no
/// run.
///
/// Follows `askQueueItem` in the workflow contract.
fn ask_item(lookup: &mut Lookup<'_>, ask: &Ask) -> Result<QueueItem> {
    let item = lookup.item(Some(&ask.item_id))?;
    let run_project = lookup
        .reader
        .run(&ask.run_id)?
        .and_then(|run| run.project_id);
    let (project, project_id) = lookup.project(run_project.as_deref(), item.as_ref());
    let reference = ask.attention_ref();
    let mut fields = base(
        "attention",
        &reference,
        project,
        item.as_ref(),
        Some(&ask.opened_at),
    );
    fields.insert("message".to_owned(), json!(ask.question));
    fields.insert("form".to_owned(), json!("select"));
    let mut options: Vec<Value> = ask
        .options
        .iter()
        .map(|option| {
            let mut shown = Map::new();
            shown.insert("id".to_owned(), json!(option.id));
            if let Some(label) = &option.label {
                shown.insert("label".to_owned(), json!(label));
            }
            shown.insert("does".to_owned(), json!(option.does));
            shown.insert("cost".to_owned(), json!(option.cost));
            Value::Object(shown)
        })
        .collect();
    options.push(json!({ "id": OTHER_OPTION_ID, "label": "Other", "does": OTHER_OPTION_DOES }));
    fields.insert("options".to_owned(), Value::Array(options));
    fields.insert("other".to_owned(), json!(true));
    match (&ask.recommendation, &ask.no_recommendation) {
        (Some(recommendation), _) => {
            fields.insert(
                "recommendation".to_owned(),
                json!({ "option": recommendation.option, "why": recommendation.why }),
            );
        }
        (None, Some(why)) => {
            fields.insert("noRecommendation".to_owned(), json!(why));
        }
        (None, None) => {}
    }
    fields.insert("context".to_owned(), json!(ask.context));
    let artifacts: Vec<Value> = ask
        .artifacts
        .iter()
        .map(|artifact| {
            json!({
                "type": artifact.get("type"),
                "run_id": artifact.get("run_id"),
                "path": artifact.get("path"),
            })
        })
        .collect();
    fields.insert("artifacts".to_owned(), Value::Array(artifacts));
    fields.insert(
        "askedIn".to_owned(),
        json!({ "runId": ask.run_id, "workflow": ask.workflow }),
    );
    Ok(QueueItem {
        kind: "attention",
        reference,
        paused_at: Some(ask.opened_at.clone()),
        held_by_run: None,
        item_id: Some(ask.item_id.clone()),
        project_id,
        json: Value::Object(fields),
    })
}

/// A start no run's end caused, refused, and still its item's newest step. It takes no
/// answer; a run on the item, or a later start of the same binding on it, closes it.
///
/// Follows `refusedStartItems` in the workflow contract.
fn refused_start_item(lookup: &mut Lookup<'_>, start: &Start) -> Result<QueueItem> {
    let item = lookup.item(start.item_id.as_deref())?;
    let (project, project_id) = lookup.project(start.project_id.as_deref(), item.as_ref());
    let binding = start.binding.as_deref().unwrap_or("");
    let reference = format!("refused:{}:{binding}", receipt_id_of(start));
    let refused_at = refused_at(start).to_owned();
    let mut fields = base(
        "refused_start",
        &reference,
        project,
        item.as_ref(),
        Some(&refused_at),
    );
    let mut refused = Map::new();
    refused.insert("receiptId".to_owned(), json!(receipt_id_of(start)));
    refused.insert("bindingId".to_owned(), json!(binding));
    refused.insert("hostId".to_owned(), Value::Null);
    refused.insert(
        "workflow".to_owned(),
        json!(Some(start.workflow.as_str()).filter(|workflow| !workflow.is_empty())),
    );
    refused.insert(
        "itemKey".to_owned(),
        json!(item.as_ref().map(|item| item.key.as_str())),
    );
    refused.insert("reason".to_owned(), json!(refusal_reason(start)));
    for detail in ["limit", "fileSetting"] {
        if let Some(value) = start
            .refusal
            .as_ref()
            .and_then(|refusal| refusal.get(detail))
        {
            refused.insert(detail.to_owned(), value.clone());
        }
    }
    fields.insert("start".to_owned(), Value::Object(refused));
    Ok(QueueItem {
        kind: "refused_start",
        reference,
        paused_at: Some(refused_at),
        held_by_run: None,
        item_id: start.item_id.clone(),
        project_id,
        json: Value::Object(fields),
    })
}
