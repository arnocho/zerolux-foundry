use rusqlite::{OptionalExtension, Row, params};
use serde_json::{Value, json};

use crate::error::{Result, StoreError};
use crate::model::{Hold, HoldKind, HoldScope, NewEvent, NewHold, Start, StartStatus};
use crate::store::{Reader, Tx, bad_column, new_id};

fn hold_row(row: &Row<'_>) -> rusqlite::Result<Hold> {
    let scope: String = row.get("scope")?;
    let project_id: Option<String> = row.get("project_id")?;
    let item_key: Option<String> = row.get("item_key")?;
    let kind: String = row.get("kind")?;
    let scope = match (scope.as_str(), project_id, item_key) {
        ("installation", _, _) => HoldScope::Installation,
        ("project", Some(project_id), _) => HoldScope::Project { project_id },
        ("item", Some(project_id), Some(item_key)) => HoldScope::Item {
            project_id,
            item_key,
        },
        (other, _, _) => {
            return Err(bad_column(StoreError::invalid(format!(
                "a hold with scope '{other}' is missing what it names"
            ))));
        }
    };
    Ok(Hold {
        id: row.get("id")?,
        scope,
        kind: HoldKind::parse(&kind).map_err(bad_column)?,
        reason: row.get("reason")?,
        by: row.get("set_by")?,
        set_at: row.get("set_at")?,
        lifts_at: row.get("lifts_at")?,
        lifted_at: row.get("lifted_at")?,
        lifted_by: row.get("lifted_by")?,
    })
}

/// A hold that was lifted, and the starts it was the last hold on.
#[derive(Debug, Clone, PartialEq)]
pub struct LiftedHold {
    /// The hold, lifted.
    pub hold: Hold,
    /// The held starts that no hold covers any more, in queue order. They are still `held`:
    /// the caller sends each through slots and limits in the same transaction
    /// (`Tx::decide_start`).
    pub released: Vec<Start>,
}

impl Hold {
    /// Whether the hold covers a start for this project and item. A start that names no
    /// project is covered by installation holds only; one that names no item, by
    /// installation and project holds.
    pub fn covers(&self, project_id: Option<&str>, item_key: Option<&str>) -> bool {
        match &self.scope {
            HoldScope::Installation => true,
            HoldScope::Project { project_id: held } => project_id == Some(held.as_str()),
            HoldScope::Item {
                project_id: held,
                item_key: held_item,
            } => project_id == Some(held.as_str()) && item_key == Some(held_item.as_str()),
        }
    }
}

impl Reader {
    /// The hold with this id, lifted or not.
    pub fn hold(&self, id: &str) -> Result<Option<Hold>> {
        Ok(self
            .conn
            .query_row("SELECT * FROM holds WHERE id = ?1", params![id], hold_row)
            .optional()?)
    }

