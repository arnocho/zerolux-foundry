//! Runs, their node invocations and attempts, and the agent sessions nodes keep on an item.

use rusqlite::{OptionalExtension, Row, params};
use serde_json::{Value, json};

use crate::error::{Result, StoreError};
use crate::model::{
    AttemptEnd, NewEvent, NewRun, NodeAttempt, NodeEnd, NodeInvocation, NodeSession, Run, RunEnd,
    RunStatus, Usage,
};
use crate::store::{
    Reader, Tx, bad_column, json_col, json_col_required, json_text, json_text_opt, new_id,
};

pub(crate) fn run_row(row: &Row<'_>) -> rusqlite::Result<Run> {
    let status: String = row.get("status")?;
    Ok(Run {
        seq: row.get("seq")?,
        id: row.get("id")?,
        project_id: row.get("project_id")?,
        item_id: row.get("item_id")?,
        parent_run_id: row.get("parent_run_id")?,
        workflow: row.get("workflow")?,
        pack: row.get("pack")?,
        pack_workflow: row.get("pack_workflow")?,
        status: RunStatus::parse(&status).map_err(bad_column)?,
        outcome: row.get("outcome")?,
        observer: row.get::<_, i64>("observer")? != 0,
        inputs: json_col_required(row, "inputs")?,
        result: json_col(row, "result")?,
        error: row.get("error")?,
        stop: json_col(row, "stop")?,
        wait: json_col(row, "wait")?,
        checkout: json_col(row, "checkout")?,
        working_path: row.get("working_path")?,
        branch: row.get("branch")?,
        base_branch: row.get("base_branch")?,
        usage: usage_of(row)?,
        change_size: json_col(row, "change_size")?,
        claim_seq: row.get("claim_seq")?,
        lost_at: row.get("lost_at")?,
        started_at: row.get("started_at")?,
        completed_at: row.get("completed_at")?,
        last_activity_at: row.get("last_activity_at")?,
    })
}

fn usage_of(row: &Row<'_>) -> rusqlite::Result<Usage> {
    Ok(Usage {
        cost_usd: row.get("cost_usd")?,
        tokens_in: row.get("tokens_in")?,
        tokens_out: row.get("tokens_out")?,
        cache_read_tokens: row.get("cache_read_tokens")?,
        cache_write_tokens: row.get("cache_write_tokens")?,
    })
}

fn invocation_row(row: &Row<'_>) -> rusqlite::Result<NodeInvocation> {
    Ok(NodeInvocation {
        id: row.get("id")?,
        run_id: row.get("run_id")?,
        node_id: row.get("node_id")?,
        kind: row.get("kind")?,
        status: row.get("status")?,
        result: row.get("result")?,
        structured_output: json_col(row, "structured_output")?,
        skip_reason: row.get("skip_reason")?,
        skip_cause: json_col(row, "skip_cause")?,
        error: row.get("error")?,
        failure_kind: row.get("failure_kind")?,
        started_at: row.get("started_at")?,
        completed_at: row.get("completed_at")?,
        duration_ms: row.get("duration_ms")?,
    })
}

fn attempt_row(row: &Row<'_>) -> rusqlite::Result<NodeAttempt> {
    Ok(NodeAttempt {
        id: row.get("id")?,
        invocation_id: row.get("invocation_id")?,
        run_id: row.get("run_id")?,
        node_id: row.get("node_id")?,
        number: row.get("number")?,
        status: row.get("status")?,
        result: row.get("result")?,
        structured_output: json_col(row, "structured_output")?,
        session_id: row.get("session_id")?,
        model: row.get("model")?,
        usage: usage_of(row)?,
        num_turns: row.get("num_turns")?,
        error: row.get("error")?,
        failure_kind: row.get("failure_kind")?,
        started_at: row.get("started_at")?,
        completed_at: row.get("completed_at")?,
        duration_ms: row.get("duration_ms")?,
    })
}

/// How many milliseconds lie between two instants of the store; `None` when either does not
/// parse or the second is the earlier.
fn elapsed_ms(from: &str, to: &str) -> Option<i64> {
    let elapsed = crate::clock::to_unix_ms(to)? - crate::clock::to_unix_ms(from)?;
    (elapsed >= 0).then_some(elapsed)
}

impl Reader {
    /// The run with this id.
    pub fn run(&self, id: &str) -> Result<Option<Run>> {
        Ok(self
            .conn
            .query_row(
                "SELECT r.* FROM runs r WHERE r.id = ?1",
                params![id],
                run_row,
            )
            .optional()?)
    }

