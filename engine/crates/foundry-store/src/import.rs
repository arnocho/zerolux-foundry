use std::collections::{HashMap, HashSet};
use std::path::Path;

use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use serde_json::{Value, json};

use crate::clock;
use crate::error::{Result, StoreError};
use crate::journal::StoredEvent;
use crate::model::StartCause;
use crate::store::{Store, Tx, json_text, json_text_opt, new_id};
use crate::streams::Envelope;

/// `sourceActor.source` of a receipt a run's end caused.
///
/// The three names follow the workflow contract.
const RUN_ENDED_SOURCE_ACTOR: &str = "foundry-run-ended";
/// `sourceActor.source` of a receipt the settlement of a run's asks caused.
const ASKS_SETTLED_SOURCE_ACTOR: &str = "foundry-asks-settled";
/// `sourceActor.source` of a receipt a node of a run caused.
const RUN_SOURCE_ACTOR: &str = "foundry-run";

/// What an import wrote, and what it left out.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ImportReport {
    /// Projects (the original codebases).
    pub projects: usize,
    /// Items.
    pub items: usize,
    /// Runs.
    pub runs: usize,
    /// Journal events (every Legacy run event but the agent stream events).
    pub events: usize,
    /// Agent stream events, written to the stream files.
    pub stream_events: usize,
    /// Stream files, one per node attempt that streamed.
    pub stream_files: usize,
    /// Node invocations, rebuilt from the node events.
    pub node_invocations: usize,
    /// Node attempts, rebuilt from the node events.
    pub node_attempts: usize,
    /// Node sessions kept for an item.
    pub node_sessions: usize,
    /// Asks.
    pub asks: usize,
    /// Receipts of outside events.
    pub receipts: usize,
    /// Starts: the original start requests and its rejected binding starts.
    pub starts: usize,
    /// Start limit resets.
    pub limit_resets: usize,
    /// Recorded changes.
    pub changes: usize,
    /// Recorded landings.
    pub landings: usize,
    /// Recorded merges.
    pub merges: usize,
    /// Item links.
    pub links: usize,
    /// Item ends.
    pub ends: usize,
    /// Notices sent.
    pub notices: usize,
    /// Holds (the original installation hold, when set).
    pub holds: usize,
    /// What the source held that the store did not take, one sentence each.
    pub left_out: Vec<String>,
}

/// Fill `store` from the Legacy database at `source_db`.
///
/// The store must be empty: an import is the first thing written to it. The source must be
/// a checkpointed copy of a legacy database; it is only read.
pub fn import_archive(store: &Store, source_db: impl AsRef<Path>) -> Result<ImportReport> {
    let path = source_db.as_ref().to_path_buf();
    store.transact(move |tx| {
        let source = open_source(&path)?;
        Import {
            tx,
            source: &source,
            report: ImportReport::default(),
            items: HashSet::new(),
            runs: HashMap::new(),
        }
        .run()
    })
}

fn failure(message: impl Into<String>) -> StoreError {
    StoreError::Import(message.into())
}

/// Open the source read-only and immutable.
fn open_source(path: &Path) -> Result<Connection> {
    if !path.is_file() {
        return Err(failure(format!("{} is not a file", path.display())));
    }
    let text = path
        .to_str()
        .ok_or_else(|| failure(format!("{} is not a UTF-8 path", path.display())))?;
    // A file URI: the characters that would end the path are escaped.
    let mut uri = String::from("file:");
    for character in text.chars() {
        match character {
            '%' => uri.push_str("%25"),
            '?' => uri.push_str("%3f"),
            '#' => uri.push_str("%23"),
            other => uri.push(other),
        }
    }
    uri.push_str("?immutable=1");
    let source = Connection::open_with_flags(
        &uri,
        OpenFlags::SQLITE_OPEN_READ_ONLY
            | OpenFlags::SQLITE_OPEN_URI
            | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    let known: bool = source.query_row(
        "SELECT EXISTS (SELECT 1 FROM sqlite_master
                         WHERE type = 'table' AND name = 'remote_agent_workflow_runs')",
        [],
        |row| row.get(0),
    )?;
    if !known {
        return Err(failure(format!(
            "{} is not a legacy database: it has no remote_agent_workflow_runs table",
            path.display()
        )));
    }
    Ok(source)
}

/// A stored time in the store's form.
fn time(text: &str) -> Result<String> {
    clock::normalize(text).ok_or_else(|| failure(format!("'{text}' is not a time")))
}

fn time_opt(text: Option<String>) -> Result<Option<String>> {
    text.as_deref().map(time).transpose()
}

/// A JSON column of the source; absent or unreadable reads as `None`.
fn parsed(text: Option<String>) -> Option<Value> {
    text.and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .filter(|value| !value.is_null())
}

fn text_at<'a>(value: &'a Value, path: &[&str]) -> Option<&'a str> {
    path.iter()
        .try_fold(value, |value, key| value.get(*key))
        .and_then(Value::as_str)
}

fn value_at<'a>(value: &'a Value, path: &[&str]) -> Option<&'a Value> {
    path.iter()
        .try_fold(value, |value, key| value.get(*key))
        .filter(|value| !value.is_null())
}

fn object_at<'a>(value: &'a Value, path: &[&str]) -> Option<&'a Value> {
    value_at(value, path).filter(|value| value.is_object())
}

fn integer_at(value: &Value, path: &[&str]) -> Option<i64> {
    value_at(value, path).and_then(Value::as_i64)
}

/// What the importer remembers of a run it wrote.
struct ImportedRun {
    /// The claim it was given here.
    claim_seq: Option<i64>,
    /// the original execution claim: a token minted by each resume, none for a first execution.
    foundry_claim: Option<String>,
}

/// What the run events say about a run before its row is written.
#[derive(Default)]
struct RunFacts {
    /// The journal position of its latest start or resume.
    claimed_at: Option<i64>,
    /// Its terminal records by event type, the last of each.
    terminal: HashMap<String, Value>,
}

struct Import<'a> {
    tx: &'a Tx<'a>,
    source: &'a Connection,
    report: ImportReport,
    items: HashSet<String>,
    runs: HashMap<String, ImportedRun>,
}

