//! The typed rows the store reads and the inputs its transitions take.
//!
//! Workflow, binding and outcome names are plain strings here: the store depends on no
//! other crate of the engine and never interprets them.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::error::{Result, StoreError};

/// A repository the installation works on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Project {
    /// What the API calls `codebaseId`.
    pub id: String,
    /// `owner/repo`: the key the project's items are filed under.
    pub key: String,
    /// The name shown to the operator.
    pub name: String,
    /// The repository's clone URL, when known.
    pub repository_url: Option<String>,
    /// The checkout the project's runs start from.
    pub default_cwd: String,
    /// The branch changes land on by default, when recorded.
    pub default_branch: Option<String>,
    /// When the project was registered.
    pub created_at: String,
    /// When its row last changed.
    pub updated_at: String,
}

/// A project to register, or to update when its key is already known.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NewProject {
    /// The id to give it; a UUID is drawn when absent.
    pub id: Option<String>,
    /// `owner/repo`.
    pub key: String,
    /// The name shown to the operator.
    pub name: String,
    /// The repository's clone URL.
    pub repository_url: Option<String>,
    /// The checkout the project's runs start from.
    pub default_cwd: String,
    /// The branch changes land on by default.
    pub default_branch: Option<String>,
}

/// The ticket runs are about.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Item {
    /// The item's id.
    pub id: String,
    /// The key of the project it belongs to.
    pub project_key: String,
    /// Its key in the project, such as `issue-42`.
    pub key: String,
    /// Its title, when one was recorded.
    pub title: Option<String>,
}

impl Item {
    /// The item as the original reads show it: `{ id, projectKey, key, title }`.
    pub fn to_json(&self) -> Value {
        json!({
            "id": self.id,
            "projectKey": self.project_key,
            "key": self.key,
            "title": self.title,
        })
    }
}

/// Where a run is in its life. The names are the original, which the API serves as they are.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunStatus {
    /// Created, not executing yet.
    Pending,
    /// Executing.
    Running,
    /// Waiting for something outside the run (the usage limit).
    Paused,
    /// Ended normally, with or without an outcome.
    Completed,
    /// Ended on an error.
    Failed,
    /// Stopped before it ended by itself.
    Cancelled,
}

impl RunStatus {
    /// The status as stored and served.
    pub fn as_str(self) -> &'static str {
        match self {
            RunStatus::Pending => "pending",
            RunStatus::Running => "running",
            RunStatus::Paused => "paused",
            RunStatus::Completed => "completed",
            RunStatus::Failed => "failed",
            RunStatus::Cancelled => "cancelled",
        }
    }

    /// The status a stored name stands for.
    pub fn parse(text: &str) -> Result<RunStatus> {
        Ok(match text {
            "pending" => RunStatus::Pending,
            "running" => RunStatus::Running,
            "paused" => RunStatus::Paused,
            "completed" => RunStatus::Completed,
            "failed" => RunStatus::Failed,
            "cancelled" => RunStatus::Cancelled,
            other => return Err(StoreError::invalid(format!("unknown run status '{other}'"))),
        })
    }

    /// Whether the run has ended.
    pub fn is_terminal(self) -> bool {
        matches!(
            self,
            RunStatus::Completed | RunStatus::Failed | RunStatus::Cancelled
        )
    }

    /// Whether the run has not ended: pending, running or paused.
    pub fn is_live(self) -> bool {
        !self.is_terminal()
    }
}

/// The totals a run or an attempt spent. `None` is unknown, never zero.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Usage {
    /// Cost in US dollars.
    pub cost_usd: Option<f64>,
    /// Input tokens.
    pub tokens_in: Option<i64>,
    /// Output tokens.
    pub tokens_out: Option<i64>,
    /// Tokens read from the prompt cache.
    pub cache_read_tokens: Option<i64>,
    /// Tokens written to the prompt cache.
    pub cache_write_tokens: Option<i64>,
}

