//! Foundry HTTP service. One local-origin guard covers both API and console.
#![forbid(unsafe_code)]
#![warn(missing_docs)]
mod reads;
mod stream;
mod writes;
use axum::{
    Json, Router,
    extract::{Path, RawQuery, Request, State},
    http::{StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{delete, get, post},
};
use foundry_engine::{Engine, Installation};
use foundry_forge::{ForgeClient, ItemRef, RepoRef};
use foundry_git::Checkouts;
use foundry_pack as pack;
use foundry_runner::model::ModelProfile;
use foundry_store as db;
use serde_json::{Value, json};
use std::{path::PathBuf, sync::Arc};
use tower_http::services::{ServeDir, ServeFile};

/// Shared dependencies. All application state is held by the engine.
#[derive(Clone)]
pub struct Api {
    /// Store, wiring and scheduler.
    pub engine: Engine,
    /// Optional for an offline installation.
    pub forge: Option<ForgeClient>,
    /// Project registration uses the same checkout service as runs.
    pub git: Arc<dyn Checkouts>,
    /// Directory of project overrides.
    pub config: PathBuf,
    /// Trusted program directory in the image.
    pub programs: PathBuf,
    /// The runner's actual tier and alias configuration.
    pub models: ModelProfile,
}

type Result<T> = std::result::Result<T, Error>;
type Reply = Result<Json<Value>>;
/// A public HTTP failure. Only operator-facing messages cross this boundary.
#[derive(Debug)]
pub struct Error(StatusCode, Value);
impl Error {
    /// HTTP status code.
    pub fn status(&self) -> u16 {
        self.0.as_u16()
    }
    /// Safe JSON response.
    pub fn body(&self) -> &Value {
        &self.1
    }
}
impl IntoResponse for Error {
    fn into_response(self) -> Response {
        (self.0, Json(self.1)).into_response()
    }
}
fn bad(msg: &str) -> Error {
    Error(StatusCode::BAD_REQUEST, json!({"error":msg}))
}
fn missing(msg: &str) -> Error {
    Error(StatusCode::NOT_FOUND, json!({"error":msg}))
}
fn conflict(msg: &str) -> Error {
    Error(StatusCode::CONFLICT, json!({"error":msg}))
}
fn internal() -> Error {
    Error(
        StatusCode::INTERNAL_SERVER_ERROR,
        json!({"error":"Could not read or update Foundry"}),
    )
}
impl From<db::StoreError> for Error {
    fn from(e: db::StoreError) -> Self {
        match &e {
            db::StoreError::Invalid(msg) => bad(msg),
            db::StoreError::NotFound(msg) => missing(msg),
            db::StoreError::EndRefused { blocker, .. } => Self(
                StatusCode::CONFLICT,
                json!({"error":e.to_string(),"blocker":blocker.to_json()}),
            ),
            _ => internal(),
        }
    }
}

async fn local(req: Request, next: Next) -> Response {
    let h = req.headers();
    let single = |k: &str| h.get_all(k).iter().count() <= 1;
    let host = h
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let (name, port) = host
        .split_once(':')
        .map_or((host, None), |(n, p)| (n, Some(p)));
    if !single("host")
        || !single("origin")
        || !single("sec-fetch-site")
        || !(name.eq_ignore_ascii_case("localhost") || name == "127.0.0.1")
        || port.is_some_and(|s| {
            s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) || s.parse::<u16>().is_err()
        })
        || h.get(header::ORIGIN)
            .is_some_and(|v| v.as_bytes() != format!("http://{host}").as_bytes())
        || h.get("sec-fetch-site")
            .is_some_and(|v| v != "same-origin" && v != "none")
    {
        return Error(
            StatusCode::FORBIDDEN,
            json!({"error":"The console answers its own page only."}),
        )
        .into_response();
    }
    let mut res = next.run(req).await;
    res.headers_mut().insert(
        header::CACHE_CONTROL,
        header::HeaderValue::from_static("no-store"),
    );
    res.headers_mut().insert(
        header::X_CONTENT_TYPE_OPTIONS,
        header::HeaderValue::from_static("nosniff"),
    );
    res.headers_mut().insert(
        header::X_FRAME_OPTIONS,
        header::HeaderValue::from_static("DENY"),
    );
    res
}

struct Params(Vec<(String, String)>);
impl Params {
    fn new(raw: Option<String>) -> Self {
        Self(
            form_urlencoded::parse(raw.as_deref().unwrap_or("").as_bytes())
                .into_owned()
                .collect(),
        )
    }
    fn all(&self, k: &str) -> Vec<String> {
        self.0
            .iter()
            .filter(|(s, _)| s == k)
            .map(|(_, v)| v.clone())
            .collect()
    }
    fn get(&self, k: &str) -> Option<&str> {
        self.0.iter().find(|(s, _)| s == k).map(|(_, v)| v.as_str())
    }
    fn required(&self, k: &str) -> Result<&str> {
        self.get(k)
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| bad(&format!("{k} is required")))
    }
    fn integer(&self, k: &str) -> Result<Option<i64>> {
        self.get(k)
            .map(|s| s.parse().map_err(|_| bad("Expected an integer")))
            .transpose()
    }
}
impl Api {
    fn project(&self, key: &str) -> Result<Arc<Installation>> {
        self.engine
            .installations()?
            .into_iter()
            .find(|p| p.project.id == key || p.project.key == key)
            .ok_or_else(|| missing("Codebase not found"))
    }
    /// Serve the API and optionally the built console. Unknown API paths stay JSON errors.
    pub fn router(self, dist: Option<PathBuf>) -> Router {
        let api = Router::new()
            .route("/health", get(reads::health))
            .route("/observing", get(reads::observing))
            .route("/codebases", get(reads::codebases).post(writes::add))
            .route("/packs/{pack}/graph", get(reads::graph))
            .route("/items/window", get(reads::window))
            .route("/forge/subjects", get(reads::subjects))
            .route("/runs/attention", get(reads::attention))
            .route("/runs/attention/stream", get(stream::stream))
            .route("/attention/answer", post(writes::answer))
            .route("/attention/withdraw", post(writes::withdraw))
            .route("/workflows/runs/{runId}", get(reads::detail))
            .route(
                "/workflows/runs/{runId}/provider-events",
                get(reads::events),
            )
            .route("/workflows/runs/{runId}/resume", post(writes::resume))
            .route("/workflows/runs/{runId}/cancel", post(writes::cancel))
            .route("/items/ends", post(writes::end))
            .route("/holds", get(reads::holds).post(writes::hold))
            .route("/holds/{id}", delete(writes::lift))
            .route("/rights", get(reads::rights))
            .route("/identities", get(reads::identities))
            .route("/quality", get(reads::quality))
            .fallback(|| async { missing("Unknown route") });
        let mut router = Router::new().nest("/api", api);
        if let Some(dir) = dist {
            router = router.fallback_service(
                ServeDir::new(&dir).fallback(ServeFile::new(dir.join("index.html"))),
            )
        }
        router.layer(middleware::from_fn(local)).with_state(self)
    }
}
#[cfg(test)]
mod tests;
