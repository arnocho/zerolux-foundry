//! Opening the store: one SQLite file in WAL mode, a single writer on its own thread, and
//! read handles on connections of their own.
//!
//! Every state transition is a closure run by [`Writer::transact`]: it executes on the writer
//! thread inside one `BEGIN IMMEDIATE` transaction, so a transition is all there or not at
//! all, and two transitions never interleave. Readers never wait for the writer (WAL).

use std::ops::Deref;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::thread::JoinHandle;
use std::time::Duration;

use rusqlite::types::Type;
use rusqlite::{Connection, OpenFlags, Row, Transaction, TransactionBehavior};
use serde_json::Value;

use crate::clock;
use crate::error::{Result, StoreError};
use crate::schema;

/// How long a connection waits for a lock before giving up.
const BUSY_TIMEOUT: Duration = Duration::from_secs(10);

enum Job {
    Run(Box<dyn FnOnce(&Reader) + Send + 'static>),
    Stop,
}

/// The engine's memory: the database file, its writer thread and the folder of stream files
/// next to it.
pub struct Store {
    path: PathBuf,
    streams: PathBuf,
    writer: Writer,
    thread: Option<JoinHandle<()>>,
}

/// The handle every write goes through. Cheap to clone and safe to share between threads;
/// all clones feed the same writer thread.
#[derive(Clone)]
pub struct Writer {
    jobs: mpsc::Sender<Job>,
}

/// Read access over one connection: every typed read of the store is a method of this type.
///
/// A `Reader` is `Send` but not `Sync`: give each thread its own with [`Store::reader`].
pub struct Reader {
    pub(crate) conn: Connection,
    pub(crate) streams: PathBuf,
}

/// One write transaction on the writer thread. It reads through [`Reader`] (and sees its own
/// writes), and adds every typed write.
pub struct Tx<'a> {
    reader: &'a Reader,
    now: String,
}

impl Deref for Tx<'_> {
    type Target = Reader;

    fn deref(&self) -> &Reader {
        self.reader
    }
}

impl Tx<'_> {
    /// The instant of this transaction: every row it writes without a time of its own is
    /// stamped with it.
    pub fn now(&self) -> &str {
        &self.now
    }

    /// `at` when given, else the transaction's instant.
    pub(crate) fn at(&self, at: Option<&str>) -> Result<String> {
        match at {
            None => Ok(self.now.clone()),
            Some(text) => clock::normalize(text)
                .ok_or_else(|| StoreError::invalid(format!("'{text}' is not a time"))),
        }
    }
}