/// One execution of a workflow.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Run {
    /// Insertion order; breaks ties among runs that started in the same instant.
    pub seq: i64,
    /// The run's id. A run a start made carries the start's id.
    pub id: String,
    /// The project it runs in.
    pub project_id: Option<String>,
    /// The item it is about; a sub-run carries none.
    pub item_id: Option<String>,
    /// The run that spawned it, for a sub-run.
    pub parent_run_id: Option<String>,
    /// The name the workflow started under.
    pub workflow: String,
    /// The key of the pack the workflow came from.
    pub pack: Option<String>,
    /// The workflow's own name inside its pack.
    pub pack_workflow: Option<String>,
    /// Where the run is in its life.
    pub status: RunStatus,
    /// The outcome it completed with, as its `returns` node named it.
    pub outcome: Option<String>,
    /// The run watches its item without moving it: it is no step of the item.
    pub observer: bool,
    /// The inputs it was started with, by name.
    pub inputs: Value,
    /// Its terminal record once it ended: the returned value, each node's state, where its
    /// result holds.
    pub result: Option<Value>,
    /// The error it failed with.
    pub error: Option<String>,
    /// Set when the run's end stopped its item: `{ summary, limit?, refused? }`.
    pub stop: Option<Value>,
    /// What a paused run waits for: `{ kind, node, since, resumeAt, provider? }`.
    pub wait: Option<Value>,
    /// The state of its checkout when it started.
    pub checkout: Option<Value>,
    /// The working tree it runs in.
    pub working_path: Option<String>,
    /// The branch of that working tree: the item's branch, carried from stage to stage.
    pub branch: Option<String>,
    /// The branch its work was cut from.
    pub base_branch: Option<String>,
    /// What it spent.
    pub usage: Usage,
    /// How large its change is: `{ base, commit, files, added, removed }`.
    pub change_size: Option<Value>,
    /// The journal position of its latest execution claim (its start or its last resume);
    /// `None` while nothing ever executed it.
    pub claim_seq: Option<i64>,
    /// Set when the process that executed it was found gone.
    pub lost_at: Option<String>,
    /// When it was created.
    pub started_at: String,
    /// When it ended.
    pub completed_at: Option<String>,
    /// When it last did something.
    pub last_activity_at: Option<String>,
}

impl Run {
    /// Whether the run is a step of its item, as opposed to one that only observes it.
    pub fn is_step(&self) -> bool {
        !self.observer
    }
}

/// A run to create.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct NewRun {
    /// The id to give it: the start's id for a run a start made; a UUID when absent.
    pub id: Option<String>,
    /// The project it runs in.
    pub project_id: Option<String>,
    /// The item it is about.
    pub item_id: Option<String>,
    /// The run that spawns it, for a sub-run.
    pub parent_run_id: Option<String>,
    /// The name the workflow starts under.
    pub workflow: String,
    /// The key of the pack the workflow came from.
    pub pack: Option<String>,
    /// The workflow's own name inside its pack.
    pub pack_workflow: Option<String>,
    /// The run only observes its item.
    pub observer: bool,
    /// The inputs it starts with, by name; an object.
    pub inputs: Value,
    /// The state of its checkout.
    pub checkout: Option<Value>,
    /// The working tree it runs in.
    pub working_path: Option<String>,
    /// The branch of that working tree.
    pub branch: Option<String>,
    /// The branch its work was cut from.
    pub base_branch: Option<String>,
    /// When it was created; now when absent.
    pub started_at: Option<String>,
}

/// How a run ended.
#[derive(Debug, Clone, PartialEq)]
pub struct RunEnd {
    /// `Completed`, `Failed` or `Cancelled`.
    pub status: RunStatus,
    /// The outcome a completed run declared.
    pub outcome: Option<String>,
    /// Its terminal record.
    pub result: Option<Value>,
    /// The error a failed run ended on.
    pub error: Option<String>,
    /// Set when its end stopped its item.
    pub stop: Option<Value>,
    /// What it spent in all.
    pub usage: Usage,
    /// How large its change is.
    pub change_size: Option<Value>,
    /// Extra facts for the journal event (`duration_ms` and the like).
    pub data: Value,
    /// When it ended; now when absent.
    pub at: Option<String>,
}

impl RunEnd {
    /// An end with this status and nothing else recorded.
    pub fn new(status: RunStatus) -> RunEnd {
        RunEnd {
            status,
            outcome: None,
            result: None,
            error: None,
            stop: None,
            usage: Usage::default(),
            change_size: None,
            data: Value::Null,
            at: None,
        }
    }
}

/// Whether a start waits when its slot is taken, or is dropped.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Overlap {
    /// Wait for the slot.
    Queue,
    /// Drop the start.
    Skip,
}

impl Overlap {
    /// The policy as stored.
    pub fn as_str(self) -> &'static str {
        match self {
            Overlap::Queue => "queue",
            Overlap::Skip => "skip",
        }
    }

    pub(crate) fn parse(text: &str) -> Result<Overlap> {
        match text {
            "queue" => Ok(Overlap::Queue),
            "skip" => Ok(Overlap::Skip),
            other => Err(StoreError::invalid(format!("unknown overlap '{other}'"))),
        }
    }
}

/// Where a start stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StartStatus {
    /// Waits for its slot or for the cap on runs.
    Queued,
    /// Waits for a hold to lift.
    Held,
    /// Its run exists.
    Started,
    /// Left without running: its slot was taken (`overlap: skip`), it was withdrawn, or it
    /// was stale when its hold lifted.
    Dropped,
    /// Refused: its limit was reached, or its checkout could not be handed over.
    Refused,
}

