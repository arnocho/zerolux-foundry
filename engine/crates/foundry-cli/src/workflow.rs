use super::*;
use db::{Act, FromRun, RunStatus, WindowQuery};
fn caller() -> Result<Option<FromRun>> {
    let Ok(id) = env::var("WORKFLOW_ID") else {
        return Ok(None);
    };
    let meta: Value = serde_json::from_str(
        &env::var("FOUNDRY_NODE_EXECUTION").context("Missing node identity")?,
    )?;
    ensure!(meta["runId"] == id, "Mismatched node identity");
    Ok(Some(FromRun {
        run_id: id,
        node_path: meta["path"]
            .as_str()
            .context("Missing node path")?
            .to_owned(),
    }))
}
pub(super) async fn forge(args: &[String]) -> Result<i32> {
    let program = "foundry";
    let file = env::var_os("FOUNDRY_DB")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            env::var_os("FOUNDRY_HOME")
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from("/foundry"))
                .join("foundry.db")
        });
    if file.try_exists()? {
        ensure!(
            !db::Store::is_imported(&file)?,
            "Forge disabled for imported history"
        );
    }
    let client = forge::connect(forge::ForgeTransport::Direct(
        forge::GithubConfig::from_process(),
    ))
    .map_err(|_| anyhow::anyhow!("Cannot open the forge"))?;
    let store;
    let journal;
    let mut host = forge::CliHost::new(client.as_ref()).with_program(program);
    if let Some(from) = caller()? {
        let file = env::var_os("FOUNDRY_DB").context("Missing run store")?;
        store = db::Store::open(file)?;
        let run = store.reader()?.run(&from.run_id)?.context("Unknown run")?;
        ensure!(
            run.status == RunStatus::Running && run.lost_at.is_none(),
            "Inactive run"
        );
        journal = foundry_engine::Recorder {
            writer: store.writer(),
            node: from.node_path,
        };
        host = host.with_recorder(&journal);
    }
    Ok(forge::run_forge_cli(args, &host, &mut std::io::stdout(), &mut std::io::stderr()).await)
}
pub(super) async fn run(api: &Api, args: &[String], project: Option<&str>) -> Result<Value> {
    let e = &api.engine;
    let cmd = args
        .first()
        .context("Expected a workflow command")?
        .as_str();
    let opt = |k: &str| args.windows(2).find(|p| p[0] == k).map(|p| p[1].as_str());
    let arg = |k: &str| opt(k).with_context(|| format!("{k} required"));
    let has = |k: &str| args.iter().any(|a| a == k);
    let id = || args.get(1).context("Expected run id");
    let r = e.store.reader()?;
    let from = caller()?;
    if let Some(origin) = &from {
        for target in [opt("--item-of"), opt("--project-of")]
            .into_iter()
            .flatten()
        {
            ensure!(target == origin.run_id, "Mismatched calling run");
        }
    }
    let source = from
        .as_ref()
        .map(|f| f.run_id.as_str())
        .or(opt("--item-of"))
        .or(opt("--project-of"));
    let owner = source
        .map(|id| r.run(id)?.context("Unknown calling run"))
        .transpose()?;
    if let Some(o) = &owner
        && from.is_some()
    {
        ensure!(
            o.status == RunStatus::Running && o.lost_at.is_none(),
            "Inactive calling run"
        )
    }
    let project = owner
        .as_ref()
        .and_then(|r| r.project_id.as_deref())
        .or(project)
        .or(opt("--project"));
    let mut act = Act::via("cli");
    act.from_run = from.clone();
    if let Some(name) = opt("--as") {
        act = act.by_declared(name)
    }
    if cmd == "attention" && project.is_none() {
        return Ok(r.attention(None)?);
    }
    if matches!(cmd, "get" | "result" | "resume" | "cancel") {
        let id = id()?;
        let run = r.run(id)?.context("Unknown run")?;
        if let Some(project) = project {
            ensure!(
                run.project_id.as_deref() == Some(&resolve(e, Some(project), None)?.project.id),
                "Unknown run"
            )
        }
        return match cmd {
            "result" => r.run_result(id)?.context("No result"),
            "get" => {
                let mut detail = r.run_detail(id)?.context("Unknown run")?;
                let mut row = detail["run"].take();
                row["transcript_path"] = Value::Null;
                if has("--raw-events") {
                    row["events"] = detail["events"].take()
                }
                if has("--verbose") {
                    let nodes=r.node_invocations(id)?.into_iter().map(|n|json!({"node_id":n.node_id,"status":n.status,"result":n.result,"structured_output":n.structured_output})).collect::<Vec<_>>();
                    row["nodes"] = json!(nodes)
                }
                Ok(row)
            }
            _ => {
                ensure!(from.is_none(), "Run control requires the operator");
                let run = if cmd == "resume" {
                    e.resume(id)?
                } else {
                    e.cancel(id)?
                };
                Ok(json!({"id":run.id,"status":run.status.as_str()}))
            }
        };
    }
    if cmd == "answer" {
        let reference = opt("--withdraw")
            .or(opt("--ref"))
            .context("Expected --ref or --withdraw")?;
        if let Some(owner) = owner {
            let ask = r
                .ask(reference.trim_start_matches("ask:"))?
                .context("Unknown ask")?;
            ensure!(
                Some(ask.item_id) == owner.item_id,
                "Ask belongs to another item"
            )
        }
        let choice = if has("--withdraw") {
            None
        } else if has("--recommended") {
            Some("recommended")
        } else {
            Some(arg("--choose")?)
        };
        return answer(e, reference, choice, opt("--text"), act);
    }
    if cmd == "notice" {
        let from = from.context("Only a running node may emit notices")?;
        let (raw, pairs): (String, Vec<(String, String)>) =
            if args.get(1).is_some_and(|s| s == "--stdin")
                || args.get(2).is_some_and(|s| s == "--stdin")
            {
                use std::io::Read;
                serde_json::from_reader(std::io::stdin().lock().take(65536))
                    .map_err(|_| anyhow::anyhow!("Invalid notice"))?
            } else {
                let delimiter = args
                    .iter()
                    .position(|a| a == "--")
                    .context("Expected -- before notice")?;
                let text = args
                    .get(delimiter + 1)
                    .context("A notice needs text")?
                    .clone();
                let pairs = args[..delimiter]
                    .windows(2)
                    .filter(|p| p[0] == "--label")
                    .map(|pair| {
                        let (k, v) = pair[1].split_once('=').context("Expected label=value")?;
                        Ok((k.to_owned(), v.to_owned()))
                    })
                    .collect::<Result<Vec<_>>>()?;
                (text, pairs)
            };
        let project = e.project(project.context("Notice has no project")?)?;
        let values = project
            .settings
            .identities
            .keys()
            .map(|name| foundry_runner::step_env::Identity::default_env_name(name))
            .chain(forge::TOKEN_ENV.into_iter().map(String::from))
            .chain([
                "CLAUDE_CODE_OAUTH_TOKEN".to_owned(),
                "ANTHROPIC_API_KEY".to_owned(),
            ])
            .filter_map(|name| env::var(name).ok());
        let redact = foundry_runner::redact::Redactor::new(values);
        let text = redact.redact(raw.trim());
        ensure!(
            !text.is_empty()
                && text.encode_utf16().count() <= 300
                && !text.chars().any(char::is_control),
            "Invalid notice line"
        );
        let mut labels = std::collections::BTreeMap::new();
        for (k, v) in pairs {
            ensure!(
                !k.is_empty()
                    && !v.is_empty()
                    && !k.chars().chain(v.chars()).any(char::is_control)
                    && v.encode_utf16().count() <= 200,
                "Invalid label"
            );
            labels.insert(redact.redact(&k), redact.redact(&v));
        }
        ensure!(labels.len() <= 16, "Too many labels");
        return Ok(e.store.transact(move |tx| {
            let count = tx.run_events_of(&from.run_id, &["workflow_notice"])?.len();
            if count >= 50
                || !tx
                    .run(&from.run_id)?
                    .is_some_and(|r| r.status == RunStatus::Running && r.lost_at.is_none())
            {
                return Err(db::StoreError::Invalid("Notice refused".into()));
            }
            tx.append_event(
                db::NewEvent::new("workflow_notice")
                    .run(&from.run_id)
                    .node(&from.node_path)
                    .data(json!({"node":from.node_path,"text":text,"labels":labels})),
            )?;
            Ok(json!({"ok":true,"action":"notice","runId":from.run_id,"count":count+1,"limit":50}))
        })?);
    }
    let p = resolve(e, project, opt("--item"))?;
    let project_key = p.project.key.clone();
    match cmd {
        "items" => {
            return Ok(r.items_window(
                &project_key,
                &WindowQuery {
                    since: opt("--since").map(str::to_owned),
                    until: opt("--until").map(str::to_owned),
                    limit: opt("--limit").map(str::parse).transpose()?,
                    after: opt("--after").map(str::to_owned),
                    ..Default::default()
                },
                &e.context()?,
            )?);
        }
        "attention" => return Ok(r.attention(Some(&p.project.id))?),
        "runs" if has("--item-of") => {
            return r
                .item_read_of_run(arg("--item-of")?, &e.context()?)?
                .context("not_found");
        }
        "link" if has("--end") => {
            let link = arg("--end")?.to_owned();
            let ended = e
                .store
                .transact(move |tx| tx.end_link(&link, Some(&project_key), act))?;
            return Ok(json!({"id":ended.id,"ended":true}));
        }
        _ => {}
    }
    let key = if let Some(run) = opt("--item-of") {
        let item = r
            .item_read_of_run(run, &e.context()?)?
            .context("not_found")?;
        item["item"]["key"].as_str().context("No item")?.to_owned()
    } else {
        arg("--item")?.to_owned()
    };
    let owned = args.to_owned();
    if cmd == "runs" {
        return r
            .item_read(&project_key, &key, &e.context()?)?
            .context("not_found");
    }
    let create = if cmd == "landing" {
        ensure!((1..=200).contains(&key.chars().count()), "Invalid item key");
        let project = foundry_git::Project {
            name: p.project.name.clone(),
            repository_url: p.project.repository_url.clone(),
            default_cwd: p.project.default_cwd.clone().into(),
            default_branch: p.project.default_branch.clone(),
        };
        let result = api
            .git
            .landing(&project, arg("--branch")?, opt("--from"))
            .await
            .context("Cannot prepare the landing branch")?;
        result.map(|b| match b.created {
            Some(commit) => json!({"remote":b.remote,"status":"created","commit":commit}),
            None => json!({"remote":b.remote,"status":"exists"}),
        })
    } else {
        None
    };
    let cmd = cmd.to_owned();
    Ok(e.store.transact(move|tx|{
        if let Some(c)=&from&&!tx.run(&c.run_id)?.is_some_and(|r|r.status==RunStatus::Running&&r.lost_at.is_none()){return Err(db::StoreError::Invalid("Inactive run".into()))}
        let field=|k:&str|owned.windows(2).find(|p|p[0]==k).map(|p|p[1].as_str()).filter(|v|!v.is_empty()).ok_or_else(||db::StoreError::Invalid(format!("{k} required")));
        Ok(match cmd.as_str(){
            "landing"=>{let v=tx.record_landing(&project_key,&key,field("--branch")?,from.as_ref())?;let mut answer=json!({"branch":v.branch,"at":v.recorded_at,"fromRun":v.from_run.as_ref().map(FromRun::to_json)});if let Some(c)=create{answer["create"]=c}answer}
            "change"=>{let v=tx.record_change(&project_key,&key,field("--change")?,from.as_ref())?;json!({"change":v.change,"at":v.recorded_at,"fromRun":v.from_run.as_ref().map(FromRun::to_json)})}
            "title"=>tx.set_item_title(&project_key,&key,field("--text")?)?.to_json(),
            "merged"=>{
                let merge=db::NewMerge{change:field("--change")?.into(),merged_at:field("--at")?.into(),commit:field("--commit").ok().map(str::to_owned),via:"cli".into(),from_run:from};
                let (record,created)=tx.record_merge(&project_key,&key,merge)?.ok_or_else(||db::StoreError::NotFound("item".into()))?;
                let mut result=record.to_json();result["created"]=json!(created);result
            }
            "link"=>{
                let (left,right)=if let Ok(to)=field("--to"){(key.as_str(),to)}else{(field("--from")?,key.as_str())};
                let (link,created)=tx.link_items(&project_key,left,right,field("--kind")?,act)?;
                let item=tx.find_item(&project_key,&key)?.ok_or_else(||db::StoreError::NotFound("item".into()))?;
                let view=tx.item_read(&project_key,&item.key,&db::ReadContext::default())?.ok_or_else(||db::StoreError::NotFound("item".into()))?;
                let mut row=view["links"].as_array().into_iter().flatten().find(|l|l["id"]==link.id).cloned().ok_or_else(||db::StoreError::NotFound("link".into()))?;
                row["created"]=json!(created);row
            }
            _=>return Err(db::StoreError::Invalid("Unknown workflow command".into()))
        })
    })?)
}
