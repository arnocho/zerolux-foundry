//! Read only the installation file and the matching project file. Never deserialize secret values.
use crate::invalid;
use foundry_pack::{Overrides, yaml};
use foundry_runner::step_env::{Identity, IdentityAccess, IdentityApproval};
use foundry_store::Result;
use serde::Deserialize;
use std::{collections::BTreeMap, fs, path::Path};

/// Configuration shared by projects.
#[derive(Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Settings {
    /// Maximum live runs.
    pub run_limit: u32,
    /// Observation interval.
    pub poll_seconds: u64,
    /// Allowed issue commenters and labellers.
    pub owners: Vec<String>,
    /// Policy shared by all projects.
    pub overrides: Overrides,
    /// Local HTTP listener.
    pub listen: String,
    /// Notification routing.
    pub notices: serde_json::Value,
}
impl Default for Settings {
    fn default() -> Self {
        Self {
            run_limit: 4,
            poll_seconds: 60,
            owners: vec![],
            overrides: Overrides::default(),
            listen: "127.0.0.1:3200".into(),
            notices: serde_json::json!({}),
        }
    }
}
/// One project's additions.
#[derive(Clone, Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct ProjectSettings {
    /// Per-project settings and binding patches.
    pub overrides: Overrides,
    /// Credentials keyed by the exact name a node needs.
    pub identities: BTreeMap<String, IdentitySpec>,
    /// Audit declarations by expanded workflow/node path, outside the unchanged pack.
    pub forge_operations: BTreeMap<String, Vec<String>>,
}
/// An identity references a variable by name.
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IdentitySpec {
    /// Type shown to operators.
    pub kind: String,
    /// read or write.
    pub access: String,
    /// Name of the installation variable providing the secret.
    pub secret: String,
    /// Ask requires a start from an answered set.
    #[serde(default = "none")]
    pub approval: String,
}
fn none() -> String {
    "none".into()
}
fn read<T: serde::de::DeserializeOwned>(path: &Path) -> Result<T> {
    let doc = yaml::parse(&fs::read_to_string(path)?).map_err(invalid)?;
    Ok(serde_json::from_value(doc)?)
}
impl Settings {
    /// Load foundry.yaml, with environment overrides for scalar runtime settings.
    pub fn load(dir: &Path) -> Result<Self> {
        let mut s: Self = read(&dir.join("foundry.yaml"))?;
        if let Ok(v) = std::env::var("FOUNDRY_LISTEN") {
            s.listen = v
        }
        if let Ok(v) = std::env::var("FOUNDRY_RUN_LIMIT") {
            s.run_limit = v.parse().map_err(|_| invalid("invalid run limit"))?
        }
        if let Ok(v) = std::env::var("FOUNDRY_POLL_SECONDS") {
            s.poll_seconds = v.parse().map_err(|_| invalid("invalid poll interval"))?
        }
        if let Ok(value) = std::env::var("FOUNDRY_OWNERS") {
            s.owners = value
                .split(',')
                .map(str::trim)
                .filter(|v| !v.is_empty())
                .map(String::from)
                .collect();
        }
        if let Ok(value) = std::env::var("FOUNDRY_SLACK_CHANNEL") {
            s.notices
                .as_object_mut()
                .ok_or_else(|| invalid("invalid notices"))?
                .insert("channel".into(), value.into());
        }
        if s.poll_seconds == 0 || s.run_limit == 0 {
            return Err(invalid("limits and poll interval must be positive"));
        }
        Ok(s)
    }
}
impl ProjectSettings {
    /// Read projects/name.yaml if present. Use separate owner directories so repository names cannot alias.
    pub fn load(dir: &Path, name: &str) -> Result<Self> {
        if name.split('/').count() > 2
            || name.split('/').any(|p| matches!(p, "" | "." | ".."))
            || !name
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"./_-".contains(&c))
        {
            return Err(invalid("invalid project name"));
        }
        let path = dir.join("projects").join(format!("{name}.yaml"));
        if !path.try_exists()? {
            return Ok(Self::default());
        }
        let settings: Self = read(&path)?;
        settings.validate()?;
        Ok(settings)
    }
    /// Ensure an identity file for a GitHub name cannot apply to a different host.
    pub fn validate_source(&self, name: &str, url: Option<&str>) -> Result<()> {
        if self.identities.is_empty() {
            return Ok(());
        }
        match url {
            None if !name.contains('/') => Ok(()),
            Some(url)
                if foundry_forge::repo_from_remote(url)
                    .ok()
                    .flatten()
                    .is_some_and(|r| {
                        r.host == "github.com" && r.path.eq_ignore_ascii_case(name)
                    }) =>
            {
                Ok(())
            }
            _ => Err(invalid(
                "Project identity policy does not match the repository origin",
            )),
        }
    }
    pub(super) fn validate(&self) -> Result<()> {
        let mut names = std::collections::BTreeSet::new();
        for (name, i) in &self.identities {
            let target = Identity::default_env_name(name);
            if target.is_empty()
                || matches!(
                    target.as_str(),
                    "PATH"
                        | "HOME"
                        | "SHELL"
                        | "BASH_ENV"
                        | "ENV"
                        | "NODE_OPTIONS"
                        | "PYTHONPATH"
                        | "GIT_ASKPASS"
                        | "GH_TOKEN"
                        | "GITHUB_TOKEN"
                        | "ANTHROPIC_API_KEY"
                        | "CLAUDE_CODE_OAUTH_TOKEN"
                )
                || ["LD_", "DYLD_", "FOUNDRY_", "FOUNDRY_", "WORKFLOW_"]
                    .iter()
                    .any(|prefix| target.starts_with(prefix))
                || !matches!(i.access.as_str(), "read" | "write")
                || !matches!(i.approval.as_str(), "ask" | "none")
                || i.secret.is_empty()
                || !i
                    .secret
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_')
                || !names.insert(target)
            {
                return Err(invalid(format!("invalid identity '{name}'")));
            }
        }
        Ok(())
    }
    pub(super) fn identities(&self, needs: &[String]) -> Vec<Identity> {
        self.identities
            .iter()
            .filter(|(k, _)| needs.contains(k))
            .map(|(name, i)| Identity {
                name: name.clone(),
                access: if i.access == "read" {
                    IdentityAccess::Read
                } else {
                    IdentityAccess::Write
                },
                approval: if i.approval == "ask" {
                    IdentityApproval::Ask
                } else {
                    IdentityApproval::None
                },
                env_name: Identity::default_env_name(name),
                secret: std::env::var(&i.secret).ok().filter(|v| !v.is_empty()),
            })
            .collect()
    }
}