impl StartStatus {
    /// The status as stored.
    pub fn as_str(self) -> &'static str {
        match self {
            StartStatus::Queued => "queued",
            StartStatus::Held => "held",
            StartStatus::Started => "started",
            StartStatus::Dropped => "dropped",
            StartStatus::Refused => "refused",
        }
    }

    pub(crate) fn parse(text: &str) -> Result<StartStatus> {
        Ok(match text {
            "queued" => StartStatus::Queued,
            "held" => StartStatus::Held,
            "started" => StartStatus::Started,
            "dropped" => StartStatus::Dropped,
            "refused" => StartStatus::Refused,
            other => {
                return Err(StoreError::invalid(format!(
                    "unknown start status '{other}'"
                )));
            }
        })
    }

    /// Whether the start still waits to run.
    pub fn is_waiting(self) -> bool {
        matches!(self, StartStatus::Queued | StartStatus::Held)
    }
}

/// The reason code of a start dropped because its slot was taken (`overlap: skip`). Only
/// these are listed as `skipped` in the item read.
pub const REASON_OVERLAP: &str = "overlap";
/// The reason code of a queued start that only the cap on runs holds back.
pub const REASON_RUN_CAP: &str = "run_cap";
/// The reason code of a start refused because its limit was reached.
pub const REASON_LIMIT: &str = "limit";

/// What made a start happen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StartCause {
    /// A run ended and a `run_ended` binding fired. `source` names that arrow.
    RunEnded {
        /// The run that ended.
        run_id: String,
        /// The id of the binding's arrow, as the pack graph names it.
        source: String,
    },
    /// The asks a run left were settled by the operator.
    AsksSettled {
        /// The run that left the asks.
        run_id: String,
    },
    /// A node of a run fired the binding.
    RunFired {
        /// The run that fired.
        run_id: String,
        /// The node that fired, when known.
        node: Option<String>,
    },
    /// An outside event, recorded as a receipt.
    Event {
        /// The receipt of the event.
        receipt_id: String,
        /// The source that delivered it.
        source: String,
    },
    /// By hand.
    Manual,
}

impl StartCause {
    /// The cause's kind as the store classes it: `binding`, `event`, `answer` or `manual`.
    pub fn kind(&self) -> &'static str {
        match self {
            StartCause::RunEnded { .. } | StartCause::RunFired { .. } => "binding",
            StartCause::AsksSettled { .. } => "answer",
            StartCause::Event { .. } => "event",
            StartCause::Manual => "manual",
        }
    }

    /// The cause as the item read shows it on a run; `None` for a start by hand.
    ///
    /// Follows `startCause` in the workflow contract.
    pub fn to_json(&self) -> Option<Value> {
        Some(match self {
            StartCause::RunEnded { run_id, source } => {
                json!({ "kind": "run_ended", "runId": run_id, "sourceInstanceId": source })
            }
            StartCause::AsksSettled { run_id } => {
                json!({ "kind": "asks_settled", "runId": run_id })
            }
            StartCause::RunFired { run_id, node } => {
                json!({ "kind": "run_fired", "runId": run_id, "node": node })
            }
            StartCause::Event { receipt_id, source } => {
                json!({ "kind": "receipt", "receiptId": receipt_id, "sourceInstanceId": source })
            }
            StartCause::Manual => return None,
        })
    }

    /// The run that caused the start, when a run did.
    pub fn run_id(&self) -> Option<&str> {
        match self {
            StartCause::RunEnded { run_id, .. }
            | StartCause::AsksSettled { run_id }
            | StartCause::RunFired { run_id, .. } => Some(run_id),
            StartCause::Event { .. } | StartCause::Manual => None,
        }
    }

    /// The cause a stored JSON object stands for; `Manual` for none.
    pub(crate) fn from_json(value: Option<&Value>) -> StartCause {
        let Some(value) = value else {
            return StartCause::Manual;
        };
        let text = |key: &str| value.get(key).and_then(Value::as_str).map(str::to_owned);
        match value.get("kind").and_then(Value::as_str) {
            Some("run_ended") => StartCause::RunEnded {
                run_id: text("runId").unwrap_or_default(),
                source: text("sourceInstanceId").unwrap_or_default(),
            },
            Some("asks_settled") => StartCause::AsksSettled {
                run_id: text("runId").unwrap_or_default(),
            },
            Some("run_fired") => StartCause::RunFired {
                run_id: text("runId").unwrap_or_default(),
                node: text("node"),
            },
            Some("receipt") => StartCause::Event {
                receipt_id: text("receiptId").unwrap_or_default(),
                source: text("sourceInstanceId").unwrap_or_default(),
            },
            _ => StartCause::Manual,
        }
    }
}

/// A binding's limit on its starts per item.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StartLimit {
    /// The limit's name; starts that share it are counted together.
    pub name: String,
    /// How many starts it allows per item between two resets.
    pub starts: i64,
    /// The workflow whose completion on the item resets the count.
    pub reset_on: Option<String>,
}

