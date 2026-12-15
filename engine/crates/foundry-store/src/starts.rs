use std::collections::BTreeMap;

use rusqlite::{OptionalExtension, Row, params};
use serde_json::{Value, json};

use crate::error::{Result, StoreError};
use crate::model::{
    LimitStanding, NewEvent, NewReceipt, NewStart, Overlap, Receipt, Start, StartCause, StartLimit,
    StartStatus,
};
use crate::store::{
    Reader, Tx, bad_column, json_col, json_col_required, json_text, json_text_opt, new_id,
};

/// SQL true for a start that counts under a limit or raises one.
const LIMIT_ROWS: &str = "(limit_name IS NOT NULL OR grants_limit IS NOT NULL)";

pub(crate) fn start_row(row: &Row<'_>) -> rusqlite::Result<Start> {
    let status: String = row.get("status")?;
    let overlap: Option<String> = row.get("overlap")?;
    let limit_name: Option<String> = row.get("limit_name")?;
    let limit = match limit_name {
        None => None,
        Some(name) => Some(StartLimit {
            name,
            starts: row.get::<_, Option<i64>>("limit_starts")?.unwrap_or(0),
            reset_on: row.get("limit_reset_on")?,
        }),
    };
    Ok(Start {
        position: row.get("position")?,
        id: row.get("id")?,
        project_id: row.get("project_id")?,
        item_id: row.get("item_id")?,
        workflow: row.get("workflow")?,
        binding: row.get("binding")?,
        receipt_id: row.get("receipt_id")?,
        cause: StartCause::from_json(json_col(row, "cause")?.as_ref()),
        status: StartStatus::parse(&status).map_err(bad_column)?,
        reason_code: row.get("reason_code")?,
        reason: row.get("reason")?,
        refusal: json_col(row, "refusal")?,
        inputs: json_col_required(row, "inputs")?,
        resource: row.get("resource")?,
        overlap: overlap
            .as_deref()
            .map(Overlap::parse)
            .transpose()
            .map_err(bad_column)?,
        limit,
        grants_limit: row.get("grants_limit")?,
        observer: row.get::<_, i64>("observer")? != 0,
        blocker_run_id: row.get("blocker_run_id")?,
        checkout: json_col(row, "checkout")?,
        created_at: row.get("created_at")?,
        held_at: row.get("held_at")?,
        decided_at: row.get("decided_at")?,
    })
}

fn receipt_row(row: &Row<'_>) -> rusqlite::Result<Receipt> {
    Ok(Receipt {
        id: row.get("id")?,
        source: row.get("source")?,
        delivery_id: row.get("delivery_id")?,
        received_at: row.get("received_at")?,
        occurred_at: row.get("occurred_at")?,
        outcome: row.get("outcome")?,
        reason: row.get("reason")?,
        item_key: row.get("item_key")?,
    })
}

/// What becomes of a waiting start.
#[derive(Debug, Clone, PartialEq)]
pub struct StartDecision {
    /// The status it takes.
    pub status: StartStatus,
    /// A machine-readable reason (see the `REASON_*` constants of the model).
    pub reason_code: Option<String>,
    /// The reason in a sentence.
    pub reason: Option<String>,
    /// For a refusal, what the attention list shows: `{ reason, limit?, fileSetting? }`.
    pub refusal: Option<Value>,
    /// The run it waits behind or was dropped for.
    pub blocker_run_id: Option<String>,
}

impl StartDecision {
    /// A decision for this status with no reason given.
    pub fn new(status: StartStatus) -> StartDecision {
        StartDecision {
            status,
            reason_code: None,
            reason: None,
            refusal: None,
            blocker_run_id: None,
        }
    }

    /// The same decision, for this reason.
    pub fn because(mut self, code: &str, reason: impl Into<String>) -> StartDecision {
        self.reason_code = Some(code.to_owned());
        self.reason = Some(reason.into());
        self
    }
}

/// The latest reset of a limit on an item.
///
/// Follows `StartLimitReset` in the workflow contract.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LimitReset {
    /// When the limit's `reset_on` workflow completed on the item.
    pub at: String,
    /// The highest start position written before the reset.
    pub after_position: i64,
    /// The item's limit starts that still waited then, and so run after the reset.
    pub queued_ids: Vec<String>,
}

