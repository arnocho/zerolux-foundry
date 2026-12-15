use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::PathBuf;

use rusqlite::{OptionalExtension, params};
use serde_json::{Value, json};

use crate::error::{Result, StoreError};
use crate::store::{Reader, Tx};

/// One event to append to an attempt's stream.
#[derive(Debug, Clone, PartialEq)]
pub struct StreamLine {
    /// When the engine received it; the transaction's instant when absent.
    pub observed_at: Option<String>,
    /// The event exactly as the agent yielded it.
    pub event: Value,
}

impl StreamLine {
    /// A line for this event, observed now.
    pub fn new(event: Value) -> StreamLine {
        StreamLine {
            observed_at: None,
            event,
        }
    }
}

/// One served stream event: the envelope with its run and node.
#[derive(Debug, Clone, PartialEq)]
pub struct StreamRecord {
    /// The run that streamed it.
    pub run_id: String,
    /// The node that streamed it.
    pub step_name: String,
    /// The node attempt that streamed it.
    pub attempt_id: String,
    /// Its place in the attempt's emission order, from 0.
    pub seq: i64,
    /// When the engine received it.
    pub observed_at: String,
    /// The event exactly as the agent yielded it.
    pub event: Value,
}

impl StreamRecord {
    /// The record as the API serves it:
    /// `{ runId, stepName, attemptId, seq, observedAt, event }`.
    pub fn to_json(&self) -> Value {
        json!({
            "runId": self.run_id,
            "stepName": self.step_name,
            "attemptId": self.attempt_id,
            "seq": self.seq,
            "observedAt": self.observed_at,
            "event": self.event,
        })
    }
}

/// Where a reader of a node's stream stopped: the last event it holds of one attempt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StreamCursor {
    /// The attempt.
    pub attempt_id: String,
    /// The `seq` of the last event held.
    pub seq: i64,
}

/// Which stream events of a run to read.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StreamQuery {
    /// Only this node's events.
    pub step: Option<String>,
    /// Only what came after this cursor in the node's stream. Needs `step`: attempts belong
    /// to one node.
    pub after: Option<StreamCursor>,
}

/// The index row of one attempt's stream file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StreamIndex {
    /// The run.
    pub run_id: String,
    /// The node.
    pub node_id: String,
    /// The attempt.
    pub attempt_id: String,
    /// The file, relative to the streams folder.
    pub path: String,
    /// How many lines of the file count.
    pub lines: i64,
    /// How many bytes of the file count.
    pub bytes: i64,
}

/// An envelope with the place it takes in its attempt, as the importer copies it.
pub(crate) struct Envelope {
    pub(crate) seq: i64,
    pub(crate) observed_at: String,
    pub(crate) event: Value,
}

/// `id` as a file name: anything but letters, digits, `.`, `_` and `-` becomes `_`, and a
/// name of dots alone (which would walk the folder tree) gets a leading `_`.
fn file_name(id: &str) -> String {
    let mut name: String = id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '_'
            }
        })
        .collect();
    if name.is_empty() || name.chars().all(|c| c == '.') {
        name.insert(0, '_');
    }
    name
}