/// A start to record.
#[derive(Debug, Clone, PartialEq)]
pub struct NewStart {
    /// The id to give it, which its run will carry; a UUID when absent.
    pub id: Option<String>,
    /// The project it is for.
    pub project_id: Option<String>,
    /// The item it is for.
    pub item_id: Option<String>,
    /// The workflow it starts.
    pub workflow: String,
    /// The binding that fired; `None` for a start by hand.
    pub binding: Option<String>,
    /// The receipt of the outside event behind it, when there is one.
    pub receipt_id: Option<String>,
    /// What made it happen.
    pub cause: StartCause,
    /// Where it stands as it is recorded.
    pub status: StartStatus,
    /// A machine-readable reason for its status (see the `REASON_*` constants).
    pub reason_code: Option<String>,
    /// The reason in a sentence, shown to the operator.
    pub reason: Option<String>,
    /// For a refused start, the refusal as the attention list shows it:
    /// `{ reason, limit?, fileSetting? }`.
    pub refusal: Option<Value>,
    /// The inputs its run will start with; an object.
    pub inputs: Value,
    /// The slot it takes.
    pub resource: Option<String>,
    /// What happens when the slot is taken.
    pub overlap: Option<Overlap>,
    /// The limit it counts under.
    pub limit: Option<StartLimit>,
    /// The name of the limit it raises by one once it runs.
    pub grants_limit: Option<String>,
    /// The run it starts only observes the item.
    pub observer: bool,
    /// The run it waits behind or was dropped for.
    pub blocker_run_id: Option<String>,
    /// The checkout handed to it.
    pub checkout: Option<Value>,
    /// When it was recorded; now when absent.
    pub created_at: Option<String>,
}

impl NewStart {
    /// A start of `workflow` with this cause and status, and nothing else set.
    pub fn new(workflow: impl Into<String>, cause: StartCause, status: StartStatus) -> NewStart {
        NewStart {
            id: None,
            project_id: None,
            item_id: None,
            workflow: workflow.into(),
            binding: None,
            receipt_id: None,
            cause,
            status,
            reason_code: None,
            reason: None,
            refusal: None,
            inputs: json!({}),
            resource: None,
            overlap: None,
            limit: None,
            grants_limit: None,
            observer: false,
            blocker_run_id: None,
            checkout: None,
            created_at: None,
        }
    }
}

/// A recorded start.
#[derive(Debug, Clone, PartialEq)]
pub struct Start {
    /// Its place in the queue, which is also the order limits count in.
    pub position: i64,
    /// Its id; its run carries the same id once it runs.
    pub id: String,
    /// The project it is for.
    pub project_id: Option<String>,
    /// The item it is for.
    pub item_id: Option<String>,
    /// The workflow it starts.
    pub workflow: String,
    /// The binding that fired.
    pub binding: Option<String>,
    /// The receipt of the outside event behind it.
    pub receipt_id: Option<String>,
    /// What made it happen.
    pub cause: StartCause,
    /// Where it stands.
    pub status: StartStatus,
    /// A machine-readable reason for its status.
    pub reason_code: Option<String>,
    /// The reason in a sentence.
    pub reason: Option<String>,
    /// For a refused start, the refusal as the attention list shows it.
    pub refusal: Option<Value>,
    /// The inputs its run starts with.
    pub inputs: Value,
    /// The slot it takes.
    pub resource: Option<String>,
    /// What happens when the slot is taken.
    pub overlap: Option<Overlap>,
    /// The limit it counts under.
    pub limit: Option<StartLimit>,
    /// The name of the limit it raises.
    pub grants_limit: Option<String>,
    /// The run it starts only observes the item.
    pub observer: bool,
    /// The run it waits behind or was dropped for.
    pub blocker_run_id: Option<String>,
    /// The checkout handed to it.
    pub checkout: Option<Value>,
    /// When it was recorded.
    pub created_at: String,
    /// Since when a hold keeps it waiting; `None` when none ever did.
    pub held_at: Option<String>,
    /// When it left the queue: started, dropped or refused.
    pub decided_at: Option<String>,
}

/// Where a start limit stands on an item.
///
/// Follows `StartLimitStanding` in the workflow contract.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LimitStanding {
    /// The limit's name.
    pub name: String,
    /// How many starts it allows between two resets.
    pub starts: i64,
    /// The workflow whose completion resets it.
    pub reset_on: Option<String>,
    /// When it last reset on the item.
    pub since: Option<String>,
    /// How many extra starts were granted since the reset.
    pub granted: i64,
    /// How many starts counted since the reset.
    pub used: i64,
    /// How many more starts admission allows now.
    pub left: i64,
}

/// A binding that counts its starts under a limit, as the pack declares it. The item read
/// lists these under each limit; the caller supplies them because the store does not read
/// the pack.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LimitBinding {
    /// The name of the limit the binding counts under.
    pub limit: String,
    /// The binding's id.
    pub binding_id: String,
    /// The workflow the binding starts.
    pub workflow: String,
    /// For a `run_ended` binding, the workflow and outcome that fire it.
    pub run_ended: Option<RunEndedTrigger>,
}

