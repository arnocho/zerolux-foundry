use rusqlite::{Row, params, params_from_iter};
use serde_json::{Value, json};

use crate::error::{Result, StoreError};
use crate::model::{Event, NewEvent};
use crate::store::{Reader, Tx, json_col_required, json_text, new_id};

const EVENT_COLUMNS: &str = "seq, id, run_id, run_seq, item_id, type, node, data, at";

fn event_row(row: &Row<'_>) -> rusqlite::Result<Event> {
    Ok(Event {
        seq: row.get("seq")?,
        id: row.get("id")?,
        run_id: row.get("run_id")?,
        run_seq: row.get("run_seq")?,
        item_id: row.get("item_id")?,
        kind: row.get("type")?,
        node: row.get("node")?,
        data: json_col_required(row, "data")?,
        at: row.get("at")?,
    })
}

impl Reader {
    /// The events after position `after` in the journal's total order, oldest first, at most
    /// `limit` of them. A follower of the live stream passes the last `seq` it has seen.
    pub fn events_after(&self, after: i64, limit: usize) -> Result<Vec<Event>> {
        let mut statement = self.conn.prepare_cached(&format!(
            "SELECT {EVENT_COLUMNS} FROM events WHERE seq > ?1 ORDER BY seq LIMIT ?2"
        ))?;
        let rows = statement.query_map(
            params![after, i64::try_from(limit).unwrap_or(i64::MAX)],
            event_row,
        )?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Every event of a run, in the run's own order.
    pub fn run_events(&self, run_id: &str) -> Result<Vec<Event>> {
        let mut statement = self.conn.prepare_cached(&format!(
            "SELECT {EVENT_COLUMNS} FROM events WHERE run_id = ?1 ORDER BY run_seq"
        ))?;
        let rows = statement.query_map(params![run_id], event_row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// The events of a run whose type is one of `kinds`, in the run's own order.
    pub fn run_events_of(&self, run_id: &str, kinds: &[&str]) -> Result<Vec<Event>> {
        if kinds.is_empty() {
            return Ok(Vec::new());
        }
        let marks = vec!["?"; kinds.len()].join(", ");
        let mut statement = self.conn.prepare(&format!(
            "SELECT {EVENT_COLUMNS} FROM events
              WHERE run_id = ? AND type IN ({marks}) ORDER BY run_seq"
        ))?;
        let bound = std::iter::once(run_id).chain(kinds.iter().copied());
        let rows = statement.query_map(params_from_iter(bound), event_row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// The position of the newest event; 0 for an empty journal.
    pub fn last_event_seq(&self) -> Result<i64> {
        Ok(self
            .conn
            .query_row("SELECT COALESCE(MAX(seq), 0) FROM events", [], |row| {
                row.get(0)
            })?)
    }
}

impl Tx<'_> {
    /// Append an event to the journal and return it with its place in both orders.
    pub fn append_event(&self, event: NewEvent) -> Result<Event> {
        let at = self.at(event.at.as_deref())?;
        let data = match event.data {
            Value::Null => json!({}),
            Value::Object(_) => event.data,
            other => {
                return Err(StoreError::invalid(format!(
                    "an event's data is an object, not {other}"
                )));
            }
        };
        let stored = StoredEvent {
            seq: None,
            id: new_id(),
            run_id: event.run_id,
            item_id: event.item_id,
            kind: event.kind,
            node: event.node,
            data,
            at,
        };
        self.insert_event(stored)
    }

    /// Write one journal row. With `seq` the row takes that place (the importer keeps the
    /// order of the history it copies); without, the next one.
    pub(crate) fn insert_event(&self, event: StoredEvent) -> Result<Event> {
        if event.kind.trim().is_empty() {
            return Err(StoreError::invalid("an event needs a type"));
        }
        let run_seq: Option<i64> = match &event.run_id {
            Some(run_id) => Some(self.conn.query_row(
                "SELECT COALESCE(MAX(run_seq), 0) + 1 FROM events WHERE run_id = ?1",
                params![run_id],
                |row| row.get(0),
            )?),
            None => None,
        };
        self.conn.execute(
            "INSERT INTO events (seq, id, run_id, run_seq, item_id, type, node, data, at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                event.seq,
                event.id,
                event.run_id,
                run_seq,
                event.item_id,
                event.kind,
                event.node,
                json_text(&event.data),
                event.at
            ],
        )?;
        Ok(Event {
            seq: self.conn.last_insert_rowid(),
            id: event.id,
            run_id: event.run_id,
            run_seq,
            item_id: event.item_id,
            kind: event.kind,
            node: event.node,
            data: event.data,
            at: event.at,
        })
    }
}

/// A journal row as it is written.
pub(crate) struct StoredEvent {
    pub(crate) seq: Option<i64>,
    pub(crate) id: String,
    pub(crate) run_id: Option<String>,
    pub(crate) item_id: Option<String>,
    pub(crate) kind: String,
    pub(crate) node: Option<String>,
    pub(crate) data: Value,
    pub(crate) at: String,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::testing::TempStore;

    #[test]
    fn events_get_a_total_order_and_an_order_per_run() {
        let temp = TempStore::new();
        let store = temp.store();
        let written = store
            .transact(|tx| {
                Ok(vec![
                    tx.append_event(NewEvent::new("hold_set"))?,
                    tx.append_event(NewEvent::new("node_started").run("r1").node("plan"))?,
                    tx.append_event(NewEvent::new("node_started").run("r2").node("plan"))?,
                    tx.append_event(
                        NewEvent::new("node_completed")
                            .run("r1")
                            .node("plan")
                            .data(json!({ "duration_ms": 12 })),
                    )?,
                ])
            })
            .expect("commits");
        let seqs: Vec<i64> = written.iter().map(|event| event.seq).collect();
        assert_eq!(seqs, vec![1, 2, 3, 4]);
        let run_seqs: Vec<Option<i64>> = written.iter().map(|event| event.run_seq).collect();
        assert_eq!(run_seqs, vec![None, Some(1), Some(1), Some(2)]);

        let reader = store.reader().expect("opens");
        assert_eq!(reader.last_event_seq().expect("reads"), 4);
        assert_eq!(reader.events_after(0, 10).expect("reads"), written);
        assert_eq!(reader.events_after(2, 1).expect("reads"), written[2..3]);
        let r1 = reader.run_events("r1").expect("reads");
        assert_eq!(r1, vec![written[1].clone(), written[3].clone()]);
        assert_eq!(
            reader
                .run_events_of("r1", &["node_completed", "node_failed"])
                .expect("reads"),
            vec![written[3].clone()]
        );
        assert!(reader.run_events_of("r1", &[]).expect("reads").is_empty());
    }

    #[test]
    fn an_event_needs_a_type_and_object_data() {
        let temp = TempStore::new();
        let store = temp.store();
        let untyped = store.transact(|tx| tx.append_event(NewEvent::new(" ")));
        assert!(matches!(untyped, Err(StoreError::Invalid(_))));
        let scalar = store.transact(|tx| tx.append_event(NewEvent::new("x").data(json!(3))));
        assert!(matches!(scalar, Err(StoreError::Invalid(_))));
        let dated = store
            .transact(|tx| {
                tx.append_event(NewEvent {
                    at: Some("2026-12-11 10:22:50".to_owned()),
                    ..NewEvent::new("x")
                })
            })
            .expect("commits");
        assert_eq!(dated.at, "2026-12-11T10:22:50.000Z");
    }
}
