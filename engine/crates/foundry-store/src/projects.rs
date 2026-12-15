//! Projects and items.

use rusqlite::{OptionalExtension, Row, params};

use crate::error::{Result, StoreError};
use crate::model::{Item, NewEvent, NewProject, Project};
use crate::store::{Reader, Tx, new_id};

const PROJECT_COLUMNS: &str =
    "id, key, name, repository_url, default_cwd, default_branch, created_at, updated_at";
const ITEM_COLUMNS: &str = "id, project_key, key, title";

fn project_row(row: &Row<'_>) -> rusqlite::Result<Project> {
    Ok(Project {
        id: row.get("id")?,
        key: row.get("key")?,
        name: row.get("name")?,
        repository_url: row.get("repository_url")?,
        default_cwd: row.get("default_cwd")?,
        default_branch: row.get("default_branch")?,
        created_at: row.get("created_at")?,
        updated_at: row.get("updated_at")?,
    })
}

pub(crate) fn item_row(row: &Row<'_>) -> rusqlite::Result<Item> {
    Ok(Item {
        id: row.get("id")?,
        project_key: row.get("project_key")?,
        key: row.get("key")?,
        title: row.get("title")?,
    })
}

/// The longest key an item can have.
const ITEM_KEY_MAX_LENGTH: usize = 200;

/// Refuse a key the store cannot hold. The engine gives a key no meaning and never parses it.
///
/// Follows `assertItemKey` in the workflow contract.
fn check_item_key(key: &str) -> Result<()> {
    let length = key.chars().count();
    if (1..=ITEM_KEY_MAX_LENGTH).contains(&length) {
        Ok(())
    } else {
        Err(StoreError::invalid(format!(
            "An item key must be 1 to {ITEM_KEY_MAX_LENGTH} characters."
        )))
    }
}

impl Reader {
    /// The project with this id.
    pub fn project(&self, id: &str) -> Result<Option<Project>> {
        Ok(self
            .conn
            .query_row(
                &format!("SELECT {PROJECT_COLUMNS} FROM projects WHERE id = ?1"),
                params![id],
                project_row,
            )
            .optional()?)
    }

    /// The project filed under this key (`owner/repo`).
    pub fn project_by_key(&self, key: &str) -> Result<Option<Project>> {
        Ok(self
            .conn
            .query_row(
                &format!("SELECT {PROJECT_COLUMNS} FROM projects WHERE key = ?1"),
                params![key],
                project_row,
            )
            .optional()?)
    }