impl Store {
    /// Check the offline marker without opening a writer or running migrations.
    pub fn is_imported(path: &Path) -> Result<bool> {
        let c = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        c.busy_timeout(BUSY_TIMEOUT)?;
        Ok(c.query_row(
            "SELECT EXISTS(SELECT 1 FROM sync_marks WHERE key='history:imported')",
            [],
            |row| row.get(0),
        )?)
    }
    /// Open the database at `path`, creating it and its folder when missing, bring its schema
    /// up to date and start the writer thread.
    pub fn open(path: impl AsRef<Path>) -> Result<Store> {
        let path = path.as_ref().to_path_buf();
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)?;
        }
        let streams = streams_dir(&path);
        let conn = Connection::open(&path)?;
        conn.busy_timeout(BUSY_TIMEOUT)?;
        // WAL lets readers go on while the writer commits; NORMAL keeps commits durable
        // across a process crash, which is the failure the engine recovers from.
        let _mode: String = conn.query_row("PRAGMA journal_mode = WAL", [], |row| row.get(0))?;
        conn.execute_batch("PRAGMA synchronous = NORMAL; PRAGMA foreign_keys = ON;")?;
        schema::migrate(&conn)?;
        let reader = Reader {
            conn,
            streams: streams.clone(),
        };
        let (jobs, queue) = mpsc::channel::<Job>();
        let thread = std::thread::Builder::new()
            .name("foundry-store-writer".to_owned())
            .spawn(move || {
                for job in queue {
                    match job {
                        Job::Run(run) => run(&reader),
                        Job::Stop => break,
                    }
                }
            })?;
        Ok(Store {
            path,
            streams,
            writer: Writer { jobs },
            thread: Some(thread),
        })
    }

    /// The handle writes go through.
    pub fn writer(&self) -> Writer {
        self.writer.clone()
    }

    /// A new read handle on a connection of its own.
    pub fn reader(&self) -> Result<Reader> {
        let conn = Connection::open_with_flags(
            &self.path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        conn.busy_timeout(BUSY_TIMEOUT)?;
        Ok(Reader {
            conn,
            streams: self.streams.clone(),
        })
    }

    /// The database file.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The folder that holds one JSONL file per node attempt.
    pub fn streams_dir(&self) -> &Path {
        &self.streams
    }

    /// Run one transition; see [`Writer::transact`].
    pub fn transact<T, F>(&self, transition: F) -> Result<T>
    where
        T: Send + 'static,
        F: FnOnce(&Tx<'_>) -> Result<T> + Send + 'static,
    {
        self.writer.transact(transition)
    }
}

impl Drop for Store {
    fn drop(&mut self) {
        // Transitions already queued run first; a handle used after this gets `WriterGone`.
        let _ = self.writer.jobs.send(Job::Stop);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// The folder of stream files that belongs to the database at `path`.
fn streams_dir(path: &Path) -> PathBuf {
    let mut name = path
        .file_name()
        .map(|name| name.to_os_string())
        .unwrap_or_default();
    name.push(".streams");
    path.with_file_name(name)
}

impl Writer {
    /// Run `transition` as one transaction on the writer thread and return what it returns.
    /// When it returns an error, or panics, nothing it wrote is kept.
    ///
    /// The call blocks until the transaction has committed. From async code, call it from a
    /// blocking task.
    pub fn transact<T, F>(&self, transition: F) -> Result<T>
    where
        T: Send + 'static,
        F: FnOnce(&Tx<'_>) -> Result<T> + Send + 'static,
    {
        let (reply, answer) = mpsc::sync_channel::<Result<T>>(1);
        let job = Job::Run(Box::new(move |reader: &Reader| {
            // The caller may have gone away; the transition still ran.
            let _ = reply.send(run_transaction(reader, transition));
        }));
        self.jobs.send(job).map_err(|_| StoreError::WriterGone)?;
        answer.recv().map_err(|_| StoreError::WriterGone)?
    }
}

fn run_transaction<T>(reader: &Reader, transition: impl FnOnce(&Tx<'_>) -> Result<T>) -> Result<T> {
    let transaction = Transaction::new_unchecked(&reader.conn, TransactionBehavior::Immediate)?;
    let tx = Tx {
        reader,
        now: clock::now(),
    };
    // A panic must not take the writer thread, and every later transition, down with it.
    match catch_unwind(AssertUnwindSafe(|| transition(&tx))) {
        Ok(Ok(value)) => {
            transaction.commit()?;
            Ok(value)
        }
        Ok(Err(error)) => {
            let _ = transaction.rollback();
            Err(error)
        }
        Err(_) => {
            let _ = transaction.rollback();
            Err(StoreError::invalid(
                "a transition panicked; nothing it wrote was kept",
            ))
        }
    }
}

impl Reader {
    /// Run `read` on one snapshot of the database, so a read made of several queries does
    /// not see a transition half way. Inside a write transaction it simply runs.
    pub fn snapshot<T>(&self, read: impl FnOnce(&Reader) -> Result<T>) -> Result<T> {
        if !self.conn.is_autocommit() {
            return read(self);
        }
        let transaction = self.conn.unchecked_transaction()?;
        let value = read(self);
        // Nothing was written: ending the transaction either way only releases the snapshot.
        let _ = transaction.finish();
        value
    }

    /// The schema version of the database this handle reads.
    pub fn schema_version(&self) -> Result<i64> {
        schema::current_version(&self.conn)
    }
}

/// A fresh UUID v4, the form of every id the store draws itself.
pub(crate) fn new_id() -> String {
    uuid::Uuid::new_v4().to_string()
}

/// A JSON column of `row`, parsed; `None` for SQL NULL.
pub(crate) fn json_col(row: &Row<'_>, name: &str) -> rusqlite::Result<Option<Value>> {
    let text: Option<String> = row.get(name)?;
    match text {
        None => Ok(None),
        Some(text) => serde_json::from_str(&text).map(Some).map_err(|error| {
            rusqlite::Error::FromSqlConversionFailure(0, Type::Text, Box::new(error))
        }),
    }
}

/// A JSON column that is never NULL.
pub(crate) fn json_col_required(row: &Row<'_>, name: &str) -> rusqlite::Result<Value> {
    Ok(json_col(row, name)?.unwrap_or(Value::Null))
}

/// A stored value that failed its own check, as a row-mapping error.
pub(crate) fn bad_column(error: StoreError) -> rusqlite::Error {
    rusqlite::Error::FromSqlConversionFailure(0, Type::Text, Box::new(error))
}

/// `value` as the text a JSON column stores.
pub(crate) fn json_text(value: &Value) -> String {
    value.to_string()
}

/// `value` as the text a nullable JSON column stores.
pub(crate) fn json_text_opt(value: Option<&Value>) -> Option<String> {
    value.filter(|value| !value.is_null()).map(Value::to_string)
}

#[cfg(test)]
pub(crate) mod testing {
    //! A store in a folder of its own, removed when the test ends.

    use std::path::PathBuf;

    use super::Store;

    /// A store under a fresh temporary folder.
    pub(crate) struct TempStore {
        pub(crate) store: Option<Store>,
        pub(crate) dir: PathBuf,
    }

    impl TempStore {
        pub(crate) fn new() -> TempStore {
            let dir = std::env::temp_dir().join(format!("foundry-store-{}", super::new_id()));
            let store = Store::open(dir.join("foundry.db")).expect("the store opens");
            TempStore {
                store: Some(store),
                dir,
            }
        }

        pub(crate) fn store(&self) -> &Store {
            self.store.as_ref().expect("the store is open")
        }
    }

    impl Drop for TempStore {
        fn drop(&mut self) {
            // Close the writer before removing its files.
            self.store.take();
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::testing::TempStore;
    use super::*;
    use crate::model::NewProject;

    fn project(key: &str) -> NewProject {
        NewProject {
            key: key.to_owned(),
            name: key.to_owned(),
            default_cwd: "/work/source".to_owned(),
            ..NewProject::default()
        }
    }

    #[test]
    fn a_transition_commits_and_a_reader_sees_it() {
        let temp = TempStore::new();
        let store = temp.store();
        let written = store
            .transact(|tx| tx.upsert_project(project("acme/widgets")))
            .expect("commits");
        let reader = store.reader().expect("opens");
        assert_eq!(
            reader.project(&written.id).expect("reads"),
            Some(written.clone())
        );
        assert_eq!(
            reader.schema_version().expect("reads"),
            schema::SCHEMA_VERSION
        );
    }

    #[test]
    fn a_failed_transition_keeps_nothing() {
        let temp = TempStore::new();
        let store = temp.store();
        let outcome: Result<()> = store.transact(|tx| {
            tx.upsert_project(project("acme/widgets"))?;
            Err(StoreError::invalid("changed my mind"))
        });
        assert!(matches!(outcome, Err(StoreError::Invalid(_))));
        let reader = store.reader().expect("opens");
        assert!(reader.projects().expect("reads").is_empty());
    }

    #[test]
    fn a_panicking_transition_keeps_nothing_and_the_writer_lives() {
        let temp = TempStore::new();
        let store = temp.store();
        let outcome: Result<()> = store.transact(|tx| {
            tx.upsert_project(project("acme/widgets"))?;
            panic!("a bug in a transition");
        });
        assert!(matches!(outcome, Err(StoreError::Invalid(_))));
        let later = store
            .transact(|tx| tx.upsert_project(project("acme/gears")))
            .expect("the writer still serves");
        let reader = store.reader().expect("opens");
        assert_eq!(reader.projects().expect("reads"), vec![later]);
    }

    #[test]
    fn a_reader_cannot_write() {
        let temp = TempStore::new();
        let reader = temp.store().reader().expect("opens");
        assert!(reader.conn.execute("DELETE FROM projects", []).is_err());
    }

    #[test]
    fn writers_on_many_threads_are_serialized() {
        let temp = TempStore::new();
        let store = temp.store();
        let threads: Vec<_> = (0..8)
            .map(|n| {
                let writer = store.writer();
                std::thread::spawn(move || {
                    writer.transact(move |tx| tx.upsert_project(project(&format!("acme/p{n}"))))
                })
            })
            .collect();
        for thread in threads {
            thread.join().expect("joins").expect("commits");
        }
        let reader = store.reader().expect("opens");
        assert_eq!(reader.projects().expect("reads").len(), 8);
    }

    #[test]
    fn a_handle_outliving_its_store_reports_the_writer_gone() {
        let temp = TempStore::new();
        let writer = temp.store().writer();
        drop(temp);
        let outcome = writer.transact(|tx| tx.upsert_project(project("acme/late")));
        assert!(matches!(outcome, Err(StoreError::WriterGone)));
    }

    #[test]
    fn the_stream_folder_sits_next_to_the_database() {
        assert_eq!(
            streams_dir(Path::new("/data/foundry.db")),
            PathBuf::from("/data/foundry.db.streams")
        );
    }
}
