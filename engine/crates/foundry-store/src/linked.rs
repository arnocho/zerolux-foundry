use std::collections::HashSet;

use serde_json::{Value, json};

use crate::error::{Result, StoreError};
use crate::model::{Item, ItemLink};
use crate::store::Reader;

/// Where an item's change lands, and which item says so.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedLanding {
    /// The branch the change lands on.
    pub branch: String,
    /// The item that records the branch when the item itself records none: the nearest item
    /// it is part of. `None` when the branch is the item's own.
    pub part_of: Option<Item>,
}

impl ResolvedLanding {
    /// The landing as the original item read shows it:
    /// `{ branch, from: { kind: "own" } | { kind: "part_of", item } }`.
    pub fn to_json(&self) -> Value {
        match &self.part_of {
            None => json!({ "branch": self.branch, "from": { "kind": "own" } }),
            Some(item) => json!({
                "branch": self.branch,
                "from": { "kind": "part_of", "item": item.to_json() },
            }),
        }
    }
}

/// The state of an item as a member of a work order or as something another item depends
/// on: `open`, `merged`, `ended`, `done` (a work order whose members are all closed) or
/// `unknown` (a cycle of links).
pub type MemberState = &'static str;

/// The items `item_id` is the `to` of through an active `part_of`: its members.
fn members_of(links: &[ItemLink], item_id: &str) -> Vec<Item> {
    links
        .iter()
        .filter(|link| link.kind == "part_of" && link.ended.is_none() && link.to.id == item_id)
        .map(|link| link.from.clone())
        .collect()
}

/// An open member keeps a work order open; otherwise a member in a cycle makes it unknown.
fn order_state(members: &[(Item, MemberState)]) -> MemberState {
    if members.iter().any(|(_, state)| *state == "open") {
        "open"
    } else if members.iter().any(|(_, state)| *state == "unknown") {
        "unknown"
    } else {
        "done"
    }
}

/// A work order: an item other items are part of.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkOrder {
    /// `open` while a member is open, `done` once every member merged, ended or is a done
    /// work order itself, `unknown` when a cycle of links leaves it undecided.
    pub state: MemberState,
    /// The members, in the order their links were recorded, each with its state.
    pub members: Vec<(Item, MemberState)>,
}

impl WorkOrder {
    /// The work order as the original item read shows it:
    /// `{ state, members: [{ item, state }] }`.
    pub fn to_json(&self) -> Value {
        let members: Vec<Value> = self
            .members
            .iter()
            .map(|(item, state)| json!({ "item": item.to_json(), "state": state }))
            .collect();
        json!({ "state": self.state, "members": members })
    }
}

impl Reader {
    /// The branch a run on `item` lands on, and where it came from: the branch the item
    /// records, else the branch of the nearest item it is part of, so the members of a work
    /// order land where the work order lands. `None` when nothing on the way records one.
    /// Two items at the nearest depth with different branches fail with
    /// [`StoreError::LandingUnresolved`]: picking one would be a guess.
    ///
    /// Follows `resolveItemLanding` in the workflow contract.
    pub fn resolve_landing(&self, item: &Item) -> Result<Option<ResolvedLanding>> {
        if let Some(own) = self.item_landing(&item.id)? {
            return Ok(Some(ResolvedLanding {
                branch: own.branch,
                part_of: None,
            }));
        }
        // Links are operator data and may form a cycle: each item is visited once.
        let mut visited: HashSet<String> = HashSet::from([item.id.clone()]);
        let mut frontier = self.next_depth(std::slice::from_ref(item), &mut visited)?;
        while !frontier.is_empty() {
            if let Some(landing) = self.landing_at_depth(item, &frontier)? {
                return Ok(Some(landing));
            }
            frontier = self.next_depth(&frontier, &mut visited)?;
        }
        Ok(None)
    }

    /// The items `item_id` is part of through an active link.
    fn parents_of(&self, item_id: &str) -> Result<Vec<Item>> {
        Ok(self
            .item_links(item_id)?
            .into_iter()
            .filter(|link| {
                link.kind == "part_of" && link.ended.is_none() && link.from.id == item_id
            })
            .map(|link| link.to)
            .collect())
    }