/// The limits that stand on an item, and which limit each of its starts counted under.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ItemLimits {
    /// Each limit a start of the item names, in the order the names first appeared, by its
    /// latest recorded spec.
    pub limits: Vec<LimitStanding>,
    /// Start id (which is its run's id) to the name of the limit it counted under.
    pub counted_under: BTreeMap<String, String>,
}

/// One start as the limit arithmetic reads it.
struct LimitRow {
    id: String,
    position: i64,
    status: StartStatus,
    /// The start's run ended without ever executing: the start it counted never ran.
    ended_unstarted: bool,
    counted: Option<StartLimit>,
    grant: Option<String>,
}

fn after_reset(row: &LimitRow, reset: Option<&LimitReset>) -> bool {
    match reset {
        None => true,
        Some(reset) => row.position > reset.after_position || reset.queued_ids.contains(&row.id),
    }
}

/// Where `limit` stands given the item's limit rows, counting from `reset`.
///
/// Follows `startLimitStanding` in the workflow contract: a start
/// counts while it waits in the queue, or once started unless its run ended unstarted; a
/// grant counts once its start has started.
fn standing(limit: &StartLimit, rows: &[LimitRow], reset: Option<&LimitReset>) -> LimitStanding {
    let used = rows
        .iter()
        .filter(|row| {
            row.counted
                .as_ref()
                .is_some_and(|counted| counted.name == limit.name)
                && (row.status == StartStatus::Queued
                    || (row.status == StartStatus::Started && !row.ended_unstarted))
                && after_reset(row, reset)
        })
        .count();
    let granted = rows
        .iter()
        .filter(|row| {
            row.grant.as_deref() == Some(limit.name.as_str())
                && row.status == StartStatus::Started
                && after_reset(row, reset)
        })
        .count();
    let used = i64::try_from(used).unwrap_or(i64::MAX);
    let granted = i64::try_from(granted).unwrap_or(i64::MAX);
    LimitStanding {
        name: limit.name.clone(),
        starts: limit.starts,
        reset_on: limit.reset_on.clone(),
        since: reset.map(|reset| reset.at.clone()),
        granted,
        used,
        left: (limit.starts + granted - used).max(0),
    }
}

impl Reader {
    /// The start with this id.
    pub fn start(&self, id: &str) -> Result<Option<Start>> {
        Ok(self
            .conn
            .query_row("SELECT * FROM starts WHERE id = ?1", params![id], start_row)
            .optional()?)
    }

