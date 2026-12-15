use rusqlite::{Connection, params};

use crate::clock;
use crate::error::{Result, StoreError};

/// Every migration, oldest first: its version and its SQL.
const MIGRATIONS: &[(i64, &str)] = &[(1, V1), (2, V2)];

/// The newest schema version this build writes.
pub const SCHEMA_VERSION: i64 = 2;

const V2: &str = "
CREATE TABLE sync_marks (
  key TEXT PRIMARY KEY,
  at TEXT NOT NULL
) STRICT;
";

const V1: &str = r#"
-- A repository the installation works on. `id` is what the API calls codebaseId; `key`
-- (`owner/repo`) is what items are keyed on.
CREATE TABLE projects (
  id TEXT PRIMARY KEY,
  key TEXT NOT NULL UNIQUE,
  name TEXT NOT NULL,
  repository_url TEXT,
  default_cwd TEXT NOT NULL,
  default_branch TEXT,
  created_at TEXT NOT NULL,
  updated_at TEXT NOT NULL
) STRICT;

-- The ticket runs are about. Its state is derived on every read; nothing stores it.
CREATE TABLE items (
  id TEXT PRIMARY KEY,
  project_key TEXT NOT NULL,
  key TEXT NOT NULL,
  title TEXT,
  created_at TEXT NOT NULL,
  UNIQUE (project_key, key)
) STRICT;

-- One execution of a workflow. `seq` is insertion order: it breaks ties among runs that
-- started in the same instant and is what an item's end compares against.
CREATE TABLE runs (
  seq INTEGER PRIMARY KEY AUTOINCREMENT,
  id TEXT NOT NULL UNIQUE,
  project_id TEXT,
  item_id TEXT REFERENCES items(id),
  parent_run_id TEXT,
  workflow TEXT NOT NULL,
  pack TEXT,
  pack_workflow TEXT,
  status TEXT NOT NULL
    CHECK (status IN ('pending', 'running', 'paused', 'completed', 'failed', 'cancelled')),
  outcome TEXT,
  observer INTEGER NOT NULL DEFAULT 0 CHECK (observer IN (0, 1)),
  inputs TEXT NOT NULL DEFAULT '{}',
  result TEXT,
  error TEXT,
  stop TEXT,
  wait TEXT,
  checkout TEXT,
  working_path TEXT,
  branch TEXT,
  base_branch TEXT,
  cost_usd REAL,
  tokens_in INTEGER,
  tokens_out INTEGER,
  cache_read_tokens INTEGER,
  cache_write_tokens INTEGER,
  change_size TEXT,
  -- The journal position of the run's latest execution claim (its start, then each resume);
  -- NULL while nothing ever executed it.
  claim_seq INTEGER,
  lost_at TEXT,
  started_at TEXT NOT NULL,
  completed_at TEXT,
  last_activity_at TEXT
) STRICT;
CREATE INDEX runs_item ON runs (item_id, started_at, seq);
CREATE INDEX runs_parent ON runs (parent_run_id);
CREATE INDEX runs_status ON runs (status);

-- One invocation of a node in a run, and its attempts.
CREATE TABLE node_invocations (
  seq INTEGER PRIMARY KEY AUTOINCREMENT,
  id TEXT NOT NULL UNIQUE,
  run_id TEXT NOT NULL,
  node_id TEXT NOT NULL,
  kind TEXT,
  status TEXT NOT NULL CHECK (status IN ('running', 'completed', 'failed', 'skipped')),
  result TEXT,
  structured_output TEXT,
  skip_reason TEXT,
  skip_cause TEXT,
  error TEXT,
  failure_kind TEXT,
  started_at TEXT NOT NULL,
  completed_at TEXT,
  duration_ms INTEGER
) STRICT;
CREATE INDEX node_invocations_run ON node_invocations (run_id, seq);

CREATE TABLE node_attempts (
  seq INTEGER PRIMARY KEY AUTOINCREMENT,
  id TEXT NOT NULL UNIQUE,
  invocation_id TEXT NOT NULL,
  run_id TEXT NOT NULL,
  node_id TEXT NOT NULL,
  number INTEGER NOT NULL,
  status TEXT NOT NULL CHECK (status IN ('running', 'completed', 'failed')),
  result TEXT,
  structured_output TEXT,
  session_id TEXT,
  model TEXT,
  cost_usd REAL,
  tokens_in INTEGER,
  tokens_out INTEGER,
  cache_read_tokens INTEGER,
  cache_write_tokens INTEGER,
  num_turns INTEGER,
  error TEXT,
  failure_kind TEXT,
  started_at TEXT NOT NULL,
  completed_at TEXT,
  duration_ms INTEGER
) STRICT;
CREATE INDEX node_attempts_invocation ON node_attempts (invocation_id, seq);
CREATE INDEX node_attempts_run ON node_attempts (run_id, seq);

