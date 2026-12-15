use rusqlite::{OptionalExtension, Row, params};
use serde_json::{Value, json};

use crate::error::{Result, StoreError};
use crate::model::{
    Act, Actor, Ask, AskClose, AskClosure, AskOption, FromRun, NewAsk, NewEvent, Recommendation,
    Settlement,
};
use crate::store::{Reader, Tx, bad_column, new_id};

fn parsed<T: serde::de::DeserializeOwned>(row: &Row<'_>, name: &str) -> rusqlite::Result<T> {
    let text: String = row.get(name)?;
    serde_json::from_str(&text).map_err(|error| bad_column(StoreError::Json(error)))
}

fn parsed_opt<T: serde::de::DeserializeOwned>(
    row: &Row<'_>,
    name: &str,
) -> rusqlite::Result<Option<T>> {
    let text: Option<String> = row.get(name)?;
    text.map(|text| {
        serde_json::from_str(&text).map_err(|error| bad_column(StoreError::Json(error)))
    })
    .transpose()
}

fn ask_row(row: &Row<'_>) -> rusqlite::Result<Ask> {
    let closed_as: Option<String> = row.get("closed_as")?;
    let closed_at: Option<String> = row.get("closed_at")?;
    let act = |row: &Row<'_>| -> rusqlite::Result<Act> {
        Ok(Act {
            at: closed_at.clone(),
            via: row
                .get::<_, Option<String>>("closed_via")?
                .unwrap_or_default(),
            by: Actor::from_columns(row.get("closed_by_declared")?, row.get("closed_by_user")?),
            from_run: FromRun::from_columns(
                row.get("closed_from_run")?,
                row.get("closed_from_node")?,
            ),
        })
    };
    let closed = match closed_as.as_deref() {
        None => None,
        Some("answered") => Some(AskClosure::Answered {
            answer: parsed_opt(row, "answer")?.unwrap_or(Value::Null),
            act: act(row)?,
        }),
        Some("withdrawn") => Some(AskClosure::Withdrawn { act: act(row)? }),
        Some(_) => Some(AskClosure::Replaced {
            at: closed_at.clone().unwrap_or_default(),
            by_run_id: row
                .get::<_, Option<String>>("replaced_by_run")?
                .unwrap_or_default(),
        }),
    };
    Ok(Ask {
        id: row.get("id")?,
        item_id: row.get("item_id")?,
        run_id: row.get("run_id")?,
        workflow: row.get("workflow")?,
        position: row.get("position")?,
        question: row.get("question")?,
        context: row.get("context")?,
        options: parsed::<Vec<AskOption>>(row, "options")?,
        recommendation: parsed_opt::<Recommendation>(row, "recommendation")?,
        no_recommendation: row.get("no_recommendation")?,
        artifacts: parsed::<Vec<Value>>(row, "artifacts")?,
        opened_at: row.get("opened_at")?,
        closed,
    })
}

/// How a close is written.
enum CloseWrite {
    Answered(Value),
    Withdrawn,
}

impl Reader {
    /// The ask with this id.
    pub fn ask(&self, id: &str) -> Result<Option<Ask>> {
        Ok(self
            .conn
            .query_row("SELECT * FROM asks WHERE id = ?1", params![id], ask_row)
            .optional()?)
    }