impl Import<'_> {
    fn run(mut self) -> Result<ImportReport> {
        let empty: bool = self.tx.conn.query_row(
            "SELECT NOT EXISTS (SELECT 1 FROM projects) AND NOT EXISTS (SELECT 1 FROM items)
                AND NOT EXISTS (SELECT 1 FROM runs) AND NOT EXISTS (SELECT 1 FROM events)
                AND NOT EXISTS (SELECT 1 FROM starts)",
            [],
            |row| row.get(0),
        )?;
        if !empty {
            return Err(failure(
                "the store already holds data; an import fills an empty store",
            ));
        }
        self.projects()?;
        self.imported_items()?;
        self.imported_runs()?;
        // Imported history is offline until the operator explicitly switches installations.
        self.tx
            .mark_sync("history:imported", &crate::clock::now())?;
        self.events()?;
        self.streams()?;
        self.receipts_and_starts()?;
        self.limit_resets()?;
        self.asks()?;
        self.item_facts()?;
        self.links()?;
        self.ends()?;
        self.node_sessions()?;
        self.install_hold()?;
        Ok(self.report)
    }

    fn has_table(&self, name: &str) -> Result<bool> {
        Ok(self.source.query_row(
            "SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1)",
            params![name],
            |row| row.get(0),
        )?)
    }

    fn left_out(&mut self, count: usize, what: &str) {
        if count > 0 {
            self.report.left_out.push(format!("{count} {what}"));
        }
    }

    fn projects(&mut self) -> Result<()> {
        if !self.has_table("remote_agent_codebases")? {
            return Ok(());
        }
        let mut statement = self.source.prepare(
            "SELECT id, name, repository_url, default_cwd, default_branch, created_at, updated_at
               FROM remote_agent_codebases ORDER BY rowid",
        )?;
        let mut rows = statement.query([])?;
        while let Some(row) = rows.next()? {
            let name: String = row.get(1)?;
            let default_cwd: String = row.get(3)?;
            let created_at = time_opt(row.get(5)?)?.unwrap_or_else(|| self.tx.now().to_owned());
            let updated_at = time_opt(row.get(6)?)?.unwrap_or_else(|| created_at.clone());
            self.tx.conn.execute(
                "INSERT INTO projects
                   (id, key, name, repository_url, default_cwd, default_branch, created_at,
                    updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![
                    row.get::<_, String>(0)?,
                    project_key(&name, &default_cwd),
                    name,
                    row.get::<_, Option<String>>(2)?,
                    default_cwd,
                    row.get::<_, Option<String>>(4)?,
                    created_at,
                    updated_at
                ],
            )?;
            self.report.projects += 1;
        }
        Ok(())
    }

    fn imported_items(&mut self) -> Result<()> {
        if !self.has_table("remote_agent_items")? {
            return Ok(());
        }
        let mut statement = self.source.prepare(
            "SELECT id, project_key, key, title, created_at FROM remote_agent_items ORDER BY rowid",
        )?;
        let mut rows = statement.query([])?;
        while let Some(row) = rows.next()? {
            let id: String = row.get(0)?;
            self.tx.conn.execute(
                "INSERT INTO items (id, project_key, key, title, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![
                    id,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, Option<String>>(3)?,
                    time(&row.get::<_, String>(4)?)?
                ],
            )?;
            self.items.insert(id);
            self.report.items += 1;
        }
        Ok(())
    }

    /// What the run events say about each run: when it was last claimed, and its terminal
    /// record.
    fn run_facts(&self) -> Result<HashMap<String, RunFacts>> {
        let mut facts: HashMap<String, RunFacts> = HashMap::new();
        let mut statement = self.source.prepare(
            "SELECT workflow_run_id, event_type, event_order, data
               FROM remote_agent_workflow_events
              WHERE event_type IN ('workflow_started', 'workflow_resumed', 'workflow_completed',
                                   'workflow_failed', 'workflow_cancelled')
              ORDER BY event_order, rowid",
        )?;
        let mut rows = statement.query([])?;
        while let Some(row) = rows.next()? {
            let run_id: String = row.get(0)?;
            let kind: String = row.get(1)?;
            let order: Option<i64> = row.get(2)?;
            let entry = facts.entry(run_id).or_default();
            if kind == "workflow_started" || kind == "workflow_resumed" {
                entry.claimed_at = order.or(entry.claimed_at).or(Some(0));
                continue;
            }
            let data = parsed(row.get(3)?).unwrap_or(Value::Null);
            if let Some(record) = object_at(&data, &["terminal_record"]) {
                entry.terminal.insert(kind, record.clone());
            }
        }
        Ok(facts)
    }

    /// The branch of each working tree, by project and path: the newest record wins, as
    /// the original attention read picks it (`findLatestByCodebaseAndWorkingPath`).
    fn branches(&self) -> Result<HashMap<(String, String), String>> {
        let mut branches = HashMap::new();
        if !self.has_table("remote_agent_isolation_environments")? {
            return Ok(branches);
        }
        let mut statement = self.source.prepare(
            "SELECT codebase_id, working_path, branch_name
               FROM remote_agent_isolation_environments ORDER BY created_at, rowid",
        )?;
        let mut rows = statement.query([])?;
        while let Some(row) = rows.next()? {
            branches.insert(
                (row.get::<_, String>(0)?, row.get::<_, String>(1)?),
                row.get::<_, String>(2)?,
            );
        }
        Ok(branches)
    }

    fn imported_runs(&mut self) -> Result<()> {
        let facts = self.run_facts()?;
        let branches = self.branches()?;
        let mut orphaned = 0;
        let mut statement = self.source.prepare(
            "SELECT id, codebase_id, workflow_name, status, outcome, metadata, parent_run_id,
                    started_at, completed_at, last_activity_at, working_path, checkout_baseline,
                    item_id, completed_outcome
               FROM remote_agent_workflow_runs ORDER BY rowid",
        )?;
        let mut rows = statement.query([])?;
        while let Some(row) = rows.next()? {
            let id: String = row.get(0)?;
            let status: String = row.get(3)?;
            if !matches!(
                status.as_str(),
                "pending" | "running" | "paused" | "completed" | "failed" | "cancelled"
            ) {
                return Err(failure(format!(
                    "run {id} has the unknown status '{status}'"
                )));
            }
            let metadata = parsed(row.get(5)?).unwrap_or_else(|| json!({}));
            let known = facts.get(&id);
            // Legacy shows the outcome a run completed with; an `outcome` written while it
            // ran counts only on a completed run (`displayedRunOutcome`).
            let outcome: Option<String> =
                row.get::<_, Option<String>>(13)?
                    .or(if status == "completed" {
                        row.get::<_, Option<String>>(4)?
                    } else {
                        None
                    });
            let item_id: Option<String> = row.get(12)?;
            let item_id = match item_id {
                Some(item) if self.items.contains(&item) => Some(item),
                Some(_) => {
                    orphaned += 1;
                    None
                }
                None => None,
            };
            let inputs = object_at(&metadata, &["inputs_values"])
                .or_else(|| object_at(&metadata, &["inputs"]))
                .cloned()
                .unwrap_or_else(|| json!({}));
            let result = known.and_then(|known| known.terminal.get(&format!("workflow_{status}")));
            let tokens_unknown = metadata
                .get("total_tokens_unknown")
                .is_some_and(|flag| flag != &Value::Bool(false));
            let tokens_in = integer_at(&metadata, &["total_tokens_in"]);
            let tokens_out = integer_at(&metadata, &["total_tokens_out"]);
            // Legacy reports tokens only when both axes are known (`parseRunUsage`).
            let (tokens_in, tokens_out) = match (tokens_unknown, tokens_in, tokens_out) {
                (false, Some(input), Some(output)) => (Some(input), Some(output)),
                _ => (None, None),
            };
            // A run was executed once it has an owner; its claim is then its latest start or
            // resume in the journal, or the journal's beginning when no event says.
            let claim_seq = value_at(&metadata, &["execution_owner"])
                .map(|_| known.and_then(|known| known.claimed_at).unwrap_or(0));
            let project_id: Option<String> = row.get(1)?;
            let working_path: Option<String> = row.get(10)?;
            let branch = match (&project_id, &working_path) {
                (Some(project), Some(path)) => branches.get(&(project.clone(), path.clone())),
                _ => None,
            };
            self.tx.conn.execute(
                "INSERT INTO runs
                   (id, project_id, item_id, parent_run_id, workflow, pack, pack_workflow, status,
                    outcome, observer, inputs, result, error, stop, checkout, working_path,
                    base_branch, cost_usd, tokens_in, tokens_out, cache_read_tokens,
                    cache_write_tokens, change_size, claim_seq, started_at, completed_at,
                    last_activity_at, branch)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16,
                         ?17, ?18, ?19, ?20, ?21, ?22, ?23, ?24, ?25, ?26, ?27, ?28)",
                params![
                    id,
                    project_id,
                    item_id,
                    row.get::<_, Option<String>>(6)?,
                    row.get::<_, String>(2)?,
                    text_at(&metadata, &["dispatch", "pack"]),
                    text_at(&metadata, &["dispatch", "pack_workflow"]),
                    status,
                    outcome,
                    i64::from(metadata.get("observes_item") == Some(&Value::Bool(true))),
                    json_text(&inputs),
                    result.map(json_text),
                    text_at(&metadata, &["error"]),
                    json_text_opt(object_at(&metadata, &["item_stopped"])),
                    json_text_opt(parsed(row.get(11)?).as_ref()),
                    working_path,
                    text_at(&metadata, &["dispatch", "base_branch"]),
                    value_at(&metadata, &["total_cost_usd"])
                        .and_then(Value::as_f64)
                        .filter(|cost| cost.is_finite() && *cost >= 0.0),
                    tokens_in,
                    tokens_out,
                    integer_at(&metadata, &["total_cache_read_tokens"]),
                    integer_at(&metadata, &["total_cache_write_tokens"]),
                    json_text_opt(object_at(&metadata, &["change_size"])),
                    claim_seq,
                    time(&row.get::<_, String>(7)?)?,
                    time_opt(row.get(8)?)?,
                    time_opt(row.get(9)?)?,
                    branch
                ],
            )?;
            self.runs.insert(
                id,
                ImportedRun {
                    claim_seq,
                    foundry_claim: text_at(&metadata, &["execution_claim"]).map(str::to_owned),
                },
            );
            self.report.runs += 1;
        }
        self.left_out(
            orphaned,
            "runs name an item the source no longer holds; they were imported with no item",
        );
        Ok(())
    }

    /// Every run event but the agent stream events goes to the journal, in the original order.
    /// The node events also rebuild the node invocations and attempts, and the notice events
    /// the notices.
    fn events(&mut self) -> Result<()> {
        let mut statement = self.source.prepare(
            "SELECT id, workflow_run_id, event_order, event_type, step_name, data, created_at
               FROM remote_agent_workflow_events
              WHERE event_type <> 'provider_event'
              ORDER BY event_order IS NULL, event_order, rowid",
        )?;
        let mut rows = statement.query([])?;
        while let Some(row) = rows.next()? {
            let run_id: String = row.get(1)?;
            let kind: String = row.get(3)?;
            let node: Option<String> = row.get(4)?;
            let data = parsed(row.get(5)?)
                .filter(Value::is_object)
                .unwrap_or_else(|| json!({}));
            let at = match row.get::<_, Option<String>>(6)? {
                Some(at) => time(&at)?,
                None => self.tx.now().to_owned(),
            };
            match kind.as_str() {
                "node_started" | "node_completed" | "node_failed" | "node_skipped" => {
                    self.node_event(&run_id, node.as_deref(), &kind, &data, &at)?;
                }
                "attention_notice_sent" => self.notice(&run_id, &data, &at)?,
                _ => {}
            }
            self.tx.insert_event(StoredEvent {
                seq: row.get(2)?,
                id: row.get(0)?,
                run_id: Some(run_id),
                item_id: None,
                kind,
                node,
                data,
                at,
            })?;
            self.report.events += 1;
        }
        Ok(())
    }

    fn notice(&mut self, run_id: &str, data: &Value, at: &str) -> Result<()> {
        let (Some(destination), Some(key)) =
            (text_at(data, &["destination"]), text_at(data, &["key"]))
        else {
            return Ok(());
        };
        let baseline = data.get("baseline") == Some(&Value::Bool(true));
        self.report.notices += self.tx.conn.execute(
            "INSERT INTO notices (run_id, destination, key, baseline, sent_at)
             VALUES (?1, ?2, ?3, ?4, ?5) ON CONFLICT (run_id, destination, key) DO NOTHING",
            params![
                run_id,
                destination,
                key,
                if baseline { "true" } else { "false" },
                at
            ],
        )?;
        Ok(())
    }

    /// One node event, folded into the node's invocation and attempt rows.
    fn node_event(
        &mut self,
        run_id: &str,
        node: Option<&str>,
        kind: &str,
        data: &Value,
        at: &str,
    ) -> Result<()> {
        let Some(node_id) = node.or_else(|| text_at(data, &["node", "id"])) else {
            return Ok(());
        };
        let node_kind = text_at(data, &["type"]).or_else(|| text_at(data, &["node", "kind"]));
        let invocation = text_at(data, &["invocation", "id"]).map(str::to_owned);
        let started = |path: &[&str]| -> Result<String> {
            match text_at(data, path) {
                Some(text) => time(text),
                None => Ok(at.to_owned()),
            }
        };
        if kind == "node_skipped" {
            let id = invocation.unwrap_or_else(new_id);
            self.report.node_invocations += self.tx.conn.execute(
                "INSERT INTO node_invocations
                   (id, run_id, node_id, kind, status, skip_reason, skip_cause, started_at,
                    completed_at, duration_ms)
                 VALUES (?1, ?2, ?3, ?4, 'skipped', ?5, ?6, ?7, ?7, 0)
                 ON CONFLICT (id) DO NOTHING",
                params![
                    id,
                    run_id,
                    node_id,
                    node_kind,
                    text_at(data, &["reason"]),
                    json_text_opt(value_at(data, &["cause"])),
                    at
                ],
            )?;
            return Ok(());
        }
        let Some(invocation) = invocation else {
            return Ok(());
        };
        // A start, or an end whose start the source no longer holds, opens the rows; a
        // second attempt puts its invocation back to running.
        let invocation_started = started(&["invocation", "startedAt"])?;
        let known: bool = self.tx.conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM node_invocations WHERE id = ?1)",
            params![invocation],
            |row| row.get(0),
        )?;
        if known {
            if kind == "node_started" {
                self.tx.conn.execute(
                    "UPDATE node_invocations
                        SET status = 'running', completed_at = NULL, duration_ms = NULL,
                            error = NULL, failure_kind = NULL
                      WHERE id = ?1",
                    params![invocation],
                )?;
            }
        } else {
            self.tx.conn.execute(
                "INSERT INTO node_invocations (id, run_id, node_id, kind, status, started_at)
                 VALUES (?1, ?2, ?3, ?4, 'running', ?5)",
                params![invocation, run_id, node_id, node_kind, invocation_started],
            )?;
            self.report.node_invocations += 1;
        }
        let attempt = text_at(data, &["attempt", "id"]).map(str::to_owned);
        let attempt_started = started(&["attempt", "startedAt"])?;
        if let Some(attempt) = &attempt {
            self.report.node_attempts += self.tx.conn.execute(
                "INSERT INTO node_attempts
                   (id, invocation_id, run_id, node_id, number, status, started_at)
                 VALUES (?1, ?2, ?3, ?4,
                         (SELECT COUNT(*) + 1 FROM node_attempts WHERE invocation_id = ?2),
                         'running', ?5)
                 ON CONFLICT (id) DO NOTHING",
                params![attempt, invocation, run_id, node_id, attempt_started],
            )?;
        }
        if kind == "node_started" {
            return Ok(());
        }
        let status = if kind == "node_completed" {
            "completed"
        } else {
            "failed"
        };
        let duration = integer_at(data, &["duration_ms"]);
        // The event's own time has the precision of a second; the attempt's start plus its
        // duration says when it ended to the millisecond.
        let completed_at = clock::to_unix_ms(&attempt_started)
            .zip(duration)
            .and_then(|(start, duration)| clock::from_unix_ms(start + duration))
            .unwrap_or_else(|| at.to_owned());
        let result = text_at(data, &["node_output"]);
        let structured = json_text_opt(value_at(data, &["structured_output"]));
        let error = text_at(data, &["error"]);
        let failure_kind = text_at(data, &["failure_kind"]);
        self.tx.conn.execute(
            "UPDATE node_invocations
                SET status = ?2, result = ?3, structured_output = ?4, error = ?5,
                    failure_kind = ?6, completed_at = ?7, duration_ms = ?8
              WHERE id = ?1",
            params![
                invocation,
                status,
                result,
                structured,
                error,
                failure_kind,
                completed_at,
                duration
            ],
        )?;
        if let Some(attempt) = &attempt {
            self.tx.conn.execute(
                "UPDATE node_attempts
                    SET status = ?2, result = ?3, structured_output = ?4, session_id = ?5,
                        model = ?6, cost_usd = ?7, tokens_in = ?8, tokens_out = ?9,
                        cache_read_tokens = ?10, cache_write_tokens = ?11, num_turns = ?12,
                        error = ?13, failure_kind = ?14, completed_at = ?15, duration_ms = ?16
                  WHERE id = ?1",
                params![
                    attempt,
                    status,
                    result,
                    structured,
                    text_at(data, &["session_id"]),
                    text_at(data, &["model_usage", "resolved"])
                        .or_else(|| text_at(data, &["model"])),
                    value_at(data, &["cost_usd"]).and_then(Value::as_f64),
                    integer_at(data, &["tokens", "input"]),
                    integer_at(data, &["tokens", "output"]),
                    integer_at(data, &["tokens", "cacheRead"]),
                    integer_at(data, &["tokens", "cacheWrite"]),
                    integer_at(data, &["num_turns"]),
                    error,
                    failure_kind,
                    completed_at,
                    duration
                ],
            )?;
        }
        Ok(())
    }

    /// The agent stream events, each attempt's into its own file. Within a run the files are
    /// indexed in the order the attempts first streamed, which is the order they are served
    /// in.
    fn streams(&mut self) -> Result<()> {
        let mut statement = self.source.prepare(
            "SELECT workflow_run_id, step_name, data
               FROM remote_agent_workflow_events
              WHERE event_type = 'provider_event'
              ORDER BY workflow_run_id, event_order, rowid",
        )?;
        let mut rows = statement.query([])?;
        let mut unreadable = 0;
        let mut current: Option<String> = None;
        let mut attempts: Vec<(String, String, Vec<Envelope>)> = Vec::new();
        while let Some(row) = rows.next()? {
            let run_id: String = row.get(0)?;
            if current.as_deref() != Some(run_id.as_str())
                && let Some(finished) = current.replace(run_id.clone())
            {
                self.flush_streams(&finished, std::mem::take(&mut attempts))?;
            }
            let node: Option<String> = row.get(1)?;
            let data = parsed(row.get(2)?).unwrap_or(Value::Null);
            let (Some(node), Some(attempt), Some(seq), Some(observed_at), Some(event)) = (
                node,
                text_at(&data, &["attemptId"]),
                integer_at(&data, &["seq"]),
                text_at(&data, &["observedAt"]),
                data.get("event"),
            ) else {
                unreadable += 1;
                continue;
            };
            let envelope = Envelope {
                seq,
                observed_at: clock::normalize(observed_at)
                    .unwrap_or_else(|| observed_at.to_owned()),
                event: event.clone(),
            };
            match attempts
                .iter_mut()
                .find(|(_, known, _)| known.as_str() == attempt)
            {
                Some((_, _, envelopes)) => envelopes.push(envelope),
                None => attempts.push((node, attempt.to_owned(), vec![envelope])),
            }
        }
        if let Some(finished) = current {
            self.flush_streams(&finished, attempts)?;
        }
        self.left_out(
            unreadable,
            "agent stream events name no node, attempt, place or time and were not copied",
        );
        Ok(())
    }

    fn flush_streams(
        &mut self,
        run_id: &str,
        attempts: Vec<(String, String, Vec<Envelope>)>,
    ) -> Result<()> {
        for (node, attempt, mut envelopes) in attempts {
            envelopes.sort_by_key(|envelope| envelope.seq);
            self.tx
                .append_envelopes(run_id, &node, &attempt, &envelopes)?;
            self.report.stream_files += 1;
            self.report.stream_events += envelopes.len();
        }
        Ok(())
    }

    /// Receipts as they are, and one start per start request and per rejected binding.
    fn receipts_and_starts(&mut self) -> Result<()> {
        // Receipt id to its source and source actor: what caused a start is read from them.
        let mut receipts: HashMap<String, (String, Option<Value>)> = HashMap::new();
        if self.has_table("remote_agent_start_receipts")? {
            let mut statement = self.source.prepare(
                "SELECT id, source_instance_id, delivery_id, received_at, occurred_at,
                        source_actor, outcome, reason, item_key
                   FROM remote_agent_start_receipts ORDER BY rowid",
            )?;
            let mut rows = statement.query([])?;
            while let Some(row) = rows.next()? {
                let id: String = row.get(0)?;
                let source: String = row.get(1)?;
                self.tx.conn.execute(
                    "INSERT INTO receipts
                       (id, source, delivery_id, received_at, occurred_at, outcome, reason,
                        item_key)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                    params![
                        id,
                        source,
                        // A receipt with no delivery id is its own delivery.
                        row.get::<_, Option<String>>(2)?
                            .unwrap_or_else(|| id.clone()),
                        time(&row.get::<_, String>(3)?)?,
                        time_opt(row.get(4)?)?,
                        row.get::<_, String>(6)?,
                        row.get::<_, Option<String>>(7)?,
                        row.get::<_, Option<String>>(8)?
                    ],
                )?;
                receipts.insert(id, (source, parsed(row.get(5)?)));
                self.report.receipts += 1;
            }
        }
        if self.has_table("remote_agent_resource_start_requests")? {
            self.start_requests(&receipts)?;
        }
        if self.has_table("remote_agent_start_receipt_bindings")? {
            self.rejected_bindings(&receipts)?;
        }
        Ok(())
    }

    fn start_requests(
        &mut self,
        receipts: &HashMap<String, (String, Option<Value>)>,
    ) -> Result<()> {
        let mut statement = self.source.prepare(
            "SELECT queue_position, id, resource_key, overlap_policy, status, blocker_run_id,
                    blocker_kind, launch, receipt_id, binding_id, created_at, admitted_at,
                    item_id, start_limit, grants_limit
               FROM remote_agent_resource_start_requests ORDER BY queue_position",
        )?;
        let mut rows = statement.query([])?;
        while let Some(row) = rows.next()? {
            let id: String = row.get(1)?;
            let foundry_status: String = row.get(4)?;
            // run, a skipped one lost its slot, a withdrawn one was taken back.
            let (status, reason_code, reason) = match foundry_status.as_str() {
                "queued" => ("queued", None, None),
                "admitted" => ("started", None, None),
                "skipped" => (
                    "dropped",
                    Some(crate::model::REASON_OVERLAP),
                    Some("Its slot was taken and its binding does not queue (overlap: skip)."),
                ),
                "withdrawn" => ("dropped", Some("withdrawn"), Some("It was withdrawn.")),
                other => {
                    return Err(failure(format!(
                        "start request {id} has the unknown status '{other}'"
                    )));
                }
            };
            // Only the run's own facts are read from the launch: it also carries the sealed
            // run configuration, which never comes here.
            let launch = parsed(row.get(7)?).unwrap_or(Value::Null);
            let launched = launch.get("run").cloned().unwrap_or(Value::Null);
            let metadata = launched.get("metadata").cloned().unwrap_or(Value::Null);
            let inputs = object_at(&metadata, &["inputs_values"])
                .or_else(|| object_at(&metadata, &["inputs"]))
                .cloned()
                .unwrap_or_else(|| json!({}));
            let receipt_id: Option<String> = row.get(8)?;
            let cause = receipt_id
                .as_deref()
                .and_then(|receipt| receipts.get(receipt).map(|known| (receipt, known)))
                .map_or(StartCause::Manual, |(receipt, (source, actor))| {
                    start_cause(receipt, source, actor.as_ref())
                });
            let limit = parsed(row.get(13)?);
            let item_id: Option<String> = row.get(12)?;
            let created_at = time(&row.get::<_, String>(10)?)?;
            let decided_at = match foundry_status.as_str() {
                "queued" => None,
                "admitted" => time_opt(row.get(11)?)?.or_else(|| Some(created_at.clone())),
                _ => Some(created_at.clone()),
            };
            let blocker_kind: Option<String> = row.get(6)?;
            self.tx.conn.execute(
                "INSERT INTO starts
                   (position, id, project_id, item_id, workflow, binding, receipt_id, cause_kind,
                    cause, status, reason_code, reason, inputs, resource, overlap, limit_name,
                    limit_starts, limit_reset_on, grants_limit, observer, blocker_run_id,
                    checkout, created_at, decided_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16,
                         ?17, ?18, ?19, ?20, ?21, ?22, ?23, ?24)",
                params![
                    row.get::<_, i64>(0)?,
                    id,
                    text_at(&launched, &["codebase_id"]),
                    item_id.filter(|item| self.items.contains(item)),
                    text_at(&launched, &["workflow_name"]).unwrap_or_default(),
                    row.get::<_, Option<String>>(9)?,
                    receipt_id,
                    cause.kind(),
                    cause.to_json().as_ref().map(json_text),
                    status,
                    reason_code,
                    reason,
                    json_text(&inputs),
                    row.get::<_, Option<String>>(2)?,
                    row.get::<_, Option<String>>(3)?,
                    limit.as_ref().and_then(|limit| text_at(limit, &["name"])),
                    limit
                        .as_ref()
                        .and_then(|limit| integer_at(limit, &["starts"])),
                    limit
                        .as_ref()
                        .and_then(|limit| text_at(limit, &["resetOn"])),
                    grant_name(row.get(14)?),
                    i64::from(metadata.get("observes_item") == Some(&Value::Bool(true))),
                    // A request can also wait behind another request; only a run is a run.
                    row.get::<_, Option<String>>(5)?
                        .filter(|_| blocker_kind.as_deref() == Some("run")),
                    json_text_opt(object_at(&metadata, &["checkout_handoff"])),
                    created_at,
                    decided_at
                ],
            )?;
            self.report.starts += 1;
        }
        let unrequested: usize = self.tx.conn.query_row(
            "SELECT COUNT(*) FROM runs r
              WHERE r.parent_run_id IS NULL AND NOT EXISTS (SELECT 1 FROM starts s WHERE s.id = r.id)",
            [],
            |row| row.get::<_, i64>(0).map(|count| usize::try_from(count).unwrap_or(0)),
        )?;
        self.left_out(
            unrequested,
            "top-level runs have no start request in the source (started by hand); they have no start row",
        );
        Ok(())
    }

    /// A binding start Legacy rejected before any request existed becomes a refused start.
    fn rejected_bindings(
        &mut self,
        receipts: &HashMap<String, (String, Option<Value>)>,
    ) -> Result<()> {
        let only_project: Option<(String, String)> = {
            let mut statement = self
                .tx
                .conn
                .prepare("SELECT id, key FROM projects LIMIT 2")?;
            let projects = statement
                .query_map([], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            match projects.as_slice() {
                [one] => Some(one.clone()),
                _ => None,
            }
        };
        let mut statement = self.source.prepare(
            "SELECT b.receipt_id, b.binding_id, b.intent, COALESCE(b.item_key, r.item_key),
                    b.preparation_error, b.refusal, b.updated_at, b.start_limit
               FROM remote_agent_start_receipt_bindings b
               JOIN remote_agent_start_receipts r ON r.id = b.receipt_id
              WHERE b.preparation_status = 'rejected'
              ORDER BY b.updated_at, b.binding_id",
        )?;
        let mut rows = statement.query([])?;
        while let Some(row) = rows.next()? {
            let receipt_id: String = row.get(0)?;
            let binding_id: String = row.get(1)?;
            let intent = parsed(row.get(2)?).unwrap_or(Value::Null);
            let item_key: Option<String> = row.get(3)?;
            let refusal = parsed(row.get(5)?);
            let at = time(&row.get::<_, String>(6)?)?;
            let limit = parsed(row.get(7)?);
            // The binding names its project by its checkout; with one project there is no
            // doubt, with several the start keeps no project rather than a guessed one.
            let project = match text_at(&intent, &["cwd"]) {
                Some(cwd) => self
                    .tx
                    .conn
                    .query_row(
                        "SELECT id, key FROM projects WHERE default_cwd = ?1",
                        params![cwd],
                        |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
                    )
                    .optional()?
                    .or_else(|| only_project.clone()),
                None => only_project.clone(),
            };
            let item_id: Option<String> = match (&project, &item_key) {
                (Some((_, project_key)), Some(key)) => self
                    .tx
                    .conn
                    .query_row(
                        "SELECT id FROM items WHERE project_key = ?1 AND key = ?2",
                        params![project_key, key],
                        |row| row.get(0),
                    )
                    .optional()?,
                _ => None,
            };
            let cause = receipts
                .get(&receipt_id)
                .map_or(StartCause::Manual, |(source, actor)| {
                    start_cause(&receipt_id, source, actor.as_ref())
                });
            self.tx.conn.execute(
                "INSERT INTO starts
                   (id, project_id, item_id, workflow, binding, receipt_id, cause_kind, cause,
                    status, reason_code, reason, refusal, inputs, limit_name, limit_starts,
                    limit_reset_on, created_at, decided_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 'refused', ?9, ?10, ?11, '{}', ?12, ?13,
                         ?14, ?15, ?15)",
                params![
                    format!("refused:{receipt_id}:{binding_id}"),
                    project.as_ref().map(|(id, _)| id.as_str()),
                    item_id,
                    text_at(&intent, &["workflow"]).unwrap_or_default(),
                    binding_id,
                    receipt_id,
                    cause.kind(),
                    cause.to_json().as_ref().map(json_text),
                    refusal
                        .as_ref()
                        .and_then(|refusal| text_at(refusal, &["reason"])),
                    row.get::<_, Option<String>>(4)?,
                    json_text_opt(refusal.as_ref()),
                    limit.as_ref().and_then(|limit| text_at(limit, &["name"])),
                    limit
                        .as_ref()
                        .and_then(|limit| integer_at(limit, &["starts"])),
                    limit
                        .as_ref()
                        .and_then(|limit| text_at(limit, &["resetOn"])),
                    at
                ],
            )?;
            self.report.starts += 1;
        }
        Ok(())
    }

    fn limit_resets(&mut self) -> Result<()> {
        if !self.has_table("remote_agent_start_limit_resets")? {
            return Ok(());
        }
        let mut statement = self.source.prepare(
            "SELECT id, item_id, workflow_name, reset_at, after_position, queued_ids
               FROM remote_agent_start_limit_resets ORDER BY id",
        )?;
        let mut rows = statement.query([])?;
        while let Some(row) = rows.next()? {
            let queued: Value = parsed(row.get(5)?)
                .filter(Value::is_array)
                .unwrap_or_else(|| json!([]));
            self.tx.conn.execute(
                "INSERT INTO limit_resets
                   (id, item_id, workflow, reset_at, after_position, queued_ids)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    time(&row.get::<_, String>(3)?)?,
                    row.get::<_, i64>(4)?,
                    json_text(&queued)
                ],
            )?;
            self.report.limit_resets += 1;
        }
        Ok(())
    }

    fn asks(&mut self) -> Result<()> {
        if !self.has_table("remote_agent_item_asks")? {
            return Ok(());
        }
        let mut orphaned = 0;
        let mut statement = self.source.prepare(
            "SELECT id, item_id, run_id, workflow_name, position, ask, created_at, closed_as,
                    answer, closed_at, closed_via, closed_by_declared, closed_by_user_id,
                    closed_from_run_id, closed_from_node_path, replaced_by_run_id
               FROM remote_agent_item_asks ORDER BY rowid",
        )?;
        let mut rows = statement.query([])?;
        while let Some(row) = rows.next()? {
            let id: String = row.get(0)?;
            let item_id: String = row.get(1)?;
            if !self.items.contains(&item_id) {
                orphaned += 1;
                continue;
            }
            let ask = parsed(row.get(5)?).unwrap_or(Value::Null);
            let closed_as: Option<String> = row.get(7)?;
            if let Some(closed) = closed_as.as_deref()
                && !matches!(closed, "answered" | "withdrawn" | "replaced")
            {
                return Err(failure(format!(
                    "ask {id} closed as the unknown '{closed}'"
                )));
            }
            // A recommendation that names no option is the reason none is recommended.
            let recommendation = object_at(&ask, &["recommendation"])
                .filter(|recommendation| text_at(recommendation, &["option"]).is_some());
            let no_recommendation = text_at(&ask, &["no_recommendation"])
                .or_else(|| text_at(&ask, &["noRecommendation"]))
                .or_else(|| match object_at(&ask, &["recommendation"]) {
                    Some(given) if text_at(given, &["option"]).is_none() => {
                        text_at(given, &["why"])
                    }
                    _ => None,
                });
            self.tx.conn.execute(
                "INSERT INTO asks
                   (id, item_id, run_id, workflow, position, question, context, options,
                    recommendation, no_recommendation, artifacts, opened_at, closed_as, answer,
                    closed_at, closed_via, closed_by_declared, closed_by_user, closed_from_run,
                    closed_from_node, replaced_by_run)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16,
                         ?17, ?18, ?19, ?20, ?21)",
                params![
                    id,
                    item_id,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, i64>(4)?,
                    text_at(&ask, &["question"]).unwrap_or_default(),
                    text_at(&ask, &["context"]).unwrap_or_default(),
                    json_text(
                        ask.get("options")
                            .filter(|options| options.is_array())
                            .unwrap_or(&json!([]))
                    ),
                    recommendation.map(json_text),
                    no_recommendation,
                    json_text(
                        ask.get("artifacts")
                            .filter(|artifacts| artifacts.is_array())
                            .unwrap_or(&json!([]))
                    ),
                    time(&row.get::<_, String>(6)?)?,
                    closed_as,
                    json_text_opt(parsed(row.get(8)?).as_ref()),
                    time_opt(row.get(9)?)?,
                    row.get::<_, Option<String>>(10)?,
                    row.get::<_, Option<String>>(11)?,
                    row.get::<_, Option<String>>(12)?,
                    row.get::<_, Option<String>>(13)?,
                    row.get::<_, Option<String>>(14)?,
                    row.get::<_, Option<String>>(15)?
                ],
            )?;
            self.report.asks += 1;
        }
        self.left_out(orphaned, "asks are on an item the source no longer holds");
        Ok(())
    }

    /// The change, the landing and the merge recorded on each item.
    fn item_facts(&mut self) -> Result<()> {
        if self.has_table("remote_agent_item_changes")? {
            let mut statement = self.source.prepare(
                "SELECT item_id, change, from_run_id, from_node_path, recorded_at
                   FROM remote_agent_item_changes ORDER BY rowid",
            )?;
            let mut rows = statement.query([])?;
            while let Some(row) = rows.next()? {
                let item_id: String = row.get(0)?;
                if !self.items.contains(&item_id) {
                    continue;
                }
                self.tx.conn.execute(
                    "INSERT INTO item_changes (item_id, change, from_run, from_node, recorded_at)
                     VALUES (?1, ?2, ?3, ?4, ?5)",
                    params![
                        item_id,
                        row.get::<_, String>(1)?,
                        row.get::<_, Option<String>>(2)?,
                        row.get::<_, Option<String>>(3)?,
                        time(&row.get::<_, String>(4)?)?
                    ],
                )?;
                self.report.changes += 1;
            }
        }
        if self.has_table("remote_agent_item_landings")? {
            let mut statement = self.source.prepare(
                "SELECT item_id, branch, from_run_id, from_node_path, recorded_at
                   FROM remote_agent_item_landings ORDER BY rowid",
            )?;
            let mut rows = statement.query([])?;
            while let Some(row) = rows.next()? {
                let item_id: String = row.get(0)?;
                if !self.items.contains(&item_id) {
                    continue;
                }
                self.tx.conn.execute(
                    "INSERT INTO item_landings (item_id, branch, from_run, from_node, recorded_at)
                     VALUES (?1, ?2, ?3, ?4, ?5)",
                    params![
                        item_id,
                        row.get::<_, String>(1)?,
                        row.get::<_, Option<String>>(2)?,
                        row.get::<_, Option<String>>(3)?,
                        time(&row.get::<_, String>(4)?)?
                    ],
                )?;
                self.report.landings += 1;
            }
        }
        if self.has_table("remote_agent_item_merges")? {
            let mut statement = self.source.prepare(
                "SELECT item_id, change, merge_commit, merged_at, via, from_run_id,
                        from_node_path, created_at
                   FROM remote_agent_item_merges ORDER BY rowid",
            )?;
            let mut rows = statement.query([])?;
            while let Some(row) = rows.next()? {
                let item_id: String = row.get(0)?;
                if !self.items.contains(&item_id) {
                    continue;
                }
                self.tx.conn.execute(
                    "INSERT INTO item_merges
                       (item_id, change, merge_commit, merged_at, via, from_run, from_node,
                        recorded_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                    params![
                        item_id,
                        row.get::<_, String>(1)?,
                        row.get::<_, Option<String>>(2)?,
                        time(&row.get::<_, String>(3)?)?,
                        row.get::<_, String>(4)?,
                        row.get::<_, Option<String>>(5)?,
                        row.get::<_, Option<String>>(6)?,
                        time(&row.get::<_, String>(7)?)?
                    ],
                )?;
                self.report.merges += 1;
            }
        }
        Ok(())
    }

    fn links(&mut self) -> Result<()> {
        if !self.has_table("remote_agent_item_links")? {
            return Ok(());
        }
        let mut unknown = 0;
        let mut statement = self.source.prepare(
            "SELECT id, from_item_id, to_item_id, kind, by_declared, by_user_id, via,
                    from_run_id, from_node_path, created_at, ended_at, ended_by_declared,
                    ended_by_user_id, ended_via, ended_from_run_id, ended_from_node_path
               FROM remote_agent_item_links ORDER BY seq",
        )?;
        let mut rows = statement.query([])?;
        while let Some(row) = rows.next()? {
            let from: String = row.get(1)?;
            let to: String = row.get(2)?;
            let kind: String = row.get(3)?;
            if !crate::facts::LINK_KINDS.contains(&kind.as_str())
                || !self.items.contains(&from)
                || !self.items.contains(&to)
            {
                unknown += 1;
                continue;
            }
            self.tx.conn.execute(
                "INSERT INTO item_links
                   (id, from_item, to_item, kind, by_declared, by_user, via, from_run, from_node,
                    created_at, ended_at, ended_by_declared, ended_by_user, ended_via,
                    ended_from_run, ended_from_node)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)",
                params![
                    row.get::<_, String>(0)?,
                    from,
                    to,
                    kind,
                    row.get::<_, Option<String>>(4)?,
                    row.get::<_, Option<String>>(5)?,
                    row.get::<_, String>(6)?,
                    row.get::<_, Option<String>>(7)?,
                    row.get::<_, Option<String>>(8)?,
                    time(&row.get::<_, String>(9)?)?,
                    time_opt(row.get(10)?)?,
                    row.get::<_, Option<String>>(11)?,
                    row.get::<_, Option<String>>(12)?,
                    row.get::<_, Option<String>>(13)?,
                    row.get::<_, Option<String>>(14)?,
                    row.get::<_, Option<String>>(15)?
                ],
            )?;
            self.report.links += 1;
        }
        self.left_out(
            unknown,
            "item links are of a kind the store does not know, or name an item the source no longer holds",
        );
        Ok(())
    }

    /// The ends of items, each with the runs it saw.
    fn ends(&mut self) -> Result<()> {
        if !self.has_table("remote_agent_item_ends")? {
            return Ok(());
        }
        let mut statement = self.source.prepare(
            "SELECT id, item_id, reason, by_declared, by_user_id, via, from_run_id,
                    from_node_path, created_at
               FROM remote_agent_item_ends ORDER BY seq",
        )?;
        let mut rows = statement.query([])?;
        while let Some(row) = rows.next()? {
            let item_id: String = row.get(1)?;
            if !self.items.contains(&item_id) {
                continue;
            }
            self.tx.conn.execute(
                "INSERT INTO item_ends
                   (id, item_id, reason, by_declared, by_user, via, from_run, from_node,
                    created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                params![
                    row.get::<_, String>(0)?,
                    item_id,
                    row.get::<_, String>(2)?,
                    row.get::<_, Option<String>>(3)?,
                    row.get::<_, Option<String>>(4)?,
                    row.get::<_, String>(5)?,
                    row.get::<_, Option<String>>(6)?,
                    row.get::<_, Option<String>>(7)?,
                    time(&row.get::<_, String>(8)?)?
                ],
            )?;
            self.report.ends += 1;
        }
        if !self.has_table("remote_agent_item_end_runs")? {
            return Ok(());
        }
        let mut statement = self
            .source
            .prepare("SELECT end_id, run_id, execution_claim FROM remote_agent_item_end_runs")?;
        let mut rows = statement.query([])?;
        while let Some(row) = rows.next()? {
            let run_id: String = row.get(1)?;
            let seen_claim: Option<String> = row.get(2)?;
            // An end holds while each run it saw still has the claim it had then. Legacy
            // compares claim tokens; here a run that still has the claim the end saw gets its
            // present claim copied, and one claimed again since gets a claim no run has.
            let claim_seq = match self.runs.get(&run_id) {
                Some(run) if run.foundry_claim == seen_claim => run.claim_seq,
                _ => Some(-1),
            };
            self.tx.conn.execute(
                "INSERT INTO item_end_runs (end_id, run_id, claim_seq)
                 SELECT ?1, ?2, ?3 WHERE EXISTS (SELECT 1 FROM item_ends WHERE id = ?1)",
                params![row.get::<_, String>(0)?, run_id, claim_seq],
            )?;
        }
        Ok(())
    }

    fn node_sessions(&mut self) -> Result<()> {
        if !self.has_table("remote_agent_workflow_node_sessions")? {
            return Ok(());
        }
        let mut other_scope = 0;
        let mut statement = self.source.prepare(
            "SELECT workflow_name, node_id, scope_key, provider_session_id, last_run_id,
                    created_at, updated_at, model
               FROM remote_agent_workflow_node_sessions ORDER BY updated_at, rowid",
        )?;
        let mut rows = statement.query([])?;
        while let Some(row) = rows.next()? {
            let scope: String = row.get(2)?;
            // The store keeps a node's session per item, which is the scope the pack uses.
            let Some(item_id) = scope
                .strip_prefix("item:")
                .filter(|item| self.items.contains(*item))
            else {
                other_scope += 1;
                continue;
            };
            let updated_at = time_opt(row.get(6)?)?.unwrap_or_else(|| self.tx.now().to_owned());
            let created_at = time_opt(row.get(5)?)?.unwrap_or_else(|| updated_at.clone());
            self.report.node_sessions += self.tx.conn.execute(
                "INSERT INTO node_sessions
                   (item_id, workflow, node_id, session_id, model, last_run_id, created_at,
                    updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
                 ON CONFLICT (item_id, workflow, node_id) DO UPDATE SET
                   session_id = excluded.session_id, model = excluded.model,
                   last_run_id = excluded.last_run_id, updated_at = excluded.updated_at",
                params![
                    item_id,
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, Option<String>>(7)?,
                    row.get::<_, Option<String>>(4)?,
                    created_at,
                    updated_at
                ],
            )?;
        }
        self.left_out(
            other_scope,
            "node sessions are kept for something other than an item and were not copied",
        );
        Ok(())
    }

    /// the original one hold, on the whole installation, when it is set.
    fn install_hold(&mut self) -> Result<()> {
        if !self.has_table("remote_agent_install_hold")? {
            return Ok(());
        }
        let mut statement = self
            .source
            .prepare("SELECT set_by, set_at FROM remote_agent_install_hold")?;
        let mut rows = statement.query([])?;
        while let Some(row) = rows.next()? {
            self.tx.conn.execute(
                "INSERT INTO holds (id, scope, kind, reason, set_by, set_at)
                 VALUES (?1, 'installation', 'operator', ?2, ?3, ?4)",
                params![
                    new_id(),
                    "Set before the import.",
                    row.get::<_, String>(0)?,
                    time(&row.get::<_, String>(1)?)?
                ],
            )?;
            self.report.holds += 1;
        }
        Ok(())
    }
}

/// The key items are filed under for a codebase: the path of its storage below the original
/// workspaces folder, which for a repository is `owner/repo` and is also its name.
///
/// Follows `projectKeyForCodebase` in the workflow contract.
fn project_key(name: &str, default_cwd: &str) -> String {
    let below: Vec<&str> = default_cwd
        .split("/workspaces/")
        .nth(1)
        .map(|rest| rest.split('/').filter(|part| !part.is_empty()).collect())
        .unwrap_or_default();
    match below.as_slice() {
        [owner, repo, ..] => format!("{owner}/{repo}"),
        _ => name.to_owned(),
    }
}

/// What caused a start, read from its receipt's source actor.
///
/// Follows `startCause` in the workflow contract.
fn start_cause(receipt_id: &str, source: &str, actor: Option<&Value>) -> StartCause {
    let named = actor.and_then(|actor| text_at(actor, &["source"]));
    let run_id = || {
        actor
            .and_then(|actor| text_at(actor, &["id"]))
            .unwrap_or_default()
            .to_owned()
    };
    match named {
        Some(RUN_ENDED_SOURCE_ACTOR) => StartCause::RunEnded {
            run_id: run_id(),
            source: source.to_owned(),
        },
        Some(ASKS_SETTLED_SOURCE_ACTOR) => StartCause::AsksSettled { run_id: run_id() },
        Some(RUN_SOURCE_ACTOR) => StartCause::RunFired {
            run_id: run_id(),
            node: actor
                .and_then(|actor| text_at(actor, &["display"]))
                .map(str::to_owned),
        },
        _ => StartCause::Event {
            receipt_id: receipt_id.to_owned(),
            source: source.to_owned(),
        },
    }
}

/// The name of the limit a start raises: stored as plain text, or as a JSON string or
/// object by a later writer.
fn grant_name(stored: Option<String>) -> Option<String> {
    let stored = stored?;
    match serde_json::from_str::<Value>(&stored) {
        Ok(Value::String(name)) => Some(name),
        Ok(Value::Object(grant)) => grant.get("name").and_then(Value::as_str).map(str::to_owned),
        _ => Some(stored),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::testing::TempStore;

    /// A small database with the original table and column names, holding one item's history.
    fn foundry_fixture(dir: &Path) -> std::path::PathBuf {
        let path = dir.join("archive.db");
        let source = Connection::open(&path).expect("opens");
        source
            .execute_batch(
                r#"
CREATE TABLE remote_agent_codebases (id TEXT PRIMARY KEY, name TEXT, repository_url TEXT,
  default_cwd TEXT, default_branch TEXT, created_at TEXT, updated_at TEXT);
CREATE TABLE remote_agent_items (id TEXT PRIMARY KEY, project_key TEXT, key TEXT,
  created_at TEXT, title TEXT);
CREATE TABLE remote_agent_workflow_runs (id TEXT PRIMARY KEY, codebase_id TEXT,
  workflow_name TEXT, status TEXT, outcome TEXT, metadata TEXT, parent_run_id TEXT,
  started_at TEXT, completed_at TEXT, last_activity_at TEXT, working_path TEXT,
  checkout_baseline TEXT, item_id TEXT, completed_outcome TEXT);
CREATE TABLE remote_agent_workflow_events (id TEXT PRIMARY KEY, workflow_run_id TEXT,
  event_order INTEGER, event_type TEXT, step_index INTEGER, step_name TEXT, data TEXT,
  created_at TEXT);
CREATE TABLE remote_agent_start_receipts (id TEXT PRIMARY KEY, source_instance_id TEXT,
  delivery_id TEXT, received_at TEXT, occurred_at TEXT, source_actor TEXT, outcome TEXT,
  reason TEXT, item_key TEXT);
CREATE TABLE remote_agent_start_receipt_bindings (receipt_id TEXT, binding_id TEXT,
  intent TEXT, item_key TEXT, start_limit TEXT, preparation_status TEXT,
  preparation_error TEXT, refusal TEXT, updated_at TEXT);
CREATE TABLE remote_agent_resource_start_requests (queue_position INTEGER PRIMARY KEY,
  id TEXT, resource_key TEXT, overlap_policy TEXT, status TEXT, blocker_run_id TEXT,
  blocker_kind TEXT, launch TEXT, receipt_id TEXT, binding_id TEXT, created_at TEXT,
  admitted_at TEXT, item_id TEXT, start_limit TEXT, grants_limit TEXT);
CREATE TABLE remote_agent_start_limit_resets (id INTEGER PRIMARY KEY, item_id TEXT,
  workflow_name TEXT, reset_at TEXT, after_position INTEGER, queued_ids TEXT);
CREATE TABLE remote_agent_item_asks (id TEXT PRIMARY KEY, item_id TEXT, run_id TEXT,
  workflow_name TEXT, position INTEGER, ask TEXT, created_at TEXT, closed_as TEXT,
  answer TEXT, closed_at TEXT, closed_via TEXT, closed_by_declared TEXT,
  closed_by_user_id TEXT, closed_from_run_id TEXT, closed_from_node_path TEXT,
  replaced_by_run_id TEXT);
CREATE TABLE remote_agent_item_changes (item_id TEXT PRIMARY KEY, change TEXT,
  from_run_id TEXT, from_node_path TEXT, recorded_at TEXT);
CREATE TABLE remote_agent_item_landings (item_id TEXT PRIMARY KEY, branch TEXT,
  from_run_id TEXT, from_node_path TEXT, recorded_at TEXT);
CREATE TABLE remote_agent_item_merges (item_id TEXT PRIMARY KEY, change TEXT,
  merge_commit TEXT, merged_at TEXT, via TEXT, from_run_id TEXT, from_node_path TEXT,
  created_at TEXT);
CREATE TABLE remote_agent_item_links (seq INTEGER PRIMARY KEY, id TEXT, from_item_id TEXT,
  to_item_id TEXT, kind TEXT, by_declared TEXT, by_user_id TEXT, via TEXT, from_run_id TEXT,
  from_node_path TEXT, created_at TEXT, ended_at TEXT, ended_by_declared TEXT,
  ended_by_user_id TEXT, ended_via TEXT, ended_from_run_id TEXT, ended_from_node_path TEXT);
CREATE TABLE remote_agent_item_ends (seq INTEGER PRIMARY KEY, id TEXT, item_id TEXT,
  reason TEXT, by_declared TEXT, by_user_id TEXT, via TEXT, from_run_id TEXT,
  from_node_path TEXT, created_at TEXT);
CREATE TABLE remote_agent_item_end_runs (end_id TEXT, run_id TEXT, execution_claim TEXT);
CREATE TABLE remote_agent_workflow_node_sessions (workflow_name TEXT, node_id TEXT,
  scope_key TEXT, provider TEXT, provider_session_id TEXT, last_run_id TEXT,
  created_at TEXT, updated_at TEXT, model TEXT);
CREATE TABLE remote_agent_install_hold (id TEXT PRIMARY KEY, set_by TEXT, set_at TEXT);
CREATE TABLE remote_agent_isolation_environments (id TEXT PRIMARY KEY, codebase_id TEXT,
  working_path TEXT, branch_name TEXT, created_at TEXT);

INSERT INTO remote_agent_codebases VALUES ('p1', 'acme/widgets',
  'https://example.test/acme/widgets.git', '/data/workspaces/acme/widgets/source', NULL,
  '2026-01-01 08:00:00', '2026-01-01 08:00:00');
INSERT INTO remote_agent_items VALUES ('i1', 'acme/widgets', 'issue-1', '2026-01-02 09:00:00',
  'A first ticket');
INSERT INTO remote_agent_items VALUES ('i2', 'acme/widgets', 'issue-2', '2026-01-02 09:30:00',
  NULL);
INSERT INTO remote_agent_isolation_environments VALUES ('env0', 'p1', '/work/tree', 'pack/old',
  '2026-01-01 08:00:00');
INSERT INTO remote_agent_isolation_environments VALUES ('env1', 'p1', '/work/tree',
  'pack/issue-1', '2026-01-02 09:00:00');

INSERT INTO remote_agent_workflow_runs VALUES ('run-plan', 'p1', 'pack:plan', 'completed', NULL,
  '{"dispatch":{"pack":"pack","pack_workflow":"plan","base_branch":"main"},
    "inputs":{"issue":"1"},"inputs_values":{"issue":1},
    "resource_start":{"receiptId":"rc1","bindingId":"plan-on-label"},
    "execution_owner":{"pid":1},"total_cost_usd":0.5,"total_tokens_in":100,
    "total_tokens_out":20,"item_stopped":{"summary":"Planned."},
    "change_size":{"base":"aaa","commit":"bbb","files":1,"added":2,"removed":0},
    "run_config":{"sealed":"never read"}}',
  NULL, '2026-01-02 09:00:01', '2026-01-02 09:00:31', '2026-01-02 09:00:20', '/work/tree',
  '{"kind":"git","commit":"aaa"}', 'i1', 'planned');
INSERT INTO remote_agent_workflow_runs VALUES ('run-watch', 'p1', 'pack:watch', 'cancelled',
  'succeeded', '{"observes_item":true,"total_tokens_in":7}', NULL, '2026-01-02 09:01:00',
  '2026-01-02 09:01:05', NULL, NULL, NULL, 'i1', NULL);

INSERT INTO remote_agent_workflow_events VALUES ('e1', 'run-plan', 1, 'workflow_started', NULL,
  NULL, '{"workflowName":"pack:plan"}', '2026-01-02 09:00:02');
INSERT INTO remote_agent_workflow_events VALUES ('e2', 'run-plan', 2, 'node_started', NULL,
  'plan', '{"type":"agent","invocation":{"id":"inv1","startedAt":"2026-01-02T09:00:02.100Z"},
            "attempt":{"id":"att1","startedAt":"2026-01-02T09:00:02.200Z"}}',
  '2026-01-02 09:00:02');
INSERT INTO remote_agent_workflow_events VALUES ('e3', 'run-plan', 3, 'provider_event', NULL,
  'plan', '{"attemptId":"att1","seq":0,"observedAt":"2026-01-02T09:00:03.000Z",
            "event":{"type":"assistant","text":"thinking"}}', '2026-01-02 09:00:03');
INSERT INTO remote_agent_workflow_events VALUES ('e4', 'run-plan', 4, 'provider_event', NULL,
  'plan', '{"attemptId":"att1","seq":1,"observedAt":"2026-01-02T09:00:04.000Z",
            "event":{"type":"result"}}', '2026-01-02 09:00:04');
INSERT INTO remote_agent_workflow_events VALUES ('e5', 'run-plan', 5, 'node_completed', NULL,
  'plan', '{"type":"agent","invocation":{"id":"inv1","startedAt":"2026-01-02T09:00:02.100Z"},
            "attempt":{"id":"att1","startedAt":"2026-01-02T09:00:02.200Z"},
            "duration_ms":1500,"node_output":"done","structured_output":{"outcome":"planned"},
            "session_id":"s1","model":"sonnet","model_usage":{"resolved":"model-5"},
            "cost_usd":0.5,"tokens":{"input":100,"output":20,"cacheRead":5,"cacheWrite":6},
            "num_turns":3}', '2026-01-02 09:00:04');
INSERT INTO remote_agent_workflow_events VALUES ('e6', 'run-plan', 6, 'node_skipped', NULL,
  'review', '{"type":"agent","invocation":{"id":"inv2"},"reason":"when_condition",
              "cause":{"kind":"condition","expr":"false"}}', '2026-01-02 09:00:05');
INSERT INTO remote_agent_workflow_events VALUES ('e7', 'run-plan', 7, 'attention_notice_sent',
  NULL, NULL, '{"destination":"tracker:acme/widgets","key":"terminal:0","baseline":true}',
  '2026-01-02 09:00:30');
INSERT INTO remote_agent_workflow_events VALUES ('e8', 'run-plan', 8, 'workflow_completed', NULL,
  NULL, '{"duration_ms":30000,"terminal_record":{"status":"completed",
          "returns":{"availability":"available","node_id":"plan","value":{"outcome":"planned"}},
          "result_commit":{"held":true,"commit":"bbb"}}}', '2026-01-02 09:00:31');

INSERT INTO remote_agent_start_receipts VALUES ('rc1', 'tracker', 'delivery-1',
  '2026-01-02T09:00:00.500Z', '2026-01-02T08:59:59Z', '{"source":"tracker","id":"42"}',
  'matched', NULL, 'issue-1');
INSERT INTO remote_agent_start_receipts VALUES ('rc2', 'build-after-plan', NULL,
  '2026-01-02T09:00:32.000Z', NULL,
  '{"source":"foundry-run-ended","id":"run-plan","display":"planned"}', 'matched', NULL,
  'issue-1');
INSERT INTO remote_agent_start_receipt_bindings VALUES ('rc2', 'land-after-gate',
  '{"workflow":"pack:land","cwd":"/data/workspaces/acme/widgets/source"}', 'issue-1', NULL,
  'rejected', 'The checkout is gone.', '{"reason":"checkout_refused"}', '2026-01-02 09:00:40');
INSERT INTO remote_agent_resource_start_requests VALUES (1, 'run-plan', 'pack:acme/widgets:plan',
  'queue', 'admitted', NULL, NULL,
  '{"run":{"workflow_name":"pack:plan","codebase_id":"p1",
           "metadata":{"inputs":{"issue":"1"},"run_config":{"sealed":"never read"}}}}',
  'rc1', 'plan-on-label', '2026-01-02 09:00:00', '2026-01-02 09:00:01', 'i1', NULL, NULL);