    /// The items the frontier is part of that the walk has not visited, marked visited.
    fn next_depth(&self, frontier: &[Item], visited: &mut HashSet<String>) -> Result<Vec<Item>> {
        let mut next = Vec::new();
        for child in frontier {
            for parent in self.parents_of(&child.id)? {
                if visited.insert(parent.id.clone()) {
                    next.push(parent);
                }
            }
        }
        Ok(next)
    }

    /// The one branch the items at this depth record, `None` when none does.
    fn landing_at_depth(&self, item: &Item, depth: &[Item]) -> Result<Option<ResolvedLanding>> {
        let mut found: Vec<(&Item, String)> = Vec::new();
        for parent in depth {
            if let Some(landing) = self.item_landing(&parent.id)? {
                found.push((parent, landing.branch));
            }
        }
        let Some((first, branch)) = found.first() else {
            return Ok(None);
        };
        if let Some((other, other_branch)) = found.iter().find(|(_, other)| other != branch) {
            return Err(StoreError::LandingUnresolved(format!(
                "Item '{}' is part of '{}', which lands on '{}', and of '{}', which lands on \
                 '{}'. Record the branch on '{}' itself.",
                item.key, first.key, branch, other.key, other_branch, item.key
            )));
        }
        Ok(Some(ResolvedLanding {
            branch: branch.clone(),
            part_of: Some((*first).clone()),
        }))
    }

    /// The work order `item` is, from `links` (the item's own links); `None` when no active
    /// `part_of` points at it. A work order's own merge or end does not close it: only its
    /// members do.
    ///
    /// Follows `readWorkOrder` in the workflow contract.
    pub fn work_order(&self, item: &Item, links: &[ItemLink]) -> Result<Option<WorkOrder>> {
        self.walk_work_order(&mut HashSet::new(), item, links)
    }

    /// `walking` holds the work orders being walked now: a member among them closes a cycle,
    /// which no fact resolves, so it reads `unknown`.
    fn walk_work_order(
        &self,
        walking: &mut HashSet<String>,
        item: &Item,
        links: &[ItemLink],
    ) -> Result<Option<WorkOrder>> {
        let found = members_of(links, &item.id);
        if found.is_empty() {
            return Ok(None);
        }
        walking.insert(item.id.clone());
        let mut members = Vec::with_capacity(found.len());
        for member in found {
            let state = if walking.contains(&member.id) {
                "unknown"
            } else {
                self.member_state(walking, &member)?
            };
            members.push((member, state));
        }
        walking.remove(&item.id);
        Ok(Some(WorkOrder {
            state: order_state(&members),
            members,
        }))
    }

    /// A member that is a work order itself has the state its own members give it; any
    /// other member is merged, ended (an end that holds) or open.
    fn member_state(&self, walking: &mut HashSet<String>, member: &Item) -> Result<MemberState> {
        let links = self.item_links(&member.id)?;
        if let Some(own) = self.walk_work_order(walking, member, &links)? {
            return Ok(own.state);
        }
        if self.item_merge(&member.id)?.is_some() {
            return Ok("merged");
        }
        if self.holding_item_end(&member.id)?.is_some() {
            return Ok("ended");
        }
        Ok("open")
    }

    /// Whether the item closed itself: its merge is recorded (`merged`) or its end holds
    /// (`ended`).
    pub(crate) fn own_close(&self, item_id: &str) -> Result<Option<MemberState>> {
        if self.item_merge(item_id)?.is_some() {
            return Ok(Some("merged"));
        }
        if self.holding_item_end(item_id)?.is_some() {
            return Ok(Some("ended"));
        }
        Ok(None)
    }

    /// The state of `item` as an item another one depends on: its own merge or end closes
    /// it, even when it is a work order with an open member; otherwise the member rule
    /// decides.
    ///
    /// Follows `readItemState` in the workflow contract.
    pub fn item_state(&self, item: &Item) -> Result<MemberState> {
        match self.own_close(&item.id)? {
            Some(state) => Ok(state),
            None => self.member_state(&mut HashSet::new(), item),
        }
    }

