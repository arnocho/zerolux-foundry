//! What is recorded on an item beside its runs: its change, the branch it lands on, its
//! merge, its links to other items and its ends. Also the notices sent for a run and the
//! uses of project identities.

use rusqlite::{OptionalExtension, Row, params};
use serde_json::{Value, json};

use crate::error::{EndBlocker, Result, StoreError};
use crate::model::{
    Act, Actor, FromRun, IdentityUse, Item, ItemEnd, ItemLink, ItemMerge, NewEvent, Run,
};
use crate::store::{Reader, Tx, new_id};

/// The kinds a link can have. Nothing in the store gives a kind any meaning.
pub const LINK_KINDS: [&str; 3] = ["depends_on", "part_of", "duplicate_of"];

/// SQL listing the statuses of a run that has not ended.
const LIVE: &str = "('pending', 'running', 'paused')";

/// The change (a pull request) an item's work proposes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ItemChange {
    /// The change as the forge names it; never parsed here.
    pub change: String,
    /// When it was recorded.
    pub recorded_at: String,
    /// The run and node that recorded it.
    pub from_run: Option<FromRun>,
}

/// The branch an item's change lands on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ItemLanding {
    /// The branch.
    pub branch: String,
    /// When it was recorded.
    pub recorded_at: String,
    /// The run and node that recorded it.
    pub from_run: Option<FromRun>,
}

/// A merge to record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewMerge {
    /// The change that merged.
    pub change: String,
    /// The merge commit, when known.
    pub commit: Option<String>,
    /// When it merged.
    pub merged_at: String,
    /// The surface that reported it (`forge`, `cli`...).
    pub via: String,
    /// The run and node that reported it.
    pub from_run: Option<FromRun>,
}

/// SQL for the steps of an item and every run below them, as a recursive `tree(id)`. With
/// `through`, only the steps that started no later than that run.
///
/// Follows `runTree` in the workflow contract.
fn run_tree(item: &str, through: Option<&str>) -> String {
    let not_after = match through {
        None => String::new(),
        Some(run) => format!(
            " AND NOT EXISTS (SELECT 1 FROM runs f WHERE f.id = {run}
                AND (s.started_at > f.started_at
                     OR (s.started_at = f.started_at AND s.seq > f.seq)))"
        ),
    };
    format!(
        "WITH RECURSIVE tree(id) AS (
           SELECT s.id FROM runs s WHERE s.item_id = {item} AND s.observer = 0{not_after}
           UNION SELECT c.id FROM runs c JOIN tree t ON c.parent_run_id = t.id
         )"
    )
}

fn end_row(row: &Row<'_>) -> rusqlite::Result<ItemEnd> {
    Ok(ItemEnd {
        id: row.get("id")?,
        item_id: row.get("item_id")?,
        reason: row.get("reason")?,
        act: Act {
            at: Some(row.get("created_at")?),
            via: row.get("via")?,
            by: Actor::from_columns(row.get("by_declared")?, row.get("by_user")?),
            from_run: FromRun::from_columns(row.get("from_run")?, row.get("from_node")?),
        },
    })
}

const LINKS_SELECT: &str = "SELECT l.*, f.project_key AS from_project_key, f.key AS from_key,
        f.title AS from_title, t.project_key AS to_project_key, t.key AS to_key,
        t.title AS to_title
   FROM item_links l
   JOIN items f ON f.id = l.from_item
   JOIN items t ON t.id = l.to_item";

fn link_row(row: &Row<'_>) -> rusqlite::Result<ItemLink> {
    let ended_at: Option<String> = row.get("ended_at")?;
    let ended = match ended_at {
        None => None,
        Some(at) => Some(Act {
            at: Some(at),
            via: row
                .get::<_, Option<String>>("ended_via")?
                .unwrap_or_default(),
            by: Actor::from_columns(row.get("ended_by_declared")?, row.get("ended_by_user")?),
            from_run: FromRun::from_columns(
                row.get("ended_from_run")?,
                row.get("ended_from_node")?,
            ),
        }),
    };
    Ok(ItemLink {
        id: row.get("id")?,
        kind: row.get("kind")?,
        from: Item {
            id: row.get("from_item")?,
            project_key: row.get("from_project_key")?,
            key: row.get("from_key")?,
            title: row.get("from_title")?,
        },
        to: Item {
            id: row.get("to_item")?,
            project_key: row.get("to_project_key")?,
            key: row.get("to_key")?,
            title: row.get("to_title")?,
        },
        act: Act {
            at: Some(row.get("created_at")?),
            via: row.get("via")?,
            by: Actor::from_columns(row.get("by_declared")?, row.get("by_user")?),
            from_run: FromRun::from_columns(row.get("from_run")?, row.get("from_node")?),
        },
        ended,
    })
}

impl Reader {
    /// The change recorded on an item.
    pub fn item_change(&self, item_id: &str) -> Result<Option<ItemChange>> {
        Ok(self
            .conn
            .query_row(
                "SELECT change, recorded_at, from_run, from_node FROM item_changes
                  WHERE item_id = ?1",
                params![item_id],
                |row| {
                    Ok(ItemChange {
                        change: row.get(0)?,
                        recorded_at: row.get(1)?,
                        from_run: FromRun::from_columns(row.get(2)?, row.get(3)?),
                    })
                },
            )
            .optional()?)
    }

