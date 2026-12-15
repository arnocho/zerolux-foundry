use std::collections::BTreeMap;

use crate::failure::NodeFailure;
use crate::redact::{Redactor, is_credential_key};

/// The kind of node a step runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StepKind {
    /// A `command:` node: the `claude` agent.
    Agent,
    /// A `script:` node.
    Script,
    /// A `bash:` node.
    Bash,
}

/// The credential the `claude` binary authenticates with.
#[derive(Clone, PartialEq, Eq)]
pub enum ClaudeCredential {
    /// A subscription token, given as `CLAUDE_CODE_OAUTH_TOKEN`.
    OauthToken(String),
    /// An API key, given as `ANTHROPIC_API_KEY`.
    ApiKey(String),
}

impl ClaudeCredential {
    fn variable(&self) -> (&'static str, &str) {
        match self {
            Self::OauthToken(value) => ("CLAUDE_CODE_OAUTH_TOKEN", value),
            Self::ApiKey(value) => ("ANTHROPIC_API_KEY", value),
        }
    }
}

impl std::fmt::Debug for ClaudeCredential {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::OauthToken(_) => "OauthToken([REDACTED])",
            Self::ApiKey(_) => "ApiKey([REDACTED])",
        })
    }
}

/// The installation's secrets a step may be given. Read from the engine's process
/// environment by the caller; never stored, never printed.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct StepSecrets {
    /// The Claude credential.
    pub claude: Option<ClaudeCredential>,
    /// The GitHub token.
    pub github_token: Option<String>,
}

impl std::fmt::Debug for StepSecrets {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StepSecrets")
            .field("claude", &self.claude.is_some())
            .field("github_token", &self.github_token.is_some())
            .finish()
    }
}

/// What an identity lets its holder do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IdentityAccess {
    /// Read-only: an agent node may hold it.
    Read,
    /// Can change things: only scripts and bash nodes may hold it.
    Write,
}

/// Whether an identity needs the operator's word.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IdentityApproval {
    /// Given to any run of the project.
    None,
    /// Given only in a run started by the operator's answer.
    Ask,
}

/// A named secret declared by a project.
#[derive(Clone, PartialEq, Eq)]
pub struct Identity {
    /// The name a node's `needs` uses.
    pub name: String,
    /// What it lets its holder do.
    pub access: IdentityAccess,
    /// Whether it needs the operator's word.
    pub approval: IdentityApproval,
    /// The environment variable the step reads it from.
    pub env_name: String,
    /// The secret itself; `None` when the engine's environment does not hold it.
    pub secret: Option<String>,
}

impl Identity {
    /// The variable name used when a project does not choose one: the identity's name in
    /// upper case, every other character than a letter or a digit replaced by `_`.
    pub fn default_env_name(name: &str) -> String {
        name.chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() {
                    c.to_ascii_uppercase()
                } else {
                    '_'
                }
            })
            .collect()
    }
}

impl std::fmt::Debug for Identity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Identity")
            .field("name", &self.name)
            .field("access", &self.access)
            .field("approval", &self.approval)
            .field("env_name", &self.env_name)
            .field("secret_present", &self.secret.is_some())
            .finish()
    }
}

/// Everything [`step_env`] decides from.
#[derive(Debug, Clone)]
pub struct StepEnvRequest<'a> {
    /// The kind of node.
    pub kind: StepKind,
    /// The engine's own environment. Its credential-shaped variables are not passed on.
    pub base_env: &'a BTreeMap<String, String>,
    /// Variables the project's configuration adds for its steps. Not secrets.
    pub project_env: &'a BTreeMap<String, String>,
    /// The installation's secrets.
    pub secrets: &'a StepSecrets,
    /// The identities the node declares in `needs`.
    pub needs: &'a [String],
    /// The identities of the node's project.
    pub identities: &'a [Identity],
    /// True when the run was started by the operator's answer.
    pub operator_answered: bool,
}

/// What a grant was.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GrantKind {
    /// The Claude credential.
    Claude,
    /// The GitHub token.
    GitHub,
    /// A project identity.
    Identity,
}