/// The run end that fires a `run_ended` binding.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunEndedTrigger {
    /// The workflow whose end fires the binding.
    pub workflow_name: String,
    /// The outcome it must end with.
    pub outcome: String,
}

/// Who acted, as far as the engine knows.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Actor {
    /// A name the actor gave for itself; nothing checks it.
    Declared(String),
    /// A user the surface resolved.
    User(String),
}

impl Actor {
    /// The actor as the original reads show it: `{ declared }` or `{ userId }`.
    pub fn to_json(&self) -> Value {
        match self {
            Actor::Declared(name) => json!({ "declared": name }),
            Actor::User(id) => json!({ "userId": id }),
        }
    }

    pub(crate) fn from_columns(declared: Option<String>, user: Option<String>) -> Option<Actor> {
        match (declared, user) {
            (Some(name), _) => Some(Actor::Declared(name)),
            (None, Some(id)) => Some(Actor::User(id)),
            (None, None) => None,
        }
    }

    pub(crate) fn declared(actor: Option<&Actor>) -> Option<&str> {
        match actor {
            Some(Actor::Declared(name)) => Some(name),
            _ => None,
        }
    }

    pub(crate) fn user(actor: Option<&Actor>) -> Option<&str> {
        match actor {
            Some(Actor::User(id)) => Some(id),
            _ => None,
        }
    }
}

/// The run and node an act was made from, as the run's environment reported it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FromRun {
    /// The run.
    pub run_id: String,
    /// The node's path in it.
    pub node_path: String,
}

impl FromRun {
    /// The origin as the original reads show it: `{ runId, nodePath }`.
    pub fn to_json(&self) -> Value {
        json!({ "runId": self.run_id, "nodePath": self.node_path })
    }

    pub(crate) fn from_columns(run: Option<String>, node: Option<String>) -> Option<FromRun> {
        run.map(|run_id| FromRun {
            run_id,
            node_path: node.unwrap_or_default(),
        })
    }
}

/// An act on an item: who did it, through which surface, when.
///
/// Follows `itemActFields` in the workflow contract.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Act {
    /// When; now when absent on a write.
    pub at: Option<String>,
    /// The surface: `cli`, `api`, `engine`, `forge` and the like.
    pub via: String,
    /// Who acted.
    pub by: Option<Actor>,
    /// The run and node it was made from.
    pub from_run: Option<FromRun>,
}

impl Act {
    /// An act through `via` with nobody and no run named.
    pub fn via(via: impl Into<String>) -> Act {
        Act {
            at: None,
            via: via.into(),
            by: None,
            from_run: None,
        }
    }

    /// The same act, by this declared name.
    pub fn by_declared(mut self, name: impl Into<String>) -> Act {
        self.by = Some(Actor::Declared(name.into()));
        self
    }

    /// The same act, made from this run and node.
    pub fn from_run(mut self, run_id: impl Into<String>, node_path: impl Into<String>) -> Act {
        self.from_run = Some(FromRun {
            run_id: run_id.into(),
            node_path: node_path.into(),
        });
        self
    }

    /// The act's fields as the original reads show them: `at`, `via`, `by`, `fromRun`.
    pub(crate) fn fields_json(&self) -> serde_json::Map<String, Value> {
        let mut fields = serde_json::Map::new();
        fields.insert("at".into(), json!(self.at));
        fields.insert("via".into(), json!(self.via));
        fields.insert(
            "by".into(),
            self.by.as_ref().map_or(Value::Null, Actor::to_json),
        );
        fields.insert(
            "fromRun".into(),
            self.from_run.as_ref().map_or(Value::Null, FromRun::to_json),
        );
        fields
    }
}

/// One choice an ask offers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AskOption {
    /// The id an answer names.
    pub id: String,
    /// A short label, when the workflow declares one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// What choosing it does.
    pub does: String,
    /// What choosing it costs.
    pub cost: String,
}

/// The option an ask's author would take, and why.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Recommendation {
    /// The recommended option's id.
    pub option: String,
    /// Why that option.
    pub why: String,
}

/// An ask as a completed run leaves it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NewAsk {
    /// One sentence that can be answered by picking an option.
    pub question: String,
    /// What is at stake and why it came up.
    pub context: String,
    /// The choices it offers.
    pub options: Vec<AskOption>,
    /// The option its author would take.
    pub recommendation: Option<Recommendation>,
    /// Why its author recommends none; only with no recommendation.
    pub no_recommendation: Option<String>,
    /// Artifacts of the run to read before deciding, as artifact pointers.
    pub artifacts: Vec<Value>,
}

/// How an ask closed.
#[derive(Debug, Clone, PartialEq)]
pub enum AskClosure {
    /// The operator answered it.
    Answered {
        /// The answer: `{ decision, text }`, `{ text }` or `{ decisions, text }`.
        answer: Value,
        /// Who answered, through what, when.
        act: Act,
    },
    /// It was withdrawn.
    Withdrawn {
        /// Who withdrew it, through what, when.
        act: Act,
    },
    /// A newer run of its workflow on the item replaced it.
    Replaced {
        /// When.
        at: String,
        /// The run whose asks replaced it.
        by_run_id: String,
    },
}