INSERT INTO remote_agent_resource_start_requests VALUES (5, 'start-build',
  'pack:acme/widgets:build', 'skip', 'skipped', 'run-plan', 'run',
  '{"run":{"workflow_name":"pack:build","codebase_id":"p1","metadata":{}}}',
  'rc2', 'build-after-plan', '2026-01-02 09:00:32', NULL, 'i1',
  '{"name":"rework","starts":2,"resetOn":"pack:plan"}', NULL);
INSERT INTO remote_agent_start_limit_resets VALUES (1, 'i1', 'pack:plan', '2026-01-02 09:00:31',
  1, '[]');

INSERT INTO remote_agent_item_asks VALUES ('ask1', 'i1', 'run-plan', 'pack:plan', 0,
  '{"question":"Build it?","context":"The plan is ready.",
    "options":[{"id":"build","does":"Builds it.","cost":"One run."},
               {"id":"drop","does":"Drops it.","cost":"Nothing."}],
    "recommendation":{"option":"build","why":"It is small."},"artifacts":[]}',
  '2026-01-02T09:00:31.100Z', 'answered', '{"decision":"build","text":"go"}',
  '2026-01-02T09:05:00.000Z', 'api', 'operator', NULL, NULL, NULL, NULL);
INSERT INTO remote_agent_item_changes VALUES ('i1', 'https://example.test/pull/1', 'run-plan',
  'end', '2026-01-02T09:00:30.000Z');