/// One secret a step received: enough for the journal, never the value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SecretGrant {
    /// What was granted.
    pub kind: GrantKind,
    /// Its name: `claude`, `github`, or the identity's name.
    pub name: String,
    /// The variables that carry it.
    pub env_names: Vec<String>,
}

/// Why a needed identity was not given.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WithheldReason {
    /// The project declares no identity of that name.
    Unknown,
    /// The identity exists but the engine's environment holds no secret for it.
    SecretMissing,
    /// An agent node asked for an identity that is not `access: read`.
    WriteAccessForAgent,
    /// The identity is `approval: ask` and the run was not started by the operator's answer.
    ApprovalRequired,
}

/// A needed identity that was not given.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WithheldIdentity {
    /// The name the node asked for.
    pub name: String,
    /// Why it was not given.
    pub reason: WithheldReason,
}

/// A step's environment, and what it holds.
#[derive(Clone)]
pub struct StepEnv {
    /// The variables the step starts with. The executors add the engine's own
    /// (`INPUTS_*`, `WORKFLOW_ID`, the host CLI) on top.
    pub vars: BTreeMap<String, String>,
    /// The secrets it received, for the journal.
    pub granted: Vec<SecretGrant>,
    /// The identities it asked for and did not receive.
    pub withheld: Vec<WithheldIdentity>,
    secret_values: Vec<String>,
}

impl std::fmt::Debug for StepEnv {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StepEnv")
            .field("vars", &self.vars.keys().collect::<Vec<_>>())
            .field("granted", &self.granted)
            .field("withheld", &self.withheld)
            .finish()
    }
}

impl StepEnv {
    /// An environment with these variables and no secret: for tests, and for callers that
    /// build a step's environment themselves.
    pub fn plain(vars: BTreeMap<String, String>) -> Self {
        Self {
            vars,
            granted: Vec::new(),
            withheld: Vec::new(),
            secret_values: Vec::new(),
        }
    }

    /// A redactor for every secret this environment holds, and for any credential-shaped
    /// variable it carries.
    pub fn redactor(&self) -> Redactor {
        Redactor::from_env(&self.vars, self.secret_values.iter().cloned())
    }

    /// Fail the node when an identity it needs was withheld: a node never runs without
    /// something it declared it needs.
    pub fn require_needs(&self, node_id: &str) -> Result<(), NodeFailure> {
        let Some(first) = self.withheld.first() else {
            return Ok(());
        };
        let reason = match first.reason {
            WithheldReason::Unknown => "the project declares no identity of that name",
            WithheldReason::SecretMissing => "its secret is not in the engine's environment",
            WithheldReason::WriteAccessForAgent => {
                "an agent node may only receive an identity marked 'access: read'"
            }
            WithheldReason::ApprovalRequired => {
                "it is marked 'approval: ask' and this run was not started by the operator's answer"
            }
        };
        Err(NodeFailure::config(format!(
            "Node '{node_id}' needs identity '{}', but {reason}.",
            first.name
        )))
    }
}

/// Variables that authenticate a step to Claude or to GitHub, whatever their shape.
const AUTH_VARIABLES: [&str; 9] = [
    "ANTHROPIC_API_KEY",
    "CLAUDE_API_KEY",
    "CLAUDE_CODE_OAUTH_TOKEN",
    "ANTHROPIC_AUTH_TOKEN",
    "ANTHROPIC_CUSTOM_HEADERS",
    "GH_TOKEN",
    "GITHUB_TOKEN",
    "GH_ENTERPRISE_TOKEN",
    "GITHUB_ENTERPRISE_TOKEN",
];

