use super::*;
use axum::{
    body::{Body, to_bytes},
    http::Request,
};
use std::collections::BTreeMap;
use tower::ServiceExt;

pub(super) async fn read(api: Api, url: &str) -> Result<Value> {
    let req = Request::builder()
        .uri(url)
        .header("host", "localhost")
        .body(Body::empty())?;
    let res = api.router(None).oneshot(req).await?;
    ensure!(
        res.status().is_success(),
        "Report unavailable ({})",
        res.status()
    );
    Ok(serde_json::from_slice(
        &to_bytes(res.into_body(), 32 * 1024 * 1024).await?,
    )?)
}
#[derive(Default)]
struct Totals {
    runs: u64,
    tokens_in: i64,
    tokens_out: i64,
    turns: i64,
    duration: i64,
    attempts: u64,
    unknown: u64,
}
impl Totals {
    fn add(&mut self, run: &db::Run, attempts: &[db::NodeAttempt]) {
        self.runs += 1;
        self.attempts += attempts.len() as u64;
        if run.usage.tokens_in.is_none() || run.usage.tokens_out.is_none() {
            self.unknown += 1
        }
        self.tokens_in += run.usage.tokens_in.unwrap_or(0);
        self.tokens_out += run.usage.tokens_out.unwrap_or(0);
        self.turns += attempts.iter().filter_map(|a| a.num_turns).sum::<i64>();
        if let (Some(a), Some(b)) = (
            db::clock::to_unix_ms(&run.started_at),
            run.completed_at.as_deref().and_then(db::clock::to_unix_ms),
        ) {
            self.duration += (b - a).max(0);
        }
    }
    fn value(&self) -> Value {
        json!({"runs":self.runs,"attempts":self.attempts,"tokensIn":self.tokens_in,"tokensOut":self.tokens_out,"turns":self.turns,"durationMs":self.duration,"unknownUsage":self.unknown})
    }
}
pub(super) fn metrics(e: &Engine, p: &db::Project, compare: Option<&str>) -> Result<Value> {
    let cutoff = compare
        .map(|s| db::clock::normalize(s).context("Expected a date or RFC 3339 timestamp"))
        .transpose()?;
    let mut totals: BTreeMap<String, [Totals; 2]> = BTreeMap::new();
    let r = e.store.reader()?;
    for item in r.project_items(&p.key)? {
        for run in r.item_runs(&item.id)? {
            let i = usize::from(cutoff.as_ref().is_some_and(|s| run.started_at >= *s));
            let attempts = r.node_attempts(&run.id)?;
            totals.entry(run.workflow.clone()).or_default()[i].add(&run, &attempts)
        }
    }
    let stages = totals
        .into_iter()
        .map(|(name, [before, after])| {
            if cutoff.is_none() {
                json!({"workflow":name,"total":before.value()})
            } else {
                json!({"workflow":name,"before":before.value(),"after":after.value()})
            }
        })
        .collect::<Vec<_>>();
    Ok(json!({"project":p.key,"compare":cutoff,"stages":stages}))
}
pub(super) fn backup(home: &Home) -> Result<Value> {
    use rusqlite::{Connection, OpenFlags};
    let conn = Connection::open_with_flags(&home.db, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let dir = home.root.join("backups");
    fs::create_dir_all(&dir)?;
    let lock = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.join("backup.lock"))?;
    lock.lock()?;
    let id = uuid::Uuid::new_v4();
    let tmp = dir.join(format!("{id}.part"));
    let target = dir.join(format!("{id}.db"));
    let mut dest = Connection::open(&tmp)?;
    rusqlite::backup::Backup::new(&conn, &mut dest)?.run_to_completion(
        128,
        std::time::Duration::from_millis(5),
        None,
    )?;
    let ok: String = dest.query_row("PRAGMA quick_check", [], |row| row.get(0))?;
    ensure!(ok == "ok", "Backup failed integrity check");
    let count: i64 = dest.query_row("SELECT COUNT(*) FROM events", [], |r| r.get(0))?;
    drop(dest);
    fs::rename(tmp, &target)?;
    let mut previous = Vec::new();
    for entry in fs::read_dir(&dir)? {
        let entry = entry?;
        let path = entry.path();
        if path != target
            && entry.file_type()?.is_file()
            && path.extension().is_some_and(|s| s == "db")
            && path
                .file_stem()
                .and_then(|s| s.to_str())
                .and_then(|s| uuid::Uuid::parse_str(s).ok())
                .is_some_and(|u| u.get_version_num() == 4)
        {
            previous.push((entry.metadata()?.modified()?, path));
        }
    }
    previous.sort_unstable();
    for (_, old) in previous.into_iter().rev().skip(13) {
        fs::remove_file(old)?;
    }
    Ok(json!({"backup":target,"events":count}))
}
pub(super) fn replay(home: &Home, source: &Path) -> Result<Value> {
    ensure!(!home.db.try_exists()?, "Replay requires a new Foundry home");
    let store = db::Store::open(&home.db)?;
    let report = db::import_archive(&store, source)?;
    let reader = store.reader()?;
    let mut count = 0;
    for project in reader.projects()? {
        for item in reader.project_items(&project.key)? {
            reader
                .item_read(&project.key, &item.key, &db::ReadContext::default())?
                .context("Imported item missing")?;
            count += 1
        }
    }
    drop(reader);
    let settings =
        Settings::load(&home.config).map_err(|_| anyhow::anyhow!("Invalid replay settings"))?;
    let pack = pack::load(home.packs.join("software"))
        .map_err(|_| anyhow::anyhow!("Invalid replay pack"))?;
    let engine = Engine::new(store, pack, settings)?;
    for p in engine.store.reader()?.projects()? {
        let policy = ProjectSettings::load(&home.config, &p.name)
            .map_err(|_| anyhow::anyhow!("Invalid replay project settings"))?;
        engine.install(p, policy)?;
    }
    let comparison = engine.compare_history()?;
    let ok = comparison.bindings_matched == report.runs
        && comparison.differences.is_empty()
        && count == report.items;
    Ok(
        json!({"ok":ok,"projects":report.projects,"items":report.items,"read":count,"runs":report.runs,"events":report.events,"streams":report.stream_events,"offline":true,"dispatch":comparison}),
    )
}