    /// Every ask on an item, closed ones included, in the order they were left.
    pub fn item_asks(&self, item_id: &str) -> Result<Vec<Ask>> {
        let mut statement = self.conn.prepare_cached(
            "SELECT * FROM asks WHERE item_id = ?1 ORDER BY opened_at, run_id, position",
        )?;
        let rows = statement.query_map(params![item_id], ask_row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Every open ask of the installation, in the order they were left.
    pub fn open_asks(&self) -> Result<Vec<Ask>> {
        let mut statement = self.conn.prepare_cached(
            "SELECT * FROM asks WHERE closed_as IS NULL ORDER BY opened_at, run_id, position",
        )?;
        let rows = statement.query_map([], ask_row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// The set of asks a run left, in their order.
    pub fn run_asks(&self, run_id: &str) -> Result<Vec<Ask>> {
        let mut statement = self
            .conn
            .prepare_cached("SELECT * FROM asks WHERE run_id = ?1 ORDER BY position")?;
        let rows = statement.query_map(params![run_id], ask_row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }
}

impl Tx<'_> {
    /// Open the asks a completed run left, after closing as replaced the asks still open
    /// from the same workflow on the same item: an item has at most one open set per
    /// workflow, the last one left. Call it in the transaction that completes the run.
    /// Journals `asks_opened` on the run.
    pub fn open_asks_for_run(&self, run_id: &str, asks: Vec<NewAsk>) -> Result<Vec<Ask>> {
        let run = self.require_run(run_id)?;
        let Some(item_id) = run.item_id.clone() else {
            if asks.is_empty() {
                return Ok(Vec::new());
            }
            return Err(StoreError::invalid(format!(
                "Run '{run_id}' left asks but has no item; an ask belongs to an item"
            )));
        };
        for ask in &asks {
            if ask.question.trim().is_empty() {
                return Err(StoreError::invalid("an ask needs a question"));
            }
            if ask.options.is_empty() {
                return Err(StoreError::invalid("an ask offers at least one option"));
            }
        }
        let now = self.now().to_owned();
        let replaced = self.conn.execute(
            "UPDATE asks SET closed_as = 'replaced', closed_at = ?1, replaced_by_run = ?2
              WHERE item_id = ?3 AND workflow = ?4 AND closed_as IS NULL",
            params![now, run_id, item_id, run.workflow],
        )?;
        for (position, ask) in asks.iter().enumerate() {
            self.conn.execute(
                "INSERT INTO asks
                   (id, item_id, run_id, workflow, position, question, context, options,
                    recommendation, no_recommendation, artifacts, opened_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
                params![
                    new_id(),
                    item_id,
                    run_id,
                    run.workflow,
                    i64::try_from(position).unwrap_or(i64::MAX),
                    ask.question,
                    ask.context,
                    serde_json::to_string(&ask.options)?,
                    ask.recommendation
                        .as_ref()
                        .map(serde_json::to_string)
                        .transpose()?,
                    ask.no_recommendation,
                    serde_json::to_string(&ask.artifacts)?,
                    now
                ],
            )?;
        }
        self.append_event(
            NewEvent::new("asks_opened")
                .run(run_id)
                .item(item_id)
                .data(json!({ "opened": asks.len(), "replaced": replaced })),
        )?;
        self.run_asks(run_id)
    }

    /// Answer an ask. `answer` is `{ decision, text }`, `{ text }` or `{ decisions, text }`.
    /// Journals `ask_answered` on the run that left it, and `asks_settled` when this closes
    /// the last open ask of its set.
    pub fn answer_ask(&self, ask_id: &str, answer: Value, act: Act) -> Result<AskClose> {
        if !answer.is_object() {
            return Err(StoreError::invalid(format!(
                "an answer is an object, not {answer}"
            )));
        }
        self.close_ask(ask_id, CloseWrite::Answered(answer), act)
    }

    /// Withdraw an ask. Journals `ask_withdrawn` on the run that left it, and `asks_settled`
    /// when this closes the last open ask of its set.
    pub fn withdraw_ask(&self, ask_id: &str, act: Act) -> Result<AskClose> {
        self.close_ask(ask_id, CloseWrite::Withdrawn, act)
    }

    fn close_ask(&self, ask_id: &str, write: CloseWrite, act: Act) -> Result<AskClose> {
        let Some(before) = self.ask(ask_id)? else {
            return Ok(AskClose::NotFound);
        };
        // The same close again changes nothing; any other earlier close stands.
        if let Some(closed) = &before.closed {
            let same = match (closed, &write) {
                (AskClosure::Answered { answer, .. }, CloseWrite::Answered(given)) => {
                    answer == given
                }
                (AskClosure::Withdrawn { .. }, CloseWrite::Withdrawn) => true,
                _ => false,
            };
            return Ok(if same {
                AskClose::Unchanged(Box::new(before))
            } else {
                AskClose::Refused(Box::new(before))
            });
        }
        let at = self.at(act.at.as_deref())?;
        let (closed_as, answer) = match &write {
            CloseWrite::Answered(answer) => ("answered", Some(answer.to_string())),
            CloseWrite::Withdrawn => ("withdrawn", None),
        };
        self.conn.execute(
            "UPDATE asks SET closed_as = ?2, answer = ?3, closed_at = ?4, closed_via = ?5,
                    closed_by_declared = ?6, closed_by_user = ?7, closed_from_run = ?8,
                    closed_from_node = ?9
              WHERE id = ?1 AND closed_as IS NULL",
            params![
                ask_id,
                closed_as,
                answer,
                at,
                act.via,
                Actor::declared(act.by.as_ref()),
                Actor::user(act.by.as_ref()),
                act.from_run.as_ref().map(|from| from.run_id.as_str()),
                act.from_run.as_ref().map(|from| from.node_path.as_str()),
            ],
        )?;
        let mut data = serde_json::Map::new();
        data.insert("ask".to_owned(), json!(ask_id));
        data.insert("via".to_owned(), json!(act.via));
        data.insert(
            "by".to_owned(),
            act.by.as_ref().map_or(Value::Null, Actor::to_json),
        );
        data.insert(
            "fromRun".to_owned(),
            act.from_run.as_ref().map_or(Value::Null, FromRun::to_json),
        );
        if let CloseWrite::Answered(answer) = &write {
            data.insert("answer".to_owned(), answer.clone());
        }
        let kind = match write {
            CloseWrite::Answered(_) => "ask_answered",
            CloseWrite::Withdrawn => "ask_withdrawn",
        };
        self.append_event(NewEvent {
            run_id: Some(before.run_id.clone()),
            item_id: Some(before.item_id.clone()),
            at: Some(at.clone()),
            ..NewEvent::new(kind).data(Value::Object(data))
        })?;

        let set = self.run_asks(&before.run_id)?;
        let settled = if set.iter().all(|ask| ask.closed.is_some()) {
            let count = |wanted: fn(&AskClosure) -> bool| {
                let found = set
                    .iter()
                    .filter(|ask| ask.closed.as_ref().is_some_and(wanted))
                    .count();
                i64::try_from(found).unwrap_or(i64::MAX)
            };
            let settlement = Settlement {
                answered: count(|closed| matches!(closed, AskClosure::Answered { .. })),
                withdrawn: count(|closed| matches!(closed, AskClosure::Withdrawn { .. })),
            };
            self.append_event(NewEvent {
                run_id: Some(before.run_id.clone()),
                item_id: Some(before.item_id.clone()),
                at: Some(at),
                ..NewEvent::new("asks_settled").data(json!({
                    "answered": settlement.answered,
                    "withdrawn": settlement.withdrawn,
                }))
            })?;
            Some(settlement)
        } else {
            None
        };
        let ask = self
            .ask(ask_id)?
            .ok_or_else(|| StoreError::not_found(format!("ask {ask_id}")))?;
        Ok(AskClose::Closed {
            ask: Box::new(ask),
            settled,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{NewRun, RunEnd, RunStatus};
    use crate::store::testing::TempStore;

    fn ask(question: &str) -> NewAsk {
        NewAsk {
            question: question.to_owned(),
            context: "The plan has two ways forward.".to_owned(),
            options: vec![
                AskOption {
                    id: "a".to_owned(),
                    label: Some("Small".to_owned()),
                    does: "Does the small thing.".to_owned(),
                    cost: "An hour.".to_owned(),
                },
                AskOption {
                    id: "b".to_owned(),
                    label: None,
                    does: "Does the large thing.".to_owned(),
                    cost: "A day.".to_owned(),
                },
            ],
            recommendation: Some(Recommendation {
                option: "a".to_owned(),
                why: "It is enough.".to_owned(),
            }),
            no_recommendation: None,
            artifacts: Vec::new(),
        }
    }

    /// A completed run of `workflow` on the item that left these asks.
    fn completed_with_asks(
        tx: &Tx<'_>,
        item_id: &str,
        workflow: &str,
        asks: Vec<NewAsk>,
    ) -> Result<(String, Vec<Ask>)> {
        let run = tx.create_run(NewRun {
            item_id: Some(item_id.to_owned()),
            workflow: workflow.to_owned(),
            inputs: json!({}),
            ..NewRun::default()
        })?;
        tx.claim_run(&run.id, Value::Null)?;
        tx.end_run(&run.id, RunEnd::new(RunStatus::Completed))?;
        let opened = tx.open_asks_for_run(&run.id, asks)?;
        Ok((run.id, opened))
    }

    #[test]
    fn asks_open_with_their_run_and_read_back_whole() {
        let temp = TempStore::new();
        let store = temp.store();
        let (item_id, run_id, opened) = store
            .transact(|tx| {
                let item = tx.ensure_item("acme/widgets", "issue-1")?;
                let (run_id, opened) = completed_with_asks(
                    tx,
                    &item.id,
                    "plan",
                    vec![ask("Which way?"), ask("How far?")],
                )?;
                Ok((item.id, run_id, opened))
            })
            .expect("commits");
        assert_eq!(opened.len(), 2);
        assert_eq!(opened[0].position, 0);
        assert_eq!(opened[1].question, "How far?");
        assert_eq!(opened[0].options[0].label.as_deref(), Some("Small"));
        assert_eq!(opened[0].options[1].label, None);
        assert_eq!(
            opened[0].recommendation.as_ref().map(|r| r.option.as_str()),
            Some("a")
        );
        assert_eq!(opened[0].closed, None);
        assert_eq!(opened[0].attention_ref(), format!("ask:{}", opened[0].id));

        let reader = store.reader().expect("opens");
        assert_eq!(reader.item_asks(&item_id).expect("reads"), opened);
        assert_eq!(reader.open_asks().expect("reads"), opened);
        assert_eq!(reader.run_asks(&run_id).expect("reads"), opened);
        assert_eq!(
            reader.ask(&opened[1].id).expect("reads").as_ref(),
            Some(&opened[1])
        );
        assert_eq!(reader.ask("nope").expect("reads"), None);
    }

    #[test]
    fn the_last_close_of_a_set_settles_it() {
        let temp = TempStore::new();
        let store = temp.store();
        let (run_id, opened) = store
            .transact(|tx| {
                let item = tx.ensure_item("acme/widgets", "issue-1")?;
                completed_with_asks(
                    tx,
                    &item.id,
                    "plan",
                    vec![ask("Which way?"), ask("How far?")],
                )
            })
            .expect("commits");
        let first = opened[0].id.clone();
        let outcome = store
            .transact(move |tx| {
                tx.answer_ask(
                    &first,
                    json!({ "decision": "a", "text": "" }),
                    Act::via("api").by_declared("operator"),
                )
            })
            .expect("commits");
        match outcome {
            AskClose::Closed { ask, settled } => {
                assert_eq!(settled, None);
                match ask.closed {
                    Some(AskClosure::Answered { answer, act }) => {
                        assert_eq!(answer["decision"], "a");
                        assert_eq!(act.via, "api");
                        assert_eq!(act.by, Some(Actor::Declared("operator".to_owned())));
                        assert!(act.at.is_some());
                    }
                    other => panic!("expected an answer, got {other:?}"),
                }
            }
            other => panic!("expected a close, got {other:?}"),
        }
        let second = opened[1].id.clone();
        let outcome = store
            .transact(move |tx| tx.withdraw_ask(&second, Act::via("cli").from_run("r9", "decide")))
            .expect("commits");
        match outcome {
            AskClose::Closed { settled, .. } => {
                assert_eq!(
                    settled,
                    Some(Settlement {
                        answered: 1,
                        withdrawn: 1
                    })
                );
            }
            other => panic!("expected a close, got {other:?}"),
        }
        let reader = store.reader().expect("opens");
        assert!(reader.open_asks().expect("reads").is_empty());
        let kinds: Vec<String> = reader
            .run_events_of(
                &run_id,
                &[
                    "asks_opened",
                    "ask_answered",
                    "ask_withdrawn",
                    "asks_settled",
                ],
            )
            .expect("reads")
            .into_iter()
            .map(|event| event.kind)
            .collect();
        assert_eq!(
            kinds,
            [
                "asks_opened",
                "ask_answered",
                "ask_withdrawn",
                "asks_settled"
            ]
        );
    }

    #[test]
    fn a_close_happens_once() {
        let temp = TempStore::new();
        let store = temp.store();
        let (_, opened) = store
            .transact(|tx| {
                let item = tx.ensure_item("acme/widgets", "issue-1")?;
                completed_with_asks(tx, &item.id, "plan", vec![ask("Which way?")])
            })
            .expect("commits");
        let id = opened[0].id.clone();
        let answer = |decision: &'static str| {
            let id = id.clone();
            store
                .transact(move |tx| {
                    tx.answer_ask(
                        &id,
                        json!({ "decision": decision, "text": "" }),
                        Act::via("api"),
                    )
                })
                .expect("commits")
        };
        assert!(matches!(answer("a"), AskClose::Closed { .. }));
        assert!(matches!(answer("a"), AskClose::Unchanged(_)));
        assert!(matches!(answer("b"), AskClose::Refused(_)));
        let withdrawn = {
            let id = id.clone();
            store
                .transact(move |tx| tx.withdraw_ask(&id, Act::via("api")))
                .expect("commits")
        };
        assert!(matches!(withdrawn, AskClose::Refused(_)));
        let missing = store
            .transact(|tx| tx.withdraw_ask("nope", Act::via("api")))
            .expect("commits");
        assert_eq!(missing, AskClose::NotFound);
        let scalar = store.transact(move |tx| tx.answer_ask(&id, json!("a"), Act::via("api")));
        assert!(matches!(scalar, Err(StoreError::Invalid(_))));
    }

    #[test]
    fn a_newer_set_of_the_same_workflow_replaces_the_open_one() {
        let temp = TempStore::new();
        let store = temp.store();
        let (item_id, old, other, new_run) = store
            .transact(|tx| {
                let item = tx.ensure_item("acme/widgets", "issue-1")?;
                let (_, old) = completed_with_asks(tx, &item.id, "plan", vec![ask("Which way?")])?;
                let (_, other) = completed_with_asks(tx, &item.id, "check", vec![ask("Ship it?")])?;
                let (new_run, _) =
                    completed_with_asks(tx, &item.id, "plan", vec![ask("Which way now?")])?;
                Ok((item.id, old, other, new_run))
            })
            .expect("commits");
        let reader = store.reader().expect("opens");
        let replaced = reader.ask(&old[0].id).expect("reads").expect("exists");
        match replaced.closed {
            Some(AskClosure::Replaced { by_run_id, .. }) => assert_eq!(by_run_id, new_run),
            other => panic!("expected a replacement, got {other:?}"),
        }
        // Asks left in the same instant order by run id, so only the set is asserted.
        let mut open: Vec<String> = reader
            .open_asks()
            .expect("reads")
            .into_iter()
            .map(|ask| ask.question)
            .collect();
        open.sort();
        assert_eq!(open, ["Ship it?", "Which way now?"]);
        assert_eq!(reader.item_asks(&item_id).expect("reads").len(), 3);
        assert_eq!(other[0].workflow, "check");
    }

    #[test]
    fn a_run_without_an_item_leaves_no_ask() {
        let temp = TempStore::new();
        let store = temp.store();
        let run_id = store
            .transact(|tx| {
                let run = tx.create_run(NewRun {
                    workflow: "sweep".to_owned(),
                    inputs: json!({}),
                    ..NewRun::default()
                })?;
                assert!(tx.open_asks_for_run(&run.id, Vec::new())?.is_empty());
                Ok(run.id)
            })
            .expect("commits");
        let outcome =
            store.transact(move |tx| tx.open_asks_for_run(&run_id, vec![ask("Which way?")]));
        assert!(matches!(outcome, Err(StoreError::Invalid(_))));
    }
}