/// An ask as the store holds it.
#[derive(Debug, Clone, PartialEq)]
pub struct Ask {
    /// The ask's id; its attention ref is `ask:<id>`.
    pub id: String,
    /// The item it is open on.
    pub item_id: String,
    /// The run that left it; a run's asks are one set.
    pub run_id: String,
    /// The workflow of that run.
    pub workflow: String,
    /// Its place in its set.
    pub position: i64,
    /// What is asked.
    pub question: String,
    /// What is at stake.
    pub context: String,
    /// The choices it offers.
    pub options: Vec<AskOption>,
    /// The option its author would take.
    pub recommendation: Option<Recommendation>,
    /// Why its author recommends none.
    pub no_recommendation: Option<String>,
    /// Artifacts to read before deciding.
    pub artifacts: Vec<Value>,
    /// When it opened.
    pub opened_at: String,
    /// How it closed; `None` while open.
    pub closed: Option<AskClosure>,
}

impl Ask {
    /// The ask's ref in the attention list.
    pub fn attention_ref(&self) -> String {
        format!("ask:{}", self.id)
    }
}

/// How many asks of a settled set were answered and how many withdrawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Settlement {
    /// Asks answered.
    pub answered: i64,
    /// Asks withdrawn.
    pub withdrawn: i64,
}

/// What became of answering or withdrawing an ask.
///
/// Follows `ItemAskCloseResult` in the workflow contract.
#[derive(Debug, Clone, PartialEq)]
pub enum AskClose {
    /// No ask has this id.
    NotFound,
    /// This write closed it. `settled` is set when it closed the last open ask of its set.
    Closed {
        /// The ask, closed.
        ask: Box<Ask>,
        /// The set's settlement, when this close settled it.
        settled: Option<Settlement>,
    },
    /// It was already closed the same way; nothing changed.
    Unchanged(Box<Ask>),
    /// It was already closed another way, which stands.
    Refused(Box<Ask>),
}

/// What a hold covers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum HoldScope {
    /// Every start of the installation.
    Installation,
    /// Every start of one project.
    Project {
        /// The project's id.
        project_id: String,
    },
    /// Every start on one item.
    Item {
        /// The project's id.
        project_id: String,
        /// The item's key in the project.
        item_key: String,
    },
}

impl HoldScope {
    /// The scope's name as stored and served.
    pub fn name(&self) -> &'static str {
        match self {
            HoldScope::Installation => "installation",
            HoldScope::Project { .. } => "project",
            HoldScope::Item { .. } => "item",
        }
    }
}

/// Who a hold belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HoldKind {
    /// Set by an operator; only an operator lifts it.
    Operator,
    /// Set by the engine at the usage limit; the engine lifts it at the reset time.
    Usage,
}

impl HoldKind {
    /// The kind as stored and served.
    pub fn as_str(self) -> &'static str {
        match self {
            HoldKind::Operator => "operator",
            HoldKind::Usage => "usage",
        }
    }

    pub(crate) fn parse(text: &str) -> Result<HoldKind> {
        match text {
            "operator" => Ok(HoldKind::Operator),
            "usage" => Ok(HoldKind::Usage),
            other => Err(StoreError::invalid(format!("unknown hold kind '{other}'"))),
        }
    }
}

/// A hold to set.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewHold {
    /// What it covers.
    pub scope: HoldScope,
    /// Who it belongs to.
    pub kind: HoldKind,
    /// Why it is set.
    pub reason: String,
    /// Who set it.
    pub by: String,
    /// When it is due to lift by itself, for the engine's own hold.
    pub lifts_at: Option<String>,
}

/// A hold: while it is set, the starts it covers wait.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hold {
    /// The hold's id.
    pub id: String,
    /// What it covers.
    pub scope: HoldScope,
    /// Who it belongs to.
    pub kind: HoldKind,
    /// Why it is set.
    pub reason: String,
    /// Who set it.
    pub by: String,
    /// When it was set.
    pub set_at: String,
    /// When it is due to lift by itself.
    pub lifts_at: Option<String>,
    /// When it was lifted; `None` while it is set.
    pub lifted_at: Option<String>,
    /// Who lifted it.
    pub lifted_by: Option<String>,
}

impl Hold {
    /// Whether the hold is still set.
    pub fn is_active(&self) -> bool {
        self.lifted_at.is_none()
    }

    /// The project the hold names, for a project or item hold.
    pub fn project_id(&self) -> Option<&str> {
        match &self.scope {
            HoldScope::Installation => None,
            HoldScope::Project { project_id } | HoldScope::Item { project_id, .. } => {
                Some(project_id)
            }
        }
    }

    /// The item key the hold names, for an item hold.
    pub fn item_key(&self) -> Option<&str> {
        match &self.scope {
            HoldScope::Item { item_key, .. } => Some(item_key),
            _ => None,
        }
    }