-- The agent session a node last had on an item, for `context: same`.
CREATE TABLE node_sessions (
  item_id TEXT NOT NULL,
  workflow TEXT NOT NULL,
  node_id TEXT NOT NULL,
  session_id TEXT NOT NULL,
  model TEXT,
  last_run_id TEXT,
  created_at TEXT NOT NULL,
  updated_at TEXT NOT NULL,
  PRIMARY KEY (item_id, workflow, node_id)
) STRICT;

-- Where the raw stream lines of a node attempt are kept: one JSONL file per attempt, in the
-- folder next to the database. `seq` orders a run's nodes and a node's attempts by first
-- appearance.
CREATE TABLE streams (
  seq INTEGER PRIMARY KEY AUTOINCREMENT,
  run_id TEXT NOT NULL,
  node_id TEXT NOT NULL,
  attempt_id TEXT NOT NULL,
  path TEXT NOT NULL UNIQUE,
  lines INTEGER NOT NULL DEFAULT 0,
  bytes INTEGER NOT NULL DEFAULT 0,
  created_at TEXT NOT NULL,
  UNIQUE (run_id, attempt_id)
) STRICT;

-- A decision a completed run left for the operator, and how it closed.
CREATE TABLE asks (
  seq INTEGER PRIMARY KEY AUTOINCREMENT,
  id TEXT NOT NULL UNIQUE,
  item_id TEXT NOT NULL REFERENCES items(id),
  run_id TEXT NOT NULL,
  workflow TEXT NOT NULL,
  position INTEGER NOT NULL,
  question TEXT NOT NULL,
  context TEXT NOT NULL,
  options TEXT NOT NULL,
  recommendation TEXT,
  no_recommendation TEXT,
  artifacts TEXT NOT NULL DEFAULT '[]',
  opened_at TEXT NOT NULL,
  closed_as TEXT CHECK (closed_as IN ('answered', 'withdrawn', 'replaced')),
  answer TEXT,
  closed_at TEXT,
  closed_via TEXT,
  closed_by_declared TEXT,
  closed_by_user TEXT,
  closed_from_run TEXT,
  closed_from_node TEXT,
  replaced_by_run TEXT,
  UNIQUE (run_id, position)
) STRICT;
CREATE INDEX asks_item ON asks (item_id, opened_at);

-- An outside event the engine received, kept so a delivery is handled once.
CREATE TABLE receipts (
  id TEXT PRIMARY KEY,
  source TEXT NOT NULL,
  delivery_id TEXT NOT NULL,
  received_at TEXT NOT NULL,
  occurred_at TEXT,
  outcome TEXT NOT NULL,
  reason TEXT,
  item_key TEXT,
  UNIQUE (source, delivery_id)
) STRICT;

-- A binding that fired, or a start by hand. `position` is the queue order and the order
-- limits count in. When the start runs, its run takes its id.
CREATE TABLE starts (
  position INTEGER PRIMARY KEY AUTOINCREMENT,
  id TEXT NOT NULL UNIQUE,
  project_id TEXT,
  item_id TEXT REFERENCES items(id),
  workflow TEXT NOT NULL,
  binding TEXT,
  receipt_id TEXT,
  cause_kind TEXT NOT NULL CHECK (cause_kind IN ('binding', 'event', 'answer', 'manual')),
  cause TEXT,
  status TEXT NOT NULL CHECK (status IN ('queued', 'held', 'started', 'dropped', 'refused')),
  reason_code TEXT,
  reason TEXT,
  refusal TEXT,
  inputs TEXT NOT NULL DEFAULT '{}',
  resource TEXT,
  overlap TEXT CHECK (overlap IN ('queue', 'skip')),
  limit_name TEXT,
  limit_starts INTEGER,
  limit_reset_on TEXT,
  grants_limit TEXT,
  observer INTEGER NOT NULL DEFAULT 0 CHECK (observer IN (0, 1)),
  blocker_run_id TEXT,
  checkout TEXT,
  created_at TEXT NOT NULL,
  held_at TEXT,
  decided_at TEXT
) STRICT;
CREATE INDEX starts_item ON starts (item_id, position);
CREATE INDEX starts_status ON starts (status, position);