/// Decide the environment and the secrets one step receives.
pub fn step_env(request: &StepEnvRequest<'_>) -> StepEnv {
    let mut vars: BTreeMap<String, String> = request
        .base_env
        .iter()
        .filter(|(key, _)| !is_credential_key(key) && !AUTH_VARIABLES.contains(&key.as_str()))
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect();
    for (key, value) in request.project_env {
        vars.insert(key.clone(), value.clone());
    }
    let mut granted = Vec::new();
    let mut withheld = Vec::new();
    let mut secret_values = Vec::new();

    if request.kind == StepKind::Agent
        && let Some(credential) = &request.secrets.claude
    {
        let (name, value) = credential.variable();
        vars.insert(name.to_owned(), value.to_owned());
        secret_values.push(value.to_owned());
        granted.push(SecretGrant {
            kind: GrantKind::Claude,
            name: "claude".to_owned(),
            env_names: vec![name.to_owned()],
        });
    }
    if let Some(token) = &request.secrets.github_token {
        // The two names GitHub's own tools read for github.com
        for name in ["GH_TOKEN", "GITHUB_TOKEN"] {
            vars.insert(name.to_owned(), token.clone());
        }
        secret_values.push(token.clone());
        granted.push(SecretGrant {
            kind: GrantKind::GitHub,
            name: "github".to_owned(),
            env_names: vec!["GH_TOKEN".to_owned(), "GITHUB_TOKEN".to_owned()],
        });
    }
    for need in request.needs {
        let Some(identity) = request
            .identities
            .iter()
            .find(|identity| &identity.name == need)
        else {
            withheld.push(WithheldIdentity {
                name: need.clone(),
                reason: WithheldReason::Unknown,
            });
            continue;
        };
        let refusal = if request.kind == StepKind::Agent && identity.access != IdentityAccess::Read
        {
            Some(WithheldReason::WriteAccessForAgent)
        } else if identity.approval == IdentityApproval::Ask && !request.operator_answered {
            Some(WithheldReason::ApprovalRequired)
        } else if identity.secret.is_none() {
            Some(WithheldReason::SecretMissing)
        } else {
            None
        };
        match (refusal, &identity.secret) {
            (None, Some(secret)) => {
                vars.insert(identity.env_name.clone(), secret.clone());
                secret_values.push(secret.clone());
                granted.push(SecretGrant {
                    kind: GrantKind::Identity,
                    name: identity.name.clone(),
                    env_names: vec![identity.env_name.clone()],
                });
            }
            (reason, _) => withheld.push(WithheldIdentity {
                name: need.clone(),
                reason: reason.unwrap_or(WithheldReason::SecretMissing),
            }),
        }
    }
    StepEnv {
        vars,
        granted,
        withheld,
        secret_values,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base() -> BTreeMap<String, String> {
        [
            ("PATH", "/usr/bin"),
            ("HOME", "/home/agent"),
            ("IS_SANDBOX", "1"),
            ("GH_TOKEN", "engine-github"),
            ("CLAUDE_CODE_OAUTH_TOKEN", "engine-claude"),
            ("SLACK_BOT_TOKEN", "engine-slack"),
            ("DATABASE_URL", "postgres://secret"),
            ("ANTHROPIC_CUSTOM_HEADERS", "x-secret: 1"),
        ]
        .into_iter()
        .map(|(key, value)| (key.to_owned(), value.to_owned()))
        .collect()
    }

    fn secrets() -> StepSecrets {
        StepSecrets {
            claude: Some(ClaudeCredential::OauthToken("claude-token".to_owned())),
            github_token: Some("github-token".to_owned()),
        }
    }

    fn identities() -> Vec<Identity> {
        vec![
            Identity {
                name: "registry-read".to_owned(),
                access: IdentityAccess::Read,
                approval: IdentityApproval::None,
                env_name: "REGISTRY_READ".to_owned(),
                secret: Some("registry-secret".to_owned()),
            },
            Identity {
                name: "deploy".to_owned(),
                access: IdentityAccess::Write,
                approval: IdentityApproval::Ask,
                env_name: "DEPLOY_KEY".to_owned(),
                secret: Some("deploy-secret".to_owned()),
            },
            Identity {
                name: "absent".to_owned(),
                access: IdentityAccess::Read,
                approval: IdentityApproval::None,
                env_name: "ABSENT".to_owned(),
                secret: None,
            },
        ]
    }

    fn env_for(kind: StepKind, needs: &[&str], operator_answered: bool) -> StepEnv {
        let needs: Vec<String> = needs.iter().map(|need| (*need).to_owned()).collect();
        let project: BTreeMap<String, String> = [("PROJECT_FLAG".to_owned(), "on".to_owned())]
            .into_iter()
            .collect();
        step_env(&StepEnvRequest {
            kind,
            base_env: &base(),
            project_env: &project,
            secrets: &secrets(),
            needs: &needs,
            identities: &identities(),
            operator_answered,
        })
    }

    #[test]
    fn the_engines_own_secrets_never_pass_through() {
        let env = env_for(StepKind::Bash, &[], false);
        for gone in [
            "SLACK_BOT_TOKEN",
            "DATABASE_URL",
            "ANTHROPIC_CUSTOM_HEADERS",
            "CLAUDE_CODE_OAUTH_TOKEN",
        ] {
            assert!(!env.vars.contains_key(gone), "{gone} leaked");
        }
        assert_eq!(env.vars.get("PATH").map(String::as_str), Some("/usr/bin"));
        assert_eq!(env.vars.get("IS_SANDBOX").map(String::as_str), Some("1"));
        assert_eq!(env.vars.get("PROJECT_FLAG").map(String::as_str), Some("on"));
        assert!(!env.vars.values().any(|value| value.starts_with("engine-")));
    }

    #[test]
    fn an_agent_gets_the_claude_and_github_tokens() {
        let env = env_for(StepKind::Agent, &[], false);
        assert_eq!(
            env.vars.get("CLAUDE_CODE_OAUTH_TOKEN").map(String::as_str),
            Some("claude-token")
        );
        assert_eq!(
            env.vars.get("GH_TOKEN").map(String::as_str),
            Some("github-token")
        );
        assert_eq!(
            env.vars.get("GITHUB_TOKEN").map(String::as_str),
            Some("github-token")
        );
        let names: Vec<&str> = env
            .granted
            .iter()
            .map(|grant| grant.name.as_str())
            .collect();
        assert_eq!(names, vec!["claude", "github"]);
    }

    #[test]
    fn a_script_gets_the_github_token_only() {
        let env = env_for(StepKind::Script, &[], false);
        assert!(!env.vars.contains_key("CLAUDE_CODE_OAUTH_TOKEN"));
        assert!(!env.vars.contains_key("ANTHROPIC_API_KEY"));
        assert_eq!(
            env.vars.get("GH_TOKEN").map(String::as_str),
            Some("github-token")
        );
    }

    #[test]
    fn identities_follow_access_and_approval() {
        let agent = env_for(
            StepKind::Agent,
            &["registry-read", "deploy", "nobody", "absent"],
            true,
        );
        assert_eq!(
            agent.vars.get("REGISTRY_READ").map(String::as_str),
            Some("registry-secret")
        );
        assert!(!agent.vars.contains_key("DEPLOY_KEY"));
        let reasons: Vec<(&str, WithheldReason)> = agent
            .withheld
            .iter()
            .map(|w| (w.name.as_str(), w.reason))
            .collect();
        assert_eq!(
            reasons,
            vec![
                ("deploy", WithheldReason::WriteAccessForAgent),
                ("nobody", WithheldReason::Unknown),
                ("absent", WithheldReason::SecretMissing),
            ]
        );
        assert!(agent.require_needs("build").is_err());

        let script = env_for(StepKind::Script, &["deploy"], false);
        assert_eq!(script.withheld[0].reason, WithheldReason::ApprovalRequired);
        let script = env_for(StepKind::Script, &["deploy"], true);
        assert_eq!(
            script.vars.get("DEPLOY_KEY").map(String::as_str),
            Some("deploy-secret")
        );
        assert!(script.require_needs("ship").is_ok());
        assert!(
            script
                .granted
                .iter()
                .any(|grant| grant.kind == GrantKind::Identity && grant.name == "deploy")
        );
    }

    #[test]
    fn nothing_prints_a_secret() {
        let env = env_for(StepKind::Agent, &["registry-read"], false);
        let printed = format!("{env:?} {:?} {:?}", secrets(), identities());
        for secret in [
            "claude-token",
            "github-token",
            "registry-secret",
            "deploy-secret",
        ] {
            assert!(!printed.contains(secret), "{secret} printed in {printed}");
        }
        assert_eq!(
            env.redactor().redact("a claude-token b registry-secret"),
            "a [REDACTED] b [REDACTED]"
        );
        assert_eq!(Identity::default_env_name("registry-read"), "REGISTRY_READ");
    }
}