INSERT INTO remote_agent_item_landings VALUES ('i1', 'main', NULL, NULL,
  '2026-01-02T09:06:00.000Z');
INSERT INTO remote_agent_item_merges VALUES ('i1', 'https://example.test/pull/1', 'ccc',
  '2026-01-02T09:07:00.000Z', 'forge', NULL, NULL, '2026-01-02T09:07:01.000Z');
INSERT INTO remote_agent_item_links VALUES (1, 'l1', 'i2', 'i1', 'depends_on', 'operator', NULL,
  'cli', NULL, NULL, '2026-01-02T09:08:00.000Z', NULL, NULL, NULL, NULL, NULL, NULL);
INSERT INTO remote_agent_item_ends VALUES (1, 'end1', 'i1', 'Finished.', NULL, NULL, 'engine',
  'run-plan', 'close', '2026-01-02T09:09:00.000Z');
INSERT INTO remote_agent_item_end_runs VALUES ('end1', 'run-plan', NULL);
INSERT INTO remote_agent_workflow_node_sessions VALUES ('pack:plan', 'plan', 'item:i1', 'agent',
  's1', 'run-plan', '2026-01-02 09:00:04', '2026-01-02 09:00:04', 'sonnet');
INSERT INTO remote_agent_workflow_node_sessions VALUES ('pack:plan', 'plan', 'run:run-plan',
  'agent', 's9', 'run-plan', '2026-01-02 09:00:04', '2026-01-02 09:00:04', NULL);