impl Reader {
    /// The index rows of a run's stream files, in the order the attempts first streamed.
    pub fn stream_index(&self, run_id: &str) -> Result<Vec<StreamIndex>> {
        let mut statement = self.conn.prepare_cached(
            "SELECT run_id, node_id, attempt_id, path, lines, bytes FROM streams
              WHERE run_id = ?1 ORDER BY seq",
        )?;
        let rows = statement.query_map(params![run_id], |row| {
            Ok(StreamIndex {
                run_id: row.get(0)?,
                node_id: row.get(1)?,
                attempt_id: row.get(2)?,
                path: row.get(3)?,
                lines: row.get(4)?,
                bytes: row.get(5)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    fn stream_path(&self, relative: &str) -> PathBuf {
        self.streams.join(relative)
    }

    /// The events of one attempt's file, by `seq`. Only the bytes the index counts are
    /// read. A file that is missing or shorter than the index says (an operating system
    /// crash can lose its tail) yields what it still holds.
    fn read_stream(&self, index: &StreamIndex) -> Result<Vec<StreamRecord>> {
        let file = match File::open(self.stream_path(&index.path)) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(error.into()),
        };
        let mut text = Vec::new();
        file.take(u64::try_from(index.bytes).unwrap_or(0))
            .read_to_end(&mut text)?;
        let mut records = Vec::new();
        for line in text.split(|byte| *byte == b'\n') {
            if line.is_empty() {
                continue;
            }
            // A line cut short by a lost tail is the last one; nothing follows it.
            let Ok(envelope) = serde_json::from_slice::<Value>(line) else {
                break;
            };
            let (Some(seq), Some(observed_at)) = (
                envelope.get("seq").and_then(Value::as_i64),
                envelope.get("observedAt").and_then(Value::as_str),
            ) else {
                continue;
            };
            records.push(StreamRecord {
                run_id: index.run_id.clone(),
                step_name: index.node_id.clone(),
                attempt_id: index.attempt_id.clone(),
                seq,
                observed_at: observed_at.to_owned(),
                event: envelope.get("event").cloned().unwrap_or(Value::Null),
            });
        }
        records.sort_by_key(|record| record.seq);
        Ok(records)
    }

    /// The stream events of a run's nodes: nodes in the order they first streamed, a node's
    /// attempts in the order they first streamed, an attempt's events by `seq`.
    ///
    /// With a cursor, only the cursor attempt's later events and every event of the attempts
    /// that started after it; nothing when the cursor's attempt is unknown, because nothing
    /// then says which attempts came later.
    pub fn node_events(&self, run_id: &str, query: &StreamQuery) -> Result<Vec<StreamRecord>> {
        if query.after.is_some() && query.step.is_none() {
            return Err(StoreError::invalid(
                "a stream cursor names an attempt, and attempts belong to one node: pass the node too",
            ));
        }
        let index = self.stream_index(run_id)?;
        let mut nodes: Vec<&str> = Vec::new();
        for row in &index {
            if query
                .step
                .as_deref()
                .is_some_and(|step| step != row.node_id)
            {
                continue;
            }
            if !nodes.contains(&row.node_id.as_str()) {
                nodes.push(&row.node_id);
            }
        }
        let mut records = Vec::new();
        for node in nodes {
            let attempts: Vec<&StreamIndex> =
                index.iter().filter(|row| row.node_id == node).collect();
            let from = match &query.after {
                None => 0,
                Some(cursor) => {
                    match attempts
                        .iter()
                        .position(|row| row.attempt_id == cursor.attempt_id)
                    {
                        Some(position) => position,
                        None => return Ok(Vec::new()),
                    }
                }
            };
            for attempt in &attempts[from..] {
                let events = self.read_stream(attempt)?;
                match &query.after {
                    Some(cursor) if cursor.attempt_id == attempt.attempt_id => {
                        records.extend(events.into_iter().filter(|event| event.seq > cursor.seq));
                    }
                    _ => records.extend(events),
                }
            }
        }
        Ok(records)
    }
}

impl Tx<'_> {
    /// Append events to a node attempt's stream, in the order given. Returns the `seq` of
    /// the first one; they count on from 0 within the attempt. Not journaled: the stream is
    /// the record.
    pub fn append_stream(
        &self,
        run_id: &str,
        node_id: &str,
        attempt_id: &str,
        lines: Vec<StreamLine>,
    ) -> Result<i64> {
        let first = self
            .stream_row(run_id, attempt_id)?
            .map_or(0, |(_, index)| index.lines);
        let mut envelopes = Vec::with_capacity(lines.len());
        for (offset, line) in lines.into_iter().enumerate() {
            envelopes.push(Envelope {
                seq: first + i64::try_from(offset).unwrap_or(i64::MAX),
                observed_at: self.at(line.observed_at.as_deref())?,
                event: line.event,
            });
        }
        self.append_envelopes(run_id, node_id, attempt_id, &envelopes)?;
        Ok(first)
    }

    fn stream_row(&self, run_id: &str, attempt_id: &str) -> Result<Option<(i64, StreamIndex)>> {
        Ok(self
            .conn
            .query_row(
                "SELECT seq, run_id, node_id, attempt_id, path, lines, bytes FROM streams
                  WHERE run_id = ?1 AND attempt_id = ?2",
                params![run_id, attempt_id],
                |row| {
                    Ok((
                        row.get(0)?,
                        StreamIndex {
                            run_id: row.get(1)?,
                            node_id: row.get(2)?,
                            attempt_id: row.get(3)?,
                            path: row.get(4)?,
                            lines: row.get(5)?,
                            bytes: row.get(6)?,
                        },
                    ))
                },
            )
            .optional()?)
    }

    /// Append envelopes as they are, keeping the `seq` each carries.
    pub(crate) fn append_envelopes(
        &self,
        run_id: &str,
        node_id: &str,
        attempt_id: &str,
        envelopes: &[Envelope],
    ) -> Result<()> {
        if run_id.is_empty() || node_id.is_empty() || attempt_id.is_empty() {
            return Err(StoreError::invalid(
                "a stream line names its run, its node and its attempt",
            ));
        }
        let known = self.stream_row(run_id, attempt_id)?;
        let (row_seq, index) = match known {
            Some((row_seq, index)) => {
                if index.node_id != node_id {
                    return Err(StoreError::invalid(format!(
                        "attempt {attempt_id} streams for node '{}', not '{node_id}'",
                        index.node_id
                    )));
                }
                (row_seq, index)
            }
            None => {
                let path = format!("{}/{}.jsonl", file_name(run_id), file_name(attempt_id));
                self.conn.execute(
                    "INSERT INTO streams (run_id, node_id, attempt_id, path, created_at)
                     VALUES (?1, ?2, ?3, ?4, ?5)",
                    params![run_id, node_id, attempt_id, path, self.now()],
                )?;
                (
                    self.conn.last_insert_rowid(),
                    StreamIndex {
                        run_id: run_id.to_owned(),
                        node_id: node_id.to_owned(),
                        attempt_id: attempt_id.to_owned(),
                        path,
                        lines: 0,
                        bytes: 0,
                    },
                )
            }
        };
        if envelopes.is_empty() {
            return Ok(());
        }
        let mut text = Vec::new();
        for envelope in envelopes {
            let line = json!({
                "seq": envelope.seq,
                "observedAt": envelope.observed_at,
                "event": envelope.event,
            });
            serde_json::to_writer(&mut text, &line)?;
            text.push(b'\n');
        }
        let path = self.streams.join(&index.path);
        if let Some(folder) = path.parent() {
            fs::create_dir_all(folder)?;
        }
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&path)?;
        // What lies past the counted bytes was appended by a transaction that never
        // committed: cut it off, so the file holds exactly what the index says.
        let counted = u64::try_from(index.bytes).unwrap_or(0);
        if file.metadata()?.len() != counted {
            file.set_len(counted)?;
        }
        let mut file = OpenOptions::new().append(true).open(&path)?;
        file.write_all(&text)?;
        file.flush()?;
        self.conn.execute(
            "UPDATE streams SET lines = lines + ?1, bytes = bytes + ?2 WHERE seq = ?3",
            params![
                i64::try_from(envelopes.len()).unwrap_or(i64::MAX),
                i64::try_from(text.len()).unwrap_or(i64::MAX),
                row_seq
            ],
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::testing::TempStore;

    fn event(kind: &str, n: i64) -> StreamLine {
        StreamLine::new(json!({ "type": kind, "n": n }))
    }

    fn places(records: &[StreamRecord]) -> Vec<(&str, &str, i64)> {
        records
            .iter()
            .map(|record| {
                (
                    record.step_name.as_str(),
                    record.attempt_id.as_str(),
                    record.seq,
                )
            })
            .collect()
    }

    #[test]
    fn lines_are_appended_to_one_file_per_attempt_and_read_back_in_order() {
        let temp = TempStore::new();
        let store = temp.store();
        store
            .transact(|tx| {
                assert_eq!(
                    tx.append_stream("r1", "plan", "a1", vec![event("text", 0), event("text", 1)])?,
                    0
                );
                assert_eq!(
                    tx.append_stream("r1", "build", "b1", vec![event("tool", 0)])?,
                    0
                );
                assert_eq!(
                    tx.append_stream("r1", "plan", "a2", vec![event("text", 0)])?,
                    0
                );
                assert_eq!(
                    tx.append_stream("r1", "plan", "a1", vec![event("text", 2)])?,
                    2
                );
                tx.append_stream("r2", "plan", "c1", vec![event("text", 0)])?;
                Ok(())
            })
            .expect("commits");
        let reader = store.reader().expect("opens");
        let all = reader
            .node_events("r1", &StreamQuery::default())
            .expect("reads");
        assert_eq!(
            places(&all),
            [
                ("plan", "a1", 0),
                ("plan", "a1", 1),
                ("plan", "a1", 2),
                ("plan", "a2", 0),
                ("build", "b1", 0)
            ]
        );
        assert_eq!(all[2].event, json!({ "type": "text", "n": 2 }));
        assert_eq!(all[0].to_json()["stepName"], "plan");
        assert_eq!(all[0].to_json()["observedAt"], json!(all[0].observed_at));

        let index = reader.stream_index("r1").expect("reads");
        assert_eq!(index.len(), 3);
        assert_eq!(index[0].lines, 3);
        assert_eq!(index[0].path, "r1/a1.jsonl");
        let on_disk = fs::read(store.streams_dir().join("r1/a1.jsonl")).expect("the file");
        assert_eq!(on_disk.len() as i64, index[0].bytes);
        assert_eq!(on_disk.iter().filter(|byte| **byte == b'\n').count(), 3);
        assert!(
            reader
                .node_events("nope", &StreamQuery::default())
                .expect("reads")
                .is_empty()
        );
    }

    #[test]
    fn a_node_and_a_cursor_narrow_the_read() {
        let temp = TempStore::new();
        let store = temp.store();
        store
            .transact(|tx| {
                tx.append_stream(
                    "r1",
                    "plan",
                    "a1",
                    vec![event("text", 0), event("text", 1), event("text", 2)],
                )?;
                tx.append_stream("r1", "build", "b1", vec![event("tool", 0)])?;
                tx.append_stream("r1", "plan", "a2", vec![event("text", 0), event("text", 1)])?;
                Ok(())
            })
            .expect("commits");
        let reader = store.reader().expect("opens");
        let query = |step: &str, after: Option<(&str, i64)>| StreamQuery {
            step: Some(step.to_owned()),
            after: after.map(|(attempt, seq)| StreamCursor {
                attempt_id: attempt.to_owned(),
                seq,
            }),
        };
        let plan = reader
            .node_events("r1", &query("plan", None))
            .expect("reads");
        assert_eq!(plan.len(), 5);
        let later = reader
            .node_events("r1", &query("plan", Some(("a1", 1))))
            .expect("reads");
        assert_eq!(
            places(&later),
            [("plan", "a1", 2), ("plan", "a2", 0), ("plan", "a2", 1)]
        );
        let last = reader
            .node_events("r1", &query("plan", Some(("a2", 1))))
            .expect("reads");
        assert!(last.is_empty());
        // An attempt the store has not seen: nothing says what came after it.
        let unknown = reader
            .node_events("r1", &query("plan", Some(("zz", 0))))
            .expect("reads");
        assert!(unknown.is_empty());
        // The cursor's attempt belongs to another node: unknown in this one.
        let other_node = reader
            .node_events("r1", &query("build", Some(("a1", 0))))
            .expect("reads");
        assert!(other_node.is_empty());
        let no_step = reader.node_events(
            "r1",
            &StreamQuery {
                step: None,
                after: Some(StreamCursor {
                    attempt_id: "a1".to_owned(),
                    seq: 0,
                }),
            },
        );
        assert!(matches!(no_step, Err(StoreError::Invalid(_))));
    }

    #[test]
    fn lines_of_a_transaction_that_did_not_commit_are_never_read() {
        let temp = TempStore::new();
        let store = temp.store();
        store
            .transact(|tx| tx.append_stream("r1", "plan", "a1", vec![event("text", 0)]))
            .expect("commits");
        let failed: Result<()> = store.transact(|tx| {
            tx.append_stream("r1", "plan", "a1", vec![event("lost", 1), event("lost", 2)])?;
            Err(StoreError::invalid("rolled back"))
        });
        assert!(failed.is_err());
        let reader = store.reader().expect("opens");
        let after_rollback = reader
            .node_events("r1", &StreamQuery::default())
            .expect("reads");
        assert_eq!(places(&after_rollback), [("plan", "a1", 0)]);

        // The next append cuts the leftover off and takes the place it would have had.
        let first = store
            .transact(|tx| tx.append_stream("r1", "plan", "a1", vec![event("kept", 1)]))
            .expect("commits");
        assert_eq!(first, 1);
        let all = reader
            .node_events("r1", &StreamQuery::default())
            .expect("reads");
        assert_eq!(places(&all), [("plan", "a1", 0), ("plan", "a1", 1)]);
        assert_eq!(all[1].event["type"], "kept");
        let index = reader.stream_index("r1").expect("reads");
        let on_disk = fs::metadata(store.streams_dir().join(&index[0].path)).expect("the file");
        assert_eq!(on_disk.len() as i64, index[0].bytes);
    }

    #[test]
    fn a_missing_or_cut_file_yields_what_it_still_holds() {
        let temp = TempStore::new();
        let store = temp.store();
        store
            .transact(|tx| {
                tx.append_stream("r1", "plan", "a1", vec![event("text", 0), event("text", 1)])?;
                tx.append_stream("r1", "plan", "a2", vec![event("text", 0)])
            })
            .expect("commits");
        let reader = store.reader().expect("opens");
        let index = reader.stream_index("r1").expect("reads");
        let first = store.streams_dir().join(&index[0].path);
        let whole = fs::read(&first).expect("the file");
        fs::write(&first, &whole[..whole.len() - 5]).expect("cuts the tail");
        fs::remove_file(store.streams_dir().join(&index[1].path)).expect("removes");
        let read = reader
            .node_events("r1", &StreamQuery::default())
            .expect("reads");
        assert_eq!(places(&read), [("plan", "a1", 0)]);
    }

    #[test]
    fn ids_cannot_walk_out_of_the_streams_folder() {
        assert_eq!(file_name("../../etc/passwd"), ".._.._etc_passwd");
        assert_eq!(file_name(".."), "_..");
        assert_eq!(file_name(""), "_");
        assert_eq!(file_name("1fd4d3f4-8da3"), "1fd4d3f4-8da3");
        let temp = TempStore::new();
        let store = temp.store();
        store
            .transact(|tx| tx.append_stream("../r", "plan", "../../a", vec![event("text", 0)]))
            .expect("commits");
        let index = store
            .reader()
            .expect("opens")
            .stream_index("../r")
            .expect("reads");
        assert_eq!(index[0].path, ".._r/.._.._a.jsonl");
        assert!(store.streams_dir().join(".._r/.._.._a.jsonl").exists());
        let wrong_node = store
            .transact(|tx| tx.append_stream("../r", "build", "../../a", vec![event("text", 1)]));
        assert!(matches!(wrong_node, Err(StoreError::Invalid(_))));
        let unnamed = store.transact(|tx| tx.append_stream("r", "", "a", vec![event("text", 0)]));
        assert!(matches!(unnamed, Err(StoreError::Invalid(_))));
    }
}