    /// The runs of an item, in the order they started. Runs that started in the same instant
    /// keep the order they were written in.
    ///
    /// Follows `getItemRuns` in the workflow contract.
    pub fn item_runs(&self, item_id: &str) -> Result<Vec<Run>> {
        let mut statement = self.conn.prepare_cached(
            "SELECT r.* FROM runs r WHERE r.item_id = ?1 ORDER BY r.started_at, r.seq",
        )?;
        let rows = statement.query_map(params![item_id], run_row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// The ids of every run below `roots` by parent, whatever the depth.
    pub fn descendant_run_ids(&self, roots: &[String]) -> Result<Vec<String>> {
        let mut found = Vec::new();
        let mut queue: std::collections::VecDeque<String> = roots.iter().cloned().collect();
        let mut statement = self.conn.prepare_cached(
            "SELECT id FROM runs WHERE parent_run_id = ?1 ORDER BY started_at, seq",
        )?;
        while let Some(id) = queue.pop_front() {
            let children = statement.query_map(params![id], |row| row.get::<_, String>(0))?;
            for child in children {
                let child = child?;
                found.push(child.clone());
                queue.push_back(child);
            }
        }
        Ok(found)
    }

    /// Every run that has not ended, oldest first.
    pub fn live_runs(&self) -> Result<Vec<Run>> {
        let mut statement = self.conn.prepare_cached(
            "SELECT r.* FROM runs r
              WHERE r.status IN ('pending', 'running', 'paused')
              ORDER BY r.started_at, r.seq",
        )?;
        let rows = statement.query_map([], run_row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// How many run trees count against the cap on runs: a tree counts from its top-level
    /// run's admission until every run in it has ended. A pending top-level run whose start
    /// has not been admitted counts for nothing.
    ///
    /// Follows `countedTrees` in the workflow contract.
    pub fn live_tree_count(&self) -> Result<i64> {
        Ok(self.conn.query_row(
            "WITH RECURSIVE up(id, parent_run_id) AS (
               SELECT w.id, w.parent_run_id FROM runs w
                WHERE w.status IN ('pending', 'running', 'paused')
                  AND NOT (w.parent_run_id IS NULL AND w.status = 'pending'
                           AND w.claim_seq IS NULL
                           AND NOT EXISTS (SELECT 1 FROM starts q
                                            WHERE q.id = w.id AND q.status = 'started'))
               UNION
               SELECT p.id, p.parent_run_id FROM runs p JOIN up ON p.id = up.parent_run_id
             )
             SELECT COUNT(*) FROM runs r
              WHERE r.parent_run_id IS NULL AND r.id IN (SELECT id FROM up)",
            [],
            |row| row.get(0),
        )?)
    }

    /// The live runs that hold the slot `resource`: those whose start took it.
    pub fn runs_on_resource(&self, resource: &str) -> Result<Vec<Run>> {
        let mut statement = self.conn.prepare_cached(
            "SELECT r.* FROM runs r JOIN starts s ON s.id = r.id
              WHERE s.resource = ?1 AND r.status IN ('pending', 'running', 'paused')
              ORDER BY r.started_at, r.seq",
        )?;
        let rows = statement.query_map(params![resource], run_row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// The node invocations of a run, in the order they began.
    pub fn node_invocations(&self, run_id: &str) -> Result<Vec<NodeInvocation>> {
        let mut statement = self
            .conn
            .prepare_cached("SELECT * FROM node_invocations WHERE run_id = ?1 ORDER BY seq")?;
        let rows = statement.query_map(params![run_id], invocation_row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// The node attempts of a run, in the order they began.
    pub fn node_attempts(&self, run_id: &str) -> Result<Vec<NodeAttempt>> {
        let mut statement = self
            .conn
            .prepare_cached("SELECT * FROM node_attempts WHERE run_id = ?1 ORDER BY seq")?;
        let rows = statement.query_map(params![run_id], attempt_row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// The session a node last had on an item, for a node that declares `context: same`.
    pub fn node_session(
        &self,
        item_id: &str,
        workflow: &str,
        node_id: &str,
    ) -> Result<Option<NodeSession>> {
        Ok(self
            .conn
            .query_row(
                "SELECT item_id, workflow, node_id, session_id, model, last_run_id, updated_at
                   FROM node_sessions WHERE item_id = ?1 AND workflow = ?2 AND node_id = ?3",
                params![item_id, workflow, node_id],
                |row| {
                    Ok(NodeSession {
                        item_id: row.get(0)?,
                        workflow: row.get(1)?,
                        node_id: row.get(2)?,
                        session_id: row.get(3)?,
                        model: row.get(4)?,
                        last_run_id: row.get(5)?,
                        updated_at: row.get(6)?,
                    })
                },
            )
            .optional()?)
    }

    fn invocation(&self, id: &str) -> Result<NodeInvocation> {
        self.conn
            .query_row(
                "SELECT * FROM node_invocations WHERE id = ?1",
                params![id],
                invocation_row,
            )
            .optional()?
            .ok_or_else(|| StoreError::not_found(format!("node invocation {id}")))
    }

    fn attempt(&self, id: &str) -> Result<NodeAttempt> {
        self.conn
            .query_row(
                "SELECT * FROM node_attempts WHERE id = ?1",
                params![id],
                attempt_row,
            )
            .optional()?
            .ok_or_else(|| StoreError::not_found(format!("node attempt {id}")))
    }

    pub(crate) fn require_run(&self, id: &str) -> Result<Run> {
        self.run(id)?
            .ok_or_else(|| StoreError::not_found(format!("run {id}")))
    }
}

impl Tx<'_> {
    /// Create a run, pending. Journals `run_created`.
    pub fn create_run(&self, run: NewRun) -> Result<Run> {
        if run.workflow.trim().is_empty() {
            return Err(StoreError::invalid("a run needs a workflow"));
        }
        let inputs = match &run.inputs {
            Value::Null => json!({}),
            Value::Object(_) => run.inputs.clone(),
            other => {
                return Err(StoreError::invalid(format!(
                    "a run's inputs are an object, not {other}"
                )));
            }
        };
        let id = run.id.clone().unwrap_or_else(new_id);
        if self.run(&id)?.is_some() {
            return Err(StoreError::invalid(format!("run {id} already exists")));
        }
        let started_at = self.at(run.started_at.as_deref())?;
        self.conn.execute(
            "INSERT INTO runs
               (id, project_id, item_id, parent_run_id, workflow, pack, pack_workflow, status,
                observer, inputs, checkout, working_path, branch, base_branch, started_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 'pending', ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
            params![
                id,
                run.project_id,
                run.item_id,
                run.parent_run_id,
                run.workflow,
                run.pack,
                run.pack_workflow,
                i64::from(run.observer),
                json_text(&inputs),
                json_text_opt(run.checkout.as_ref()),
                run.working_path,
                run.branch,
                run.base_branch,
                started_at
            ],
        )?;
        self.append_event(
            NewEvent {
                run_id: Some(id.clone()),
                item_id: run.item_id.clone(),
                at: Some(started_at),
                ..NewEvent::new("run_created")
            }
            .data(json!({ "workflow": run.workflow })),
        )?;
        self.require_run(&id)
    }

    /// Attach a prepared worktree and claim its pending run in the same write.
    /// No other live run may write in this path.
    pub fn claim_checkout(
        &self,
        id: &str,
        path: &str,
        branch: &str,
        base: Option<&str>,
        checkout: Value,
    ) -> Result<Run> {
        if self
            .live_runs()?
            .iter()
            .any(|r| r.id != id && r.working_path.as_deref() == Some(path))
        {
            return Err(StoreError::Invalid("Checkout in use".into()));
        }
        self.conn.execute("UPDATE runs SET working_path=?2,branch=?3,base_branch=?4,checkout=?5 WHERE id=?1 AND status='pending'",params![id,path,branch,base,json_text(&checkout)])?;
        self.claim_run(id, json!({"branch":branch,"base":base}))
    }

    /// Reject a launch that could not prepare its checkout. It never held an execution
    /// claim, so it must leave the count and be visible as a refused start.
    pub fn refuse_pending(&self, id: &str, code: &str, reason: &str, detail: Value) -> Result<Run> {
        if self.require_run(id)?.status != RunStatus::Pending {
            return Err(StoreError::Invalid("Run is no longer pending".into()));
        }
        self.conn.execute("UPDATE starts SET status='refused',reason_code=?2,reason=?3,refusal=?4,decided_at=?5 WHERE id=?1 AND status='started'",params![id,code,reason,json_text(&detail),self.now()])?;
        self.append_event(NewEvent::new("start_refused").run(id).data(detail))?;
        let mut end = RunEnd::new(RunStatus::Failed);
        end.error = Some(reason.into());
        self.end_run(id, end)
    }

    /// A pending run begins executing. Journals `workflow_started` with `data`.
    pub fn claim_run(&self, run_id: &str, data: Value) -> Result<Run> {
        let run = self.require_run(run_id)?;
        if run.status != RunStatus::Pending {
            return Err(StoreError::invalid(format!(
                "run {run_id} is {}, not pending",
                run.status.as_str()
            )));
        }
        self.claim(&run, "workflow_started", data)
    }

    /// A run that paused, failed, was cancelled or was found lost executes again. Journals
    /// `workflow_resumed` with `data`. Its end, if it had one, is cleared.
    pub fn resume_run(&self, run_id: &str, data: Value) -> Result<Run> {
        let run = self.require_run(run_id)?;
        let resumable = match run.status {
            RunStatus::Paused | RunStatus::Failed | RunStatus::Cancelled => true,
            RunStatus::Running => run.lost_at.is_some(),
            RunStatus::Pending | RunStatus::Completed => false,
        };
        if !resumable {
            return Err(StoreError::invalid(format!(
                "run {run_id} is {} and cannot be resumed",
                run.status.as_str()
            )));
        }
        self.claim(&run, "workflow_resumed", data)
    }

    fn claim(&self, run: &Run, kind: &str, data: Value) -> Result<Run> {
        let event = self.append_event(
            NewEvent {
                run_id: Some(run.id.clone()),
                item_id: run.item_id.clone(),
                ..NewEvent::new(kind)
            }
            .data(object_or_empty(data)?),
        )?;
        self.conn.execute(
            "UPDATE runs SET status = 'running', claim_seq = ?1, lost_at = NULL, wait = NULL,
                    completed_at = NULL, error = NULL, last_activity_at = ?2
              WHERE id = ?3",
            params![event.seq, self.now(), run.id],
        )?;
        self.require_run(&run.id)
    }

    /// A running run waits for something outside it, such as the usage limit. `wait` says
    /// for what: `{ kind, node, since, resumeAt, provider? }`. Journals `workflow_paused`.
    pub fn pause_run(&self, run_id: &str, wait: Value) -> Result<Run> {
        let run = self.require_run(run_id)?;
        if run.status != RunStatus::Running {
            return Err(StoreError::invalid(format!(
                "run {run_id} is {}, not running",
                run.status.as_str()
            )));
        }
        let wait = object_or_empty(wait)?;
        self.conn.execute(
            "UPDATE runs SET status = 'paused', wait = ?1, last_activity_at = ?2 WHERE id = ?3",
            params![json_text(&wait), self.now(), run_id],
        )?;
        self.append_event(
            NewEvent {
                run_id: Some(run.id.clone()),
                item_id: run.item_id.clone(),
                ..NewEvent::new("workflow_paused")
            }
            .data(wait),
        )?;
        self.require_run(run_id)
    }

    /// A run ends. Journals `workflow_completed`, `workflow_failed` or `workflow_cancelled`
    /// with its terminal record. A completion also resets the start limits that name the
    /// run's workflow as their `reset_on` on its item.
    pub fn end_run(&self, run_id: &str, end: RunEnd) -> Result<Run> {
        if !end.status.is_terminal() {
            return Err(StoreError::invalid(format!(
                "a run ends completed, failed or cancelled, not {}",
                end.status.as_str()
            )));
        }
        let run = self.require_run(run_id)?;
        if run.status.is_terminal() {
            return Err(StoreError::invalid(format!(
                "run {run_id} already ended ({})",
                run.status.as_str()
            )));
        }
        let at = self.at(end.at.as_deref())?;
        self.conn.execute(
            "UPDATE runs SET status = ?1, outcome = ?2, result = ?3, error = ?4, stop = ?5,
                    change_size = ?6, wait = NULL, lost_at = NULL, completed_at = ?7,
                    last_activity_at = ?7,
                    cost_usd = COALESCE(?8, cost_usd),
                    tokens_in = COALESCE(?9, tokens_in),
                    tokens_out = COALESCE(?10, tokens_out),
                    cache_read_tokens = COALESCE(?11, cache_read_tokens),
                    cache_write_tokens = COALESCE(?12, cache_write_tokens)
              WHERE id = ?13",
            params![
                end.status.as_str(),
                end.outcome,
                json_text_opt(end.result.as_ref()),
                end.error,
                json_text_opt(end.stop.as_ref()),
                json_text_opt(end.change_size.as_ref()),
                at,
                end.usage.cost_usd,
                end.usage.tokens_in,
                end.usage.tokens_out,
                end.usage.cache_read_tokens,
                end.usage.cache_write_tokens,
                run_id
            ],
        )?;
        let mut data = match object_or_empty(end.data)? {
            Value::Object(map) => map,
            _ => serde_json::Map::new(),
        };
        if let Some(elapsed) = elapsed_ms(&run.started_at, &at) {
            data.entry("duration_ms").or_insert(json!(elapsed));
        }
        if let Some(record) = &end.result {
            data.insert("terminal_record".to_owned(), record.clone());
        }
        self.append_event(
            NewEvent {
                run_id: Some(run.id.clone()),
                item_id: run.item_id.clone(),
                at: Some(at),
                ..NewEvent::new(format!("workflow_{}", end.status.as_str()))
            }
            .data(Value::Object(data)),
        )?;
        if end.status == RunStatus::Completed {
            self.record_limit_reset(run_id)?;
        }
        self.require_run(run_id)
    }

    /// Mark every running run as lost: the process that executed them is gone. The engine
    /// calls this when it starts, before it executes anything. Journals `run_lost` per run.
    /// A lost run keeps its status and waits for a resume or a cancel.
    pub fn mark_running_runs_lost(&self) -> Result<Vec<Run>> {
        let ids: Vec<String> = {
            let mut statement = self.conn.prepare(
                "SELECT id FROM runs WHERE status = 'running' AND lost_at IS NULL ORDER BY seq",
            )?;
            let rows = statement.query_map([], |row| row.get::<_, String>(0))?;
            rows.collect::<rusqlite::Result<_>>()?
        };
        let mut lost = Vec::with_capacity(ids.len());
        for id in ids {
            lost.push(self.mark_run_lost(&id)?);
        }
        Ok(lost)
    }

    /// Mark one running run as lost. Journals `run_lost`.
    pub fn mark_run_lost(&self, run_id: &str) -> Result<Run> {
        let run = self.require_run(run_id)?;
        if run.status != RunStatus::Running {
            return Err(StoreError::invalid(format!(
                "run {run_id} is {}, not running",
                run.status.as_str()
            )));
        }
        self.conn.execute(
            "UPDATE runs SET lost_at = ?1 WHERE id = ?2",
            params![self.now(), run_id],
        )?;
        self.append_event(NewEvent {
            run_id: Some(run.id.clone()),
            item_id: run.item_id.clone(),
            ..NewEvent::new("run_lost")
        })?;
        self.require_run(run_id)
    }

    /// Note that a run did something now. Not journaled: it is a heartbeat, not a fact.
    pub fn touch_run(&self, run_id: &str) -> Result<()> {
        let changed = self.conn.execute(
            "UPDATE runs SET last_activity_at = ?1 WHERE id = ?2",
            params![self.now(), run_id],
        )?;
        if changed == 0 {
            return Err(StoreError::not_found(format!("run {run_id}")));
        }
        Ok(())
    }

    /// Add `usage` to a run's totals. A figure that is unknown adds nothing.
    pub(crate) fn add_run_usage(&self, run_id: &str, usage: &Usage) -> Result<()> {
        self.conn.execute(
            "UPDATE runs SET
               cost_usd = CASE WHEN ?1 IS NULL THEN cost_usd ELSE COALESCE(cost_usd, 0) + ?1 END,
               tokens_in = CASE WHEN ?2 IS NULL THEN tokens_in ELSE COALESCE(tokens_in, 0) + ?2 END,
               tokens_out = CASE WHEN ?3 IS NULL THEN tokens_out ELSE COALESCE(tokens_out, 0) + ?3 END,
               cache_read_tokens = CASE WHEN ?4 IS NULL THEN cache_read_tokens
                                        ELSE COALESCE(cache_read_tokens, 0) + ?4 END,
               cache_write_tokens = CASE WHEN ?5 IS NULL THEN cache_write_tokens
                                         ELSE COALESCE(cache_write_tokens, 0) + ?5 END
             WHERE id = ?6",
            params![
                usage.cost_usd,
                usage.tokens_in,
                usage.tokens_out,
                usage.cache_read_tokens,
                usage.cache_write_tokens,
                run_id
            ],
        )?;
        Ok(())
    }

    /// A node of a run begins. Journals `node_started` with `data`.
    pub fn start_node(
        &self,
        run_id: &str,
        node_id: &str,
        kind: Option<&str>,
        data: Value,
    ) -> Result<NodeInvocation> {
        let run = self.require_run(run_id)?;
        let id = new_id();
        self.conn.execute(
            "INSERT INTO node_invocations (id, run_id, node_id, kind, status, started_at)
             VALUES (?1, ?2, ?3, ?4, 'running', ?5)",
            params![id, run_id, node_id, kind, self.now()],
        )?;
        let mut data = object_map(data)?;
        data.entry("invocation")
            .or_insert(json!({ "id": id, "startedAt": self.now() }));
        self.append_event(
            NewEvent {
                run_id: Some(run.id),
                item_id: run.item_id,
                node: Some(node_id.to_owned()),
                ..NewEvent::new("node_started")
            }
            .data(Value::Object(data)),
        )?;
        self.touch_run(run_id)?;
        self.invocation(&id)
    }

    /// One more attempt of a node invocation begins. Journals `node_attempt_started`.
    pub fn start_attempt(&self, invocation_id: &str) -> Result<NodeAttempt> {
        let invocation = self.invocation(invocation_id)?;
        let number: i64 = self.conn.query_row(
            "SELECT COUNT(*) + 1 FROM node_attempts WHERE invocation_id = ?1",
            params![invocation_id],
            |row| row.get(0),
        )?;
        let id = new_id();
        self.conn.execute(
            "INSERT INTO node_attempts
               (id, invocation_id, run_id, node_id, number, status, started_at)
             VALUES (?1, ?2, ?3, ?4, ?5, 'running', ?6)",
            params![
                id,
                invocation_id,
                invocation.run_id,
                invocation.node_id,
                number,
                self.now()
            ],
        )?;
        self.append_event(
            NewEvent::new("node_attempt_started")
                .run(invocation.run_id.clone())
                .node(invocation.node_id.clone())
                .data(json!({ "attemptId": id, "number": number })),
        )?;
        self.attempt(&id)
    }

    /// A node attempt ends. Its spend is added to its run's totals. Journals
    /// `node_attempt_ended`.
    pub fn end_attempt(&self, attempt_id: &str, end: AttemptEnd) -> Result<NodeAttempt> {
        let attempt = self.attempt(attempt_id)?;
        if attempt.status != "running" {
            return Err(StoreError::invalid(format!(
                "node attempt {attempt_id} already ended ({})",
                attempt.status
            )));
        }
        let at = self.at(end.at.as_deref())?;
        let status = if end.failed { "failed" } else { "completed" };
        let duration = end
            .duration_ms
            .or_else(|| elapsed_ms(&attempt.started_at, &at));
        self.conn.execute(
            "UPDATE node_attempts SET status = ?1, result = ?2, structured_output = ?3,
                    session_id = ?4, model = ?5, cost_usd = ?6, tokens_in = ?7, tokens_out = ?8,
                    cache_read_tokens = ?9, cache_write_tokens = ?10, num_turns = ?11,
                    error = ?12, failure_kind = ?13, completed_at = ?14, duration_ms = ?15
              WHERE id = ?16",
            params![
                status,
                end.result,
                end.structured_output.as_ref().map(Value::to_string),
                end.session_id,
                end.model,
                end.usage.cost_usd,
                end.usage.tokens_in,
                end.usage.tokens_out,
                end.usage.cache_read_tokens,
                end.usage.cache_write_tokens,
                end.num_turns,
                end.error,
                end.failure_kind,
                at,
                duration,
                attempt_id
            ],
        )?;
        self.add_run_usage(&attempt.run_id, &end.usage)?;
        self.append_event(
            NewEvent {
                at: Some(at),
                ..NewEvent::new("node_attempt_ended")
                    .run(attempt.run_id.clone())
                    .node(attempt.node_id.clone())
            }
            .data(json!({
                "attemptId": attempt_id,
                "status": status,
                "cost_usd": end.usage.cost_usd,
                "duration_ms": duration,
                "session_id": end.session_id,
                "failure_kind": end.failure_kind,
            })),
        )?;
        self.touch_run(&attempt.run_id)?;
        self.attempt(attempt_id)
    }

    /// A node invocation ends: completed, failed or skipped. Journals `node_completed`,
    /// `node_failed` or `node_skipped` with `data` and the node's output.
    pub fn end_node(
        &self,
        invocation_id: &str,
        end: NodeEnd,
        data: Value,
    ) -> Result<NodeInvocation> {
        let invocation = self.invocation(invocation_id)?;
        if invocation.status != "running" {
            return Err(StoreError::invalid(format!(
                "node invocation {invocation_id} already ended ({})",
                invocation.status
            )));
        }
        let now = self.now().to_owned();
        let duration = elapsed_ms(&invocation.started_at, &now);
        let mut data = object_map(data)?;
        data.entry("duration_ms").or_insert(json!(duration));
        let kind = match &end {
            NodeEnd::Completed {
                result,
                structured_output,
            } => {
                self.conn.execute(
                    "UPDATE node_invocations SET status = 'completed', result = ?1,
                            structured_output = ?2, completed_at = ?3, duration_ms = ?4
                      WHERE id = ?5",
                    params![
                        result,
                        structured_output.as_ref().map(Value::to_string),
                        now,
                        duration,
                        invocation_id
                    ],
                )?;
                if let Some(text) = result {
                    data.entry("node_output").or_insert(json!(text));
                }
                if let Some(output) = structured_output {
                    data.entry("structured_output").or_insert(output.clone());
                }
                "node_completed"
            }
            NodeEnd::Failed {
                error,
                failure_kind,
            } => {
                self.conn.execute(
                    "UPDATE node_invocations SET status = 'failed', error = ?1,
                            failure_kind = ?2, completed_at = ?3, duration_ms = ?4
                      WHERE id = ?5",
                    params![error, failure_kind, now, duration, invocation_id],
                )?;
                data.entry("error").or_insert(json!(error));
                if let Some(kind) = failure_kind {
                    data.entry("failure_kind").or_insert(json!(kind));
                }
                "node_failed"
            }
            NodeEnd::Skipped { reason, cause } => {
                self.conn.execute(
                    "UPDATE node_invocations SET status = 'skipped', skip_reason = ?1,
                            skip_cause = ?2, completed_at = ?3, duration_ms = ?4
                      WHERE id = ?5",
                    params![
                        reason,
                        cause.as_ref().map(Value::to_string),
                        now,
                        duration,
                        invocation_id
                    ],
                )?;
                data.entry("reason").or_insert(json!(reason));
                if let Some(cause) = cause {
                    data.entry("cause").or_insert(cause.clone());
                }
                "node_skipped"
            }
        };
        self.append_event(
            NewEvent::new(kind)
                .run(invocation.run_id.clone())
                .node(invocation.node_id.clone())
                .data(Value::Object(data)),
        )?;
        self.touch_run(&invocation.run_id)?;
        self.invocation(invocation_id)
    }

    /// A node that never began is skipped. Journals `node_skipped`.
    pub fn skip_node(
        &self,
        run_id: &str,
        node_id: &str,
        reason: &str,
        cause: Option<Value>,
    ) -> Result<NodeInvocation> {
        self.require_run(run_id)?;
        let id = new_id();
        self.conn.execute(
            "INSERT INTO node_invocations
               (id, run_id, node_id, status, skip_reason, skip_cause, started_at, completed_at,
                duration_ms)
             VALUES (?1, ?2, ?3, 'skipped', ?4, ?5, ?6, ?6, 0)",
            params![
                id,
                run_id,
                node_id,
                reason,
                cause.as_ref().map(Value::to_string),
                self.now()
            ],
        )?;
        let mut data = serde_json::Map::new();
        data.insert("reason".to_owned(), json!(reason));
        if let Some(cause) = cause {
            data.insert("cause".to_owned(), cause);
        }
        self.append_event(
            NewEvent::new("node_skipped")
                .run(run_id)
                .node(node_id)
                .data(Value::Object(data)),
        )?;
        self.invocation(&id)
    }

    /// Remember the session a node had on an item, replacing the one it had before.
    /// Journals `node_session_saved` on the run that used it.
    pub fn put_node_session(
        &self,
        item_id: &str,
        workflow: &str,
        node_id: &str,
        session_id: &str,
        model: Option<&str>,
        run_id: Option<&str>,
    ) -> Result<NodeSession> {
        self.conn.execute(
            "INSERT INTO node_sessions
               (item_id, workflow, node_id, session_id, model, last_run_id, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7)
             ON CONFLICT (item_id, workflow, node_id) DO UPDATE SET
               session_id = excluded.session_id, model = excluded.model,
               last_run_id = excluded.last_run_id, updated_at = excluded.updated_at",
            params![
                item_id,
                workflow,
                node_id,
                session_id,
                model,
                run_id,
                self.now()
            ],
        )?;
        let event = NewEvent {
            run_id: run_id.map(str::to_owned),
            item_id: Some(item_id.to_owned()),
            node: Some(node_id.to_owned()),
            ..NewEvent::new("node_session_saved")
        };
        self.append_event(event.data(json!({ "workflow": workflow })))?;
        self.node_session(item_id, workflow, node_id)?
            .ok_or_else(|| StoreError::not_found(format!("session of node {node_id}")))
    }
}

/// `data` as an event's data: an object, `{}` for null.
fn object_or_empty(data: Value) -> Result<Value> {
    Ok(Value::Object(object_map(data)?))
}

fn object_map(data: Value) -> Result<serde_json::Map<String, Value>> {
    match data {
        Value::Null => Ok(serde_json::Map::new()),
        Value::Object(map) => Ok(map),
        other => Err(StoreError::invalid(format!(
            "event data is an object, not {other}"
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{NewStart, StartCause, StartStatus};
    use crate::store::testing::TempStore;

    fn new_run(item_id: &str, workflow: &str) -> NewRun {
        NewRun {
            item_id: Some(item_id.to_owned()),
            workflow: workflow.to_owned(),
            pack: Some("software".to_owned()),
            pack_workflow: Some(workflow.to_owned()),
            inputs: json!({ "item": "issue-1" }),
            ..NewRun::default()
        }
    }

    #[test]
    fn a_run_goes_from_pending_to_running_to_completed() {
        let temp = TempStore::new();
        let store = temp.store();
        let (created, running, ended) = store
            .transact(|tx| {
                let item = tx.ensure_item("acme/widgets", "issue-1")?;
                let created = tx.create_run(new_run(&item.id, "plan"))?;
                let running = tx.claim_run(&created.id, json!({ "model": "sonnet" }))?;
                let ended = tx.end_run(
                    &created.id,
                    RunEnd {
                        outcome: Some("planned".to_owned()),
                        result: Some(json!({ "returns": { "availability": "available" } })),
                        usage: Usage {
                            cost_usd: Some(0.25),
                            tokens_in: Some(10),
                            tokens_out: Some(20),
                            ..Usage::default()
                        },
                        ..RunEnd::new(RunStatus::Completed)
                    },
                )?;
                Ok((created, running, ended))
            })
            .expect("commits");
        assert_eq!(created.status, RunStatus::Pending);
        assert_eq!(created.claim_seq, None);
        assert_eq!(running.status, RunStatus::Running);
        assert!(running.claim_seq.is_some());
        assert_eq!(ended.status, RunStatus::Completed);
        assert_eq!(ended.outcome.as_deref(), Some("planned"));
        assert_eq!(ended.usage.cost_usd, Some(0.25));
        assert!(ended.completed_at.is_some());

        let reader = store.reader().expect("opens");
        assert_eq!(reader.run(&created.id).expect("reads"), Some(ended.clone()));
        let kinds: Vec<String> = reader
            .run_events(&created.id)
            .expect("reads")
            .into_iter()
            .map(|event| event.kind)
            .collect();
        assert_eq!(
            kinds,
            ["run_created", "workflow_started", "workflow_completed"]
        );
        let last = reader
            .run_events(&created.id)
            .expect("reads")
            .pop()
            .expect("an event");
        assert_eq!(
            last.data["terminal_record"]["returns"]["availability"],
            "available"
        );
        assert!(reader.live_runs().expect("reads").is_empty());
    }

    #[test]
    fn transitions_refuse_a_state_they_do_not_fit() {
        let temp = TempStore::new();
        let store = temp.store();
        let run = store
            .transact(|tx| {
                let item = tx.ensure_item("acme/widgets", "issue-1")?;
                tx.create_run(new_run(&item.id, "plan"))
            })
            .expect("commits");
        let id = run.id.clone();
        let paused = store.transact(move |tx| tx.pause_run(&id, json!({})));
        assert!(matches!(paused, Err(StoreError::Invalid(_))));
        let id = run.id.clone();
        let resumed = store.transact(move |tx| tx.resume_run(&id, Value::Null));
        assert!(matches!(resumed, Err(StoreError::Invalid(_))));
        let id = run.id.clone();
        let not_an_end = store.transact(move |tx| tx.end_run(&id, RunEnd::new(RunStatus::Running)));
        assert!(matches!(not_an_end, Err(StoreError::Invalid(_))));
        let id = run.id.clone();
        store
            .transact(move |tx| tx.end_run(&id, RunEnd::new(RunStatus::Cancelled)))
            .expect("cancels");
        let id = run.id.clone();
        let twice = store.transact(move |tx| tx.end_run(&id, RunEnd::new(RunStatus::Cancelled)));
        assert!(matches!(twice, Err(StoreError::Invalid(_))));
        let missing = store.transact(|tx| tx.claim_run("nope", Value::Null));
        assert!(matches!(missing, Err(StoreError::NotFound(_))));
        let same_id = store.transact(move |tx| {
            tx.create_run(NewRun {
                id: Some(run.id.clone()),
                workflow: "plan".to_owned(),
                ..NewRun::default()
            })
        });
        assert!(matches!(same_id, Err(StoreError::Invalid(_))));
    }

    #[test]
    fn a_lost_run_is_marked_then_resumed_with_a_new_claim() {
        let temp = TempStore::new();
        let store = temp.store();
        let (first_claim, lost, resumed) = store
            .transact(|tx| {
                let item = tx.ensure_item("acme/widgets", "issue-1")?;
                let run = tx.create_run(new_run(&item.id, "build"))?;
                let running = tx.claim_run(&run.id, Value::Null)?;
                let waiting = tx.create_run(new_run(&item.id, "check"))?;
                let lost = tx.mark_running_runs_lost()?;
                assert_eq!(tx.require_run(&waiting.id)?.lost_at, None);
                let resumed = tx.resume_run(&run.id, json!({ "by": "operator" }))?;
                Ok((running.claim_seq, lost, resumed))
            })
            .expect("commits");
        assert_eq!(lost.len(), 1);
        assert!(lost[0].lost_at.is_some());
        assert_eq!(resumed.status, RunStatus::Running);
        assert_eq!(resumed.lost_at, None);
        assert!(resumed.claim_seq > first_claim);
    }

    #[test]
    fn a_paused_run_keeps_what_it_waits_for_until_it_resumes() {
        let temp = TempStore::new();
        let store = temp.store();
        let (paused, resumed) = store
            .transact(|tx| {
                let item = tx.ensure_item("acme/widgets", "issue-1")?;
                let run = tx.create_run(new_run(&item.id, "build"))?;
                tx.claim_run(&run.id, Value::Null)?;
                let wait = json!({ "kind": "usage_limit", "node": "build", "resumeAt": "2026-12-14T12:00:00.000Z" });
                let paused = tx.pause_run(&run.id, wait)?;
                let resumed = tx.resume_run(&run.id, Value::Null)?;
                Ok((paused, resumed))
            })
            .expect("commits");
        assert_eq!(paused.status, RunStatus::Paused);
        assert_eq!(
            paused.wait.as_ref().map(|wait| &wait["kind"]),
            Some(&json!("usage_limit"))
        );
        assert_eq!(resumed.wait, None);
    }

    #[test]
    fn nodes_and_attempts_record_their_results_and_add_up_the_spend() {
        let temp = TempStore::new();
        let store = temp.store();
        let run_id = store
            .transact(|tx| {
                let item = tx.ensure_item("acme/widgets", "issue-1")?;
                let run = tx.create_run(new_run(&item.id, "build"))?;
                tx.claim_run(&run.id, Value::Null)?;
                let node = tx.start_node(
                    &run.id,
                    "build",
                    Some("command"),
                    json!({ "model": "sonnet" }),
                )?;
                let first = tx.start_attempt(&node.id)?;
                tx.end_attempt(
                    &first.id,
                    AttemptEnd {
                        failed: true,
                        error: Some("output did not fit".to_owned()),
                        failure_kind: Some("schema_unmet".to_owned()),
                        usage: Usage {
                            cost_usd: Some(0.5),
                            tokens_in: Some(100),
                            ..Usage::default()
                        },
                        ..AttemptEnd::default()
                    },
                )?;
                let second = tx.start_attempt(&node.id)?;
                assert_eq!(second.number, 2);
                tx.end_attempt(
                    &second.id,
                    AttemptEnd {
                        result: Some("done".to_owned()),
                        structured_output: Some(json!({ "outcome": "built" })),
                        session_id: Some("session-1".to_owned()),
                        usage: Usage {
                            cost_usd: Some(0.25),
                            tokens_in: Some(50),
                            tokens_out: Some(7),
                            ..Usage::default()
                        },
                        ..AttemptEnd::default()
                    },
                )?;
                tx.end_node(
                    &node.id,
                    NodeEnd::Completed {
                        result: Some("done".to_owned()),
                        structured_output: Some(json!({ "outcome": "built" })),
                    },
                    Value::Null,
                )?;
                tx.skip_node(
                    &run.id,
                    "notify",
                    "when_condition",
                    Some(json!({ "kind": "condition", "expr": "false" })),
                )?;
                let failing = tx.start_node(&run.id, "push", Some("bash"), Value::Null)?;
                tx.end_node(
                    &failing.id,
                    NodeEnd::Failed {
                        error: "exit 1".to_owned(),
                        failure_kind: Some("exec_failed".to_owned()),
                    },
                    Value::Null,
                )?;
                Ok(run.id)
            })
            .expect("commits");
        let reader = store.reader().expect("opens");
        let run = reader.run(&run_id).expect("reads").expect("exists");
        assert_eq!(run.usage.cost_usd, Some(0.75));
        assert_eq!(run.usage.tokens_in, Some(150));
        assert_eq!(run.usage.tokens_out, Some(7));
        assert_eq!(run.usage.cache_read_tokens, None);
        let nodes = reader.node_invocations(&run_id).expect("reads");
        let states: Vec<(&str, &str)> = nodes
            .iter()
            .map(|node| (node.node_id.as_str(), node.status.as_str()))
            .collect();
        assert_eq!(
            states,
            [
                ("build", "completed"),
                ("notify", "skipped"),
                ("push", "failed")
            ]
        );
        assert_eq!(
            nodes[0].structured_output,
            Some(json!({ "outcome": "built" }))
        );
        assert_eq!(nodes[2].failure_kind.as_deref(), Some("exec_failed"));
        let attempts = reader.node_attempts(&run_id).expect("reads");
        assert_eq!(attempts.len(), 2);
        assert_eq!(attempts[0].status, "failed");
        assert_eq!(attempts[1].session_id.as_deref(), Some("session-1"));
        let kinds: Vec<String> = reader
            .run_events_of(
                &run_id,
                &[
                    "node_started",
                    "node_completed",
                    "node_skipped",
                    "node_failed",
                ],
            )
            .expect("reads")
            .into_iter()
            .map(|event| event.kind)
            .collect();
        assert_eq!(
            kinds,
            [
                "node_started",
                "node_completed",
                "node_skipped",
                "node_started",
                "node_failed"
            ]
        );
    }

    #[test]
    fn a_node_session_is_kept_per_item_workflow_and_node() {
        let temp = TempStore::new();
        let store = temp.store();
        let item_id = store
            .transact(|tx| {
                let item = tx.ensure_item("acme/widgets", "issue-1")?;
                tx.put_node_session(&item.id, "build", "build", "s1", Some("sonnet"), None)?;
                tx.put_node_session(&item.id, "build", "build", "s2", Some("sonnet"), None)?;
                Ok(item.id)
            })
            .expect("commits");
        let reader = store.reader().expect("opens");
        let session = reader
            .node_session(&item_id, "build", "build")
            .expect("reads")
            .expect("exists");
        assert_eq!(session.session_id, "s2");
        assert_eq!(
            reader
                .node_session(&item_id, "build", "other")
                .expect("reads"),
            None
        );
    }

    #[test]
    fn item_runs_come_in_start_order_and_children_are_found_below() {
        let temp = TempStore::new();
        let store = temp.store();
        let (item_id, ids) = store
            .transact(|tx| {
                let item = tx.ensure_item("acme/widgets", "issue-1")?;
                let at = |second: u8| Some(format!("2026-12-01T10:00:{second:02}.000Z"));
                let late = tx.create_run(NewRun {
                    started_at: at(5),
                    ..new_run(&item.id, "check")
                })?;
                let early = tx.create_run(NewRun {
                    started_at: at(1),
                    ..new_run(&item.id, "plan")
                })?;
                let tied = tx.create_run(NewRun {
                    started_at: at(1),
                    ..new_run(&item.id, "build")
                })?;
                let child = tx.create_run(NewRun {
                    parent_run_id: Some(early.id.clone()),
                    workflow: "sub".to_owned(),
                    ..NewRun::default()
                })?;
                Ok((item.id, [late.id, early.id, tied.id, child.id]))
            })
            .expect("commits");
        let reader = store.reader().expect("opens");
        let order: Vec<String> = reader
            .item_runs(&item_id)
            .expect("reads")
            .into_iter()
            .map(|run| run.id)
            .collect();
        assert_eq!(order, [ids[1].clone(), ids[2].clone(), ids[0].clone()]);
        assert_eq!(
            reader.descendant_run_ids(&order).expect("reads"),
            vec![ids[3].clone()]
        );
    }

    #[test]
    fn the_cap_counts_admitted_trees_only() {
        let temp = TempStore::new();
        let store = temp.store();
        store
            .transact(|tx| {
                let item = tx.ensure_item("acme/widgets", "issue-1")?;
                // A hand start nothing admitted: pending, no start row.
                tx.create_run(new_run(&item.id, "plan"))?;
                // An admitted start whose run has not begun.
                let start = tx.record_start(NewStart {
                    item_id: Some(item.id.clone()),
                    resource: Some("build".to_owned()),
                    ..NewStart::new("build", StartCause::Manual, StartStatus::Started)
                })?;
                tx.create_run(NewRun {
                    id: Some(start.id),
                    ..new_run(&item.id, "build")
                })?;
                // A running run, and one that ended.
                let running = tx.create_run(new_run(&item.id, "check"))?;
                tx.claim_run(&running.id, Value::Null)?;
                let ended = tx.create_run(new_run(&item.id, "land"))?;
                tx.claim_run(&ended.id, Value::Null)?;
                tx.end_run(&ended.id, RunEnd::new(RunStatus::Completed))?;
                Ok(())
            })
            .expect("commits");
        let reader = store.reader().expect("opens");
        assert_eq!(reader.live_tree_count().expect("reads"), 2);
        assert_eq!(reader.live_runs().expect("reads").len(), 3);
        let on_build = reader.runs_on_resource("build").expect("reads");
        assert_eq!(on_build.len(), 1);
        assert_eq!(on_build[0].workflow, "build");
        assert!(reader.runs_on_resource("other").expect("reads").is_empty());
    }
}