    /// Every project, oldest first.
    pub fn projects(&self) -> Result<Vec<Project>> {
        let mut statement = self.conn.prepare(&format!(
            "SELECT {PROJECT_COLUMNS} FROM projects ORDER BY created_at, id"
        ))?;
        let rows = statement.query_map([], project_row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// The item with this id.
    pub fn item(&self, id: &str) -> Result<Option<Item>> {
        Ok(self
            .conn
            .query_row(
                &format!("SELECT {ITEM_COLUMNS} FROM items WHERE id = ?1"),
                params![id],
                item_row,
            )
            .optional()?)
    }

    /// The item `key` names in the project `project_key`.
    pub fn find_item(&self, project_key: &str, key: &str) -> Result<Option<Item>> {
        Ok(self
            .conn
            .query_row(
                &format!("SELECT {ITEM_COLUMNS} FROM items WHERE project_key = ?1 AND key = ?2"),
                params![project_key, key],
                item_row,
            )
            .optional()?)
    }

    /// The packs with a run on an item, by project key, each list sorted.
    ///
    /// Follows `listItemPacks` in the workflow contract.
    pub fn item_packs(&self) -> Result<Vec<(String, Vec<String>)>> {
        let mut statement = self.conn.prepare(
            "SELECT DISTINCT i.project_key, r.pack
               FROM runs r JOIN items i ON i.id = r.item_id
              WHERE r.pack IS NOT NULL
              ORDER BY i.project_key, r.pack",
        )?;
        let rows = statement.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?;
        let mut packs: Vec<(String, Vec<String>)> = Vec::new();
        for row in rows {
            let (project, pack) = row?;
            match packs.last_mut() {
                Some((last, list)) if *last == project => list.push(pack),
                _ => packs.push((project, vec![pack])),
            }
        }
        Ok(packs)
    }
}

impl Tx<'_> {
    /// Register a project, or update the one already filed under its key. Its id never
    /// changes once given.
    pub fn upsert_project(&self, project: NewProject) -> Result<Project> {
        if project.key.trim().is_empty() {
            return Err(StoreError::invalid("a project needs a key"));
        }
        let now = self.now().to_owned();
        match self.project_by_key(&project.key)? {
            Some(known) => {
                self.conn.execute(
                    "UPDATE projects SET name = ?1, repository_url = ?2, default_cwd = ?3,
                            default_branch = ?4, updated_at = ?5
                      WHERE id = ?6",
                    params![
                        project.name,
                        project.repository_url,
                        project.default_cwd,
                        project.default_branch,
                        now,
                        known.id
                    ],
                )?;
                self.project(&known.id)?
                    .ok_or_else(|| StoreError::not_found(format!("project {}", known.id)))
            }
            None => {
                let id = project.id.unwrap_or_else(new_id);
                self.conn.execute(
                    "INSERT INTO projects
                       (id, key, name, repository_url, default_cwd, default_branch,
                        created_at, updated_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7)",
                    params![
                        id,
                        project.key,
                        project.name,
                        project.repository_url,
                        project.default_cwd,
                        project.default_branch,
                        now
                    ],
                )?;
                self.append_event(
                    NewEvent::new("project_registered")
                        .data(serde_json::json!({ "projectId": id, "key": project.key })),
                )?;
                self.project(&id)?
                    .ok_or_else(|| StoreError::not_found(format!("project {id}")))
            }
        }
    }

    /// The item `key` names in the project `project_key`, written on first use. Naming it
    /// again is the same item.
    pub fn ensure_item(&self, project_key: &str, key: &str) -> Result<Item> {
        check_item_key(key)?;
        if let Some(item) = self.find_item(project_key, key)? {
            return Ok(item);
        }
        let id = new_id();
        self.conn.execute(
            "INSERT INTO items (id, project_key, key, created_at) VALUES (?1, ?2, ?3, ?4)",
            params![id, project_key, key, self.now()],
        )?;
        Ok(Item {
            id,
            project_key: project_key.to_owned(),
            key: key.to_owned(),
            title: None,
        })
    }

    /// Set the title of the item `key` names, writing the item on first use. Setting it
    /// again replaces it.
    pub fn set_item_title(&self, project_key: &str, key: &str, title: &str) -> Result<Item> {
        let item = self.ensure_item(project_key, key)?;
        self.conn.execute(
            "UPDATE items SET title = ?1 WHERE id = ?2",
            params![title, item.id],
        )?;
        Ok(Item {
            title: Some(title.to_owned()),
            ..item
        })
    }
}

impl Reader {
    /// Items to visit on a tracker pass, oldest first.
    pub fn project_items(&self, project_key: &str) -> Result<Vec<Item>> {
        let mut stmt = self.conn.prepare_cached(&format!(
            "SELECT {ITEM_COLUMNS} FROM items WHERE project_key=?1 ORDER BY rowid"
        ))?;
        let rows = stmt.query_map([project_key], item_row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Time of a successful poll, a delivery or a failed attempt.
    pub fn sync_mark(&self, key: &str) -> Result<Option<String>> {
        Ok(self
            .conn
            .query_row("SELECT at FROM sync_marks WHERE key=?1", [key], |r| {
                r.get(0)
            })
            .optional()?)
    }
}

impl Tx<'_> {
    /// Save a synchronization timestamp. Keys contain identifiers only.
    pub fn mark_sync(&self, key: &str, at: &str) -> Result<()> {
        self.conn.execute("INSERT INTO sync_marks(key,at) VALUES (?1,?2) ON CONFLICT(key) DO UPDATE SET at=excluded.at",params![key,at])?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::testing::TempStore;

    fn widgets() -> NewProject {
        NewProject {
            key: "acme/widgets".to_owned(),
            name: "acme/widgets".to_owned(),
            repository_url: Some("https://example.test/acme/widgets.git".to_owned()),
            default_cwd: "/work/widgets".to_owned(),
            ..NewProject::default()
        }
    }

    #[test]
    fn a_project_is_registered_once_and_updated_after() {
        let temp = TempStore::new();
        let store = temp.store();
        let first = store
            .transact(|tx| tx.upsert_project(widgets()))
            .expect("registers");
        let second = store
            .transact(|tx| {
                tx.upsert_project(NewProject {
                    default_branch: Some("main".to_owned()),
                    ..widgets()
                })
            })
            .expect("updates");
        assert_eq!(first.id, second.id);
        assert_eq!(second.default_branch.as_deref(), Some("main"));
        let reader = store.reader().expect("opens");
        assert_eq!(reader.projects().expect("lists").len(), 1);
        assert_eq!(
            reader.project_by_key("acme/widgets").expect("reads"),
            Some(second)
        );
        assert_eq!(reader.project("nope").expect("reads"), None);
    }

    #[test]
    fn an_item_is_written_on_first_use_and_found_after() {
        let temp = TempStore::new();
        let store = temp.store();
        let (first, again, titled) = store
            .transact(|tx| {
                let first = tx.ensure_item("acme/widgets", "issue-42")?;
                let again = tx.ensure_item("acme/widgets", "issue-42")?;
                let titled = tx.set_item_title("acme/widgets", "issue-42", "Export: array")?;
                Ok((first, again, titled))
            })
            .expect("commits");
        assert_eq!(first, again);
        assert_eq!(titled.title.as_deref(), Some("Export: array"));
        let reader = store.reader().expect("opens");
        assert_eq!(reader.item(&first.id).expect("reads"), Some(titled.clone()));
        assert_eq!(
            reader.find_item("acme/widgets", "issue-42").expect("reads"),
            Some(titled)
        );
        assert_eq!(
            reader.find_item("acme/widgets", "issue-43").expect("reads"),
            None
        );
    }

    #[test]
    fn an_empty_or_overlong_key_names_no_item() {
        let temp = TempStore::new();
        let store = temp.store();
        let empty = store.transact(|tx| tx.ensure_item("acme/widgets", ""));
        assert!(matches!(empty, Err(StoreError::Invalid(_))));
        let long = store.transact(|tx| tx.ensure_item("acme/widgets", &"k".repeat(201)));
        assert!(matches!(long, Err(StoreError::Invalid(_))));
        let fits = store.transact(|tx| tx.ensure_item("acme/widgets", &"k".repeat(200)));
        assert!(fits.is_ok());
    }

    #[test]
    fn item_packs_lists_each_pack_once_per_project() {
        let temp = TempStore::new();
        let store = temp.store();
        store
            .transact(|tx| {
                let item = tx.ensure_item("acme/widgets", "issue-1")?;
                for (workflow, pack) in [
                    ("plan", Some("software")),
                    ("build", Some("software")),
                    ("hand", None),
                ] {
                    tx.create_run(crate::model::NewRun {
                        item_id: Some(item.id.clone()),
                        workflow: workflow.to_owned(),
                        pack: pack.map(str::to_owned),
                        inputs: serde_json::json!({}),
                        ..crate::model::NewRun::default()
                    })?;
                }
                Ok(())
            })
            .expect("commits");
        let reader = store.reader().expect("opens");
        assert_eq!(
            reader.item_packs().expect("reads"),
            vec![("acme/widgets".to_owned(), vec!["software".to_owned()])]
        );
    }
}
