//! Poll forge labels, reconcile issue conversations and publish operator notices.
#![forbid(unsafe_code)]
mod notices;
mod tracker;
use foundry_engine::{Engine, Installation};
use foundry_forge::{
    ForgeClient, ItemRef, RepoRef, SubjectKind, SubjectRef,
    model::{PrState, TimedComment},
    poll::*,
};
use foundry_pack::StartTrigger;
use foundry_store::{self as db, Act, Ask, AskClose, AskClosure, Item, Result, Run, clock};
pub use notices::Slack;
use serde_json::{Value, json};
use std::collections::BTreeSet;

const HEADING: &str = "What has to be decided before it can be planned:";
const MARKERS: [&str; 5] = [
    "<!-- foundry-item-",
    "<!-- factory-answer:",
    "<!-- software-factory:",
    "<!-- factory:seen",
    "<!-- factory:",
];
fn stage(name: &str) -> &str {
    name.rsplit(':').next().unwrap_or(name)
}
fn elapsed(at: &str, now: &str) -> i64 {
    clock::to_unix_ms(now)
        .zip(clock::to_unix_ms(at))
        .map_or(0, |(n, a)| (n - a) / 1000)
}
fn string(v: &Value) -> &str {
    v.as_str().unwrap_or("")
}
fn number(s: &str) -> Option<u64> {
    if s.starts_with('0') || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse().ok().filter(|n| *n <= 9_007_199_254_740_991)
}
fn pull(repo: &RepoRef, url: &str) -> Option<ItemRef> {
    let (path, n) = url
        .trim()
        .strip_prefix("https://github.com/")?
        .split_once("/pull/")?;
    if repo.host != "github.com" || !path.eq_ignore_ascii_case(&repo.path) {
        return None;
    }
    Some(ItemRef::new(repo.clone(), number(n.trim_end_matches('/'))?))
}
fn subject(repo: &RepoRef, key: &str) -> Option<SubjectRef> {
    if let Some(n) = key.strip_prefix("issue-") {
        Some(SubjectRef::issue(repo.clone(), number(n)?))
    } else {
        Some(SubjectRef::pr(
            repo.clone(),
            number(key.strip_prefix("pr-")?)?,
        ))
    }
}

/// Changes made during a single pass. Recoverable errors are counted without logging payloads.
#[derive(Default, Debug)]
pub struct Report {
    pub starts: usize,
    pub answers: usize,
    pub comments: usize,
    pub notices: usize,
    pub errors: usize,
}

