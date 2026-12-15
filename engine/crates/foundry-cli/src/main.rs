#![forbid(unsafe_code)]
mod reports;
mod service;

mod workflow;
use anyhow::{Context, Result, bail, ensure};
use clap::{Parser, Subcommand};
use foundry_api::Api;
use foundry_engine::{Engine, Installation, ProjectSettings, Settings};
use foundry_forge as forge;
use foundry_pack as pack;
use foundry_store as db;
use serde_json::{Value, json};
use service::Home;
use std::{
    env, fs,
    path::{Path, PathBuf},
    sync::Arc,
};

#[derive(Parser)]
#[command(name = "foundry", version, about = "Local software factory")]
struct Args {
    /// Write one JSON response instead of a short summary.
    #[arg(long, global = true)]
    json: bool,
    /// Project id, owner/repository, or a unique short name.
    #[arg(long, global = true)]
    project: Option<String>,
    /// State directory (default FOUNDRY_HOME or /foundry).
    #[arg(long, global = true)]
    home: Option<PathBuf>,
    #[arg(long, global = true)]
    config: Option<PathBuf>,
    #[arg(long, global = true)]
    packs: Option<PathBuf>,
    #[command(subcommand)]
    cmd: Command,
}
#[derive(Subcommand)]
enum Command {
    /// Run the engine and console.
    Serve {
        #[arg(long)]
        listen: Option<String>,
        #[arg(long)]
        offline: bool,
        #[arg(long)]
        run_limit: Option<u32>,
        #[arg(long)]
        poll_seconds: Option<u64>,
    },
    /// Holds, work in progress and requests for attention.
    Status,
    /// Validate a pack without starting the service.
    Pack {
        #[command(subcommand)]
        action: Pack,
    },
    Project {
        #[command(subcommand)]
        action: Project,
    },
    Hold {
        #[command(subcommand)]
        action: Hold,
    },
    Item {
        #[command(subcommand)]
        action: Item,
    },
    Ask {
        #[command(subcommand)]
        action: Ask,
    },
    Run {
        #[command(subcommand)]
        action: Run,
    },
    /// Token use, turns and time per stage.
    Metrics {
        #[arg(long)]
        compare: Option<String>,
    },
    Quality {
        #[arg(long)]
        since: Option<String>,
        #[arg(long)]
        offline: bool,
    },
    Identity {
        #[command(subcommand)]
        action: Identity,
    },
    /// Save a consistent copy of the store.
    Backup,
    /// Replay recorded events into a new offline store.
    Replay { source: PathBuf },
    /// Forge operations. See foundry forge --help.
    #[command(disable_help_flag = true)]
    Forge {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Pack compatibility commands.
    #[command(disable_help_flag = true)]
    Workflow {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
}
#[derive(Subcommand)]
enum Pack {
    Check { folder: PathBuf },
}
#[derive(Subcommand)]
enum Project {
    List,
    Check {
        project_name: Option<String>,
    },
    Add {
        source: String,
        #[arg(long)]
        base_branch: Option<String>,
    },
}
#[derive(Subcommand)]
enum Hold {
    Set {
        #[arg(long)]
        reason: String,
        #[arg(long)]
        item: Option<String>,
    },
    Lift {
        id: String,
    },
    List,
}
#[derive(Subcommand)]
enum Item {
    Start {
        key: String,
        #[arg(long)]
        workflow: Option<String>,
        #[arg(long)]
        inputs: Option<String>,
    },
    Show {
        key: String,
    },
    End {
        key: String,
        #[arg(long, default_value = "closed from the command line")]
        reason: String,
    },
}
#[derive(Subcommand)]
enum Ask {
    List,
    Answer {
        id: String,
        option: String,
        #[arg(long)]
        text: Option<String>,
    },
    Withdraw {
        id: String,
    },
}
#[derive(Subcommand)]
enum Run {
    Show { id: String },
    Resume { id: String },
    Cancel { id: String },
}
#[derive(Subcommand)]
enum Identity {
    List,
    Check,
}

fn resolve(e: &Engine, name: Option<&str>, item: Option<&str>) -> Result<Arc<Installation>> {
    let mut projects = e.installations()?;
    if let Some(name) = name {
        if let Some(p) = projects
            .iter()
            .find(|p| p.project.id == name || p.project.key == name)
        {
            return Ok(p.clone());
        }
        projects.retain(|p| p.project.name.rsplit('/').next() == Some(name))
    } else if projects.len() > 1
        && let Some(key) = item
    {
        let r = e.store.reader()?;
        let mut matches = vec![];
        for p in projects {
            if r.find_item(&p.project.key, key)?.is_some() {
                matches.push(p)
            }
        }
        projects = matches;
    }
    ensure!(
        projects.len() == 1,
        "Specify one registered project with --project"
    );
    projects.pop().context("No project registered")
}

fn answer(
    e: &Engine,
    id: &str,
    choice: Option<&str>,
    text: Option<&str>,
    act: db::Act,
) -> Result<Value> {
    let value = choice.map(|d| {
        if d == "recommended" {
            json!({"accept":true,"text":text.unwrap_or("")})
        } else {
            json!({"decision":d,"text":text.unwrap_or("")})
        }
    });
    let (a, settled, unchanged) = match e.answer(id, value, act)? {
        db::AskClose::NotFound => bail!("Unknown ask"),
        db::AskClose::Refused(_) => bail!("This question already closed differently"),
        db::AskClose::Unchanged(a) => (a, false, true),
        db::AskClose::Closed { ask, settled } => (ask, settled.is_some(), false),
    };
    let mut result = json!({"ok":true,"action":if choice.is_none(){"withdraw"}else{"answer"},"ref":a.attention_ref(),"unchanged":unchanged});
    if !unchanged {
        result["settled"] = json!(settled)
    }
    if settled
        && !e
            .store
            .reader()?
            .item_starts(&a.item_id)?
            .iter()
            .any(|s| matches!(&s.cause,db::StartCause::AsksSettled{run_id} if run_id==&a.run_id))
    {
        result["nothingStarted"] = json!(true)
    }
    Ok(result)
}
async fn command(args: Args) -> Result<Value> {
    if let Command::Pack {
        action: Pack::Check { folder },
    } = &args.cmd
    {
        let pack = pack::load(folder).map_err(|_| anyhow::anyhow!("Could not load pack"))?;
        let findings = pack::check(&pack);
        let ok = !findings.iter().any(|f| f.severity == pack::Severity::Error);
        return Ok(
            json!({"ok":ok,"pack":pack.key,"workflows":pack.workflows.len(),"findings":findings}),
        );
    }
    if env::var_os("WORKFLOW_ID").is_some() {
        ensure!(
            matches!(
                args.cmd,
                Command::Workflow { .. }
                    | Command::Status
                    | Command::Item {
                        action: Item::Show { .. }
                    }
                    | Command::Ask { action: Ask::List }
                    | Command::Run {
                        action: Run::Show { .. }
                    }
                    | Command::Quality { .. }
                    | Command::Project {
                        action: Project::List | Project::Check { .. }
                    }
                    | Command::Hold { action: Hold::List }
                    | Command::Metrics { .. }
                    | Command::Identity { .. }
            ),
            "Operator command unavailable inside a step"
        );
    }
    let home = Home::new(&args)?;
    if let Command::Replay { source } = &args.cmd {
        return reports::replay(&home, source);
    }
    if let Command::Backup = args.cmd {
        return reports::backup(&home);
    }
    let mut api = home.open(&args)?;
    let e = &api.engine;
    let project = args.project.as_deref();
    let pick = |key: Option<&str>| resolve(e, project, key);
    let r = e.store.reader()?;
    let result = match args.cmd {
        Command::Serve { .. } => {
            drop(r);
            service::serve(home, api, args.json).await?;
            return Ok(Value::Null);
        }
        Command::Status => {
            let p = project.map(|_| pick(None)).transpose()?;
            let active=r.live_runs()?.into_iter().filter(|run|p.as_ref().is_none_or(|p|run.project_id.as_ref()==Some(&p.project.id))).map(|run|json!({"id":run.id,"project":run.project_id,"workflow":run.workflow,"status":run.status.as_str()})).collect::<Vec<_>>();
            let mut view = r.holds_view()?;
            view["runs"] = json!(active);
            view["attention"] =
                r.attention(p.as_ref().map(|p| p.project.id.as_str()))?["items"].take();
            view
        }
        Command::Project { action } => match action {
            Project::List => r.codebases()?,
            Project::Add {
                source,
                base_branch,
            } => {
                let (p, created) = api
                    .register(&source, base_branch.as_deref())
                    .await
                    .map_err(|_| anyhow::anyhow!("Project registration failed"))?;
                json!({"id":p.id,"name":p.name,"created":created,"base":p.default_branch})
            }
            Project::Check { project_name } => {
                let p = resolve(e, project_name.as_deref().or(project), None)?;
                let checkout = Path::new(&p.project.default_cwd).join(".git").exists();
                json!({"ok":checkout&&p.wiring.problems.is_empty(),"project":p.project.key,"checkout":checkout,"bindings":p.wiring.starts.len(),"ownersConfigured":!e.settings.owners.is_empty()})
            }
        },
        Command::Hold { action } => match action {
            Hold::List => r.holds_view()?,
            Hold::Lift { id } => {
                let (h, n) = e.lift(&id, "cli")?;
                json!({"lifted":h.to_json(),"released":n})
            }
            Hold::Set { reason, item } => {
                let scope = if let Some(key) = item {
                    db::HoldScope::Item {
                        project_id: pick(Some(&key))?.project.id.clone(),
                        item_key: key,
                    }
                } else if project.is_some() {
                    db::HoldScope::Project {
                        project_id: pick(None)?.project.id.clone(),
                    }
                } else {
                    db::HoldScope::Installation
                };
                e.hold(db::NewHold {
                    scope,
                    kind: db::HoldKind::Operator,
                    reason,
                    by: "cli".into(),
                    lifts_at: None,
                })?
                .to_json()
            }
        },
        Command::Item { action } => match action {
            Item::Start {
                key,
                workflow,
                inputs,
            } => {
                let p = pick(None)?;
                let workflow = workflow.unwrap_or_else(|| {
                    if e.pack.workflow("order").is_some() {
                        "order".into()
                    } else {
                        "deliver".into()
                    }
                });
                let mut v = inputs
                    .map(|s| serde_json::from_str::<Value>(&s))
                    .transpose()?
                    .unwrap_or(json!({}));
                ensure!(v.is_object(), "--inputs must be a JSON object");
                if workflow == "deliver" {
                    ensure!(
                        v["request"].as_str().is_some_and(|s| !s.trim().is_empty()),
                        "Supply the issue text in --inputs as request"
                    );
                }
                if workflow == "order" {
                    v["key"] = json!(key)
                } else {
                    v["item"] = json!(key);
                }
                if let Some(n) = key
                    .strip_prefix("issue-")
                    .and_then(|n| n.parse::<u64>().ok())
                {
                    v["issue"] = json!(n.to_string())
                }
                let s = e.start(&p.project.id, &workflow, &key, v)?;
                json!({"id":s.id,"workflow":s.workflow,"item":key,"status":s.status.as_str(),"reason":s.reason,"ok":s.status!=db::StartStatus::Refused})
            }
            Item::Show { key } => r
                .item_read(&pick(Some(&key))?.project.key, &key, &e.context()?)?
                .context("Unknown item")?,
            Item::End { key, reason } => e
                .end_item(
                    &pick(Some(&key))?.project.id,
                    &key,
                    &reason,
                    db::Act::via("cli"),
                )?
                .to_json(),
        },
        Command::Ask { action } => match action {
            Ask::List => {
                let p = project.map(|_| pick(None)).transpose()?;
                let q = r.attention(p.as_ref().map(|p| p.project.id.as_str()))?;
                json!({"items":q["items"].as_array().into_iter().flatten().filter(|i|i["ref"].as_str().is_some_and(|s|s.starts_with("ask:"))).collect::<Vec<_>>()})
            }
            Ask::Answer { id, option, text } => {
                answer(e, &id, Some(&option), text.as_deref(), db::Act::via("cli"))?
            }
            Ask::Withdraw { id } => answer(e, &id, None, None, db::Act::via("cli"))?,
        },
        Command::Run { action } => {
            let id = match action {
                Run::Cancel { id } => e.cancel(&id)?.id,
                Run::Resume { id } => e.resume(&id)?.id,
                Run::Show { id } => id,
            };
            r.run_detail(&id)?.context("Unknown run")?
        }
        Command::Workflow { args } => workflow::run(&api, &args, project).await?,
        Command::Metrics { compare } => {
            reports::metrics(e, &pick(None)?.project, compare.as_deref())?
        }
        Command::Quality { since, offline } => {
            let mut url = "/api/quality?".to_string();
            if project.is_some() {
                url.push_str(&format!("codebaseId={}&", pick(None)?.project.id))
            }
            if let Some(s) = since {
                ensure!(
                    s.len() == 10 && db::clock::normalize(&s).is_some(),
                    "Expected YYYY-MM-DD"
                );
                url.push_str(&format!("since={s}"))
            }
            drop(r);
            if offline {
                api.forge = None
            }
            reports::read(api, &url).await?
        }
        Command::Identity { action } => {
            let id = pick(None)?.project.id.clone();
            drop(r);
            let mut v = reports::read(api, &format!("/api/identities?codebaseId={id}")).await?;
            if matches!(action, Identity::Check) {
                v["ok"] = json!(
                    v["identities"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .all(|i| i["secretPresent"] == true)
                )
            }
            v
        }
        _ => bail!("Unsupported command"),
    };
    Ok(result)
}
fn render(value: &Value, json: bool) {
    if value.is_null() {
        return;
    }
    if json {
        println!("{value}");
        return;
    }
    if let (Some(holds), Some(runs), Some(items)) = (
        value["holds"].as_array(),
        value["runs"].as_array(),
        value["attention"].as_array(),
    ) {
        println!(
            "{} holds · {} live runs · {} need attention",
            holds.len(),
            runs.len(),
            items.len()
        );
        for h in holds {
            println!("  {}  {}", h["id"], h["reason"])
        }
        for run in runs {
            println!("  {}  {}  {}", run["id"], run["workflow"], run["status"])
        }
        for item in items {
            println!(
                "  {}  {}",
                item["ref"],
                item.get("message").unwrap_or(&item["kind"])
            )
        }
    } else if let Ok(text) = serde_json::to_string_pretty(value) {
        println!("{text}")
    }
}
#[tokio::main(worker_threads = 2)]
async fn main() -> std::process::ExitCode {
    let argv: Vec<String> = env::args().collect();
    let json = argv.iter().any(|s| s == "--json");
    let result = if argv.get(1).map(String::as_str) == Some("forge") {
        workflow::forge(&argv[2..]).await
    } else {
        let args = Args::parse();
        command(args).await.map(|v| {
            render(&v, json);
            i32::from(v["ok"] == false)
        })
    };
    match result {
        Ok(code) => std::process::ExitCode::from(code as u8),
        Err(e) => {
            if json {
                println!("{}", json!({"ok":false,"error":e.to_string()}))
            } else {
                eprintln!("foundry: {e}")
            };
            std::process::ExitCode::FAILURE
        }
    }
}
