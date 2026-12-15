use super::*;
use db::{Act, AskClose, HoldKind, HoldScope, NewHold, NewProject};
use foundry_engine::ProjectSettings;
use foundry_git::RegisterProject;
fn required<'a>(v: &'a Value, k: &str) -> Result<&'a str> {
    v[k].as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| bad(&format!("{k} is required")))
}
fn action(e: db::StoreError) -> Error {
    if let db::StoreError::Invalid(reason) = e {
        conflict(&reason)
    } else {
        e.into()
    }
}
impl Api {
    /// Register a clone or a local Git repository and apply its project policy.
    pub async fn register(
        &self,
        source: &str,
        base_branch: Option<&str>,
    ) -> Result<(db::Project, bool)> {
        let r = self
            .git
            .register(RegisterProject {
                source,
                base_branch,
            })
            .await
            .map_err(|_| bad("Could not register the repository or base branch"))?;
        let p = r.project;
        let settings = ProjectSettings::load(&self.config, &p.name)
            .map_err(|_| bad("Invalid project settings"))?;
        settings.validate_source(&p.name, p.repository_url.as_deref())?;
        let key = p.name.clone();
        let data = NewProject {
            id: None,
            key: key.clone(),
            name: p.name,
            repository_url: p.repository_url,
            default_cwd: p.default_cwd.display().to_string(),
            default_branch: p.default_branch,
        };
        let (p, created) = self.engine.store.transact(move |tx| {
            if let Some(known) = tx.project_by_key(&key)? {
                if known.default_cwd != data.default_cwd {
                    return Err(db::StoreError::Invalid(
                        "Project path already registered".into(),
                    ));
                }
                return Ok((known, false));
            }
            Ok((tx.upsert_project(data)?, true))
        })?;
        self.engine.install(p.clone(), settings)?;
        Ok((p, created))
    }
}
pub(super) async fn add(
    State(a): State<Api>,
    Json(v): Json<Value>,
) -> Result<(StatusCode, Json<Value>)> {
    let url = required(&v, "url")?;
    let Some(path) = url.strip_prefix("https://github.com/") else {
        return Err(bad("Expected a GitHub repository URL"));
    };
    if path.split('/').count() != 2
        || path.split('/').any(|s| {
            matches!(s, "" | "." | "..")
                || !s
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        })
    {
        return Err(bad("Invalid repository URL"));
    }
    if v.as_object()
        .is_none_or(|o| o.keys().any(|k| k != "url" && k != "base_branch"))
    {
        return Err(bad("Unexpected field"));
    }
    let base = if v["base_branch"].is_null() {
        None
    } else {
        Some(required(&v, "base_branch")?)
    };
    let (p, created) = a.register(url, base).await?;
    let list = a.engine.store.reader()?.codebases()?;
    let reply = list
        .as_array()
        .and_then(|v| v.iter().find(|c| c["id"] == p.id))
        .ok_or_else(internal)?;
    Ok((
        if created {
            StatusCode::CREATED
        } else {
            StatusCode::OK
        },
        Json(reply.clone()),
    ))
}
pub(super) async fn hold(State(a): State<Api>, Json(v): Json<Value>) -> Reply {
    let codebase = || {
        a.project(required(&v, "codebaseId")?)
            .map(|p| p.project.id.clone())
    };
    let scope = match required(&v, "scope")? {
        "installation" if v["codebaseId"].is_null() && v["item"].is_null() => {
            HoldScope::Installation
        }
        "project" if v["item"].is_null() => HoldScope::Project {
            project_id: codebase()?,
        },
        "item" => HoldScope::Item {
            project_id: codebase()?,
            item_key: required(&v, "item")?.into(),
        },
        _ => return Err(bad("Invalid hold scope")),
    };
    Ok(Json(
        a.engine
            .hold(NewHold {
                scope,
                kind: HoldKind::Operator,
                reason: required(&v, "reason")?.into(),
                by: "api".into(),
                lifts_at: None,
            })?
            .to_json(),
    ))
}
pub(super) async fn lift(State(a): State<Api>, Path(id): Path<String>) -> Reply {
    let (h, released) = a.engine.lift(&id, "api").map_err(action)?;
    Ok(Json(json!({"lifted":h.to_json(),"released":released})))
}
pub(super) async fn resume(State(a): State<Api>, Path(id): Path<String>) -> Reply {
    let run = a.engine.resume(&id).map_err(action)?;
    Ok(Json(
        json!({"success":true,"message":format!("Resuming workflow: {}",run.workflow)}),
    ))
}
pub(super) async fn cancel(State(a): State<Api>, Path(id): Path<String>) -> Reply {
    let prior = a
        .engine
        .store
        .reader()?
        .run(&id)?
        .ok_or_else(|| missing("Workflow run not found"))?;
    if prior.status.is_terminal() {
        return Err(conflict("Workflow has already finished"));
    }
    let run = a.engine.cancel(&id).map_err(action)?;
    let message = if prior.status == db::RunStatus::Pending {
        format!(
            "Cancelled pending workflow: {} (its workflow had not started)",
            run.workflow
        )
    } else {
        format!("Cancelled workflow: {}", run.workflow)
    };
    Ok(Json(json!({"success":true,"message":message})))
}
pub(super) async fn end(
    State(a): State<Api>,
    Json(v): Json<Value>,
) -> Result<(StatusCode, Json<Value>)> {
    let p = a.project(required(&v, "project")?)?;
    let mut act = Act::via("api");
    if let Some(by) = v["as"].as_str() {
        act = act.by_declared(by)
    }
    let end = a.engine.end_item(
        &p.project.id,
        required(&v, "key")?,
        required(&v, "reason")?,
        act,
    )?;
    Ok((StatusCode::CREATED, Json(end.to_json())))
}
pub(super) async fn answer(State(a): State<Api>, Json(v): Json<Value>) -> Reply {
    let text = match v.get("text") {
        None => "",
        Some(value) => value.as_str().ok_or_else(|| bad("Expected answer text"))?,
    };
    let choices = match v.get("choose") {
        None => &[][..],
        Some(value) => value
            .as_array()
            .ok_or_else(|| bad("Expected a list of choices"))?
            .as_slice(),
    };
    let answer = match (v.get("recommended"), choices) {
        (Some(Value::Bool(true)), []) => json!({"accept":true,"text":text}),
        (None, [Value::String(choice)]) if !choice.is_empty() => {
            json!({"decision":choice,"text":text})
        }
        _ => {
            return Err(bad(
                "Choose exactly one option or accept the recommendation",
            ));
        }
    };
    close(a, required(&v, "ref")?, Some(answer))
}
pub(super) async fn withdraw(State(a): State<Api>, Json(v): Json<Value>) -> Reply {
    close(a, required(&v, "ref")?, None)
}
fn close(a: Api, reference: &str, answer: Option<Value>) -> Reply {
    if !reference.starts_with("ask:") {
        return Err(missing("Unknown ask"));
    }
    let action = if answer.is_some() {
        "answer"
    } else {
        "withdraw"
    };
    let mut result = json!({"ref":reference,"action":action,"unchanged":false});
    match a.engine.answer(reference, answer, Act::via("api"))? {
        AskClose::NotFound => {
            return Err(missing(&format!(
                "Nothing you may answer has ref '{reference}'"
            )));
        }
        AskClose::Refused(_) => {
            return Err(conflict(&format!(
                "Item '{reference}' was already answered differently"
            )));
        }
        AskClose::Unchanged(_) => result["unchanged"] = json!(true),
        AskClose::Closed { ask, settled } => {
            result["settled"] = json!(settled.is_some());
            if settled.is_some()
                && !a
                    .engine
                    .store
                    .reader()?
                    .item_starts(&ask.item_id)?
                    .iter()
                    .any(|s| {
                        s.cause.run_id() == Some(&ask.run_id)
                            && matches!(s.cause, db::StartCause::AsksSettled { .. })
                    })
            {
                result["nothingStarted"] = json!(true)
            }
        }
    }
    Ok(Json(result))
}
