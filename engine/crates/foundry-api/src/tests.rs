//! Routes follow server/src/routes/api.*.ts. Validate against the console's actual documents.
use super::*;
use axum::{
    body::{Body, to_bytes},
    http::Request,
};
use foundry_engine::{ProjectSettings, Settings};
use std::{fs, sync::OnceLock};
use tower::ServiceExt;
struct Test {
    api: Api,
    id: String,
    dir: PathBuf,
}
impl Drop for Test {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}
impl Test {
    fn new() -> Self {
        static PACK: OnceLock<pack::Pack> = OnceLock::new();
        let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        fs::create_dir_all(&dir).unwrap();
        let pack = PACK
            .get_or_init(|| pack::load(std::env::var("FOUNDRY_TEST_PACK").unwrap()).unwrap())
            .clone();
        let store = db::Store::open(dir.join("test.db")).unwrap();
        let p = store
            .transact(|tx| {
                tx.upsert_project(db::NewProject {
                    key: "acme/app".into(),
                    name: "acme/app".into(),
                    default_cwd: "/repo".into(),
                    repository_url: Some("https://github.com/acme/app".into()),
                    ..Default::default()
                })
            })
            .unwrap();
        let id = p.id.clone();
        let engine = Engine::new(
            store,
            pack,
            Settings {
                owners: vec!["maintainer".into()],
                ..Default::default()
            },
        )
        .unwrap();
        let mut settings = ProjectSettings::default();
        settings.identities.insert(
            "docs".into(),
            foundry_engine::IdentitySpec {
                kind: "service".into(),
                secret: "FOUNDRY_TEST_UNSET".into(),
                access: "read".into(),
                approval: "none".into(),
            },
        );
        engine.install(p, settings).unwrap();
        let api = Api {
            engine,
            git: Arc::new(foundry_git::SharedWorktrees::open(dir.join("workspaces")).unwrap()),
            forge: None,
            config: dir.clone(),
            programs: PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../programs"),
            models: ModelProfile::default(),
        };
        Self { api, id, dir }
    }
    fn start(&self) -> String {
        self.api
            .engine
            .start(&self.id, "triage", "issue-1", json!({"item":"issue-1"}))
            .unwrap()
            .id
    }
    async fn call(&self, method: &str, url: &str, body: Value, status: u16) -> Value {
        let req = Request::builder()
            .method(method)
            .uri(url)
            .header("host", "localhost:3200")
            .header("origin", "http://localhost:3200")
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        let res = self.api.clone().router(None).oneshot(req).await.unwrap();
        let code = res.status();
        let bytes = to_bytes(res.into_body(), 8_000_000).await.unwrap();
        assert_eq!(
            code.as_u16(),
            status,
            "{method} {url}: {}",
            String::from_utf8_lossy(&bytes[..bytes.len().min(160)])
        );
        let v: Value = serde_json::from_slice(&bytes).unwrap();
        if status < 300 {
            validate(method, url, &v, status)
        }
        v
    }
    async fn get(&self, url: &str) -> Value {
        self.call("GET", url, Value::Null, 200).await
    }
}
fn normalize(v: &mut Value) {
    match v {
        Value::Array(values) => values.iter_mut().for_each(normalize),
        Value::Object(m) => {
            // The upstream Zod exporter preserves the JS Unicode flag as a /u suffix.
            if let Some(Value::String(pattern)) = m.get_mut("pattern")
                && pattern.ends_with("$/u")
            {
                pattern.truncate(pattern.len() - 2);
            }
            for key in ["Minimum", "Maximum"] {
                let exclusive = format!("exclusive{key}");
                if let Some(b) = m.get(&exclusive).and_then(Value::as_bool) {
                    m.remove(&exclusive);
                    if b && let Some(limit) = m.remove(&key.to_ascii_lowercase()) {
                        m.insert(exclusive, limit);
                    }
                }
            }
            m.values_mut().for_each(normalize);
            if m.remove("nullable") == Some(json!(true)) {
                let s = v.take();
                *v = json!({"anyOf":[s,{"type":"null"}]})
            }
        }
        _ => {}
    }
}
fn validate(method: &str, url: &str, value: &Value, status: u16) {
    static DOCS: OnceLock<Vec<Value>> = OnceLock::new();
    let docs = DOCS.get_or_init(|| {
        ["openapi.json", "foundry.openapi.json"]
            .iter()
            .map(|name| {
                let file = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                    .join("../../../console/api")
                    .join(name);
                let mut doc = serde_json::from_slice(&fs::read(file).unwrap()).unwrap();
                normalize(&mut doc);
                doc
            })
            .collect()
    });
    let path = url.split('?').next().unwrap();
    let route = if path.starts_with("/api/packs/") {
        "/api/packs/{pack}/graph".into()
    } else if path.starts_with("/api/holds/") {
        "/api/holds/{id}".into()
    } else if let Some(rest) = path.strip_prefix("/api/workflows/runs/") {
        format!(
            "/api/workflows/runs/{{runId}}{}",
            rest.find('/').map_or("", |i| &rest[i..])
        )
    } else {
        path.to_owned()
    };
    let doc = docs
        .iter()
        .find(|d| d["paths"].get(&route).is_some())
        .unwrap();
    let schema = &doc["paths"][&route][method.to_ascii_lowercase()]["responses"]
        [status.to_string()]["content"]["application/json"]["schema"];
    assert!(schema.is_object(), "{method} {route}");
    let root = json!({"components":doc["components"],"allOf":[schema]});
    let validator = jsonschema::validator_for(&root).unwrap();
    if let Err(e) = validator.validate(value) {
        panic!(
            "{method} {route} {}: {}",
            e.instance_path(),
            e.to_string().chars().take(200).collect::<String>()
        )
    }
}
#[tokio::test]
async fn health_codebases_observing_rights_and_quality() {
    let t = Test::new();
    for path in [
        "health",
        "codebases",
        "observing",
        "runs/attention",
        "holds",
        "quality",
    ] {
        t.get(&format!("/api/{path}")).await;
    }
    for path in ["rights", "identities", "quality"] {
        let v = t.get(&format!("/api/{path}?codebaseId={}", t.id)).await;
        assert!(!v.to_string().contains("FOUNDRY_TEST_UNSET"));
    }
}
#[tokio::test]
async fn graph_window_and_run_details() {
    let t = Test::new();
    let id = t.start();
    t.get(&format!(
        "/api/packs/{}/graph?codebaseId={}",
        t.api.engine.pack.key.replace('/', "%2F"),
        t.id
    ))
    .await;
    t.get(&format!("/api/items/window?project={}", t.id)).await;
    t.get(&format!("/api/workflows/runs/{id}")).await;
    t.get(&format!(
        "/api/workflows/runs/{id}/provider-events?step=plan"
    ))
    .await;
    t.call(
        "GET",
        &format!("/api/workflows/runs/{id}/provider-events?afterSeq=2"),
        Value::Null,
        400,
    )
    .await;
}
#[tokio::test]
async fn holds_release_exactly_one_start() {
    let t = Test::new();
    let h = t
        .call(
            "POST",
            "/api/holds",
            json!({"scope":"item","codebaseId":t.id,"item":"issue-1","reason":"wait"}),
            200,
        )
        .await;
    t.start();
    assert_eq!(
        t.get("/api/holds").await["held"].as_array().unwrap().len(),
        1
    );
    let response = t
        .call(
            "DELETE",
            &format!("/api/holds/{}", h["id"].as_str().unwrap()),
            Value::Null,
            200,
        )
        .await;
    assert_eq!(response["released"], 1);
    t.call(
        "POST",
        "/api/holds",
        json!({"scope":"project","reason":"x"}),
        400,
    )
    .await;
}
#[tokio::test]
async fn cancel_then_end() {
    let t = Test::new();
    let id = t.start();
    let body = json!({"project":"acme/app","key":"issue-1","reason":"done"});
    assert_eq!(
        t.call("POST", "/api/items/ends", body.clone(), 409).await["blocker"]["kind"],
        "run"
    );
    t.call(
        "POST",
        &format!("/api/workflows/runs/{id}/cancel"),
        Value::Null,
        200,
    )
    .await;
    t.call("POST", "/api/items/ends", body, 201).await;
}
#[tokio::test]
async fn repeated_issues_have_one_answer() {
    let mut t = Test::new();
    let gh = foundry_forge::testing::FakeGithub::start().await.unwrap();
    gh.repo("acme/app");
    let n = gh.issue("acme/app", "author", "Test issue", "");
    t.api.forge = Some(gh.client().unwrap());
    let v = t
        .get(&format!(
            "/api/forge/subjects?codebaseId={}&issue={n}&issue={n}",
            t.id
        ))
        .await;
    assert_eq!(v["issues"][0]["title"], "Test issue");
    assert_eq!(v["issues"].as_array().unwrap().len(), 1);
    t.get("/api/observing").await;
}
#[tokio::test]
async fn only_same_origin_local_requests() {
    let t = Test::new();
    let router = t.api.clone().router(None);
    for (host, origin) in [
        ("localhost:3200", "https://localhost:3200"),
        ("localhost", "null"),
        ("localhost:3200", "http://localhost:3000"),
        ("127.0.0.1.evil", ""),
        ("localhost:bad", ""),
        ("", ""),
    ] {
        let mut req = Request::builder().uri("/api/health");
        if !host.is_empty() {
            req = req.header("host", host)
        }
        if !origin.is_empty() {
            req = req.header("origin", origin)
        }
        let response = router
            .clone()
            .oneshot(req.body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN)
    }
}
#[tokio::test]
async fn stream_begins_at_ready_and_detects_cancellation() {
    let t = Test::new();
    let id = t.start();
    let req = Request::builder()
        .uri("/api/runs/attention/stream")
        .header("host", "127.0.0.1")
        .body(Body::empty())
        .unwrap();
    let mut res = t
        .api
        .clone()
        .router(None)
        .oneshot(req)
        .await
        .unwrap()
        .into_body()
        .into_data_stream();
    use futures_util::StreamExt;
    let bytes = res.next().await.unwrap().unwrap();
    assert!(String::from_utf8_lossy(&bytes).contains("\"ready\""));
    t.api.engine.cancel(&id).unwrap();
    let bytes = tokio::time::timeout(std::time::Duration::from_secs(3), res.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(String::from_utf8_lossy(&bytes).contains("\"terminal\""))
}

#[tokio::test]
async fn ask_close_is_idempotent_and_conflicts_are_visible() {
    let t = Test::new();
    let id = t.start();
    let reference=t.api.engine.store.transact(move|tx|{
        tx.claim_run(&id,json!({}))?;
        let mut end=db::RunEnd::new(db::RunStatus::Completed);
        end.outcome=Some("ask".into());
        tx.end_run(&id,end)?;
        let ask=serde_json::from_value(json!({"question":"Choose","context":"Two paths","options":[{"id":"build","does":"Implement","cost":"Work"},{"id":"drop","does":"Stop","cost":"Time"}],"recommendation":{"option":"build","why":"Size"},"artifacts":[]}))?;
        Ok(tx.open_asks_for_run(&id,vec![ask])?[0].attention_ref())
    }).unwrap();
    t.get("/api/runs/attention").await;
    for invalid in [
        json!({"choose":"drop"}),
        json!({"choose":["drop","build"]}),
        json!({"choose":["drop"],"recommended":true}),
        json!({"choose":["other"]}),
        json!({"choose":[]}),
        json!({"choose":["build"],"text":1}),
    ] {
        let mut body = invalid;
        body["ref"] = json!(reference);
        t.call("POST", "/api/attention/answer", body, 400).await;
    }
    for unchanged in [false, true] {
        let r = t
            .call(
                "POST",
                "/api/attention/answer",
                if unchanged {
                    json!({"ref":reference,"recommended":true,"text":"go"})
                } else {
                    json!({"ref":reference,"choose":["build"],"text":"go"})
                },
                200,
            )
            .await;
        assert_eq!(r["unchanged"], unchanged)
    }
    t.call(
        "POST",
        "/api/attention/answer",
        json!({"ref":reference,"choose":["drop"]}),
        409,
    )
    .await;
}
#[tokio::test]
async fn resumes_failed_run_and_rejects_bad_registration() {
    let t = Test::new();
    let id = t.start();
    let copy = id.clone();
    t.api
        .engine
        .store
        .transact(move |tx| {
            tx.claim_checkout(&copy, "/work/test", "test", Some("main"), json!({}))?;
            tx.end_run(&copy, db::RunEnd::new(db::RunStatus::Failed))
        })
        .unwrap();
    t.call(
        "POST",
        &format!("/api/workflows/runs/{id}/resume"),
        Value::Null,
        200,
    )
    .await;
    t.call(
        "POST",
        "/api/codebases",
        json!({"url":"https://github.com/acme/../app"}),
        400,
    )
    .await;
    t.call("GET", "/api/quality?since=2020-02-31", Value::Null, 400)
        .await;
}

#[tokio::test]
async fn refuses_resume_when_cancelled_or_without_a_checkout() {
    let t = Test::new();
    let id = t.start();
    t.api.engine.cancel(&id).unwrap();
    t.call(
        "POST",
        &format!("/api/workflows/runs/{id}/resume"),
        Value::Null,
        409,
    )
    .await;
    let id = t.start();
    let copy = id.clone();
    t.api
        .engine
        .store
        .transact(move |tx| tx.refuse_pending(&copy, "preparation", "missing", json!({})))
        .unwrap();
    t.call(
        "POST",
        &format!("/api/workflows/runs/{id}/resume"),
        Value::Null,
        409,
    )
    .await;
}