    /// The items `item_id` depends on through an active `depends_on` in `links`, in link
    /// order, each with its state. While one is `open` the item waits on it.
    ///
    /// Follows `readDependsOn` in the workflow contract.
    pub fn depends_on(
        &self,
        item_id: &str,
        links: &[ItemLink],
    ) -> Result<Vec<(Item, MemberState)>> {
        let mut dependencies = Vec::new();
        for link in links {
            if link.kind == "depends_on" && link.ended.is_none() && link.from.id == item_id {
                dependencies.push((link.to.clone(), self.item_state(&link.to)?));
            }
        }
        Ok(dependencies)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::facts::NewMerge;
    use crate::model::Act;
    use crate::store::Tx;
    use crate::store::testing::TempStore;

    const PROJECT: &str = "acme/widgets";

    fn link(tx: &Tx<'_>, from: &str, to: &str, kind: &str) -> Result<ItemLink> {
        Ok(tx.link_items(PROJECT, from, to, kind, Act::via("cli"))?.0)
    }

    fn merge(tx: &Tx<'_>, key: &str) -> Result<()> {
        tx.record_merge(
            PROJECT,
            key,
            NewMerge {
                change: format!("https://example.test/acme/widgets/pull/{key}"),
                commit: None,
                merged_at: "2026-01-02T10:00:00Z".to_owned(),
                via: "forge".to_owned(),
                from_run: None,
            },
        )?;
        Ok(())
    }

    #[test]
    fn a_member_lands_where_the_nearest_item_it_is_part_of_lands() {
        let temp = TempStore::new();
        let store = temp.store();
        store
            .transact(|tx| {
                // issue-1 is part of order-1, which is part of epic-1.
                link(tx, "issue-1", "order-1", "part_of")?;
                link(tx, "order-1", "epic-1", "part_of")?;
                tx.record_landing(PROJECT, "epic-1", "release", None)?;
                Ok(())
            })
            .expect("commits");
        let reader = store.reader().expect("opens");
        let item = |key: &str| {
            reader
                .find_item(PROJECT, key)
                .expect("reads")
                .expect("exists")
        };

        let far = reader
            .resolve_landing(&item("issue-1"))
            .expect("resolves")
            .expect("lands");
        assert_eq!(far.branch, "release");
        assert_eq!(
            far.part_of.as_ref().map(|item| item.key.as_str()),
            Some("epic-1")
        );
        assert_eq!(
            far.to_json()["from"]["item"]["key"],
            json!("epic-1"),
            "the read names the item that records the branch"
        );

        // The nearer item decides once it records a branch, and the item's own beats both.
        store
            .transact(|tx| {
                tx.record_landing(PROJECT, "order-1", "order-branch", None)
                    .map(|_| ())
            })
            .expect("commits");
        let near = reader
            .resolve_landing(&item("issue-1"))
            .expect("resolves")
            .expect("lands");
        assert_eq!(near.branch, "order-branch");
        store
            .transact(|tx| {
                tx.record_landing(PROJECT, "issue-1", "own", None)
                    .map(|_| ())
            })
            .expect("commits");
        let own = reader
            .resolve_landing(&item("issue-1"))
            .expect("resolves")
            .expect("lands");
        assert_eq!(
            own.to_json(),
            json!({ "branch": "own", "from": { "kind": "own" } })
        );
        assert_eq!(
            reader
                .resolve_landing(&item("epic-1"))
                .expect("resolves")
                .map(|l| l.branch),
            Some("release".to_owned())
        );
    }

    #[test]
    fn two_parents_that_disagree_leave_the_landing_unresolved() {
        let temp = TempStore::new();
        let store = temp.store();
        store
            .transact(|tx| {
                link(tx, "issue-1", "order-1", "part_of")?;
                link(tx, "issue-1", "order-2", "part_of")?;
                tx.record_landing(PROJECT, "order-1", "one", None)?;
                tx.record_landing(PROJECT, "order-2", "two", None)?;
                // A cycle among items that record nothing ends the walk with no branch.
                link(tx, "loop-1", "loop-2", "part_of")?;
                link(tx, "loop-2", "loop-1", "part_of")?;
                Ok(())
            })
            .expect("commits");
        let reader = store.reader().expect("opens");
        let item = |key: &str| {
            reader
                .find_item(PROJECT, key)
                .expect("reads")
                .expect("exists")
        };
        match reader.resolve_landing(&item("issue-1")) {
            Err(StoreError::LandingUnresolved(message)) => assert_eq!(
                message,
                "Item 'issue-1' is part of 'order-1', which lands on 'one', and of 'order-2', \
                 which lands on 'two'. Record the branch on 'issue-1' itself."
            ),
            other => panic!("expected an unresolved landing, got {other:?}"),
        }
        assert_eq!(
            reader.resolve_landing(&item("loop-1")).expect("resolves"),
            None
        );
    }

    #[test]
    fn a_work_order_is_open_until_every_member_is_closed() {
        let temp = TempStore::new();
        let store = temp.store();
        store
            .transact(|tx| {
                link(tx, "issue-1", "order-1", "part_of")?;
                link(tx, "issue-2", "order-1", "part_of")?;
                // A member that is a work order itself, with one open member.
                link(tx, "order-2", "order-1", "part_of")?;
                link(tx, "issue-3", "order-2", "part_of")?;
                merge(tx, "issue-1")?;
                Ok(())
            })
            .expect("commits");
        let reader = store.reader().expect("opens");
        let order = |key: &str| {
            let item = reader
                .find_item(PROJECT, key)
                .expect("reads")
                .expect("exists");
            let links = reader.item_links(&item.id).expect("reads");
            reader.work_order(&item, &links).expect("reads")
        };
        let states = |order: &WorkOrder| -> Vec<(String, MemberState)> {
            order
                .members
                .iter()
                .map(|(item, state)| (item.key.clone(), *state))
                .collect()
        };

        let open = order("order-1").expect("is a work order");
        assert_eq!(open.state, "open");
        assert_eq!(
            states(&open),
            vec![
                ("issue-1".to_owned(), "merged"),
                ("issue-2".to_owned(), "open"),
                ("order-2".to_owned(), "open"),
            ]
        );
        assert!(
            order("issue-1").is_none(),
            "nothing is part of a plain item"
        );

        store
            .transact(|tx| {
                let item = tx.find_item(PROJECT, "issue-2")?.expect("exists");
                tx.end_item(&item.id, "Not needed any more.", Act::via("cli"))?;
                merge(tx, "issue-3")?;
                // The work order's own merge does not count: its members decide.
                merge(tx, "order-2")?;
                Ok(())
            })
            .expect("commits");
        let done = order("order-1").expect("is a work order");
        assert_eq!(done.state, "done");
        assert_eq!(
            states(&done),
            vec![
                ("issue-1".to_owned(), "merged"),
                ("issue-2".to_owned(), "ended"),
                ("order-2".to_owned(), "done"),
            ]
        );
        assert_eq!(
            done.to_json()["members"][1]["item"]["key"],
            json!("issue-2")
        );
    }

    #[test]
    fn a_cycle_of_parts_reads_unknown_and_what_an_item_depends_on_has_a_state() {
        let temp = TempStore::new();
        let store = temp.store();
        store
            .transact(|tx| {
                link(tx, "a", "b", "part_of")?;
                link(tx, "b", "a", "part_of")?;
                link(tx, "issue-1", "issue-2", "depends_on")?;
                link(tx, "issue-1", "issue-3", "depends_on")?;
                link(tx, "issue-1", "order-1", "depends_on")?;
                link(tx, "issue-4", "order-1", "part_of")?;
                let ended = link(tx, "issue-1", "issue-5", "depends_on")?;
                tx.end_link(&ended.id, None, Act::via("cli"))?;
                merge(tx, "issue-2")?;
                // A work order another item depends on is closed by its own merge.
                merge(tx, "order-1")?;
                Ok(())
            })
            .expect("commits");
        let reader = store.reader().expect("opens");
        let item = |key: &str| {
            reader
                .find_item(PROJECT, key)
                .expect("reads")
                .expect("exists")
        };

        let a = item("a");
        let cycle = reader
            .work_order(&a, &reader.item_links(&a.id).expect("reads"))
            .expect("reads")
            .expect("is a work order");
        assert_eq!(cycle.state, "unknown");

        let one = item("issue-1");
        let dependencies = reader
            .depends_on(&one.id, &reader.item_links(&one.id).expect("reads"))
            .expect("reads");
        let read: Vec<(String, MemberState)> = dependencies
            .iter()
            .map(|(item, state)| (item.key.clone(), *state))
            .collect();
        assert_eq!(
            read,
            vec![
                ("issue-2".to_owned(), "merged"),
                ("issue-3".to_owned(), "open"),
                ("order-1".to_owned(), "merged"),
            ],
            "an ended link names nothing the item depends on"
        );
        assert_eq!(reader.item_state(&item("issue-4")).expect("reads"), "open");
    }
}