    /// The hold as the engine's API serves it:
    /// `{ id, scope, codebaseId, item, kind, reason, by, setAt, liftsAt }`.
    pub fn to_json(&self) -> Value {
        json!({
            "id": self.id,
            "scope": self.scope.name(),
            "codebaseId": self.project_id(),
            "item": self.item_key(),
            "kind": self.kind.as_str(),
            "reason": self.reason,
            "by": self.by,
            "setAt": self.set_at,
            "liftsAt": self.lifts_at,
        })
    }
}

/// A journal event to append.
#[derive(Debug, Clone, PartialEq)]
pub struct NewEvent {
    /// The run it belongs to; `None` for an event of the installation or of an item.
    pub run_id: Option<String>,
    /// The item it is about, when it names one.
    pub item_id: Option<String>,
    /// Its type, such as `node_completed`.
    pub kind: String,
    /// The node it is about.
    pub node: Option<String>,
    /// Its facts; an object.
    pub data: Value,
    /// When it happened; now when absent.
    pub at: Option<String>,
}

impl NewEvent {
    /// An event of this type with no run, item, node or data.
    pub fn new(kind: impl Into<String>) -> NewEvent {
        NewEvent {
            run_id: None,
            item_id: None,
            kind: kind.into(),
            node: None,
            data: json!({}),
            at: None,
        }
    }

    /// The same event, on this run.
    pub fn run(mut self, run_id: impl Into<String>) -> NewEvent {
        self.run_id = Some(run_id.into());
        self
    }

    /// The same event, about this item.
    pub fn item(mut self, item_id: impl Into<String>) -> NewEvent {
        self.item_id = Some(item_id.into());
        self
    }

    /// The same event, about this node.
    pub fn node(mut self, node: impl Into<String>) -> NewEvent {
        self.node = Some(node.into());
        self
    }

    /// The same event, with these facts.
    pub fn data(mut self, data: Value) -> NewEvent {
        self.data = data;
        self
    }
}

/// A journal event.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Event {
    /// Its place in the journal's total order.
    pub seq: i64,
    /// Its id.
    pub id: String,
    /// The run it belongs to.
    pub run_id: Option<String>,
    /// Its place among its run's events, from 1.
    pub run_seq: Option<i64>,
    /// The item it is about.
    pub item_id: Option<String>,
    /// Its type.
    pub kind: String,
    /// The node it is about.
    pub node: Option<String>,
    /// Its facts.
    pub data: Value,
    /// When it happened.
    pub at: String,
}

/// The state of one node invocation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NodeInvocation {
    /// The invocation's id.
    pub id: String,
    /// The run it belongs to.
    pub run_id: String,
    /// The node's path in the run.
    pub node_id: String,
    /// `command`, `script` or `bash`.
    pub kind: Option<String>,
    /// `running`, `completed`, `failed` or `skipped`.
    pub status: String,
    /// The node's text output.
    pub result: Option<String>,
    /// The node's structured output, when it declared an output format.
    pub structured_output: Option<Value>,
    /// Why it was skipped.
    pub skip_reason: Option<String>,
    /// What caused the skip.
    pub skip_cause: Option<Value>,
    /// The error it failed with.
    pub error: Option<String>,
    /// The kind of failure, such as `schema_unmet`.
    pub failure_kind: Option<String>,
    /// When it started.
    pub started_at: String,
    /// When it ended.
    pub completed_at: Option<String>,
    /// How long it took.
    pub duration_ms: Option<i64>,
}

/// One attempt of a node invocation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NodeAttempt {
    /// The attempt's id; its stream file carries it.
    pub id: String,
    /// The invocation it belongs to.
    pub invocation_id: String,
    /// The run it belongs to.
    pub run_id: String,
    /// The node's path in the run.
    pub node_id: String,
    /// Its number among the invocation's attempts, from 1.
    pub number: i64,
    /// `running`, `completed` or `failed`.
    pub status: String,
    /// The attempt's text output.
    pub result: Option<String>,
    /// The attempt's structured output.
    pub structured_output: Option<Value>,
    /// The agent session it ran in.
    pub session_id: Option<String>,
    /// The model that ran it.
    pub model: Option<String>,
    /// What it spent.
    pub usage: Usage,
    /// How many turns the agent took.
    pub num_turns: Option<i64>,
    /// The error it failed with.
    pub error: Option<String>,
    /// The kind of failure.
    pub failure_kind: Option<String>,
    /// When it started.
    pub started_at: String,
    /// When it ended.
    pub completed_at: Option<String>,
    /// How long it took.
    pub duration_ms: Option<i64>,
}