    /// Every start of an item, in queue order.
    pub fn item_starts(&self, item_id: &str) -> Result<Vec<Start>> {
        let mut statement = self
            .conn
            .prepare_cached("SELECT * FROM starts WHERE item_id = ?1 ORDER BY position")?;
        let rows = statement.query_map(params![item_id], start_row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Every start with this status, in queue order.
    pub fn starts_in(&self, status: StartStatus) -> Result<Vec<Start>> {
        let mut statement = self
            .conn
            .prepare_cached("SELECT * FROM starts WHERE status = ?1 ORDER BY position")?;
        let rows = statement.query_map(params![status.as_str()], start_row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Every start that still waits to run (queued or held), in queue order.
    pub fn waiting_starts(&self) -> Result<Vec<Start>> {
        let mut statement = self.conn.prepare_cached(
            "SELECT * FROM starts WHERE status IN ('queued', 'held') ORDER BY position",
        )?;
        let rows = statement.query_map([], start_row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// The receipt of the delivery `delivery_id` from `source`, when it was already received.
    pub fn receipt(&self, source: &str, delivery_id: &str) -> Result<Option<Receipt>> {
        Ok(self
            .conn
            .query_row(
                "SELECT * FROM receipts WHERE source = ?1 AND delivery_id = ?2",
                params![source, delivery_id],
                receipt_row,
            )
            .optional()?)
    }

    /// The latest reset of `workflow` on the item, or `None` when it never completed there
    /// while the item had a limit.
    ///
    /// Follows `lastStartLimitReset` in the workflow contract.
    pub fn last_limit_reset(&self, item_id: &str, workflow: &str) -> Result<Option<LimitReset>> {
        let row = self
            .conn
            .query_row(
                "SELECT reset_at, after_position, queued_ids FROM limit_resets
                  WHERE item_id = ?1 AND workflow = ?2 ORDER BY id DESC LIMIT 1",
                params![item_id, workflow],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, i64>(1)?,
                        row.get::<_, String>(2)?,
                    ))
                },
            )
            .optional()?;
        let Some((at, after_position, queued_ids)) = row else {
            return Ok(None);
        };
        Ok(Some(LimitReset {
            at,
            after_position,
            queued_ids: serde_json::from_str(&queued_ids)?,
        }))
    }

    fn limit_rows(&self, item_id: &str) -> Result<Vec<LimitRow>> {
        // A start's run is written with no execution claim and gets one when it begins to
        // execute, so a run that ended without one ended while still pending: its start
        // never ran. A start whose run row is gone keeps counting.
        let mut statement = self.conn.prepare_cached(
            "SELECT q.id, q.position, q.status, q.limit_name, q.limit_starts, q.limit_reset_on,
                    q.grants_limit,
                    CASE WHEN q.status = 'started'
                          AND w.status IN ('completed', 'failed', 'cancelled')
                          AND w.claim_seq IS NULL
                         THEN 1 ELSE 0 END AS ended_unstarted
               FROM starts q LEFT JOIN runs w ON w.id = q.id
              WHERE q.item_id = ?1
                AND (q.limit_name IS NOT NULL OR q.grants_limit IS NOT NULL)
              ORDER BY q.position",
        )?;
        let rows = statement.query_map(params![item_id], |row| {
            let status: String = row.get("status")?;
            let name: Option<String> = row.get("limit_name")?;
            Ok(LimitRow {
                id: row.get("id")?,
                position: row.get("position")?,
                status: StartStatus::parse(&status).map_err(bad_column)?,
                ended_unstarted: row.get::<_, i64>("ended_unstarted")? == 1,
                counted: match name {
                    None => None,
                    Some(name) => Some(StartLimit {
                        name,
                        starts: row.get::<_, Option<i64>>("limit_starts")?.unwrap_or(0),
                        reset_on: row.get("limit_reset_on")?,
                    }),
                },
                grant: row.get("grants_limit")?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    fn reset_of(&self, item_id: &str, limit: &StartLimit) -> Result<Option<LimitReset>> {
        match &limit.reset_on {
            None => Ok(None),
            Some(workflow) => self.last_limit_reset(item_id, workflow),
        }
    }

    /// Where `limit` stands on the item now: what admission asks before it lets a limited
    /// start through. `left == 0` means the start is refused.
    pub fn limit_standing(&self, item_id: &str, limit: &StartLimit) -> Result<LimitStanding> {
        let rows = self.limit_rows(item_id)?;
        let reset = self.reset_of(item_id, limit)?;
        Ok(standing(limit, &rows, reset.as_ref()))
    }

    /// The limits that stand on the item, each by its latest recorded spec, and the limit
    /// each start counted under.
    ///
    /// Follows `readItemStartLimits` in the workflow contract.
    pub fn item_limits(&self, item_id: &str) -> Result<ItemLimits> {
        let rows = self.limit_rows(item_id)?;
        let mut counted_under = BTreeMap::new();
        // Queue order, so the latest spec of a name wins and names keep their first place.
        let mut specs: Vec<StartLimit> = Vec::new();
        for row in &rows {
            let Some(counted) = &row.counted else {
                continue;
            };
            counted_under.insert(row.id.clone(), counted.name.clone());
            match specs.iter_mut().find(|spec| spec.name == counted.name) {
                Some(spec) => *spec = counted.clone(),
                None => specs.push(counted.clone()),
            }
        }
        let mut limits = Vec::with_capacity(specs.len());
        for spec in &specs {
            let reset = self.reset_of(item_id, spec)?;
            limits.push(standing(spec, &rows, reset.as_ref()));
        }
        Ok(ItemLimits {
            limits,
            counted_under,
        })
    }
}

impl Tx<'_> {
    /// Record an outside event's delivery. Returns the receipt and whether this call wrote
    /// it: `false` means the delivery was already received and must not be handled again.
    pub fn record_receipt(&self, receipt: NewReceipt) -> Result<(Receipt, bool)> {
        if let Some(known) = self.receipt(&receipt.source, &receipt.delivery_id)? {
            return Ok((known, false));
        }
        let id = receipt.id.unwrap_or_else(new_id);
        let occurred_at = match receipt.occurred_at.as_deref() {
            None => None,
            Some(at) => Some(self.at(Some(at))?),
        };
        self.conn.execute(
            "INSERT INTO receipts
               (id, source, delivery_id, received_at, occurred_at, outcome, reason, item_key)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                id,
                receipt.source,
                receipt.delivery_id,
                self.now(),
                occurred_at,
                receipt.outcome,
                receipt.reason,
                receipt.item_key
            ],
        )?;
        self.append_event(NewEvent::new("receipt_recorded").data(json!({
            "receiptId": id,
            "source": receipt.source,
            "outcome": receipt.outcome,
            "itemKey": receipt.item_key,
        })))?;
        let written = self
            .receipt(&receipt.source, &receipt.delivery_id)?
            .ok_or_else(|| StoreError::not_found(format!("receipt {id}")))?;
        Ok((written, true))
    }

    /// Record a start in the status admission gave it. Journals `start_recorded`.
    pub fn record_start(&self, start: NewStart) -> Result<Start> {
        if start.workflow.trim().is_empty() {
            return Err(StoreError::invalid("a start needs a workflow"));
        }
        if let Some(limit) = &start.limit
            && limit.starts < 1
        {
            return Err(StoreError::invalid(format!(
                "start limit '{}' allows {} starts; a limit allows at least one",
                limit.name, limit.starts
            )));
        }
        let inputs = match &start.inputs {
            Value::Null => json!({}),
            Value::Object(_) => start.inputs.clone(),
            other => {
                return Err(StoreError::invalid(format!(
                    "a start's inputs are an object, not {other}"
                )));
            }
        };
        let id = start.id.clone().unwrap_or_else(new_id);
        let created_at = self.at(start.created_at.as_deref())?;
        let held_at = (start.status == StartStatus::Held).then(|| created_at.clone());
        let decided_at = (!start.status.is_waiting()).then(|| created_at.clone());
        self.conn.execute(
            "INSERT INTO starts
               (id, project_id, item_id, workflow, binding, receipt_id, cause_kind, cause, status,
                reason_code, reason, refusal, inputs, resource, overlap, limit_name, limit_starts,
                limit_reset_on, grants_limit, observer, blocker_run_id, checkout, created_at,
                held_at, decided_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17,
                     ?18, ?19, ?20, ?21, ?22, ?23, ?24, ?25)",
            params![
                id,
                start.project_id,
                start.item_id,
                start.workflow,
                start.binding,
                start.receipt_id,
                start.cause.kind(),
                start.cause.to_json().as_ref().map(json_text),
                start.status.as_str(),
                start.reason_code,
                start.reason,
                json_text_opt(start.refusal.as_ref()),
                json_text(&inputs),
                start.resource,
                start.overlap.map(Overlap::as_str),
                start.limit.as_ref().map(|limit| limit.name.as_str()),
                start.limit.as_ref().map(|limit| limit.starts),
                start
                    .limit
                    .as_ref()
                    .and_then(|limit| limit.reset_on.as_deref()),
                start.grants_limit,
                i64::from(start.observer),
                start.blocker_run_id,
                json_text_opt(start.checkout.as_ref()),
                created_at,
                held_at,
                decided_at
            ],
        )?;
        self.append_event(
            NewEvent {
                item_id: start.item_id.clone(),
                at: Some(created_at),
                ..NewEvent::new("start_recorded")
            }
            .data(json!({
                "startId": id,
                "workflow": start.workflow,
                "binding": start.binding,
                "status": start.status.as_str(),
                "reasonCode": start.reason_code,
                "reason": start.reason,
            })),
        )?;
        self.start(&id)?
            .ok_or_else(|| StoreError::not_found(format!("start {id}")))
    }

    /// Decide a waiting start: it starts, is dropped or refused, or moves between the queue
    /// and a hold. A start that already left the queue cannot be decided again. Journals
    /// `start_queued`, `start_held`, `start_started`, `start_dropped` or `start_refused`.
    pub fn decide_start(&self, start_id: &str, decision: StartDecision) -> Result<Start> {
        let start = self
            .start(start_id)?
            .ok_or_else(|| StoreError::not_found(format!("start {start_id}")))?;
        if !start.status.is_waiting() {
            return Err(StoreError::invalid(format!(
                "start {start_id} is already {}",
                start.status.as_str()
            )));
        }
        if start.status == decision.status {
            return Err(StoreError::invalid(format!(
                "start {start_id} is already {}",
                start.status.as_str()
            )));
        }
        let now = self.now().to_owned();
        let held_at = match decision.status {
            StartStatus::Held => Some(now.clone()),
            _ => start.held_at.clone(),
        };
        let decided_at = (!decision.status.is_waiting()).then(|| now.clone());
        self.conn.execute(
            "UPDATE starts SET status = ?1, reason_code = ?2, reason = ?3, refusal = ?4,
                    blocker_run_id = COALESCE(?5, blocker_run_id), held_at = ?6, decided_at = ?7
              WHERE id = ?8",
            params![
                decision.status.as_str(),
                decision.reason_code,
                decision.reason,
                json_text_opt(decision.refusal.as_ref()),
                decision.blocker_run_id,
                held_at,
                decided_at,
                start_id
            ],
        )?;
        self.append_event(
            NewEvent {
                item_id: start.item_id.clone(),
                ..NewEvent::new(format!("start_{}", decision.status.as_str()))
            }
            .data(json!({
                "startId": start_id,
                "workflow": start.workflow,
                "binding": start.binding,
                "reasonCode": decision.reason_code,
                "reason": decision.reason,
            })),
        )?;
        self.start(start_id)?
            .ok_or_else(|| StoreError::not_found(format!("start {start_id}")))
    }

    /// Record the completion of a run as a reset of the limits that name its workflow, when
    /// its item has a start that counts under a limit or raises one.
    ///
    /// The reset is recorded in queue order, not by time: the highest start position so far,
    /// and the item's limit starts that still wait, which run after it. Follows
    /// `recordStartLimitReset` in the workflow contract.
    pub(crate) fn record_limit_reset(&self, run_id: &str) -> Result<()> {
        let run = self.require_run(run_id)?;
        let (Some(item_id), Some(completed_at)) = (run.item_id, run.completed_at) else {
            return Ok(());
        };
        let limited: bool = self.conn.query_row(
            &format!("SELECT EXISTS (SELECT 1 FROM starts WHERE item_id = ?1 AND {LIMIT_ROWS})"),
            params![item_id],
            |row| row.get(0),
        )?;
        if !limited {
            return Ok(());
        }
        let last: i64 =
            self.conn
                .query_row("SELECT COALESCE(MAX(position), 0) FROM starts", [], |row| {
                    row.get(0)
                })?;
        let waiting: Vec<String> = {
            let mut statement = self.conn.prepare_cached(&format!(
                "SELECT id FROM starts
                  WHERE item_id = ?1 AND status IN ('queued', 'held') AND {LIMIT_ROWS}
                  ORDER BY position"
            ))?;
            let rows = statement.query_map(params![item_id], |row| row.get::<_, String>(0))?;
            rows.collect::<rusqlite::Result<_>>()?
        };
        self.conn.execute(
            "INSERT INTO limit_resets (item_id, workflow, reset_at, after_position, queued_ids)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![
                item_id,
                run.workflow,
                completed_at,
                last,
                serde_json::to_string(&waiting)?
            ],
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{NewRun, REASON_LIMIT, REASON_OVERLAP, RunEnd, RunStatus};
    use crate::store::testing::TempStore;

    fn limit(name: &str, starts: i64, reset_on: Option<&str>) -> StartLimit {
        StartLimit {
            name: name.to_owned(),
            starts,
            reset_on: reset_on.map(str::to_owned),
        }
    }

    fn limited(item_id: &str, workflow: &str, status: StartStatus, limit: StartLimit) -> NewStart {
        NewStart {
            item_id: Some(item_id.to_owned()),
            binding: Some(format!("{workflow}-after-check-return")),
            limit: Some(limit),
            ..NewStart::new(
                workflow,
                StartCause::RunEnded {
                    run_id: "run-before".to_owned(),
                    source: "build-after-check-return".to_owned(),
                },
                status,
            )
        }
    }

    /// Record a started start and the run it made, claimed or not, and end it when asked.
    fn started_run(
        tx: &Tx<'_>,
        start: NewStart,
        claimed: bool,
        end: Option<RunStatus>,
    ) -> Result<Start> {
        let start = tx.record_start(start)?;
        tx.create_run(NewRun {
            id: Some(start.id.clone()),
            item_id: start.item_id.clone(),
            workflow: start.workflow.clone(),
            inputs: json!({}),
            ..NewRun::default()
        })?;
        if claimed {
            tx.claim_run(&start.id, Value::Null)?;
        }
        if let Some(status) = end {
            tx.end_run(&start.id, RunEnd::new(status))?;
        }
        Ok(start)
    }

    #[test]
    fn a_start_is_recorded_with_everything_admission_knew() {
        let temp = TempStore::new();
        let store = temp.store();
        let (item_id, start) = store
            .transact(|tx| {
                let item = tx.ensure_item("acme/widgets", "issue-1")?;
                let start = tx.record_start(NewStart {
                    project_id: Some("p1".to_owned()),
                    item_id: Some(item.id.clone()),
                    binding: Some("build-after-plan".to_owned()),
                    receipt_id: Some("receipt-1".to_owned()),
                    inputs: json!({ "item": "issue-1" }),
                    resource: Some("item:issue-1".to_owned()),
                    overlap: Some(Overlap::Queue),
                    limit: Some(limit("returns", 2, Some("plan"))),
                    grants_limit: Some("other".to_owned()),
                    observer: true,
                    blocker_run_id: Some("run-0".to_owned()),
                    checkout: Some(json!({ "branch": "foundry/issue-1" })),
                    reason_code: Some("slot".to_owned()),
                    reason: Some("the slot is taken".to_owned()),
                    ..NewStart::new(
                        "build",
                        StartCause::Event {
                            receipt_id: "receipt-1".to_owned(),
                            source: "github".to_owned(),
                        },
                        StartStatus::Queued,
                    )
                })?;
                Ok((item.id, start))
            })
            .expect("commits");
        assert_eq!(start.position, 1);
        assert_eq!(start.status, StartStatus::Queued);
        assert_eq!(start.limit, Some(limit("returns", 2, Some("plan"))));
        assert_eq!(start.overlap, Some(Overlap::Queue));
        assert!(start.observer);
        assert_eq!(start.decided_at, None);
        assert_eq!(start.held_at, None);
        assert_eq!(
            start.cause,
            StartCause::Event {
                receipt_id: "receipt-1".to_owned(),
                source: "github".to_owned()
            }
        );
        let reader = store.reader().expect("opens");
        assert_eq!(reader.start(&start.id).expect("reads"), Some(start.clone()));
        assert_eq!(
            reader.item_starts(&item_id).expect("reads"),
            vec![start.clone()]
        );
        assert_eq!(reader.waiting_starts().expect("reads"), vec![start.clone()]);
        assert_eq!(
            reader.starts_in(StartStatus::Queued).expect("reads"),
            vec![start]
        );
        assert!(
            reader
                .starts_in(StartStatus::Held)
                .expect("reads")
                .is_empty()
        );
        assert_eq!(reader.start("nope").expect("reads"), None);
    }

    #[test]
    fn a_waiting_start_is_decided_once() {
        let temp = TempStore::new();
        let store = temp.store();
        let (held, queued, started, dropped) = store
            .transact(|tx| {
                let item = tx.ensure_item("acme/widgets", "issue-1")?;
                let new = |workflow: &str| NewStart {
                    item_id: Some(item.id.clone()),
                    ..NewStart::new(workflow, StartCause::Manual, StartStatus::Held)
                };
                let a = tx.record_start(new("plan"))?;
                let b = tx.record_start(new("build"))?;
                let queued = tx.decide_start(&a.id, StartDecision::new(StartStatus::Queued))?;
                let started = tx.decide_start(&a.id, StartDecision::new(StartStatus::Started))?;
                let dropped = tx.decide_start(
                    &b.id,
                    StartDecision {
                        blocker_run_id: Some(a.id.clone()),
                        ..StartDecision::new(StartStatus::Dropped)
                            .because(REASON_OVERLAP, "a run of build already holds the item")
                    },
                )?;
                Ok((a, queued, started, dropped))
            })
            .expect("commits");
        assert!(held.held_at.is_some());
        assert_eq!(queued.status, StartStatus::Queued);
        assert_eq!(queued.held_at, held.held_at);
        assert_eq!(started.status, StartStatus::Started);
        assert!(started.decided_at.is_some());
        assert_eq!(dropped.reason_code.as_deref(), Some(REASON_OVERLAP));
        assert_eq!(dropped.blocker_run_id.as_deref(), Some(held.id.as_str()));

        let id = held.id.clone();
        let again = store
            .transact(move |tx| tx.decide_start(&id, StartDecision::new(StartStatus::Dropped)));
        assert!(matches!(again, Err(StoreError::Invalid(_))));
        let missing =
            store.transact(|tx| tx.decide_start("nope", StartDecision::new(StartStatus::Dropped)));
        assert!(matches!(missing, Err(StoreError::NotFound(_))));
    }

    #[test]
    fn a_delivery_is_received_once() {
        let temp = TempStore::new();
        let store = temp.store();
        let new = || NewReceipt {
            id: None,
            source: "github".to_owned(),
            delivery_id: "delivery-1".to_owned(),
            occurred_at: Some("2026-12-11T10:22:49Z".to_owned()),
            outcome: "matched".to_owned(),
            reason: None,
            item_key: Some("issue-1".to_owned()),
        };
        let (first, fresh) = store
            .transact(move |tx| tx.record_receipt(new()))
            .expect("commits");
        assert!(fresh);
        assert_eq!(
            first.occurred_at.as_deref(),
            Some("2026-12-11T10:22:49.000Z")
        );
        let (second, fresh) = store
            .transact(move |tx| tx.record_receipt(new()))
            .expect("commits");
        assert!(!fresh);
        assert_eq!(first, second);
        let reader = store.reader().expect("opens");
        assert_eq!(
            reader.receipt("github", "delivery-1").expect("reads"),
            Some(first)
        );
        assert_eq!(reader.receipt("github", "delivery-2").expect("reads"), None);
    }

    #[test]
    fn a_limit_counts_waiting_and_started_starts_and_stops_at_zero() {
        let temp = TempStore::new();
        let store = temp.store();
        let item_id = store
            .transact(|tx| {
                let item = tx.ensure_item("acme/widgets", "issue-1")?;
                let returns = limit("returns", 2, None);
                // Counts: a start that ran.
                started_run(
                    tx,
                    limited(&item.id, "build", StartStatus::Started, returns.clone()),
                    true,
                    Some(RunStatus::Completed),
                )?;
                // Does not count: its run was cancelled before anything executed it.
                started_run(
                    tx,
                    limited(&item.id, "build", StartStatus::Started, returns.clone()),
                    false,
                    Some(RunStatus::Cancelled),
                )?;
                // Does not count: dropped, refused or held starts.
                tx.record_start(limited(
                    &item.id,
                    "build",
                    StartStatus::Dropped,
                    returns.clone(),
                ))?;
                tx.record_start(NewStart {
                    reason_code: Some(REASON_LIMIT.to_owned()),
                    ..limited(&item.id, "build", StartStatus::Refused, returns.clone())
                })?;
                tx.record_start(limited(
                    &item.id,
                    "build",
                    StartStatus::Held,
                    returns.clone(),
                ))?;
                Ok(item.id)
            })
            .expect("commits");
        let reader = store.reader().expect("opens");
        let returns = limit("returns", 2, None);
        let standing = reader.limit_standing(&item_id, &returns).expect("reads");
        assert_eq!((standing.used, standing.granted, standing.left), (1, 0, 1));
        assert_eq!(standing.since, None);

        // One more waits in the queue: a promised start counts, and the limit is reached.
        let id = item_id.clone();
        store
            .transact(move |tx| {
                tx.record_start(limited(
                    &id,
                    "build",
                    StartStatus::Queued,
                    limit("returns", 2, None),
                ))
            })
            .expect("commits");
        let standing = reader.limit_standing(&item_id, &returns).expect("reads");
        assert_eq!((standing.used, standing.left), (2, 0));

        // A grant raises it by one once its start has started.
        let id = item_id.clone();
        store
            .transact(move |tx| {
                started_run(
                    tx,
                    NewStart {
                        item_id: Some(id.clone()),
                        grants_limit: Some("returns".to_owned()),
                        ..NewStart::new(
                            "build",
                            StartCause::AsksSettled {
                                run_id: "r".to_owned(),
                            },
                            StartStatus::Started,
                        )
                    },
                    true,
                    None,
                )
            })
            .expect("commits");
        let standing = reader.limit_standing(&item_id, &returns).expect("reads");
        assert_eq!((standing.used, standing.granted, standing.left), (2, 1, 1));
    }

    #[test]
    fn a_completion_of_the_reset_workflow_starts_the_count_again() {
        let temp = TempStore::new();
        let store = temp.store();
        let (item_id, waiting_id) = store
            .transact(|tx| {
                let item = tx.ensure_item("acme/widgets", "issue-1")?;
                let returns = limit("returns", 2, Some("plan"));
                started_run(
                    tx,
                    limited(&item.id, "build", StartStatus::Started, returns.clone()),
                    true,
                    Some(RunStatus::Completed),
                )?;
                started_run(
                    tx,
                    limited(&item.id, "build", StartStatus::Started, returns.clone()),
                    true,
                    Some(RunStatus::Completed),
                )?;
                // Still waiting when the reset happens: it runs after it, so it counts after.
                let waiting = tx.record_start(limited(
                    &item.id,
                    "build",
                    StartStatus::Held,
                    returns.clone(),
                ))?;
                assert_eq!(tx.limit_standing(&item.id, &returns)?.left, 0);
                // `plan` completes on the item: the count starts again.
                let plan = tx.create_run(NewRun {
                    item_id: Some(item.id.clone()),
                    workflow: "plan".to_owned(),
                    inputs: json!({}),
                    ..NewRun::default()
                })?;
                tx.claim_run(&plan.id, Value::Null)?;
                tx.end_run(&plan.id, RunEnd::new(RunStatus::Completed))?;
                Ok((item.id, waiting.id))
            })
            .expect("commits");
        let reader = store.reader().expect("opens");
        let returns = limit("returns", 2, Some("plan"));
        let reset = reader
            .last_limit_reset(&item_id, "plan")
            .expect("reads")
            .expect("a reset");
        assert_eq!(reset.after_position, 3);
        assert_eq!(reset.queued_ids, vec![waiting_id.clone()]);
        // Every completion on an item with a limit is recorded under its own workflow.
        assert!(
            reader
                .last_limit_reset(&item_id, "build")
                .expect("reads")
                .is_some()
        );
        assert_eq!(
            reader.last_limit_reset(&item_id, "check").expect("reads"),
            None
        );
        let standing = reader.limit_standing(&item_id, &returns).expect("reads");
        assert_eq!((standing.used, standing.left), (0, 2));
        assert_eq!(standing.since.as_deref(), Some(reset.at.as_str()));

        // The start that waited is released into the queue after the reset: it counts.
        let id = waiting_id.clone();
        store
            .transact(move |tx| tx.decide_start(&id, StartDecision::new(StartStatus::Queued)))
            .expect("commits");
        let standing = reader.limit_standing(&item_id, &returns).expect("reads");
        assert_eq!((standing.used, standing.left), (1, 1));

        let limits = reader.item_limits(&item_id).expect("reads");
        assert_eq!(limits.limits, vec![standing]);
        assert_eq!(limits.counted_under.len(), 3);
        assert_eq!(
            limits.counted_under.get(&waiting_id).map(String::as_str),
            Some("returns")
        );
    }

    #[test]
    fn an_item_without_a_limit_records_no_reset_and_the_latest_spec_wins() {
        let temp = TempStore::new();
        let store = temp.store();
        let (plain, two_specs) = store
            .transact(|tx| {
                let plain = tx.ensure_item("acme/widgets", "issue-1")?;
                let run = tx.create_run(NewRun {
                    item_id: Some(plain.id.clone()),
                    workflow: "plan".to_owned(),
                    inputs: json!({}),
                    ..NewRun::default()
                })?;
                tx.claim_run(&run.id, Value::Null)?;
                tx.end_run(&run.id, RunEnd::new(RunStatus::Completed))?;

                let other = tx.ensure_item("acme/widgets", "issue-2")?;
                tx.record_start(limited(
                    &other.id,
                    "plan",
                    StartStatus::Queued,
                    limit("replans", 1, None),
                ))?;
                tx.record_start(limited(
                    &other.id,
                    "build",
                    StartStatus::Queued,
                    limit("returns", 2, None),
                ))?;
                tx.record_start(limited(
                    &other.id,
                    "plan",
                    StartStatus::Dropped,
                    limit("replans", 3, None),
                ))?;
                Ok((plain.id, other.id))
            })
            .expect("commits");
        let reader = store.reader().expect("opens");
        assert_eq!(
            reader.last_limit_reset(&plain, "plan").expect("reads"),
            None
        );
        assert_eq!(
            reader.item_limits(&plain).expect("reads"),
            ItemLimits::default()
        );
        let limits = reader.item_limits(&two_specs).expect("reads");
        let read: Vec<(&str, i64, i64)> = limits
            .limits
            .iter()
            .map(|limit| (limit.name.as_str(), limit.starts, limit.used))
            .collect();
        assert_eq!(read, [("replans", 3, 1), ("returns", 2, 1)]);
    }

    #[test]
    fn a_limit_allows_at_least_one_start() {
        let temp = TempStore::new();
        let outcome = temp.store().transact(|tx| {
            tx.record_start(limited(
                "item",
                "build",
                StartStatus::Queued,
                limit("returns", 0, None),
            ))
        });
        assert!(matches!(outcome, Err(StoreError::Invalid(_))));
    }
}