-- Where a start limit last reset on an item: its `reset_on` workflow completed there.
CREATE TABLE limit_resets (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  item_id TEXT NOT NULL,
  workflow TEXT NOT NULL,
  reset_at TEXT NOT NULL,
  after_position INTEGER NOT NULL,
  queued_ids TEXT NOT NULL DEFAULT '[]'
) STRICT;
CREATE INDEX limit_resets_item ON limit_resets (item_id, workflow, id);

-- A hold: while it is set, the starts it covers wait.
CREATE TABLE holds (
  seq INTEGER PRIMARY KEY AUTOINCREMENT,
  id TEXT NOT NULL UNIQUE,
  scope TEXT NOT NULL CHECK (scope IN ('installation', 'project', 'item')),
  project_id TEXT,
  item_key TEXT,
  kind TEXT NOT NULL CHECK (kind IN ('operator', 'usage')),
  reason TEXT NOT NULL,
  set_by TEXT NOT NULL,
  set_at TEXT NOT NULL,
  lifts_at TEXT,
  lifted_at TEXT,
  lifted_by TEXT,
  CHECK ((scope = 'installation' AND project_id IS NULL AND item_key IS NULL)
      OR (scope = 'project' AND project_id IS NOT NULL AND item_key IS NULL)
      OR (scope = 'item' AND project_id IS NOT NULL AND item_key IS NOT NULL))
) STRICT;

-- The change (a pull request) an item's work proposes.
CREATE TABLE item_changes (
  item_id TEXT PRIMARY KEY REFERENCES items(id),
  change TEXT NOT NULL,
  from_run TEXT,
  from_node TEXT,
  recorded_at TEXT NOT NULL
) STRICT;

-- The branch an item's change lands on.
CREATE TABLE item_landings (
  item_id TEXT PRIMARY KEY REFERENCES items(id),
  branch TEXT NOT NULL,
  from_run TEXT,
  from_node TEXT,
  recorded_at TEXT NOT NULL
) STRICT;

-- That an item's change merged, recorded once.
CREATE TABLE item_merges (
  item_id TEXT PRIMARY KEY REFERENCES items(id),
  change TEXT NOT NULL,
  merge_commit TEXT,
  merged_at TEXT NOT NULL,
  via TEXT NOT NULL,
  from_run TEXT,
  from_node TEXT,
  recorded_at TEXT NOT NULL
) STRICT;

CREATE TABLE item_links (
  seq INTEGER PRIMARY KEY AUTOINCREMENT,
  id TEXT NOT NULL UNIQUE,
  from_item TEXT NOT NULL REFERENCES items(id),
  to_item TEXT NOT NULL REFERENCES items(id),
  kind TEXT NOT NULL CHECK (kind IN ('depends_on', 'part_of', 'duplicate_of')),
  by_declared TEXT,
  by_user TEXT,
  via TEXT NOT NULL,
  from_run TEXT,
  from_node TEXT,
  created_at TEXT NOT NULL,
  ended_at TEXT,
  ended_by_declared TEXT,
  ended_by_user TEXT,
  ended_via TEXT,
  ended_from_run TEXT,
  ended_from_node TEXT,
  CHECK (from_item <> to_item)
) STRICT;
CREATE UNIQUE INDEX item_links_active ON item_links (from_item, to_item, kind)
  WHERE ended_at IS NULL;

-- An end of an item: the operator's, or a finishing outcome's. It holds until work starts on
-- the item again.
CREATE TABLE item_ends (
  seq INTEGER PRIMARY KEY AUTOINCREMENT,
  id TEXT NOT NULL UNIQUE,
  item_id TEXT NOT NULL REFERENCES items(id),
  reason TEXT NOT NULL,
  by_declared TEXT,
  by_user TEXT,
  via TEXT NOT NULL,
  from_run TEXT,
  from_node TEXT,
  created_at TEXT NOT NULL
) STRICT;
CREATE INDEX item_ends_item ON item_ends (item_id, seq);

-- The runs an end saw, each with the execution claim it had then. A run of the item's tree
-- that is not here, or whose claim changed, is work started since: it opens the end.
CREATE TABLE item_end_runs (
  end_id TEXT NOT NULL,
  run_id TEXT NOT NULL,
  claim_seq INTEGER,
  PRIMARY KEY (end_id, run_id)
) STRICT;