/// How a node attempt ended.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AttemptEnd {
    /// Whether it failed.
    pub failed: bool,
    /// Its text output.
    pub result: Option<String>,
    /// Its structured output.
    pub structured_output: Option<Value>,
    /// The agent session it ran in.
    pub session_id: Option<String>,
    /// The model that ran it.
    pub model: Option<String>,
    /// What it spent.
    pub usage: Usage,
    /// How many turns the agent took.
    pub num_turns: Option<i64>,
    /// The error it failed with.
    pub error: Option<String>,
    /// The kind of failure.
    pub failure_kind: Option<String>,
    /// How long it took.
    pub duration_ms: Option<i64>,
    /// When it ended; now when absent.
    pub at: Option<String>,
}

/// How a node invocation ended.
#[derive(Debug, Clone, PartialEq)]
pub enum NodeEnd {
    /// It completed with this output.
    Completed {
        /// Its text output.
        result: Option<String>,
        /// Its structured output.
        structured_output: Option<Value>,
    },
    /// It failed.
    Failed {
        /// The error.
        error: String,
        /// The kind of failure.
        failure_kind: Option<String>,
    },
    /// It did not run.
    Skipped {
        /// Why: `when_condition`, `trigger_rule` and the like.
        reason: String,
        /// What caused the skip.
        cause: Option<Value>,
    },
}

/// The agent session a node last had on an item.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeSession {
    /// The item.
    pub item_id: String,
    /// The workflow the node belongs to.
    pub workflow: String,
    /// The node.
    pub node_id: String,
    /// The session to continue.
    pub session_id: String,
    /// The model that session ran with.
    pub model: Option<String>,
    /// The run that last used it.
    pub last_run_id: Option<String>,
    /// When it was last written.
    pub updated_at: String,
}

/// A link between two items.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ItemLink {
    /// The link's id.
    pub id: String,
    /// `depends_on`, `part_of` or `duplicate_of`.
    pub kind: String,
    /// The item the link starts from: the one that depends, is a part, or is a duplicate.
    pub from: Item,
    /// The item it points at.
    pub to: Item,
    /// Who made it, through what, when.
    pub act: Act,
    /// Who ended it; `None` while it is active.
    pub ended: Option<Act>,
}

/// An end of an item.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ItemEnd {
    /// The end's id.
    pub id: String,
    /// The item it ends.
    pub item_id: String,
    /// Why.
    pub reason: String,
    /// Who ended it, through what, when. `via` is `engine` for a finishing outcome.
    pub act: Act,
}

impl ItemEnd {
    /// The end as the original reads show it:
    /// `{ kind: "ended", id, reason, at, via, by, fromRun }`.
    pub fn to_json(&self) -> Value {
        let mut end = self.act.fields_json();
        end.insert("kind".into(), json!("ended"));
        end.insert("id".into(), json!(self.id));
        end.insert("reason".into(), json!(self.reason));
        Value::Object(end)
    }
}

/// That an item's change merged.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ItemMerge {
    /// The change that merged, as its reporter names it (a pull request URL).
    pub change: String,
    /// The merge commit, when known.
    pub commit: Option<String>,
    /// When it merged.
    pub merged_at: String,
    /// When the merge was recorded.
    pub recorded_at: String,
    /// The surface that reported it.
    pub via: String,
    /// The run and node that reported it.
    pub from_run: Option<FromRun>,
}

impl ItemMerge {
    /// The merge as the original reads show it:
    /// `{ change, commit, at, recordedAt, via, fromRun }`.
    pub fn to_json(&self) -> Value {
        json!({
            "change": self.change,
            "commit": self.commit,
            "at": self.merged_at,
            "recordedAt": self.recorded_at,
            "via": self.via,
            "fromRun": self.from_run.as_ref().map(FromRun::to_json),
        })
    }
}

/// An outside event the engine received.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Receipt {
    /// The receipt's id.
    pub id: String,
    /// The source that delivered the event.
    pub source: String,
    /// The delivery's id at its source; a source delivers each id once.
    pub delivery_id: String,
    /// When the engine received it.
    pub received_at: String,
    /// When it happened at its source.
    pub occurred_at: Option<String>,
    /// What became of it: `matched`, `unmatched`, `unsupported` or `malformed`.
    pub outcome: String,
    /// Why, for an event that started nothing.
    pub reason: Option<String>,
    /// The item it names.
    pub item_key: Option<String>,
}

/// An outside event to record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewReceipt {
    /// The id to give it; a UUID when absent.
    pub id: Option<String>,
    /// The source that delivered the event.
    pub source: String,
    /// The delivery's id at its source.
    pub delivery_id: String,
    /// When it happened at its source.
    pub occurred_at: Option<String>,
    /// What became of it.
    pub outcome: String,
    /// Why, for an event that started nothing.
    pub reason: Option<String>,
    /// The item it names.
    pub item_key: Option<String>,
}

/// The latest use of a project identity.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IdentityUse {
    /// The project the identity belongs to.
    pub project_id: String,
    /// The identity's name.
    pub name: String,
    /// The run that received it.
    pub run_id: String,
    /// The node that received it.
    pub node: String,
    /// When.
    pub used_at: String,
}