    /// Every hold that is set, oldest first.
    pub fn active_holds(&self) -> Result<Vec<Hold>> {
        let mut statement = self
            .conn
            .prepare_cached("SELECT * FROM holds WHERE lifted_at IS NULL ORDER BY seq")?;
        let rows = statement.query_map([], hold_row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Every hold ever set, lifted ones included, oldest first.
    pub fn hold_history(&self) -> Result<Vec<Hold>> {
        let mut statement = self
            .conn
            .prepare_cached("SELECT * FROM holds ORDER BY seq")?;
        let rows = statement.query_map([], hold_row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// The holds that cover a start for this project and item, oldest first. Empty means
    /// the start is free to go through admission.
    pub fn holds_covering(
        &self,
        project_id: Option<&str>,
        item_key: Option<&str>,
    ) -> Result<Vec<Hold>> {
        Ok(self
            .active_holds()?
            .into_iter()
            .filter(|hold| hold.covers(project_id, item_key))
            .collect())
    }

    /// Whether a start for this project and item is covered by a hold.
    pub fn is_held(&self, project_id: Option<&str>, item_key: Option<&str>) -> Result<bool> {
        Ok(!self.holds_covering(project_id, item_key)?.is_empty())
    }

    /// The key of the item a start is for.
    fn start_item_key(&self, start: &Start) -> Result<Option<String>> {
        match &start.item_id {
            None => Ok(None),
            Some(item_id) => Ok(self.item(item_id)?.map(|item| item.key)),
        }
    }

    /// The holds view the API serves: `{ holds: Hold[], held: HeldStart[] }`, where a held
    /// start is `{ id, codebaseId, item, workflow, binding, heldSince }`.
    pub fn holds_view(&self) -> Result<Value> {
        let holds: Vec<Value> = self.active_holds()?.iter().map(Hold::to_json).collect();
        let mut held = Vec::new();
        for start in self.starts_in(StartStatus::Held)? {
            held.push(json!({
                "id": start.id,
                "codebaseId": start.project_id,
                "item": self.start_item_key(&start)?,
                "workflow": start.workflow,
                "binding": start.binding,
                "heldSince": start.held_at.as_deref().unwrap_or(&start.created_at),
            }));
        }
        Ok(json!({ "holds": holds, "held": held }))
    }
}

impl Tx<'_> {
    /// Set a hold. Journals `hold_set`.
    pub fn set_hold(&self, hold: NewHold) -> Result<Hold> {
        if hold.reason.trim().is_empty() {
            return Err(StoreError::invalid("a hold needs a reason"));
        }
        if hold.by.trim().is_empty() {
            return Err(StoreError::invalid("a hold needs an author"));
        }
        let (project_id, item_key) = match &hold.scope {
            HoldScope::Installation => (None, None),
            HoldScope::Project { project_id } => (Some(project_id.as_str()), None),
            HoldScope::Item {
                project_id,
                item_key,
            } => (Some(project_id.as_str()), Some(item_key.as_str())),
        };
        if let Some(project_id) = project_id
            && self.project(project_id)?.is_none()
        {
            return Err(StoreError::not_found(format!("project {project_id}")));
        }
        if item_key.is_some_and(|key| key.trim().is_empty()) {
            return Err(StoreError::invalid("an item hold names an item"));
        }
        let lifts_at = match hold.lifts_at.as_deref() {
            None => None,
            Some(at) => Some(self.at(Some(at))?),
        };
        let id = new_id();
        self.conn.execute(
            "INSERT INTO holds
               (id, scope, project_id, item_key, kind, reason, set_by, set_at, lifts_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                id,
                hold.scope.name(),
                project_id,
                item_key,
                hold.kind.as_str(),
                hold.reason,
                hold.by,
                self.now(),
                lifts_at
            ],
        )?;
        let written = self
            .hold(&id)?
            .ok_or_else(|| StoreError::not_found(format!("hold {id}")))?;
        self.append_event(NewEvent::new("hold_set").data(written.to_json()))?;
        Ok(written)
    }

    /// Lift a hold and name the held starts it was the last hold on. Journals `hold_lifted`.
    pub fn lift_hold(&self, hold_id: &str, by: &str) -> Result<LiftedHold> {
        let hold = self
            .hold(hold_id)?
            .ok_or_else(|| StoreError::not_found(format!("hold {hold_id}")))?;
        if !hold.is_active() {
            return Err(StoreError::invalid(format!(
                "hold {hold_id} is already lifted"
            )));
        }
        self.conn.execute(
            "UPDATE holds SET lifted_at = ?1, lifted_by = ?2 WHERE id = ?3",
            params![self.now(), by, hold_id],
        )?;
        let remaining = self.active_holds()?;
        let mut released = Vec::new();
        for start in self.starts_in(StartStatus::Held)? {
            let item_key = self.start_item_key(&start)?;
            let project_id = start.project_id.as_deref();
            // Only what this hold kept waiting leaves with it.
            if !hold.covers(project_id, item_key.as_deref()) {
                continue;
            }
            if !remaining
                .iter()
                .any(|other| other.covers(project_id, item_key.as_deref()))
            {
                released.push(start);
            }
        }
        let hold = self
            .hold(hold_id)?
            .ok_or_else(|| StoreError::not_found(format!("hold {hold_id}")))?;
        let mut data = match hold.to_json() {
            Value::Object(map) => map,
            _ => serde_json::Map::new(),
        };
        data.insert("liftedBy".to_owned(), json!(by));
        data.insert("released".to_owned(), json!(released.len()));
        self.append_event(NewEvent::new("hold_lifted").data(Value::Object(data)))?;
        Ok(LiftedHold { hold, released })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{NewProject, NewStart, StartCause};
    use crate::store::testing::TempStore;

    fn project(tx: &Tx<'_>, key: &str) -> Result<String> {
        Ok(tx
            .upsert_project(NewProject {
                key: key.to_owned(),
                name: key.to_owned(),
                default_cwd: "/work/source".to_owned(),
                ..NewProject::default()
            })?
            .id)
    }

    fn new_hold(scope: HoldScope) -> NewHold {
        NewHold {
            scope,
            kind: HoldKind::Operator,
            reason: "release freeze".to_owned(),
            by: "operator".to_owned(),
            lifts_at: None,
        }
    }

    fn held(tx: &Tx<'_>, project_id: &str, project_key: &str, key: &str) -> Result<Start> {
        let item = tx.ensure_item(project_key, key)?;
        tx.record_start(NewStart {
            project_id: Some(project_id.to_owned()),
            item_id: Some(item.id),
            binding: Some("build-after-plan".to_owned()),
            ..NewStart::new("build", StartCause::Manual, StartStatus::Held)
        })
    }

    #[test]
    fn each_scope_covers_what_it_names_and_nothing_else() {
        let temp = TempStore::new();
        let store = temp.store();
        let (widgets, gears) = store
            .transact(|tx| Ok((project(tx, "acme/widgets")?, project(tx, "acme/gears")?)))
            .expect("commits");
        let reader = store.reader().expect("opens");
        let covered = |project: Option<&str>, item: Option<&str>| {
            reader.is_held(project, item).expect("reads")
        };
        assert!(!covered(Some(&widgets), Some("issue-1")));

        // An item hold covers that item of that project only.
        let id = widgets.clone();
        let item_hold = store
            .transact(move |tx| {
                tx.set_hold(new_hold(HoldScope::Item {
                    project_id: id,
                    item_key: "issue-1".to_owned(),
                }))
            })
            .expect("commits");
        assert!(covered(Some(&widgets), Some("issue-1")));
        assert!(!covered(Some(&widgets), Some("issue-2")));
        assert!(!covered(Some(&widgets), None));
        assert!(!covered(Some(&gears), Some("issue-1")));
        assert!(!covered(None, None));

        // A project hold covers every start of that project.
        let id = widgets.clone();
        let project_hold = store
            .transact(move |tx| tx.set_hold(new_hold(HoldScope::Project { project_id: id })))
            .expect("commits");
        assert!(covered(Some(&widgets), Some("issue-2")));
        assert!(covered(Some(&widgets), None));
        assert!(!covered(Some(&gears), Some("issue-1")));
        assert!(!covered(None, None));
        let covering: Vec<String> = reader
            .holds_covering(Some(&widgets), Some("issue-1"))
            .expect("reads")
            .into_iter()
            .map(|hold| hold.id)
            .collect();
        assert_eq!(covering, [item_hold.id.clone(), project_hold.id.clone()]);

        // An installation hold covers everything.
        let installation = store
            .transact(|tx| {
                tx.set_hold(NewHold {
                    kind: HoldKind::Usage,
                    reason: "usage limit".to_owned(),
                    by: "engine".to_owned(),
                    lifts_at: Some("2026-12-14T18:00:00Z".to_owned()),
                    ..new_hold(HoldScope::Installation)
                })
            })
            .expect("commits");
        assert!(covered(Some(&gears), Some("issue-1")));
        assert!(covered(None, None));
        assert_eq!(installation.kind, HoldKind::Usage);
        assert_eq!(
            installation.lifts_at.as_deref(),
            Some("2026-12-14T18:00:00.000Z")
        );
        assert_eq!(reader.active_holds().expect("reads").len(), 3);
        assert_eq!(
            reader.hold(&installation.id).expect("reads"),
            Some(installation)
        );
    }

    #[test]
    fn lifting_releases_the_starts_no_other_hold_covers() {
        let temp = TempStore::new();
        let store = temp.store();
        let (widgets, item_hold, project_hold, first, second) = store
            .transact(|tx| {
                let widgets = project(tx, "acme/widgets")?;
                let item_hold = tx.set_hold(new_hold(HoldScope::Item {
                    project_id: widgets.clone(),
                    item_key: "issue-1".to_owned(),
                }))?;
                let project_hold = tx.set_hold(new_hold(HoldScope::Project {
                    project_id: widgets.clone(),
                }))?;
                let first = held(tx, &widgets, "acme/widgets", "issue-1")?;
                let second = held(tx, &widgets, "acme/widgets", "issue-2")?;
                Ok((widgets, item_hold, project_hold, first, second))
            })
            .expect("commits");

        let view = store.reader().expect("opens").holds_view().expect("reads");
        assert_eq!(view["holds"].as_array().map(Vec::len), Some(2));
        assert_eq!(view["holds"][0]["scope"], "item");
        assert_eq!(view["holds"][0]["codebaseId"], json!(widgets));
        assert_eq!(view["holds"][0]["item"], "issue-1");
        assert_eq!(view["holds"][1]["item"], Value::Null);
        assert_eq!(view["held"][0]["id"], json!(first.id));
        assert_eq!(view["held"][0]["item"], "issue-1");
        assert_eq!(view["held"][0]["binding"], "build-after-plan");
        assert_eq!(view["held"][0]["heldSince"], json!(first.held_at));

        // The project hold goes: issue-2 is free, issue-1 is still held by its own hold.
        let id = project_hold.id.clone();
        let lifted = store
            .transact(move |tx| tx.lift_hold(&id, "operator"))
            .expect("commits");
        assert_eq!(lifted.hold.lifted_by.as_deref(), Some("operator"));
        assert!(!lifted.hold.is_active());
        let released: Vec<&str> = lifted
            .released
            .iter()
            .map(|start| start.id.as_str())
            .collect();
        assert_eq!(released, [second.id.as_str()]);

        // The item hold goes: issue-1 leaves. issue-2 is not named again: this hold never
        // covered it.
        let id = item_hold.id.clone();
        let lifted = store
            .transact(move |tx| tx.lift_hold(&id, "operator"))
            .expect("commits");
        let released: Vec<&str> = lifted
            .released
            .iter()
            .map(|start| start.id.as_str())
            .collect();
        assert_eq!(released, [first.id.as_str()]);

        let reader = store.reader().expect("opens");
        assert!(reader.active_holds().expect("reads").is_empty());
        assert_eq!(reader.hold_history().expect("reads").len(), 2);
        let id = item_hold.id.clone();
        let twice = store.transact(move |tx| tx.lift_hold(&id, "operator"));
        assert!(matches!(twice, Err(StoreError::Invalid(_))));
        let missing = store.transact(|tx| tx.lift_hold("nope", "operator"));
        assert!(matches!(missing, Err(StoreError::NotFound(_))));
    }

    #[test]
    fn a_hold_needs_a_reason_an_author_and_a_known_project() {
        let temp = TempStore::new();
        let store = temp.store();
        let no_reason = store.transact(|tx| {
            tx.set_hold(NewHold {
                reason: " ".to_owned(),
                ..new_hold(HoldScope::Installation)
            })
        });
        assert!(matches!(no_reason, Err(StoreError::Invalid(_))));
        let no_author = store.transact(|tx| {
            tx.set_hold(NewHold {
                by: String::new(),
                ..new_hold(HoldScope::Installation)
            })
        });
        assert!(matches!(no_author, Err(StoreError::Invalid(_))));
        let unknown = store.transact(|tx| {
            tx.set_hold(new_hold(HoldScope::Project {
                project_id: "nope".to_owned(),
            }))
        });
        assert!(matches!(unknown, Err(StoreError::NotFound(_))));
    }

    #[test]
    fn holds_survive_a_restart() {
        let temp = TempStore::new();
        let path = temp.store().path().to_path_buf();
        let set = temp
            .store()
            .transact(|tx| tx.set_hold(new_hold(HoldScope::Installation)))
            .expect("commits");
        let mut temp = temp;
        temp.store.take();
        let reopened = crate::Store::open(&path).expect("reopens");
        let reader = reopened.reader().expect("opens");
        assert_eq!(reader.active_holds().expect("reads"), vec![set]);
        drop(reader);
        temp.store = Some(reopened);
    }
}