/// One poller for one serving process. Calling pass requires exclusive access.
pub struct Syncer {
    engine: Engine,
    forge: ForgeClient,
    slack: Option<Slack>,
    labels: LabelMemo,
}
impl Syncer {
    pub fn new(engine: Engine, forge: ForgeClient, slack: Option<Slack>) -> Self {
        Self {
            engine,
            forge,
            slack,
            labels: LabelMemo::new(),
        }
    }
    fn mark(&self, key: &str) -> Result<()> {
        let key = key.to_owned();
        self.engine
            .store
            .transact(move |tx| tx.mark_sync(&key, &clock::now()))
    }
    fn seen(&self, key: &str) -> Result<bool> {
        Ok(self.engine.store.reader()?.sync_mark(key)?.is_some())
    }
    fn recent(&self, key: &str) -> Result<bool> {
        Ok(self
            .engine
            .store
            .reader()?
            .sync_mark(key)?
            .is_some_and(|at| elapsed(&at, &clock::now()) < 600))
    }
    fn owner(&self, c: &TimedComment) -> bool {
        c.author
            .as_ref()
            .and_then(|a| a.login.as_deref())
            .is_some_and(|login| {
                self.engine
                    .settings
                    .owners
                    .iter()
                    .any(|o| same_login(o, login))
            })
    }
    async fn labels(
        &mut self,
        p: &Installation,
        repo: &RepoRef,
        report: &mut Report,
    ) -> Result<()> {
        for b in &p.wiring.starts {
            let StartTrigger::Event(selector) = &b.trigger else {
                continue;
            };
            let kind = selector
                .predicates
                .iter()
                .find(|f| f.field == "subject.kind" && f.any_of.len() == 1)
                .and_then(|f| match string(&f.any_of[0]) {
                    "issue" => Some(SubjectKind::Issue),
                    "pr" => Some(SubjectKind::Pr),
                    _ => None,
                });
            for label in selector
                .predicates
                .iter()
                .filter(|f| f.field == "label.name")
                .flat_map(|f| &f.any_of)
                .filter_map(Value::as_str)
            {
                let key = format!("watch:{}:{}:{label}", p.project.id, b.name);
                let watch = LabelWatch {
                    binding: b.name.clone(),
                    repo: repo.clone(),
                    label: label.into(),
                    kind,
                    seen_since: self.engine.store.reader()?.sync_mark(&key)?,
                };
                let poll = poll_labels(&self.forge, &watch, &mut self.labels).await;
                report.errors += poll.failures.len();
                for d in poll.deliveries {
                    if self.engine.deliver(&p.project.id, &b.name, d)?.is_some() {
                        report.starts += 1
                    }
                }
                if watch.seen_since.is_none() && poll.failures.is_empty() {
                    self.mark(&key)?
                }
                if poll.temporary {
                    return Ok(());
                }
            }
        }
        Ok(())
    }
    /// Run once. An unconfigured owner list disables all external work.
    pub async fn pass(&mut self) -> Result<Report> {
        let mut report = Report::default();
        if self.engine.settings.owners.is_empty() || self.seen("history:imported")? {
            return Ok(report);
        }
        for p in self.engine.installations()? {
            let repo = RepoRef::new(&p.wiring.project.host, &p.wiring.project.path);
            self.labels(&p, &repo, &mut report).await?;
            let mut landed = vec![];
            let items = self.engine.store.reader()?.project_items(&p.project.key)?;
            for item in items {
                let Some(sub) = subject(&repo, &item.key) else {
                    continue;
                };
                let runs = self.engine.store.reader()?.item_runs(&item.id)?;
                let asks = self.engine.store.reader()?.item_asks(&item.id)?;
                for a in &asks {
                    if let Some(closed) = &a.closed {
                        self.echo(&sub, a, closed, &mut report).await?;
                    } else if let Some(run) = runs.iter().find(|r| r.id == a.run_id) {
                        self.reconcile(&p, &sub, &item, a, run, &mut report).await?;
                    }
                }
                let asks = self.engine.store.reader()?.item_asks(&item.id)?;
                let runs = if asks.iter().any(|a| a.closed.is_some()) {
                    self.engine.store.reader()?.item_runs(&item.id)?
                } else {
                    runs
                };
                if self.engine.settings.notices["tracker"] != false {
                    self.track(&sub, &item, &runs, &asks, &mut report).await?
                }
                for run in runs {
                    if stage(&run.workflow) == "land"
                        && run.outcome.as_deref() == Some("landed")
                        && run
                            .completed_at
                            .as_deref()
                            .is_some_and(|t| (0..7200).contains(&elapsed(t, &clock::now())))
                    {
                        landed.push((sub.clone(), run));
                    }
                }
            }
            if self.slack.is_some() {
                landed.sort_by(|a, b| b.1.completed_at.cmp(&a.1.completed_at));
                for (sub, run) in landed.into_iter().take(20) {
                    self.landed(&sub, &run, &mut report).await?
                }
                self.attention(&p, &mut report).await?;
            }
        }
        Ok(report)
    }
    async fn reconcile(
        &self,
        p: &Installation,
        sub: &SubjectRef,
        item: &Item,
        a: &Ask,
        run: &Run,
        report: &mut Report,
    ) -> Result<()> {
        let retry = format!("answer-attempt:{}", a.id);
        if self.recent(&retry)? {
            return Ok(());
        }
        let mut used = vec![];
        let (choice, text, via) = match stage(&a.workflow) {
            "triage" if sub.kind == SubjectKind::Issue => {
                let Ok((comments, _)) =
                    poll_comments(&self.forge, &sub.item, &CommentCursor::default()).await
                else {
                    report.errors += 1;
                    return Ok(());
                };
                let marker = format!("<!-- foundry-item-ask: {} -->", a.id);
                let after = comments
                    .iter()
                    .position(|c| self.owner(c) && c.body.contains(&marker));
                if after.is_none() && elapsed(&a.opened_at, &clock::now()) < 180 {
                    return Ok(());
                }
                let mut replies = vec![];
                for (i, c) in comments.iter().enumerate() {
                    if !self.owner(c)
                        || MARKERS.iter().any(|m| c.body.contains(m))
                        || c.body.trim().is_empty()
                    {
                        continue;
                    }
                    if after.map_or_else(
                        || {
                            clock::to_unix_ms(&c.created_at).map(|t| t / 1000)
                                <= clock::to_unix_ms(&a.opened_at).map(|t| t / 1000)
                        },
                        |pos| i <= pos,
                    ) {
                        continue;
                    }
                    let key = format!("used:{}:{}", item.id, c.id);
                    if !self.seen(&key)? {
                        replies.push(c.body.trim());
                        used.push(key)
                    }
                }
                if replies.is_empty() {
                    return Ok(());
                }
                let (choice, text) = reply(&replies, &a.context);
                (choice, text, "github-issue")
            }
            "landgate" | "land" => {
                let Some(pr) = pull(&sub.item.repo, string(&run.inputs["change"])) else {
                    return Ok(());
                };
                let Ok(status) = self.forge.pr_status(&pr).await else {
                    report.errors += 1;
                    return Ok(());
                };
                match status.pr.state {
                    PrState::Merged => {
                        let who = status
                            .merged_by
                            .and_then(|a| a.login)
                            .unwrap_or_else(|| "someone".into());
                        let at = status.timestamps.merged_at.unwrap_or_default();
                        (
                            "land".into(),
                            format!(
                                "Merged on GitHub by {who} at {at}, outside the Foundry console. The change is already on its landing branch: record it as landed."
                            ),
                            "forge-sync",
                        )
                    }
                    PrState::Closed
                        if status
                            .timestamps
                            .closed_at
                            .as_deref()
                            .is_some_and(|t| elapsed(t, &clock::now()) >= 120) =>
                    {
                        (
                            "drop".into(),
                            format!(
                                "Pull request #{} was closed on GitHub without a merge at {}.",
                                pr.number,
                                status.timestamps.closed_at.unwrap_or_default()
                            ),
                            "forge-sync",
                        )
                    }
                    _ => return Ok(()),
                }
            }
            _ => return Ok(()),
        };
        let before: BTreeSet<_> = self
            .engine
            .store
            .reader()?
            .item_starts(&item.id)?
            .into_iter()
            .map(|s| s.id)
            .collect();
        let act = Act::via("cli").by_declared(via);
        match self
            .engine
            .answer(&a.id, Some(json!({"decision":choice,"text":text})), act)
        {
            Ok(AskClose::Closed { settled, .. }) => {
                report.answers += 1;
                self.engine.store.transact(move |tx| {
                    for key in used {
                        tx.mark_sync(&key, &clock::now())?
                    }
                    Ok(())
                })?;
                if choice == "land"
                    && settled.is_some()
                    && !self
                        .engine
                        .store
                        .reader()?
                        .item_starts(&item.id)?
                        .iter()
                        .any(|s| stage(&s.workflow) == "land" && !before.contains(&s.id))
                {
                    let noticed = run
                        .result
                        .as_ref()
                        .and_then(|v| v.pointer("/returns/value/noticed"))
                        .cloned()
                        .unwrap_or(json!([]));
                    self.engine.start(&p.project.id,"land",&item.key,json!({"item":item.key,"change":run.inputs["change"],"land_on":run.inputs["land_on"],"noticed":noticed,"answers":format!("land: {text}")}))?;
                    report.starts += 1;
                }
            }
            Ok(AskClose::Refused(_)) | Err(_) => {
                self.mark(&retry)?;
                report.errors += 1;
                self.tell(
                    &format!("failed:{}", a.id),
                    format!(
                        "Could not record an answer to {} on {}.",
                        a.attention_ref(),
                        item.key
                    ),
                    None,
                    report,
                )
                .await?
            }
            _ => {}
        }
        Ok(())
    }
}
fn reply(replies: &[&str], context: &str) -> (String, String) {
    let choice = replies
        .last()
        .and_then(|r| r.lines().next())
        .unwrap_or("")
        .trim_matches(|c| " .,:;!`*".contains(c))
        .to_ascii_lowercase();
    let mut text = replies.join("\n\n");
    if matches!(choice.as_str(), "build" | "split" | "reshape" | "drop") {
        return (choice, text);
    }
    let asked = context
        .split_once(HEADING)
        .map_or(context, |(_, v)| v)
        .trim();
    if !asked.is_empty() {
        text.push_str(&format!("\n\nThis replies to the questions triage asked on the issue. Each one came with a proposed answer:\n{asked}"))
    }
    ("other".into(), text.chars().take(6000).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use foundry_dag::Completion;
    use foundry_engine::{ProjectSettings, Settings};
    use foundry_forge::testing::FakeGithub;
    use std::{fs, path::PathBuf, sync::OnceLock};
    const REPO: &str = "acme/app";
    struct Bench {
        dir: PathBuf,
        e: Engine,
        gh: FakeGithub,
        id: String,
        n: u64,
    }
    impl Drop for Bench {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.dir);
        }
    }
    impl Bench {
        async fn new() -> Self {
            static PACK: OnceLock<foundry_pack::Pack> = OnceLock::new();
            let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
            fs::create_dir_all(&dir).unwrap();
            let store = db::Store::open(dir.join("test.db")).unwrap();
            let project = store
                .transact(|tx| {
                    tx.upsert_project(db::NewProject {
                        key: REPO.into(),
                        name: REPO.into(),
                        default_cwd: "/test".into(),
                        ..Default::default()
                    })
                })
                .unwrap();
            let pack = PACK
                .get_or_init(|| {
                    foundry_pack::load(std::env::var("FOUNDRY_TEST_PACK").unwrap()).unwrap()
                })
                .clone();
            let mut s = Settings {
                owners: vec!["Owner".into()],
                ..Default::default()
            };
            s.overrides.bindings.insert("order-on-label".into(),json!({"event":{"predicates":[{"field":"label.name","equals":"foundry"},{"field":"subject.kind","equals":"issue"}]}}));
            let e = Engine::new(store, pack, s).unwrap();
            let id = project.id.clone();
            e.install(project, ProjectSettings::default()).unwrap();
            let gh = FakeGithub::start().await.unwrap();
            gh.repo(REPO);
            gh.set_viewer("owner");
            let n = gh.issue(REPO, "author", "Work", "");
            Self { dir, e, gh, id, n }
        }
        fn sync(&self) -> Syncer {
            Syncer::new(self.e.clone(), self.gh.client().unwrap(), None)
        }
        fn ask(&self, stage: &str, change: &str) -> Ask {
            let key = format!("issue-{}", self.n);
            let start = self
                .e
                .start(
                    &self.id,
                    stage,
                    &key,
                    json!({"item":key,"change":change,"land_on":"main"}),
                )
                .unwrap();
            let r = self
                .e
                .store
                .transact(move |tx| tx.claim_run(&start.id, json!({})))
                .unwrap();
            let q = json!({"question":"Choose","context":"Two paths","options":[{"id":"land","does":"Merge","cost":"Time"},{"id":"build","does":"Implement","cost":"Work"},{"id":"drop","does":"Stop","cost":"Time"}],"recommendation":{"option":"build","why":"Size"},"artifacts":[]});
            self.e
                .complete(
                    &r,
                    Completion {
                        outcome: Some("ask".into()),
                        result: Some(json!({})),
                        summary: None,
                        asks: vec![q],
                    },
                    None,
                    None,
                )
                .unwrap();
            self.e
                .store
                .reader()
                .unwrap()
                .open_asks()
                .unwrap()
                .pop()
                .unwrap()
        }
        fn decision(&self, a: &Ask) -> Value {
            let ask = self.e.store.reader().unwrap().ask(&a.id).unwrap().unwrap();
            match ask.closed {
                Some(AskClosure::Answered { answer, .. }) => answer,
                _ => Value::Null,
            }
        }
    }
    #[test]
    fn newest_reply_decides() {
        let (decision, text) = reply(
            &["drop", "Drop the border"],
            &format!("ignore\n{HEADING}\n- Proposal"),
        );
        assert_eq!(decision, "other");
        assert!(text.starts_with("drop\n\nDrop the border"));
        assert!(text.ends_with("- Proposal"));
        assert!(!text.contains("ignore"));
        assert_eq!(reply(&["No", "**BUILD**!\nProceed"], "").0, "build");
        assert_eq!(reply(&["ok"], &"é".repeat(9000)).1.chars().count(), 6000);
    }
    #[test]
    fn rejects_other_repositories_and_ambiguous_numbers() {
        let r = RepoRef::new("github.com", REPO);
        for bad in [
            "https://github.com/x/y/pull/1",
            "https://github.com/acme/app/pull/1?next",
            "https://github.com/acme/app/pull/+7",
        ] {
            assert!(pull(&r, bad).is_none())
        }
        assert!(subject(&r, "issue-0001").is_none())
    }
    #[tokio::test]
    async fn tracker_then_only_owner_replies_after_marker_count() {
        let b = Bench::new().await;
        let a = b.ask("triage", "");
        b.gh.comment(REPO, b.n, "owner", "drop");
        assert_eq!(b.sync().pass().await.unwrap().comments, 2);
        b.gh.comment(REPO, b.n, "guest", "build");
        b.gh.comment(REPO, b.n, "Owner", "<!-- software-factory: step -->");
        assert_eq!(b.sync().pass().await.unwrap().answers, 0);
        b.gh.comment(REPO, b.n, "OWNER", "ok");
        let report = b.sync().pass().await.unwrap();
        assert_eq!(report.answers, 1, "{report:?}");
        let decision = b.decision(&a);
        assert_eq!(decision["decision"], "other");
        assert!(string(&decision["text"]).ends_with("Two paths"));
        assert_eq!(b.sync().pass().await.unwrap().answers, 0);
        assert!(
            b.gh.comments_of(REPO, b.n)
                .iter()
                .all(|c| !string(&c["body"]).contains("factory-answer:"))
        );
    }
    #[tokio::test]
    async fn answers_from_console_are_echoed_once_across_restart() {
        let b = Bench::new().await;
        let a = b.ask("triage", "");
        b.e.answer(
            &a.id,
            Some(json!({"decision":"build","text":"go"})),
            Act::via("api"),
        )
        .unwrap();
        for _ in 0..2 {
            assert_eq!(b.sync().pass().await.unwrap().errors, 0)
        }
        assert_eq!(
            b.gh.comments_of(REPO, b.n)
                .iter()
                .filter(|c| string(&c["body"]).contains("factory-answer:"))
                .count(),
            1
        )
    }
    #[tokio::test]
    async fn github_merge_settles_once() {
        let b = Bench::new().await;
        let pr = b.gh.pull(REPO, "owner", "feature", "Change", "");
        let a = b.ask("landgate", &format!("https://github.com/{REPO}/pull/{pr}"));
        assert_eq!(b.sync().pass().await.unwrap().answers, 0);
        b.gh.merge_by_hand(REPO, pr, "maintainer").unwrap();
        let report = b.sync().pass().await.unwrap();
        assert_eq!(report.answers, 1, "{report:?}");
        assert_eq!(b.decision(&a)["decision"], "land");
        assert_eq!(b.sync().pass().await.unwrap().answers, 0);
        assert_eq!(
            b.e.store
                .reader()
                .unwrap()
                .item_starts(&a.item_id)
                .unwrap()
                .iter()
                .filter(|s| stage(&s.workflow) == "land")
                .count(),
            1
        )
    }
    #[tokio::test]
    async fn first_observation_does_not_start_existing_labels() {
        let b = Bench::new().await;
        b.gh.add_label(REPO, b.n, "foundry", "owner");
        for _ in 0..2 {
            let r = b.sync().pass().await.unwrap();
            assert_eq!(r.starts, 0);
            assert_eq!(r.errors, 0)
        }
    }
}