INSERT INTO remote_agent_install_hold VALUES ('hold', 'operator', '2026-01-02 10:00:00');
"#,
            )
            .expect("the fixture is written");
        path
    }

    #[test]
    fn an_archived_history_is_copied_with_its_ids_and_order() {
        let temp = TempStore::new();
        let store = temp.store();
        let report = import_archive(store, foundry_fixture(&temp.dir)).expect("imports");
        assert_eq!(
            (report.projects, report.items, report.runs, report.events),
            (1, 2, 2, 6)
        );
        assert_eq!((report.stream_events, report.stream_files), (2, 1));
        assert_eq!((report.node_invocations, report.node_attempts), (2, 1));
        assert_eq!(
            (report.receipts, report.starts, report.limit_resets),
            (2, 3, 1)
        );
        assert_eq!(
            (report.asks, report.changes, report.landings, report.merges),
            (1, 1, 1, 1)
        );
        assert_eq!(
            (report.links, report.ends, report.notices, report.holds),
            (1, 1, 1, 1)
        );
        assert_eq!(report.node_sessions, 1);
        assert!(
            report
                .left_out
                .iter()
                .any(|line| line.starts_with("1 node sessions")),
            "{:?}",
            report.left_out
        );

        let reader = store.reader().expect("opens");
        let project = reader.project("p1").expect("reads").expect("the project");
        assert_eq!(project.key, "acme/widgets");
        assert_eq!(project.created_at, "2026-01-01T08:00:00.000Z");

        let item = reader
            .find_item("acme/widgets", "issue-1")
            .expect("reads")
            .expect("the item");
        assert_eq!(
            (item.id.as_str(), item.title.as_deref()),
            ("i1", Some("A first ticket"))
        );

        let runs = reader.item_runs("i1").expect("reads");
        assert_eq!(
            runs.iter().map(|run| run.id.as_str()).collect::<Vec<_>>(),
            vec!["run-plan", "run-watch"]
        );
        let plan = &runs[0];
        assert_eq!(plan.pack.as_deref(), Some("pack"));
        assert_eq!(plan.pack_workflow.as_deref(), Some("plan"));
        assert_eq!(plan.outcome.as_deref(), Some("planned"));
        assert_eq!(plan.inputs, json!({ "issue": 1 }));
        assert_eq!(plan.base_branch.as_deref(), Some("main"));
        // The newest record of the working tree names its branch.
        assert_eq!(plan.branch.as_deref(), Some("pack/issue-1"));
        assert_eq!(plan.usage.cost_usd, Some(0.5));
        assert_eq!(
            (plan.usage.tokens_in, plan.usage.tokens_out),
            (Some(100), Some(20))
        );
        assert_eq!(plan.stop, Some(json!({ "summary": "Planned." })));
        assert_eq!(
            plan.claim_seq,
            Some(1),
            "the claim is its workflow_started event"
        );
        assert_eq!(plan.started_at, "2026-01-02T09:00:01.000Z");
        let record = plan.result.as_ref().expect("the terminal record");
        assert_eq!(record["result_commit"]["commit"], json!("bbb"));
        assert!(!plan.observer);
        // The outcome a run did not complete with is not shown, tokens with one axis are
        // unknown, and a run nothing executed has no claim.
        let watch = &runs[1];
        assert!(watch.observer);
        assert_eq!(watch.outcome, None);
        assert_eq!(
            (watch.usage.tokens_in, watch.usage.tokens_out),
            (None, None)
        );
        assert_eq!(watch.claim_seq, None);

        // The sealed run configuration is nowhere in the store.
        let leaked: i64 = reader
            .conn
            .query_row(
                "SELECT (SELECT COUNT(*) FROM runs WHERE inputs LIKE '%sealed%' OR result LIKE '%sealed%')
                      + (SELECT COUNT(*) FROM starts WHERE inputs LIKE '%sealed%')
                      + (SELECT COUNT(*) FROM events WHERE data LIKE '%sealed%')",
                [],
                |row| row.get(0),
            )
            .expect("reads");
        assert_eq!(leaked, 0);

        let events = reader.run_events("run-plan").expect("reads");
        assert_eq!(
            events
                .iter()
                .map(|event| (event.seq, event.kind.as_str()))
                .collect::<Vec<_>>(),
            vec![
                (1, "workflow_started"),
                (2, "node_started"),
                (5, "node_completed"),
                (6, "node_skipped"),
                (7, "attention_notice_sent"),
                (8, "workflow_completed"),
            ]
        );
        assert_eq!(events[0].id, "e1");
        assert_eq!(events[2].run_seq, Some(3));

        let invocations = reader.node_invocations("run-plan").expect("reads");
        assert_eq!(invocations.len(), 2);
        assert_eq!(
            (invocations[0].id.as_str(), invocations[0].status.as_str()),
            ("inv1", "completed")
        );
        assert_eq!(invocations[0].result.as_deref(), Some("done"));
        assert_eq!(invocations[0].duration_ms, Some(1500));
        assert_eq!(
            invocations[0].completed_at.as_deref(),
            Some("2026-01-02T09:00:03.700Z")
        );
        assert_eq!(invocations[1].status, "skipped");
        assert_eq!(
            invocations[1].skip_reason.as_deref(),
            Some("when_condition")
        );
        let attempts = reader.node_attempts("run-plan").expect("reads");
        assert_eq!(attempts.len(), 1);
        assert_eq!(attempts[0].session_id.as_deref(), Some("s1"));
        assert_eq!(attempts[0].model.as_deref(), Some("model-5"));
        assert_eq!(attempts[0].usage.cache_read_tokens, Some(5));
        assert_eq!(attempts[0].num_turns, Some(3));

        let stream = reader
            .node_events("run-plan", &crate::streams::StreamQuery::default())
            .expect("reads");
        assert_eq!(stream.len(), 2);
        assert_eq!((stream[0].attempt_id.as_str(), stream[0].seq), ("att1", 0));
        assert_eq!(stream[1].event, json!({ "type": "result" }));
        assert!(
            reader
                .notice_sent("run-plan", "tracker:acme/widgets", "terminal:0")
                .expect("reads")
        );

        let starts = reader.item_starts("i1").expect("reads");
        assert_eq!(starts.len(), 3);
        assert_eq!((starts[0].position, starts[0].id.as_str()), (1, "run-plan"));
        assert_eq!(starts[0].status, crate::model::StartStatus::Started);
        assert_eq!(
            starts[0].cause,
            StartCause::Event {
                receipt_id: "rc1".to_owned(),
                source: "tracker".to_owned()
            }
        );
        assert_eq!(starts[0].inputs, json!({ "issue": "1" }));
        assert_eq!(
            starts[0].decided_at.as_deref(),
            Some("2026-01-02T09:00:01.000Z")
        );
        assert_eq!(
            (starts[1].position, starts[1].id.as_str()),
            (5, "start-build")
        );
        assert_eq!(starts[1].status, crate::model::StartStatus::Dropped);
        assert_eq!(
            starts[1].reason_code.as_deref(),
            Some(crate::model::REASON_OVERLAP)
        );
        assert_eq!(starts[1].blocker_run_id.as_deref(), Some("run-plan"));
        assert_eq!(
            starts[1].cause,
            StartCause::RunEnded {
                run_id: "run-plan".to_owned(),
                source: "build-after-plan".to_owned()
            }
        );
        let limit = starts[1].limit.as_ref().expect("its limit");
        assert_eq!((limit.name.as_str(), limit.starts), ("rework", 2));
        assert_eq!(limit.reset_on.as_deref(), Some("pack:plan"));
        let refused = &starts[2];
        assert_eq!(refused.id, "refused:rc2:land-after-gate");
        assert_eq!(refused.status, crate::model::StartStatus::Refused);
        assert_eq!(refused.workflow, "pack:land");
        assert_eq!(refused.reason.as_deref(), Some("The checkout is gone."));
        assert_eq!(
            refused.refusal,
            Some(json!({ "reason": "checkout_refused" }))
        );
        assert_eq!(refused.project_id.as_deref(), Some("p1"));
        assert!(
            reader
                .last_limit_reset("i1", "pack:plan")
                .expect("reads")
                .is_some()
        );
        let receipt = reader
            .receipt("build-after-plan", "rc2")
            .expect("reads")
            .expect("a receipt without a delivery id is its own delivery");
        assert_eq!(receipt.id, "rc2");

        let asks = reader.item_asks("i1").expect("reads");
        assert_eq!(asks.len(), 1);
        assert_eq!(asks[0].options.len(), 2);
        assert!(matches!(
            &asks[0].closed,
            Some(crate::model::AskClosure::Answered { act, .. }) if act.via == "api"
        ));
        assert_eq!(
            reader
                .item_change("i1")
                .expect("reads")
                .expect("a change")
                .change,
            "https://example.test/pull/1"
        );
        assert_eq!(
            reader
                .item_landing("i1")
                .expect("reads")
                .expect("a landing")
                .branch,
            "main"
        );
        assert_eq!(
            reader
                .item_merge("i1")
                .expect("reads")
                .expect("a merge")
                .commit
                .as_deref(),
            Some("ccc")
        );
        let links = reader.item_links("i1").expect("reads");
        assert_eq!(links.len(), 1);
        assert_eq!(
            (links[0].from.key.as_str(), links[0].to.key.as_str()),
            ("issue-2", "issue-1")
        );
        // The end saw the run with the claim it still has, so it holds.
        let end = reader
            .holding_item_end("i1")
            .expect("reads")
            .expect("the end holds");
        assert_eq!(end.id, "end1");
        let session = reader
            .node_session("i1", "pack:plan", "plan")
            .expect("reads")
            .expect("the session");
        assert_eq!(session.session_id, "s1");
        let holds = reader.active_holds().expect("reads");
        assert_eq!(holds.len(), 1);
        assert_eq!(holds[0].by, "operator");
    }

    #[test]
    fn an_import_needs_an_empty_store_and_an_archived_database() {
        let temp = TempStore::new();
        let store = temp.store();
        let fixture = foundry_fixture(&temp.dir);
        import_archive(store, &fixture).expect("imports");
        let again = import_archive(store, &fixture);
        assert!(matches!(again, Err(StoreError::Import(_))), "{again:?}");

        let other = TempStore::new();
        let missing = import_archive(other.store(), other.dir.join("nothing.db"));
        assert!(matches!(missing, Err(StoreError::Import(_))), "{missing:?}");
        let not_foundry = import_archive(other.store(), other.store().path());
        assert!(
            matches!(not_foundry, Err(StoreError::Import(_))),
            "{not_foundry:?}"
        );
        // A refused import leaves the store empty.
        assert!(
            other
                .store()
                .reader()
                .expect("opens")
                .projects()
                .expect("reads")
                .is_empty()
        );
    }

    #[test]
    fn a_project_key_is_the_storage_path_below_the_workspaces_folder() {
        assert_eq!(
            project_key("Widgets", "/data/workspaces/acme/widgets/source"),
            "acme/widgets"
        );
        assert_eq!(
            project_key("acme/widgets", "/srv/checkouts/widgets"),
            "acme/widgets"
        );
    }

    #[test]
    fn a_start_cause_is_read_from_the_source_actor() {
        let ended = json!({ "source": "foundry-run-ended", "id": "r1", "display": "ok" });
        assert_eq!(
            start_cause("rc", "arrow", Some(&ended)),
            StartCause::RunEnded {
                run_id: "r1".to_owned(),
                source: "arrow".to_owned()
            }
        );
        let settled = json!({ "source": "foundry-asks-settled", "id": "r2" });
        assert_eq!(
            start_cause("rc", "arrow", Some(&settled)),
            StartCause::AsksSettled {
                run_id: "r2".to_owned()
            }
        );
        let fired = json!({ "source": "foundry-run", "id": "r3", "display": "node" });
        assert_eq!(
            start_cause("rc", "arrow", Some(&fired)),
            StartCause::RunFired {
                run_id: "r3".to_owned(),
                node: Some("node".to_owned())
            }
        );
        assert_eq!(
            start_cause("rc", "tracker", None),
            StartCause::Event {
                receipt_id: "rc".to_owned(),
                source: "tracker".to_owned()
            }
        );
    }
}