    /// The branch recorded for an item's change to land on.
    pub fn item_landing(&self, item_id: &str) -> Result<Option<ItemLanding>> {
        Ok(self
            .conn
            .query_row(
                "SELECT branch, recorded_at, from_run, from_node FROM item_landings
                  WHERE item_id = ?1",
                params![item_id],
                |row| {
                    Ok(ItemLanding {
                        branch: row.get(0)?,
                        recorded_at: row.get(1)?,
                        from_run: FromRun::from_columns(row.get(2)?, row.get(3)?),
                    })
                },
            )
            .optional()?)
    }

    /// The merge recorded on an item.
    pub fn item_merge(&self, item_id: &str) -> Result<Option<ItemMerge>> {
        Ok(self
            .conn
            .query_row(
                "SELECT change, merge_commit, merged_at, recorded_at, via, from_run, from_node
                   FROM item_merges WHERE item_id = ?1",
                params![item_id],
                |row| {
                    Ok(ItemMerge {
                        change: row.get(0)?,
                        commit: row.get(1)?,
                        merged_at: row.get(2)?,
                        recorded_at: row.get(3)?,
                        via: row.get(4)?,
                        from_run: FromRun::from_columns(row.get(5)?, row.get(6)?),
                    })
                },
            )
            .optional()?)
    }

