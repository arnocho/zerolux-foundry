use super::*;
use foundry_runner::model::ModelRef;
use std::collections::BTreeSet;

pub(super) async fn health(State(a): State<Api>) -> Reply {
    let r = a.engine.store.reader()?;
    let active = r
        .live_runs()?
        .iter()
        .filter(|r| r.status == db::RunStatus::Running)
        .count();
    Ok(Json(
        json!({"status":"ok","adapter":"web","concurrency":{"active":active,"queuedTotal":r.starts_in(db::StartStatus::Queued)?.len(),"maxConcurrent":a.engine.settings.run_limit,"oldestActiveAgeMs":null,"oldestQueuedAgeMs":null},"runningWorkflows":active,"version":env!("CARGO_PKG_VERSION"),"is_docker":std::path::Path::new("/.dockerenv").exists(),"is_wsl":false,"activePlatforms":["Web"]}),
    ))
}
pub(super) async fn observing(State(a): State<Api>) -> Reply {
    let mut sources = vec![];
    if a.forge.is_some() && !a.engine.settings.owners.is_empty() {
        for p in a.engine.installations()? {
            let mut labels = vec![];
            for b in &p.wiring.starts {
                if let pack::StartTrigger::Event(s) = &b.trigger {
                    for label in s
                        .predicates
                        .iter()
                        .filter(|pred| pred.field == "label.name")
                        .flat_map(|pred| &pred.any_of)
                    {
                        labels.push(json!({"bindingId":b.binding,"repo":{"path":p.wiring.project.path,"host":p.wiring.project.host},"label":label}))
                    }
                }
            }
            sources.push(json!({"source":p.project.id,"everySeconds":a.engine.settings.poll_seconds,"labels":labels,"unserved":[]}))
        }
    }
    Ok(Json(
        json!({"sources":sources,"lastPass":null,"lastPassUnreadable":null}),
    ))
}
pub(super) async fn codebases(State(a): State<Api>) -> Reply {
    Ok(Json(a.engine.store.reader()?.codebases()?))
}
pub(super) async fn holds(State(a): State<Api>) -> Reply {
    Ok(Json(a.engine.store.reader()?.holds_view()?))
}
pub(super) async fn graph(
    State(a): State<Api>,
    Path(key): Path<String>,
    RawQuery(q): RawQuery,
) -> Reply {
    if key != a.engine.pack.key && key != a.engine.pack.name {
        return Err(missing("Pack not found"));
    }
    let p = a.project(Params::new(q).required("codebaseId")?)?;
    let reader = a.engine.store.reader()?;
    let mut seen = BTreeSet::new();
    let mut slots = vec![];
    for s in &p.wiring.starts {
        if seen.insert(&s.resource) {
            slots.push(pack::Slot {
                resource: s.resource.clone(),
                limit: Some(s.capacity),
                held: reader.runs_on_resource(&s.resource)?.len() as u32,
            })
        }
    }
    Ok(Json(pack::graph(
        &a.engine.pack,
        &p.wiring,
        &pack::GraphContext {
            source: "installed".into(),
            dir: a.engine.pack.dir.display().to_string(),
            starts_dir: a.config.display().to_string(),
            settings_file: a.config.join("foundry.yaml").display().to_string(),
            slots,
            ..Default::default()
        },
    )))
}
pub(super) async fn window(State(a): State<Api>, RawQuery(q): RawQuery) -> Reply {
    let q = Params::new(q);
    let p = a.project(q.required("project")?)?;
    let query = db::WindowQuery {
        since: q.get("since").map(str::to_owned),
        until: q.get("until").map(str::to_owned),
        limit: q.integer("limit")?,
        after: q.get("after").map(str::to_owned),
        states: q
            .get("states")
            .map(|s| s.split(',').map(str::to_owned).collect()),
        pack: q.get("pack").map(str::to_owned),
    };
    tokio::task::spawn_blocking(move || {
        Ok(Json(a.engine.store.reader()?.items_window(
            &p.project.key,
            &query,
            &a.engine.context()?,
        )?))
    })
    .await
    .map_err(|_| internal())?
}
pub(super) async fn detail(State(a): State<Api>, Path(id): Path<String>) -> Reply {
    Ok(Json(
        a.engine
            .store
            .reader()?
            .run_detail(&id)?
            .ok_or_else(|| missing("Workflow run not found"))?,
    ))
}
pub(super) async fn events(
    State(a): State<Api>,
    Path(id): Path<String>,
    RawQuery(q): RawQuery,
) -> Reply {
    let q = Params::new(q);
    let after = match (q.get("attemptId"), q.integer("afterSeq")?) {
        (Some(attempt), Some(seq))
            if seq >= 0 && q.get("step").is_some() && !attempt.is_empty() =>
        {
            Some(db::StreamCursor {
                attempt_id: attempt.to_owned(),
                seq,
            })
        }
        (None, None) => None,
        _ => return Err(bad("A cursor needs step, attemptId and afterSeq")),
    };
    let query = db::StreamQuery {
        step: q.get("step").map(str::to_owned),
        after,
    };
    tokio::task::spawn_blocking(move || {
        Ok(Json(
            a.engine
                .store
                .reader()?
                .node_events_view(&id, &query)?
                .ok_or_else(|| missing("Workflow run not found"))?,
        ))
    })
    .await
    .map_err(|_| internal())?
}
pub(super) async fn attention(State(a): State<Api>, RawQuery(q): RawQuery) -> Reply {
    let q = Params::new(q);
    let p = q.get("project").map(|id| a.project(id)).transpose()?;
    Ok(Json(
        a.engine
            .store
            .reader()?
            .attention(p.as_ref().map(|p| p.project.id.as_str()))?,
    ))
}
pub(super) async fn subjects(State(a): State<Api>, RawQuery(q): RawQuery) -> Reply {
    use futures_util::{StreamExt, stream};
    let q = Params::new(q);
    let p = a.project(q.required("codebaseId")?)?;
    let repo = RepoRef::new(&p.wiring.project.host, &p.wiring.project.path);
    let mut wanted = vec![];
    for s in q.all("issue") {
        let n = s
            .parse::<u64>()
            .ok()
            .filter(|n| *n > 0 && *n <= 9_007_199_254_740_991)
            .ok_or_else(|| bad("Expected a positive issue number"))?;
        if !wanted.contains(&n) {
            wanted.push(n)
        }
    }
    if wanted.len() > 100 {
        return Err(bad("Too many issues"));
    }
    let issues=stream::iter(wanted).map(|number|{
        let item=ItemRef::new(repo.clone(),number);
        let forge=a.forge.clone();
        async move{
            if let Some(f)=forge&&let Ok(v)=f.workitem_view(&item).await{
                return json!({"number":number,"title":v.title,"state":v.state,"url":v.url,"pending":false})
            }
            json!({"number":number,"title":null,"state":null,"url":null,"pending":false})
        }
    }).buffered(4).collect::<Vec<_>>().await;
    Ok(Json(json!({"issues":issues,"changes":[]})))
}
pub(super) async fn identities(State(a): State<Api>, RawQuery(q): RawQuery) -> Reply {
    let p = a.project(Params::new(q).required("codebaseId")?)?;
    let uses = a.engine.store.reader()?.identity_uses(&p.project.id)?;
    let identities=p.settings.identities.iter().map(|(name,s)|{
        let last=uses.iter().find(|u|&u.name==name);
        json!({"name":name,"kind":s.kind,"access":s.access,"approval":s.approval,"secretPresent":std::env::var_os(&s.secret).is_some_and(|s|!s.is_empty()),"lastUsedAt":last.map(|u|&u.used_at),"lastUsedBy":last.map(|u|json!({"runId":u.run_id,"node":u.node}))})
    }).collect::<Vec<_>>();
    Ok(Json(json!({"identities":identities})))
}
pub(super) async fn rights(State(a): State<Api>, RawQuery(q): RawQuery) -> Reply {
    let p = a.project(Params::new(q).required("codebaseId")?)?;
    let workflows=a.engine.pack.workflows.iter().map(|w|{
        let nodes=w.nodes.iter().map(|n|{
            let kind=match n.kind{pack::NodeKind::Agent{..}=>"command",pack::NodeKind::Exec{runtime:pack::Runtime::Sh,..}=>"bash",_=>"script"};
            let model=if kind=="command"{
                let reference=n.model.as_ref().or(w.model.as_ref()).map(|v|match v{pack::ModelRef::Name(s)=>ModelRef::One(s.clone()),pack::ModelRef::Preference(l)=>ModelRef::List(l.clone())});
                a.models.resolve_for_node(reference.as_ref(),None).ok().flatten().map(|m|m.model)
            }else{None};
            let ops=p.settings.forge_operations.get(&format!("{}/{}",w.name,n.id)).cloned().unwrap_or_default();
            json!({"id":n.id,"kind":kind,"model":model,"allowedTools":n.allowed_tools,"deniedTools":n.denied_tools.as_deref().unwrap_or_default(),"needs":n.needs,"forgeOperations":ops})
        }).collect::<Vec<_>>();
        let label=w.display.as_ref().and_then(|d|d["label"].as_str()).unwrap_or(&w.name);
        json!({"name":w.qualified,"label":label,"nodes":nodes})
    }).collect::<Vec<_>>();
    Ok(Json(json!({"workflows":workflows})))
}
pub(super) async fn quality(State(a): State<Api>, RawQuery(q): RawQuery) -> Reply {
    let q = Params::new(q);
    let mut cmd = tokio::process::Command::new("python3");
    cmd.kill_on_drop(true)
        .arg("-I")
        .arg(a.programs.join("quality.py"))
        .arg("--json")
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("FOUNDRY_DB", a.engine.store.path())
        .env("FOUNDRY_CONFIG", &a.config)
        .env(
            "FOUNDRY_HOME",
            a.engine.store.path().parent().ok_or_else(internal)?,
        );
    if let Some(id) = q.get("codebaseId") {
        cmd.arg("--project").arg(&a.project(id)?.project.key);
    }
    if let Some(s) = q.get("since") {
        if s.len() != 10 || db::clock::normalize(s).is_none() {
            return Err(bad("Expected YYYY-MM-DD"));
        }
        cmd.arg("--since").arg(s);
    }
    if a.forge.is_none() {
        cmd.arg("--offline");
    } else {
        for key in ["GH_TOKEN", "GITHUB_TOKEN"] {
            if let Some(value) = std::env::var_os(key) {
                cmd.env(key, value);
            }
        }
    }
    let output = tokio::time::timeout(std::time::Duration::from_secs(120), cmd.output())
        .await
        .map_err(|_| internal())?
        .map_err(|_| internal())?;
    if !output.status.success() {
        return Err(internal());
    }
    Ok(Json(
        serde_json::from_slice(&output.stdout).map_err(|_| internal())?,
    ))
}
