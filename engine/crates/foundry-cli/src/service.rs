use super::*;
use foundry_engine::Runtime;
use foundry_git::{Credentials, SharedWorktrees};
use foundry_runner::{
    HostCli, Runner, RunnerConfig,
    model::ModelProfile,
    step_env::{ClaudeCredential, StepSecrets},
};
use foundry_sync::{Slack, Syncer};
use std::time::Duration;

#[derive(Clone)]
pub(super) struct Home {
    pub root: PathBuf,
    pub db: PathBuf,
    pub config: PathBuf,
    pub packs: PathBuf,
    pub programs: PathBuf,
    console: PathBuf,
}
fn path(name: &str, default: impl Into<PathBuf>) -> PathBuf {
    env::var_os(name)
        .map(PathBuf::from)
        .unwrap_or_else(|| default.into())
}
fn secret(name: &str) -> Option<String> {
    env::var(name).ok().filter(|v| !v.is_empty())
}
fn github() -> Option<String> {
    forge::TOKEN_ENV.into_iter().find_map(secret)
}
impl Home {
    pub fn new(a: &Args) -> Result<Self> {
        let abs = |p: PathBuf| std::path::absolute(p);
        let root = abs(a
            .home
            .clone()
            .unwrap_or_else(|| path("FOUNDRY_HOME", "/foundry")))?;
        let db = if a.home.is_some() {
            root.join("foundry.db")
        } else {
            abs(path("FOUNDRY_DB", root.join("foundry.db")))?
        };
        Ok(Self {
            db,
            root,
            packs: abs(a
                .packs
                .clone()
                .unwrap_or_else(|| path("FOUNDRY_PACKS", "/opt/foundry/packs")))?,
            config: abs(a
                .config
                .clone()
                .unwrap_or_else(|| path("FOUNDRY_CONFIG", "/opt/foundry/config")))?,
            programs: abs(path("FOUNDRY_PROGRAMS", "/opt/foundry/programs"))?,
            console: abs(path("FOUNDRY_CONSOLE", "/opt/foundry/console"))?,
        })
    }
    // Only the serving process holds this lock. Ignore leftover data after exit.
    fn live_limit(&self) -> Result<Option<u32>> {
        let path = self.root.join("service.lock");
        if !path.try_exists()? {
            return Ok(None);
        }
        let file = fs::OpenOptions::new().read(true).write(true).open(path)?;
        match file.try_lock() {
            Ok(()) => Ok(None),
            Err(fs::TryLockError::WouldBlock) => Ok(Some(
                serde_json::from_reader(file).context("Service limit unavailable")?,
            )),
            Err(fs::TryLockError::Error(e)) => Err(e.into()),
        }
    }
    pub fn open(&self, args: &Args) -> Result<Api> {
        let mut settings = if self.config.join("foundry.yaml").try_exists()? {
            Settings::load(&self.config).map_err(|_| anyhow::anyhow!("Invalid foundry.yaml"))?
        } else {
            Settings::default()
        };
        let mut offline = false;
        if let Command::Serve {
            listen,
            run_limit,
            poll_seconds,
            offline: off,
        } = &args.cmd
        {
            if let Some(l) = listen {
                settings.listen = l.clone()
            }
            if let Some(cap) = run_limit {
                settings.run_limit = *cap
            }
            if let Some(seconds) = poll_seconds {
                settings.poll_seconds = *seconds
            }
            offline = *off;
        } else if let Some(cap) = self.live_limit()? {
            settings.run_limit = cap;
        }
        ensure!(
            settings.poll_seconds > 0 && settings.run_limit > 0,
            "Limits must be positive"
        );
        let models = self.config.join("run-config.yaml");
        let source = if models.try_exists()? {
            fs::read_to_string(models)?
        } else {
            include_str!("../../../../config/run-config.yaml").to_owned()
        };
        let value =
            pack::yaml::parse(&source).map_err(|_| anyhow::anyhow!("Invalid run-config.yaml"))?;
        let models = ModelProfile::from_run_config(&value.into())
            .map_err(|_| anyhow::anyhow!("Invalid model configuration"))?;
        let pack = pack::load(self.packs.join("software"))
            .map_err(|_| anyhow::anyhow!("Cannot load the software pack"))?;
        let store = db::Store::open(&self.db)?;
        let imported = store.reader()?.sync_mark("history:imported")?.is_some();
        if imported {
            ensure!(
                matches!(
                    args.cmd,
                    Command::Serve { .. }
                        | Command::Status
                        | Command::Project {
                            action: Project::List | Project::Check { .. }
                        }
                        | Command::Hold { action: Hold::List }
                        | Command::Item {
                            action: Item::Show { .. }
                        }
                        | Command::Ask { action: Ask::List }
                        | Command::Run {
                            action: Run::Show { .. }
                        }
                        | Command::Identity { .. }
                        | Command::Metrics { .. }
                        | Command::Quality { .. }
                ),
                "Imported history is read-only"
            );
        }
        offline |= imported;
        let engine = Engine::new(store, pack, settings)?;
        install(&engine, &self.config)?;
        let mut git = SharedWorktrees::open(self.root.join("workspaces"))?;
        let forge = if !offline && let Some(credential) = github() {
            git = git.with_credentials([Credentials::github_token(credential)]);
            Some(forge::ForgeClient::new(
                forge::connect(forge::ForgeTransport::Direct(
                    forge::GithubConfig::from_process(),
                ))
                .map_err(|_| anyhow::anyhow!("Cannot open the forge"))?,
            ))
        } else {
            None
        };
        Ok(Api {
            engine,
            config: self.config.clone(),
            programs: self.programs.clone(),
            git: Arc::new(git),
            forge,
            models,
        })
    }
    fn runtime(&self, a: &Api) -> Result<Runtime> {
        let mut config = RunnerConfig::new(path("FOUNDRY_CLAUDE", "claude"));
        config.codex = path("FOUNDRY_CODEX", "codex");
        config.models = a.models.clone();
        let mut base = std::collections::BTreeMap::new();
        for name in [
            "HOME",
            "PATH",
            "USER",
            "LANG",
            "LC_ALL",
            "TZ",
            "TMPDIR",
            "CLAUDE_CONFIG_DIR",
            "CODEX_HOME",
            "FOUNDRY_CODEX_CONTAINER",
            "FACTORY_LAND_GATE",
            "PLAYWRIGHT_BROWSERS_PATH",
            "CHROME_BIN",
            "AGENT_BROWSER_EXECUTABLE_PATH",
        ] {
            if let Ok(value) = env::var(name) {
                base.insert(name.into(), value);
            }
        }
        for (k, v) in [
            ("FOUNDRY_DB", &self.db),
            ("FOUNDRY_CONFIG", &self.config),
            ("FOUNDRY_PROGRAMS", &self.programs),
            ("FOUNDRY_PACKS", &self.packs),
        ] {
            base.insert(k.into(), v.display().to_string());
        }
        let secrets = StepSecrets {
            github_token: if a.forge.is_some() { github() } else { None },
            claude: if a.models.default_provider() == foundry_runner::model::CODEX_PROVIDER {
                None
            } else {
                secret("CLAUDE_CODE_OAUTH_TOKEN")
                    .map(ClaudeCredential::OauthToken)
                    .or_else(|| secret("ANTHROPIC_API_KEY").map(ClaudeCredential::ApiKey))
            },
        };
        Ok(Runtime {
            home: self.root.clone(),
            git: a.git.clone(),
            runner: Runner::local(config),
            cli: HostCli::Command(vec![env::current_exe()?.display().to_string()]),
            base,
            secrets,
        })
    }
}
fn install(e: &Engine, config: &Path) -> Result<()> {
    for p in e.store.reader()?.projects()? {
        if e.project(&p.id).is_err() {
            let settings = ProjectSettings::load(config, &p.name)
                .map_err(|_| anyhow::anyhow!("Invalid project policy"))?;
            e.install(p, settings)?;
        }
    }
    Ok(())
}
async fn shutdown() {
    #[cfg(unix)]
    if let Ok(mut term) = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
    {
        tokio::select! {_=term.recv()=>{},_=tokio::signal::ctrl_c()=>{}}
        return;
    }
    let _ = tokio::signal::ctrl_c().await;
}
pub(super) async fn serve(home: Home, a: Api, json: bool) -> Result<()> {
    let lock = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(home.root.join("service.lock"))?;
    lock.try_lock()
        .context("An engine is already serving this home")?;
    let e = a.engine.clone();
    lock.set_len(0)?;
    serde_json::to_writer(&lock, &e.settings.run_limit)?;
    lock.sync_data()?;
    let listener = tokio::net::TcpListener::bind(&e.settings.listen)
        .await
        .context("Cannot bind the listener")?;
    let address = listener.local_addr()?;
    let history = e.store.reader()?.sync_mark("history:imported")?.is_some();
    let rt = Arc::new(home.runtime(&a)?);
    if !history {
        e.recover()?;
    }
    let mut tasks = tokio::task::JoinSet::new();
    if let Some(client) = a.forge.clone() {
        let slack = match (
            secret("SLACK_BOT_TOKEN"),
            e.settings.notices["channel"].as_str(),
        ) {
            (Some(s), Some(c)) if !c.is_empty() => Some(Slack::new(s, c.into())?),
            _ => None,
        };
        let mut sync = Syncer::new(e.clone(), client, slack);
        let period = Duration::from_secs(e.settings.poll_seconds);
        tasks.spawn(async move {
            loop {
                match sync.pass().await {
                    Ok(report) if report.errors > 0 => {
                        eprintln!("Foundry sync: {} failed operations", report.errors)
                    }
                    Err(_) => eprintln!("Foundry could not complete the sync pass"),
                    _ => {}
                }
                tokio::time::sleep(period).await;
            }
        });
    }
    if !history {
        let home = home.clone();
        tasks.spawn(async move {
            loop {
                // Next 02:00 UTC, computed again each day instead of accumulating drift.
                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_secs();
                let wait = 86400 - (now + 22 * 3600) % 86400;
                tokio::time::sleep(Duration::from_secs(wait)).await;
                let location = home.clone();
                if !matches!(
                    tokio::task::spawn_blocking(move || reports::backup(&location)).await,
                    Ok(Ok(_))
                ) {
                    eprintln!("Nightly journal backup failed")
                }
            }
        });
    }
    let mut app = a.router(Some(home.console));
    if history {
        app = app.layer(axum::middleware::from_fn(archive_read));
    }
    let server = axum::serve(listener, app).into_future();
    tokio::pin!(server);
    if json {
        println!(
            "{}",
            json!({"listening":address.to_string(),"history":history})
        )
    } else {
        println!("Foundry listening on {address}")
    }
    let mut tick = tokio::time::interval(Duration::from_millis(500));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let stop = shutdown();
    tokio::pin!(stop);
    let mut active = std::collections::BTreeSet::<String>::new();
    loop {
        tokio::select! {
            _=&mut stop=>break,
            result=&mut server=>{result?;break},
            Some(result)=tasks.join_next(),if !tasks.is_empty()=>{if result.is_err(){eprintln!("A background job stopped unexpectedly")}},
            _=tick.tick(),if !history=>{
                install(&e,&home.config)?;
                for id in std::mem::take(&mut active){
                    if e.executing(&id){
                        if e.store.reader()?.run(&id)?.is_some_and(|r|r.status==db::RunStatus::Cancelled){e.cancel(&id)?;}
                        active.insert(id);
                    }
                }
                // A restart can lower the cap while earlier requests are pending.
                let ready=e.wake()?;
                let running=ready.iter().filter(|r|r.status==db::RunStatus::Running).count();
                let mut room=(e.settings.run_limit as usize).saturating_sub(running);
                for run in ready{
                    if run.status==db::RunStatus::Pending {
                        if room==0{continue}
                        room-=1;
                    }
                    if !active.insert(run.id.clone()){continue}
                    let (engine,rt)=(e.clone(),rt.clone());
                    tasks.spawn(async move{
                        if engine.execute(&rt,&run.id).await.is_err(){eprintln!("A run failed during execution")}
                    });
                }
            }
        }
    }
    tasks.shutdown().await;
    Ok(())
}

async fn archive_read(
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    use axum::{
        http::{Method, StatusCode},
        response::IntoResponse,
    };
    if matches!(*req.method(), Method::GET | Method::HEAD) {
        next.run(req).await
    } else {
        (
            StatusCode::FORBIDDEN,
            axum::Json(json!({"error":"Imported history is read-only"})),
        )
            .into_response()
    }
}