    /// Every link from or to the item, ended ones included, in recording order.
    pub fn item_links(&self, item_id: &str) -> Result<Vec<ItemLink>> {
        let mut statement = self.conn.prepare_cached(&format!(
            "{LINKS_SELECT} WHERE l.from_item = ?1 OR l.to_item = ?1 ORDER BY l.seq"
        ))?;
        let rows = statement.query_map(params![item_id], link_row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    fn link(&self, link_id: &str) -> Result<Option<ItemLink>> {
        Ok(self
            .conn
            .query_row(
                &format!("{LINKS_SELECT} WHERE l.id = ?1"),
                params![link_id],
                link_row,
            )
            .optional()?)
    }

    /// The steps of an item and every run below them, in the order they started.
    pub fn item_tree(&self, item_id: &str) -> Result<Vec<Run>> {
        let mut statement = self.conn.prepare_cached(&format!(
            "{} SELECT r.* FROM runs r JOIN tree t ON t.id = r.id ORDER BY r.started_at, r.seq",
            run_tree("?1", None)
        ))?;
        let rows = statement.query_map(params![item_id], crate::runs::run_row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Every end recorded on an item, oldest first, whether it still holds or not.
    pub fn item_ends(&self, item_id: &str) -> Result<Vec<ItemEnd>> {
        let mut statement = self
            .conn
            .prepare_cached("SELECT * FROM item_ends WHERE item_id = ?1 ORDER BY seq")?;
        let rows = statement.query_map(params![item_id], end_row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// The newest end of an item while it holds, or `None`.
    ///
    /// An end holds until work starts on the item again: a step in the item's tree the end
    /// did not see, a run claimed again since (a resume), a run still live, or a start of a
    /// step that waits on the item. Runs and starts that only observe the item open nothing.
    /// Follows `getHoldingItemEnd` in the workflow contract and
    /// `readHoldingItemEnd` in the workflow contract. One difference:
    /// a start held by a hold has its role here, so a held start of a step opens the end
    /// like a queued one; the original held starts have no role yet and open nothing.
    pub fn holding_item_end(&self, item_id: &str) -> Result<Option<ItemEnd>> {
        let tree = run_tree("e.item_id", None);
        let end = self
            .conn
            .query_row(
                &format!(
                    "SELECT e.* FROM item_ends e
                      WHERE e.item_id = ?1
                        AND NOT EXISTS (
                          {tree}
                          SELECT 1 FROM runs n JOIN tree t ON t.id = n.id
                           WHERE NOT EXISTS (
                             SELECT 1 FROM item_end_runs k
                              WHERE k.end_id = e.id AND k.run_id = n.id
                                AND k.claim_seq IS n.claim_seq))
                        AND NOT EXISTS (
                          {tree}
                          SELECT 1 FROM runs n JOIN tree t ON t.id = n.id
                           WHERE n.status IN {LIVE})
                      ORDER BY e.seq DESC LIMIT 1"
                ),
                params![item_id],
                end_row,
            )
            .optional()?;
        if end.is_some() && self.waiting_step_start(item_id)?.is_some() {
            return Ok(None);
        }
        Ok(end)
    }

    /// The first start of a step that waits on the item (queued or held), by queue order.
    fn waiting_step_start(&self, item_id: &str) -> Result<Option<String>> {
        Ok(self
            .conn
            .query_row(
                "SELECT id FROM starts
                  WHERE item_id = ?1 AND status IN ('queued', 'held') AND observer = 0
                  ORDER BY position LIMIT 1",
                params![item_id],
                |row| row.get(0),
            )
            .optional()?)
    }

    /// The first work on the item that is still active or waiting: a live step on it or
    /// below one of its steps, a waiting start of a step, an open ask. `None` when the item
    /// is at rest.
    ///
    /// Follows `blockerOf` in the workflow contract. Legacy also names
    /// an open wait; a waiting run is paused here, so the first rule names it.
    pub fn end_blocker(&self, item_id: &str) -> Result<Option<EndBlocker>> {
        let live = self
            .conn
            .query_row(
                &format!(
                    "{} SELECT r.id, r.status FROM runs r JOIN tree t ON t.id = r.id
                      WHERE r.status IN {LIVE} ORDER BY r.started_at, r.seq LIMIT 1",
                    run_tree("?1", None)
                ),
                params![item_id],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
            )
            .optional()?;
        if let Some((run_id, status)) = live {
            return Ok(Some(EndBlocker::Run { run_id, status }));
        }
        if let Some(start_id) = self.waiting_step_start(item_id)? {
            return Ok(Some(EndBlocker::QueuedStart { start_id }));
        }
        let ask: Option<String> = self
            .conn
            .query_row(
                "SELECT id FROM asks WHERE item_id = ?1 AND closed_as IS NULL ORDER BY seq LIMIT 1",
                params![item_id],
                |row| row.get(0),
            )
            .optional()?;
        Ok(ask.map(|id| EndBlocker::OpenAsk {
            ask_ref: format!("ask:{id}"),
        }))
    }

    /// Whether a notice with this key was already sent to this destination for the run.
    pub fn notice_sent(&self, run_id: &str, destination: &str, key: &str) -> Result<bool> {
        Ok(self.conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM notices
                             WHERE run_id = ?1 AND destination = ?2 AND key = ?3)",
            params![run_id, destination, key],
            |row| row.get(0),
        )?)
    }

    /// The latest use of each identity of a project, by name.
    pub fn identity_uses(&self, project_id: &str) -> Result<Vec<IdentityUse>> {
        let mut statement = self.conn.prepare_cached(
            "SELECT u.project_id, u.name, u.run_id, u.node, u.used_at FROM identity_uses u
              WHERE u.project_id = ?1
                AND u.id = (SELECT MAX(l.id) FROM identity_uses l
                             WHERE l.project_id = u.project_id AND l.name = u.name)
              ORDER BY u.name",
        )?;
        let rows = statement.query_map(params![project_id], |row| {
            Ok(IdentityUse {
                project_id: row.get(0)?,
                name: row.get(1)?,
                run_id: row.get(2)?,
                node: row.get(3)?,
                used_at: row.get(4)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }
}

impl Tx<'_> {
    /// Record the change proposed for an item, writing the item on first use. Recording
    /// again replaces it: a new pull request takes the old one's place. Journals
    /// `item_change_recorded`.
    pub fn record_change(
        &self,
        project_key: &str,
        key: &str,
        change: &str,
        from_run: Option<&FromRun>,
    ) -> Result<ItemChange> {
        let item = self.ensure_item(project_key, key)?;
        self.conn.execute(
            "INSERT INTO item_changes (item_id, change, from_run, from_node, recorded_at)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT (item_id) DO UPDATE SET change = excluded.change,
               from_run = excluded.from_run, from_node = excluded.from_node,
               recorded_at = excluded.recorded_at",
            params![
                item.id,
                change,
                from_run.map(|from| from.run_id.as_str()),
                from_run.map(|from| from.node_path.as_str()),
                self.now()
            ],
        )?;
        self.append_event(
            self.item_event("item_change_recorded", &item.id, from_run)
                .data(json!({ "change": change })),
        )?;
        self.item_change(&item.id)?
            .ok_or_else(|| StoreError::not_found(format!("the change of item '{key}'")))
    }

    /// Record the branch an item's change lands on, writing the item on first use.
    /// Recording again replaces it. Journals `item_landing_recorded`.
    pub fn record_landing(
        &self,
        project_key: &str,
        key: &str,
        branch: &str,
        from_run: Option<&FromRun>,
    ) -> Result<ItemLanding> {
        let item = self.ensure_item(project_key, key)?;
        self.conn.execute(
            "INSERT INTO item_landings (item_id, branch, from_run, from_node, recorded_at)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT (item_id) DO UPDATE SET branch = excluded.branch,
               from_run = excluded.from_run, from_node = excluded.from_node,
               recorded_at = excluded.recorded_at",
            params![
                item.id,
                branch,
                from_run.map(|from| from.run_id.as_str()),
                from_run.map(|from| from.node_path.as_str()),
                self.now()
            ],
        )?;
        self.append_event(
            self.item_event("item_landing_recorded", &item.id, from_run)
                .data(json!({ "branch": branch })),
        )?;
        self.item_landing(&item.id)?
            .ok_or_else(|| StoreError::not_found(format!("the landing branch of item '{key}'")))
    }

    /// Record that an item's change merged. Written once: a second report returns the first
    /// with `false`. `None` when the project has no item under the key, because a merge never
    /// creates an item. Journals `item_merge_recorded` when it wrote.
    pub fn record_merge(
        &self,
        project_key: &str,
        key: &str,
        merge: NewMerge,
    ) -> Result<Option<(ItemMerge, bool)>> {
        let Some(item) = self.find_item(project_key, key)? else {
            return Ok(None);
        };
        let merged_at = self.at(Some(&merge.merged_at))?;
        let written = self.conn.execute(
            "INSERT INTO item_merges
               (item_id, change, merge_commit, merged_at, via, from_run, from_node, recorded_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8) ON CONFLICT (item_id) DO NOTHING",
            params![
                item.id,
                merge.change,
                merge.commit,
                merged_at,
                merge.via,
                merge.from_run.as_ref().map(|from| from.run_id.as_str()),
                merge.from_run.as_ref().map(|from| from.node_path.as_str()),
                self.now()
            ],
        )? == 1;
        if written {
            self.append_event(
                self.item_event("item_merge_recorded", &item.id, merge.from_run.as_ref())
                    .data(json!({ "change": merge.change, "commit": merge.commit })),
            )?;
        }
        let read = self
            .item_merge(&item.id)?
            .ok_or_else(|| StoreError::not_found(format!("the merge of item '{key}'")))?;
        Ok(Some((read, written)))
    }

    /// Record a link from the item `from_key` names to the one `to_key` names, both in
    /// `project_key` and each written on first use. An active link of the same kind between
    /// the same two items in the same direction is returned as it is, with `false`.
    /// Journals `item_linked` when it wrote.
    pub fn link_items(
        &self,
        project_key: &str,
        from_key: &str,
        to_key: &str,
        kind: &str,
        act: Act,
    ) -> Result<(ItemLink, bool)> {
        if !LINK_KINDS.contains(&kind) {
            return Err(StoreError::invalid(format!(
                "'{kind}' is not a link kind; a link is one of {}",
                LINK_KINDS.join(", ")
            )));
        }
        let from = self.ensure_item(project_key, from_key)?;
        let to = self.ensure_item(project_key, to_key)?;
        if from.id == to.id {
            return Err(StoreError::invalid(format!(
                "Item '{from_key}' cannot be linked to itself."
            )));
        }
        let active: Option<String> = self
            .conn
            .query_row(
                "SELECT id FROM item_links
                  WHERE from_item = ?1 AND to_item = ?2 AND kind = ?3 AND ended_at IS NULL",
                params![from.id, to.id, kind],
                |row| row.get(0),
            )
            .optional()?;
        if let Some(id) = active {
            let link = self
                .link(&id)?
                .ok_or_else(|| StoreError::not_found(format!("link {id}")))?;
            return Ok((link, false));
        }
        let id = new_id();
        let at = self.at(act.at.as_deref())?;
        self.conn.execute(
            "INSERT INTO item_links
               (id, from_item, to_item, kind, by_declared, by_user, via, from_run, from_node,
                created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            params![
                id,
                from.id,
                to.id,
                kind,
                Actor::declared(act.by.as_ref()),
                Actor::user(act.by.as_ref()),
                act.via,
                act.from_run.as_ref().map(|from| from.run_id.as_str()),
                act.from_run.as_ref().map(|from| from.node_path.as_str()),
                at
            ],
        )?;
        self.append_event(
            self.item_event("item_linked", &from.id, act.from_run.as_ref())
                .data(json!({ "linkId": id, "kind": kind, "to": to.id })),
        )?;
        let link = self
            .link(&id)?
            .ok_or_else(|| StoreError::not_found(format!("link {id}")))?;
        Ok((link, true))
    }

    /// End a link. With `project_key`, a link from an item of another project is refused
    /// and not ended. Journals `item_link_ended`.
    pub fn end_link(&self, link_id: &str, project_key: Option<&str>, act: Act) -> Result<ItemLink> {
        let link = self
            .link(link_id)?
            .ok_or_else(|| StoreError::not_found(format!("link {link_id}")))?;
        if let Some(project_key) = project_key
            && link.from.project_key != project_key
        {
            return Err(StoreError::invalid(format!(
                "Link '{link_id}' is not a link of project '{project_key}'."
            )));
        }
        if link.ended.is_some() {
            return Err(StoreError::invalid(format!(
                "Link '{link_id}' has already ended."
            )));
        }
        let at = self.at(act.at.as_deref())?;
        self.conn.execute(
            "UPDATE item_links SET ended_by_declared = ?2, ended_by_user = ?3, ended_via = ?4,
                    ended_from_run = ?5, ended_from_node = ?6, ended_at = ?7
              WHERE id = ?1 AND ended_at IS NULL",
            params![
                link_id,
                Actor::declared(act.by.as_ref()),
                Actor::user(act.by.as_ref()),
                act.via,
                act.from_run.as_ref().map(|from| from.run_id.as_str()),
                act.from_run.as_ref().map(|from| from.node_path.as_str()),
                at
            ],
        )?;
        self.append_event(
            self.item_event("item_link_ended", &link.from.id, act.from_run.as_ref())
                .data(json!({ "linkId": link_id })),
        )?;
        self.link(link_id)?
            .ok_or_else(|| StoreError::not_found(format!("link {link_id}")))
    }

    /// The operator ends an item. Refused with [`StoreError::EndRefused`], and nothing is
    /// written, while anything on the item is active or waiting. Journals `item_ended`.
    ///
    /// Follows `recordItemEnd` in the workflow contract.
    pub fn end_item(&self, item_id: &str, reason: &str, act: Act) -> Result<ItemEnd> {
        if reason.trim().is_empty() {
            return Err(StoreError::invalid("An end needs a reason."));
        }
        let item = self
            .item(item_id)?
            .ok_or_else(|| StoreError::not_found(format!("item {item_id}")))?;
        if let Some(blocker) = self.end_blocker(item_id)? {
            return Err(StoreError::EndRefused {
                key: item.key,
                blocker,
            });
        }
        self.insert_end(item_id, reason, act, None)
    }

    /// Record the end a run's finishing outcome declares on its item, in the transaction
    /// that completes the run. Nothing refuses it. It sees the steps up to the finishing run
    /// only: a step started after it is newer work, which opens the end, as does a step
    /// still live or one waiting on the item. Journals `item_ended` on the run.
    ///
    /// Follows `recordCompletedRunEnd` in the workflow contract.
    pub fn end_item_from_run(&self, run_id: &str, reason: &str, node: &str) -> Result<ItemEnd> {
        let run = self.require_run(run_id)?;
        let Some(item_id) = run.item_id else {
            return Err(StoreError::invalid(format!(
                "Run '{run_id}' ended its item but has no item; an end belongs to an item"
            )));
        };
        let act = Act {
            at: None,
            via: "engine".to_owned(),
            by: None,
            from_run: Some(FromRun {
                run_id: run_id.to_owned(),
                node_path: node.to_owned(),
            }),
        };
        self.insert_end(&item_id, reason, act, Some(run_id))
    }

    /// Write an end and copy the runs it sees, each with the claim it has now.
    fn insert_end(
        &self,
        item_id: &str,
        reason: &str,
        act: Act,
        through: Option<&str>,
    ) -> Result<ItemEnd> {
        let id = new_id();
        let at = self.at(act.at.as_deref())?;
        self.conn.execute(
            "INSERT INTO item_ends
               (id, item_id, reason, by_declared, by_user, via, from_run, from_node, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                id,
                item_id,
                reason,
                Actor::declared(act.by.as_ref()),
                Actor::user(act.by.as_ref()),
                act.via,
                act.from_run.as_ref().map(|from| from.run_id.as_str()),
                act.from_run.as_ref().map(|from| from.node_path.as_str()),
                at
            ],
        )?;
        let copy = format!(
            "{} INSERT INTO item_end_runs (end_id, run_id, claim_seq)
                SELECT ?1, r.id, r.claim_seq FROM runs r JOIN tree t ON t.id = r.id",
            run_tree("?2", through.map(|_| "?3"))
        );
        match through {
            None => self.conn.execute(&copy, params![id, item_id])?,
            Some(run_id) => self.conn.execute(&copy, params![id, item_id, run_id])?,
        };
        let event = NewEvent {
            run_id: through.map(str::to_owned),
            item_id: Some(item_id.to_owned()),
            at: Some(at),
            ..NewEvent::new("item_ended")
        };
        self.append_event(event.data(json!({ "endId": id, "via": act.via, "reason": reason })))?;
        self.conn
            .query_row(
                "SELECT * FROM item_ends WHERE id = ?1",
                params![id],
                end_row,
            )
            .optional()?
            .ok_or_else(|| StoreError::not_found(format!("end {id}")))
    }

    /// Note that a notice with this key was sent to this destination for a run. Returns
    /// whether this call recorded it: `false` means it was already sent. Journals
    /// `attention_notice_sent` when it recorded.
    pub fn record_notice(
        &self,
        run_id: &str,
        destination: &str,
        key: &str,
        baseline: bool,
    ) -> Result<bool> {
        let written = self.conn.execute(
            "INSERT INTO notices (run_id, destination, key, baseline, sent_at)
             VALUES (?1, ?2, ?3, ?4, ?5) ON CONFLICT (run_id, destination, key) DO NOTHING",
            params![
                run_id,
                destination,
                key,
                if baseline { "true" } else { "false" },
                self.now()
            ],
        )? == 1;
        if written {
            self.append_event(
                NewEvent::new("attention_notice_sent")
                    .run(run_id)
                    .data(json!({
                        "destination": destination,
                        "key": key,
                        "baseline": baseline,
                    })),
            )?;
        }
        Ok(written)
    }

    /// Note that a node received a project identity. The value never comes here. Journals
    /// `identity_used` on the run.
    pub fn record_identity_use(
        &self,
        project_id: &str,
        name: &str,
        run_id: &str,
        node: &str,
    ) -> Result<IdentityUse> {
        let used_at = self.now().to_owned();
        self.conn.execute(
            "INSERT INTO identity_uses (project_id, name, run_id, node, used_at)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![project_id, name, run_id, node, used_at],
        )?;
        self.append_event(
            NewEvent::new("identity_used")
                .run(run_id)
                .node(node)
                .data(json!({ "projectId": project_id, "name": name })),
        )?;
        Ok(IdentityUse {
            project_id: project_id.to_owned(),
            name: name.to_owned(),
            run_id: run_id.to_owned(),
            node: node.to_owned(),
            used_at,
        })
    }

    /// An event about an item, on the run it was made from when there is one.
    fn item_event(&self, kind: &str, item_id: &str, from_run: Option<&FromRun>) -> NewEvent {
        NewEvent {
            run_id: from_run.map(|from| from.run_id.clone()),
            item_id: Some(item_id.to_owned()),
            node: from_run.map(|from| from.node_path.clone()),
            ..NewEvent::new(kind)
        }
    }
}

/// The facts of a link as the original item read shows it from one of its two items:
/// `{ id, kind, direction, other, at, via, by, fromRun, ended }`.
pub(crate) fn link_json(link: &ItemLink, item_id: &str) -> Value {
    let outgoing = link.from.id == item_id;
    let other = if outgoing { &link.to } else { &link.from };
    let mut fields = link.act.fields_json();
    fields.insert("id".to_owned(), json!(link.id));
    fields.insert("kind".to_owned(), json!(link.kind));
    fields.insert(
        "direction".to_owned(),
        json!(if outgoing { "outgoing" } else { "incoming" }),
    );
    fields.insert("other".to_owned(), other.to_json());
    fields.insert(
        "ended".to_owned(),
        link.ended
            .as_ref()
            .map_or(Value::Null, |ended| Value::Object(ended.fields_json())),
    );
    Value::Object(fields)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{NewAsk, NewRun, NewStart, RunEnd, RunStatus, StartCause, StartStatus};
    use crate::store::testing::TempStore;

    const PROJECT: &str = "acme/widgets";

    fn run_on(tx: &Tx<'_>, item_id: &str, workflow: &str, end: Option<RunStatus>) -> Result<Run> {
        let run = tx.create_run(NewRun {
            item_id: Some(item_id.to_owned()),
            workflow: workflow.to_owned(),
            inputs: json!({}),
            ..NewRun::default()
        })?;
        tx.claim_run(&run.id, Value::Null)?;
        if let Some(status) = end {
            tx.end_run(&run.id, RunEnd::new(status))?;
        }
        tx.require_run(&run.id)
    }

    #[test]
    fn a_change_and_a_landing_are_replaced_and_a_merge_is_written_once() {
        let temp = TempStore::new();
        let store = temp.store();
        let item_id = store
            .transact(|tx| {
                let from = FromRun {
                    run_id: "r1".to_owned(),
                    node_path: "open".to_owned(),
                };
                tx.record_change(
                    PROJECT,
                    "issue-1",
                    "https://example.test/pull/1",
                    Some(&from),
                )?;
                let change =
                    tx.record_change(PROJECT, "issue-1", "https://example.test/pull/2", None)?;
                assert_eq!(change.change, "https://example.test/pull/2");
                assert_eq!(change.from_run, None);
                tx.record_landing(PROJECT, "issue-1", "main", None)?;
                let landing = tx.record_landing(PROJECT, "issue-1", "release", Some(&from))?;
                assert_eq!(landing.branch, "release");
                assert_eq!(landing.from_run, Some(from));
                let merge = |commit: &str| NewMerge {
                    change: "https://example.test/pull/2".to_owned(),
                    commit: Some(commit.to_owned()),
                    merged_at: "2026-12-11T10:50:10Z".to_owned(),
                    via: "forge".to_owned(),
                    from_run: None,
                };
                let (first, written) = tx
                    .record_merge(PROJECT, "issue-1", merge("abc"))?
                    .expect("an item");
                assert!(written);
                let (second, written) = tx
                    .record_merge(PROJECT, "issue-1", merge("def"))?
                    .expect("an item");
                assert!(!written);
                assert_eq!(first, second);
                assert_eq!(first.merged_at, "2026-12-11T10:50:10.000Z");
                assert_eq!(tx.record_merge(PROJECT, "issue-9", merge("abc"))?, None);
                Ok(tx.find_item(PROJECT, "issue-1")?.expect("an item").id)
            })
            .expect("commits");
        let reader = store.reader().expect("opens");
        assert_eq!(
            reader
                .item_change(&item_id)
                .expect("reads")
                .map(|change| change.change),
            Some("https://example.test/pull/2".to_owned())
        );
        assert_eq!(
            reader
                .item_landing(&item_id)
                .expect("reads")
                .map(|landing| landing.branch),
            Some("release".to_owned())
        );
        let merge = reader
            .item_merge(&item_id)
            .expect("reads")
            .expect("a merge");
        assert_eq!(merge.commit.as_deref(), Some("abc"));
        assert_eq!(merge.to_json()["at"], "2026-12-11T10:50:10.000Z");
        assert_eq!(reader.item_change("nope").expect("reads"), None);
        assert_eq!(reader.item_landing("nope").expect("reads"), None);
        assert_eq!(reader.item_merge("nope").expect("reads"), None);
    }

    #[test]
    fn a_link_is_recorded_once_while_active_and_reads_from_both_ends() {
        let temp = TempStore::new();
        let store = temp.store();
        let (link, again, ended, relinked) = store
            .transact(|tx| {
                let act = || Act::via("cli").by_declared("operator");
                let (link, created) =
                    tx.link_items(PROJECT, "issue-2", "issue-1", "depends_on", act())?;
                assert!(created);
                let (again, created) =
                    tx.link_items(PROJECT, "issue-2", "issue-1", "depends_on", act())?;
                assert!(!created);
                let ended = tx.end_link(&link.id, Some(PROJECT), Act::via("api"))?;
                let (relinked, created) =
                    tx.link_items(PROJECT, "issue-2", "issue-1", "depends_on", act())?;
                assert!(created);
                Ok((link, again, ended, relinked))
            })
            .expect("commits");
        assert_eq!(link, again);
        assert_eq!(
            ended.ended.as_ref().map(|act| act.via.as_str()),
            Some("api")
        );
        assert_ne!(relinked.id, link.id);

        let reader = store.reader().expect("opens");
        let from = reader.item_links(&link.from.id).expect("reads");
        assert_eq!(from.len(), 2);
        let seen_from = link_json(&from[1], &link.from.id);
        assert_eq!(seen_from["direction"], "outgoing");
        assert_eq!(seen_from["other"]["key"], "issue-1");
        assert_eq!(seen_from["by"], json!({ "declared": "operator" }));
        assert_eq!(seen_from["ended"], Value::Null);
        let seen_to = link_json(&from[0], &link.to.id);
        assert_eq!(seen_to["direction"], "incoming");
        assert_eq!(seen_to["other"]["key"], "issue-2");
        assert_eq!(seen_to["ended"]["via"], "api");
        assert_eq!(reader.item_links(&link.to.id).expect("reads").len(), 2);

        let id = link.id.clone();
        let twice = store.transact(move |tx| tx.end_link(&id, None, Act::via("api")));
        assert!(matches!(twice, Err(StoreError::Invalid(_))));
        let id = relinked.id.clone();
        let outside =
            store.transact(move |tx| tx.end_link(&id, Some("acme/gears"), Act::via("api")));
        assert!(matches!(outside, Err(StoreError::Invalid(_))));
        let missing = store.transact(|tx| tx.end_link("nope", None, Act::via("api")));
        assert!(matches!(missing, Err(StoreError::NotFound(_))));
        let to_itself = store.transact(|tx| {
            tx.link_items(PROJECT, "issue-1", "issue-1", "part_of", Act::via("cli"))
        });
        assert!(matches!(to_itself, Err(StoreError::Invalid(_))));
        let unknown_kind = store
            .transact(|tx| tx.link_items(PROJECT, "issue-1", "issue-2", "blocks", Act::via("cli")));
        assert!(matches!(unknown_kind, Err(StoreError::Invalid(_))));
    }

    #[test]
    fn the_operators_end_is_refused_while_work_is_active_or_waiting() {
        let temp = TempStore::new();
        let store = temp.store();
        let (item_id, live) = store
            .transact(|tx| {
                let item = tx.ensure_item(PROJECT, "issue-1")?;
                let live = run_on(tx, &item.id, "build", None)?;
                Ok((item.id, live.id))
            })
            .expect("commits");
        let end = |store: &crate::Store| {
            let item_id = item_id.clone();
            store.transact(move |tx| {
                tx.end_item(
                    &item_id,
                    "not needed any more",
                    Act::via("cli").by_declared("operator"),
                )
            })
        };
        match end(store) {
            Err(StoreError::EndRefused { key, blocker }) => {
                assert_eq!(key, "issue-1");
                assert_eq!(
                    blocker,
                    EndBlocker::Run {
                        run_id: live.clone(),
                        status: "running".to_owned()
                    }
                );
                assert_eq!(blocker.to_json()["kind"], "run");
            }
            other => panic!("expected a refusal, got {other:?}"),
        }
        // The run completes and leaves an ask; a start of the next step waits.
        let (start_id, ask_id) = {
            let item_id = item_id.clone();
            store
                .transact(move |tx| {
                    tx.end_run(&live, RunEnd::new(RunStatus::Completed))?;
                    let asks = tx.open_asks_for_run(
                        &live,
                        vec![NewAsk {
                            question: "Ship it?".to_owned(),
                            context: String::new(),
                            options: vec![crate::model::AskOption {
                                id: "yes".to_owned(),
                                label: None,
                                does: "Ships.".to_owned(),
                                cost: "None.".to_owned(),
                            }],
                            recommendation: None,
                            no_recommendation: Some("Either is fine.".to_owned()),
                            artifacts: Vec::new(),
                        }],
                    )?;
                    let start = tx.record_start(NewStart {
                        item_id: Some(item_id.clone()),
                        ..NewStart::new("check", StartCause::Manual, StartStatus::Queued)
                    })?;
                    Ok((start.id, asks[0].id.clone()))
                })
                .expect("commits")
        };
        match end(store) {
            Err(StoreError::EndRefused { blocker, .. }) => {
                assert_eq!(
                    blocker,
                    EndBlocker::QueuedStart {
                        start_id: start_id.clone()
                    }
                );
            }
            other => panic!("expected a refusal, got {other:?}"),
        }
        store
            .transact(move |tx| {
                tx.decide_start(&start_id, crate::StartDecision::new(StartStatus::Dropped))
            })
            .expect("commits");
        match end(store) {
            Err(StoreError::EndRefused { blocker, .. }) => {
                assert_eq!(
                    blocker,
                    EndBlocker::OpenAsk {
                        ask_ref: format!("ask:{ask_id}")
                    }
                );
            }
            other => panic!("expected a refusal, got {other:?}"),
        }
        store
            .transact(move |tx| tx.withdraw_ask(&ask_id, Act::via("cli")))
            .expect("commits");
        let ended = end(store).expect("ends");
        assert_eq!(ended.reason, "not needed any more");
        assert_eq!(ended.to_json()["kind"], "ended");
        assert_eq!(ended.to_json()["by"], json!({ "declared": "operator" }));
        assert_eq!(ended.to_json()["fromRun"], Value::Null);
        let reader = store.reader().expect("opens");
        assert_eq!(
            reader.holding_item_end(&item_id).expect("reads"),
            Some(ended.clone())
        );
        assert_eq!(reader.item_ends(&item_id).expect("reads"), vec![ended]);
        assert_eq!(reader.end_blocker(&item_id).expect("reads"), None);

        let no_reason = {
            let item_id = item_id.clone();
            store.transact(move |tx| tx.end_item(&item_id, " ", Act::via("cli")))
        };
        assert!(matches!(no_reason, Err(StoreError::Invalid(_))));
    }

    #[test]
    fn an_end_holds_until_work_starts_again() {
        let temp = TempStore::new();
        let store = temp.store();
        let (item_id, first) = store
            .transact(|tx| {
                let item = tx.ensure_item(PROJECT, "issue-1")?;
                let first = run_on(tx, &item.id, "plan", Some(RunStatus::Failed))?;
                tx.end_item(&item.id, "abandoned", Act::via("cli"))?;
                Ok((item.id, first.id))
            })
            .expect("commits");
        let reader = store.reader().expect("opens");
        let holds = || reader.holding_item_end(&item_id).expect("reads").is_some();
        assert!(holds());

        // An observer's run and an observer's waiting start open nothing.
        {
            let item_id = item_id.clone();
            store
                .transact(move |tx| {
                    let watcher = tx.create_run(NewRun {
                        item_id: Some(item_id.clone()),
                        workflow: "watch".to_owned(),
                        observer: true,
                        inputs: json!({}),
                        ..NewRun::default()
                    })?;
                    tx.claim_run(&watcher.id, Value::Null)?;
                    tx.record_start(NewStart {
                        item_id: Some(item_id.clone()),
                        observer: true,
                        ..NewStart::new("watch", StartCause::Manual, StartStatus::Queued)
                    })?;
                    Ok(())
                })
                .expect("commits");
        }
        assert!(holds());

        // A waiting start of a step opens it; dropped, the end holds again.
        let start_id = {
            let item_id = item_id.clone();
            store
                .transact(move |tx| {
                    Ok(tx
                        .record_start(NewStart {
                            item_id: Some(item_id.clone()),
                            ..NewStart::new("plan", StartCause::Manual, StartStatus::Held)
                        })?
                        .id)
                })
                .expect("commits")
        };
        assert!(!holds());
        store
            .transact(move |tx| {
                tx.decide_start(&start_id, crate::StartDecision::new(StartStatus::Dropped))
            })
            .expect("commits");
        assert!(holds());

        // A resume of a run the end saw opens it: live while it runs, claimed anew after.
        {
            let first = first.clone();
            store
                .transact(move |tx| tx.resume_run(&first, Value::Null))
                .expect("commits");
        }
        assert!(!holds());
        store
            .transact(move |tx| tx.end_run(&first, RunEnd::new(RunStatus::Completed)))
            .expect("commits");
        assert!(!holds());
    }

    #[test]
    fn a_finishing_outcome_ends_the_item_and_sees_the_steps_up_to_its_run() {
        let temp = TempStore::new();
        let store = temp.store();
        let (item_id, end) = store
            .transact(|tx| {
                let item = tx.ensure_item(PROJECT, "issue-1")?;
                run_on(tx, &item.id, "plan", Some(RunStatus::Completed))?;
                let close = run_on(tx, &item.id, "close", None)?;
                // A sub-run of the finishing run, created while it runs: the end sees it.
                let child = tx.create_run(NewRun {
                    parent_run_id: Some(close.id.clone()),
                    workflow: "sub".to_owned(),
                    inputs: json!({}),
                    ..NewRun::default()
                })?;
                tx.claim_run(&child.id, Value::Null)?;
                tx.end_run(&child.id, RunEnd::new(RunStatus::Completed))?;
                tx.end_run(&close.id, RunEnd::new(RunStatus::Completed))?;
                let end = tx.end_item_from_run(&close.id, "duplicate of another issue", "close")?;
                Ok((item.id, end))
            })
            .expect("commits");
        assert_eq!(end.act.via, "engine");
        assert_eq!(end.act.by, None);
        assert_eq!(end.to_json()["fromRun"]["nodePath"], "close");
        let reader = store.reader().expect("opens");
        assert_eq!(reader.item_tree(&item_id).expect("reads").len(), 3);
        assert_eq!(reader.holding_item_end(&item_id).expect("reads"), Some(end));

        // A step started after the finishing run is newer work: the end no longer holds,
        // even once that step has ended.
        {
            let item_id = item_id.clone();
            store
                .transact(move |tx| run_on(tx, &item_id, "plan", Some(RunStatus::Completed)))
                .expect("commits");
        }
        assert_eq!(reader.holding_item_end(&item_id).expect("reads"), None);
        let no_item = store.transact(|tx| {
            let run = tx.create_run(NewRun {
                workflow: "sweep".to_owned(),
                inputs: json!({}),
                ..NewRun::default()
            })?;
            tx.end_item_from_run(&run.id, "done", "close")
        });
        assert!(matches!(no_item, Err(StoreError::Invalid(_))));
    }

    #[test]
    fn a_notice_is_sent_once_and_identity_uses_keep_the_latest() {
        let temp = TempStore::new();
        let store = temp.store();
        store
            .transact(|tx| {
                assert!(tx.record_notice("r1", "tracker:acme/widgets", "terminal:0", true)?);
                assert!(!tx.record_notice("r1", "tracker:acme/widgets", "terminal:0", true)?);
                assert!(tx.record_notice("r1", "tracker:acme/widgets", "ask:1", false)?);
                tx.record_identity_use("p1", "deploy-key", "r1", "push")?;
                tx.record_identity_use("p1", "deploy-key", "r2", "push")?;
                tx.record_identity_use("p1", "registry", "r1", "publish")?;
                tx.record_identity_use("p2", "deploy-key", "r3", "push")?;
                Ok(())
            })
            .expect("commits");
        let reader = store.reader().expect("opens");
        assert!(
            reader
                .notice_sent("r1", "tracker:acme/widgets", "terminal:0")
                .expect("reads")
        );
        assert!(
            !reader
                .notice_sent("r2", "tracker:acme/widgets", "terminal:0")
                .expect("reads")
        );
        let uses = reader.identity_uses("p1").expect("reads");
        let latest: Vec<(&str, &str)> = uses
            .iter()
            .map(|used| (used.name.as_str(), used.run_id.as_str()))
            .collect();
        assert_eq!(latest, [("deploy-key", "r2"), ("registry", "r1")]);
        let sent: Vec<String> = reader
            .run_events_of("r1", &["attention_notice_sent"])
            .expect("reads")
            .into_iter()
            .map(|event| event.data["key"].as_str().unwrap_or_default().to_owned())
            .collect();
        assert_eq!(sent, ["terminal:0", "ask:1"]);
    }
}
