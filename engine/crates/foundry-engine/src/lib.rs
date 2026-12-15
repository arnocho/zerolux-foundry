//! Binding dispatch and workflow execution. Transitions run on the store's single writer.
#![forbid(unsafe_code)]
#![warn(missing_docs)]
mod admission;
mod config;
mod dispatch;
mod host;
mod merge;
mod recorder;
mod runtime;
mod source;
pub use config::{IdentitySpec, ProjectSettings, Settings};
use db::{LimitBinding, Project, ReadContext, Result, StoreError};
pub use dispatch::HistoryComparison;
use foundry_pack as pack;
use foundry_store as db;
pub use recorder::Recorder;
pub use runtime::Runtime;
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex, RwLock},
};
use tokio_util::sync::CancellationToken;

/// One installed project, including its resolved pack bindings.
pub struct Installation {
    /// Registered repository.
    pub project: Project,
    /// Bindings after installation and project patches.
    pub wiring: pack::Wiring,
    /// Project-specific policy, including identity names only.
    pub settings: ProjectSettings,
}
impl Installation {
    fn binding(&self, name: &str) -> Result<&pack::Start> {
        self.wiring
            .starts
            .iter()
            .find(|s| s.name == name || s.binding == name)
            .ok_or_else(|| StoreError::NotFound(format!("binding {name}")))
    }
}

/// One in-process scheduler. Clones share the store, project registry and cancellations.
#[derive(Clone)]
pub struct Engine {
    /// Database for reads and transactional writes.
    pub store: Arc<db::Store>,
    /// Loaded, expanded workflow definitions.
    pub pack: Arc<pack::Pack>,
    /// Installation settings.
    pub settings: Arc<Settings>,
    source_digest: String,
    projects: Arc<RwLock<BTreeMap<String, Arc<Installation>>>>,
    active: Arc<Mutex<BTreeMap<String, CancellationToken>>>,
}
pub(crate) fn invalid(s: impl Into<String>) -> StoreError {
    StoreError::Invalid(s.into())
}
pub(crate) fn required<T>(v: Option<T>, what: &str) -> Result<T> {
    v.ok_or_else(|| StoreError::NotFound(what.to_owned()))
}

impl Engine {
    /// Open with an empty registry. Install each stored project before accepting starts.
    pub fn new(store: db::Store, pack: pack::Pack, settings: Settings) -> Result<Self> {
        if settings.run_limit == 0 {
            return Err(invalid("run_limit must be positive"));
        }
        Ok(Self {
            store: Arc::new(store),
            source_digest: source::digest(&pack.dir, None)?,
            pack: Arc::new(pack),
            settings: Arc::new(settings),
            projects: Default::default(),
            active: Default::default(),
        })
    }
    /// Validate and register a project's effective configuration without changing the pack.
    pub fn install(
        &self,
        project: Project,
        settings: ProjectSettings,
    ) -> Result<Arc<Installation>> {
        settings.validate_source(&project.name, project.repository_url.as_deref())?;
        let repo = project
            .repository_url
            .as_deref()
            .and_then(|u| foundry_forge::repo_from_remote(u).ok().flatten());
        let target = pack::Project {
            host: repo
                .as_ref()
                .map_or_else(|| "github.com".into(), |r| r.host.clone()),
            path: repo.map_or_else(|| project.name.clone(), |r| r.path),
        };
        let effective = self.settings.overrides.merged(&settings.overrides);
        let wiring = pack::wire(&self.pack, &target, &effective);
        if !wiring.problems.is_empty() {
            return Err(invalid(wiring.problems.join("\n")));
        }
        settings.validate()?;
        let p = Arc::new(Installation {
            project,
            wiring,
            settings,
        });
        self.projects
            .write()
            .map_err(|_| invalid("registry unavailable"))?
            .insert(p.project.id.clone(), p.clone());
        Ok(p)
    }
    /// Resolve a codebase id. An unknown project never falls back to another one.
    pub fn project(&self, id: &str) -> Result<Arc<Installation>> {
        required(
            self.projects
                .read()
                .map_err(|_| invalid("registry unavailable"))?
                .get(id)
                .cloned(),
            "project",
        )
    }
    /// Registered projects for polling.
    pub fn installations(&self) -> Result<Vec<Arc<Installation>>> {
        Ok(self
            .projects
            .read()
            .map_err(|_| invalid("registry unavailable"))?
            .values()
            .cloned()
            .collect())
    }
    /// Supply the installed limit names and run cap to the store's read models.
    pub fn context(&self) -> Result<ReadContext> {
        let mut bindings = vec![];
        for p in self.installations()? {
            for s in &p.wiring.starts {
                if s.limit.is_none() {
                    continue;
                }
                let trigger = match &s.trigger {
                    pack::StartTrigger::RunEnded {
                        workflow, outcome, ..
                    } => Some(db::RunEndedTrigger {
                        workflow_name: workflow.clone(),
                        outcome: outcome.clone(),
                    }),
                    _ => None,
                };
                bindings.push(LimitBinding {
                    limit: pack::start_name(&self.pack.key, &p.wiring.project, &s.binding, None),
                    binding_id: s.name.clone(),
                    workflow: s.workflow.clone(),
                    run_ended: trigger,
                });
            }
        }
        Ok(ReadContext {
            run_limit: Some(self.settings.run_limit),
            owners_observed: true,
            limit_bindings: Some(bindings),
            ..Default::default()
        })
    }
    fn workflow(&self, name: &str) -> Result<&pack::Workflow> {
        required(self.pack.workflow(name), &format!("workflow {name}"))
    }
}