-- A notice sent to a destination, kept so each is sent once.
CREATE TABLE notices (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  run_id TEXT NOT NULL,
  destination TEXT NOT NULL,
  key TEXT NOT NULL,
  baseline TEXT,
  sent_at TEXT NOT NULL,
  UNIQUE (run_id, destination, key)
) STRICT;

-- That a node received a project identity. Never the value.
CREATE TABLE identity_uses (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  project_id TEXT NOT NULL,
  name TEXT NOT NULL,
  run_id TEXT NOT NULL,
  node TEXT NOT NULL,
  used_at TEXT NOT NULL
) STRICT;
CREATE INDEX identity_uses_name ON identity_uses (project_id, name, id);

-- The journal: append-only, totally ordered by `seq`, and by `run_seq` within a run.
CREATE TABLE events (
  seq INTEGER PRIMARY KEY AUTOINCREMENT,
  id TEXT NOT NULL UNIQUE,
  run_id TEXT,
  run_seq INTEGER,
  item_id TEXT,
  type TEXT NOT NULL,
  node TEXT,
  data TEXT NOT NULL DEFAULT '{}',
  at TEXT NOT NULL
) STRICT;
CREATE UNIQUE INDEX events_run ON events (run_id, run_seq) WHERE run_id IS NOT NULL;
CREATE INDEX events_type ON events (type, run_id);
CREATE TRIGGER events_no_update BEFORE UPDATE ON events
BEGIN SELECT RAISE(ABORT, 'the journal is append-only'); END;
CREATE TRIGGER events_no_delete BEFORE DELETE ON events
BEGIN SELECT RAISE(ABORT, 'the journal is append-only'); END;
"#;

/// Bring the database to [`SCHEMA_VERSION`], applying each missing migration in order.
pub(crate) fn migrate(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS schema_version (
           version INTEGER PRIMARY KEY,
           applied_at TEXT NOT NULL
         ) STRICT;",
    )?;
    let found = current_version(conn)?;
    if found > SCHEMA_VERSION {
        return Err(StoreError::SchemaTooNew {
            found,
            known: SCHEMA_VERSION,
        });
    }
    for (version, sql) in MIGRATIONS {
        if *version <= found {
            continue;
        }
        let tx = conn.unchecked_transaction()?;
        tx.execute_batch(sql)?;
        tx.execute(
            "INSERT INTO schema_version (version, applied_at) VALUES (?1, ?2)",
            params![version, clock::now()],
        )?;
        tx.commit()?;
    }
    Ok(())
}

/// The newest migration recorded in the file; 0 for a fresh one.
pub(crate) fn current_version(conn: &Connection) -> Result<i64> {
    Ok(conn.query_row(
        "SELECT COALESCE(MAX(version), 0) FROM schema_version",
        [],
        |row| row.get(0),
    )?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fresh_database_reaches_the_current_version_once() {
        let conn = Connection::open_in_memory().expect("opens");
        migrate(&conn).expect("migrates");
        assert_eq!(current_version(&conn).expect("reads"), SCHEMA_VERSION);
        // A second pass has nothing to apply.
        migrate(&conn).expect("migrates again");
        let applied: i64 = conn
            .query_row("SELECT COUNT(*) FROM schema_version", [], |row| row.get(0))
            .expect("counts");
        assert_eq!(applied, MIGRATIONS.len() as i64);
    }

    #[test]
    fn a_newer_database_is_refused() {
        let conn = Connection::open_in_memory().expect("opens");
        migrate(&conn).expect("migrates");
        conn.execute(
            "INSERT INTO schema_version (version, applied_at) VALUES (?1, ?2)",
            params![SCHEMA_VERSION + 1, clock::now()],
        )
        .expect("inserts");
        match migrate(&conn) {
            Err(StoreError::SchemaTooNew { found, known }) => {
                assert_eq!((found, known), (SCHEMA_VERSION + 1, SCHEMA_VERSION));
            }
            other => panic!("expected a refusal, got {other:?}"),
        }
    }

    #[test]
    fn the_journal_refuses_updates_and_deletes() {
        let conn = Connection::open_in_memory().expect("opens");
        migrate(&conn).expect("migrates");
        conn.execute(
            "INSERT INTO events (id, type, at) VALUES ('e1', 'hold_set', '2026-01-01T00:00:00.000Z')",
            [],
        )
        .expect("appends");
        assert!(conn.execute("UPDATE events SET type = 'x'", []).is_err());
        assert!(conn.execute("DELETE FROM events", []).is_err());
    }
}
